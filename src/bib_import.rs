//! Offline BibTeX and BibLaTeX parsing.
//!
//! The scanner keeps going after a broken entry: it reports the entry and resumes at the next one.
//! Input is only ever treated as text. LaTeX commands are not run and file fields are not opened.

pub(crate) mod latex;
pub(crate) mod names;

use std::collections::{BTreeMap, HashMap};

use serde_json::{Map, Value, json};

use self::latex::{collapse, decode};
use crate::error::{Error, Kind, Result};
use crate::model::{Identifier, ItemType, Patch, Role, Scheme, TextField, parse_date};

/// The `extra` entry holding the provider's name and its unmodified response.
pub(crate) const SOURCE: &str = "foli_source";

const MAX_DEPTH: usize = 200;
/// Nested `@string` definitions can grow exponentially.
const MAX_VALUE: usize = 1 << 20;

const MONTHS: [&str; 12] = [
    "January",
    "February",
    "March",
    "April",
    "May",
    "June",
    "July",
    "August",
    "September",
    "October",
    "November",
    "December",
];

type Parsed<T> = std::result::Result<T, Failure>;

/// Parse every entry in order. A broken entry yields an error in its place. `@string`,
/// `@preamble` and `@comment` blocks yield nothing unless they are broken themselves.
pub fn parse(input: &str) -> Vec<Result<Patch>> {
    let mut scanner = Scanner::new(input);
    let entries = scanner.entries();
    if entries.is_empty() && !scanner.recognized && !input.trim().is_empty() {
        return vec![Err(Error::new(
            Kind::Invalid,
            "invalid_entry",
            "no BibTeX or BibLaTeX entries found",
        ))];
    }
    let mut by_key: HashMap<String, &Entry> = HashMap::new();
    for entry in entries.iter().flatten() {
        if let Some(key) = &entry.key {
            by_key.entry(key.to_lowercase()).or_insert(entry);
        }
    }
    entries
        .iter()
        .map(|entry| {
            let entry = entry.as_ref().map_err(Clone::clone)?;
            let parent = entry
                .fields
                .iter()
                .find(|(name, _)| name == "crossref")
                .and_then(|(_, key)| by_key.get(&key.to_lowercase()).copied());
            convert(entry, parent)
                .map_err(|message| entry_error(entry.line, entry.key.as_deref(), &message))
        })
        .collect()
}

fn entry_error(line: usize, key: Option<&str>, message: &str) -> Error {
    let name = key.map(|key| format!(" ({key})")).unwrap_or_default();
    Error::new(
        Kind::Invalid,
        "invalid_entry",
        format!("line {line}{name}: {message}"),
    )
    .details(json!({ "line": line, "key": key }))
}

/// One syntactically valid entry.
struct Entry {
    line: usize,
    key: Option<String>,
    /// Lowercase, without the `@`.
    entry_type: String,
    /// Lowercase names with `@string` macros expanded and whitespace collapsed.
    fields: Vec<(String, String)>,
    undefined: Vec<String>,
    source: String,
}

struct Failure {
    position: usize,
    message: String,
}

struct Scanner<'a> {
    text: &'a str,
    bytes: &'a [u8],
    position: usize,
    strings: HashMap<String, String>,
    /// The key of the entry being read, for error messages.
    key: Option<String>,
    recognized: bool,
}

impl<'a> Scanner<'a> {
    fn new(text: &'a str) -> Self {
        let strings = MONTHS
            .iter()
            .map(|month| (month[..3].to_lowercase(), month.to_string()))
            .collect();
        Self {
            text,
            bytes: text.as_bytes(),
            position: 0,
            strings,
            key: None,
            recognized: false,
        }
    }

    fn entries(&mut self) -> Vec<Result<Entry>> {
        let mut results = Vec::new();
        let (mut line, mut counted) = (1, 0);
        while let Some(offset) = self.text[self.position..].find('@') {
            let at = self.position + offset;
            let before = &self.text[self.position..at];
            let prefix = before.rsplit('\n').next().unwrap_or_default().trim();
            if prefix.starts_with('%') {
                self.position = self.line_end(at);
                continue;
            }
            line += self.text[counted..at].matches('\n').count();
            counted = at;

            let (name, after) = self.entry_name(at);
            let name = name.to_lowercase();
            if name == "comment" {
                self.recognized = true;
                self.position = self
                    .opening(after)
                    .and_then(|open| self.block_end(open))
                    .unwrap_or_else(|| self.line_end(at));
                continue;
            }
            let Some(open) = self.opening(after) else {
                // Text between entries is ignored, including addresses such as a@b.org.
                if prefix.is_empty() && !name.is_empty() {
                    let message = format!("expected '{{' after '@{name}'");
                    results.push(Err(entry_error(line, None, &message)));
                }
                self.position = at + 1;
                continue;
            };
            self.recognized = true;
            self.key = None;
            let outcome = match name.as_str() {
                "preamble" => self.preamble(open).map(|()| None),
                "string" => self.string(open).map(|()| None),
                _ => self.entry(open).map(|(fields, undefined)| {
                    Some(Entry {
                        line,
                        key: self.key.take(),
                        entry_type: name,
                        fields,
                        undefined,
                        source: self.text[at..self.position].to_string(),
                    })
                }),
            };
            match outcome {
                Ok(None) => {}
                Ok(Some(entry)) => results.push(Ok(entry)),
                Err(failure) => {
                    let key = self.key.take();
                    results.push(Err(entry_error(line, key.as_deref(), &failure.message)));
                    self.position = self.recover(at, failure.position);
                }
            }
        }
        results
    }

