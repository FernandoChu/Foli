//! Interface state and what each key does. Drawing lives in `view`, slow work in `jobs`.
//!
//! A key handler takes the current mode out of the app. Whatever does not put a mode back
//! returns to normal mode.

use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::time::Duration;

use crossterm::event::{
    Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use ratatui::layout::{Position, Rect};
use serde::{Deserialize, Serialize};
use url::Url;

use super::editor::{Editor, FieldId, Prompt};
use super::help::Help;
use super::input::Input;
use super::jobs::{Done, FileChange, Job, Jobs, Report, crashed};
use super::keys::{Action, KeyMap, Lookup};
use crate::attachments::{FileStatus, Proposal};
use crate::config::{Config, Format, Paths, Theme};
use crate::error::{Error, Result};
use crate::library::Library;
use crate::model::{Item, Origin, Scheme, TextField, bare_arxiv, bare_doi};
use crate::pdf::browser::{Source as BrowserSource, arxiv_page, doi_page};
use crate::search::{Options, Sort};

pub(super) mod organize;
pub(super) mod review;
use review::Review;

/// Commands for `:`, with their arguments and a description.
/// Rows per wheel step, as terminals send for the wheel without mouse capture.
const WHEEL: usize = 3;

pub const COMMANDS: &[(&str, &str, &str)] = &[
    ("tag", "NAME", "Add a tag to the selection"),
    ("untag", "NAME", "Remove a tag from the selection"),
    ("collect", "PATH", "Add to a collection"),
    ("uncollect", "PATH", "Remove from a collection"),
    ("tags", "", "Browse tags"),
    ("collections", "", "Browse collections"),
    ("note", "", "Edit Markdown notes"),
    ("correction", "KEY", "Link a correction to this work"),
    (
        "remove-correction",
        "KEY",
        "Unlink a correction from this work",
    ),
    ("bulk", "JSON", "Apply a metadata patch to the selection"),
    ("save-search", "NAME", "Save the current search and sort"),
    ("load-search", "NAME", "Open a saved search"),
    ("delete-search", "NAME", "Remove a saved search"),
    ("saved", "", "Browse saved searches"),
    ("fuzzy", "[on|off]", "Allow one typo in metadata words"),
    ("full-text", "[on|off]", "Include indexed PDFs"),
    ("index-pdf", "", "Index selected PDFs"),
    ("doi", "PATH", "Find DOI candidates in a PDF"),
    ("then", "FIELD [desc]", "Set second sort field or off"),
    ("trash", "", "Move the selection to trash"),
    ("restore", "", "Restore the selection from trash"),
    ("toggle_trash", "", "Switch between library and trash"),
    ("undo", "", "Review the most recent reversible action"),
    ("check", "", "Check library and attachments"),
    ("diagnostics", "", "Show paths, counts and pending work"),
    ("backup", "", "Create a verified snapshot"),
    ("recover", "", "Retry interrupted exports"),
    ("add", "[ID]", "Add a reference"),
    ("import", "[ID]", "Import identifiers or a bibliography"),
    (
        "download",
        "[first_party|scihub]",
        "Download or retry the current PDF",
    ),
    (
        "browser",
        "[publisher|scihub|extension]",
        "Save the current PDF from your browser",
    ),
    ("downloads", "", "Show PDF progress, sources and errors"),
    ("cancel", "", "Cancel this reference’s PDF download"),
    ("fetch", "", "Review fresh metadata"),
    ("formula", "", "Edit the citation key formula"),
    ("regenerate", "", "Preview key changes"),
    ("attach", "[FILE]", "Attach a file"),
    (
        "copy",
        "[key|cite|pandoc|text|biblatex|bibtex|csl-json|ris|doi|url|path]",
        "Copy in a format",
    ),
    ("details", "", "Show or hide details"),
    ("edit", "", "Edit the reference"),
    (
        "export",
        "[biblatex|bibtex|csl-json|ris|text]",
        "Preview and export",
    ),
    ("files", "", "List and manage files"),
    ("help", "[TEXT]", "Show or search this help"),
    ("open", "[NUMBER|url]", "Open a file or the web page"),
    ("quit", "", "Quit"),
    ("refresh", "", "Reload the library"),
    ("search", "[QUERY]", "Search"),
    ("select", "all|none", "Select references"),
    (
        "sort",
        "title|author|year|key|added [desc]",
        "Sort by a column",
    ),
    ("width", "key|authors auto|hide|N", "Set column width"),
];

pub const COPY_CHOICES: &[(char, &str, &str)] = &[
    ('k', "key", "Citation key"),
    ('c', "cite", "Citation command"),
    ('b', "biblatex", "BibLaTeX entry"),
    ('t', "bibtex", "BibTeX entry"),
    ('d', "doi", "DOI"),
    ('u', "url", "URL"),
    ('p', "path", "Path of the primary file"),
    ('m', "pandoc", "Pandoc citation"),
    ('r', "text", "Formatted reference"),
    ('j', "csl-json", "CSL-JSON"),
    ('i', "ris", "RIS"),
];

#[derive(Debug)]
pub enum Mode {
    Browse(organize::Browse),
    Normal,
    Search { input: Input, previous: String },
    Command { input: Input },
    Help(Help),
    Copy,
    Editor(Box<Editor>),
    Review(Box<Review>),
    Attach(Box<AttachForm>),
    Files(Box<Files>),
    Export(Box<Export>),
}

#[derive(Debug, Clone)]
pub struct Status {
    pub text: String,
    pub error: bool,
}

#[derive(Debug, Clone)]
pub struct AttachForm {
    pub item: String,
    pub key: String,
    /// The attachment to point at the new file instead of adding one.
    pub relink: Option<String>,
    pub path: Input,
    pub label: Input,
    pub primary: bool,
    /// 0 path, 1 label, 2 primary.
    pub active: usize,
    /// Where the file would go, or why it cannot be attached. `None` without a path.
    pub preview: Option<std::result::Result<Proposal, String>>,
    /// Completion candidates or the error of the last attempt.
    pub note: Option<String>,
}

#[derive(Debug)]
pub struct Files {
    pub item: Item,
    pub status: Vec<FileStatus>,
    pub cursor: usize,
    /// A change waiting for confirmation, with its explanation.
    pub confirm: Option<(FileChange, String)>,
}

#[derive(Debug)]
pub struct Export {
    pub selection: Vec<String>,
    /// Includes automatically added corrections once the preview is ready.
    pub count: usize,
    pub all: bool,
    pub format: Format,
    request: u64,
    /// Lines of the preview; `None` while rendering.
    pub lines: Option<std::result::Result<Vec<String>, String>>,
    pub text: String,
    pub warnings: Vec<String>,
    pub scroll: usize,
    pub save: Option<SaveForm>,
}

#[derive(Debug)]
pub struct SaveForm {
    pub path: Input,
    pub error: Option<String>,
    /// The file exists and the next Enter replaces it.
    pub overwrite: bool,
    pub busy: bool,
}

/// None chooses a width from the terminal size. Zero hides the column.
#[derive(Debug, Default, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Columns {
    pub key: Option<u16>,
    pub authors: Option<u16>,
}

/// Remembered between sessions.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
struct Preferences {
    secondary: Option<Sort>,
    secondary_descending: bool,
    sort: Sort,
    descending: bool,
    details: bool,
    columns: Columns,
}

impl Default for Preferences {
    fn default() -> Self {
        Self {
            secondary: None,
            secondary_descending: false,
            sort: Sort::Title,
            descending: false,
            details: true,
            columns: Columns::default(),
        }
    }
}

