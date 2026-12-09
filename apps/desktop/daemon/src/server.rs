//! Daemon lifecycle and scheduler integration.

use std::collections::BTreeMap;
use std::path::Path;

use tokio::net::TcpListener;
use wakefold::{
    CancellationToken, ScheduledRun, ScheduledRunConfig, SchedulerError, Skill, Tool,
    WorkspaceStore,
};

use crate::config::Runtime;
use crate::reply_stream::ReplyStreams;
use crate::{DaemonError, api};

pub(crate) async fn serve(
    listener: TcpListener,
    mut runtime: Runtime,
    stop: CancellationToken,
) -> Result<(), DaemonError> {
    let result = serve_runtime(listener, &mut runtime, stop).await;
    runtime.close_tools().await;
    result
}

async fn serve_runtime(
    listener: TcpListener,
    runtime: &mut Runtime,
    stop: CancellationToken,
) -> Result<(), DaemonError> {
    if runtime.remote.is_none() && !listener.local_addr()?.ip().is_loopback() {
        return Err("daemon listener must be loopback".into());
    }
    let store = if runtime.background_checkpoints {
        WorkspaceStore::open_with_background_checkpoints(&runtime.state_directory)?
    } else {
        WorkspaceStore::open(&runtime.state_directory)?
    };
    tracing::info!(address = %listener.local_addr()?, background_checkpoints = runtime.background_checkpoints, "daemon started");
    let remote = runtime.remote.take();
    let replies = ReplyStreams::default();
    let app = api::router(
        store,
        runtime.state_directory.join("workspaces"),
        runtime,
        stop.clone(),
        remote.as_ref().map(|r| r.bearer.clone()),
        replies.clone(),
    )?;
    let http = async {
        let result = match remote {
            Some(remote) => remote.serve(listener, app, stop.clone()).await,
            None => {
                axum::serve(listener, app)
                    .with_graceful_shutdown(stop.clone().cancelled_owned())
                    .await
            }
        };
        stop.cancel();
        result
    };
    let scheduler = async {
        let result = drive(runtime, &stop, &replies).await;
        stop.cancel();
        result
    };
    let titles = async {
        let provider = runtime.profiles.get(&runtime.defaults);
        if let Some(profile) = provider.filter(|_| runtime.chat_titles) {
            crate::titles::run(&runtime.state_directory, profile.provider.as_ref(), &stop).await
        } else {
            Ok(())
        }
    };
    let sandbox_maintenance = async {
        #[cfg(feature = "sandbox")]
        if let Some(sandbox) = &runtime.sandbox {
            sandbox.maintain(&stop).await;
        }
    };
    let (http, scheduler, titles, ()) = tokio::join!(http, scheduler, titles, sandbox_maintenance);
    // Titles are a convenience: a failure there leaves first requests as titles.
    if let Err(error) = titles {
        tracing::warn!(%error, "chat titles stopped");
    }
    scheduler?;
    http?;
    Ok(())
}

async fn drive(
    runtime: &Runtime,
    stop: &CancellationToken,
    replies: &ReplyStreams,
) -> Result<(), DaemonError> {
    let tools: BTreeMap<_, Vec<&dyn Tool>> = runtime
        .skills
        .iter()
        .map(|(name, skill)| (name.as_str(), skill.tools.iter().map(Box::as_ref).collect()))
        .collect();
    let openui = crate::chat_ui::OPENUI_SKILL;
    let workspace = crate::download::SKILL;
    let shared_skills: BTreeMap<_, _> = runtime
        .profiles
        .keys()
        .map(|settings| {
            let mut root: Vec<_> = settings
                .catalog
                .iter()
                .filter(|(name, _)| {
                    !(runtime.built_in_openui && name.as_str() == openui
                        || runtime.built_in_workspace && name.as_str() == workspace)
                })
                .filter_map(|(name, description)| {
                    if let Some(instructions) = runtime.guides.get(name.as_str()) {
                        return Some(Skill::guide(name, description, instructions));
                    }
                    tools
                        .get(name.as_str())
                        .map(|handlers| Skill::new(name, description, handlers))
                })
                .collect();
            let service = crate::api::connections::tools::SKILL;
            if runtime.managed_openconnector && !settings.catalog.contains_key(service) {
                let skill = &runtime.skills[service];
                root.push(Skill::new(service, &skill.description, &tools[service]));
            }
            if runtime.built_in_workspace {
                let skill = &runtime.skills[workspace];
                root.push(Skill::new(workspace, &skill.description, &tools[workspace]));
            }
            if runtime.built_in_openui {
                root.push(Skill::built_in(
                    openui,
                    &runtime.skills[openui].description,
                    crate::chat_ui::OPENUI_INSTRUCTIONS,
                    &tools[openui],
                ));
            }
            let child: Vec<_> = root
                .iter()
                .copied()
                .filter(|s| s.name() != "agents")
                .collect();
            (settings, (root, child))
        })
        .collect();
    while !stop.is_cancelled() {
        let scheduler = WorkspaceStore::open(&runtime.state_directory)?;
        let result = scheduler
            .run_admitted_agents(
                runtime.max_concurrent,
                stop,
                |run| {
                    tracing::info!(agent_id = %run.agent_id, run_id = %run.run_id,
                        parent_agent_id = run.parent_agent_id.map(tracing::field::display),
                        chat_id = %run.chat_id, "dispatching ready run");
                    let settings = run.settings.as_deref()?;
                    let profile = runtime.profiles.get(settings)?;
                    let provider = match run.model_override.as_deref() {
                        Some(model) => runtime.chat_models.get(model)?.as_ref(),
                        None => profile.provider.as_ref(),
                    };
                    let (root, child) = shared_skills.get(settings)?;
                    Some(
                        ScheduledRunConfig::new(
                            provider,
                            if run.parent_agent_id.is_some() {
                                child
                            } else {
                                root
                            },
                            profile.options.clone(),
                        )
                        .with_model_updates(replies.publish(run.run_id)),
                    )
                },
                |_, _| {},
            )
            .await;
        let (run, error) = match result {
            Ok(()) => return Ok(()),
            Err(SchedulerError::Resume { run, source }) => (run, source.to_string()),
            Err(SchedulerError::MissingAgent(run)) => {
                let message = format!("no agent configuration for run {}", run.run_key);
                (run, message)
            }
            Err(error) => return Err(error.into()),
        };
        tracing::warn!(
            agent_id = %run.agent_id,
            run_id = %run.run_id,
            chat_id = %run.chat_id,
            run_key = run.run_key.as_str(),
            "run execution failed"
        );
        fail_run(&runtime.state_directory, &run, error)?;
    }
    Ok(())
}

fn fail_run(state: &Path, run: &ScheduledRun, error: String) -> Result<(), DaemonError> {
    let mut store = WorkspaceStore::open(state)?;
    store
        .open_journal(run.chat_id, &run.run_key)?
        .record_failure(error)?;
    Ok(())
}
