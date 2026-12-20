//! Online metadata lookup: CSL-JSON from DOI.org, Atom from the arXiv API, JSON from Open Library
//! for ISBNs and XML from PubMed.

mod arxiv;
mod doi;
mod http;
mod isbn;
mod pmid;

use crate::bib_import::{date_string, names};
use crate::error::{Error, Kind, Result};
use crate::model::{
    Contributor, Identifier, Patch, Role, Scheme, bare_arxiv, bare_doi, parse_date,
};

/// Recognize a DOI, arXiv ID, ISBN or PMID, on its own, with a prefix, or in a common URL. The
/// returned `value` is the bare identifier; an arXiv ID keeps any requested version. Digits alone
/// are only taken for a PMID when there are seven or eight of them.
pub fn identify(input: &str) -> Result<Identifier> {
    let text = input.trim().trim_matches(['<', '>', '"']).trim();
    recognize(text).ok_or_else(|| {
        Error::invalid(format!(
            "'{text}' is not a recognized DOI, arXiv ID, ISBN or PMID"
        ))
    })
}

/// Fetch one record. This blocks, for over a minute if the provider keeps timing out, so call it
/// off the input loop and without holding the library lock.
pub fn lookup(id: &Identifier) -> Result<Patch> {
    let id = Identifier::new(id.scheme, &id.value)?;
    match id.scheme {
        Scheme::Doi => doi::lookup(&id),
        Scheme::Arxiv => arxiv::lookup(&id),
        Scheme::Isbn => isbn::lookup(&id),
        Scheme::Pmid => pmid::lookup(&id),
    }
}

fn recognize(text: &str) -> Option<Identifier> {
    let lower = text.to_ascii_lowercase();
    if let Some(rest) = ["https://", "http://"]
        .iter()
        .find_map(|prefix| lower.starts_with(prefix).then(|| &text[prefix.len()..]))
    {
        return from_url(rest);
    }
    if [
        "doi.org/",
        "dx.doi.org/",
        "arxiv.org/",
        "www.arxiv.org/",
        "pubmed.ncbi.nlm.nih.gov/",
        "pubmed.gov/",
        "www.ncbi.nlm.nih.gov/pubmed/",
    ]
    .iter()
    .any(|host| lower.starts_with(host))
    {
        return from_url(text);
    }
    // Punctuation picked up when copying from a sentence.
    let text = text.trim_end_matches(['.', ',', ';']);
    if let Some(isbn) = after_label(text, &["isbn-13", "isbn-10", "isbn13", "isbn10", "isbn"]) {
        return isbn_identifier(isbn);
    }
    if let Some(pmid) = after_label(text, &["pmid", "pubmed"]) {
        return pmid_identifier(pmid);
    }
    doi_identifier(text)
        .or_else(|| arxiv_identifier(text))
        .or_else(|| isbn_identifier(text))
        .or_else(|| {
            // Shorter numbers could be anything, such as a year, and need a prefix.
            ((7..=8).contains(&text.len()) && !text.starts_with('0'))
                .then(|| pmid_identifier(text))?
        })
}

/// What follows one of these labels, in any case, and a colon or space.
fn after_label<'a>(text: &'a str, labels: &[&str]) -> Option<&'a str> {
    let separator = |c: char| c == ':' || c.is_whitespace();
    labels.iter().find_map(|label| {
        let head = text.get(..label.len())?;
        let rest = &text[label.len()..];
        (head.eq_ignore_ascii_case(label) && rest.starts_with(separator))
            .then(|| rest.trim_start_matches(separator))
    })
}

/// `url` starts at the host.
fn from_url(url: &str) -> Option<Identifier> {
    let (host, path) = url.split_once('/')?;
    let host = host.to_ascii_lowercase();
    let path = path.split(['?', '#']).next()?;
    let path = percent_decode(path)?;
    match host.strip_prefix("www.").unwrap_or(&host) {
        "doi.org" | "dx.doi.org" => doi_identifier(&path),
        "arxiv.org" | "export.arxiv.org" => {
            let (kind, id) = path.split_once('/')?;
            matches!(kind, "abs" | "pdf" | "html" | "format" | "e-print")
                .then(|| arxiv_identifier(id.trim_end_matches('/')))?
        }
        "pubmed.ncbi.nlm.nih.gov" | "pubmed.gov" => pmid_identifier(path.trim_end_matches('/')),
        "ncbi.nlm.nih.gov" if path.starts_with("pubmed/") => {
            pmid_identifier(path["pubmed/".len()..].trim_end_matches('/'))
        }
        // Publisher pages such as dl.acm.org/doi/abs/10.1145/1.2
        _ => {
            let (_, rest) = path.split_once("doi/")?;
            let doi = &rest[rest.find("10.")?..];
            let doi = ["/full", "/abstract", "/pdf", "/epdf"]
                .iter()
                .find_map(|suffix| doi.strip_suffix(suffix))
                .unwrap_or(doi);
            doi_identifier(doi.trim_end_matches('/'))
        }
    }
}

