//! Work that must not block the input loop. Each job runs on its own thread with its own
//! library connection; the library lock puts the writes in order.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::PathBuf;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::thread::JoinHandle;
use std::time::Duration;

use super::app::{
    AttachForm,
    review::{Task, Update},
};
use crate::attachments::{AttachOptions, Attached};
use crate::bib::Rendered;
use crate::config::{Config, Format, Paths};
use crate::error::{Error, Kind, Result};
use crate::library::{Library, Outcome};
use crate::model::Patch;
use crate::{fsutil, launch};

#[derive(Debug)]
pub enum Job {
    Downloads,
    Download {
        id: String,
        cancel: bool,
        provider: Option<String>,
    },
    /// Waits for a PDF saved from the browser.
    Browser {
        id: String,
        source: crate::pdf::browser::Source,
    },
    Recover,
    Review {
        request: u64,
        task: Box<Task>,
    },
    Add(Patch),
    Update {
        id: String,
        revision: i64,
        patch: Patch,
    },
    Attach {
        form: Box<AttachForm>,
        path: PathBuf,
    },
    File {
        item: String,
        attachment: String,
        change: FileChange,
    },
    Open(PathBuf),
    OpenUrl(url::Url),
    Copy {
        text: String,
        what: String,
    },
    CopyEntries {
        ids: Vec<String>,
        format: Format,
    },
    Render {
        request: u64,
        ids: Vec<String>,
        format: Format,
    },
    WriteExport {
        path: PathBuf,
        text: String,
        force: bool,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileChange {
    Primary,
    Rename,
    Detach,
    /// Detach and remove the file from disk.
    Delete,
}

/// A finished change. `problem` reports something that needs attention although it was saved.
#[derive(Debug)]
pub struct Report {
    pub id: String,
    pub message: String,
    pub problem: Option<String>,
}

#[derive(Debug)]
pub enum Done {
    Requested(Result<String>),
    Review {
        request: u64,
        result: Box<Result<Update>>,
    },
    /// `created` is false when an identifier already belongs to another reference.
    Saved {
        created: bool,
        result: Result<Report>,
    },
    Attached {
        form: Box<AttachForm>,
        result: Result<Report>,
    },
    FileChanged(Result<Report>),
    Rendered {
        request: u64,
        result: Result<Rendered>,
    },
    ExportWritten(Result<String>),
    /// Opening and copying.
    Finished(Result<String>),
    Crashed,
}

pub struct Jobs {
    paths: Paths,
    config: Config,
    sender: Sender<(bool, Done)>,
    receiver: Receiver<(bool, Done)>,
    threads: Vec<JoinHandle<()>>,
    /// Jobs whose result has not been received yet.
    pending: usize,
    detachable: usize,
}

impl Jobs {
    pub fn new(paths: Paths, config: Config) -> Self {
        let (sender, receiver) = channel();
        Self {
            paths,
            config,
            sender,
            receiver,
            threads: Vec::new(),
            pending: 0,
            detachable: 0,
        }
    }

    pub fn set_formula(&mut self, text: String) {
        self.config.citekeys.formula = text;
    }

    pub fn start(&mut self, job: Job) {
        let (paths, config) = (self.paths.clone(), self.config.clone());
        let sender = self.sender.clone();
        self.threads.retain(|thread| !thread.is_finished());
        let detachable = matches!(job, Job::Downloads | Job::Browser { .. })
            || matches!(&job,Job::Review{task,..} if !task.writing());
        self.detachable += usize::from(detachable);
        self.pending += 1;
        self.threads.push(std::thread::spawn(move || {
            let done = catch_unwind(AssertUnwindSafe(|| run(job, paths, config)));
            let _ = sender.send((detachable, done.unwrap_or(Done::Crashed)));
        }));
    }

    /// Discarded lookups are read-only. Downloads are persistent and can be
    /// resumed on startup. Neither should hold up quitting or a pending save.
    pub fn pending_on_exit(&self) -> usize {
        self.pending - self.detachable
    }

    pub fn pending(&self) -> usize {
        self.pending
    }

    pub fn poll(&mut self) -> Option<Done> {
        let (detachable, done) = self.receiver.try_recv().ok()?;
        self.detachable -= usize::from(detachable);
        self.pending -= 1;
        Some(done)
    }

    pub fn wait(&mut self, limit: Duration) -> Option<Done> {
        if self.pending == 0 {
            return None;
        }
        let (detachable, done) = self.receiver.recv_timeout(limit).ok()?;
        self.detachable -= usize::from(detachable);
        self.pending -= 1;
        Some(done)
    }
}

fn run(job: Job, paths: Paths, config: Config) -> Done {
    let open = |write: bool| Library::open(paths.clone(), config.clone(), write);
    match job {
        Job::Download {
            id,
            cancel,
            provider,
        } => {
            let result = open(true)
                .and_then(|mut lib| {
                    lib.request_download_from(&id, cancel, false, provider.as_deref())
                })
                .map(|d| d.summary());
            if cancel {
                Done::Finished(result)
            } else {
                Done::Requested(result)
            }
        }
        Job::Browser { id, source } => Done::Finished(open(true).and_then(|mut lib| {
            let mut open_page = |url: &url::Url| {
                launch::open_url(&config, &paths, url.as_str()).map_err(|error| error.message)
            };
            let job = lib.browser_download(&id, source, &mut open_page)?;
            Ok(format!("PDF  {}  ·  :downloads for details", job.summary()))
        })),
        Job::Downloads => Done::Finished(open(true).and_then(|mut lib| {
            lib.resume_downloads()?;
            let last = lib.downloads()?.pop();
            Ok(last.map_or_else(
                || "Download queue empty".to_owned(),
                |job| format!("PDF  {}  ·  :downloads for details", job.summary()),
            ))
        })),
        Job::Recover => Done::Finished(open(true).and_then(|lib| {
            let report = lib.recover()?;
            if let Some(e) = report.error(Kind::Failure) {
                return Err(e);
            }
            Ok(format!(
                "Recovered {} automatic exports",
                report.written.len()
            ))
        })),
        Job::Review { request, task } => Done::Review {
            request,
            result: Box::new(open(task.writing()).and_then(|mut lib| task.run(&mut lib))),
        },
        Job::Add(patch) => {
            let result = open(true).and_then(|mut library| library.add(&patch, false));
            let created = result
                .as_ref()
                .map_or(true, |outcome| outcome.value.created);
            let result = result.map(|outcome| {
                let item = &outcome.value.item;
                let message = if created {
                    format!("Added {}", item.key)
                } else {
                    format!(
                        "Not saved: {} already has one of these identifiers",
                        item.key
                    )
                };
                report(item.id.clone(), message, &outcome)
            });
            Done::Saved { created, result }
        }
        Job::Update {
            id,
            revision,
            patch,
        } => {
            let result = open(true)
                .and_then(|mut library| library.update(&id, &patch, Some(revision), false))
                .map(|outcome| {
                    let item = &outcome.value.item;
                    let message = format!("Saved {}", item.key);
                    report(item.id.clone(), message, &outcome)
                });
            Done::Saved {
                created: true,
                result,
            }
        }
        Job::Attach { form, path } => {
            let result = open(true).and_then(|mut library| {
                let outcome = match &form.relink {
                    Some(attachment) => library.relink(&form.item, attachment, &path, None, false),
                    None => {
                        let options = AttachOptions {
                            label: Some(form.label.text().to_string()),
                            primary: form.primary,
                            ..AttachOptions::default()
                        };
                        library.attach(&form.item, &path, &options)
                    }
                }?;
                let verb = match (&form.relink, outcome.value.changed) {
                    (Some(_), _) => "Relinked",
                    (None, true) => "Attached",
                    (None, false) => "Already attached:",
                };
                Ok(file_report(verb, &outcome))
            });
            Done::Attached { form, result }
        }
        Job::File {
            item,
            attachment,
            change,
        } => Done::FileChanged(open(true).and_then(|mut library| {
            let (verb, outcome) = match change {
                FileChange::Primary => (
                    "Primary file:",
                    library.set_attachment(&item, &attachment, true, None, None, false)?,
                ),
                FileChange::Rename => (
                    "Renamed to",
                    library.rename_attachment(&item, &attachment, None, false)?,
                ),
                FileChange::Detach => (
                    "Detached, file kept:",
                    library.detach(&item, &attachment, None, false)?,
                ),
                FileChange::Delete => {
                    let outcome = library.detach_and_delete(&item, &attachment, None, false)?;
                    (outcome.value.detach_verb(), outcome)
                }
            };
            Ok(file_report(verb, &outcome))
        })),
        Job::Open(path) => Done::Finished(
            launch::open_file(&config, &paths, &path)
                .map(|()| format!("Opened {}", path.display())),
        ),
        Job::OpenUrl(url) => Done::Finished(
            launch::open_url(&config, &paths, url.as_str()).map(|()| format!("Opened {url}")),
        ),
        Job::Copy { text, what } => {
            Done::Finished(launch::copy(&config, &paths, &text).map(|()| format!("Copied {what}")))
        }
        Job::CopyEntries { ids, format } => Done::Finished(
            open(false)
                .and_then(|library| library.export(&ids, format))
                .and_then(|rendered| {
                    launch::copy(&config, &paths, &rendered.text)?;
                    let mut message = format!("Copied {} bibliography entries", rendered.count);
                    if let Some(warning) = rendered.warnings.first() {
                        message.push_str(&format!(". {}", warning.message));
                    }
                    Ok(message)
                }),
        ),
        Job::Render {
            request,
            ids,
            format,
        } => Done::Rendered {
            request,
            result: open(false).and_then(|library| library.export(&ids, format)),
        },
        Job::WriteExport { path, text, force } => Done::ExportWritten(
            fsutil::save_export(&paths, &path, &text, force)
                .map(|()| format!("Wrote {}", path.display())),
        ),
    }
}

fn report<T>(id: String, message: String, outcome: &Outcome<T>) -> Report {
    let mut problems: Vec<&str> = outcome
        .warnings
        .iter()
        .map(|warning| warning.message.as_str())
        .collect();
    if let Some(error) = &outcome.export_error {
        problems.insert(0, &error.message);
    }
    Report {
        id,
        message,
        problem: (!problems.is_empty()).then(|| problems.join("; ")),
    }
}

fn file_report(verb: &str, outcome: &Outcome<Attached>) -> Report {
    let value = &outcome.value;
    let message = format!("{verb} {}", value.attachment.name());
    report(value.item.id.clone(), message, outcome)
}

pub fn crashed() -> Error {
    Error::new(
        Kind::Failure,
        "internal_error",
        "a background task failed unexpectedly; check the library before retrying",
    )
}
