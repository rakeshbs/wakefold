"""Check the release groups of the Cargo workspace using Python 3.11+."""

import json
from pathlib import Path
import subprocess
import tomllib


ROOT = Path(__file__).resolve().parents[1]
WAKEFOLD = {"wakefold", "wakefold-macros"}
PAPERWING = {"wakefold-desktop", "wakefold-daemon", "wakefold-chat-ui"}


def check_versions(packages):
    expected = WAKEFOLD | PAPERWING | {"wakefold-xtask"}
    if packages.keys() != expected:
        raise ValueError(f"Check release group membership for {sorted(expected ^ packages.keys())}")

    for name, package in packages.items():
        with Path(package["manifest_path"]).open("rb") as source:
            manifest = tomllib.load(source)
        version = manifest["package"]["version"]
        if name in WAKEFOLD:
            if version != {"workspace": True}:
                raise ValueError(f"{name} must inherit the Wakefold workspace version")
        elif not isinstance(version, str):
            raise ValueError(f"{name} needs an explicit version independent of Wakefold")

        if name == "wakefold":
            macros = manifest["dependencies"]["wakefold-macros"]
            if macros.get("version") != package["version"]:
                raise ValueError("Update the wakefold-macros dependency with the Wakefold version")

    versions = {name: packages[name]["version"] for name in sorted(PAPERWING)}
    if len(set(versions.values())) != 1:
        raise ValueError(f"Paperwing packages must ship together: {versions}")


def main():
    metadata = json.loads(subprocess.check_output(
        ["cargo", "metadata", "--locked", "--no-deps", "--format-version", "1"], cwd=ROOT
    ))
    packages = {package["name"]: package for package in metadata["packages"]}
    check_versions(packages)
    print("Wakefold", packages["wakefold"]["version"])
    print("Paperwing", packages["wakefold-desktop"]["version"])


if __name__ == "__main__":
    try:
        main()
    except ValueError as error:
        raise SystemExit(str(error)) from error
