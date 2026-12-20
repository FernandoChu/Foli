//! One download at a time per library. The kernel releases downloads.lock on exit.
//! Network IO never holds a library write lock. Each new attempt gets its own token,
//! so a cancelled worker cannot publish a file or update a replacement job.
use super::*;
use crate::model::{Scheme, bare_arxiv, bare_doi};
use crate::{attachments, pdf};
use std::fs::{self, File};
use std::os::unix::fs::OpenOptionsExt;
use std::time::{Duration, Instant};
use tempfile::{NamedTempFile, TempPath};

#[derive(Debug, Serialize)]
pub struct Download {
    pub item_id: String,
    pub key: String,
    #[serde(skip)]
    token: String,
    pub state: String,
    pub provider: Option<String>,
    pub bytes: u64,
    pub attempts: Vec<String>,
    pub attachment_id: Option<String>,
    pub updated_at: String,
}

impl Download {
    pub fn pending(&self) -> bool {
        matches!(self.state.as_str(), "queued" | "running")
    }

    pub fn summary(&self) -> String {
        let mut text = format!("{}  {}", self.key, self.state);
        if let Some(provider) = &self.provider {
            text.push_str(&format!("  {provider}  {} KiB", self.bytes / 1024));
        }
        for reason in &self.attempts {
            text.push_str(&format!("  {reason}"));
        }
        text
    }
}

pub(super) fn enqueue(db: &Connection, id: &str) -> Result<()> {
    db.execute(
        "INSERT INTO downloads(item_id,token,state,updated_at) VALUES(?1,?2,'queued',?3)
        ON CONFLICT(item_id) DO UPDATE SET token=excluded.token,state='queued',
          updated_at=excluded.updated_at,attempts='[]',provider=NULL,bytes=0,attachment_id=NULL
        WHERE downloads.state NOT IN ('queued','running')",
        params![id, Uuid::new_v4().to_string(), db::now(db)?],
    )?;
    Ok(())
}

fn list(db: &Connection, id: Option<&str>) -> Result<Vec<Download>> {
    db::rows(
        db,
        "SELECT d.item_id,k.key,d.token,d.state,d.provider,d.bytes,
                d.attempts,d.attachment_id,d.updated_at
        FROM downloads d JOIN citation_keys k ON k.item_id=d.item_id AND k.is_primary=1
        WHERE (?1 IS NULL OR d.item_id=?1) ORDER BY d.updated_at,d.rowid",
        [id],
        |row| {
            Ok(Download {
                item_id: row.get(0)?,
                key: row.get(1)?,
                token: row.get(2)?,
                state: row.get(3)?,
                provider: row.get(4)?,
                bytes: row.get(5)?,
                attempts: serde_json::from_str(&row.get::<_, String>(6)?).unwrap_or_default(),
                attachment_id: row.get(7)?,
                updated_at: row.get(8)?,
            })
        },
    )
}

fn status(db: &Connection, id: &str) -> Result<Download> {
    list(db, Some(id))?.pop().ok_or_else(|| {
        Error::new(
            Kind::NotFound,
            "no_download",
            "No download for this reference",
        )
    })
}

struct Paper {
    doi: Option<String>,
    arxiv: Option<String>,
    record: Option<String>,
    identifier: String,
}

impl Paper {
    fn for_item(db: &Connection, item: &Item) -> Result<Self> {
        require_active(item)?;
        let find = |scheme| item.identifiers.iter().find(|i| i.scheme == scheme);
        let mut doi = find(Scheme::Doi).map(|i| bare_doi(&i.value).to_owned());
        let arxiv = find(Scheme::Arxiv).map(|i| bare_arxiv(&i.value).to_owned());
        let primary = find(Scheme::Arxiv)
            .or_else(|| find(Scheme::Doi))
            .ok_or_else(|| Error::invalid("PDF downloads require a DOI or arXiv ID"))?;
        let source: Option<String> = db
            .query_row(
                "SELECT source FROM import_history WHERE item_id=?1
             AND json_extract(source,'$.identifier')=?2
             ORDER BY seq DESC LIMIT 1",
                params![item.id, primary.normalized],
                |r| r.get(0),
            )
            .optional()?;
        let source: Value = source
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default();
        let mut record = None;
        if source["provider"] == "doi.org" {
            record = source["raw"].as_str().map(String::from);
        } else if doi.is_none() && source["provider"] == "arxiv" {
            doi = source["related_doi"]
                .as_str()
                .and_then(|s| crate::model::normalize_identifier(Scheme::Doi, s));
        }
        let identifier = arxiv.clone().unwrap_or_else(|| primary.normalized.clone());
        Ok(Self {
            doi,
            arxiv,
            record,
            identifier,
        })
    }

