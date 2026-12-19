//! Book metadata from the Open Library Books API.

use std::time::Duration;

use serde_json::{Map, Value, json};

use super::http::Provider;
use super::{invalid_response, loose_date, not_found, unnamed};
use crate::bib_import::latex::collapse;
use crate::bib_import::{SOURCE, names};
use crate::error::Result;
use crate::model::{Contributor, Identifier, ItemType, Patch, Role, TextField};

static PROVIDER: Provider = Provider::new("Open Library", Duration::from_secs(1));

pub(super) fn lookup(id: &Identifier) -> Result<Patch> {
    // A normalized ISBN is digits only.
    let url = format!(
        "https://openlibrary.org/api/books?format=json&jscmd=data&bibkeys=ISBN:{}",
        id.normalized
    );
    let body = PROVIDER
        .get(&url, "application/json")?
        .ok_or_else(|| not_found(id, PROVIDER.name))?;
    convert(id, &body)
}

fn convert(id: &Identifier, body: &str) -> Result<Patch> {
    let books: Map<String, Value> =
        serde_json::from_str(body).map_err(|error| invalid_response(PROVIDER.name, error))?;
    // An unknown ISBN gives an empty object.
    let book = books
        .get(&format!("ISBN:{}", id.normalized))
        .ok_or_else(|| not_found(id, PROVIDER.name))?;

    let mut title = text(&book["title"])
        .ok_or_else(|| invalid_response(PROVIDER.name, "the record has no title"))?;
    if let Some(subtitle) = text(&book["subtitle"])
        && !title.to_lowercase().contains(&subtitle.to_lowercase())
    {
        title = format!("{title}: {subtitle}");
    }

    let mut patch = Patch {
        item_type: Some(ItemType::Book),
        identifiers: Some(vec![id.clone()]),
        issued: text(&book["publish_date"])
            .and_then(|date| loose_date(&date))
            .map(Some),
        ..Patch::default()
    };
    patch.text.insert(TextField::Title, Some(title));
    if let Some(publisher) = text(&book["publishers"][0]["name"]) {
        patch.text.insert(TextField::Publisher, Some(publisher));
    }
    if let Some(place) = text(&book["publish_places"][0]["name"]) {
        patch.extra.insert("location".into(), place.into());
    }
    let people: Vec<Contributor> = book["authors"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|author| contributor(&text(&author["name"])?))
        .collect();
    if !people.is_empty() {
        patch.contributors = Some(people);
    }
    patch.extra.insert(
        SOURCE.into(),
        json!({ "provider": "openlibrary", "identifier": id.normalized, "raw": body }),
    );
    Ok(patch)
}

fn text(value: &Value) -> Option<String> {
    let text = collapse(value.as_str()?);
    (!text.is_empty()).then_some(text)
}

/// Names are a single string, usually in reading order, and organizations are not marked.
fn contributor(name: &str) -> Option<Contributor> {
    const ORGANIZATION: [&str; 16] = [
        "&",
        "and",
        "association",
        "committee",
        "corporation",
        "council",
        "foundation",
        "group",
        "inc",
        "institute",
        "ltd",
        "ministry",
        "organisation",
        "organization",
        "society",
        "university",
    ];
    const SUFFIX: [&str; 5] = ["jr", "sr", "ii", "iii", "iv"];

    let mut words: Vec<&str> = name.split_whitespace().collect();
    let last = *words.last()?;
    let literal = || Contributor {
        literal: Some(name.to_string()),
        ..unnamed(Role::Author)
    };
    if words.iter().any(|word| is_one_of(word, &ORGANIZATION)) {
        return Some(literal());
    }
    let has_suffix = words.len() > 2 && is_one_of(last, &SUFFIX);
    if has_suffix {
        words.pop();
    }
    let rest = words.join(" ");
    let rest = rest.trim_end_matches(',');
    let person = if rest.contains(',') {
        names::parse_list(rest, Role::Author)
            .ok()
            .and_then(|mut list| list.people.pop())
    } else {
        names::natural(&rest.split(' ').collect::<Vec<_>>(), Role::Author)
    };
    let Some(mut person) = person else {
        return Some(literal());
    };
    if has_suffix {
        person.suffix = Some(last.to_string());
    }
    Some(person)
}

