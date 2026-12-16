-- Progress of the product transcript exporter, independent of SSE delivery.
CREATE TABLE kernel_transcript_export_checkpoint (
    turn_id TEXT PRIMARY KEY REFERENCES kernel_turn_head (turn_id),
    exported_through INTEGER NOT NULL DEFAULT 0 CHECK (exported_through >= 0),
    pending_through INTEGER NOT NULL CHECK (pending_through >= exported_through)
);

INSERT INTO kernel_transcript_export_checkpoint (turn_id, pending_through)
    SELECT turn_id, last_commit_seq FROM kernel_turn_head;

CREATE INDEX kernel_transcript_export_pending ON kernel_transcript_export_checkpoint (turn_id)
    WHERE pending_through > exported_through;

CREATE TRIGGER kernel_transcript_export_new_turn AFTER INSERT ON kernel_turn_head
BEGIN
    INSERT INTO kernel_transcript_export_checkpoint (turn_id, pending_through)
        VALUES (NEW.turn_id, NEW.last_commit_seq);
END;

CREATE TRIGGER kernel_transcript_export_turn_advanced
    AFTER UPDATE OF last_commit_seq ON kernel_turn_head
BEGIN
    UPDATE kernel_transcript_export_checkpoint
       SET pending_through = NEW.last_commit_seq
     WHERE turn_id = NEW.turn_id;
END;
