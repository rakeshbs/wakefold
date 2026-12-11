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

`wakefold.sqlite3` holds event order, run status, pauses, waits, timers, mailbox state
and delivery identities. Wait definitions remain inline. Wakefold also keeps
ordinary events of up to 16 KiB of serialized JSON inline. Larger events and
all transcript compaction checkpoints go in
`conversation-files/<sha256>.json` under the state directory. Identical
serialized events share a file. The SQLite row keeps the event kind, digest
and fields needed for chat previews and activity.

The writer syncs the file before committing its reference with the state
transition. On Unix it also syncs the containing directories. If the process
exits before that commit, the old state still applies and the file may be
unreferenced. A writable open can reclaim unused files when no other store or
replay holds the shared `conversation.lock`. This protects readers of older
snapshots after chat deletion. Readers verify the digest and report missing
or damaged content as a storage error.

## Upgrade and backup

1. Stop the daemon and any other writers. Copy the entire state directory,
   including the database, any WAL files, `conversation-files/`, artifacts
   and agent workspaces. A database-only backup can lose conversation content.
2. Start the new version against the original directory. Schema 9 reads
   existing inline events without rewriting them. New events use the rules
   above.
3. To roll back, stop all writers and restore the complete pre-upgrade backup
   with the matching older binary. Keep newer state separately if you need
   to retain activity since the upgrade.