fn is_one_of(word: &str, known: &[&str]) -> bool {
    let word = word.trim_matches(['.', ',']);
    known.iter().any(|known| word.eq_ignore_ascii_case(known))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Item, Scheme};

    const BODY: &str = r#"{"ISBN:9780201558029": {
        "url": "https://openlibrary.org/books/OL1429049M/Concrete_mathematics",
        "title": "Concrete mathematics", "subtitle": "a foundation for  computer science",
        "authors": [{"name": "Ronald L. Graham"}, {"name": "Knuth, Donald E."}, {"name": ""}],
        "identifiers": {"isbn_10": ["0201558025"], "isbn_13": ["9780201558029"]},
        "publishers": [{"name": "Addison-Wesley"}, {"name": "Other"}],
        "publish_places": [{"name": "Reading, Mass"}],
        "publish_date": "February 1994", "number_of_pages": 657}}"#;

    fn id(value: &str) -> Identifier {
        Identifier::new(Scheme::Isbn, value).unwrap()
    }

    #[test]
    fn book() {
        let patch = convert(&id("0-201-55802-5"), BODY).unwrap();
        let mut item = Item::new("id".into(), patch.item_type.unwrap(), "now".into());
        item.apply(&patch).unwrap();
        assert_eq!(item.item_type, ItemType::Book);
        assert_eq!(
            item.title(),
            "Concrete mathematics: a foundation for computer science"
        );
        assert_eq!(item.text(TextField::Publisher), Some("Addison-Wesley"));
        assert_eq!(item.issued.as_deref(), Some("1994-02"));
        assert_eq!(item.extra["location"], "Reading, Mass");
        let names: Vec<String> = item.contributors.iter().map(|c| c.display()).collect();
        assert_eq!(names, ["Ronald L. Graham", "Donald E. Knuth"]);
        assert_eq!(item.identifiers, [id("0-201-55802-5")]);
        let source = &item.extra[SOURCE];
        assert_eq!(source["provider"], "openlibrary");
        assert_eq!(source["identifier"], "9780201558029");
        assert_eq!(source["raw"], BODY);
    }

    #[test]
    fn name_forms() {
        /// given | particle | family | suffix | literal
        fn parts(name: &str) -> String {
            let person = contributor(name).unwrap();
            [
                person.given,
                person.particle,
                person.family,
                person.suffix,
                person.literal,
            ]
            .map(Option::unwrap_or_default)
            .join("|")
        }
        for (name, expected) in [
            ("Ludwig van Beethoven", "Ludwig|van|Beethoven||"),
            ("Martin Luther King, Jr.", "Martin Luther||King|Jr.|"),
            ("King, Martin Luther, Jr.", "Martin Luther||King|Jr.|"),
            ("William H. Press", "William H.||Press||"),
            ("Plato", "||Plato||"),
            ("World Health Organization", "||||World Health Organization"),
            ("Barnes and Noble, Inc.", "||||Barnes and Noble, Inc."),
            ("a, b, c, d", "||||a, b, c, d"),
        ] {
            assert_eq!(parts(name), expected, "{name}");
        }
        assert!(contributor(" ").is_none());
    }

    #[test]
    fn missing_books_and_bad_responses() {
        let isbn = id("9780201558029");
        assert_eq!(
            convert(&isbn, "{}").unwrap_err().code,
            "identifier_not_found"
        );
        // A different book than the one requested.
        assert!(convert(&id("9780306406157"), BODY).is_err());
        for body in [
            "<html>",
            "[]",
            r#"{"ISBN:9780201558029": {}}"#,
            r#"{"ISBN:9780201558029": []}"#,
            r#"{"ISBN:9780201558029": {"title": " "}}"#,
        ] {
            let error = convert(&isbn, body).unwrap_err();
            assert_eq!(error.code, "invalid_response", "{body}");
        }
    }
}
