//! Library operations. Every interface goes through these.
//!
//! A mutation holds the library lock, commits one transaction that also records the pending
//! export, and then runs that export. A crash in between leaves the job for the next mutation.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use rusqlite::types::{Type, Value as SqlValue};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params, params_from_iter};
use serde::Serialize;
use serde_json::{Value, json};
use uuid::Uuid;

use crate::bib::{self, Rendered};
use crate::citekey::{self, Formula};
use crate::config::{Config, DEFAULT_EXPORT, Folders, Format, Paths};
use crate::db::{self, LibraryLock};
use crate::error::{Error, Kind, Result, Warning};
use crate::fsutil::{self, MANAGED_HEADER};
use crate::model::{
    Attachment, Contributor, Correction, Identifier, Item, ItemType, Override, Patch, Relation,
    RelationType, TextField,
};
use crate::search;

pub mod check;
pub mod downloads;
pub mod fulltext;
pub mod imports;
pub mod keys;
pub mod organize;
pub mod recovery;

pub struct Library {
    pub(crate) connection: Connection,
    pub(crate) paths: Paths,
    pub(crate) config: Config,
}

/// A committed change. `export_error` is set when the change was saved but an export failed.
#[derive(Debug)]
pub struct Outcome<T> {
    pub value: T,
    pub warnings: Vec<Warning>,
    pub export_error: Option<Error>,
}

#[derive(Debug)]
pub struct Added {
    pub item: Item,
    pub created: bool,
}

#[derive(Debug)]
pub struct Changed {
    pub item: Item,
    pub changed: bool,
}

#[derive(Debug)]
pub struct Merged {
    pub item: Item,
    pub merged_id: String,
    pub conflicts: Vec<FieldConflict>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct FieldConflict {
    pub field: String,
    pub target: Value,
    pub source: Value,
}

#[derive(Debug)]
pub struct Page {
    pub items: Vec<Item>,
    pub total: usize,
}

#[derive(Debug, Default)]
pub struct ExportReport {
    pub written: Vec<PathBuf>,
    pub warnings: Vec<Warning>,
    failures: Vec<(PathBuf, Error)>,
}

/// What a mutation did inside its transaction.
pub(crate) struct Change<T> {
    pub value: T,
    /// Items whose exported form may differ. Attachment changes leave this empty because
    /// bibliographies never contain local files.
    pub touched: Vec<String>,
    pub warnings: Vec<Warning>,
}

struct Target {
    collection: Option<String>,
    path: PathBuf,
    format: Format,
}

impl Target {
    fn name(&self) -> String {
        self.path.to_string_lossy().into_owned()
    }
}

impl Library {
    /// Open with `write: false` for reads and dry runs, which must not create a library.
    pub fn open(paths: Paths, config: Config, write: bool) -> Result<Self> {
        let connection = db::open(&paths, config.lock_timeout(), write)?;
        Ok(Self {
            connection,
            paths,
            config,
        })
    }

    pub fn show(&self, selector: &str) -> Result<Item> {
        let snapshot = self.connection.unchecked_transaction()?;
        load(&snapshot, &resolve(&snapshot, selector)?)
    }

    pub fn search(&self, query: &str, options: &search::Options) -> Result<Page> {
        let snapshot = self.connection.unchecked_transaction()?;
        let ids = search::matching(&snapshot, query, options)?;
        let items = ids
            .iter()
            .skip(options.offset)
            .take(options.limit.unwrap_or(usize::MAX))
            .map(|id| load(&snapshot, id))
            .collect::<Result<_>>()?;
        Ok(Page {
            items,
            total: ids.len(),
        })
    }

    /// Matching UUIDs in order, without loading the records.
    pub fn search_ids(&self, query: &str, options: &search::Options) -> Result<Vec<String>> {
        let snapshot = self.connection.unchecked_transaction()?;
        search::matching(&snapshot, query, options)
    }

    /// Changes whenever another connection, in this process or not, commits to the library.
    pub fn data_version(&self) -> Result<i64> {
        Ok(self
            .connection
            .query_row("PRAGMA data_version", [], |row| row.get(0))?)
    }

    /// The key the formula gives right now, with collisions resolved. `existing` supplies the
    /// values that the patch leaves alone.
    pub fn preview_key(&self, patch: &Patch, existing: Option<&Item>) -> Result<String> {
        let mut item = match existing {
            Some(item) => item.clone(),
            // The real UUID is assigned on saving; this only shows up for empty formula results.
            None => Item::new(
                "<id>".into(),
                patch.item_type.unwrap_or(ItemType::JournalArticle),
                String::new(),
            ),
        };
        item.apply(patch)?;
        let formula = Formula::parse(&self.config.citekeys.formula)?;
        let snapshot = self.connection.unchecked_transaction()?;
        generate_key(&snapshot, &formula, &item)
    }

    /// Render a selection, or every active item when `selectors` is empty.
    pub fn export(&self, selectors: &[String], format: Format) -> Result<Rendered> {
        let snapshot = self.connection.unchecked_transaction()?;
        if selectors.is_empty() {
            return bib::render(&active_items(&snapshot)?, format);
        }
        let ids = selectors
            .iter()
            .map(|s| resolve(&snapshot, s))
            .collect::<Result<_>>()?;
        render_selection(&snapshot, ids, format)
    }