/// arXiv registers `10.48550/arXiv.<id>` for its own papers, so these become arXiv IDs.
fn doi_identifier(text: &str) -> Option<Identifier> {
    const ARXIV: &str = "10.48550/arxiv.";
    let doi = bare_doi(text);
    if doi
        .get(..ARXIV.len())
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case(ARXIV))
        && let Some(id) = arxiv_identifier(&doi[ARXIV.len()..])
    {
        return Some(id);
    }
    Identifier::new(Scheme::Doi, doi).ok()
}

fn arxiv_identifier(text: &str) -> Option<Identifier> {
    Identifier::new(Scheme::Arxiv, bare_arxiv(text)).ok()
}

/// Other 13-digit product codes share the check digit but not the prefix.
fn isbn_identifier(text: &str) -> Option<Identifier> {
    Identifier::new(Scheme::Isbn, text)
        .ok()
        .filter(|id| id.normalized.starts_with("978") || id.normalized.starts_with("979"))
}

fn pmid_identifier(text: &str) -> Option<Identifier> {
    Identifier::new(Scheme::Pmid, text)
        .ok()
        .filter(|id| id.normalized.len() <= 8)
}

/// The date in text such as `March 5, 2009`, `c1987` or `1998 Nov-Dec`. Parts that are missing,
/// ambiguous or a range are left out, and a range of years keeps the first.
fn loose_date(text: &str) -> Option<String> {
    let text = text.trim();
    if parse_date(text).is_ok() {
        return Some(text.to_string());
    }
    let words: Vec<&str> = text
        .split(|c: char| !c.is_alphanumeric())
        .filter(|word| !word.is_empty())
        .collect();
    let year = words.iter().find_map(|word| {
        let digits = word.trim_start_matches(['c', 'C']);
        (digits.len() == 4).then(|| digits.parse::<i64>().ok())?
    })?;
    let only = |values: Vec<i64>| match values[..] {
        [value] => Some(value),
        _ => None,
    };
    let month = only(words.iter().filter_map(|word| month_number(word)).collect());
    let day = only(
        words
            .iter()
            .filter(|word| word.len() <= 2)
            .filter_map(|word| word.parse().ok())
            .collect(),
    );
    date_string(year, month, day)
}

/// The month an English name or abbreviation stands for.
fn month_number(name: &str) -> Option<i64> {
    const MONTHS: [&str; 12] = [
        "jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec",
    ];
    let start = name.get(..3)?;
    let index = MONTHS
        .iter()
        .position(|month| start.eq_ignore_ascii_case(month))?;
    Some(index as i64 + 1)
}

/// A contributor whose name is still to be filled in.
fn unnamed(role: Role) -> Contributor {
    Contributor {
        role,
        given: None,
        family: None,
        particle: None,
        suffix: None,
        literal: None,
    }
}

/// A contributor with a last name that may start with particles, as in `van der Maaten`.
fn with_last_name(last: String, role: Role) -> Contributor {
    let split = if last.starts_with(char::is_lowercase) {
        names::natural(&last.split(' ').collect::<Vec<_>>(), role)
    } else {
        None
    };
    split.unwrap_or_else(|| Contributor {
        family: Some(last),
        ..unnamed(role)
    })
}

fn percent_decode(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    let mut result = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        let code = (bytes[index] == b'%')
            .then(|| text.get(index + 1..index + 3))
            .flatten()
            .filter(|digits| digits.bytes().all(|byte| byte.is_ascii_hexdigit()))
            .and_then(|digits| u8::from_str_radix(digits, 16).ok());
        result.push(code.unwrap_or(bytes[index]));
        index += if code.is_some() { 3 } else { 1 };
    }
    String::from_utf8(result).ok()
}

fn not_found(id: &Identifier, provider: &str) -> Error {
    Error::new(
        Kind::NotFound,
        "identifier_not_found",
        format!(
            "{provider} has no metadata for {} {}",
            id.scheme.as_str(),
            id.value
        ),
    )
}

