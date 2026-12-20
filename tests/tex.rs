//! Compile the sample documents with real TeX tools in temporary directories.
//!
//! Needs pdflatex, bibtex, biber and the biblatex package:
//! `cargo test --test tex -- --ignored`

mod common;

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use common::{Sandbox, run};
use serde_json::Value;

struct Document {
    sandbox: Sandbox,
    dir: PathBuf,
}

impl Document {
    /// A library with every sample item, and one sample document in its own directory.
    fn new(source: &str) -> Self {
        let sandbox = Sandbox::new();
        let items: Vec<Value> =
            serde_json::from_str(include_str!("../samples/items.json")).unwrap();
        for item in &items {
            sandbox.add(&item.to_string());
        }
        sandbox.update("godelUber1931", r#"{"key":"goedel1931"}"#);
        let dir = sandbox.root().join("document");
        fs::create_dir(&dir).unwrap();
        fs::write(dir.join("main.tex"), source).unwrap();
        Self { sandbox, dir }
    }

    /// Run a TeX tool without access to the user's TeX configuration or caches.
    fn tool(&self, program: &str, args: &[&str]) {
        let tex_home = self.sandbox.root().join("texmf");
        let mut command = Command::new(program);
        command
            .args(args)
            .current_dir(&self.dir)
            .env("HOME", self.sandbox.home())
            .env("XDG_CONFIG_HOME", self.sandbox.root().join("config"))
            .env("XDG_CACHE_HOME", self.sandbox.root().join("cache"))
            .env("TEXMFHOME", tex_home.join("home"))
            .env("TEXMFVAR", tex_home.join("var"))
            .env("TEXMFCONFIG", tex_home.join("config"))
            .env("max_print_line", "10000") // keep log messages on one line
            .env_remove("TEXINPUTS")
            .env_remove("BIBINPUTS")
            .env_remove("BSTINPUTS");
        assert!(is_installed(program), "{program} is not on PATH");
        let result = run_lossy(command);
        assert!(
            result.0,
            "{program} failed\n{}\n{}",
            result.1,
            self.read_logs()
        );
    }

    fn latex(&self) {
        self.tool(
            "pdflatex",
            &["-interaction=nonstopmode", "-halt-on-error", "main.tex"],
        );
    }

    fn read(&self, name: &str) -> String {
        let bytes = fs::read(self.dir.join(name)).unwrap_or_default();
        String::from_utf8_lossy(&bytes).into_owned()
    }

    fn read_logs(&self) -> String {
        self.read("main.blg")
    }

    fn assert_resolved(&self) {
        let log = self.read("main.log");
        for line in log.lines() {
            let unresolved = (line.contains("Citation") && line.contains("undefined"))
                || line.contains("There were undefined")
                || line.contains("Please (re)run Biber")
                || line.contains("Empty bibliography");
            assert!(!unresolved, "{line}");
        }
        let missing = self
            .read_logs()
            .lines()
            .find(|line| line.contains("I didn't find a database entry"))
            .map(str::to_string);
        assert_eq!(missing, None);
        assert!(self.dir.join("main.pdf").exists());
    }
}

fn is_installed(program: &str) -> bool {
    let path = std::env::var_os("PATH").unwrap_or_default();
    std::env::split_paths(&path).any(|dir: PathBuf| Path::new(&dir).join(program).is_file())
}

/// TeX output is not always UTF-8, unlike that of Foli.
fn run_lossy(mut command: Command) -> (bool, String) {
    let output = command.stdin(std::process::Stdio::null()).output().unwrap();
    (
        output.status.success(),
        String::from_utf8_lossy(&output.stdout).into_owned(),
    )
}

#[test]
#[ignore = "needs pdflatex, biber and biblatex"]
fn biblatex_document_compiles_with_aliases() {
    let document = Document::new(include_str!("../samples/biblatex.tex"));
    // Classic BibTeX would see a case mismatch, so only this document renames by case.
    document
        .sandbox
        .update("sampleAccents", r#"{"key":"SampleAccents"}"#);
    fs::copy(
        document.sandbox.bibliography(),
        document.dir.join("references.bib"),
    )
    .unwrap();
    document.latex();
    document.tool("biber", &["main"]);
    document.latex();
    document.latex();
    document.assert_resolved();
    let bbl = document.read("main.bbl");
    for expected in ["{DNA}", "\\infty", "{Univalent Foundations}", "Jr"] {
        assert!(
            bbl.contains(expected),
            "{expected} is missing from main.bbl"
        );
    }
    assert!(!document.read_logs().contains("ERROR"));
}

#[test]
#[ignore = "needs pdflatex, biber and biblatex"]
fn citing_only_the_original_includes_its_correction() {
    let document = Document::new(
        r"\documentclass{article}
\usepackage[backend=biber,style=numeric]{biblatex}
\addbibresource{references.bib}
\begin{document}
\cite{original}
\printbibliography
\end{document}",
    );
    let s = &document.sandbox;
    s.add(r#"{"type":"journal_article","key":"original","title":"Original work"}"#);
    s.add(r#"{"type":"journal_article","key":"fix","title":"Published correction"}"#);
    s.ok(&["correction", "original", "fix"], "");
    let path = document.dir.join("references.bib");
    s.ok(
        &[
            "export",
            "--id",
            "original",
            "--output",
            path.to_str().unwrap(),
        ],
        "",
    );
    document.latex();
    document.tool("biber", &["main"]);
    document.latex();
    document.latex();
    document.assert_resolved();
    let bbl = document.read("main.bbl");
    assert!(bbl.contains("Published correction"));
    assert!(bbl.contains(r"\field{related}"));
}

#[test]
#[ignore = "needs pdflatex and bibtex"]
fn bibtex_document_compiles() {
    let document = Document::new(include_str!("../samples/bibtex.tex"));
    let path = document.dir.join("references.bib");
    let export = [
        "export",
        "--format",
        "bibtex",
        "--output",
        path.to_str().unwrap(),
    ];
    run(document.sandbox.command(&export), "").expect(0);
    document.latex();
    document.tool("bibtex", &["main"]);
    document.latex();
    document.latex();
    document.assert_resolved();
    let bbl = document.read("main.bbl");
    for expected in ["{DNA}", "{$\\Delta$}", "{\\\"{o}}", "Jr"] {
        assert!(
            bbl.contains(expected),
            "{expected} is missing from main.bbl"
        );
    }
}
