//! Reversible edits. Store only the fields each operation owns. Attachments,
//! import history and aliases remain live when undoing a metadata change.
use super::{
    Change, Changed, Library, Outcome, finish_change, load, require_active, require_revision,
    resolve, to_json,
};
use crate::attachments::{Attached, remove_row};
use crate::config::Folders;
use crate::db::{self, LibraryLock};
use crate::error::{Error, Result};
use crate::model::{Contributor, Item, ItemType, Override, Patch, TextField};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::collections::{BTreeMap, BTreeSet};
use uuid::Uuid;

#[derive(Debug, Clone)]
pub struct Target {
    pub selector: String,
    pub revision: Option<i64>,
}
impl Target {
    pub fn new(selector: &str, revision: Option<i64>) -> Self {
        Self {
            selector: selector.into(),
            revision,
        }
    }
}

#[derive(Serialize, Deserialize)]
struct Metadata {
    #[serde(default)]
    organization: crate::model::Organization,
    item_type: ItemType,
    issued: Option<String>,
    year: Option<i32>,
    text: BTreeMap<TextField, Option<String>>,
    contributors: Vec<Contributor>,
    overrides: BTreeMap<TextField, Override>,
    extra: Map<String, Value>,
}

#[derive(Serialize, Deserialize)]
struct Previous {
    revision: i64,
    key: String,
    deleted_at: Option<String>,
    metadata: Option<Metadata>,
}

pub(super) struct Undo {
    action: &'static str,
    records: Vec<(String, Previous)>,
}

impl Undo {
    pub(super) fn new(action: &'static str) -> Self {
        Self {
            action,
            records: vec![],
        }
    }
    pub(super) fn push(&mut self, item: &Item) {
        let metadata = (self.action == "update").then(|| Metadata {
            organization: item.organization.clone(),
            item_type: item.item_type,
            issued: item.issued.clone(),
            year: item.year,
            text: item.text.clone(),
            contributors: item.contributors.clone(),
            overrides: item.overrides.clone(),
            extra: item.extra.clone(),
        });
        self.records.push((
            item.id.clone(),
            Previous {
                revision: item.revision,
                key: item.key.clone(),
                deleted_at: item.deleted_at.clone(),
                metadata,
            },
        ));
    }
    pub(super) fn record(self, db: &Connection) -> Result<()> {
        if self.records.is_empty() {
            return Ok(());
        }
        db.execute(
            "INSERT INTO undo_log(token,action,created_at) VALUES (?1,?2,?3)",
            params![Uuid::new_v4().to_string(), self.action, db::now(db)?],
        )?;
        let step = db.last_insert_rowid();
        for (id, before) in self.records {
            db.execute("INSERT INTO undo_records(step,item_id,expected_revision,previous) VALUES(?1,?2,?3,?4)",
                params![step,id,before.revision+1,to_json(&before)?])?;
        }
        Ok(())
    }
}

/// A merge or purge must not leave a partially undoable batch.
pub(super) fn forget(db: &Connection, id: &str) -> Result<()> {
    db.execute(
        "DELETE FROM undo_log WHERE seq IN (SELECT step FROM undo_records WHERE item_id=?1)",
        [id],
    )?;
    Ok(())
}

#[derive(Debug, Serialize, Clone)]
pub struct Step {
    pub token: String,
    pub action: String,
    pub created_at: String,
    pub keys: Vec<String>,
}

fn latest(db: &Connection) -> Result<(i64, Step)> {
    let (seq, mut step) = db
        .query_row(
            "SELECT seq,token,action,created_at FROM undo_log ORDER BY seq DESC LIMIT 1",
            [],
            |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    Step {
                        token: r.get(1)?,
                        action: r.get(2)?,
                        created_at: r.get(3)?,
                        keys: vec![],
                    },
                ))
            },
        )
        .optional()?
        .ok_or_else(|| Error::conflict("nothing_to_undo", "There is no reversible action"))?;
    step.keys = db::rows(
        db,
        "SELECT k.key FROM undo_records r JOIN citation_keys k ON k.item_id=r.item_id
        WHERE r.step=?1 AND k.is_primary=1 ORDER BY r.rowid",
        [seq],
        |r| r.get(0),
    )?;
    Ok((seq, step))
}

impl Library {
    pub fn latest_undo(&self) -> Result<Step> {
        let snapshot = self.connection.unchecked_transaction()?;
        Ok(latest(&snapshot)?.1)
    }

