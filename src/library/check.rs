//! Consistency checks use a private SQLite copy. File scans and FTS5's
//! integrity command never hold a transaction or lock on the live library.
use super::*;
use crate::attachments::digest;
use crate::model::normalize_identifier;
use std::fs::{self, File};
use std::io;
use std::path::{Component, Path};

#[derive(Debug, Serialize)]
pub struct Issue {
    pub code: &'static str,
    pub message: String,
    pub severity: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub attachment_id: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub matches: Vec<PathBuf>,
}

#[derive(Debug, Serialize)]
pub struct Report {
    pub ok: bool,
    pub items: usize,
    pub attachments: usize,
    pub issues: Vec<Issue>,
    pub diagnostics: Value,
}

impl Report {
    fn note(&mut self, code: &'static str, message: impl Into<String>, error: bool) -> usize {
        self.ok &= !error;
        self.issues.push(Issue {
            code,
            message: message.into(),
            severity: if error { "error" } else { "warning" },
            attachment_id: None,
            matches: vec![],
        });
        self.issues.len() - 1
    }

    pub fn lines(&self) -> Vec<String> {
        let mut lines = vec![format!(
            "{} references, {} attachments, {} findings",
            self.items,
            self.attachments,
            self.issues.len()
        )];
        for issue in &self.issues {
            lines.push(format!(
                "{} [{}] {}",
                issue.severity, issue.code, issue.message
            ));
            for path in &issue.matches {
                lines.push(format!("  Same content at {}", path.display()));
            }
        }
        lines
    }
}

impl Library {
    pub fn backup_directory(&self) -> Result<PathBuf> {
        self.config
            .backups
            .directory
            .as_deref()
            .map_or_else(|| Ok(self.paths.backups()), |path| self.paths.expand(path))
    }

    pub fn diagnostics(&self) -> Result<Value> {
        let db = &self.connection;
        let count = |sql| db.query_row(sql, [], |r| r.get::<_, i64>(0));
        let pending = db::rows(
            db,
            "SELECT job_type,target,state,attempts,last_error FROM pending_work ORDER BY job_type,target",
            [],
            |r| {
                Ok(
                    json!({"type":r.get::<_,String>(0)?,"target":r.get::<_,String>(1)?,"state":r.get::<_,String>(2)?,
                "attempts":r.get::<_,i64>(3)?,"error":r.get::<_,Option<String>>(4)?}),
                )
            },
        )?;
        Ok(json!({
            "foli_version":env!("CARGO_PKG_VERSION"),"sqlite_version":rusqlite::version(),
            "schema":count("PRAGMA user_version")?,
            "database":self.paths.database(),"database_exists":self.paths.database().is_file(),
            "configuration":self.paths.config_dir,"attachments_directory":self.attachment_dir()?,
            "attachment_folders":self.folders()?.named(),
            "backup_directory":self.backup_directory()?,
            "automatic_exports":self.automatic_targets()?.iter().map(Target::name).collect::<Vec<_>>(),
            "active":count("SELECT count(*) FROM items WHERE deleted_at IS NULL")?,
            "trash":count("SELECT count(*) FROM items WHERE deleted_at IS NOT NULL")?,
            "attachments":count("SELECT count(*) FROM attachments")?,
            "undo_steps":count("SELECT count(*) FROM undo_log")?,
            "downloads":self.downloads()?,
            "pending":pending
        }))
    }

