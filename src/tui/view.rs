//! Drawing. Every string from the library goes through `fit` or `pad`, which replace control
//! characters and keep columns aligned.

use crossterm::event::KeyCode;
use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Clear, Paragraph};

use super::app::review::Review;
use super::app::{
    App, AttachForm, COPY_CHOICES, Columns, Export, Files, Mode, SaveForm, matching_commands,
};
use super::editor::{Editor, EditorLayout, FieldId, Prompt};
use super::help::{Help, Hint, Page, Row, Section, sections};
use super::input::{Input, columns, fit, pad, split_columns};
use super::keys::Action;
use super::theme::Palette;
use crate::attachments::{FileStatus, authors};
use crate::config::Format;
use crate::search::Sort;
use crate::model::{Item, RelationType, Role, TextField};

/// Width of the editor's label column, including the change marker.
const LABELS: u16 = 16;
const ABSTRACT_ROWS: usize = 5;

pub fn draw(frame: &mut Frame, app: &mut App) {
    let p = Palette::of(app.theme);
    let area = frame.area();
    if area.width < 40 || area.height < 10 {
        if let Mode::Editor(editor) = &mut app.mode {
            editor.layout = EditorLayout::default();
        }
        app.rows = Rect::default();
        let text = fit("Foli needs at least 40x10", area.width.into());
        frame.render_widget(Paragraph::new(text), area);
        return;
    }
    let [main, message, hints] = Layout::vertical([
        Constraint::Min(1),
        Constraint::Length(1),
        Constraint::Length(1),
    ])
    .areas(area);

    // Full-screen modes replace the table. The others draw on top of it.
    let mut mode = std::mem::replace(&mut app.mode, Mode::Normal);
    match &mut mode {
        Mode::Browse(browse) => {
            let side = if main.width >= 78 {
                let [side, table] =
                    Layout::horizontal([Constraint::Length(30), Constraint::Min(40)]).areas(main);
                library(p, frame, table, app);
                side
            } else {
                main
            };
            let title = Span::styled(format!(" {} ", browse.title), p.panel_title);
            let block = Block::bordered().border_style(p.border).title(title);
            let inner = block.inner(side);
            frame.render_widget(block, side);
            let offset = (browse.cursor + 1).saturating_sub(inner.height as usize);
            for (i, (label, _)) in browse
                .entries
                .iter()
                .enumerate()
                .skip(offset)
                .take(inner.height as usize)
            {
                let style = if i == browse.cursor {
                    p.cursor
                } else {
                    Style::new()
                };
                line(
                    frame,
                    inner,
                    (i - offset) as u16,
                    styled(pad(label, inner.width.into()), style),
                );
            }
        }
        Mode::Review(screen) => review(p, frame, main, screen),
        Mode::Help(screen) => help(p, frame, main, app, screen),
        Mode::Export(export) => preview(p, frame, main, export),
        Mode::Editor(_) => {}
        _ => library(p, frame, main, app),
    }
    app.mode = mode;
    if let Mode::Editor(form) = &mut app.mode {
        editor(p, frame, main, form);
    }
    match &app.mode {
        Mode::Copy => copy_menu(p, frame, main, app.citation()),
        Mode::Attach(form) => attach(p, frame, main, form),
        Mode::Files(list) => files(p, frame, main, list),
        _ => {}
    }
    message_line(p, frame, message, app);
    hint_line(p, frame, hints, app);
}

fn line(frame: &mut Frame, area: Rect, row: u16, content: impl Into<Line<'static>>) {
    if row < area.height {
        let area = Rect::new(area.x, area.y + row, area.width, 1);
        let content: Line<'static> = content.into();
        frame.render_widget(content, area);
    }
}

fn styled(text: impl Into<String>, style: Style) -> Line<'static> {
    Line::from(Span::styled(text.into(), style))
}

/// Draw a text field and, when active, put the terminal cursor in it.
fn input(frame: &mut Frame, area: Rect, field: &Input, active: bool, style: Style) {
    let (text, cursor) = field.window(area.width.into());
    frame.render_widget(styled(text, style), area);
    if active {
        frame.set_cursor_position((area.x + cursor, area.y));
    }
}

/// A centered box, at most as large as the available area.
fn popup(p: &Palette, frame: &mut Frame, area: Rect, width: u16, height: u16, title: &str) -> Rect {
    let width = width.min(area.width);
    let height = height.min(area.height);
    let outer = Rect::new(
        area.x + (area.width - width) / 2,
        area.y + (area.height - height) / 2,
        width,
        height,
    );
    let title = format!(" {} ", fit(title, usize::from(width).saturating_sub(6)));
    let block = Block::bordered().title(title).border_style(p.accent);
    let inner = block.inner(outer);
    frame.render_widget(Clear, outer);
    frame.render_widget(block, outer);
    inner
}

// ---- Library ----

/// From this width on, details go beside the list instead of below it.
const BESIDE: u16 = 200;
/// The least room for details beside the list, including a blank column between them.
const DETAILS_MIN: u16 = 60;

/// Divide the space between the list and the details, if there is room for them.
fn split(area: Rect, columns: Columns) -> (Rect, Option<Rect>) {
    if area.width >= BESIDE {
        let most = area.width - DETAILS_MIN;
        let list = u16::try_from(Widths::wanted(columns)).map_or(most, |width| width.min(most));
        let [list, _, details] = Layout::horizontal([
            Constraint::Length(list),
            Constraint::Length(1),
            Constraint::Min(1),
        ])
        .areas(area);
        (list, Some(details))
    } else if area.height >= 15 {
        let height = ((area.height + 1) * 2 / 5).min(12);
        let [list, details] =
            Layout::vertical([Constraint::Min(2), Constraint::Length(height)]).areas(area);
        (list, Some(details))
    } else {
        (area, None)
    }
}

fn library(p: &Palette, frame: &mut Frame, area: Rect, app: &mut App) {
    let [header, body] = Layout::vertical([Constraint::Length(1), Constraint::Min(1)]).areas(area);
    line(frame, header, 0, header_line(p, app, area.width.into()));
    let (list, details_area) = if app.details && !app.ids.is_empty() {
        split(body, app.columns)
    } else {
        (body, None)
    };
    let [columns, rows] = Layout::vertical([Constraint::Length(1), Constraint::Min(1)]).areas(list);

    let widths = Widths::new(list.width.into(), app.columns);
    let titles = ["", "Title", "Authors", "Year", "File", "Citation key"];
    let mut headings = [p.heading; 6];
    let sorted = match app.sort {
        Sort::Title => Some(1),
        Sort::Author => Some(2),
        Sort::Year => Some(3),
        Sort::Key => Some(5),
        Sort::Added => None,
    };
    if let Some(column) = sorted {
        headings[column] = p.sorted;
    }
    line(frame, columns, 0, widths.row(titles, headings, p.heading));

    app.rows = rows;
    let height = usize::from(rows.height);
    app.page = height.saturating_sub(1).max(1);
    app.offset = scrolled(app.offset, app.cursor, height);
    app.offset = app.offset.min(app.ids.len().saturating_sub(height));
    if app.ids.is_empty() {
        empty(p, frame, rows, app);
    }
    for row in 0..height {
        let index = app.offset + row;
        let selected = app.is_selected(index);
        let current = index == app.cursor;
        let Some(item) = app.item(index) else {
            continue;
        };
        let cells = [
            if selected { "*" } else { "" },
            item.title(),
            &authors(item),
            &year(item),
            &file_mark(item),
            &item.key,
        ];
        let list = &p.list;
        let mut styles = [Style::new(), list.title, list.authors, list.year, list.file, list.key];
        let mut gap = Style::new();
        // Highlighted rows keep one style so that they read as a unit.
        if selected || current {
            let base = if selected { p.chosen } else { Style::new() };
            gap = if current { base.patch(p.cursor) } else { base };
            styles = [gap; 6];
        }
        line(frame, rows, row as u16, widths.row(cells, styles, gap));
    }
    if let Some(details_area) = details_area
        && let Some(item) = app.current()
    {
        details(p, frame, details_area, &item);
    }
}