pub struct App {
    library: Library,
    jobs: Jobs,
    paths: Paths,
    citation: String,
    pub keys: KeyMap,
    pub theme: Theme,
    pub mode: Mode,
    pub status: Option<Status>,
    pub trash: bool,
    pub query: String,
    pub query_error: Option<String>,
    pub secondary: Option<Sort>,
    pub secondary_descending: bool,
    pub fuzzy: bool,
    pub full_text: bool,
    pub sort: Sort,
    pub descending: bool,
    pub details: bool,
    pub columns: Columns,
    /// UUIDs of the current results, in order.
    pub ids: Vec<String>,
    /// Records loaded for display since the last change.
    cache: HashMap<String, Item>,
    pub cursor: usize,
    /// First visible row and number of rows, maintained while drawing.
    pub offset: usize,
    pub page: usize,
    /// Where the visible rows were last drawn, for mouse hit testing.
    pub rows: Rect,
    selected: BTreeSet<String>,
    /// Where a range selection started.
    anchor: Option<String>,
    pressed: Vec<KeyEvent>,
    version: i64,
    requests: u64,
    saved_preferences: Preferences,
    editing_batch: Option<review::List>,
    pub quit: bool,
}

impl App {
    pub fn new(paths: Paths, config: Config, keys: KeyMap) -> Result<Self> {
        let library = Library::open(paths.clone(), config.clone(), true)?;
        let preferences: Preferences = std::fs::read_to_string(paths.state_dir.join("tui.toml"))
            .ok()
            .and_then(|text| toml::from_str(&text).ok())
            .unwrap_or_default();
        let mut app = Self {
            version: library.data_version()?,
            library,
            citation: config.clipboard.citation.clone(),
            theme: config.theme,
            jobs: Jobs::new(paths.clone(), config),
            paths,
            keys,
            mode: Mode::Normal,
            status: None,
            trash: false,
            query: String::new(),
            query_error: None,
            secondary: preferences.secondary,
            secondary_descending: preferences.secondary_descending,
            fuzzy: false,
            full_text: false,
            sort: preferences.sort,
            descending: preferences.descending,
            details: preferences.details,
            columns: preferences.columns,
            ids: Vec::new(),
            cache: HashMap::new(),
            cursor: 0,
            offset: 0,
            page: 10,
            rows: Rect::default(),
            selected: BTreeSet::new(),
            anchor: None,
            pressed: Vec::new(),
            requests: 0,
            saved_preferences: preferences,
            editing_batch: None,
            quit: false,
        };
        app.refresh();
        if app.library.has_pending_exports()? {
            app.jobs.start(Job::Recover);
        }
        if app.library.has_download_work()? {
            app.jobs.start(Job::Downloads);
        }
        Ok(app)
    }

    // ---- What the view needs ----

    pub fn item(&mut self, index: usize) -> Option<&Item> {
        let id = self.ids.get(index)?;
        if !self.cache.contains_key(id) {
            let item = self.library.show(id).ok()?;
            self.cache.insert(id.clone(), item);
        }
        self.cache.get(id)
    }

    pub fn current(&mut self) -> Option<Item> {
        self.item(self.cursor).cloned()
    }

    pub fn is_selected(&self, index: usize) -> bool {
        self.range()
            .is_some_and(|(from, to)| (from..=to).contains(&index))
            || self
                .ids
                .get(index)
                .is_some_and(|id| self.selected.contains(id))
    }

    pub fn visual(&self) -> bool {
        self.anchor.is_some()
    }

    pub fn selection_count(&self) -> usize {
        self.selection().len()
    }

    pub fn working(&self) -> usize {
        if self.quit {
            return self.jobs.pending_on_exit();
        }
        self.jobs.pending()
    }

    pub fn citation(&self) -> &str {
        &self.citation
    }

    fn range(&self) -> Option<(usize, usize)> {
        let anchor = self.anchor.as_ref()?;
        let start = self.ids.iter().position(|id| id == anchor)?;
        Some((start.min(self.cursor), start.max(self.cursor)))
    }

    /// Selected UUIDs in display order, then those hidden by the current search.
    fn selection(&self) -> Vec<String> {
        let mut result: Vec<String> = Vec::new();
        let range = self.range();
        let mut hidden = self.selected.clone();
        for (index, id) in self.ids.iter().enumerate() {
            let marked = hidden.remove(id);
            if marked || range.is_some_and(|(from, to)| (from..=to).contains(&index)) {
                result.push(id.clone());
            }
        }
        result.extend(hidden);
        result
    }

    /// The selection, or the current reference without one.
    fn targets(&self) -> Vec<String> {
        let selection = self.selection();
        if selection.is_empty() {
            self.ids.get(self.cursor).cloned().into_iter().collect()
        } else {
            selection
        }
    }

    // ---- Library state ----

    /// Run the search again. The cursor stays on its reference if that is still listed.
    pub fn refresh(&mut self) {
        let current = self.ids.get(self.cursor).cloned();
        self.cache.clear();
        let options = self.view_options();
        match self.library.search_ids(&self.query, &options) {
            Ok(ids) => {
                self.ids = ids;
                self.query_error = None;
            }
            // Keep the last results while a query is incomplete.
            Err(error) => self.query_error = Some(error.message),
        }
        self.cursor = current
            .and_then(|id| self.ids.iter().position(|other| *other == id))
            .unwrap_or(self.cursor)
            .min(self.ids.len().saturating_sub(1));
        if !self.selected.is_empty()
            && let Ok(active) = self.library.search_ids("", &options)
        {
            let active: BTreeSet<String> = active.into_iter().collect();
            self.selected.retain(|id| active.contains(id));
        }
        if self
            .anchor
            .as_ref()
            .is_some_and(|anchor| !self.ids.contains(anchor))
        {
            self.anchor = None;
        }
    }

    /// Pick up commits by other connections. Unsaved edits stay untouched.
    pub fn check_external(&mut self) -> bool {
        match self.library.data_version() {
            Ok(version) if version != self.version => {
                self.version = version;
                self.refresh();
                self.refresh_mode();
                true
            }
            _ => false,
        }
    }

    fn download_lines(&self) -> Vec<String> {
        match self.library.downloads() {
            Ok(jobs) if jobs.is_empty() => vec!["No PDF requests yet".into()],
            Ok(jobs) => jobs.iter().rev().map(|job| job.summary()).collect(),
            Err(e) => vec![e.message],
        }
    }

    fn refresh_mode(&mut self) {
        if let Mode::Review(screen) = &self.mode
            && let Review::Report { title, scroll, .. } = screen.as_ref()
            && title == "PDF downloads"
        {
            self.mode = Mode::Review(Box::new(Review::Report {
                title: title.clone(),
                scroll: *scroll,
                lines: self.download_lines(),
                confirm: None,
            }));
        }

        match &mut self.mode {
            Mode::Editor(editor) if !editor.saving && self.editing_batch.is_none() => {
                if let Some(base) = &editor.base {
                    editor.outdated = !self
                        .library
                        .show(&base.id)
                        .is_ok_and(|item| item.id == base.id && item.revision == base.revision);
                }
            }
            Mode::Files(files) => {
                if let Ok(item) = self.library.show(&files.item.id) {
                    if item.attachments != files.item.attachments {
                        files.confirm = None; // it may refer to another file now
                    }
                    files.status = statuses(&self.library, &item);
                    files.cursor = files.cursor.min(item.attachments.len().saturating_sub(1));
                    files.item = item;
                }
            }
            _ => {}
        }
    }

    fn set_query(&mut self, query: &str) {
        self.query = query.to_string();
        self.refresh();
    }

    fn select_id(&mut self, id: &str) -> bool {
        match self.ids.iter().position(|other| other == id) {
            Some(index) => {
                self.cursor = index;
                true
            }
            None => false,
        }
    }

    fn info(&mut self, text: impl Into<String>) {
        self.status = Some(Status {
            text: text.into(),
            error: false,
        });
    }

    fn error(&mut self, text: impl Into<String>) {
        self.status = Some(Status {
            text: text.into(),
            error: true,
        });
    }

