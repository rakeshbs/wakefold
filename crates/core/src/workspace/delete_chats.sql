-- Retain retired identities so stale clients cannot recreate a deleted conversation
-- or use an old run ID to access a later conversation.
CREATE TABLE deleted_chats (
    chat_id       BLOB PRIMARY KEY CHECK (length(chat_id) = 16),
    last_identity INTEGER NOT NULL
) STRICT, WITHOUT ROWID;

CREATE INDEX deleted_chat_identities ON deleted_chats(last_identity);

DROP TRIGGER run_events_no_delete;
CREATE TRIGGER run_events_no_delete BEFORE DELETE ON run_events
    WHEN NOT EXISTS (
        SELECT 1 FROM agent_runs r JOIN deleted_chats d USING(chat_id) WHERE r.run_id=OLD.run_id
    )
    BEGIN SELECT RAISE(ABORT, 'run events are append-only'); END;
