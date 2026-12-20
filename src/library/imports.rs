//! Resolve inputs before taking a writer lock. A batch uses one export and one
//! transaction with a savepoint per entry, including when previewed in memory.
use super::*;
use crate::model::{Role, Scheme};
use crate::{bib_import, providers};
use sha2::{Digest, Sha256};

#[derive(Debug, Clone)]
pub struct Draft {
    pub input: Option<String>,
    pub patch: Result<Patch>,
    source: Option<(Value, Value)>,
}

impl Draft {
    fn bibliography(mut patch: Result<Patch>) -> Self {
        // A bibliography is user input. Its nonempty fields are protected
        // when the user later requests the first online refresh.
        let source = patch
            .as_mut()
            .ok()
            .and_then(|p| p.extra.remove(bib_import::SOURCE))
            .map(|raw| (raw, Value::Null));
        Self {
            input: None,
            patch,
            source,
        }
    }

    fn fetched(input: &str, mut patch: Result<Patch>) -> Self {
        let source = patch.as_mut().ok().and_then(|p| {
            let mut raw = p.extra.remove(bib_import::SOURCE)?;
            raw["input"] = json!(input);
            Some((raw, metadata(p).ok()?))
        });
        Self {
            input: Some(input.into()),
            patch,
            source,
        }
    }
}

fn metadata(patch: &Patch) -> Result<Value> {
    let mut item = Item::new(
        String::new(),
        patch.item_type.unwrap_or(ItemType::JournalArticle),
        String::new(),
    );
    item.apply(patch)?;
    Ok(fields(&item))
}

fn fields(item: &Item) -> Value {
    let mut data =
        json!({"type":item.item_type,"issued":item.issued,"contributors":item.contributors});
    for field in TextField::ALL {
        data[field.as_str()] = json!(item.text(*field));
    }
    data
}

fn fingerprint(source: &Value) -> Option<Vec<u8>> {
    (source["provider"] == "bibliography")
        .then(|| Sha256::digest(source.to_string().as_bytes()).to_vec())
}

fn record(db: &Connection, id: &str, source: &Value, baseline: &Value) -> Result<()> {
    db.execute("INSERT INTO import_history(item_id,fetched_at,source,baseline,fingerprint) VALUES (?1,?2,?3,?4,?5)",
        params![id,db::now(db)?,to_json(source)?,to_json(baseline)?,fingerprint(source)])?;
    Ok(())
}

pub type Batch = Vec<Result<Added>>;

impl Library {
    pub fn history(&self, selector: &str) -> Result<Vec<Value>> {
        let db = self.connection.unchecked_transaction()?;
        let id = resolve(&db, selector)?;
        let rows = db::rows(
            &db,
            "SELECT fetched_at,source FROM import_history WHERE item_id=?1 ORDER BY seq DESC",
            [id],
            |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
        )?;
        rows.into_iter()
            .map(|(at, source)| {
                let value: Value = serde_json::from_str(&source)
                    .map_err(|_| Error::invalid("invalid import history"))?;
                Ok(json!({"fetched_at":at,"source":value}))
            })
            .collect()
    }

    pub fn prepare(&self, input: &str, bibliography: bool) -> Result<Vec<Draft>> {
        let input = input.trim_start_matches('\u{feff}').trim();
        let drafts = if bibliography {
            bib_import::parse(input)
                .into_iter()
                .map(Draft::bibliography)
                .collect()
        } else {
            self.identifiers(input, providers::lookup)
        };
        if drafts.is_empty() {
            return Err(Error::invalid("no entries to import"));
        }
        Ok(drafts)
    }

