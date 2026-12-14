//! Daemon lifecycle and scheduler integration.

use tokio::net::TcpListener;
use wakefold::{CancellationToken, ScheduledTaskConfig};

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
    let clock = api::schedules::clock(runtime, &stop);
    let (http, scheduler, titles, (), ()) =
        tokio::join!(http, scheduler, titles, sandbox_maintenance, clock);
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
    runtime
        .execution
        .open_scheduler_store()?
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
                let skills = if run.parent_agent_id.is_some() {
                    &profile.child_skills
                } else {
                    &profile.root_skills
                };
                let mut options = profile.options.clone();
                let skills = if run.run_key.starts_with(api::schedules::PREFIX) {
                    let (tools, grants) = runtime.schedules.restrict(
                        &run.run_key,
                        run.chat_id,
                        runtime,
                        settings,
                        skills,
                    );
                    options = options.with_tool_grants(
                        grants.iter().map(|(name, grant)| (name.as_str(), *grant)),
                    );
                    tools
                } else {
                    skills.clone()
                };
                Some(
                    ScheduledTaskConfig::new(provider, skills, options)
                        .with_model_updates(replies.publish(run.run_id)),
                )
            },
            |_, _| {},
        )
        .await?;
    Ok(())
}
