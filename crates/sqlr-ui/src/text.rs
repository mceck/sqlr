//! Small text helpers the widgets and the app share.

use std::borrow::Cow;

/// The first non-blank line of `text`, trimmed, cut to `max_chars` chars with "…".
pub fn first_line(text: &str, max_chars: usize) -> Cow<'_, str> {
    let line = text
        .lines()
        .find(|l| !l.trim().is_empty())
        .unwrap_or("")
        .trim();
    match line.char_indices().nth(max_chars) {
        Some((cut, _)) => Cow::Owned(format!("{}…", &line[..cut])),
        None => Cow::Borrowed(line),
    }
}

/// `text` with a capital first letter: servers often write their messages without one. A
/// first word that is a name (`relation_1`, `SQLSTATE`) stays as it is.
pub fn sentence(text: &str) -> Cow<'_, str> {
    let first = text.split_whitespace().next().unwrap_or_default();
    match text.chars().next() {
        Some(c) if c.is_lowercase() && first.chars().all(char::is_alphabetic) => {
            Cow::Owned(format!("{}{}", c.to_uppercase(), &text[c.len_utf8()..]))
        }
        _ => Cow::Borrowed(text),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_message_reads_as_a_sentence() {
        assert_eq!(sentence("the server asks"), "The server asks");
        assert_eq!(sentence("è chiuso"), "È chiuso");
        for same in ["", "Nothing", "my_table is locked", "\"x\" is not there"] {
            assert_eq!(sentence(same), same);
        }
    }

    #[test]
    fn first_line_skips_blank_lines_trims_and_cuts() {
        assert_eq!(first_line("\n  \n  select 1  \nfrom t", 80), "select 1");
        let long = "é".repeat(300);
        let cut = first_line(&long, 200);
        assert_eq!(cut.chars().count(), 201);
        assert!(cut.ends_with('…'));
        assert_eq!(first_line("x", 1), "x");
        assert_eq!(first_line("", 5), "");
    }
}
