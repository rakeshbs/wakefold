# Wakefold

Wakefold is a Rust library and local daemon for AI agents that can pause and resume across restarts. It records each run in SQLite so you can replay what happened.

Agents can wait for a timer, a message, or human approval. They can delegate work to other agents with their own tool permissions and token budgets, load skills when needed, and call tools from local Model Context Protocol (MCP) servers.

## Remote daemon access

The default listener is HTTP on `127.0.0.1:8700`. To serve a desktop client on
another machine, set the daemon's `bind` to its network address and configure
TLS in the same JSON configuration:

```json
{
  "bind": "192.168.1.40:8700",
  "remote": {
    "certificate_chain": "server-chain.pem",
    "private_key": "server-key.pem",
    "token_file": "desktop-token"
  }
}
```

Paths are relative to the configuration file. Use a certificate valid for the
hostname or IP address the desktop will connect to, signed by a CA the client
trusts. Generate a random token on the server, for example with
`(umask 077 && openssl rand -hex 32 > desktop-token)`. Protect the private key
and token file. Restart the daemon after changing either. Remote mode requires
the same bearer token for every HTTPS request and WSS upgrade. Possession of
the token grants access to that daemon's chats and management API.

## Desktop client

The desktop product lives under `apps/desktop`. The `ui` package builds
`wakefold-desktop` and the `daemon` package builds its companion `wakefold`
executable. The reusable runtime lives in `crates/core`.

Run `cargo desktop` from the repository root to build both executables and
launch the desktop app. On macOS the command opens a development app bundle
through Launch Services so the window receives keyboard input. To build the
executables for installation, run
`cargo build -p wakefold-daemon -p wakefold-desktop` and keep them together.

**This Mac** or **This computer** connects to an existing Wakefold daemon at
`127.0.0.1:8700`, including one started from the command line. If the port is
free, the app starts a background daemon. Closing the app leaves it running.

On its first local start, the app creates `daemon.json` in the Wakefold
configuration directory. On macOS this is `~/Library/Application Support/Wakefold`.
The default state directory is `state` beside the file, and startup output goes
to `daemon.log`. To reuse existing data, place your existing local configuration
at `daemon.json` or symlink it there. A symlink preserves paths relative to the
original configuration. Set `WAKEFOLD_CONFIG_DIR` to use a different directory
for desktop settings and the local configuration.

The daemon inherits `OPENAI_API_KEY` if available. Otherwise the app offers
**Paste key and start** and saves the key in the OS credential store. Attaching
to a running daemon only needs the local connection.

The daemon asks its default model for a short title for each saved chat, one
small request per chat, including chats saved before this feature. Until the
title arrives, or if the title request fails, the chat shows its first visible
request. Set `"chat_titles": false` in the daemon’s JSON configuration to use
the first visible request as the title.

For a remote daemon, choose **Add server**,
enter its name and HTTPS URL, copy its access token, and click **Paste token**
and **Connect and save**. The app saves server names and addresses in
`Wakefold/servers.json` under the OS configuration directory. Tokens go in the
OS credential store (Keychain on macOS). Add the same URL again to replace
its token. For a private CA, you can set `WAKEFOLD_CA_FILE` to its PEM file
when launching the client.

Choose **New chat** and press Return to send. Shift + Return inserts a line break,
and pasting keeps newlines and indentation. Open an existing chat in the sidebar. Each
follow-up goes to the same root agent. **Activity** shows progress and groups of
delegated work while a run is active. It collapses when the run finishes and
can be reopened from history. Each subagent has a name and a colored paper
portrait. Select its card to read the assignment, progress, tool details, and
result in a tab beside the conversation. Choose **Artifacts** for the chat’s live
dashboard drafts and published revisions. Open a draft or a published revision
in its own tab, or click a file under a reply to open that revision directly.
Drag the divider to resize the panel. Each tab keeps its scroll position,
and the message box stays available. The chat follows new replies while you
are near the bottom and lets you scroll back to read earlier turns.

