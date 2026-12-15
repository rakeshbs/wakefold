# Paperwing roadmap

**Goal** — Turn a useful chat into work that Paperwing can repeat while the
desktop app is closed. Users should be able to see what changed, check the
source, and decide when an agent needs permission to continue.

**First workflow** — Attach a CSV of support tickets and ask which issues
are recurring. Find the answer again by searching for an issue. Later,
connect the team's sheet, refresh the report every Monday, and open Home
to see which issues increased.

The milestones below are in proposed delivery order. Each has a demo to
run before marking it complete. Dates and release numbers are open.

**What depends on what** — A report should be useful on demand before it
runs unattended. Scheduling and the inbox then support dashboard refreshes
and the Raspberry Pi trial. Both can start independently of project memory.
Reusable agents build on the instructions and permissions saved in projects.

## Now

### 1. Attach files and find past work

- [x] **Attach files of any format.** Select or drop several files, review
  sizes and destination, and remove files before sending. Upload in chunks
  with progress and cancellation. Give the agent [workspace file metadata](README.md#attach-files-to-a-message).
- [x] **Recover interrupted sends.** Keep the draft on failure, resume from
  confirmed offsets, verify SHA-256 and bind retries to one turn. Require
  a new request for changed files. See the [restart test](daemon/src/tests/attachments.rs).
- [x] **[Search beyond titles](README.md#search-chats).** Search visible
  prompts, replies, attachment names and artifact names on the selected
  server. Open a highlighted snippet to jump to its turn or revision.
  Exclude deleted chats.

**Demo** — Drop a CSV into a remote chat and ask for a breakdown by issue.
Disconnect after the server accepts the send, then retry. Verify one
attachment and one answer. Restart Paperwing and search for a phrase that
appears only in the reply. Open the matching turn, then switch servers and
verify the result disappears.

### 2. Schedule tasks and review results

A [scheduled prompt](README.md#schedule-a-private-report) can read one
connected source and produce a private report. The selected daemon owns
the schedule and must be running to execute it. The desktop can be closed.

- [x] [Set up and manage schedules in chat](README.md#from-chat). Preview
  changes and approve them before they take effect.
- [x] Offer **Run once**, **Daily** and **Weekly**. Show the time zone,
  next run, server, source and allowed tools before saving. Support a
  manual run, pause, resume and cancellation of future runs.
- [x] Keep run history with a link to each result. Give each occurrence
  a stable run key so a restart cannot queue the same turn twice. Prevent
  overlapping runs of the same schedule, including during approval.
- [x] Extend **Needs you** into an inbox for approvals, choices, failures
  and completed reports. Offer desktop notifications when connected and
  catch up in the inbox on reconnect. Recheck tool access on every run.

**Default** — After downtime, run only the most recent missed
report and list the skipped dates. This avoids a burst of stale reports.

**Demo** — Close the desktop before a weekly run. Restart the daemon with
an approval pending. Reconnect, resolve it once and open one report for
that occurrence. Pause the schedule and verify no run starts at the next
scheduled time.

The [daemon tests](daemon/src/tests/scheduler.rs) cover an automatic
weekly run and restart during approval. The [desktop workflow](ui/src/servers/workflow_test.rs)
creates a schedule, pauses and resumes it, approves a manual run in the
inbox, opens the report and cancels future runs over TLS.

## Next

### 3. Share context within a project

- [x] [Group chats, files, artifacts and schedules](README.md#projects-and-shared-memory)
  on one server. Share project instructions and user-selected facts.
  Let users limit each project to a subset of their connected tools.
- [x] Show which sources a chat or schedule can use. Let the user inspect,
  edit and forget saved facts from the desktop or chat. Keep unrelated
  projects isolated in the agent's context.

**Demo** — Save the team's definition of a reopened ticket. A new chat and
the Monday report both use it. A different project cannot retrieve it.
Forget the definition and verify it leaves future prompts.

### 4. Refresh dashboards on Home

- [x] Create a [live dashboard](README.md#live-dashboards) in chat with
  one connected read and an agent-generated Python refresh script.
  Refresh from Home or chat, show freshness and the source chat, browse
  older revisions and keep the last good snapshot visible on failure.
- [x] [Schedule refreshes](README.md#schedule-dashboard-refreshes) from
  Home or chat. Support minute intervals, one-time, daily and weekly runs,
  pause, resume, removal and a single catch-up after downtime.
- [x] [Pin a dashboard](README.md#pin-a-dashboard-revision) to follow
  successful refreshes or stay on a fixed revision. Keep both views on
  Home for comparison.
- [x] [Show changes since the previous refresh](README.md#dashboard-changes-and-alerts),
  link to the source run and send user-defined threshold alerts to the inbox.

**Demo** — Pin the ticket dashboard and set an alert above the current
ticket count. Add enough tickets to cross the threshold and refresh. Check
the increase on Home, then open the triggering revision from the inbox.
Revoke access and refresh again. Home should show the last good total
and explain the failure.

## Later

### 5. Save agents and reuse workflows

- [ ] Save a working project setup as a named agent with instructions,
  skills, tool grants and a token budget. Preview access before reuse.
- [ ] Let a researcher hand evidence to a reviewer. Show each agent's
  findings, usage and pending decisions in the existing activity view.

**Demo** — Run the same review manually and on a schedule. Remove a tool
grant between runs and verify neither agent can use it on the second run.

### 6. Keep Paperwing running on a Raspberry Pi

- [ ] Run the daemon at boot and verify scheduled work across power and
  network interruptions. Show device availability and low storage warnings.
- [ ] Let the separate voice assistant request a report or read a summary.
  Keep the underlying history and approval controls available in Paperwing.

**Demo** — With the laptop asleep, reboot the Pi before a scheduled report.
Ask for the result by voice, then reconnect from the desktop and open the
same report. Device testing can start as soon as scheduling works.

## Backlog

Revisit these after the first two demos, based on where users lose time.

- **Input and navigation** — Pasted images, PDF attachments, dictation,
  a command palette, document content search and conversation export.
- **Review and recovery** — Compare revisions side by side, restore a copy
  as a new revision, branch a chat and compare answers from different models.
- **Creation** — Editable spreadsheets, slides, diagrams, simulations,
  reports with citations and task boards.
- **Monitoring** — Watch for source changes between scheduled runs,
  pin individual dashboard widgets and show estimated cost alongside usage.