    /// Run every automatic export now, whether or not one is pending.
    pub fn export_automatic(&mut self, replace_unmanaged: bool) -> Result<ExportReport> {
        let targets = self.automatic_targets()?;
        let _lock = LibraryLock::acquire(&self.paths, self.config.lock_timeout())?;
        enqueue(&self.connection, &targets)?;
        self.run_exports(&targets, replace_unmanaged)
    }

    /// Add a record, or return the existing one that shares a DOI or similar identifier.
    pub fn add(&mut self, patch: &Patch, dry_run: bool) -> Result<Outcome<Added>> {
        let formula = self.config.citekeys.formula.clone();
        self.mutate(dry_run, |connection| add_item(connection, patch, &formula))
    }

    pub fn update(
        &mut self,
        selector: &str,
        patch: &Patch,
        if_revision: Option<i64>,
        dry_run: bool,
    ) -> Result<Outcome<Changed>> {
        self.mutate(dry_run, |connection| {
            let before = load(connection, &resolve(connection, selector)?)?;
            require_revision(&before, if_revision)?;
            require_active(&before)?;

            let mut item = before.clone();
            item.apply(patch)?;
            if let Some(relations) = &patch.relations {
                item.relations = resolve_relations(connection, &item.id, relations)?;
            }
            let key = patch.key.clone().unwrap_or_else(|| before.key.clone());

            let mut warnings = Vec::new();
            if key != before.key {
                let message = format!(
                    "existing documents may still cite '{}'; it stays reserved as an alias",
                    before.key
                );
                warnings.push(Warning::new("key_renamed", message, &item.id));
            }
            if patch.identifiers.is_some() {
                for other in duplicates(connection, &item)? {
                    let message = format!("item {other} has the same identifier");
                    warnings.push(Warning::new("duplicate_identifier", message, &item.id));
                }
            }
            finish_change(connection, &before, item, &key, warnings)
        })
    }

    /// Change one link without replacing the correction's other relations.
    pub fn set_correction(
        &mut self,
        original: &str,
        correction: &str,
        remove: bool,
        if_revision: Option<i64>,
        dry_run: bool,
    ) -> Result<Outcome<Changed>> {
        self.mutate(dry_run, |connection| {
            let original = load(connection, &resolve(connection, original)?)?;
            let before = load(connection, &resolve(connection, correction)?)?;
            require_revision(&before, if_revision)?;
            require_active(&before)?;
            require_active(&original)?;
            if original.id == before.id {
                return Err(Error::invalid("an item cannot correct itself"));
            }
            let mut item = before.clone();
            let link = Relation {
                relation: RelationType::IsCorrectionOf,
                target: original.id,
                target_key: original.key,
            };
            if remove {
                item.relations.retain(|r| r != &link);
            } else {
                item.relations.push(link);
                sort_relations(&mut item.relations);
            }
            finish_change(connection, &before, item, &before.key, Vec::new())
        })
    }

    /// Move an item to the trash or back. Its keys stay reserved either way.
    pub fn set_trashed(
        &mut self,
        selector: &str,
        trashed: bool,
        if_revision: Option<i64>,
        dry_run: bool,
    ) -> Result<Outcome<Changed>> {
        let target = recovery::Target::new(selector, if_revision);
        let outcome = self.trash_many(&[target], trashed, dry_run)?;
        Ok(Outcome {
            value: outcome.value.into_iter().next().unwrap(),
            warnings: outcome.warnings,
            export_error: outcome.export_error,
        })
    }

    /// Merge `source` into `target`. Empty target fields are filled from the source. Differing
    /// fields are refused unless `keep_target` confirms that the target's values win.
    pub fn merge(
        &mut self,
        target: &str,
        source: &str,
        keep_target: bool,
        if_revision: Option<i64>,
        dry_run: bool,
    ) -> Result<Outcome<Merged>> {
        self.mutate(dry_run, |connection| {
            let mut item = load(connection, &resolve(connection, target)?)?;
            let source = load(connection, &resolve(connection, source)?)?;
            if item.id == source.id {
                return Err(Error::invalid("an item cannot be merged with itself"));
            }
            require_revision(&item, if_revision)?;
            require_active(&item)?;
            require_active(&source)?;

            item.organization.merge(&source.organization)?;
            let conflicts = combine(&mut item, &source);
            if !conflicts.is_empty() && !keep_target && !dry_run {
                return Err(Error::conflict(
                    "merge_conflict",
                    "the records differ; update the target first or pass --keep-target to keep its values",
                )
                .details(json!({ "conflicts": conflicts })));
            }

            connection.execute(
                "UPDATE citation_keys SET item_id = ?1, is_primary = 0 WHERE item_id = ?2",
                [&item.id, &source.id],
            )?;
            connection.execute(
                "UPDATE merged_items SET item_id = ?1 WHERE item_id = ?2",
                [&item.id, &source.id],
            )?;
            connection.execute(
                "INSERT INTO merged_items (old_id, item_id, merged_at, snapshot) VALUES (?1, ?2, ?3, ?4)",
                params![source.id, item.id, db::now(connection)?, to_json(&source)?],
            )?;
            // The target keeps its primary file. A file linked by both stays linked once.
            if !item.attachments.is_empty() {
                connection.execute(
                    "UPDATE attachments SET is_primary = 0 WHERE item_id = ?1",
                    [&source.id],
                )?;
            }
            connection.execute(
                "UPDATE OR IGNORE attachments SET item_id = ?1 WHERE item_id = ?2",
                [&item.id, &source.id],
            )?;
            // Rows this skips are duplicates or self-links and go away with the source.
            connection.execute(
                "UPDATE OR IGNORE item_relations SET target_id = ?1
                 WHERE target_id = ?2 AND source_id <> ?1",
                [&item.id, &source.id],
            )?;
            connection.execute(
                "DELETE FROM items_fts WHERE rowid = (SELECT seq FROM items WHERE id = ?1)",
                [&source.id],
            )?;
            connection.execute("UPDATE import_history SET item_id=?1 WHERE item_id=?2", [&item.id, &source.id])?;
            recovery::forget(connection,&source.id)?;
            connection.execute("DELETE FROM items WHERE id = ?1", [&source.id])?;

            item.revision += 1;
            item.updated_at = db::now(connection)?;
            let key = item.key.clone();
            save(connection, &item, &key)?;
            Ok(Change {
                value: Merged {
                    item: load(connection, &item.id)?,
                    merged_id: source.id.clone(),
                    conflicts,
                },
                touched: vec![item.id, source.id],
                warnings: Vec::new(),
            })
        })
    }