    fn identifiers(
        &self,
        input: &str,
        fetch: impl Fn(&Identifier) -> Result<Patch> + Sync,
    ) -> Vec<Draft> {
        // Reserve positions before dispatching. Fetch each normalized ID once.
        let mut slots = BTreeMap::new();
        let mut tasks = Vec::new();
        let mut results = Vec::new();
        let mut order = Vec::new();
        for line in input.lines().map(str::trim).filter(|s| !s.is_empty()) {
            let id = match providers::identify(line) {
                Ok(id) => id,
                Err(e) => {
                    order.push((line, results.len()));
                    results.push(Err(e));
                    continue;
                }
            };
            let slot = *slots
                .entry((id.scheme, id.normalized.clone()))
                .or_insert_with(|| {
                    let index = results.len();
                    let existing = self.connection.query_row(
                        "SELECT EXISTS(SELECT 1 FROM identifiers n JOIN items i ON n.item_id=i.id
                            WHERE scheme=?1 AND normalized=?2 AND (scheme!='isbn' OR i.type='book'))",
                        params![id.scheme, id.normalized],
                        |row| row.get::<_, bool>(0),
                    );
                    results.push(match existing {
                        Err(e) => Err(e.into()),
                        Ok(true) => Ok(Patch {
                            identifiers: Some(vec![id]),
                            ..Patch::default()
                        }),
                        Ok(false) => {
                            tasks.push((index, id));
                            Err(Error::invalid("lookup did not finish"))
                        }
                    });
                    index
                });
            order.push((line, slot));
        }
        // One worker per provider keeps API requests paced and prevents a slow
        // arXiv response from blocking DOI lookups (or vice versa).
        std::thread::scope(|scope| {
            let workers: Vec<_> = [Scheme::Doi, Scheme::Arxiv, Scheme::Isbn, Scheme::Pmid]
                .into_iter()
                .map(|scheme| {
                    let fetch = &fetch;
                    let tasks = &tasks;
                    scope.spawn(move || {
                        tasks
                            .iter()
                            .filter(|(_, id)| id.scheme == scheme)
                            .map(|(i, id)| (*i, fetch(id)))
                            .collect::<Vec<_>>()
                    })
                })
                .collect();
            for worker in workers {
                for (index, result) in worker.join().expect("provider worker") {
                    results[index] = result;
                }
            }
        });
        order
            .into_iter()
            .map(|(line, i)| Draft::fetched(line, results[i].clone()))
            .collect()
    }

    pub fn import(&mut self, drafts: &[Draft], dry_run: bool) -> Result<Outcome<Batch>> {
        let automatic = self.automatic_downloads();
        let formula = self.config.citekeys.formula.clone();
        self.mutate(dry_run, |db| {
            let mut batch = Change {
                value: Vec::new(),
                touched: Vec::new(),
                warnings: Vec::new(),
            };
            for draft in drafts {
                db.execute_batch("SAVEPOINT entry")?;
                let saved = insert(db, draft, &formula).and_then(|change| {
                    if automatic
                        && draft.input.is_some()
                        && change.value.created
                        && change
                            .value
                            .item
                            .identifiers
                            .iter()
                            .any(|id| matches!(id.scheme, Scheme::Doi | Scheme::Arxiv))
                    {
                        downloads::enqueue(db, &change.value.item.id, None)?;
                    }
                    Ok(change)
                });
                match saved {
                    Ok(change) => {
                        batch.touched.extend(change.touched);
                        batch.warnings.extend(change.warnings);
                        batch.value.push(Ok(change.value));
                    }
                    Err(e) => {
                        db.execute_batch("ROLLBACK TO entry")?;
                        batch.value.push(Err(e));
                    }
                }
                db.execute_batch("RELEASE entry")?;
            }
            Ok(batch)
        })
    }
}

