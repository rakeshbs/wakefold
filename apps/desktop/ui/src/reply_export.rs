//! Save a visual from a reply using the native file picker.
use gpui::{App, PromptButton, PromptLevel, Window};
use std::io::{self, Write};
use std::path::Path;

pub(crate) fn save(name: &str, bytes: Vec<u8>, window: &Window, app: &mut App) {
    let directory = dirs::download_dir().unwrap_or_else(std::env::temp_dir);
    let choose = app.prompt_for_new_path(&directory, Some(name));
    let handle = window.window_handle();
    let background = app.background_executor().clone();
    app.spawn(async move |cx| {
        let result = async {
            if let Some(path) = choose.await?? {
                background
                    .spawn(async move { write_file(&path, &bytes) })
                    .await?;
            }
            Ok::<(), anyhow::Error>(())
        }
        .await;
        if let Err(error) = result {
            let _ = handle.update(cx, |_, window, cx| {
                window.prompt(
                    PromptLevel::Warning,
                    "Couldn’t save the file",
                    Some(&error.to_string()),
                    &[PromptButton::new("OK")],
                    cx,
                )
            });
        }
    })
    .detach();
}

fn write_file(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let directory = path
        .parent()
        .filter(|dir| !dir.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let mut file = tempfile::NamedTempFile::new_in(directory)?;
    file.write_all(bytes)?;
    file.as_file().sync_all()?;
    file.persist(path)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exported_bytes_replace_the_file_at_the_chosen_path() -> io::Result<()> {
        let folder = tempfile::tempdir()?;
        let path = folder.path().join("reply.svg");
        write_file(&path, b"<svg/>")?;
        write_file(&path, b"<svg><title>Diagram</title></svg>")?;
        assert_eq!(std::fs::read(path)?, b"<svg><title>Diagram</title></svg>");
        Ok(())
    }
}
