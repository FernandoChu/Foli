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
    assert_eq!(s.library_files(), ["references.bib"]);
    assert!(!s.data().join("downloads.lock").exists());
}

#[test]
fn direct_scihub_skips_first_party_and_respects_enabled_providers() {
    let s = Sandbox::new();
    s.add(PAPER);
    let args = ["download", "paper", "--provider", "scihub", "--json"];
    let preview = s.ok(
        &["download", "paper", "--provider", "scihub", "--dry-run"],
        "",
    );
    assert_eq!(preview["requested_provider"], "scihub");
    assert_eq!(s.ok(&["downloads"], "")["downloads"], serde_json::json!([]));
    // An arXiv-only paper makes this an offline test even with both providers enabled.
    let response = s.run(&args).expect_error(1, "download_failed");
    assert_eq!(
        response["data"]["attempts"],
        serde_json::json!(["scihub: skipped, there is no DOI"])
    );
    for flag in ["--browser", "--cancel"] {
        s.run(&["download", "paper", "--provider", "scihub", flag])
            .expect(2);
    }
    s.configure("[downloads]\nproviders=['first_party']");
    s.run(&args).expect_error(2, "invalid_config");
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
    assert_eq!(s.library_files(), ["references.bib"]);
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

/// A one-page PDF without identifiers, which the check accepts for any reference.
fn minimal_pdf() -> Vec<u8> {
    let objects = [
        "<< /Type /Catalog /Pages 2 0 R >>",
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>",
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] >>",
    ];
    let mut pdf = b"%PDF-1.4\n".to_vec();
    let mut offsets = vec![];
    for (index, object) in objects.iter().enumerate() {
        offsets.push(pdf.len());
        pdf.extend(format!("{} 0 obj\n{object}\nendobj\n", index + 1).bytes());
    }
    let xref = pdf.len();
    pdf.extend(format!("xref\n0 {}\n0000000000 65535 f \n", objects.len() + 1).bytes());
    for offset in offsets {
        pdf.extend(format!("{offset:010} 00000 n \n").bytes());
    }
    pdf.extend(
        format!(
            "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n",
            objects.len() + 1
        )
        .bytes(),
    );
    pdf
}

#[test]
fn browser_download_attaches_the_pdf_saved_after_the_page_opens() {
    let path = std::env::var_os("PATH").unwrap_or_default();
    if !std::env::split_paths(&path).any(|dir| dir.join("pdfinfo").is_file()) {
        eprintln!("skipped: pdfinfo is not installed");
        return;
    }
    let s = Sandbox::new();
    let downloads = s.home().join("Downloads");
    fs::create_dir(&downloads).unwrap();
    fs::write(downloads.join("earlier.pdf"), minimal_pdf()).unwrap();
    fs::write(s.home().join("fixture.pdf"), minimal_pdf()).unwrap();
    // Stands in for the browser: records the page and saves the PDF.
    let browser = s.home().join("browser");
    fs::write(
        &browser,
        "#!/bin/sh\nprintf '%s' \"$1\" > \"$HOME/opened\"\ncp \"$HOME/fixture.pdf\" \"$HOME/Downloads/saved.pdf\"\n",
    )
    .unwrap();
    fs::set_permissions(
        &browser,
        std::os::unix::fs::PermissionsExt::from_mode(0o755),
    )
    .unwrap();
    s.configure(
        "[downloads]\non_identifier_import=false\nproviders=[]\n[viewers]\nbrowser=\"~/browser\"",
    );
    s.add(r#"{"type":"journal_article","title":"Paper","key":"paper","identifiers":[{"scheme":"doi","value":"10.1000/x"}]}"#);

    let output = s
        .command(&["download", "paper", "--browser", "--json"])
        .env("PATH", &path)
        .output()
        .unwrap();
    let response: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert!(response["error"].is_null(), "{response}");
    assert_eq!(response["data"]["state"], "saved");
    assert_eq!(response["data"]["provider"], "browser");
    let notice = String::from_utf8_lossy(&output.stderr);
    assert!(
        notice.contains("Opening https://doi.org/10.1000/x"),
        "{notice}"
    );
    assert_eq!(
        fs::read_to_string(s.home().join("opened")).unwrap(),
        "https://doi.org/10.1000/x"
    );
    let item = s.ok(&["show", "paper"], "");
    let attachments = item["attachments"].as_array().unwrap();
    assert_eq!(attachments.len(), 1);
    assert_eq!(attachments[0]["provider"], "browser");
    // The browser's copy stays, and the file that was already there was not taken.
    assert!(downloads.join("saved.pdf").exists());
    assert!(downloads.join("earlier.pdf").exists());

    // An attached PDF is reused without opening the browser again.
    fs::remove_file(s.home().join("opened")).unwrap();
    let again = s
        .command(&["download", "paper", "--browser", "--json"])
        .env("PATH", &path)
        .output()
        .unwrap();
    let again: serde_json::Value = serde_json::from_slice(&again.stdout).unwrap();
    assert_eq!(again["data"]["state"], "skipped");
    assert!(!s.home().join("opened").exists());

    // The folder must exist.
    s.configure("[downloads]\nbrowser_directory=\"~/missing\"");
    s.run(&["download", "paper", "--browser", "--json"])
        .expect_error(2, "invalid_config");
}
