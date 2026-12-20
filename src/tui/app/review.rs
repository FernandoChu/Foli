//! Review screens and their background operations. A late network result
//! belongs to its request and must never replace a newer editor or review.
use super::*;
use crate::library::recovery::{PurgeMode, Purged, Target};
use crate::library::{
    Added,
    imports::{Draft, Refresh, looks_like_bib},
    keys::KeyChange,
};

#[derive(Debug)]
pub enum Review {
    Purge {
        targets: Vec<Target>,
        records: Vec<Purged>,
        delete_files: bool,
        scroll: usize,
    },
    Report {
        title: String,
        lines: Vec<String>,
        scroll: usize,
        confirm: Option<Box<Task>>,
    },
    Input(Input),
    Note {
        target: Target,
        key: String,
        input: Input,
    },
    Batch(List),
    Metadata {
        preview: Box<Refresh>,
        scroll: usize,
    },
    Formula {
        input: Input,
        proposals: Result<Vec<KeyChange>>,
        scroll: usize,
    },
    Regenerate {
        changes: Vec<KeyChange>,
        scroll: usize,
    },
    Waiting {
        request: u64,
        previous: Option<Box<Review>>,
        writing: bool,
    },
}

#[derive(Debug)]
pub struct List {
    pub rows: Vec<Row>,
    pub cursor: usize,
}

#[derive(Debug)]
pub struct Row {
    pub draft: Draft,
    pub result: Result<Added>,
    pub selected: bool,
    pub note: String,
}

impl List {
    fn preview(library: &mut Library, drafts: Vec<Draft>) -> Result<Self> {
        let outcome = library.import(&drafts, true)?;
        let rows = drafts
            .into_iter()
            .zip(outcome.value)
            .map(|(draft, result)| {
                let mut note = String::new();
                let mut selected = false;
                if let Ok(added) = &result {
                    note = outcome
                        .warnings
                        .iter()
                        .filter(|w| w.item_id.as_ref() == Some(&added.item.id))
                        .map(|w| w.message.as_str())
                        .collect::<Vec<_>>()
                        .join(" ");
                    selected = added.created && note.is_empty();
                }
                Row {
                    draft,
                    result,
                    selected,
                    note,
                }
            })
            .collect();
        Ok(Self { rows, cursor: 0 })
    }
}

#[derive(Debug)]
pub enum Task {
    Bulk(Vec<Target>, Box<crate::model::Patch>),
    Note(Target, String),
    Correction {
        original: String,
        correction: String,
        remove: bool,
    },
    SaveSearch(crate::library::organize::SavedSearch),
    RemoveSearch(String),
    Index(Vec<String>),
    Doi(PathBuf),
    Check,
    Diagnostics,
    Backup,
    Trash(Vec<Target>, bool),
    PreviewPurge(Vec<Target>),
    Purge(Vec<Target>, BTreeSet<String>),
    Undo(String),
    Lookup(String),
    Recheck {
        drafts: Vec<Draft>,
        retry: Option<usize>,
    },
    Save(Vec<Draft>),
    Fetch(String),
    Apply(Box<Refresh>),
    Rename(Vec<KeyChange>, String),
    Formula(String),
}

#[derive(Debug)]
pub enum Update {
    Screen(Review),
    /// A message, a problem to report with it, and a reference to put the cursor on.
    Saved(String, Option<String>, Option<String>),
    Formula(String),
}

