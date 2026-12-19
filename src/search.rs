//! Query syntax and sorting.

use std::cmp::Ordering;

use clap::ValueEnum;
use deunicode::deunicode;
use rusqlite::types::Value;
use rusqlite::{Connection, params_from_iter};
use serde::{Deserialize, Serialize};

use crate::db;
use crate::error::{Error, Result};
use crate::model::{ItemType, Scheme, normalize_identifier};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, ValueEnum, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Sort {
    #[default]
    Title,
    Author,
    Year,
    Key,
    Added,
}

impl Sort {
    pub const ALL: [Self; 5] = [
        Self::Title,
        Self::Author,
        Self::Year,
        Self::Key,
        Self::Added,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Title => "title",
            Self::Author => "author",
            Self::Year => "year",
            Self::Key => "key",
            Self::Added => "added",
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Options {
    pub secondary: Option<Sort>,
    pub secondary_descending: bool,
    pub fuzzy: bool,
    pub full_text: bool,
    pub sort: Sort,
    pub descending: bool,
    pub limit: Option<usize>,
    pub offset: usize,
    pub trash: bool,
}

/// Every matching item ID, in order.
pub(crate) fn matching(
    connection: &Connection,
    query: &str,
    options: &Options,
) -> Result<Vec<String>> {
    let filter = Filter::parse(connection, query, options)?;
    let primary = sort_column(options.sort);
    let secondary = options.secondary.map_or("NULL", sort_column);
    let deleted = if options.trash {
        "IS NOT NULL"
    } else {
        "IS NULL"
    };
    let mut sql = format!(
        "SELECT i.id, k.key, {primary}, {secondary} FROM items i
         JOIN citation_keys k ON k.item_id = i.id AND k.is_primary = 1
         WHERE i.deleted_at {deleted}"
    );
    for condition in &filter.conditions {
        sql.push_str(" AND ");
        sql.push_str(condition);
    }
    let mut found = db::rows(connection, &sql, params_from_iter(filter.values), |row| {
        let value: Option<String> = row.get(2)?;
        let second: Option<String> = row.get(3)?;
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, String>(1)?,
            value.map(|text| chunks(&text)),
            second.map(|text| chunks(&text)),
        ))
    })?;
    found.sort_by(|a, b| {
        compare(&a.2, &b.2, options.descending)
            .then_with(|| compare(&a.3, &b.3, options.secondary_descending))
            .then_with(|| a.1.cmp(&b.1))
    });
    Ok(found.into_iter().map(|row| row.0).collect())
}

fn sort_column(sort: Sort) -> &'static str {
    match sort {
        Sort::Title => "i.title",
        Sort::Author => {
            "(SELECT coalesce(c.literal,c.family) FROM contributors c
            WHERE c.item_id=i.id ORDER BY c.role,c.position LIMIT 1)"
        }
        Sort::Year => "CAST(i.year AS TEXT)",
        Sort::Key => "k.key",
        Sort::Added => "CAST(i.seq AS TEXT)",
    }
}

fn compare(a: &Option<Vec<Chunk>>, b: &Option<Vec<Chunk>>, descending: bool) -> Ordering {
    match (a, b) {
        (Some(a), Some(b)) if descending => b.cmp(a),
        (Some(a), Some(b)) => a.cmp(b),
        (Some(_), None) => Ordering::Less,
        (None, Some(_)) => Ordering::Greater,
        (None, None) => Ordering::Equal,
    }
}

/// Natural ordering: accents and case are ignored and digit runs compare by value.
#[derive(Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Chunk {
    Number(usize, String), // length first, so longer numbers are larger
    Text(String),
}

fn chunks(text: &str) -> Vec<Chunk> {
    let folded = deunicode(text).to_lowercase();
    let mut rest = folded.as_str();
    let mut result = Vec::new();
    while let Some(first) = rest.chars().next() {
        let numeric = first.is_ascii_digit();
        let end = rest
            .find(|c: char| c.is_ascii_digit() != numeric)
            .unwrap_or(rest.len());
        let (run, tail) = rest.split_at(end);
        result.push(if numeric {
            let digits = run.trim_start_matches('0');
            Chunk::Number(digits.len(), digits.to_string())
        } else {
            Chunk::Text(run.to_string())
        });
        rest = tail;
    }
    result
}

#[derive(Debug, Default)]
struct Filter {
    conditions: Vec<String>,
    values: Vec<Value>,
}

impl Filter {
    fn parse(db: &Connection, query: &str, options: &Options) -> Result<Self> {
        let mut filter = Self::default();
        for term in tokenize(query)? {
            filter.add(db, &term, options)?;
        }
        Ok(filter)
    }