    /// A dry run executes the same code and rolls the transaction back.
    pub(crate) fn mutate<T>(
        &mut self,
        dry_run: bool,
        change: impl FnOnce(&Connection) -> Result<Change<T>>,
    ) -> Result<Outcome<T>> {
        let targets = self.automatic_targets()?;
        let _lock;
        let mut preview;
        let connection = if dry_run {
            preview = db::preview(&self.connection)?;
            &mut preview
        } else {
            _lock = LibraryLock::acquire(&self.paths, self.config.lock_timeout())?;
            &mut self.connection
        };
        let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let Change {
            value,
            touched,
            mut warnings,
        } = change(&transaction)?;
        if dry_run {
            transaction.rollback()?;
            return Ok(Outcome {
                value,
                warnings,
                export_error: None,
            });
        }
        if !touched.is_empty() {
            enqueue(&transaction, &targets)?;
        }
        transaction.commit()?;

        // The change is saved, so nothing below may turn the whole operation into a failure.
        let export_error = match self.run_exports(&targets, false) {
            Ok(report) => {
                let relevant = |warning: &Warning| {
                    warning
                        .item_id
                        .as_ref()
                        .is_some_and(|id| touched.contains(id))
                };
                let error = report.error(Kind::Partial);
                warnings.extend(report.warnings.into_iter().filter(relevant));
                error
            }
            Err(error) => Some(export_failed(
                Kind::Partial,
                error.retryable,
                &error.message,
                &[],
            )),
        };
        Ok(Outcome {
            value,
            warnings,
            export_error,
        })
    }

    fn automatic_targets(&self) -> Result<Vec<Target>> {
        let mut seen = BTreeSet::new();
        let mut targets = Vec::new();
        for profile in self
            .config
            .exports
            .iter()
            .filter(|profile| profile.automatic)
        {
            let path = self.paths.expand(&profile.path)?;
            if !seen.insert(path.clone()) {
                return Err(Error::config(format!(
                    "two automatic exports write to {}",
                    path.display()
                )));
            }
            targets.push(Target {
                collection: profile.collection.clone(),
                path,
                format: profile.format,
            });
        }
        Ok(targets)
    }