    /// The next entry after a broken one: an `@name{` that starts a line, or past the error also
    /// one within a line when a key follows.
    fn recover(&self, at: usize, error: usize) -> usize {
        let mut from = at + 1;
        while let Some(offset) = self.text[from..].find('@') {
            let next = from + offset;
            let starts_line = self.text[..next]
                .trim_end_matches([' ', '\t', '\r'])
                .ends_with('\n');
            // A second malformed entry still deserves its own error, even
            // when its opening delimiter is missing.
            let (name, _) = self.entry_name(next);
            if (starts_line && !name.is_empty()) || (next >= error && self.is_entry(next)) {
                return next;
            }
            from = next + 1;
        }
        self.text.len()
    }

    /// The letters after an `@` and the position that follows them.
    fn entry_name(&self, at: usize) -> (&'a str, usize) {
        let start = self.space_end(at + 1);
        let length = self.bytes[start..]
            .iter()
            .take_while(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
            .count();
        (&self.text[start..start + length], start + length)
    }

    fn opening(&self, position: usize) -> Option<usize> {
        let open = self.space_end(position);
        matches!(self.bytes.get(open), Some(b'{' | b'(')).then_some(open)
    }

    /// Whether `@name{key,` or `@string{name =` is at this position.
    fn is_entry(&self, at: usize) -> bool {
        let (name, after) = self.entry_name(at);
        let Some(open) = self.opening(after).filter(|_| !name.is_empty()) else {
            return false;
        };
        let start = self.space_end(open + 1);
        let end = self.token_end(start);
        match self.bytes.get(self.space_end(end)) {
            Some(b',') => true,
            Some(b'=') => end > start,
            _ => false,
        }
    }

    /// The position after the delimiter that closes the block opened at `open`.
    fn block_end(&self, open: usize) -> Option<usize> {
        let braces = self.bytes[open] == b'{';
        let mut depth = 0_usize;
        for (index, byte) in self.bytes.iter().enumerate().skip(open) {
            match byte {
                b'{' => depth += 1,
                b'}' => {
                    depth = depth.checked_sub(1)?;
                    if braces && depth == 0 {
                        return Some(index + 1);
                    }
                }
                b')' if !braces && depth == 0 => return Some(index + 1),
                _ => {}
            }
        }
        None
    }

    fn line_end(&self, position: usize) -> usize {
        self.text[position..]
            .find('\n')
            .map_or(self.text.len(), |offset| position + offset + 1)
    }

    fn space_end(&self, position: usize) -> usize {
        let space = self.bytes[position.min(self.bytes.len())..]
            .iter()
            .take_while(|byte| byte.is_ascii_whitespace())
            .count();
        position + space
    }

    fn token_end(&self, position: usize) -> usize {
        let length = self.bytes[position.min(self.bytes.len())..]
            .iter()
            .take_while(|byte| {
                !byte.is_ascii_whitespace()
                    && !matches!(
                        byte,
                        b',' | b'=' | b'{' | b'}' | b'(' | b')' | b'"' | b'#' | b'@'
                    )
            })
            .count();
        position + length
    }

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.position).copied()
    }

    fn space(&mut self) {
        self.position = self.space_end(self.position);
    }

    /// Between fields, `%` starts a comment, as in Biber.
    fn space_and_comments(&mut self) {
        self.space();
        while self.peek() == Some(b'%') {
            self.position = self.line_end(self.position);
            self.space();
        }
    }

    fn token(&mut self) -> &'a str {
        let start = self.position;
        self.position = self.token_end(start);
        &self.text[start..self.position]
    }

    fn fail<T>(&self, message: impl Into<String>) -> Parsed<T> {
        let message = match self.peek() {
            None => "the entry is not closed".into(),
            Some(b'@') => "the entry is not closed before the next '@'".into(),
            Some(_) => message.into(),
        };
        Err(Failure {
            position: self.position,
            message,
        })
    }

    fn preamble(&mut self, open: usize) -> Parsed<()> {
        match self.block_end(open) {
            Some(end) => {
                self.position = end;
                Ok(())
            }
            None => Err(Failure {
                position: open,
                message: "the @preamble is not closed".into(),
            }),
        }
    }

    fn string(&mut self, open: usize) -> Parsed<()> {
        let close = closing(self.bytes[open]);
        self.position = open + 1;
        self.space();
        let name = self.token().to_lowercase();
        self.space();
        if name.is_empty() || self.peek() != Some(b'=') {
            return self.fail("expected 'name = value' in @string");
        }
        self.position += 1;
        let value = self.value(&name, &mut Vec::new())?;
        self.space();
        if self.peek() == Some(b',') {
            self.position += 1;
            self.space();
        }
        if self.peek() != Some(close) {
            return self.fail("the @string is not closed");
        }
        self.position += 1;
        self.strings.insert(name, value);
        Ok(())
    }

    #[allow(clippy::type_complexity)]
    fn entry(&mut self, open: usize) -> Parsed<(Vec<(String, String)>, Vec<String>)> {
        let close = closing(self.bytes[open]);
        self.position = open + 1;
        self.space();
        let start = self.position;
        let key = self.token();
        self.space();
        match self.peek() {
            Some(b',') => {
                self.position += 1;
                self.key = (!key.is_empty()).then(|| key.to_string());
            }
            Some(byte) if byte == close => {
                self.key = (!key.is_empty()).then(|| key.to_string());
            }
            // There is no key and this is the first field.
            Some(b'=') if !key.is_empty() => self.position = start,
            _ => return self.fail("expected a citation key followed by ','"),
        }

        let mut fields: Vec<(String, String)> = Vec::new();
        let mut undefined = Vec::new();
        loop {
            self.space_and_comments();
            match self.peek() {
                Some(b',') => {
                    self.position += 1;
                    continue;
                }
                Some(byte) if byte == close => {
                    self.position += 1;
                    return Ok((fields, undefined));
                }
                _ => {}
            }
            let name = self.token().to_lowercase();
            if name.is_empty() {
                return self.fail("expected a field name");
            }
            self.space();
            if self.peek() != Some(b'=') {
                return self.fail(format!("expected '=' after '{name}'"));
            }
            self.position += 1;
            let value = self.value(&name, &mut undefined)?;
            // Like BibTeX, keep the first of several fields with the same name.
            if !fields.iter().any(|(known, _)| *known == name) {
                fields.push((name.clone(), collapse(&value)));
            }
            self.space_and_comments();
            match self.peek() {
                Some(b',') => self.position += 1,
                Some(byte) if byte == close => {}
                _ => {
                    return self.fail(format!(
                        "expected ',' or '{}' after the field '{name}'",
                        char::from(close)
                    ));
                }
            }
        }
    }

    /// Text, numbers and macros joined with `#`. Macros nobody defined stand for their own name.
    fn value(&mut self, name: &str, undefined: &mut Vec<String>) -> Parsed<String> {
        let mut result = String::new();
        loop {
            self.space();
            match self.peek() {
                Some(b'{' | b'"') => result.push_str(self.delimited(name)?),
                _ => {
                    let token = self.token();
                    if token.is_empty() {
                        return self.fail(format!("the field '{name}' has no value"));
                    }
                    if let Some(text) = self.strings.get(&token.to_lowercase()) {
                        result.push_str(text);
                    } else {
                        if !token.bytes().all(|byte| byte.is_ascii_digit()) {
                            undefined.push(token.to_string());
                        }
                        result.push_str(token);
                    }
                }
            }
            if result.len() > MAX_VALUE {
                return self.fail(format!("the field '{name}' is too long"));
            }
            self.space();
            if self.peek() != Some(b'#') {
                return Ok(result);
            }
            self.position += 1;
        }
    }

    /// The text inside braces or quotes. As in BibTeX, a backslash does not escape either.
    fn delimited(&mut self, name: &str) -> Parsed<&'a str> {
        let open = self.position;
        let quoted = self.bytes[open] == b'"';
        let fail = |position, message: &str| {
            Err(Failure {
                position,
                message: format!("the field '{name}' {message}"),
            })
        };
        let mut depth = 0_usize;
        for index in open + 1..self.bytes.len() {
            match self.bytes[index] {
                b'{' if depth >= MAX_DEPTH => return fail(index, "has too many nested braces"),
                b'{' => depth += 1,
                b'}' if depth > 0 => depth -= 1,
                b'}' if quoted => return fail(index, "has an unbalanced '}'"),
                b'"' if !quoted || depth > 0 => {}
                b'}' | b'"' => {
                    self.position = index + 1;
                    return Ok(&self.text[open + 1..index]);
                }
                b'\n' => {
                    let next = self.space_end(index);
                    if self.bytes.get(next) == Some(&b'@') && self.is_entry(next) {
                        return fail(next, "is not closed before the next entry");
                    }
                }
                _ => {}
            }
        }
        fail(self.bytes.len(), "is not closed")
    }
}

