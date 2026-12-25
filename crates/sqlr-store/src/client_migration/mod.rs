//! Portable client connection definitions with optional explicit credential backups.
//! Parsing is pure; discovery and file reads belong on the store worker.
mod discovery;
mod error;
mod export;
mod import;
mod native_clients;

pub use discovery::{DetectedSource, discover, read_source};
pub use error::{ExportError, ImportError};
pub use export::{encode, encode_with_credentials};
pub use import::{decode, detect};
use sqlr_core::{AgentAccess, ConnectionConfig};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClientFormat {
    Sqlr,
    Dbeaver,
    Datagrip,
    TablePlus,
    PgAdmin,
    Beekeeper,
    Tabularis,
}

impl ClientFormat {
    pub const ALL: [Self; 7] = [
        Self::Sqlr,
        Self::Dbeaver,
        Self::Datagrip,
        Self::TablePlus,
        Self::PgAdmin,
        Self::Beekeeper,
        Self::Tabularis,
    ];
    pub fn supports_credentials(self) -> bool {
        matches!(
            self,
            Self::Sqlr | Self::TablePlus | Self::Beekeeper | Self::Tabularis
        )
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Beekeeper => "Beekeeper Studio",
            Self::Tabularis => "Tabularis",
            Self::Sqlr => "sqlr",
            Self::Dbeaver => "DBeaver",
            Self::Datagrip => "DataGrip / JetBrains",
            Self::TablePlus => "TablePlus",
            Self::PgAdmin => "pgAdmin",
        }
    }
    pub fn filename(self) -> &'static str {
        match self {
            Self::Beekeeper => "beekeeper-connections",
            Self::Tabularis => "tabularis-connections.json",
            Self::Sqlr => "sqlr-connections.json",
            Self::Dbeaver => "data-sources-sqlr.json",
            Self::Datagrip => "dataSources.xml",
            Self::TablePlus => "tableplus-connections.txt",
            Self::PgAdmin => "servers.json",
        }
    }
    pub fn export_help(self) -> &'static str {
        match self {
            Self::Beekeeper => {
                "Exports a new folder containing one JSON file per connection. In Beekeeper Studio, import the folder or select its JSON files."
            }
            Self::Tabularis => {
                "In Tabularis, use Connections → Import and select this JSON file. Encrypted Tabularis backups must first be exported as plaintext."
            }
            Self::Sqlr => "Import this backup with File → Import connections… in sqlr.",
            Self::Dbeaver => {
                "Place this additional data-sources-sqlr.json file in your project's .dbeaver folder, then restart DBeaver. Keep the existing data-sources.json."
            }
            Self::Datagrip => {
                "Copy the XML file's contents, then use New → Import from Clipboard in DataGrip or another JetBrains database tool."
            }
            Self::TablePlus => {
                "One connection URL per line. In TablePlus, use Create a new connection → Import from URL for each URL. This is not an encrypted .tableplusconnection archive."
            }
            Self::PgAdmin => {
                "Use Tools → Import/Export Servers in pgAdmin to import this JSON file (PostgreSQL only)."
            }
        }
    }
}

#[derive(Debug, Default)]
pub struct ImportBatch {
    pub connections: Vec<ConnectionConfig>,
    pub credentials: std::collections::BTreeMap<usize, sqlr_core::Secrets>,
    pub warnings: Vec<String>,
    /// The client each connection comes from, parallel to `connections`; empty when the
    /// whole batch comes from one known format.
    pub origins: Vec<String>,
}

pub struct ExportDocument {
    pub contents: String,
    pub warnings: Vec<String>,
    pub files: Vec<(String, String)>,
}

pub fn supports_export(format: ClientFormat, c: &ConnectionConfig) -> bool {
    match format {
        ClientFormat::Sqlr => true,
        ClientFormat::Tabularis | ClientFormat::Beekeeper => {
            matches!(c.driver.as_str(), "postgres" | "mysql" | "sqlite")
                && (c.values.get("ssh_enabled").is_none_or(|v| v != "true")
                    || (c.values.get("ssh_jump_host").is_none_or(String::is_empty)
                        && (format != ClientFormat::Tabularis
                            || c.values.get("ssh_auth").is_none_or(|v| v != "agent"))))
        }
        ClientFormat::PgAdmin => c.driver == "postgres",
        ClientFormat::Dbeaver => matches!(
            c.driver.as_str(),
            "postgres" | "mysql" | "sqlite" | "sqlserver" | "oracle"
        ),
        ClientFormat::Datagrip | ClientFormat::TablePlus => {
            matches!(
                c.driver.as_str(),
                "postgres" | "mysql" | "sqlite" | "sqlserver"
            ) && c.values.get("ssh_enabled").is_none_or(|v| v != "true")
        }
    }
}

