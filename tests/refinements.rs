//! Cross-feature checks with real CLI processes and isolated libraries.
mod common;
use common::{Sandbox, run, text};
use serde_json::{Value, json};
use std::fs;

const A: &str = r##"{"type":"book","key":"a","title":"Algorithms","year":1980,"contributors":[{"family":"Knuth","given":"Donald"}],"tags":["Logic","Topics"],"collections":["Thesis/Part One","Thesis/Part Two"],"notes":"# Private\n\nCafé studies","reading_status":"reading"}"##;
const B: &str = r#"{"type":"book","key":"b","title":"Diagrams","year":1980,"collections":["Thesis appendix"],"tags":["Logic"]}"#;

#[test]
fn metadata_and_parent_memberships_are_searchable_and_undo_together() {
    let s = Sandbox::new();
    s.add(A);
    s.add(B);
    assert_eq!(
        s.search(&["tag:logic is:reading collection:thesis note:cafe"]),
        ["a"]
    );
    assert_eq!(s.search(&["collection:\"Thesis/Part Two\""]), ["a"]);
    assert_eq!(s.search(&["topics studies"]), ["a"]);
    assert_eq!(
        s.ok(&["collections"], "")["collections"][0],
        json!({"name":"Thesis","count":1})
    );
    assert_eq!(s.ok(&["tags"], "")["tags"][0]["count"], 2);
    let patch = r#"{"reading_status":"read","add_tags":["Important","important"],"remove_tags":["LOGIC"],"add_collections":["New work"],"notes":"changed"}"#;
    s.ok(&["update", "a", "b", "--stdin", "--dry-run"], patch);
    assert_eq!(s.search(&["tag:logic"]), ["a", "b"]);
    s.ok(&["update", "a", "b", "--stdin"], patch);
    assert_eq!(
        s.search(&["tag:important is:read collection:\"New work\""]),
        ["a", "b"]
    );
    assert!(s.search(&["tag:logic"]).is_empty());
    s.ok(&["undo"], "");
    assert_eq!(s.search(&["tag:logic note:studies"]), ["a"]);
    assert_eq!(s.search(&["is:unread"]), ["b"]);
    s.ok(&["check", "--rebuild-index"], "");
    assert_eq!(s.search(&["cafe"]), ["a"]);
    for bad in [
        r#"{"collections":["Thesis//Part"]}"#,
        r#"{"tags":["  "]}"#,
        r#"{"reading_status":"finished"}"#,
    ] {
        s.run_with(&["update", "a", "--stdin"], bad).expect(2);
    }
}

