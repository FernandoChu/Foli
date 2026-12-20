mod common;

use std::process::Command;

use common::{Sandbox, run, text};
use serde_json::json;

const DISPLAYED: &str = r#"{
    "type": "journal_article",
    "title": "Displayed Categories",
    "contributors": [{"given": "Benedikt", "family": "Ahrens"},
                     {"given": "Peter LeFanu", "family": "Lumsdaine"}],
    "year": 2019,
    "identifiers": [{"scheme": "arxiv", "value": "arXiv:1705.04296v2"}]
}"#;

#[test]
fn add_show_search_cite_and_export_work_without_a_terminal() {
    let sandbox = Sandbox::new();
    let added = sandbox.add(DISPLAYED);
    assert_eq!(added["created"], true);
    assert_eq!(added["revision"], 1);
    assert_eq!(added["key"], "ahrensDisplayedCategories2019");
    let id = text(&added["id"]);

    for selector in [id.as_str(), "ahrensDisplayedCategories2019"] {
        assert_eq!(sandbox.ok(&["show", selector], "")["id"], added["id"]);
    }
    assert_eq!(
        sandbox.search(&["displayed"]),
        ["ahrensDisplayedCategories2019"]
    );
    let cited = sandbox.ok(&["cite", &id, "--format", "latex"], "");
    assert_eq!(cited["citation"], "\\cite{ahrensDisplayedCategories2019}");
    let exported = sandbox
        .run(&["export", "--id", &id, "--output", "-"])
        .expect(0);
    assert!(
        exported
            .stdout
            .starts_with("@article{ahrensDisplayedCategories2019,\n")
    );
    assert!(sandbox.read_bibliography().ends_with(&exported.stdout));
}

