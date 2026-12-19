//! Online metadata lookup: CSL-JSON from DOI.org and Atom from the arXiv API.

mod arxiv;
mod doi;
mod http;

use crate::error::{Error, Kind, Result};
use crate::model::{Identifier, Patch, Scheme, bare_arxiv, bare_doi};

/// Recognize a DOI or arXiv ID, on its own, with a prefix, or in a common URL. The returned
/// `value` is the bare identifier; an arXiv ID keeps any requested version.
pub fn identify(input: &str) -> Result<Identifier> {
    let text = input.trim().trim_matches(['<', '>', '"']).trim();
    recognize(text)
        .ok_or_else(|| Error::invalid(format!("'{text}' is not a recognized DOI or arXiv ID")))
}

/// Fetch one record. This blocks, for over a minute if the provider keeps timing out, so call it
/// off the input loop and without holding the library lock.
pub fn lookup(id: &Identifier) -> Result<Patch> {
    let id = Identifier::new(id.scheme, &id.value)?;
    match id.scheme {
        Scheme::Doi => doi::lookup(&id),
        Scheme::Arxiv => arxiv::lookup(&id),
        Scheme::Isbn | Scheme::Pmid => Err(Error::invalid(format!(
            "lookup by {} is not supported; use a DOI or arXiv ID",
            id.scheme.as_str()
        ))),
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
    if ["doi.org/", "dx.doi.org/", "arxiv.org/", "www.arxiv.org/"]
        .iter()
        .any(|host| lower.starts_with(host))
    {
        return from_url(text);
    }
    // Punctuation picked up when copying from a sentence.
    let text = text.trim_end_matches(['.', ',', ';']);
    doi_identifier(text).or_else(|| arxiv_identifier(text))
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
        ] {
            assert!(identify(bad).is_err(), "{bad}");
        }
        let isbn = Identifier::new(Scheme::Isbn, "9780306406157").unwrap();
        assert_eq!(lookup(&isbn).unwrap_err().code, "invalid_input");
    }
}
