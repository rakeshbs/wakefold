//! Daemon lifecycle and scheduler integration.

use std::collections::BTreeMap;
use std::sync::Arc;
use tokio::net::TcpListener;
use wakefold::{CancellationToken, ScheduledTaskConfig, SharedSkill, WorkspaceStore};

use crate::config::Runtime;
use crate::reply_stream::ReplyStreams;
use crate::{DaemonError, api};

struct ProfileSkills {
    root: Arc<[SharedSkill]>,
    child: Arc<[SharedSkill]>,
}

pub(crate) async fn serve(
    listener: TcpListener,
    mut runtime: Runtime,
    stop: CancellationToken,
) -> Result<(), DaemonError> {
    let result = serve_runtime(listener, &mut runtime, stop).await;
    runtime.close_tools().await;
    // All producers have stopped. Drain accepted writes and close SQLite while
    // the runtime still owns daemon.lock, including after a serving error.
    let closed = runtime.writer.shutdown().await;
    result?;
    closed?;
    Ok(())
}

async fn serve_runtime(
    listener: TcpListener,
    runtime: &mut Runtime,
    stop: CancellationToken,
) -> Result<(), DaemonError> {
    if runtime.remote.is_none() && !listener.local_addr()?.ip().is_loopback() {
        return Err("daemon listener must be loopback".into());
    }
    tracing::info!(address = %listener.local_addr()?, "daemon started");
    let remote = runtime.remote.take();
    let replies = ReplyStreams::default();
    let app = api::router(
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
            crate::titles::run(
                &runtime.state_directory,
                &runtime.writer,
                profile.provider.as_ref(),
                &stop,
            )
            .await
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
                        return Some(
                            SharedSkill::new(name, description, Vec::new())
                                .with_instructions(instructions),
                        );
                    }
                    runtime
                        .skills
                        .get(name)
                        .map(|skill| skill.clone().with_description(description))
                })
                .collect();
            let service = crate::api::connections::tools::SKILL;
            if runtime.managed_openconnector && !settings.catalog.contains_key(service) {
                root.push(runtime.skills[service].clone());
            }
            if runtime.built_in_workspace {
                root.push(runtime.skills[workspace].clone());
            }
            if runtime.built_in_openui {
                root.push(
                    runtime.skills[openui]
                        .clone()
                        .with_instructions(crate::chat_ui::OPENUI_INSTRUCTIONS)
                        .built_in(),
                );
            }
            let child: Vec<_> = root
                .iter()
                .filter(|s| s.name() != "agents")
                .cloned()
                .collect();
            (
                settings,
                ProfileSkills {
                    root: root.into(),
                    child: child.into(),
                },
            )
        })
        .collect();
    WorkspaceStore::open_read_only(&runtime.state_directory)?
        .run_admitted_agent_tasks(
            runtime.max_concurrent,
            stop,
            |run| {
                tracing::info!(agent_id = %run.agent_id, run_id = %run.run_id,
                    parent_agent_id = run.parent_agent_id.map(tracing::field::display),
                    chat_id = %run.chat_id, "dispatching ready run");
                let settings = run.settings.as_deref()?;
                let profile = runtime.profiles.get(settings)?;
                let provider = match run.model_override.as_deref() {
                    Some(model) => runtime.chat_models.get(model)?.clone(),
                    None => profile.provider.clone(),
                };
                let skills = shared_skills.get(settings)?;
                let skills = if run.parent_agent_id.is_some() {
                    &skills.child
                } else {
                    &skills.root
                };
                Some(
                    ScheduledTaskConfig::new(provider, skills.clone(), profile.options.clone())
                        .with_model_updates(replies.publish(run.run_id)),
                )
            },
            |_, _| {},
        )
        .await?;
    Ok(())
}