/// The first visible row after moving just enough to show the cursor.
fn scrolled(offset: usize, cursor: usize, height: usize) -> usize {
    if cursor < offset {
        cursor
    } else if cursor >= offset + height {
        cursor + 1 - height
    } else {
        offset
    }
}

/// Wider titles would only push the other columns away from them.
const TITLE_MAX: usize = 80;
const AUTHORS_MAX: usize = 30;
/// Long enough to show most generated keys in full.
const KEY_FULL: usize = 42;
const GAP: &str = "  ";

struct Widths {
    key: usize,
    authors: usize,
    title: usize,
    /// Unused space after the last column.
    blank: usize,
}

impl Widths {
    /// The marker, year and file, including the gaps before the last two.
    const FIXED: usize = 11 + 2 * GAP.len();

    fn new(total: usize, columns: Columns) -> Self {
        let free = total.saturating_sub(Self::FIXED);
        let shared = free.saturating_sub(2 * GAP.len());
        let key = columns
            .key
            .map(usize::from)
            .unwrap_or_else(|| (shared * 3 / 10).clamp(12, 32));
        let authors = columns.authors.map(usize::from).unwrap_or_else(|| {
            if total < 70 {
                0
            } else {
                (shared / 4).clamp(14, AUTHORS_MAX)
            }
        });
        // Leave room for the title even if the terminal shrinks. A temporary
        // reduction must never overwrite the user's saved widths.
        let title_min = 12 + GAP.len();
        let with_gap = |width: usize| if width > 0 { width + GAP.len() } else { 0 };
        let key = key.min(free.saturating_sub(title_min));
        let remaining = free.saturating_sub(with_gap(key));
        let authors = authors.min(remaining.saturating_sub(title_min));
        let authors = if authors < 4 { 0 } else { authors };
        let title = remaining.saturating_sub(with_gap(authors));
        let spare = title.saturating_sub(TITLE_MAX);
        // The key comes last, so it can grow without moving other columns.
        let (key, blank) = if columns.key.is_none() {
            (key + spare, 0)
        } else {
            (key, spare)
        };
        Self {
            key,
            authors,
            title: title - spare,
            blank,
        }
    }

    /// The list width that fits every column. More would only add blank space.
    fn wanted(columns: Columns) -> usize {
        let with_gap = |width: Option<u16>, auto| match width.map_or(auto, usize::from) {
            0 => 0,
            width => width + GAP.len(),
        };
        Self::FIXED
            + TITLE_MAX
            + with_gap(columns.authors, AUTHORS_MAX)
            + with_gap(columns.key, KEY_FULL)
    }

    /// Cells in display order, each with its style. `gap` styles the space between them.
    fn row(&self, cells: [&str; 6], styles: [Style; 6], gap: Style) -> Line<'static> {
        let widths = [1, self.title, self.authors, 4, 5, self.key];
        let mut spans = Vec::new();
        for (index, ((cell, style), width)) in cells.iter().zip(styles).zip(widths).enumerate() {
            // A hidden column takes no gap either.
            if width == 0 {
                continue;
            }
            if index > 0 {
                spans.push(Span::styled(if index == 1 { " " } else { GAP }, gap));
            }
            spans.push(Span::styled(pad(cell, width), style));
        }
        // The cursor row is highlighted up to the edge.
        spans.push(Span::styled(" ".repeat(self.blank), gap));
        Line::from(spans)
    }
}

fn year(item: &Item) -> String {
    item.year
        .map_or_else(|| "n.d.".into(), |year| year.to_string())
}

/// `pdf` for one file, `pdf+2` for more.
fn file_mark(item: &Item) -> String {
    let Some(primary) = item.attachments.iter().find(|file| file.primary) else {
        return String::new();
    };
    let kind = primary
        .path
        .rsplit_once('.')
        .map_or("file", |(_, extension)| extension)
        .to_lowercase();
    let kind: String = kind.chars().take(4).collect();
    match item.attachments.len() {
        1 => kind,
        count => {
            let kind: String = kind.chars().take(3).collect();
            format!("{kind}+{}", (count - 1).min(9))
        }
    }
}

fn header_line(p: &Palette, app: &App, width: usize) -> Line<'static> {
    let arrow = if app.descending { "desc" } else { "asc" };
    let count = app.ids.len();
    let noun = if count == 1 {
        "reference"
    } else {
        "references"
    };
    let view = if app.trash { "TRASH | " } else { "" };
    let mut text = format!("{view}{count} {noun} | sort {} {arrow}", app.sort.as_str());
    if let Some(field) = app.secondary {
        let direction = if app.secondary_descending {
            "desc"
        } else {
            "asc"
        };
        text.push_str(&format!(", {} {direction}", field.as_str()));
    }
    if app.fuzzy {
        text.push_str(" | fuzzy");
    }
    if app.full_text {
        text.push_str(" | PDF text");
    }
    let count = app.selection_count();
    if count > 0 {
        text.push_str(&format!(" | {count} selected"));
    }
    if app.working() > 0 {
        text.push_str(" | working...");
    }
    if !app.query.is_empty() {
        text.push_str(&format!(" | search: {}", app.query));
    }
    Line::from(vec![
        Span::styled(" Foli ", p.brand),
        Span::raw(fit(&text, width.saturating_sub(6))),
    ])
}

fn empty(p: &Palette, frame: &mut Frame, area: Rect, app: &App) {
    let (message, hints): (&str, &[(Action, &str)]) = if app.trash && app.query.is_empty() {
        (
            "Trash is empty.",
            &[(Action::ToggleTrash, "to return to the library.")],
        )
    } else if app.query.is_empty() {
        (
            "Your library is empty.",
            &[
                (Action::Add, "to add a reference."),
                (Action::Help, "for help."),
            ],
        )
    } else {
        (
            "No matching references.",
            &[(Action::Clear, "to clear the search.")],
        )
    };
    line(frame, area, 1, format!("  {message}"));
    let mut row = 2;
    for &(action, text) in hints {
        let key = app.keys.key(action);
        if key.is_empty() {
            continue;
        }
        let hint = Line::from(vec![
            Span::raw("  Press "),
            Span::styled(crate::text::printable(&key), p.key),
            Span::raw(format!(" {text}")),
        ]);
        if hint.width() <= usize::from(area.width) {
            line(frame, area, row, hint);
            row += 1;
        }
    }
}

