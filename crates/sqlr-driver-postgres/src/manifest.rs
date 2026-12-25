//! Static manifest of the PostgreSQL driver.

use sqlr_core::{
    Capabilities, DriverManifest, Family, FieldSpec, FieldType, ObjectEditing, ObjectKind,
};

fn field(
    key: &str,
    label: &str,
    ty: FieldType,
    default: Option<&str>,
    required: bool,
) -> FieldSpec {
    FieldSpec {
        free_form: false,
        key: key.into(),
        label: label.into(),
        secret: ty == FieldType::Password,
        ty,
        default: default.map(String::from),
        required,
        group: "Main".into(),
    }
}

fn tls_field(key: &str, label: &str, ty: FieldType, default: Option<&str>) -> FieldSpec {
    FieldSpec {
        group: "TLS".into(),
        ..field(key, label, ty, default, false)
    }
}

fn pem_file(extensions: &[&str]) -> FieldType {
    FieldType::File {
        save: false,
        extensions: extensions.iter().map(|e| e.to_string()).collect(),
    }
}

fn base_manifest() -> DriverManifest {
    let ssl_modes = [
        ("disable", "Disable"),
        ("prefer", "Prefer"),
        ("require", "Require"),
        ("verify-ca", "Verify CA"),
        ("verify-full", "Verify full"),
    ]
    .iter()
    .map(|(v, l)| (v.to_string(), l.to_string()))
    .collect();
    DriverManifest {
        id: "postgres".into(),
        name: "PostgreSQL".into(),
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
            field("host", "Host", FieldType::Text, Some("localhost"), true),
            field("port", "Port", FieldType::Port, Some("5432"), true),
            field(
                "database",
                "Database",
                FieldType::Text,
                Some("postgres"),
                true,
            ),
            field(
                "show_all_databases",
                "Show all databases",
                FieldType::Bool,
                Some("false"),
                false,
            ),
            field("user", "User", FieldType::Text, Some("postgres"), true),
            field("password", "Password", FieldType::Password, None, false),
            tls_field(
                "ssl_mode",
                "SSL mode",
                FieldType::Choice(ssl_modes),
                Some("prefer"),
            ),
            tls_field(
                "ssl_root_cert",
                "Root certificate",
                pem_file(&["pem", "crt", "cer"]),
                None,
            ),
            tls_field(
                "ssl_cert",
                "Client certificate",
                pem_file(&["pem", "crt", "cer"]),
                None,
            ),
            tls_field("ssl_key", "Client key", pem_file(&["pem", "key"]), None),
        ],
        dialect: "postgres".into(),
        url_schemes: vec!["postgresql".into(), "postgres".into()],
        default_port: Some(5432),
        editing: Some(editing()),
    }
}

fn editing() -> ObjectEditing {
    use ObjectKind::*;
    let creatable = vec![
        Database,
        Schema,
        Table,
        View,
        MaterializedView,
        Index,
        Sequence,
        Function,
        Procedure,
        Trigger,
    ];
    ObjectEditing {
        alter: vec![Table, View, MaterializedView, Function, Procedure, Sequence],
        drop: creatable.clone(),
        rename: creatable.clone(),
        create: creatable,
        transactional_ddl: true,
        column_types: [
            "integer",
            "bigint",
            "smallint",
            "numeric",
            "real",
            "double precision",
            "boolean",
            "text",
            "character varying(255)",
            "character(1)",
            "date",
            "time",
            "timestamp",
            "timestamp with time zone",
            "interval",
            "uuid",
            "json",
            "jsonb",
            "bytea",
            "xml",
            "inet",
            "cidr",
            "macaddr",
            "money",
            "bit(8)",
            "point",
            "tsvector",
            "int4range",
            "tstzrange",
            "integer[]",
            "text[]",
        ]
        .iter()
        .map(|t| t.to_string())
        .collect(),
        comments: true,
        column_order: false,
        // PostgreSQL has everything the forms offer.
        forms: sqlr_core::EditingForms {
            identities: vec![sqlr_core::Identity::Always, sqlr_core::Identity::ByDefault],
            // Every version has stored columns, only 18 and later virtual ones.
            generated_stored: true,
            options: Some(options()),
            ..Default::default()
        },
    }
}

/// The options [`crate::ddl_gen`] writes.
fn options() -> Vec<sqlr_core::ObjectOption> {
    use ObjectKind::*;
    use sqlr_core::ObjectOption as O;
    let routine = [Function, Procedure];
    vec![
        O::new(
            &[Table],
            "unlogged",
            "Unlogged",
            "Faster writes, but the table is emptied after a crash",
            &["true"],
        ),
        O::new(
            &[Table],
            "partition_by",
            "Partition by",
            "RANGE (created_at)",
            &[],
        )
        .create_only(),
        O::new(
            &[Table, MaterializedView],
            "with",
            "Storage parameters",
            "fillfactor = 70",
            &[],
        ),
        O::new(
            &[View],
            "with",
            "View options",
            "security_barrier = true",
            &[],
        ),
        O::new(
            &[Table, MaterializedView],
            "tablespace",
            "Tablespace",
            "pg_default",
            &[],
        ),
        O::new(
            &[Function],
            "volatility",
            "Volatility",
            "What the planner may assume: IMMUTABLE and STABLE functions are called less often",
            &["VOLATILE", "STABLE", "IMMUTABLE"],
        ),
        O::new(
            &[Function],
            "strict",
            "Strict",
            "Returns NULL without running when an argument is NULL",
            &["true"],
        ),
        O::new(
            &routine,
            "security",
            "Runs as",
            "INVOKER: with the caller's rights. DEFINER: with its owner's",
            &["INVOKER", "DEFINER"],
        ),
        O::new(
            &[Function],
            "parallel",
            "Parallel",
            "Whether it may run in parallel workers",
            &["UNSAFE", "RESTRICTED", "SAFE"],
        ),
        O::new(&[Database], "owner", "Owner", "the current role", &[]),
        O::new(&[Database], "encoding", "Encoding", "UTF8", &[]).create_only(),
        O::new(&[Database], "comment", "Comment", "no comment", &[]).create_only(),
    ]
}

pub(crate) fn manifest() -> DriverManifest {
    let mut m = base_manifest();
    m.fields
        .extend(sqlr_core::driver_property_fields("postgres"));
    m
}
