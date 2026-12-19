//! PubMed records as XML from NCBI's EFetch.

use std::time::Duration;

use roxmltree::{Document, Node};
use serde_json::json;

use super::http::Provider;
use super::{doi_identifier, invalid_response, loose_date, month_number, not_found, unnamed};
use crate::bib_import::latex::collapse;
use crate::bib_import::{SOURCE, date_string, names};
use crate::error::Result;
use crate::model::{
    Contributor, Identifier, ItemType, Patch, Role, Scheme, TextField, normalize_identifier,
};

/// Without an API key, NCBI allows three requests per second.
static PROVIDER: Provider = Provider::new("PubMed", Duration::from_millis(350));

pub(super) fn lookup(id: &Identifier) -> Result<Patch> {
    // A normalized PMID is digits only.
    let url = format!(
        "https://eutils.ncbi.nlm.nih.gov/entrez/eutils/efetch.fcgi?db=pubmed&retmode=xml&id={}",
        id.normalized
    );
    let body = PROVIDER
        .get(&url, "application/xml, text/xml")?
        .ok_or_else(|| not_found(id, PROVIDER.name))?;
    convert(id, &body)
}

fn convert(id: &Identifier, body: &str) -> Result<Patch> {
    let xml = without_doctype(body);
    let document = Document::parse(&xml).map_err(|error| invalid_response(PROVIDER.name, error))?;
    let root = document.root_element();
    if !root.has_tag_name("PubmedArticleSet") {
        return Err(invalid_response(PROVIDER.name, "not a PubMed article set"));
    }
    // An unknown PMID gives an empty set.
    let (record, citation) = root
        .children()
        .find_map(|record| {
            let citation =
                at(record, &["MedlineCitation"]).or_else(|| at(record, &["BookDocument"]))?;
            let pmid = normalize_identifier(Scheme::Pmid, &text(citation, &["PMID"])?)?;
            (pmid == id.normalized).then_some((record, citation))
        })
        .ok_or_else(|| not_found(id, PROVIDER.name))?;
    // For NCBI Bookshelf, BookDocument itself has the fields of the chapter.
    let article = at(citation, &["Article"]).unwrap_or(citation);
    let book = at(citation, &["Book"]);

    let own_title = ["ArticleTitle", "VernacularTitle"]
        .iter()
        .find_map(|name| title(&text(article, &[*name])?));
    let book_title = text(article, &["Book", "BookTitle"]);
    let item_type = match (book, &own_title) {
        (Some(_), Some(_)) => ItemType::Chapter,
        (Some(_), None) => ItemType::Book,
        (None, _) if is_preprint(article) => ItemType::Preprint,
        (None, _) => ItemType::JournalArticle,
    };
    let (title, container) = match own_title {
        Some(title) => {
            // Qualified in the NLM catalog, as in `Bioinformatics (Oxford, England)`.
            let journal = text(article, &["Journal", "Title"])
                .map(|name| name.split(" (").next().unwrap_or_default().to_string());
            (Some(title), journal.or(book_title))
        }
        None => (book_title, None),
    };
    let title = title.ok_or_else(|| invalid_response(PROVIDER.name, "the record has no title"))?;

    let mut patch = Patch {
        item_type: Some(item_type),
        ..Patch::default()
    };
    let issue = |name| text(article, &["Journal", "JournalIssue", name]);
    for (field, value) in [
        (TextField::Title, Some(title)),
        (TextField::ContainerTitle, container),
        (
            TextField::Publisher,
            text(article, &["Book", "Publisher", "PublisherName"]),
        ),
        (
            TextField::Volume,
            issue("Volume").or_else(|| text(article, &["Book", "Volume"])),
        ),
        (TextField::Issue, issue("Issue")),
        (TextField::Pages, pages(article)),
        (TextField::Edition, text(article, &["Book", "Edition"])),
        (
            TextField::Language,
            text(article, &["Language"]).and_then(|code| language(&code)),
        ),
        (TextField::Abstract, abstract_text(article)),
    ] {
        if value.is_some() {
            patch.text.insert(field, value);
        }
    }

    const DATES: [&[&str]; 4] = [
        &["ContributionDate"],
        &["Journal", "JournalIssue", "PubDate"],
        &["Book", "PubDate"],
        &["ArticleDate"],
    ];
    patch.issued = DATES
        .iter()
        .find_map(|path| date(at(article, path)?))
        .map(Some);

    let mut contributors = people(article);
    // The authors of a whole book did not necessarily write the chapter.
    contributors.extend(
        book.into_iter()
            .flat_map(people)
            .filter(|person| person.role == Role::Editor || item_type == ItemType::Book),
    );
    if !contributors.is_empty() {
        patch.contributors = Some(contributors);
    }

    let mut identifiers = vec![id.clone()];
    identifiers.extend(doi(record, article));
    if item_type == ItemType::Book {
        identifiers.extend(
            text(article, &["Book", "Isbn"])
                .and_then(|isbn| Identifier::new(Scheme::Isbn, &isbn).ok()),
        );
    }
    patch.identifiers = Some(identifiers);

    if let Some(place) = text(article, &["Book", "Publisher", "PublisherLocation"]) {
        patch.extra.insert("location".into(), place.into());
    }
    patch.extra.insert(
        SOURCE.into(),
        json!({ "provider": "pubmed", "identifier": id.normalized, "raw": body }),
    );
    Ok(patch)
}

