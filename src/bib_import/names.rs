//! BibTeX name lists. Splitting works on the raw LaTeX, where braces still group words; each part
//! is decoded afterwards.

use super::latex::decode;
use crate::model::{Contributor, Role};

#[derive(Debug)]
pub(crate) struct Names {
    pub people: Vec<Contributor>,
    /// The list ended in `and others`.
    pub truncated: bool,
}

pub(crate) fn parse_list(field: &str, role: Role) -> Result<Names, String> {
    let mut names = Names {
        people: Vec::new(),
        truncated: false,
    };
    let words = split(field, char::is_whitespace);
    for name in words.split(|word| word.eq_ignore_ascii_case("and")) {
        match name {
            [] => {}
            [word] if word.eq_ignore_ascii_case("others") => names.truncated = true,
            words => names.people.push(person(&words.join(" "), role)?),
        }
    }
    Ok(names)
}

fn person(name: &str, role: Role) -> Result<Contributor, String> {
    if let Some(inner) = unwrap_group(name) {
        let text = decode(inner).text;
        // `{\"O}` alone is a letter, not an organization.
        if !text.is_empty() && (!inner.starts_with('\\') || text.contains(' ')) {
            return Ok(Contributor {
                role,
                given: None,
                family: None,
                particle: None,
                suffix: None,
                literal: Some(text),
            });
        }
    }
    let parts: Vec<&str> = split_keeping_empty(name, |c| c == ',')
        .into_iter()
        .map(str::trim)
        .collect();
    if let Some(person) = extended(&parts, role) {
        return person.ok_or_else(|| format!("the name '{name}' has no family name"));
    }
    let person = match parts[..] {
        [_] => natural(&split(name, is_separator), role),
        [last, given] => with_last(last, "", given, role),
        [last, suffix, given] => with_last(last, suffix, given, role),
        _ => return Err(format!("the name '{name}' has too many commas")),
    };
    person.ok_or_else(|| format!("the name '{name}' has no family name"))
}

/// BibLaTeX's `family=Harman, given=Hans, prefix=von`. The outer `None` means another notation.
fn extended(parts: &[&str], role: Role) -> Option<Option<Contributor>> {
    const KEYS: [&str; 4] = ["family", "given", "prefix", "suffix"];
    let mut values = [const { None }; 4];
    let mut found = false;
    for part in parts {
        let (key, value) = part.split_once('=')?;
        let key = key.trim().to_lowercase();
        // Others, such as `given-i` and `useprefix`, only control formatting.
        if let Some(index) = KEYS.iter().position(|known| *known == key) {
            values[index] = optional(value.trim().trim_matches('"'));
            found = true;
        }
    }
    if !found {
        return None;
    }
    let [family, given, particle, suffix] = values;
    Some(family.map(|family| Contributor {
        role,
        given,
        family: Some(family),
        particle,
        suffix,
        literal: None,
    }))
}

/// `Given von Family`, as separate words. Also used for plain names from providers.
pub(crate) fn natural(words: &[&str], role: Role) -> Option<Contributor> {
    let last = words.len().checked_sub(1)?;
    let start = words[..last]
        .iter()
        .position(|word| is_lowercase(word))
        .unwrap_or(last);
    let (particle, family) = split_particle(&words[start..]);
    build(&particle, &family, "", &words[..start].join(" "), role)
}

fn with_last(last: &str, suffix: &str, given: &str, role: Role) -> Option<Contributor> {
    let words = split(last, is_separator);
    let (particle, family) = split_particle(&words);
    build(&particle, &family, suffix, given, role)
}

/// A particle starts in lowercase and runs to the last lowercase word before the final one.
/// Unlike BibTeX, `Ortega y Gasset` stays one family name.
fn split_particle(words: &[&str]) -> (String, String) {
    let end = match words {
        [first, .., _] if is_lowercase(first) => words[..words.len() - 1]
            .iter()
            .rposition(|word| is_lowercase(word))
            .map_or(0, |index| index + 1),
        _ => 0,
    };
    (words[..end].join(" "), words[end..].join(" "))
}

fn build(
    particle: &str,
    family: &str,
    suffix: &str,
    given: &str,
    role: Role,
) -> Option<Contributor> {
    let mut particle = optional(particle);
    let mut name = optional(family)?;
    if !family.starts_with('{')
        && let Some(end) = elided_particle(&name)
    {
        let rest = name.split_off(end);
        particle = Some(match particle {
            Some(particle) => format!("{particle} {name}"),
            None => name,
        });
        name = rest;
    }
    Some(Contributor {
        role,
        given: optional(given),
        family: Some(name),
        particle,
        suffix: optional(suffix),
        literal: None,
    })
}

/// The length of a particle attached to the name, as in `d'Alembert` or `al-Khwarizmi`.
fn elided_particle(name: &str) -> Option<usize> {
    let (index, mark) = name
        .char_indices()
        .find(|(_, c)| matches!(c, '\'' | '’' | '-'))?;
    let prefix = &name[..index];
    let end = index + mark.len_utf8();
    let known = if mark == '-' {
        matches!(
            prefix,
            "al" | "el" | "ad" | "an" | "ar" | "as" | "ash" | "at" | "az"
        )
    } else {
        !prefix.is_empty() && prefix.chars().all(char::is_lowercase)
    };
    (known && name[end..].starts_with(char::is_uppercase)).then_some(end)
}

