//! Drives the interface against a temporary library and an in-memory screen.

use std::fs;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use crossterm::event::{
    Event, KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use tempfile::TempDir;

use super::app::{App, Mode};
use super::editor::Prompt;
use super::keys::KeyMap;
use super::view;
use super::theme::Palette;
use crate::config::{CommandLine, Config, Paths, Theme};
use crate::library::Library;
use crate::model::{Item, Patch, TextField};

struct Session {
    dir: TempDir,
    app: App,
    terminal: Terminal<TestBackend>,
}

impl Session {
    fn new(items: &[&str]) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().to_path_buf();
        let paths = Paths::resolve(|name| (name == "HOME").then(|| home.clone().into())).unwrap();
        // Stand-ins for the clipboard and the viewer. They run through /bin/sh, so nothing
        // executes a file that another thread may still be writing.
        let script = |name: &str, body: &str| {
            let path = home.join(name);
            fs::write(&path, body).unwrap();
            let words = ["/bin/sh".to_string(), path.to_str().unwrap().to_string()];
            (words.to_vec(), home.join(format!("{name}.out")))
        };
        let (mut copy, copied) = script("copy", "cat > \"$1.tmp\" && mv \"$1.tmp\" \"$1\"\n");
        copy.push(copied.to_str().unwrap().to_string());
        let (mut view, viewed) = script("view", "printf '%s' \"$2\" > \"$1\"\n");
        view.push(viewed.to_str().unwrap().to_string());
        let mut config = Config::default();
        config.clipboard.command = Some(CommandLine::Words(copy));
        config
            .viewers
            .insert("default".into(), CommandLine::Words(view));
        let (mut browse, browsed) = script("browse", "printf '%s' \"$2\" > \"$1\"\n");
        browse.push(browsed.to_str().unwrap().to_string());
        config
            .viewers
            .insert("browser".into(), CommandLine::Words(browse));

        let mut library = Library::open(paths.clone(), config.clone(), true).unwrap();
        for item in items {
            library
                .add(&Patch::from_json(item).unwrap(), false)
                .unwrap();
        }
        let app = App::new(paths, config, KeyMap::default()).unwrap();
        Self {
            dir,
            app,
            terminal: Terminal::new(TestBackend::new(80, 24)).unwrap(),
        }
    }

    fn path(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }

    /// A second connection, standing in for the CLI.
    fn other(&self) -> Library {
        let home = self.dir.path().to_path_buf();
        let paths = Paths::resolve(|name| (name == "HOME").then(|| home.clone().into())).unwrap();
        Library::open(paths, Config::default(), true).unwrap()
    }

    fn press(&mut self, code: KeyCode) {
        self.app
            .handle(Event::Key(KeyEvent::new(code, KeyModifiers::NONE)));
    }

    fn control(&mut self, letter: char) {
        let key = KeyEvent::new(KeyCode::Char(letter), KeyModifiers::CONTROL);
        self.app.handle(Event::Key(key));
    }

    fn mouse(&mut self, kind: MouseEventKind, column: u16, row: u16) {
        self.screen();
        self.app.handle(Event::Mouse(MouseEvent {
            kind,
            column,
            row,
            modifiers: KeyModifiers::NONE,
        }));
    }

    fn click(&mut self, column: u16, row: u16) {
        self.mouse(MouseEventKind::Down(MouseButton::Left), column, row);
    }

    fn button(&mut self, name: &str) {
        let screen = self.screen();
        let (x, y) = screen
            .lines()
            .enumerate()
            .find_map(|(y, line)| line.find(&format!(" {name} ")).map(|x| (x + 1, y)))
            .unwrap_or_else(|| panic!("missing button {name}\n{screen}"));
        self.click(x as u16, y as u16);
    }

    fn keys(&mut self, text: &str) {
        for c in text.chars() {
            self.press(KeyCode::Char(c));
        }
    }

    fn finish_jobs(&mut self) {
        let deadline = Instant::now() + Duration::from_secs(30);
        while self.app.wait_for_job(Duration::from_secs(1)) {
            assert!(Instant::now() < deadline, "a job did not finish");
        }
    }

    fn screen(&mut self) -> String {
        self.terminal
            .draw(|frame| view::draw(frame, &mut self.app))
            .unwrap();
        let buffer = self.terminal.backend().buffer();
        let width = usize::from(buffer.area.width);
        buffer
            .content()
            .chunks(width)
            .map(|row| row.iter().map(|cell| cell.symbol()).collect::<String>() + "\n")
            .collect()
    }

    #[track_caller]
    fn shows(&mut self, text: &str) {
        let screen = self.screen();
        assert!(screen.contains(text), "missing: {text}\n{screen}");
    }

    fn item(&self, key: &str) -> Item {
        self.other().show(key).unwrap()
    }

    fn copied(&self) -> String {
        fs::read_to_string(self.path("copy.out")).unwrap()
    }
}

const ONE: &str = r#"{"type":"book","title":"Alpha","key":"one","year":2001,
    "contributors":[{"family":"Zorn","given":"Max"}]}"#;
const TWO: &str = r#"{"type":"book","title":"Beta","key":"two","year":1999,
    "contributors":[{"family":"Gödel","given":"Kurt"}]}"#;

/// The colors the tests expect, unless they choose a theme.
fn palette() -> &'static Palette {
    Palette::of(Theme::default())
}

fn on_cursor(cell: &ratatui::buffer::Cell) -> bool {
    Some(cell.bg) == palette().cursor.bg
}

#[test]
fn the_everyday_workflow() {
    let mut session = Session::new(&[]);
    session.shows("Your library is empty");
    session.keys("a");
    session.shows("enter a title");
    session.keys("Displayed Categories");
    session.press(KeyCode::Tab);
    session.press(KeyCode::Tab);
    session.keys("Ahrens, Benedikt; Peter Lumsdaine");
    session.shows("family Lumsdaine / given Peter");
    session.press(KeyCode::Tab);
    session.keys("2019");
    session.shows("Citation key: ahrensDisplayedCategories2019");
    session.control('s');
    session.finish_jobs();
    session.shows("Added ahrensDisplayedCategories2019");
    let bibliography = fs::read_to_string(session.path("Library/references.bib")).unwrap();
    assert!(bibliography.contains("@article{ahrensDisplayedCategories2019,"));

    // Attach a file with spaces in its path, completing the name.
    fs::write(session.path("my paper.pdf"), "pdf").unwrap();
    session.keys("F~/my");
    session.press(KeyCode::Tab);
    session.shows("Copies the file to:");
    session.press(KeyCode::Enter);
    session.finish_jobs();
    let stored = "Displayed Categories - Ahrens and Lumsdaine (2019).pdf";
    let stored = session.path("Library").join(stored);
    assert!(stored.exists());

    session.keys("/lumsd");
    session.press(KeyCode::Enter);
    assert_eq!(session.app.ids.len(), 1);
    session.press(KeyCode::Enter);
    session.finish_jobs();
    let deadline = Instant::now() + Duration::from_secs(10);
    while fs::read_to_string(session.path("view.out")).unwrap_or_default()
        != stored.to_str().unwrap()
    {
        assert!(Instant::now() < deadline, "the viewer did not run");
        std::thread::sleep(Duration::from_millis(20));
    }

    session.keys("y");
    session.finish_jobs();
    assert_eq!(session.copied(), "ahrensDisplayedCategories2019");
    session.keys("q");
    assert!(session.app.quit);
}

