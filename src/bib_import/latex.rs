//! Turning LaTeX field text into searchable Unicode. Commands are looked up in fixed tables and
//! never executed.

use unicode_normalization::UnicodeNormalization;

/// Nesting beyond this is flattened so hostile input cannot exhaust the stack.
const MAX_DEPTH: usize = 100;

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Decoded {
    /// NFC on a single line.
    pub text: String,
    /// The source holds something the exporter could not rebuild from `text`, such as math,
    /// protective braces or formatting. Accents and escaped characters do not count.
    pub lossy: bool,
}

pub(crate) fn decode(latex: &str) -> Decoded {
    let mut decoder = Decoder {
        chars: latex.chars().collect(),
        position: 0,
        math: false,
        lossy: false,
        depth: 0,
    };
    let text: String = decoder
        .sequence(false)
        .chars()
        .filter(|c| c.is_whitespace() || !c.is_control())
        .nfc()
        .collect();
    Decoded {
        text: collapse(&text),
        lossy: decoder.lossy,
    }
}

pub(crate) fn collapse(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

struct Decoder {
    chars: Vec<char>,
    position: usize,
    math: bool,
    lossy: bool,
    depth: usize,
}

impl Decoder {
    fn peek(&self) -> Option<char> {
        self.chars.get(self.position).copied()
    }

    fn accept(&mut self, expected: char) -> bool {
        let found = self.peek() == Some(expected);
        if found {
            self.position += 1;
        }
        found
    }

    fn skip_space(&mut self) -> bool {
        let start = self.position;
        while self.peek().is_some_and(char::is_whitespace) {
            self.position += 1;
        }
        self.position > start
    }

    /// Decode to the end of the input, or to the brace that closes the current group.
    fn sequence(&mut self, in_group: bool) -> String {
        let mut out = String::new();
        while let Some(c) = self.peek() {
            self.position += 1;
            match c {
                '}' if in_group => break,
                '}' => self.lossy = true,
                '{' => {
                    let text = self.group();
                    out.push_str(&text);
                }
                '\\' => {
                    let text = self.command();
                    out.push_str(&text);
                }
                '$' => {
                    self.accept('$');
                    self.math = !self.math;
                    self.lossy = true;
                }
                '~' if !self.math => {
                    out.push(' ');
                    self.lossy = true;
                }
                '-' if !self.math => {
                    let dash = match (self.accept('-'), self.peek()) {
                        (false, _) => '-',
                        (true, Some('-')) => {
                            self.position += 1;
                            '—'
                        }
                        (true, _) => '–',
                    };
                    out.push(dash);
                }
                '`' if !self.math => out.push(if self.accept('`') { '“' } else { '‘' }),
                '\'' if !self.math => out.push(if self.accept('\'') { '”' } else { '\'' }),
                c => out.push(c),
            }
        }
        out
    }

    /// Called after the opening brace.
    fn group(&mut self) -> String {
        if self.accept('}') {
            return String::new();
        }
        if self.depth >= MAX_DEPTH {
            self.lossy = true;
            return String::new();
        }
        // `{\"o}` is a single special character; any other group protects capitalization.
        let special = self.peek() == Some('\\');
        self.depth += 1;
        let text = self.sequence(true);
        self.depth -= 1;
        if !special || text.chars().count() > 1 {
            self.lossy = true;
        }
        text
    }

    fn argument(&mut self) -> String {
        if self.depth >= MAX_DEPTH {
            self.lossy = true;
            return String::new();
        }
        self.depth += 1;
        self.skip_space();
        let text = match self.peek() {
            None | Some('}') => String::new(),
            Some(c) => {
                self.position += 1;
                match c {
                    '{' => self.sequence(true),
                    '\\' => self.command(),
                    c => c.to_string(),
                }
            }
        };
        self.depth -= 1;
        text
    }

    /// Called after the backslash.
    fn command(&mut self) -> String {
        let Some(first) = self.peek() else {
            self.lossy = true;
            return "\\".into();
        };
        if !first.is_ascii_alphabetic() {
            self.position += 1;
            return self.control_symbol(first);
        }
        let start = self.position;
        while self.peek().is_some_and(|c| c.is_ascii_alphabetic()) {
            self.position += 1;
        }
        let name: String = self.chars[start..self.position].iter().collect();

        if !self.math
            && let Some(mark) = letter_accent(&name)
        {
            return self.accent(mark);
        }
        if let Some(text) = text_symbol(&name) {
            if self.chars[self.position..].starts_with(&['{', '}']) {
                self.position += 2;
            } else if !self.math {
                self.skip_space();
            }
            return text.into();
        }

        self.lossy = true;
        if let Some(text) = math_symbol(&name) {
            return text.into();
        }
        if let Some(mark) = math_accent(&name) {
            return self.accent(mark);
        }
        match name.as_str() {
            "noopsort" | "SortNoop" | "label" | "begin" | "end" | "hspace" | "vspace" => {
                self.argument();
                String::new()
            }
            "href" => {
                self.argument();
                self.argument()
            }
            "frac" | "tfrac" | "dfrac" => {
                let top = self.argument();
                let bottom = self.argument();
                format!("{top}/{bottom}")
            }
            "sqrt" => format!("√{}", self.argument()),
            "quad" | "qquad" | "space" | "newline" | "par" => " ".into(),
            _ if is_style(&name) => {
                self.skip_space();
                String::new()
            }
            // The argument follows as an ordinary group.
            _ if self.peek() == Some('{') => String::new(),
            _ => name,
        }
    }

    fn control_symbol(&mut self, c: char) -> String {
        let mark = match c {
            '&' | '%' | '$' | '#' | '_' | '{' | '}' => return c.into(),
            '`' => '\u{300}',
            '\'' => '\u{301}',
            '^' => '\u{302}',
            '~' => '\u{303}',
            '=' => '\u{304}',
            '.' => '\u{307}',
            '"' => '\u{308}',
            _ => {
                self.lossy = true;
                return match c {
                    '!' | '/' | '-' | '@' => String::new(),
                    '(' | '[' => {
                        self.math = true;
                        String::new()
                    }
                    ')' | ']' => {
                        self.math = false;
                        String::new()
                    }
                    '\\' | ',' | ';' | ':' | '>' => " ".into(),
                    c if c.is_whitespace() => " ".into(),
                    c => c.into(),
                };
            }
        };
        self.accent(mark)
    }

    fn accent(&mut self, mark: char) -> String {
        let argument = self.argument();
        let mut chars = argument.chars();
        let Some(base) = chars.next() else {
            return match mark {
                '\u{302}' => "^".into(),
                '\u{303}' => "~".into(),
                _ => String::new(),
            };
        };
        let base = match base {
            'ı' => 'i',
            'ȷ' => 'j',
            other => other,
        };
        [base, mark].into_iter().chain(chars).nfc().collect()
    }
}

fn letter_accent(name: &str) -> Option<char> {
    Some(match name {
        "u" => '\u{306}',
        "r" => '\u{30a}',
        "H" => '\u{30b}',
        "v" => '\u{30c}',
        "d" => '\u{323}',
        "c" => '\u{327}',
        "k" => '\u{328}',
        "b" => '\u{331}',
        "t" => '\u{361}',
        _ => return None,
    })
}

fn math_accent(name: &str) -> Option<char> {
    Some(match name {
        "grave" => '\u{300}',
        "acute" => '\u{301}',
        "hat" | "widehat" => '\u{302}',
        "tilde" | "widetilde" => '\u{303}',
        "bar" | "overline" => '\u{304}',
        "breve" => '\u{306}',
        "dot" => '\u{307}',
        "ddot" => '\u{308}',
        "check" => '\u{30c}',
        "vec" => '\u{20d7}',
        _ => return None,
    })
}

fn is_style(name: &str) -> bool {
    matches!(
        name,
        "emph"
            | "em"
            | "it"
            | "bf"
            | "sc"
            | "tt"
            | "rm"
            | "sf"
            | "sl"
            | "textit"
            | "textbf"
            | "textsc"
            | "texttt"
            | "textrm"
            | "textsf"
            | "textsl"
            | "textup"
            | "textnormal"
            | "text"
            | "mbox"
            | "hbox"
            | "itshape"
            | "bfseries"
            | "scshape"
            | "upshape"
            | "mathbb"
            | "mathbf"
            | "mathcal"
            | "mathfrak"
            | "mathit"
            | "mathrm"
            | "mathscr"
            | "mathsf"
            | "mathtt"
            | "boldsymbol"
            | "bm"
            | "operatorname"
            | "ensuremath"
            | "left"
            | "right"
            | "big"
            | "Big"
            | "displaystyle"
            | "textstyle"
            | "limits"
            | "nolimits"
            | "relax"
            | "protect"
            | "url"
            | "path"
    )
}

/// Commands whose character the exporter writes back correctly.
fn text_symbol(name: &str) -> Option<&'static str> {
    Some(match name {
        "ss" => "ß",
        "SS" => "ẞ",
        "ae" => "æ",
        "AE" => "Æ",
        "oe" => "œ",
        "OE" => "Œ",
        "o" => "ø",
        "O" => "Ø",
        "l" => "ł",
        "L" => "Ł",
        "i" => "ı",
        "j" => "ȷ",
        "aa" => "å",
        "AA" => "Å",
        "dh" => "ð",
        "DH" => "Ð",
        "th" => "þ",
        "TH" => "Þ",
        "dj" => "đ",
        "DJ" => "Đ",
        "ng" => "ŋ",
        "NG" => "Ŋ",
        "textbackslash" => "\\",
        "textbraceleft" => "{",
        "textbraceright" => "}",
        "textasciitilde" => "~",
        "textasciicircum" => "^",
        "textunderscore" => "_",
        "textdollar" => "$",
        "textbar" => "|",
        "textless" => "<",
        "textgreater" => ">",
        "textquotesingle" => "'",
        "textquoteleft" => "‘",
        "textquoteright" => "’",
        "textquotedblleft" => "“",
        "textquotedblright" => "”",
        "quotedblbase" => "„",
        "quotesinglbase" => "‚",
        "guillemotleft" => "«",
        "guillemotright" => "»",
        "textendash" => "–",
        "textemdash" => "—",
        "ldots" | "dots" | "textellipsis" => "…",
        "textdegree" => "°",
        "textbullet" => "•",
        "textperiodcentered" => "·",
        "S" => "§",
        "P" => "¶",
        "copyright" | "textcopyright" => "©",
        "textregistered" => "®",
        "texttrademark" => "™",
        "pounds" | "textsterling" => "£",
        "texteuro" | "euro" => "€",
        _ => return None,
    })
}

