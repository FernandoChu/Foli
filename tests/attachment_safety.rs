mod common;

use common::Sandbox;
use std::fs;

fn library() -> Sandbox {
    let s = Sandbox::new();
    s.add(r#"{"type":"book","title":"Shared Title","key":"one"}"#);
    s.add(r#"{"type":"book","title":"Shared Title","key":"two"}"#);
    fs::write(s.root().join("first.pdf"), "original").unwrap();
    fs::write(s.root().join("second.pdf"), "different paper").unwrap();
    s
}

#[test]
fn missing_paths_stay_reserved_even_when_another_item_gets_the_same_filename() {
    let s = library();
    let first = s.ok(&["attach", "one", "first.pdf"], "");
    let old_path = first["path"].as_str().unwrap();
    fs::rename(old_path, s.home().join("manually moved.pdf")).unwrap();
    let next = s.ok(&["attach", "two", "second.pdf"], "");
    assert_ne!(first["path"], next["path"]);
    assert!(!std::path::Path::new(old_path).exists());
    s.run(&["open", "one", "--json"])
        .expect_error(1, "attachment_missing");
}

#[test]
fn replacing_a_file_outside_foli_does_not_hide_the_original_when_reattached() {
    let s = library();
    let first = s.ok(&["attach", "one", "first.pdf"], "");
    let annotated = first["path"].as_str().unwrap();
    fs::write(annotated, "annotated edition").unwrap();
    let clean = s.ok(&["attach", "one", "first.pdf"], "");
    assert_eq!(fs::read_to_string(annotated).unwrap(), "annotated edition");
    assert_eq!(
        fs::read_to_string(clean["path"].as_str().unwrap()).unwrap(),
        "original"
    );
    assert_eq!(clean["attachments"].as_array().unwrap().len(), 2);
}

#[test]
fn changing_primary_on_repeat_reports_an_update_without_creating_a_file() {
    let s = library();
    s.ok(&["attach", "one", "first.pdf"], "");
    let second = s.ok(&["attach", "one", "second.pdf"], "");
    let change = s.ok(&["attach", "one", "second.pdf", "--primary"], "");
    assert_eq!(change["attachment"]["id"], second["attachment"]["id"]);
    assert_eq!(change["created"], false);
    assert_eq!(change["changed"], true);
    assert_eq!(change["attachment"]["primary"], true);
    let again = s.ok(&["attach", "one", "second.pdf", "--primary"], "");
    assert_eq!(again["changed"], false);
    assert_eq!(again["revision"], change["revision"]);
}

#[test]
fn empty_viewer_configuration_is_an_error() {
    let s = library();
    s.configure("[viewers]\npdf = []");
    s.ok(&["attach", "one", "first.pdf"], "");
    s.run(&["open", "one", "--json"])
        .expect_error(2, "invalid_config");
}
