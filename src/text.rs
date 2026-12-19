//! Making untrusted text safe to print. Metadata, filenames and error messages can carry escape
//! sequences or characters that reorder the rest of a line.

const REPLACEMENT: char = '\u{fffd}';

/// Control characters (C0, DEL and C1), bidirectional controls and Unicode line separators.
pub fn is_unsafe(c: char) -> bool {
    c.is_control()
        || matches!(
            c,
            '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}'
                | '\u{2028}' | '\u{2029}' | '\u{feff}'
        )
}

/// A single line. Line breaks and tabs become spaces.
pub fn printable(text: &str) -> String {
    text.chars()
        .map(|c| match c {
            '\n' | '\t' => ' ',
            c if is_unsafe(c) => REPLACEMENT,
            c => c,
        })
        .collect()
}

/// Like [`printable`], but keeps line breaks and tabs.
pub fn printable_lines(text: &str) -> String {
    text.chars()
        .map(|c| match c {
            '\n' | '\t' => c,
            c if is_unsafe(c) => REPLACEMENT,
            c => c,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escape_sequences_are_defused() {
        assert_eq!(
            printable("a\u{1b}]52;c;eA==\u{7}b\nc"),
            "a\u{fffd}]52;c;eA==\u{fffd}b c"
        );
        assert_eq!(printable("\u{9b}31m\u{202e}x"), "\u{fffd}31m\u{fffd}x");
        assert_eq!(printable_lines("a\n\tb\r"), "a\n\tb\u{fffd}");
        assert_eq!(printable("Gödel 圏"), "Gödel 圏");
    }
}