#[test]
fn searching_sorting_and_moving() {
    let mut session = Session::new(&[ONE, TWO]);
    session.shows("2 references | sort title asc");
    session.keys("G");
    assert_eq!(session.app.cursor, 1);
    session.keys("gg");
    assert_eq!(session.app.cursor, 0);

    session.keys("/\"");
    assert_eq!(session.app.ids.len(), 2); // incomplete queries keep the list
    session.shows("unclosed quote");
    session.press(KeyCode::Backspace);
    session.keys("author:godel");
    assert_eq!(session.app.ids.len(), 1);
    session.shows("Beta");
    session.press(KeyCode::Esc);
    assert_eq!(session.app.ids.len(), 2);

    session.keys(":sort year desc");
    session.press(KeyCode::Enter);
    assert_eq!(session.app.item(0).unwrap().key, "one");
    session.keys("S");
    assert_eq!(session.app.item(0).unwrap().key, "two");
    session.keys(":nonsense");
    session.press(KeyCode::Enter);
    session.shows("Unknown command 'nonsense'");
}

#[test]
fn clicking_a_row_moves_the_cursor_to_it() {
    let mut session = Session::new(&[ONE, TWO]);
    let screen = session.screen();
    let row = |title: &str| screen.lines().position(|line| line.contains(title)).unwrap() as u16;
    let (alpha, beta) = (row("Alpha"), row("Beta"));
    session.click(5, beta);
    assert_eq!(session.app.cursor, 1);
    session.shows("Gödel");
    // The header, the column titles and the rows below the list leave the cursor alone.
    session.click(5, 0);
    session.click(5, alpha - 1);
    session.click(5, beta + 1);
    assert_eq!(session.app.cursor, 1);
    session.click(5, alpha);
    assert_eq!(session.app.cursor, 0);
    session.mouse(MouseEventKind::ScrollDown, 5, alpha);
    assert_eq!(session.app.cursor, 1);
    session.mouse(MouseEventKind::ScrollUp, 5, alpha);
    assert_eq!(session.app.cursor, 0);
    // Clicks reach the list only in normal mode.
    session.keys("/");
    session.click(5, beta);
    assert_eq!(session.app.cursor, 0);
}

#[test]
fn column_choices_survive_restart_and_invalid_input() {
    let mut session = Session::new(&[ONE]);
    for command in [":width key 22", ":width authors hide", ":sort year desc"] {
        session.keys(command);
        session.press(KeyCode::Enter);
    }
    session.app.save_preferences();
    let home = session.dir.path();
    let paths = Paths::resolve(|name| (name == "HOME").then(|| home.into())).unwrap();
    session.app = App::new(paths, Config::default(), KeyMap::default()).unwrap();
    session.shows("sort year desc");
    let screen = session.screen();
    let header = screen.lines().nth(1).unwrap();
    let names: Vec<&str> = header.split_whitespace().collect();
    assert_eq!(names, ["Title", "Year", "File", "Citation", "key"]);
    // The key takes the last 22 of the 80 columns.
    assert_eq!(header.find("Citation key"), Some(58));

    session.keys(":width key 1");
    session.press(KeyCode::Enter);
    session.shows("Use :width");
    assert_eq!(session.app.columns.key, Some(22));
    session.keys(":width authors auto");
    session.press(KeyCode::Enter);
    let screen = session.screen();
    let names: Vec<&str> = screen.lines().nth(1).unwrap().split_whitespace().collect();
    assert_eq!(
        names,
        ["Title", "Authors", "Year", "File", "Citation", "key"]
    );
    session.keys(":width key hide");
    session.press(KeyCode::Enter);
    let screen = session.screen();
    let names: Vec<&str> = screen.lines().nth(1).unwrap().split_whitespace().collect();
    assert_eq!(names, ["Title", "Authors", "Year", "File"]);
}

#[test]
fn wide_terminals_keep_columns_together_and_show_whole_keys() {
    let key = "forsbergFiniteAxiomatisationInductiveInductive2012";
    let item = ONE.replace(r#""key":"one""#, &format!(r#""key":"{key}""#));
    let mut s = Session::new(&[&item]);
    s.terminal = Terminal::new(TestBackend::new(200, 24)).unwrap();
    s.press(KeyCode::Tab);
    let screen = s.screen();
    let header = screen.lines().nth(1).unwrap();
    assert_eq!(header.find("Authors"), Some(84));
    assert!(screen.lines().nth(2).unwrap().contains(key));

    for command in [":width key 22", ":width key hide"] {
        s.keys(command);
        s.press(KeyCode::Enter);
        let screen = s.screen();
        let header = screen.lines().nth(1).unwrap();
        assert_eq!(header.find("Authors"), Some(84), "{command}");
        let edge = &s.terminal.backend().buffer()[(199, 2)];
        assert!(on_cursor(edge), "{command}");
    }
}

#[test]
fn details_follow_the_terminal_width() {
    let mut s = Session::new(&[ONE, TWO]);
    s.keys("j");
    // Where the top left corner of the details goes.
    for (width, height, corner) in [
        (272, 30, Some((172, 1))),
        (200, 30, Some((141, 1))),
        (200, 10, Some((141, 1))),
        (199, 30, Some((0, 17))),
        (80, 24, Some((0, 14))),
        (80, 12, None),
        (272, 30, Some((172, 1))),
    ] {
        s.terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        s.screen();
        let buffer = s.terminal.backend().buffer();
        let found = (0..height)
            .flat_map(|y| (0..width).map(move |x| (x, y)))
            .find(|&at| buffer[at].symbol() == "┌");
        assert_eq!(found, corner, "{width}x{height}");
        // The cursor stays on its reference and ends with the list.
        assert_eq!(s.app.cursor, 1);
        let edge = corner.filter(|at| at.0 > 0).map_or(width, |at| at.0 - 1);
        assert!(on_cursor(&buffer[(0, 3)]));
        assert!(on_cursor(&buffer[(edge - 1, 3)]));
        if edge < width {
            assert!(!on_cursor(&buffer[(edge, 3)]));
        }
    }
    // Columns that are hidden leave their space to the details.
    s.keys(":width key hide");
    s.press(KeyCode::Enter);
    s.screen();
    assert_eq!(s.terminal.backend().buffer()[(128, 1)].symbol(), "┌");
}

#[test]
fn details_show_date_venue_and_publisher_on_separate_lines() {
    let mut s = Session::new(&[
        r#"{"type":"conference_paper","title":"Alpha","key":"one","issued":"2011-09",
            "container_title":"Proceedings","publisher":"Springer"}"#,
        r#"{"type":"book","title":"Beta","key":"two","year":1999}"#,
    ]);
    s.shows("Date          2011-09 ");
    s.shows("Published in  Proceedings ");
    s.shows("Publisher     Springer ");
    s.keys("j");
    s.shows("Date          1999 ");
    let screen = s.screen();
    assert!(!screen.contains("Published in") && !screen.contains("Publisher"));
}

#[test]
fn details_show_the_type() {
    let mut s = Session::new(&[
        r#"{"type":"conference_paper","title":"Alpha","key":"one"}"#,
        r#"{"type":"book","title":"Beta","key":"two"}"#,
    ]);
    s.shows("Type          conference_paper ");
    s.keys("j");
    s.shows("Type          book ");
}

#[test]
fn catppuccin_mocha_colors_the_list_details_and_mode() {
    use ratatui::style::{Color, Modifier};
    assert_eq!(Theme::default(), Theme::CatppuccinMocha);
    let mut s = Session::new(&[ONE, TWO]);
    let screen = s.screen();
    let at = |text: &str| {
        let mut lines = screen.lines().enumerate();
        let (y, line) = lines.find(|(_, line)| line.contains(text)).unwrap();
        let x = line[..line.find(text).unwrap()].chars().count();
        (x as u16, y as u16)
    };
    let buffer = s.terminal.backend().buffer();
    assert_eq!(buffer[at("1999")].fg, Color::Rgb(0xfa, 0xb3, 0x87));
    // The list is sorted by title.
    assert_eq!(buffer[at("Title")].fg, Color::Rgb(0xcb, 0xa6, 0xf7));
    assert_ne!(buffer[at("Year")].fg, buffer[at("Title")].fg);
    let label = &buffer[at("Authors       Max")];
    assert!(label.modifier.contains(Modifier::BOLD));
    assert_eq!(buffer[at("Max Zorn")].fg, Color::Rgb(0x74, 0xc7, 0xec));
    assert_eq!(buffer[at(" NORMAL ")].bg, Color::Rgb(0x89, 0xb4, 0xfa));
}

