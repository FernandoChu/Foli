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

#[derive(Debug, Clone, Default)]
pub struct Options {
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
    let filter = Filter::parse(query)?;
    let sort = match options.sort {
        Sort::Title => "i.title",
        Sort::Author => {
            "(SELECT coalesce(c.literal, c.family) FROM contributors c
              WHERE c.item_id = i.id ORDER BY c.role, c.position LIMIT 1)"
        }
        Sort::Year => "CAST(i.year AS TEXT)",
        Sort::Key => "k.key",
        Sort::Added => "CAST(i.seq AS TEXT)",
    };
    let deleted = if options.trash {
        "IS NOT NULL"
    } else {
        "IS NULL"
    };
    let mut sql = format!(
        "SELECT i.id, k.key, {sort} FROM items i
         JOIN citation_keys k ON k.item_id = i.id AND k.is_primary = 1
         WHERE i.deleted_at {deleted}"
    );
    for condition in &filter.conditions {
        sql.push_str(" AND ");
        sql.push_str(condition);
    }
    let mut found = db::rows(connection, &sql, params_from_iter(filter.values), |row| {
        let value: Option<String> = row.get(2)?;
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, String>(1)?,
            value.map(|text| chunks(&text)),
        ))
    })?;
    found.sort_by(|a, b| {
        let order = match (&a.2, &b.2) {
            (Some(a), Some(b)) if options.descending => b.cmp(a),
            (Some(a), Some(b)) => a.cmp(b),
            // Unknown values come last in both directions.
            (Some(_), None) => Ordering::Less,
            (None, Some(_)) => Ordering::Greater,
            (None, None) => Ordering::Equal,
        };
        order.then_with(|| a.1.cmp(&b.1))
    });
    Ok(found.into_iter().map(|(id, _, _)| id).collect())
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
    fn parse(query: &str) -> Result<Self> {
        let mut filter = Self::default();
        for term in tokenize(query)? {
            filter.add(&term)?;
        }
        Ok(filter)
    }

    fn add(&mut self, term: &Term) -> Result<()> {
        let text = term.text.as_str();
        let Some(field) = term.field.as_deref() else {
            self.full_text(None, term);
            return Ok(());
        };
        if text.trim().is_empty() {
            return Err(Error::invalid(format!(
                "the filter '{field}:' needs a value"
            )));
        }
        match field {
            "title" => self.full_text(Some("title"), term),
            "author" => self.full_text(Some("contributors"), term),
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
    fn full_text(&mut self, column: Option<&str>, term: &Term) {
        if !term.text.chars().any(char::is_alphanumeric) {
            return; // punctuation is not indexed
        }
        let column = column
            .map(|column| format!("{column} : "))
            .unwrap_or_default();
        let star = if term.phrase { "" } else { " *" };
        let query = format!("{column}\"{}\"{star}", term.text.replace('"', "\"\""));
        self.push(
            "i.seq IN (SELECT rowid FROM items_fts WHERE items_fts MATCH ?)",
            [query.into()],
        );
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
    // `tag` and `is` are planned; rejecting them beats silently searching for the text.
    const FIELDS: &[&str] = &["title", "author", "year", "key", "type", "has", "tag", "is"];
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
            "tag:thesis",
            "type:novel",
            "doi:nope",
        ] {
            assert!(Filter::parse(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn natural_order() {
        assert!(chunks("Volume 9") < chunks("volume 10"));
        assert!(chunks("Élan") < chunks("Fable"));
        assert!(chunks("2") < chunks("a"));
    }
}
