//! Styles by role. `MOCHA`, the default, uses the Catppuccin Mocha palette and expects a dark
//! background. `TERMINAL` keeps to the terminal's own colors and attributes, so it works on
//! light and dark backgrounds.

use ratatui::style::{Color, Modifier, Style};

use crate::config::Theme;

pub struct Palette {
    /// The program name and screen titles.
    pub brand: Style,
    /// Prompts, information, popup borders and the focused field.
    pub accent: Style,
    pub key: Style,
    pub action: Style,
    pub separator: Style,
    pub dim: Style,
    pub bold: Style,
    pub error: Style,
    pub warning: Style,
    /// The row under the cursor. Highlighted rows use one style so that they read as a unit.
    pub cursor: Style,
    /// Selected rows.
    pub chosen: Style,
    /// The current help page.
    pub tab: Style,
    pub modes: Modes,
    pub border: Style,
    pub panel_title: Style,
    pub heading: Style,
    /// The heading of the column the list is sorted by.
    pub sorted: Style,
    pub list: List,
    pub details: Details,
}

/// The name of the mode in the bottom line and in help.
pub struct Modes {
    pub normal: Style,
    pub insert: Style,
    pub visual: Style,
    /// Modes that delete or that show deleted references.
    pub danger: Style,
    pub other: Style,
}

pub struct List {
    pub title: Style,
    pub authors: Style,
    pub year: Style,
    pub file: Style,
    pub key: Style,
}

/// Values in the details panel. The labels are the same in each row.
pub struct Details {
    pub label: Style,
    pub kind: Style,
    pub people: Style,
    pub date: Style,
    pub venue: Style,
    pub tags: Style,
    pub link: Style,
    pub files: Style,
    pub corrections: Style,
    pub quiet: Style,
    pub notes: Style,
    /// The abstract.
    pub summary: Style,
}

impl Palette {
    pub fn of(theme: Theme) -> &'static Self {
        match theme {
            Theme::Terminal => &TERMINAL,
            Theme::CatppuccinMocha => &MOCHA,
        }
    }

    pub fn mode(&self, name: &str) -> Style {
        match name {
            "NORMAL" => self.modes.normal,
            "INSERT" => self.modes.insert,
            "VISUAL" => self.modes.visual,
            "TRASH" | "PURGE" => self.modes.danger,
            _ => self.modes.other,
        }
    }
}

const PLAIN: Style = Style::new();
const BOLD: Style = Style::new().add_modifier(Modifier::BOLD);
const DIM: Style = Style::new().add_modifier(Modifier::DIM);
const REVERSED: Style = Style::new().add_modifier(Modifier::REVERSED);
const ITALIC: Style = Style::new().add_modifier(Modifier::ITALIC);

const TERMINAL: Palette = {
    let accent = Style::new().fg(Color::Cyan);
    Palette {
        brand: accent.add_modifier(Modifier::BOLD),
        accent,
        key: accent.add_modifier(Modifier::BOLD),
        action: Style::new().fg(Color::Gray),
        separator: Style::new().fg(Color::Gray).add_modifier(Modifier::DIM),
        dim: DIM,
        bold: BOLD,
        error: Style::new().fg(Color::Red).add_modifier(Modifier::BOLD),
        warning: Style::new().fg(Color::Yellow),
        cursor: REVERSED,
        chosen: Style::new().fg(Color::Yellow),
        tab: REVERSED,
        modes: Modes {
            normal: REVERSED,
            insert: REVERSED,
            visual: REVERSED,
            danger: REVERSED,
            other: REVERSED,
        },
        border: DIM,
        panel_title: DIM,
        heading: BOLD.add_modifier(Modifier::UNDERLINED),
        sorted: BOLD.add_modifier(Modifier::UNDERLINED),
        list: List {
            title: PLAIN,
            authors: PLAIN,
            year: DIM,
            file: DIM,
            key: DIM,
        },
        details: Details {
            label: accent,
            kind: PLAIN,
            people: PLAIN,
            date: PLAIN,
            venue: PLAIN,
            tags: PLAIN,
            link: PLAIN,
            files: PLAIN,
            corrections: PLAIN,
            quiet: PLAIN,
            notes: PLAIN,
            summary: DIM,
        },
    }
};

