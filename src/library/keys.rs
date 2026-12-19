//! A formula change affects future additions only. Changing stored keys
//! requires a separate action with a revision-checked preview.
use super::*;
use std::fs;

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct KeyChange {
    pub id: String,
    pub revision: i64,
    pub old: String,
    pub new: String,
    pub collision: bool,
}

fn plan(db: &Connection, ids: &[String], formula: &str) -> Result<Vec<KeyChange>> {
    let formula = Formula::parse(formula)?;
    let mut proposed = BTreeSet::new();
    let mut seen = BTreeSet::new();
    let mut changes = Vec::new();
    for selector in ids {
        let item = load(db, &resolve(db, selector)?)?;
        require_active(&item)?;
        if !seen.insert(item.id.clone()) {
            continue;
        }
        let base = formula.base_key(&item);
        let mut index = 0;
        let new = loop {
            let key = format!("{base}{}", citekey::suffix(index));
            citekey::validate_key(&key)?;
            if key_owner(db, &key, &item.id)?.is_none() && proposed.insert(key.to_ascii_lowercase())
            {
                break key;
            }
            index += 1;
        };
        changes.push(KeyChange {
            id: item.id,
            revision: item.revision,
            old: item.key,
            new,
            collision: index > 0,
        });
    }
    Ok(changes)
}

impl Library {
    pub fn formula(&self) -> &str {
        &self.config.citekeys.formula
    }

    pub fn preview_keys(&self, ids: &[String], formula: &str) -> Result<Vec<KeyChange>> {
        let snapshot = self.connection.unchecked_transaction()?;
        plan(&snapshot, ids, formula)
    }

    pub fn regenerate(&mut self, changes: &[KeyChange], formula: &str) -> Result<Outcome<usize>> {
        let ids = changes.iter().map(|c| c.id.clone()).collect::<Vec<_>>();
        self.mutate(false, |db| {
            if plan(db, &ids, formula)? != changes {
                return Err(Error::conflict(
                    "stale_revision",
                    "the key preview changed, preview again",
                ));
            }
            let mut touched = Vec::new();
            let mut undo = recovery::Undo::new("regenerate");
            for change in changes.iter().filter(|c| c.old != c.new) {
                let item = load(db, &change.id)?;
                finish_change(db, &item, item.clone(), &change.new, vec![])?;
                undo.push(&item);
                touched.push(change.id.clone());
            }
            undo.record(db)?;
            Ok(Change {
                value: touched.len(),
                touched,
                warnings: vec![],
            })
        })
    }

    pub fn save_formula(&mut self, formula: &str) -> Result<()> {
        Formula::parse(formula)?;
        let _lock = LibraryLock::acquire(&self.paths, self.config.lock_timeout())?;
        let path = self.paths.config_dir.join("config.toml");
        let fail = |e| Error::io(path.display(), &e);
        let current = Config::load(&self.paths)?;
        if current.citekeys.formula != self.formula() {
            return Err(Error::conflict(
                "formula_changed",
                "formula changed in another session. Reload before saving.",
            ));
        }
        let text = match fs::read_to_string(&path) {
            Ok(text) => text,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
            Err(e) => return Err(fail(e)),
        };
        let mut document = text
            .parse::<toml_edit::DocumentMut>()
            .map_err(|e| Error::config(e.to_string()))?;
        if !document.contains_key("citekeys") {
            document["citekeys"] = toml_edit::Item::Table(toml_edit::Table::new());
        }
        let mut value = toml_edit::Value::from(formula);
        if let Some(old) = document["citekeys"]
            .get("formula")
            .and_then(toml_edit::Item::as_value)
        {
            *value.decor_mut() = old.decor().clone();
        }
        document["citekeys"]["formula"] = toml_edit::Item::Value(value);
        let updated = document.to_string();
        toml::from_str::<Config>(&updated).map_err(|e| Error::config(e.to_string()))?;
        fs::create_dir_all(&self.paths.config_dir).map_err(fail)?;
        let dest = if path.is_symlink() {
            path.canonicalize().map_err(fail)?
        } else {
            path
        };
        fsutil::write_atomic(&dest, updated.as_bytes(), true)?;
        self.config.citekeys.formula = formula.to_string();
        Ok(())
    }
}
