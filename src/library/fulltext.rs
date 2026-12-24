//! Explicit local PDF text extraction. Never include extracted text in item JSON or exports.
use super::*;
use std::fs::{self, File};
use std::io::Read;
use std::os::unix::fs::MetadataExt;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const MAX_BYTES: u64 = 16 * 1024 * 1024;

fn failed(reason: impl std::fmt::Display) -> Error {
    Error::new(
        Kind::Failure,
        "pdf_extraction_failed",
        format!("pdftotext: {reason}"),
    )
}

/// Run Poppler without a shell and bound both its output and running time.
fn extract(path: &Path, first_pages: bool) -> Result<String> {
    // Reject directories and named pipes before a blocking open.
    stamp(path)?;
    let file = File::open(path).map_err(|e| Error::io(path.display(), &e))?;
    if !file.metadata().map_err(failed)?.is_file() {
        return Err(Error::invalid("Expected a PDF file"));
    }
    let mut cmd = Command::new("pdftotext");
    if first_pages {
        cmd.args(["-l", "2"]);
    }
    let mut child = cmd
        .args(["-enc", "UTF-8", "-", "-"])
        .stdin(file)
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| failed(format!("cannot run Poppler ({e})")))?;
    let pipe = child.stdout.take().expect("piped stdout");
    let reader = std::thread::spawn(move || {
        let mut bytes = Vec::new();
        pipe.take(MAX_BYTES + 1).read_to_end(&mut bytes)?;
        Ok::<_, std::io::Error>(bytes)
    });
    let deadline = Instant::now() + Duration::from_secs(45);
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(20)),
            other => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(other
                    .err()
                    .map_or_else(|| failed("extraction timed out"), failed));
            }
        }
    };
    let bytes = reader
        .join()
        .map_err(|_| failed("output reader failed"))?
        .map_err(failed)?;
    if bytes.len() as u64 > MAX_BYTES {
        return Err(failed("text exceeds 16 MiB"));
    }
    if !status.success() {
        return Err(failed(format!("cannot read {}", path.display())));
    }
    let body = String::from_utf8_lossy(&bytes).replace('\0', " ");
    if body.trim().is_empty() {
        return Err(failed("no readable text; scanned documents may need OCR"));
    }
    Ok(body)
}

pub fn doi_candidates(path: &Path) -> Result<Vec<String>> {
    let text = extract(path, true)?.to_lowercase();
    let mut found = Vec::new();
    let mut seen = BTreeSet::new();
    for doi in crate::pdf::check::dois(&text) {
        if seen.insert(doi) {
            found.push(doi.to_string());
        }
    }
    Ok(found)
}

#[derive(Serialize, Debug, Default)]
pub struct IndexReport {
    pub indexed: usize,
    pub failures: Vec<Value>,
    pub dry_run: bool,
}

fn stamp(path: &Path) -> Result<(u64, u64, u64, i64, i64)> {
    let m = fs::metadata(path).map_err(|e| Error::io(path.display(), &e))?;
    if !m.is_file() {
        return Err(Error::invalid("Expected a regular file"));
    }
    Ok((m.dev(), m.ino(), m.len(), m.mtime(), m.mtime_nsec()))
}

impl Library {
    pub fn index_pdfs(&mut self, targets: &[String], dry_run: bool) -> Result<IndexReport> {
        let ids = if targets.is_empty() {
            self.search_ids("has:pdf", &Default::default())?
        } else {
            targets.to_vec()
        };
        let mut report = IndexReport {
            dry_run,
            ..Default::default()
        };
        let mut seen = BTreeSet::new();
        // Resolve every selector before writing any text. An invalid key must
        // not leave half the selection indexed.
        let mut work = Vec::new();
        for id in ids {
            let item = self.show(&id)?;
            require_active(&item)?;
            for file in item.attachments {
                if file.media_type == "application/pdf" && seen.insert(file.id.clone()) {
                    work.push((item.id.clone(), file));
                }
            }
        }
        for (id, file) in work {
            match self.index_pdf(&id, &file, dry_run) {
                Ok(()) => report.indexed += 1,
                Err(e) => report
                    .failures
                    .push(json!({"item_id":id,"path":file.name(),"error":e})),
            }
        }
        Ok(report)
    }

    fn index_pdf(&mut self, id: &str, file: &Attachment, dry: bool) -> Result<()> {
        let path = self.attachment_path(file)?;
        let before = stamp(&path)?;
        if dry {
            return Ok(());
        }
        let body = extract(&path, false)?;
        let _lock = LibraryLock::acquire(&self.paths, self.config.lock_timeout())?;
        let tx = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let seq: Option<i64> = tx
            .query_row(
                "SELECT a.seq FROM attachments a JOIN items i ON a.item_id=i.id
            WHERE a.item_id=?1 AND a.id=?2 AND a.path=?3 AND a.folder=?4 AND i.deleted_at IS NULL",
                params![id, file.id, file.path, file.folder],
                |r| r.get(0),
            )
            .optional()?;
        let Some(seq) = seq.filter(|_| stamp(&path).ok() == Some(before)) else {
            return Err(Error::conflict(
                "file_changed",
                "PDF changed while indexing. Retry.",
            ));
        };
        tx.execute("DELETE FROM pdf_fts WHERE rowid=?1", [seq])?;
        tx.execute(
            "INSERT INTO pdf_fts(rowid,body) VALUES(?1,?2)",
            params![seq, body],
        )?;
        tx.commit()?;
        Ok(())
    }
}
