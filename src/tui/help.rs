//! The help screen's contents: the keys of each mode, the commands and the search terms.

use super::app::{COMMANDS, COPY_CHOICES};
use super::input::Input;
use super::keys::{Action, KeyMap};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Page {
    #[default]
    Keys,
    Commands,
    Terms,
}

impl Page {
    pub const ALL: [Self; 3] = [Self::Keys, Self::Commands, Self::Terms];

    pub fn title(self) -> &'static str {
        match self {
            Self::Keys => "Keys",
            Self::Commands => "Commands",
            Self::Terms => "Search terms",
        }
    }

    fn step(self, count: usize) -> Self {
        Self::ALL[(self as usize + count) % Self::ALL.len()]
    }

    pub fn next(self) -> Self {
        self.step(1)
    }

    pub fn previous(self) -> Self {
        self.step(Self::ALL.len() - 1)
    }

    fn groups(self) -> &'static [Group] {
        match self {
            Self::Keys => MODES,
            Self::Commands => TOPICS,
            Self::Terms => TERMS,
        }
    }
}

#[derive(Debug, Default)]
pub struct Help {
    pub page: Page,
    pub search: Input,
    /// Keys go to the search field instead of scrolling.
    pub typing: bool,
    pub scroll: usize,
}

impl Help {
    pub fn new(query: &str) -> Self {
        Self {
            search: Input::new(query),
            ..Self::default()
        }
    }
}

