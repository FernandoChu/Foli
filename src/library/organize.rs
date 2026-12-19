//! Organization views and saved queries shared by the terminal and command line.
use super::*;
use crate::model::label;
use serde::{Deserialize, Serialize};

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct SavedSearch {
    pub name: String,
    pub query: String,
    pub options: search::Options,
}

#[derive(Debug, Serialize)]
pub struct Group {
    pub name: String,
    pub count: usize,
}

impl Library {
    /// Count distinct active items at each level, even if a paper is filed under
    /// more than one child of the same collection.
    pub fn groups(&self, collections: bool) -> Result<Vec<Group>> {
        let table = if collections {
            "item_collections"
        } else {
            "item_tags"
        };
        let mut groups = BTreeMap::<String, (String, BTreeSet<i64>)>::new();
        let mut stmt = self.connection.prepare(&format!(
            "SELECT name,i.seq FROM {table} m
            JOIN items i ON i.id=m.item_id WHERE i.deleted_at IS NULL ORDER BY name"
        ))?;
        let mut rows = stmt.query([])?;
        while let Some(row) = rows.next()? {
            let name: String = row.get(0)?;
            let mut part = name.as_str();
            loop {
                let entry = groups
                    .entry(part.to_lowercase())
                    .or_insert_with(|| (part.to_string(), BTreeSet::new()));
                entry.1.insert(row.get(1)?);
                if !collections {
                    break;
                }
                let Some((parent, _)) = part.rsplit_once('/') else {
                    break;
                };
                part = parent;
            }
        }
        Ok(groups
            .into_values()
            .map(|(name, members)| Group {
                name,
                count: members.len(),
            })
            .collect())
    }

    pub fn saved_searches(&self) -> Result<Vec<SavedSearch>> {
        db::rows(
            &self.connection,
            "SELECT name,query,options FROM saved_searches ORDER BY name COLLATE NOCASE",
            [],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                ))
            },
        )?
        .into_iter()
        .map(|(name, query, options)| {
            let options = serde_json::from_str(&options)
                .map_err(|_| Error::invalid("Invalid saved search"))?;
            Ok(SavedSearch {
                name,
                query,
                options,
            })
        })
        .collect()
    }
    pub fn saved_search(&self, name: &str) -> Result<SavedSearch> {
        let canonical = label(name, false)?;
        self.saved_searches()?
            .into_iter()
            .find(|s| s.name == canonical)
            .ok_or_else(|| {
                Error::new(
                    Kind::NotFound,
                    "search_not_found",
                    format!("No saved search named '{name}'"),
                )
            })
    }
    pub fn save_search(&mut self, mut saved: SavedSearch, dry: bool) -> Result<SavedSearch> {
        saved.name = label(&saved.name, false)?;
        saved.options.limit = None;
        saved.options.offset = 0;
        self.search_ids(&saved.query, &saved.options)?;
        let options = to_json(&saved.options)?;
        if !dry {
            let _lock = LibraryLock::acquire(&self.paths, self.config.lock_timeout())?;
            self.connection.execute(
                "INSERT INTO saved_searches(name,query,options) VALUES(?1,?2,?3)
                ON CONFLICT(name) DO UPDATE SET query=excluded.query,options=excluded.options",
                params![saved.name, saved.query, options],
            )?;
        }
        Ok(saved)
    }
    pub fn remove_search(&mut self, name: &str, dry: bool) -> Result<()> {
        let _lock = if dry {
            None
        } else {
            Some(LibraryLock::acquire(
                &self.paths,
                self.config.lock_timeout(),
            )?)
        };
        let name = self.saved_search(name)?.name;
        if !dry {
            self.connection
                .execute("DELETE FROM saved_searches WHERE name=?1", [name])?;
        }
        Ok(())
    }

    pub fn export_collection(&self, name: &str, format: Format) -> Result<Rendered> {
        let snapshot = self.connection.unchecked_transaction()?;
        render_collection(&snapshot, name, format)
    }
}

pub(super) fn render_collection(db: &Connection, name: &str, format: Format) -> Result<Rendered> {
    let name = label(name, true)?;
    let options = search::Options {
        sort: search::Sort::Key,
        ..Default::default()
    };
    let ids = search::matching(db, &format!("collection:\"{name}\""), &options)?;
    let mut items = ids
        .iter()
        .map(|id| load(db, id))
        .collect::<Result<Vec<_>>>()?;
    items.sort_by(|a, b| a.key.cmp(&b.key));
    bib::render(&items, format)
}
