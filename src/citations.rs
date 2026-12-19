//! CSL-JSON, RIS and plain-text references for manual exports. Output depends only on the records
//! passed in and keeps their order. Notes, attachments and unknown `extra` entries are left out, as
//! they may be private. LaTeX overrides do not apply to these formats.

use serde_json::{Map, Value, json};

use crate::model::{
    Contributor, Date, Item, ItemType, Role, Scheme, TextField, bare_arxiv, bare_doi, parse_date,
};

/// An array that Pandoc accepts as a bibliography, with citation keys as IDs.
pub fn csl_json(items: &[Item]) -> String {
    let records = items.iter().map(csl_record).collect();
    format!("{:#}\n", Value::Array(records))
}

/// RIS records separated by blank lines. Each value is on a single line.
pub fn ris(items: &[Item]) -> String {
    let records: Vec<String> = items.iter().map(ris_record).collect();
    records.join("\n")
}

/// References in the manner of APA, each on one line and separated by blank lines.
pub fn formatted(items: &[Item]) -> String {
    let references: Vec<String> = items.iter().map(|item| reference(item) + "\n").collect();
    references.join("\n")
}

fn csl_record(item: &Item) -> Value {
    let text = |field| item.text(field).map(str::to_string);
    let container = container(item).map(str::to_string);
    let doi = identifier(item, Scheme::Doi);
    let arxiv = identifier(item, Scheme::Arxiv);
    let preprint = arxiv.filter(|_| item.item_type == ItemType::Preprint);
    let repository = preprint
        .filter(|_| container.is_none())
        .map(|_| "arXiv".to_string());
    let item_type = match item.item_type {
        ItemType::JournalArticle => "article-journal",
        ItemType::ConferencePaper => "paper-conference",
        ItemType::Preprint => "article",
        ItemType::Book => "book",
        ItemType::Chapter => "chapter",
        ItemType::Thesis => "thesis",
    };

    let mut record = Map::new();
    for (name, value) in [
        ("id", Some(item.key.clone())),
        ("type", Some(item_type.to_string())),
        ("title", text(TextField::Title)),
        ("container-title", container),
        ("collection-title", extra(item, "series")),
        ("publisher", text(TextField::Publisher).or(repository)),
        ("publisher-place", extra(item, "location")),
        ("genre", thesis_type(item)),
        ("volume", text(TextField::Volume)),
        ("issue", text(TextField::Issue)),
        ("number", preprint.map(|id| format!("arXiv:{id}"))),
        ("page", pages(item)),
        ("edition", text(TextField::Edition)),
        ("language", item.text(TextField::Language).map(language)),
        ("abstract", text(TextField::Abstract)),
        ("DOI", doi.map(str::to_string)),
        ("ISBN", identifier(item, Scheme::Isbn).map(str::to_string)),
        ("PMID", identifier(item, Scheme::Pmid).map(str::to_string)),
        (
            "URL",
            text(TextField::Url).or_else(|| arxiv.filter(|_| doi.is_none()).map(arxiv_url)),
        ),
    ] {
        if let Some(value) = value {
            record.insert(name.into(), value.into());
        }
    }
    for role in Role::ALL {
        let people: Vec<Value> = item.with_role(*role).map(csl_name).collect();
        if !people.is_empty() {
            record.insert(role.as_str().into(), people.into());
        }
    }
    if let Some(date) = date(item) {
        let mut parts = vec![date.year];
        parts.extend([date.month, date.day].into_iter().flatten().map(i32::from));
        record.insert("issued".into(), json!({ "date-parts": [parts] }));
    }
    Value::Object(record)
}

fn csl_name(person: &Contributor) -> Value {
    let parts = [
        ("literal", &person.literal),
        ("family", &person.family),
        ("given", &person.given),
        ("non-dropping-particle", &person.particle),
        ("suffix", &person.suffix),
    ];
    let name: Map<String, Value> = parts
        .into_iter()
        .filter_map(|(name, part)| Some((name.to_string(), Value::String(part.clone()?))))
        .collect();
    Value::Object(name)
}