    fn attached<'a>(&self, item: &'a Item, root: &std::path::Path) -> Option<&'a Attachment> {
        item.attachments.iter().find(|a| {
            a.media_type == "application/pdf"
                && root.join(&a.path).is_file()
                && match &a.download_identifier {
                    Some(id) => id.eq_ignore_ascii_case(&self.identifier),
                    None => a
                        .label
                        .as_deref()
                        .is_none_or(|s| !s.to_lowercase().contains("supplement")),
                }
        })
    }
}

impl Library {
    pub fn automatic_downloads(&self) -> bool {
        self.config.downloads.on_identifier_import && !self.config.downloads.providers.is_empty()
    }

    pub fn downloads(&self) -> Result<Vec<Download>> {
        list(&self.connection, None)
    }

    pub fn request_download(
        &mut self,
        selector: &str,
        cancel: bool,
        dry: bool,
    ) -> Result<Download> {
        if !cancel && self.config.downloads.providers.is_empty() {
            return Err(Error::config("No download providers enabled"));
        }
        let root = self.attachment_dir()?;
        let change = self.mutate(dry, |db| {
            let id = resolve(db, selector)?;
            if cancel {
                let changed = db.execute(
                    "UPDATE downloads SET state='cancelled',updated_at=?2
                    WHERE item_id=?1 AND state IN ('queued','running')",
                    params![id, db::now(db)?],
                )?;
                if changed == 0 {
                    return Err(Error::conflict(
                        "not_pending",
                        "No pending download for this reference",
                    ));
                }
            } else {
                let item = load(db, &id)?;
                let paper = Paper::for_item(db, &item)?;
                enqueue(db, &id)?;
                if dry && let Some(a) = paper.attached(&item, &root) {
                    db.execute(
                        "UPDATE downloads SET state='skipped',attachment_id=?2
                        WHERE item_id=?1 AND state='queued'",
                        params![id, a.id],
                    )?;
                }
            }
            Ok(Change {
                value: status(db, &id)?,
                touched: vec![],
                warnings: vec![],
            })
        })?;
        Ok(change.value)
    }

    pub fn has_download_work(&self) -> Result<bool> {
        Ok(self.connection.query_row(
            "SELECT EXISTS(SELECT 1 FROM download_stage) OR
            EXISTS(SELECT 1 FROM downloads WHERE state IN ('queued','running'))",
            [],
            |r| r.get(0),
        )?)
    }

    fn worker_lock(&self) -> Result<File> {
        let file = File::options()
            .create(true)
            .write(true)
            .truncate(false)
            .open(self.paths.data_dir.join("downloads.lock"))
            .map_err(|e| Error::io("cannot open download lock", &e))?;
        file.lock()
            .map_err(|e| Error::io("cannot claim download worker", &e))?;
        Ok(file)
    }

    /// Wait for an existing worker or resume its interrupted request.
    pub fn run_download(&mut self, id: &str) -> Result<Download> {
        let _worker = self.worker_lock()?;
        self.clean_stage()?;
        let job = status(&self.connection, id)?;
        if !job.pending() {
            return Ok(job);
        }
        self.process(&job, |req, file, progress| pdf::fetch(req, file, progress))?;
        status(&self.connection, id)
    }

    /// Called once at TUI startup, and after accepting new jobs.
    pub fn resume_downloads(&mut self) -> Result<()> {
        {
            let _worker = self.worker_lock()?;
            self.clean_stage()?;
        }
        if !self.config.downloads.providers.is_empty() {
            for job in self.downloads()?.into_iter().filter(Download::pending) {
                self.run_download(&job.item_id)?;
            }
        }
        Ok(())
    }