fn write_export_file(path: &std::path::Path, contents: &str) -> Result<(), std::io::Error> {
    use std::io::Write;
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| std::path::Path::new("."));
    // NamedTempFile is owner-only on Unix, including the final atomically replaced file.
    let mut file = tempfile::NamedTempFile::new_in(parent)?;
    file.write_all(contents.as_bytes())?;
    file.persist(path).map_err(|e| e.error)?;
    Ok(())
}

pub fn save_document(
    path: &std::path::Path,
    doc: ExportDocument,
) -> Result<Vec<String>, ExportError> {
    if !doc.files.is_empty() {
        if path.exists() {
            return Err(ExportError::ChooseNewFolder);
        }
        let parent = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| std::path::Path::new("."));
        let staging = tempfile::tempdir_in(parent).map_err(|_| ExportError::CreateFolder)?;
        for (name, contents) in &doc.files {
            write_export_file(&staging.path().join(name), contents)
                .map_err(|_| ExportError::SaveConnectionExport)?;
        }
        std::fs::rename(staging.path(), path).map_err(|_| ExportError::SaveFolder)?;
        return Ok(doc.warnings);
    }
    write_export_file(path, &doc.contents).map_err(|_| ExportError::SaveFile)?;
    Ok(doc.warnings)
}

pub fn save_export(
    path: &std::path::Path,
    format: ClientFormat,
    connections: &[ConnectionConfig],
) -> Result<Vec<String>, ExportError> {
    save_document(path, encode(format, connections)?)
}

pub(super) fn driver(id: &str) -> Option<&'static str> {
    let id = id.to_ascii_lowercase();
    let id = id.trim();
    if id.starts_with("postgres") || matches!(id, "cockroachdb" | "redshift" | "greenplum") {
        Some("postgres")
    } else if id.starts_with("mysql") || id.starts_with("mariadb") {
        Some("mysql")
    } else if id.starts_with("sqlite") {
        Some("sqlite")
    } else if id.contains("sqlserver")
        || matches!(id, "mssql" | "sql server" | "microsoft sql server")
    {
        Some("sqlserver")
    } else if id.starts_with("oracle") {
        Some("oracle")
    } else if id.starts_with("mongo") {
        Some("mongodb")
    } else if id.starts_with("redis") {
        Some("redis")
    } else if id.starts_with("elastic") {
        Some("elasticsearch")
    } else if id.contains("clickhouse") {
        Some("clickhouse")
    } else if id.starts_with("duckdb") {
        Some("duckdb")
    } else {
        None
    }
}

pub(super) fn blank(name: &str, driver: &str) -> ConnectionConfig {
    ConnectionConfig {
        id: String::new(),
        name: name.to_string(),
        driver: driver.to_string(),
        group: None,
        color: None,
        values: Default::default(),
        profile: None,
        save_secrets: false,
        agent_access: AgentAccess::None,
    }
}

/// An allowlist prevents credential aliases, arbitrary JDBC properties, embedded URLs,
/// startup commands and unknown driver fields from reaching the connections file.
const PORTABLE_FIELDS: &[&str] = &[
    "host",
    "port",
    "database",
    "user",
    "path",
    "service",
    "service_type",
    "service_name",
    "sid",
    "instance",
    "tls",
    "scheme",
    "tls_ca",
    "tls_cert",
    "tls_key",
    "tls_skip_verify",
    "read_only",
    "auth_source",
    "replica_set",
    "direct_connection",
    "encryption",
    "ssl_mode",
    "ssl_root_cert",
    "ssl_ca",
    "ssl_cert",
    "ssl_key",
    "encrypt",
    "trust_server_certificate",
    "ssh_enabled",
    "ssh_host",
    "ssh_port",
    "ssh_user",
    "ssh_auth",
    "ssh_key_path",
    "ssh_jump_host",
    "ssh_jump_port",
    "ssh_jump_user",
    "show_all_databases",
    "schema",
    "warehouse",
    "role",
    "auth_type",
    "application_name",
    "create_if_missing",
    "separator",
    "pit_keep_alive",
    // The settings the SQLite form offers; other properties may be anything.
    "property.busy_timeout",
    "property.cache_size",
    "property.foreign_keys",
    "property.journal_mode",
];