/// Languages imported from BibLaTeX are babel names, while CSL needs codes: citeproc only applies
/// English title case to `en`.
fn language(name: &str) -> String {
    match name.to_lowercase().as_str() {
        "english" | "eng" => "en",
        "american" | "usenglish" => "en-US",
        "british" | "ukenglish" => "en-GB",
        "german" | "ngerman" | "deu" => "de",
        "french" | "fra" => "fr",
        "spanish" | "spa" => "es",
        "italian" | "ita" => "it",
        "portuguese" | "por" => "pt",
        "dutch" | "nld" => "nl",
        "polish" | "pol" => "pl",
        "czech" | "ces" => "cs",
        "russian" | "rus" => "ru",
        "swedish" | "swe" => "sv",
        "danish" | "dan" => "da",
        _ => name,
    }
    .to_string()
}

fn ris_record(item: &Item) -> String {
    let in_book = in_book(item);
    let item_type = match item.item_type {
        ItemType::JournalArticle => "JOUR",
        ItemType::ConferencePaper => "CONF",
        ItemType::Preprint => "UNPB",
        ItemType::Book => "BOOK",
        ItemType::Chapter => "CHAP",
        ItemType::Thesis => "THES",
    };
    let mut fields = vec![
        ("TY", Some(item_type.to_string())),
        ("ID", Some(item.key.clone())),
    ];
    for person in &item.contributors {
        let tag = match person.role {
            Role::Author => "AU",
            Role::Editor if in_book => "A2",
            Role::Editor => "ED",
            Role::Translator => "A4",
        };
        fields.push((tag, Some(ris_name(person))));
    }

    let text = |field| item.text(field).map(str::to_string);
    let date = date(item);
    let pages = pages(item);
    let (start, end) = match pages.as_deref().map(|pages| pages.split_once('-')) {
        // Several ranges have no tags of their own.
        Some(Some((start, end))) if !end.contains(['-', ',']) && !start.contains(',') => {
            (Some(start.to_string()), Some(end.to_string()))
        }
        _ => (pages, None),
    };
    let series = if item.item_type == ItemType::Book {
        "T2"
    } else {
        "T3"
    };
    let pmid = identifier(item, Scheme::Pmid);
    fields.extend([
        ("TI", text(TextField::Title)),
        ("T2", container(item).map(str::to_string)),
        (series, extra(item, "series")),
        ("PY", date.map(|date| format!("{:04}", date.year))),
        (
            "DA",
            // All three slashes are required.
            date.and_then(|date| {
                let day = date.day.map(|day| format!("{day:02}")).unwrap_or_default();
                Some(format!("{:04}/{:02}/{day}/", date.year, date.month?))
            }),
        ),
        ("VL", text(TextField::Volume)),
        ("IS", text(TextField::Issue)),
        ("SP", start),
        ("EP", end),
        ("ET", text(TextField::Edition)),
        ("M3", thesis_type(item)),
        ("PB", text(TextField::Publisher)),
        ("CY", extra(item, "location")),
        ("LA", text(TextField::Language)),
        ("AB", text(TextField::Abstract)),
        ("SN", identifier(item, Scheme::Isbn).map(str::to_string)),
        ("DO", identifier(item, Scheme::Doi).map(str::to_string)),
        ("DB", pmid.map(|_| "PubMed".to_string())),
        ("AN", pmid.map(str::to_string)),
        ("UR", text(TextField::Url)),
        ("UR", identifier(item, Scheme::Arxiv).map(arxiv_url)),
    ]);

    let mut record = String::new();
    for (tag, value) in fields {
        // RIS has no escapes, so a line break could start another field or record.
        let value = line(&value.unwrap_or_default());
        if !value.is_empty() {
            record.push_str(&format!("{tag}  - {value}\n"));
        }
    }
    record.push_str("ER  - \n");
    record
}

/// `Family, Given, Suffix`
fn ris_name(person: &Contributor) -> String {
    let last = last_name(person);
    match (&person.given, &person.suffix) {
        (None, None) => last,
        (Some(given), None) => format!("{last}, {given}"),
        (given, Some(suffix)) => {
            format!("{last}, {}, {suffix}", given.as_deref().unwrap_or_default())
        }
    }
}

