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

## Schedule a private report

### From chat

Ask the agent in a normal Paperwing chat on the server that should run the
report. The [schedules skill](daemon/skills/schedules/SKILL.md) can find a
connected source, create reports and manage schedules made in either chat
or the desktop form. Try these requests.

- “Every Monday at 9 AM in Asia/Kolkata, give me three writing prompts.”
- “Show my schedules and the last run of my Monday writing practice.”
- “Pause my Monday writing practice.”

Review the first run, time zone, server, source, tools and prompt in chat.
Choose **Create schedule** to save it or **Decline** to leave things as
they are. Running, pausing, resuming and cancelling also require approval.
New desktop chats use the computer's time zone. Existing chats keep their
original zone, which may be UTC. You can specify another zone in your request.

Each report starts in a fresh chat. Include the relevant source and criteria
in the scheduled prompt. Files attached to the original chat stay there.

### From the Schedules screen

Select a server, then open **Schedules** and choose **New schedule**. Enter
a title and prompt. Choose **Run once**, **Daily** or **Weekly**, then set a
future start date, 24-hour time and IANA time zone such as `Asia/Kolkata`.
The first date sets the weekday for weekly reports. Check the server, next
run, source and allowed tools before choosing **Save schedule**.

**Prompt only** gives the model no external tools. Use **Change** to pick
one granted read action on a connected account or one configured MCP tool.
Paperwing checks access again on each run. A small set of recognized read
actions can run unattended when the daemon permits it. Other actions and
configured MCP tools require approval. Check the tool arguments before
approving. The result opens in its own chat on that server.

The daemon must be running. You can close the desktop. After downtime,
Paperwing runs the latest missed occurrence and lists older dates as skipped
in **Run history**. If a report is still running, paused or waiting for an
approval, the next occurrence is skipped. A repeated local hour runs once.
If a clock change skips a recurring time, the report runs at the next
valid minute.

**Run now** adds a manual report without moving the scheduled time.
**Pause** suspends automatic runs. **Resume** skips dates that passed while
paused. **Cancel future runs** keeps the history and any work in progress.

Open **Schedules → Inbox** to review approvals, choices, failures and
completed reports. **Enable notifications** opts in for this server on
this desktop. Delivery depends on operating system permissions. Reconnect
to catch up in the inbox.

## Projects and shared memory

Drag the right edge of the sidebar to resize it. Paperwing remembers the
width on this desktop. The arrow beside **Projects** shows or hides the
three most recently changed projects on the selected server. Editing a
project or its memory, starting a chat, sending a message, and changing
or running a schedule move the project up the list. Opening a project
leaves its position unchanged. Older servers stored projects in creation
order, which is the starting order after upgrading.

Select **Projects** to browse all projects, search by name or switch
between **Recent** and **A–Z**. Choose **New project**. Give the
project a name, write instructions and optionally add named facts. Use
**Allow** to select individual connected account actions or MCP tools,
then choose **Create project**. New projects start with no connected
tools. Paperwing still applies server grants and approval requirements.

Choose **New chat** from the project. Its header shows the project
name and tool count. Select that button to inspect the instructions,
facts and connected tools. Use the **Chats**, **Files** and **Schedules**
tabs to browse the project. Open a file
to jump to the attachment in its chat or the published artifact revision.
File contents stay in the originating chat. Other chats do not automatically
receive the file or transcript. The sidebar's **New chat** starts a
standalone conversation. Existing conversations stay in their original
scope so an old transcript cannot carry context into another project.

Ask in a project chat, “Remember that a reopened ticket means a customer
replied after closure.” Review the proposed fact and approve it. Ask to
change or forget the fact in chat, or choose **Edit project** and save
your changes. Each new model request uses current project memory.
Forgetting stops Paperwing from supplying the fact as project context.
Earlier messages, tool calls and reports may still contain it.

Use **New schedule** inside the project or ask in a project chat to
schedule a report. Each run receives current project instructions and
facts and can use only its approved report source. Removing access blocks
future reads, including scheduled live dashboard refreshes. The daemon
stores project settings and chat membership in `projects.json` in its
state directory. Anyone with access to that daemon can inspect projects
in the desktop app. Use separate servers for separate trust boundaries.

## Live dashboards

Ask in chat, for example, “Create a live dashboard from the Tickets tab
of this connected Google Sheet. Show open tickets by priority and the
oldest unresolved ticket.” Include the sheet URL and range. Review the
source, query and workspace file paths before choosing **Create dashboard**.

