//! CSL-JSON through DOI content negotiation. The shape varies between registration agencies, so
//! fields of an unexpected type are skipped instead of failing the whole lookup.

use std::time::Duration;

use serde_json::{Map, Value, json};

use super::http::{Provider, encode};
use super::{invalid_response, not_found, unnamed, with_last_name};
use crate::bib_import::{SOURCE, date_string};
use crate::error::Result;
use crate::model::{Contributor, Identifier, ItemType, Patch, Role, Scheme, TextField};

static PROVIDER: Provider = Provider::new("DOI.org", Duration::from_millis(200));

pub(super) fn lookup(id: &Identifier) -> Result<Patch> {
    let url = format!("https://doi.org/{}", encode(&id.normalized));
    let body = PROVIDER
        .get(&url, "application/vnd.citationstyles.csl+json")?
        .ok_or_else(|| not_found(id, PROVIDER.name))?;
    convert(id, &body)
}

fn convert(id: &Identifier, body: &str) -> Result<Patch> {
    let record: Map<String, Value> =
        serde_json::from_str(body).map_err(|error| invalid_response(PROVIDER.name, error))?;
    let mut patch = Patch::default();

    let mut title = text(&record, "title")
        .ok_or_else(|| invalid_response(PROVIDER.name, "the record has no title"))?;
    if let Some(subtitle) = text(&record, "subtitle")
        && !title.to_lowercase().contains(&subtitle.to_lowercase())
    {
        title = format!("{title}: {subtitle}");
    }
    patch.text.insert(TextField::Title, Some(title));

    let container = text(&record, "container-title");
    let item_type = item_type(
        record
            .get("type")
            .and_then(Value::as_str)
            .unwrap_or_default(),
        container.is_some(),
    );
    patch.item_type = Some(item_type);
    for (field, value) in [
        (TextField::ContainerTitle, container),
        (TextField::Publisher, text(&record, "publisher")),
        (TextField::Volume, text(&record, "volume")),
        (TextField::Issue, text(&record, "issue")),
        (
            TextField::Pages,
            text(&record, "page").or_else(|| text(&record, "article-number")),
        ),
        (TextField::Edition, text(&record, "edition")),
        (TextField::Language, text(&record, "language")),
        (
            TextField::Abstract,
            record.get("abstract").and_then(abstract_text),
        ),
        (
            TextField::Url,
            // Usually just the DOI again.
            text(&record, "URL").filter(|url| Identifier::new(Scheme::Doi, url).is_err()),
        ),
    ] {
        if value.is_some() {
            patch.text.insert(field, value);
        }
    }

    patch.issued = ["issued", "published", "published-print", "published-online"]
        .iter()
        .find_map(|name| date(record.get(*name)?))
        .map(Some);

    let people: Vec<Contributor> = Role::ALL
        .iter()
        .flat_map(|role| {
            let list = record.get(role.as_str()).and_then(Value::as_array);
            list.into_iter()
                .flatten()
                .filter_map(move |person| contributor(person, *role))
        })
        .collect();
    if !people.is_empty() {
        patch.contributors = Some(people);
    }

    let mut identifiers = vec![id.clone()];
    // An alias resolves to a record under another DOI. Both name the same publication.
    if let Some(other) = record
        .get("DOI")
        .and_then(Value::as_str)
        .and_then(|doi| Identifier::new(Scheme::Doi, doi).ok())
        .filter(|other| other.normalized != id.normalized)
    {
        identifiers.push(other);
    }
    identifiers.extend(isbn(&record));
    patch.identifiers = Some(identifiers);

    for (name, source) in [
        ("series", "collection-title"),
        ("location", "publisher-place"),
    ] {
        if let Some(value) = text(&record, source) {
            patch.extra.insert(name.into(), value.into());
        }
    }
    patch.extra.insert(
        SOURCE.into(),
        json!({ "provider": "doi.org", "identifier": id.normalized, "raw": body }),
    );
    Ok(patch)
}

fn item_type(name: &str, has_container: bool) -> ItemType {
    match name {
        "article-journal" | "journal-article" | "article-magazine" | "article-newspaper"
        | "review" => ItemType::JournalArticle,
        "paper-conference" | "proceedings-article" => ItemType::ConferencePaper,
        "book" | "monograph" | "edited-book" | "reference-book" | "collection" | "proceedings" => {
            ItemType::Book
        }
        "chapter" | "book-chapter" | "book-section" | "book-part" | "entry"
        | "entry-dictionary" | "entry-encyclopedia" | "reference-entry" => ItemType::Chapter,
        "thesis" | "dissertation" => ItemType::Thesis,
        "" if has_container => ItemType::JournalArticle,
        _ => ItemType::Preprint,
    }
}

