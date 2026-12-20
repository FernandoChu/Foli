//! Checks a downloaded file with Poppler's `pdfinfo` and compares the identifiers in its metadata
//! with the requested publication.

use std::fs::File;
use std::io::{self, Read};
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use roxmltree::Document;
use serde_json::Value;

use super::{Request, Stop};
use crate::model::{Scheme, bare_arxiv, normalize_identifier};

/// For each of the three runs.
const TIMEOUT: Duration = Duration::from_secs(20);
const MAX_OUTPUT: u64 = 1024 * 1024;

/// What `pdfinfo` prints.
#[derive(Default)]
pub(super) struct Report {
    /// Standard fields and the page count.
    pub info: String,
    /// Other fields, where many publishers put the DOI.
    pub custom: String,
    /// The XMP packet.
    pub xmp: String,
}

pub(super) fn available() -> Result<(), String> {
    Command::new("pdfinfo")
        .arg("-v")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|_| ())
        .map_err(|error| unavailable(&error))
}

fn unavailable(error: &io::Error) -> String {
    if error.kind() == io::ErrorKind::NotFound {
        "pdfinfo is not installed; install Poppler (poppler-utils) to download PDFs".into()
    } else {
        format!("cannot run pdfinfo: {error}")
    }
}

pub(super) fn inspect(
    file: &mut File,
    keep_going: &mut dyn FnMut() -> bool,
) -> Result<Report, Stop> {
    let info = run(None, file, keep_going)?
        .ok_or_else(|| Stop::Failed("the file is not a readable PDF".into()))?;
    Ok(Report {
        info,
        // Old versions of Poppler do not have this option.
        custom: run(Some("-custom"), file, keep_going)?.unwrap_or_default(),
        xmp: run(Some("-meta"), file, keep_going)?.unwrap_or_default(),
    })
}

/// The output, or `None` if `pdfinfo` reports an error.
fn run(
    option: Option<&str>,
    file: &File,
    keep_going: &mut dyn FnMut() -> bool,
) -> Result<Option<String>, Stop> {
    let local = |error: io::Error| Stop::Local(unavailable(&error));
    let mut child = Command::new("pdfinfo")
        .args(["-enc", "UTF-8"])
        .args(option)
        // Opens the file again, from the start, without needing its path.
        .arg("/dev/stdin")
        .stdin(file.try_clone().map_err(local)?)
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(local)?;
    let output = child.stdout.take().map(|stdout| {
        thread::spawn(move || {
            let mut output = Vec::new();
            let _ = stdout.take(MAX_OUTPUT).read_to_end(&mut output);
            output
        })
    });
    let deadline = Instant::now() + TIMEOUT;
    let status = loop {
        let stop = match child.try_wait() {
            Ok(Some(status)) => break status,
            Err(error) => local(error),
            Ok(None) if !keep_going() => Stop::Cancelled,
            Ok(None) if Instant::now() >= deadline => {
                Stop::Failed("checking the PDF took too long".into())
            }
            Ok(None) => {
                thread::sleep(Duration::from_millis(20));
                continue;
            }
        };
        let _ = child.kill();
        let _ = child.wait();
        return Err(stop);
    };
    let output = output
        .and_then(|reader| reader.join().ok())
        .unwrap_or_default();
    Ok(status
        .success()
        .then(|| String::from_utf8_lossy(&output).into_owned()))
}

/// A PDF without identifiers is accepted: many older ones have none.
pub(super) fn verify(report: &Report, request: &Request<'_>) -> Result<(), String> {
    let pages = report
        .info
        .lines()
        .find_map(|line| line.strip_prefix("Pages:")?.trim().parse::<u32>().ok());
    if pages.unwrap_or(0) == 0 {
        return Err("the PDF has no pages".into());
    }
    let texts = identifier_texts(report);
    match (request.arxiv, request.doi) {
        (Some(id), _) => check_arxiv(id, &texts),
        (None, Some(doi)) => check_doi(doi, request.doi_record, &texts),
        (None, None) => Ok(()),
    }
}