    /// Run the pending exports. Call with the library lock held, which makes this the only
    /// process working on them.
    fn run_exports(&self, targets: &[Target], replace_unmanaged: bool) -> Result<ExportReport> {
        let connection = &self.connection;
        let pending = db::rows(
            connection,
            "SELECT target FROM pending_work WHERE job_type = 'export'",
            [],
            |row| row.get::<_, String>(0),
        )?;
        let finish = |name: &str| {
            connection.execute(
                "DELETE FROM pending_work WHERE job_type = 'export' AND target = ?1",
                [name],
            )
        };
        let mut report = ExportReport::default();
        for target in targets
            .iter()
            .filter(|target| pending.contains(&target.name()))
        {
            match write_export(connection, &self.paths, target, replace_unmanaged) {
                Ok(warnings) => {
                    finish(&target.name())?;
                    report.written.push(target.path.clone());
                    report.warnings.extend(warnings);
                }
                Err(error) => {
                    connection.execute(
                        "UPDATE pending_work SET state = 'failed', attempts = attempts + 1,
                         last_error = ?2, updated_at = ?3
                         WHERE job_type = 'export' AND target = ?1",
                        params![target.name(), error.to_string(), db::now(connection)?],
                    )?;
                    report.failures.push((target.path.clone(), error));
                }
            }
        }
        // Destinations that are no longer configured.
        for name in &pending {
            if !targets.iter().any(|target| target.name() == *name) {
                finish(name)?;
            }
        }
        Ok(report)
    }
}

impl ExportReport {
    /// Summarize failures as one error of the given kind.
    pub fn error(&self, kind: Kind) -> Option<Error> {
        let (_, first) = self.failures.first()?;
        let failures: Vec<Value> = self
            .failures
            .iter()
            .map(|(path, error)| json!({ "path": path.to_string_lossy(), "error": error }))
            .collect();
        let retryable = self.failures.iter().any(|(_, error)| error.retryable);
        Some(export_failed(kind, retryable, &first.message, &failures))
    }
}

fn export_failed(kind: Kind, retryable: bool, cause: &str, failures: &[Value]) -> Error {
    Error::new(
        kind,
        "automatic_export_failed",
        format!("the automatic export is pending: {cause}; retry with `foli export --auto`"),
    )
    .retryable(retryable)
    .details(json!({ "failed_step": "automatic_export", "failures": failures }))
}

fn write_export(
    connection: &Connection,
    paths: &Paths,
    target: &Target,
    replace_unmanaged: bool,
) -> Result<Vec<Warning>> {
    // The default folder may not exist yet. Any other missing folder could be a mistake or an
    // unmounted disk, so it stays an error. So does a failure here, which the next step reports.
    if target.path == paths.expand(DEFAULT_EXPORT)?
        && let Some(folder) = target.path.parent()
    {
        let _ = std::fs::create_dir(folder);
    }
    let destination = fsutil::export_path(paths, &target.path)?;
    // A staged file is created only after recording a fresh, unpredictable
    // name. Never scan or clean up other programs' temporary files.
    let prior: Option<String> = connection.query_row(
        "SELECT stage_id FROM pending_work WHERE job_type='export' AND target=?1",
        [target.name()],
        |row| row.get(0),
    )?;
    if let Some(id) = prior.and_then(|s| Uuid::parse_str(&s).ok()) {
        let staged = destination.with_file_name(fsutil::export_stage(id));
        if staged != destination
            && staged.symlink_metadata().is_ok_and(|m| m.is_file())
            && fsutil::ensure_managed(&staged).is_ok()
        {
            std::fs::remove_file(&staged).map_err(|e| Error::io(staged.display(), &e))?;
        }
    }
    if !replace_unmanaged {
        fsutil::ensure_managed(&destination)?;
    }
    let rendered = match &target.collection {
        Some(name) => organize::render_collection(connection, name, target.format)?,
        None => bib::render(&active_items(connection)?, target.format)?,
    };
    let text = format!("{MANAGED_HEADER}\n\n{}", rendered.text);
    let id = Uuid::new_v4();
    connection.execute(
        "UPDATE pending_work SET stage_id=?1 WHERE job_type='export' AND target=?2",
        params![id.to_string(), target.name()],
    )?;
    fsutil::publish(&destination, text.as_bytes(), true, Some(id))?;
    Ok(rendered.warnings)
}

fn enqueue(connection: &Connection, targets: &[Target]) -> Result<()> {
    for target in targets {
        connection.execute(
            "INSERT INTO pending_work (job_type, target, state, updated_at)
             VALUES ('export', ?1, 'pending', ?2)
             ON CONFLICT (job_type, target)
             DO UPDATE SET state = 'pending', updated_at = excluded.updated_at",
            [target.name(), db::now(connection)?],
        )?;
    }
    Ok(())
}

/// Find an item by UUID, including one merged away, or by exact primary key or alias.
pub(crate) fn resolve(connection: &Connection, selector: &str) -> Result<String> {
    let (sql, selector) = match Uuid::parse_str(selector) {
        Ok(id) => (
            "SELECT id FROM items WHERE id = ?1
             UNION ALL SELECT item_id FROM merged_items WHERE old_id = ?1",
            id.to_string(),
        ),
        Err(_) => (
            "SELECT item_id FROM citation_keys WHERE key = ?1",
            selector.to_string(),
        ),
    };
    connection
        .query_row(sql, [&selector], |row| row.get(0))
        .optional()?
        .ok_or_else(|| Error::not_found(&selector))
}

pub(crate) fn require_active(item: &Item) -> Result<()> {
    if item.deleted_at.is_some() {
        return Err(Error::conflict(
            "item_trashed",
            format!("{} is in the trash; restore it first", item.key),
        ));
    }
    Ok(())
}

pub(crate) fn require_revision(item: &Item, expected: Option<i64>) -> Result<()> {
    match expected {
        Some(expected) if expected != item.revision => Err(Error::conflict(
            "stale_revision",
            format!(
                "{} is at revision {}, not {expected}",
                item.key, item.revision
            ),
        )
        .details(json!({ "current_revision": item.revision }))),
        _ => Ok(()),
    }
}

fn existing(db: &Connection, id: &str) -> Result<Change<Added>> {
    let item = load(db, id)?;
    let mut warnings = Vec::new();
    if item.deleted_at.is_some() {
        warnings.push(Warning::new(
            "item_trashed",
            format!("{} is in the trash, use `foli restore`", item.key),
            id,
        ));
    }
    Ok(Change {
        value: Added {
            item,
            created: false,
        },
        touched: vec![],
        warnings,
    })
}

fn add_item(connection: &Connection, patch: &Patch, formula: &str) -> Result<Change<Added>> {
    let item_type = patch
        .item_type
        .ok_or_else(|| Error::invalid("'type' is required"))?;
    let now = db::now(connection)?;
    let mut item = Item::new(Uuid::new_v4().to_string(), item_type, now);
    item.apply(patch)?;

    let matches = duplicates(connection, &item)?;
    if matches.len() > 1 {
        return Err(Error::conflict(
            "ambiguous_match",
            "the identifiers belong to different existing items",
        )
        .details(json!({ "ids": matches })));
    }
    if let Some(id) = matches.first() {
        return existing(connection, id);
    }

    let key = match &patch.key {
        Some(key) => key.clone(),
        None => generate_key(connection, &Formula::parse(formula)?, &item)?,
    };
    if let Some(relations) = &patch.relations {
        item.relations = resolve_relations(connection, &item.id, relations)?;
    }
    save(connection, &item, &key)?;
    Ok(Change {
        value: Added {
            item: load(connection, &item.id)?,
            created: true,
        },
        touched: vec![item.id],
        warnings: Vec::new(),
    })
}

/// Save `item` as the next revision unless it equals `before`.
fn finish_change(
    connection: &Connection,
    before: &Item,
    mut item: Item,
    key: &str,
    warnings: Vec<Warning>,
) -> Result<Change<Changed>> {
    let mut warnings = warnings;
    for (field, value) in &item.overrides {
        if value.stale {
            warnings.push(Warning::new(
                "stale_override",
                format!(
                    "{} has a stale LaTeX override for {}. Update or remove it to resume export.",
                    before.key,
                    field.as_str()
                ),
                &item.id,
            ));
        }
    }
    let changed = item != *before || key != before.key;
    let mut touched = Vec::new();
    if changed {
        item.revision += 1;
        item.updated_at = db::now(connection)?;
        save(connection, &item, key)?;
        touched.push(item.id.clone());
    }
    Ok(Change {
        value: Changed {
            item: load(connection, &item.id)?,
            changed,
        },
        touched,
        warnings,
    })
}

fn resolve_relations(
    connection: &Connection,
    source: &str,
    relations: &[Relation],
) -> Result<Vec<Relation>> {
    let mut resolved = relations
        .iter()
        .map(|relation| {
            let target = load(connection, &resolve(connection, &relation.target)?)?;
            if target.id == source {
                return Err(Error::invalid("an item cannot be related to itself"));
            }
            Ok(Relation {
                relation: relation.relation,
                target: target.id,
                target_key: target.key,
            })
        })
        .collect::<Result<Vec<_>>>()?;
    sort_relations(&mut resolved);
    Ok(resolved)
}

fn sort_relations(relations: &mut Vec<Relation>) {
    relations.sort_by(|a, b| (a.relation, &a.target).cmp(&(b.relation, &b.target)));
    relations.dedup();
}

/// Other items with the same identifier. Books and their chapters may share an ISBN.
fn duplicates(connection: &Connection, item: &Item) -> Result<BTreeSet<String>> {
    let mut found = BTreeSet::new();
    for identifier in &item.identifiers {
        let ids = db::rows(
            connection,
            "SELECT n.item_id FROM identifiers n JOIN items i ON i.id = n.item_id
             WHERE n.scheme = ?1 AND n.normalized = ?2 AND n.item_id <> ?3
               AND (n.scheme <> 'isbn' OR (i.type = 'book' AND ?4 = 'book'))",
            params![
                identifier.scheme,
                identifier.normalized,
                item.id,
                item.item_type
            ],
            |row| row.get::<_, String>(0),
        )?;
        found.extend(ids);
    }
    Ok(found)
}

/// Keys that differ only by case would collide in classic BibTeX, so they count as taken.
fn key_owner(connection: &Connection, key: &str, except: &str) -> Result<Option<String>> {
    Ok(connection
        .prepare_cached(
            "SELECT item_id FROM citation_keys WHERE lower(key) = lower(?1) AND item_id <> ?2 LIMIT 1",
        )?
        .query_row([key, except], |row| row.get(0))
        .optional()?)
}

fn generate_key(connection: &Connection, formula: &Formula, item: &Item) -> Result<String> {
    let base = formula.base_key(item);
    let mut index = 0;
    loop {
        let key = format!("{base}{}", citekey::suffix(index));
        if key_owner(connection, &key, &item.id)?.is_none() {
            return Ok(key);
        }
        index += 1;
    }
}

/// Make `key` primary and keep the previous primary key as an alias.
fn set_primary_key(connection: &Connection, id: &str, key: &str) -> Result<()> {
    let current: Option<String> = connection
        .query_row(
            "SELECT key FROM citation_keys WHERE item_id = ?1 AND is_primary = 1",
            [id],
            |row| row.get(0),
        )
        .optional()?;
    if current.as_deref() == Some(key) {
        return Ok(());
    }
    citekey::validate_key(key)?;
    if let Some(owner) = key_owner(connection, key, id)? {
        return Err(Error::conflict(
            "key_taken",
            format!("the citation key '{key}' is used or reserved by another item"),
        )
        .details(json!({ "key": key, "id": owner })));
    }
    connection.execute(
        "UPDATE citation_keys SET is_primary = 0 WHERE item_id = ?1",
        [id],
    )?;
    connection.execute(
        "INSERT INTO citation_keys (key, item_id, is_primary, created_at) VALUES (?1, ?2, 1, ?3)
         ON CONFLICT (key) DO UPDATE SET is_primary = 1",
        params![key, id, db::now(connection)?],
    )?;
    Ok(())
}

/// Fill gaps in `target` from `source` and return the fields where both have different values.
fn combine(target: &mut Item, source: &Item) -> Vec<FieldConflict> {
    let mut conflicts = Vec::new();
    let mut conflict = |field: &str, target: Value, source: Value| {
        conflicts.push(FieldConflict {
            field: field.to_string(),
            target,
            source,
        });
    };
    if target.item_type != source.item_type {
        conflict("type", json!(target.item_type), json!(source.item_type));
    }
    for field in TextField::ALL {
        let Some(theirs) = source.text(*field) else {
            continue;
        };
        match target.text(*field) {
            Some(ours) if ours != theirs => {
                conflict(field.as_str(), json!(ours), json!(theirs));
                continue;
            }
            Some(_) => {}
            None => {
                target.text.insert(*field, Some(theirs.to_string()));
            }
        }
        // The values now agree, so the source's override applies too.
        match (target.overrides.get(field), source.overrides.get(field)) {
            (Some(ours), Some(theirs)) if ours.latex != theirs.latex => conflict(
                &format!("overrides.{}", field.as_str()),
                json!(ours.latex),
                json!(theirs.latex),
            ),
            (None, Some(theirs)) => {
                target.overrides.insert(*field, theirs.clone());
            }
            _ => {}
        }
    }
    target.refresh_overrides();

    if target.issued.is_none() {
        target.issued = source.issued.clone();
        target.year = source.year;
    } else if source.issued.is_some() && target.issued != source.issued {
        conflict("issued", json!(target.issued), json!(source.issued));
    }
    if target.contributors.is_empty() {
        target.contributors = source.contributors.clone();
    } else if !source.contributors.is_empty() && target.contributors != source.contributors {
        conflict(
            "contributors",
            json!(target.contributors),
            json!(source.contributors),
        );
    }
    for (name, theirs) in &source.extra {
        match target.extra.get(name) {
            None => {
                target.extra.insert(name.clone(), theirs.clone());
            }
            Some(ours) if ours != theirs => {
                conflict(&format!("extra.{name}"), ours.clone(), theirs.clone());
            }
            Some(_) => {}
        }
    }
    target
        .identifiers
        .extend(source.identifiers.iter().cloned());
    target.normalize_identifiers();
    target.relations.extend(source.relations.iter().cloned());
    let (target_id, source_id) = (&target.id, &source.id);
    target
        .relations
        .retain(|relation| relation.target != *target_id && relation.target != *source_id);
    sort_relations(&mut target.relations);
    conflicts
}

/// Write the whole record, its key and its search index entry.
fn save(connection: &Connection, item: &Item, key: &str) -> Result<()> {
    let mut columns = vec![
        "id",
        "revision",
        "type",
        "issued",
        "year",
        "extra",
        "created_at",
        "updated_at",
        "deleted_at",
        "notes",
    ];
    let mut values: Vec<SqlValue> = vec![
        item.id.clone().into(),
        item.revision.into(),
        item.item_type.as_str().to_string().into(),
        item.issued.clone().into(),
        item.year.into(),
        to_json(&item.extra)?.into(),
        item.created_at.clone().into(),
        item.updated_at.clone().into(),
        item.deleted_at.clone().into(),
        item.organization.notes.clone().into(),
    ];
    for field in TextField::ALL {
        columns.push(field.as_str());
        values.push(item.text(*field).map(str::to_string).into());
    }
    let assignments: Vec<String> = columns[1..]
        .iter()
        .map(|column| format!("{column} = excluded.{column}"))
        .collect();
    connection.execute(
        &format!(
            "INSERT INTO items ({}) VALUES ({}) ON CONFLICT (id) DO UPDATE SET {}",
            columns.join(", "),
            vec!["?"; columns.len()].join(", "),
            assignments.join(", ")
        ),
        params_from_iter(values),
    )?;

    for table in ["contributors", "identifiers", "latex_overrides"] {
        connection.execute(
            &format!("DELETE FROM {table} WHERE item_id = ?1"),
            [&item.id],
        )?;
    }
    connection.execute(
        "DELETE FROM item_relations WHERE source_id = ?1",
        [&item.id],
    )?;
    let mut position = 0;
    let mut role = None;
    for person in &item.contributors {
        position = if role == Some(person.role) {
            position + 1
        } else {
            0
        };
        role = Some(person.role);
        connection.execute(
            "INSERT INTO contributors (item_id, role, position, given, family, particle, suffix, literal)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![
                item.id,
                person.role,
                position,
                person.given,
                person.family,
                person.particle,
                person.suffix,
                person.literal
            ],
        )?;
    }
    for identifier in &item.identifiers {
        connection.execute(
            "INSERT INTO identifiers (item_id, scheme, value, normalized) VALUES (?1, ?2, ?3, ?4)",
            params![
                item.id,
                identifier.scheme,
                identifier.value,
                identifier.normalized
            ],
        )?;
    }
    for (field, value) in &item.overrides {
        connection.execute(
            "INSERT INTO latex_overrides (item_id, field, latex, snapshot) VALUES (?1, ?2, ?3, ?4)",
            params![item.id, field, value.latex, value.snapshot],
        )?;
    }
    for relation in &item.relations {
        connection.execute(
            "INSERT INTO item_relations (source_id, type, target_id) VALUES (?1, ?2, ?3)",
            params![item.id, relation.relation, relation.target],
        )?;
    }
    // Check after writing so merges that redirect incoming links are covered too.
    if item
        .relations
        .iter()
        .any(|r| r.relation == RelationType::IsCorrectionOf)
    {
        let cycle: bool = connection.query_row(
            "WITH RECURSIVE originals(id) AS (
                SELECT target_id FROM item_relations WHERE source_id = ?1 AND type = ?2
                UNION
                SELECT r.target_id FROM item_relations r JOIN originals o ON r.source_id = o.id
                WHERE r.type = ?2
             ) SELECT EXISTS(SELECT 1 FROM originals WHERE id = ?1)",
            params![item.id, RelationType::IsCorrectionOf],
            |row| row.get(0),
        )?;
        if cycle {
            return Err(Error::invalid("correction links cannot form a cycle"));
        }
    }

    for (table, values) in [
        ("item_tags", &item.organization.tags),
        ("item_collections", &item.organization.collections),
    ] {
        connection.execute(&format!("DELETE FROM {table} WHERE item_id=?1"), [&item.id])?;
        let mut stmt = connection.prepare_cached(&format!(
            "INSERT INTO {table}(item_id,name,folded) VALUES(?1,?2,?3)"
        ))?;
        for name in values {
            stmt.execute(params![item.id, name, name.to_lowercase()])?;
        }
    }
    set_primary_key(connection, &item.id, key)?;
    index(connection, item)
}