enum Entry {
    Key(Action),
    /// The current keys of some actions, with what they do in this mode.
    As(&'static [Action], &'static str),
    /// Keys that cannot be changed, or a search term.
    Text(&'static str, &'static str),
    Command(&'static str),
    CopyChoices,
}

use Entry::{As, Command, CopyChoices, Key, Text};

/// A mode, named as in the bottom line, or nothing on the other pages. Then its parts, which have
/// titles if there are several.
type Group = (&'static str, &'static [(&'static str, &'static [Entry])]);

const CLOSE: Entry = Text("Esc, q", "Close");
const CANCEL: Entry = Text("Esc", "Cancel");

const MODES: &[Group] = &[
    (
        "NORMAL",
        &[
            (
                "Move",
                &[
                    Key(Action::Down),
                    Key(Action::Up),
                    Key(Action::PageDown),
                    Key(Action::PageUp),
                    Key(Action::First),
                    Key(Action::Last),
                ],
            ),
            (
                "Find and view",
                &[
                    Key(Action::Search),
                    Key(Action::Sort),
                    Key(Action::Reverse),
                    Key(Action::Collections),
                    Key(Action::Details),
                    Key(Action::OpenUrl),
                    Key(Action::ToggleTrash),
                ],
            ),
            (
                "Add and edit",
                &[
                    Key(Action::Add),
                    Key(Action::Import),
                    Key(Action::Edit),
                    Key(Action::Note),
                    Key(Action::Fetch),
                ],
            ),
            (
                "Files",
                &[Key(Action::Open), Key(Action::Files), Key(Action::Attach)],
            ),
            (
                "Select, copy and export",
                &[
                    Key(Action::Toggle),
                    Key(Action::Visual),
                    Key(Action::Clear),
                    Key(Action::CopyKey),
                    Key(Action::CopyMenu),
                    Key(Action::Export),
                ],
            ),
            (
                "Delete and undo",
                &[Key(Action::Trash), Key(Action::Purge), Key(Action::Undo)],
            ),
            (
                "Foli",
                &[
                    Key(Action::Command),
                    Key(Action::Help),
                    Key(Action::Refresh),
                    Key(Action::Quit),
                ],
            ),
        ],
    ),
    (
        "VISUAL",
        &[(
            "",
            &[
                As(&[Action::Down, Action::Up], "Extend or shrink the range"),
                As(&[Action::Visual], "Keep the range selected"),
                As(&[Action::Clear], "Drop the range"),
                As(
                    &[Action::CopyKey, Action::CopyMenu, Action::Export],
                    "Copy or export the selection",
                ),
                As(&[Action::Trash], "Move the selection to trash"),
                As(&[Action::Purge], "Permanently delete the selection"),
            ],
        )],
    ),
    (
        "TRASH",
        &[(
            "",
            &[
                As(&[Action::Trash], "Restore from trash"),
                As(&[Action::Purge], "Permanently delete"),
                As(&[Action::ToggleTrash], "Go back to the library"),
            ],
        )],
    ),
    (
        "FILES",
        &[(
            "",
            &[
                Text("Enter", "Open"),
                Text("b", "Download with the browser extension"),
                Text("a, F", "Attach another file"),
                Text("p", "Make it the primary file"),
                Text("l", "Relink to another file"),
                Text("r", "Rename to match the reference"),
                Text("d", "Detach; the file stays on disk"),
                Text("D", "Delete from disk"),
                Text("j, k", "Move"),
                CLOSE,
            ],
        )],
    ),
    ("COPY", &[("", &[CopyChoices, Text("Esc, q", "Cancel")])]),
    (
        "EXPORT",
        &[(
            "",
            &[
                Text("b", "Next format"),
                Text("a", "All references or the selection"),
                Text("y", "Copy"),
                Text("w, s", "Write to a file"),
                Text("j, k", "Scroll"),
                Text("g, G", "Go to the start or the end"),
                CLOSE,
            ],
        )],
    ),
    (
        "BROWSE",
        &[(
            "",
            &[
                Text("Enter", "Open the collection, tag or saved search"),
                Text("j, k", "Move"),
                CLOSE,
            ],
        )],
    ),
    (
        "SEARCH",
        &[(
            "",
            &[
                Text("Enter", "Keep the search"),
                Text("Esc", "Go back to the previous search"),
                Text("Up, Down", "Move in the list"),
            ],
        )],
    ),
    (
        "COMMAND",
        &[(
            "",
            &[
                Text("Tab", "Complete the command"),
                Text("Enter", "Run it"),
                CANCEL,
            ],
        )],
    ),
    (
        "INSERT",
        &[
            (
                "Reference",
                &[
                    Text("Tab, Enter, Down", "Next field"),
                    Text("Shift-Tab, Up", "Previous field"),
                    Text("Left, Right", "Change the type"),
                    Text("Ctrl-S, F2", "Save"),
                    Text("Esc", "Cancel; asks first after changes"),
                ],
            ),
            (
                "Attach a file",
                &[
                    Text("Tab", "Complete the path, then next field"),
                    Text("Space", "Mark as the primary file"),
                    Text("Enter", "Attach"),
                    CANCEL,
                ],
            ),
            (
                "Any text field",
                &[
                    Text("Ctrl-A, Ctrl-E", "Go to the start or end of the line"),
                    Text("Ctrl-U, Ctrl-K", "Delete to the start or end"),
                    Text("Ctrl-W", "Delete a word"),
                ],
            ),
        ],
    ),
    (
        "IMPORT",
        &[(
            "",
            &[
                Text("Enter", "Look up and review"),
                Text("Alt-Enter", "New line"),
                CANCEL,
            ],
        )],
    ),
    (
        "REVIEW",
        &[
            (
                "Imported references",
                &[
                    Text("Space", "Include or leave out"),
                    Text("e, Enter", "Edit"),
                    Text("r", "Retry the lookup"),
                    Text("Ctrl-S, F2", "Save"),
                    CANCEL,
                ],
            ),
            (
                "Confirmations",
                &[
                    Text("y, Enter", "Confirm"),
                    Text("f", "Also delete Foli's copies (PURGE)"),
                    CANCEL,
                ],
            ),
            (
                "Notes, new metadata and key formula",
                &[Text("Ctrl-S, F2", "Save"), CANCEL],
            ),
        ],
    ),
    (
        "HELP",
        &[(
            "",
            &[
                Text("Tab, Shift-Tab", "Next or previous page"),
                Text("/", "Search all pages"),
                Text("j, k", "Scroll"),
                Text("g, G", "Go to the start or the end"),
                CLOSE,
            ],
        )],
    ),
];

/// How to get to a mode.
enum Way {
    /// The keys of these actions, then commands.
    Press(&'static [Action], &'static [&'static str]),
    Note(&'static str),
}

use Way::{Note, Press};

/// The ways into a mode, or into one part of it.
const WAYS: &[(&str, &str, Way)] = &[
    ("NORMAL", "", Note("Foli starts here")),
    ("VISUAL", "", Press(&[Action::Visual], &[])),
    ("TRASH", "", Press(&[Action::ToggleTrash], &[])),
    ("FILES", "", Press(&[Action::Files], &[])),
    ("COPY", "", Press(&[Action::CopyMenu], &[])),
    ("EXPORT", "", Press(&[Action::Export], &[])),
    (
        "BROWSE",
        "",
        Press(&[Action::Collections], &[":tags", ":saved"]),
    ),
    ("SEARCH", "", Press(&[Action::Search], &[])),
    ("COMMAND", "", Press(&[Action::Command], &[])),
    (
        "INSERT",
        "Reference",
        Press(&[Action::Add, Action::Edit], &[]),
    ),
    ("INSERT", "Attach a file", Press(&[Action::Attach], &[])),
    ("IMPORT", "", Press(&[Action::Import], &[])),
    ("REVIEW", "Imported references", Note("follows IMPORT")),
    (
        "REVIEW",
        "Confirmations",
        Press(
            &[Action::Trash, Action::Purge, Action::Undo],
            &[":regenerate"],
        ),
    ),
    (
        "REVIEW",
        "Notes, new metadata and key formula",
        Press(&[Action::Note, Action::Fetch], &[":formula"]),
    ),
    ("HELP", "", Press(&[Action::Help], &[])),
];

/// How to get to a mode, for display. Without keys, the words say it all.
#[derive(Debug, PartialEq, Eq)]
pub struct Hint {
    pub words: &'static str,
    pub keys: Vec<String>,
}

fn hint(keys: &KeyMap, mode: &str, part: &str) -> Option<Hint> {
    let (.., way) = WAYS.iter().find(|way| (way.0, way.1) == (mode, part))?;
    match way {
        Note(words) => Some(Hint {
            words,
            keys: Vec::new(),
        }),
        Press(actions, commands) => {
            let mut keys: Vec<String> = actions.iter().map(|action| keys.key(*action)).collect();
            keys.retain(|key| !key.is_empty());
            keys.extend(commands.iter().map(|command| command.to_string()));
            (!keys.is_empty()).then_some(Hint {
                words: "press",
                keys,
            })
        }
    }
}

const TOPICS: &[Group] = &[
    (
        "",
        &[(
            "Search and sort",
            &[
                Command("search"),
                Command("sort"),
                Command("then"),
                Command("fuzzy"),
                Command("full-text"),
                Command("saved"),
                Command("save-search"),
                Command("load-search"),
                Command("delete-search"),
            ],
        )],
    ),
    (
        "",
        &[(
            "Add and edit",
            &[
                Command("add"),
                Command("import"),
                Command("doi"),
                Command("edit"),
                Command("note"),
                Command("correction"),
                Command("remove-correction"),
                Command("fetch"),
                Command("bulk"),
                Command("formula"),
                Command("regenerate"),
            ],
        )],
    ),
    (
        "",
        &[(
            "Files and PDF downloads",
            &[
                Command("open"),
                Command("files"),
                Command("attach"),
                Command("download"),
                Command("browser"),
                Command("downloads"),
                Command("cancel"),
                Command("index-pdf"),
            ],
        )],
    ),
    (
        "",
        &[(
            "Select, copy and export",
            &[Command("select"), Command("copy"), Command("export")],
        )],
    ),
    (
        "",
        &[(
            "Collections and tags",
            &[
                Command("collections"),
                Command("collect"),
                Command("uncollect"),
                Command("tags"),
                Command("tag"),
                Command("untag"),
            ],
        )],
    ),
    (
        "",
        &[(
            "Delete and undo",
            &[
                Command("trash"),
                Command("restore"),
                Command("toggle_trash"),
                Command("undo"),
            ],
        )],
    ),
    (
        "",
        &[(
            "Foli",
            &[
                Command("details"),
                Command("width"),
                Command("refresh"),
                Command("help"),
                Command("quit"),
            ],
        )],
    ),
    (
        "",
        &[(
            "Check and back up",
            &[
                Command("check"),
                Command("diagnostics"),
                Command("backup"),
                Command("recover"),
            ],
        )],
    ),
];

const TERMS: &[Group] = &[
    (
        "",
        &[(
            "Words",
            &[
                Text("type theory", "All words must match, as prefixes"),
                Text("\"type theory\"", "An exact phrase"),
            ],
        )],
    ),
    (
        "",
        &[(
            "One field",
            &[
                Text("title:", "Words in the title"),
                Text("author:", "Names"),
                Text("key:", "Citation keys"),
                Text("tag:", "Tags"),
                Text("collection:", "Collections"),
                Text("note:", "Markdown notes"),
                Text("pdf:", "Indexed PDF text"),
            ],
        )],
    ),
    (
        "",
        &[(
            "Exact values",
            &[
                Text("year:2015", "A year"),
                Text("year:1980..1990", "A range of years"),
                Text("type:book", "Type of reference"),
                Text("doi: arxiv: isbn: pmid:", "An identifier"),
                Text("has:pdf, has:file", "References with files"),
            ],
        )],
    ),
];

/// What to press or type, and what it does.
#[derive(Debug, Clone)]
pub struct Row {
    pub keys: String,
    pub text: &'static str,
}

impl Entry {
    fn rows(&self, keys: &KeyMap) -> Vec<Row> {
        let bound = |keys: String| {
            if keys.is_empty() {
                "(none)".into()
            } else {
                keys
            }
        };
        let row = |keys: String, text| vec![Row { keys, text }];
        match *self {
            Key(action) => row(bound(keys.keys(action)), action.help()),
            As([action], text) => row(bound(keys.keys(*action)), text),
            As(actions, text) => {
                let mut first: Vec<String> = actions.iter().map(|a| keys.key(*a)).collect();
                first.retain(|key| !key.is_empty());
                row(bound(first.join(", ")), text)
            }
            Text(keys, text) => row(keys.into(), text),
            Command(name) => COMMANDS
                .iter()
                .filter(|known| known.0 == name)
                .flat_map(|(name, arguments, text)| {
                    row(format!(":{name} {arguments}").trim_end().into(), text)
                })
                .collect(),
            CopyChoices => COPY_CHOICES
                .iter()
                .flat_map(|(letter, _, text)| row(letter.to_string(), text))
                .collect(),
        }
    }
}

/// A group to show in one box.
#[derive(Debug)]
pub struct Section {
    /// A mode, or while searching the page that the parts come from.
    pub label: &'static str,
    pub hint: Option<Hint>,
    pub parts: Vec<Part>,
}

#[derive(Debug)]
pub struct Part {
    pub title: &'static str,
    pub hint: Option<Hint>,
    pub rows: Vec<Row>,
}

/// The groups of a page, with the `current` mode first. A query searches all pages for rows that
/// have every word in their label, part, keys or description. A single character looks up what
/// that key does in each mode, if anything.
pub fn sections(keys: &KeyMap, page: Page, query: &str, current: &str) -> Vec<Section> {
    let query = query.trim();
    let pages = if query.is_empty() {
        std::slice::from_ref(&page)
    } else {
        &Page::ALL
    };
    let mut sections: Vec<Section> = pages
        .iter()
        .flat_map(|page| page.groups().iter().map(move |group| (page, group)))
        .map(|(page, (mode, parts))| Section {
            label: match page {
                _ if !mode.is_empty() || query.is_empty() => mode,
                Page::Keys => mode,
                Page::Commands => "COMMANDS",
                Page::Terms => "SEARCH TERMS",
            },
            hint: hint(keys, mode, ""),
            parts: parts
                .iter()
                .map(|(title, entries)| Part {
                    title,
                    hint: match *title {
                        "" => None, // the mode has it
                        title => hint(keys, mode, title),
                    },
                    rows: entries.iter().flat_map(|entry| entry.rows(keys)).collect(),
                })
                .collect(),
        })
        .collect();
    sections.sort_by_key(|section| section.label != current);
    if query.is_empty() {
        return sections;
    }

    let is_key = |row: &Row| row.keys.split(", ").any(|key| key == query);
    let lookup = query.chars().count() == 1
        && sections
            .iter()
            .flat_map(|section| &section.parts)
            .any(|part| part.rows.iter().any(is_key));
    let lower = query.to_lowercase();
    for section in &mut sections {
        for Part { title, rows, .. } in &mut section.parts {
            rows.retain(|row| {
                let text = format!("{} {title} {} {}", section.label, row.keys, row.text);
                let text = text.to_lowercase();
                if lookup {
                    is_key(row)
                } else {
                    lower.split_whitespace().all(|word| text.contains(word))
                }
            });
        }
        section.parts.retain(|part| !part.rows.is_empty());
    }
    sections.retain(|section| !section.parts.is_empty());
    sections
}

#[cfg(test)]
mod tests {
    use super::*;

    fn found(keys: &KeyMap, query: &str) -> Vec<(&'static str, String)> {
        sections(keys, Page::Keys, query, "NORMAL")
            .into_iter()
            .flat_map(|section| {
                let rows = section.parts.into_iter().flat_map(|part| part.rows);
                rows.map(move |row| (section.label, row.keys))
            })
            .collect()
    }

    fn pairs<'a>(found: &'a [(&'static str, String)]) -> Vec<(&'static str, &'a str)> {
        found
            .iter()
            .map(|(mode, keys)| (*mode, keys.as_str()))
            .collect()
    }

    #[test]
    fn every_action_and_command_is_listed_once() {
        let entries = |page: Page| {
            let parts = page.groups().iter().flat_map(|(_, parts)| parts.iter());
            parts.flat_map(|(_, entries)| entries.iter())
        };
        for action in Action::ALL {
            let count = entries(Page::Keys)
                .filter(|entry| matches!(entry, Key(listed) if listed == action))
                .count();
            assert_eq!(count, 1, "{}", action.name());
        }
        for (name, ..) in COMMANDS {
            let count = entries(Page::Commands)
                .filter(|entry| matches!(entry, Command(listed) if listed == name))
                .count();
            assert_eq!(count, 1, ":{name}");
        }
        assert_eq!(entries(Page::Commands).count(), COMMANDS.len());
    }

    #[test]
    fn only_modes_with_several_parts_have_subtitles() {
        for (mode, parts) in MODES {
            for (title, _) in *parts {
                assert_eq!(title.is_empty(), parts.len() == 1, "{mode}: {title}");
            }
        }
    }

    #[test]
    fn every_mode_says_how_to_enter_it() {
        for (mode, parts) in MODES {
            let known = |part: &str| WAYS.iter().any(|way| (way.0, way.1) == (*mode, part));
            assert!(
                known("") || parts.iter().any(|(part, _)| known(part)),
                "{mode}"
            );
        }
        for (mode, part, _) in WAYS {
            let group = MODES.iter().find(|group| group.0 == *mode).unwrap();
            assert!(
                part.is_empty() || group.1.iter().any(|p| p.0 == *part),
                "{mode}: {part}"
            );
        }
        // The keys follow the configuration. An unbound mode gives no advice.
        let keys = KeyMap::parse("[normal]\nfiles = [\"z z\", \"f5\"]\nvisual = []").unwrap();
        let press = |mode, part| hint(&keys, mode, part).map(|hint| hint.keys);
        assert_eq!(press("FILES", ""), Some(vec!["zz".into()]));
        assert_eq!(press("VISUAL", ""), None);
        let browse = ["c", ":tags", ":saved"].map(String::from);
        assert_eq!(press("BROWSE", ""), Some(browse.to_vec()));
    }

    #[test]
    fn the_current_mode_comes_first_on_its_page() {
        let keys = KeyMap::default();
        let labels = |page, current| -> Vec<&str> {
            let sections = sections(&keys, page, "", current);
            sections.into_iter().map(|section| section.label).collect()
        };
        assert_eq!(labels(Page::Keys, "NORMAL")[..2], ["NORMAL", "VISUAL"]);
        assert_eq!(
            labels(Page::Keys, "TRASH")[..3],
            ["TRASH", "NORMAL", "VISUAL"]
        );
        assert!(labels(Page::Commands, "TRASH").iter().all(|l| l.is_empty()));
        assert_eq!(Page::Keys.previous(), Page::Terms);
        assert_eq!(Page::Terms.next(), Page::Keys);
    }

    #[test]
    fn words_match_modes_topics_keys_and_descriptions_on_all_pages() {
        let keys = KeyMap::default();
        assert_eq!(pairs(&found(&keys, "PgDn")), [("NORMAL", "Ctrl-D, PgDn")]);
        assert_eq!(
            pairs(&found(&keys, ":untag")),
            [("COMMANDS", ":untag NAME")]
        );
        assert_eq!(
            pairs(&found(&keys, "year range")),
            [("SEARCH TERMS", "year:1980..1990")]
        );
        assert_eq!(pairs(&found(&keys, "files rename")), [("FILES", "r")]);
        assert!(found(&keys, "citation formula download").is_empty());
        // The part's title finds the usual way to delete, which is called moving to the trash.
        let delete = found(&keys, "DELETE");
        assert!(delete.contains(&("NORMAL", "d".into())));
        assert!(delete.contains(&("COMMANDS", ":trash".into())));
    }

    #[test]
    fn a_single_character_shows_what_its_key_does_in_each_mode() {
        let keys = KeyMap::default();
        assert_eq!(
            pairs(&found(&keys, "D")),
            [
                ("NORMAL", "D"),
                ("VISUAL", "D"),
                ("TRASH", "D"),
                ("FILES", "D")
            ]
        );
        // No key is bound to it, so this is the start of a word.
        assert!(found(&keys, "z").contains(&("COMMANDS", ":fuzzy [on|off]".into())));
        let keys = KeyMap::parse("[normal]\ntrash = [\"z\"]\nquit = []").unwrap();
        assert_eq!(
            pairs(&found(&keys, "z")),
            [("NORMAL", "z"), ("VISUAL", "z"), ("TRASH", "z")]
        );
        assert!(found(&keys, "quit").contains(&("NORMAL", "(none)".into())));
    }
}
