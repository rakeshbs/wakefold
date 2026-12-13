//! Launch the development app through macOS Launch Services.

use std::fs;
use std::io;
use std::path::Path;
use std::process::{Command, ExitStatus};

fn bundle_plist(root: &Path) -> io::Result<String> {
    let output = Command::new(env!("CARGO"))
        .current_dir(root)
        .args(["metadata", "--locked", "--no-deps", "--format-version", "1"])
        .output()?;
    if !output.status.success() {
        return Err(io::Error::other(
            String::from_utf8_lossy(&output.stderr).into_owned(),
        ));
    }
    render_plist(&serde_json::from_slice(&output.stdout)?)
}

fn render_plist(metadata: &serde_json::Value) -> io::Result<String> {
    let version = metadata["packages"]
        .as_array()
        .and_then(|packages| packages.iter().find(|p| p["name"] == "wakefold-desktop"))
        .and_then(|package| package["version"].as_str())
        .ok_or_else(|| io::Error::other("Missing Paperwing UI version in Cargo metadata"))?;
    // Both bundle keys use the numeric portion of the package version.
    let numeric = version
        .split_once(['-', '+'])
        .map_or(version, |(base, _)| base);
    Ok(include_str!("Paperwing.plist").replace("@PAPERWING_VERSION@", numeric))
}

#[test]
fn bundle_version_comes_from_the_ui() {
    let metadata = serde_json::json!({"packages": [
        {"name":"wakefold", "version":"0.9.0"},
        {"name":"wakefold-desktop", "version":"1.2.3-beta.1+dev"}
    ]});
    let plist = render_plist(&metadata).unwrap();
    for key in ["CFBundleShortVersionString", "CFBundleVersion"] {
        let tag = format!("<key>{key}</key>");
        let (_, value) = plist.split_once(&tag).unwrap();
        assert!(value.trim_start().starts_with("<string>1.2.3</string>"));
    }
}

pub(crate) fn launch(root: &Path, desktop: &Path, daemon: &Path) -> io::Result<ExitStatus> {
    let info = bundle_plist(root)?;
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
    fs::write(&plist, info)?;
    fs::rename(plist, contents.join("Info.plist"))?;

    Command::new("/usr/bin/open")
        .current_dir(root)
        .args(["-n", "-W"])
        .arg(bundle)
        .status()
}
