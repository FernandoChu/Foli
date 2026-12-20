//! A small text field with a cursor, and width-aware text helpers.

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use unicode_width::UnicodeWidthChar;

use crate::text::{is_unsafe, printable};

#[derive(Debug, Clone, Default)]
pub struct Input {
    text: String,
    /// Byte offset, always on a character boundary.
    cursor: usize,
    multiline: bool,
    /// Keep the clicked text in place while moving the caret within the viewport.
    /// A display column for single lines, or a wrapped row for multiline fields.
    origin: usize,
}

impl Input {
    pub fn new(text: &str) -> Self {
        Self {
            text: text.to_string(),
            cursor: text.len(),
            multiline: false,
            origin: 0,
        }
    }

    pub fn multiline(text: &str) -> Self {
        Self {
            multiline: true,
            ..Self::new(text)
        }
    }

    pub fn text(&self) -> &str {
        &self.text
    }

    pub fn is_multiline(&self) -> bool {
        self.multiline
    }

    /// Replace the text and move the cursor to its end.
    pub fn set(&mut self, text: &str) {
        self.origin = 0;
        self.text = text.to_string();
        self.cursor = self.text.len();
    }

    /// Insert typed or pasted text. Line breaks become spaces in a single-line field.
    pub fn insert(&mut self, text: &str) {
        let text = text.replace("\r\n", "\n").replace('\r', "\n");
        let clean: String = text
            .chars()
            .filter_map(|c| match c {
                '\n' if self.multiline => Some('\n'),
                '\n' | '\t' => Some(' '),
                c if is_unsafe(c) => None,
                c => Some(c),
            })
            .collect();
        self.text.insert_str(self.cursor, &clean);
        self.cursor += clean.len();
    }

    /// Handle an editing key. Returns false for keys that mean nothing here.
    pub fn key(&mut self, key: KeyEvent) -> bool {
        let control = key.modifiers.contains(KeyModifiers::CONTROL);
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        match key.code {
            KeyCode::Char(c) if !control && !alt => self.insert(c.encode_utf8(&mut [0; 4])),
            KeyCode::Char('a') if control => self.cursor = self.line_start(),
            KeyCode::Char('e') if control => self.cursor = self.line_end(),
            KeyCode::Char('u') if control => self.delete(self.line_start(), self.cursor),
            KeyCode::Char('k') if control => self.delete(self.cursor, self.line_end()),
            KeyCode::Char('w') if control => self.delete(self.word_start(), self.cursor),
            KeyCode::Enter if self.multiline => self.insert("\n"),
            KeyCode::Backspace if alt => self.delete(self.word_start(), self.cursor),
            KeyCode::Backspace => self.delete(self.previous(), self.cursor),
            KeyCode::Delete => self.delete(self.cursor, self.next()),
            KeyCode::Left => self.cursor = self.previous(),
            KeyCode::Right => self.cursor = self.next(),
            KeyCode::Home => self.cursor = self.line_start(),
            KeyCode::End => self.cursor = self.line_end(),
            KeyCode::Up if self.multiline => return self.vertical(false),
            KeyCode::Down if self.multiline => return self.vertical(true),
            _ => return false,
        }
        true
    }

    fn delete(&mut self, from: usize, to: usize) {
        if from == 0 {
            self.origin = 0;
        }
        self.text.replace_range(from..to, "");
        self.cursor = from;
    }

    fn previous(&self) -> usize {
        self.text[..self.cursor]
            .char_indices()
            .next_back()
            .map_or(0, |(index, _)| index)
    }

    fn next(&self) -> usize {
        self.text[self.cursor..]
            .chars()
            .next()
            .map_or(self.cursor, |c| self.cursor + c.len_utf8())
    }

    fn word_start(&self) -> usize {
        let before = self.text[..self.cursor].trim_end();
        before
            .char_indices()
            .rev()
            .find(|(_, c)| c.is_whitespace())
            .map_or(0, |(index, c)| index + c.len_utf8())
    }

    fn line_start(&self) -> usize {
        self.text[..self.cursor]
            .rfind('\n')
            .map_or(0, |index| index + 1)
    }

    fn line_end(&self) -> usize {
        self.text[self.cursor..]
            .find('\n')
            .map_or(self.text.len(), |index| self.cursor + index)
    }