fn closing(open: u8) -> u8 {
    if open == b'{' { b'}' } else { b')' }
}

/// Fields not yet mapped to the record.
struct Fields(BTreeMap<String, String>);

impl Fields {
    fn take(&mut self, name: &str) -> Option<String> {
        self.0.remove(name)
    }

    /// Take the first field present. The others stay and end up in `extra`.
    fn first(&mut self, names: &[&str]) -> Option<String> {
        names.iter().find_map(|name| self.take(name))
    }

    fn with_subtitle(&mut self, names: &[&str], subtitle: &str) -> Option<String> {
        let title = self.first(names)?;
        let Some(subtitle) = self.take(subtitle) else {
            return Some(title);
        };
        let separator = if title.ends_with(['?', '!', ':', '.']) {
            " "
        } else {
            ": "
        };
        Some(format!("{title}{separator}{subtitle}"))
    }
}

fn convert(entry: &Entry, parent: Option<&Entry>) -> std::result::Result<Patch, String> {
    let mut fields = Fields(entry.fields.iter().cloned().collect());
    if let Some(parent) = parent {
        inherit(&mut fields.0, &entry.entry_type, parent);
    }
    fields.0.retain(|_, value| !value.is_empty());

    let mut patch = Patch {
        key: entry.key.clone(),
        ..Patch::default()
    };
    // Added after the remaining fields, so a field cannot pose as one of these.
    let mut reserved = Map::new();

    let title = fields
        .with_subtitle(&["title"], "subtitle")
        .ok_or("the entry has no title")?;
    set_text(&mut patch, TextField::Title, &title);
    if !patch.text.contains_key(&TextField::Title) {
        return Err("the title is empty".into());
    }

    let mut people = Vec::new();
    for role in [Role::Author, Role::Editor, Role::Translator] {
        let Some(list) = fields.take(role.as_str()) else {
            continue;
        };
        let names = names::parse_list(&list, role)?;
        people.extend(names.people);
        if names.truncated {
            reserved.insert(format!("{}_others", role.as_str()), true.into());
        }
    }
    if !people.is_empty() {
        patch.contributors = Some(people);
    }

    let mut item_type = item_type(&entry.entry_type, &mut reserved);
    set_identifiers(&mut patch, &mut fields);
    let journal = fields.with_subtitle(&["journaltitle", "journal"], "journalsubtitle");
    if item_type == ItemType::JournalArticle && is_arxiv_only(&mut patch, journal.as_deref()) {
        item_type = ItemType::Preprint;
    }
    patch.item_type = Some(item_type);

    if let Some(url) = fields.take("url") {
        patch.text.insert(TextField::Url, Some(verbatim(&url)));
    } else if fields
        .0
        .get("howpublished")
        .is_some_and(|text| text.starts_with("\\url") || verbatim(text).starts_with("http"))
    {
        let url = fields.take("howpublished").map(|url| verbatim(&url));
        patch.text.insert(TextField::Url, url);
    }

    set_container(&mut patch, &mut fields, item_type, journal);
    let publisher: &[&str] = match item_type {
        ItemType::Thesis => &["institution", "school", "publisher"],
        _ => &["publisher", "institution"],
    };
    let mappings: [(TextField, &[&str]); 7] = [
        (TextField::Publisher, publisher),
        (TextField::Volume, &["volume"]),
        (TextField::Issue, &["number", "issue"]),
        (TextField::Pages, &["pages", "eid"]),
        (TextField::Edition, &["edition"]),
        (TextField::Language, &["langid", "language"]),
        (TextField::Abstract, &["abstract"]),
    ];
    for (field, names) in mappings {
        if let Some(value) = fields.first(names) {
            set_text(&mut patch, field, &value);
        }
    }
    set_date(&mut patch, &mut fields);

    if item_type == ItemType::Thesis {
        let given = fields.take("type").map(|text| decode(&text).text);
        let thesis_type = match (given.as_deref(), entry.entry_type.as_str()) {
            (Some("phdthesis"), _) | (None, "phdthesis") => Some("phd".to_string()),
            (Some("mathesis" | "mastersthesis"), _) | (None, "mastersthesis") => {
                Some("masters".to_string())
            }
            _ => given.clone(),
        };
        if let Some(thesis_type) = thesis_type {
            reserved.insert("thesis_type".into(), thesis_type.into());
        }
    }
    if let Some(location) = fields.first(&["location", "address"]) {
        patch
            .extra
            .insert("location".into(), decode(&location).text.into());
    }
    for (name, value) in fields.0 {
        let text = if matches!(name.as_str(), "file" | "pdf" | "eprint" | "doi") {
            value
        } else {
            decode(&value).text
        };
        patch
            .extra
            .entry(name)
            .or_insert_with(|| Value::String(text));
    }
    patch.extra.extend(reserved);

    let original: Map<String, Value> = entry
        .fields
        .iter()
        .map(|(name, value)| (name.clone(), value.clone().into()))
        .collect();
    patch.extra.insert(
        SOURCE.into(),
        json!({
            "provider": "bibliography",
            "entry_type": entry.entry_type,
            "fields": original,
            "undefined_strings": entry.undefined,
            "raw": entry.source,
        }),
    );
    Ok(patch)
}