Use the trash button beside a saved chat in the sidebar to delete the whole
conversation and its saved history. The daemon requires its runs to finish
before deletion. Workspace files and downloads stay on disk.

PDF revisions open in a scrollable reader beside the conversation. Zoom or jump to
a page in the reader. Select text with the pen, or drag a box with the area tool,
to insert the artifact, revision and page into the current chat draft.
Markdown, text and raster images also have inline previews. On macOS, supported
office documents show a Quick Look thumbnail. **Open in app** opens
the full document. **Download** saves the selected revision.

A pending tool approval shows the tool name and
arguments, with **Approve once** and **Decline** actions.

The app remembers the last chat and selected child for each server. When it
reconnects, it fetches the saved answers and pending approvals and catches
up on the selected run's events. Expand **Run events** to see up to 200 of
them. Launch with `--preview` to explore the design with sample data.

On macOS, run `python3 apps/desktop/ui/tests/local-daemon-macos.py` with port 8700 free
to exercise first launch, daemon reuse and quitting the native app in temporary profiles.
Run `python3 apps/desktop/ui/tests/remote.py` on macOS or Linux, or
`py -3 apps/desktop/ui/tests/remote.py` on Windows, with the OpenSSL CLI on your
path. The runner starts a separate daemon with temporary TLS credentials and a
deterministic model. The tests replay events after a connection drop, reopen
a chat with two children, restart the daemon during a pending approval, and
send a follow-up to the original root. They also configure a stdio MCP server,
approve a child’s tool call and verify two downloaded CSV revisions after a restart.
The PDF workflow opens a published report, references its second page in a
follow-up, restarts the daemon and opens both revisions in separate reader tabs.

## Managing MCP servers

Choose **MCP servers** to see the selected daemon’s active tools, argument
schemas, and skill grants. To allow changes, set the top-level
`"allow_mcp_configuration": true` in the daemon’s JSON configuration and
restart it. This gives clients with daemon access permission to start
executables as the daemon’s OS user. The default is read-only.

1. Choose **Add MCP server**. Enter the executable and its arguments as
   individual values. Relative paths resolve on the daemon’s machine. The
   environment field takes variable names from that machine.
2. Click **Discover tools**, then **Add to skill** for each tool you want
   agents to use. Choose its skill, local tool name and grant. New mappings
   start with **Require approval**.
3. Choose **Save configuration** and restart the daemon to activate the
   changes. New chats receive the updated catalog. Existing chats retain
   their saved skill catalog and remain subject to the available handlers
   and approval rules.

The API exposes the inventory at `GET /mcp`, discovery at
`POST /mcp/discover`, and edits at `POST /mcp/servers/{name}`. Edits carry
the last configuration the client saw so a stale client cannot overwrite
another client’s settings.

## Web search

Export `BRAVE_API_KEY` in the shell that starts the daemon and restart the
daemon. On macOS, you can then open the desktop app and connect to that
running daemon. A remote daemon reads the key from its own environment.

New chats can load `web` and call `web.search`. The tool returns titles,
source URLs, snippets and available page dates. The default is five results.
Set `defaults.tool_grants["web.search"]` to `"require_approval"` to approve
queries before they are sent to Brave.

