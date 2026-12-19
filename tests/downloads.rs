//! Real processes, temporary libraries, no external network requests.
mod common;
use common::Sandbox;
use rusqlite::Connection;
use std::fs::{self, File};
use std::process::Stdio;
use std::time::{Duration, Instant};

const PAPER: &str = r#"{"type":"preprint","title":"Attention","key":"paper","identifiers":[{"scheme":"arxiv","value":"1706.03762v3"}]}"#;

#[test]
fn opt_out_manual_import_and_dry_runs_leave_no_jobs() {
    let s = Sandbox::new();
    s.add(PAPER);
    s.ok(&["add", "1706.03762", "--no-download"], "");
    s.ok(&["import", "--stdin", "--no-download"], "1706.03762");
    s.ok(
        &["import", "--stdin"],
        "@article{another, title={Title}, doi={10.1000/x}}",
    );
    let preview = s.ok(&["download", "paper", "--dry-run"], "");
    assert_eq!(preview["state"], "queued");
    assert_eq!(s.ok(&["downloads"], "")["downloads"], serde_json::json!([]));
    assert!(!s.home().join("Library").exists());
    assert!(!s.data().join("downloads.lock").exists());
}

#[test]
fn cli_failure_keeps_the_record_and_explicit_retry_skips_existing_pdf() {
    let s = Sandbox::new();
    s.configure("[downloads]\non_identifier_import=false\nproviders=['scihub']");
    let id = s.add(PAPER)["id"].clone();
    let bib = s.read_bibliography();
    let response = s
        .run(&["download", "paper", "--json"])
        .expect_error(1, "download_failed");
    assert_eq!(response["data"]["item_id"], id);
    assert!(
        response["data"]["attempts"]
            .to_string()
            .to_lowercase()
            .contains("doi")
    );
    assert_eq!(s.read_bibliography(), bib);
    assert_eq!(s.ok(&["show", "paper"], "")["id"], id);
    let path = s.home().join("paper.pdf");
    fs::write(&path, b"manual copy").unwrap();
    s.ok(&["attach", "paper", path.to_str().unwrap()], "");
    let retry = s.ok(&["download", "paper"], "");
    assert_eq!(retry["state"], "skipped");
    assert_eq!(
        s.ok(&["show", "paper"], "")["attachments"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(s.ok(&["downloads"], "")["downloads"][0]["state"], "skipped");
}

#[test]
fn competing_workers_join_one_job_and_cancellation_survives_restart() {
    let s = Sandbox::new();
    s.add(PAPER);
    s.configure("[downloads]\nproviders=['scihub']");
    let lock = File::create(s.data().join("downloads.lock")).unwrap();
    lock.lock().unwrap();
    let db = Connection::open(s.data().join("library.sqlite3")).unwrap();
    let mut workers = vec![];
    for _ in 0..2 {
        workers.push(
            s.command(&["download", "paper", "--json"])
                .stdout(Stdio::piped())
                .spawn()
                .unwrap(),
        );
    }
    let until = Instant::now() + Duration::from_secs(5);
    loop {
        let count: i64 = db
            .query_row(
                "SELECT count(*) FROM downloads WHERE state='queued'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        let joined = workers.iter().all(|worker| {
            fs::read_dir(format!("/proc/{}/fd", worker.id()))
                .unwrap()
                .flatten()
                .any(|fd| {
                    fs::read_link(fd.path()).is_ok_and(|p| p == s.data().join("downloads.lock"))
                })
        });
        if count == 1 && joined {
            break;
        }
        assert!(Instant::now() < until);
        std::thread::sleep(Duration::from_millis(20));
    }

    assert_eq!(
        s.ok(&["download", "paper", "--cancel", "--dry-run"], "")["state"],
        "cancelled"
    );
    assert_eq!(s.ok(&["downloads"], "")["downloads"][0]["state"], "queued");
    assert_eq!(
        s.ok(&["download", "paper", "--cancel"], "")["state"],
        "cancelled"
    );
    drop(lock);
    for worker in workers {
        let output = worker.wait_with_output().unwrap();
        let data: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(data["data"]["state"], "cancelled");
    }
    assert!(!s.home().join("Library").exists());
}

#[test]
fn restored_snapshots_cancel_pending_jobs_and_keep_the_live_queue() {
    let s = Sandbox::new();
    s.add(PAPER);
    let db = Connection::open(s.data().join("library.sqlite3")).unwrap();
    db.execute("INSERT INTO downloads(item_id,state,token,updated_at) SELECT id,'running','test','now' FROM items",[]).unwrap();
    let backup = s.ok(&["backup"], "");
    let dest = s.root().join("restored");
    s.ok(
        &[
            "restore",
            "--backup",
            backup["path"].as_str().unwrap(),
            "--to",
            dest.to_str().unwrap(),
        ],
        "",
    );
    let restored = Connection::open(dest.join(".local/share/foli/library.sqlite3")).unwrap();
    let state = |db: &Connection| {
        db.query_row("SELECT state FROM downloads", [], |r| r.get::<_, String>(0))
            .unwrap()
    };
    assert_eq!(state(&restored), "cancelled");
    assert_eq!(state(&db), "running");
}