/// One level of `crossref`. Fields that identify or describe only the parent are left out.
fn inherit(fields: &mut BTreeMap<String, String>, entry_type: &str, parent: &Entry) {
    let in_book = matches!(
        entry_type,
        "inproceedings" | "conference" | "incollection" | "inbook"
    );
    for (name, value) in &parent.fields {
        let name = match name.as_str() {
            "title" if in_book => "booktitle",
            "subtitle" if in_book => "booksubtitle",
            "title" | "subtitle" | "author" | "ids" | "crossref" | "xref" | "abstract"
            | "keywords" | "note" | "file" | "doi" | "eprint" | "eprinttype" | "eprintclass"
            | "archiveprefix" | "primaryclass" | "pmid" | "url" | "pages" => continue,
            name => name,
        };
        // A parent's subtitle does not belong to a title the child supplies itself.
        if name == "booksubtitle" && fields.contains_key("booktitle") {
            let inherited = parent
                .fields
                .iter()
                .any(|(name, value)| name == "title" && fields.get("booktitle") == Some(value));
            if !inherited {
                continue;
            }
        }
        fields
            .entry(name.to_string())
            .or_insert_with(|| value.clone());
    }
    fields.remove("crossref");
}

/// Types without a counterpart map to the closest one and keep their name in `extra`.
fn item_type(entry_type: &str, extra: &mut Map<String, Value>) -> ItemType {
    let (item_type, exact) = match entry_type {
        "article" => (ItemType::JournalArticle, true),
        "inproceedings" | "conference" => (ItemType::ConferencePaper, true),
        "book" => (ItemType::Book, true),
        "incollection" => (ItemType::Chapter, true),
        "thesis" | "phdthesis" | "mastersthesis" => (ItemType::Thesis, true),
        "online" | "misc" => (ItemType::Preprint, true),
        "suppperiodical" | "periodical" => (ItemType::JournalArticle, false),
        "mvbook" | "booklet" | "collection" | "mvcollection" | "proceedings" | "mvproceedings"
        | "reference" | "mvreference" | "manual" => (ItemType::Book, false),
        "inbook" | "bookinbook" | "suppbook" | "suppcollection" | "inreference" => {
            (ItemType::Chapter, false)
        }
        _ => (ItemType::Preprint, false),
    };
    if !exact {
        extra.insert("entry_type".into(), entry_type.into());
    }
    item_type
}

