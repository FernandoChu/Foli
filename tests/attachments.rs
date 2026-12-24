mod common;

use std::fs;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use common::{Sandbox, text};
use serde_json::{Value, json};

const DISPLAYED: &str = r#"{"type":"journal_article","title":"Displayed Categories","year":2019,
    "key":"displayed","contributors":[{"family":"Ahrens"},{"family":"Lumsdaine"}]}"#;
const NAME: &str = "Displayed Categories - Ahrens and Lumsdaine (2019)";

fn library(sandbox: &Sandbox) -> PathBuf {
    sandbox.home().join("Library")
}

/// A file outside the attachment directory, in a directory with spaces.
fn source(sandbox: &Sandbox, name: &str, contents: &str) -> String {
    let dir = sandbox.root().join("my downloads");
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join(name);
    fs::write(&path, contents).unwrap();
    path.to_str().unwrap().to_string()
}

fn list(sandbox: &Sandbox) -> Vec<Value> {
    let data = sandbox.ok(&["attachment", "list", "displayed"], "");
    data["attachments"].as_array().unwrap().clone()
}

#[test]
fn outside_files_are_copied_and_collisions_get_numbers() {
    let sandbox = Sandbox::new();
    sandbox.add(DISPLAYED);
    let bibliography = sandbox.read_bibliography();
    let paper = source(&sandbox, "paper one.pdf", "one");

    let planned = sandbox.ok(&["attach", "displayed", &paper, "--dry-run"], "");
    assert_eq!(planned["attachment"]["id"], json!(null));
    assert_eq!(planned["attachments"][0]["id"], json!(null));
    assert_eq!(planned["attachment"]["path"], format!("{NAME}.pdf"));
    assert_eq!(sandbox.library_files(), ["references.bib"]);

    let first = sandbox.ok(&["attach", "displayed", &paper], "");
    assert_eq!(first["created"], true);
    assert_eq!(first["revision"], 2);
    assert_eq!(first["attachment"]["origin"], "copied");
    assert_eq!(first["attachment"]["primary"], true);
    assert_eq!(first["attachment"]["original_name"], "paper one.pdf");
    assert_eq!(fs::read_to_string(&paper).unwrap(), "one");

    let again = sandbox.ok(&["attach", "displayed", &paper], "");
    assert_eq!(again["created"], false);
    assert_eq!(again["revision"], 2);
    assert_eq!(again["attachment"]["id"], first["attachment"]["id"]);

    let other = source(&sandbox, "other.pdf", "two");
    let second = sandbox.ok(&["attach", "displayed", &other], "");
    assert_eq!(second["attachment"]["path"], format!("{NAME} (2).pdf"));
    assert_eq!(second["attachment"]["primary"], false);
    let extra = source(&sandbox, "s.epub", "three");
    sandbox.ok(
        &[
            "attach",
            "displayed",
            &extra,
            "--label",
            "Supplement",
            "--primary",
        ],
        "",
    );
    assert_eq!(
        sandbox.library_files(),
        [
            format!("{NAME} (2).pdf"),
            format!("{NAME} - Supplement.epub"),
            format!("{NAME}.pdf"),
            "references.bib".into(),
        ]
    );
    let primary: Vec<Value> = list(&sandbox)
        .iter()
        .map(|file| file["primary"].clone())
        .collect();
    assert_eq!(primary, [json!(false), json!(false), json!(true)]);
    assert_eq!(sandbox.search(&["has:pdf"]), ["displayed"]);

    // Local paths stay out of the bibliography.
    assert_eq!(sandbox.read_bibliography(), bibliography);
}