On the selected server, go to **Home → Live dashboards**. Select a title
to open or collapse it. **Refresh now** reads the source once and runs
the saved Python script without a model call. You can also ask for a
refresh in chat and approve it there. **Previous** lets you inspect older
data. **Latest** follows new revisions again. Home checks for new versions
while open. Dashboards start with manual refreshes unless you explicitly
request a schedule.

### Pin a dashboard revision

In **Home → Live dashboards**, choose **Pin latest** to follow successful
refreshes. Choose **Pin r3** to hold the displayed revision, for example
revision 3. Use **Previous** to find an earlier snapshot to pin. You can
keep both types of pin for the same dashboard and switch between them at
the top of Home. A failed refresh leaves the last successful data visible.

Home opens the most recently pinned available view for the selected
server. Pins are local to this desktop. Only the server address, dashboard
ID and revision choice are saved. Use the **×** on a pin to remove it.
Removing a pin leaves the dashboard, history and schedule intact.

### Schedule dashboard refreshes

Open a dashboard on Home and choose **Schedule**. Set an interval in
whole minutes or choose **Run once**, **Daily** or **Weekly**. For calendar
refreshes, enter a future date, time and IANA time zone. The first date
sets the weekday for weekly runs. Check the next refresh and choose
**Save schedule**. **Edit schedule** replaces the current timing and
activates the new schedule.

You can also ask in chat, “Refresh my Tickets dashboard every 15 minutes”
or “Refresh Tickets every Monday at 9 AM Asia/Kolkata.” Check the approval
card before saving. A scheduled refresh runs the dashboard's saved read
and Python script without starting a chat or using model tokens.

The daemon must stay running. The desktop can close. **Refresh now** keeps
the next automatic time unchanged. After downtime the daemon catches up
once, then returns to the original cadence. **Pause** and **Resume** skip
times that passed during the pause. **Remove schedule** stops automatic
refreshes and keeps the dashboard and its history. Every successful refresh
saves a revision, so frequent schedules use more disk space.

### Dashboard changes and alerts

Home compares the displayed revision with the previous successful one,
including when you open a fixed pin. It counts changed top-level fields
and shows before and after values for numbers and array lengths. A change
to a row can change a field without changing the row count. **Source run**
opens the chat run that requested the refresh. Manual refreshes from Home
and scheduled refreshes link to the run that created the dashboard.
Older dashboards may only have a **Source chat** link.

In **Home → Live dashboards**, open a dashboard and choose **Alerts**.
Select a numeric field or array count, choose **above** or **below**, enter
a threshold and choose **Add alert**. You can also ask in chat, “Alert me
when open_tickets on the Tickets dashboard rises above 50.” Review and
approve the rule. A rule uses future successful refreshes, even if you
are looking at a fixed pin. It adds no schedule or extra source reads.

For an **above 50** rule, a move from 50 to 51 sends one alert. A move
from 51 to 52 sends none. The value must return to 50 or lower before
another increase above 50 triggers an alert. Failed refreshes leave the
last successful value in place.

Open **Schedules → Inbox → Dashboard alerts** and choose the revision
button (for example, **Open r5**) to see the snapshot that triggered an
alert. **Dismiss** clears that entry. To stop future alerts, use **Remove**
under **Alerts** on Home. Each dashboard supports 16 rules and keeps the
100 most recent undismissed alerts on the server. **Enable notifications**
also turns on desktop notifications for new alerts while connected.

### Data access and storage

The [dashboard skill](daemon/skills/dashboard/live.md) needs a sandbox
and one eligible connected read. The daemon accepts supported read actions
granted in Connections, such as `googlesheets.get_values`, and configured
MCP tools marked `readOnlyHint`. Actions requiring separate approval on
every read are excluded. An uploaded spreadsheet is a static copy.

The daemon saves the fixed read arguments, HTML, Python and successful
data snapshots under `live-dashboards/` in its state directory, independently
of the source chat and desktop pins. It checks access before each read.
The offline Python process receives up to 4 MiB of source JSON on stdin
and returns one JSON object up to 1 MiB on stdout. It has no chat workspace
or connection credentials. A failed read, Python error or change in top-level
output keys or types leaves the last good revision on Home with an error.
Revoking source access prevents future reads. Existing snapshots remain
available to clients with access to the daemon.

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
processes. They exercise reconnection, approvals, choices, report scheduling
and artifact revisions across restarts.

See the [Paperwing release process](CHANGELOG.md#release-process) and the
[Wakefold release process](../../CHANGELOG.md#release-process) for the
two version groups, lockfile checks and tag names.