    pub fn save_preferences(&mut self) {
        let current = Preferences {
            secondary: self.secondary,
            secondary_descending: self.secondary_descending,
            sort: self.sort,
            descending: self.descending,
            details: self.details,
            columns: self.columns,
        };
        if current == self.saved_preferences {
            return;
        }
        // Losing these is not worth an error message.
        if let Ok(text) = toml::to_string(&current) {
            let _ = std::fs::create_dir_all(&self.paths.state_dir);
            let _ = std::fs::write(self.paths.state_dir.join("tui.toml"), text);
        }
        self.saved_preferences = current;
    }

    // ---- Background results ----

    /// Handle finished jobs. Returns whether there were any.
    pub fn poll_jobs(&mut self) -> bool {
        let mut any = false;
        while let Some(done) = self.jobs.poll() {
            self.finish(done);
            any = true;
        }
        any
    }

    /// Wait for a job and handle its result. Returns false once nothing is pending.
    pub fn wait_for_job(&mut self, limit: Duration) -> bool {
        if self.working() == 0 {
            return false;
        }
        match self.jobs.wait(limit) {
            Some(done) => {
                self.finish(done);
                true
            }
            None => self.jobs.pending() > 0,
        }
    }

    fn finish(&mut self, done: Done) {
        match done {
            Done::Requested(Ok(message)) => {
                self.info(format!("{message}  ·  :downloads for progress"));
                self.jobs.start(Job::Downloads);
            }
            Done::Requested(Err(error)) => self.error(error.message),
            Done::Review { request, result } => self.finish_review(request, *result),
            Done::Saved { created, result } => self.finish_save(created, result),
            Done::Attached { form, result } => match result {
                Ok(report) => self.finish_report(report),
                Err(error) => {
                    // Offer another try unless the user has moved on.
                    if matches!(self.mode, Mode::Normal) && !self.quit {
                        let mut form = form;
                        form.note = Some(error.message);
                        self.status = None;
                        self.mode = Mode::Attach(form);
                    } else {
                        self.error(format!("{}: not attached: {}", form.key, error.message));
                    }
                }
            },
            Done::FileChanged(Ok(report)) => self.finish_report(report),
            Done::FileChanged(Err(error)) | Done::Finished(Err(error)) => self.error(error.message),
            Done::Finished(Ok(message)) => self.info(message),
            Done::Rendered { request, result } => {
                if let Mode::Export(export) = &mut self.mode
                    && export.request == request
                {
                    match result {
                        Ok(rendered) => {
                            export.count = rendered.count;
                            export.lines =
                                Some(Ok(rendered.text.lines().map(str::to_string).collect()));
                            export.text = rendered.text;
                            export.warnings = rendered
                                .warnings
                                .into_iter()
                                .map(|warning| warning.message)
                                .collect();
                        }
                        Err(error) => export.lines = Some(Err(error.message)),
                    }
                }
            }
            Done::ExportWritten(result) => self.finish_export(result),
            Done::Crashed => {
                if let Mode::Review(screen) = &self.mode
                    && let Review::Waiting { request, .. } = **screen
                {
                    self.finish_review(request, Err(crashed()));
                }
                if let Mode::Editor(editor) = &mut self.mode {
                    editor.saving = false;
                }
                if let Mode::Export(export) = &mut self.mode {
                    export.save = None;
                }
                self.error(crashed().message);
            }
        }
    }

    fn finish_report(&mut self, report: Report) {
        self.refresh();
        self.refresh_mode();
        match report.problem {
            Some(problem) => self.error(format!("{}. Note: {problem}", report.message)),
            None => self.info(report.message),
        }
    }

    fn finish_save(&mut self, created: bool, result: Result<Report>) {
        let Mode::Editor(editor) = &mut self.mode else {
            match result {
                Ok(report) => self.finish_report(report),
                Err(error) => self.error(error.message),
            }
            return;
        };
        editor.saving = false;
        match result {
            Ok(report) if !created => {
                editor.error = Some(match report.problem {
                    Some(problem) => format!("{}; {problem}", report.message),
                    None => report.message,
                });
            }
            Ok(mut report) => {
                self.mode = Mode::Normal;
                self.refresh();
                if !self.select_id(&report.id) {
                    report.message.push_str(" (hidden by the current search)");
                }
                self.finish_report(report);
            }
            Err(error) if error.code == "stale_revision" => {
                editor.outdated = true;
                editor.prompt = Some(Prompt::Conflict);
            }
            Err(error) => editor.error = Some(error.message),
        }
    }

    fn finish_export(&mut self, result: Result<String>) {
        let error = match result {
            Ok(message) => {
                if let Mode::Export(export) = &mut self.mode {
                    export.save = None;
                }
                return self.info(message);
            }
            Err(error) => error,
        };
        if let Mode::Export(export) = &mut self.mode
            && let Some(form) = &mut export.save
        {
            form.busy = false;
            form.overwrite = error.code == "file_exists";
            form.error = Some(if form.overwrite {
                "This file exists. Press Enter again to replace it.".into()
            } else {
                error.message
            });
            return;
        }
        self.error(error.message);
    }

    // ---- Input ----

    pub fn handle(&mut self, event: Event) {
        match event {
            Event::Key(key) if key.kind != KeyEventKind::Release => self.key(key),
            Event::Mouse(mouse) => match &mut self.mode {
                Mode::Editor(editor) => {
                    if let Some(code) = editor.mouse(mouse) {
                        self.key(KeyEvent::new(code, KeyModifiers::NONE));
                    }
                }
                Mode::Normal => self.list_mouse(mouse),
                _ => {}
            },
            Event::Paste(text) => self.paste(&text),
            _ => {}
        }
    }

    /// A click moves the cursor to a row; the wheel moves it like the arrow keys.
    fn list_mouse(&mut self, mouse: MouseEvent) {
        let last = self.ids.len().saturating_sub(1);
        match mouse.kind {
            MouseEventKind::Down(MouseButton::Left) => {
                let pos = Position::new(mouse.column, mouse.row);
                if !self.rows.contains(pos) {
                    return;
                }
                let index = self.offset + usize::from(pos.y - self.rows.y);
                if index < self.ids.len() {
                    self.pressed.clear();
                    self.status = None;
                    self.cursor = index;
                }
            }
            MouseEventKind::ScrollDown => self.cursor = (self.cursor + WHEEL).min(last),
            MouseEventKind::ScrollUp => self.cursor = self.cursor.saturating_sub(WHEEL),
            _ => {}
        }
    }

    /// Pasted text only ever reaches text fields.
    fn paste(&mut self, text: &str) {
        match std::mem::replace(&mut self.mode, Mode::Normal) {
            Mode::Search {
                mut input,
                previous,
            } => {
                input.insert(text.trim_end_matches(['\r', '\n']));
                let query = input.text().to_string();
                self.mode = Mode::Search { input, previous };
                self.set_query(&query);
            }
            Mode::Command { mut input } => {
                input.insert(text.trim_end_matches(['\r', '\n']));
                self.mode = Mode::Command { input };
            }
            Mode::Help(mut help) if help.typing => {
                help.search.insert(text.trim_end_matches(['\r', '\n']));
                help.scroll = 0;
                self.mode = Mode::Help(help);
            }
            Mode::Normal if dropped_pdf(text) => self.import_input(text),
            Mode::Review(screen) => self.paste_review(screen, text),
            Mode::Editor(editor)
                if editor.base.is_none()
                    && !editor.dirty()
                    && editor.active == 1
                    && self.editing_batch.is_none()
                    && !editor.saving
                    && (crate::library::imports::looks_like_bib(text)
                        || text.lines().any(|s| crate::providers::identify(s).is_ok())) =>
            {
                self.import_input(text)
            }
            Mode::Editor(mut editor) => {
                let field = editor.field_mut();
                let editable = !field.locked && field.id != FieldId::Type;
                if editable && !editor.saving && editor.prompt.is_none() {
                    let field = editor.field_mut();
                    if field.input.is_multiline() {
                        field.input.insert(text);
                    } else {
                        field.input.insert(text.trim_end_matches(['\r', '\n']));
                    }
                    self.preview_key(&mut editor);
                }
                self.mode = Mode::Editor(editor);
            }
            Mode::Attach(mut form) => {
                match form.active {
                    0 => form.path.insert(text.trim()),
                    1 => form.label.insert(text.trim()),
                    _ => {}
                }
                self.preview_attach(&mut form);
                self.mode = Mode::Attach(form);
            }
            Mode::Export(mut export) => {
                if let Some(save) = &mut export.save {
                    save.path.insert(text.trim());
                    save.overwrite = false;
                }
                self.mode = Mode::Export(export);
            }
            other => {
                if matches!(other, Mode::Normal) {
                    self.info("Nothing pasted: open a field first, for example with :add");
                }
                self.mode = other;
            }
        }
    }

