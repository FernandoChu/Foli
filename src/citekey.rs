//! Citation key formulas: a small, documented subset of Better BibTeX.
//!
//! ```text
//! fallback := concat ('||' concat)*         first non-empty alternative
//! concat   := filtered ('+' filtered)*
//! filtered := primary ('.lower' | '.upper')*
//! primary  := 'auth' | 'year' | 'shorttitle' ['(' n ',' m ')'] | quoted text | '(' fallback ')'
//! ```

use deunicode::deunicode_with_tofu;

use crate::error::{Error, Result};
use crate::model::{Item, Role};

const PUNCTUATION: &str = "_-:.+/";

/// Skipped by `shorttitle`, as in Better BibTeX.
const STOPWORDS: &[&str] = &[
    "a", "an", "and", "as", "at", "but", "by", "for", "from", "in", "into", "nor", "of", "on",
    "or", "so", "the", "to", "up", "via", "with", "yet",
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Formula {
    Auth,
    Year,
    ShortTitle { words: usize, capitalized: usize },
    Text(String),
    Concat(Vec<Formula>),
    Fallback(Vec<Formula>),
    Lower(Box<Formula>),
    Upper(Box<Formula>),
}

impl Formula {
    pub fn parse(text: &str) -> Result<Self> {
        if text.len() > 4096 || text.matches('(').count() > 64 || text.matches('.').count() > 128 {
            return Err(Error::config("citation key formula is too long or complex"));
        }
        let mut parser = Parser {
            chars: text.chars().collect(),
            position: 0,
        };
        let formula = parser.fallback()?;
        match parser.peek() {
            None => Ok(formula),
            Some(c) => Err(parser.error(&format!("unexpected '{c}'"))),
        }
    }

    fn evaluate(&self, item: &Item) -> String {
        match self {
            Self::Auth => author(item),
            Self::Year => item.year.map(|year| year.to_string()).unwrap_or_default(),
            Self::ShortTitle { words, capitalized } => short_title(item, *words, *capitalized),
            Self::Text(text) => text.clone(),
            Self::Concat(parts) => parts.iter().map(|part| part.evaluate(item)).collect(),
            Self::Fallback(parts) => parts
                .iter()
                .map(|part| part.evaluate(item))
                .find(|text| !text.is_empty())
                .unwrap_or_default(),
            Self::Lower(part) => part.evaluate(item).to_lowercase(),
            Self::Upper(part) => part.evaluate(item).to_uppercase(),
        }
    }

    /// The key before collision handling. Falls back to the item ID when the result is empty.
    pub fn base_key(&self, item: &Item) -> String {
        let key = self.evaluate(item);
        let key = key.trim_start_matches(|c: char| !c.is_ascii_alphanumeric());
        if key.is_empty() {
            format!("item{}", item.id.chars().take(8).collect::<String>())
        } else {
            key.to_string()
        }
    }
}

/// Keys must work unescaped in BibTeX, Biber, `\cite{...}` and on the command line.
pub fn validate_key(key: &str) -> Result<()> {
    let valid = key.starts_with(|c: char| c.is_ascii_alphanumeric())
        && key.chars().all(is_key_char)
        && key.len() <= 200;
    if !valid {
        return Err(Error::invalid(format!(
            "'{key}' is not a valid citation key; start with an ASCII letter or digit and use only letters, digits and {PUNCTUATION}"
        )));
    }
    if uuid::Uuid::parse_str(key).is_ok() {
        return Err(Error::invalid("a citation key cannot look like a UUID"));
    }
    Ok(())
}

/// Collision suffixes: nothing, `a` to `z`, `aa`, `ab` and so on.
pub fn suffix(mut index: usize) -> String {
    let mut letters = Vec::new();
    while index > 0 {
        index -= 1;
        letters.push(char::from(b'a' + (index % 26) as u8));
        index /= 26;
    }
    letters.iter().rev().collect()
}

fn is_key_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || PUNCTUATION.contains(c)
}

fn ascii(text: &str) -> String {
    deunicode_with_tofu(text, "")
}

