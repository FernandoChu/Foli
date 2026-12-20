//! Named actions and `keybindings.toml`.

use std::collections::BTreeMap;
use std::io::ErrorKind;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use serde::Deserialize;

use crate::config::Paths;
use crate::error::{Error, Result};

macro_rules! actions {
    ($($variant:ident $name:literal [$($key:literal),*] $help:literal;)+) => {
        /// What a key does in normal mode. The names are used in `keybindings.toml`.
        #[derive(Debug, Clone, Copy, PartialEq, Eq)]
        pub enum Action { $($variant),+ }

        impl Action {
            pub const ALL: &'static [Self] = &[$(Self::$variant),+];

            pub fn name(self) -> &'static str {
                match self { $(Self::$variant => $name),+ }
            }

            pub fn help(self) -> &'static str {
                match self { $(Self::$variant => $help),+ }
            }

            fn defaults(self) -> &'static [&'static str] {
                match self { $(Self::$variant => &[$($key),*]),+ }
            }
        }
    };
}

actions! {
    Down "down" ["j", "down"] "Move down";
    Up "up" ["k", "up"] "Move up";
    PageDown "page_down" ["ctrl-d", "pagedown"] "Move down one page";
    PageUp "page_up" ["ctrl-u", "pageup"] "Move up one page";
    First "first" ["g g", "home"] "Go to the first reference";
    Last "last" ["G", "end"] "Go to the last reference";
    Search "search" ["/"] "Search as you type";
    Sort "sort" ["s"] "Sort by the next column";
    Reverse "reverse" ["S"] "Reverse the sort order";
    Details "details" ["tab"] "Show or hide details";
    Import "import" ["i"] "Import identifiers or bibliography";
    Collections "collections" ["c"] "Browse collections";
    Note "note" ["n"] "Edit Markdown notes";
    Fetch "fetch" ["R"] "Review fresh provider metadata";
    Add "add" ["a"] "Add a reference";
    Trash "trash" ["d"] "Move to trash or restore from trash";
    Purge "purge" ["D"] "Permanently delete, skipping the trash";
    ToggleTrash "toggle_trash" ["T"] "Switch between library and trash";
    Undo "undo" ["u"] "Preview the last reversible action";
    Edit "edit" ["e"] "Edit the reference";
    Attach "attach" ["F"] "Attach a file";
    Files "files" ["f"] "List, open and manage files";
    Open "open" ["enter"] "Open the primary file";
    OpenUrl "open_url" ["o"] "Open the URL, DOI or arXiv page";
    CopyKey "copy_key" ["y"] "Copy the citation key";
    CopyMenu "copy_menu" ["Y"] "Copy a citation, entry, DOI, URL or path";
    Export "export" ["x"] "Preview and export the bibliography";
    Visual "visual" ["v"] "Select a range";
    Toggle "toggle" ["space"] "Select or deselect one reference";
    Clear "clear" ["esc"] "Clear the selection, then the search";
    Refresh "refresh" ["r"] "Reload the library";
    Command "command" [":"] "Run a command";
    Help "help" ["?"] "Show this help";
    Quit "quit" ["q"] "Quit";
}

type Chord = (KeyCode, KeyModifiers);

#[derive(Debug, PartialEq, Eq)]
pub enum Lookup {
    Action(Action),
    /// The keys so far begin a longer binding.
    Prefix,
    None,
}

#[derive(Debug, Clone)]
pub struct KeyMap {
    bindings: Vec<(Vec<Chord>, Action)>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct File {
    #[serde(default)]
    normal: BTreeMap<String, Vec<String>>,
}

impl Default for KeyMap {
    fn default() -> Self {
        // The defaults are covered by a test.
        Self::new(&BTreeMap::new()).unwrap_or(Self {
            bindings: Vec::new(),
        })
    }
}

impl KeyMap {
    pub fn load(paths: &Paths) -> Result<Self> {
        let path = paths.config_dir.join("keybindings.toml");
        let text = match std::fs::read_to_string(&path) {
            Ok(text) => text,
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Self::default()),
            Err(error) => {
                return Err(Error::io(format!("cannot read {}", path.display()), &error));
            }
        };
        Self::parse(&text)
            .map_err(|error| Error::config(format!("{}: {}", path.display(), error.message)))
    }

    pub(super) fn parse(text: &str) -> Result<Self> {
        toml::from_str::<File>(text)
            .map_err(|error| Error::config(error.to_string()))
            .and_then(|file| Self::new(&file.normal))
    }