Wakefold journals queries and results for replay. Use a Brave plan with
[storage rights](https://brave.com/search/api/#faq) when enabling this skill.

## Interactive replies

In a new desktop chat, try “Compare three forecast scenarios and let me pick one.”
The agent can load the desktop daemon’s `ui` skill. `ui.present` shows a
comparison and updates it in place when the agent reuses its ID. `ui.ask`
displays a choice and waits for the answer. Click an option or focus it with
Tab and press Enter. Wakefold records the selection and resumes the same run.
Reopening the chat restores both the comparison and the selected option.

## Chat workspaces

`POST /chats` creates a chat and returns its `chat_id` UUID. Send that UUID
with `POST /runs` and artifact requests. Clients can also generate a UUID and
use it in their first run request. Wakefold stores the chat's working files in
`workspaces/<chat_id>/agents/<agent_id>/` under the daemon's state directory.
The same IDs reopen the workspace after a restart.

The runtime upgrades its [SQLite schema](crates/core/src/workspace/schema.sql)
in place. If a previous chat has several independent roots, the newest active
root becomes the continuing agent. If all roots have finished, the newest root
becomes the continuing agent. Each earlier root keeps its own journal and workspace.

## Dynamic agents

A daemon can run roots and subagents from one shared configuration. For example:

```json
{
  "state_directory": "state",
  "defaults": {
    "model": "gpt-5.4",
    "instructions": "Use the mailbox to coordinate research.",
    "max_model_turns": 300,
    "token_budget": 1000000,
    "tool_grants": { "artifacts.publish": "require_approval" }
  }
}
```

Send `chat_id`, `run_key`, and `prompt` to `POST /runs`. It returns the stable
root `agent_id` and the request's `run_id`. Send a new `run_key` with the same
`chat_id` to continue the conversation. Retrying the same key and prompt returns
the same IDs. A second request can start after the previous run has ended.

The first request can set an IANA `time_zone` such as `Asia/Kolkata`. It defaults
to UTC. The root keeps its workspace and journal across requests. Wakefold
adds the current date in the chat's time zone to the end of each model
request. The saved journal holds the conversation and its append-only events.

The root loads the `agents` skill and dispatches `agents.spawn`
with a `task`. The result contains the child's `agent_id`. Each child starts
with its own journal and workspace folder. Each agent run has a default budget
of 1,000,000 input and output tokens combined and a limit of 300 model turns.
Each child and each new chat turn gets its own allowance. After a daemon
restart, existing chats and resumed agents use the configured limits. An
in-progress run retains its recorded token usage and model turn count.

Shared defaults expose installed skills on demand. Tools allow execution by
default, and `tool_grants` can require approval for individual tools. Only
roots can load the spawning skill. Agents can load `mailbox` and use:

- `mailbox.send` with `to_agent_id` and a JSON `payload`.
- `mailbox.receive` with optional `from_agent_id`. It waits by default.
  Use `wait: false` to check immediately. An empty check returns `null`.
- `completion_only: true` on a receive to select a child's final answer or
  failure. Progress messages stay available for a later receive.

`GET /chats` lists up to 128 saved chats, newest root first, including empty
chats. Pass the last `root_agent_id` as `before` to read the next page.

`GET /chats/{chat_id}/runs` lists the root's requests and child runs.
Each run includes a display activity timeline with public progress, tool names,
and IDs of newly launched child runs.
`GET /chats/{chat_id}/history?after=<sequence>` reads the root's journal across
requests. `GET /runs/{run_id}/events` streams events for one request over
WebSocket. History and run events use the agent's journal sequence numbers.

Daemon logs show references such as `agent-75` and `run-75`. The HTTP API
uses numeric IDs scoped to the daemon. `wakefold replay` accepts an agent
reference in either form, such as `agent-75` or `75`.

`DELETE /chats/{chat_id}` removes a saved conversation, its runs, and its
artifact catalog entries. It returns `204 No Content`, including on retries,
or `409 Conflict` while a root or child run is unfinished. The deleted chat ID
returns `410 Gone` when a client requests its runs or tries to send a prompt.

`GET /runs/{run_id}/messages` returns up to 128 incoming messages. Pass the last
`arrival_order` as `after` for the next page.

## Artifacts

Agents can load the built-in `artifacts` skill. Set `artifacts.publish` to `require_approval` in the shared tool grants if publication needs approval. The tool publishes an existing file by title and chat-relative `path`. Pass its returned `artifact_id` with a later publication to add a revision.

The same skill provides four file tools scoped to the calling agent's workspace.

- `artifacts.write_file` creates a new UTF-8 file and any missing parent folders.
- `artifacts.read_file` returns text and a file version. Pass `start_line` and
  `end_line` to read an inclusive, one-based range.
- `artifacts.edit_file` applies a unified diff against `base_version`. The
  hunk positions and context must match the file exactly.
- `artifacts.delete_file` removes a single workspace file.

Use an agent-relative `path` for file tools. Use the returned `publish_path`
from a write or edit when calling `artifacts.publish`. Text files can be up
to 4 MiB.

- `GET /chats/{chat_id}/artifact-revisions` lists all revisions with their publishing run IDs.
- `GET /artifacts?chat_id=…` lists each artifact's latest revision.
- `GET /artifacts/{artifact_id}/revisions/{revision}?chat_id=…` downloads that exact revision.

Published copies survive restarts and workspace edits. The run's event stream records the revision it delivered.

### Build and revise a web app

In a new chat, load `webapp` and `artifacts`. Create a directory with an
`index.html` entry point and its CSS, JavaScript, images, or data. Pass that
agent-relative directory to `artifacts.preview` and use relative URLs for
assets and links. Wakefold opens the app in the shared viewer and gives it
its own local preview origin. Use hash-based routing for single-page apps.

On macOS, the viewer keeps browser `localStorage` when you close a preview,
rebuild it, or restart Wakefold. Each live draft has its own storage, and all
published revisions of an artifact share storage with one another. App data
is local to this Mac.

Register a compiled app's output directory with `build_only: true` after
its first successful build. Use `workspace.run_command` with that directory
as `preview_directory` for subsequent builds. A failed build leaves the last
successful preview open, with the error visible in the preview panel.

Pass `directory` to `artifacts.publish` to capture a runnable revision.
Optionally pass `source_directory` to include an editable project under
`source/` in the download. Build output goes at the root of the ZIP, and
Wakefold serves that output in its viewer. The package excludes hidden files
and `node_modules`. Reuse the returned `artifact_id` after a follow-up edit
to keep the revisions together.

The sandbox image includes Node, locked Svelte and Vite dependencies, and
a shadcn-svelte task tracker starter. Rebuild the image to install the starter
at `/usr/local/share/wakefold/web-app/starter`. On Linux with Bubblewrap,
plain apps work with the existing tools. For the starter, provision its
dependencies from the lockfile on the host before launching the guest.
The preview runs frontend code with local assets and browser storage.

### Build an interactive dashboard

In a new chat, load the `dashboard` and `artifacts` skills. Write
`dashboard.html` and a sibling `input.json`. Keep the layout and interactions
in the HTML and fetch the figures from `./input.json`. Open the first working
pair with `artifacts.preview` using `title`, `path` and `input_path`. Later
unified-diff edits and completed workspace commands refresh the open preview.

Agents can write standalone HTML or copy the offline Svelte viewer from
`/wakefold/skills/dashboard/dashboard.html` in the sandbox. Its editable
`wakefold-state` script defines fields, filters and panels. The starter
expects `{"schema_version":1,"rows":[{"category":"Example","value":10}]}`
in the input file. To rebuild the starter's shadcn-svelte components and
LayerChart charts, run `npm ci` and `npm run build` in
`apps/desktop/daemon/dashboard-viewer`, then rebuild the daemon.

Call `artifacts.publish` once with both paths. Each revision contains two
separate files. The desktop viewer opens the HTML with that revision's JSON.
For a data refresh, edit the JSON and publish the pair with its existing
`artifact_id`. The starter also has a file picker for opening a downloaded
view and input together in a browser.

### Create and revise a PDF

In a chat with workspace commands enabled, load the `pdf`, `artifacts` and
`workspace` skills. Write an editable source file with `artifacts.write_file`.
For a Python report, the author can copy `/wakefold/skills/pdf/report.py`,
customize its ReportLab layout and run `python3 report.py`. For a Typst report,
run `typst compile report.typ report.pdf`. Any installed offline compiler that
produces a PDF can use the same publication workflow.

Check the command result and open the generated file with `pypdf.PdfReader`
to verify its page count and text. Publish the PDF with `artifacts.publish`.
To revise it, apply a unified diff to the saved source with `artifacts.edit_file`,
rerun the compiler, and publish using the same `artifact_id`.

The daemon offers the PDF authoring skill when workspace commands are available.
PDF viewing and HTML dashboard authoring also work with workspace commands disabled.

## Per-agent sandboxing

The desktop build includes the **workspace** skill on Linux and Apple silicon.
Load it and call `workspace.run_command` with a guest executable and literal
arguments, for example `{"argv":["nl","-ba","dashboard.html"]}`. The optional
`cwd` resolves inside the sandbox. For a pipeline, pass `["sh","-c","…"]`.
Each call returns `exit_code`, `stdout`, `stderr`, `timed_out` and a truncation
flag for each output stream (32 KiB each). Files persist across commands. Changes
to a registered HTML draft or its JSON input refresh the desktop preview.
Publish a generated file with `artifacts.publish` using its path relative to the
agent folder, for example `{"title":"Visits","path":"visits.tsv"}`.

`cargo desktop` enables the platform backend for the bundled daemon. The host
prerequisites below must be available. Set `"sandbox": null` in `daemon.json`
to disable it or provide a sandbox configuration to override the defaults. For
a standalone daemon build with `--features sandbox` and configure the backend.

On Linux, the `bubblewrap`
backend requires Bubblewrap, Python 3, libseccomp, and a systemd user
session with cgroup v2 memory and process controllers. The guest reads the
host system tools. Install ReportLab and pypdf for the Python PDF workflow,
and the Typst CLI for Typst sources. On Apple silicon
with macOS 26 or later, start Apple's `container` service and build the
guest image. Rebuild the configured image when updating from a previous
version to install ReportLab, pypdf, Typst and fonts:

```sh
container build -t wakefold-sandbox -f apps/desktop/daemon/src/sandbox/Containerfile apps/desktop/daemon/src/sandbox
```

Set the daemon's top-level `sandbox` configuration. Agents can read peer
folders in the same chat by default. An optional `read_peers` entry limits
one agent to the listed peers. An empty list gives that agent access only to
its own folder. This example limits agent 12 to peer 7:

```json
{
  "backend": { "kind": "apple_container", "image": "wakefold-sandbox" },
  "memory_mib": 256,
  "max_processes": 32,
  "read_peers": { "12": [7] },
  "idle_seconds": 30,
  "call_timeout_seconds": 30
}
```

On Linux, use `"backend": { "kind": "bubblewrap" }`. The Apple backend also
accepts an `executable` path and a `vm_memory_mib` cap for the entire chat VM.
The defaults are `container` on PATH and 1024 MiB.

Add a `sandbox_command` tool to a configured skill. Its approval rule goes
in `defaults.tool_grants`. The daemon sends the model's JSON arguments on
stdin and expects one JSON value on stdout. Tool commands run with their
agent's folder as the working directory.

```json
{
  "kind": "sandbox_command",
  "name": "report",
  "description": "Save a note and return its filename",
  "command": "/usr/bin/python3",
  "args": ["-I", "-c", "import json, pathlib, sys; data = json.load(sys.stdin); pathlib.Path('note.txt').write_text(data['text']); print(json.dumps({'filename': 'note.txt'}))"],
  "parameters": {
    "type": "object",
    "properties": { "text": { "type": "string" } },
    "required": ["text"],
    "additionalProperties": false
  }
}
```

Each agent gets the same folder permissions across calls. Its own folder is
writable, and the sandbox mounts its readable peer folders read-only. With
the default shared mount, a running sandbox sees new peer folders as they
appear. The sandbox has no external network. Apple `container` provides the
per-chat VM and Bubblewrap applies the per-agent mounts inside it. Linux runs
Bubblewrap directly. Existing in-process and configured MCP tools run as
trusted host tools.

Run the real backend acceptance test with
`cargo test -p wakefold-daemon --features sandbox workspace_permissions_and_limits_survive_reuse -- --ignored`.
On macOS, set `WAKEFOLD_SANDBOX_TEST_IMAGE` to the guest image tag. Set
`WAKEFOLD_SANDBOX_TEST_CONTAINER` when using a custom CLI path.
