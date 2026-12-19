-- One batch is one undo step. Its before-images commit with the changed items.
CREATE TABLE undo_log (
    seq INTEGER PRIMARY KEY,
    token TEXT NOT NULL UNIQUE,
    action TEXT NOT NULL,
    created_at TEXT NOT NULL
);
CREATE TABLE undo_records (
    step INTEGER NOT NULL REFERENCES undo_log(seq) ON DELETE CASCADE,
    item_id TEXT NOT NULL,
    expected_revision INTEGER NOT NULL,
    previous TEXT NOT NULL CHECK(json_valid(previous)),
    PRIMARY KEY(step, item_id)
);
CREATE INDEX undo_item ON undo_records(item_id, step);

-- Only the exact stage of a pending export may be cleaned up after a crash.
ALTER TABLE pending_work ADD COLUMN stage_id TEXT;
