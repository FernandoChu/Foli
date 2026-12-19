ALTER TABLE attachments ADD COLUMN provider TEXT;
ALTER TABLE attachments ADD COLUMN retrieved_at TEXT;
ALTER TABLE attachments ADD COLUMN download_identifier TEXT;

-- A retry replaces the last result. Its token fences off late callbacks from older attempts.
CREATE TABLE downloads (
    item_id TEXT PRIMARY KEY REFERENCES items(id) ON DELETE CASCADE,
    token TEXT NOT NULL UNIQUE,
    state TEXT NOT NULL CHECK(state IN ('queued','running','cancelled','failed','saved','skipped')),
    provider TEXT,
    bytes INTEGER NOT NULL DEFAULT 0,
    attempts TEXT NOT NULL DEFAULT '[]' CHECK(json_valid(attempts)),
    attachment_id TEXT REFERENCES attachments(id) ON DELETE SET NULL,
    updated_at TEXT NOT NULL
);
CREATE INDEX downloads_state ON downloads(state,updated_at);
-- Only the worker holding downloads.lock may create or clean up this staging file.
CREATE TABLE download_stage (
    slot INTEGER PRIMARY KEY CHECK(slot=1),
    uuid TEXT NOT NULL
);
CREATE TRIGGER cancel_trashed_download AFTER UPDATE OF deleted_at ON items
WHEN NEW.deleted_at IS NOT NULL BEGIN
    UPDATE downloads SET state='cancelled' WHERE item_id=NEW.id AND state IN ('queued','running');
END;
