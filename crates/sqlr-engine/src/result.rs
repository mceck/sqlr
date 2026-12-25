//! Query results as the UI sees them.

use std::time::Duration;

use sqlr_core::{DriverError, RowBuffer};

use crate::tx::RunMessage;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct QueryId(pub u64);

#[derive(Clone, Debug, PartialEq)]
pub enum QueryStatus {
    /// Executing or fetching a page.
    Running,
    /// Idle; `more` is true while the stream may still hold rows.
    Ready {
        more: bool,
    },
    Cancelled,
    Failed(DriverError),
}

pub struct QueryResult {
    pub sql: String,
    /// The server database the statement runs on, when the tab is bound to one.
    pub database: Option<String>,
    pub status: QueryStatus,
    pub rows: RowBuffer,
    /// Rows changed by a statement that returns no rows.
    pub affected: Option<u64>,
    /// From `execute` to the end of the most recent fetch.
    pub elapsed: Duration,
    /// Rows requested by the next `fetch_more` (and each `fetch_all` page).
    pub page_size: usize,
    /// The stream ended before it was exhausted because a later query on the session took it
    /// over or it was closed under this result (disconnect, lost connection). The status is
    /// then `Ready { more: false }` although the query may have had more rows.
    pub cut_short: bool,
    /// Fetch all stopped at the row cap with rows left on the server. The status is then
    /// `Ready { more: false }`.
    pub capped: bool,
    /// The rows were read after a write of the same transaction, which was then rolled
    /// back (or lost with the connection): they may show values that never came to be.
    pub undone: bool,
    /// The statement's next result, when it returned several and this one was read to its
    /// end. It is fetched like any other, and closed and cancelled with this one.
    pub next: Option<QueryId>,
    /// Its place among the results of its statement; 0 for the first, usually the only one.
    pub nth: usize,
    /// The statement's outcome, server notices and transaction notes, oldest first.
    pub messages: Vec<RunMessage>,
    // Chunk-owned leases retain this accounting through snapshots after result close.
    pub(crate) memory: crate::result_memory::Reservation,
    pub(crate) spill: std::sync::Arc<crate::result_spill::SpillStore>,
}

impl QueryResult {
    /// One of several results of its statement, which cannot be run again (sorted, filtered
    /// or exported whole) for this one alone.
    pub fn one_of_several(&self) -> bool {
        self.nth > 0 || self.next.is_some()
    }
}

/// What a statement that returned no rows did: "3 rows affected", or "Done" for one that
/// has no rows to count (a `CREATE`, a `CALL`), whose drivers still report a zero.
pub fn outcome_text(sql: &str, affected: u64) -> String {
    const WRITES: [&str; 8] = [
        "INSERT", "UPDATE", "DELETE", "MERGE", "REPLACE", "COPY", "LOAD", "WITH",
    ];
    let word: String = skip_comments(sql)
        .chars()
        .take_while(char::is_ascii_alphabetic)
        .collect();
    // PostgreSQL has rows without columns; a `SELECT … INTO` does write.
    let reads = ["SELECT", "TABLE", "VALUES"]
        .iter()
        .any(|w| word.eq_ignore_ascii_case(w));
    let into = || {
        sql.split(|c: char| !c.is_alphanumeric() && c != '_')
            .any(|w| w.eq_ignore_ascii_case("INTO"))
    };
    if reads && !into() {
        format!("{} without columns", sqlr_core::counted(affected, "row"))
    } else if affected == 0 && !WRITES.iter().any(|w| word.eq_ignore_ascii_case(w)) {
        "Done".into()
    } else if word.eq_ignore_ascii_case("CREATE") {
        // The rows a new table or materialized view starts with.
        format!("{} written", sqlr_core::counted(affected, "row"))
    } else {
        format!("{} affected", sqlr_core::counted(affected, "row"))
    }
}

/// `sql` from its first character that is no space and no comment.
fn skip_comments(sql: &str) -> &str {
    let mut rest = sql.trim_start();
    loop {
        rest = if rest.starts_with("--") {
            rest.split_once('\n').map_or("", |(_, after)| after)
        } else if rest.starts_with("/*") {
            rest.split_once("*/").map_or("", |(_, after)| after)
        } else {
            return rest;
        }
        .trim_start();
    }
}

#[cfg(test)]
mod outcome_tests {
    use super::outcome_text;

    #[test]
    fn only_a_write_counts_its_rows() {
        assert_eq!(outcome_text("update t set a = 1", 0), "0 rows affected");
        assert_eq!(
            outcome_text("-- why\n/* x */ Delete from t", 1),
            "1 row affected"
        );
        assert_eq!(outcome_text("call p()", 0), "Done");
        assert_eq!(outcome_text("-- only this", 0), "Done");
        assert_eq!(outcome_text("select", 1), "1 row without columns");
        assert_eq!(
            outcome_text("select id into copy from t", 4),
            "4 rows affected"
        );
        // A server that counts them is believed; they are the rows of the new object.
        assert_eq!(
            outcome_text("create table t as select 1", 3),
            "3 rows written"
        );
        assert_eq!(
            outcome_text("create materialized view v as select 1", 1),
            "1 row written"
        );
    }
}