#[test]
fn repeating_an_identifier_returns_the_existing_item() {
    let sandbox = Sandbox::new();
    let first = sandbox.add(DISPLAYED);
    let repeat = r#"{"type":"preprint","title":"Other title",
        "identifiers":[{"scheme":"arxiv","value":"https://arxiv.org/abs/1705.04296"}]}"#;
    let second = sandbox.add(repeat);
    assert_eq!(second["created"], false);
    assert_eq!(second["id"], first["id"]);
    assert_eq!(second["title"], "Displayed Categories");

    sandbox.ok(&["trash", &text(&first["id"])], "");
    let response = sandbox
        .run_with(&["add", "--stdin", "--json"], repeat)
        .expect(0)
        .json();
    assert_eq!(response["warnings"][0]["code"], "item_trashed");
    sandbox.ok(&["restore", &text(&first["id"])], "");

    sandbox.add(r#"{"type":"book","title":"B","identifiers":[{"scheme":"doi","value":"10.1/b"}]}"#);
    let both = r#"{"type":"book","title":"C","identifiers":[
        {"scheme":"doi","value":"10.1/B"},{"scheme":"arxiv","value":"1705.04296"}]}"#;
    let response = sandbox.run_with(&["add", "--stdin", "--json"], both);
    let response = response.expect_error(4, "ambiguous_match");
    assert_eq!(
        response["error"]["details"]["ids"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
}

#[test]
fn chapters_may_share_the_isbn_of_their_book() {
    let sandbox = Sandbox::new();
    for (kind, title, created) in [
        ("book", "Whole", true),
        ("chapter", "Part One", true),
        ("chapter", "Part Two", true),
        ("book", "Whole again", false),
    ] {
        let input = json!({ "type": kind, "title": title,
            "identifiers": [{ "scheme": "isbn", "value": "0-306-40615-2" }] });
        assert_eq!(
            sandbox.add(&input.to_string())["created"],
            created,
            "{title}"
        );
    }
}

#[test]
fn updates_change_only_supplied_fields_and_check_revisions() {
    let sandbox = Sandbox::new();
    let id = text(&sandbox.add(DISPLAYED)["id"]);
    let updated = sandbox.update(
        &id,
        r#"{"volume": 15, "extra": {"note": "n", "rating": 5}}"#,
    );
    assert_eq!(updated["revision"], 2);
    assert_eq!(updated["volume"], "15");
    assert_eq!(updated["title"], "Displayed Categories");
    assert_eq!(updated["contributors"].as_array().unwrap().len(), 2);

    let stale = ["update", &id, "--stdin", "--if-revision", "1", "--json"];
    let response = sandbox
        .run_with(&stale, r#"{"year":2020}"#)
        .expect_error(4, "stale_revision");
    assert_eq!(response["error"]["details"]["current_revision"], 2);

    let unchanged = sandbox.update(&id, r#"{"volume": "15"}"#);
    assert_eq!(
        (&unchanged["changed"], &unchanged["revision"]),
        (&json!(false), &json!(2))
    );

    let cleared = sandbox.update(&id, r#"{"volume": null, "extra": {"rating": null}}"#);
    assert_eq!(cleared["volume"], json!(null));
    assert_eq!(cleared["extra"], json!({ "note": "n" }));
    assert_eq!(cleared["year"], 2019);
}

#[test]
fn invalid_input_and_missing_items_have_documented_exit_codes() {
    let sandbox = Sandbox::new();
    let add = ["add", "--stdin", "--json"];
    for input in [
        "",
        "[]",
        r#"{"title":"T"}"#,
        r#"{"type":"book"}"#,
        r#"{"type":"novel","title":"T"}"#,
    ] {
        sandbox
            .run_with(&add, input)
            .expect_error(2, "invalid_input");
    }
    let bad_key = r#"{"type":"book","title":"T","key":"a b"}"#;
    sandbox
        .run_with(&add, bad_key)
        .expect_error(2, "invalid_input");
    sandbox
        .run(&["add", "--json"])
        .expect_error(2, "invalid_input");
    sandbox
        .run(&["search", "tag:", "--json"])
        .expect_error(2, "invalid_input");
    sandbox
        .run(&["export", "--output", "-", "--json"])
        .expect_error(2, "invalid_input");
    sandbox
        .run(&["frobnicate", "--json"])
        .expect_error(2, "usage");
    sandbox.run(&["--json"]).expect_error(2, "usage");

    let missing = "00000000-0000-4000-8000-000000000000";
    for selector in ["nobody1999", missing] {
        sandbox
            .run(&["show", selector, "--json"])
            .expect_error(3, "item_not_found");
        sandbox
            .run(&["trash", selector, "--json"])
            .expect_error(3, "item_not_found");
        sandbox
            .run(&["cite", selector, "--json"])
            .expect_error(3, "item_not_found");
        sandbox
            .run_with(&["update", selector, "--stdin", "--json"], "{}")
            .expect_error(3, "item_not_found");
    }
    // Selection is exact, never fuzzy.
    sandbox.add(DISPLAYED);
    sandbox
        .run(&["show", "ahrens", "--json"])
        .expect_error(3, "item_not_found");

    let plain = sandbox.run(&["show", "nobody1999"]).expect(3);
    assert!(plain.stdout.is_empty());
    assert!(plain.stderr.contains("item_not_found"));
}

#[test]
fn help_is_available_and_no_command_shows_usage() {
    let sandbox = Sandbox::new();
    assert!(
        sandbox
            .run(&["--help"])
            .expect(0)
            .stdout
            .contains("Exit codes")
    );
    for command in [
        "add",
        "show",
        "update",
        "search",
        "cite",
        "export",
        "attach",
        "attachment",
        "open",
        "trash",
        "restore",
        "merge",
    ] {
        assert!(
            sandbox
                .run(&[command, "--help"])
                .expect(0)
                .stdout
                .contains("Usage")
        );
    }
    let usage = sandbox.run(&[]).expect(2);
    assert!(usage.stderr.contains("Usage"));
    assert!(usage.stdout.is_empty());
}

#[test]
fn reads_and_dry_runs_do_not_create_anything() {
    let sandbox = Sandbox::new();
    assert!(sandbox.search(&[]).is_empty());
    let planned = sandbox.ok(&["add", "--stdin", "--dry-run"], DISPLAYED);
    assert_eq!(planned["dry_run"], true);
    assert_eq!(planned["id"], json!(null));
    assert_eq!(planned["key"], "ahrensDisplayedCategories2019");
    assert!(!sandbox.data().exists());
    assert!(!sandbox.bibliography().exists());

    let id = text(&sandbox.add(DISPLAYED)["id"]);
    sandbox.add(r#"{"type":"book","title":"Other","key":"other"}"#);
    let bibliography = sandbox.read_bibliography();
    let planned = sandbox.ok(
        &["update", &id, "--stdin", "--dry-run"],
        r#"{"title":"New","key":"new"}"#,
    );
    assert_eq!(
        (&planned["title"], &planned["key"]),
        (&json!("New"), &json!("new"))
    );
    sandbox.ok(&["trash", &id, "--dry-run"], "");
    sandbox.ok(&["merge", &id, "other", "--dry-run"], "");

    let item = sandbox.ok(&["show", &id], "");
    assert_eq!(
        (&item["title"], &item["revision"]),
        (&json!("Displayed Categories"), &json!(1))
    );
    assert_eq!(item["deleted_at"], json!(null));
    assert_eq!(sandbox.search(&[]).len(), 2);
    assert_eq!(sandbox.read_bibliography(), bibliography);
}

#[test]
fn keys_stay_fixed_and_collisions_get_suffixes() {
    let sandbox = Sandbox::new();
    let item = |title: &str| {
        json!({ "type": "book", "title": title, "year": 2001,
            "contributors": [{ "family": "Doe" }] })
        .to_string()
    };
    assert_eq!(sandbox.add(&item("Same Title"))["key"], "doeSameTitle2001");
    assert_eq!(
        sandbox.add(&item("Same: Title"))["key"],
        "doeSameTitle2001a"
    );
    // Keys differing only by case would collide in BibTeX.
    assert_eq!(sandbox.add(&item("SAME title"))["key"], "doeSAMETitle2001b");

    sandbox.update("doeSameTitle2001", r#"{"title":"Changed"}"#);
    sandbox.configure("[citekeys]\nformula = \"auth + '-' + year\"\n");
    assert_eq!(
        sandbox.ok(&["show", "doeSameTitle2001"], "")["title"],
        "Changed"
    );
    assert_eq!(sandbox.add(&item("Third"))["key"], "Doe-2001");

    // A subset export keeps the suffix.
    let subset = sandbox
        .run(&["export", "--id", "doeSameTitle2001a"])
        .expect(0);
    assert!(subset.stdout.starts_with("@book{doeSameTitle2001a,"));

    sandbox.configure("[citekeys]\nformula = \"auth.trim\"\n");
    sandbox
        .run_with(&["add", "--stdin", "--json"], &item("Fourth"))
        .expect_error(2, "invalid_config");
}

#[test]
fn renamed_keys_remain_aliases_and_reserved() {
    let sandbox = Sandbox::new();
    let id = text(&sandbox.add(DISPLAYED)["id"]);
    let old = "ahrensDisplayedCategories2019";
    let rename = ["update", &id, "--stdin", "--json"];
    let response = sandbox
        .run_with(&rename, r#"{"key":"displayed"}"#)
        .expect(0)
        .json();
    assert_eq!(response["warnings"][0]["code"], "key_renamed");
    assert_eq!(response["data"]["key"], "displayed");
    assert_eq!(response["data"]["aliases"], json!([old]));

    assert_eq!(sandbox.ok(&["show", old], "")["id"], json!(id));
    assert_eq!(sandbox.search(&[old]), ["displayed"]);
    assert_eq!(sandbox.search(&[&format!("key:{old}")]), ["displayed"]);

    // Nobody else can claim the old key, with any capitalization, even while it is in the trash.
    sandbox.ok(&["trash", "displayed"], "");
    for key in [old, "AHRENSdisplayedcategories2019", "displayed"] {
        let input = json!({ "type": "book", "title": "T", "key": key }).to_string();
        let response = sandbox.run_with(&["add", "--stdin", "--json"], &input);
        let response = response.expect_error(4, "key_taken");
        assert_eq!(response["error"]["details"]["id"], json!(id));
    }
    let similar = r#"{"type":"book","title":"Displayed Categories","year":2019,
        "contributors":[{"family":"Ahrens"}]}"#;
    assert_eq!(
        sandbox.add(similar)["key"],
        "ahrensDisplayedCategories2019a"
    );

    // Going back to a former key swaps the two.
    sandbox.ok(&["restore", "displayed"], "");
    let back = sandbox.update(&id, &json!({ "key": old }).to_string());
    assert_eq!(
        (&back["key"], &back["aliases"]),
        (&json!(old), &json!(["displayed"]))
    );
}

#[test]
fn a_case_only_rename_keeps_the_former_spelling() {
    let sandbox = Sandbox::new();
    // Some providers send titles in capitals, which the key formula copies.
    let shouting = r#"{"type":"journal_article","title":"THE RISE AND FALL OF PHILOSOPHY",
        "year":2007,"contributors":[{"family":"Kauppinen"}]}"#;
    let id = text(&sandbox.add(shouting)["id"]);
    let old = "kauppinenRISEFALLPHILOSOPHY2007";
    let new = "kauppinenRiseFallPhilosophy2007";
    assert_eq!(sandbox.ok(&["show", &id], "")["key"], old);
    sandbox.update(&id, r#"{"title":"The Rise and Fall of Philosophy"}"#);
    sandbox.ok(&["regenerate", &id, "--apply"], "");

    let item = sandbox.ok(&["show", old], "");
    assert_eq!(
        (&item["key"], &item["aliases"]),
        (&json!(new), &json!([old]))
    );
    assert!(
        sandbox
            .read_bibliography()
            .contains(&format!("ids = {{{old}}}"))
    );
    // Both spellings belong to the same reference, so the library is consistent.
    assert!(sandbox.ok(&["check"], "")["ok"].as_bool().unwrap());

    // Other references still cannot claim either spelling in any capitalization.
    for key in [old, new, "KAUPPINENrisefallphilosophy2007"] {
        let input = json!({ "type": "book", "title": "T", "key": key }).to_string();
        let response = sandbox.run_with(&["add", "--stdin", "--json"], &input);
        assert_eq!(
            response.expect_error(4, "key_taken")["error"]["details"]["id"],
            json!(id)
        );
    }

    // An explicit case-only rename back swaps the two spellings.
    let back = sandbox.update(&id, &json!({ "key": old }).to_string());
    assert_eq!(
        (&back["key"], &back["aliases"]),
        (&json!(old), &json!([new]))
    );
    assert!(sandbox.ok(&["check"], "")["ok"].as_bool().unwrap());
}

#[test]
fn trash_hides_items_and_restore_brings_them_back() {
    let sandbox = Sandbox::new();
    let key = "ahrensDisplayedCategories2019";
    sandbox.add(DISPLAYED);
    let trashed = sandbox.ok(&["trash", key], "");
    assert!(trashed["deleted_at"].is_string());
    assert!(sandbox.search(&[]).is_empty());
    assert_eq!(sandbox.search(&["--trash"]), [key]);
    assert!(!sandbox.read_bibliography().contains(key));
    assert_eq!(sandbox.ok(&["trash", key], "")["changed"], false);
    sandbox
        .run_with(&["update", key, "--stdin", "--json"], "{}")
        .expect_error(4, "item_trashed");
    sandbox
        .run(&["export", "--id", key, "--json"])
        .expect_error(4, "item_trashed");

    sandbox.ok(&["restore", key], "");
    assert_eq!(sandbox.search(&[]), [key]);
    assert!(sandbox.read_bibliography().contains(key));
}

#[test]
fn merge_moves_keys_identifiers_and_relations() {
    let sandbox = Sandbox::new();
    let target = text(&sandbox.add(DISPLAYED)["id"]);
    let source = sandbox.add(
        r#"{"type":"journal_article","title":"Displayed categories","key":"copy","volume":"15",
            "identifiers":[{"scheme":"doi","value":"10.23638/LMCS-15(1:20)2019"}]}"#,
    );
    let source = text(&source["id"]);
    sandbox.update("copy", r#"{"key":"copy2"}"#);
    sandbox.add(
        r#"{"type":"preprint","title":"Draft","key":"draft",
            "relations":[{"type":"is_preprint_of","target":"copy2"},
                         {"type":"is_related_to","target":"ahrensDisplayedCategories2019"}]}"#,
    );
    sandbox.update(
        &target,
        r#"{"relations":[{"type":"is_related_to","target":"copy"}]}"#,
    );

    // The titles differ, so merging needs confirmation.
    let merge = ["merge", target.as_str(), source.as_str(), "--json"];
    let response = sandbox.run(&merge).expect_error(4, "merge_conflict");
    assert_eq!(
        response["error"]["details"]["conflicts"][0]["field"],
        "title"
    );
    let preview = sandbox.ok(&["merge", &target, &source, "--dry-run"], "");
    assert_eq!(preview["conflicts"].as_array().unwrap().len(), 1);

    let merged = sandbox.ok(&["merge", &target, &source, "--keep-target"], "");
    assert_eq!(merged["id"], json!(target));
    assert_eq!(merged["title"], "Displayed Categories");
    assert_eq!(merged["volume"], "15");
    assert_eq!(merged["key"], "ahrensDisplayedCategories2019");
    let mut aliases: Vec<String> = merged["aliases"]
        .as_array()
        .unwrap()
        .iter()
        .map(text)
        .collect();
    aliases.sort();
    assert_eq!(aliases, ["copy", "copy2"]);
    assert_eq!(merged["identifiers"].as_array().unwrap().len(), 2);
    assert_eq!(merged["relations"], json!([])); // it pointed at the merged item

    // Old UUIDs and keys lead to the survivor, and the keys stay reserved.
    for selector in [source.as_str(), "copy", "copy2"] {
        assert_eq!(sandbox.ok(&["show", selector], "")["id"], json!(target));
    }
    let claim = r#"{"type":"book","title":"T","key":"copy"}"#;
    sandbox
        .run_with(&["add", "--stdin", "--json"], claim)
        .expect_error(4, "key_taken");
    let draft = sandbox.ok(&["show", "draft"], "");
    for relation in draft["relations"].as_array().unwrap() {
        assert_eq!(relation["target"], json!(target));
    }
    assert_eq!(draft["relations"].as_array().unwrap().len(), 2);
    assert_eq!(sandbox.search(&["displayed"]).len(), 1);
    sandbox
        .run(&["merge", &target, "copy", "--json"])
        .expect_error(2, "invalid_input");
}

#[test]
fn relations_reject_self_links_and_duplicates() {
    let sandbox = Sandbox::new();
    sandbox.add(r#"{"type":"book","title":"One","key":"one"}"#);
    sandbox.add(r#"{"type":"book","title":"Two","key":"two"}"#);
    let link = r#"{"relations":[{"type":"is_version_of","target":"one"},
                                {"type":"is_version_of","target":"one"}]}"#;
    let linked = sandbox.update("two", link);
    assert_eq!(linked["relations"].as_array().unwrap().len(), 1);
    assert_eq!(linked["relations"][0]["target_key"], "one");
    sandbox
        .run_with(&["update", "one", "--stdin", "--json"], link)
        .expect_error(2, "invalid_input");
    // Output can be sent back as input.
    let same = json!({ "relations": linked["relations"] }).to_string();
    assert_eq!(sandbox.update("two", &same)["changed"], false);
}

#[test]
fn search_filters_and_sorts() {
    let sandbox = Sandbox::new();
    for input in [
        r#"{"type":"book","key":"b","title":"Volume 10","year":1990,
            "contributors":[{"family":"Gödel"},{"role":"editor","family":"Knuth"}]}"#,
        r#"{"type":"book","key":"a","title":"volume 9","year":1985,
            "contributors":[{"family":"Zorn"}],"abstract":"On neural networks"}"#,
        r#"{"type":"thesis","key":"c","title":"Networks, neural","contributors":[{"family":"Abel"}]}"#,
    ] {
        sandbox.add(input);
    }
    assert_eq!(sandbox.search(&["godel"]), ["b"]);
    assert_eq!(sandbox.search(&["author:knuth"]), ["b"]);
    assert_eq!(sandbox.search(&["title:knuth"]), Vec::<String>::new());
    assert_eq!(sandbox.search(&["\"neural networks\""]), ["a"]);
    assert_eq!(sandbox.search(&["neural", "netw"]), ["c", "a"]);
    assert_eq!(sandbox.search(&["year:1980..1989"]), ["a"]);
    assert_eq!(sandbox.search(&["year:1986.."]), ["b"]);
    assert_eq!(sandbox.search(&["type:thesis"]), ["c"]);

    assert_eq!(sandbox.search(&["--sort", "title"]), ["c", "a", "b"]);
    assert_eq!(
        sandbox.search(&["--sort", "title", "--desc"]),
        ["b", "a", "c"]
    );
    assert_eq!(sandbox.search(&["--sort", "author"]), ["c", "b", "a"]);
    assert_eq!(sandbox.search(&["--sort", "year"]), ["a", "b", "c"]);
    assert_eq!(
        sandbox.search(&["--sort", "year", "--desc"]),
        ["b", "a", "c"]
    );
    assert_eq!(sandbox.search(&["--sort", "added"]), ["b", "a", "c"]);

    let page = sandbox.ok(
        &["search", "--sort", "key", "--limit", "1", "--offset", "1"],
        "",
    );
    assert_eq!(
        (&page["total"], &page["items"][0]["key"]),
        (&json!(3), &json!("b"))
    );

    sandbox.update("a", r#"{"title":"Renamed"}"#);
    assert_eq!(sandbox.search(&["renamed"]), ["a"]);
    assert_eq!(sandbox.search(&["volume"]), ["b"]);
}

#[test]
fn parallel_writers_do_not_lose_updates() {
    let sandbox = Sandbox::new();
    sandbox.configure("lock_timeout_ms = 60000\n");
    let count = 8;
    std::thread::scope(|scope| {
        for _ in 0..count {
            scope.spawn(|| {
                sandbox.add(r#"{"type":"book","title":"Race","contributors":[{"family":"Doe"}]}"#);
            });
        }
    });
    let mut keys = sandbox.search(&[]);
    keys.sort();
    keys.dedup();
    assert_eq!(keys.len(), count);
    assert_eq!(sandbox.read_bibliography().matches("@book{").count(), count);
}

#[test]
fn a_locked_library_is_reported_as_busy() {
    let sandbox = Sandbox::new();
    sandbox.configure("lock_timeout_ms = 50\n");
    sandbox.add(DISPLAYED);
    let lock = std::fs::File::open(sandbox.data().join("library.lock")).unwrap();
    lock.lock().unwrap();
    let response = sandbox
        .run_with(
            &["add", "--stdin", "--json"],
            r#"{"type":"book","title":"T"}"#,
        )
        .expect_error(4, "library_busy");
    assert_eq!(response["error"]["retryable"], true);
    assert_eq!(sandbox.search(&[]).len(), 1); // reads do not wait for the lock
}

#[test]
fn defaults_follow_home_when_xdg_variables_are_unset() {
    let sandbox = Sandbox::new();
    let mut command = Command::new(env!("CARGO_BIN_EXE_foli"));
    command
        .args(["add", "--stdin"])
        .env_clear()
        .env("HOME", sandbox.home());
    run(command, DISPLAYED).expect(0);
    assert!(
        sandbox
            .home()
            .join(".local/share/foli/library.sqlite3")
            .exists()
    );
    assert!(sandbox.bibliography().exists());
}
