# Wakefold workspace storage

`WorkspaceStore` owns runtime state and conversation history.
Internally, `RuntimeStore` checks whether a run can advance and
`ConversationStore` appends and reads its ordered events. Both use the same
SQLite transaction when a run advances.

The daemon uses one reader per scheduler and one writer per workspace.
The reader limits the number of queued agent requests. The scheduler can
submit its next scan even when every agent slot is occupied.
One execution owner holds `daemon.lock` for the workspace. The daemon and
SDK schedulers use the same lock and allow one active scheduler per workspace.
The scheduler tracks active agents in memory. Direct SDK runs in one process
can also share the workspace lock and claim different agents in memory.
Accepted scheduled writes retain execution ownership until completion.
A suspended agent releases its driver.

Opening the database, reading history and delivering a durable result do not
require execution ownership. Update all SDK executors before sharing a
workspace with this build. Older SDKs used per-agent locks and do not
participate in the workspace lock.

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