impl Task {
    pub fn writing(&self) -> bool {
        matches!(
            self,
            Self::Backup
                | Self::Bulk(..)
                | Self::Note(..)
                | Self::Correction { .. }
                | Self::Index(_)
                | Self::SaveSearch(_)
                | Self::RemoveSearch(_)
                | Self::Trash(..)
                | Self::Purge(..)
                | Self::Undo(_)
                | Self::Save(_)
                | Self::Apply(_)
                | Self::Rename(..)
                | Self::Formula(_)
        )
    }
    pub fn run(self, library: &mut Library) -> Result<Update> {
        let done = |message: String, error: Option<Error>| {
            Ok(Update::Saved(message, error.map(|e| e.message), None))
        };
        let report = |title: &str, lines: Vec<String>| {
            Ok(Update::Screen(Review::Report {
                title: title.to_owned(),
                lines,
                scroll: 0,
                confirm: None,
            }))
        };
        match self {
            Self::Bulk(targets, patch) => {
                let outcome = library.update_many(&targets, &patch, false)?;
                let count = outcome.value.iter().filter(|c| c.changed).count();
                done(
                    format!("Updated {count} reference(s)"),
                    outcome.export_error,
                )
            }
            Self::Correction {
                original,
                correction,
                remove,
            } => {
                let outcome =
                    library.set_correction(&original, &correction, remove, None, false)?;
                let verb = match (remove, outcome.value.changed) {
                    (true, true) => "Unlinked correction",
                    (true, false) => "No correction link for",
                    (false, true) => "Linked correction",
                    (false, false) => "Already linked correction",
                };
                let mut message = format!("{verb} {}", outcome.value.item.key);
                if let Some(warning) = outcome.warnings.first() {
                    message.push_str(&format!(". {}", warning.message));
                }
                done(message, outcome.export_error)
            }
            Self::Note(target, text) => {
                let patch = crate::model::Patch {
                    notes: Some(text),
                    ..Default::default()
                };
                let outcome = library.update(&target.selector, &patch, target.revision, false)?;
                done("Notes saved".into(), outcome.export_error)
            }
            Self::SaveSearch(saved) => {
                let search = library.save_search(saved, false)?;
                done(format!("Saved search {}", search.name), None)
            }
            Self::RemoveSearch(name) => {
                library.remove_search(&name, false)?;
                done(format!("Removed search {name}"), None)
            }
            Self::Index(ids) => {
                let result = library.index_pdfs(&ids, false)?;
                let mut lines = vec![format!("Indexed {} PDF(s)", result.indexed)];
                for f in &result.failures {
                    lines.push(format!("{}  {}", f["path"], f["error"]["message"]));
                }
                report("PDF text index", lines)
            }
            Self::Doi(path) => {
                let candidates = crate::library::fulltext::doi_candidates(&path)?;
                if candidates.is_empty() {
                    return Err(Error::invalid("No DOI found on the first two pages"));
                }
                Ok(Update::Screen(Review::Input(Input::multiline(
                    &candidates.join("\n"),
                ))))
            }
            Self::Check => {
                let result = library.check()?;
                report(
                    if result.ok {
                        "Library check complete"
                    } else {
                        "Library needs attention"
                    },
                    result.lines(),
                )
            }
            Self::Diagnostics => report(
                "Diagnostics",
                format!("{:#}", library.diagnostics()?)
                    .lines()
                    .map(String::from)
                    .collect(),
            ),
            Self::Backup => {
                let result = crate::backup::create(library, &library.backup_directory()?, false)?;
                report(
                    "Backup verified",
                    vec![
                        format!("{} references, {} files", result.items, result.files),
                        result.path.display().to_string(),
                    ],
                )
            }
            Self::Trash(targets, trash) => {
                let outcome = library.trash_many(&targets, trash, false)?;
                let verb = if trash { "Trashed" } else { "Restored" };
                done(
                    format!("{verb} {}. Use :undo to reverse.", outcome.value.len()),
                    outcome.export_error,
                )
            }
            Self::PreviewPurge(targets) => {
                let records = library.purge_many(&targets, PurgeMode::Preview)?.value;
                Ok(Update::Screen(Review::Purge {
                    targets,
                    records,
                    delete_files: false,
                    scroll: 0,
                }))
            }
            Self::Purge(targets, copies) => {
                let result = library.purge_many(&targets, PurgeMode::Confirmed(&copies))?;
                let removed: usize = result.value.iter().map(|record| record.removed.len()).sum();
                let kept: usize = result.value.iter().map(|record| record.kept.len()).sum();
                let count = result.value.len();
                let noun = if count == 1 {
                    "reference"
                } else {
                    "references"
                };
                let mut message = format!("Permanently deleted {count} {noun}");
                if removed + kept > 0 {
                    message.push_str(&format!("  ·  Files deleted {removed}, kept {kept}"));
                }
                done(message, result.export_error)
            }
            Self::Undo(token) => {
                let outcome = library.undo(Some(&token), false)?;
                done(
                    format!(
                        "Undid {} for {} references",
                        outcome.value.action,
                        outcome.value.keys.len()
                    ),
                    outcome.export_error,
                )
            }
            Self::Lookup(input) => {
                let drafts = library.prepare(&input, looks_like_bib(&input))?;
                Ok(Update::Screen(Review::Batch(List::preview(
                    library, drafts,
                )?)))
            }
            Self::Recheck { mut drafts, retry } => {
                if let Some(i) = retry
                    && let Some(input) = &drafts[i].input
                {
                    drafts[i] = library.prepare(input, false)?.remove(0);
                }
                Ok(Update::Screen(Review::Batch(List::preview(
                    library, drafts,
                )?)))
            }
            Self::Save(drafts) => {
                let outcome = library.import(&drafts, false)?;
                let created = outcome
                    .value
                    .iter()
                    .filter(|r| r.as_ref().is_ok_and(|a| a.created))
                    .count();
                let failed = outcome.value.iter().filter(|r| r.is_err()).count();
                let kept = drafts.len() - created - failed;
                let note = outcome.value.iter().find_map(|v| v.as_ref().err().cloned());
                // The first new reference, else one another process added during the review.
                let added = outcome.value.iter().filter_map(|r| r.as_ref().ok());
                let select = added
                    .clone()
                    .find(|a| a.created)
                    .or_else(|| added.clone().next())
                    .map(|a| a.item.id.clone());
                Ok(Update::Saved(
                    format!("Added {created}, existing {kept}, failed {failed}"),
                    outcome.export_error.or(note).map(|e| e.message),
                    select,
                ))
            }
            Self::Fetch(id) => Ok(Update::Screen(Review::Metadata {
                preview: Box::new(library.preview_refresh(&id)?),
                scroll: 0,
            })),
            Self::Apply(preview) => {
                let result = library.apply_refresh(&preview, false)?;
                done(
                    format!("Refreshed {}", preview.item.key),
                    result.export_error,
                )
            }
            Self::Rename(changes, formula) => {
                let result = library.regenerate(&changes, &formula)?;
                done(
                    format!("Changed {} keys. Old keys remain aliases.", result.value),
                    result.export_error,
                )
            }
            Self::Formula(text) => {
                library.save_formula(&text)?;
                Ok(Update::Formula(text))
            }
        }
    }
}