/// First author, or the first editor or translator when there is no author.
fn author(item: &Item) -> String {
    let Some(person) = Role::ALL
        .iter()
        .find_map(|role| item.with_role(*role).next())
    else {
        return String::new();
    };
    let name = match (&person.literal, &person.family) {
        (Some(literal), _) => literal.clone(),
        (None, family) => format!(
            "{}{}",
            person.particle.as_deref().unwrap_or_default(),
            family.as_deref().unwrap_or_default()
        ),
    };
    ascii(&name)
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .collect()
}

fn short_title(item: &Item, count: usize, capitalized: usize) -> String {
    let title = ascii(item.title()).replace(['\'', '`'], "");
    let all: Vec<&str> = title
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|word| !word.is_empty())
        .collect();
    let mut words: Vec<&str> = all
        .iter()
        .copied()
        .filter(|word| !STOPWORDS.contains(&word.to_lowercase().as_str()))
        .collect();
    if words.is_empty() {
        words = all;
    }
    let mut result = String::new();
    for (index, word) in words.into_iter().take(count).enumerate() {
        if index < capitalized {
            result.push_str(&word[..1].to_uppercase());
            result.push_str(&word[1..]);
        } else {
            result.push_str(word);
        }
    }
    result
}

struct Parser {
    chars: Vec<char>,
    position: usize,
}

impl Parser {
    fn error(&self, message: &str) -> Error {
        Error::config(format!(
            "invalid citation key formula: {message} at character {}",
            self.position + 1
        ))
    }

    fn peek(&mut self) -> Option<char> {
        while self
            .chars
            .get(self.position)
            .is_some_and(|c| c.is_whitespace())
        {
            self.position += 1;
        }
        self.chars.get(self.position).copied()
    }

    fn accept(&mut self, expected: char) -> bool {
        let found = self.peek() == Some(expected);
        if found {
            self.position += 1;
        }
        found
    }

    fn expect(&mut self, expected: char) -> Result<()> {
        if self.accept(expected) {
            Ok(())
        } else {
            Err(self.error(&format!("expected '{expected}'")))
        }
    }

    fn fallback(&mut self) -> Result<Formula> {
        let mut parts = vec![self.concat()?];
        while self.accept('|') {
            self.expect('|')?;
            parts.push(self.concat()?);
        }
        Ok(single_or(parts, Formula::Fallback))
    }

    fn concat(&mut self) -> Result<Formula> {
        let mut parts = vec![self.filtered()?];
        while self.accept('+') {
            parts.push(self.filtered()?);
        }
        Ok(single_or(parts, Formula::Concat))
    }

    fn filtered(&mut self) -> Result<Formula> {
        let mut formula = self.primary()?;
        while self.accept('.') {
            let name = self.name();
            formula = match name.as_str() {
                "lower" => Formula::Lower(Box::new(formula)),
                "upper" => Formula::Upper(Box::new(formula)),
                _ => return Err(self.error(&format!("unsupported filter '{name}'"))),
            };
        }
        Ok(formula)
    }

    fn primary(&mut self) -> Result<Formula> {
        match self.peek() {
            None => Err(self.error("unexpected end")),
            Some('(') => {
                self.position += 1;
                let formula = self.fallback()?;
                self.expect(')')?;
                Ok(formula)
            }
            Some(quote @ ('\'' | '"')) => {
                self.position += 1;
                self.quoted(quote)
            }
            Some(_) => {
                let name = self.name();
                match name.as_str() {
                    "auth" => Ok(Formula::Auth),
                    "year" => Ok(Formula::Year),
                    "shorttitle" => self.short_title(),
                    _ => Err(self.error(&format!("unsupported function '{name}'"))),
                }
            }
        }
    }

    fn quoted(&mut self, quote: char) -> Result<Formula> {
        let mut text = String::new();
        while let Some(c) = self.chars.get(self.position).copied() {
            self.position += 1;
            if c == quote {
                return Ok(Formula::Text(text));
            }
            if !is_key_char(c) {
                return Err(self.error(&format!("'{c}' is not allowed in citation keys")));
            }
            text.push(c);
        }
        Err(self.error("unterminated text"))
    }

