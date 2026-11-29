//! What a file to restore holds, read from its first bytes rather than its name (spec
//! §8.5, Archive info). The engine reads the bytes; this module decides.

/// How many bytes of a file's (decompressed) start the engine hands to [`archive_info`].
pub const ARCHIVE_SNIFF_BYTES: usize = 64 * 1024;

/// The kind of backup a file holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum ArchiveKind {
    /// A SQL script, run by the database's client program.
    Sql,
    /// A PostgreSQL custom archive (`pg_dump -Fc`).
    PgCustom,
    /// A PostgreSQL tar archive (`pg_dump -Ft`).
    PgTar,
    /// A PostgreSQL directory archive (`pg_dump -Fd`).
    PgDirectory,
    /// A SQLite database file.
    SqliteDatabase,
    /// A `mongodump --archive` file.
    MongoArchive,
    /// A `mongodump --out` directory: one folder per database.
    MongoDirectory,
    /// One database's folder of a `mongodump --out` directory.
    MongoDatabaseDirectory,
}

impl ArchiveKind {
    /// How the dialog names the kind.
    pub fn label(self) -> &'static str {
        match self {
            ArchiveKind::Sql => "SQL script",
            ArchiveKind::PgCustom => "PostgreSQL custom archive",
            ArchiveKind::PgTar => "PostgreSQL tar archive",
            ArchiveKind::PgDirectory => "PostgreSQL directory archive",
            ArchiveKind::SqliteDatabase => "SQLite database file",
            ArchiveKind::MongoArchive => "MongoDB archive",
            ArchiveKind::MongoDirectory => "MongoDB dump directory",
            ArchiveKind::MongoDatabaseDirectory => "MongoDB database directory",
        }
    }
}

/// What sqlr detected in a file to restore.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ArchiveInfo {
    /// The kind of backup.
    pub kind: ArchiveKind,
    /// Whether the file is gzip-compressed.
    pub compressed: bool,
    /// The size on disk, in bytes (0 for a directory).
    pub size: u64,
    /// For a plain PostgreSQL script: the `pg_dump` version from its header comment.
    pub dumped_by: Option<String>,
    /// For a SQL script: the database it creates with `CREATE DATABASE`.
    pub creates_database: Option<String>,
}

impl ArchiveInfo {
    /// A one-line description for the dialog: "SQL script (gzip) · dumped by pg_dump 18.6".
    pub fn describe(&self) -> String {
        let mut out = self.kind.label().to_string();
        if self.compressed {
            out.push_str(" (gzip)");
        }
        if let Some(version) = &self.dumped_by {
            out.push_str(&format!(" · dumped by pg_dump {version}"));
        }
        out
    }
}

/// The magic number every `mongodump --archive` file starts with.
const MONGO_ARCHIVE_MAGIC: [u8; 4] = [0x6d, 0xe2, 0x99, 0x81];

/// Whether `header` starts with the gzip magic number.
pub fn is_gzip(header: &[u8]) -> bool {
    header.starts_with(&[0x1f, 0x8b])
}

/// The kind of a file (not a directory) from its first bytes, decompressed when the file
/// is gzip-compressed.
pub fn sniff_archive_kind(header: &[u8]) -> ArchiveKind {
    if header.starts_with(b"PGDMP") {
        ArchiveKind::PgCustom
    } else if header.get(257..262) == Some(b"ustar") {
        ArchiveKind::PgTar
    } else if header.starts_with(b"SQLite format 3\0") {
        ArchiveKind::SqliteDatabase
    } else if header.starts_with(&MONGO_ARCHIVE_MAGIC) {
        ArchiveKind::MongoArchive
    } else {
        ArchiveKind::Sql
    }
}

/// The Archive info of a file from its (decompressed) start.
pub fn archive_info(header: &[u8], compressed: bool, size: u64) -> ArchiveInfo {
    let kind = sniff_archive_kind(header);
    let (dumped_by, creates_database) = if kind == ArchiveKind::Sql {
        let text = String::from_utf8_lossy(header);
        // The last line may be cut by the sniff window: only whole lines count.
        let whole = match text.rfind('\n') {
            Some(end) if header.len() >= ARCHIVE_SNIFF_BYTES => &text[..end],
            _ => &text[..],
        };
        (dumped_by(whole), created_database(whole))
    } else {
        (None, None)
    };
    ArchiveInfo {
        kind,
        compressed,
        size,
        dumped_by,
        creates_database,
    }
}

/// The Archive info of a directory: a PostgreSQL directory archive or a MongoDB dump
/// directory, `compressed` when its files are gzip-compressed (`.bson.gz`).
pub fn directory_archive_info(kind: ArchiveKind, compressed: bool) -> ArchiveInfo {
    ArchiveInfo {
        kind,
        compressed,
        size: 0,
        dumped_by: None,
        creates_database: None,
    }
}

fn dumped_by(text: &str) -> Option<String> {
    text.lines().take(64).find_map(|line| {
        let version = line.strip_prefix("-- Dumped by pg_dump version ")?;
        let version = version.split_whitespace().next()?;
        Some(version.to_string())
    })
}