/// <https://catppuccin.com/palette>
mod mocha {
    use ratatui::style::Color;

    const fn hex(value: u32) -> Color {
        Color::Rgb((value >> 16) as u8, (value >> 8) as u8, value as u8)
    }

    pub const MAUVE: Color = hex(0xcba6f7);
    pub const RED: Color = hex(0xf38ba8);
    pub const MAROON: Color = hex(0xeba0ac);
    pub const PEACH: Color = hex(0xfab387);
    pub const YELLOW: Color = hex(0xf9e2af);
    pub const GREEN: Color = hex(0xa6e3a1);
    pub const TEAL: Color = hex(0x94e2d5);
    pub const SAPPHIRE: Color = hex(0x74c7ec);
    pub const BLUE: Color = hex(0x89b4fa);
    pub const TEXT: Color = hex(0xcdd6f4);
    pub const SUBTEXT1: Color = hex(0xbac2de);
    pub const SUBTEXT0: Color = hex(0xa6adc8);
    pub const OVERLAY2: Color = hex(0x9399b2);
    pub const OVERLAY1: Color = hex(0x7f849c);
    pub const OVERLAY0: Color = hex(0x6c7086);
    pub const SURFACE1: Color = hex(0x45475a);
    pub const CRUST: Color = hex(0x11111b);
}

const fn fg(color: Color) -> Style {
    Style::new().fg(color)
}

/// Dark text on a colored background, like the mode in a Catppuccin status line.
const fn badge(color: Color) -> Style {
    Style::new()
        .fg(mocha::CRUST)
        .bg(color)
        .add_modifier(Modifier::BOLD)
}

const MOCHA: Palette = {
    use mocha::*;
    let underlined = BOLD.add_modifier(Modifier::UNDERLINED);
    Palette {
        brand: fg(MAUVE).add_modifier(Modifier::BOLD),
        accent: fg(MAUVE),
        key: fg(BLUE).add_modifier(Modifier::BOLD),
        action: fg(SUBTEXT1),
        separator: fg(OVERLAY0),
        dim: fg(OVERLAY1),
        bold: BOLD,
        error: fg(RED).add_modifier(Modifier::BOLD),
        warning: fg(YELLOW),
        cursor: Style::new().fg(TEXT).bg(SURFACE1).add_modifier(Modifier::BOLD),
        chosen: fg(YELLOW),
        tab: badge(MAUVE),
        modes: Modes {
            normal: badge(BLUE),
            insert: badge(GREEN),
            visual: badge(MAUVE),
            danger: badge(RED),
            other: badge(PEACH),
        },
        border: fg(OVERLAY0),
        panel_title: fg(MAUVE).add_modifier(Modifier::BOLD),
        heading: underlined.fg(SUBTEXT1),
        sorted: underlined.fg(MAUVE),
        list: List {
            title: fg(TEXT),
            authors: fg(SAPPHIRE),
            year: fg(PEACH),
            file: fg(MAROON),
            key: fg(OVERLAY2),
        },
        details: Details {
            label: fg(SUBTEXT1).add_modifier(Modifier::BOLD),
            kind: fg(MAUVE),
            people: fg(SAPPHIRE),
            date: fg(PEACH),
            venue: ITALIC.fg(TEAL),
            tags: fg(GREEN),
            link: fg(BLUE).add_modifier(Modifier::UNDERLINED),
            files: fg(MAROON),
            corrections: fg(YELLOW),
            quiet: fg(SUBTEXT0),
            notes: ITALIC.fg(SUBTEXT0),
            summary: fg(SUBTEXT0),
        },
    }
};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mocha_colors_match_the_published_values() {
        assert_eq!(mocha::MAUVE, Color::Rgb(0xcb, 0xa6, 0xf7));
        assert_eq!(mocha::CRUST, Color::Rgb(0x11, 0x11, 0x1b));
    }
}