    pub fn undo(&mut self, token: Option<&str>, dry_run: bool) -> Result<Outcome<Step>> {
        self.mutate(dry_run, |db| {
            let (seq, step) = latest(db)?;
            if token.is_some_and(|t| t != step.token) {
                return Err(Error::conflict(
                    "undo_changed",
                    "A newer action changed the undo history. Preview again.",
                ));
            }
            let mut result = Change {
                value: step,
                touched: vec![],
                warnings: vec![],
            };
            let records = db::rows(
                db,
                "SELECT item_id, expected_revision, previous
                 FROM undo_records WHERE step=?1 ORDER BY rowid",
                [seq],
                |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, i64>(1)?,
                        r.get::<_, String>(2)?,
                    ))
                },
            )?;
            for (id, expected, json) in records {
                let current = load(db, &id)?;
                require_revision(&current, Some(expected))?;
                let old: Previous =
                    serde_json::from_str(&json).map_err(|_| Error::invalid("invalid undo data"))?;
                let mut item = current.clone();
                item.deleted_at = old.deleted_at;
                if let Some(metadata) = old.metadata {
                    item.organization = metadata.organization;
                    item.item_type = metadata.item_type;
                    item.issued = metadata.issued;
                    item.year = metadata.year;
                    item.text = metadata.text;
                    item.contributors = metadata.contributors;
                    item.overrides = metadata.overrides;
                    item.extra = metadata.extra;
                }
                let change = finish_change(db, &current, item, &old.key, vec![])?;
                // Undo creates a new revision. Only advance an unbroken chain.
                db.execute(
                    "UPDATE undo_records SET expected_revision=?1
                     WHERE item_id=?2 AND expected_revision=?3
                       AND step=(SELECT max(step) FROM undo_records
                                 WHERE item_id=?2 AND step<?4)",
                    params![change.value.item.revision, id, old.revision, seq],
                )?;
                result.touched.extend(change.touched);
                result.warnings.extend(change.warnings);
            }
            db.execute("DELETE FROM undo_log WHERE seq=?1", [seq])?;
            Ok(result)
        })
    }

    pub fn trash_many(
        &mut self,
        targets: &[Target],
        trash: bool,
        dry_run: bool,
    ) -> Result<Outcome<Vec<Changed>>> {
        self.edit_many(
            targets,
            if trash { "trash" } else { "restore" },
            dry_run,
            |db, item| {
                if item.deleted_at.is_some() != trash {
                    item.deleted_at = if trash { Some(db::now(db)?) } else { None };
                }
                Ok(())
            },
        )
    }

    pub fn update_many(
        &mut self,
        targets: &[Target],
        patch: &Patch,
        dry_run: bool,
    ) -> Result<Outcome<Vec<Changed>>> {
        if patch.identifiers.is_some() || patch.relations.is_some() || patch.key.is_some() {
            return Err(Error::invalid(
                "Change identifiers, relations or a specific citation key on one reference at a time",
            ));
        }
        self.edit_many(targets, "update", dry_run, |_, item| {
            require_active(item)?;
            item.apply(patch)
        })
    }

    fn edit_many(
        &mut self,
        targets: &[Target],
        action: &'static str,
        dry_run: bool,
        edit: impl Fn(&Connection, &mut Item) -> Result<()>,
    ) -> Result<Outcome<Vec<Changed>>> {
        if targets.is_empty() {
            return Err(Error::invalid("select at least one reference"));
        }
        self.mutate(dry_run, |db| {
            let mut result = Change {
                value: vec![],
                touched: vec![],
                warnings: vec![],
            };
            let mut undo = Undo::new(action);
            let mut seen = BTreeSet::new();
            for target in targets {
                let id = resolve(db, &target.selector)?;
                if !seen.insert(id.clone()) {
                    continue;
                }
                let before = load(db, &id)?;
                require_revision(&before, target.revision)?;
                let mut item = before.clone();
                edit(db, &mut item)?;
                let change = finish_change(db, &before, item, &before.key, vec![])?;
                if change.value.changed {
                    undo.push(&before)
                }
                result.touched.extend(change.touched);
                result.warnings.extend(change.warnings);
                result.value.push(change.value);
            }
            undo.record(db)?;
            Ok(result)
        })
    }

    pub fn has_pending_exports(&self) -> Result<bool> {
        Ok(self.connection.query_row(
            "SELECT EXISTS(SELECT 1 FROM pending_work WHERE job_type='export')",
            [],
            |r| r.get(0),
        )?)
    }

    /// Recovery only runs already queued destinations, never a new or disabled one.
    pub fn recover(&self) -> Result<super::ExportReport> {
        let _lock = LibraryLock::acquire(&self.paths, self.config.lock_timeout())?;
        self.run_exports(&self.automatic_targets()?, false)
    }
}