fn created_database(text: &str) -> Option<String> {
    text.lines().find_map(|line| {
        let rest = line.strip_prefix("CREATE DATABASE ")?;
        // MySQL writes `CREATE DATABASE /*!32312 IF NOT EXISTS*/ `name``.
        let rest = match rest.strip_prefix("/*!") {
            Some(comment) => comment.split_once("*/")?.1.trim_start(),
            None => rest,
        };
        identifier(rest)
    })
}

/// The first identifier of `text`: double-quoted, backquoted or bare.
fn identifier(text: &str) -> Option<String> {
    for quote in ['"', '`'] {
        if let Some(rest) = text.strip_prefix(quote) {
            let mut name = String::new();
            let mut chars = rest.chars().peekable();
            while let Some(c) = chars.next() {
                if c == quote {
                    if chars.peek() == Some(&quote) {
                        chars.next();
                        name.push(quote);
                    } else {
                        return Some(name);
                    }
                } else {
                    name.push(c);
                }
            }
            return None;
        }
    }
    let name: String = text
        .chars()
        .take_while(|c| !c.is_whitespace() && *c != ';')
        .collect();
    (!name.is_empty()).then_some(name)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tar_header() -> Vec<u8> {
        let mut header = vec![0u8; 512];
        header[257..262].copy_from_slice(b"ustar");
        header
    }

    #[test]
    fn the_kind_comes_from_the_first_bytes() {
        assert_eq!(sniff_archive_kind(b"PGDMP\x01\x10"), ArchiveKind::PgCustom);
        assert_eq!(sniff_archive_kind(&tar_header()), ArchiveKind::PgTar);
        assert_eq!(
            sniff_archive_kind(b"SQLite format 3\0rest"),
            ArchiveKind::SqliteDatabase
        );
        assert_eq!(
            sniff_archive_kind(b"--\n-- PostgreSQL database dump\n"),
            ArchiveKind::Sql
        );
        assert_eq!(sniff_archive_kind(b""), ArchiveKind::Sql);
        assert_eq!(
            sniff_archive_kind(&[0x6d, 0xe2, 0x99, 0x81, 0x68, 0, 0, 0]),
            ArchiveKind::MongoArchive
        );
        // A short file is never mistaken for a tar archive.
        assert_eq!(sniff_archive_kind(b"SELECT 1;"), ArchiveKind::Sql);
    }

    #[test]
    fn gzip_is_recognised_by_its_magic_number() {
        assert!(is_gzip(&[0x1f, 0x8b, 0x08, 0x00]));
        assert!(!is_gzip(b"PGDMP"));
        assert!(!is_gzip(&[0x1f]));
    }

    #[test]
    fn a_plain_postgres_script_names_its_dump_version_and_created_database() {
        let script = b"--\n-- PostgreSQL database dump\n--\n\n\
            -- Dumped from database version 17.12\n\
            -- Dumped by pg_dump version 18.6 (Homebrew)\n\n\
            SET statement_timeout = 0;\n\
            CREATE DATABASE \"Weird \"\"db\" WITH TEMPLATE = template0 ENCODING = 'UTF8';\n\
            \\connect -reuse-previous=on \"dbname='Weird \"\"db'\"\n";
        let info = archive_info(script, true, 1234);
        assert_eq!(info.kind, ArchiveKind::Sql);
        assert!(info.compressed);
        assert_eq!(info.size, 1234);
        assert_eq!(info.dumped_by.as_deref(), Some("18.6"));
        assert_eq!(info.creates_database.as_deref(), Some("Weird \"db"));
        assert_eq!(
            info.describe(),
            "SQL script (gzip) · dumped by pg_dump 18.6"
        );
    }

    #[test]
    fn a_mysql_script_names_the_database_it_creates() {
        let script =
            b"-- MySQL dump 10.13\nCREATE DATABASE /*!32312 IF NOT EXISTS*/ `shop` /*!40100 DEFAULT CHARACTER SET utf8mb4 */;\nUSE `shop`;\n";
        let info = archive_info(script, false, 10);
        assert_eq!(info.creates_database.as_deref(), Some("shop"));
        assert_eq!(info.dumped_by, None);
    }

    #[test]
    fn a_script_without_create_database_names_none() {
        let info = archive_info(b"CREATE TABLE t (id int);\n", false, 25);
        assert_eq!(info.creates_database, None);
        assert_eq!(info.describe(), "SQL script");
    }

    #[test]
    fn an_archive_carries_no_script_details() {
        let info = archive_info(b"PGDMP\x01\x10CREATE DATABASE x;\n", false, 99);
        assert_eq!(info.kind, ArchiveKind::PgCustom);
        assert_eq!(info.creates_database, None);
        assert_eq!(info.describe(), "PostgreSQL custom archive");
        let directory = directory_archive_info(ArchiveKind::MongoDirectory, true);
        assert_eq!(directory.describe(), "MongoDB dump directory (gzip)");
    }

    #[test]
    fn a_line_cut_by_the_sniff_window_is_ignored() {
        let mut script = vec![b'-'; ARCHIVE_SNIFF_BYTES - 20];
        script.push(b'\n');
        script.extend_from_slice(b"CREATE DATABASE trunc");
        script.truncate(ARCHIVE_SNIFF_BYTES);
        assert_eq!(archive_info(&script, false, 0).creates_database, None);
    }
}
