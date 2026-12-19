-- Files attached to items. Paths are relative to the configured attachment directory.

CREATE TABLE attachments (
    seq           INTEGER PRIMARY KEY, -- display order
    id            TEXT NOT NULL UNIQUE,
    item_id       TEXT NOT NULL REFERENCES items (id) ON DELETE CASCADE,
    original_name TEXT NOT NULL,
    path          TEXT NOT NULL,
    origin        TEXT NOT NULL CHECK (origin IN ('copied', 'linked', 'downloaded')),
    media_type    TEXT NOT NULL,
    label         TEXT,
    is_primary    INTEGER NOT NULL CHECK (is_primary IN (0, 1)),
    -- Last observed contents. Editing a file outside Foli is normal.
    size          INTEGER NOT NULL,
    mtime_ns      INTEGER NOT NULL,
    sha256        TEXT NOT NULL,
    created_at    TEXT NOT NULL,
    UNIQUE (item_id, path)
);
CREATE UNIQUE INDEX one_primary_attachment_per_item ON attachments (item_id) WHERE is_primary = 1;
CREATE INDEX attachments_path ON attachments (path);
CREATE INDEX attachments_sha256 ON attachments (sha256);