    /// Listed actions get exactly the given keys. Defaults of other actions that clash give way.
    fn new(custom: &BTreeMap<String, Vec<String>>) -> Result<Self> {
        let mut bindings: Vec<(Vec<Chord>, Action)> = Vec::new();
        for (name, keys) in custom {
            let action = Action::ALL
                .iter()
                .copied()
                .find(|action| action.name() == name)
                .ok_or_else(|| Error::config(format!("unknown action '{name}'")))?;
            for key in keys {
                let chords = parse(key)?;
                if let Some((_, other)) = bindings.iter().find(|(used, _)| clash(used, &chords)) {
                    return Err(Error::config(format!(
                        "'{key}' for {name} clashes with a key for {}",
                        other.name()
                    )));
                }
                bindings.push((chords, action));
            }
        }
        for action in Action::ALL {
            if custom.contains_key(action.name()) {
                continue;
            }
            for key in action.defaults() {
                let chords = parse(key)?;
                if !bindings.iter().any(|(used, _)| clash(used, &chords)) {
                    bindings.push((chords, *action));
                }
            }
        }
        Ok(Self { bindings })
    }

    pub fn lookup(&self, pressed: &[KeyEvent]) -> Lookup {
        let pressed: Vec<Chord> = pressed.iter().map(chord).collect();
        for (chords, action) in &self.bindings {
            if *chords == pressed {
                return Lookup::Action(*action);
            }
        }
        if self
            .bindings
            .iter()
            .any(|(chords, _)| chords.starts_with(&pressed))
        {
            Lookup::Prefix
        } else {
            Lookup::None
        }
    }

    fn labels(&self, action: Action) -> impl Iterator<Item = String> {
        self.bindings
            .iter()
            .filter(move |(_, bound)| *bound == action)
            .map(|(chords, _)| {
                let names: Vec<String> = chords.iter().map(describe).collect();
                // `g g` is usually written `gg`.
                let single = names.iter().all(|name| name.chars().count() == 1);
                names.join(if single { "" } else { " " })
            })
    }

    /// The keys of an action for display, such as `j, Down`.
    pub fn keys(&self, action: Action) -> String {
        self.labels(action).collect::<Vec<_>>().join(", ")
    }

    /// The first key of an action, for hints.
    pub fn key(&self, action: Action) -> String {
        self.labels(action).next().unwrap_or_default()
    }
}

fn clash(a: &[Chord], b: &[Chord]) -> bool {
    a.starts_with(b) || b.starts_with(a)
}

/// Ignore modifiers that are part of the character or that terminals report inconsistently.
fn chord(key: &KeyEvent) -> Chord {
    let mut modifiers = key.modifiers & (KeyModifiers::CONTROL | KeyModifiers::ALT);
    let code = match key.code {
        KeyCode::Char(c) if modifiers.contains(KeyModifiers::CONTROL) => {
            KeyCode::Char(c.to_ascii_lowercase())
        }
        KeyCode::Char(c) => KeyCode::Char(c),
        KeyCode::BackTab => KeyCode::BackTab,
        other => {
            modifiers |= key.modifiers & KeyModifiers::SHIFT;
            other
        }
    };
    (code, modifiers)
}

const NAMES: &[(&str, KeyCode, &str)] = &[
    ("enter", KeyCode::Enter, "Enter"),
    ("esc", KeyCode::Esc, "Esc"),
    ("space", KeyCode::Char(' '), "Space"),
    ("tab", KeyCode::Tab, "Tab"),
    ("backtab", KeyCode::BackTab, "Shift-Tab"),
    ("backspace", KeyCode::Backspace, "Backspace"),
    ("delete", KeyCode::Delete, "Delete"),
    ("insert", KeyCode::Insert, "Insert"),
    ("up", KeyCode::Up, "Up"),
    ("down", KeyCode::Down, "Down"),
    ("left", KeyCode::Left, "Left"),
    ("right", KeyCode::Right, "Right"),
    ("home", KeyCode::Home, "Home"),
    ("end", KeyCode::End, "End"),
    ("pageup", KeyCode::PageUp, "PgUp"),
    ("pagedown", KeyCode::PageDown, "PgDn"),
];