fn insert(db: &Connection, draft: &Draft, formula: &str) -> Result<Change<Added>> {
    let patch = draft.patch.as_ref().map_err(Clone::clone)?;
    if let Some((source, _)) = &draft.source
        && let Some(hash) = fingerprint(source)
        && let Some(id) = db
            .query_row(
                "SELECT item_id FROM import_history WHERE fingerprint=?1 AND source=?2 LIMIT 1",
                params![hash, to_json(source)?],
                |r| r.get::<_, String>(0),
            )
            .optional()?
    {
        return existing(db, &id);
    }
    // Revalidate the match under the writer lock. It may have changed during review.
    let mut change = if patch.item_type.is_none() && draft.input.is_some() {
        let mut probe = Item::new(String::new(), ItemType::Book, String::new());
        probe.identifiers = patch.identifiers.clone().unwrap_or_default();
        let ids = duplicates(db, &probe)?;
        let id = match ids.len() {
            1 => ids.first().unwrap(),
            0 => {
                return Err(Error::conflict(
                    "missing_match",
                    "the previous match changed, retry lookup",
                ));
            }
            _ => {
                return Err(Error::conflict(
                    "ambiguous_match",
                    "multiple items match this identifier",
                )
                .details(json!({"ids":ids})));
            }
        };
        existing(db, id)?
    } else {
        add_item(db, patch, formula)?
    };
    let item = &change.value.item;
    if change.value.created {
        if let Some((raw, baseline)) = &draft.source {
            record(db, &item.id, raw, baseline)?;
        }
        for key in likely_matches(db, item)? {
            change.warnings.push(Warning::new(
                "possible_duplicate",
                format!("{} may duplicate {key} (title, author and year)", item.key),
                &item.id,
            ));
        }
    } else if let Some(key) = &patch.key
        && key != &item.key
    {
        change.warnings.push(Warning::new(
            "existing_key",
            format!(
                "existing identifier keeps key {} instead of {key}",
                item.key
            ),
            &item.id,
        ));
    }
    Ok(change)
}

fn likely_matches(db: &Connection, item: &Item) -> Result<Vec<String>> {
    let Some(year) = item.year else {
        return Ok(vec![]);
    };
    let Some(person) = item.with_role(Role::Author).next() else {
        return Ok(vec![]);
    };
    let name = person.family.as_ref().or(person.literal.as_ref());
    let fold = |s: &str| {
        s.chars()
            .filter(|c| c.is_alphanumeric())
            .flat_map(char::to_lowercase)
            .collect::<String>()
    };
    let candidates = db::rows(
        db,
        "SELECT k.key,i.title,coalesce(c.family,c.literal)
        FROM items i JOIN citation_keys k ON i.id=k.item_id AND k.is_primary=1
        JOIN contributors c ON i.id=c.item_id AND c.role='author' AND c.position=0
        WHERE i.year=?1 AND i.id<>?2 AND i.deleted_at IS NULL ORDER BY k.key",
        params![year, item.id],
        |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
            ))
        },
    )?;
    let title = fold(item.title());
    Ok(candidates
        .into_iter()
        .filter(|(_, t, n)| fold(t) == title && name.is_some_and(|value| fold(n) == fold(value)))
        .map(|(key, ..)| key)
        .collect())
}

#[derive(Clone, Debug)]
pub struct Refresh {
    pub item: Item,
    pub changes: Vec<FieldConflict>,
    pub protected: Vec<FieldConflict>,
    source: Value,
    baseline: Value,
    patch: Patch,
}

impl Library {
    pub fn preview_refresh(&self, selector: &str) -> Result<Refresh> {
        let item = self.show(selector)?;
        require_active(&item)?;
        let preferred = match item.item_type {
            ItemType::Preprint => Scheme::Arxiv,
            ItemType::Book => Scheme::Isbn,
            _ if item.identifiers.iter().any(|id| id.scheme == Scheme::Pmid) => Scheme::Pmid,
            _ => Scheme::Doi,
        };
        let id = item
            .identifiers
            .iter()
            .filter(|id| id.scheme != Scheme::Isbn || item.item_type == ItemType::Book)
            .min_by_key(|id| id.scheme != preferred)
            .ok_or_else(|| Error::invalid("refresh requires a DOI, arXiv ID, PMID or book ISBN"))?;
        let patch = providers::lookup(id)?;
        self.compare_refresh(item, patch)
    }

