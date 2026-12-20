mod common;
use common::Sandbox;
use rusqlite::Connection;
use std::fs;
use std::path::Path;

const ONE: &str = r#"{"type":"book","key":"one","title":"Algebra","year":2019,"publisher":"Press","extra":{"note":"first"}}"#;
const TWO: &str = r#"{"type":"book","key":"two","title":"Groups","year":2020}"#;

fn database(s: &Sandbox) -> Connection {
    Connection::open(s.data().join("library.sqlite3")).unwrap()
}
fn pair() -> Sandbox {
    let s = Sandbox::new();
    s.add(ONE);
    s.add(TWO);
    s
}

#[test]
fn undo_is_persistent_atomic_and_revision_checked() {
    let s = pair();
    let original = s.read_bibliography();
    let patch = r#"{"publisher":"New","year":2026,"extra":{"note":"changed"}}"#;
    s.ok(&["update", "one", "two", "--stdin"], patch);
    let after = s.read_bibliography();
    assert!(after.contains("New"));
    let first = s.ok(&["undo", "--dry-run"], "");
    assert_eq!(first["action"], "update");
    assert_eq!(s.read_bibliography(), after);
    s.ok(&["trash", "one", "one", "two"], "");
    assert_eq!(s.search(&["--trash"]).len(), 2);
    s.run(&[
        "undo",
        "--if-action",
        first["token"].as_str().unwrap(),
        "--json",
    ])
    .expect_error(4, "undo_changed");
    s.ok(&["restore", "one", "two"], "");
    s.ok(&["undo"], "");
    assert!(s.search(&[]).is_empty());
    s.ok(&["undo"], "");
    assert_eq!(s.read_bibliography(), after);
    s.ok(
        &["undo", "--if-action", first["token"].as_str().unwrap()],
        "",
    );
    assert_eq!(s.read_bibliography(), original);
    assert_eq!(s.ok(&["show", "one"], "")["extra"]["note"], "first");
    s.run(&["undo", "--json"])
        .expect_error(4, "nothing_to_undo");
    s.ok(&["update", "one", "two", "--stdin"], patch);
    s.update("two", r#"{"title":"Concurrent"}"#);
    s.run(&["undo", "--json"]).expect_error(4, "stale_revision");
    assert_eq!(s.ok(&["show", "one"], "")["publisher"], "New");
    assert_eq!(s.ok(&["show", "two"], "")["title"], "Concurrent");
    s.run(&["trash", "one", "bad"]).expect(3);
    assert_eq!(s.search(&[]).len(), 2);
}

#[test]
fn undo_key_regeneration_preserves_both_generations() {
    let s = pair();
    s.ok(&["formula", "--set", "year"], "");
    s.ok(&["regenerate", "one", "two", "--apply"], "");
    s.ok(&["undo"], "");
    assert_eq!(s.ok(&["show", "2019"], "")["key"], "one");
    assert_eq!(s.ok(&["show", "2020"], "")["key"], "two");
    assert!(s.read_bibliography().contains("2019"));
    assert!(s.ok(&["check"], "")["ok"].as_bool().unwrap());
}

#[test]
fn pending_work_survives_reads_and_resumes_without_overwriting_unmanaged_data() {
    let s = pair();
    fs::write(s.bibliography(), "unmanaged").unwrap();
    s.run_with(
        &["update", "one", "--stdin", "--json"],
        r#"{"title":"Updated"}"#,
    )
    .expect(5);
    assert_eq!(s.ok(&["diagnostics"], "")["pending"][0]["state"], "failed");
    s.run(&["recover", "--json"])
        .expect_error(1, "automatic_export_failed");
    assert_eq!(s.read_bibliography(), "unmanaged");
    fs::rename(s.bibliography(), s.home().join("saved.bib")).unwrap();
    s.ok(&["recover", "--dry-run"], "");
    s.ok(&["show", "one"], "");
    s.run(&["check", "--json"]).expect_error(1, "check_failed");
    assert!(!s.bibliography().exists());
    s.ok(&["recover"], "");
    assert!(s.read_bibliography().contains("Updated"));
    assert_eq!(
        s.ok(&["doctor"], "")["pending"].as_array().unwrap().len(),
        0
    );
}

#[test]
fn an_interrupted_transaction_rolls_back_and_an_interrupted_export_replays() {
    let s = pair();
    let saved = s.read_bibliography();
    let db = database(&s);
    db.execute_batch(
        "BEGIN IMMEDIATE; DELETE FROM items_fts; UPDATE items SET title='unfinished';",
    )
    .unwrap();
    drop(db);
    assert_eq!(s.search(&["Algebra"]), ["one"]);
    assert_eq!(s.read_bibliography(), saved);
    let db = database(&s);
    db.execute("INSERT INTO pending_work(job_type,target,state,updated_at) VALUES ('export',?1,'pending','')",[s.bibliography().to_str().unwrap()]).unwrap();
    drop(db);
    s.ok(&["recover"], "");
    assert_eq!(s.read_bibliography(), saved);
    assert_eq!(s.ok(&["diagnostics"], "")["pending"], serde_json::json!([]));
}

#[test]
fn broken_index_can_be_rebuilt_without_changing_revisions_or_metadata() {
    let s = pair();
    let one = s.ok(&["show", "one"], "");
    database(&s).execute("DELETE FROM items_fts", []).unwrap();
    let issue = s.run(&["check", "--json"]).expect_error(1, "check_failed");
    assert_eq!(issue["data"]["issues"][0]["code"], "search_index");
    assert!(s.search(&["Algebra"]).is_empty());
    s.ok(&["check", "--rebuild-index"], "");
    assert_eq!(s.search(&["Algebra"]), ["one"]);
    assert_eq!(one, s.ok(&["show", "one"], ""));
}

fn attach(s: &Sandbox, key: &str, name: &str, content: &str) -> std::path::PathBuf {
    let input = s.root().join(name);
    fs::write(&input, content).unwrap();
    let result = s.ok(&["attach", key, input.to_str().unwrap()], "");
    result["path"].as_str().unwrap().into()
}

#[test]
fn checks_distinguish_annotations_from_missing_files_and_offer_exact_relinks() {
    let s = pair();
    let file = attach(&s, "one", "sample.pdf", "original");
    let moved = file.with_file_name("moved.pdf");
    fs::write(&file, "annotate").unwrap();
    let status = s.ok(&["check"], "");
    assert_eq!(status["issues"][0]["code"], "attachment_modified");
    fs::write(&moved, "original").unwrap();
    fs::rename(file, moved.with_file_name("different.pdf")).unwrap();
    let report = s.run(&["check", "--json"]).expect_error(1, "check_failed");
    let issue = &report["data"]["issues"][0];
    assert_eq!(issue["code"], "attachment_missing");
    assert_eq!(issue["matches"], serde_json::json!([moved]));
    s.ok(
        &[
            "attachment",
            "relink",
            "one",
            issue["attachment_id"].as_str().unwrap(),
            moved.to_str().unwrap(),
        ],
        "",
    );
    assert_eq!(s.ok(&["check"], "")["issues"], serde_json::json!([]));
}

#[test]
fn purge_requires_confirmation_and_protects_links_shared_files_and_edits() {
    let s = pair();
    let copy = attach(&s, "one", "first.pdf", "one");
    let shared = attach(&s, "one", "second.pdf", "two");
    let annotated = attach(&s, "one", "third.pdf", "three");
    fs::write(&annotated, "notes").unwrap();
    s.ok(&["attach", "two", shared.to_str().unwrap()], "");
    let linked = copy.with_file_name("linked.pdf");
    fs::write(&linked, "four").unwrap();
    s.ok(&["attach", "one", linked.to_str().unwrap()], "");
    s.run(&["purge", "one", "--confirm"]).expect(4);
    s.ok(&["trash", "one"], "");
    s.run(&["purge", "one", "--delete-files"]).expect(2);
    let args = ["purge", "one", "--delete-files", "--dry-run"];
    let preview = s.ok(&args, "");
    assert_eq!(preview["removed"].as_array().unwrap().len(), 1);
    assert!(copy.exists());
    s.ok(&["purge", "one", "--confirm", "--delete-files"], "");
    assert!(!copy.exists());
    for kept in [&shared, &linked, &annotated] {
        assert!(kept.exists())
    }
    s.run(&["show", "one"]).expect(3);
    s.ok(&["trash", "two"], "");
    s.ok(&["purge", "two", "--confirm"], "");
    assert!(shared.exists());
}

#[test]
fn deleting_an_attached_file_protects_shared_files_edits_and_links() {
    let s = pair();
    let copy = attach(&s, "one", "first.pdf", "one");
    let shared = attach(&s, "one", "second.pdf", "two");
    let annotated = attach(&s, "one", "third.pdf", "three");
    s.ok(&["attach", "two", shared.to_str().unwrap()], "");
    fs::write(&annotated, "notes").unwrap();
    let target = s.root().join("target.pdf");
    fs::write(&target, "four").unwrap();
    let link = copy.with_file_name("link.pdf");
    std::os::unix::fs::symlink(&target, &link).unwrap();
    s.ok(&["attach", "one", link.to_str().unwrap()], "");

    let remove = |which: &str, extra: &[&str]| {
        let mut args = vec!["attachment", "remove", "one", which, "--delete-file"];
        args.extend(extra);
        args.push("--json");
        s.run(&args)
    };
    for which in ["2", "3", "4"] {
        remove(which, &[]).expect_error(4, "file_not_deleted");
    }
    assert_eq!(
        s.ok(&["show", "one"], "")["attachments"]
            .as_array()
            .unwrap()
            .len(),
        4
    );
    for kept in [&shared, &annotated, &link, &target] {
        assert!(kept.exists());
    }

    remove("1", &["--dry-run"]).expect(0);
    assert!(copy.exists());
    let done = s.ok(&["attachment", "remove", "one", "1", "--delete-file"], "");
    assert_eq!(done["deleted"], true);
    assert!(!copy.exists());
    // The next file becomes the primary one, as with a plain removal.
    assert_eq!(done["attachments"][0]["primary"], true);

    // Once nothing else uses it, a file can go. Linked files are included.
    let kept = s.ok(&["attachment", "remove", "one", "1"], "");
    assert_eq!(kept["deleted"], false);
    let gone = s.ok(&["attachment", "remove", "two", "1", "--delete-file"], "");
    assert_eq!(gone["attachment"]["origin"], "linked");
    assert!(!shared.exists());
    s.ok(&["check"], "");
}

#[test]
fn backup_cli_round_trip_is_isolated_even_with_absolute_live_paths() {
    let s = pair();
    let file = attach(&s, "one", "the paper.pdf", "paper");
    s.update("one", r#"{"key":"newkey"}"#);
    s.ok(&["trash", "two"], "");
    let dir = s.root().join("snap shots");
    s.configure(&format!(
        "[backups]\ndirectory='{}'\n[[exports]]\nformat='biblatex'\npath='{}'\n",
        dir.display(),
        s.bibliography().display()
    ));
    let old = s.read_bibliography();
    s.ok(&["backup", "--dry-run"], "");
    assert!(!dir.exists());
    let snapshot = s.ok(&["backup"], "");
    let path = snapshot["path"].as_str().unwrap();
    assert!(Path::new(path).starts_with(&dir));
    assert_eq!(s.ok(&["backup", "--verify", path], "")["files"], 1);
    let home = s.root().join("restored");
    let mut restore = vec![
        "restore",
        "--backup",
        path,
        "--to",
        home.to_str().unwrap(),
        "--dry-run",
    ];
    s.ok(&restore, "");
    assert!(!home.exists());
    restore.pop();
    s.ok(&restore, "");
    s.run(&restore).expect(4);
    let run = |args: &[&str]| {
        let mut cmd = s.command(args);
        cmd.env_clear().env("HOME", &home);
        common::run(cmd, "").expect(0)
    };
    let record = run(&["show", "one", "--json"]).json();
    assert_eq!(record["data"]["key"], "newkey");
    assert_eq!(
        fs::read(home.join("Library").join(file.file_name().unwrap())).unwrap(),
        b"paper"
    );
    for format in ["biblatex", "bibtex"] {
        let args = ["export", "--format", format, "--output", "-"];
        assert_eq!(run(&args).stdout, s.run(&args).expect(0).stdout);
    }
    run(&["restore", "two"]);
    assert_eq!(s.read_bibliography(), old);
    assert!(!home.join("Library/references.bib").exists());
    assert_eq!(s.search(&["--trash"]), ["two"]);
}

#[test]
fn recovery_only_cleans_the_registered_export_stage() {
    let s = pair();
    let id = uuid::Uuid::new_v4();
    let beside = |id| {
        s.bibliography()
            .with_file_name(format!(".foli-export-{id}.part"))
    };
    let staged = beside(id);
    let unrelated = beside(uuid::Uuid::new_v4());
    fs::write(
        &staged,
        format!("{}\n\nunfinished", foli::fsutil::MANAGED_HEADER),
    )
    .unwrap();
    fs::write(&unrelated, "mine").unwrap();
    let db = database(&s);
    db.execute("INSERT INTO pending_work(job_type,target,state,updated_at,stage_id) VALUES ('export',?1,'pending','',?2)",
        rusqlite::params![s.bibliography().to_str().unwrap(),id.to_string()]).unwrap();
    drop(db);
    s.run(&["check", "--dry-run", "--json"])
        .expect_error(1, "check_failed");
    assert!(staged.exists());
    s.ok(&["recover"], "");
    assert!(!staged.exists());
    assert_eq!(fs::read_to_string(unrelated).unwrap(), "mine");
}

#[test]
fn purge_does_not_break_a_second_records_symbolic_link() {
    let s = pair();
    let copy = attach(&s, "one", "copy.pdf", "keep me");
    let link = copy.with_file_name("linked copy.pdf");
    std::os::unix::fs::symlink(&copy, &link).unwrap();
    s.ok(&["attach", "two", link.to_str().unwrap()], "");
    s.ok(&["trash", "one"], "");
    s.ok(&["purge", "one", "--confirm", "--delete-files"], "");
    assert_eq!(fs::read_to_string(&link).unwrap(), "keep me");
    s.ok(&["check"], "");
}