#[derive(Debug, Serialize)]
pub struct Purged {
    pub id: String,
    pub key: String,
    #[serde(skip)]
    pub(crate) title: String,
    pub kept: Vec<String>,
    pub removed: Vec<String>,
}

pub(crate) enum PurgeMode<'a> {
    Single { delete_files: bool, dry_run: bool },
    Preview,
    Confirmed(&'a BTreeSet<String>),
}

/// Whether a file can go together with its reference, without asking about each one.
fn removable(
    db: &Connection,
    folders: &Folders,
    file: &crate::model::Attachment,
    owner: &str,
) -> bool {
    file.origin != crate::model::Origin::Linked && obstacle(db, folders, file, owner).is_none()
}

/// Why deleting a file could lose something. Attachments of `owner` do not count as other uses.
fn obstacle(
    db: &Connection,
    folders: &Folders,
    file: &crate::model::Attachment,
    owner: &str,
) -> Option<&'static str> {
    const UNCERTAIN: &str = "it could not be checked";
    const SHARED: &str = "another attachment uses this file";
    if !file.folder.is_empty() {
        return Some("Foli never deletes files in named folders");
    }
    let shared = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM attachments WHERE folder='' AND path=?1 AND item_id<>?2)",
        params![file.path, owner],
        |r| r.get::<_, bool>(0),
    );
    match shared {
        Ok(false) => {}
        Ok(true) => return Some(SHARED),
        Err(_) => return Some(UNCERTAIN),
    }
    let Ok(path) = super::check::regular(folders.main(), &file.path, false) else {
        return Some("it is missing or a symbolic link");
    };
    // Another name, possibly in a named folder, may be a symbolic link to this copy.
    let Ok(canonical) = path.canonicalize() else {
        return Some(UNCERTAIN);
    };
    let Ok(other_paths) = db::rows(
        db,
        "SELECT DISTINCT folder,path FROM attachments WHERE folder<>'' OR path<>?1",
        [&file.path],
        |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
    ) else {
        return Some(UNCERTAIN);
    };
    if other_paths.iter().any(|(folder, name)| {
        folders
            .get(folder)
            .is_some_and(|root| root.join(name).canonicalize().is_ok_and(|p| p == canonical))
    }) {
        return Some(SHARED);
    }
    match std::fs::File::open(path).and_then(|f| crate::attachments::digest(f, std::io::sink())) {
        Ok(digest) if digest == file.sha256 => None,
        Ok(_) => Some("it changed after it was attached"),
        Err(_) => Some(UNCERTAIN),
    }
}

impl Library {
    /// Forget one attachment and delete its file, including a file linked in place.
    /// The caller must confirm the file. Nothing changes if deleting it could lose something.
    pub fn detach_and_delete(
        &mut self,
        selector: &str,
        which: &str,
        if_revision: Option<i64>,
        dry_run: bool,
    ) -> Result<Outcome<Attached>> {
        let folders = self.folders()?;
        let mut outcome = self.mutate(dry_run, |db| {
            let mut change = remove_row(db, &folders, selector, which, if_revision)?;
            // The row is gone, so every remaining use belongs to something else.
            if let Some(reason) = obstacle(db, &folders, &change.value.attachment, "") {
                return Err(Error::conflict(
                    "file_not_deleted",
                    format!("Nothing was deleted: {reason}"),
                ));
            }
            change.value.deleted = dry_run;
            Ok(change)
        })?;
        if dry_run {
            return Ok(outcome);
        }
        // As in `purge`: unlink after the commit, and only after checking again.
        let file = &outcome.value.attachment;
        let deleted =
            LibraryLock::acquire(&self.paths, self.config.lock_timeout()).is_ok_and(|_lock| {
                obstacle(&self.connection, &folders, file, "").is_none()
                    && std::fs::remove_file(folders.main().join(&file.path)).is_ok()
            });
        outcome.value.deleted = deleted;
        if !deleted {
            outcome.export_error.get_or_insert_with(|| {
                Error::new(
                    crate::error::Kind::Partial,
                    "file_kept",
                    "The file could not be safely deleted",
                )
            });
        }
        Ok(outcome)
    }