/// Lowercase text from the metadata fields that name the document itself.
fn identifier_texts(report: &Report) -> Vec<String> {
    let fields = |text: &str, wanted: fn(&str) -> bool| -> Vec<String> {
        text.lines()
            .filter_map(|line| line.split_once(':'))
            .filter(|(name, _)| wanted(&name.trim().to_lowercase()))
            .map(|(_, value)| value.to_lowercase())
            .collect()
    };
    let mut texts = fields(&report.info, |name| {
        matches!(name, "title" | "subject" | "keywords")
    });
    texts.extend(fields(&report.custom, |name| {
        name.contains("doi") || name == "arxivid"
    }));

    // Malformed XMP is common and says nothing about the rest of the file.
    if let Ok(document) = Document::parse(report.xmp.trim()) {
        let wanted = |name: &str| {
            ["doi", "identifier", "arxivid"]
                .iter()
                .any(|wanted| name.eq_ignore_ascii_case(wanted))
        };
        for node in document.descendants() {
            for attribute in node.attributes().filter(|a| wanted(a.name())) {
                texts.push(attribute.value().to_lowercase());
            }
            if node.is_element() && wanted(node.tag_name().name()) {
                let parts: Vec<&str> = node
                    .descendants()
                    .filter(|child| child.is_text())
                    .filter_map(|child| child.text())
                    .collect();
                texts.push(parts.join(" ").to_lowercase());
            }
        }
    }
    texts
}

fn check_doi(doi: &str, record: Option<&str>, texts: &[String]) -> Result<(), String> {
    // A DOI can be an alias. The record then names the main one.
    let main = record
        .and_then(|record| serde_json::from_str::<Value>(record).ok())
        .and_then(|record| Some(record.get("DOI")?.as_str()?.to_lowercase()));
    let requested = doi.to_lowercase();
    // Going through `dois` shortens unusual DOIs in the same way on both sides.
    let wanted: Vec<&str> = dois(&requested)
        .into_iter()
        .chain(main.as_deref().map(dois).unwrap_or_default())
        .collect();
    let found: Vec<&str> = texts.iter().flat_map(|text| dois(text)).collect();
    if wanted.is_empty() || found.iter().any(|doi| wanted.contains(doi)) {
        return Ok(());
    }
    // Some journals publish the arXiv version of an article.
    match found.iter().find(|doi| !doi.starts_with("10.48550/arxiv.")) {
        Some(other) => Err(mismatch(other)),
        None => Ok(()),
    }
}

/// A DOI in the metadata is ignored, since authors often add that of the published article.
fn check_arxiv(id: &str, texts: &[String]) -> Result<(), String> {
    let Some((wanted, version)) = parse_arxiv(id) else {
        return Ok(());
    };
    let found: Vec<(String, Option<u32>)> = texts.iter().flat_map(|text| arxiv_ids(text)).collect();
    let versions: Vec<Option<u32>> = found
        .iter()
        .filter(|(id, _)| *id == wanted)
        .map(|(_, version)| *version)
        .collect();
    if versions.is_empty() {
        return match found.first() {
            Some((other, _)) => Err(mismatch(&format!("arXiv:{other}"))),
            None => Ok(()),
        };
    }
    match versions
        .into_iter()
        .flatten()
        .find(|found| version.is_some_and(|v| v != *found))
    {
        Some(other) => Err(format!(
            "the PDF is version {other} instead of the requested one"
        )),
        None => Ok(()),
    }
}

fn mismatch(other: &str) -> String {
    format!("the PDF belongs to a different publication, {other}")
}

/// The DOIs in lowercase text, without trailing punctuation.
pub(crate) fn dois(text: &str) -> Vec<&str> {
    let mut found = Vec::new();
    let mut from = 0;
    while let Some(at) = text[from..].find("10.").map(|index| from + index) {
        from = at + 3;
        if text[..at].ends_with(|c: char| c.is_ascii_digit() || c == '.') {
            continue;
        }
        let end = text[at..]
            .find(|c: char| c.is_whitespace() || c.is_control() || "\"<>{}|\\^;".contains(c))
            .map_or(text.len(), |length| at + length);
        let doi = trim_doi(&text[at..end]);
        let valid = doi.split_once('/').is_some_and(|(prefix, suffix)| {
            let registrant = &prefix[3..];
            !suffix.is_empty()
                && registrant.len() >= 4
                && registrant.bytes().all(|b| b.is_ascii_digit() || b == b'.')
        });
        if valid {
            found.push(doi);
            from = end;
        }
    }
    found
}