/// Every response refers to an external DTD. Dropping the reference lets the parser keep rejecting
/// DTDs, and with them entity expansion. One with its own definitions stays and is rejected.
fn without_doctype(body: &str) -> String {
    if let Some((before, rest)) = body.split_once("<!DOCTYPE")
        && let Some((doctype, after)) = rest.split_once('>')
        && !doctype.contains('[')
    {
        return format!("{before}{after}");
    }
    body.to_string()
}

fn children<'a, 'i: 'a>(node: Node<'a, 'i>, name: &str) -> impl Iterator<Item = Node<'a, 'i>> {
    node.children()
        .filter(move |child| child.has_tag_name(name))
}

/// Follow direct children only: references repeat many of the article's own elements.
fn at<'a, 'i: 'a>(node: Node<'a, 'i>, path: &[&str]) -> Option<Node<'a, 'i>> {
    path.iter()
        .try_fold(node, |node, name| children(node, name).next())
}

fn text(node: Node, path: &[&str]) -> Option<String> {
    content(at(node, path)?)
}

/// All text in an element, without markup such as `<i>` and `<sub>`.
fn content(node: Node) -> Option<String> {
    let text: String = node
        .descendants()
        .filter(|node| node.is_text())
        .filter_map(|node| node.text())
        .collect();
    let text = collapse(&text);
    (!text.is_empty()).then_some(text)
}

/// PubMed ends titles with a period and puts translated ones in brackets.
fn title(text: &str) -> Option<String> {
    let text = if text.ends_with("..") {
        text
    } else {
        text.strip_suffix('.').unwrap_or(text)
    };
    let text = text
        .strip_prefix('[')
        .and_then(|text| text.strip_suffix(']'))
        .filter(|text| !text.contains(['[', ']']))
        .unwrap_or(text);
    (!text.is_empty() && text != "Not Available").then(|| text.to_string())
}

fn is_preprint(article: Node) -> bool {
    at(article, &["PublicationTypeList"]).is_some_and(|list| {
        children(list, "PublicationType").any(|kind| content(kind).as_deref() == Some("Preprint"))
    })
}

fn pages(article: Node) -> Option<String> {
    let part = |name| text(article, &["Pagination", name]);
    let pages = match (part("StartPage"), part("EndPage")) {
        (Some(start), Some(end)) if start != end => format!("{start}-{end}"),
        (start, _) => part("MedlinePgn").or(start)?,
    };
    // Ranges are shortened, as in `436-44`.
    let digits = |text: &str| !text.is_empty() && text.bytes().all(|byte| byte.is_ascii_digit());
    Some(match pages.split_once('-') {
        Some((start, end)) if end.len() < start.len() && digits(start) && digits(end) => {
            format!("{start}-{}{end}", &start[..start.len() - end.len()])
        }
        _ => pages,
    })
}