fn details(p: &Palette, frame: &mut Frame, area: Rect, item: &Item) {
    // The list may shorten the key, so use all the room between the corners.
    let key = fit(&item.key, usize::from(area.width).saturating_sub(4));
    let block = Block::bordered()
        .border_style(p.border)
        .title(Span::styled(format!(" {key} "), p.panel_title));
    let inner = block.inner(area);
    frame.render_widget(block, area);
    let width = usize::from(inner.width);
    let d = &p.details;
    // A tall panel has room to show long values in full.
    let value_rows = if inner.height >= 20 { 4 } else { 1 };

    let mut lines: Vec<Line> = wrap(item.title(), width)
        .into_iter()
        .take(2)
        .map(|text| styled(text, p.bold))
        .collect();
    let people = |role: Role| {
        let people = item.contributors.iter().filter(|person| person.role == role);
        people.map(|person| person.display()).collect::<Vec<_>>().join("; ")
    };
    let org = &item.organization;
    let keys = |keys: Vec<&str>| keys.join(", ");
    let mut facts = vec![
        // As written in the editor and in `type:` searches.
        ("Type", item.item_type.as_str().to_owned(), d.kind),
        ("Authors", people(Role::Author), d.people),
        (
            "Corrections",
            keys(item.corrections.iter().map(|c| c.key.as_str()).collect()),
            d.corrections,
        ),
        (
            "Corrects",
            keys(
                item.relations
                    .iter()
                    .filter(|r| r.relation == RelationType::IsCorrectionOf)
                    .map(|r| r.target_key.as_str())
                    .collect(),
            ),
            d.corrections,
        ),
        ("Editors", people(Role::Editor), d.people),
        ("Translators", people(Role::Translator), d.people),
        ("Tags", org.tags.join(", "), d.tags),
        ("Collections", org.collections.join(", "), d.tags),
        (
            "Notes",
            org.notes.lines().next().unwrap_or_default().to_owned(),
            d.notes,
        ),
    ];
    // The same labels as in the editor.
    for (name, value, style) in [
        ("Date", item.issued.as_deref(), d.date),
        ("Published in", item.text(TextField::ContainerTitle), d.venue),
        ("Publisher", item.text(TextField::Publisher), Style::new()),
    ] {
        facts.push((name, value.unwrap_or_default().to_owned(), style));
    }
    let identifiers: Vec<String> = item
        .identifiers
        .iter()
        .map(|identifier| format!("{} {}", identifier.scheme.as_str(), identifier.value))
        .collect();
    facts.push(("Identifiers", identifiers.join(", "), d.link));
    let files: Vec<String> = item
        .attachments
        .iter()
        .map(|file| match &file.label {
            Some(label) => format!("{} [{label}]", file.path),
            None => file.path.clone(),
        })
        .collect();
    facts.push(("Files", files.join(", "), d.files));
    let url = item.text(TextField::Url).unwrap_or_default();
    facts.push(("URL", url.to_owned(), d.link));
    facts.push(("Also cited as", item.aliases.join(", "), d.quiet));
    for (name, value, style) in facts {
        if value.is_empty() {
            continue;
        }
        let values = wrap_rows(&value, width.saturating_sub(14), value_rows);
        for (row, value) in values.into_iter().enumerate() {
            lines.push(Line::from(vec![
                Span::styled(pad(if row == 0 { name } else { "" }, 14), d.label),
                Span::styled(value, style),
            ]));
        }
    }
    if item.overrides.values().any(|value| value.stale) {
        let text = "The LaTeX override is outdated and pauses exports. Edit to update it.";
        lines.push(styled(fit(text, width), p.warning));
    }
    if let Some(text) = item.text(TextField::Abstract) {
        lines.extend(wrap(text, width).into_iter().map(|text| styled(text, d.summary)));
    }
    frame.render_widget(Paragraph::new(lines), inner);
}

/// Break text at spaces where possible, and inside words that need more than a line.
fn wrap(text: &str, width: usize) -> Vec<String> {
    let width = width.max(2);
    let mut lines = Vec::new();
    let mut current = String::new();
    for word in text.split_whitespace() {
        let joined = if current.is_empty() {
            word.to_string()
        } else {
            format!("{current} {word}")
        };
        if columns(&joined) <= width {
            current = joined;
            continue;
        }
        if !current.is_empty() {
            lines.push(fit(&current, width));
        }
        let mut rest = word;
        while columns(rest) > width {
            let (line, more) = split_columns(rest, width);
            lines.push(fit(line, width));
            rest = more;
        }
        current = rest.to_string();
    }
    if !current.is_empty() {
        lines.push(fit(&current, width));
    }
    lines
}

/// [`wrap`], shortening whatever does not fit in `rows` lines.
fn wrap_rows(text: &str, width: usize, rows: usize) -> Vec<String> {
    if rows <= 1 {
        return vec![fit(text, width)];
    }
    let mut lines = wrap(text, width);
    if lines.len() > rows {
        let rest = lines.split_off(rows - 1).join(" ");
        lines.push(fit(&rest, width));
    }
    lines
}

// ---- Status lines ----

fn message_line(p: &Palette, frame: &mut Frame, area: Rect, app: &App) {
    let width = usize::from(area.width);
    if let Mode::Search { .. } | Mode::Command { .. } = &app.mode {
        let hint = match (&app.mode, &app.query_error) {
            (Mode::Command { input }, _) => command_hint(input.text(), width),
            (_, Some(error)) => error.clone(),
            _ => "Filters: author: title: year: key: tag: collection: note: pdf: has:pdf".into(),
        };
        return line(frame, area, 0, styled(fit(&hint, width), p.dim));
    }
    if let Some(status) = &app.status {
        let style = if status.error { p.error } else { p.accent };
        return line(frame, area, 0, styled(fit(&status.text, width), style));
    }
    if let Mode::Help(help) = &app.mode {
        let hint = if help.typing {
            "Searches all pages. One letter shows what that key does. Enter Keep · Esc Clear"
        } else {
            "Change keys in ~/.config/foli/keybindings.toml"
        };
        line(frame, area, 0, styled(fit(hint, width), p.dim));
    }
}

fn command_hint(text: &str, width: usize) -> String {
    match matching_commands(text).as_slice() {
        [] => "Unknown command".into(),
        [(name, arguments, help)] => format!(":{name} {arguments}  {help}"),
        many => {
            let names: Vec<&str> = many.iter().map(|(name, ..)| *name).collect();
            fit(&names.join("  "), width)
        }
    }
}

/// Render whole shortcuts in priority order. An empty key marks a plain status message.
fn shortcut_line(p: &Palette, 
    name: &str,
    width: usize,
    hints: impl IntoIterator<Item = (impl AsRef<str>, &'static str)>,
) -> Line<'static> {
    let mut result = Line::from(vec![
        Span::styled(format!(" {name} "), p.mode(name)),
        Span::raw(" "),
    ]);
    let mut remaining = width.saturating_sub(result.width());
    let mut hints = hints.into_iter().peekable();
    let mut first = true;
    while let Some((key, action)) = hints.next() {
        let key = Span::styled(crate::text::printable(key.as_ref()), p.key);
        let label = Span::styled(action, p.action);
        let separator = Span::styled(if first { "" } else { " · " }, p.separator);
        let used =
            separator.width() + key.width() + usize::from(!key.content.is_empty()) + label.width();
        // Reserve room for the ellipsis unless this is the last hint.
        let tail = if hints.peek().is_some() { 2 } else { 0 };
        if used + tail > remaining {
            result.push_span(Span::styled(if first { "…" } else { " …" }, p.separator));
            break;
        }
        if !first {
            result.push_span(separator);
        }
        if !key.content.is_empty() {
            result.push_span(key);
            result.push_span(" ");
        }
        result.push_span(label);
        remaining -= used;
        first = false;
    }
    result
}

