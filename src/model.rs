//! The internal record, the JSON patch format shared by `add` and `update`, and validation.

use std::collections::BTreeMap;

use rusqlite::types::{FromSql, FromSqlError, FromSqlResult, ToSql, ToSqlOutput, ValueRef};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use unicode_normalization::UnicodeNormalization;

use crate::error::{Error, Result};

/// An enum stored and serialized as fixed text.
macro_rules! text_enum {
    ($(#[$attr:meta])* $name:ident { $($(#[$vattr:meta])* $variant:ident => $text:literal),+ $(,)? }) => {
        $(#[$attr])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
        pub enum $name {
            $(#[serde(rename = $text)] $(#[$vattr])* $variant),+
        }

        impl $name {
            pub const ALL: &'static [Self] = &[$(Self::$variant),+];

            pub fn as_str(self) -> &'static str {
                match self {
                    $(Self::$variant => $text),+
                }
            }

            pub fn parse(text: &str) -> Option<Self> {
                Self::ALL.iter().copied().find(|value| value.as_str() == text)
            }
        }

        impl ToSql for $name {
            fn to_sql(&self) -> rusqlite::Result<ToSqlOutput<'_>> {
                Ok(ToSqlOutput::from(self.as_str()))
            }
        }

        impl FromSql for $name {
            fn column_result(value: ValueRef<'_>) -> FromSqlResult<Self> {
                let text = value.as_str()?;
                Self::parse(text)
                    .ok_or_else(|| FromSqlError::Other(format!("unexpected value '{text}'").into()))
            }
        }
    };
}

text_enum!(ItemType {
    JournalArticle => "journal_article",
    ConferencePaper => "conference_paper",
    Preprint => "preprint",
    Book => "book",
    Chapter => "chapter",
    Thesis => "thesis",
});

// The names are also the JSON fields and the database columns.
text_enum!(TextField {
    Title => "title",
    Abstract => "abstract",
    ContainerTitle => "container_title",
    Publisher => "publisher",
    Volume => "volume",
    Issue => "issue",
    Pages => "pages",
    Edition => "edition",
    Language => "language",
    Url => "url",
});

// Alphabetical order is relied on when sorting by role in SQL.
text_enum!(Role {
    Author => "author",
    Editor => "editor",
    Translator => "translator",
});

text_enum!(RelationType {
    IsPreprintOf => "is_preprint_of",
    IsVersionOf => "is_version_of",
    IsTranslationOf => "is_translation_of",
    IsSupplementTo => "is_supplement_to",
    IsCorrectionOf => "is_correction_of",
    IsRelatedTo => "is_related_to",
});

text_enum!(Scheme {
    Arxiv => "arxiv",
    Doi => "doi",
    Isbn => "isbn",
    Pmid => "pmid",
});

// How a file came to be in the attachment directory. Foli only ever renames copies.
text_enum!(Origin {
    Copied => "copied",
    Linked => "linked",
    Downloaded => "downloaded",
});

/// A file belonging to an item. `size`, `mtime_ns` and `sha256` describe the contents when Foli
/// last looked; the file may have been annotated since.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Attachment {
    pub id: String,
    pub original_name: String,
    /// The configured folder that holds the file. Empty for the main attachment directory.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub folder: String,
    /// Relative to the folder.
    pub path: String,
    pub origin: Origin,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub retrieved_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub download_identifier: Option<String>,
    pub media_type: String,
    pub label: Option<String>,
    pub primary: bool,
    pub size: i64,
    pub mtime_ns: i64,
    pub sha256: String,
    pub created_at: String,
}

impl Attachment {
    /// The path for people to read, such as `books: Topology.pdf`.
    pub fn name(&self) -> String {
        if self.folder.is_empty() {
            self.path.clone()
        } else {
            format!("{}: {}", self.folder, self.path)
        }
    }
}

fn author_role() -> Role {
    Role::Author
}

/// A person (`family` plus optional parts) or an organization (`literal`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Contributor {
    #[serde(default = "author_role")]
    pub role: Role,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub given: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub family: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub particle: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub suffix: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub literal: Option<String>,
}