/// A string or number, or the first one in a list, without markup.
fn text(record: &Map<String, Value>, name: &str) -> Option<String> {
    let value = match record.get(name)? {
        Value::Array(values) => values.first()?,
        value => value,
    };
    let value = match value {
        Value::String(text) => plain(text),
        Value::Number(number) => number.to_string(),
        _ => return None,
    };
    (!value.is_empty()).then_some(value)
}

fn abstract_text(value: &Value) -> Option<String> {
    let text = value
        .as_str()?
        .replace("</jats:p>", "\n")
        .replace("</jats:title>", "\n")
        .replace("</p>", "\n");
    let lines: Vec<String> = text
        .lines()
        .map(plain)
        .filter(|line| !line.is_empty())
        .collect();
    let lines = match &lines[..] {
        [heading, rest @ ..] if heading.eq_ignore_ascii_case("abstract") => rest,
        lines => lines,
    };
    (!lines.is_empty()).then(|| lines.join("\n"))
}

/// Remove the HTML, JATS and MathML tags found in titles and decode entities.
fn plain(text: &str) -> String {
    let mut result = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find('<') {
        result.push_str(&rest[..start]);
        rest = &rest[start..];
        // Stopping at the next `<` keeps this linear.
        let tag = rest[1..]
            .split_once(['<', '>'])
            .map(|(inside, _)| inside)
            .filter(|inside| rest[1 + inside.len()..].starts_with('>') && is_tag(inside));
        match tag {
            Some(inside) => rest = &rest[inside.len() + 2..],
            None => {
                result.push('<');
                rest = &rest[1..];
            }
        }
    }
    result.push_str(rest);
    // Last, so that `&amp;lt;` is decoded once.
    for (entity, character) in [
        ("&lt;", "<"),
        ("&gt;", ">"),
        ("&quot;", "\""),
        ("&apos;", "'"),
        ("&#39;", "'"),
        ("&nbsp;", " "),
        ("&amp;", "&"),
    ] {
        result = result.replace(entity, character);
    }
    result.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn is_tag(inside: &str) -> bool {
    let name = inside
        .trim_start_matches('/')
        .split(|c: char| c.is_whitespace() || c == '/')
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase();
    name.starts_with("jats:")
        || name.starts_with("mml:")
        || matches!(
            name.as_str(),
            "i" | "b"
                | "u"
                | "p"
                | "em"
                | "strong"
                | "sub"
                | "sup"
                | "sc"
                | "scp"
                | "span"
                | "tt"
                | "br"
                | "title"
                | "math"
                | "inf"
        )
}

/// `{"date-parts": [[2015, 5, 27]]}`, where parts may be strings or null.
fn date(value: &Value) -> Option<String> {
    let parts = value.get("date-parts")?.get(0)?;
    let part = |index: usize| -> Option<i64> {
        let part = parts.get(index)?;
        part.as_i64().or_else(|| part.as_str()?.trim().parse().ok())
    };
    date_string(part(0)?, part(1), part(2))
}

fn contributor(person: &Value, role: Role) -> Option<Contributor> {
    let part = |name: &str| -> Option<String> {
        let text = plain(person.get(name)?.as_str()?);
        (!text.is_empty()).then_some(text)
    };
    let Some(family) = part("family") else {
        return Some(Contributor {
            literal: Some(
                part("literal")
                    .or_else(|| part("name"))
                    .or_else(|| part("given"))?,
            ),
            ..unnamed(role)
        });
    };
    let particles: Vec<String> = ["dropping-particle", "non-dropping-particle"]
        .into_iter()
        .filter_map(part)
        .collect();
    // Crossref has no field for particles and leaves them in the family name.
    let mut person = if particles.is_empty() {
        with_last_name(family, role)
    } else {
        Contributor {
            family: Some(family),
            particle: Some(particles.join(" ")),
            ..unnamed(role)
        }
    };
    person.given = part("given");
    person.suffix = part("suffix");
    Some(person)
}

/// Print and electronic editions each have an ISBN. One is enough to recognize the book.
fn isbn(record: &Map<String, Value>) -> Option<Identifier> {
    let value = record.get("ISBN")?;
    let values = match value {
        Value::Array(values) => &values[..],
        value => std::slice::from_ref(value),
    };
    values
        .iter()
        .filter_map(Value::as_str)
        .filter_map(|isbn| isbn.rsplit('/').next())
        .find_map(|isbn| Identifier::new(Scheme::Isbn, isbn).ok())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Item;

    fn item(doi: &str, body: &str) -> Item {
        let id = Identifier::new(Scheme::Doi, doi).unwrap();
        let patch = convert(&id, body).unwrap();
        assert_eq!(patch.extra[SOURCE]["raw"], body);
        let mut item = Item::new("id".into(), patch.item_type.unwrap(), "now".into());
        item.apply(&patch).unwrap();
        item
    }

    #[test]
    fn journal_article() {
        let item = item(
            "10.1038/Nature14539",
            r#"{"type":"article-journal","title":"Deep <i>learning</i> &amp; H<sub>2</sub>O, a < b",
            "container-title":"Nature","publisher":"Springer","volume":"521","issue":"7553",
            "page":"436-444","DOI":"10.1038/nature14539","URL":"http://dx.doi.org/10.1038/nature14539",
            "issued":{"date-parts":[[2015,5,27]]},"language":"en",
            "abstract":"<jats:title>Abstract</jats:title><jats:p>One  two.</jats:p><jats:p>Three.</jats:p>",
            "author":[{"given":"Yann","family":"LeCun","sequence":"first","affiliation":[]},
                      {"given":"Ludwig","non-dropping-particle":"van","family":"Beethoven","suffix":"Jr."},
                      {"name":"The Consortium"},{"affiliation":[]}],
            "relation":{"has-preprint":[{"id":"10.1101/1","id-type":"doi"}]}}"#,
        );
        assert_eq!(item.item_type, ItemType::JournalArticle);
        assert_eq!(item.title(), "Deep learning & H2O, a < b");
        assert_eq!(item.text(TextField::Abstract), Some("One two.\nThree."));
        assert_eq!(item.text(TextField::Url), None);
        assert_eq!(item.issued.as_deref(), Some("2015-05-27"));
        let names: Vec<String> = item.contributors.iter().map(|c| c.display()).collect();
        assert_eq!(
            names,
            ["Yann LeCun", "Ludwig van Beethoven Jr.", "The Consortium"]
        );
        assert_eq!(item.identifiers.len(), 1);
        assert_eq!(item.identifiers[0].value, "10.1038/Nature14539");
    }

    #[test]
    fn particles_are_split_from_family_names() {
        let item = item(
            "10.1000/names",
            r#"{"type":"book","title":"Title","author":[
                {"given":"Niels","family":"van der Weide"},
                {"given":"Jean","family":"d'Alembert"},
                {"given":"Ivan","family":"Di Liberti"},
                {"given":"José","family":"Ortega y Gasset"}]}"#,
        );
        let names: Vec<_> = item
            .contributors
            .iter()
            .map(|c| (c.particle.as_deref(), c.family.as_deref().unwrap()))
            .collect();
        assert_eq!(
            names,
            [
                (Some("van der"), "Weide"),
                (Some("d'"), "Alembert"),
                (None, "Di Liberti"),
                (None, "Ortega y Gasset"),
            ]
        );
        assert_eq!(item.contributors[0].given.as_deref(), Some("Niels"));
    }

    #[test]
    fn unusual_shapes_are_tolerated() {
        let item = item(
            "10.1000/alias",
            r#"{"type":"book","title":["Title"],"subtitle":["Sub"],"container-title":[],
            "volume":3,"DOI":"10.1000/main","issued":{"date-parts":[["2001",null]]},
            "ISBN":["bad","http://id.crossref.org/isbn/9780306406157"],
            "author":null,"editor":[{"family":"Ed","given":""}],"publisher-place":"Wien"}"#,
        );
        assert_eq!(item.title(), "Title: Sub");
        assert_eq!(item.text(TextField::Volume), Some("3"));
        assert_eq!(item.text(TextField::ContainerTitle), None);
        assert_eq!(item.issued.as_deref(), Some("2001"));
        assert_eq!(item.contributors[0].role, Role::Editor);
        assert_eq!(item.extra["location"], "Wien");
        let ids: Vec<&str> = item
            .identifiers
            .iter()
            .map(|id| id.normalized.as_str())
            .collect();
        assert_eq!(ids, ["10.1000/alias", "10.1000/main", "9780306406157"]);
    }

    #[test]
    fn useless_responses_are_errors() {
        let id = Identifier::new(Scheme::Doi, "10.1000/x").unwrap();
        for body in ["<html>", "[]", "{}", r#"{"title":""}"#, r#"{"title":[]}"#] {
            assert_eq!(convert(&id, body).unwrap_err().code, "invalid_response");
        }
    }
}