fn hint_line(p: &Palette, frame: &mut Frame, area: Rect, app: &App) {
    let width = usize::from(area.width);
    const CONFIRM: &[(&str, &str)] =
        &[("y/Enter", "Confirm"), ("j/k", "Scroll"), ("Esc", "Cancel")];
    let (name, hints): (&str, &[(&str, &str)]) = match &app.mode {
        Mode::Search { input: field, .. } => return prompt(p, frame, area, "/", field),
        Mode::Command { input: field } => return prompt(p, frame, area, ":", field),
        Mode::Browse(_) => (
            "BROWSE",
            &[("j/k", "Move"), ("Enter", "Filter"), ("Esc", "Close")],
        ),
        Mode::Normal => {
            let (name, actions): (&str, &[(Action, &str)]) = if app.trash {
                (
                    "TRASH",
                    &[
                        (Action::Trash, "Restore"),
                        (Action::Purge, "Purge"),
                        (Action::ToggleTrash, "Library"),
                        (Action::Undo, "Undo"),
                        (Action::Help, "Help"),
                    ],
                )
            } else {
                (
                    if app.visual() { "VISUAL" } else { "NORMAL" },
                    &[
                        (Action::Help, "Help"),
                        (Action::Quit, "Quit"),
                        (Action::Add, "Add"),
                        (Action::Import, "Import"),
                        (Action::Edit, "Edit"),
                        (Action::Files, "Files"),
                        (Action::Open, "Open"),
                        (Action::CopyKey, "Copy"),
                        (Action::CopyMenu, "Copy as"),
                        (Action::Search, "Search"),
                    ],
                )
            };
            if !app.pending_keys() {
                let bindings = actions.iter().filter_map(|&(action, label)| {
                    let key = app.keys.key(action);
                    (!key.is_empty()).then_some((key, label))
                });
                return line(frame, area, 0, shortcut_line(p, name, width, bindings));
            }
            (name, &[("", "Waiting for the next key")])
        }
        Mode::Review(screen) => match screen.as_ref() {
            Review::Purge { records, .. } if records.iter().any(|r| !r.removed.is_empty()) => (
                "PURGE",
                &[
                    ("y/Enter", "Confirm"),
                    ("f", "Toggle copies"),
                    ("Esc", "Cancel"),
                    ("j/k", "Scroll"),
                ],
            ),
            Review::Purge { .. } => ("PURGE", CONFIRM),
            Review::Report { confirm: None, .. } => {
                ("REPORT", &[("j/k", "Scroll"), ("Esc", "Close")])
            }
            Review::Report { .. } => ("REVIEW", CONFIRM),
            Review::Regenerate { .. } => ("RENAME", CONFIRM),
            Review::Waiting { writing: true, .. } => ("BUSY", &[("", "Saving…")]),
            Review::Waiting { .. } => ("BUSY", &[("", "Working…"), ("Esc", "Back")]),
            Review::Note { .. } => ("NOTES", &[("Ctrl-S", "Save"), ("Esc", "Cancel")]),
            Review::Input(_) => (
                "IMPORT",
                &[
                    ("Enter", "Review"),
                    ("Alt-Enter", "New line"),
                    ("Esc", "Cancel"),
                ],
            ),
            Review::Batch(_) => (
                "REVIEW",
                &[
                    ("Ctrl-S", "Save"),
                    ("Space", "Select"),
                    ("e", "Edit"),
                    ("r", "Retry"),
                    ("j/k", "Move"),
                    ("Esc", "Cancel"),
                ],
            ),
            Review::Metadata { .. } => (
                "REFRESH",
                &[
                    ("Ctrl-S", "Apply changes"),
                    ("j/k", "Scroll"),
                    ("Esc", "Cancel"),
                ],
            ),
            Review::Formula { .. } => (
                "FORMULA",
                &[
                    ("Ctrl-S", "Save"),
                    ("PgUp/PgDn", "Scroll"),
                    ("Esc", "Cancel"),
                ],
            ),
        },
        Mode::Help(help) if help.typing => return prompt(p, frame, area, "/", &help.search),
        Mode::Help(help) if !help.search.text().is_empty() => (
            "HELP",
            &[
                ("/", "Search"),
                ("j/k", "Scroll"),
                ("Esc", "Show all"),
                ("q", "Close"),
            ],
        ),
        Mode::Help(_) => (
            "HELP",
            &[
                ("Tab", "Next page"),
                ("/", "Search"),
                ("j/k", "Scroll"),
                ("Esc", "Close"),
            ],
        ),
        Mode::Copy => ("COPY", &[("", "Choose what to copy"), ("Esc", "Cancel")]),
        Mode::Editor(editor) => (
            "INSERT",
            match editor.prompt {
                _ if editor.saving => &[("", "Saving…")],
                Some(Prompt::Overrides) => &[
                    ("k", "Keep LaTeX"),
                    ("d", "Discard stale overrides"),
                    ("Esc", "Edit"),
                ],
                Some(Prompt::Discard) => {
                    &[("y", "Discard"), ("s", "Save"), ("Esc", "Keep editing")]
                }
                Some(Prompt::Conflict) => &[
                    ("r", "Combine with my changes"),
                    ("l", "Drop mine"),
                    ("Esc", "Keep editing"),
                ],
                None => &[
                    ("Tab", "Next"),
                    ("Shift-Tab", "Previous"),
                    ("Ctrl-S", "Save"),
                    ("Esc", "Cancel"),
                ],
            },
        ),
        Mode::Attach(_) => (
            "INSERT",
            &[
                ("Tab", "Complete/next"),
                ("Enter", "Confirm"),
                ("Esc", "Cancel"),
            ],
        ),
        Mode::Files(files) if files.confirm.is_some() => {
            ("FILES", &[("y/Enter", "Yes"), ("Any other key", "No")])
        }
        Mode::Files(files) if files.item.attachments.is_empty() => (
            "FILES",
            &[("b", "Download PDF"), ("a", "Add"), ("Esc", "Close")],
        ),
        Mode::Files(_) => (
            "FILES",
            &[
                ("Enter", "Open"),
                ("b", "Download PDF"),
                ("p", "Primary"),
                ("l", "Relink"),
                ("r", "Rename"),
                ("d", "Detach"),
                ("D", "Delete"),
                ("a", "Add"),
                ("Esc", "Close"),
            ],
        ),
        Mode::Export(export) if export.save.is_some() => {
            ("EXPORT", &[("Enter", "Write"), ("Esc", "Back")])
        }
        Mode::Export(_) => (
            "EXPORT",
            &[
                ("b", "Format"),
                ("a", "All/selection"),
                ("y", "Copy"),
                ("w", "Write"),
                ("j/k", "Scroll"),
                ("Esc", "Close"),
            ],
        ),
    };
    line(
        frame,
        area,
        0,
        shortcut_line(p, name, width, hints.iter().copied()),
    );
}

fn prompt(p: &Palette, frame: &mut Frame, area: Rect, sign: &'static str, field: &Input) {
    line(frame, area, 0, styled(sign, p.accent));
    let rest = Rect::new(area.x + 1, area.y, area.width - 1, 1);
    input(frame, rest, field, true, Style::new());
}

// ---- Editor ----