impl Contributor {
    fn cleaned(&self) -> Result<Self> {
        let clean = |part: &Option<String>| part.as_deref().and_then(clean_line);
        let result = Self {
            role: self.role,
            given: clean(&self.given),
            family: clean(&self.family),
            particle: clean(&self.particle),
            suffix: clean(&self.suffix),
            literal: clean(&self.literal),
        };
        let has_person_parts = result.family.is_some()
            || result.given.is_some()
            || result.particle.is_some()
            || result.suffix.is_some();
        match (&result.family, &result.literal) {
            (Some(_), None) => Ok(result),
            (None, Some(_)) if !has_person_parts => Ok(result),
            _ => Err(Error::invalid(
                "each contributor needs either 'family' (with optional given, particle and suffix) or 'literal'",
            )),
        }
    }

    /// Natural reading order, used for searching and plain-text output.
    pub fn display(&self) -> String {
        let parts = [
            &self.literal,
            &self.given,
            &self.particle,
            &self.family,
            &self.suffix,
        ];
        let parts: Vec<&str> = parts
            .into_iter()
            .filter_map(|part| part.as_deref())
            .collect();
        parts.join(" ")
    }
}

/// `normalized` is accepted on input so `show` output can be reused, but always recomputed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Identifier {
    pub scheme: Scheme,
    pub value: String,
    #[serde(default)]
    pub normalized: String,
}

impl Identifier {
    pub fn new(scheme: Scheme, value: &str) -> Result<Self> {
        let value = value.trim();
        let normalized = normalize_identifier(scheme, value).ok_or_else(|| {
            Error::invalid(format!("'{value}' is not a valid {}", scheme.as_str()))
        })?;
        Ok(Self {
            scheme,
            value: value.to_string(),
            normalized,
        })
    }
}

/// On input `target` may be a UUID or citation key. Stored and returned targets are UUIDs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Relation {
    #[serde(rename = "type")]
    pub relation: RelationType,
    pub target: String,
    #[serde(default)]
    pub target_key: String,
}

