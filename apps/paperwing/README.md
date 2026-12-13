# Paperwing

Paperwing is a native desktop app that talks to a local or remote daemon
over HTTP and WebSockets. The desktop app and daemon ship together and
can use a different version number from the Wakefold runtime.

## Run locally

Run `cargo desktop --locked` from the repository root with the Rust version
in [`.tool-versions`](../../.tool-versions). The launcher builds both
executables with daemon sandbox support and opens the app. On macOS the
development bundle is `target/debug/Paperwing.app`.

Select **This Mac** on macOS or **This computer** elsewhere to use the
local daemon. Paperwing connects to the existing service on
`127.0.0.1:8700` or starts one with the configured provider key. A saved
remote profile reconnects to that server instead. Rebuilding the app
leaves an already running daemon in place.

To check the built versions without starting a session, run
`target/debug/wakefold-desktop --version` and `target/debug/wakefold --version`.
The daemon prints the Paperwing version first and the linked Wakefold
runtime version second. Version numbers identify builds. Clients continue
to use the daemon's API and capabilities to determine compatibility.

## Where changes belong

- [UI](ui) handles rendering, interaction, connection settings and local
  startup. It reaches the runtime through the daemon.
- [Daemon](daemon) links Wakefold. It owns the API, prompts, tool
  registration, integrations, sandbox defaults and presentation decisions.
  For example, it requests up to 96 characters of a chat's first visible
  prompt for a missing title and prioritizes approvals over choices.
- [Shared chat types](chat-ui) define the wire formats used by both.
- [Wakefold](../../crates/core) handles execution, persistence, waits,
  recovery and artifact revisions. Keep product prompts and UI-specific
  interpretations of runtime events in Paperwing.

## Verification

From the repository root, use Python 3.11 or newer for the workspace
checker. It checks manifest inheritance, synchronized versions and local
dependency declarations, including optional, build and test dependencies.

```sh
python3 tools/check_workspace.py
cargo fmt --all -- --check
cargo test --locked -p wakefold -p wakefold-macros --all-features
cargo test --locked -p wakefold-chat-ui -p wakefold-daemon --all-features
cargo test --locked -p wakefold-desktop
cargo test --locked -p wakefold-xtask
python3 apps/paperwing/ui/tests/remote.py
```

The remote tests use temporary profiles and separate local daemon
processes. They exercise reconnection, approvals, choices and artifact
revisions across restarts.

See the [Paperwing release process](CHANGELOG.md#release-process) and the
[Wakefold release process](../../CHANGELOG.md#release-process) for the
two version groups, lockfile checks and tag names.