    fn key(&mut self, key: KeyEvent) {
        let mut key = key;
        let interrupt = is_control(&key, 'c');
        if !matches!(self.mode, Mode::Normal) {
            self.pressed.clear();
            if interrupt {
                key = KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE);
            }
        }
        self.status = None;
        match std::mem::replace(&mut self.mode, Mode::Normal) {
            Mode::Browse(list) => self.browse_key(list, key),
            Mode::Normal => self.normal_key(key),
            Mode::Search { input, previous } => self.search_key(input, previous, key),
            Mode::Command { input } => self.command_key(input, key),
            Mode::Help(help) => self.help_key(help, key),
            Mode::Copy => self.copy_key(key),
            Mode::Review(screen) => self.review_key(screen, key),
            Mode::Editor(editor) => self.editor_key(editor, key),
            Mode::Attach(form) => self.attach_key(form, key),
            Mode::Files(files) => self.files_key(files, key),
            Mode::Export(export) => self.export_key(export, key),
        }
    }

    fn normal_key(&mut self, key: KeyEvent) {
        self.pressed.push(key);
        match self.keys.lookup(&self.pressed) {
            Lookup::Prefix => {}
            Lookup::Action(action) => {
                self.pressed.clear();
                self.run(action);
            }
            Lookup::None => {
                let retry = self.pressed.len() > 1;
                self.pressed.clear();
                if retry {
                    self.normal_key(key);
                } else if is_control(&key, 'c') {
                    self.quit = true;
                }
            }
        }
    }

    pub fn pending_keys(&self) -> bool {
        !self.pressed.is_empty()
    }

    fn run(&mut self, action: Action) {
        let last = self.ids.len().saturating_sub(1);
        if self.trash
            && matches!(
                action,
                Action::Edit
                    | Action::Attach
                    | Action::Add
                    | Action::Import
                    | Action::Fetch
                    | Action::Export
            )
        {
            return self.info("Restore the reference or return to the library first");
        }
        match action {
            Action::ToggleTrash => {
                self.trash = !self.trash;
                self.selected.clear();
                self.anchor = None;
                self.set_query("");
                self.refresh();
            }
            Action::Trash => self.confirm_trash(false),
            Action::Purge => self.confirm_trash(true),
            Action::Undo => self.confirm_undo(),
            Action::Down => self.cursor = (self.cursor + 1).min(last),
            Action::Up => self.cursor = self.cursor.saturating_sub(1),
            Action::PageDown => self.cursor = (self.cursor + self.page).min(last),
            Action::PageUp => self.cursor = self.cursor.saturating_sub(self.page),
            Action::First => self.cursor = 0,
            Action::Last => self.cursor = last,
            Action::Search => {
                self.mode = Mode::Search {
                    input: Input::new(&self.query),
                    previous: self.query.clone(),
                }
            }
            Action::Sort => {
                let index = Sort::ALL.iter().position(|sort| *sort == self.sort);
                self.sort = Sort::ALL[(index.unwrap_or(0) + 1) % Sort::ALL.len()];
                self.refresh();
            }
            Action::Reverse => {
                self.descending = !self.descending;
                self.refresh();
            }
            Action::Details => self.details = !self.details,
            Action::Note => self.command("note"),
            Action::Collections => self.command("collections"),
            Action::Import => self.import_input(""),
            Action::Fetch => self.fetch(),
            Action::Add => self.open_editor(Editor::new()),
            Action::Edit => {
                if let Some(item) = self.require_current() {
                    self.open_editor(Editor::edit(item));
                }
            }
            Action::Attach => self.open_attach(""),
            Action::Files => {
                if let Some(item) = self.require_current() {
                    self.open_files(item);
                }
            }
            Action::Open => self.open_file(None),
            Action::OpenUrl => self.open_url(),
            Action::CopyKey => self.copy("key"),
            Action::CopyMenu => {
                if self.require_current().is_some() {
                    self.mode = Mode::Copy;
                }
            }
            Action::Export => self.open_export(Format::Biblatex),
            Action::Visual => {
                if let Some((from, to)) = self.range() {
                    self.selected.extend(self.ids[from..=to].iter().cloned());
                    self.anchor = None;
                } else {
                    self.anchor = self.ids.get(self.cursor).cloned();
                }
            }
            Action::Toggle => {
                if let Some(id) = self.ids.get(self.cursor).cloned() {
                    if !self.selected.remove(&id) {
                        self.selected.insert(id);
                    }
                    self.cursor = (self.cursor + 1).min(last);
                }
            }
            Action::Clear => {
                if self.anchor.take().is_some() {
                } else if !self.selected.is_empty() {
                    self.selected.clear();
                } else if !self.query.is_empty() {
                    self.set_query("");
                }
            }
            Action::Refresh => {
                match Config::load(&self.paths) {
                    Ok(config) => {
                        self.jobs.set_formula(config.citekeys.formula.clone());
                        self.library.config.citekeys = config.citekeys;
                        self.theme = config.theme;
                    }
                    Err(error) => return self.error(error.message),
                }
                self.refresh();
                self.info("Reloaded");
            }
            Action::Command => {
                self.mode = Mode::Command {
                    input: Input::default(),
                }
            }
            Action::Help => self.mode = Mode::Help(Help::default()),
            Action::Quit => self.quit = true,
        }
    }

    fn require_current(&mut self) -> Option<Item> {
        // Read the library again so an edit starts from the latest revision.
        let id = self.ids.get(self.cursor).cloned();
        match id.map(|id| self.library.show(&id)) {
            Some(Ok(item)) => Some(item),
            Some(Err(error)) => {
                self.error(error.message);
                None
            }
            None => {
                let key = self.keys.key(Action::Add);
                self.info(format!("No reference here. Press {key} to add one."));
                None
            }
        }
    }

    // ---- Search and commands ----

    fn search_key(&mut self, mut input: Input, previous: String, key: KeyEvent) {
        match key.code {
            KeyCode::Enter => {
                if let Some(error) = self.query_error.clone() {
                    self.error(error);
                    self.mode = Mode::Search { input, previous };
                }
                return;
            }
            KeyCode::Esc => {
                self.set_query(&previous);
                return;
            }
            KeyCode::Down => self.run(Action::Down),
            KeyCode::Up => self.run(Action::Up),
            _ => {
                let before = input.text().to_string();
                input.key(key);
                if input.text() != before {
                    self.set_query(input.text());
                }
            }
        }
        self.mode = Mode::Search { input, previous };
    }

    fn command_key(&mut self, mut input: Input, key: KeyEvent) {
        match key.code {
            KeyCode::Enter => return self.command(input.text()),
            KeyCode::Esc => return,
            KeyCode::Backspace if input.text().is_empty() => return,
            KeyCode::Tab => {
                let matches = matching_commands(input.text());
                let names: Vec<String> =
                    matches.iter().map(|(name, ..)| name.to_string()).collect();
                if let [name] = names.as_slice() {
                    input.set(&format!("{name} "));
                } else if let Some(common) = common_prefix(&names)
                    && common.len() > input.text().len()
                {
                    input.set(&common);
                }
            }
            _ => {
                input.key(key);
            }
        }
        self.mode = Mode::Command { input };
    }

    fn command(&mut self, line: &str) {
        let line = line.trim();
        let (name, rest) = line.split_once(char::is_whitespace).unwrap_or((line, ""));
        let rest = rest.trim();
        let takes_argument = matches!(
            name,
            "add"
                | "import"
                | "download"
                | "browser"
                | "attach"
                | "copy"
                | "export"
                | "open"
                | "search"
                | "select"
                | "sort"
                | "tag"
                | "untag"
                | "collect"
                | "uncollect"
                | "correction"
                | "remove-correction"
                | "bulk"
                | "save-search"
                | "load-search"
                | "delete-search"
                | "fuzzy"
                | "full-text"
                | "then"
                | "doi"
                | "width"
                | "help"
        );
        if !rest.is_empty() && !takes_argument {
            return self.error(format!(":{name} takes no argument"));
        }
        match name {
            "" => {}
            "collections" | "tags" | "saved" | "note" | "tag" | "untag" | "collect"
            | "correction" | "remove-correction" | "uncollect" | "bulk" | "save-search"
            | "load-search" | "delete-search" | "fuzzy" | "full-text" | "then" | "index-pdf"
            | "doi" => {
                if let Err(e) = self.organize(name, rest) {
                    self.error(e.message)
                }
            }
            "toggle_trash" => self.run(Action::ToggleTrash),
            "trash" if !self.trash => self.run(Action::Trash),
            "restore" if self.trash => self.run(Action::Trash),
            "trash" | "restore" => self.info("Switch views with :toggle_trash first"),
            "undo" => self.run(Action::Undo),
            "check" => self.maintenance(review::Task::Check),
            "diagnostics" => self.maintenance(review::Task::Diagnostics),
            "backup" => self.maintenance(review::Task::Backup),
            "recover" => self.jobs.start(Job::Recover),
            "add" if rest.is_empty() => self.run(Action::Add),
            "add" | "import" => self.import_input(rest),
            "download" | "cancel" => {
                if !matches!(rest, "" | "first_party" | "scihub") {
                    return self.error("Use :download, :download first_party or :download scihub");
                }
                if let Some(item) = self.require_current() {
                    self.jobs.start(Job::Download {
                        id: item.id,
                        cancel: name == "cancel",
                        provider: (!rest.is_empty()).then(|| rest.to_owned()),
                    });
                }
            }
            "browser" => match BrowserSource::parse(rest) {
                None => self.error("Use :browser [publisher|scihub|extension]"),
                Some(source) => {
                    if let Some(item) = self.require_current() {
                        self.browser_download(item.id, source);
                    }
                }
            },
            "downloads" => {
                self.mode = Mode::Review(Box::new(Review::Report {
                    title: "PDF downloads".into(),
                    scroll: 0,
                    lines: self.download_lines(),
                    confirm: None,
                }))
            }
            "fetch" => self.fetch(),
            "formula" => self.formula(false),
            "regenerate" => self.formula(true),
            "edit" => self.run(Action::Edit),
            "attach" => self.open_attach(rest),
            "files" => self.run(Action::Files),
            "open" if rest == "url" => self.run(Action::OpenUrl),
            "open" => self.open_file((!rest.is_empty()).then_some(rest)),
            "details" => self.run(Action::Details),
            "help" => self.mode = Mode::Help(Help::new(rest)),
            "refresh" => self.run(Action::Refresh),
            "quit" | "q" => self.quit = true,
            "search" => {
                self.set_query(rest);
                if let Some(error) = self.query_error.clone() {
                    self.error(error);
                }
            }
            "copy" if rest.is_empty() => self.run(Action::CopyMenu),
            "copy" => self.copy(rest),
            "export" => match rest {
                "" | "biblatex" => self.open_export(Format::Biblatex),
                name => match Format::ALL.into_iter().find(|f| f.name() == name) {
                    Some(f) => self.open_export(f),
                    None => self.error("Use :export biblatex, bibtex, csl-json, ris or text"),
                },
            },
            "select" => match rest {
                "all" => self.selected.extend(self.ids.iter().cloned()),
                "none" => {
                    self.selected.clear();
                    self.anchor = None;
                }
                _ => self.error("Use :select all or :select none"),
            },
            "width" => {
                let usage = "Use :width key or authors, then auto, hide or a width of at least 4";
                let mut parts = rest.split_whitespace();
                let column = match parts.next() {
                    Some("key") => &mut self.columns.key,
                    Some("authors") => &mut self.columns.authors,
                    _ => return self.error(usage),
                };
                *column = match (parts.next(), parts.next()) {
                    (Some("auto"), None) => None,
                    (Some("hide"), None) => Some(0),
                    (Some(value), None) => match value.parse::<u16>() {
                        Ok(width @ 4..) => Some(width),
                        _ => return self.error(usage),
                    },
                    _ => return self.error(usage),
                };
            }
            "sort" => {
                let mut words = rest.split_whitespace();
                let name = words.next().unwrap_or_default();
                let sort = Sort::ALL.into_iter().find(|sort| sort.as_str() == name);
                let direction = words.next();
                match (sort, direction) {
                    (Some(sort), None | Some("asc" | "desc")) if words.next().is_none() => {
                        self.sort = sort;
                        self.descending = direction == Some("desc");
                        self.refresh();
                    }
                    _ => self.error("Use :sort title, author, year, key or added, then desc"),
                }
            }
            _ => self.error(format!("Unknown command '{name}'. See :help")),
        }
    }

    /// The search works like the one in the library: `Enter` keeps it and `Esc` clears it.
    fn help_key(&mut self, mut help: Help, key: KeyEvent) {
        let searching = !help.search.text().is_empty();
        match key.code {
            // The view clamps scrolling to the matches.
            KeyCode::Down => help.scroll += 1,
            KeyCode::Up => help.scroll = help.scroll.saturating_sub(1),
            KeyCode::PageDown => help.scroll += 10,
            KeyCode::PageUp => help.scroll = help.scroll.saturating_sub(10),
            KeyCode::Esc if help.typing || searching => {
                help = Help {
                    page: help.page,
                    ..Help::default()
                }
            }
            KeyCode::Enter if help.typing => help.typing = false,
            _ if help.typing => {
                let before = help.search.text().to_string();
                help.search.key(key);
                if help.search.text() != before {
                    help.scroll = 0;
                }
            }
            KeyCode::Char('/') => help.typing = true,
            // A search covers all pages.
            KeyCode::Tab | KeyCode::BackTab | KeyCode::Right | KeyCode::Left if !searching => {
                help.scroll = 0;
                help.page = match key.code {
                    KeyCode::Tab | KeyCode::Right => help.page.next(),
                    _ => help.page.previous(),
                };
            }
            KeyCode::Char('g') | KeyCode::Home => help.scroll = 0,
            KeyCode::Char('G') | KeyCode::End => help.scroll = usize::MAX / 2,
            KeyCode::Char('j') => help.scroll += 1,
            KeyCode::Char('k') => help.scroll = help.scroll.saturating_sub(1),
            KeyCode::Char(' ') => help.scroll += 10,
            KeyCode::Esc | KeyCode::Enter | KeyCode::Char('q' | '?') => return,
            _ => {}
        }
        self.mode = Mode::Help(help);
    }

    // ---- Copying ----

    fn copy_key(&mut self, key: KeyEvent) {
        if key.code == KeyCode::Esc || key.code == KeyCode::Char('q') {
            return;
        }
        let choice = COPY_CHOICES
            .iter()
            .find(|(letter, ..)| key.code == KeyCode::Char(*letter));
        match choice {
            Some((_, name, _)) => self.copy(name),
            None => self.mode = Mode::Copy,
        }
    }

    fn copy(&mut self, what: &str) {
        let ids = self.targets();
        if ids.is_empty() {
            return self.info("Nothing to copy");
        }
        let format = Format::ALL.into_iter().find(|f| f.name() == what);
        if let Some(format) = format {
            return self.jobs.start(Job::CopyEntries { ids, format });
        }
        let items: Result<Vec<Item>> = ids.iter().map(|id| self.library.show(id)).collect();
        let items = match items {
            Ok(items) => items,
            Err(error) => return self.error(error.message),
        };
        let keys: Vec<&str> = items.iter().map(|item| item.key.as_str()).collect();
        let keys = keys.join(",");
        let values: Vec<String> = match what {
            "pandoc" => vec![format!("[@{}]", keys.replace(',', "; @"))],
            "key" => vec![keys],
            "cite" => vec![self.citation.replace("{keys}", &keys)],
            "doi" => items
                .iter()
                .flat_map(|item| &item.identifiers)
                .filter(|identifier| identifier.scheme == Scheme::Doi)
                .map(|identifier| bare_doi(&identifier.value).to_string())
                .collect(),
            "url" => items
                .iter()
                .filter_map(|item| item.text(TextField::Url))
                .map(str::to_string)
                .collect(),
            "path" => items
                .iter()
                .flat_map(|item| &item.attachments)
                .filter(|file| file.primary)
                .filter_map(|file| self.library.attachment_path(file).ok())
                .map(|path| path.to_string_lossy().into_owned())
                .collect(),
            _ => {
                return self.error("Use :copy key, cite, pandoc, biblatex, bibtex, csl-json, ris, text, doi, url or path");
            }
        };
        if values.is_empty() {
            return self.error(format!("No {what} to copy"));
        }
        let text = values.join("\n");
        let what = if text.chars().count() <= 60 && !text.contains('\n') {
            text.clone()
        } else {
            format!("{what} of {} references", ids.len())
        };
        self.jobs.start(Job::Copy { text, what });
    }

    // ---- Editor ----

    fn open_editor(&mut self, editor: Editor) {
        let mut editor = Box::new(editor);
        self.preview_key(&mut editor);
        self.mode = Mode::Editor(editor);
    }

    fn editor_key(&mut self, mut editor: Box<Editor>, key: KeyEvent) {
        if editor.saving {
            self.mode = Mode::Editor(editor);
            return;
        }
        if let Some(prompt) = editor.prompt {
            match (prompt, key.code) {
                (Prompt::Discard, KeyCode::Char('y')) => return self.close_editor(),
                (Prompt::Discard, KeyCode::Char('s')) => {
                    editor.prompt = None;
                    return self.save(editor);
                }
                (Prompt::Overrides, KeyCode::Char(choice @ ('k' | 'd'))) => {
                    editor.prompt = None;
                    return self.save_with_overrides(editor, Some(choice == 'k'));
                }
                (Prompt::Conflict, KeyCode::Char(choice @ ('r' | 'l'))) => {
                    let id = editor.base.as_ref().map(|item| item.id.clone());
                    match self.library.show(&id.unwrap_or_default()) {
                        Ok(latest) if choice == 'r' => editor.rebase(latest),
                        Ok(latest) => *editor = Editor::edit(latest),
                        Err(error) => {
                            editor.prompt = None;
                            editor.error = Some(error.message);
                        }
                    }
                    self.preview_key(&mut editor);
                }
                (_, KeyCode::Esc | KeyCode::Char('n')) => editor.prompt = None,
                _ => {}
            }
            self.mode = Mode::Editor(editor);
            return;
        }

        editor.error = None;
        if is_control(&key, 's') || key.code == KeyCode::F(2) {
            return self.save(editor);
        }
        let field = editor.field_mut();
        let is_type = field.id == FieldId::Type;
        match key.code {
            KeyCode::Esc => {
                if !editor.dirty() {
                    return self.close_editor();
                }
                editor.prompt = Some(Prompt::Discard);
            }
            KeyCode::Tab => editor.step(true),
            KeyCode::BackTab => editor.step(false),
            KeyCode::Enter if !field.input.is_multiline() => editor.step(true),
            KeyCode::Up | KeyCode::Down => {
                let moved = field.input.is_multiline() && field.input.key(key);
                if !moved {
                    editor.step(key.code == KeyCode::Down);
                }
            }
            KeyCode::Left if is_type => editor.cycle_type(false),
            KeyCode::Right | KeyCode::Char(' ') if is_type => editor.cycle_type(true),
            _ if is_type => {}
            _ if field.locked => {
                editor.error =
                    Some("This value can only be changed with `foli update --stdin`".into());
            }
            _ => {
                field.input.key(key);
            }
        }
        self.preview_key(&mut editor);
        self.mode = Mode::Editor(editor);
    }

    fn save(&mut self, editor: Box<Editor>) {
        self.save_with_overrides(editor, None)
    }

    fn save_with_overrides(&mut self, mut editor: Box<Editor>, keep: Option<bool>) {
        let mut patch = match editor.patch() {
            Ok(patch) => patch,
            Err(e) => {
                editor.error = Some(e.message);
                self.mode = Mode::Editor(editor);
                return;
            }
        };
        if let Some(mut after) = editor.base.clone()
            && after.apply(&patch).is_ok()
        {
            let mut stale = Vec::new();
            for (&field, value) in &after.overrides {
                if value.stale {
                    stale.push(field.as_str());
                    if let Some(keep) = keep {
                        patch
                            .overrides
                            .insert(field, keep.then(|| value.latex.clone()));
                    }
                }
            }
            if !stale.is_empty() && keep.is_none() {
                editor.prompt = Some(Prompt::Overrides);
                editor.error = Some(format!("Stale LaTeX overrides for {}", stale.join(", ")));
                self.mode = Mode::Editor(editor);
                return;
            }
        }
        if self.editing_batch.is_some() {
            return self.amend_draft(patch);
        }
        if editor.base.is_some() && !editor.dirty() && keep.is_none() {
            self.info("Nothing changed");
            return;
        }
        editor.saving = true;
        self.jobs.start(match &editor.base {
            None => Job::Add(patch),
            Some(item) => Job::Update {
                id: item.id.clone(),
                revision: item.revision,
                patch,
            },
        });
        self.mode = Mode::Editor(editor);
    }

    fn preview_key(&self, editor: &mut Editor) {
        let text = |id: FieldId| {
            editor
                .fields
                .iter()
                .find(|field| field.id == id)
                .map(|field| field.input.text().trim().to_string())
                .unwrap_or_default()
        };
        let typed = text(FieldId::Key);
        let generated = || {
            if text(FieldId::Text(TextField::Title)).is_empty() {
                return Err(Error::invalid("enter a title to see it"));
            }
            // An unfinished key must not hide the generated one.
            let mut draft = editor.clone();
            if let Some(field) = draft.fields.iter_mut().find(|f| f.id == FieldId::Key) {
                field.input.set(&field.original);
            }
            let patch = draft.patch()?;
            self.library.preview_key(&patch, editor.base.as_ref())
        };
        editor.key_preview = match &editor.base {
            None if !typed.is_empty() => typed,
            None => generated().unwrap_or_else(|error| error.message),
            Some(item) if !typed.is_empty() && typed != item.key => {
                format!("{} becomes {typed}; the old key stays an alias", item.key)
            }
            Some(item) => match generated() {
                Ok(key) if key != item.key => format!("{} (kept; formula gives {key})", item.key),
                _ => item.key.clone(),
            },
        };
    }

    // ---- Files ----

    fn browser_download(&mut self, id: String, source: BrowserSource) {
        match self.library.browser_directory(source) {
            Ok(Some(directory)) => self.info(format!(
                "Save the PDF from your browser in {}  ·  :cancel to stop",
                directory.display()
            )),
            Ok(None) => self.info("Waiting for the Foli extension  ·  :cancel to stop"),
            Err(error) => return self.error(error.message),
        }
        self.jobs.start(Job::Browser { id, source });
    }

    fn open_attach(&mut self, path: &str) {
        if let Some(item) = self.require_current() {
            self.mode = Mode::Attach(Box::new(self.attach_form(&item, None, path)));
        }
    }

    fn attach_form(&self, item: &Item, relink: Option<String>, path: &str) -> AttachForm {
        let mut form = AttachForm {
            item: item.id.clone(),
            key: item.key.clone(),
            relink,
            path: Input::new(path),
            label: Input::default(),
            primary: item.attachments.is_empty(),
            active: 0,
            preview: None,
            note: None,
        };
        self.preview_attach(&mut form);
        form
    }

    fn preview_attach(&self, form: &mut AttachForm) {
        if form.path.text().trim().is_empty() {
            form.preview = None;
            return;
        }
        let path = typed_path(&self.paths.home, form.path.text());
        let proposal = self.library.show(&form.item).and_then(|item| {
            let label = match &form.relink {
                Some(id) => crate::attachments::find(&item, id)?.label.clone(),
                None => Some(form.label.text().to_string()),
            };
            self.library.propose(&item, &path, label.as_deref())
        });
        form.preview = Some(proposal.map_err(|error| error.message));
    }

    fn attach_key(&mut self, mut form: Box<AttachForm>, key: KeyEvent) {
        let count = if form.relink.is_some() { 1 } else { 3 };
        form.note = None;
        match key.code {
            KeyCode::Esc => return,
            KeyCode::Enter => match &form.preview {
                Some(Ok(_)) => {
                    let path = typed_path(&self.paths.home, form.path.text());
                    self.info("Working on the file…");
                    self.jobs.start(Job::Attach { form, path });
                    return;
                }
                Some(Err(error)) => form.note = Some(error.clone()),
                None => form.note = Some("Enter the path of a file".into()),
            },
            KeyCode::Tab if form.active == 0 => {
                match complete(&self.paths.home, form.path.text()) {
                    Some((text, choices)) => {
                        if text == form.path.text() && choices.len() <= 1 {
                            form.active = 1 % count;
                        } else if choices.len() > 1 {
                            form.note = Some(choices.join("  "));
                        }
                        form.path.set(&text);
                    }
                    None => form.active = 1 % count,
                }
            }
            KeyCode::Tab | KeyCode::Down => form.active = (form.active + 1) % count,
            KeyCode::BackTab | KeyCode::Up => form.active = (form.active + count - 1) % count,
            KeyCode::Char(' ') if form.active == 2 => form.primary = !form.primary,
            _ => {
                match form.active {
                    0 => form.path.key(key),
                    1 => form.label.key(key),
                    _ => false,
                };
            }
        }
        self.preview_attach(&mut form);
        self.mode = Mode::Attach(form);
    }

    fn open_files(&mut self, item: Item) {
        self.mode = Mode::Files(Box::new(Files {
            status: statuses(&self.library, &item),
            item,
            cursor: 0,
            confirm: None,
        }));
    }

    fn open_file(&mut self, which: Option<&str>) {
        let Some(item) = self.require_current() else {
            return;
        };
        if item.attachments.is_empty() {
            let key = self.keys.key(Action::Attach);
            return self.info(format!("No files yet. Press {key} to attach one."));
        }
        match self.library.file_to_open(&item, which) {
            Ok((_, path)) => self.jobs.start(Job::Open(path)),
            Err(error) => self.error(error.message),
        }
    }

    fn open_url(&mut self) {
        let Some(item) = self.require_current() else {
            return;
        };
        match web_page(&item) {
            Some(url) => self.jobs.start(Job::OpenUrl(url)),
            None => self.info("No web address, DOI or arXiv ID to open"),
        }
    }

    fn files_key(&mut self, mut files: Box<Files>, key: KeyEvent) {
        let file = files.item.attachments.get(files.cursor);
        if let Some((change, _)) = files.confirm.take() {
            if let Some(file) = file
                && confirms(&key)
            {
                self.change_file(&files.item, &file.id, change);
            }
            self.mode = Mode::Files(files);
            return;
        }
        match key.code {
            KeyCode::Esc | KeyCode::Char('q') => return,
            KeyCode::Char('b') => {
                self.browser_download(files.item.id, BrowserSource::Extension);
                return;
            }
            KeyCode::Char('a' | 'F') => {
                self.mode = Mode::Attach(Box::new(self.attach_form(&files.item, None, "")));
                return;
            }
            _ => {}
        }
        let Some(file) = file else {
            self.mode = Mode::Files(files);
            return;
        };
        match key.code {
            KeyCode::Char('j') | KeyCode::Down => {
                files.cursor = (files.cursor + 1).min(files.item.attachments.len() - 1);
            }
            KeyCode::Char('k') | KeyCode::Up => files.cursor = files.cursor.saturating_sub(1),
            KeyCode::Enter => match self.library.file_to_open(&files.item, Some(&file.id)) {
                Ok((_, path)) => self.jobs.start(Job::Open(path)),
                Err(error) => self.error(error.message),
            },
            KeyCode::Char('p') => self.change_file(&files.item, &file.id, FileChange::Primary),
            KeyCode::Char('l') => {
                let form = self.attach_form(&files.item, Some(file.id.clone()), "");
                self.mode = Mode::Attach(Box::new(form));
                return;
            }
            KeyCode::Char('r') => {
                match self
                    .library
                    .rename_attachment(&files.item.id, &file.id, None, true)
                {
                    Ok(outcome) if outcome.value.changed => {
                        let text = format!("Rename to {}?", outcome.value.attachment.path);
                        files.confirm = Some((FileChange::Rename, text));
                    }
                    Ok(_) => self.info("The name is up to date"),
                    Err(error) => self.error(error.message),
                }
            }
            KeyCode::Char('d') => {
                let text = "Detach this file? It stays on disk.".to_string();
                files.confirm = Some((FileChange::Detach, text));
            }
            KeyCode::Char('D') => {
                match self
                    .library
                    .detach_and_delete(&files.item.id, &file.id, None, true)
                {
                    Ok(_) => {
                        let text = if file.origin == Origin::Linked {
                            "Delete from disk for good? This is your own file, not a Foli copy."
                        } else {
                            "Delete this copy from disk for good?"
                        };
                        files.confirm = Some((FileChange::Delete, text.into()));
                    }
                    Err(error) => self.error(error.message),
                }
            }
            _ => {}
        }
        self.mode = Mode::Files(files);
    }

    fn change_file(&mut self, item: &Item, attachment: &str, change: FileChange) {
        self.jobs.start(Job::File {
            item: item.id.clone(),
            attachment: attachment.to_string(),
            change,
        });
    }

    // ---- Export ----

    fn open_export(&mut self, format: Format) {
        let selection = self.targets();
        if selection.is_empty() {
            return self.info("Nothing to export");
        }
        let mut export = Box::new(Export {
            count: selection.len(),
            selection,
            all: false,
            format,
            request: 0,
            lines: None,
            text: String::new(),
            warnings: Vec::new(),
            scroll: 0,
            save: None,
        });
        self.render(&mut export);
        self.mode = Mode::Export(export);
    }

    fn render(&mut self, export: &mut Export) {
        self.requests += 1;
        export.request = self.requests;
        export.count = export.selection.len();
        export.lines = None;
        export.warnings.clear();
        export.scroll = 0;
        let ids = if export.all {
            Vec::new()
        } else {
            export.selection.clone()
        };
        self.jobs.start(Job::Render {
            request: export.request,
            ids,
            format: export.format,
        });
    }

    fn export_key(&mut self, mut export: Box<Export>, key: KeyEvent) {
        if let Some(save) = &mut export.save {
            match key.code {
                _ if save.busy => {}
                KeyCode::Esc => export.save = None,
                KeyCode::Enter if save.path.text().trim().is_empty() => {
                    save.error = Some("Enter a file name".into());
                }
                KeyCode::Enter => {
                    save.busy = true;
                    save.error = None;
                    self.jobs.start(Job::WriteExport {
                        path: typed_path(&self.paths.home, save.path.text()),
                        text: export.text.clone(),
                        force: save.overwrite,
                    });
                }
                _ => {
                    if save.path.key(key) {
                        save.overwrite = false;
                        save.error = None;
                    }
                }
            }
            self.mode = Mode::Export(export);
            return;
        }
        let ready = matches!(export.lines, Some(Ok(_)));
        match key.code {
            KeyCode::Esc | KeyCode::Char('q') => return,
            KeyCode::Char('j') | KeyCode::Down => export.scroll += 1,
            KeyCode::Char('k') | KeyCode::Up => export.scroll = export.scroll.saturating_sub(1),
            KeyCode::PageDown | KeyCode::Char(' ') => export.scroll += 10,
            KeyCode::PageUp => export.scroll = export.scroll.saturating_sub(10),
            KeyCode::Char('g') | KeyCode::Home => export.scroll = 0,
            KeyCode::Char('G') | KeyCode::End => export.scroll = usize::MAX / 2,
            KeyCode::Char('b') => {
                export.format = match export.format {
                    Format::Biblatex => Format::Bibtex,
                    Format::Bibtex => Format::CslJson,
                    Format::CslJson => Format::Ris,
                    Format::Ris => Format::Text,
                    Format::Text => Format::Biblatex,
                };
                self.render(&mut export);
            }
            KeyCode::Char('a') => {
                export.all = !export.all;
                self.render(&mut export);
            }
            KeyCode::Char('y') if ready => self.jobs.start(Job::Copy {
                text: export.text.clone(),
                what: "the bibliography".into(),
            }),
            KeyCode::Char('w' | 's') if ready => {
                export.save = Some(SaveForm {
                    path: Input::new("~/"),
                    error: None,
                    overwrite: false,
                    busy: false,
                });
            }
            _ => {}
        }
        self.mode = Mode::Export(export);
    }
}