/// An active item pointing here through is_correction_of. Derived on read.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Correction {
    pub id: String,
    pub key: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Override {
    pub latex: String,
    pub snapshot: String,
    pub stale: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Organization {
    pub tags: Vec<String>,
    pub collections: Vec<String>,
    pub notes: String,
}

/// Preserve spelling but compare names without case. A slash separates collection levels.
pub fn label(text: &str, collection: bool) -> Result<String> {
    let text: String = text.trim().nfc().collect();
    if text.is_empty() || text.contains('"') || text.chars().any(char::is_control) {
        return Err(Error::invalid(
            "Use a nonempty name without double quotes or control characters",
        ));
    }
    if collection
        && text
            .split('/')
            .any(|s| s.trim() != s || matches!(s, "" | "." | ".."))
    {
        return Err(Error::invalid(
            "Use a collection path such as Research/Methods",
        ));
    }
    Ok(text)
}

#[derive(Debug, Clone, Default)]
pub struct Labels {
    pub replace: Option<Vec<String>>,
    pub add: Vec<String>,
    pub remove: Vec<String>,
}
impl Labels {
    fn apply(&self, values: &mut Vec<String>, collection: bool) -> Result<()> {
        let mut names = BTreeMap::new();
        for name in self
            .replace
            .as_ref()
            .unwrap_or(values)
            .iter()
            .chain(&self.add)
        {
            let name = label(name, collection)?;
            names.insert(name.to_lowercase(), name);
        }
        for name in &self.remove {
            names.remove(&label(name, collection)?.to_lowercase());
        }
        *values = names.into_values().collect();
        Ok(())
    }
}

impl Organization {
    pub(crate) fn merge(&mut self, other: &Self) -> Result<()> {
        Labels {
            add: other.tags.clone(),
            ..Labels::default()
        }
        .apply(&mut self.tags, false)?;
        Labels {
            add: other.collections.clone(),
            ..Labels::default()
        }
        .apply(&mut self.collections, true)?;
        if !other.notes.is_empty() && self.notes != other.notes {
            if !self.notes.is_empty() {
                self.notes.push_str("\n\n");
            }
            self.notes.push_str(&other.notes);
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Item {
    #[serde(flatten)]
    pub organization: Organization,
    pub id: String,
    pub revision: i64,
    #[serde(rename = "type")]
    pub item_type: ItemType,
    pub key: String,
    pub aliases: Vec<String>,
    #[serde(flatten)]
    pub text: BTreeMap<TextField, Option<String>>,
    pub issued: Option<String>,
    pub year: Option<i32>,
    pub contributors: Vec<Contributor>,
    pub identifiers: Vec<Identifier>,
    pub relations: Vec<Relation>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub corrections: Vec<Correction>,
    pub overrides: BTreeMap<TextField, Override>,
    pub extra: Map<String, Value>,
    /// Read-only here: attachment operations store these, not `save`.
    pub attachments: Vec<Attachment>,
    pub created_at: String,
    pub updated_at: String,
    pub deleted_at: Option<String>,
}

impl Item {
    pub fn new(id: String, item_type: ItemType, now: String) -> Self {
        Self {
            id,
            revision: 1,
            organization: Organization::default(),
            item_type,
            key: String::new(),
            aliases: Vec::new(),
            text: TextField::ALL.iter().map(|field| (*field, None)).collect(),
            issued: None,
            year: None,
            contributors: Vec::new(),
            identifiers: Vec::new(),
            relations: Vec::new(),
            corrections: Vec::new(),
            overrides: BTreeMap::new(),
            extra: Map::new(),
            attachments: Vec::new(),
            created_at: now.clone(),
            updated_at: now,
            deleted_at: None,
        }
    }

    pub fn text(&self, field: TextField) -> Option<&str> {
        self.text.get(&field).and_then(|value| value.as_deref())
    }

    pub fn title(&self) -> &str {
        self.text(TextField::Title).unwrap_or_default()
    }

    pub fn with_role(&self, role: Role) -> impl Iterator<Item = &Contributor> {
        self.contributors.iter().filter(move |c| c.role == role)
    }

    /// Apply everything except the citation key and relations, which need the database.
    pub fn apply(&mut self, patch: &Patch) -> Result<()> {
        if let Some(item_type) = patch.item_type {
            self.item_type = item_type;
        }
        for (field, value) in &patch.text {
            let value = value
                .as_deref()
                .and_then(|value| clean_field(*field, value));
            self.text.insert(*field, value);
        }
        if self.title().is_empty() {
            return Err(Error::invalid("'title' is required"));
        }
        self.apply_date(patch)?;
        patch.tags.apply(&mut self.organization.tags, false)?;
        patch
            .collections
            .apply(&mut self.organization.collections, true)?;
        if let Some(notes) = &patch.notes {
            if notes.contains('\0') {
                return Err(Error::invalid("Notes cannot contain NUL"));
            }
            self.organization.notes = notes.clone();
        }

        if let Some(contributors) = &patch.contributors {
            self.contributors = contributors
                .iter()
                .map(Contributor::cleaned)
                .collect::<Result<_>>()?;
            self.contributors.sort_by_key(|c| c.role); // stable: keeps the order within a role
        }
        if let Some(identifiers) = &patch.identifiers {
            self.identifiers = identifiers
                .iter()
                .map(|identifier| Identifier::new(identifier.scheme, &identifier.value))
                .collect::<Result<_>>()?;
            self.normalize_identifiers();
        }
        for (field, latex) in &patch.overrides {
            let Some(latex) = latex else {
                self.overrides.remove(field);
                continue;
            };
            let Some(snapshot) = self.text(*field).map(str::to_string) else {
                return Err(Error::invalid(format!(
                    "cannot override '{}' because the field is empty",
                    field.as_str()
                )));
            };
            check_override(*field, latex)?;
            let value = Override {
                latex: latex.trim().to_string(),
                snapshot,
                stale: false,
            };
            self.overrides.insert(*field, value);
        }
        for (name, value) in &patch.extra {
            if value.is_null() {
                self.extra.remove(name);
            } else {
                self.extra.insert(name.clone(), value.clone());
            }
        }
        self.refresh_overrides();
        Ok(())
    }

    pub fn normalize_identifiers(&mut self) {
        self.identifiers
            .sort_by(|a, b| (a.scheme, &a.normalized).cmp(&(b.scheme, &b.normalized)));
        self.identifiers
            .dedup_by(|a, b| a.scheme == b.scheme && a.normalized == b.normalized);
    }

    /// An override is stale once its Unicode field no longer matches the snapshot.
    pub fn refresh_overrides(&mut self) {
        for (field, value) in &mut self.overrides {
            let current = self.text.get(field).and_then(|text| text.as_deref());
            value.stale = current != Some(value.snapshot.as_str());
        }
    }

    /// `year` on its own keeps a known month and day. Together, `issued` and `year` must agree.
    fn apply_date(&mut self, patch: &Patch) -> Result<()> {
        let issued = match (&patch.issued, patch.year) {
            (None, None) => return Ok(()),
            (Some(issued), _) => issued.clone(),
            (None, Some(None)) => None,
            (None, Some(Some(year))) => {
                let rest = self.issued.as_deref().and_then(|date| date.get(4..));
                Some(format!("{year:04}{}", rest.unwrap_or_default()))
            }
        };
        self.year = issued
            .as_deref()
            .map(parse_date)
            .transpose()?
            .map(|date| date.year);
        self.issued = issued;
        if patch.year.is_some_and(|year| year != self.year) {
            return Err(Error::invalid("'issued' and 'year' disagree"));
        }
        Ok(())
    }
}

/// A partial record. Absent fields stay unchanged and `null` clears a field. `overrides` and
/// `extra` are merged per entry; lists are replaced as a whole.
#[derive(Debug, Clone, Default)]
pub struct Patch {
    pub tags: Labels,
    pub collections: Labels,
    pub notes: Option<String>,
    pub item_type: Option<ItemType>,
    pub text: BTreeMap<TextField, Option<String>>,
    pub issued: Option<Option<String>>,
    pub year: Option<Option<i32>>,
    pub contributors: Option<Vec<Contributor>>,
    pub identifiers: Option<Vec<Identifier>>,
    pub relations: Option<Vec<Relation>>,
    pub overrides: BTreeMap<TextField, Option<String>>,
    pub extra: Map<String, Value>,
    pub key: Option<String>,
}

impl Patch {
    pub fn from_json(input: &str) -> Result<Self> {
        let fields: Map<String, Value> = serde_json::from_str(input)
            .map_err(|error| Error::invalid(format!("expected one JSON object: {error}")))?;
        let mut patch = Self::default();
        for (name, value) in fields {
            match name.as_str() {
                "tags" => patch.tags.replace = Some(decode_list(&name, value)?),
                "add_tags" => patch.tags.add = decode_list(&name, value)?,
                "remove_tags" => patch.tags.remove = decode_list(&name, value)?,
                "collections" => patch.collections.replace = Some(decode_list(&name, value)?),
                "add_collections" => patch.collections.add = decode_list(&name, value)?,
                "remove_collections" => patch.collections.remove = decode_list(&name, value)?,
                "notes" => {
                    patch.notes = Some(decode::<Option<String>>(&name, value)?.unwrap_or_default())
                }
                "type" => patch.item_type = Some(decode(&name, value)?),
                "issued" => patch.issued = Some(decode(&name, value)?),
                "year" => patch.year = Some(decode(&name, value)?),
                "contributors" => patch.contributors = Some(decode_list(&name, value)?),
                "identifiers" => patch.identifiers = Some(decode_list(&name, value)?),
                "relations" => patch.relations = Some(decode_list(&name, value)?),
                "extra" => patch.extra = decode(&name, value)?,
                "key" => patch.key = Some(decode(&name, value)?),
                "overrides" => {
                    patch.overrides = decode(&name, value)?;
                    for field in [TextField::Language, TextField::Url] {
                        if patch.overrides.contains_key(&field) {
                            return Err(Error::invalid(format!(
                                "'{}' does not support a LaTeX override",
                                field.as_str()
                            )));
                        }
                    }
                }
                _ => {
                    let field = TextField::parse(&name).ok_or_else(|| {
                        Error::invalid(format!("'{name}' is not a field that can be set"))
                    })?;
                    // Volumes, issues and editions are often written as JSON numbers.
                    let value = match value {
                        Value::Number(number) => Some(number.to_string()),
                        other => decode(&name, other)?,
                    };
                    patch.text.insert(field, value);
                }
            }
        }
        Ok(patch)
    }
}

fn decode<T: DeserializeOwned>(name: &str, value: Value) -> Result<T> {
    serde_json::from_value(value).map_err(|error| Error::invalid(format!("'{name}': {error}")))
}

fn decode_list<T: DeserializeOwned>(name: &str, value: Value) -> Result<Vec<T>> {
    Ok(decode::<Option<Vec<T>>>(name, value)?.unwrap_or_default())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Date {
    pub year: i32,
    pub month: Option<u8>,
    pub day: Option<u8>,
}

/// Parse `YYYY`, `YYYY-MM` or `YYYY-MM-DD`.
pub fn parse_date(text: &str) -> Result<Date> {
    let invalid = || {
        Error::invalid(format!(
            "'{text}' is not a valid date; use YYYY, YYYY-MM or YYYY-MM-DD"
        ))
    };
    let number = |part: &str, width: usize| -> Result<i32> {
        if part.len() == width && part.bytes().all(|byte| byte.is_ascii_digit()) {
            part.parse().map_err(|_| invalid())
        } else {
            Err(invalid())
        }
    };
    let parts: Vec<&str> = text.split('-').collect();
    if parts.len() > 3 {
        return Err(invalid());
    }
    let year = number(parts[0], 4)?;
    let month = parts.get(1).map(|part| number(part, 2)).transpose()?;
    let day = parts.get(2).map(|part| number(part, 2)).transpose()?;
    let leap = year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
    let days = match month {
        None => 0,
        Some(2) => 28 + i32::from(leap),
        Some(4 | 6 | 9 | 11) => 30,
        Some(1..=12) => 31,
        Some(_) => return Err(invalid()),
    };
    if day.is_some_and(|day| day < 1 || day > days) {
        return Err(invalid());
    }
    Ok(Date {
        year,
        month: month.map(|month| month as u8),
        day: day.map(|day| day as u8),
    })
}

/// NFC text on a single line, or `None` when nothing is left.
fn clean_line(text: &str) -> Option<String> {
    let text: String = text.nfc().collect();
    let words: Vec<&str> = text.split_whitespace().collect();
    let line: String = words
        .join(" ")
        .chars()
        .filter(|c| !c.is_control())
        .collect();
    (!line.is_empty()).then_some(line)
}

fn clean_field(field: TextField, text: &str) -> Option<String> {
    if field != TextField::Abstract {
        return clean_line(text);
    }
    let text: String = text
        .nfc()
        .filter(|c| !c.is_control() || *c == '\n' || *c == '\t')
        .collect();
    let text = text.trim();
    (!text.is_empty()).then(|| text.to_string())
}

/// BibTeX counts braces even after a backslash, so an unbalanced value would corrupt the file.
fn check_override(field: TextField, latex: &str) -> Result<()> {
    let mut depth = 0_i32;
    for c in latex.chars() {
        match c {
            '{' => depth += 1,
            '}' => depth -= 1,
            _ => {}
        }
        if depth < 0 {
            break;
        }
    }
    if depth != 0 || latex.trim().is_empty() {
        return Err(Error::invalid(format!(
            "the LaTeX override for '{}' must be non-empty with balanced braces",
            field.as_str()
        )));
    }
    Ok(())
}

pub fn normalize_identifier(scheme: Scheme, value: &str) -> Option<String> {
    match scheme {
        Scheme::Doi => {
            let doi = bare_doi(value);
            let valid = doi.starts_with("10.")
                && doi
                    .split_once('/')
                    .is_some_and(|(_, suffix)| !suffix.is_empty())
                && !doi
                    .contains(|c: char| c.is_whitespace() || c.is_control() || "{}\\".contains(c));
            valid.then(|| doi.to_lowercase())
        }
        Scheme::Arxiv => normalize_arxiv(value),
        Scheme::Isbn => normalize_isbn(value),
        Scheme::Pmid => {
            let digits = strip_prefixes(value, &["pmid:"]).trim_start_matches('0');
            all_digits(digits).then(|| digits.to_string())
        }
    }
}

pub fn bare_doi(value: &str) -> &str {
    strip_prefixes(
        value,
        &[
            "https://doi.org/",
            "http://doi.org/",
            "https://dx.doi.org/",
            "http://dx.doi.org/",
            "doi:",
        ],
    )
}

/// The arXiv ID without its prefix but with any requested version.
pub fn bare_arxiv(value: &str) -> &str {
    let id = strip_prefixes(
        value,
        &[
            "https://arxiv.org/abs/",
            "http://arxiv.org/abs/",
            "https://arxiv.org/pdf/",
            "http://arxiv.org/pdf/",
            "arxiv:",
        ],
    );
    id.strip_suffix(".pdf").unwrap_or(id)
}

/// Versions and legacy subject classes are dropped so revisions match the same item.
fn normalize_arxiv(value: &str) -> Option<String> {
    let id = bare_arxiv(value).to_ascii_lowercase();
    let id = match id.rsplit_once('v') {
        Some((base, version)) if all_digits(version) => base,
        _ => id.as_str(),
    };
    if let Some((archive, number)) = id.split_once('/') {
        let archive = archive.split('.').next()?;
        let valid = !archive.is_empty()
            && archive.bytes().all(|b| b.is_ascii_lowercase() || b == b'-')
            && number.len() == 7
            && all_digits(number);
        return valid.then(|| format!("{archive}/{number}"));
    }
    let (month, number) = id.split_once('.')?;
    let valid = month.len() == 4
        && all_digits(month)
        && (4..=5).contains(&number.len())
        && all_digits(number);
    valid.then(|| id.to_string())
}

/// Validate the check digit and convert to ISBN-13.
fn normalize_isbn(value: &str) -> Option<String> {
    let text: String = strip_prefixes(value, &["isbn:"])
        .chars()
        .filter(|c| !matches!(c, '-' | ' '))
        .collect();
    let check13 = |digits: &str| -> u32 {
        let sum: u32 = digits
            .bytes()
            .zip([1, 3].into_iter().cycle())
            .map(|(digit, weight)| u32::from(digit - b'0') * weight)
            .sum();
        (10 - sum % 10) % 10
    };
    match text.len() {
        13 if all_digits(&text) => {
            let expected = check13(&text[..12]).to_string();
            (text[12..] == expected).then_some(text)
        }
        10 if text.is_ascii() && all_digits(&text[..9]) => {
            let last = match text.as_bytes()[9] {
                b'X' | b'x' => 10,
                digit @ b'0'..=b'9' => u32::from(digit - b'0'),
                _ => return None,
            };
            let sum: u32 = text[..9]
                .bytes()
                .zip((2..=10).rev())
                .map(|(digit, weight)| u32::from(digit - b'0') * weight)
                .sum();
            let body = format!("978{}", &text[..9]);
            (sum + last)
                .is_multiple_of(11)
                .then(|| format!("{body}{}", check13(&body)))
        }
        _ => None,
    }
}

fn all_digits(text: &str) -> bool {
    !text.is_empty() && text.bytes().all(|byte| byte.is_ascii_digit())
}

fn strip_prefixes<'a>(value: &'a str, prefixes: &[&str]) -> &'a str {
    let value = value.trim();
    for prefix in prefixes {
        if value
            .get(..prefix.len())
            .is_some_and(|head| head.eq_ignore_ascii_case(prefix))
        {
            return value[prefix.len()..].trim_start();
        }
    }
    value
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(json: &str) -> Result<Item> {
        let patch = Patch::from_json(json)?;
        let mut item = Item::new("id".into(), ItemType::Book, "now".into());
        item.apply(&patch)?;
        Ok(item)
    }

    #[test]
    fn undo_records_from_before_the_reading_status_was_removed_still_load() {
        let old = r#"{"tags":["a"],"collections":[],"reading_status":"read","notes":"n"}"#;
        let organization: Organization = serde_json::from_str(old).unwrap();
        assert_eq!(organization.tags, ["a"]);
        assert_eq!(organization.notes, "n");
    }

    #[test]
    fn dates_keep_their_precision() {
        assert!(parse_date("2019").unwrap().month.is_none());
        assert_eq!(parse_date("2019-05").unwrap().month, Some(5));
        assert_eq!(parse_date("2020-02-29").unwrap().day, Some(29));
        for bad in [
            "19",
            "2019-13",
            "2019-02-29",
            "2019-5",
            "2019-01-01-01",
            "",
            "-201",
        ] {
            assert!(parse_date(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn a_new_year_keeps_the_month() {
        let mut record = item(r#"{"title":"T","issued":"2019-05"}"#).unwrap();
        record
            .apply(&Patch::from_json(r#"{"year":2015}"#).unwrap())
            .unwrap();
        assert_eq!(record.issued.as_deref(), Some("2015-05"));
        assert_eq!(record.year, Some(2015));
        record
            .apply(&Patch::from_json(r#"{"year":null}"#).unwrap())
            .unwrap();
        assert_eq!((record.issued, record.year), (None, None));
        assert!(item(r#"{"title":"T","issued":"2019","year":2018}"#).is_err());
    }

    #[test]
    fn identifiers_are_normalized() {
        let check = |scheme, value| normalize_identifier(scheme, value);
        assert_eq!(
            check(Scheme::Doi, "https://doi.org/10.1038/Nature14539").as_deref(),
            Some("10.1038/nature14539")
        );
        assert_eq!(check(Scheme::Doi, "nature14539"), None);
        assert_eq!(
            check(Scheme::Arxiv, "arXiv:1705.04296v2").as_deref(),
            Some("1705.04296")
        );
        assert_eq!(
            check(Scheme::Arxiv, "math.CT/0608040").as_deref(),
            Some("math/0608040")
        );
        assert_eq!(check(Scheme::Arxiv, "17.04"), None);
        assert_eq!(
            check(Scheme::Isbn, "0-306-40615-2").as_deref(),
            Some("9780306406157")
        );
        assert_eq!(
            check(Scheme::Isbn, "978-0-306-40615-7").as_deref(),
            Some("9780306406157")
        );
        assert_eq!(check(Scheme::Isbn, "0-306-40615-3"), None);
        assert_eq!(check(Scheme::Pmid, "PMID: 0123").as_deref(), Some("123"));
    }

    #[test]
    fn overrides_go_stale_and_reject_unbalanced_braces() {
        let json = r#"{"title":"On HoTT","overrides":{"title":"On {HoTT}"}}"#;
        let mut record = item(json).unwrap();
        assert!(!record.overrides[&TextField::Title].stale);
        record
            .apply(&Patch::from_json(r#"{"title":"About HoTT"}"#).unwrap())
            .unwrap();
        assert!(record.overrides[&TextField::Title].stale);
        record
            .apply(&Patch::from_json(r#"{"overrides":{"title":"About {HoTT}"}}"#).unwrap())
            .unwrap();
        assert!(!record.overrides[&TextField::Title].stale);
        for bad in ["{x", "x}", "}x{", ""] {
            let json = format!(r#"{{"title":"T","overrides":{{"title":"{bad}"}}}}"#);
            assert!(item(&json).is_err(), "{bad}");
        }
        assert!(item(r#"{"title":"T","overrides":{"volume":"1"}}"#).is_err());
    }

    #[test]
    fn unknown_and_malformed_input_is_rejected() {
        for bad in [
            "[]",
            "{",
            r#"{"title":"  "}"#,
            r#"{"title":"T","titel":"U"}"#,
            r#"{"title":"T","id":"x"}"#,
            r#"{"title":"T","contributors":[{"given":"Ada"}]}"#,
            r#"{"title":"T","contributors":[{"family":"A","literal":"B"}]}"#,
            r#"{"title":"T","contributors":[{"family":"A","rank":1}]}"#,
        ] {
            assert!(item(bad).is_err(), "{bad}");
        }
        assert_eq!(
            item(r#"{"title":"T","volume":5}"#)
                .unwrap()
                .text(TextField::Volume),
            Some("5")
        );
    }
}
