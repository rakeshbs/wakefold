//! Freeze an agent's static site as a bounded archive of regular files.

use std::io::{Cursor, Seek, Write};

use cap_fs_ext::DirExt as _;
use cap_std::fs::Dir;
use zip::{ZipWriter, write::SimpleFileOptions};

use crate::{DaemonError, files};

pub(crate) const FILENAME: &str = "webapp.wakefold.zip";
pub(crate) const MAX_BYTES: usize = 32 * 1024 * 1024;
const MAX_CONTENT_BYTES: usize = 30 * 1024 * 1024;
const MAX_ENTRIES: usize = 1024;
const MAX_LEVELS: usize = 16;

pub(crate) fn draft(agent: &Dir, directory: &str) -> Result<Vec<u8>, DaemonError> {
    let mut output = Cursor::new(Vec::new());
    write(&mut output, agent, directory, None)?;
    Ok(output.into_inner())
}

pub(crate) fn write(
    output: impl Write + Seek,
    agent: &Dir,
    directory: &str,
    source_directory: Option<&str>,
) -> Result<(), DaemonError> {
    let site = files::open_directory(agent, directory)?;
    let index = files::read_limited(&site, "index.html", crate::package::LIMIT)?;
    if std::str::from_utf8(&index)?.trim().is_empty() {
        return Err("The app needs a nonempty UTF-8 index.html".into());
    }
    let mut archive = Archive {
        zip: ZipWriter::new(output),
        remaining: MAX_CONTENT_BYTES,
        entries: 0,
    };
    archive.walk(&site, "", None, 0)?;
    if let Some(path) = source_directory.filter(|path| *path != directory) {
        let source = files::open_directory(agent, path)?;
        let built = directory
            .strip_prefix(path)
            .and_then(|p| p.strip_prefix('/'));
        archive.walk(&source, "source/", built, 0)?;
    }
    archive.zip.finish()?;
    Ok(())
}

struct Archive<W: Write + Seek> {
    zip: ZipWriter<W>,
    remaining: usize,
    entries: usize,
}

impl<W: Write + Seek> Archive<W> {
    fn walk(
        &mut self,
        directory: &Dir,
        prefix: &str,
        skip: Option<&str>,
        depth: usize,
    ) -> Result<(), DaemonError> {
        if depth >= MAX_LEVELS {
            return Err("App directory is nested too deeply".into());
        }
        // Stable ordering keeps the preview revision unchanged for identical output.
        let mut entries = Vec::new();
        for entry in directory.entries()? {
            self.entries += 1;
            if self.entries > MAX_ENTRIES {
                return Err("App directory has too many entries".into());
            }
            let entry = entry?;
            let name = entry
                .file_name()
                .into_string()
                .map_err(|_| "Use UTF-8 app filenames")?;
            if name.starts_with('.') || name == "node_modules" || skip == Some(&name) {
                continue;
            }
            if name.len() > 120
                || name.ends_with(['.', ' '])
                || name.contains(['\\', ':', '%', '?', '#'])
                || name.chars().any(char::is_control)
            {
                return Err("Unsupported filename in app directory".into());
            }
            if prefix.is_empty() && name.eq_ignore_ascii_case("source") {
                return Err("The name source is reserved for the project's editable files".into());
            }
            entries.push((name, entry.file_type()?));
        }
        entries.sort_unstable_by(|(a, _), (b, _)| a.cmp(b));
        for (name, kind) in entries {
            let path = format!("{prefix}{name}");
            if path.len() > 512 {
                return Err("A path in the app directory is too long".into());
            }
            if kind.is_dir() {
                let nested_skip = skip.and_then(|p| p.strip_prefix(&name)?.strip_prefix('/'));
                self.walk(
                    &directory.open_dir_nofollow(&name)?,
                    &format!("{path}/"),
                    nested_skip,
                    depth + 1,
                )?;
            } else if kind.is_file() {
                let data = files::read_limited(directory, &name, self.remaining)?;
                self.remaining -= data.len();
                self.zip.start_file(
                    path,
                    SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored),
                )?;
                self.zip.write_all(&data)?;
            } else {
                return Err(
                    "App directories can contain only regular files and directories".into(),
                );
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use zip::ZipArchive;

    #[test]
    fn published_site_keeps_build_and_source_in_the_same_archive() -> Result<(), DaemonError> {
        let temp = tempfile::tempdir()?;
        let root = Dir::open_ambient_dir(temp.path(), cap_std::ambient_authority())?;
        root.create_dir_all("project/dist/assets")?;
        root.create_dir_all("project/node_modules")?;
        root.write(
            "project/dist/index.html",
            "<script src='./assets/app.js'></script>",
        )?;
        root.write("project/dist/assets/app.js", "console.log('Task tracker')")?;
        root.write("project/App.svelte", "<h1>Task tracker</h1>")?;
        root.write("project/.env", "private")?;
        root.write("project/node_modules/generated.txt", "generated")?;
        let mut bytes = Cursor::new(Vec::new());
        write(&mut bytes, &root, "project/dist", Some("project"))?;
        let archive = ZipArchive::new(bytes)?;
        let names: Vec<_> = archive.file_names().collect::<Result<_, _>>()?;
        assert_eq!(names.len(), 3);
        for path in ["index.html", "assets/app.js", "source/App.svelte"] {
            assert!(names.iter().any(|name| name == path));
        }
        Ok(())
    }
}
