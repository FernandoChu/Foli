//! The arXiv Atom API.

use std::time::Duration;

use roxmltree::{Document, Node};
use serde_json::json;

use super::http::{Provider, encode};
use super::{invalid_response, not_found};
use crate::bib_import::latex::collapse;
use crate::bib_import::{SOURCE, names, set_text};
use crate::error::Result;
use crate::model::{
    Contributor, Identifier, ItemType, Patch, Role, Scheme, TextField, bare_arxiv, parse_date,
};

const ATOM: &str = "http://www.w3.org/2005/Atom";
const ARXIV: &str = "http://arxiv.org/schemas/atom";

/// arXiv asks for three seconds between requests and a single connection.
static PROVIDER: Provider = Provider::new("arXiv", Duration::from_secs(3));

pub(super) fn lookup(id: &Identifier) -> Result<Patch> {
    let mut query = id.normalized.clone();
    if let Some(version) = version(&id.value) {
        query.push_str(&format!("v{version}"));
    }
    let url = format!(
        "https://export.arxiv.org/api/query?max_results=1&id_list={}",
        encode(&query)
    );
    let body = PROVIDER
        .get(&url, "application/atom+xml")?
        .ok_or_else(|| not_found(id, PROVIDER.name))?;
    convert(id, &body)
}

fn version(id: &str) -> Option<u32> {
    let id = bare_arxiv(id).to_ascii_lowercase();
    id.rsplit_once('v')?.1.parse().ok()
}

fn convert(id: &Identifier, body: &str) -> Result<Patch> {
    // DTDs, and with them entity expansion, are rejected by default.
    let document = Document::parse(body).map_err(|error| invalid_response(PROVIDER.name, error))?;
    let feed = document.root_element();
    if !feed.has_tag_name((ATOM, "feed")) {
        return Err(invalid_response(PROVIDER.name, "not an Atom feed"));
    }
    // An unknown ID gives an empty feed, or an entry that describes the error.
    let entry = feed
        .children()
        .find(|node| node.has_tag_name((ATOM, "entry")))
        .ok_or_else(|| not_found(id, PROVIDER.name))?;
    let entry_id = child(entry, ATOM, "id").ok_or_else(|| not_found(id, PROVIDER.name))?;
    let found = Identifier::new(Scheme::Arxiv, &entry_id)
        .ok()
        .filter(|found| found.normalized == id.normalized)
        .ok_or_else(|| not_found(id, PROVIDER.name))?;
    if let Some(requested) = version(&id.value)
        && version(&found.value) != Some(requested)
    {
        return Err(invalid_response(
            PROVIDER.name,
            "the response did not match the requested arXiv version",
        ));
    }
    let title = child(entry, ATOM, "title").ok_or_else(|| not_found(id, PROVIDER.name))?;

    let mut patch = Patch {
        item_type: Some(ItemType::Preprint),
        identifiers: Some(vec![id.clone()]),
        ..Patch::default()
    };
    set_latex(&mut patch, TextField::Title, &title);
    if let Some(summary) = child(entry, ATOM, "summary") {
        set_latex(&mut patch, TextField::Abstract, &summary);
    }

    // `published` is the date of the first version and `updated` that of the one returned.
    let date = if version(&id.value).is_some() {
        "updated"
    } else {
        "published"
    };
    patch.issued = child(entry, ATOM, date)
        .and_then(|date| date.get(..10).map(str::to_string))
        .filter(|date| parse_date(date).is_ok())
        .map(Some);

    let people: Vec<Contributor> = entry
        .children()
        .filter(|node| node.has_tag_name((ATOM, "author")))
        .filter_map(|author| contributor(&child(author, ATOM, "name")?))
        .collect();
    if !people.is_empty() {
        patch.contributors = Some(people);
    }

    let category = entry
        .children()
        .find(|node| node.has_tag_name((ARXIV, "primary_category")))
        .and_then(|node| node.attribute("term"));
    patch.extra.insert(
        SOURCE.into(),
        json!({
            "provider": "arxiv",
            "identifier": id.normalized,
            "version": version(&found.value),
            // The published article is a separate publication, so its DOI does not identify
            // this record.
            "related_doi": child(entry, ARXIV, "doi"),
            "journal_ref": child(entry, ARXIV, "journal_ref"),
            "comment": child(entry, ARXIV, "comment"),
            "primary_category": category,
            "raw": body,
        }),
    );
    Ok(patch)
}

fn child(node: Node, namespace: &str, name: &str) -> Option<String> {
    let node = node
        .children()
        .find(|node| node.has_tag_name((namespace, name)))?;
    let text = collapse(node.text()?);
    (!text.is_empty()).then_some(text)
}

/// Titles and abstracts are plain text with TeX math and accents. The override keeps the math,
/// with the characters that are only special outside arXiv escaped.
fn set_latex(patch: &mut Patch, field: TextField, text: &str) {
    let is_tex =
        text.contains(['$', '\\']) && text.matches('$').count().is_multiple_of(2) && balanced(text);
    if !is_tex {
        patch.text.insert(field, Some(text.to_string()));
        return;
    }
    let mut latex = String::with_capacity(text.len());
    let (mut escaped, mut math) = (false, false);
    for c in text.chars() {
        if !escaped && (matches!(c, '%' | '#' | '&') || (c == '_' && !math)) {
            latex.push('\\');
        }
        if c == '$' && !escaped {
            math = !math;
        }
        latex.push(c);
        escaped = c == '\\' && !escaped;
    }
    set_text(patch, field, &latex);
}