/// The URL of the reference, or else the page of its DOI or arXiv ID. The URL may come from an
/// imported file, so other schemes, such as `file:`, are not opened.
fn web_page(item: &Item) -> Option<Url> {
    let id = |scheme| {
        let id = item.identifiers.iter().find(|id| id.scheme == scheme);
        id.map(|id| id.value.as_str())
    };
    item.text(TextField::Url)
        .and_then(|url| Url::parse(url).ok())
        .filter(|url| matches!(url.scheme(), "http" | "https"))
        .or_else(|| id(Scheme::Doi).map(|doi| doi_page(bare_doi(doi))))
        .or_else(|| id(Scheme::Arxiv).map(|id| arxiv_page(bare_arxiv(id))))
}

/// The answer to a yes or no question.
fn confirms(key: &KeyEvent) -> bool {
    matches!(key.code, KeyCode::Char('y') | KeyCode::Enter)
}

fn is_control(key: &KeyEvent, letter: char) -> bool {
    key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char(letter)
}

fn statuses(library: &Library, item: &Item) -> Vec<FileStatus> {
    item.attachments
        .iter()
        .map(|file| {
            library
                .attachment_status(file)
                .unwrap_or(FileStatus::Missing)
        })
        .collect()
}

/// Commands whose name starts with the typed word.
pub fn matching_commands(text: &str) -> Vec<(&'static str, &'static str, &'static str)> {
    let word = text.split_whitespace().next().unwrap_or_default();
    let complete = text.contains(char::is_whitespace);
    COMMANDS
        .iter()
        .copied()
        .filter(|(name, ..)| {
            if complete {
                *name == word
            } else {
                name.starts_with(word)
            }
        })
        .collect()
}

