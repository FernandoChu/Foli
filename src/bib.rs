//! BibLaTeX and BibTeX serialization. Output depends only on the records passed in.

use std::collections::BTreeSet;

use serde_json::{Value, json};
use unicode_normalization::UnicodeNormalization;

use crate::config::Format;
use crate::error::{Error, Result, Warning};
use crate::model::{
    Contributor, Item, ItemType, Role, Scheme, TextField, bare_arxiv, bare_doi, parse_date,
};

#[derive(Debug)]
pub struct Rendered {
    pub count: usize,
    pub text: String,
    pub warnings: Vec<Warning>,
}

/// Serialize items in the given order. Stale overrides stop the export because neither the
/// override nor the new Unicode value is known to be what the user wants.
pub fn render(items: &[Item], format: Format) -> Result<Rendered> {
    let serialize: Option<fn(&[Item]) -> String> = match format {
        Format::CslJson => Some(crate::citations::csl_json),
        Format::Ris => Some(crate::citations::ris),
        Format::Text => Some(crate::citations::formatted),
        _ => None,
    };
    if let Some(serialize) = serialize {
        return Ok(Rendered {
            count: items.len(),
            text: serialize(items),
            warnings: vec![],
        });
    }
    let stale: Vec<Value> = items
        .iter()
        .flat_map(|item| {
            item.overrides
                .iter()
                .filter(|(_, value)| value.stale)
                .map(move |(field, _)| json!({ "id": item.id, "key": item.key, "field": field }))
        })
        .collect();
    if !stale.is_empty() {
        let message = format!(
            "{} LaTeX override(s) no longer match their field; set each again or remove it with null",
            stale.len()
        );
        return Err(
            Error::conflict("stale_override", message).details(json!({ "overrides": stale }))
        );
    }

    let mut text = String::new();
    let mut warnings = Vec::new();
    for item in items {
        if !text.is_empty() {
            text.push('\n');
        }
        text.push_str(&Entry::new(item, format).finish(&mut warnings));
    }
    Ok(Rendered {
        count: items.len(),
        text,
        warnings,
    })
}

struct Entry<'a> {
    item: &'a Item,
    format: Format,
    fields: Vec<(&'static str, String)>,
    /// Information the target format cannot hold.
    lost: Vec<String>,
    /// Non-ASCII characters without a BibTeX command.
    passed_through: BTreeSet<char>,
}

impl<'a> Entry<'a> {
    fn new(item: &'a Item, format: Format) -> Self {
        Self {
            item,
            format,
            fields: Vec::new(),
            lost: Vec::new(),
            passed_through: BTreeSet::new(),
        }
    }

    fn finish(mut self, warnings: &mut Vec<Warning>) -> String {
        let biblatex = self.format == Format::Biblatex;
        let item = self.item;

        if biblatex && !item.aliases.is_empty() {
            self.braced("ids", &item.aliases.join(","));
        }
        self.names("author", Role::Author);
        self.names("editor", Role::Editor);
        if biblatex {
            self.names("translator", Role::Translator);
        } else if item.with_role(Role::Translator).next().is_some() {
            self.lost.push("translator".into());
        }
        self.text(Some("title"), TextField::Title);
        self.text(self.container_field(), TextField::ContainerTitle);
        self.date();
        self.text(Some(self.publisher_field()), TextField::Publisher);
        self.text(Some("volume"), TextField::Volume);
        self.text(Some("number"), TextField::Issue);
        self.text(Some("pages"), TextField::Pages);
        self.text(Some("edition"), TextField::Edition);
        self.language();
        self.identifiers();
        if let Some(url) = item.text(TextField::Url) {
            // Verbatim field: encode only what would break the entry.
            let url = url
                .replace('{', "%7B")
                .replace('}', "%7D")
                .replace('\\', "%5C");
            self.braced("url", &url.replace(' ', "%20"));
        }
        self.text(Some("abstract"), TextField::Abstract);
        let entry_type = self.entry_type_and_extra();
        if !item.corrections.is_empty() {
            if biblatex {
                let keys = item
                    .corrections
                    .iter()
                    .map(|c| c.key.as_str())
                    .collect::<Vec<_>>();
                self.braced("related", &keys.join(","));
                self.braced("relatedtype", "erratum");
            } else {
                for correction in &item.corrections {
                    warnings.push(Warning::new(
                        "correction_not_linked",
                        format!(
                            "BibTeX cannot link {} to its correction {}. Cite both keys.",
                            item.key, correction.key
                        ),
                        &correction.id,
                    ));
                }
            }
        }

        self.report(warnings);
        let mut text = format!("@{entry_type}{{{},\n", item.key);
        for (name, value) in &self.fields {
            text.push_str(&format!("  {name} = {value},\n"));
        }
        text.push_str("}\n");
        text
    }

