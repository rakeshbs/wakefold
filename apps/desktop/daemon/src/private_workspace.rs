//! Daemon-owned files live beside the command-visible agents tree.

use std::{
    io,
    path::{Path, PathBuf},
};

use cap_fs_ext::DirExt as _;
use cap_std::fs::Dir;
use wakefold::{ChatId, RunWorkspace};

use crate::files;

pub(crate) const ROOT: &str = ".wakefold";
pub(crate) fn relative(id: i64) -> PathBuf {
    Path::new(ROOT).join(id.to_string())
}

pub(crate) fn open(workspace: &RunWorkspace) -> io::Result<Dir> {
    let chat = Dir::open_ambient_dir(workspace.chat_root(), cap_std::ambient_authority())?;
    agent_dir(&chat, &workspace.agent_id().to_string())
}

fn agent_dir(chat: &Dir, id: &str) -> io::Result<Dir> {
    files::ensure_dir(chat, ROOT)?;
    let root = chat.open_dir_nofollow(ROOT)?;
    files::ensure_dir(&root, id)?;
    root.open_dir_nofollow(id)
}

fn legacy_directory(name: &str) -> bool {
    matches!(
        name,
        ".wakefold-dashboards"
            | ".wakefold-file-operations"
            | ".wakefold-packages"
            | ".wakefold-previews"
    ) || name
        .strip_prefix(".wakefold-pdf-")
        .is_some_and(files::valid_key)
}

// Older tool receipts may still refer to a rendered file at its former location.
pub(crate) fn rendered_path(path: &Path) -> PathBuf {
    let mut parts = path.iter();
    if parts.next() == Some("agents".as_ref())
        && let (Some(id), Some(folder)) = (parts.next(), parts.next())
        && id
            .to_str()
            .and_then(|id| id.parse::<i64>().ok())
            .is_some_and(|id| id > 0)
        && folder.to_str().is_some_and(legacy_directory)
    {
        return Path::new(ROOT).join(id).join(folder).join(parts.as_path());
    }
    path.into()
}

pub(crate) fn migrate(state: &Path) -> io::Result<()> {
    // Run once under the daemon state lock. Future command-created entries can never be imported.
    let marker = state.join("private-workspaces-v1");
    if marker.try_exists()? {
        return Ok(());
    }
    let roots = state.join("workspaces");
    if roots.try_exists()? {
        let roots = Dir::open_ambient_dir(roots, cap_std::ambient_authority())?;
        for entry in roots.entries()? {
            let entry = entry?;
            let name = entry.file_name();
            if !entry.file_type()?.is_dir()
                || name
                    .to_str()
                    .and_then(|n| n.parse::<ChatId>().ok())
                    .is_none()
            {
                continue;
            }
            let chat = roots.open_dir_nofollow(name)?;
            if !chat.try_exists("agents")? {
                continue;
            }
            let agents = chat.open_dir_nofollow("agents")?;
            for entry in agents.entries()? {
                let entry = entry?;
                let Ok(id) = entry.file_name().into_string() else {
                    continue;
                };
                if !entry.file_type()?.is_dir() || !id.parse::<i64>().is_ok_and(|i| i > 0) {
                    continue;
                }
                let agent = agents.open_dir_nofollow(&id)?;
                for file in agent.entries()? {
                    let file = file?;
                    let name = file.file_name();
                    if file.file_type()?.is_dir() && name.to_str().is_some_and(legacy_directory) {
                        let destination = agent_dir(&chat, &id)?;
                        if destination.try_exists(&name)? {
                            return Err(io::Error::new(
                                io::ErrorKind::AlreadyExists,
                                "conflicting legacy agent metadata",
                            ));
                        }
                        agent.rename(&name, &destination, &name)?;
                    }
                }
            }
        }
    }
    std::fs::File::create_new(marker)?.sync_all()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn moves_old_records_once_and_preserves_visible_files() -> io::Result<()> {
        let state = tempfile::tempdir()?;
        let chat = state
            .path()
            .join("workspaces")
            .join(ChatId::new_v4().to_string());
        let agent = chat.join("agents/5");
        let legacy = Path::new("agents/5/.wakefold-dashboards");
        fs::create_dir_all(chat.join(legacy))?;
        fs::write(chat.join(legacy).join("saved"), "checkpoint")?;
        fs::write(agent.join("input.json"), "[]")?;
        migrate(state.path())?;
        assert_eq!(
            fs::read(chat.join(rendered_path(&legacy.join("saved"))))?,
            b"checkpoint"
        );
        assert_eq!(fs::read(agent.join("input.json"))?, b"[]");
        assert!(!chat.join(legacy).exists());
        fs::create_dir(chat.join(legacy))?;
        fs::write(chat.join(legacy).join("saved"), "user file")?;
        migrate(state.path())?;
        assert_eq!(
            fs::read(chat.join(rendered_path(&legacy.join("saved"))))?,
            b"checkpoint"
        );
        Ok(())
    }
}
