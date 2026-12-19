//! PDF links that an article page declares for indexing services and reference managers.

use url::Url;

use super::http::secure;

/// Links in page order, without repeats. Ordinary links in the text are ignored, since they may
/// lead to supplements or other articles.
pub(super) fn pdf_links(html: &str, page: &Url) -> Vec<Url> {
    links(html, page, false)
}

/// Only the fallback reader page uses embedded document viewers.
pub(super) fn viewer_links(html: &str, page: &Url) -> Vec<Url> {
    links(html, page, true)
}

fn links(html: &str, page: &Url, viewer: bool) -> Vec<Url> {
    let mut links = Vec::new();
    let mut rest = html;
    while let Some(start) = rest.find('<') {
        rest = &rest[start + 1..];
        if let Some(comment) = rest.strip_prefix("!--") {
            rest = comment.split_once("-->").map_or("", |(_, after)| after);
            continue;
        }
        let length = rest.bytes().take_while(u8::is_ascii_alphabetic).count();
        let (name, after) = rest.split_at(length);
        let is_meta = name.eq_ignore_ascii_case("meta");
        let embedded =
            viewer && (name.eq_ignore_ascii_case("embed") || name.eq_ignore_ascii_case("iframe"));
        let object = viewer && name.eq_ignore_ascii_case("object");
        if !embedded && !object && !is_meta && !name.eq_ignore_ascii_case("link") {
            continue;
        }
        let (attributes, after) = attributes(after);
        rest = after;
        let target = if embedded {
            get(&attributes, "src")
        } else if object {
            get(&attributes, "data")
        } else if is_meta {
            meta_target(&attributes)
        } else {
            link_target(&attributes)
        };
        if let Some(link) = target
            .and_then(|target| page.join(target.trim()).ok())
            .and_then(secure)
            && !links.contains(&link)
        {
            links.push(link);
            if links.len() >= super::MAX_LINKS * 2 {
                break;
            }
        }
    }
    links
}

type Attributes = [(String, String)];

fn get<'a>(attributes: &'a Attributes, name: &str) -> Option<&'a str> {
    attributes
        .iter()
        .find(|(found, _)| found == name)
        .map(|(_, value)| value.as_str())
        .filter(|value| !value.is_empty())
}

fn meta_target(attributes: &Attributes) -> Option<&str> {
    let name = get(attributes, "name").or_else(|| get(attributes, "property"))?;
    matches!(
        name.to_ascii_lowercase().as_str(),
        "citation_pdf_url" | "bepress_citation_pdf_url" | "eprints.document_url"
    )
    .then(|| get(attributes, "content"))?
}

fn link_target(attributes: &Attributes) -> Option<&str> {
    let alternate = get(attributes, "rel")?
        .split_ascii_whitespace()
        .any(|word| word.eq_ignore_ascii_case("alternate"));
    let pdf = get(attributes, "type")?.eq_ignore_ascii_case("application/pdf");
    (alternate && pdf).then(|| get(attributes, "href"))?
}

/// The attributes of a tag and the text after it.
fn attributes(mut rest: &str) -> (Vec<(String, String)>, &str) {
    let mut found = Vec::new();
    loop {
        rest = rest.trim_start_matches(|c: char| c.is_ascii_whitespace() || c == '/');
        if rest.is_empty() {
            return (found, rest);
        }
        if let Some(after) = rest.strip_prefix('>') {
            return (found, after);
        }
        let end = rest
            .find(|c: char| c.is_ascii_whitespace() || matches!(c, '=' | '>' | '/'))
            .unwrap_or(rest.len())
            .max(1); // a stray `=`
        let (name, after) = rest.split_at(end);
        rest = after.trim_start();
        let mut value = "";
        if let Some(after) = rest.strip_prefix('=') {
            let after = after.trim_start();
            (value, rest) = match after.chars().next() {
                Some(quote @ ('"' | '\'')) => {
                    let inside = &after[1..];
                    inside.split_once(quote).unwrap_or((inside, ""))
                }
                _ => {
                    let end = after.find(|c: char| c.is_ascii_whitespace() || c == '>');
                    after.split_at(end.unwrap_or(after.len()))
                }
            };
        }
        let value = value
            .replace("&#38;", "&")
            .replace("&#x26;", "&")
            .replace("&amp;", "&");
        found.push((name.to_ascii_lowercase(), value));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn links(html: &str) -> Vec<String> {
        let page = Url::parse("https://pub.test/article/1").unwrap();
        pdf_links(html, &page).into_iter().map(Into::into).collect()
    }

    #[test]
    fn declared_links_are_found() {
        let html = r#"<!DOCTYPE html><html><head><meta charset=utf-8>
            <!-- <meta name="citation_pdf_url" content="/old.pdf"> -->
            <META content='/a.pdf?x=1&amp;y=2' NAME='Citation_PDF_URL' />
            <meta name=citation_pdf_url content=http://cdn.test/b.pdf>
            <meta name="citation_pdf_url" content="/a.pdf?x=1&y=2">
            <link rel="alternate nofollow" type="application/pdf" href="c.pdf#page=1">
            <link rel="stylesheet" href="/style.css"></head>
            <body><a href="/supplement.pdf">Supplement</a></body></html>"#;
        assert_eq!(
            links(html),
            [
                "https://pub.test/a.pdf?x=1&y=2",
                "https://cdn.test/b.pdf",
                "https://pub.test/article/c.pdf",
            ]
        );
    }

    #[test]
    fn unusable_and_malformed_markup_is_ignored() {
        for html in [
            "",
            "<",
            "<meta",
            "<meta =",
            "<meta = = >",
            "<!-- never closed <meta name='citation_pdf_url' content='/a.pdf'>",
            "<meta name='citation_pdf_url'>",
            "<meta name='citation_pdf_url' content=''>",
            "<meta name='citation_pdf_url' content='javascript:alert(1)'>",
            "<meta name='citation_pdf_url' content='https://me:pw@pub.test/a.pdf'>",
            "<meta name='citation_title' content='/a.pdf'>",
            "<link rel='alternate' type='application/rss+xml' href='/a.pdf'>",
            "<é><metal name='citation_pdf_url' content='/a.pdf'>",
        ] {
            assert!(links(html).is_empty(), "{html}");
        }
    }
}