#[test]
fn the_terminal_theme_keeps_to_the_terminal_palette() {
    use ratatui::style::Color;
    let mut s = Session::new(&[ONE, TWO]);
    s.app.theme = Theme::Terminal;
    s.screen();
    let buffer = s.terminal.backend().buffer();
    let rgb = |color| matches!(color, Color::Rgb(..));
    assert!(!buffer.content().iter().any(|cell| rgb(cell.fg) || rgb(cell.bg)));
}

#[test]
fn details_separate_people_by_role() {
    let mut s = Session::new(&[
        r#"{"type":"book","title":"Alpha","key":"one","contributors":[
            {"role":"editor","given":"Orna","family":"Kupferman"},
            {"given":"Max","family":"New"},
            {"role":"translator","given":"Tom","family":"Lee"},
            {"given":"Dan","family":"Licata"}]}"#,
        TWO,
    ]);
    s.shows("Authors       Max New; Dan Licata ");
    s.shows("Editors       Orna Kupferman ");
    s.shows("Translators   Tom Lee ");
    s.keys("j");
    s.shows("Authors       Kurt Gödel ");
    let screen = s.screen();
    assert!(!screen.contains("Editors") && !screen.contains("Translators"));
}

#[test]
fn details_beside_the_list_wrap_long_values() {
    let people: Vec<String> = (1..=8)
        .map(|n| format!(r#"{{"family":"Family{n}","given":"Given"}}"#))
        .collect();
    let item = format!(
        r#"{{"type":"book","title":"Alpha","key":"one","contributors":[{}]}}"#,
        people.join(",")
    );
    let key = "forsbergFiniteAxiomatisationInductiveInductive2012";
    let item = item.replace(r#""key":"one""#, &format!(r#""key":"{key}""#));
    let mut s = Session::new(&[&item]);
    assert!(!s.screen().contains("Family8"));
    s.terminal = Terminal::new(TestBackend::new(200, 40)).unwrap();
    s.shows("Family8");
    s.shows(&format!("┌ {key} "));
}

#[test]
fn secondary_columns_have_their_own_colors_except_in_highlighted_rows() {
    let mut s = Session::new(&[ONE, TWO]);
    let fg = |s: &mut Session, text: &str, row: u16| {
        let screen = s.screen();
        let x = screen.lines().nth(row.into()).unwrap().find(text).unwrap();
        s.terminal.backend().buffer()[(x as u16, row)].fg
    };
    let title = fg(&mut s, "Alpha", 2);
    assert!(fg(&mut s, "2001", 2) == title && fg(&mut s, "one", 2) == title);
    let title = fg(&mut s, "Beta", 3);
    assert!(fg(&mut s, "1999", 3) != title && fg(&mut s, "two", 3) != title);
    s.keys("v");
    s.keys("j");
    assert_eq!(fg(&mut s, "1999", 3), fg(&mut s, "Beta", 3));
}

#[test]
fn link_and_unlink_a_correction_from_the_original() {
    let mut s = Session::new(&[ONE, TWO]);
    s.keys(":correction two");
    s.press(KeyCode::Enter);
    s.finish_jobs();
    s.shows("Corrections   two");
    s.keys("j");
    s.shows("Corrects      one");
    s.keys("kx");
    s.finish_jobs();
    s.shows("2 references as BibLaTeX");
    s.shows("related = {two}");
    s.press(KeyCode::Esc);
    s.keys(":copy bibtex");
    s.press(KeyCode::Enter);
    s.finish_jobs();
    s.shows("BibTeX cannot link");
    assert!(s.copied().contains("@book{two,"));
    s.keys(":remove-correction two");
    s.press(KeyCode::Enter);
    s.finish_jobs();
    assert!(!s.screen().contains("Corrections"));
    assert!(s.item("two").relations.is_empty());
}

#[test]
fn selections_apply_to_copy_and_export() {
    let mut session = Session::new(&[ONE, TWO]);
    session.keys("vj");
    session.shows("2 selected");
    session.shows("VISUAL");
    session.keys("Yc");
    session.finish_jobs();
    assert_eq!(session.copied(), "\\cite{one,two}");
    session.press(KeyCode::Esc);
    assert_eq!(session.app.selection_count(), 0);

    session.keys("gg");
    session.press(KeyCode::Char(' '));
    assert_eq!(session.app.selection_count(), 1);
    session.keys("x");
    session.finish_jobs();
    session.shows("@book{one,");
    session.keys("b");
    session.finish_jobs();
    session.shows("1 reference as BibTeX");
    session.keys("a");
    session.finish_jobs();
    session.shows("@book{two,");

    // Writing over an existing file takes a second confirmation.
    fs::write(session.path("out.bib"), "old").unwrap();
    session.keys("wout.bib");
    session.press(KeyCode::Enter);
    session.finish_jobs();
    session.shows("Press Enter again to replace it");
    assert_eq!(fs::read_to_string(session.path("out.bib")).unwrap(), "old");
    session.press(KeyCode::Enter);
    session.finish_jobs();
    let written = fs::read_to_string(session.path("out.bib")).unwrap();
    assert!(written.contains("@book{one,") && written.contains("@book{two,"));
}

#[test]
fn clicking_fields_and_saving_uses_the_regular_editor() {
    let mut s = Session::new(&[ONE]);
    s.click(18, 2);
    assert!(matches!(s.app.mode, Mode::Normal));
    s.keys("e");
    s.click(3, 4);
    assert_eq!(s.editor_field(), Some("Authors"));
    s.click(18, 2);
    s.mouse(MouseEventKind::Drag(MouseButton::Left), 19, 5);
    s.keys("!");
    s.shows("Al!pha");
    s.click(2, 1);
    assert_eq!(s.editor_field(), Some("Type"));
    s.shows("book");
    s.click(17, 1);
    s.shows("chapter");
    s.button("Save");
    s.click(18, 1);
    s.finish_jobs();
    assert!(matches!(s.app.mode, Mode::Normal));
    let item = s.item("one");
    assert_eq!(item.title(), "Al!pha");
    assert_eq!(item.item_type.as_str(), "chapter");
}

#[test]
fn mouse_cancel_requires_confirmation_and_blocks_fields_until_resolved() {
    let mut s = Session::new(&[ONE]);
    s.keys("e!");
    s.button("Cancel");
    s.shows("Discard your changes?");
    s.click(17, 1);
    s.mouse(MouseEventKind::ScrollDown, 2, 4);
    assert_eq!(s.editor_field(), Some("Title"));
    s.button("Back");
    s.shows("Alpha!");
    s.button("Cancel");
    s.button("Discard");
    assert!(matches!(s.app.mode, Mode::Normal));
    assert_eq!(s.item("one").title(), "Alpha");
    s.keys("a");
    s.button("Save");
    s.finish_jobs();
    s.shows("'title' is required");
    s.button("Cancel");
    assert!(matches!(s.app.mode, Mode::Normal));
}

#[test]
fn mouse_tracks_visible_fields_after_wheel_navigation_and_resize() {
    let mut s = Session::new(&[ONE]);
    s.terminal = Terminal::new(TestBackend::new(40, 10)).unwrap();
    s.keys("e");
    s.mouse(MouseEventKind::ScrollDown, 16, 3);
    s.click(2, 1);
    assert_eq!(s.editor_field(), Some("Title"));
    s.mouse(MouseEventKind::ScrollUp, 16, 3);
    assert_eq!(s.editor_field(), Some("Type"));
    for _ in 0..30 {
        s.mouse(MouseEventKind::ScrollDown, 16, 3);
    }
    assert_eq!(s.editor_field(), Some("Abstract"));
    s.app.handle(Event::Paste("0\n1\n2\n3\n4\n5".into()));
    s.click(16, 2);
    s.keys("!");
    s.shows("!3");
    s.terminal = Terminal::new(TestBackend::new(20, 5)).unwrap();
    s.click(26, 0);
    assert!(matches!(s.app.mode, Mode::Editor(_)));
    s.terminal = Terminal::new(TestBackend::new(80, 36)).unwrap();
    s.click(2, 2);
    assert_eq!(s.editor_field(), Some("Title"));
    s.button("Save");
    s.finish_jobs();
    assert_eq!(
        s.item("one").text(TextField::Abstract),
        Some("0\n1\n2\n!3\n4\n5")
    );
}

#[test]
fn edits_keep_changes_made_by_another_process() {
    let mut session = Session::new(&[ONE]);
    session.keys("e");
    session.keys("!");
    let patch = Patch::from_json(r#"{"volume":"7"}"#).unwrap();
    session.other().update("one", &patch, None, false).unwrap();
    assert!(session.app.check_external());
    session.shows("Changed elsewhere");
    session.shows("Alpha!");

    session.control('s');
    session.finish_jobs();
    let Mode::Editor(editor) = &session.app.mode else {
        panic!("the editor must stay open");
    };
    assert_eq!(editor.prompt, Some(Prompt::Conflict));
    assert_eq!(session.item("one").title(), "Alpha");
    session.keys("r");
    session.shows("Alpha!");
    session.control('s');
    session.finish_jobs();
    let item = session.item("one");
    assert_eq!(item.title(), "Alpha!");
    assert_eq!(item.text(TextField::Volume), Some("7"));
    let bibliography = fs::read_to_string(session.path("Library/references.bib")).unwrap();
    assert!(bibliography.contains("Alpha!"));
}

#[test]
fn additions_by_another_process_appear_and_keep_the_cursor() {
    let mut session = Session::new(&[TWO]);
    session.shows("1 reference |");
    let patch = Patch::from_json(ONE).unwrap();
    session.other().add(&patch, false).unwrap();
    assert!(session.app.check_external());
    assert!(!session.app.check_external());
    assert_eq!(session.app.ids.len(), 2);
    assert_eq!(session.app.current().unwrap().key, "two");
}

#[test]
fn leaving_with_unsaved_changes_asks_first() {
    let mut session = Session::new(&[ONE]);
    session.keys("e");
    session.press(KeyCode::Esc);
    assert!(matches!(session.app.mode, Mode::Normal));
    session.keys("eq");
    session.control('c');
    session.shows("Discard your changes?");
    session.press(KeyCode::Esc);
    session.shows("Alphaq");
    session.press(KeyCode::Esc);
    session.keys("y");
    assert!(matches!(session.app.mode, Mode::Normal));
    assert_eq!(session.item("one").title(), "Alpha");
}

#[test]
fn a_repeated_identifier_keeps_the_form_open() {
    let mut session = Session::new(&[
        r#"{"type":"book","title":"T","key":"have","identifiers":[{"scheme":"doi","value":"10.1/x"}]}"#,
    ]);
    session.keys("aAgain");
    while session.editor_field().is_some_and(|label| label != "DOI") {
        session.press(KeyCode::Tab);
    }
    session.keys("10.1/X");
    session.control('s');
    session.finish_jobs();
    session.shows("have already has one of these identifiers");
    assert!(matches!(session.app.mode, Mode::Editor(_)));
}

impl Session {
    fn editor_field(&self) -> Option<&'static str> {
        match &self.app.mode {
            Mode::Editor(editor) => Some(editor.field().label),
            _ => None,
        }
    }
}

#[test]
fn pasting_never_triggers_commands() {
    let mut session = Session::new(&[ONE]);
    session.app.handle(Event::Paste("q\nq".into()));
    assert!(!session.app.quit);
    session.keys("e");
    session
        .app
        .handle(Event::Paste(" two\nlines\u{1b}[2J".into()));
    session.shows("Alpha two lines[2J");
}

#[test]
fn files_can_be_relinked_and_detached() {
    let mut session = Session::new(&[ONE]);
    fs::write(session.path("Library/a.pdf"), "a").unwrap();
    session.keys("F~/Library/a.pdf");
    session.shows("links it in place");
    session.press(KeyCode::Enter);
    session.finish_jobs();
    fs::rename(session.path("Library/a.pdf"), session.path("Library/b.pdf")).unwrap();
    session.keys("f");
    session.shows("missing: press l to relink");
    session.keys("l~/Library/b.pdf");
    session.press(KeyCode::Enter);
    session.finish_jobs();
    assert_eq!(session.item("one").attachments[0].path, "b.pdf");
    session.keys("fd");
    session.shows("Detach this file?");
    session.keys("y");
    session.finish_jobs();
    assert!(session.item("one").attachments.is_empty());
    assert!(session.path("Library/b.pdf").exists());

    // A failed attach returns to the form with the path still there.
    session.press(KeyCode::Esc);
    session.keys("F~/Library/b.pdf");
    fs::remove_file(session.path("Library/b.pdf")).unwrap();
    session.press(KeyCode::Enter);
    session.finish_jobs();
    session.shows("does not exist");
    session.shows("~/Library/b.pdf");
}

#[test]
fn files_in_a_named_folder_are_shown_with_it_and_kept() {
    let mut s = Session::new(&[ONE]);
    let mut config = Config::default();
    let folder = ("books".to_string(), "~/Books".to_string());
    config.attachments.folders.extend([folder]);
    s.app = App::new(s.other().paths.clone(), config, KeyMap::default()).unwrap();
    let book = s.path("Books/topology.pdf");
    fs::create_dir(book.parent().unwrap()).unwrap();
    fs::write(&book, "book").unwrap();
    s.keys("F~/Books/topology.pdf");
    s.shows("links it in place");
    s.press(KeyCode::Enter);
    s.finish_jobs();
    s.keys("f");
    s.shows("books: topology.pdf");
    s.keys("D");
    s.shows("Foli never deletes files in named folders");
    s.keys("dy");
    s.finish_jobs();
    assert!(book.exists() && s.item("one").attachments.is_empty());
}

#[test]
fn files_can_be_deleted_with_their_attachment() {
    let mut s = Session::new(&[ONE, TWO]);
    fs::write(s.path("a.pdf"), "a").unwrap();
    s.keys("F~/a.pdf");
    s.press(KeyCode::Enter);
    s.finish_jobs();
    let copy = s.path("Library").join(&s.item("one").attachments[0].path);
    s.keys("fD");
    s.shows("Delete this copy from disk for good?");
    s.keys("n");
    s.finish_jobs();
    assert!(copy.exists() && s.item("one").attachments.len() == 1);
    s.keys("Dy");
    s.finish_jobs();
    s.shows("Detached and deleted:");
    assert!(!copy.exists() && s.item("one").attachments.is_empty());
    assert!(s.path("a.pdf").exists());

    // A file that was already in the library folder gets a clearer question.
    let own = s.path("Library/own.pdf");
    fs::write(&own, "b").unwrap();
    s.press(KeyCode::Esc);
    s.keys("F~/Library/own.pdf");
    s.press(KeyCode::Enter);
    s.finish_jobs();
    s.keys("fD");
    s.shows("This is your own file, not a Foli copy.");
    // Changes made while the question is open still protect the file.
    fs::write(&own, "annotated").unwrap();
    s.keys("y");
    s.finish_jobs();
    s.shows("Nothing was deleted: it changed after it was attached");
    assert!(own.exists() && s.item("one").attachments.len() == 1);
    fs::write(&own, "b").unwrap();
    s.keys("Dy");
    s.finish_jobs();
    assert!(!own.exists() && s.item("one").attachments.is_empty());
}

#[test]
fn web_pages_open_with_o() {
    let mut s = Session::new(&[]);
    for (key, fields, page) in [
        (
            "address",
            r#""url":"https://example.org/a b?c=1","identifiers":[{"scheme":"doi","value":"10.1000/x"}]"#,
            "https://example.org/a%20b?c=1",
        ),
        (
            "doi",
            r#""identifiers":[{"scheme":"arxiv","value":"1706.03762"},{"scheme":"doi","value":"10.1000/a#b"}]"#,
            "https://doi.org/10.1000/a%23b",
        ),
        (
            "arxiv",
            r#""identifiers":[{"scheme":"arxiv","value":"2407.09146v2"}]"#,
            "https://arxiv.org/abs/2407.09146v2",
        ),
        // Only web addresses are opened.
        (
            "local",
            r#""url":"file:///etc/passwd","identifiers":[{"scheme":"doi","value":"10.1000/y"}]"#,
            "https://doi.org/10.1000/y",
        ),
        ("nothing", r#""url":"file:///etc/passwd""#, ""),
    ] {
        let item = format!(r#"{{"key":"{key}","title":"T","type":"book",{fields}}}"#);
        let mut other = s.other();
        other.add(&Patch::from_json(&item).unwrap(), false).unwrap();
        drop(other);
        s.keys(&format!("r:search key:{key}"));
        s.press(KeyCode::Enter);
        if key == "address" {
            s.shows("URL           https://example.org/a b?c=1");
        }
        for keys in ["o", ":open url"] {
            s.keys(keys);
            if keys != "o" {
                s.press(KeyCode::Enter);
            }
            s.finish_jobs();
            let opened = fs::read_to_string(s.path("browse.out")).unwrap_or_default();
            assert_eq!(opened, page, "{key} with {keys}");
            let _ = fs::remove_file(s.path("browse.out"));
        }
    }
    s.shows("No web address, DOI or arXiv ID to open");
}

#[test]
fn files_open_with_f_and_attach_with_shift_f() {
    let mut s = Session::new(&[ONE]);
    s.keys("f");
    s.shows("No files yet. Press F to attach one.");
    for name in ["a.pdf", "b.pdf"] {
        fs::write(s.path(name), name).unwrap();
    }
    s.keys("F~/a.pdf");
    s.press(KeyCode::Enter);
    s.finish_jobs();
    s.keys("f");
    s.shows("Files of one");
    // The files list attaches with the same key.
    s.keys("F~/b.pdf");
    s.press(KeyCode::Enter);
    s.finish_jobs();
    assert_eq!(s.item("one").attachments.len(), 2);
}

#[test]
fn files_download_with_b_even_before_the_first_attachment() {
    // No DOI, so the extension reports the problem without launching a browser.
    let mut s = Session::new(&[
        r#"{"key":"paper","title":"Paper","type":"preprint","identifiers":[{"scheme":"arxiv","value":"1706.03762"}]}"#,
    ]);
    s.keys("f");
    s.shows("Files of paper");
    s.shows("b Download PDF");
    s.keys("jkdD");
    s.press(KeyCode::Enter);
    s.shows("No files yet");
    s.keys("b");
    assert!(matches!(s.app.mode, Mode::Normal));
    s.shows("Waiting for the Foli extension");
    s.finish_jobs();
    let job = s.other().downloads().unwrap().pop().unwrap();
    assert_eq!(job.key, "paper");
    assert_eq!(job.state, "failed");
    assert!(job.attempts[0].starts_with("browser:"));

    let path = s.path("manual.pdf");
    fs::write(&path, "existing paper").unwrap();
    s.other()
        .attach("paper", &path, &Default::default())
        .unwrap();
    s.keys("fD");
    s.shows("Delete this copy");
    s.keys("b");
    assert!(matches!(s.app.mode, Mode::Files(_)));
    assert_eq!(s.app.working(), 0);
    s.shows("b Download PDF");
    s.keys("b");
    s.finish_jobs();
    assert_eq!(s.other().downloads().unwrap()[0].state, "skipped");
    assert_eq!(s.item("paper").attachments.len(), 1);
}

#[test]
fn the_files_list_shows_whole_names_at_any_width() {
    let mut s = Session::new(&[ONE]);
    let long = "Directed univalence in simplicial homotopy type theory - Gratzer et al. (2026)";
    let solid = format!("{}-end.epub", "x".repeat(120));
    let names = [
        format!("{long}.pdf"),
        format!("{long} - Zotero snapshot.html"),
        solid,
    ];
    for name in &names {
        let path = s.path("Library").join(name);
        fs::write(&path, name).unwrap();
        let options = crate::attachments::AttachOptions::default();
        s.other().attach("one", &path, &options).unwrap();
    }
    s.app.check_external();
    s.keys("f");
    // The text inside the window, with wrapped lines joined again.
    let shown = |s: &mut Session| -> String {
        let screen = s.screen();
        let rows = screen.lines().filter_map(|row| {
            let (_, rest) = row.split_once('│')?;
            rest.split_once('│').map(|(text, _)| text.to_string())
        });
        rows.collect::<String>().split_whitespace().collect()
    };
    let solid_name = |name: &str| name.split_whitespace().collect::<String>();
    s.app.details = false;
    for (width, height) in [(200, 30), (110, 30), (80, 30), (44, 30)] {
        s.terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        let text = shown(&mut s);
        for name in &names {
            assert!(text.contains(&solid_name(name)), "{width}: {name}\n{text}");
        }
    }
    s.terminal = Terminal::new(TestBackend::new(200, 30)).unwrap();
    s.shows(&names[1]);
    // With little room, the list scrolls to the current file.
    s.terminal = Terminal::new(TestBackend::new(60, 10)).unwrap();
    for name in &names {
        let text = shown(&mut s);
        assert!(text.contains(&solid_name(name)), "{name}\n{text}");
        s.keys("j");
    }
    s.keys("d");
    s.shows("Detach this file?");
}

#[test]
fn enter_answers_yes_wherever_y_does() {
    let mut s = Session::new(&[ONE, TWO]);
    fs::write(s.path("a.pdf"), "a").unwrap();
    s.keys("F~/a.pdf");
    s.press(KeyCode::Enter);
    s.finish_jobs();
    s.keys("fd");
    s.shows("y/Enter Yes");
    s.press(KeyCode::Enter);
    s.finish_jobs();
    assert!(s.item("one").attachments.is_empty());
    s.press(KeyCode::Esc);

    s.keys(":regenerate");
    s.press(KeyCode::Enter);
    s.shows(" RENAME  y/Enter Confirm");
    assert_eq!(s.item("one").title(), "Alpha");
    s.press(KeyCode::Enter);
    s.finish_jobs();
    assert_ne!(s.item("one").key, "one");
    s.press(KeyCode::Esc);

    s.keys("d");
    s.shows(" REVIEW  y/Enter Confirm");
    assert_eq!(s.app.ids.len(), 2);
    s.press(KeyCode::Enter);
    s.finish_jobs();
    assert_eq!(s.app.ids.len(), 1);
}

#[test]
fn control_characters_never_reach_the_screen() {
    let mut session = Session::new(&[
        r#"{"type":"book","title":"T","key":"one","extra":{"note":"a\u001b]52;c;eA==\u0007b"}}"#,
    ]);
    let name = "Library/x\u{1b}[31m\u{202e}.pdf";
    fs::write(session.path(name), "a").unwrap();
    let path = session.path(name);
    let options = crate::attachments::AttachOptions::default();
    session.other().attach("one", &path, &options).unwrap();
    session.app.check_external();
    for keys in ["", "f", "qx", "qe"] {
        session.keys(keys);
        session.finish_jobs();
        let screen = session.screen();
        let unsafe_character = screen
            .chars()
            .find(|c| *c != '\n' && crate::text::is_unsafe(*c));
        assert_eq!(unsafe_character, None, "{keys}");
    }
}

#[test]
fn every_screen_survives_small_and_resized_terminals() {
    let mut session = Session::new(&[ONE, TWO]);
    fs::write(session.path("a.pdf"), "a").unwrap();
    session.keys("F~/a.pdf");
    session.press(KeyCode::Enter);
    session.finish_jobs();
    for keys in [
        "", "?", "qe", "", "F", "", "f", "qY", "", "x", "w", "", "q/a", "", ":so",
    ] {
        session.keys(keys);
        session.finish_jobs();
        for (width, height) in [(80, 24), (40, 10), (20, 5), (200, 60), (1, 1)] {
            session.terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
            session.screen();
        }
        if keys.is_empty() {
            session.press(KeyCode::Esc);
        }
    }
    session.press(KeyCode::Esc);
    session.terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
    session.shows("NORMAL");
}

#[test]
fn key_review_changes_only_the_selected_records_after_confirmation() {
    let mut session = Session::new(&[ONE, TWO]);
    session.keys("ggvj:formula");
    session.press(KeyCode::Enter);
    session.control('u');
    session.keys("invalid");
    session.control('s');
    session.shows("invalid citation key formula");
    session.control('u');
    session.keys("'fixed'");
    session.shows("collision");
    session.control('s');
    session.finish_jobs();
    session.shows("Formula saved");
    assert_eq!(session.item("one").key, "one");
    session.keys(":regenerate");
    session.press(KeyCode::Enter);
    session.shows("one -> fixed");
    session.press(KeyCode::Esc);
    assert_eq!(session.item("two").key, "two");
    session.keys(":regenerate");
    session.press(KeyCode::Enter);
    session.keys("y");
    session.finish_jobs();
    assert_eq!(session.item("one").key, "fixed");
    assert_eq!(session.item("two").key, "fixeda");
}

#[test]
fn stale_latex_is_reviewed_before_saving() {
    let mut session = Session::new(&[
        r#"{"type":"book","title":"Test","key":"one","overrides":{"title":"{Test}"}}"#,
    ]);
    for (choice, suffix) in [("k", "1"), ("d", "2")] {
        session.keys("e");
        session.keys(suffix);
        session.control('s');
        session.shows("Stale LaTeX");
        session.keys(choice);
        session.finish_jobs();
        let item = session.item("one");
        assert!(item.title().ends_with(suffix));
        assert_eq!(item.overrides.is_empty(), choice == "d");
        assert!(item.overrides.values().all(|value| !value.stale));
    }
}

#[test]
fn paste_review_edit_retry_and_save_only_selected() {
    let mut session = Session::new(&[]);
    session.keys("a");
    session.app.handle(Event::Paste(
        "@book{bookA,title={Alpha}}\n@book{bookB,title={Beta}}".into(),
    ));
    session.shows("Import references");
    session.press(KeyCode::Enter);
    session.finish_jobs();
    session.shows("2 selected");
    assert!(session.app.ids.is_empty());
    session.keys(" je");
    session.keys(" edited");
    session.control('s');
    session.finish_jobs();
    session.shows("Beta edited");
    session.shows("1 selected");
    session.control('s');
    session.finish_jobs();
    assert_eq!(session.app.ids.len(), 1);
    assert_eq!(session.item("bookB").title(), "Beta edited");
    session.keys("i");
    session.app.handle(Event::Paste("broken\ninvalid".into()));
    session.press(KeyCode::Enter);
    session.finish_jobs();
    session.keys("jr");
    session.finish_jobs();
    session.shows("2 of 2");
    session.shows("0 selected");
    session.press(KeyCode::Esc);
}

#[test]
fn the_cursor_moves_to_an_imported_reference() {
    let mut session = Session::new(&[ONE, TWO]);
    let import = |session: &mut Session, bib: &str| {
        session.keys("i");
        session.app.handle(Event::Paste(bib.into()));
        session.press(KeyCode::Enter);
        session.finish_jobs();
        session.control('s');
        session.finish_jobs();
    };
    assert_eq!(session.app.cursor, 0);
    import(&mut session, "@book{gamma,title={Gamma}}");
    assert_eq!(session.app.ids.len(), 3);
    assert_eq!(session.app.current().unwrap().key, "gamma");
    session.shows("Added 1, existing 0, failed 0");

    session.keys("/Alpha");
    session.press(KeyCode::Enter);
    import(&mut session, "@book{delta,title={Delta}}");
    assert_eq!(session.app.current().unwrap().key, "one");
    session.shows("(hidden by the current search)");
}

#[test]
fn an_abandoned_lookup_does_not_interrupt_manual_entry() {
    let mut session = Session::new(&[]);
    session.keys("i@book{one,title={Alpha}}");
    session.press(KeyCode::Enter);
    session.press(KeyCode::Esc);
    session.press(KeyCode::Esc);
    session.keys("aUnsaved work");
    session.finish_jobs();
    session.shows("Unsaved work");
    assert!(session.app.ids.is_empty());
}

#[test]
fn trash_confirmation_and_undo_follow_the_selection() {
    let mut s = Session::new(&[ONE, TWO]);
    s.keys("vjd");
    s.shows("Move to trash?");
    s.press(KeyCode::Esc);
    assert_eq!(s.app.ids.len(), 2);
    s.keys("dy");
    s.finish_jobs();
    assert!(s.app.ids.is_empty());
    s.keys("T");
    s.shows("TRASH");
    assert_eq!(s.app.ids.len(), 2);
    s.keys("dy");
    s.finish_jobs();
    assert_eq!(s.app.ids.len(), 1);
    s.keys("u");
    s.shows("Undo restore?");
    s.keys("y");
    s.finish_jobs();
    assert_eq!(s.app.ids.len(), 2);
    s.keys("uy");
    s.finish_jobs();
    s.shows("Trash is empty");
    s.keys("T");
    s.shows("2 references");
}

#[test]
fn purge_in_trash_requires_confirmation_and_keeps_files_by_default() {
    let mut s = Session::new(&[ONE, TWO]);
    let source = s.path("original.pdf");
    fs::write(&source, "local PDF").unwrap();
    s.other()
        .attach("one", &source, &Default::default())
        .unwrap();
    let copy = s.path("Library").join(&s.item("one").attachments[0].path);
    s.keys("dy");
    s.finish_jobs();
    s.keys("TD");
    s.finish_jobs();
    s.shows("Permanently delete 1 reference?");
    s.shows("This cannot be undone");
    s.shows("one Alpha");
    s.shows("Keep file");
    s.keys("f");
    s.shows("Delete copy");
    s.press(KeyCode::Esc);
    assert!(s.item("one").deleted_at.is_some() && copy.exists());
    s.keys("D");
    s.finish_jobs();
    s.shows("Keep files on disk");
    s.press(KeyCode::Enter);
    s.finish_jobs();
    s.shows("Trash is empty");
    assert!(s.other().show("one").is_err());
    assert!(copy.exists() && source.exists());
    assert!(s.item("two").deleted_at.is_none());
}

#[test]
fn purge_from_the_library_skips_the_trash_after_confirmation() {
    let mut s = Session::new(&[ONE, TWO]);
    let source = s.path("original.pdf");
    fs::write(&source, "local PDF").unwrap();
    s.other()
        .attach("one", &source, &Default::default())
        .unwrap();
    let copy = s.path("Library").join(&s.item("one").attachments[0].path);
    s.keys("D");
    s.finish_jobs();
    s.shows("Permanently delete 1 reference?");
    s.shows("This cannot be undone");
    s.shows("one Alpha");
    s.press(KeyCode::Esc);
    assert!(s.item("one").deleted_at.is_none());

    // Moving the reference to the trash elsewhere makes the review stale.
    s.keys("D");
    s.finish_jobs();
    let target = || [crate::library::recovery::Target::new("one", None)];
    s.other().trash_many(&target(), true, false).unwrap();
    s.keys("y");
    s.finish_jobs();
    s.shows("revision");
    assert!(s.item("one").deleted_at.is_some());
    s.other().trash_many(&target(), false, false).unwrap();
    s.press(KeyCode::Esc);
    s.app.refresh();

    s.keys("ggD");
    s.finish_jobs();
    s.shows("one Alpha");
    s.keys("y");
    s.finish_jobs();
    s.shows("Permanently deleted 1 reference");
    assert!(s.other().show("one").is_err());
    assert!(copy.exists() && source.exists());
    assert!(s.item("two").deleted_at.is_none());
    let bibliography = fs::read_to_string(s.path("Library/references.bib")).unwrap();
    assert!(!bibliography.contains("{one,") && bibliography.contains("{two,"));
    s.keys("T");
    s.shows("Trash is empty");
}

#[test]
fn purge_selection_deletes_only_reviewed_unchanged_copies() {
    let mut s = Session::new(&[ONE, TWO]);
    let mut copies = Vec::new();
    for (name, key) in [("first", "one"), ("second", "one"), ("third", "two")] {
        let source = s.path(&format!("{name}.pdf"));
        fs::write(&source, name).unwrap();
        let attached = s.other().attach(key, &source, &Default::default()).unwrap();
        copies.push(s.path("Library").join(attached.value.attachment.path));
    }
    fs::write(&copies[1], "annotated").unwrap();
    s.keys("vjdy");
    s.finish_jobs();
    s.keys("TvjD");
    s.finish_jobs();
    s.shows("Permanently delete 2 references?");
    s.keys("f");
    s.shows("Delete 2 copies from disk");
    s.shows("Keep file");
    // A previously protected copy becomes eligible and another becomes ineligible.
    fs::write(&copies[1], "second").unwrap();
    fs::write(&copies[2], "new notes").unwrap();
    s.keys("y");
    s.finish_jobs();
    assert!(s.app.ids.is_empty());
    assert_eq!(s.app.selection_count(), 0);
    assert!(!copies[0].exists());
    assert!(copies[1].exists() && copies[2].exists());
    assert!(s.other().show("one").is_err() && s.other().show("two").is_err());
}

#[test]
fn purge_rejects_the_whole_selection_if_one_reference_was_restored() {
    let mut s = Session::new(&[ONE, TWO]);
    s.keys("vjdy");
    s.finish_jobs();
    s.keys("TvjD");
    s.finish_jobs();
    let target = crate::library::recovery::Target::new("two", None);
    s.other().trash_many(&[target], false, false).unwrap();
    s.keys("y");
    s.finish_jobs();
    s.shows("revision");
    assert!(s.item("one").deleted_at.is_some());
    assert!(s.item("two").deleted_at.is_none());
}

#[test]
fn confirmation_rejects_concurrent_changes_to_a_selected_row() {
    let mut s = Session::new(&[ONE, TWO]);
    s.keys("vjd");
    s.other()
        .update(
            "two",
            &Patch::from_json(r#"{"title":"Edited elsewhere"}"#).unwrap(),
            None,
            false,
        )
        .unwrap();
    s.keys("y");
    s.finish_jobs();
    s.shows("revision");
    assert!(s.item("one").deleted_at.is_none());
    assert!(s.item("two").deleted_at.is_none());
}

#[test]
fn startup_replays_pending_exports_and_reports_show_in_the_tui() {
    let mut s = Session::new(&[ONE]);
    let bibliography = s.path("Library/references.bib");
    let original = fs::read(&bibliography).unwrap();
    let other = s.other();
    other.connection.execute(
        "INSERT INTO pending_work(job_type,target,state,updated_at) VALUES('export',?1,'pending','')",
        [bibliography.to_str().unwrap()]).unwrap();
    fs::rename(&bibliography, s.path("old.bib")).unwrap();
    s.app = App::new(other.paths.clone(), Config::default(), KeyMap::default()).unwrap();
    s.finish_jobs();
    assert_eq!(fs::read(bibliography).unwrap(), original);
    assert!(!other.has_pending_exports().unwrap());
    for (command, title) in [
        (":check", "Library check complete"),
        (":diagnostics", "Diagnostics"),
        (":backup", "Backup verified"),
    ] {
        s.keys(command);
        s.press(KeyCode::Enter);
        s.finish_jobs();
        s.shows(title);
        s.press(KeyCode::Esc);
    }
}

#[test]
fn direct_download_and_browser_accept_a_source() {
    let mut s = Session::new(&[
        r#"{"key":"paper","title":"Paper","type":"preprint","identifiers":[{"scheme":"arxiv","value":"1706.03762"}]}"#,
    ]);
    s.keys(":download scihub");
    s.press(KeyCode::Enter);
    s.finish_jobs();
    let job = s.other().downloads().unwrap().pop().unwrap();
    assert_eq!(job.requested_provider.as_deref(), Some("scihub"));
    assert_eq!(job.attempts, ["scihub: skipped, there is no DOI"]);
    s.keys(":browser scihub");
    s.press(KeyCode::Enter);
    s.shows("the downloads folder");
}

#[test]
fn pdf_queue_reports_progress_cancels_and_skips_on_restart() {
    let mut s = Session::new(&[
        r#"{"key":"paper","title":"Paper","type":"preprint","identifiers":[{"scheme":"arxiv","value":"1706.03762"}]}"#,
    ]);
    let mut other = s.other();
    other.request_download("paper", false, false).unwrap();
    s.keys(":downloads");
    s.press(KeyCode::Enter);
    s.shows("paper  queued");
    other
        .connection
        .execute(
            "UPDATE downloads SET state='running',provider='first_party',bytes=4096",
            [],
        )
        .unwrap();
    assert!(s.app.check_external());
    s.shows("first_party  4 KiB");
    s.press(KeyCode::Esc);
    s.keys(":cancel");
    s.press(KeyCode::Enter);
    s.finish_jobs();
    assert_eq!(other.downloads().unwrap()[0].state, "cancelled");
    let path = s.path("manual.pdf");
    fs::write(&path, "local copy").unwrap();
    other.attach("paper", &path, &Default::default()).unwrap();
    other.request_download("paper", false, false).unwrap();
    s.app = App::new(other.paths.clone(), Config::default(), KeyMap::default()).unwrap();
    s.finish_jobs();
    assert_eq!(other.downloads().unwrap()[0].state, "skipped");
    s.keys(":download");
    s.press(KeyCode::Enter);
    s.finish_jobs();
    s.keys(":downloads");
    s.press(KeyCode::Enter);
    s.shows("PDF already attached");
}

#[test]
fn organize_a_selection_browse_and_undo_without_changing_hidden_items() {
    let mut s = Session::new(&[ONE, TWO]);
    s.keys("vj:collect Thesis/Methods");
    s.press(KeyCode::Enter);
    s.shows("Apply changes to 2");
    s.keys("y");
    s.finish_jobs();
    for key in ["one", "two"] {
        assert_eq!(s.item(key).organization.collections, ["Thesis/Methods"]);
    }
    s.keys("c");
    s.shows("Methods");
    s.keys("j");
    s.press(KeyCode::Enter);
    assert_eq!(s.app.query, "collection:\"Thesis\"");
    s.keys("gg:tag done");
    s.press(KeyCode::Enter);
    s.keys("y");
    s.finish_jobs();
    assert_eq!(s.item("one").organization.tags, ["done"]);
    assert!(s.item("two").organization.tags.is_empty());
    s.keys("uy");
    s.finish_jobs();
    assert!(s.item("one").organization.tags.is_empty());
}

#[test]
fn markdown_editor_and_saved_views_keep_input_and_sort_state() {
    let mut s = Session::new(&[ONE, TWO]);
    s.keys("n");
    s.app.handle(Event::Paste("# Diary\n\nKeep *this*.".into()));
    s.control('s');
    s.finish_jobs();
    assert_eq!(s.item("one").organization.notes, "# Diary\n\nKeep *this*.");
    for command in [
        ":search note:diary",
        ":then year desc",
        ":fuzzy on",
        ":save-search Reviewing",
        ":search",
        ":fuzzy off",
        ":then off",
        ":load-search Reviewing",
    ] {
        s.keys(command);
        s.press(KeyCode::Enter);
        s.finish_jobs();
    }
    assert_eq!(s.app.ids.len(), 1);
    assert_eq!(s.app.query, "note:diary");
    assert!(s.app.fuzzy && s.app.secondary_descending);
    s.keys("n");
    s.keys("unsaved");
    s.press(KeyCode::Esc);
    assert!(!s.item("one").organization.notes.contains("unsaved"));
    s.keys(":export csl-json");
    s.press(KeyCode::Enter);
    s.finish_jobs();
    s.shows("CSL-JSON");
}

#[test]
fn help_separates_modes_commands_and_search_terms() {
    let mut s = Session::new(&[ONE]);
    s.keys("?");
    s.shows(" Help   Keys   Commands   Search terms");
    s.shows("┌ NORMAL ─ Foli starts here ──");
    s.shows("├─ Move ──");
    s.shows("├─ Find and view ──");
    // Subtitles differ from keys in both color and position.
    let screen = s.screen();
    let find = |text: &str| {
        let mut lines = screen.lines().enumerate();
        let (y, line) = lines.find(|(_, line)| line.contains(text)).unwrap();
        let x = line[..line.find(text).unwrap()].chars().count();
        (x as u16, y as u16)
    };
    let (subtitle, key) = (find("Move ──"), find("j, Down"));
    assert!(subtitle.0 < key.0);
    let buffer = s.terminal.backend().buffer();
    assert_ne!(buffer[subtitle].fg, buffer[key].fg);
    s.shows(" HELP  Tab Next page · / Search · j/k Scroll · Esc Close");
    assert!(!s.screen().contains(":sort"));
    // The last row is reachable and scrolling stops there.
    s.keys("G");
    s.shows("┌ HELP ─");
    s.keys("k");
    let before = s.screen();
    s.keys("jjjk");
    s.screen();
    assert_ne!(before, s.screen());
    s.keys("G");
    s.press(KeyCode::Tab);
    s.shows("┌ Search and sort ─");
    s.shows(":sort title|author|year|key|added [desc]");
    assert!(!s.screen().contains("NORMAL"));
    s.press(KeyCode::Tab);
    s.shows("year:1980..1990");
    s.press(KeyCode::BackTab);
    s.shows("┌ Search and sort ─");
    s.press(KeyCode::Esc);
    s.shows(" NORMAL ");

    // The mode that help was opened from comes first.
    s.keys("v?");
    s.shows("┌ VISUAL ─ press v ──");
    s.shows("Extend or shrink the range");
    assert!(!s.screen().contains("├─ Select a range"));
    s.press(KeyCode::Esc);
    s.press(KeyCode::Esc);
    s.keys("T?");
    s.shows("┌ TRASH ─ press T ──");
}

#[test]
fn help_search_covers_every_page() {
    let mut s = Session::new(&[ONE]);
    s.keys("?");
    s.press(KeyCode::Tab);
    s.keys("/quick");
    s.shows("No matches | search: quick");
    for _ in 0.."ck".len() {
        s.press(KeyCode::Backspace);
    }
    s.keys("t");
    s.shows("2 matches | search: quit");
    s.shows("┌ NORMAL ─");
    s.shows("┌ COMMANDS ──");
    s.shows("├─ Foli ──");
    s.control('u');
    s.app.handle(Event::Paste("D\n".into()));
    s.shows("4 matches | search: D");
    s.shows("┌ FILES ─ press f ──");
    s.press(KeyCode::Enter);
    s.shows(" HELP  / Search · j/k Scroll · Esc Show all · q Close");
    s.press(KeyCode::Esc);
    s.shows("┌ Search and sort ─");
    s.press(KeyCode::Esc);
    s.shows(" NORMAL ");

    s.keys(":help download");
    s.press(KeyCode::Enter);
    s.shows("search: download");
    s.shows(":download [first_party|scihub]");
    s.keys("q");
    assert!(matches!(s.app.mode, Mode::Normal));
    assert!(!s.app.quit);
}

#[test]
fn help_uses_the_width_of_the_terminal_without_cutting_descriptions() {
    let mut s = Session::new(&[ONE]);
    s.keys("?");
    for (width, height) in [(66, 160), (134, 100), (200, 60)] {
        s.terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        for _ in 0..3 {
            let screen = s.screen();
            let body = screen.lines().take(usize::from(height) - 2);
            assert!(!body.clone().any(|line| line.contains('…')), "{screen}");
            if screen.contains("NORMAL") {
                assert!(screen.contains("─ press n, R or :formula ─"), "{screen}");
                assert!(
                    screen.contains("┌ BROWSE ─ press c, :tags or :saved ─"),
                    "{screen}"
                );
            }
            let count = |c| {
                body.clone()
                    .flat_map(str::chars)
                    .filter(|&x| x == c)
                    .count()
            };
            assert!(count('┌') > 2 && count('┌') == count('┘'), "{screen}");
            s.press(KeyCode::Tab);
        }
    }
    s.terminal = Terminal::new(TestBackend::new(40, 10)).unwrap();
    s.shows("├─ Move ──");
    s.keys("/copy");
    s.shows("search: copy");
}

#[test]
fn guide_distinguishes_keys_actions_and_separators_across_modes() {
    use ratatui::style::Modifier;
    let mut s = Session::new(&[ONE]);
    s.shows(" NORMAL  ? Help · q Quit · a Add");
    let bar = s.terminal.backend().buffer();
    let p = palette();
    assert_eq!(Some(bar[(1, 23)].bg), p.modes.normal.bg);
    assert_eq!(Some(bar[(9, 23)].fg), p.key.fg);
    assert!(bar[(9, 23)].modifier.contains(Modifier::BOLD));
    assert_eq!(Some(bar[(11, 23)].fg), p.action.fg);
    assert!(bar[(11, 23)].modifier.is_empty());
    assert_eq!(Some(bar[(16, 23)].fg), p.separator.fg);
    assert_ne!(p.separator.fg, p.action.fg);
    s.keys("e");
    s.shows(" INSERT  Tab Next · Shift-Tab Previous · Ctrl-S Save · Esc Cancel");
    s.keys("!");
    s.press(KeyCode::Esc);
    s.shows(" INSERT  y Discard · s Save · Esc Keep editing");
    s.keys("yT");
    s.shows(" TRASH  d Restore · D Purge · T Library · u Undo · ? Help");
}

#[test]
fn guide_only_truncates_between_complete_shortcuts() {
    let mut s = Session::new(&[ONE]);
    let full = " NORMAL  ? Help · q Quit · a Add · i Import · e Edit · f Files · Enter Open · y Copy · Y Copy as · / Search";
    let width = full.chars().count() as u16;
    for columns in 40..=width {
        s.terminal = Terminal::new(TestBackend::new(columns, 10)).unwrap();
        let screen = s.screen();
        let bar = screen.lines().last().unwrap().trim_end();
        if columns == width {
            assert_eq!(bar, full);
        } else {
            let prefix = bar.strip_suffix(" …").unwrap();
            assert!(
                full.strip_prefix(prefix).unwrap().starts_with(" · "),
                "{bar}"
            );
        }
    }
}

#[test]
fn guide_uses_configured_keys_and_omits_unbound_actions() {
    let mut s = Session::new(&[ONE]);
    s.app.keys = KeyMap::parse(
        r#"[normal]
        help = ["f3"]
        quit = []
        add = ["ctrl-n"]
        import = ["圏"]
        edit = ["z z"]
    "#,
    )
    .unwrap();
    // The test backend stores a blank cell for the second column of a wide key.
    s.shows(" NORMAL  F3 Help · Ctrl-N Add · 圏  Import · zz Edit");
    s.keys("z");
    s.shows(" NORMAL  Waiting for the next key");
    s.keys("z");
    s.shows(" INSERT  Tab Next");
}