    pub fn check(&self) -> Result<Report> {
        let snapshot = Library {
            connection: db::preview(&self.connection)?,
            paths: self.paths.clone(),
            config: self.config.clone(),
        };
        let db = &snapshot.connection;
        let mut report = Report {
            ok: true,
            items: 0,
            attachments: 0,
            issues: vec![],
            diagnostics: snapshot.diagnostics()?,
        };
        for line in db::rows(db, "PRAGMA integrity_check", [], |r| r.get::<_, String>(0))? {
            if line != "ok" {
                report.note("sqlite_integrity", line, true);
            }
        }
        for table in db::rows(db, "PRAGMA foreign_key_check", [], |r| {
            r.get::<_, String>(0)
        })? {
            report.note("foreign_key", format!("Broken reference in {table}"), true);
        }
        if let Err(e) = Formula::parse(self.formula()) {
            report.note("invalid_formula", e.message, true);
        }
        for job in report.diagnostics["pending"]
            .as_array()
            .cloned()
            .unwrap_or_default()
        {
            report.note(
                "pending_work",
                format!("{} {}. Run foli recover", job["type"], job["target"]),
                true,
            );
        }
        let mut bad_index = db
            .execute(
                "INSERT INTO items_fts(items_fts) VALUES ('integrity-check')",
                [],
            )
            .is_err();
        let orphan: bool = db.query_row(
            "SELECT EXISTS(SELECT rowid FROM items_fts EXCEPT SELECT seq FROM items)",
            [],
            |r| r.get(0),
        )?;
        bad_index |= orphan;
        let mut files = Vec::new();
        // Folded key -> owner. Case variants collide between references, but a
        // reference may keep a former spelling as an alias after a case-only rename.
        let mut keys = BTreeMap::new();
        for (seq, id) in db::rows(db, "SELECT seq,id FROM items ORDER BY seq", [], |r| {
            Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?))
        })? {
            report.items += 1;
            let item = match load(db, &id) {
                Ok(item) => item,
                Err(e) => {
                    report.note("invalid_item", format!("{id} {e}"), true);
                    continue;
                }
            };
            if item.title().is_empty() || item.key.is_empty() || item.revision < 1 {
                report.note(
                    "invalid_item",
                    format!("{id} needs a title, primary key and revision"),
                    true,
                );
            }
            for key in std::iter::once(&item.key).chain(&item.aliases) {
                let owner = keys
                    .entry(key.to_lowercase())
                    .or_insert_with(|| item.id.clone());
                if citekey::validate_key(key).is_err() || *owner != item.id {
                    report.note(
                        "invalid_key",
                        format!("Check citation key {key} for {id}"),
                        true,
                    );
                }
            }
            for identifier in &item.identifiers {
                if normalize_identifier(identifier.scheme, &identifier.value).as_ref()
                    != Some(&identifier.normalized)
                {
                    report.note(
                        "invalid_identifier",
                        format!(
                            "{} has an invalid {} identifier",
                            item.key,
                            identifier.scheme.as_str()
                        ),
                        true,
                    );
                }
            }
            for (field, value) in &item.overrides {
                if value.stale {
                    report.note(
                        "stale_override",
                        format!(
                            "{} has a stale LaTeX override for {}",
                            item.key,
                            field.as_str()
                        ),
                        true,
                    );
                }
            }
            if !item.attachments.is_empty()
                && item.attachments.iter().filter(|a| a.primary).count() != 1
            {
                report.note(
                    "primary_file",
                    format!("{} needs one primary file", item.key),
                    true,
                );
            }
            if !bad_index {
                bad_index = !index_matches(db, seq, &item).unwrap_or(false);
            }
            for attachment in item.attachments {
                files.push((item.key.clone(), attachment));
            }
        }
        if bad_index {
            report.note(
                "search_index",
                "Search index is inconsistent. Run foli check --rebuild-index",
                true,
            );
        }
        report.attachments = files.len();
        check_files(&self.folders()?, files, &mut report);
        if report.items > 0 {
            for target in snapshot.automatic_targets()? {
                let path = &target.path;
                match fs::metadata(path) {
                    Err(e) if e.kind() == io::ErrorKind::NotFound => {
                        report.note(
                            "missing_export",
                            format!("{} is missing. Run foli export --auto", path.display()),
                            false,
                        );
                    }
                    Ok(m) if m.is_file() => {
                        let rendered = match &target.collection {
                            Some(name) => snapshot.export_collection(name, target.format),
                            None => snapshot.export(&[], target.format),
                        };
                        if let Ok(rendered) = rendered {
                            let expected = format!("{MANAGED_HEADER}\n\n{}", rendered.text);
                            if m.len() != expected.len() as u64
                                || fs::read(path).as_deref().ok() != Some(expected.as_bytes())
                            {
                                report.note(
                                    "outdated_export",
                                    format!("{} differs from the library", path.display()),
                                    false,
                                );
                            }
                        }
                    }
                    _ => {
                        report.note(
                            "export_path",
                            format!("Cannot read {}", path.display()),
                            true,
                        );
                    }
                }
            }
        }
        Ok(report)
    }

    pub fn rebuild_index(&mut self, dry_run: bool) -> Result<usize> {
        let _lock;
        let mut preview;
        let connection = if dry_run {
            preview = db::preview(&self.connection)?;
            &mut preview
        } else {
            _lock = LibraryLock::acquire(&self.paths, self.config.lock_timeout())?;
            &mut self.connection
        };
        let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute("DELETE FROM items_fts", [])?;
        let ids = db::rows(&tx, "SELECT id FROM items", [], |r| r.get::<_, String>(0))?;
        for id in &ids {
            index(&tx, &load(&tx, id)?)?;
        }
        tx.execute("INSERT INTO items_fts(items_fts) VALUES('rebuild')", [])?;
        tx.execute(
            "INSERT INTO items_fts(items_fts) VALUES('integrity-check')",
            [],
        )?;
        tx.commit()?;
        Ok(ids.len())
    }
}