fn reference(item: &Item) -> String {
    let inverted = |role| -> Vec<String> { item.with_role(role).map(inverted_name).collect() };
    let mut lead = join(&inverted(Role::Author), ", & ");
    // The editors of a chapter's book are named with the book instead.
    let editors = inverted(Role::Editor);
    let led_by_editors = lead.is_empty() && !editors.is_empty() && !in_book(item);
    if led_by_editors {
        lead = format!("{} ({}).", join(&editors, ", & "), editor_label(&editors));
    }
    let year = item
        .year
        .map_or("(n.d.)".to_string(), |year| format!("({year})"));
    let title = described_title(item, led_by_editors);

    let mut result = String::new();
    if lead.is_empty() {
        sentence(&mut result, &title);
        sentence(&mut result, &year);
    } else {
        sentence(&mut result, &format!("{lead} {year}"));
        sentence(&mut result, &title);
    }
    sentence(&mut result, &source(item));
    if item.item_type == ItemType::Book || in_book(item) {
        let publisher = item.text(TextField::Publisher).unwrap_or_default();
        sentence(&mut result, publisher);
    }
    if let Some(link) = link(item) {
        result.push_str(&format!(" {link}"));
    }
    line(&result)
}

fn sentence(result: &mut String, text: &str) {
    if text.is_empty() {
        return;
    }
    if !result.is_empty() {
        result.push(' ');
    }
    result.push_str(text);
    if !text.ends_with(['.', '?', '!']) {
        result.push('.');
    }
}

/// The title with what describes the work itself, as in `Title (A. Name, Trans.; 2nd ed.)`.
fn described_title(item: &Item, led_by_editors: bool) -> String {
    let mut notes = Vec::new();
    let editors = natural_names(item, Role::Editor);
    if !editors.is_empty() && !led_by_editors && !in_book(item) {
        let label = editor_label(&editors);
        notes.push(format!("{}, {label}", join(&editors, " & ")));
    }
    let translators = natural_names(item, Role::Translator);
    if !translators.is_empty() {
        notes.push(format!("{}, Trans.", join(&translators, " & ")));
    }
    if item.item_type == ItemType::Book {
        let details = [edition(item), volume(item)];
        notes.extend(nonempty(details.into_iter().flatten(), ", "));
    }

    let mut title = item.title().to_string();
    if !notes.is_empty() {
        title.push_str(&format!(" ({})", notes.join("; ")));
    }
    if item.item_type == ItemType::Thesis {
        let kind = thesis_type(item).unwrap_or_else(|| "Thesis".into());
        let school = item.text(TextField::Publisher).map(str::to_string);
        let details = [Some(kind), school].into_iter().flatten();
        title.push_str(&format!(
            " [{}]",
            nonempty(details, ", ").unwrap_or_default()
        ));
    }
    title
}

/// Where the work appeared.
fn source(item: &Item) -> String {
    let container = container(item).map(str::to_string);
    let pages = pages(item).map(|pages| pages.replace('-', "–"));
    let parts = match item.item_type {
        ItemType::Book | ItemType::Thesis => return String::new(),
        ItemType::JournalArticle => {
            let issue = item
                .text(TextField::Issue)
                .map(|issue| format!("({issue})"))
                .unwrap_or_default();
            let volume = item.text(TextField::Volume).unwrap_or_default();
            vec![container, Some(format!("{volume}{issue}")), pages]
        }
        ItemType::Preprint => vec![
            container.or_else(|| item.text(TextField::Publisher).map(str::to_string)),
            identifier(item, Scheme::Arxiv).map(|id| format!("arXiv:{id}")),
        ],
        ItemType::ConferencePaper | ItemType::Chapter => {
            let editors = natural_names(item, Role::Editor);
            let editors = (!editors.is_empty())
                .then(|| format!("{} ({})", join(&editors, " & "), editor_label(&editors)));
            let pages = pages.map(|pages| {
                let label = if pages.contains(['–', ',']) {
                    "pp."
                } else {
                    "p."
                };
                format!("{label} {pages}")
            });
            let details = [edition(item), volume(item), pages];
            let details = nonempty(details.into_iter().flatten(), ", ");
            let book = nonempty([editors, container].into_iter().flatten(), ", ");
            return match (book, details) {
                (Some(book), Some(details)) => format!("In {book} ({details})"),
                (Some(book), None) => format!("In {book}"),
                (None, details) => details.unwrap_or_default(),
            };
        }
    };
    nonempty(parts.into_iter().flatten(), ", ").unwrap_or_default()
}

fn nonempty(parts: impl Iterator<Item = String>, separator: &str) -> Option<String> {
    let parts: Vec<String> = parts.filter(|part| !part.is_empty()).collect();
    (!parts.is_empty()).then(|| parts.join(separator))
}

fn volume(item: &Item) -> Option<String> {
    item.text(TextField::Volume)
        .map(|volume| format!("Vol. {volume}"))
}