/// Set a field, with an override when the decoded text alone would lose LaTeX markup.
pub(crate) fn set_text(patch: &mut Patch, field: TextField, latex: &str) {
    let decoded = decode(latex);
    let text = match field {
        TextField::Pages => decoded.text.replace(['–', '—'], "-"),
        TextField::Edition => edition(&decoded.text),
        _ => decoded.text,
    };
    if text.is_empty() {
        return;
    }
    let supports_override = match field {
        TextField::Language | TextField::Url => false,
        TextField::Title
        | TextField::Abstract
        | TextField::ContainerTitle
        | TextField::Publisher => true,
        // Braces around a number protect nothing.
        _ => latex.contains(['$', '\\']),
    };
    if decoded.lossy && supports_override {
        patch.overrides.insert(field, Some(latex.to_string()));
    }
    patch.text.insert(field, Some(text));
}

/// The exporter spells these out again where a format needs it.
fn edition(text: &str) -> String {
    const ORDINALS: [&str; 10] = [
        "first", "second", "third", "fourth", "fifth", "sixth", "seventh", "eighth", "ninth",
        "tenth",
    ];
    let lower = text.to_lowercase();
    match ORDINALS.iter().position(|ordinal| *ordinal == lower) {
        Some(index) => (index + 1).to_string(),
        None => text.to_string(),
    }
}

fn set_container(
    patch: &mut Patch,
    fields: &mut Fields,
    item_type: ItemType,
    journal: Option<String>,
) {
    let candidates: &[&str] = match item_type {
        // The exporter has no place for a container here.
        ItemType::Book | ItemType::Thesis => {
            if let Some(journal) = journal {
                fields.0.insert("journaltitle".into(), journal);
            }
            return;
        }
        ItemType::Preprint => &["booktitle", "organization", "howpublished"],
        _ => &["booktitle"],
    };
    let book = fields.with_subtitle(candidates, "booksubtitle");
    let (container, unused) = match item_type {
        ItemType::ConferencePaper | ItemType::Chapter => (book, journal.map(|j| ("journal", j))),
        _ if journal.is_some() => (journal, book.map(|b| ("booktitle", b))),
        _ => (book, None),
    };
    let (container, unused) = match (container, unused) {
        (None, Some((_, other))) => (Some(other), None),
        pair => pair,
    };
    if let Some(container) = container {
        set_text(patch, TextField::ContainerTitle, &container);
    }
    if let Some((name, value)) = unused {
        fields.0.insert(name.into(), value);
    }
}

/// Values that do not validate stay behind and are kept in `extra`.
fn set_identifiers(patch: &mut Patch, fields: &mut Fields) {
    let mut found = Vec::new();
    for (scheme, name) in [(Scheme::Doi, "doi"), (Scheme::Pmid, "pmid")] {
        if let Some(value) = fields.0.get(name)
            && let Ok(identifier) = Identifier::new(scheme, &verbatim(value))
        {
            found.push(identifier);
            fields.take(name);
        }
    }

    if let Some(value) = fields.0.get("eprint").map(|value| verbatim(value)) {
        let type_name = ["eprinttype", "archiveprefix"]
            .into_iter()
            .find(|name| fields.0.contains_key(*name));
        let kind = type_name.map(|name| fields.0[name].to_lowercase());
        let scheme = match kind.as_deref() {
            None | Some("arxiv") => Some(Scheme::Arxiv),
            Some("pubmed" | "pmid") => Some(Scheme::Pmid),
            Some(_) => None,
        };
        if let Some(scheme) = scheme
            && let Ok(identifier) = Identifier::new(scheme, &value)
        {
            found.push(identifier);
            fields.take("eprint");
            fields.take("eprinttype");
            fields.take("archiveprefix");
        }
    }

    if let Some(value) = fields.0.get("isbn").map(|value| verbatim(value)) {
        let before = found.len();
        match Identifier::new(Scheme::Isbn, &value) {
            Ok(identifier) => found.push(identifier),
            Err(_) => found.extend(
                value
                    .split(|c: char| c.is_whitespace() || matches!(c, ',' | ';' | '/'))
                    .filter_map(|part| Identifier::new(Scheme::Isbn, part).ok()),
            ),
        }
        if found.len() > before {
            fields.take("isbn");
        }
    }
    if !found.is_empty() {
        patch.identifiers = Some(found);
    }
}

/// Whether an `@article` is really a preprint: its "journal" is arXiv, or it has an arXiv ID and
/// no journal. An ID found only in the journal name is added to the record.
fn is_arxiv_only(patch: &mut Patch, journal: Option<&str>) -> bool {
    let has_id = patch
        .identifiers
        .iter()
        .flatten()
        .any(|identifier| identifier.scheme == Scheme::Arxiv);
    let Some(journal) = journal else {
        return has_id;
    };
    let name = decode(journal).text;
    let lower = name.to_ascii_lowercase();
    if !lower.starts_with("arxiv") && lower != "corr" {
        return false;
    }
    if !has_id
        && let Some(index) = lower.rfind("arxiv:")
        && let Some(id) = name[index..].split_whitespace().next()
        && let Ok(identifier) = Identifier::new(Scheme::Arxiv, id)
    {
        patch
            .identifiers
            .get_or_insert_with(Vec::new)
            .push(identifier);
    }
    true
}