    fn add(&mut self, db: &Connection, term: &Term, options: &Options) -> Result<()> {
        let text = term.text.as_str();
        let Some(field) = term.field.as_deref() else {
            return self.full_text(db, None, term, options);
        };
        if text.trim().is_empty() {
            return Err(Error::invalid(format!(
                "the filter '{field}:' needs a value"
            )));
        }
        match field {
            "title" | "author" | "note" | "pdf" => {
                let column = match field {
                    "author" => "contributors",
                    "note" => "notes",
                    _ => field,
                };
                self.full_text(db, Some(column), term, options)?
            }
            "is" => {
                let status = crate::model::Reading::parse(&text.to_ascii_lowercase())
                    .ok_or_else(|| Error::invalid("Use is:unread, is:reading or is:read"))?;
                self.push("i.reading_status = ?", [status.as_str().to_owned().into()]);
            }
            "tag" => self.push(
                "i.id IN (SELECT item_id FROM item_tags WHERE folded=?)",
                [crate::model::label(text, false)?.to_lowercase().into()],
            ),
            "collection" => {
                let name = crate::model::label(text, true)?.to_lowercase();
                self.push(
                    "i.id IN (SELECT item_id FROM item_collections WHERE folded=? OR
                    substr(folded,1,length(?)+1)=?||'/')",
                    [name.clone().into(), name.clone().into(), name.into()],
                );
            }
            "year" => self.year(text)?,
            "key" => self.push(
                "EXISTS (SELECT 1 FROM citation_keys a WHERE a.item_id = i.id
                 AND substr(lower(a.key), 1, length(?)) = lower(?))",
                [text.to_string().into(), text.to_string().into()],
            ),
            "has" => {
                let media_type = match text.to_lowercase().as_str() {
                    "pdf" => "application/pdf",
                    "file" => "%",
                    _ => {
                        return Err(Error::invalid(format!(
                            "unknown filter 'has:{text}'; use has:pdf or has:file"
                        )));
                    }
                };
                self.push(
                    "EXISTS (SELECT 1 FROM attachments f WHERE f.item_id = i.id
                     AND f.media_type LIKE ?)",
                    [media_type.to_string().into()],
                );
            }
            "type" => {
                let item_type = ItemType::parse(text).ok_or_else(|| {
                    let known: Vec<&str> = ItemType::ALL.iter().map(|t| t.as_str()).collect();
                    Error::invalid(format!("unknown type '{text}'; use {}", known.join(", ")))
                })?;
                self.push("i.type = ?", [item_type.as_str().to_string().into()]);
            }
            _ => {
                let scheme = Scheme::parse(field).ok_or_else(|| {
                    Error::invalid(format!("the filter '{field}:' is not supported yet"))
                })?;
                let normalized = normalize_identifier(scheme, text)
                    .ok_or_else(|| Error::invalid(format!("'{text}' is not a valid {field}")))?;
                self.push(
                    "EXISTS (SELECT 1 FROM identifiers n WHERE n.item_id = i.id
                     AND n.scheme = ? AND n.normalized = ?)",
                    [field.to_string().into(), normalized.into()],
                );
            }
        }
        Ok(())
    }

    fn push<const N: usize>(&mut self, condition: &str, values: [Value; N]) {
        self.conditions.push(condition.to_string());
        self.values.extend(values);
    }

    /// Quoted phrases match whole words; other terms match word prefixes.
    fn full_text(
        &mut self,
        db: &Connection,
        column: Option<&str>,
        term: &Term,
        options: &Options,
    ) -> Result<()> {
        if !term.text.chars().any(char::is_alphanumeric) {
            return Ok(());
        }
        let star = if term.phrase { "" } else { " *" };
        let phrase = format!("\"{}\"{star}", term.text.replace('"', "\"\""));
        const PDF: &str = "i.id IN (SELECT a.item_id FROM attachments a JOIN pdf_fts p ON p.rowid=a.seq WHERE pdf_fts MATCH ?)";
        const META: &str = "i.seq IN (SELECT rowid FROM items_fts WHERE items_fts MATCH ?)";
        if column == Some("pdf") {
            self.push(PDF, [phrase.into()]);
            return Ok(());
        }
        let mut terms = vec![phrase.clone()];
        // Only widen unquoted metadata words, never explicit identifiers, filters or phrases.
        let word = term.text.to_lowercase();
        let len = word.chars().count();
        if options.fuzzy
            && !term.phrase
            && (4..=48).contains(&len)
            && word.chars().all(char::is_alphabetic)
        {
            let mut stmt = db.prepare_cached(
                "SELECT term FROM metadata_words
                WHERE length(term) BETWEEN ?1-1 AND ?1+1 ORDER BY term",
            )?;
            let candidates = stmt.query_map([len as i64], |r| r.get::<_, String>(0))?;
            for candidate in candidates {
                let value = candidate?;
                if value != word && strsim::osa_distance(&word, &value) == 1 {
                    terms.push(format!("\"{value}\""));
                }
            }
        }
        let prefix = column.map(|c| format!("{c} : ")).unwrap_or_default();
        let query = format!("{prefix}({})", terms.join(" OR "));
        if column.is_none() && options.full_text {
            self.push(&format!("({META} OR {PDF})"), [query.into(), phrase.into()]);
        } else {
            self.push(META, [query.into()]);
        }
        Ok(())
    }

    /// `2015`, `1980..1990`, `1980..` or `..1990`.
    fn year(&mut self, text: &str) -> Result<()> {
        let bound = |part: &str| -> Result<Option<i64>> {
            if part.is_empty() {
                return Ok(None);
            }
            part.parse::<u16>()
                .map(|year| Some(i64::from(year)))
                .map_err(|_| {
                    Error::invalid(format!("'{text}' is not a year or a range like 1980..1990"))
                })
        };
        let (from, to) = match text.split_once("..") {
            Some((from, to)) => (bound(from)?, bound(to)?),
            None => (bound(text)?, bound(text)?),
        };
        if from.is_none() && to.is_none() {
            return Err(Error::invalid("a year range needs at least one year"));
        }
        if let Some(year) = from {
            self.push("i.year >= ?", [year.into()]);
        }
        if let Some(year) = to {
            self.push("i.year <= ?", [year.into()]);
        }
        Ok(())
    }
}

