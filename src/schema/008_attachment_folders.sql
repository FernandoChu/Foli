-- Attachments may live in a named folder from the configuration. The empty name stands for the
-- main attachment directory. Paths are relative to their folder, so the uniqueness rule has to
-- include it, which needs a new table.

-- Dropping the old table clears these references.
CREATE TABLE kept_downloads AS
    SELECT item_id, attachment_id FROM downloads WHERE attachment_id IS NOT NULL;

CREATE TABLE new_attachments (
    seq           INTEGER PRIMARY KEY, -- display order, and the rowid in pdf_fts
    id            TEXT NOT NULL UNIQUE,
    item_id       TEXT NOT NULL REFERENCES items (id) ON DELETE CASCADE,
    original_name TEXT NOT NULL,
    folder        TEXT NOT NULL DEFAULT '',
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
    provider      TEXT,
    retrieved_at  TEXT,
    download_identifier TEXT,
    UNIQUE (item_id, folder, path),
    -- Foli only creates files in the main directory.
    CHECK (folder = '' OR origin = 'linked')
);
INSERT INTO new_attachments (seq, id, item_id, original_name, path, origin, media_type, label,
        is_primary, size, mtime_ns, sha256, created_at, provider, retrieved_at, download_identifier)
    SELECT seq, id, item_id, original_name, path, origin, media_type, label,
        is_primary, size, mtime_ns, sha256, created_at, provider, retrieved_at, download_identifier
    FROM attachments;
DROP TABLE attachments;
ALTER TABLE new_attachments RENAME TO attachments;

UPDATE downloads SET attachment_id =
    (SELECT k.attachment_id FROM kept_downloads k WHERE k.item_id = downloads.item_id);
DROP TABLE kept_downloads;

CREATE UNIQUE INDEX one_primary_attachment_per_item ON attachments (item_id) WHERE is_primary = 1;
CREATE INDEX attachments_path ON attachments (path);
CREATE INDEX attachments_sha256 ON attachments (sha256);

CREATE TRIGGER remove_pdf_text AFTER DELETE ON attachments BEGIN
    DELETE FROM pdf_fts WHERE rowid=OLD.seq;
END;
CREATE TRIGGER invalidate_pdf_text AFTER UPDATE OF sha256,folder,path ON attachments
WHEN NEW.sha256<>OLD.sha256 OR NEW.folder<>OLD.folder OR NEW.path<>OLD.path BEGIN
    DELETE FROM pdf_fts WHERE rowid=OLD.seq;
END;
