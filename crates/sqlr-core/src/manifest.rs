//! Static description of a driver: identity, capabilities and connection form.

use crate::schema::{Identity, ObjectKind, ObjectRef};

/// The shape of a driver's data and operations.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Family {
    /// Tables and SQL (the `RelationalConn` trait).
    Relational,
    /// Collections of documents (the `DocumentConn` trait).
    Document,
    /// Keys and typed values (the `KeyValueConn` trait).
    KeyValue,
}

/// The optional features a driver declares; the UI offers an action only when the driver declares it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Capabilities {
    /// Explicit transactions (manual commit mode).
    pub transactions: bool,
    /// Running statements can be cancelled on the server.
    pub server_cancel: bool,
    /// Result grids can be edited through a changeset.
    pub editable_results: bool,
    /// `EXPLAIN` plans.
    pub explain: bool,
    /// One statement can return several result sets.
    pub multi_resultset: bool,
    /// Queries return tabular results.
    pub tabular_query: bool,
    /// The driver has schemas between database and table.
    pub schemas: bool,
    /// Connections can go through an SSH tunnel.
    pub ssh: bool,
    /// Databases dump and restore through native tools (`pg_dump`, `mysqldump`, …).
    pub dump: bool,
}

/// The kind of input a connection form field takes.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub enum FieldType {
    /// A single-line text.
    Text,
    /// A port number.
    Port,
    /// A masked secret, kept in the credential vault.
    Password,
    /// A checkbox.
    Bool,
    /// A file path picked with a native dialog; `save` asks for a new file.
    File {
        /// With `save`, picks a new file rather than an existing one.
        save: bool,
        /// File extensions the dialog offers.
        extensions: Vec<String>,
    },
    /// One of `(value, label)`.
    Choice(Vec<(String, String)>),
    /// A non-negative whole number.
    Number,
}

/// One field of a driver's connection form.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct FieldSpec {
    /// Key under which the value is stored in the connection.
    pub key: String,
    /// Label shown next to the input.
    pub label: String,
    /// The kind of input.
    pub ty: FieldType,
    /// Value the field starts with.
    pub default: Option<String>,
    /// The form refuses to connect without a value.
    pub required: bool,
    /// The value is a secret: stored in the credential vault, never in `connections.toml`.
    pub secret: bool,
    /// Name of the form section that holds the field.
    pub group: String,
    /// Accept arbitrary non-secret session properties in this group.
    #[serde(default)]
    pub free_form: bool,
}

/// The description a driver publishes of itself: identity, family, capabilities, dialect and connection form.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct DriverManifest {
    /// Driver id (`postgres`).
    pub id: String,
    /// Display name.
    pub name: String,
    /// The driver's family.
    pub family: Family,
    /// The capabilities the driver declares.
    pub capabilities: Capabilities,
    /// The connection form fields.
    pub fields: Vec<FieldSpec>,
    /// Name of the dialect that quotes identifiers and generates SQL for the driver.
    pub dialect: String,
    /// URL schemes the connection form accepts in its URL box (`postgresql`, `mysql`, …).
    pub url_schemes: Vec<String>,
    /// Port the form starts with.
    pub default_port: Option<u16>,
    /// Object editing support; `None` hides object editors.
    pub editing: Option<ObjectEditing>,
}

/// What object editors may do with a driver's objects (spec §5.3): menu entries and
/// sub-tabs are shown only for the kinds listed.
#[derive(Clone, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct ObjectEditing {
    /// Kinds that can be created.
    pub create: Vec<ObjectKind>,
    /// Kinds that can be altered.
    pub alter: Vec<ObjectKind>,
    /// Kinds that can be dropped.
    pub drop: Vec<ObjectKind>,
    /// Kinds that can be renamed.
    pub rename: Vec<ObjectKind>,
    /// DDL runs inside a transaction (all or nothing).
    pub transactional_ddl: bool,
    /// Column type suggestions for the column editor.
    pub column_types: Vec<String>,
    /// Objects and columns take comments.
    pub comments: bool,
    /// A table's columns can be reordered (MySQL `AFTER`, a SQLite rebuild).
    pub column_order: bool,
    /// What the forms of indexes, foreign keys and triggers offer.
    #[serde(default)]
    pub forms: EditingForms,
}

impl ObjectEditing {
    /// Whether `object` can be renamed: its kind can, and it is no primary key that the
    /// server names itself (MySQL's index `PRIMARY`).
    pub fn renames(&self, object: &ObjectRef) -> bool {
        self.rename.contains(&object.kind)
            && (self.forms.primary_key_name
                || object.kind != ObjectKind::Index
                || object.name != "PRIMARY")
    }
}