fn editor_header(p: &Palette, frame: &mut Frame, title: Rect, notes: Rect, editor: &mut Editor) {
    // Put confirmations beside their prompt, away from a double-click on Save or Cancel.
    let mut area = if editor.prompt.is_some() {
        Rect::new(notes.x, notes.y + 1, notes.width, 1)
    } else {
        title
    };
    let buttons: &[(&str, KeyCode)] = match editor.prompt {
        _ if editor.saving => &[],
        None => &[("Save", KeyCode::F(2)), ("Cancel", KeyCode::Esc)],
        Some(Prompt::Discard) => &[
            ("Discard", KeyCode::Char('y')),
            ("Save", KeyCode::Char('s')),
            ("Back", KeyCode::Esc),
        ],
        Some(Prompt::Overrides) => &[
            ("Keep", KeyCode::Char('k')),
            ("Discard", KeyCode::Char('d')),
            ("Back", KeyCode::Esc),
        ],
        Some(Prompt::Conflict) => &[
            ("Combine", KeyCode::Char('r')),
            ("Reload", KeyCode::Char('l')),
            ("Back", KeyCode::Esc),
        ],
    };
    for &(label, key) in buttons.iter().rev() {
        let width = label.len() as u16 + 2;
        let button = Rect::new(area.right() - width - 1, area.y, width, 1);
        area.width -= width + 1;
        let style = if matches!(label, "Discard" | "Reload") {
            p.warning
        } else {
            p.accent
        };
        let style = style.add_modifier(Modifier::REVERSED);
        frame.render_widget(styled(format!(" {label} "), style), button);
        editor.layout.buttons.push((button, key));
    }
    let title = if editor.prompt.is_some() { title } else { area };
    let name = match &editor.base {
        None => "New reference".to_string(),
        Some(item) => format!("Edit {}", item.key),
    };
    let mark = if editor.dirty() { " [unsaved]" } else { "" };
    let name = fit(&format!(" {name}{mark}"), title.width.into());
    line(
        frame,
        title,
        0,
        styled(name, p.brand),
    );
}

fn editor(p: &Palette, frame: &mut Frame, area: Rect, editor: &mut Editor) {
    let [title, form, notes] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Min(1),
        Constraint::Length(3),
    ])
    .areas(area);
    let width = usize::from(area.width);
    // The abstract is the last field and the only one taking several rows.
    let height = usize::from(form.height);
    editor.layout = EditorLayout {
        prompt: editor.prompt,
        max_scroll: (editor.fields.len() - 1).saturating_sub(height.saturating_sub(ABSTRACT_ROWS)),
        ..EditorLayout::default()
    };
    editor_header(p, frame, title, notes, editor);
    let rows = |index: usize| {
        if editor.fields[index].input.is_multiline() {
            ABSTRACT_ROWS
        } else {
            1
        }
    };
    let mut scroll = editor
        .scroll
        .min(editor.active)
        .min(editor.layout.max_scroll);
    while (scroll..=editor.active).map(rows).sum::<usize>() > height && scroll < editor.active {
        scroll += 1;
    }
    let mut row = 0;
    for (index, field) in editor.fields.iter().enumerate().skip(scroll) {
        if row >= height {
            break;
        }
        let active = index == editor.active;
        let count = rows(index).min(height - row);
        let marker = if field.theirs.is_some() {
            "!"
        } else if field.changed() {
            "*"
        } else {
            " "
        };
        let label = format!("{marker}{}", pad(field.label, usize::from(LABELS) - 2));
        let style = if active {
            p.accent.add_modifier(Modifier::REVERSED)
        } else if field.theirs.is_some() {
            p.warning
        } else {
            p.dim
        };
        let y = form.y + row as u16;
        frame.render_widget(styled(label, style), Rect::new(form.x, y, LABELS - 1, 1));
        let value = Rect::new(form.x + LABELS, y, form.width - LABELS, count as u16);
        let editing = active && editor.prompt.is_none() && !editor.saving;
        if field.input.is_multiline() {
            let (lines, cursor) = field.input.wrapped(value.width.into());
            let first = if active {
                field.input.first_row(cursor.0, count)
            } else {
                0
            };
            editor.layout.fields.push((value, first));
            for (offset, text) in lines.into_iter().skip(first).take(count).enumerate() {
                line(frame, value, offset as u16, text);
            }
            if editing {
                let position = (
                    value.x + cursor.1 as u16,
                    value.y + (cursor.0 - first) as u16,
                );
                frame.set_cursor_position(position);
            }
        } else {
            editor.layout.fields.push((value, 0));
            let style = if field.locked { p.dim } else { Style::new() };
            let editing = editing && !field.locked && field.id != FieldId::Type;
            input(frame, value, &field.input, editing, style);
        }
        row += count;
    }
    editor.scroll = scroll;

    let key = format!(" Citation key: {}", editor.key_preview);
    line(frame, notes, 0, styled(fit(&key, width), p.accent));
    if editor.prompt.is_none() {
        let field = editor.field();
        let hint = match (&field.theirs, editor.names_preview()) {
            (Some(theirs), _) => styled(
                fit(&format!(" Changed elsewhere to: {theirs}"), width),
                p.warning,
            ),
            (None, Some(names)) => styled(fit(&format!(" {names}"), width), p.dim),
            (None, None) => styled(fit(&format!(" {}", field.hint), width), p.dim),
        };
        line(frame, notes, 1, hint);
    }
    let (text, style) = match (editor.prompt, &editor.error) {
        (Some(Prompt::Overrides), message) => (message.clone().unwrap_or_default(), p.warning),
        (Some(Prompt::Discard), _) => ("Discard your changes?".to_string(), p.warning),
        (Some(Prompt::Conflict), _) => (
            "Not saved: this reference was changed elsewhere.".to_string(),
            p.error,
        ),
        (None, Some(error)) => (error.clone(), p.error),
        (None, None) if editor.outdated => (
            "Changed elsewhere. Saving will ask how to combine the changes.".to_string(),
            p.warning,
        ),
        (None, None) => return,
    };
    line(
        frame,
        notes,
        2,
        styled(fit(&format!(" {text}"), width), style),
    );
}

// ---- Popups ----

fn copy_menu(p: &Palette, frame: &mut Frame, area: Rect, citation: &str) {
    let inner = popup(p, frame, area, 52, COPY_CHOICES.len() as u16 + 2, "Copy");
    let width = usize::from(inner.width);
    for (row, (letter, name, help)) in COPY_CHOICES.iter().enumerate() {
        let help = if *name == "cite" {
            format!("{help}, {}", citation.replace("{keys}", "key"))
        } else {
            help.to_string()
        };
        let text = Line::from(vec![
            Span::styled(format!(" {letter} "), p.key),
            Span::styled(fit(&help, width.saturating_sub(3)), p.action),
        ]);
        line(frame, inner, row as u16, text);
    }
}

