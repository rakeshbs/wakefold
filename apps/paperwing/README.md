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

## Attach files to a message

Click the paperclip or drop regular files onto the composer. Check the
destination and sizes, add a message and press **Send**. Use the adjacent
library button to reference an existing artifact. Removing a selection
leaves the original file untouched.

Paperwing transfers files of any format to the selected daemon on Send.
The agent receives the original name, relative workspace path, byte count
and inferred MIME type in its initial context. Its tools determine what it
can read or process. A tool that opens a file may send its contents to the
model. Workspace copies follow the same retention rules as other files in
the agent's workspace, including after chat deletion.

Use **Cancel upload** to stop a transfer before submission. Send again
after a disconnect to resume from the daemon's saved offsets. If you closed
the desktop before the send was confirmed, reopen the same chat and check
for the turn first. If needed, reselect the same files in the same order
and enter the original message. The desktop saves only the retry identity.
Use **Discard retry** to start over with changed files. This cannot cancel
an already accepted turn.

The daemon accepts up to 32 files by default. Override any of these limits
in the top-level `attachment_limits` object in `daemon.json` and restart the
daemon. All sizes are in bytes.

```json
{
  "attachment_limits": {
    "max_files": 32,
    "max_file_bytes": 500000000,
    "max_message_bytes": 2000000000
  }
}
```

The daemon checks SHA-256 digests before moving the batch into the root
agent's `attachments/` directory. Each file has its own directory so two
files can share a name. On startup the daemon clears abandoned uploads
after 24 hours of inactivity. Update both the desktop and daemon before
using attachments. Older runtimes cannot replay the new `turn_context`
event in chats that contain attachments.

## Search chats

Choose **Search** or type in **History**. Paperwing checks chat titles
immediately and asks the selected daemon to find matching messages,
attachment names, and the titles and file names of published artifact
revisions. The **Needs attention** and **Completed** filters apply to
both titles and content.

Click a highlighted excerpt to jump to its turn. Click an artifact match
to open the listed revision, even if a newer version exists. **Show more**
continues the search. Switching servers clears the query and results.

Message and file name searches accept up to 256 characters. They ignore
case and treat repeated spaces and line breaks as a single space. Search
uses saved chat messages and file labels. It skips deleted chats, hidden
messages, child-agent conversations, tool logs and file contents. Older
daemons still support title search.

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
