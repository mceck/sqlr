//! Static manifest of the SQLite driver: a file instead of host and port, no secrets.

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
        ty,
        default: default.map(String::from),
        required,
        secret: false,
        group: "Main".into(),
    }
}

fn base_manifest() -> DriverManifest {
    DriverManifest {
        id: "sqlite".into(),
        name: "SQLite".into(),
        family: Family::Relational,
        capabilities: Capabilities {
            explain: true,
            transactions: true,
            server_cancel: true,
            editable_results: true,
            schemas: true,
            dump: true,
            ..Default::default()
        },
        fields: vec![
            field(
                "path",
                "Database file",
                FieldType::File {
                    save: false,
                    extensions: vec!["db".into(), "sqlite".into(), "sqlite3".into()],
                },
                None,
                true,
            ),
            field(
                "read_only",
                "Read-only",
                FieldType::Bool,
                Some("false"),
                false,
            ),
            field(
                "create_if_missing",
                "Create if missing",
                FieldType::Bool,
                Some("true"),
                false,
            ),
        ],
        dialect: "sqlite".into(),
        url_schemes: vec!["sqlite".into(), "sqlite3".into(), "file".into()],
        default_port: None,
        editing: Some(editing()),
    }
}

/// Tables, views, indexes and triggers; no comments. Table changes `ALTER TABLE` cannot
/// make rebuild the table.
fn editing() -> ObjectEditing {
    use ObjectKind::*;
    let creatable = vec![Table, View, Index, Trigger];
    ObjectEditing {
        alter: vec![Table, View],
        drop: creatable.clone(),
        rename: vec![Table],
        create: creatable,
        transactional_ddl: true,
        // The storage classes, then the names people use: SQLite takes any.
        column_types: [
            "INTEGER",
            "REAL",
            "TEXT",
            "BLOB",
            "NUMERIC",
            "ANY",
            "BOOLEAN",
            "DATE",
            "DATETIME",
            "DECIMAL(10,2)",
            "VARCHAR(255)",
            "JSON",
        ]
        .iter()
        .map(|t| t.to_string())
        .collect(),
        comments: false,
        column_order: true,
        forms: forms(),
    }
}

/// The options of the index, foreign key and trigger forms.
fn forms() -> sqlr_core::EditingForms {
    let list = |items: &[&str]| items.iter().map(|i| i.to_string()).collect::<Vec<_>>();
    sqlr_core::EditingForms {
        identities: vec![sqlr_core::Identity::AutoIncrement],
        index_methods: Vec::new(),
        index_include: false,
        trigger_events: list(&["INSERT", "UPDATE", "DELETE"]),
        trigger_single_event: true,
        trigger_per_statement: false,
        trigger_action: "UPDATE orders SET total = 0 WHERE id = NEW.id;".into(),
        options: Some(vec![
            sqlr_core::ObjectOption::new(
                &[ObjectKind::Table],
                "strict",
                "Strict",
                "Refuses a value of another type than its column's",
                &["true"],
            ),
            sqlr_core::ObjectOption::new(
                &[ObjectKind::Table],
                "without_rowid",
                "Without rowid",
                "Stores the rows in the primary key; the table needs one",
                &["true"],
            ),
        ]),
        ..Default::default()
    }
}

pub(crate) fn manifest() -> DriverManifest {
    let mut m = base_manifest();
    m.fields.extend(sqlr_core::driver_property_fields("sqlite"));
    m
}