    /// Move to the same column of the line above or below. False at the first and last line.
    fn vertical(&mut self, down: bool) -> bool {
        let start = self.line_start();
        let column = self.text[start..self.cursor].chars().count();
        let target = if down {
            let end = self.line_end();
            if end == self.text.len() {
                return false;
            }
            end + 1
        } else {
            if start == 0 {
                return false;
            }
            self.text[..start - 1]
                .rfind('\n')
                .map_or(0, |index| index + 1)
        };
        self.cursor = target;
        for _ in 0..column {
            if self.cursor < self.line_end() {
                self.cursor = self.next();
            }
        }
        true
    }

    /// Byte offset and display column of the first visible character.
    fn window_start(&self, width: usize) -> (usize, usize) {
        let before: usize = self.text[..self.cursor].chars().map(char_width).sum();
        let pinned = if self.origin > 0 && self.origin <= before {
            let total: usize = self.text.chars().map(char_width).sum();
            self.origin.min((total + 1).saturating_sub(width))
        } else {
            0
        };
        let skip = (before + 1).saturating_sub(width).max(pinned);
        let mut column = 0;
        for (index, c) in self.text.char_indices() {
            if column >= skip {
                return (index, column);
            }
            column += char_width(c);
        }
        (self.text.len(), column)
    }

    /// The part of a single-line field that fits, and the cursor column within it.
    pub fn window(&self, width: usize) -> (String, u16) {
        let (start, _) = self.window_start(width);
        let cursor: usize = self.text[start.min(self.cursor)..self.cursor]
            .chars()
            .map(char_width)
            .sum();
        let mut shown = String::new();
        let mut used = 0;
        for c in self.text[start..].chars() {
            used += char_width(c);
            if used > width {
                break;
            }
            shown.push(visible(c));
        }
        (shown, u16::try_from(cursor).unwrap_or(u16::MAX))
    }

    /// Use the same byte ranges for drawing and mouse hit testing.
    fn wrap_ranges(&self, width: usize) -> (Vec<std::ops::Range<usize>>, (usize, usize)) {
        let width = width.max(2);
        let mut lines = Vec::new();
        let mut start = 0;
        let mut column = 0;
        let mut cursor = (0, 0);
        for (index, c) in self.text.char_indices() {
            let size = char_width(c);
            if c != '\n' && column + size > width {
                lines.push(start..index);
                start = index;
                column = 0;
            }
            if index == self.cursor {
                cursor = (lines.len(), column);
            }
            if c == '\n' {
                lines.push(start..index);
                start = index + 1;
                column = 0;
            } else {
                column += size;
            }
        }
        if self.cursor == self.text.len() {
            if column >= width {
                lines.push(start..self.text.len());
                start = self.text.len();
                column = 0;
            }
            cursor = (lines.len(), column);
        }
        lines.push(start..self.text.len());
        // The cursor may sit on a line break right after a full line.
        cursor.1 = cursor.1.min(width - 1);
        (lines, cursor)
    }

    pub fn wrapped(&self, width: usize) -> (Vec<String>, (usize, usize)) {
        let (lines, cursor) = self.wrap_ranges(width);
        let text = lines
            .into_iter()
            .map(|range| self.text[range].chars().map(visible).collect())
            .collect();
        (text, cursor)
    }

    pub fn first_row(&self, cursor_row: usize, height: usize) -> usize {
        (cursor_row + 1)
            .saturating_sub(height)
            .max(self.origin.min(cursor_row))
    }

    pub fn place_cursor(&mut self, width: usize, first: usize, row: usize, column: usize) {
        let end = self.text.len();
        let range = if self.multiline {
            self.origin = first;
            self.wrap_ranges(width)
                .0
                .into_iter()
                .nth(first + row)
                .unwrap_or(end..end)
        } else {
            let (start, offset) = self.window_start(width);
            self.origin = offset;
            start..end
        };
        let mut used = 0;
        self.cursor = range.end;
        for (i, c) in self.text[range.clone()].char_indices() {
            used += char_width(c);
            if used > column {
                self.cursor = range.start + i;
                break;
            }
        }
    }
}

fn visible(c: char) -> char {
    if c == '\n' || c == '\t' {
        ' '
    } else if is_unsafe(c) {
        '\u{fffd}'
    } else {
        c
    }
}