impl App {
    fn review(&mut self, screen: Review) {
        self.mode = Mode::Review(Box::new(screen));
    }

    pub(super) fn maintenance(&mut self, task: Task) {
        self.start_review(task, None)
    }

    pub(super) fn confirm_trash(&mut self, purge: bool) {
        let mut targets = Vec::new();
        let mut lines = Vec::new();
        for id in self.targets() {
            let item = match self.library.show(&id) {
                Ok(item) if item.id == id && item.deleted_at.is_some() == self.trash => item,
                _ => return self.error("Selection changed. Reload and select again."),
            };
            targets.push(Target::new(&id, Some(item.revision)));
            lines.push(format!("{}  {}", item.key, item.title()));
        }
        if targets.is_empty() {
            return self.info("Select a reference first");
        }
        if purge {
            // Checking file hashes can take time on large PDFs.
            return self.maintenance(Task::PreviewPurge(targets));
        }
        let verb = if self.trash {
            "Restore from trash"
        } else {
            "Move to trash"
        };
        self.review(Review::Report {
            title: format!("{verb}?  {} selected", targets.len()),
            lines,
            scroll: 0,
            confirm: Some(Box::new(Task::Trash(targets, !self.trash))),
        });
    }

    pub(super) fn confirm_undo(&mut self) {
        match self.library.latest_undo() {
            Ok(step) => self.review(Review::Report {
                title: format!("Undo {}?  {} references", step.action, step.keys.len()),
                lines: step.keys,
                scroll: 0,
                confirm: Some(Box::new(Task::Undo(step.token))),
            }),
            Err(e) => self.error(e.message),
        }
    }