fn index(connection: &Connection, item: &Item) -> Result<()> {
    let seq: i64 =
        connection.query_row("SELECT seq FROM items WHERE id = ?1", [&item.id], |row| {
            row.get(0)
        })?;
    let keys = db::rows(
        connection,
        "SELECT key FROM citation_keys WHERE item_id = ?1",
        [&item.id],
        |row| row.get::<_, String>(0),
    )?;
    let names: Vec<String> = item.contributors.iter().map(Contributor::display).collect();
    connection.execute("DELETE FROM items_fts WHERE rowid = ?1", [seq])?;
    connection.execute(
        "INSERT INTO items_fts (rowid, title, contributors, abstract, container_title, keys,tags,collections,notes)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6,?7,?8,?9)",
        params![
            seq,
            item.title(),
            names.join("\n"),
            item.text(TextField::Abstract),
            item.text(TextField::ContainerTitle),
            keys.join("\n"),
            item.organization.tags.join("\n"),item.organization.collections.join("\n"),item.organization.notes
        ],
    )?;
    Ok(())
}

/// Follow incoming correction links only. A correction may itself have corrections,
/// or be shared by several selected works. Keep the bibliography sorted by key.
fn render_selection(
    connection: &Connection,
    mut ids: Vec<String>,
    format: Format,
) -> Result<Rendered> {
    let mut seen = BTreeSet::new();
    let mut items = Vec::new();
    while let Some(id) = ids.pop() {
        if seen.insert(id.clone()) {
            let item = load(connection, &id)?;
            require_active(&item)?;
            ids.extend(item.corrections.iter().map(|c| c.id.clone()));
            items.push(item);
        }
    }
    items.sort_by(|a, b| a.key.cmp(&b.key));
    bib::render(&items, format)
}