    fn compare_refresh(&self, item: Item, mut incoming: Patch) -> Result<Refresh> {
        let last: Option<String> = self
            .connection
            .query_row(
                "SELECT baseline FROM import_history WHERE item_id=?1 ORDER BY seq DESC LIMIT 1",
                [&item.id],
                |r| r.get(0),
            )
            .optional()?;
        let previous: Value = last
            .map(|s| serde_json::from_str(&s))
            .transpose()
            .map_err(|_| Error::invalid("invalid provider snapshot"))?
            .unwrap_or_default();
        let current = fields(&item);
        let baseline = metadata(&incoming)?;
        let source = incoming
            .extra
            .remove(bib_import::SOURCE)
            .unwrap_or_default();
        let mut protected = Vec::new();
        let mut changes = Vec::new();
        let mut accepted = serde_json::Map::new();
        // Only update fields still matching the previous provider value. For
        // manual records, allow filling gaps. Never delete missing fields.
        for (field, new) in baseline.as_object().unwrap() {
            let old = &current[field];
            if new == old || new.is_null() || new.as_array().is_some_and(Vec::is_empty) {
                continue;
            }
            let difference = FieldConflict {
                field: field.clone(),
                target: old.clone(),
                source: new.clone(),
            };
            let empty = old.is_null() || old.as_array().is_some_and(Vec::is_empty);
            let overridden =
                TextField::parse(field).is_some_and(|f| item.overrides.contains_key(&f));
            if !overridden && (previous[field] == *old || previous.is_null() && empty) {
                changes.push(difference);
                accepted.insert(field.clone(), new.clone());
            } else {
                protected.push(difference);
            }
        }
        let patch = Patch::from_json(&Value::Object(accepted).to_string())?;
        Ok(Refresh {
            item,
            changes,
            protected,
            source,
            baseline,
            patch,
        })
    }

    pub fn apply_refresh(&mut self, preview: &Refresh, dry_run: bool) -> Result<Outcome<Changed>> {
        self.mutate(dry_run, |db| {
            let before = load(db, &preview.item.id)?;
            require_active(&before)?;
            require_revision(&before, Some(preview.item.revision))?;
            let mut item = before.clone();
            item.apply(&preview.patch)?;
            record(db, &item.id, &preview.source, &preview.baseline)?;
            finish_change(db, &before, item, &before.key, vec![])
        })
    }
}