    fn report(&self, warnings: &mut Vec<Warning>) {
        let item = self.item;
        if !self.lost.is_empty() {
            let message = format!("{}: not exported: {}", item.key, self.lost.join(", "));
            warnings.push(Warning::new("field_not_exported", message, &item.id));
        }
        if !self.passed_through.is_empty() {
            let characters: Vec<String> = self.passed_through.iter().map(char::to_string).collect();
            let message = format!(
                "{}: no BibTeX command for {}; written as UTF-8",
                item.key,
                characters.join(" ")
            );
            warnings.push(Warning::new("unicode_in_bibtex", message, &item.id));
        }
        if self.format == Format::Bibtex && !item.aliases.is_empty() {
            let message = format!(
                "BibTeX has no key aliases; update citations: {} -> {}",
                item.aliases.join(", "),
                item.key
            );
            warnings.push(Warning::new("aliases_not_exported", message, &item.id));
        }
    }

    fn braced(&mut self, name: &'static str, value: &str) {
        self.fields.push((name, format!("{{{value}}}")));
    }

    fn escape(&mut self, text: &str) -> String {
        escape(text, self.format, &mut self.passed_through)
    }

    /// Write a text field, or record it as lost when the entry type has no place for it.
    fn text(&mut self, name: Option<&'static str>, field: TextField) {
        let item = self.item;
        let Some(value) = item.text(field) else {
            return;
        };
        let Some(name) = name else {
            self.lost.push(field.as_str().into());
            return;
        };
        let latex = match item.overrides.get(&field) {
            Some(value) => value.latex.clone(),
            None if field == TextField::Pages => self.escape(&page_range(value)),
            None if field == TextField::Edition && self.format == Format::Bibtex => {
                self.escape(ordinal(value))
            }
            None => self.escape(value),
        };
        self.braced(name, &latex);
    }

