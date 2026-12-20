//! External programs: file viewers and the clipboard. Neither goes through a shell.

use std::io::Write;
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};

use crate::config::{Config, Paths};
use crate::error::{Error, Kind, Result};

/// How long a viewer gets to fail visibly, for example because no application is installed.
const VIEWER_GRACE: Duration = Duration::from_millis(500);
const CLIPBOARD_TIMEOUT: Duration = Duration::from_secs(5);

/// Open a file in the viewer configured for its extension, or with `xdg-open`.
/// The viewer keeps running after Foli exits.
pub fn open_file(config: &Config, paths: &Paths, path: &Path) -> Result<()> {
    let extension = path
        .extension()
        .and_then(|extension| extension.to_str())
        .unwrap_or_default()
        .to_lowercase();
    let mut words = config
        .viewers
        .get(&extension)
        .or_else(|| config.viewers.get("default"))
        .map_or_else(|| vec!["xdg-open".to_string()], |viewer| viewer.words());
    let file = path.to_str().ok_or_else(|| {
        Error::new(
            Kind::Failure,
            "viewer_failed",
            format!("{} is not valid UTF-8", path.display()),
        )
    })?;
    view(&mut words, file, paths)
}

/// Open a web address with the `browser` command in [viewers], or with `xdg-open`.
pub fn open_url(config: &Config, paths: &Paths, url: &str) -> Result<()> {
    let mut words = config
        .viewers
        .get("browser")
        .map_or_else(|| vec!["xdg-open".to_string()], |viewer| viewer.words());
    view(&mut words, url, paths)
}

fn view(words: &mut Vec<String>, target: &str, paths: &Paths) -> Result<()> {
    if words.is_empty() {
        return Err(Error::config("a command in [viewers] is empty"));
    }
    if words.iter().skip(1).any(|word| word.contains("{path}")) {
        for word in words.iter_mut().skip(1) {
            *word = word.replace("{path}", target);
        }
    } else {
        words.push(target.to_string());
    }

    let mut child = command(words, paths, "viewers")?
        .stdin(Stdio::null())
        .process_group(0) // Ctrl-C in this terminal must not reach the viewer
        .spawn()
        .map_err(|error| failed("viewer_failed", &words[0], &error.to_string()))?;
    match wait(&mut child, VIEWER_GRACE)? {
        Some(status) if !status.success() => {
            Err(failed("viewer_failed", &words[0], &status.to_string()))
        }
        Some(_) => Ok(()),
        None => {
            // Collect the exit status whenever the viewer closes.
            std::thread::spawn(move || child.wait());
            Ok(())
        }
    }
}

/// Put text on the clipboard. Call from a background thread; this waits for the command.
pub fn copy(config: &Config, paths: &Paths, text: &str) -> Result<()> {
    if let Some(configured) = &config.clipboard.command {
        return copy_with(&configured.words(), paths, text);
    }
    let set = |name: &str| std::env::var_os(name).is_some_and(|value| !value.is_empty());
    let mut tools: Vec<&[&str]> = Vec::new();
    if set("WAYLAND_DISPLAY") {
        tools.push(&["wl-copy"]);
    }
    if set("DISPLAY") {
        tools.push(&["xclip", "-selection", "clipboard"]);
        tools.push(&["xsel", "--clipboard", "--input"]);
    }
    for tool in tools {
        if installed(tool[0]) {
            let words: Vec<String> = tool.iter().map(|word| word.to_string()).collect();
            return copy_with(&words, paths, text);
        }
    }
    Err(Error::new(
        Kind::Failure,
        "clipboard_unavailable",
        "no clipboard tool found; install wl-clipboard, xclip or xsel, or set [clipboard] command in config.toml",
    ))
}

fn copy_with(words: &[String], paths: &Paths, text: &str) -> Result<()> {
    let mut command = command(words, paths, "clipboard")?;
    let mut child = command
        .stdin(Stdio::piped())
        .spawn()
        .map_err(|error| failed("clipboard_failed", &words[0], &error.to_string()))?;
    // A command that never reads would block a large write, so write on the side.
    if let Some(mut stdin) = child.stdin.take() {
        let text = text.to_string();
        std::thread::spawn(move || stdin.write_all(text.as_bytes()));
    }
    match wait(&mut child, CLIPBOARD_TIMEOUT)? {
        Some(status) if status.success() => Ok(()),
        Some(status) => Err(failed("clipboard_failed", &words[0], &status.to_string())),
        None => {
            let _ = child.kill();
            let _ = child.wait();
            Err(failed("clipboard_failed", &words[0], "it did not finish"))
        }
    }
}

fn command(words: &[String], paths: &Paths, section: &str) -> Result<Command> {
    let program = words
        .first()
        .filter(|program| !program.is_empty())
        .ok_or_else(|| Error::config(format!("a command in [{section}] is empty")))?;
    let mut command = match program.strip_prefix("~/") {
        Some(rest) => Command::new(paths.home.join(rest)),
        None => Command::new(program),
    };
    command
        .args(&words[1..])
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    Ok(command)
}

/// The exit status, or `None` when the process is still running after `limit`.
fn wait(child: &mut Child, limit: Duration) -> Result<Option<ExitStatus>> {
    let deadline = Instant::now() + limit;
    loop {
        let status = child
            .try_wait()
            .map_err(|error| Error::io("cannot wait for the command", &error))?;
        if status.is_some() || Instant::now() >= deadline {
            return Ok(status);
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn installed(program: &str) -> bool {
    let path = std::env::var_os("PATH").unwrap_or_default();
    std::env::split_paths(&path).any(|directory| directory.join(program).is_file())
}

fn failed(code: &'static str, program: &str, reason: &str) -> Error {
    Error::new(Kind::Failure, code, format!("'{program}' failed: {reason}"))
}