fn active_items(connection: &Connection) -> Result<Vec<Item>> {
    db::rows(
        connection,
        "SELECT i.id FROM items i JOIN citation_keys k ON k.item_id = i.id AND k.is_primary = 1
         WHERE i.deleted_at IS NULL ORDER BY k.key",
        [],
        |row| row.get::<_, String>(0),
    )?
    .iter()
    .map(|id| load(connection, id))
    .collect()
}

pub(crate) fn load(connection: &Connection, id: &str) -> Result<Item> {
    let fields: Vec<&str> = TextField::ALL.iter().map(|field| field.as_str()).collect();
    let sql = format!(
        "SELECT revision, type, issued, year, extra, created_at, updated_at, deleted_at, notes, {}
         FROM items WHERE id = ?1",
        fields.join(", ")
    );
    let mut item = connection
        .prepare_cached(&sql)?
        .query_row([id], |row| {
            let mut text = BTreeMap::new();
            for (index, field) in TextField::ALL.iter().enumerate() {
                text.insert(*field, row.get(9 + index)?);
            }
            let extra: String = row.get(4)?;
            let extra = serde_json::from_str(&extra).map_err(|error| {
                rusqlite::Error::FromSqlConversionFailure(4, Type::Text, Box::new(error))
            })?;
            Ok(Item {
                id: id.to_string(),
                revision: row.get(0)?,
                organization: crate::model::Organization {
                    notes: row.get(8)?,
                    ..Default::default()
                },
                item_type: row.get(1)?,
                key: String::new(),
                aliases: Vec::new(),
                text,
                issued: row.get(2)?,
                year: row.get(3)?,
                contributors: Vec::new(),
                identifiers: Vec::new(),
                relations: Vec::new(),
                corrections: Vec::new(),
                overrides: BTreeMap::new(),
                extra,
                attachments: Vec::new(),
                created_at: row.get(5)?,
                updated_at: row.get(6)?,
                deleted_at: row.get(7)?,
            })
        })
        .optional()?
        .ok_or_else(|| Error::not_found(id))?;

    for (table, values) in [
        ("item_tags", &mut item.organization.tags),
        ("item_collections", &mut item.organization.collections),
    ] {
        *values = db::rows(
            connection,
            &format!("SELECT name FROM {table} WHERE item_id=?1"),
            [id],
            |r| r.get(0),
        )?;
        values.sort_by_key(|v| v.to_lowercase());
    }
    let keys = db::rows(
        connection,
        "SELECT key, is_primary FROM citation_keys WHERE item_id = ?1 ORDER BY created_at, key",
        [id],
        |row| Ok((row.get::<_, String>(0)?, row.get::<_, bool>(1)?)),
    )?;
    for (key, primary) in keys {
        if primary {
            item.key = key;
        } else {
            item.aliases.push(key);
        }
    }
    item.contributors = db::rows(
        connection,
        "SELECT role, given, family, particle, suffix, literal FROM contributors
         WHERE item_id = ?1 ORDER BY role, position",
        [id],
        |row| {
            Ok(Contributor {
                role: row.get(0)?,
                given: row.get(1)?,
                family: row.get(2)?,
                particle: row.get(3)?,
                suffix: row.get(4)?,
                literal: row.get(5)?,
            })
        },
    )?;
    item.identifiers = db::rows(
        connection,
        "SELECT scheme, value, normalized FROM identifiers WHERE item_id = ?1",
        [id],
        |row| {
            Ok(Identifier {
                scheme: row.get(0)?,
                value: row.get(1)?,
                normalized: row.get(2)?,
            })
        },
    )?;
    item.normalize_identifiers();
    item.relations = db::rows(
        connection,
        "SELECT r.type, r.target_id, k.key FROM item_relations r
         JOIN citation_keys k ON k.item_id = r.target_id AND k.is_primary = 1
         WHERE r.source_id = ?1",
        [id],
        |row| {
            Ok(Relation {
                relation: row.get(0)?,
                target: row.get(1)?,
                target_key: row.get(2)?,
            })
        },
    )?;
    sort_relations(&mut item.relations);
    item.corrections = db::rows(
        connection,
        "SELECT i.id, k.key FROM item_relations r
         JOIN items i ON i.id = r.source_id
         JOIN citation_keys k ON k.item_id = i.id AND k.is_primary = 1
         WHERE r.target_id = ?1 AND r.type = ?2 AND i.deleted_at IS NULL
         ORDER BY i.issued NULLS LAST, k.key",
        params![id, RelationType::IsCorrectionOf],
        |row| {
            Ok(Correction {
                id: row.get(0)?,
                key: row.get(1)?,
            })
        },
    )?;
    let overrides = db::rows(
        connection,
        "SELECT field, latex, snapshot FROM latex_overrides WHERE item_id = ?1",
        [id],
        |row| {
            let value = Override {
                latex: row.get(1)?,
                snapshot: row.get(2)?,
                stale: false,
            };
            Ok((row.get::<_, TextField>(0)?, value))
        },
    )?;
    item.overrides = overrides.into_iter().collect();
    item.attachments = db::rows(
        connection,
        "SELECT id, original_name, path, origin, media_type, label, is_primary, size, mtime_ns,
                sha256, created_at, provider, retrieved_at, download_identifier, folder
         FROM attachments WHERE item_id = ?1 ORDER BY seq",
        [id],
        |row| {
            Ok(Attachment {
                id: row.get(0)?,
                original_name: row.get(1)?,
                path: row.get(2)?,
                origin: row.get(3)?,
                media_type: row.get(4)?,
                label: row.get(5)?,
                primary: row.get(6)?,
                size: row.get(7)?,
                mtime_ns: row.get(8)?,
                sha256: row.get(9)?,
                created_at: row.get(10)?,
                provider: row.get(11)?,
                retrieved_at: row.get(12)?,
                download_identifier: row.get(13)?,
                folder: row.get(14)?,
            })
        },
    )?;
    item.refresh_overrides();
    Ok(item)
}