    fn container_field(&self) -> Option<&'static str> {
        match (self.item.item_type, self.format) {
            (ItemType::JournalArticle, Format::Biblatex) => Some("journaltitle"),
            (ItemType::JournalArticle, _) => Some("journal"),
            (ItemType::ConferencePaper | ItemType::Chapter, _) => Some("booktitle"),
            (ItemType::Preprint, Format::Biblatex) => Some("organization"),
            (ItemType::Preprint, _) => Some("howpublished"),
            (ItemType::Book | ItemType::Thesis, _) => None,
        }
    }

    fn publisher_field(&self) -> &'static str {
        match (self.item.item_type, self.format) {
            (ItemType::Thesis, Format::Biblatex) => "institution",
            (ItemType::Thesis, _) => "school",
            _ => "publisher",
        }
    }

    fn names(&mut self, name: &'static str, role: Role) {
        let item = self.item;
        let names: Vec<String> = item
            .with_role(role)
            .map(|person| format_name(person, |text| self.escape(text)))
            .collect();
        if !names.is_empty() {
            self.braced(name, &names.join(" and "));
        }
    }

    fn date(&mut self) {
        let Some(issued) = &self.item.issued else {
            return;
        };
        if self.format == Format::Biblatex {
            self.braced("date", issued);
            return;
        }
        // Stored dates were validated on input.
        let Ok(date) = parse_date(issued) else { return };
        self.braced("year", &format!("{:04}", date.year));
        if let Some(month) = date.month {
            const MONTHS: [&str; 12] = [
                "jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec",
            ];
            // An unbraced macro that every standard style defines.
            self.fields
                .push(("month", MONTHS[usize::from(month) - 1].into()));
        }
        if date.day.is_some() {
            self.lost.push("day of publication".into());
        }
    }

    fn language(&mut self) {
        let Some(language) = self.item.text(TextField::Language) else {
            return;
        };
        if self.format == Format::Bibtex {
            self.text(Some("language"), TextField::Language);
            return;
        }
        let babel = match language.to_lowercase().as_str() {
            "en" | "eng" | "english" => "english",
            "en-us" | "american" => "american",
            "en-gb" | "british" => "british",
            "de" | "deu" | "german" => "german",
            "fr" | "fra" | "french" => "french",
            "es" | "spa" | "spanish" => "spanish",
            "it" | "ita" | "italian" => "italian",
            "pt" | "por" | "portuguese" => "portuguese",
            "nl" | "nld" | "dutch" => "dutch",
            "pl" | "pol" | "polish" => "polish",
            "cs" | "ces" | "czech" => "czech",
            "ru" | "rus" | "russian" => "russian",
            "sv" | "swe" | "swedish" => "swedish",
            "da" | "dan" | "danish" => "danish",
            _ => {
                self.lost.push(format!("language '{language}'"));
                return;
            }
        };
        self.braced("langid", babel);
    }

    fn identifiers(&mut self) {
        let biblatex = self.format == Format::Biblatex;
        let item = self.item;
        // Sorted by scheme, so an arXiv ID claims `eprint` before a PMID.
        for identifier in &item.identifiers {
            let (name, value) = match identifier.scheme {
                Scheme::Arxiv => ("eprint", bare_arxiv(&identifier.value)),
                Scheme::Doi => ("doi", bare_doi(&identifier.value)),
                Scheme::Isbn => ("isbn", identifier.value.as_str()),
                Scheme::Pmid if biblatex => ("eprint", identifier.normalized.as_str()),
                Scheme::Pmid => ("pmid", identifier.normalized.as_str()),
            };
            if self.fields.iter().any(|(used, _)| *used == name) {
                self.lost
                    .push(format!("{} {value}", identifier.scheme.as_str()));
                continue;
            }
            self.braced(name, value);
            match (identifier.scheme, self.format) {
                (Scheme::Arxiv, Format::Biblatex) => self.braced("eprinttype", "arxiv"),
                (Scheme::Arxiv, Format::Bibtex) => self.braced("archiveprefix", "arXiv"),
                (Scheme::Pmid, Format::Biblatex) => self.braced("eprinttype", "pubmed"),
                _ => {}
            }
        }
    }

    /// Only known bibliographic entries of `extra` are exported. Anything else may be private.
    fn entry_type_and_extra(&mut self) -> &'static str {
        let biblatex = self.format == Format::Biblatex;
        let item = self.item;
        let mut thesis_type = None;
        for (name, value) in &item.extra {
            let value = match value {
                Value::String(text) => text.clone(),
                Value::Number(number) => number.to_string(),
                _ => {
                    self.lost.push(format!("extra.{name}"));
                    continue;
                }
            };
            let field = match name.as_str() {
                "series" => "series",
                "note" => "note",
                "location" if biblatex => "location",
                "location" => "address",
                "thesis_type" if item.item_type == ItemType::Thesis => {
                    thesis_type = Some(value);
                    continue;
                }
                _ => {
                    self.lost.push(format!("extra.{name}"));
                    continue;
                }
            };
            let value = self.escape(&value);
            self.braced(field, &value);
        }
        match (item.item_type, self.format) {
            (ItemType::JournalArticle, _) => "article",
            (ItemType::ConferencePaper, _) => "inproceedings",
            (ItemType::Book, _) => "book",
            (ItemType::Chapter, _) => "incollection",
            (ItemType::Preprint, Format::Biblatex) => "online",
            (ItemType::Preprint, _) => "misc",
            (ItemType::Thesis, Format::Biblatex) => {
                match thesis_type.as_deref() {
                    Some("phd") => self.braced("type", "phdthesis"),
                    Some("masters") => self.braced("type", "mathesis"),
                    Some(other) => {
                        let other = self.escape(other);
                        self.braced("type", &other);
                    }
                    None => {}
                }
                "thesis"
            }
            (ItemType::Thesis, _) => match thesis_type.as_deref() {
                Some("phd") => "phdthesis",
                Some("masters") => "mastersthesis",
                other => {
                    // Without `type`, standard styles would print "PhD thesis".
                    let other = self.escape(other.unwrap_or("Thesis"));
                    self.braced("type", &other);
                    "phdthesis"
                }
            },
        }
    }
}

