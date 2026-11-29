//! The Restore filter (spec §8.5): leaves ownership, privilege or MySQL definer statements
//! out of a script on its way to the client program.
//!
//! It works on raw bytes, line by line, because a script's encoding need not be UTF-8, and
//! on the layout the dump programs write, where the statements it removes are single
//! lines. The data rows of a PostgreSQL `COPY … FROM stdin` block are never touched.

use std::borrow::Cow;

/// Which statements a restore leaves out.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RestoreFilter {
    /// PostgreSQL: `ALTER … OWNER TO …;` and `SET SESSION AUTHORIZATION …;` lines.
    pub owners: bool,
    /// PostgreSQL: `GRANT`, `REVOKE` and `ALTER DEFAULT PRIVILEGES` lines.
    pub privileges: bool,
    /// MySQL: `DEFINER=user@host` clauses outside `INSERT` lines.
    pub definers: bool,
}

impl RestoreFilter {
    /// Whether the filter passes every line through unchanged.
    pub fn is_noop(&self) -> bool {
        !self.owners && !self.privileges && !self.definers
    }

    /// A filter run over one script.
    pub fn start(self) -> FilterRun {
        FilterRun {
            filter: self,
            in_copy: false,
        }
    }
}

/// One script passing through a [`RestoreFilter`]; it remembers whether the current line
/// belongs to a `COPY` data block.
#[derive(Debug)]
pub struct FilterRun {
    filter: RestoreFilter,
    in_copy: bool,
}

impl FilterRun {
    /// The line to pass on in place of `line` (with its line ending, if any), or `None`
    /// to leave it out.
    pub fn apply<'a>(&mut self, line: &'a [u8]) -> Option<Cow<'a, [u8]>> {
        let text = trim_line_end(line);
        if self.in_copy {
            if text == b"\\." {
                self.in_copy = false;
            }
            return Some(Cow::Borrowed(line));
        }
        if text.starts_with(b"COPY ") && text.ends_with(b"FROM stdin;") {
            self.in_copy = true;
            return Some(Cow::Borrowed(line));
        }
        if self.filter.owners && is_ownership(text) {
            return None;
        }
        if self.filter.privileges && is_privilege(text) {
            return None;
        }
        if self.filter.definers && !starts_with_ignore_case(text, b"INSERT ") {
            return Some(strip_definers(line));
        }
        Some(Cow::Borrowed(line))
    }
}

fn trim_line_end(line: &[u8]) -> &[u8] {
    let line = line.strip_suffix(b"\n").unwrap_or(line);
    line.strip_suffix(b"\r").unwrap_or(line)
}

fn is_ownership(text: &[u8]) -> bool {
    text.ends_with(b";")
        && ((text.starts_with(b"ALTER ") && contains(text, b" OWNER TO "))
            || text.starts_with(b"SET SESSION AUTHORIZATION "))
}

fn is_privilege(text: &[u8]) -> bool {
    text.ends_with(b";")
        && (text.starts_with(b"GRANT ")
            || text.starts_with(b"REVOKE ")
            || text.starts_with(b"ALTER DEFAULT PRIVILEGES "))
}

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    haystack.windows(needle.len()).any(|w| w == needle)
}

fn starts_with_ignore_case(text: &[u8], prefix: &[u8]) -> bool {
    text.len() >= prefix.len() && text[..prefix.len()].eq_ignore_ascii_case(prefix)
}

/// Removes every `DEFINER=user@host` clause (and one space after it) from `line`.
fn strip_definers(line: &[u8]) -> Cow<'_, [u8]> {
    const KEY: &[u8] = b"DEFINER=";
    let mut out: Option<Vec<u8>> = None;
    let mut copied = 0;
    let mut i = 0;
    while i + KEY.len() <= line.len() {
        if !line[i..i + KEY.len()].eq_ignore_ascii_case(KEY) {
            i += 1;
            continue;
        }
        let Some(end) = definer_end(line, i + KEY.len()) else {
            i += 1;
            continue;
        };
        let end = if line.get(end) == Some(&b' ') {
            end + 1
        } else {
            end
        };
        let buf = out.get_or_insert_with(Vec::new);
        buf.extend_from_slice(&line[copied..i]);
        copied = end;
        i = end;
    }
    match out {
        Some(mut buf) => {
            buf.extend_from_slice(&line[copied..]);
            Cow::Owned(buf)
        }
        None => Cow::Borrowed(line),
    }
}

/// The end of `user@host` starting at `start`, or `None` when it is not one.
fn definer_end(line: &[u8], start: usize) -> Option<usize> {
    let user_end = account_part(line, start, b'@')?;
    if line.get(user_end) != Some(&b'@') {
        return None;
    }
    account_part(line, user_end + 1, 0)
}