/// Whether `driver` opens a file, named in `path`.
pub(super) fn opens_file(driver: &str) -> bool {
    matches!(driver, "sqlite" | "duckdb")
}

/// What a connection without a name is called: `database@host`, or its file's name.
pub(crate) fn name_by_target(c: &ConnectionConfig) -> String {
    let value = |key: &str| {
        c.values
            .get(key)
            .map(|v| v.trim())
            .filter(|v| !v.is_empty())
    };
    let file = || {
        let stem = std::path::Path::new(value("path")?).file_stem()?;
        Some(stem.to_string_lossy().into_owned())
    };
    match (value("database").or(value("service")), value("host")) {
        (Some(database), Some(host)) => Some(format!("{database}@{host}")),
        (None, Some(host)) => Some(host.to_string()),
        (database, None) => file().or(database.map(str::to_string)),
    }
    .unwrap_or_else(|| "Imported connection".into())
}

pub fn portable(mut cfg: ConnectionConfig) -> ConnectionConfig {
    cfg.values
        .retain(|k, _| PORTABLE_FIELDS.contains(&k.as_str()));
    cfg.agent_access = AgentAccess::None;
    cfg.save_secrets = false;
    cfg
}

/// Connection identity deliberately ignores names, folders and display preferences.
pub fn same_connection(a: &ConnectionConfig, b: &ConnectionConfig) -> bool {
    fn value<'a>(c: &'a ConnectionConfig, k: &str) -> &'a str {
        c.values.get(k).map_or("", String::as_str)
    }
    fn port(c: &ConnectionConfig) -> &str {
        match value(c, "port") {
            "" => match c.driver.as_str() {
                "postgres" => "5432",
                "mysql" => "3306",
                "sqlserver" => "1433",
                "oracle" => "1521",
                "mongodb" => "27017",
                "redis" => "6379",
                "elasticsearch" => "9200",
                "clickhouse" => "8123",
                _ => "",
            },
            p => p,
        }
    }
    // The form writes the kind that an empty one means.
    fn service_type(c: &ConnectionConfig) -> &str {
        match value(c, "service_type") {
            "" => "service",
            kind => kind,
        }
    }
    // The form writes the switch and the port of a tunnel that is off too.
    fn ssh(c: &ConnectionConfig) -> Option<[&str; 3]> {
        (value(c, "ssh_enabled") == "true").then(|| {
            let port = value(c, "ssh_port");
            [
                value(c, "ssh_host"),
                if port.is_empty() { "22" } else { port },
                value(c, "ssh_user"),
            ]
        })
    }
    a.driver == b.driver
        && ssh(a) == ssh(b)
        && port(a) == port(b)
        && value(a, "host").eq_ignore_ascii_case(value(b, "host"))
        && service_type(a) == service_type(b)
        && [
            "database",
            "path",
            "user",
            "service",
            "service_name",
            "sid",
            "instance",
        ]
        .iter()
        .all(|k| value(a, k) == value(b, k))
}

#[cfg(test)]
mod identity_tests {
    use super::*;

    fn cfg(values: &[(&str, &str)]) -> ConnectionConfig {
        ConnectionConfig {
            id: "c".into(),
            name: "c".into(),
            driver: "postgres".into(),
            group: None,
            color: None,
            values: values
                .iter()
                .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
                .collect(),
            profile: None,
            save_secrets: true,
            agent_access: AgentAccess::None,
        }
    }

    #[test]
    fn a_tunnel_that_is_off_does_not_make_another_connection() {
        let read = cfg(&[("host", "db"), ("user", "u")]);
        let saved = cfg(&[
            ("host", "DB"),
            ("port", "5432"),
            ("user", "u"),
            ("ssh_enabled", "false"),
            ("ssh_port", "22"),
            ("ssh_auth", "password"),
        ]);
        assert!(same_connection(&read, &saved));

        let tunnel = |port: &str| {
            cfg(&[
                ("host", "db"),
                ("user", "u"),
                ("ssh_enabled", "true"),
                ("ssh_host", "jump"),
                ("ssh_port", port),
            ])
        };
        assert!(!same_connection(&read, &tunnel("22")));
        assert!(same_connection(&tunnel(""), &tunnel("22")));
        assert!(!same_connection(&tunnel("2222"), &tunnel("22")));
    }
}