/// URLs and identifiers: undo common escapes and leave everything else alone.
fn verbatim(value: &str) -> String {
    let mut text = value.replace("\\url", "");
    for (escaped, plain) in [
        ("\\textasciitilde", "~"),
        ("\\textunderscore", "_"),
        ("\\~", "~"),
        ("\\_", "_"),
        ("\\%", "%"),
        ("\\&", "&"),
        ("\\#", "#"),
    ] {
        text = text.replace(escaped, plain);
    }
    text.replace(['{', '}'], "").trim().to_string()
}

/// Parts the record cannot hold, such as the end of a range, stay in `extra`.
fn set_date(patch: &mut Patch, fields: &mut Fields) {
    if let Some(date) = fields.take("date") {
        let date = date.replace(['{', '}'], "");
        let start = date.split(['/', 'T']).next().unwrap_or_default();
        let start = start.trim().trim_end_matches(['?', '~', '%']);
        let mut parts = start.split('-').map(|part| part.parse::<i64>().ok());
        let issued = parts
            .next()
            .flatten()
            .and_then(|year| date_string(year, parts.next().flatten(), parts.next().flatten()));
        if issued.as_deref() != Some(date.as_str()) {
            patch.extra.insert("date".into(), date.into());
        }
        if issued.is_some() {
            patch.issued = Some(issued);
            for name in ["year", "month", "day"] {
                fields.take(name);
            }
            return;
        }
    }

    let Some(year) = fields
        .0
        .get("year")
        .and_then(|year| decode(year).text.parse::<i64>().ok())
    else {
        return;
    };
    let (month, mut day, exact) = fields
        .0
        .get("month")
        .map_or((None, None, true), |text| month(&decode(text).text));
    let own_day = fields
        .0
        .get("day")
        .and_then(|day| decode(day).text.parse().ok());
    day = own_day.or(day);
    let Some(issued) = date_string(year, month, day) else {
        return;
    };
    fields.take("year");
    if exact && (month.is_none() || issued.len() >= 7) {
        fields.take("month");
    }
    if own_day.is_some() && issued.len() == 10 {
        fields.take("day");
    }
    patch.issued = Some(Some(issued));
}

/// The month and possibly day in text such as `May`, `5`, `sept.` or `12 May`, and whether that
/// was everything.
fn month(text: &str) -> (Option<i64>, Option<i64>, bool) {
    let (mut month, mut numbers, mut exact) = (None, Vec::new(), true);
    for word in text
        .split(|c: char| c.is_whitespace() || matches!(c, ',' | '.'))
        .filter(|word| !word.is_empty())
    {
        let lower = word.to_lowercase();
        let named = MONTHS
            .iter()
            .position(|name| lower.len() >= 3 && name.to_lowercase().starts_with(&lower));
        match (named, word.parse::<i64>()) {
            (Some(index), _) if month.is_none() => month = Some(index as i64 + 1),
            (None, Ok(number)) => numbers.push(number),
            _ => exact = false,
        }
    }
    match (month, &numbers[..]) {
        (Some(_), []) => (month, None, exact),
        (Some(_), [day]) => (month, Some(*day), exact),
        (None, [number]) => (Some(*number), None, exact),
        _ => (month, None, false),
    }
}

