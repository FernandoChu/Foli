//! The form for adding and editing a reference. It turns changed fields into a `Patch`, so
//! values it does not show and changes made elsewhere are never overwritten.

use crossterm::event::{KeyCode, MouseButton, MouseEvent, MouseEventKind};
use ratatui::layout::{Position, Rect};
use serde_json::Value;

use super::input::Input;
use crate::error::{Error, Result};
use crate::model::{Contributor, Identifier, Item, ItemType, Patch, Role, Scheme, TextField};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FieldId {
    Type,
    Text(TextField),
    /// LaTeX override of the title.
    LatexTitle,
    People(Role),
    Issued,
    Identifier(Scheme),
    Extra(&'static str),
    Key,
}

#[derive(Debug, Clone)]
pub struct Field {
    pub id: FieldId,
    pub label: &'static str,
    pub hint: &'static str,
    pub input: Input,
    /// The value in the record the form was opened with.
    pub original: String,
    /// The text form cannot represent this value, so it is shown but not editable.
    pub locked: bool,
    /// Another process changed this field to something else.
    pub theirs: Option<String>,
}

impl Field {
    pub fn changed(&self) -> bool {
        self.input.text() != self.original
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Prompt {
    /// Leave without saving?
    Discard,
    Overrides,
    /// The record changed since it was opened.
    Conflict,
}

/// Hit targets from the last frame. Each visible field has a value rectangle and
/// the first displayed line of its text. Labels occupy the space to its left.
#[derive(Debug, Clone, Default)]
pub struct EditorLayout {
    pub fields: Vec<(Rect, usize)>,
    pub buttons: Vec<(Rect, KeyCode)>,
    pub prompt: Option<Prompt>,
    pub max_scroll: usize,
}

#[derive(Debug, Clone)]
pub struct Editor {
    pub base: Option<Item>,
    pub fields: Vec<Field>,
    pub active: usize,
    /// First visible field, maintained while drawing.
    pub scroll: usize,
    pub layout: EditorLayout,
    pub key_preview: String,
    pub error: Option<String>,
    pub prompt: Option<Prompt>,
    pub saving: bool,
    /// A newer revision exists in the library.
    pub outdated: bool,
}

const NAMES_HINT: &str = "Family, Given; Family, Given, Jr.; {Organization}";
const LAYOUT: &[(FieldId, &str, &str)] = &[
    (
        FieldId::Type,
        "Type",
        "Click value, Left/Right or Space to change",
    ),
    (
        FieldId::Text(TextField::Title),
        "Title",
        "Required. Plain text",
    ),
    (
        FieldId::LatexTitle,
        "LaTeX title",
        "Optional, used as is on export: On {HoTT}. Update it when the title changes",
    ),
    (FieldId::People(Role::Author), "Authors", NAMES_HINT),
    (FieldId::Issued, "Date", "YYYY, YYYY-MM or YYYY-MM-DD"),
    (
        FieldId::Text(TextField::ContainerTitle),
        "Published in",
        "Journal, proceedings or book title",
    ),
    (
        FieldId::Text(TextField::Publisher),
        "Publisher",
        "Publisher, or institution of a thesis",
    ),
    (FieldId::Text(TextField::Volume), "Volume", ""),
    (FieldId::Text(TextField::Issue), "Issue", ""),
    (FieldId::Text(TextField::Pages), "Pages", "Such as 173-198"),
    (FieldId::Text(TextField::Edition), "Edition", ""),
    (
        FieldId::Identifier(Scheme::Doi),
        "DOI",
        "10.1000/example or its URL",
    ),
    (FieldId::Identifier(Scheme::Arxiv), "arXiv", "1705.04296"),
    (
        FieldId::Identifier(Scheme::Isbn),
        "ISBN",
        "Separate several with ;",
    ),
    (FieldId::Identifier(Scheme::Pmid), "PMID", ""),
    (FieldId::Text(TextField::Url), "URL", ""),
    (
        FieldId::Text(TextField::Language),
        "Language",
        "Such as en or german",
    ),
    (FieldId::People(Role::Editor), "Editors", NAMES_HINT),
    (FieldId::People(Role::Translator), "Translators", NAMES_HINT),
    (FieldId::Extra("series"), "Series", ""),
    (
        FieldId::Extra("location"),
        "Location",
        "Place of publication",
    ),
    (
        FieldId::Extra("thesis_type"),
        "Thesis type",
        "phd, masters or free text",
    ),
    (FieldId::Extra("note"), "Note", "Exported with the entry"),
    (
        FieldId::Key,
        "Citation key",
        "Empty for a new reference: generated. Former keys stay as aliases",
    ),
    (
        FieldId::Text(TextField::Abstract),
        "Abstract",
        "Enter starts a new line, Tab leaves the field",
    ),
];

impl Editor {
    pub fn new() -> Self {
        Self::open(None)
    }

    pub fn edit(item: Item) -> Self {
        Self::open(Some(item))
    }

    fn open(base: Option<Item>) -> Self {
        let fields = LAYOUT
            .iter()
            .map(|(id, label, hint)| {
                let (original, locked) = match &base {
                    Some(item) => value(item, *id),
                    None if *id == FieldId::Type => {
                        (ItemType::JournalArticle.as_str().to_string(), false)
                    }
                    None => (String::new(), false),
                };
                let input = if *id == FieldId::Text(TextField::Abstract) {
                    Input::multiline(&original)
                } else {
                    Input::new(&original)
                };
                Field {
                    id: *id,
                    label,
                    hint,
                    input,
                    original,
                    locked,
                    theirs: None,
                }
            })
            .collect();
        Self {
            base,
            fields,
            active: 1, // the title
            scroll: 0,
            layout: EditorLayout::default(),
            key_preview: String::new(),
            error: None,
            prompt: None,
            saving: false,
            outdated: false,
        }
    }

    pub fn field(&self) -> &Field {
        &self.fields[self.active]
    }

    pub fn field_mut(&mut self) -> &mut Field {
        &mut self.fields[self.active]
    }

    pub fn dirty(&self) -> bool {
        self.fields.iter().any(Field::changed)
    }

    pub fn step(&mut self, down: bool) {
        let count = self.fields.len();
        let offset = if down { 1 } else { count - 1 };
        self.active = (self.active + offset) % count;
    }

    /// Navigate directly, returning a key for actions shared with the keyboard.
    pub fn mouse(&mut self, mouse: MouseEvent) -> Option<KeyCode> {
        let layout = &self.layout;
        if self.saving || layout.fields.is_empty() || self.prompt != layout.prompt {
            return None;
        }
        let pos = Position::new(mouse.column, mouse.row);
        match mouse.kind {
            MouseEventKind::Down(MouseButton::Left) => {
                if let Some((_, key)) = layout.buttons.iter().find(|(area, _)| area.contains(pos)) {
                    return Some(*key);
                }
                if self.prompt.is_some() {
                    return None;
                }
                let (offset, &(area, first)) =
                    layout.fields.iter().enumerate().find(|(_, (area, _))| {
                        (area.top()..area.bottom()).contains(&pos.y) && pos.x < area.right()
                    })?;
                self.active = self.scroll + offset;
                self.error = None;
                let field = self.field_mut();
                if pos.x >= area.x && !field.locked {
                    if field.id == FieldId::Type {
                        if usize::from(pos.x - area.x) < field.input.text().len() {
                            return Some(KeyCode::Right);
                        }
                    } else {
                        field.input.place_cursor(
                            area.width.into(),
                            first,
                            (pos.y - area.y).into(),
                            (pos.x - area.x).into(),
                        );
                    }
                }
            }
            MouseEventKind::ScrollDown | MouseEventKind::ScrollUp if self.prompt.is_none() => {
                let step = if mouse.kind == MouseEventKind::ScrollDown {
                    1
                } else {
                    -1
                };
                self.active = self
                    .active
                    .saturating_add_signed(step)
                    .min(self.fields.len() - 1);
                self.scroll = self
                    .scroll
                    .saturating_add_signed(step)
                    .min(layout.max_scroll);
            }
            _ => {}
        }
        None
    }

    pub fn cycle_type(&mut self, forward: bool) {
        let field = self.field_mut();
        let all = ItemType::ALL;
        let current = all
            .iter()
            .position(|kind| kind.as_str() == field.input.text())
            .unwrap_or(0);
        let offset = if forward { 1 } else { all.len() - 1 };
        field
            .input
            .set(all[(current + offset) % all.len()].as_str());
    }

    /// Everything the user changed, and nothing else.
    pub fn patch(&self) -> Result<Patch> {
        let mut patch = Patch::default();
        let mut people = false;
        let mut identifiers = false;
        for field in &self.fields {
            let new_type = self.base.is_none() && field.id == FieldId::Type;
            if !field.changed() && !new_type {
                continue;
            }
            let text = field.input.text().trim();
            let value = (!text.is_empty()).then(|| text.to_string());
            match field.id {
                FieldId::Type => patch.item_type = ItemType::parse(text),
                FieldId::Text(name) => {
                    patch.text.insert(name, value);
                }
                FieldId::LatexTitle => {
                    patch.overrides.insert(TextField::Title, value);
                }
                FieldId::People(_) => people = true,
                FieldId::Issued => patch.issued = Some(value),
                FieldId::Identifier(_) => identifiers = true,
                FieldId::Extra(name) => {
                    let value = value.map_or(Value::Null, Value::String);
                    patch.extra.insert(name.to_string(), value);
                }
                FieldId::Key if value.is_none() && self.base.is_some() => {
                    return Err(Error::invalid("the citation key cannot be empty"));
                }
                FieldId::Key => patch.key = value,
            }
        }
        if people {
            patch.contributors = Some(self.contributors()?);
        }
        if identifiers {
            patch.identifiers = Some(self.identifiers()?);
        }
        Ok(patch)
    }

    fn originals(&self) -> &[Contributor] {
        match &self.base {
            Some(item) => &item.contributors,
            None => &[],
        }
    }

    /// Both lists are replaced as a whole, so unchanged fields contribute their stored values.
    fn contributors(&self) -> Result<Vec<Contributor>> {
        let originals = self.originals();
        let mut result = Vec::new();
        for field in &self.fields {
            let FieldId::People(role) = field.id else {
                continue;
            };
            if field.changed() {
                result.extend(parse_people(role, field.input.text(), originals)?);
            } else {
                result.extend(
                    originals
                        .iter()
                        .filter(|person| person.role == role)
                        .cloned(),
                );
            }
        }
        Ok(result)
    }

    fn identifiers(&self) -> Result<Vec<Identifier>> {
        let mut result = Vec::new();
        for field in &self.fields {
            let FieldId::Identifier(scheme) = field.id else {
                continue;
            };
            if field.changed() {
                for value in split_identifiers(field.input.text()) {
                    result.push(Identifier::new(scheme, value)?);
                }
            } else if let Some(item) = &self.base {
                result.extend(
                    item.identifiers
                        .iter()
                        .filter(|identifier| identifier.scheme == scheme)
                        .cloned(),
                );
            }
        }
        Ok(result)
    }

    /// Start again from the latest record and reapply the user's changes on top. Fields that
    /// both sides changed are marked so the user can decide before saving again.
    pub fn rebase(&mut self, latest: Item) {
        let mut next = Self::edit(latest);
        for (field, mine) in next.fields.iter_mut().zip(&self.fields) {
            if mine.changed() && !field.locked {
                if field.original != mine.original && field.original != mine.input.text() {
                    field.theirs = Some(field.original.clone());
                }
                field.input = mine.input.clone();
            }
        }
        next.active = next
            .fields
            .iter()
            .position(|field| field.theirs.is_some())
            .unwrap_or(self.active);
        next.scroll = self.scroll;
        *self = next;
    }

    /// How the active names field will be understood.
    pub fn names_preview(&self) -> Option<String> {
        let field = self.field();
        let FieldId::People(role) = field.id else {
            return None;
        };
        if field.locked || field.input.text().trim().is_empty() {
            return None;
        }
        Some(
            match parse_people(role, field.input.text(), self.originals()) {
                Ok(people) => {
                    let names: Vec<String> = people.iter().map(explain).collect();
                    format!("Reads as: {}", names.join("; "))
                }
                Err(error) => error.message,
            },
        )
    }
}

/// The text of a field and whether editing it as text would lose something.
fn value(item: &Item, id: FieldId) -> (String, bool) {
    let text = match id {
        FieldId::Type => item.item_type.as_str().to_string(),
        FieldId::Text(field) => item.text(field).unwrap_or_default().to_string(),
        FieldId::LatexTitle => item
            .overrides
            .get(&TextField::Title)
            .map(|value| value.latex.clone())
            .unwrap_or_default(),
        FieldId::Issued => item.issued.clone().unwrap_or_default(),
        FieldId::Key => item.key.clone(),
        FieldId::People(role) => {
            let people: Vec<Contributor> = item.with_role(role).cloned().collect();
            let names: Vec<String> = people.iter().map(format_person).collect();
            let text = names.join("; ");
            let exact = parse_people(role, &text, &people).is_ok_and(|parsed| parsed == people);
            return (text, !exact);
        }
        FieldId::Identifier(scheme) => {
            let values: Vec<&str> = item
                .identifiers
                .iter()
                .filter(|identifier| identifier.scheme == scheme)
                .map(|identifier| identifier.value.as_str())
                .collect();
            values.join("; ")
        }
        FieldId::Extra(name) => match item.extra.get(name) {
            None => String::new(),
            Some(Value::String(text)) => text.clone(),
            Some(other) => return (other.to_string(), true),
        },
    };
    (text, false)
}

/// DOIs may contain a semicolon but never whitespace.
fn split_identifiers(text: &str) -> impl Iterator<Item = &str> {
    text.split("; ")
        .map(|value| value.trim().trim_end_matches(';').trim())
        .filter(|value| !value.is_empty())
}

/// `Family, Given, Suffix` with particles in front, or `{Organization}`.
fn format_person(person: &Contributor) -> String {
    if let Some(literal) = &person.literal {
        return format!("{{{literal}}}");
    }
    let mut name = String::new();
    if let Some(particle) = &person.particle {
        name.push_str(particle);
        name.push(' ');
    }
    name.push_str(person.family.as_deref().unwrap_or_default());
    match (&person.given, &person.suffix) {
        (given, Some(suffix)) => {
            format!("{name}, {}, {suffix}", given.as_deref().unwrap_or_default())
        }
        (Some(given), None) => format!("{name}, {given}"),
        // Without the comma the first word would be read as a given name.
        (None, None) if name.contains(' ') => format!("{name},"),
        (None, None) => name,
    }
}

/// Names that still read like one of `originals` keep its exact parts.
fn parse_people(role: Role, text: &str, originals: &[Contributor]) -> Result<Vec<Contributor>> {
    let mut segments = vec![String::new()];
    let mut depth = 0_i32;
    for c in text.chars() {
        match c {
            '{' => depth += 1,
            '}' => depth -= 1,
            ';' if depth == 0 => {
                segments.push(String::new());
                continue;
            }
            _ => {}
        }
        if let Some(segment) = segments.last_mut() {
            segment.push(c);
        }
    }
    segments
        .iter()
        .map(|segment| segment.trim())
        .filter(|segment| !segment.is_empty())
        .map(|segment| {
            originals
                .iter()
                .find(|person| person.role == role && format_person(person) == segment)
                .cloned()
                .map_or_else(|| parse_person(role, segment), Ok)
        })
        .collect()
}

fn parse_person(role: Role, text: &str) -> Result<Contributor> {
    let mut person = Contributor {
        role,
        given: None,
        family: None,
        particle: None,
        suffix: None,
        literal: None,
    };
    let some = |words: &[&str]| (!words.is_empty()).then(|| words.join(" "));
    if let Some(name) = text
        .strip_prefix('{')
        .and_then(|rest| rest.strip_suffix('}'))
    {
        person.literal = some(&[name.trim()]).filter(|name| !name.is_empty());
        if person.literal.is_none() {
            return Err(Error::invalid("an organization needs a name inside {}"));
        }
        return Ok(person);
    }
    let parts: Vec<&str> = text.split(',').map(str::trim).collect();
    if parts.len() > 3 {
        return Err(Error::invalid(format!(
            "'{text}' has too many commas; separate people with ;"
        )));
    }
    let words: Vec<&str> = parts[0].split_whitespace().collect();
    let Some((last, before)) = words.split_last() else {
        return Err(Error::invalid(format!("'{text}' needs a family name")));
    };
    let lowercase = |word: &&str| word.starts_with(char::is_lowercase);
    if parts.len() == 1 {
        // `Ludwig van Beethoven`
        let start = before.iter().position(lowercase).unwrap_or(before.len());
        person.given = some(&before[..start]);
        person.particle = some(&before[start..]);
        person.family = Some(last.to_string());
    } else {
        // `van Beethoven, Ludwig`
        let end = before
            .iter()
            .position(|word| !lowercase(word))
            .unwrap_or(before.len());
        person.particle = some(&words[..end]);
        person.family = some(&words[end..]);
        let part = |index: usize| {
            parts
                .get(index)
                .filter(|part| !part.is_empty())
                .map(|part| part.to_string())
        };
        person.given = part(1);
        person.suffix = part(2);
    }
    Ok(person)
}

fn explain(person: &Contributor) -> String {
    if let Some(literal) = &person.literal {
        return format!("organization {literal}");
    }
    let mut text = format!("family {}", person.family.as_deref().unwrap_or_default());
    for (name, part) in [
        ("given", &person.given),
        ("particle", &person.particle),
        ("suffix", &person.suffix),
    ] {
        if let Some(part) = part {
            text.push_str(&format!(" / {name} {part}"));
        }
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(json: &str) -> Item {
        let mut item = Item::new("id".into(), ItemType::Book, String::new());
        item.key = "key".into();
        item.apply(&Patch::from_json(json).unwrap()).unwrap();
        item
    }

    fn set(editor: &mut Editor, id: FieldId, text: &str) {
        let field = editor.fields.iter_mut().find(|field| field.id == id);
        field.unwrap().input.set(text);
    }

    fn person(text: &str) -> Contributor {
        parse_person(Role::Author, text).unwrap()
    }

    #[test]
    fn names_are_read_in_both_orders() {
        let expected = person("van Beethoven, Ludwig");
        assert_eq!(expected.particle.as_deref(), Some("van"));
        assert_eq!(expected.family.as_deref(), Some("Beethoven"));
        assert_eq!(person("Ludwig van Beethoven"), expected);
        assert_eq!(person("Mac Lane,").family.as_deref(), Some("Mac Lane"));
        assert_eq!(person("King, Martin, Jr.").suffix.as_deref(), Some("Jr."));
        assert_eq!(
            person("{A, B and C}").literal.as_deref(),
            Some("A, B and C")
        );
        assert!(parse_person(Role::Author, ", Ada").is_err());
        assert!(parse_person(Role::Author, "{}").is_err());
        assert!(parse_person(Role::Author, "a, b, c, d").is_err());
    }

    #[test]
    fn only_changes_end_up_in_the_patch() {
        let record = item(
            r#"{"title":"T","volume":"1","contributors":[{"family":"de Sitter","given":"W."},
                {"role":"editor","literal":"A; B"}],
                "identifiers":[{"scheme":"doi","value":"10.1/a;b"}],"extra":{"rating":5}}"#,
        );
        let mut editor = Editor::edit(record.clone());
        assert!(!editor.dirty());
        assert!(editor.fields.iter().all(|field| !field.locked));

        set(&mut editor, FieldId::Text(TextField::Volume), "");
        // The existing name keeps its parts although it would be read differently when typed.
        set(
            &mut editor,
            FieldId::People(Role::Author),
            "de Sitter, W.; Ada Lovelace",
        );
        let patch = editor.patch().unwrap();
        assert_eq!(patch.text.len(), 1);
        assert!(patch.identifiers.is_none() && patch.item_type.is_none() && patch.key.is_none());
        let mut changed = record;
        changed.apply(&patch).unwrap();
        assert_eq!(changed.text(TextField::Volume), None);
        assert_eq!(changed.contributors[0].family.as_deref(), Some("de Sitter"));
        assert_eq!(changed.contributors[1].given.as_deref(), Some("Ada"));
        assert_eq!(changed.contributors[2].literal.as_deref(), Some("A; B"));
        assert_eq!(changed.extra["rating"], 5);

        set(&mut editor, FieldId::Key, " ");
        assert!(editor.patch().is_err());
    }

    #[test]
    fn rebasing_keeps_both_sides_and_marks_overlaps() {
        let mut editor = Editor::edit(item(r#"{"title":"Old","volume":"1","issue":"1"}"#));
        set(&mut editor, FieldId::Text(TextField::Title), "Mine");
        set(&mut editor, FieldId::Text(TextField::Issue), "2");
        editor.rebase(item(r#"{"title":"Theirs","volume":"9","issue":"1"}"#));
        let get = |id| editor.fields.iter().find(|field| field.id == id).unwrap();
        let title = get(FieldId::Text(TextField::Title));
        assert_eq!(title.input.text(), "Mine");
        assert_eq!(title.theirs.as_deref(), Some("Theirs"));
        assert_eq!(get(FieldId::Text(TextField::Volume)).input.text(), "9");
        assert!(!get(FieldId::Text(TextField::Volume)).changed());
        let issue = get(FieldId::Text(TextField::Issue));
        assert!(issue.changed() && issue.theirs.is_none());
    }
}