fn edition(item: &Item) -> Option<String> {
    let text = item.text(TextField::Edition)?;
    if let Ok(number) = text.parse::<u32>() {
        let suffix = match (number % 10, number % 100) {
            (_, 11..=13) => "th",
            (1, _) => "st",
            (2, _) => "nd",
            (3, _) => "rd",
            _ => "th",
        };
        return Some(format!("{number}{suffix} ed."));
    }
    let lower = text.to_lowercase();
    if lower.contains("ed.") || lower.contains("edition") {
        Some(text.to_string())
    } else {
        Some(format!("{text} ed."))
    }
}

/// The most permanent link available.
fn link(item: &Item) -> Option<String> {
    if let Some(doi) = identifier(item, Scheme::Doi) {
        let mut url = "https://doi.org/".to_string();
        for c in doi.chars() {
            match c {
                '%' | '#' | '?' | '<' | '>' | '"' => url.push_str(&format!("%{:02X}", c as u32)),
                c => url.push(c),
            }
        }
        return Some(url);
    }
    item.text(TextField::Url)
        .map(str::to_string)
        .or_else(|| identifier(item, Scheme::Arxiv).map(arxiv_url))
        .or_else(|| {
            identifier(item, Scheme::Pmid)
                .map(|id| format!("https://pubmed.ncbi.nlm.nih.gov/{id}/"))
        })
}

fn editor_label(editors: &[String]) -> &'static str {
    if editors.len() == 1 { "Ed." } else { "Eds." }
}

/// APA shortens lists of more than twenty names.
fn join(names: &[String], pair: &str) -> String {
    match names {
        [] => String::new(),
        [name] => name.clone(),
        [first, second] => format!("{first}{pair}{second}"),
        [first @ .., last] if first.len() >= 20 => {
            format!("{}, … {last}", first[..19].join(", "))
        }
        [first @ .., last] => format!("{}, & {last}", first.join(", ")),
    }
}

/// `King, M. L., Jr.`
fn inverted_name(person: &Contributor) -> String {
    let given = person.given.as_deref().map(initials);
    let parts = [Some(last_name(person)), given, person.suffix.clone()];
    nonempty(parts.into_iter().flatten(), ", ").unwrap_or_default()
}

/// `M. L. King Jr.`
fn natural_names(item: &Item, role: Role) -> Vec<String> {
    item.with_role(role)
        .map(|person| {
            let given = person.given.as_deref().map(initials);
            let parts = [given, Some(last_name(person)), person.suffix.clone()];
            nonempty(parts.into_iter().flatten(), " ").unwrap_or_default()
        })
        .collect()
}

/// `Jean-Paul Émile` becomes `J.-P. É.`. Scripts without case have no initials.
fn initials(given: &str) -> String {
    if !given.chars().any(|c| c.is_uppercase() || c.is_lowercase()) {
        return given.to_string();
    }
    let mut result = String::new();
    let (mut in_word, mut hyphen) = (false, false);
    for c in given.chars() {
        if c == '-' || c == '.' || c.is_whitespace() {
            in_word = false;
            hyphen |= c == '-';
        } else if !in_word && c.is_alphabetic() {
            if !result.is_empty() {
                result.push(if hyphen { '-' } else { ' ' });
            }
            result.push(c);
            result.push('.');
            (in_word, hyphen) = (true, false);
        }
    }
    result
}

/// The family name with its particle, or the name of an organization.
fn last_name(person: &Contributor) -> String {
    if let Some(literal) = &person.literal {
        return literal.clone();
    }
    let family = person.family.as_deref().unwrap_or_default();
    match &person.particle {
        Some(particle) if particle.ends_with(['\'', '’', '-']) => format!("{particle}{family}"),
        Some(particle) => format!("{particle} {family}"),
        None => family.to_string(),
    }
}

fn in_book(item: &Item) -> bool {
    matches!(
        item.item_type,
        ItemType::ConferencePaper | ItemType::Chapter
    )
}

/// Books and theses are not part of anything, as in the BibTeX export.
fn container(item: &Item) -> Option<&str> {
    item.text(TextField::ContainerTitle)
        .filter(|_| !matches!(item.item_type, ItemType::Book | ItemType::Thesis))
}

fn identifier(item: &Item, scheme: Scheme) -> Option<&str> {
    let found = item.identifiers.iter().find(|id| id.scheme == scheme)?;
    Some(match scheme {
        Scheme::Doi => bare_doi(&found.value),
        Scheme::Arxiv => bare_arxiv(&found.value),
        Scheme::Isbn | Scheme::Pmid => &found.normalized,
    })
}