fn to_json(value: &impl Serialize) -> Result<String> {
    serde_json::to_string(value)
        .map_err(|error| Error::new(Kind::Failure, "serialization_failed", error.to_string()))
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::*;

    fn library(home: &Path) -> Library {
        let paths = Paths::resolve(|name| (name == "HOME").then(|| home.into())).unwrap();
        Library::open(paths, Config::default(), true).unwrap()
    }

    fn patch(json: &str) -> Patch {
        Patch::from_json(json).unwrap()
    }

    #[test]
    fn a_job_left_by_a_crash_runs_with_the_next_mutation() {
        let dir = tempfile::tempdir().unwrap();
        let mut library = library(dir.path());
        let added = library
            .add(&patch(r#"{"type":"book","title":"One"}"#), false)
            .unwrap();
        let bibliography = dir.path().join("Library/references.bib");
        std::fs::remove_file(&bibliography).unwrap();

        // State after a commit whose process died before exporting.
        let targets = library.automatic_targets().unwrap();
        enqueue(&library.connection, &targets).unwrap();

        // Reads leave the job alone. A mutation that changes nothing still picks it up.
        library.show(&added.value.item.id).unwrap();
        assert!(!bibliography.exists());
        let same = library
            .update(&added.value.item.id, &Patch::default(), None, false)
            .unwrap();
        assert!(!same.value.changed);
        assert!(bibliography.exists());
    }

    #[test]
    fn the_schema_allows_one_primary_key_per_item() {
        let dir = tempfile::tempdir().unwrap();
        let mut library = library(dir.path());
        let added = library
            .add(&patch(r#"{"type":"book","title":"One"}"#), false)
            .unwrap();
        let result = library.connection.execute(
            "INSERT INTO citation_keys (key, item_id, is_primary, created_at) VALUES ('x', ?1, 1, '')",
            [&added.value.item.id],
        );
        assert!(result.is_err());
    }
}
