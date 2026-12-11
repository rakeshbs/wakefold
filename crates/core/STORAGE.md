# Wakefold workspace storage

`WorkspaceStore` owns runtime state and conversation history.
Internally, `RuntimeStore` checks whether a run can advance and
`ConversationStore` appends and reads its ordered events. Both use the same
SQLite transaction when a run advances.

The daemon uses one reader per scheduler and one writer per workspace.
The reader limits the number of queued agent requests. The scheduler can
submit its next scan even when every agent slot is occupied.
Each active driver retains an agent lock while it runs. A suspended
agent releases that lock and its driver.

## Storage and recovery

`wakefold.sqlite3` holds the complete conversation journal, including large
tool results and transcript compaction checkpoints. Each row in `run_events`
contains the full event as JSON. The same database tracks run status,
pauses, waits, timers, mailbox state and delivery identities.

The writer uses WAL mode with `synchronous=FULL`. Resolving a wait records
the result and makes the run runnable in one transaction. After a restart,
the scheduler can find committed work even if the process exited before
sending a wake notification. A retry cannot resolve the same wait twice.

## Upgrade and backup

Stop the daemon and any other writers before copying the state directory.
Include the database, any WAL files, published artifacts and agent workspaces.

This build uses schema 8. Opening a schema 7 workspace adds an index for
paused runs. If you used the experimental schema 9 build, keep its full
state directory intact and use a pre-experiment backup with this build.
