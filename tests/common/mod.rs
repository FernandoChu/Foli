#![allow(dead_code)] // each test binary uses a different subset

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use serde_json::Value;
use tempfile::TempDir;

/// An isolated home directory. The child process sees no other environment.
pub struct Sandbox {
    dir: TempDir,
}

pub struct Run {
    pub code: i32,
    pub stdout: String,
    pub stderr: String,
}

impl Run {
    pub fn json(&self) -> Value {
        serde_json::from_str(&self.stdout).unwrap_or_else(|error| {
            panic!("{error}\nstdout: {}\nstderr: {}", self.stdout, self.stderr)
        })
    }

    #[track_caller]
    pub fn expect(self, code: i32) -> Self {
        assert_eq!(
            self.code, code,
            "stdout: {}\nstderr: {}",
            self.stdout, self.stderr
        );
        self
    }

    /// Check the exit code and error code, and return the whole response.
    #[track_caller]
    pub fn expect_error(self, code: i32, error: &str) -> Value {
        let response = self.expect(code).json();
        assert_eq!(response["error"]["code"], error, "{response}");
        response
    }
}

impl Sandbox {
    pub fn new() -> Self {
        let sandbox = Self {
            dir: tempfile::tempdir().unwrap(),
        };
        std::fs::create_dir(sandbox.home()).unwrap();
        sandbox
    }

    pub fn root(&self) -> &Path {
        self.dir.path()
    }

    pub fn home(&self) -> PathBuf {
        self.root().join("home")
    }

    pub fn data(&self) -> PathBuf {
        self.root().join("data/foli")
    }

    pub fn bibliography(&self) -> PathBuf {
        self.home().join("Library/references.bib")
    }

    pub fn read_bibliography(&self) -> String {
        std::fs::read_to_string(self.bibliography()).unwrap()
    }

    /// Names in the attachment folder, which also holds the bibliography.
    pub fn library_files(&self) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(self.home().join("Library"))
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    }

    pub fn configure(&self, toml: &str) {
        let dir = self.root().join("config/foli");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("config.toml"), toml).unwrap();
    }

    pub fn command(&self, args: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_foli"));
        command
            .args(args)
            .env_clear()
            .env("HOME", self.home())
            .env("XDG_CONFIG_HOME", self.root().join("config"))
            .env("XDG_DATA_HOME", self.root().join("data"))
            .env("XDG_STATE_HOME", self.root().join("state"))
            .env("XDG_CACHE_HOME", self.root().join("cache"))
            .current_dir(self.root());
        command
    }

    pub fn run(&self, args: &[&str]) -> Run {
        self.run_with(args, "")
    }

    pub fn run_with(&self, args: &[&str], input: &str) -> Run {
        run(self.command(args), input)
    }

    /// Run with `--json`, expect success and return `data`.
    #[track_caller]
    pub fn ok(&self, args: &[&str], input: &str) -> Value {
        let mut args = args.to_vec();
        args.push("--json");
        let response = self.run_with(&args, input).expect(0).json();
        assert_eq!(response["schema_version"], 1);
        assert!(response["error"].is_null(), "{response}");
        response["data"].clone()
    }

    #[track_caller]
    pub fn add(&self, input: &str) -> Value {
        self.ok(&["add", "--stdin"], input)
    }

    #[track_caller]
    pub fn update(&self, item: &str, input: &str) -> Value {
        self.ok(&["update", item, "--stdin"], input)
    }

    /// Keys of the search results, in order.
    #[track_caller]
    pub fn search(&self, args: &[&str]) -> Vec<String> {
        let mut command = vec!["search"];
        command.extend(args);
        let data = self.ok(&command, "");
        let items = data["items"].as_array().unwrap();
        items.iter().map(|item| text(&item["key"])).collect()
    }
}

pub fn run(mut command: Command, input: &str) -> Run {
    let mut child = command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    // The child may exit without reading its input.
    let _ = child.stdin.take().unwrap().write_all(input.as_bytes());
    let output = child.wait_with_output().unwrap();
    Run {
        code: output.status.code().unwrap_or(-1),
        stdout: String::from_utf8(output.stdout).unwrap(),
        stderr: String::from_utf8(output.stderr).unwrap(),
    }
}

pub fn text(value: &Value) -> String {
    value
        .as_str()
        .unwrap_or_else(|| panic!("not a string: {value}"))
        .to_string()
}