/// `von Last, Suffix, Given`, with braces wherever BibTeX would split the name differently.
fn format_name(person: &Contributor, mut escape: impl FnMut(&str) -> String) -> String {
    if let Some(literal) = &person.literal {
        return format!("{{{}}}", escape(literal));
    }
    let splits = |text: &str| {
        text.contains(',')
            || text
                .split_whitespace()
                .any(|word| word.eq_ignore_ascii_case("and"))
    };
    let family = person.family.as_deref().unwrap_or_default();
    let mut last = escape(family);
    let alone = person.given.is_none() && person.suffix.is_none();
    // A lowercase word would be taken for a particle, and without a comma the first of several
    // words would be taken for a given name.
    let ambiguous = splits(family)
        || family
            .split_whitespace()
            .any(|word| word.starts_with(char::is_lowercase))
        || (alone && family.contains(' '));
    if ambiguous {
        last = format!("{{{last}}}");
    }
    if let Some(particle) = &person.particle {
        let elided = particle.ends_with(['\'', '’', '-']);
        let separator = if elided { "" } else { " " };
        last = format!("{}{separator}{last}", escape(particle));
    }
    let mut optional = |part: &Option<String>| {
        part.as_deref().map(|part| {
            let text = escape(part);
            if splits(part) {
                format!("{{{text}}}")
            } else {
                text
            }
        })
    };
    match (optional(&person.suffix), optional(&person.given)) {
        (None, None) => last,
        (None, Some(given)) => format!("{last}, {given}"),
        (Some(suffix), Some(given)) => format!("{last}, {suffix}, {given}"),
        // BibTeX has no form for a suffix without a given name.
        (Some(suffix), None) => format!("{{{last}, {suffix}}}"),
    }
}

fn page_range(pages: &str) -> String {
    pages
        .replace(['–', '—'], "-")
        .replace("--", "-")
        .replace('-', "--")
}

/// Standard BibTeX styles print the edition as given, as in "Second edition".
fn ordinal(edition: &str) -> &str {
    match edition {
        "1" => "First",
        "2" => "Second",
        "3" => "Third",
        "4" => "Fourth",
        "5" => "Fifth",
        "6" => "Sixth",
        "7" => "Seventh",
        "8" => "Eighth",
        "9" => "Ninth",
        "10" => "Tenth",
        other => other,
    }
}