    /// The caller must confirm the reference and explicitly opt in to file removal.
    pub fn purge(
        &mut self,
        target: &Target,
        delete_files: bool,
        dry_run: bool,
    ) -> Result<Outcome<Purged>> {
        let mut result = self.purge_many(
            std::slice::from_ref(target),
            PurgeMode::Single {
                delete_files,
                dry_run,
            },
        )?;
        Ok(Outcome {
            value: result.value.pop().expect("one purge target"),
            warnings: result.warnings,
            export_error: result.export_error,
        })
    }

    /// Check the entire selection before deleting any rows. Otherwise removing
    /// the first record could change another's revision or make a shared file
    /// appear unshared. A reviewed request may only remove the listed copies.
    pub(crate) fn purge_many(
        &mut self,
        targets: &[Target],
        mode: PurgeMode<'_>,
    ) -> Result<Outcome<Vec<Purged>>> {
        if targets.is_empty() {
            return Err(Error::invalid("Select a reference first"));
        }
        let folders = self.folders()?;
        let dry_run = match mode {
            PurgeMode::Single { dry_run, .. } => dry_run,
            PurgeMode::Preview => true,
            PurgeMode::Confirmed(_) => false,
        };
        let delete = |path: &str| match mode {
            PurgeMode::Single { delete_files, .. } => delete_files,
            PurgeMode::Preview => true,
            PurgeMode::Confirmed(copies) => copies.contains(path),
        };
        let mut candidates = vec![];
        let mut result = self.mutate(dry_run, |db| {
            let mut value = Vec::new();
            let mut touched = Vec::new();
            let mut seen = BTreeSet::new();
            for target in targets {
                // A selection contains exact UUIDs. Never follow a merged record
                // to a different reference between preview and confirmation.
                let id = match mode {
                    PurgeMode::Single { .. } => resolve(db, &target.selector)?,
                    _ => target.selector.clone(),
                };
                if !seen.insert(id.clone()) {
                    continue;
                }
                let item = load(db, &id)?;
                require_revision(&item, target.revision)?;
                // A reviewed deletion may skip the trash. The revision shows whether the
                // reference was moved there or restored in the meantime.
                if item.deleted_at.is_none() && matches!(mode, PurgeMode::Single { .. }) {
                    return Err(Error::conflict(
                        "not_trashed",
                        "Only trashed references can be purged",
                    ));
                }
                let mut record = Purged {
                    id: id.clone(),
                    title: item.title().to_string(),
                    key: item.key,
                    kept: vec![],
                    removed: vec![],
                };
                for file in item.attachments {
                    if delete(&file.path) && removable(db, &folders, &file, &id) {
                        candidates.push((value.len(), file));
                    } else {
                        record.kept.push(file.name())
                    }
                }
                value.push(record);
                touched.push(id);
            }
            for id in &touched {
                forget(db, id)?;
                db.execute(
                    "UPDATE items SET revision=revision+1,updated_at=?2 WHERE id IN
                   (SELECT source_id FROM item_relations WHERE target_id=?1)",
                    params![id, db::now(db)?],
                )?;
                db.execute(
                    "DELETE FROM items_fts WHERE rowid=(SELECT seq FROM items WHERE id=?1)",
                    [id],
                )?;
                db.execute("DELETE FROM merged_items WHERE item_id=?1", [id])?;
                db.execute("DELETE FROM citation_keys WHERE item_id=?1", [id])?;
                db.execute("DELETE FROM items WHERE id=?1", [id])?;
            }
            Ok(Change {
                value,
                touched,
                warnings: vec![],
            })
        })?;
        // Never unlink before commit. Recheck sharing and annotations after
        // acquiring the writer lock again. A crash can only leave extra files.
        if !candidates.is_empty() {
            let lock =
                (!dry_run).then(|| LibraryLock::acquire(&self.paths, self.config.lock_timeout()));
            for (index, file) in candidates {
                if dry_run
                    || (matches!(lock, Some(Ok(_)))
                        && removable(&self.connection, &folders, &file, "")
                        && std::fs::remove_file(folders.main().join(&file.path)).is_ok())
                {
                    result.value[index].removed.push(file.path);
                } else {
                    result.value[index].kept.push(file.name());
                    result.export_error.get_or_insert_with(|| {
                        Error::new(
                            crate::error::Kind::Partial,
                            "file_kept",
                            "Reference purged. Could not safely remove every requested copy.",
                        )
                    });
                }
            }
        }
        Ok(result)
    }
}