    fn start_review(&mut self, task: Task, previous: Option<Review>) {
        self.requests += 1;
        let request = self.requests;
        self.review(Review::Waiting {
            request,
            previous: previous.map(Box::new),
            writing: task.writing(),
        });
        self.jobs.start(Job::Review {
            request,
            task: Box::new(task),
        });
    }

    pub(super) fn finish_review(&mut self, request: u64, result: Result<Update>) {
        if !matches!(&self.mode,Mode::Review(mode) if matches!(**mode,Review::Waiting{request:id,..} if id==request))
        {
            if self.quit
                && let Err(e) = result
            {
                self.error(e.message);
            }
            return;
        }
        let Mode::Review(wait) = std::mem::replace(&mut self.mode, Mode::Normal) else {
            return;
        };
        let Review::Waiting { previous, .. } = *wait else {
            return;
        };
        match result {
            Ok(Update::Screen(mut screen)) => {
                if let Review::Batch(new) = &mut screen
                    && let Some(Review::Batch(old)) = previous.as_deref()
                {
                    new.cursor = old.cursor;
                    let cursor = old.cursor;
                    for (index, (new, old)) in new.rows.iter_mut().zip(&old.rows).enumerate() {
                        if index != cursor
                            && new.result.as_ref().is_ok_and(|a| a.created)
                            && old.result.as_ref().is_ok_and(|a| a.created)
                        {
                            new.selected = old.selected;
                        }
                    }
                }
                self.review(screen)
            }
            Ok(Update::Saved(mut message, problem, select)) => {
                if matches!(previous.as_deref(), Some(Review::Batch(_)))
                    && self.library.has_download_work().unwrap_or(false)
                {
                    message.push_str("  ·  :downloads for PDF progress");
                    self.jobs.start(Job::Downloads);
                }
                if matches!(
                    previous.as_deref(),
                    Some(Review::Report { .. } | Review::Purge { .. })
                ) {
                    self.selected.clear();
                    self.anchor = None;
                }
                self.refresh();
                if let Some(id) = select
                    && !self.select_id(&id)
                {
                    message.push_str(" (hidden by the current search)");
                }
                if let Some(problem) = problem {
                    self.error(format!("{message}. {problem}"))
                } else {
                    self.info(message)
                }
            }
            Ok(Update::Formula(text)) => {
                self.library.config.citekeys.formula = text.clone();
                self.jobs.set_formula(text);
                self.info("Formula saved. Existing keys are unchanged.");
            }
            Err(e) => {
                if let Some(prev) = previous {
                    self.mode = Mode::Review(prev)
                }
                self.error(e.message);
            }
        }
    }

    pub(super) fn import_input(&mut self, text: &str) {
        let mut field = Input::multiline("");
        field.insert(text);
        self.review(Review::Input(field));
    }

    pub(super) fn fetch(&mut self) {
        if let Some(item) = self.require_current() {
            self.start_review(Task::Fetch(item.id), None)
        }
    }

    pub(super) fn formula(&mut self, rename: bool) {
        let current = self.library.formula();
        let proposals = self.library.preview_keys(&self.targets(), current);
        if rename {
            match proposals {
                Ok(changes) if !changes.is_empty() => {
                    self.review(Review::Regenerate { changes, scroll: 0 })
                }
                Ok(_) => self.info("Select a reference first"),
                Err(e) => self.error(e.message),
            }
        } else {
            self.review(Review::Formula {
                input: Input::new(current),
                proposals,
                scroll: 0,
            });
        }
    }