fn common_prefix(names: &[String]) -> Option<String> {
    let mut common = names.first()?.clone();
    for name in names {
        while !name.starts_with(&common) {
            common.pop();
        }
    }
    Some(common)
}

fn expand_home(home: &Path, text: &str) -> PathBuf {
    match text.strip_prefix("~/") {
        Some(rest) => home.join(rest),
        None => PathBuf::from(text),
    }
}

/// Accept paths as terminals paste them: quoted, or with escaped spaces.
fn dropped_pdf(text: &str) -> bool {
    let path = text.trim().trim_matches(['\'', '"']);
    !path.contains('\n')
        && path.to_ascii_lowercase().ends_with(".pdf")
        && (path.starts_with('/') || path.starts_with("~/") || path.starts_with("./"))
}

fn typed_path(home: &Path, text: &str) -> PathBuf {
    let text = text.trim();
    for quote in ['\'', '"'] {
        if let Some(inner) = text
            .strip_prefix(quote)
            .and_then(|rest| rest.strip_suffix(quote))
        {
            return expand_home(home, inner);
        }
    }
    let path = expand_home(home, text);
    if !text.contains('\\') || path.symlink_metadata().is_ok() {
        return path;
    }
    let mut plain = String::new();
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        plain.extend(if c == '\\' { chars.next() } else { Some(c) });
    }
    expand_home(home, &plain)
}

