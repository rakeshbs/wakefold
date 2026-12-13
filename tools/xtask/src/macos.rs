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
    let bundle = output.join("Paperwing.app");
    let contents = bundle.join("Contents");
    let executables = contents.join("MacOS");
    let resources = contents.join("Resources");
    fs::create_dir_all(&executables)?;
    fs::create_dir_all(&resources)?;

    // Replace directory entries so a relaunch can use the new binaries while a previous instance is open.
    let staging = tempfile::tempdir_in(output)?;
    for (source, name) in [(desktop, "wakefold-desktop"), (daemon, "wakefold")] {
        let staged = staging.path().join(name);
        fs::hard_link(source, &staged)?;
        fs::rename(staged, executables.join(name))?;
    }
    let icon = staging.path().join("Paperwing.icns");
    fs::write(
        &icon,
        include_bytes!("../../../apps/paperwing/ui/assets/paperwing-dock.icns"),
    )?;
    fs::rename(icon, resources.join("Paperwing.icns"))?;

    let plist = staging.path().join("Info.plist");
    fs::write(&plist, include_bytes!("Paperwing.plist"))?;
    fs::rename(plist, contents.join("Info.plist"))?;

    Command::new("/usr/bin/open")
        .current_dir(root)
        .args(["-n", "-W"])
        .arg(bundle)
        .status()
}