#[test]
fn files_in_the_directory_are_linked_in_place() {
    let sandbox = Sandbox::new();
    sandbox.add(DISPLAYED);
    let folder = library(&sandbox).join("old papers");
    fs::create_dir_all(&folder).unwrap();
    let path = folder.join("my own name.pdf");
    fs::write(&path, "one").unwrap();
    let linked = sandbox.ok(&["attach", "displayed", path.to_str().unwrap()], "");
    assert_eq!(linked["attachment"]["origin"], "linked");
    assert_eq!(linked["attachment"]["path"], "old papers/my own name.pdf");
    assert_eq!(sandbox.library_files(), ["old papers", "references.bib"]);

    sandbox
        .run(&["attachment", "rename", "displayed", "1", "--json"])
        .expect_error(4, "attachment_not_managed");
    sandbox.ok(&["attachment", "remove", "displayed", "1"], "");
    assert!(path.exists());
    assert!(list(&sandbox).is_empty());
}

#[test]
fn an_identical_file_with_the_right_name_is_reused() {
    let sandbox = Sandbox::new();
    sandbox.add(DISPLAYED);
    fs::write(library(&sandbox).join(format!("{NAME}.pdf")), "one").unwrap();
    let paper = source(&sandbox, "paper.pdf", "one");
    let reused = sandbox.ok(&["attach", "displayed", &paper], "");
    assert_eq!(reused["attachment"]["origin"], "linked");
    assert_eq!(
        sandbox.library_files(),
        [format!("{NAME}.pdf"), "references.bib".into()]
    );
}

#[test]
fn annotations_moves_and_relinking_keep_the_attachment() {
    let sandbox = Sandbox::new();
    sandbox.add(DISPLAYED);
    let paper = source(&sandbox, "paper.pdf", "one");
    let id = text(&sandbox.ok(&["attach", "displayed", &paper], "")["attachment"]["id"]);
    let stored = library(&sandbox).join(format!("{NAME}.pdf"));
    assert_eq!(list(&sandbox)[0]["status"], "ok");

    fs::write(&stored, "one, annotated").unwrap();
    let annotated = list(&sandbox).remove(0);
    assert_eq!(annotated["status"], "modified");
    assert_eq!(annotated["id"], json!(id));
    // Attaching the annotated file records its new contents.
    let same = sandbox.ok(&["attach", "displayed", stored.to_str().unwrap()], "");
    assert_eq!(same["created"], false);
    assert_eq!(list(&sandbox)[0]["status"], "ok");

    let moved = library(&sandbox).join("moved by hand.pdf");
    fs::rename(&stored, &moved).unwrap();
    assert_eq!(list(&sandbox)[0]["status"], "missing");
    sandbox
        .run(&["open", "displayed", "--json"])
        .expect_error(1, "attachment_missing");
    let moved = moved.to_str().unwrap();
    let relinked = sandbox.ok(&["attachment", "relink", "displayed", "1", moved], "");
    assert_eq!(relinked["attachment"]["id"], json!(id));
    assert_eq!(relinked["attachment"]["path"], "moved by hand.pdf");
    assert_eq!(list(&sandbox)[0]["status"], "ok");

    // Moving the whole directory takes one setting.
    let elsewhere = sandbox.root().join("other disk");
    fs::rename(library(&sandbox), &elsewhere).unwrap();
    assert_eq!(list(&sandbox)[0]["status"], "missing");
    sandbox.configure(&format!(
        "[attachments]\ndirectory = \"{}\"\n",
        elsewhere.display()
    ));
    assert_eq!(list(&sandbox)[0]["status"], "ok");
}