/// One side of `user@host`: backquoted, single- or double-quoted, or bare up to `stop`,
/// whitespace, `*` or `;`.
fn account_part(line: &[u8], start: usize, stop: u8) -> Option<usize> {
    let first = *line.get(start)?;
    if matches!(first, b'`' | b'\'' | b'"') {
        let mut i = start + 1;
        while i < line.len() {
            if line[i] == first {
                if line.get(i + 1) == Some(&first) {
                    i += 2;
                    continue;
                }
                return Some(i + 1);
            }
            i += 1;
        }
        return None;
    }
    let end = line[start..]
        .iter()
        .position(|&c| c == stop || c.is_ascii_whitespace() || c == b'*' || c == b';')
        .map_or(line.len(), |p| start + p);
    (end > start).then_some(end)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(filter: RestoreFilter, script: &str) -> String {
        let mut run = filter.start();
        let mut out = Vec::new();
        for line in script.split_inclusive('\n') {
            if let Some(line) = run.apply(line.as_bytes()) {
                out.extend_from_slice(&line);
            }
        }
        String::from_utf8(out).unwrap()
    }

    const OWNERS: RestoreFilter = RestoreFilter {
        owners: true,
        privileges: false,
        definers: false,
    };
    const PRIVILEGES: RestoreFilter = RestoreFilter {
        owners: false,
        privileges: true,
        definers: false,
    };
    const DEFINERS: RestoreFilter = RestoreFilter {
        owners: false,
        privileges: false,
        definers: true,
    };

    #[test]
    fn a_noop_filter_passes_everything() {
        let script = "ALTER TABLE t OWNER TO kep;\nGRANT ALL ON t TO kep;\n";
        assert!(RestoreFilter::default().is_noop());
        assert_eq!(run(RestoreFilter::default(), script), script);
    }

    #[test]
    fn owners_drops_ownership_lines_only() {
        let script = "CREATE TABLE public.\"PuckDraft\" (id integer);\n\
            ALTER TABLE public.\"PuckDraft\" OWNER TO kep_user;\r\n\
            ALTER SEQUENCE public.s OWNER TO kep_user;\n\
            ALTER LARGE OBJECT 16400 OWNER TO kep_user;\n\
            SET SESSION AUTHORIZATION 'kep_user';\n\
            ALTER TABLE ONLY public.t ADD CONSTRAINT t_pkey PRIMARY KEY (id);\n\
            GRANT ALL ON TABLE public.t TO kep_user;\n";
        assert_eq!(
            run(OWNERS, script),
            "CREATE TABLE public.\"PuckDraft\" (id integer);\n\
             ALTER TABLE ONLY public.t ADD CONSTRAINT t_pkey PRIMARY KEY (id);\n\
             GRANT ALL ON TABLE public.t TO kep_user;\n"
        );
    }

    #[test]
    fn privileges_drops_grant_revoke_and_default_privileges() {
        let script = "REVOKE ALL ON SCHEMA public FROM PUBLIC;\n\
            GRANT USAGE ON SCHEMA public TO app;\n\
            ALTER DEFAULT PRIVILEGES FOR ROLE kep IN SCHEMA public GRANT SELECT ON TABLES TO app;\n\
            ALTER TABLE t OWNER TO kep;\n";
        assert_eq!(run(PRIVILEGES, script), "ALTER TABLE t OWNER TO kep;\n");
    }

    #[test]
    fn copy_data_rows_are_never_touched() {
        let script = "COPY public.notes (body) FROM stdin;\n\
            GRANT ALL ON t TO x;\n\
            ALTER TABLE t OWNER TO x;\n\
            \\.\n\
            GRANT ALL ON t TO x;\n";
        let both = RestoreFilter {
            owners: true,
            privileges: true,
            definers: false,
        };
        assert_eq!(
            run(both, script),
            "COPY public.notes (body) FROM stdin;\n\
             GRANT ALL ON t TO x;\n\
             ALTER TABLE t OWNER TO x;\n\
             \\.\n"
        );
    }

    #[test]
    fn definers_are_removed_from_mysqldump_forms() {
        let script = "/*!50013 DEFINER=`root`@`%` SQL SECURITY DEFINER */\n\
            /*!50003 CREATE*/ /*!50017 DEFINER=`app`@`localhost`*/ /*!50003 TRIGGER t BEFORE INSERT ON x FOR EACH ROW SET NEW.a = 1 */;;\n\
            CREATE DEFINER='o''neil'@'10.0.0.%' PROCEDURE p() BEGIN END;\n\
            CREATE DEFINER=admin@localhost FUNCTION f() RETURNS int RETURN 1;\n\
            INSERT INTO notes VALUES ('DEFINER=`root`@`%` stays');\n";
        assert_eq!(
            run(DEFINERS, script),
            "/*!50013 SQL SECURITY DEFINER */\n\
             /*!50003 CREATE*/ /*!50017 */ /*!50003 TRIGGER t BEFORE INSERT ON x FOR EACH ROW SET NEW.a = 1 */;;\n\
             CREATE PROCEDURE p() BEGIN END;\n\
             CREATE FUNCTION f() RETURNS int RETURN 1;\n\
             INSERT INTO notes VALUES ('DEFINER=`root`@`%` stays');\n"
        );
    }

    #[test]
    fn a_definer_without_a_host_is_left_alone() {
        let script = "SET @x = 'DEFINER=nobody';\n";
        assert_eq!(run(DEFINERS, script), script);
    }

    #[test]
    fn bytes_that_are_not_utf8_pass_through() {
        let mut run = OWNERS.start();
        let line = b"INSERT INTO t VALUES ('caf\xe9');\n";
        assert_eq!(run.apply(line).as_deref(), Some(&line[..]));
    }
}