fn math_symbol(name: &str) -> Option<&'static str> {
    Some(match name {
        "alpha" => "α",
        "beta" => "β",
        "gamma" => "γ",
        "delta" => "δ",
        "epsilon" | "varepsilon" => "ε",
        "zeta" => "ζ",
        "eta" => "η",
        "theta" | "vartheta" => "θ",
        "iota" => "ι",
        "kappa" => "κ",
        "lambda" => "λ",
        "mu" => "μ",
        "nu" => "ν",
        "xi" => "ξ",
        "pi" | "varpi" => "π",
        "rho" | "varrho" => "ρ",
        "sigma" => "σ",
        "varsigma" => "ς",
        "tau" => "τ",
        "upsilon" => "υ",
        "phi" | "varphi" => "φ",
        "chi" => "χ",
        "psi" => "ψ",
        "omega" => "ω",
        "Gamma" => "Γ",
        "Delta" => "Δ",
        "Theta" => "Θ",
        "Lambda" => "Λ",
        "Xi" => "Ξ",
        "Pi" => "Π",
        "Sigma" => "Σ",
        "Upsilon" => "Υ",
        "Phi" => "Φ",
        "Psi" => "Ψ",
        "Omega" => "Ω",
        "infty" => "∞",
        "in" => "∈",
        "notin" => "∉",
        "subset" => "⊂",
        "subseteq" => "⊆",
        "supset" => "⊃",
        "supseteq" => "⊇",
        "cup" => "∪",
        "cap" => "∩",
        "setminus" => "∖",
        "emptyset" | "varnothing" => "∅",
        "to" | "rightarrow" => "→",
        "leftarrow" => "←",
        "leftrightarrow" => "↔",
        "mapsto" => "↦",
        "hookrightarrow" => "↪",
        "Rightarrow" | "implies" => "⇒",
        "Leftrightarrow" | "iff" => "⇔",
        "le" | "leq" => "≤",
        "ge" | "geq" => "≥",
        "ne" | "neq" => "≠",
        "ll" => "≪",
        "gg" => "≫",
        "approx" => "≈",
        "sim" => "∼",
        "simeq" => "≃",
        "cong" => "≅",
        "equiv" => "≡",
        "propto" => "∝",
        "times" => "×",
        "otimes" => "⊗",
        "oplus" => "⊕",
        "circ" => "∘",
        "cdot" => "⋅",
        "cdots" => "⋯",
        "ast" => "∗",
        "star" => "⋆",
        "pm" => "±",
        "mp" => "∓",
        "forall" => "∀",
        "exists" => "∃",
        "neg" => "¬",
        "wedge" | "land" => "∧",
        "vee" | "lor" => "∨",
        "top" => "⊤",
        "bot" | "perp" => "⊥",
        "vdash" => "⊢",
        "models" => "⊨",
        "partial" => "∂",
        "nabla" => "∇",
        "sum" => "∑",
        "prod" => "∏",
        "int" => "∫",
        "ell" => "ℓ",
        "hbar" => "ℏ",
        "aleph" => "ℵ",
        "Re" => "ℜ",
        "Im" => "ℑ",
        "prime" => "′",
        "dagger" => "†",
        "langle" => "⟨",
        "rangle" => "⟩",
        "mid" => "|",
        "backslash" => "\\",
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn check(latex: &str, text: &str, lossy: bool) {
        let expected = Decoded {
            text: text.into(),
            lossy,
        };
        assert_eq!(decode(latex), expected, "{latex}");
    }

    #[test]
    fn accents_and_escapes_are_lossless() {
        check(
            r#"G{\"o}del and G\"{o}del, G\"odel"#,
            "Gödel and Gödel, Gödel",
            false,
        );
        check(r"{\L}o{\'{s}} {\ss} \v{S}", "Łoś ß Š", false);
        check(r#"na{\"\i}ve \c c \'{\i}"#, "naïve ç í", false);
        check(r"R\&D 50\% \$5 a\_b \#1", "R&D 50% $5 a_b #1", false);
        check(r"a\textbackslash{}b \textbraceleft{}", r"a\b {", false);
        check("``A'' -- B --- it's", "“A” – B — it's", false);
    }

    #[test]
    fn braces_math_and_formatting_are_lossy() {
        check("On {HoTT}", "On HoTT", true);
        check(r"$\infty$-categories", "∞-categories", true);
        check(r"$x \in \mathbb{R}$", "x ∈ R", true);
        check(r"\emph{A} {\it b} J.~K.", "A b J. K.", true);
        check(r"\LaTeX", "LaTeX", true);
        check(r"\href{http://x}{Text}", "Text", true);
    }

    #[test]
    fn broken_and_deeply_nested_input_terminates() {
        check("a } b", "a b", true);
        check("\\", "\\", true);
        decode(&"{".repeat(100_000));
        decode(&r"\'".repeat(100_000));
        decode(&format!("{}x{}", "{".repeat(5_000), "}".repeat(5_000)));
    }
}
