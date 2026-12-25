//! Counts in the user interface.

/// `1 row`, `2 rows`: a count with its noun, for nouns that take an "s".
pub fn counted(n: impl std::fmt::Display, noun: &str) -> String {
    let n = n.to_string();
    let plural = if n == "1" { "" } else { "s" };
    format!("{n} {noun}{plural}")
}

/// `~1,234 rows`: the server's own estimate of a table, as the Explorer shows it.
pub fn estimated_rows(n: i64) -> String {
    format!(
        "~{}",
        counted(crate::formats::group(&n.to_string(), ","), "row")
    )
}

#[cfg(test)]
mod tests {
    use super::{counted, estimated_rows};

    #[test]
    fn estimates_are_grouped() {
        assert_eq!(estimated_rows(1), "~1 row");
        assert_eq!(estimated_rows(1_048_576), "~1,048,576 rows");
    }

    #[test]
    fn one_is_singular() {
        assert_eq!(counted(0, "row"), "0 rows");
        assert_eq!(counted(1u64, "row"), "1 row");
        assert_eq!(counted("1,000", "row"), "1,000 rows");
    }
}