/// PubMed uses MARC codes. Those without a match here are kept.
fn language(code: &str) -> Option<String> {
    let language = match code {
        "und" | "mul" => return None,
        "eng" => "en",
        "ger" => "de",
        "fre" => "fr",
        "spa" => "es",
        "ita" => "it",
        "por" => "pt",
        "dut" => "nl",
        "pol" => "pl",
        "cze" => "cs",
        "rus" => "ru",
        "swe" => "sv",
        "dan" => "da",
        "chi" => "zh",
        "jpn" => "ja",
        code => code,
    };
    Some(language.to_string())
}

/// One line per section, starting with its label.
fn abstract_text(article: Node) -> Option<String> {
    let sections: Vec<String> = children(at(article, &["Abstract"])?, "AbstractText")
        .filter_map(|section| {
            let text = content(section)?;
            Some(match section.attribute("Label") {
                Some(label) if label != "UNLABELLED" => format!("{label}: {text}"),
                _ => text,
            })
        })
        .collect();
    (!sections.is_empty()).then(|| sections.join("\n"))
}

fn date(node: Node) -> Option<String> {
    let Some(year) = text(node, &["Year"]) else {
        return loose_date(&text(node, &["MedlineDate"])?);
    };
    let month =
        text(node, &["Month"]).and_then(|month| month_number(&month).or(month.parse().ok()));
    let day = text(node, &["Day"]).and_then(|day| day.parse().ok());
    date_string(year.parse().ok()?, month, day)
}

fn people(parent: Node) -> Vec<Contributor> {
    children(parent, "AuthorList")
        .flat_map(|list| {
            let role = match list.attribute("Type") {
                Some("editors") => Role::Editor,
                _ => Role::Author,
            };
            children(list, "Author")
                .filter(|author| author.attribute("ValidYN") != Some("N"))
                .filter_map(move |author| contributor(author, role))
        })
        .collect()
}

fn contributor(author: Node, role: Role) -> Option<Contributor> {
    let Some(last) = text(author, &["LastName"]) else {
        return Some(Contributor {
            literal: Some(text(author, &["CollectiveName"])?),
            ..unnamed(role)
        });
    };
    // Particles are part of the last name, as in `van der Maaten`.
    let split = if last.starts_with(char::is_lowercase) {
        names::natural(&last.split(' ').collect::<Vec<_>>(), role)
    } else {
        None
    };
    let mut person = split.unwrap_or_else(|| Contributor {
        family: Some(last),
        ..unnamed(role)
    });
    person.given = text(author, &["ForeName"]).or_else(|| text(author, &["Initials"]));
    person.suffix = text(author, &["Suffix"]);
    Some(person)
}

fn doi<'a, 'i: 'a>(record: Node<'a, 'i>, article: Node<'a, 'i>) -> Option<Identifier> {
    let listed = [at(record, &["PubmedData"]), Some(article)]
        .into_iter()
        .flatten()
        .filter_map(|node| at(node, &["ArticleIdList"]))
        .flat_map(|list| list.children())
        .filter(|node| node.attribute("IdType") == Some("doi"));
    let located = children(article, "ELocationID").filter(|node| {
        node.attribute("EIdType") == Some("doi") && node.attribute("ValidYN") != Some("N")
    });
    listed
        .chain(located)
        .find_map(|node| doi_identifier(&content(node)?))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Item;

    const DOCTYPE: &str = r#"<?xml version="1.0" ?>
<!DOCTYPE PubmedArticleSet PUBLIC "-//NLM//DTD PubMedArticle, 1st January 2025//EN" "https://dtd.nlm.nih.gov/ncbi/pubmed/out/pubmed_250101.dtd">"#;

    const ARTICLE: &str = r#"<PubmedArticleSet>
