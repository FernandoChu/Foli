mod common;
use common::Sandbox;
use std::fs;

#[test]
fn formula_preview_commit_and_regeneration_are_independent() {
    let s = Sandbox::new();
    s.configure("# preserve\n[attachments]\ndirectory='~/PDFs'\n");
    let first = s.add(r#"{"type":"book","title":"One","key":"first","year":1980}"#);
    s.add(r#"{"type":"book","title":"Two","key":"second","year":1980}"#);
    let path = s.root().join("config/foli/config.toml");
    let args = [
        "formula", "--set", "year", "--id", "second", "--id", "first",
    ];
    let mut dry = args.to_vec();
    dry.push("--dry-run");
    let previous = fs::read(&path).unwrap();
    let preview = s.ok(&dry, "");
    assert_eq!(preview["preview"][1]["new"], "1980a");
    assert_eq!(preview["preview"][1]["collision"], true);
    s.run(&["formula", "--set", "unknown()", "--json"])
        .expect_error(2, "invalid_config");
    assert_eq!(fs::read(&path).unwrap(), previous);
    s.ok(&args, "");
    assert!(
        fs::read_to_string(&path)
            .unwrap()
            .starts_with("# preserve\n[attachments]\ndirectory='~/PDFs'")
    );
    let proposed = s.ok(&["regenerate", "second", "first"], "");
    assert_eq!(proposed["changes"], preview["preview"]);
    assert_eq!(s.ok(&["show", "first"], "")["key"], "first");
    s.ok(&["regenerate", "second", "first", "--apply"], "");
    let item = s.ok(&["show", "first"], "");
    assert_eq!(item["id"], first["id"]);
    assert_eq!(item["key"], "1980a");
    assert_eq!(item["aliases"][0], "first");
    assert!(s.read_bibliography().contains("1980a,"));
    assert_eq!(
        s.add(r#"{"type":"book","title":"New","year":1980}"#)["key"],
        "1980b"
    );
}

#[test]
fn key_conflicts_and_stale_overrides_get_machine_readable_warnings() {
    let s = Sandbox::new();
    s.add(r#"{"type":"book","title":"Test","key":"one","overrides":{"title":"{Test}"}}"#);
    let original = s.read_bibliography();
    let result = s
        .run_with(
            &["update", "one", "--stdin", "--json"],
            r#"{"title":"Other"}"#,
        )
        .expect(5)
        .json();
    assert_eq!(result["warnings"][0]["code"], "stale_override");
    assert_eq!(s.read_bibliography(), original);
    s.update("one", r#"{"overrides":{"title":null}}"#);
    s.add(r#"{"type":"book","title":"Other","key":"two"}"#);
    let keys = s.ok(
        &["formula", "--set", "'one'", "--id", "two", "--dry-run"],
        "",
    );
    assert_eq!(keys["preview"][0]["new"], "onea");
}
