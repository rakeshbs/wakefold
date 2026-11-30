//! Launch the development app through macOS Launch Services.

use std::fs;
use std::io;
use std::path::Path;
use std::process::{Command, ExitStatus};

pub(crate) fn launch(root: &Path, desktop: &Path, daemon: &Path) -> io::Result<ExitStatus> {
    let output = desktop.parent().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "Missing desktop build directory",
        )
    })?;
    let bundle = output.join("Wakefold.app");
    let contents = bundle.join("Contents");
    let executables = contents.join("MacOS");
    fs::create_dir_all(&executables)?;

    // Replace directory entries so a relaunch can use the new binaries while a previous instance is open.
    let staging = tempfile::tempdir_in(output)?;
    for (source, name) in [(desktop, "wakefold-desktop"), (daemon, "wakefold")] {
        let staged = staging.path().join(name);
        fs::hard_link(source, &staged)?;
        fs::rename(staged, executables.join(name))?;
    }
    let plist = staging.path().join("Info.plist");
    fs::write(&plist, include_bytes!("Wakefold.plist"))?;
    fs::rename(plist, contents.join("Info.plist"))?;

    Command::new("/usr/bin/open")
        .current_dir(root)
        .args(["-n", "-W"])
        .arg(bundle)
        .status()
}