fn optional(latex: &str) -> Option<String> {
    let text = decode(latex).text;
    (!text.is_empty()).then_some(text)
}

/// Whether BibTeX would take the word for a particle: its first letter outside plain braces is
/// lowercase.
fn is_lowercase(word: &str) -> bool {
    let mut rest = word;
    while let Some(c) = rest.chars().next() {
        if c == '\\' || rest.starts_with("{\\") {
            return decode(rest)
                .text
                .chars()
                .find(|c| c.is_alphabetic())
                .is_some_and(char::is_lowercase);
        }
        if c == '{' {
            let Some(end) = group_end(rest) else {
                return false;
            };
            rest = &rest[end..];
            continue;
        }
        if c.is_alphabetic() {
            return c.is_lowercase();
        }
        rest = &rest[c.len_utf8()..];
    }
    false
}

/// The contents when a single pair of braces surrounds the whole text.
fn unwrap_group(text: &str) -> Option<&str> {
    (text.starts_with('{') && group_end(text) == Some(text.len()))
        .then(|| text[1..text.len() - 1].trim())
}

/// The position after the brace that closes the one `text` starts with.
fn group_end(text: &str) -> Option<usize> {
    let mut depth = 0_usize;
    for (index, c) in text.char_indices() {
        match c {
            '{' => depth += 1,
            '}' => {
                depth = depth.checked_sub(1)?;
                if depth == 0 {
                    return Some(index + 1);
                }
            }
            _ => {}
        }
    }
    None
}

fn is_separator(c: char) -> bool {
    c.is_whitespace() || c == '~'
}

fn split(text: &str, separator: impl Fn(char) -> bool) -> Vec<&str> {
    let mut parts = split_keeping_empty(text, separator);
    parts.retain(|part| !part.is_empty());
    parts
}

/// Split outside braces. An escaped character, such as the tilde in `\~n`, never separates.
fn split_keeping_empty(text: &str, separator: impl Fn(char) -> bool) -> Vec<&str> {
    let mut parts = Vec::new();
    let (mut start, mut depth, mut escaped) = (0, 0_usize, false);
    for (index, c) in text.char_indices() {
        match c {
            '{' => depth += 1,
            '}' => depth = depth.saturating_sub(1),
            c if depth == 0 && !escaped && separator(c) => {
                parts.push(&text[start..index]);
                start = index + c.len_utf8();
            }
            _ => {}
        }
        escaped = c == '\\' && !escaped;
    }
    parts.push(&text[start..]);
    parts
}

#[cfg(test)]
mod tests {
    use super::*;

    /// given | particle | family | suffix | literal
    fn parts(name: &str) -> String {
        let names = parse_list(name, Role::Author).unwrap();
        let [person] = &names.people[..] else {
            panic!("expected one name in {name}: {names:?}");
        };
        [
            &person.given,
            &person.particle,
            &person.family,
            &person.suffix,
            &person.literal,
        ]
        .map(|part| part.as_deref().unwrap_or_default())
        .join("|")
    }

    #[test]
    fn name_forms() {
        for (name, expected) in [
            ("Donald E. Knuth", "Donald E.||Knuth||"),
            ("Knuth, Donald E.", "Donald E.||Knuth||"),
            ("Laurens van der Maaten", "Laurens|van der|Maaten||"),
            ("van der Maaten, Laurens", "Laurens|van der|Maaten||"),
            ("King, Jr., Martin Luther", "Martin Luther||King|Jr.|"),
            ("Plato", "||Plato||"),
            ("{\\'E}variste Galois", "Évariste||Galois||"),
            ("Mar{\\'\\i}a Mu\\~noz", "María||Muñoz||"),
            ("{\\L}o{\\'s}, Jerzy", "Jerzy||Łoś||"),
            ("{Mac Lane}, Saunders", "Saunders||Mac Lane||"),
            ("Saunders {Mac Lane}", "Saunders||Mac Lane||"),
            ("Ortega y Gasset, José", "José||Ortega y Gasset||"),
            ("d'Alembert, Jean", "Jean|d'|Alembert||"),
            ("Guillaume de l'Hôpital", "Guillaume|de l'|Hôpital||"),
            ("al-Khwarizmi, Muhammad", "Muhammad|al-|Khwarizmi||"),
            ("J.~R. Smith-Jones", "J. R.||Smith-Jones||"),
            ("{Barnes and Noble}", "||||Barnes and Noble"),
            (
                "{{World Health Organization}}",
                "||||World Health Organization",
            ),
            (
                "family=Harman, given=Hans, prefix=von, suffix=Jr.",
                "Hans|von|Harman|Jr.|",
            ),
            ("山田, 太郎", "太郎||山田||"),
        ] {
            assert_eq!(parts(name), expected, "{name}");
        }
    }

    #[test]
    fn lists() {
        let names = parse_list(
            "A. One AND {Two and Co.}\n and Three, C. and others",
            Role::Editor,
        )
        .unwrap();
        let display: Vec<String> = names.people.iter().map(Contributor::display).collect();
        assert_eq!(display, ["A. One", "Two and Co.", "C. Three"]);
        assert!(names.truncated);
        assert!(
            names
                .people
                .iter()
                .all(|person| person.role == Role::Editor)
        );
    }

    #[test]
    fn unusable_names_are_errors() {
        for bad in ["a, b, c, d", ", John", "{}"] {
            assert!(parse_list(bad, Role::Author).is_err(), "{bad}");
        }
    }
}
