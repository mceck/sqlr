//! Static manifest of the MySQL/MariaDB driver.

use sqlr_core::{
    Capabilities, DriverManifest, Family, FieldSpec, FieldType, ObjectEditing, ObjectKind,
};

/// `ssl_mode` values, as in the `mysql` client's `--ssl-mode`.
pub(crate) const SSL_MODES: [(&str, &str); 5] = [
    ("disabled", "Disabled"),
    ("preferred", "Preferred"),
    ("required", "Required"),
    ("verify_ca", "Verify CA"),
    ("verify_identity", "Verify identity"),
];

fn field(
    key: &str,
    label: &str,
    ty: FieldType,
    default: Option<&str>,
    required: bool,
    group: &str,
) -> FieldSpec {
    FieldSpec {
        free_form: false,
        key: key.into(),
        label: label.into(),
        secret: ty == FieldType::Password,
        ty,
        default: default.map(String::from),
        required,
        group: group.into(),
    }
}

fn pem_file() -> FieldType {
    FieldType::File {
        save: false,
        extensions: vec!["pem".into(), "crt".into(), "key".into()],
    }
}

fn base_manifest() -> DriverManifest {
    let main = "Main";
    let tls = "TLS";
    DriverManifest {
        id: "mysql".into(),
        name: "MySQL / MariaDB".into(),
        family: Family::Relational,
        capabilities: Capabilities {
            explain: true,
            transactions: true,
            server_cancel: true,
            editable_results: true,
            schemas: true,
            ssh: true,
            dump: true,
            ..Default::default()
        },
        fields: vec![
            field(
                "host",
                "Host",
                FieldType::Text,
                Some("localhost"),
                true,
                main,
            ),
            field("port", "Port", FieldType::Port, Some("3306"), true, main),
            field("database", "Database", FieldType::Text, None, false, main),
            field("user", "User", FieldType::Text, Some("root"), true, main),
            field(
                "password",
                "Password",
                FieldType::Password,
                None,
                false,
                main,
            ),
            field(
                "show_all_databases",
                "Show all databases",
                FieldType::Bool,
                Some("false"),
                false,
                main,
            ),
            field(
                "ssl_mode",
                "SSL mode",
                FieldType::Choice(
                    SSL_MODES
                        .iter()
                        .map(|(v, l)| (v.to_string(), l.to_string()))
                        .collect(),
                ),
                Some("preferred"),
                false,
                tls,
            ),
            field("ssl_ca", "CA certificate", pem_file(), None, false, tls),
            field(
                "ssl_cert",
                "Client certificate",
                pem_file(),
                None,
                false,
                tls,
            ),
            field("ssl_key", "Client key", pem_file(), None, false, tls),
        ],
        dialect: "mysql".into(),
        url_schemes: vec!["mysql".into(), "mariadb".into()],
        default_port: Some(3306),
        editing: Some(editing()),
    }
}

/// MySQL databases are the schema level: they are created and dropped as
/// [`ObjectKind::Database`]. DDL is not transactional.
fn editing() -> ObjectEditing {
    use ObjectKind::*;
    let creatable = vec![Database, Table, View, Index, Function, Procedure, Trigger];
    // Only MariaDB shows sequences. It cannot be told from MySQL before connecting, so none
    // is created here: see [`mariadb_editing`].
    let mut drop = creatable.clone();
    drop.extend([Sequence, Event]);
    ObjectEditing {
        alter: vec![Database, Table, View, Function, Procedure],
        drop,
        rename: vec![Table, View, Index, Sequence],
        create: creatable,
        transactional_ddl: false,
        column_types: [
            "int",
            "int unsigned",
            "bigint",
            "bigint unsigned",
            "mediumint",
            "smallint",
            "tinyint",
            "tinyint(1)",
            "bit(1)",
            "decimal(10,2)",
            "double",
            "float",
            "varchar(255)",
            "char(1)",
            "tinytext",
            "text",
            "mediumtext",
            "longtext",
            "date",
            "datetime",
            "timestamp",
            "time",
            "year",
            "json",
            "tinyblob",
            "blob",
            "mediumblob",
            "longblob",
            "binary(16)",
            "varbinary(255)",
            "enum('a','b')",
            "set('a','b')",
            "geometry",
            "point",
        ]
        .iter()
        .map(|t| t.to_string())
        .collect(),
        comments: true,
        column_order: true,
        forms: forms(),
    }
}