fn attach(p: &Palette, frame: &mut Frame, area: Rect, form: &AttachForm) {
    let verb = if form.relink.is_some() {
        "Relink a file of"
    } else {
        "Attach a file to"
    };
    let inner = popup(p, frame, area, 76, 11, &format!("{verb} {}", form.key));
    let width = usize::from(inner.width);
    let mut field = |row: u16, label: &str, value: &Input, active: bool| {
        let style = if active { p.accent.add_modifier(Modifier::REVERSED) } else { p.dim };
        line(frame, inner, row, styled(pad(label, 8), style));
        let area = Rect::new(inner.x + 9, inner.y + row, inner.width - 9, 1);
        input(frame, area, value, active, Style::new());
    };
    field(0, "File", &form.path, form.active == 0);
    if form.relink.is_none() {
        field(1, "Label", &form.label, form.active == 1);
        let style = if form.active == 2 {
            p.accent.add_modifier(Modifier::REVERSED)
        } else {
            p.dim
        };
        line(frame, inner, 2, styled(pad("Primary", 8), style));
        let value = if form.primary { "[x]" } else { "[ ]" };
        let area = Rect::new(inner.x + 9, inner.y + 2, inner.width - 9, 1);
        line(frame, area, 0, format!("{value} opened by default (Space)"));
    }
    match &form.preview {
        None => {
            let hint = "Tab completes paths. ~/ is your home directory.";
            line(frame, inner, 4, styled(fit(hint, width), p.dim));
        }
        Some(Ok(proposal)) => {
            let action = if proposal.copy {
                "Copies the file to:"
            } else {
                "Already in the attachment folder; links it in place:"
            };
            line(frame, inner, 4, styled(fit(action, width), p.accent));
            let path = Input::new(&proposal.path.to_string_lossy());
            let (lines, _) = path.wrapped(width);
            for (row, text) in lines.into_iter().take(3).enumerate() {
                line(frame, inner, row as u16 + 5, text);
            }
        }
        Some(Err(error)) => line(frame, inner, 4, styled(fit(error, width), p.warning)),
    }
    if let Some(note) = &form.note {
        line(frame, inner, 8, styled(fit(note, width), p.warning));
    }
}

fn files(p: &Palette, frame: &mut Frame, area: Rect, files: &Files) {
    let attachments = &files.item.attachments;
    let number = attachments.len().to_string().len() + 1;
    // Names tell the files apart. Widen the window for them and wrap what is still too long.
    let longest = attachments.iter().map(|file| columns(&file.path)).max();
    let most = area.width.saturating_sub(4).max(76);
    let outer =
        u16::try_from(longest.unwrap_or(0) + number + 2).map_or(most, |w| w.clamp(76, most));
    let width = usize::from(outer.min(area.width)).saturating_sub(2);

    let mut entries: Vec<Vec<Line>> = Vec::new();
    if attachments.is_empty() {
        entries.push(vec![
            styled("No files yet. Press F to attach one.", p.dim),
            styled("Press b for the browser extension.", p.dim),
        ]);
    }
    for (index, (file, status)) in attachments.iter().zip(&files.status).enumerate() {
        let style = if index == files.cursor {
            p.cursor
        } else {
            Style::new()
        };
        let mut facts = vec![file.origin.as_str().to_string()];
        if file.primary {
            facts.insert(0, "primary".into());
        }
        if let Some(provider) = &file.provider {
            let date = file
                .retrieved_at
                .as_deref()
                .and_then(|s| s.get(..10))
                .unwrap_or_default();
            facts.push(format!("{provider} {date}"));
        }
        if let Some(label) = &file.label {
            facts.push(format!("label {label}"));
        }
        let facts_style = match status {
            FileStatus::Ok => p.dim,
            FileStatus::Modified => {
                facts.push("modified since it was attached".into());
                p.dim
            }
            FileStatus::Missing => {
                facts.push("missing: press l to relink".into());
                p.error
            }
        };
        let mut entry = Vec::new();
        for (row, name) in wrap(&file.path, width - number).iter().enumerate() {
            let start = if row == 0 {
                (index + 1).to_string()
            } else {
                String::new()
            };
            let text = format!("{}{name}", pad(&start, number));
            entry.push(styled(pad(&text, width), style));
        }
        for text in wrap(&facts.join(", "), width - number) {
            let indent = " ".repeat(number);
            entry.push(styled(format!("{indent}{text}"), facts_style));
        }
        entries.push(entry);
    }

    let question = match &files.confirm {
        Some((_, question)) => wrap(question, width),
        None => Vec::new(),
    };
    // A blank row and the question, whose place is kept free until there is one.
    let footer = 1 + question.len().max(1);
    let height = entries.iter().map(Vec::len).sum::<usize>() + footer + 2;
    let title = format!("Files of {}", files.item.key);
    let height = u16::try_from(height).unwrap_or(u16::MAX);
    let inner = popup(p, frame, area, outer, height, &title);

    // Start at the earliest file that still leaves room for the current one.
    let room = usize::from(inner.height).saturating_sub(footer).max(1);
    let mut first = files.cursor.min(entries.len());
    let mut used = entries.get(first).map_or(0, Vec::len);
    while first > 0 && used + entries[first - 1].len() <= room {
        first -= 1;
        used += entries[first].len();
    }
    let rows = entries.into_iter().skip(first).flatten().take(room);
    for (row, text) in rows.enumerate() {
        line(frame, inner, row as u16, text);
    }
    let start = usize::from(inner.height).saturating_sub(question.len());
    for (row, text) in question.iter().enumerate() {
        let text = styled(pad(text, width), p.warning);
        line(frame, inner, (start + row) as u16, text);
    }
}

// ---- Export ----

fn preview(p: &Palette, frame: &mut Frame, area: Rect, export: &mut Export) {
    let width = usize::from(area.width);
    let scope = match export.count {
        _ if export.all => "the whole library".to_string(),
        1 => "1 reference".to_string(),
        count => format!("{count} references"),
    };
    let format = match export.format {
        Format::Biblatex => "BibLaTeX",
        Format::Bibtex => "BibTeX",
        Format::CslJson => "CSL-JSON",
        Format::Ris => "RIS",
        Format::Text => "Text",
    };
    let title = fit(&format!(" Export {scope} as {format}"), width);
    line(
        frame,
        area,
        0,
        styled(title, p.brand),
    );
    let notes = u16::from(!export.warnings.is_empty());
    let body = Rect::new(area.x, area.y + 2, area.width, area.height - 2 - notes);
    match &export.lines {
        None => line(frame, body, 0, styled(" Rendering...", p.dim)),
        Some(Err(error)) => {
            for (row, text) in wrap(error, width.saturating_sub(2)).into_iter().enumerate() {
                line(frame, body, row as u16, styled(format!(" {text}"), p.error));
            }
        }
        Some(Ok(lines)) => {
            let height = usize::from(body.height);
            export.scroll = export.scroll.min(lines.len().saturating_sub(height));
            for (row, text) in lines.iter().skip(export.scroll).take(height).enumerate() {
                line(frame, body, row as u16, fit(text, width));
            }
        }
    }
    if let Some(first) = export.warnings.first() {
        let more = match export.warnings.len() {
            1 => String::new(),
            count => format!(" (and {} more)", count - 1),
        };
        let text = fit(&format!(" Note: {first}{more}"), width);
        line(frame, area, area.height - 1, styled(text, p.warning));
    }
    if let Some(form) = &export.save {
        save(p, frame, area, form);
    }
}

fn save(p: &Palette, frame: &mut Frame, area: Rect, form: &SaveForm) {
    let inner = popup(p, frame, area, 72, 5, "Write to file");
    let first = Rect::new(inner.x, inner.y, inner.width, 1);
    input(frame, first, &form.path, !form.busy, Style::new());
    let width = usize::from(inner.width);
    if form.busy {
        line(frame, inner, 2, styled("Writing...", p.dim));
    } else if let Some(error) = &form.error {
        line(frame, inner, 2, styled(fit(error, width), p.warning));
    }
}

// ---- Help ----

/// The narrowest and widest column for keys. Longer keys and commands get their own lines.
const HELP_KEYS: (usize, usize) = (12, 19);
/// The least width of a help column. Wide terminals fit several.
const HELP_COLUMN: usize = 66;