fn invalid_response(provider: &str, reason: impl std::fmt::Display) -> Error {
    Error::new(
        Kind::Failure,
        "invalid_response",
        format!("unexpected response from {provider}: {reason}"),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn common_forms_are_identified() {
        for (input, scheme, value, normalized) in [
            (
                " 10.1038/Nature14539. ",
                Scheme::Doi,
                "10.1038/Nature14539",
                "10.1038/nature14539",
            ),
            (
                "doi:10.1000/a(b)c",
                Scheme::Doi,
                "10.1000/a(b)c",
                "10.1000/a(b)c",
            ),
            (
                "https://doi.org/10.1002/%28SICI%291?x=1#y",
                Scheme::Doi,
                "10.1002/(SICI)1",
                "10.1002/(sici)1",
            ),
            (
                "dx.doi.org/10.1000/x",
                Scheme::Doi,
                "10.1000/x",
                "10.1000/x",
            ),
            (
                "https://dl.acm.org/doi/abs/10.1145/1.2",
                Scheme::Doi,
                "10.1145/1.2",
                "10.1145/1.2",
            ),
            (
                "arXiv:1706.03762v5",
                Scheme::Arxiv,
                "1706.03762v5",
                "1706.03762",
            ),
            (
                "http://www.arxiv.org/pdf/1706.03762v5.pdf",
                Scheme::Arxiv,
                "1706.03762v5",
                "1706.03762",
            ),
            (
                "https://arxiv.org/html/1706.03762",
                Scheme::Arxiv,
                "1706.03762",
                "1706.03762",
            ),
            (
                "https://arxiv.org/abs/math.CT/0608040",
                Scheme::Arxiv,
                "math.CT/0608040",
                "math/0608040",
            ),
            (
                "10.48550/arXiv.1706.03762",
                Scheme::Arxiv,
                "1706.03762",
                "1706.03762",
            ),
            (
                "ISBN-13: 978-0-306-40615-7.",
                Scheme::Isbn,
                "978-0-306-40615-7",
                "9780306406157",
            ),
            (
                "isbn 0-306-40615-2",
                Scheme::Isbn,
                "0-306-40615-2",
                "9780306406157",
            ),
            (
                "9780306406157",
                Scheme::Isbn,
                "9780306406157",
                "9780306406157",
            ),
            ("080442957X", Scheme::Isbn, "080442957X", "9780804429573"),
            ("PMID: 26017442", Scheme::Pmid, "26017442", "26017442"),
            ("pmid:123", Scheme::Pmid, "123", "123"),
            ("26017442", Scheme::Pmid, "26017442", "26017442"),
            (
                "https://pubmed.ncbi.nlm.nih.gov/26017442/?from=x",
                Scheme::Pmid,
                "26017442",
                "26017442",
            ),
            (
                "https://www.ncbi.nlm.nih.gov/pubmed/26017442",
                Scheme::Pmid,
                "26017442",
                "26017442",
            ),
            (
                "pubmed.ncbi.nlm.nih.gov/26017442",
                Scheme::Pmid,
                "26017442",
                "26017442",
            ),
        ] {
            let id = identify(input).unwrap();
            assert_eq!(
                (id.scheme, id.value.as_str(), id.normalized.as_str()),
                (scheme, value, normalized),
                "{input}"
            );
            // Saving a record normalizes the value again.
            assert_eq!(Identifier::new(id.scheme, &id.value).unwrap(), id);
        }
    }

    #[test]
    fn other_input_is_rejected() {
        for bad in [
            "",
            "hello",
            "10.1000",
            "https://example.org/",
            "https://arxiv.org/list/math.CT/recent",
            "https://doi.org/%ff",
            "10.1000/a b",
            "é",
            // Bad check digits, with and without a prefix.
            "9780306406158",
            "ISBN 0-306-40615-3",
            "0-306-40615-3",
            // A product code, a year, other short or long numbers and an ISSN.
            "4006381333931",
            "2019",
            "123456",
            "0123456",
            "123456789",
            "1476-4687",
            "isbn",
            "PMID: abc",
            "PMC1234567",
            "https://pubmed.ncbi.nlm.nih.gov/?term=26017442",
        ] {
            assert!(identify(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn loose_dates_keep_only_what_is_certain() {
        for (text, expected) in [
            ("March 5, 2009", Some("2009-03-05")),
            ("5 Sept. 2009", Some("2009-09-05")),
            ("Jan 1994", Some("1994-01")),
            ("2004-10", Some("2004-10")),
            ("c1987", Some("1987")),
            ("05/06/2001", Some("2001")),
            ("1998 Nov-Dec", Some("1998")),
            ("1998 Dec-1999 Jan", Some("1998")),
            ("1998 Dec 15-31", Some("1998-12")),
            ("2000 Spring", Some("2000")),
            ("n.d.", None),
        ] {
            assert_eq!(loose_date(text).as_deref(), expected, "{text}");
        }
    }
}
