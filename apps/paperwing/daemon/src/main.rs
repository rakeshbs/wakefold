//! The local Wakefold daemon.

mod api;
mod chat_ui;
mod config;
#[cfg(feature = "sandbox")]
mod dashboard;
mod discovery;
mod download;
mod files;
mod google_docs;
mod mcp;
mod openconnector;
mod package;
mod preview;
mod private_workspace;
mod remote;
mod replay;
mod reply_stream;
#[cfg(feature = "sandbox")]
mod sandbox;
mod server;
mod titles;
mod web_app;
mod web_search;

#[cfg(test)]
mod tests;

use std::collections::BTreeMap;
use std::error::Error;
use std::path::Path;

use tokio::net::TcpListener;
use wakefold::{AgentId, CancellationToken, OpenAiProvider};

use crate::config::{Config, Runtime};

type DaemonError = Box<dyn Error + Send + Sync>;
/// OpenAI Responses model aliases, ordered by family and release.
const OPENAI_CHAT_MODELS: &[&str] = &[
    "gpt-6.2-sol",
    "gpt-6.1-sol",
    "gpt-6-sol",
    "gpt-6-luna",
    "gpt-5.6-luna",
    "gpt-6.2-astra",
    "gpt-6-astra",
];
const USAGE: &str =
    "Usage: wakefold serve <config.json>\n       wakefold replay <state-directory> <agent-id>";

fn init_logging() -> Result<(), DaemonError> {
    tracing_subscriber::fmt()
        .json()
        .with_max_level(tracing::Level::INFO)
        .with_writer(std::io::stderr)
        .try_init()
}

fn shutdown_signal() -> Result<CancellationToken, DaemonError> {
    let stop = CancellationToken::new();
    let signal_stop = stop.clone();
    #[cfg(unix)]
    let mut terminate = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
    tokio::spawn(async move {
        #[cfg(unix)]
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {},
            _ = terminate.recv() => {},
        }
        #[cfg(not(unix))]
        let _ = tokio::signal::ctrl_c().await;
        signal_stop.cancel();
    });
    Ok(stop)
}

#[tokio::main]
async fn main() -> Result<(), DaemonError> {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    match args.as_slice() {
        [] => println!("{USAGE}"),
        [flag] if flag == "--help" || flag == "-h" => {
            println!("{USAGE}")
        }
        [flag] if flag == "--version" || flag == "-V" => {
            println!("Paperwing Daemon {}", env!("CARGO_PKG_VERSION"));
            println!("Wakefold Runtime {}", wakefold::VERSION);
        }
        [command, state, id] if command == "replay" => {
            let id = id
                .to_str()
                .and_then(|id| id.strip_prefix("agent-").unwrap_or(id).parse::<i64>().ok())
                .filter(|&id| id > 0)
                .ok_or("expected a positive agent ID, such as agent-42")?;
            replay::write(
                Path::new(state),
                AgentId::from(id),
                std::io::stdout().lock(),
            )?;
        }
        [command, executable, data_directory, port] if command == openconnector::SUPERVISE => {
            let port = port.to_str().ok_or("invalid OpenConnector port")?.parse()?;
            openconnector::supervise(executable, Path::new(data_directory), port).await?;
        }
        [command, path] if command == "serve" => {
            init_logging()?;
            let config = Config::load(Path::new(path))?;
            let key = std::env::var("OPENAI_API_KEY")
                .map_err(|_| "set OPENAI_API_KEY before starting the daemon")?;
            let mut skills = BTreeMap::new();
            if let Some(web) = web_search::skill_from_env()? {
                skills.insert("web".into(), web);
            }
            let stop = shutdown_signal()?;
            let mut runtime = Runtime::build(config, skills, |model| {
                Ok(Box::new(OpenAiProvider::new(model, &key)?))
            })
            .await?;
            let selectable = OpenAiProvider::new(&runtime.defaults.model, &key)?;
            for &id in OPENAI_CHAT_MODELS {
                runtime
                    .chat_models
                    .insert(id, std::sync::Arc::new(selectable.for_model(id)));
            }
            let listener = match TcpListener::bind(runtime.bind).await {
                Ok(listener) => listener,
                Err(error) => {
                    runtime.close_tools().await;
                    return Err(error.into());
                }
            };
            let scheme = if runtime.remote.is_some() {
                "https"
            } else {
                "http"
            };
            println!(
                "Wakefold listening on {scheme}://{}",
                listener.local_addr()?
            );
            server::serve(listener, runtime, stop).await?;
        }
        _ => return Err(USAGE.into()),
    }
    Ok(())
}