<PubmedArticle><MedlineCitation Status="MEDLINE">
  <PMID Version="1">26017442</PMID>
  <Article PubModel="Print">
    <Journal><ISSN IssnType="Electronic">1476-4687</ISSN>
      <JournalIssue CitedMedium="Internet"><Volume>521</Volume><Issue>7553</Issue>
        <PubDate><Year>2015</Year><Month>May</Month><Day>28</Day></PubDate></JournalIssue>
      <Title>Nature (London)</Title></Journal>
    <ArticleTitle>Deep <i>learning</i> &amp; H<sub>2</sub>O.</ArticleTitle>
    <Pagination><MedlinePgn>436-44</MedlinePgn></Pagination>
    <ELocationID EIdType="doi" ValidYN="Y">10.1038/other</ELocationID>
    <Abstract><AbstractText Label="AIM">One
      two.</AbstractText><AbstractText>Three.</AbstractText>
      <CopyrightInformation>No.</CopyrightInformation></Abstract>
    <AuthorList CompleteYN="Y">
      <Author ValidYN="Y"><LastName>LeCun</LastName><ForeName>Yann</ForeName><Initials>Y</Initials>
        <AffiliationInfo><Affiliation>NYU</Affiliation></AffiliationInfo></Author>
      <Author ValidYN="N"><LastName>Wrong</LastName></Author>
      <Author><LastName>van der Maaten</LastName><Initials>L</Initials><Suffix>Jr</Suffix></Author>
      <Author><CollectiveName>The Consortium</CollectiveName></Author></AuthorList>
    <Language>eng</Language>
    <PublicationTypeList><PublicationType>Journal Article</PublicationType></PublicationTypeList>
  </Article></MedlineCitation>
  <PubmedData>
    <ReferenceList><Reference><ArticleIdList>
      <ArticleId IdType="doi">10.1000/reference</ArticleId></ArticleIdList></Reference></ReferenceList>
    <ArticleIdList><ArticleId IdType="pubmed">26017442</ArticleId>
      <ArticleId IdType="doi">10.1038/nature14539</ArticleId></ArticleIdList>
  </PubmedData></PubmedArticle></PubmedArticleSet>"#;

    fn id(value: &str) -> Identifier {
        Identifier::new(Scheme::Pmid, value).unwrap()
    }

    fn item(pmid: &str, body: &str) -> Item {
        let patch = convert(&id(pmid), body).unwrap();
        assert_eq!(patch.extra[SOURCE]["raw"], body);
        let mut item = Item::new("id".into(), patch.item_type.unwrap(), "now".into());
        item.apply(&patch).unwrap();
        item
    }

    #[test]
    fn journal_article() {
        let item = item("PMID: 26017442", &format!("{DOCTYPE}\n{ARTICLE}"));
        assert_eq!(item.item_type, ItemType::JournalArticle);
        assert_eq!(item.title(), "Deep learning & H2O");
        for (field, expected) in [
            (TextField::ContainerTitle, "Nature"),
            (TextField::Volume, "521"),
            (TextField::Issue, "7553"),
            (TextField::Pages, "436-444"),
            (TextField::Language, "en"),
            (TextField::Abstract, "AIM: One two.\nThree."),
        ] {
            assert_eq!(item.text(field), Some(expected));
        }
        assert_eq!(item.issued.as_deref(), Some("2015-05-28"));
        let names: Vec<String> = item.contributors.iter().map(|c| c.display()).collect();
        assert_eq!(
            names,
            ["Yann LeCun", "L van der Maaten Jr", "The Consortium"]
        );
        assert_eq!(item.contributors[1].particle.as_deref(), Some("van der"));
        let ids: Vec<&str> = item
            .identifiers
            .iter()
            .map(|id| id.normalized.as_str())
            .collect();
        assert_eq!(ids, ["10.1038/nature14539", "26017442"]);
        assert_eq!(item.extra[SOURCE]["provider"], "pubmed");
        assert_eq!(item.extra[SOURCE]["identifier"], "26017442");
    }

    #[test]
    fn bookshelf_chapter() {
        let body = r#"<PubmedArticleSet><PubmedBookArticle><BookDocument>
  <PMID>20301295</PMID>
  <ArticleIdList><ArticleId IdType="bookaccession">NBK1116</ArticleId></ArticleIdList>
  <Book><Publisher><PublisherName>University of Washington</PublisherName>
      <PublisherLocation>Seattle (WA)</PublisherLocation></Publisher>
    <BookTitle>GeneReviews</BookTitle><PubDate><Year>1993</Year></PubDate>
    <AuthorList Type="editors"><Author><LastName>Adam</LastName><ForeName>Margaret P</ForeName></Author></AuthorList>
    <AuthorList Type="authors"><Author><LastName>Book</LastName></Author></AuthorList>
    <Isbn>9780306406157</Isbn></Book>
  <ArticleTitle>A Disorder</ArticleTitle>
  <AuthorList Type="authors"><Author><LastName>Bird</LastName><ForeName>Thomas D</ForeName></Author></AuthorList>
  <ContributionDate><Year>1998</Year><Month>10</Month><Day>23</Day></ContributionDate>
</BookDocument></PubmedBookArticle></PubmedArticleSet>"#;
        let item = item("20301295", body);
        assert_eq!(item.item_type, ItemType::Chapter);
        assert_eq!(item.title(), "A Disorder");
        assert_eq!(item.text(TextField::ContainerTitle), Some("GeneReviews"));
        assert_eq!(item.issued.as_deref(), Some("1998-10-23"));
        assert_eq!(item.extra["location"], "Seattle (WA)");
        let names: Vec<String> = item.contributors.iter().map(|c| c.display()).collect();
        assert_eq!(names, ["Thomas D Bird", "Margaret P Adam"]);
        assert_eq!(item.contributors[1].role, Role::Editor);
        // The ISBN identifies the book, not the chapter.
        assert_eq!(item.identifiers, [id("20301295")]);

        let whole = body.replace("<ArticleTitle>A Disorder</ArticleTitle>", "");
        let patch = convert(&id("20301295"), &whole).unwrap();
        assert_eq!(patch.item_type, Some(ItemType::Book));
        assert_eq!(patch.identifiers.unwrap().len(), 2);
        assert_eq!(patch.contributors.unwrap().len(), 3);
    }

    #[test]
    fn titles_dates_and_preprints() {
        assert_eq!(title("[A translation].").as_deref(), Some("A translation"));
        assert_eq!(title("[A] and [B].").as_deref(), Some("[A] and [B]"));
        assert_eq!(title("Why?").as_deref(), Some("Why?"));
        assert_eq!(title("And then...").as_deref(), Some("And then..."));
        assert_eq!(title("[Not Available]."), None);

        let body = ARTICLE
            .replace("Journal Article", "Preprint")
            .replace(
                "<Year>2015</Year><Month>May</Month><Day>28</Day>",
                "<MedlineDate>2015 May-Jun</MedlineDate>",
            )
            .replace("10.1038/nature14539", "10.48550/arXiv.1706.03762");
        let patch = convert(&id("26017442"), &body).unwrap();
        assert_eq!(patch.item_type, Some(ItemType::Preprint));
        assert_eq!(patch.issued, Some(Some("2015".into())));
        assert_eq!(patch.identifiers.unwrap()[1].scheme, Scheme::Arxiv);
    }

    #[test]
    fn missing_records_and_bad_responses() {
        let empty = format!("{DOCTYPE}<PubmedArticleSet></PubmedArticleSet>");
        // The second holds a different article than the one requested.
        for (pmid, body) in [("26017442", empty.as_str()), ("1", ARTICLE)] {
            let error = convert(&id(pmid), body).unwrap_err();
            assert_eq!(error.code, "identifier_not_found");
        }
        let entities = r#"<!DOCTYPE x [<!ENTITY a "b">]><PubmedArticleSet>&a;</PubmedArticleSet>"#;
        let untitled = ARTICLE.replace("ArticleTitle", "Other");
        for body in [
            "Too many requests",
            "<eFetchResult/>",
            entities,
            untitled.as_str(),
        ] {
            let error = convert(&id("26017442"), body).unwrap_err();
            assert_eq!(error.code, "invalid_response", "{body}");
        }
    }
}
