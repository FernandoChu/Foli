-- Keep raw responses out of normal search, export and JSON item results.
CREATE TABLE import_history (
    seq INTEGER PRIMARY KEY,
    item_id TEXT NOT NULL REFERENCES items(id) ON DELETE CASCADE,
    fetched_at TEXT NOT NULL,
    fingerprint BLOB,
    source TEXT NOT NULL CHECK(json_valid(source)),
    baseline TEXT NOT NULL CHECK(json_valid(baseline))
);
CREATE INDEX import_history_item ON import_history(item_id, seq);
CREATE INDEX import_history_fingerprint ON import_history(fingerprint) WHERE fingerprint IS NOT NULL;