/// The most precise valid date these parts allow.
pub(crate) fn date_string(year: i64, month: Option<i64>, day: Option<i64>) -> Option<String> {
    let mut candidates = Vec::new();
    if let Some(month) = month {
        if let Some(day) = day {
            candidates.push(format!("{year:04}-{month:02}-{day:02}"));
        }
        candidates.push(format!("{year:04}-{month:02}"));
    }
    candidates.push(format!("{year:04}"));
    candidates.into_iter().find(|date| parse_date(date).is_ok())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bib;
    use crate::config::Format;
    use crate::model::Item;

    fn one(input: &str) -> Patch {
        let mut results = parse(input);
        assert_eq!(results.len(), 1, "{results:?}");
        results.remove(0).unwrap()
    }

    fn item(patch: &Patch) -> Item {
        let mut item = Item::new("id".into(), patch.item_type.unwrap(), "now".into());
        item.apply(patch).unwrap();
        item.key = patch.key.clone().unwrap_or_else(|| "key".into());
        item
    }

    fn text(patch: &Patch, field: TextField) -> &str {
        patch
            .text
            .get(&field)
            .and_then(|value| value.as_deref())
            .unwrap_or_default()
    }

    /// Keys of good entries, and `!` for errors.
    fn outline(input: &str) -> Vec<String> {
        parse(input)
            .into_iter()
            .map(|result| match result {
                Ok(patch) => patch.key.unwrap_or_default(),
                Err(_) => "!".into(),
            })
            .collect()
    }

    #[test]
    fn bibtex_entry() {
        let patch = one(r#"
@Article{Ahrens:2019/x,
  author  = {Ahrens, Benedikt and Peter LeFanu Lumsdaine},
  title   = "Displayed {Categories} and $\infty$-things",
  journal = {Logical Methods in Computer Science},
  volume  = 15, number = {1},
  pages   = {20:1--20:18},
  month   = mar # "~5",
  year    = 2019,
  doi     = {10.23638/LMCS-15(1:20)2019},
  keywords = {a, b},
}"#);
        assert_eq!(patch.key.as_deref(), Some("Ahrens:2019/x"));
        assert_eq!(patch.item_type, Some(ItemType::JournalArticle));
        assert_eq!(
            text(&patch, TextField::Title),
            "Displayed Categories and ∞-things"
        );
        assert_eq!(
            patch.overrides[&TextField::Title].as_deref(),
            Some(r"Displayed {Categories} and $\infty$-things")
        );
        assert_eq!(text(&patch, TextField::Volume), "15");
        assert_eq!(text(&patch, TextField::Issue), "1");
        assert_eq!(text(&patch, TextField::Pages), "20:1-20:18");
        assert_eq!(patch.issued, Some(Some("2019-03-05".into())));
        assert_eq!(patch.extra["keywords"], "a, b");
        assert_eq!(patch.extra[SOURCE]["entry_type"], "article");
        assert_eq!(patch.extra[SOURCE]["fields"]["pages"], "20:1--20:18");
        let raw = patch.extra[SOURCE]["raw"].as_str().unwrap();
        assert!(raw.starts_with("@Article{") && raw.ends_with('}'));
        let item = item(&patch);
        assert_eq!(item.contributors.len(), 2);
        assert_eq!(item.identifiers[0].normalized, "10.23638/lmcs-15(1:20)2019");
    }

    #[test]
    fn biblatex_entry() {
        let patch = one(r#"
@online{hott,
  author     = {{Univalent Foundations Program} and family=Harman, given=Hans, prefix=von},
  translator = {de la Cruz, María},
  title      = {Homotopy Type Theory},
  subtitle   = {Univalent Foundations},
  date       = {2013-08},
  eprint     = {1308.0729v1},
  eprinttype = {arXiv},
  langid     = {english},
  url        = {https://example.org/a_b?x=1&y=%20},
}"#);
        assert_eq!(patch.item_type, Some(ItemType::Preprint));
        assert_eq!(
            text(&patch, TextField::Title),
            "Homotopy Type Theory: Univalent Foundations"
        );
        assert!(patch.overrides.is_empty());
        assert_eq!(patch.issued, Some(Some("2013-08".into())));
        assert_eq!(
            text(&patch, TextField::Url),
            "https://example.org/a_b?x=1&y=%20"
        );
        let item = item(&patch);
        assert_eq!(item.identifiers[0].value, "1308.0729v1");
        assert_eq!(item.identifiers[0].normalized, "1308.0729");
        let names: Vec<String> = item.contributors.iter().map(|c| c.display()).collect();
        assert_eq!(
            names,
            [
                "Univalent Foundations Program",
                "Hans von Harman",
                "María de la Cruz"
            ]
        );
    }

    #[test]
    fn exported_entries_can_be_imported_again() {
        let patch = one(r#"@incollection{k,
  author = {G{\"o}del, Kurt and van der Maaten, Laurens and {Barnes and Noble}},
  editor = {King, Jr., Martin},
  title = {On {HoTT} \& $x_1$}, booktitle = {B 100\%}, publisher = {P},
  year = 1999, month = feb, edition = {Second}, address = {Wien}, isbn = {0-306-40615-2}}"#);
        let first = item(&patch);
        assert_eq!(first.text(TextField::Edition), Some("2"));
        for format in [Format::Bibtex, Format::Biblatex] {
            let rendered = bib::render(std::slice::from_ref(&first), format).unwrap();
            assert!(rendered.text.contains(r"On {HoTT} \& $x_1$"));
            let second = item(&one(&rendered.text));
            assert_eq!(second.key, first.key);
            assert_eq!(second.item_type, first.item_type);
            assert_eq!(second.text, first.text);
            assert_eq!(second.issued, first.issued);
            assert_eq!(second.contributors, first.contributors);
            assert_eq!(second.identifiers, first.identifiers);
            assert_eq!(second.overrides, first.overrides);
            assert_eq!(second.extra["location"], "Wien");
        }
    }

    #[test]
    fn strings_comments_and_preambles() {
        let input = r#"Exported by someone@example.org
@string{lmcs = "Logical " # {Methods}}
@STRING(full = lmcs # " in CS")
@preamble{"\newcommand{\x}{\input{/etc/passwd}}"}
@comment{jabref-meta: @article{hidden, title={No}}}
% @article{alsohidden, title={No}}
@article(a, title = {A}, journal = FULL, year = 2001)
@article{b, % a note
  title = {B}, journal = unknownmacro, % another, = {
  year = {2002} }"#;
        let results: Vec<Patch> = parse(input).into_iter().map(Result::unwrap).collect();
        assert_eq!(results.len(), 2);
        assert_eq!(
            text(&results[0], TextField::ContainerTitle),
            "Logical Methods in CS"
        );
        assert_eq!(text(&results[1], TextField::ContainerTitle), "unknownmacro");
        assert_eq!(
            results[1].extra[SOURCE]["undefined_strings"],
            json!(["unknownmacro"])
        );
    }

    #[test]
    fn broken_entries_do_not_hide_their_neighbors() {
        let input = r#"
@article{a, title = {A}}
@article{missing-comma, title = {A} year = 2000}
@article{b, title = {B}}
@article{unclosed-value,
  title = {C,
  year = 2000
}
@article{c, title = {C}}
@article{unclosed-entry, title = {D},
@article{d, title = {D}}
@article{no-title, year = 2000}
@article{no-value, title = , year = 2000}
@article{quote, title = "a } b"}
@article missing-open
@article{e, title = {E}}
@article no-brace
@article{end, title = {F"#;
        assert_eq!(
            outline(input),
            [
                "a", "!", "b", "!", "c", "!", "d", "!", "!", "!", "!", "e", "!", "!"
            ]
        );
        let errors: Vec<Error> = parse(input).into_iter().filter_map(Result::err).collect();
        assert_eq!(errors[0].code, "invalid_entry");
        assert_eq!(
            errors[0].details,
            Some(json!({ "line": 3, "key": "missing-comma" }))
        );
        assert_eq!(errors[1].details.as_ref().unwrap()["line"], 5);
    }

    #[test]
    fn entries_sharing_a_line_recover_too() {
        let input = "@article{a, title = {A} @article{b, title = {B}} @article{c, title={C}}";
        assert_eq!(outline(input), ["!", "b", "c"]);
    }

    #[test]
    fn empty_and_unrelated_input() {
        assert!(parse(" \n").is_empty());
        assert!(parse("@comment{nothing}").is_empty());
        assert_eq!(outline("10.1000/xyz"), ["!"]);
        assert_eq!(outline("@"), ["!"]);
        assert_eq!(outline("@article{"), ["!"]);
        assert_eq!(outline("@article{k, title = {é"), ["!"]);
    }

    #[test]
    fn missing_keys_stay_unset() {
        assert_eq!(one("@book{, title = {T}}").key, None);
        assert_eq!(one("@book{title = {T}, year = 1990}").key, None);
    }

    #[test]
    fn dates() {
        let issued = |fields: &str| {
            let patch = one(&format!("@book{{k, title = {{T}}, {fields}}}"));
            let extra: Vec<String> = patch
                .extra
                .keys()
                .filter(|name| *name != SOURCE)
                .cloned()
                .collect();
            (patch.issued.flatten().unwrap_or_default(), extra.join(","))
        };
        let expect = |date: &str, extra: &str| (date.to_string(), extra.to_string());
        assert_eq!(issued("date = {2019-05-01}"), expect("2019-05-01", ""));
        assert_eq!(issued("date = {2019/2020}"), expect("2019", "date"));
        assert_eq!(issued("date = {2019-21}"), expect("2019", "date"));
        assert_eq!(
            issued("date = {1850~}, year = 1850"),
            expect("1850", "date")
        );
        assert_eq!(issued("year = 2019, month = 5"), expect("2019-05", ""));
        assert_eq!(
            issued("year = 2019, month = {Sept.}"),
            expect("2019-09", "")
        );
        assert_eq!(
            issued("year = 2019, month = {May--June}"),
            expect("2019", "month")
        );
        assert_eq!(issued("year = {in press}"), expect("", "year"));
    }

    #[test]
    fn arxiv_articles_are_preprints() {
        let patch = one(
            "@article{v, title={Attention}, journal={arXiv preprint arXiv:1706.03762}, year={2017}}",
        );
        assert_eq!(patch.item_type, Some(ItemType::Preprint));
        assert_eq!(item(&patch).identifiers[0].normalized, "1706.03762");
        let patch = one("@article{v, title={T}, journal={J}, eprint={1706.03762}}");
        assert_eq!(patch.item_type, Some(ItemType::JournalArticle));
    }

    #[test]
    fn theses_and_unusual_types() {
        let patch = one("@phdthesis{t, title={T}, school={MIT}}");
        assert_eq!(patch.extra["thesis_type"], "phd");
        assert_eq!(text(&patch, TextField::Publisher), "MIT");
        let patch = one("@thesis{t, title={T}, type={mathesis}, institution={ETH}}");
        assert_eq!(patch.extra["thesis_type"], "masters");
        let patch = one("@techreport{t, title={T}, institution={ETH}, foli_source={x}}");
        assert_eq!(patch.extra["entry_type"], "techreport");
        assert_eq!(patch.extra[SOURCE]["provider"], "bibliography");
    }

    #[test]
    fn crossref_fills_in_the_proceedings() {
        let input = "@inproceedings{p, title={P}, crossref={proc}}
@proceedings{proc, title={Proc. of X}, year=2001, publisher={ACM}, doi={10.1000/proc}}";
        let patch = parse(input).remove(0).unwrap();
        assert_eq!(text(&patch, TextField::ContainerTitle), "Proc. of X");
        assert_eq!(text(&patch, TextField::Publisher), "ACM");
        assert_eq!(patch.issued, Some(Some("2001".into())));
        assert!(patch.identifiers.is_none());
    }

    #[test]
    fn hostile_input_is_bounded() {
        let mut bomb = String::from("@string{a0 = \"0123456789\"}\n");
        for index in 1..60 {
            let previous = index - 1;
            bomb.push_str(&format!(
                "@string{{a{index} = a{previous} # a{previous}}}\n"
            ));
        }
        assert!(outline(&bomb).contains(&"!".to_string()));
        let nested = format!(
            "@book{{k, title = {}x{}}}",
            "{".repeat(10_000),
            "}".repeat(10_000)
        );
        assert_eq!(outline(&nested), ["!"]);
    }
}