fn trim_doi(mut doi: &str) -> &str {
    loop {
        let last = doi.chars().next_back();
        let unbalanced =
            |open: char, close: char| doi.matches(close).count() > doi.matches(open).count();
        let extra = match last {
            Some('.' | ',' | ':' | '\'') => true,
            Some(')') => unbalanced('(', ')'),
            Some(']') => unbalanced('[', ']'),
            _ => false,
        };
        if !extra {
            return doi;
        }
        doi = &doi[..doi.len() - 1];
    }
}

/// arXiv IDs in lowercase text, including those in arXiv's own DOIs.
fn arxiv_ids(text: &str) -> Vec<(String, Option<u32>)> {
    let mut found = Vec::new();
    for marker in ["arxiv.org/abs/", "arxiv.org/pdf/", "arxiv:", "arxiv."] {
        for (at, _) in text.match_indices(marker) {
            let rest = text[at + marker.len()..].trim_start();
            let end = rest
                .find(|c: char| !c.is_ascii_alphanumeric() && !"./-".contains(c))
                .unwrap_or(rest.len());
            found.extend(parse_arxiv(rest[..end].trim_end_matches('.')));
        }
    }
    found
}

/// The normalized ID and the version.
fn parse_arxiv(id: &str) -> Option<(String, Option<u32>)> {
    let normalized = normalize_identifier(Scheme::Arxiv, id)?;
    let version = bare_arxiv(id)
        .to_ascii_lowercase()
        .rsplit_once('v')
        .and_then(|(_, version)| version.parse().ok());
    Some((normalized, version))
}

#[cfg(test)]
mod tests {
    use std::io::Write;

    use super::*;

    fn request<'a>(doi: Option<&'a str>, arxiv: Option<&'a str>) -> Request<'a> {
        Request {
            doi,
            arxiv,
            doi_record: None,
            providers: &[],
            scihub_urls: &[],
        }
    }

    fn report(info: &str, custom: &str, xmp: &str) -> Report {
        Report {
            info: format!("{info}\nPages:          12\n"),
            custom: custom.into(),
            xmp: xmp.into(),
        }
    }

    #[test]
    fn dois_are_found_in_text() {
        for (text, expected) in [
            (
                "nature, doi:10.1038/nature14539.",
                &["10.1038/nature14539"][..],
            ),
            ("(https://doi.org/10.1000/a(b)c)", &["10.1000/a(b)c"]),
            ("10.1000/a, 10.1000.10/b", &["10.1000/a", "10.1000.10/b"]),
            ("10.1002/(sici)1<3::aid>3.0.co;2-2", &["10.1002/(sici)1"]),
            ("version 10.2 of 210.1000/x, 10.1000/ and 10.12/x", &[]),
        ] {
            assert_eq!(dois(text), expected, "{text}");
        }
    }