fn help(p: &Palette, frame: &mut Frame, area: Rect, app: &App, help: &mut Help) {
    let [header, body] = Layout::vertical([Constraint::Length(1), Constraint::Min(1)]).areas(area);
    let query = help.search.text().trim();
    let current = match () {
        _ if app.trash => "TRASH",
        _ if app.visual() => "VISUAL",
        _ => "NORMAL",
    };
    let sections = sections(&app.keys, help.page, query, current);
    line(frame, header, 0, help_header(p, help.page, query, &sections));

    let rows = || {
        let parts = sections.iter().flat_map(|section| &section.parts);
        parts.flat_map(|part| &part.rows)
    };
    let keys = rows().map(|row| columns(&row.keys));
    let keys = keys.filter(|&keys| keys <= HELP_KEYS.1).max();
    let keys = keys.unwrap_or(0).max(HELP_KEYS.0);

    let (width, height) = (usize::from(body.width), usize::from(body.height));
    // As few columns as fit the page, or else as many as fit the terminal.
    let most = (width / HELP_COLUMN).max(1);
    let layout = |count: usize| {
        let width = (width + 1) / count - 1; // with a blank column in between
        let boxes: Vec<_> = sections
            .iter()
            .map(|section| help_box(p, section, width, keys))
            .collect();
        flow(boxes, count)
    };
    let tallest = |columns: &[Vec<Line>]| columns.iter().map(Vec::len).max().unwrap_or(0);
    let shown = (1..most)
        .map(layout)
        .find(|columns| tallest(columns) <= height)
        .unwrap_or_else(|| layout(most));

    help.scroll = help.scroll.min(tallest(&shown).saturating_sub(height));
    let count = shown.len().max(1) as u16;
    let width = (body.width + 1) / count;
    for (index, lines) in shown.into_iter().enumerate() {
        let x = body.x + index as u16 * width;
        let column = Rect::new(x, body.y, width.min(body.right() - x), body.height);
        let visible: Vec<Line> = lines.into_iter().skip(help.scroll).take(height).collect();
        frame.render_widget(Paragraph::new(visible), column);
    }
}

/// The pages, or the result of a search in all of them.
fn help_header(p: &Palette, page: Page, query: &str, sections: &[Section]) -> Line<'static> {
    let mut spans = vec![Span::styled(" Help ", p.brand)];
    if query.is_empty() {
        for known in Page::ALL {
            let style = if known == page { p.tab } else { p.action };
            spans.push(Span::raw(" "));
            spans.push(Span::styled(format!(" {} ", known.title()), style));
        }
    } else {
        let parts = sections.iter().flat_map(|section| &section.parts);
        let summary = match parts.map(|part| part.rows.len()).sum() {
            0 => "No matches".to_string(),
            1 => "1 match".to_string(),
            count => format!("{count} matches"),
        };
        spans.push(Span::raw(format!("{summary} | search: {query}")));
    }
    Line::from(spans)
}

/// A bordered box. Its title looks like the mode in the bottom line. Subtitles must not look like
/// keys, so they have another color and stand to the left of them.
fn help_box(p: &Palette, section: &Section, width: usize, keys: usize) -> Vec<Line<'static>> {
    let inner = width.saturating_sub(2);
    let rule = |ends: [&'static str; 2], title: &str, style: Style, hint: &Option<Hint>| {
        let [left, right] = ends;
        let length = |spans: &[Span]| spans.iter().map(Span::width).sum::<usize>();
        let mut spans = vec![Span::styled(left, p.separator)];
        if !title.is_empty() {
            let room = inner.saturating_sub(4);
            spans.push(Span::styled(format!(" {} ", fit(title, room)), style));
        }
        if let Some(hint) = hint {
            let hint = help_hint(p, hint);
            // Leave it out of narrow boxes instead of cutting it.
            if length(&spans) + length(&hint) < width {
                spans.extend(hint);
            }
        }
        let used = length(&spans);
        let line = "─".repeat(width.saturating_sub(used + 1));
        spans.push(Span::styled(format!("{line}{right}"), p.separator));
        Line::from(spans)
    };
    const INDENT: &str = "│   ";
    let room = width.saturating_sub(columns(INDENT) + 1);
    let row = |content: Vec<Span<'static>>| {
        let mut spans = vec![Span::styled(INDENT, p.separator)];
        spans.extend(content);
        spans.push(Span::styled("│", p.separator));
        Line::from(spans)
    };
    // Without a mode, the only part gives the box its title.
    let titled = !section.label.is_empty();
    let first = section.parts.first().map_or("", |part| part.title);
    let title = if titled { section.label } else { first };
    let mut lines = vec![rule(["┌", "┐"], title, p.mode(title), &section.hint)];
    for part in &section.parts {
        if titled && !part.title.is_empty() {
            lines.push(rule(["├─", "┤"], part.title, p.bold, &part.hint));
        }
        for Row { keys: label, text } in &part.rows {
            let mut label = label.as_str();
            if columns(label) > keys {
                for part in wrap(label, room) {
                    lines.push(row(vec![Span::styled(pad(&part, room), p.key)]));
                }
                label = "";
            }
            lines.push(row(vec![
                Span::styled(pad(label, keys), p.key),
                Span::raw("  "),
                Span::styled(pad(text, room.saturating_sub(keys + 2)), p.action),
            ]));
        }
    }
    lines.push(rule(["└", "┘"], "", p.separator, &None));
    lines
}

/// How to get to a mode, such as `press c, :tags or :saved`, to follow its title.
fn help_hint(p: &Palette, hint: &Hint) -> Vec<Span<'static>> {
    let mut spans = vec![
        Span::styled("─ ", p.separator),
        Span::styled(format!("{} ", hint.words), p.action),
    ];
    for (index, key) in hint.keys.iter().enumerate() {
        if index > 0 {
            let last = index + 1 == hint.keys.len();
            spans.push(Span::styled(if last { " or " } else { ", " }, p.action));
        }
        spans.push(Span::styled(crate::text::printable(key), p.key));
    }
    if !hint.keys.is_empty() {
        spans.push(Span::raw(" "));
    }
    spans
}