fn char_width(c: char) -> usize {
    visible(c).width().unwrap_or(0)
}

/// The terminal columns that text takes when shown in full.
pub fn columns(text: &str) -> usize {
    printable(text).chars().map(char_width).sum()
}

/// Split text after as many characters as fit in `width` columns, but at least one.
pub fn split_columns(text: &str, width: usize) -> (&str, &str) {
    let mut used = 0;
    let end = text.char_indices().find_map(|(index, c)| {
        used += char_width(c);
        (used > width && index > 0).then_some(index)
    });
    text.split_at(end.unwrap_or(text.len()))
}

/// Make text safe to show and shorten it to a number of terminal columns.
pub fn fit(text: &str, width: usize) -> String {
    let text = printable(text);
    if text.chars().map(char_width).sum::<usize>() <= width {
        return text;
    }
    let mut result = String::new();
    let mut used = 0;
    for c in text.chars() {
        used += char_width(c);
        if used + 1 > width {
            break;
        }
        result.push(c);
    }
    if width > 0 {
        result.push('…');
    }
    result
}

/// [`fit`], filled with spaces to exactly `width` columns.
pub fn pad(text: &str, width: usize) -> String {
    let mut text = fit(text, width);
    let used: usize = text.chars().map(char_width).sum();
    text.push_str(&" ".repeat(width.saturating_sub(used)));
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    fn press(input: &mut Input, code: KeyCode) {
        input.key(KeyEvent::new(code, KeyModifiers::NONE));
    }

    #[test]
    fn editing_respects_characters_and_lines() {
        let mut input = Input::new("Gödel");
        for _ in 0..4 {
            press(&mut input, KeyCode::Left);
        }
        press(&mut input, KeyCode::Delete);
        input.insert("o\ne\u{1b}");
        assert_eq!(input.text(), "Go edel");

        let mut input = Input::multiline("one\ntwo");
        press(&mut input, KeyCode::Up);
        press(&mut input, KeyCode::Char('!'));
        assert_eq!(input.text(), "one!\ntwo");
        assert!(!input.key(KeyEvent::new(KeyCode::Up, KeyModifiers::NONE)));
        input.key(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL));
        assert_eq!(input.text(), "\ntwo");
    }

    #[test]
    fn views_keep_the_cursor_visible() {
        let input = Input::new("abcdefgh");
        assert_eq!(input.window(5), ("efgh".into(), 4));
        assert_eq!(input.window(20), ("abcdefgh".into(), 8));
        let input = Input::multiline("abcd\nef");
        let (lines, cursor) = input.wrapped(3);
        assert_eq!(lines, ["abc", "d", "ef"]);
        assert_eq!(cursor, (2, 2));
    }

    #[test]
    fn clicks_use_visible_columns_and_utf8_boundaries() {
        let mut input = Input::new("abcdef圏éX");
        assert_eq!(input.window(5), ("圏éX".into(), 4));
        input.place_cursor(5, 0, 0, 1);
        assert_eq!(input.window(5), ("圏éX".into(), 0));
        input.place_cursor(5, 0, 0, 3);
        input.insert("!");
        assert_eq!(input.text(), "abcdef圏é!X");
        assert_eq!(input.window(30).0, input.text());
        input.place_cursor(30, 0, 0, 29);
        input.insert("?");
        assert!(input.text().ends_with("X?"));

        let mut abstract_text = Input::multiline("one\nabc圏de\nf");
        assert_eq!(abstract_text.wrapped(4).0, ["one", "abc", "圏de", "f"]);
        abstract_text.place_cursor(4, 1, 1, 2);
        abstract_text.insert("!");
        assert_eq!(abstract_text.text(), "one\nabc圏!de\nf");
        abstract_text.place_cursor(4, 0, 0, 3);
        abstract_text.insert("?");
        assert!(abstract_text.text().starts_with("one?\n"));
    }

    #[test]
    fn padding_counts_columns() {
        assert_eq!(pad("圏論", 6), "圏論  ");
        assert_eq!(pad("圏論圏論", 5), "圏論…");
        assert_eq!(pad("a\u{1b}b", 4), "a\u{fffd}b ");
    }
}