    pub(super) fn paste_review(&mut self, mut screen: Box<Review>, text: &str) {
        match screen.as_mut() {
            Review::Input(input) | Review::Note { input, .. } => input.insert(text),
            Review::Formula {
                input,
                proposals,
                scroll,
            } => {
                input.insert(text.trim_end());
                *proposals = self.library.preview_keys(&self.targets(), input.text());
                *scroll = 0;
            }
            _ => {}
        }
        self.mode = Mode::Review(screen);
    }

    pub(super) fn review_key(&mut self, mut screen: Box<Review>, key: KeyEvent) {
        let save = is_control(&key, 's') || key.code == KeyCode::F(2);
        let scroll_by = |scroll: &mut usize, count: usize| {
            *scroll = match key.code {
                KeyCode::Down | KeyCode::Char('j') | KeyCode::PageDown => {
                    (*scroll + 1).min(count.saturating_sub(1))
                }
                KeyCode::Up | KeyCode::Char('k') | KeyCode::PageUp => scroll.saturating_sub(1),
                _ => *scroll,
            }
        };
        if key.code == KeyCode::Esc {
            match *screen {
                Review::Waiting { writing: true, .. } => self.mode = Mode::Review(screen),
                Review::Waiting {
                    previous: Some(prev),
                    ..
                } => self.mode = Mode::Review(prev),
                _ => {}
            }
            return;
        }
        match screen.as_mut() {
            Review::Purge {
                targets,
                records,
                delete_files,
                scroll,
            } => {
                if key.code == KeyCode::Char('n') {
                    return;
                }
                if confirms(&key) {
                    let copies = records
                        .iter()
                        .filter(|_| *delete_files)
                        .flat_map(|record| record.removed.iter().cloned())
                        .collect();
                    let task = Task::Purge(targets.clone(), copies);
                    return self.start_review(task, Some(*screen));
                }
                if key.code == KeyCode::Char('f') && records.iter().any(|r| !r.removed.is_empty()) {
                    *delete_files = !*delete_files;
                    *scroll = 0;
                }
                // The view clamps scrolling after wrapping long file paths.
                scroll_by(scroll, usize::MAX);
            }
            Review::Report {
                lines,
                scroll,
                confirm,
                ..
            } => {
                if confirms(&key)
                    && let Some(task) = confirm.take()
                {
                    return self.start_review(*task, Some(*screen));
                }
                scroll_by(scroll, lines.len());
            }
            Review::Waiting { .. } => {}
            Review::Note { target, input, .. } => {
                if save {
                    let task = Task::Note(target.clone(), input.text().to_string());
                    return self.start_review(task, Some(*screen));
                }
                input.key(key);
            }
            Review::Input(input) => {
                if save || key.code == KeyCode::Enter && !key.modifiers.contains(KeyModifiers::ALT)
                {
                    let text = input.text().to_string();
                    let task = if dropped_pdf(&text) {
                        Task::Doi(typed_path(&self.paths.home, &text))
                    } else {
                        Task::Lookup(text)
                    };
                    return self.start_review(task, Some(*screen));
                }
                input.key(key);
            }
            Review::Batch(list) => {
                let row = &mut list.rows[list.cursor];
                match key.code {
                    _ if save => {
                        let drafts: Vec<_> = list
                            .rows
                            .iter()
                            .filter(|r| r.selected)
                            .map(|r| {
                                let mut draft = r.draft.clone();
                                // Keep the reviewed key even if earlier rows were deselected.
                                if let (Ok(p), Ok(a)) = (&mut draft.patch, &r.result) {
                                    p.key = Some(a.item.key.clone());
                                }
                                draft
                            })
                            .collect();
                        if drafts.is_empty() {
                            self.info("Select a new reference with Space")
                        } else {
                            return self.start_review(Task::Save(drafts), Some(*screen));
                        }
                    }
                    KeyCode::Char(' ') if row.result.as_ref().is_ok_and(|a| a.created) => {
                        row.selected = !row.selected
                    }
                    KeyCode::Char('r') if row.draft.input.is_some() => {
                        let drafts = list.rows.iter().map(|r| r.draft.clone()).collect();
                        let retry = Some(list.cursor);
                        return self.start_review(Task::Recheck { drafts, retry }, Some(*screen));
                    }
                    KeyCode::Char('e') | KeyCode::Enter => match editable(row) {
                        Ok(editor) => {
                            let Review::Batch(list) = *screen else {
                                unreachable!()
                            };
                            self.editing_batch = Some(list);
                            return self.open_editor(editor);
                        }
                        Err(e) => self.error(e.message),
                    },
                    _ => scroll_by(&mut list.cursor, list.rows.len()),
                }
            }
            Review::Formula {
                input,
                proposals,
                scroll,
            } => {
                if save && proposals.is_ok() {
                    let text = input.text().to_string();
                    return self.start_review(Task::Formula(text), Some(*screen));
                }
                if matches!(key.code, KeyCode::PageUp | KeyCode::PageDown) {
                    scroll_by(scroll, proposals.as_ref().map_or(0, Vec::len))
                } else if input.key(key) {
                    *proposals = self.library.preview_keys(&self.targets(), input.text());
                    *scroll = 0;
                }
            }
            Review::Regenerate { changes, scroll } => {
                if confirms(&key) {
                    let task = Task::Rename(changes.clone(), self.library.formula().to_owned());
                    return self.start_review(task, Some(*screen));
                }
                scroll_by(scroll, changes.len())
            }
            Review::Metadata { preview, scroll } => {
                if save {
                    let task = Task::Apply(preview.clone());
                    return self.start_review(task, Some(*screen));
                }
                scroll_by(scroll, preview.changes.len() + preview.protected.len());
            }
        }
        self.mode = Mode::Review(screen);
    }

