mod common;
use common::Sandbox;

const BIB: &str = r#"@article{category,
 title = {The {HoTT} of $\infty$-Categories},
 author = {de la Cruz, Jr., José and {Category Theory Group}},
 year = {2020}, doi = {10.1000/example}
}
@article{broken, title = {missing
@book missing-open
@book{second, title = {Algebra}, author = {Knuth, Donald}, date = {2021-05}}
"#;

#[test]
fn bibliography_round_trip_preserves_raw_entries_and_recovers_at_bad_boundaries() {
    let s = Sandbox::new();
    let args = ["import", "--format", "biblatex", "--stdin", "--json"];
    let mut preview = args.to_vec();
    preview.push("--dry-run");
    let result = s.run_with(&preview, BIB).expect_error(5, "partial_import");
    assert_eq!(result["data"]["created"], 2);
    assert_eq!(result["data"]["failed"], 2);
    assert!(result["data"]["results"][0]["data"]["id"].is_null());
    assert!(!s.data().exists());
    assert!(!s.bibliography().exists());
    let saved = s.run_with(&args, BIB).expect_error(5, "partial_import");
    let rows = saved["data"]["results"].as_array().unwrap();
    assert_eq!(rows.len(), 4);
    assert_eq!(rows[0]["data"]["key"], "category");
    let author = &rows[0]["data"]["contributors"][0];
    assert_eq!(author["particle"], "de la");
    assert_eq!(author["suffix"], "Jr.");
    assert_eq!(
        rows[0]["data"]["contributors"][1]["literal"],
        "Category Theory Group"
    );
    assert_eq!(rows[1]["error"]["code"], "invalid_entry");
    assert_eq!(rows[2]["error"]["code"], "invalid_entry");
    assert_eq!(rows[3]["data"]["issued"], "2021-05");
    assert_eq!(s.search(&[]).len(), 2);
    let latex = r#"The {HoTT} of $\infty$-Categories"#;
    assert!(s.read_bibliography().contains(latex));
    let bibtex = s
        .run(&["export", "--format", "bibtex", "--output", "-"])
        .expect(0)
        .stdout;
    assert!(bibtex.contains(latex));
    assert!(
        s.ok(&["history", "category"], "")["history"][0]["source"]["raw"]
            .as_str()
            .unwrap()
            .contains(latex)
    );
    let retry = s.run_with(&args, BIB).expect(5).json();
    assert_eq!(retry["data"]["created"], 0);
    assert_eq!(retry["data"]["failed"], 2);
    assert_eq!(s.search(&[]).len(), 2);
    assert_eq!(
        s.ok(&["add", "https://doi.org/10.1000/EXAMPLE"], "")["created"],
        false
    );
}

#[test]
fn conflicts_do_not_leak_partial_records_and_duplicates_are_visible() {
    let s = Sandbox::new();
    let result = s
        .run_with(
            &["import", "--stdin", "--json"],
            r#"
        @book{foo, title={Groups}, author={Smith, John}, year=2001}
        @book{Foo, title={Should roll back}}
        @book{, title={Groups!}, author={Smith, John}, year=2001}
        @book{bar, title={Different}}
    "#,
        )
        .expect_error(5, "partial_import");
    assert_eq!(result["data"]["results"][1]["error"]["code"], "key_taken");
    assert!(
        result["warnings"]
            .as_array()
            .unwrap()
            .iter()
            .any(|w| w["code"] == "possible_duplicate")
    );
    assert_eq!(s.search(&[]).len(), 3);
    assert!(s.search(&["roll"]).is_empty());
    assert!(!s.read_bibliography().contains("Should roll back"));
}

#[test]
fn mixed_identifier_retries_use_existing_records_without_network() {
    let s = Sandbox::new();
    let item=s.add(r#"{"type":"preprint","key":"paper","title":"Hello","identifiers":[{"scheme":"arxiv","value":"1706.03762"}]}"#);
    let result = s
        .run_with(
            &["import", "--format", "identifiers", "--stdin", "--json"],
            "1706.03762\nno such ID\nhttps://arxiv.org/pdf/1706.03762v2.pdf",
        )
        .expect_error(5, "partial_import");
    let rows = &result["data"]["results"];
    assert_eq!(rows[0]["data"]["id"], item["id"]);
    assert_eq!(rows[2]["data"]["created"], false);
    assert!(rows[1]["error"].is_object());
    assert_eq!(s.search(&[]).len(), 1);
}
