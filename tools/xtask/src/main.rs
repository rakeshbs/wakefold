//! Developer command for building and launching the desktop app.

use std::error::Error;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, ExitStatus, Stdio};

#[cfg(target_os = "macos")]
mod macos;

use serde_json::Value;

fn main() -> Result<ExitCode, Box<dyn Error>> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let build = Command::new(env!("CARGO"))
        .current_dir(&root)
        .args([
            "build",
            "--package",
            "wakefold-daemon",
            "--package",
            "wakefold-desktop",
            "--features",
            "wakefold-daemon/sandbox",
            "--message-format=json-render-diagnostics",
        ])
        .stderr(Stdio::inherit())
        .output()?;
    if !build.status.success() {
        return Ok(exit_code(build.status));
    }

    let messages = std::str::from_utf8(&build.stdout)?;
    let desktop = executable(messages, "wakefold-desktop")
        .ok_or("Cargo did not report the desktop executable")?;
    #[cfg(target_os = "macos")]
    let status = macos::launch(
        &root,
        &desktop,
        &executable(messages, "wakefold").ok_or("Cargo did not report the daemon executable")?,
    )?;
    #[cfg(not(target_os = "macos"))]
    let status = Command::new(desktop).current_dir(root).status()?;
    Ok(exit_code(status))
}

fn executable(messages: &str, name: &str) -> Option<PathBuf> {
    messages
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .filter(|message| {
            message["reason"] == "compiler-artifact" && message["target"]["name"] == name
        })
        .find_map(|message| message["executable"].as_str().map(PathBuf::from))
}

fn exit_code(status: ExitStatus) -> ExitCode {
    status
        .code()
        .and_then(|code| u8::try_from(code).ok())
        .map_or(ExitCode::FAILURE, ExitCode::from)
}