/// Complete a path as far as it is unambiguous and list the candidates.
fn complete(home: &Path, text: &str) -> Option<(String, Vec<String>)> {
    let (directory, prefix) = match text.rfind('/') {
        Some(index) => text.split_at(index + 1),
        None => ("", text),
    };
    let folder = if directory.is_empty() {
        PathBuf::from(".")
    } else {
        expand_home(home, directory)
    };
    let mut names: Vec<String> = std::fs::read_dir(folder)
        .ok()?
        .filter_map(|entry| {
            let entry = entry.ok()?;
            let name = entry.file_name().into_string().ok()?;
            let hidden = name.starts_with('.') && !prefix.starts_with('.');
            if hidden || !name.starts_with(prefix) {
                return None;
            }
            let slash = if entry.path().is_dir() { "/" } else { "" };
            Some(format!("{name}{slash}"))
        })
        .collect();
    names.sort();
    let common = common_prefix(&names)?;
    Some((format!("{directory}{common}"), names))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn typed_paths_may_be_quoted_or_escaped() {
        let home = Path::new("/home/ada");
        let expected = Path::new("/nowhere/my paper.pdf");
        assert_eq!(typed_path(home, " '/nowhere/my paper.pdf' "), expected);
        assert_eq!(typed_path(home, "/nowhere/my paper.pdf"), expected);
        assert_eq!(typed_path(home, "/nowhere/my\\ paper.pdf"), expected);
        assert_eq!(typed_path(home, "~/a.pdf"), Path::new("/home/ada/a.pdf"));
    }

    #[test]
    fn paths_complete_to_the_common_part() {
        let dir = tempfile::tempdir().unwrap();
        for name in ["paper one.pdf", "paper two.pdf", ".hidden"] {
            std::fs::write(dir.path().join(name), "").unwrap();
        }
        std::fs::create_dir(dir.path().join("sub")).unwrap();
        let (text, names) = complete(dir.path(), "~/p").unwrap();
        assert_eq!((text.as_str(), names.len()), ("~/paper ", 2));
        assert_eq!(complete(dir.path(), "~/s").unwrap().0, "~/sub/");
        assert!(complete(dir.path(), "~/x").is_none());
    }
}