    /// `shorttitle` alone means `shorttitle(3,0)`, as in Better BibTeX.
    fn short_title(&mut self) -> Result<Formula> {
        let (mut words, mut capitalized) = (3, 0);
        if self.accept('(') {
            words = self.number()?;
            if self.accept(',') {
                capitalized = self.number()?;
            }
            self.expect(')')?;
        }
        Ok(Formula::ShortTitle { words, capitalized })
    }

    fn number(&mut self) -> Result<usize> {
        self.name()
            .parse()
            .map_err(|_| self.error("expected a number"))
    }

    fn name(&mut self) -> String {
        self.peek(); // skip whitespace
        let start = self.position;
        while self
            .chars
            .get(self.position)
            .is_some_and(|c| c.is_ascii_alphanumeric())
        {
            self.position += 1;
        }
        self.chars[start..self.position].iter().collect()
    }
}

fn single_or(mut parts: Vec<Formula>, combine: fn(Vec<Formula>) -> Formula) -> Formula {
    if parts.len() == 1 {
        parts.remove(0)
    } else {
        combine(parts)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{ItemType, Patch};

    fn key(formula: &str, json: &str) -> String {
        let mut item = Item::new("01234567-89ab".into(), ItemType::Book, "now".into());
        item.apply(&Patch::from_json(json).unwrap()).unwrap();
        Formula::parse(formula).unwrap().base_key(&item)
    }

    const DISPLAYED: &str = r#"{"title":"Displayed Categories","year":2019,
        "contributors":[{"family":"Ahrens"},{"family":"Lumsdaine"}]}"#;
    const DEFAULT: &str = "auth.lower + shorttitle(3,3) + year";

    #[test]
    fn plan_examples() {
        assert_eq!(key(DEFAULT, DISPLAYED), "ahrensDisplayedCategories2019");
        assert_eq!(
            key("auth.lower + year + shorttitle(1,0).lower", DISPLAYED),
            "ahrens2019displayed"
        );
        assert_eq!(key("auth + '-' + year", DISPLAYED), "Ahrens-2019");
    }

    #[test]
    fn names_and_titles_become_ascii() {
        let json = r#"{"title":"The Gödel’s Über-Theorem of it","contributors":[{"particle":"van der","family":"Łoś"}]}"#;
        assert_eq!(key(DEFAULT, json), "vanderlosGodelsUberTheorem");
        let json = r#"{"title":"On the","year":2013,"contributors":[{"literal":"World Health Organization"}]}"#;
        assert_eq!(key(DEFAULT, json), "worldhealthorganizationOnThe2013");
        let json = r#"{"title":"X","contributors":[{"role":"editor","family":"Mac Lane"}]}"#;
        assert_eq!(key("auth", json), "MacLane");
    }

    #[test]
    fn fallback_grouping_and_empty_results() {
        assert_eq!(
            key(
                "(auth || 'anon').upper + year",
                r#"{"title":"T","year":1999}"#
            ),
            "ANON1999"
        );
        assert_eq!(
            key("auth + '-' + year", r#"{"title":"T","year":1999}"#),
            "1999"
        );
        assert_eq!(key("auth", r#"{"title":"T"}"#), "item01234567");
    }

    #[test]
    fn invalid_formulas_are_rejected() {
        for bad in [
            "",
            "auth +",
            "auth year",
            "title",
            "auth.trim",
            "'a",
            "'a b'",
            "(auth",
            "auth | year",
            "shorttitle(x)",
            "shorttitle(1,2",
            "shorttitle(99999999999999999999999)",
        ] {
            assert!(Formula::parse(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn suffixes_and_key_validation() {
        let suffixes: Vec<String> = [0, 1, 26, 27, 52, 53].into_iter().map(suffix).collect();
        assert_eq!(suffixes, ["", "a", "z", "aa", "az", "ba"]);
        for good in ["ahrens2019", "Ahrens-2019", "DBLP:conf/popl/X19", "a_b.c+d"] {
            assert!(validate_key(good).is_ok(), "{good}");
        }
        for bad in [
            "",
            "a b",
            "a,b",
            "a}",
            "é",
            "-a",
            "8d3f0a34-5a0e-4a86-a9a5-0d4f3f0cf0f1",
        ] {
            assert!(validate_key(bad).is_err(), "{bad}");
        }
    }
}