/// Turn Unicode text into LaTeX. BibLaTeX keeps accented letters because Biber reads UTF-8.
fn escape(text: &str, format: Format, passed_through: &mut BTreeSet<char>) -> String {
    let chars: Vec<char> = text.nfc().collect();
    let mut result = String::with_capacity(text.len());
    for (index, &c) in chars.iter().enumerate() {
        let ascii = match c {
            '\\' => "\\textbackslash{}",
            '{' => "\\textbraceleft{}",
            '}' => "\\textbraceright{}",
            '~' => "\\textasciitilde{}",
            '^' => "\\textasciicircum{}",
            '$' => "\\$",
            '&' => "\\&",
            '%' => "\\%",
            '#' => "\\#",
            '_' => "\\_",
            '\u{a0}' => "~",
            _ if c.is_whitespace() => " ",
            _ => "",
        };
        if !ascii.is_empty() {
            result.push_str(ascii);
            continue;
        }
        if c.is_ascii() {
            result.push(c);
            continue;
        }
        // A lone Greek letter is a symbol; Greek words stay text.
        let in_greek_word = is_greek(c)
            && [index.checked_sub(1), Some(index + 1)]
                .into_iter()
                .flatten()
                .filter_map(|neighbor| chars.get(neighbor))
                .any(|neighbor| is_greek(*neighbor));
        if let Some(command) = math_command(c).filter(|_| !in_greek_word) {
            // Braces also stop BibTeX styles from lowercasing \Delta to \delta.
            result.push_str(&format!("{{${command}$}}"));
        } else if format == Format::Biblatex {
            result.push(c);
        } else if let Some(command) = bibtex_command(c) {
            result.push_str(&command);
        } else {
            passed_through.insert(c);
            result.push(c);
        }
    }
    result
}

fn is_greek(c: char) -> bool {
    matches!(c, '\u{370}'..='\u{3ff}' | '\u{1f00}'..='\u{1fff}')
}

fn math_command(c: char) -> Option<&'static str> {
    Some(match c {
        'α' => "\\alpha",
        'β' => "\\beta",
        'γ' => "\\gamma",
        'δ' => "\\delta",
        'ε' => "\\varepsilon",
        'ζ' => "\\zeta",
        'η' => "\\eta",
        'θ' => "\\theta",
        'ι' => "\\iota",
        'κ' => "\\kappa",
        'λ' => "\\lambda",
        'μ' => "\\mu",
        'ν' => "\\nu",
        'ξ' => "\\xi",
        'π' => "\\pi",
        'ρ' => "\\rho",
        'σ' => "\\sigma",
        'τ' => "\\tau",
        'υ' => "\\upsilon",
        'φ' => "\\varphi",
        'χ' => "\\chi",
        'ψ' => "\\psi",
        'ω' => "\\omega",
        'Γ' => "\\Gamma",
        'Δ' => "\\Delta",
        'Θ' => "\\Theta",
        'Λ' => "\\Lambda",
        'Ξ' => "\\Xi",
        'Π' => "\\Pi",
        'Σ' => "\\Sigma",
        'Φ' => "\\Phi",
        'Ψ' => "\\Psi",
        'Ω' => "\\Omega",
        '∞' => "\\infty",
        '∈' => "\\in",
        '∉' => "\\notin",
        '⊂' => "\\subset",
        '⊆' => "\\subseteq",
        '∪' => "\\cup",
        '∩' => "\\cap",
        '→' => "\\to",
        '←' => "\\leftarrow",
        '↔' => "\\leftrightarrow",
        '↦' => "\\mapsto",
        '⇒' => "\\Rightarrow",
        '⇔' => "\\Leftrightarrow",
        '≤' => "\\leq",
        '≥' => "\\geq",
        '≠' => "\\neq",
        '≈' => "\\approx",
        '≃' => "\\simeq",
        '≅' => "\\cong",
        '≡' => "\\equiv",
        '×' => "\\times",
        '⊗' => "\\otimes",
        '⊕' => "\\oplus",
        '∘' => "\\circ",
        '±' => "\\pm",
        '−' => "-",
        '∀' => "\\forall",
        '∃' => "\\exists",
        '∂' => "\\partial",
        '∇' => "\\nabla",
        '∑' => "\\sum",
        '∏' => "\\prod",
        '∫' => "\\int",
        _ => return None,
    })
}