/// What a MariaDB server adds: sequences.
pub(crate) fn mariadb_editing() -> ObjectEditing {
    let mut editing = editing();
    editing.create.push(ObjectKind::Sequence);
    editing.alter.push(ObjectKind::Sequence);
    editing
}

/// The options of the index, foreign key and trigger forms.
fn forms() -> sqlr_core::EditingForms {
    let list = |items: &[&str]| items.iter().map(|i| i.to_string()).collect::<Vec<_>>();
    sqlr_core::EditingForms {
        identities: vec![sqlr_core::Identity::AutoIncrement],
        generated_stored: false,
        // The server calls it PRIMARY, whatever the statement says.
        primary_key_name: false,
        index_methods: list(&["BTREE", "HASH", "FULLTEXT", "SPATIAL"]),
        index_prefix: true,
        index_where: false,
        index_include: false,
        deferrable: false,
        // InnoDB refuses SET DEFAULT.
        on_update: list(&["NO ACTION", "RESTRICT", "CASCADE", "SET NULL"]),
        on_delete: list(&["NO ACTION", "RESTRICT", "CASCADE", "SET NULL"]),
        trigger_timings: list(&["BEFORE", "AFTER"]),
        trigger_events: list(&["INSERT", "UPDATE", "DELETE"]),
        trigger_single_event: true,
        trigger_per_statement: false,
        trigger_when: false,
        trigger_action: "SET NEW.updated_at = NOW()".into(),
        view_comments: false,
        routine_language: false,
        options: Some(options()),
    }
}

/// The options [`crate::ddl_gen`] writes.
fn options() -> Vec<sqlr_core::ObjectOption> {
    use ObjectKind::*;
    use sqlr_core::ObjectOption as O;
    let routine = [Function, Procedure];
    vec![
        O::new(&[Table], "engine", "Engine", "InnoDB", &[]),
        O::new(
            &[Table, Database],
            "charset",
            "Character set",
            "utf8mb4",
            &[],
        ),
        O::new(
            &[Table, Database],
            "collation",
            "Collation",
            "utf8mb4_unicode_ci",
            &[],
        ),
        O::new(
            &[View],
            "check_option",
            "Check option",
            "Refuses a row written through the view that the view would not show",
            &["CASCADED", "LOCAL"],
        ),
        O::new(
            &routine,
            "deterministic",
            "Deterministic",
            "The same arguments always give the same result",
            &["true"],
        ),
        O::new(
            &routine,
            "data_access",
            "Data access",
            "What its body does with data",
            &[
                "CONTAINS SQL",
                "NO SQL",
                "READS SQL DATA",
                "MODIFIES SQL DATA",
            ],
        ),
        O::new(
            &[View, Function, Procedure],
            "security",
            "Runs as",
            "INVOKER: with the caller's rights. DEFINER: with those of who defined it",
            &["DEFINER", "INVOKER"],
        ),
        O::new(
            &[View, Function, Procedure],
            "definer",
            "Definer",
            "you, as user@host",
            &[],
        ),
        O::new(&routine, "comment", "Comment", "no comment", &[]),
    ]
}

pub(crate) fn manifest() -> DriverManifest {
    let mut m = base_manifest();
    m.fields.extend(sqlr_core::driver_property_fields("mysql"));
    m
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn manifest_fields_and_groups() {
        let m = manifest();
        assert_eq!((m.id.as_str(), m.dialect.as_str()), ("mysql", "mysql"));
        let keys: Vec<&str> = m.fields.iter().map(|f| f.key.as_str()).collect();
        assert_eq!(
            keys,
            [
                "host",
                "port",
                "database",
                "user",
                "password",
                "show_all_databases",
                "ssl_mode",
                "ssl_ca",
                "ssl_cert",
                "ssl_key",
                "property.sql_mode",
                "property.time_zone",
                "property.wait_timeout"
            ]
        );
        let password = &m.fields[4];
        assert!(password.secret && !password.required);
        assert!(!m.fields[2].required, "database is optional");
        assert!(m.fields[6..10].iter().all(|f| f.group == "TLS"));
        assert!(m.fields[10..].iter().all(|f| f.group == "Properties"));
        assert!(m.capabilities.transactions && m.capabilities.editable_results);
        assert_eq!(m.default_port, Some(3306));
    }
}
