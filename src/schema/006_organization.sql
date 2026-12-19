ALTER TABLE items ADD COLUMN reading_status TEXT NOT NULL DEFAULT 'unread'
    CHECK(reading_status IN ('unread','reading','read'));
ALTER TABLE items ADD COLUMN notes TEXT NOT NULL DEFAULT '';
CREATE INDEX items_reading ON items(reading_status);

CREATE TABLE item_tags (
    item_id TEXT NOT NULL REFERENCES items(id) ON DELETE CASCADE,
    name TEXT NOT NULL,
    folded TEXT NOT NULL,
    PRIMARY KEY (item_id,name)
) WITHOUT ROWID;
CREATE INDEX tag_items ON item_tags(folded,item_id);

-- A collection is identified by its full path. Parents are implicit, so moving
-- the last member out of a collection leaves no empty nodes to clean up.
CREATE TABLE item_collections (
    item_id TEXT NOT NULL REFERENCES items(id) ON DELETE CASCADE,
    name TEXT NOT NULL,
    folded TEXT NOT NULL,
    PRIMARY KEY (item_id,name)
) WITHOUT ROWID;
CREATE INDEX collection_items ON item_collections(folded,item_id);

CREATE TABLE saved_searches (
    name TEXT PRIMARY KEY,
    query TEXT NOT NULL,
    options TEXT NOT NULL CHECK(json_valid(options))
) WITHOUT ROWID;

ALTER TABLE items_fts RENAME TO old_items_fts;
CREATE VIRTUAL TABLE items_fts USING fts5(
    title,contributors,abstract,container_title,keys,tags,collections,notes,
    tokenize='unicode61 remove_diacritics 2'
);
INSERT INTO items_fts(rowid,title,contributors,abstract,container_title,keys,tags,collections,notes)
    SELECT rowid,title,contributors,abstract,container_title,keys,'','','' FROM old_items_fts;
DROP TABLE old_items_fts;

-- Indexed only by explicit request. Replacing or detaching the file invalidates its text.
CREATE VIRTUAL TABLE pdf_fts USING fts5(
    body, tokenize='unicode61 remove_diacritics 2'
);
CREATE TRIGGER remove_pdf_text AFTER DELETE ON attachments BEGIN
    DELETE FROM pdf_fts WHERE rowid=OLD.seq;
END;
CREATE TRIGGER invalidate_pdf_text AFTER UPDATE OF sha256,path ON attachments
WHEN NEW.sha256<>OLD.sha256 OR NEW.path<>OLD.path BEGIN
    DELETE FROM pdf_fts WHERE rowid=OLD.seq;
END;
CREATE VIRTUAL TABLE metadata_words USING fts5vocab(items_fts,'row');