    fn stage_path(&self, uuid: &str) -> Result<PathBuf> {
        let uuid = Uuid::parse_str(uuid).map_err(|_| Error::invalid("Invalid download stage"))?;
        Ok(self
            .attachment_dir()?
            .join(format!(".foli-download-{uuid}.part")))
    }

    fn clean_stage(&self) -> Result<()> {
        let uuid: Option<String> = self
            .connection
            .query_row("SELECT uuid FROM download_stage", [], |r| r.get(0))
            .optional()?;
        if let Some(uuid) = uuid {
            let path = self.stage_path(&uuid)?;
            match fs::symlink_metadata(&path) {
                Ok(m) if m.is_file() => fs::remove_file(&path)
                    .map_err(|e| Error::io("cannot clean up interrupted download", &e))?,
                Ok(_) => return Err(Error::invalid("Unexpected download staging path")),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(Error::io("cannot inspect download stage", &e)),
            }
            self.connection.execute("DELETE FROM download_stage", [])?;
        }
        Ok(())
    }

    fn stage(&self) -> Result<NamedTempFile> {
        let uuid = Uuid::new_v4().to_string();
        let path = self.stage_path(&uuid)?;
        fs::create_dir_all(self.attachment_dir()?)
            .map_err(|e| Error::io("cannot create attachment directory", &e))?;
        self.connection
            .execute("INSERT INTO download_stage(slot,uuid) VALUES(1,?1)", [uuid])?;
        let failed = |e| Error::io("cannot stage PDF", &e);
        let file = File::options()
            .read(true)
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&path)
            .map_err(failed)?;
        Ok(NamedTempFile::from_parts(
            file,
            TempPath::try_from_path(path).map_err(failed)?,
        ))
    }

    fn process<F>(&mut self, job: &Download, fetch: F) -> Result<()>
    where
        F: FnOnce(
            &pdf::Request<'_>,
            &mut File,
            &mut dyn FnMut(&str, u64) -> bool,
        ) -> std::result::Result<pdf::Success, pdf::Failure>,
    {
        let claimed = self.connection.execute(
            "UPDATE downloads SET state='running',provider=NULL,bytes=0,updated_at=?2
            WHERE token=?1 AND state IN ('queued','running')",
            params![job.token, db::now(&self.connection)?],
        )?;
        if claimed == 0 {
            return Ok(());
        }
        let mut attempts = vec![];
        let result = self.transfer(job, fetch, &mut attempts);
        if let Err(e) = result {
            attempts.push(e.message);
            self.connection.execute(
                "UPDATE downloads SET state='failed',attempts=?2,updated_at=?3
                WHERE token=?1 AND state='running'",
                params![job.token, to_json(&attempts)?, db::now(&self.connection)?],
            )?;
        }
        self.clean_stage()
    }

    fn transfer<F>(&mut self, job: &Download, fetch: F, attempts: &mut Vec<String>) -> Result<()>
    where
        F: FnOnce(
            &pdf::Request<'_>,
            &mut File,
            &mut dyn FnMut(&str, u64) -> bool,
        ) -> std::result::Result<pdf::Success, pdf::Failure>,
    {
        let db = &self.connection;
        let item = load(db, &job.item_id)?;
        let paper = Paper::for_item(db, &item)?;
        let root = self.attachment_dir()?;
        if let Some(existing) = paper.attached(&item, &root) {
            db.execute(
                "UPDATE downloads SET state='skipped',attachment_id=?2,updated_at=?3,
                attempts='[\"PDF already attached\"]' WHERE token=?1 AND state='running'",
                params![job.token, existing.id, db::now(db)?],
            )?;
            return Ok(());
        }
        let mut file = self.stage()?;
        let config = &self.config.downloads;
        let request = pdf::Request {
            doi: paper.doi.as_deref(),
            arxiv: paper.arxiv.as_deref(),
            doi_record: paper.record.as_deref(),
            providers: &config.providers,
            scihub_urls: &config.scihub_urls,
        };
        let mut last = None;
        let mut last_value = None;
        let mut progress_error = None;
        let mut progress = |provider: &str, bytes: u64| {
            if bytes > 0 && last.is_some_and(|t: Instant| t.elapsed() < Duration::from_millis(250))
            {
                return true;
            }
            last = Some(Instant::now());
            // While the server is idle, poll for cancellation without repeatedly
            // committing the same byte count and invalidating other windows.
            if last_value
                .as_ref()
                .is_some_and(|(p, n): &(String, u64)| p == provider && *n == bytes)
            {
                return match db.query_row(
                    "SELECT EXISTS(SELECT 1 FROM downloads WHERE token=?1 AND state='running')",
                    [&job.token],
                    |r| r.get(0),
                ) {
                    Ok(active) => active,
                    Err(e) => {
                        progress_error = Some(Error::from(e));
                        false
                    }
                };
            }
            last_value = Some((provider.to_string(), bytes));
            match db.execute(
                "UPDATE downloads SET provider=?2,bytes=?3 WHERE token=?1 AND state='running'",
                params![job.token, provider, bytes],
            ) {
                Ok(n) => n == 1,
                Err(e) => {
                    progress_error = Some(Error::from(e));
                    false
                }
            }
        };
        let result = fetch(&request, file.as_file_mut(), &mut progress);
        if let Some(e) = progress_error {
            return Err(e);
        }
        let success = match result {
            Ok(value) => value,
            Err(failure) => {
                let state = if failure.cancelled {
                    "cancelled"
                } else {
                    "failed"
                };
                db.execute(
                    "UPDATE downloads SET state=?2,attempts=?3,updated_at=?4
                    WHERE token=?1 AND state='running'",
                    params![job.token, state, to_json(&failure.attempts)?, db::now(db)?],
                )?;
                return Ok(());
            }
        };
        *attempts = success.attempts;
        let incoming = attachments::Downloaded::new(file, &success.provider, &paper.identifier)?;
        let template = self.config.attachments.filename.clone();
        let mut published = None;
        let result = self.mutate(false, |db| {
            let current = status(db, &item.id)?;
            if current.token != job.token || current.state != "running" {
                return Err(Error::conflict("cancelled", "Download cancelled"));
            }
            let latest = load(db, &item.id)?;
            let now = Paper::for_item(db, &latest)?;
            if now.doi != paper.doi || now.arxiv != paper.arxiv {
                return Err(Error::conflict(
                    "identifier_changed",
                    "Identifiers changed during download. Retry.",
                ));
            }
            let (id, state) = if let Some(existing) = paper.attached(&latest, &root) {
                (existing.id.clone(), "skipped")
            } else {
                incoming.publish(db, &latest, &root, &template, &mut published)?
            };
            db.execute(
                "UPDATE downloads SET state=?2,provider=?3,attempts=?4,
                attachment_id=?5,updated_at=?6,
                bytes=(SELECT size FROM attachments WHERE id=?5) WHERE token=?1",
                params![
                    job.token,
                    state,
                    success.provider,
                    to_json(attempts)?,
                    id,
                    db::now(db)?
                ],
            )?;
            Ok(Change {
                value: (),
                touched: vec![],
                warnings: vec![],
            })
        });
        attachments::discard_unless_saved(&result, published);
        result.map(|_| ())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use tempfile::TempDir;

    fn setup() -> (TempDir, Library, Download) {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::resolve(|s| (s == "HOME").then(|| dir.path().into())).unwrap();
        let mut lib = Library::open(paths, Config::default(), true).unwrap();
        let patch = Patch::from_json(
            r#"{"key":"x","type":"preprint","title":"Research",
                "identifiers":[{"scheme":"arxiv","value":"1706.03762v3"}]}"#,
        )
        .unwrap();
        lib.add(&patch, false).unwrap();
        let job = lib.request_download("x", false, false).unwrap();
        (dir, lib, job)
    }

    fn success() -> pdf::Success {
        pdf::Success {
            provider: "first_party".into(),
            attempts: vec![],
        }
    }

    #[test]
    fn publication_rechecks_version_collisions_primary_and_annotations() {
        let (dir, mut lib, job) = setup();
        let notes = dir.path().join("notes.txt");
        fs::write(&notes, "notes").unwrap();
        lib.attach("x", &notes, &Default::default()).unwrap();
        let root = lib.attachment_dir().unwrap();
        lib.config.attachments.filename = "{title}".into();
        let collision = root.join("Research.pdf");
        fs::write(&collision, "unrelated").unwrap();
        lib.process(&job, |req, file, progress| {
            assert_eq!(req.arxiv, Some("1706.03762v3"));
            assert!(progress("first_party", 0));
            file.write_all(b"validated bytes").unwrap();
            Ok(success())
        })
        .unwrap();
        assert_eq!(lib.downloads().unwrap()[0].state, "saved");
        let item = lib.show("x").unwrap();
        assert_eq!(item.attachments.len(), 2);
        let a = &item.attachments[1];
        assert_eq!(a.origin, crate::model::Origin::Downloaded);
        assert_eq!(a.provider.as_deref(), Some("first_party"));
        assert!(a.retrieved_at.is_some());
        assert!(!a.primary);
        assert_eq!(a.path, "Research (2).pdf");
        assert_eq!(fs::read_to_string(collision).unwrap(), "unrelated");
        let path = root.join(&a.path);
        fs::write(&path, "annotations").unwrap();
        let retry = lib.request_download("x", false, false).unwrap();
        lib.process(&retry, |_, _, _| panic!("already attached"))
            .unwrap();
        assert_eq!(lib.downloads().unwrap()[0].state, "skipped");
        assert_eq!(fs::read_to_string(path).unwrap(), "annotations");
        assert_eq!(fs::read_dir(root).unwrap().count(), 3);
    }

    #[test]
    fn cancel_during_transfer_blocks_even_a_late_success() {
        let (_dir, mut lib, job) = setup();
        let mut other = Library::open(lib.paths.clone(), lib.config.clone(), true).unwrap();
        lib.process(&job, |_, file, progress| {
            assert!(progress("first_party", 0));
            file.write_all(b"partial").unwrap();
            other.request_download("x", true, false).unwrap();
            assert!(!progress("scihub", 0));
            Ok(success())
        })
        .unwrap();
        assert_eq!(lib.downloads().unwrap()[0].state, "cancelled");
        lib.resume_downloads().unwrap();
        assert!(lib.show("x").unwrap().attachments.is_empty());
        assert!(!lib.has_download_work().unwrap());
        assert_eq!(
            fs::read_dir(lib.attachment_dir().unwrap()).unwrap().count(),
            0
        );
    }

    #[test]
    fn retry_resumes_interrupted_stages_and_preserves_unrelated_files() {
        let (_dir, mut lib, job) = setup();
        let mut part = lib.stage().unwrap();
        part.write_all(b"truncated").unwrap();
        let (_, path) = part.keep().unwrap();
        let unrelated = path.with_file_name(".foli-download-user.part");
        fs::write(&unrelated, "leave alone").unwrap();
        lib.connection
            .execute("UPDATE downloads SET state='running'", [])
            .unwrap();
        let mut resumed = Library::open(lib.paths.clone(), lib.config.clone(), true).unwrap();
        resumed.clean_stage().unwrap();
        assert!(!path.exists());
        assert!(unrelated.exists());
        resumed
            .process(&job, |_, _, _| {
                Err(pdf::Failure {
                    attempts: vec!["offline".into()],
                    cancelled: false,
                })
            })
            .unwrap();
        assert_eq!(resumed.downloads().unwrap()[0].state, "failed");
        let retry = resumed.request_download("x", false, false).unwrap();
        resumed
            .process(&retry, |_, file, _| {
                file.write_all(b"valid").unwrap();
                Ok(success())
            })
            .unwrap();
        assert_eq!(resumed.show("x").unwrap().attachments.len(), 1);
        assert_eq!(lib.run_download(&job.item_id).unwrap().state, "saved");
        assert_eq!(
            fs::read_dir(lib.attachment_dir().unwrap()).unwrap().count(),
            2
        );
    }
}
