//! MongoDB's dump and restore (spec §8.5): `mongodump` and `mongorestore` from the MongoDB
//! Database Tools.
//!
//! Neither the connection string nor the password reaches the command line: both go into
//! a YAML configuration file with owner-only permissions that the tools read through
//! `--config`.

use std::path::Path;

use super::{
    ArchiveKind, DumpFormat, DumpOptions, RestoreFilter, RestoreInput, RestoreOptions, ToolCommand,
    ToolConnection, ToolError, ToolFile, ToolInput, jobs, split_args, tool_program,
};

/// The connection string the tools use: host, port, user and connection options,
/// percent-encoded, and never the password.
pub fn mongo_uri(conn: &ToolConnection) -> String {
    let mut uri = String::from("mongodb://");
    if let Some(user) = conn.user.as_deref().filter(|u| !u.is_empty()) {
        uri.push_str(&percent_encode(user));
        uri.push('@');
    }
    let host = if conn.host.is_empty() {
        "localhost"
    } else {
        &conn.host
    };
    if host.contains(':') && !host.starts_with('[') {
        uri.push_str(&format!("[{host}]"));
    } else {
        uri.push_str(&percent_encode(host));
    }
    if conn.port != 0 {
        uri.push_str(&format!(":{}", conn.port));
    }
    uri.push('/');
    let mut params: Vec<(&str, String)> = Vec::new();
    match conn.replica_set.as_deref().filter(|r| !r.is_empty()) {
        Some(set) => params.push(("replicaSet", set.to_string())),
        None if conn.direct_connection => params.push(("directConnection", "true".into())),
        None => {}
    }
    if let Some(source) = conn.auth_source.as_deref().filter(|s| !s.is_empty()) {
        params.push(("authSource", source.to_string()));
    }
    match conn.ssl_mode.as_deref() {
        Some("required") => params.push(("tls", "true".into())),
        Some("allow_invalid") => {
            params.push(("tls", "true".into()));
            params.push(("tlsAllowInvalidCertificates", "true".into()));
        }
        _ => {}
    }
    if params.iter().any(|(k, _)| *k == "tls")
        && let Some(ca) = conn.ssl_ca.as_deref().filter(|c| !c.is_empty())
    {
        params.push(("tlsCAFile", ca.to_string()));
    }
    if !params.is_empty() {
        uri.push('?');
        let query: Vec<String> = params
            .iter()
            .map(|(k, v)| format!("{k}={}", percent_encode(v)))
            .collect();
        uri.push_str(&query.join("&"));
    }
    uri
}

