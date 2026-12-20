//! Organization commands, selection previews and saved views.
use super::*;
use crate::library::{organize::SavedSearch, recovery::Target};
use crate::model::Patch;
use review::Task;

#[derive(Debug)]
pub struct Browse {
    pub title: String,
    pub entries: Vec<(String, String)>,
    pub cursor: usize,
    pub saved: bool,
}

impl App {
    pub(super) fn view_options(&self) -> Options {
        Options {
            sort: self.sort,
            descending: self.descending,
            secondary: self.secondary,
            secondary_descending: self.secondary_descending,
            fuzzy: self.fuzzy,
            full_text: self.full_text,
            trash: self.trash,
            ..Options::default()
        }
    }

    pub(super) fn organize(&mut self, name: &str, arg: &str) -> Result<()> {
        match name {
            "collections" | "tags" | "saved" => {
                let saved = name == "saved";
                let mut entries = vec![];
                if saved {
                    for s in self.library.saved_searches()? {
                        entries.push((format!("{}  {}", s.name, s.query), s.name));
                    }
                } else {
                    entries.push(("All references".to_string(), String::new()));
                    let collections = name == "collections";
                    for group in self.library.groups(collections)? {
                        let field = if collections { "collection" } else { "tag" };
                        let title = if collections {
                            let label = group.name.rsplit('/').next().unwrap();
                            let depth = group.name.matches('/').count().min(8);
                            format!("{}{label}", "  ".repeat(depth))
                        } else {
                            group.name.clone()
                        };
                        entries.push((
                            format!("{title}  {}", group.count),
                            format!("{field}:\"{}\"", group.name),
                        ));
                    }
                }
                if entries.is_empty() {
                    self.info("No saved searches yet. Use :save-search NAME");
                } else {
                    self.mode = Mode::Browse(Browse {
                        title: name.into(),
                        entries,
                        cursor: 0,
                        saved,
                    });
                }
            }
            "save-search" => {
                let saved = SavedSearch {
                    name: arg.into(),
                    query: self.query.clone(),
                    options: self.view_options(),
                };
                self.maintenance(Task::SaveSearch(saved));
            }
            "load-search" => self.load_search(arg)?,
            "delete-search" => {
                self.library.saved_search(arg)?;
                self.mode = Mode::Review(Box::new(Review::Report {
                    title: "Remove saved search?".into(),
                    lines: vec![arg.to_string()],
                    scroll: 0,
                    confirm: Some(Box::new(Task::RemoveSearch(arg.into()))),
                }));
            }
            "index-pdf" => {
                let targets = self.targets();
                if targets.is_empty() {
                    return Err(Error::invalid("Select a reference to index"));
                }
                self.maintenance(Task::Index(targets));
            }
            "doi" => {
                if arg.is_empty() {
                    return Err(Error::invalid("Use :doi PATH.pdf"));
                }
                self.maintenance(Task::Doi(typed_path(&self.paths.home, arg)));
            }
            "correction" | "remove-correction" => {
                if arg.is_empty() {
                    return Err(Error::invalid(format!(
                        "Use :{name} KEY with the correction's key"
                    )));
                }
                if let Some(item) = self.require_current() {
                    self.maintenance(Task::Correction {
                        original: item.id,
                        correction: arg.to_owned(),
                        remove: name == "remove-correction",
                    });
                }
            }
            "note" => {
                if let Some(item) = self.require_current() {
                    let target = Target::new(&item.id, Some(item.revision));
                    let input = Input::multiline(&item.organization.notes);
                    self.mode = Mode::Review(Box::new(Review::Note {
                        target,
                        key: item.key,
                        input,
                    }));
                }
            }
            "fuzzy" | "full-text" => {
                let flag = if name == "fuzzy" {
                    &mut self.fuzzy
                } else {
                    &mut self.full_text
                };
                *flag = match arg {
                    "" => !*flag,
                    "on" => true,
                    "off" => false,
                    _ => return Err(Error::invalid("Use on or off")),
                };
                self.refresh();
            }
            "then" => {
                let mut words = arg.split_whitespace();
                match words.next() {
                    None | Some("off") => {
                        self.secondary = None;
                        self.secondary_descending = false;
                    }
                    Some(name) => {
                        let sort = Sort::ALL
                            .into_iter()
                            .find(|s| s.as_str() == name)
                            .ok_or_else(|| {
                                Error::invalid("Choose title, author, year, key or added")
                            })?;
                        let direction = words.next();
                        if !matches!(direction, None | Some("asc" | "desc"))
                            || words.next().is_some()
                        {
                            return Err(Error::invalid("Use :then FIELD [asc|desc]"));
                        }
                        self.secondary = Some(sort);
                        self.secondary_descending = direction == Some("desc");
                    }
                }
                self.refresh();
            }
            _ => {
                let mut patch = Patch::default();
                match name {
                    "tag" => patch.tags.add.push(arg.into()),
                    "untag" => patch.tags.remove.push(arg.into()),
                    "collect" => patch.collections.add.push(arg.into()),
                    "uncollect" => patch.collections.remove.push(arg.into()),
                    "bulk" => patch = Patch::from_json(arg)?,
                    _ => return Err(Error::invalid("Unknown edit")),
                }
                if patch.key.is_some() || patch.identifiers.is_some() || patch.relations.is_some() {
                    return Err(Error::invalid(
                        "Edit keys, identifiers and relations individually",
                    ));
                }
                let mut targets = Vec::new();
                let mut lines = vec![format!("{name} {arg}"), String::new()];
                for id in self.targets() {
                    let mut item = self.library.show(&id)?;
                    crate::library::require_active(&item)?;
                    item.apply(&patch)?;
                    targets.push(Target::new(&item.id, Some(item.revision)));
                    lines.push(format!("{}  {}", item.key, item.title()));
                }
                if targets.is_empty() {
                    return Err(Error::invalid("Nothing selected"));
                }
                self.mode = Mode::Review(Box::new(Review::Report {
                    title: format!("Apply changes to {} reference(s)?", targets.len()),
                    lines,
                    scroll: 0,
                    confirm: Some(Box::new(Task::Bulk(targets, Box::new(patch)))),
                }));
            }
        }
        Ok(())
    }

    fn load_search(&mut self, name: &str) -> Result<()> {
        let saved = self.library.saved_search(name)?;
        let options = saved.options;
        self.sort = options.sort;
        self.descending = options.descending;
        self.secondary = options.secondary;
        self.secondary_descending = options.secondary_descending;
        self.trash = options.trash;
        self.fuzzy = options.fuzzy;
        self.full_text = options.full_text;
        self.selected.clear();
        self.anchor = None;
        self.set_query(&saved.query);
        Ok(())
    }

    pub(super) fn browse_key(&mut self, mut browse: Browse, key: KeyEvent) {
        let last = browse.entries.len() - 1;
        match key.code {
            KeyCode::Esc | KeyCode::Char('q') => return,
            KeyCode::Char('j') | KeyCode::Down => browse.cursor = (browse.cursor + 1).min(last),
            KeyCode::Char('k') | KeyCode::Up => browse.cursor = browse.cursor.saturating_sub(1),
            KeyCode::Home => browse.cursor = 0,
            KeyCode::End => browse.cursor = last,
            KeyCode::Enter => {
                let query = &browse.entries[browse.cursor].1;
                if browse.saved {
                    if let Err(e) = self.load_search(query) {
                        self.error(e.message);
                    }
                } else {
                    self.selected.clear();
                    self.anchor = None;
                    self.trash = false;
                    self.set_query(query);
                }
                return;
            }
            _ => {}
        }
        self.mode = Mode::Browse(browse);
    }
}