fn index_matches(db: &Connection, seq: i64, item: &Item) -> Result<bool> {
    let names = item
        .contributors
        .iter()
        .map(Contributor::display)
        .collect::<Vec<_>>()
        .join("\n");
    let keys = db::rows(
        db,
        "SELECT key FROM citation_keys WHERE item_id=?1",
        [&item.id],
        |r| r.get::<_, String>(0),
    )?
    .join("\n");
    Ok(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM items_fts WHERE rowid=?1 AND title=?2
        AND contributors=?3 AND abstract IS ?4 AND container_title IS ?5 AND keys=?6 AND tags=?7 AND collections=?8 AND notes=?9)",
        params![
            seq,
            item.title(),
            names,
            item.text(TextField::Abstract),
            item.text(TextField::ContainerTitle),
            keys,item.organization.tags.join("\n"),item.organization.collections.join("\n"),item.organization.notes
        ],
        |r| r.get(0),
    )?)
}

/// Only an explicitly linked file may itself be a symlink.
pub(super) fn regular(root: &Path, relative: &str, linked: bool) -> io::Result<PathBuf> {
    let mut path = root.to_owned();
    for component in Path::new(relative).components() {
        let Component::Normal(name) = component else {
            return Err(io::ErrorKind::InvalidInput.into());
        };
        path.push(name);
        if path.symlink_metadata()?.file_type().is_symlink()
            && !(linked && path == root.join(relative))
        {
            return Err(io::ErrorKind::InvalidInput.into());
        }
    }
    if !path.metadata()?.is_file() {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    Ok(path)
}

fn hash(path: &Path) -> io::Result<String> {
    digest(File::open(path)?, io::sink())
}

fn check_files(folders: &Folders, files: Vec<(String, Attachment)>, report: &mut Report) {
    let mut missing: BTreeMap<u64, Vec<(String, usize)>> = BTreeMap::new();
    let mut hashes: BTreeMap<PathBuf, String> = BTreeMap::new();
    for (key, a) in files {
        let Some(root) = folders.get(&a.folder) else {
            let index = report.note(
                "attachment_folder",
                format!(
                    "{key} — The folder of {} is not configured. Add '{}' under [attachments.folders]",
                    a.name(),
                    a.folder
                ),
                true,
            );
            report.issues[index].attachment_id = Some(a.id);
            continue;
        };
        let result =
            regular(root, &a.path, a.origin == crate::model::Origin::Linked).and_then(|p| {
                if let Some(value) = hashes.get(&p) {
                    return Ok(value.clone());
                }
                let value = hash(&p)?;
                hashes.insert(p, value.clone());
                Ok(value)
            });
        let index = match result {
            Ok(current) if current == a.sha256 => continue,
            Ok(_) => report.note(
                "attachment_modified",
                format!("{key} — {} changed outside Foli", a.name()),
                false,
            ),
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                let index = report.note(
                    "attachment_missing",
                    format!(
                        "{key} — {} is missing. Use foli attachment relink {key} {}",
                        a.name(),
                        a.id
                    ),
                    true,
                );
                missing
                    .entry(a.size as u64)
                    .or_default()
                    .push((a.sha256, index));
                index
            }
            Err(e) => report.note(
                "attachment_unreadable",
                format!("{key} — {} is unsafe or unreadable ({e})", a.name()),
                true,
            ),
        };
        report.issues[index].attachment_id = Some(a.id);
    }
    if missing.is_empty() {
        return;
    }
    // Only read potential matches when a file is missing. Never follow symlinks.
    let mut dirs: Vec<PathBuf> = folders.iter().map(|(_, root)| root.to_owned()).collect();
    while let Some(dir) = dirs.pop() {
        let Ok(entries) = fs::read_dir(dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            let path = entry.path();
            if kind.is_dir() {
                dirs.push(path);
                continue;
            }
            if !kind.is_file() {
                continue;
            }
            let Ok(info) = entry.metadata() else { continue };
            let Some(candidates) = missing.get(&info.len()) else {
                continue;
            };
            let Ok(digest) = hash(&path) else { continue };
            for (old, i) in candidates {
                if *old == digest {
                    report.issues[*i].matches.push(path.clone());
                }
            }
        }
    }
    for issue in &mut report.issues {
        issue.matches.sort();
    }
}
