-- Attachments, import history and organization tables arrive with their milestones.

CREATE TABLE items (
    seq             INTEGER PRIMARY KEY, -- also the rowid used by items_fts
    id              TEXT NOT NULL UNIQUE,
    revision        INTEGER NOT NULL,
    type            TEXT NOT NULL,
    title           TEXT NOT NULL,
    abstract        TEXT,
    container_title TEXT,
    publisher       TEXT,
    issued          TEXT, -- YYYY, YYYY-MM or YYYY-MM-DD; the length gives the precision
    year            INTEGER,
    volume          TEXT,
    issue           TEXT,
    pages           TEXT,
    edition         TEXT,
    language        TEXT,
    url             TEXT,
    extra           TEXT NOT NULL DEFAULT '{}' CHECK (json_valid(extra)),
    created_at      TEXT NOT NULL,
    updated_at      TEXT NOT NULL,
    deleted_at      TEXT
);
CREATE INDEX items_year ON items (year);

CREATE TABLE contributors (
    item_id  TEXT NOT NULL REFERENCES items (id) ON DELETE CASCADE,
    role     TEXT NOT NULL,
    position INTEGER NOT NULL,
    given    TEXT,
    family   TEXT,
    particle TEXT,
    suffix   TEXT,
    literal  TEXT,
    PRIMARY KEY (item_id, role, position),
    CHECK ((family IS NULL) <> (literal IS NULL))
) WITHOUT ROWID;

-- Primary keys and aliases share one namespace, including those of trashed items.
CREATE TABLE citation_keys (
    key        TEXT PRIMARY KEY,
    item_id    TEXT NOT NULL REFERENCES items (id),
    is_primary INTEGER NOT NULL CHECK (is_primary IN (0, 1)),
    created_at TEXT NOT NULL
) WITHOUT ROWID;
CREATE UNIQUE INDEX one_primary_key_per_item ON citation_keys (item_id) WHERE is_primary = 1;
CREATE INDEX citation_keys_item ON citation_keys (item_id);
CREATE INDEX citation_keys_folded ON citation_keys (lower(key));

CREATE TABLE latex_overrides (
    item_id  TEXT NOT NULL REFERENCES items (id) ON DELETE CASCADE,
    field    TEXT NOT NULL,
    latex    TEXT NOT NULL,
    snapshot TEXT NOT NULL, -- Unicode value of the field when the override was set
    PRIMARY KEY (item_id, field)
) WITHOUT ROWID;

CREATE TABLE item_relations (
    source_id TEXT NOT NULL REFERENCES items (id) ON DELETE CASCADE,
    type      TEXT NOT NULL,
    target_id TEXT NOT NULL REFERENCES items (id) ON DELETE CASCADE,
    PRIMARY KEY (source_id, type, target_id),
    CHECK (source_id <> target_id)
) WITHOUT ROWID;
CREATE INDEX item_relations_target ON item_relations (target_id);

-- Not unique: chapters of one book may legitimately share an ISBN.
CREATE TABLE identifiers (
    item_id    TEXT NOT NULL REFERENCES items (id) ON DELETE CASCADE,
    scheme     TEXT NOT NULL,
    value      TEXT NOT NULL,
    normalized TEXT NOT NULL,
    PRIMARY KEY (item_id, scheme, normalized)
) WITHOUT ROWID;
CREATE INDEX identifiers_lookup ON identifiers (scheme, normalized);

-- Redirects old UUIDs after a merge and keeps the full absorbed record.
CREATE TABLE merged_items (
    old_id    TEXT PRIMARY KEY,
    item_id   TEXT NOT NULL REFERENCES items (id),
    merged_at TEXT NOT NULL,
    snapshot  TEXT NOT NULL
) WITHOUT ROWID;

CREATE TABLE pending_work (
    job_type   TEXT NOT NULL,
    target     TEXT NOT NULL,
    state      TEXT NOT NULL CHECK (state IN ('pending', 'failed')),
    attempts   INTEGER NOT NULL DEFAULT 0,
    last_error TEXT,
    updated_at TEXT NOT NULL,
    PRIMARY KEY (job_type, target)
) WITHOUT ROWID;

CREATE VIRTUAL TABLE items_fts USING fts5 (
    title, contributors, abstract, container_title, keys,
    tokenize = 'unicode61 remove_diacritics 2'
);
