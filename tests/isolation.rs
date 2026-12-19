mod common;

use common::Sandbox;
use rusqlite::Connection;
use std::fs;

const BOOK: &str = r#"{"type":"book","title":"Algebra","key":"algebra"}"#;

#[test]
fn dry_run_does_not_initialize_an_existing_empty_database() {
    let env = Sandbox::new();
    fs::create_dir_all(env.data()).unwrap();
    let path = env.data().join("library.sqlite3");
    fs::write(&path, []).unwrap();
    env.ok(&["add", "--stdin", "--dry-run"], BOOK);
    assert_eq!(fs::metadata(path).unwrap().len(), 0);
    assert!(!env.bibliography().exists());
    assert!(!env.data().join("library.lock").exists());
}

#[test]
fn preview_reads_committed_metadata_without_taking_the_writer_slot() {
    let env = Sandbox::new();
    env.add(BOOK);
    let db = Connection::open(env.data().join("library.sqlite3")).unwrap();
    env.configure("lock_timeout_ms = 50");
    db.execute_batch("BEGIN IMMEDIATE;").unwrap();
    let item = env.ok(
        &["update", "algebra", "--stdin", "--dry-run"],
        r#"{"title":"Preview"}"#,
    );
    assert_eq!(item["title"], "Preview");
    db.execute_batch("ROLLBACK;").unwrap();
    assert_eq!(env.ok(&["show", "algebra"], "")["title"], "Algebra");
}

#[test]
fn forced_export_cannot_replace_the_database_even_through_a_symlink() {
    let env = Sandbox::new();
    env.add(BOOK);
    let path = env.root().join("link.bib");
    std::os::unix::fs::symlink(env.data().join("library.sqlite3"), &path).unwrap();
    env.run(&[
        "export",
        "--output",
        path.to_str().unwrap(),
        "--force",
        "--json",
    ])
    .expect_error(4, "protected_path");
    assert_eq!(env.ok(&["show", "algebra"], "")["title"], "Algebra");
}