/// Percent-encodes everything but RFC 3986's unreserved characters.
fn percent_encode(value: &str) -> String {
    let mut out = String::new();
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || b"-._~".contains(&byte) {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

/// A double-quoted YAML scalar: backslash, quote and every control character escaped.
fn yaml_string(value: &str) -> String {
    let mut out = String::from("\"");
    for c in value.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 || c == '\u{7f}' => {
                out.push_str(&format!("\\x{:02x}", c as u32));
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// The tools' `--config` file: the connection string and the password.
fn config_file(conn: &ToolConnection, temp_dir: &Path) -> ToolFile {
    let mut content = format!("uri: {}\n", yaml_string(&mongo_uri(conn)));
    if let Some(password) = conn.password.as_deref().filter(|p| !p.is_empty()) {
        content.push_str(&format!("password: {}\n", yaml_string(password)));
    }
    ToolFile {
        path: temp_dir.join("sqlr-mongo.yaml"),
        content,
    }
}

pub(super) fn mongo_dump_command(
    conn: &ToolConnection,
    opts: &DumpOptions,
    out: &Path,
    temp_dir: &Path,
) -> ToolCommand {
    let config = config_file(conn, temp_dir);
    let mut args = vec![
        format!("--config={}", config.path.display()),
        format!("--db={}", conn.database),
    ];
    if opts.format == DumpFormat::MongoDirectory {
        args.push(format!("--out={}", out.display()));
    } else {
        args.push(format!("--archive={}", out.display()));
    }
    if opts.mongo_gzip {
        args.push("--gzip".into());
    }
    args.extend(split_args(&opts.extra_args));
    ToolCommand {
        program: tool_program("mongodump", &opts.executable),
        args,
        env: Vec::new(),
        files: vec![config],
        stdin: None,
        stdout_file: None,
        counts_restore_items: false,
    }
}

pub(super) fn mongo_restore_command(
    conn: &ToolConnection,
    opts: &RestoreOptions,
    input: &RestoreInput<'_>,
    temp_dir: &Path,
) -> Result<ToolCommand, ToolError> {
    let config = config_file(conn, temp_dir);
    let mut args = vec![format!("--config={}", config.path.display())];
    let rename = |args: &mut Vec<String>| {
        args.push("--nsFrom=$db$.$coll$".into());
        args.push(format!("--nsTo={}.$coll$", conn.database));
    };
    let mut stdin = None;
    match input.kind {
        // Always through standard input: a whole-file gzip is decompressed on the way,
        // and the bytes read measure the progress.
        ArchiveKind::MongoArchive => {
            args.push("--archive".into());
            rename(&mut args);
            stdin = Some(ToolInput {
                path: input.path.to_path_buf(),
                gzip: input.compressed,
                filter: RestoreFilter::default(),
            });
        }
        ArchiveKind::MongoDirectory => {
            args.push(format!("--dir={}", input.path.display()));
            rename(&mut args);
        }
        ArchiveKind::MongoDatabaseDirectory => {
            args.push(format!("--dir={}", input.path.display()));
            args.push(format!("--db={}", conn.database));
        }
        kind => {
            return Err(ToolError::WrongArchive {
                kind,
                driver: "mongodb".into(),
            });
        }
    }
    if input.compressed && input.kind != ArchiveKind::MongoArchive {
        args.push("--gzip".into());
    }
    if opts.clean {
        args.push("--drop".into());
    }
    if opts.exit_on_error {
        args.push("--stopOnError".into());
    }
    if opts.mongo_no_indexes {
        args.push("--noIndexRestore".into());
    }
    if let Some(n) = jobs(opts.jobs) {
        args.push(format!("--numParallelCollections={n}"));
    }
    args.extend(split_args(&opts.extra_args));
    Ok(ToolCommand {
        program: tool_program("mongorestore", &opts.executable),
        args,
        env: Vec::new(),
        files: vec![config],
        stdin,
        stdout_file: None,
        counts_restore_items: false,
    })
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::super::{ToolFeatures, dump_command, restore_command};
    use super::*;

    fn mongo() -> ToolConnection {
        ToolConnection {
            host: "db.example".into(),
            port: 27017,
            user: Some("app user".into()),
            database: "shop".into(),
            password: Some("p@ss\"w\\rd\n".into()),
            direct_connection: true,
            ..Default::default()
        }
    }

    #[test]
    fn the_connection_string_encodes_its_values_and_never_holds_the_password() {
        let conn = ToolConnection {
            auth_source: Some("admin".into()),
            ssl_mode: Some("allow_invalid".into()),
            ssl_ca: Some("/certs/ca file.pem".into()),
            ..mongo()
        };
        assert_eq!(
            mongo_uri(&conn),
            "mongodb://app%20user@db.example:27017/?directConnection=true&authSource=admin\
             &tls=true&tlsAllowInvalidCertificates=true&tlsCAFile=%2Fcerts%2Fca%20file.pem"
        );
        let replica = ToolConnection {
            replica_set: Some("rs0".into()),
            user: None,
            ssl_mode: Some("disabled".into()),
            ssl_ca: Some("/ignored.pem".into()),
            ..mongo()
        };
        assert_eq!(
            mongo_uri(&replica),
            "mongodb://db.example:27017/?replicaSet=rs0"
        );
        let ipv6 = ToolConnection {
            host: "::1".into(),
            direct_connection: false,
            user: None,
            ..mongo()
        };
        assert_eq!(mongo_uri(&ipv6), "mongodb://[::1]:27017/");
    }

    #[test]
    fn a_user_name_cannot_add_hosts_or_options() {
        let conn = ToolConnection {
            user: Some("x@evil.example:1/?tls=false&".into()),
            ..mongo()
        };
        assert!(
            mongo_uri(&conn).starts_with(
                "mongodb://x%40evil.example%3A1%2F%3Ftls%3Dfalse%26@db.example:27017/"
            ),
            "{}",
            mongo_uri(&conn)
        );
    }

    #[test]
    fn the_password_goes_to_an_escaped_config_file_only() {
        let temp = tempfile::tempdir().unwrap();
        let cmd = dump_command(
            "mongodb",
            &mongo(),
            &DumpOptions {
                format: DumpFormat::MongoArchive,
                ..Default::default()
            },
            Path::new("/tmp/shop.archive"),
            temp.path(),
            &ToolFeatures::default(),
        )
        .unwrap();
        let config = &cmd.files[0];
        assert!(config.path.starts_with(temp.path()));
        assert_eq!(
            config.content,
            "uri: \"mongodb://app%20user@db.example:27017/?directConnection=true\"\n\
             password: \"p@ss\\\"w\\\\rd\\n\"\n"
        );
        assert!(!cmd.display().contains("p@ss"));
        assert!(!format!("{cmd:?}").contains("p@ss"));
        assert!(!cmd.args.iter().any(|a| a.contains("mongodb://")));
    }

    #[test]
    fn a_dump_writes_a_gzip_archive_or_a_directory_of_the_database() {
        let temp = tempfile::tempdir().unwrap();
        let dump = |format, gzip| {
            dump_command(
                "mongodb",
                &mongo(),
                &DumpOptions {
                    format,
                    mongo_gzip: gzip,
                    extra_args: "--excludeCollection=logs".into(),
                    ..Default::default()
                },
                Path::new("/tmp/out"),
                temp.path(),
                &ToolFeatures::default(),
            )
            .unwrap()
        };
        let archive = dump(DumpFormat::MongoArchive, true);
        assert_eq!(archive.program, PathBuf::from("mongodump"));
        assert_eq!(
            &archive.args[1..],
            [
                "--db=shop",
                "--archive=/tmp/out",
                "--gzip",
                "--excludeCollection=logs"
            ]
        );
        let directory = dump(DumpFormat::MongoDirectory, false);
        assert_eq!(
            &directory.args[1..],
            ["--db=shop", "--out=/tmp/out", "--excludeCollection=logs"]
        );
        assert!(DumpFormat::MongoDirectory.is_directory());
        assert_eq!(DumpFormat::MongoArchive.extension(), "archive");
    }

    fn restore(kind: ArchiveKind, compressed: bool, opts: &RestoreOptions) -> ToolCommand {
        let temp = tempfile::tempdir().unwrap();
        let input = RestoreInput {
            path: Path::new("/tmp/backup"),
            kind,
            compressed,
        };
        restore_command("mongodb", &mongo(), opts, &input, temp.path()).unwrap()
    }

    #[test]
    fn an_archive_streams_through_standard_input_into_the_target_database() {
        let cmd = restore(ArchiveKind::MongoArchive, true, &RestoreOptions::default());
        assert_eq!(cmd.program, PathBuf::from("mongorestore"));
        assert_eq!(
            &cmd.args[1..],
            [
                "--archive",
                "--nsFrom=$db$.$coll$",
                "--nsTo=shop.$coll$",
                "--stopOnError"
            ]
        );
        let stdin = cmd.stdin.unwrap();
        assert!(stdin.gzip, "the whole-file gzip is decompressed by sqlr");
        assert_eq!(stdin.path, PathBuf::from("/tmp/backup"));
    }

    #[test]
    fn a_directory_is_passed_as_it_is_with_gzip_when_its_files_are_compressed() {
        let opts = RestoreOptions {
            clean: true,
            exit_on_error: false,
            mongo_no_indexes: true,
            jobs: Some(4),
            ..Default::default()
        };
        let root = restore(ArchiveKind::MongoDirectory, true, &opts);
        assert_eq!(
            &root.args[1..],
            [
                "--dir=/tmp/backup",
                "--nsFrom=$db$.$coll$",
                "--nsTo=shop.$coll$",
                "--gzip",
                "--drop",
                "--noIndexRestore",
                "--numParallelCollections=4"
            ]
        );
        assert!(root.stdin.is_none());
        let database = restore(
            ArchiveKind::MongoDatabaseDirectory,
            false,
            &RestoreOptions::default(),
        );
        assert_eq!(
            &database.args[1..],
            ["--dir=/tmp/backup", "--db=shop", "--stopOnError"]
        );
    }

    #[test]
    fn a_relational_backup_is_refused() {
        let temp = tempfile::tempdir().unwrap();
        let input = RestoreInput {
            path: Path::new("/tmp/app.sql"),
            kind: ArchiveKind::Sql,
            compressed: false,
        };
        assert_eq!(
            restore_command(
                "mongodb",
                &mongo(),
                &RestoreOptions::default(),
                &input,
                temp.path()
            ),
            Err(ToolError::WrongArchive {
                kind: ArchiveKind::Sql,
                driver: "mongodb".into()
            })
        );
    }

    #[test]
    fn control_characters_are_escaped_in_yaml() {
        assert_eq!(yaml_string("a\u{1}b\u{7f}"), "\"a\\x01b\\x7f\"");
    }
}
