//! Counts in the user interface.

/// `1 row`, `2 rows`: a count with its noun, for nouns that take an "s".
pub fn counted(n: impl std::fmt::Display, noun: &str) -> String {
    let n = n.to_string();
    let plural = if n == "1" { "" } else { "s" };
    format!("{n} {noun}{plural}")
}

#[cfg(test)]
mod tests {
    use super::counted;

    #[test]
    fn one_is_singular() {
        assert_eq!(counted(0, "row"), "0 rows");
        assert_eq!(counted(1u64, "row"), "1 row");
        assert_eq!(counted("1,000", "row"), "1,000 rows");
    }
}