fn arxiv_url(id: &str) -> String {
    format!("https://arxiv.org/abs/{id}")
}

fn extra(item: &Item, name: &str) -> Option<String> {
    match item.extra.get(name)? {
        Value::String(text) => Some(text.clone()),
        Value::Number(number) => Some(number.to_string()),
        _ => None,
    }
}

fn thesis_type(item: &Item) -> Option<String> {
    let name = extra(item, "thesis_type").filter(|_| item.item_type == ItemType::Thesis)?;
    Some(match name.as_str() {
        "phd" => "PhD thesis".into(),
        "masters" => "Master's thesis".into(),
        _ => name,
    })
}

/// Page ranges with single hyphens.
fn pages(item: &Item) -> Option<String> {
    let pages = item.text(TextField::Pages)?;
    Some(pages.replace(['–', '—'], "-").replace("--", "-"))
}

fn date(item: &Item) -> Option<Date> {
    parse_date(item.issued.as_deref()?).ok()
}

/// Line breaks become spaces and other control characters are dropped.
fn line(text: &str) -> String {
    let words: Vec<&str> = text.split_whitespace().collect();
    words
        .join(" ")
        .chars()
        .filter(|c| !c.is_control())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Patch;

    fn item(json: &str) -> Item {
        let patch = Patch::from_json(json).unwrap();
        let mut item = Item::new("uuid".into(), patch.item_type.unwrap(), "now".into());
        item.apply(&patch).unwrap();
        item.key = "key2015".into();
        item
    }

    fn article() -> Item {
        item(
            r#"{"type":"journal_article","title":"Deep \"learning\" & <b>","issued":"2015-05-28",
            "container_title":"Nature","volume":521,"issue":"7553","pages":"436–444",
            "language":"english","abstract":"One.\nER  - \nTY  - BOOK",
            "contributors":[{"given":"Yann","family":"LeCun"},{"given":"Yoshua","family":"Bengio"},
              {"given":"Geoffrey E.","family":"Hinton"}],
            "identifiers":[{"scheme":"doi","value":"https://doi.org/10.1038/nature14539"},
              {"scheme":"pmid","value":"26017442"}],
            "overrides":{"title":"{LaTeX}"},
            "extra":{"note":"private","file":"/home/me/a.pdf","keywords":"secret",
              "foli_source":{"raw":"secret"}}}"#,
        )
    }

    fn chapter() -> Item {
        item(
            r#"{"type":"chapter","title":"On X","issued":"2008-03","container_title":"A Book",
            "publisher":"P","edition":"2","pages":"5","extra":{"series":"LNCS","location":"Wien"},
            "contributors":[{"given":"Martin Luther","family":"King","suffix":"Jr."},
              {"literal":"World Health Organization"},
              {"role":"editor","given":"Jean-Paul","family":"Serre"},
              {"role":"editor","given":"L.J.P.","particle":"van der","family":"Maaten"}],
            "identifiers":[{"scheme":"isbn","value":"0-306-40615-2"}]}"#,
        )
    }

    #[test]
    fn csl_records() {
        let output = csl_json(&[article(), chapter()]);
        let records: Value = serde_json::from_str(&output).unwrap();
        assert_eq!(
            records[0],
            json!({
                "id": "key2015", "type": "article-journal", "title": "Deep \"learning\" & <b>",
                "container-title": "Nature", "volume": "521", "issue": "7553", "page": "436-444",
                "language": "en", "abstract": "One.\nER  - \nTY  - BOOK",
                "DOI": "10.1038/nature14539", "PMID": "26017442",
                "issued": { "date-parts": [[2015, 5, 28]] },
                "author": [
                    { "given": "Yann", "family": "LeCun" },
                    { "given": "Yoshua", "family": "Bengio" },
                    { "given": "Geoffrey E.", "family": "Hinton" },
                ],
            })
        );
        assert_eq!(records[1]["issued"], json!({ "date-parts": [[2008, 3]] }));
        assert_eq!(records[1]["ISBN"], "9780306406157");
        assert_eq!(records[1]["collection-title"], "LNCS");
        assert_eq!(records[1]["publisher-place"], "Wien");
        assert_eq!(
            records[1]["author"][1],
            json!({ "literal": "World Health Organization" })
        );
        assert_eq!(
            records[1]["editor"][1],
            json!({ "given": "L.J.P.", "non-dropping-particle": "van der", "family": "Maaten" })
        );
    }

    #[test]
    fn ris_records() {
        let expected = "\
TY  - JOUR
ID  - key2015
AU  - LeCun, Yann
AU  - Bengio, Yoshua
AU  - Hinton, Geoffrey E.
TI  - Deep \"learning\" & <b>
T2  - Nature
PY  - 2015
DA  - 2015/05/28/
VL  - 521
IS  - 7553
SP  - 436
EP  - 444
LA  - english
AB  - One. ER - TY - BOOK
DO  - 10.1038/nature14539
DB  - PubMed
AN  - 26017442
ER  - \n";
        assert_eq!(ris(&[article()]), expected);
        let both = ris(&[article(), chapter()]);
        assert!(both.starts_with(&format!("{expected}\nTY  - CHAP\n")));
        for field in [
            "AU  - King, Martin Luther, Jr.\n",
            "AU  - World Health Organization\n",
            "A2  - van der Maaten, L.J.P.\n",
            "T2  - A Book\nT3  - LNCS\n",
            "DA  - 2008/03//\n",
            "SP  - 5\nET  - 2\n",
            "SN  - 9780306406157\n",
        ] {
            assert!(both.contains(field), "{field}");
        }
    }

    #[test]
    fn formatted_references() {
        assert_eq!(
            formatted(&[article(), chapter()]),
            "LeCun, Y., Bengio, Y., & Hinton, G. E. (2015). Deep \"learning\" & <b>. \
             Nature, 521(7553), 436–444. https://doi.org/10.1038/nature14539\n\n\
             King, M. L., Jr., & World Health Organization (2008). On X. In J.-P. Serre & \
             L. J. P. van der Maaten (Eds.), A Book (2nd ed., p. 5). P.\n"
        );
        for (json, expected) in [
            (
                r#"{"type":"book","title":"Why?","edition":"3","volume":"1","publisher":"P",
                "issued":"1999","contributors":[{"role":"editor","given":"Ann","family":"Ng"},
                  {"role":"translator","given":"Bo","family":"Li"}]}"#,
                "Ng, A. (Ed.). (1999). Why? (B. Li, Trans.; 3rd ed., Vol. 1). P.\n",
            ),
            (
                r#"{"type":"thesis","title":"T","publisher":"MIT","extra":{"thesis_type":"phd"},
                "contributors":[{"given":"太郎","family":"山田"}],"url":"https://example.org/t"}"#,
                "山田, 太郎 (n.d.). T [PhD thesis, MIT]. https://example.org/t\n",
            ),
            (
                r#"{"type":"preprint","title":"T","issued":"2017",
                "identifiers":[{"scheme":"arxiv","value":"arXiv:1706.03762v5"}]}"#,
                "T. (2017). arXiv:1706.03762v5. https://arxiv.org/abs/1706.03762v5\n",
            ),
        ] {
            assert_eq!(formatted(&[item(json)]), expected);
        }
    }

    #[test]
    fn preprints_name_their_repository() {
        let preprint = item(
            r#"{"type":"preprint","title":"T",
            "identifiers":[{"scheme":"arxiv","value":"1706.03762"}]}"#,
        );
        let records: Value = serde_json::from_str(&csl_json(&[preprint])).unwrap();
        assert_eq!(records[0]["number"], "arXiv:1706.03762");
        assert_eq!(records[0]["publisher"], "arXiv");
        assert_eq!(records[0]["URL"], "https://arxiv.org/abs/1706.03762");
    }

    #[test]
    fn private_data_stays_out() {
        let items = [article()];
        for output in [csl_json(&items), ris(&items), formatted(&items)] {
            for private in ["private", "/home/me", "secret", "uuid", "LaTeX"] {
                assert!(!output.contains(private), "{private} in {output}");
            }
        }
    }

    #[test]
    fn empty_exports_and_long_author_lists() {
        assert_eq!(csl_json(&[]), "[]\n");
        assert_eq!(ris(&[]), "");
        assert_eq!(formatted(&[]), "");
        let names: Vec<String> = (1..=21).map(|number| number.to_string()).collect();
        assert!(join(&names[..20], ", & ").ends_with("19, & 20"));
        assert!(join(&names, ", & ").ends_with("18, 19, … 21"));
    }
}