#[test]
fn copies_can_be_renamed_after_an_edit() {
    let sandbox = Sandbox::new();
    sandbox.add(DISPLAYED);
    let paper = source(&sandbox, "paper.pdf", "one");
    sandbox.ok(&["attach", "displayed", &paper], "");
    sandbox.update("displayed", r#"{"title":"New Title"}"#);
    assert_eq!(list(&sandbox)[0]["path"], format!("{NAME}.pdf"));

    let new = "New Title - Ahrens and Lumsdaine (2019).pdf";
    let rename = ["attachment", "rename", "displayed", "1"];
    let preview = sandbox.ok(&[&rename[..], &["--dry-run"]].concat(), "");
    assert_eq!(preview["attachment"]["path"], new);
    assert_eq!(
        sandbox.library_files(),
        [format!("{NAME}.pdf"), "references.bib".into()]
    );
    sandbox.ok(&rename, "");
    assert_eq!(sandbox.library_files(), [new, "references.bib"]);
    assert_eq!(sandbox.ok(&rename, "")["changed"], false);
}

#[test]
fn merging_keeps_every_file_and_one_primary() {
    let sandbox = Sandbox::new();
    sandbox.add(DISPLAYED);
    sandbox.add(r#"{"type":"journal_article","title":"Displayed Categories","key":"copy"}"#);
    let one = source(&sandbox, "one.pdf", "one");
    let two = source(&sandbox, "two.pdf", "two");
    sandbox.ok(&["attach", "displayed", &one], "");
    sandbox.ok(&["attach", "copy", &two], "");
    let shared = library(&sandbox).join("shared.pdf");
    fs::write(&shared, "shared").unwrap();
    for key in ["displayed", "copy"] {
        sandbox.ok(&["attach", key, shared.to_str().unwrap()], "");
    }
    let merged = sandbox.ok(&["merge", "displayed", "copy"], "");
    let files = merged["attachments"].as_array().unwrap();
    assert_eq!(files.len(), 3);
    let primary: Vec<&Value> = files
        .iter()
        .filter(|file| file["primary"] == true)
        .collect();
    assert_eq!(primary.len(), 1);
    assert_eq!(primary[0]["original_name"], "one.pdf");
}

#[test]
fn open_runs_the_configured_viewer() {
    let sandbox = Sandbox::new();
    sandbox.add(DISPLAYED);
    let script = sandbox.root().join("fake viewer.sh");
    let opened = sandbox.root().join("opened");
    fs::write(
        &script,
        format!("printf '%s|%s' \"$1\" \"$2\" > '{}'\n", opened.display()),
    )
    .unwrap();
    sandbox.configure(&format!(
        "[viewers]\npdf = [\"/bin/sh\", \"{}\", \"--fullscreen\", \"{{path}}\"]\nepub = [\"/bin/sh\", \"-c\", \"exit 3\"]\n",
        script.display()
    ));
    sandbox
        .run(&["open", "displayed", "--json"])
        .expect_error(3, "attachment_not_found");
    let paper = source(&sandbox, "paper.pdf", "one");
    let book = source(&sandbox, "book.epub", "two");
    sandbox.ok(&["attach", "displayed", &paper], "");
    sandbox.ok(&["attach", "displayed", &book], "");

    let path = library(&sandbox).join(format!("{NAME}.pdf"));
    let data = sandbox.ok(&["open", "displayed"], "");
    assert_eq!(data["path"], path.to_str().unwrap());
    let expected = format!("--fullscreen|{}", path.display());
    let deadline = Instant::now() + Duration::from_secs(10);
    while fs::read_to_string(&opened).unwrap_or_default() != expected {
        assert!(Instant::now() < deadline, "the viewer did not run");
        std::thread::sleep(Duration::from_millis(20));
    }
    sandbox
        .run(&["open", "displayed", "--attachment", "2", "--json"])
        .expect_error(1, "viewer_failed");
}

#[test]
fn bad_requests_leave_no_files_behind() {
    let sandbox = Sandbox::new();
    sandbox.add(DISPLAYED);
    let paper = source(&sandbox, "paper.pdf", "one");
    sandbox
        .run(&["attach", "displayed", "nowhere.pdf", "--json"])
        .expect_error(2, "file_not_found");
    let directory = sandbox.root().to_str().unwrap().to_string();
    sandbox
        .run(&["attach", "displayed", &directory, "--json"])
        .expect_error(2, "invalid_input");
    sandbox
        .run(&[
            "attach",
            "displayed",
            &paper,
            "--if-revision",
            "9",
            "--json",
        ])
        .expect_error(4, "stale_revision");
    sandbox
        .run(&["attach", "nobody", &paper, "--json"])
        .expect_error(3, "item_not_found");
    sandbox
        .run(&["attachment", "set", "displayed", "1", "--json"])
        .expect_error(2, "usage");
    sandbox
        .run(&["attachment", "set", "displayed", "1", "--primary", "--json"])
        .expect_error(3, "attachment_not_found");
    assert_eq!(sandbox.library_files(), ["references.bib"]);

    // A busy library fails without leaving a partial copy.
    sandbox.configure("lock_timeout_ms = 50\n");
    let lock = fs::File::open(sandbox.data().join("library.lock")).unwrap();
    lock.lock().unwrap();
    sandbox
        .run(&["attach", "displayed", &paper, "--json"])
        .expect_error(4, "library_busy");
    drop(lock);
    assert_eq!(sandbox.library_files(), ["references.bib"]);
}

/// A library whose configuration names `~/Books`, with one book in it.
fn with_books() -> (Sandbox, PathBuf) {
    let sandbox = Sandbox::new();
    sandbox.add(DISPLAYED);
    sandbox.configure(BOOKS);
    let book = sandbox.home().join("Books/shelf/my book.pdf");
    fs::create_dir_all(book.parent().unwrap()).unwrap();
    fs::write(&book, "book").unwrap();
    (sandbox, book)
}

const BOOKS: &str = "[attachments.folders]\nbooks = \"~/Books\"\n";

#[test]
fn files_in_a_named_folder_are_linked_and_never_changed() {
    let (sandbox, book) = with_books();
    let path = book.to_str().unwrap();
    let planned = sandbox.ok(&["attach", "displayed", path, "--dry-run"], "");
    assert_eq!(planned["path"], path);
    let linked = sandbox.ok(&["attach", "displayed", path], "");
    assert_eq!(linked["path"], path);
    let file = &linked["attachment"];
    assert_eq!(file["folder"], "books");
    assert_eq!(file["path"], "shelf/my book.pdf");
    assert_eq!(file["origin"], "linked");
    assert_eq!(sandbox.library_files(), ["references.bib"]);
    assert_eq!(
        sandbox.ok(&["attach", "displayed", path], "")["created"],
        false
    );

    let listed = list(&sandbox).remove(0);
    assert_eq!(listed["absolute_path"], path);
    assert_eq!(listed["status"], "ok");
    let shown = sandbox.run(&["show", "displayed"]).expect(0).stdout;
    assert!(shown.contains("books: shelf/my book.pdf"), "{shown}");
    assert_eq!(sandbox.ok(&["check"], "")["ok"], true);

    sandbox
        .run(&["attachment", "rename", "displayed", "1", "--json"])
        .expect_error(4, "attachment_not_managed");
    sandbox
        .run(&[
            "attachment",
            "remove",
            "displayed",
            "1",
            "--delete-file",
            "--json",
        ])
        .expect_error(4, "file_not_deleted");
    assert_eq!(list(&sandbox).len(), 1);
    sandbox.ok(&["trash", "displayed"], "");
    let purged = sandbox.ok(&["purge", "displayed", "--confirm", "--delete-files"], "");
    assert!(
        purged.to_string().contains("books: shelf/my book.pdf"),
        "{purged}"
    );
    assert_eq!(fs::read_to_string(&book).unwrap(), "book");
}

#[test]
fn the_same_path_in_two_folders_is_two_files() {
    let (sandbox, book) = with_books();
    let copy = library(&sandbox).join("shelf/my book.pdf");
    fs::create_dir_all(copy.parent().unwrap()).unwrap();
    fs::write(&copy, "paper").unwrap();
    for path in [&book, &copy] {
        let attached = sandbox.ok(&["attach", "displayed", path.to_str().unwrap()], "");
        assert_eq!(attached["created"], true);
    }
    let files = list(&sandbox);
    assert_eq!(files[0]["path"], files[1]["path"]);
    assert_eq!(files[0]["folder"], "books");
    // Files in the main directory look as they did before folders existed.
    assert!(files[1].get("folder").is_none());

    // Deleting one leaves the other.
    sandbox.ok(
        &["attachment", "remove", "displayed", "2", "--delete-file"],
        "",
    );
    assert!(!copy.exists() && book.exists());
    assert_eq!(list(&sandbox)[0]["status"], "ok");
}

#[test]
fn a_file_can_move_between_the_main_directory_and_a_named_folder() {
    let (sandbox, book) = with_books();
    let source = source(&sandbox, "download.pdf", "book");
    let first = sandbox.ok(&["attach", "displayed", &source], "");
    assert_eq!(first["attachment"]["origin"], "copied");
    let copy = PathBuf::from(text(&first["path"]));
    fs::remove_file(&copy).unwrap();

    // The check finds the same contents in the named folder.
    let checked = sandbox.run(&["check", "--json"]).stdout;
    assert!(checked.contains(book.to_str().unwrap()), "{checked}");

    let relink = |path: &str| sandbox.ok(&["attachment", "relink", "displayed", "1", path], "");
    let moved = relink(book.to_str().unwrap());
    assert_eq!(moved["attachment"]["id"], first["attachment"]["id"]);
    assert_eq!(moved["attachment"]["folder"], "books");
    assert_eq!(moved["attachment"]["origin"], "linked");
    let back = relink(&source);
    assert!(back["attachment"].get("folder").is_none());
    assert_eq!(back["attachment"]["origin"], "copied");
    assert!(copy.exists() && book.exists());
}

#[test]
fn folders_can_move_and_go_missing() {
    let (sandbox, book) = with_books();
    sandbox.ok(&["attach", "displayed", book.to_str().unwrap()], "");
    let disk = sandbox.root().join("disk");
    fs::rename(sandbox.home().join("Books"), &disk).unwrap();
    assert_eq!(list(&sandbox)[0]["status"], "missing");
    sandbox.configure(&format!(
        "[attachments.folders]\nbooks = \"{}\"\n",
        disk.display()
    ));
    assert_eq!(list(&sandbox)[0]["status"], "ok");

    // Without the setting, the reference stays usable and the errors name the folder.
    sandbox.configure("");
    let listed = list(&sandbox).remove(0);
    assert_eq!(listed["status"], "missing");
    assert_eq!(listed["absolute_path"], json!(null));
    let error = sandbox
        .run(&["open", "displayed", "--json"])
        .expect_error(1, "folder_not_configured");
    assert!(error.to_string().contains("books"));
    let checked = sandbox.run(&["check", "--json"]).stdout;
    assert!(checked.contains("attachment_folder"), "{checked}");
    sandbox.ok(
        &["attachment", "set", "displayed", "1", "--label", "Book"],
        "",
    );
    let removed = sandbox.ok(&["attachment", "remove", "displayed", "1"], "");
    assert_eq!(removed["path"], json!(null));
    assert!(list(&sandbox).is_empty());

    sandbox.configure("[attachments.folders]\nbooks = \"~/Library/Books\"\n");
    sandbox
        .run(&["attachment", "list", "displayed", "--json"])
        .expect_error(2, "invalid_config");
}

#[test]
fn a_link_from_a_named_folder_protects_a_copy() {
    let (sandbox, book) = with_books();
    let paper = source(&sandbox, "paper.pdf", "one");
    let copy = PathBuf::from(text(
        &sandbox.ok(&["attach", "displayed", &paper], "")["path"],
    ));
    sandbox.add(r#"{"type":"book","title":"Other","key":"other"}"#);
    let link = book.with_file_name("link.pdf");
    std::os::unix::fs::symlink(&copy, &link).unwrap();
    let linked = sandbox.ok(&["attach", "other", link.to_str().unwrap()], "");
    assert_eq!(linked["attachment"]["folder"], "books");
    sandbox
        .run(&[
            "attachment",
            "remove",
            "displayed",
            "1",
            "--delete-file",
            "--json",
        ])
        .expect_error(4, "file_not_deleted");
    assert!(copy.exists());
}