fn balanced(text: &str) -> bool {
    let mut depth = 0_usize;
    for c in text.chars() {
        match c {
            '{' => depth += 1,
            '}' if depth == 0 => return false,
            '}' => depth -= 1,
            _ => {}
        }
    }
    depth == 0
}

/// Names come in reading order, without any markup for their parts.
fn contributor(name: &str) -> Option<Contributor> {
    let mut words: Vec<&str> = name
        .split(|c: char| c.is_whitespace() || c == ',')
        .filter(|word| !word.is_empty())
        .collect();
    let last = words.last()?.to_lowercase();
    if matches!(
        last.as_str(),
        "collaboration" | "consortium" | "team" | "group" | "project"
    ) {
        return Some(Contributor {
            role: Role::Author,
            given: None,
            family: None,
            particle: None,
            suffix: None,
            literal: Some(name.to_string()),
        });
    }
    let suffix = if words.len() > 2
        && matches!(
            last.as_str(),
            "jr" | "jr." | "sr" | "sr." | "ii" | "iii" | "iv"
        ) {
        words.pop().map(str::to_string)
    } else {
        None
    };
    let mut person = names::natural(&words, Role::Author)?;
    person.suffix = suffix;
    Some(person)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Item;

    const FEED: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<feed xmlns="http://www.w3.org/2005/Atom" xmlns:opensearch="http://a9.com/-/spec/opensearch/1.1/">
  <title type="html">ArXiv Query</title>
  <opensearch:totalResults>1</opensearch:totalResults>
  <entry>
    <id>http://arxiv.org/abs/1705.04296v2</id>
    <updated>2019-03-05T10:00:00Z</updated>
    <published>2017-05-11T17:50:12Z</published>
    <title>Displayed Categories &amp;
  $\infty$-things</title>
    <summary>  We introduce 50% more.
</summary>
    <author><name>Benedikt Ahrens</name></author>
    <author><name>Laurens van der Maaten</name></author>
    <author><name>Martin King, Jr</name></author>
    <author><name>The DELPHI Collaboration</name></author>
    <arxiv:doi xmlns:arxiv="http://arxiv.org/schemas/atom">10.23638/LMCS-15(1:20)2019</arxiv:doi>
    <arxiv:primary_category xmlns:arxiv="http://arxiv.org/schemas/atom" term="math.CT"/>
  </entry>
</feed>"#;

    fn id(value: &str) -> Identifier {
        Identifier::new(Scheme::Arxiv, value).unwrap()
    }

    #[test]
    fn preprint() {
        let patch = convert(&id("1705.04296"), FEED).unwrap();
        let mut item = Item::new("id".into(), patch.item_type.unwrap(), "now".into());
        item.apply(&patch).unwrap();
        assert_eq!(item.item_type, ItemType::Preprint);
        assert_eq!(item.title(), "Displayed Categories & ∞-things");
        assert_eq!(
            item.overrides[&TextField::Title].latex,
            r"Displayed Categories \& $\infty$-things"
        );
        assert_eq!(
            item.text(TextField::Abstract),
            Some("We introduce 50% more.")
        );
        assert!(!item.overrides.contains_key(&TextField::Abstract));
        assert_eq!(item.issued.as_deref(), Some("2017-05-11"));
        let people = &item.contributors;
        assert_eq!(people[1].particle.as_deref(), Some("van der"));
        assert_eq!(people[2].suffix.as_deref(), Some("Jr"));
        assert_eq!(people[2].family.as_deref(), Some("King"));
        assert_eq!(
            people[3].literal.as_deref(),
            Some("The DELPHI Collaboration")
        );

        // The publisher's DOI is recorded but is not an identifier of the preprint.
        assert_eq!(item.identifiers, [id("1705.04296")]);
        let source = &item.extra[SOURCE];
        assert_eq!(source["related_doi"], "10.23638/LMCS-15(1:20)2019");
        assert_eq!(source["version"], 2);
        assert_eq!(source["primary_category"], "math.CT");
        assert_eq!(source["raw"], FEED);
    }

    #[test]
    fn a_requested_version_is_kept_and_dated() {
        assert_eq!(
            convert(&id("1705.04296v1"), FEED).unwrap_err().code,
            "invalid_response"
        );
        let patch = convert(&id("arXiv:1705.04296v2"), FEED).unwrap();
        assert_eq!(patch.issued, Some(Some("2019-03-05".into())));
        assert_eq!(patch.identifiers.unwrap()[0].value, "arXiv:1705.04296v2");
        assert_eq!(version("1705.04296v12"), Some(12));
        assert_eq!(version("math.CT/0608040"), None);
        assert_eq!(version("solv-int/9901001"), None);
    }

    #[test]
    fn missing_papers_and_bad_responses() {
        let empty = r#"<feed xmlns="http://www.w3.org/2005/Atom"></feed>"#;
        let error = r#"<feed xmlns="http://www.w3.org/2005/Atom"><entry>
            <id>http://arxiv.org/api/errors#incorrect_id</id><title>Error</title></entry></feed>"#;
        for body in [empty, error] {
            let result = convert(&id("1705.04296"), body);
            assert_eq!(result.unwrap_err().code, "identifier_not_found");
        }
        // A different paper than the one requested.
        assert!(convert(&id("1705.00001"), FEED).is_err());
        for body in ["Rate exceeded.", "<html/>", "<!DOCTYPE x><feed/>"] {
            let result = convert(&id("1705.04296"), body);
            assert_eq!(result.unwrap_err().code, "invalid_response");
        }
    }
}