#[test]
fn saved_searches_re_evaluate_and_preserve_filters_and_order_without_pagination() {
    let s = Sandbox::new();
    s.add(A);
    s.add(B);
    assert_eq!(s.search(&["algoritmhs", "--fuzzy"]), ["a"]);
    assert!(s.search(&["algoritmhs"]).is_empty());
    assert!(s.search(&["\"algoritmhs\"", "--fuzzy"]).is_empty());
    assert!(s.search(&["tag:logci", "--fuzzy"]).is_empty());
    assert_eq!(
        s.search(&[
            "tag:logic",
            "--sort",
            "year",
            "--secondary",
            "title",
            "--secondary-desc",
            "--save",
            "Reading list",
            "--limit",
            "1"
        ]),
        ["b"]
    );
    s.add(r#"{"type":"book","title":"Models","key":"c","tags":["Logic"],"year":1980}"#);
    assert_eq!(s.search(&["--saved", "Reading list"]), ["c", "b", "a"]);
    assert_eq!(
        s.search(&["--saved", "Reading list", "is:unread"]),
        ["c", "b"]
    );
    s.ok(&["saved", "--remove", "Reading list", "--dry-run"], "");
    assert_eq!(
        s.ok(&["saved"], "")["searches"].as_array().unwrap().len(),
        1
    );
    s.ok(&["saved", "--remove", "Reading list"], "");
    s.run(&["search", "--saved", "Reading list", "--json"])
        .expect_error(3, "search_not_found");
}

#[test]
fn collection_profiles_track_membership_and_protect_empty_views() {
    let s = Sandbox::new();
    s.configure("[[exports]]\nscope='all'\nformat='biblatex'\npath='~/Library.bib'\n[[exports]]\ncollection='Thesis'\nformat='bibtex'\npath='~/main.bib'");
    s.add(A);
    s.add(B);
    let output = || fs::read_to_string(s.home().join("main.bib")).unwrap();
    assert_eq!(output().matches("@book{a,").count(), 1);
    assert!(!output().contains("@book{b,"));
    assert!(s.read_bibliography().contains("@book{b,"));
    s.update("a", r#"{"collections":[]}"#);
    assert!(!output().contains("@book"));
    let result = s.ok(&["export", "--collection", "Thesis"], "");
    assert_eq!(result["content"], "");
    s.update("b", r#"{"add_collections":["Thesis/Child"]}"#);
    assert!(output().contains("@book{b,"));
    s.ok(&["trash", "b"], "");
    assert!(!output().contains("@book"));
    s.ok(&["restore", "b"], "");
    assert!(output().contains("@book{b,"));
    assert_eq!(s.ok(&["check"], "")["issues"], json!([]));
}

#[test]
fn new_formats_and_editor_citations_are_private_and_deterministic() {
    let s = Sandbox::new();
    s.add(A);
    s.add(B);
    let export = |format: &str| {
        text(
            &s.ok(
                &["export", "--format", format, "--collection", "Thesis"],
                "",
            )["content"],
        )
    };
    for format in ["csl-json", "ris", "text", "bibtex", "biblatex"] {
        let result = export(format);
        assert_eq!(result, export(format));
        assert!(result.contains("Algorithms") && !result.contains("Diagrams"));
        for private in ["Private", "studies", "Part Two", "Topics"] {
            assert!(!result.contains(private));
        }
    }
    let csl: Value = serde_json::from_str(&export("csl-json")).unwrap();
    assert_eq!(csl[0]["id"], "a");
    assert_eq!(csl[0]["author"][0]["family"], "Knuth");
    assert_eq!(csl[0]["issued"]["date-parts"][0][0], 1980);
    let ris = export("ris");
    assert!(ris.starts_with("TY  - BOOK") && ris.contains("ER  -"));
    assert_eq!(
        s.ok(&["cite", "b", "a", "--format", "pandoc"], "")["citation"],
        "[@b; @a]"
    );
}

#[test]
fn markdown_roundtrips_through_stdin_and_external_editor() {
    let s = Sandbox::new();
    s.add(A);
    let note = "# Heading\n\n- α\n- **Bold**\n";
    s.ok(&["note", "a", "--stdin"], note);
    assert_eq!(s.run(&["note", "a"]).stdout, note);
    let mut cmd = s.command(&["note", "a", "--edit", "--json"]);
    cmd.env("EDITOR", "/bin/sh -c 'echo appended >> \"$1\"' editor");
    run(cmd, "").expect(0);
    assert_eq!(s.run(&["note", "a"]).stdout, format!("{note}appended\n"));
    assert_eq!(s.search(&["note:appended"]), ["a"]);
    s.run_with(&["note", "a", "--stdin", "--if-revision", "1"], "lost")
        .expect(4);
    assert_eq!(s.search(&["note:appended"]), ["a"]);
}

#[test]
fn metadata_only_book_imports_deduplicate_without_network_or_pdf_requests() {
    let s = Sandbox::new();
    s.add(r#"{"key":"chapter","title":"An excerpt","type":"chapter","identifiers":[{"scheme":"isbn","value":"0201038013"}]}"#);
    let book=s.add(r#"{"key":"book","title":"Book","type":"book","identifiers":[{"scheme":"isbn","value":"0201038013"}]}"#);
    assert_eq!(s.ok(&["add", "9780201038019"], "")["id"], book["id"]);
    assert!(
        s.ok(&["downloads"], "")["downloads"]
            .as_array()
            .unwrap()
            .is_empty()
    );
}

#[test]
fn pdf_text_is_separate_opt_in_and_removed_when_detached() {
    let s = Sandbox::new();
    s.add(A);
    let file = s.root().join("scan.pdf");
    fs::write(&file, b"local fixture").unwrap();
    s.ok(&["attach", "a", file.to_str().unwrap()], "");
    let mut cmd = s.command(&["index-pdf", "a", "--json"]);
    let tools = s.root().join("local tools");
    fs::create_dir(&tools).unwrap();
    let script = tools.join("pdftotext");
    fs::write(
        &script,
        "#!/bin/sh\necho 'Banach spaces 10.1234/demo. More 10.1234/demo.'\n",
    )
    .unwrap();
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(&script, fs::Permissions::from_mode(0o700)).unwrap();
    cmd.env("PATH", &tools);
    assert_eq!(run(cmd, "").expect(0).json()["data"]["indexed"], 1);
    assert!(s.search(&["banach"]).is_empty());
    assert_eq!(s.search(&["pdf:\"Banach spaces\""]), ["a"]);
    assert_eq!(s.search(&["banach tag:logic", "--full-text"]), ["a"]);
    assert!(!s.ok(&["show", "a"], "").to_string().contains("Banach"));
    let mut cmd = s.command(&["extract-doi", file.to_str().unwrap(), "--json"]);
    cmd.env("PATH", &tools);
    assert_eq!(
        run(cmd, "").expect(0).json()["data"]["dois"],
        json!(["10.1234/demo"])
    );
    s.ok(&["attachment", "remove", "a", "1"], "");
    assert!(s.search(&["pdf:banach"]).is_empty());
}