/// The choices of the index, foreign key and trigger forms: only what the database has.
/// The default offers everything, for a driver that does not say.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct EditingForms {
    /// How the server can number a column.
    pub identities: Vec<Identity>,
    /// A column that gets a generated expression in the form is stored, not virtual.
    pub generated_stored: bool,
    /// A primary key keeps the name it is given; `false` when the server names it.
    pub primary_key_name: bool,
    /// Index methods to choose from (`btree`, `FULLTEXT`…); empty when there is no choice.
    pub index_methods: Vec<String>,
    /// An index can take only the first characters of a column.
    pub index_prefix: bool,
    /// Indexes take a `WHERE` condition.
    pub index_where: bool,
    /// Indexes take `INCLUDE` columns.
    pub index_include: bool,
    /// Foreign keys can be `DEFERRABLE`.
    pub deferrable: bool,
    /// `ON UPDATE` actions, as SQL; empty when foreign keys have none.
    pub on_update: Vec<String>,
    /// `ON DELETE` actions, as SQL.
    pub on_delete: Vec<String>,
    /// When a trigger fires (`BEFORE`, `AFTER`, `INSTEAD OF`).
    pub trigger_timings: Vec<String>,
    /// The events of a trigger.
    pub trigger_events: Vec<String>,
    /// A trigger fires on exactly one event.
    pub trigger_single_event: bool,
    /// Triggers can fire once per statement.
    pub trigger_per_statement: bool,
    /// Triggers take a `WHEN` condition.
    pub trigger_when: bool,
    /// An example of a trigger's action, shown in the empty field.
    pub trigger_action: String,
    /// Views take a comment, in a database whose objects do.
    pub view_comments: bool,
    /// Routines are written in one of several languages.
    pub routine_language: bool,
    /// The options of tables, views, routines and databases. `None` when the driver does not
    /// say which it has: the form then takes any name and value.
    pub options: Option<Vec<ObjectOption>>,
}

/// An option of an object (a table's engine, a function's volatility) and how its form
/// shows it.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct ObjectOption {
    /// The kinds that have it.
    pub kinds: Vec<ObjectKind>,
    /// Its key in the definition's options.
    pub key: String,
    /// The name shown for it.
    pub label: String,
    /// What it does, or an example of a value.
    pub hint: String,
    /// The values to choose from: `["true"]` is a switch, empty takes any text.
    pub values: Vec<String>,
    /// Set only while the object is created.
    pub create_only: bool,
}

impl ObjectOption {
    /// An option of `kinds` that can be changed at any time.
    pub fn new(kinds: &[ObjectKind], key: &str, label: &str, hint: &str, values: &[&str]) -> Self {
        Self {
            kinds: kinds.to_vec(),
            key: key.into(),
            label: label.into(),
            hint: hint.into(),
            values: values.iter().map(|v| v.to_string()).collect(),
            create_only: false,
        }
    }

    /// The same option, set only while the object is created.
    pub fn create_only(self) -> Self {
        Self {
            create_only: true,
            ..self
        }
    }
}

impl Default for EditingForms {
    fn default() -> Self {
        let list = |items: &[&str]| items.iter().map(|i| i.to_string()).collect::<Vec<_>>();
        let actions = list(&[
            "NO ACTION",
            "RESTRICT",
            "CASCADE",
            "SET NULL",
            "SET DEFAULT",
        ]);
        Self {
            identities: vec![
                Identity::Always,
                Identity::ByDefault,
                Identity::AutoIncrement,
            ],
            generated_stored: false,
            primary_key_name: true,
            index_methods: list(&["btree", "hash", "gin", "gist", "spgist", "brin"]),
            index_prefix: false,
            index_where: true,
            index_include: true,
            deferrable: true,
            on_update: actions.clone(),
            on_delete: actions,
            trigger_timings: list(&["BEFORE", "AFTER", "INSTEAD OF"]),
            trigger_events: list(&["INSERT", "UPDATE", "DELETE", "TRUNCATE"]),
            trigger_single_event: false,
            trigger_per_statement: true,
            trigger_when: true,
            trigger_action: "EXECUTE FUNCTION f()".into(),
            view_comments: true,
            routine_language: true,
            options: None,
        }
    }
}

impl DriverManifest {
    /// The query language the driver's editor tabs use.
    pub fn language(&self) -> crate::lang::QueryLanguage {
        crate::lang::QueryLanguage::for_dialect(&self.dialect)
    }
}