/// Put boxes into columns in reading order, keeping the tallest column as short as possible.
fn flow(boxes: Vec<Vec<Line<'static>>>, count: usize) -> Vec<Vec<Line<'static>>> {
    let fill = |height: usize| {
        let mut ends = Vec::new();
        let mut used = 0;
        for (index, lines) in boxes.iter().enumerate() {
            if used > 0 && used + lines.len() > height {
                ends.push(index);
                used = 0;
            }
            used += lines.len();
        }
        ends
    };
    let total: usize = boxes.iter().map(Vec::len).sum();
    let least = boxes.iter().map(Vec::len).max().unwrap_or(0);
    let ends = (least..=total)
        .map(fill)
        .find(|ends| ends.len() < count)
        .unwrap_or_default();
    let mut columns = vec![Vec::new()];
    for (index, lines) in boxes.into_iter().enumerate() {
        if ends.contains(&index) {
            columns.push(Vec::new());
        }
        if let Some(column) = columns.last_mut() {
            column.extend(lines);
        }
    }
    columns.resize(count, Vec::new());
    columns
}

fn review(p: &Palette, frame: &mut Frame, area: Rect, screen: &mut Review) {
    let width = usize::from(area.width);
    let height = usize::from(area.height);
    let mut show = |row: usize, text: &str, style: Style| {
        line(frame, area, row as u16, styled(fit(text, width), style))
    };
    match screen {
        Review::Purge {
            records,
            delete_files,
            scroll,
            ..
        } => {
            let count = records.len();
            let noun = if count == 1 {
                "reference"
            } else {
                "references"
            };
            show(0, &format!("Permanently delete {count} {noun}?"), p.error);
            show(1, "This cannot be undone.", p.warning);
            let copies: usize = records.iter().map(|r| r.removed.len()).sum();
            if *delete_files {
                let noun = if copies == 1 { "copy" } else { "copies" };
                show(2, &format!("Delete {copies} {noun} from disk"), p.error);
            } else if copies > 0 {
                show(2, "Keep files on disk. Press f to toggle.", p.dim);
            } else if records.iter().any(|r| !r.kept.is_empty()) {
                show(2, "All files will stay on disk.", p.dim);
            }
            let mut rows = Vec::new();
            let mut add = |text: String, style| {
                let (lines, _) = Input::multiline(&crate::text::printable(&text)).wrapped(width);
                rows.extend(lines.into_iter().map(|line| (line, style)));
            };
            for record in records {
                add(format!("{} {}", record.key, record.title), p.bold);
                for path in &record.removed {
                    if *delete_files {
                        add(format!("  Delete copy  {path}"), p.warning);
                    } else {
                        add(format!("  Keep file  {path}"), p.dim);
                    }
                }
                for path in &record.kept {
                    add(format!("  Keep file  {path}"), p.dim);
                }
            }
            let room = height.saturating_sub(4);
            *scroll = (*scroll).min(rows.len().saturating_sub(room));
            for (i, (line, style)) in rows.iter().skip(*scroll).take(room).enumerate() {
                show(i + 4, line, *style);
            }
        }
        Review::Input(_) | Review::Note { .. } => {
            let field = match screen {
                Review::Note { input, key, .. } => {
                    show(0, &format!("Markdown notes for {key}"), p.accent);
                    show(
                        1,
                        "Private to your library. Ctrl-S saves. Esc discards edits.",
                        p.dim,
                    );
                    input
                }
                Review::Input(field) => {
                    show(0, "Import references", p.accent);
                    show(
                        1,
                        "Review DOI, arXiv, ISBN or PMID per line, a PDF path or a bibliography.",
                        p.dim,
                    );
                    field
                }
                _ => unreachable!(),
            };
            let (lines, (row, col)) = field.wrapped(width);
            let first = (row + 1).saturating_sub(height - 3);
            for (i, text) in lines.iter().skip(first).take(height - 3).enumerate() {
                show(3 + i, text, Style::new());
            }
            frame.set_cursor_position((area.x + col as u16, area.y + 3 + (row - first) as u16));
        }
        Review::Report {
            title,
            lines,
            scroll,
            ..
        } => {
            show(0, title, p.accent);
            for (i, text) in lines
                .iter()
                .skip(*scroll)
                .flat_map(|text| Input::multiline(text).wrapped(width).0)
                .take(height - 2)
                .enumerate()
            {
                show(i + 2, &text, Style::new());
            }
        }
        Review::Waiting { writing, .. } => show(
            0,
            if *writing {
                "Saving changes…"
            } else {
                "Preparing review…"
            },
            p.accent,
        ),
        Review::Batch(list) => {
            let selected = list.rows.iter().filter(|r| r.selected).count();
            show(
                0,
                &format!(
                    "Import review   {} of {}   {selected} selected",
                    list.cursor + 1,
                    list.rows.len()
                ),
                p.accent,
            );
            let visible = height - 5;
            let first = (list.cursor + 1).saturating_sub(visible);
            for (i, row) in list.rows.iter().enumerate().skip(first).take(visible) {
                let text = match &row.result {
                    Ok(added) => {
                        let mark = if !added.created {
                            "existing"
                        } else if row.selected {
                            "[x]"
                        } else {
                            "[ ]"
                        };
                        format!("{mark} {}  {}", added.item.key, added.item.title())
                    }
                    Err(error) => format!(
                        "! {} {}",
                        row.draft.input.as_deref().unwrap_or(""),
                        error.message
                    ),
                };
                let style = if i == list.cursor {
                    p.cursor
                } else if row.result.is_err() {
                    p.error
                } else {
                    Style::new()
                };
                show(i - first + 1, &text, style)
            }
            let row = &list.rows[list.cursor];
            match &row.result {
                Ok(a) => {
                    let item = &a.item;
                    show(
                        height - 4,
                        &format!(
                            "{}   {}   {}",
                            authors(item),
                            year(item),
                            item.item_type.as_str()
                        ),
                        p.bold,
                    );
                    show(height - 3, item.title(), Style::new());
                    if let Some(id) = item.identifiers.first() {
                        show(height - 2, &id.value, p.dim)
                    }
                    let note = if row.note.is_empty() && !a.created {
                        "Already in the library. No changes."
                    } else {
                        &row.note
                    };
                    show(height - 1, note, p.warning);
                }
                Err(e) => {
                    for (i, text) in wrap(&e.message, width).iter().take(3).enumerate() {
                        show(height - 4 + i, text, p.error)
                    }
                    show(height - 1, "Press e for manual entry or correction.", p.dim);
                }
            }
        }
        Review::Metadata { preview, scroll } => {
            show(
                0,
                &format!(
                    "Refresh {}   {} changes, {} protected",
                    preview.item.key,
                    preview.changes.len(),
                    preview.protected.len()
                ),
                p.accent,
            );
            show(
                1,
                "Protected values keep your edits. Only changes will be applied.",
                p.dim,
            );
            for (i, (label, diff)) in preview
                .changes
                .iter()
                .map(|d| ("Change", d))
                .chain(preview.protected.iter().map(|d| ("Protected", d)))
                .skip(*scroll)
                .take((height - 2) / 3)
                .enumerate()
            {
                show(2 + 3 * i, &format!("{label}  {}", diff.field), p.bold);
                show(3 + 3 * i, &format!("  Saved     {}", diff.target), p.dim);
                show(
                    4 + 3 * i,
                    &format!("  Provider  {}", diff.source),
                    Style::new(),
                );
            }
        }
        Review::Formula {
            input,
            proposals,
            scroll,
        } => {
            show(
                0,
                "Citation key formula   Existing keys stay unchanged.",
                p.accent,
            );
            let (text, col) = input.window(width);
            show(2, &text, p.bold);
            match proposals {
                Err(e) => show(3, &e.message, p.error),
                Ok(changes) => {
                    show(3, "Preview for the selection or current reference", p.dim);
                    key_changes(p, frame, area, changes, *scroll);
                }
            }
            frame.set_cursor_position((area.x + col, area.y + 2));
        }
        Review::Regenerate { changes, scroll } => {
            show(0, "Regenerate citation keys?", p.accent);
            show(
                1,
                "Check existing citations before renaming. Old keys stay as aliases.",
                p.warning,
            );
            key_changes(p, frame, area, changes, *scroll)
        }
    }
}

fn key_changes(p: &Palette, 
    frame: &mut Frame,
    area: Rect,
    changes: &[crate::library::keys::KeyChange],
    scroll: usize,
) {
    for (i, c) in changes
        .iter()
        .skip(scroll)
        .take(area.height as usize - 4)
        .enumerate()
    {
        let label = if c.collision { "collision  " } else { "" };
        let text = format!("{label}{} -> {}", c.old, c.new);
        line(
            frame,
            area,
            4 + i as u16,
            styled(
                fit(&text, area.width.into()),
                if c.collision { p.warning } else { Style::new() },
            ),
        );
    }
}