/// Commands classic BibTeX styles sort and abbreviate correctly, such as `{\"{o}}`.
fn bibtex_command(c: char) -> Option<String> {
    let simple = match c {
        'ß' => "{\\ss}",
        'æ' => "{\\ae}",
        'Æ' => "{\\AE}",
        'œ' => "{\\oe}",
        'Œ' => "{\\OE}",
        'ø' => "{\\o}",
        'Ø' => "{\\O}",
        'ł' => "{\\l}",
        'Ł' => "{\\L}",
        'ı' => "{\\i}",
        '‘' => "`",
        '’' => "'",
        '“' => "``",
        '”' => "''",
        '–' => "--",
        '—' => "---",
        '…' => "\\ldots{}",
        _ => "",
    };
    if !simple.is_empty() {
        return Some(simple.into());
    }
    let parts: Vec<char> = std::iter::once(c).nfd().collect();
    let [base, mark] = parts[..] else { return None };
    let accent = match mark {
        '\u{300}' => '`',
        '\u{301}' => '\'',
        '\u{302}' => '^',
        '\u{303}' => '~',
        '\u{304}' => '=',
        '\u{306}' => 'u',
        '\u{307}' => '.',
        '\u{308}' => '"',
        '\u{30a}' => 'r',
        '\u{30b}' => 'H',
        '\u{30c}' => 'v',
        '\u{323}' => 'd',
        '\u{327}' => 'c',
        '\u{328}' => 'k',
        '\u{331}' => 'b',
        _ => return None,
    };
    base.is_ascii_alphabetic()
        .then(|| format!("{{\\{accent}{{{base}}}}}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn latex(text: &str, format: Format) -> String {
        escape(text, format, &mut BTreeSet::new())
    }

    fn name(json: &str) -> String {
        let person: Contributor = serde_json::from_str(json).unwrap();
        format_name(&person, |text| latex(text, Format::Biblatex))
    }

    #[test]
    fn special_characters_are_escaped_once() {
        let text = "50% of $x_1 & {y}\\z #~^";
        let expected = r"50\% of \$x\_1 \& \textbraceleft{}y\textbraceright{}\textbackslash{}z \#\textasciitilde{}\textasciicircum{}";
        assert_eq!(latex(text, Format::Biblatex), expected);
        assert_eq!(latex(text, Format::Bibtex), expected);
    }

    #[test]
    fn accents_and_symbols() {
        assert_eq!(latex("Gödel Łoś ß", Format::Biblatex), "Gödel Łoś ß");
        assert_eq!(
            latex("Gödel Łoś ß", Format::Bibtex),
            r#"G{\"{o}}del {\L}o{\'{s}} {\ss}"#
        );
        assert_eq!(latex("∞-Δ", Format::Biblatex), r"{$\infty$}-{$\Delta$}");
        assert_eq!(latex("λόγος", Format::Biblatex), "λόγος");
        let mut raw = BTreeSet::new();
        assert_eq!(escape("圏", Format::Bibtex, &mut raw), "圏");
        assert!(raw.contains(&'圏'));
    }

    #[test]
    fn names_survive_bibtex_parsing() {
        let cases = [
            (
                r#"{"given":"Laurens","particle":"van der","family":"Maaten"}"#,
                "van der Maaten, Laurens",
            ),
            (
                r#"{"given":"Jean","particle":"d'","family":"Alembert"}"#,
                "d'Alembert, Jean",
            ),
            (
                r#"{"given":"Martin","family":"King","suffix":"Jr."}"#,
                "King, Jr., Martin",
            ),
            (r#"{"family":"King","suffix":"Jr."}"#, "{King, Jr.}"),
            (
                r#"{"given":"José","family":"Ortega y Gasset"}"#,
                "{Ortega y Gasset}, José",
            ),
            (r#"{"family":"Mac Lane"}"#, "{Mac Lane}"),
            (r#"{"family":"Plato"}"#, "Plato"),
            (r#"{"literal":"Barnes and Noble"}"#, "{Barnes and Noble}"),
        ];
        for (json, expected) in cases {
            assert_eq!(name(json), expected);
        }
    }

    #[test]
    fn page_ranges_use_en_dashes() {
        assert_eq!(page_range("173–198"), "173--198");
        assert_eq!(page_range("1-3, 5--7"), "1--3, 5--7");
        assert_eq!(page_range("e12"), "e12");
    }
}