    #[test]
    fn a_doi_must_match_when_present() {
        let wanted = request(Some("10.1000/ABC"), None);
        let xmp = |doi: &str| {
            format!(
                r#"<?xpacket begin="" id="x"?><x:xmpmeta xmlns:x="adobe:ns:meta/"
                xmlns:r="http://www.w3.org/1999/02/22-rdf-syntax-ns#" xmlns:p="urn:p"><r:RDF>
                <r:Description p:title="10.1000/zzz"><p:identifier><r:Bag><r:li>doi:{doi}</r:li>
                </r:Bag></p:identifier></r:Description></r:RDF></x:xmpmeta><?xpacket end="w"?>"#
            )
        };
        for good in [
            report("", "", ""),
            report("Subject:        J. X, doi:10.1000/abc", "", ""),
            report("", "WPS-ARTICLEDOI: 10.1000/abc", ""),
            report("", "", &xmp("10.1000/abc")),
            report("", "", "<broken 10.1000/other"),
            // Not a field that identifies the document.
            report("Creator: 10.1000/other", "note: 10.1000/other", ""),
            report("", "DOI: https://doi.org/10.48550/arXiv.1706.03762", ""),
        ] {
            assert_eq!(verify(&good, &wanted), Ok(()));
        }
        for bad in [
            report("Subject: doi:10.1000/abcd", "", ""),
            report("", "doi: 10.1000/other", ""),
            report("", "", &xmp("10.1000/other")),
        ] {
            let reason = verify(&bad, &wanted).unwrap_err();
            assert!(reason.contains("different publication"), "{reason}");
        }

        let alias = Request {
            doi_record: Some(r#"{"DOI":"10.1000/Main"}"#),
            ..wanted
        };
        let main = report("", "doi: 10.1000/main", "");
        assert_eq!(verify(&main, &alias), Ok(()));
        assert!(verify(&main, &wanted).is_err());
    }

    #[test]
    fn an_arxiv_id_and_version_must_match_when_present() {
        let stamped = report(
            "Subject: doi:10.1000/published",
            "DOI: https://doi.org/10.48550/arXiv.1706.03762\n\
             arXivID: https://arxiv.org/abs/1706.03762v7",
            "",
        );
        let check = |id| verify(&stamped, &request(Some("10.1000/x"), Some(id)));
        assert_eq!(check("1706.03762"), Ok(()));
        assert_eq!(check("1706.03762v7"), Ok(()));
        assert!(check("1706.03762v5").unwrap_err().contains("version 7"));
        assert!(check("1706.00001").unwrap_err().contains("1706.03762"));
        let old = report("Title: arXiv:math.CT/0608040v1  [math.CT]", "", "");
        assert_eq!(verify(&old, &request(None, Some("math/0608040v1"))), Ok(()));
    }

    #[test]
    fn a_pdf_needs_pages() {
        for info in ["", "Pages: 0", "Pages: many"] {
            let report = Report {
                info: info.into(),
                ..Report::default()
            };
            assert!(verify(&report, &request(None, None)).is_err(), "{info}");
        }
    }

    /// A one-page document with a correct cross-reference table.
    fn document(info: &str) -> Vec<u8> {
        let objects = [
            "<< /Type /Catalog /Pages 2 0 R >>",
            "<< /Type /Pages /Kids [3 0 R] /Count 1 >>",
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 200] >>",
            info,
        ];
        let mut text = String::from("%PDF-1.4\n");
        let mut table = String::from("0000000000 65535 f \n");
        for (index, object) in objects.iter().enumerate() {
            table.push_str(&format!("{:010} 00000 n \n", text.len()));
            text.push_str(&format!("{} 0 obj\n{object}\nendobj\n", index + 1));
        }
        let start = text.len();
        text.push_str(&format!(
            "xref\n0 5\n{table}trailer\n<< /Size 5 /Root 1 0 R /Info 4 0 R >>\n\
             startxref\n{start}\n%%EOF\n"
        ));
        text.into_bytes()
    }

    #[test]
    fn poppler_reads_the_file() {
        if let Err(reason) = available() {
            eprintln!("skipped: {reason}");
            return;
        }
        let file = |contents: &[u8]| {
            let mut file = tempfile::tempfile().unwrap();
            file.write_all(contents).unwrap();
            file
        };
        let mut good = file(&document("<< /Subject (doi:10.1000/abc) >>"));
        let Ok(report) = inspect(&mut good, &mut || true) else {
            panic!("pdfinfo rejected a valid file");
        };
        assert_eq!(verify(&report, &request(Some("10.1000/abc"), None)), Ok(()));
        assert!(verify(&report, &request(Some("10.1000/other"), None)).is_err());

        let mut bad = file(b"%PDF-1.4\nnothing else\n%%EOF\n");
        assert!(matches!(
            inspect(&mut bad, &mut || true),
            Err(Stop::Failed(_))
        ));
    }
}