/// One or more keys separated by spaces: `j`, `g g`, `ctrl-d`, `f5`.
fn parse(text: &str) -> Result<Vec<Chord>> {
    let invalid = || {
        Error::config(format!(
            "'{text}' is not a key; write keys like \"j\", \"g g\", \"ctrl-d\", \"enter\" or \"f5\""
        ))
    };
    let mut chords = Vec::new();
    for word in text.split_whitespace() {
        let mut name = word;
        let mut modifiers = KeyModifiers::NONE;
        loop {
            if let Some(rest) = name.strip_prefix("ctrl-") {
                modifiers |= KeyModifiers::CONTROL;
                name = rest;
            } else if let Some(rest) = name.strip_prefix("alt-") {
                modifiers |= KeyModifiers::ALT;
                name = rest;
            } else if let Some(rest) = name.strip_prefix("shift-") {
                modifiers |= KeyModifiers::SHIFT;
                name = rest;
            } else {
                break;
            }
        }
        let mut letters = name.chars();
        let code = match (letters.next(), letters.next()) {
            (Some(c), None) => KeyCode::Char(c),
            _ => NAMES
                .iter()
                .find(|(known, _, _)| *known == name)
                .map(|(_, code, _)| *code)
                .or_else(|| {
                    let number = name.strip_prefix('f')?.parse().ok()?;
                    (1..=12).contains(&number).then_some(KeyCode::F(number))
                })
                .ok_or_else(invalid)?,
        };
        if matches!(code, KeyCode::Char(_)) && modifiers.contains(KeyModifiers::SHIFT) {
            return Err(invalid()); // write the capital letter instead
        }
        chords.push(chord(&KeyEvent::new(code, modifiers)));
    }
    if chords.is_empty() {
        return Err(invalid());
    }
    Ok(chords)
}

fn describe(chord: &Chord) -> String {
    let (code, modifiers) = chord;
    let mut name = String::new();
    for (modifier, prefix) in [
        (KeyModifiers::CONTROL, "Ctrl-"),
        (KeyModifiers::ALT, "Alt-"),
        (KeyModifiers::SHIFT, "Shift-"),
    ] {
        if modifiers.contains(modifier) {
            name.push_str(prefix);
        }
    }
    match NAMES.iter().find(|(_, known, _)| known == code) {
        Some((_, _, label)) => name.push_str(label),
        None => match code {
            KeyCode::Char(c) if modifiers.contains(KeyModifiers::CONTROL) => {
                name.push(c.to_ascii_uppercase())
            }
            KeyCode::Char(c) => name.push(*c),
            KeyCode::F(number) => name.push_str(&format!("F{number}")),
            _ => name.push('?'),
        },
    }
    name
}

#[cfg(test)]
mod tests {
    use super::*;

    fn press(text: &str) -> Vec<KeyEvent> {
        parse(text)
            .unwrap()
            .into_iter()
            .map(|(code, modifiers)| KeyEvent::new(code, modifiers))
            .collect()
    }

    fn custom(toml: &str) -> Result<KeyMap> {
        KeyMap::new(&toml::from_str::<File>(toml).unwrap().normal)
    }

    #[test]
    fn defaults_are_valid_and_complete() {
        let keys = KeyMap::new(&BTreeMap::new()).unwrap();
        for action in Action::ALL {
            for key in action.defaults() {
                assert_eq!(keys.lookup(&press(key)), Lookup::Action(*action), "{key}");
            }
        }
        assert_eq!(keys.lookup(&press("g")), Lookup::Prefix);
        assert_eq!(keys.lookup(&press("g x")), Lookup::None);
        assert_eq!(keys.keys(Action::First), "gg, Home");
    }

    #[test]
    fn custom_keys_replace_defaults() {
        let keys = custom("[normal]\ndown = [\"ctrl-n\", \"g\"]\nquit = []").unwrap();
        assert_eq!(keys.lookup(&press("ctrl-n")), Lookup::Action(Action::Down));
        assert_eq!(keys.lookup(&press("j")), Lookup::None);
        assert_eq!(keys.lookup(&press("q")), Lookup::None);
        // The default `g g` would never be reached.
        assert_eq!(keys.lookup(&press("g")), Lookup::Action(Action::Down));
        assert_eq!(keys.keys(Action::First), "Home");
    }

    #[test]
    fn mistakes_are_reported() {
        for bad in [
            "[normal]\nfly = [\"j\"]",
            "[normal]\ndown = [\"jj\"]",
            "[normal]\ndown = [\"\"]",
            "[normal]\ndown = [\"x\"]\nup = [\"x\"]",
        ] {
            assert!(custom(bad).is_err(), "{bad}");
        }
    }
}