    pub(super) fn close_editor(&mut self) {
        if let Some(list) = self.editing_batch.take() {
            self.review(Review::Batch(list))
        }
    }

    pub(super) fn amend_draft(&mut self, update: crate::model::Patch) {
        let mut list = self.editing_batch.take().unwrap();
        let row = &mut list.rows[list.cursor];
        let mut patch = row.draft.patch.clone().unwrap_or_default();
        if update.item_type.is_some() {
            patch.item_type = update.item_type
        }
        if update.contributors.is_some() {
            patch.contributors = update.contributors
        }
        if update.identifiers.is_some() {
            patch.identifiers = update.identifiers
        }
        if update.issued.is_some() {
            patch.issued = update.issued;
            patch.year = None
        }
        if update.key.is_some() {
            patch.key = update.key
        }
        patch.text.extend(update.text);
        patch.overrides.extend(update.overrides);
        patch.extra.extend(update.extra);
        row.draft.patch = Ok(patch);
        let drafts = list.rows.iter().map(|r| r.draft.clone()).collect();
        self.start_review(
            Task::Recheck {
                drafts,
                retry: None,
            },
            Some(Review::Batch(list)),
        );
    }
}

fn editable(row: &Row) -> Result<Editor> {
    if let Ok(added) = &row.result {
        if !added.created {
            return Err(Error::invalid(
                "Existing reference. Edit it in the library.",
            ));
        }
        return Ok(Editor::edit(added.item.clone()));
    }
    let Ok(patch) = &row.draft.patch else {
        return Ok(Editor::new());
    };
    let mut item = Item::new(
        String::new(),
        patch
            .item_type
            .unwrap_or(crate::model::ItemType::JournalArticle),
        String::new(),
    );
    item.apply(patch)?;
    item.key = patch.key.clone().unwrap_or_default();
    Ok(Editor::edit(item))
}