pub fn looks_like_bib(input: &str) -> bool {
    input.lines().any(|line| {
        line.trim_start_matches(['\u{feff}', ' ', '\t'])
            .starts_with('@')
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Condvar, Mutex};
    use std::time::Duration;
    use tempfile::{TempDir, tempdir};

    fn library() -> (TempDir, Library) {
        let dir = tempdir().unwrap();
        let paths = Paths::resolve(|key| (key == "HOME").then(|| dir.path().into())).unwrap();
        let library = Library::open(paths, Config::default(), true).unwrap();
        (dir, library)
    }
    fn fixture(id: &Identifier) -> Result<Patch> {
        let mut patch = Patch::from_json(
            r#"{"type":"journal_article","title":"Equivalent Categories",
            "contributors":[{"family":"Smith"}],"year":2020,"publisher":"Press",
            "extra":{"foli_source":{"provider":"fixture","response":{"title":"Equivalent Categories"}}}}"#,
        )?;
        patch.identifiers = Some(vec![id.clone()]);
        Ok(patch)
    }

    #[test]
    fn parallel_lookup_retains_input_order_deduplicates_and_isolates_failures() {
        let (_dir, mut lib) = library();
        let calls = Mutex::new(Vec::new());
        let ready = Condvar::new();
        let input = "https://doi.org/10.1038/nature14539\n1706.03762\n10.1038/NATURE14539\ninvalid\n10.1000/missing";
        let drafts = lib.identifiers(input, |id| {
            let mut log = calls.lock().unwrap();
            if id.scheme == Scheme::Doi && log.is_empty() {
                let (updated, timeout) = ready
                    .wait_timeout_while(log, Duration::from_secs(5), |calls| calls.is_empty())
                    .unwrap();
                assert!(!timeout.timed_out());
                log = updated;
            }
            log.push(id.scheme);
            ready.notify_one();
            if id.normalized.ends_with("missing") {
                Err(
                    Error::new(Kind::Failure, "provider_unavailable", "offline fixture")
                        .retryable(true),
                )
            } else {
                fixture(id)
            }
        });
        assert_eq!(
            calls.into_inner().unwrap(),
            [Scheme::Arxiv, Scheme::Doi, Scheme::Doi]
        );
        let preview = lib.import(&drafts, true).unwrap();
        assert!(lib.downloads().unwrap().is_empty());
        assert!(!lib.paths.home.join("Library/references.bib").exists());
        let result = lib.import(&drafts, false).unwrap();
        assert_eq!(lib.downloads().unwrap().len(), 2);
        assert_eq!(result.value.len(), 5);
        let added = |index: usize| result.value[index].as_ref().unwrap();
        assert_eq!(added(0).item.key, "smithEquivalentCategories2020");
        assert_eq!(added(1).item.key, "smithEquivalentCategories2020a");
        assert_eq!(
            preview.value[1].as_ref().unwrap().item.key,
            added(1).item.key
        );
        assert_eq!(added(0).item.id, added(2).item.id);
        assert!(!added(2).created);
        assert!(result.value[3].is_err());
        assert!(result.value[4].as_ref().unwrap_err().retryable);
        assert!(
            result
                .warnings
                .iter()
                .any(|w| w.code == "possible_duplicate")
        );
        let repeat = lib.identifiers("doi:10.1038/nature14539\narXiv:1706.03762v2", |_| {
            panic!("repeat hit the network")
        });
        let duplicate = lib.import(&repeat, false).unwrap();
        assert_eq!(lib.downloads().unwrap().len(), 2);
        assert!(duplicate.value.iter().all(|v| !v.as_ref().unwrap().created));
        assert_eq!(lib.search_ids("", &Default::default()).unwrap().len(), 2);
    }

    #[test]
    fn disabled_downloads_queue_nothing_on_identifier_import() {
        let (_dir, mut lib) = library();
        lib.config.downloads.on_identifier_import = false;
        let drafts = lib.identifiers("1706.03762v3", fixture);
        assert!(
            lib.import(&drafts, false).unwrap().value[0]
                .as_ref()
                .unwrap()
                .created
        );
        assert!(lib.downloads().unwrap().is_empty());
    }

    #[test]
    fn refresh_uses_the_provider_baseline_and_rechecks_revisions() {
        let (_dir, mut lib) = library();
        let drafts = lib.identifiers("1706.03762", fixture);
        let first = lib
            .import(&drafts, false)
            .unwrap()
            .value
            .remove(0)
            .unwrap()
            .item;
        let correction =
            Patch::from_json(r#"{"title":"Local correction","publisher":null}"#).unwrap();
        let local = lib
            .update(&first.id, &correction, None, false)
            .unwrap()
            .value
            .item;
        let mut update = fixture(&first.identifiers[0]).unwrap();
        update
            .text
            .insert(TextField::Title, Some("Provider title".into()));
        update
            .text
            .insert(TextField::Publisher, Some("Changed Press".into()));
        update.text.insert(TextField::Volume, Some("1".into()));
        update.year = Some(Some(2021));
        let review = lib.compare_refresh(local.clone(), update.clone()).unwrap();
        assert_eq!(review.changes.len(), 2);
        assert_eq!(review.protected.len(), 2);
        let preview = lib.apply_refresh(&review, true).unwrap().value.item;
        assert_eq!(lib.show(&first.id).unwrap(), local);
        assert_eq!(preview.year, Some(2021));
        assert_eq!(preview.key, first.key);
        assert_eq!(preview.title(), "Local correction");
        assert_eq!(preview.text(TextField::Publisher), None);
        lib.update(
            &first.id,
            &Patch::from_json(r#"{"volume":"2"}"#).unwrap(),
            None,
            false,
        )
        .unwrap();
        assert_eq!(
            lib.apply_refresh(&review, false).unwrap_err().code,
            "stale_revision"
        );
        let review = lib
            .compare_refresh(lib.show(&first.id).unwrap(), update)
            .unwrap();
        let result = lib.apply_refresh(&review, false).unwrap().value.item;
        assert_eq!(result.text(TextField::Volume), Some("2"));
        assert_eq!(result.year, Some(2021));
        assert_eq!(
            lib.connection
                .query_row("SELECT count(*) FROM import_history", [], |r| r
                    .get::<_, i64>(0))
                .unwrap(),
            2
        );
    }
}