#[derive(Debug, PartialEq, Eq)]
struct Term {
    field: Option<String>,
    text: String,
    phrase: bool,
}

fn is_field(word: &str) -> bool {
    const FIELDS: &[&str] = &[
        "title",
        "author",
        "year",
        "key",
        "type",
        "has",
        "tag",
        "is",
        "collection",
        "note",
        "pdf",
    ];
    FIELDS.contains(&word) || Scheme::parse(word).is_some()
}

fn tokenize(query: &str) -> Result<Vec<Term>> {
    let mut terms = Vec::new();
    let mut chars = query.chars().peekable();
    while let Some(&next) = chars.peek() {
        if next.is_whitespace() {
            chars.next();
            continue;
        }
        let mut term = Term {
            field: None,
            text: String::new(),
            phrase: false,
        };
        while let Some(c) = chars.next_if(|c| !c.is_whitespace()) {
            if c == '"' && term.text.is_empty() {
                term.phrase = true;
                loop {
                    match chars.next() {
                        Some('"') => break,
                        Some(c) => term.text.push(c),
                        None => return Err(Error::invalid("the query has an unclosed quote")),
                    }
                }
                break;
            }
            let word = term.text.to_lowercase();
            if c == ':' && term.field.is_none() && is_field(&word) {
                term.field = Some(word);
                term.text.clear();
            } else {
                term.text.push(c);
            }
        }
        terms.push(term);
    }
    Ok(terms)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn term(field: Option<&str>, text: &str, phrase: bool) -> Term {
        Term {
            field: field.map(str::to_string),
            text: text.into(),
            phrase,
        }
    }

    #[test]
    fn queries_split_into_terms() {
        assert_eq!(
            tokenize(r#"Author:knuth year:1980..1990 title:"neural networks" foo:bar "#).unwrap(),
            [
                term(Some("author"), "knuth", false),
                term(Some("year"), "1980..1990", false),
                term(Some("title"), "neural networks", true),
                term(None, "foo:bar", false),
            ]
        );
        assert!(tokenize("\"open").is_err());
        for bad in [
            "year:abc",
            "year:..",
            "title:",
            "has:epub",
            "tag:",
            "type:novel",
            "doi:nope",
        ] {
            assert!(
                Filter::parse(
                    &Connection::open_in_memory().unwrap(),
                    bad,
                    &Options::default()
                )
                .is_err(),
                "{bad}"
            );
        }
    }

    #[test]
    fn natural_order() {
        assert!(chunks("Volume 9") < chunks("volume 10"));
        assert!(chunks("Élan") < chunks("Fable"));
        assert!(chunks("2") < chunks("a"));
    }
}
