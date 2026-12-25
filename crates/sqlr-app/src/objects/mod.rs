//! Object editors in the app: object tabs, the explorer's object
//! actions (open, New ▸, Generate SQL ▸, Copy DDL, rename, truncate, drop), the create,
//! drop and preview dialogs, and the confirmations the connection profile asks for.

mod blocked_database;
pub(crate) mod create;
pub(crate) mod menus;
pub(crate) mod tab;

pub use tab::{ObjectTab, ObjectTabError};

use egui::Id;
use sqlr_core::{
    CatalogNeed, Node, NodeKind, NodePath, ObjectEditing, ObjectKind, ObjectRef, RelationKind,
    SchemaChange, SqlSyntax, SqlTemplate, script,
};
use sqlr_engine::{ApplyOptions, JobId, JobOutcome, LoadState, SessionKey};
use sqlr_ui::ToastKind;
use sqlr_ui::theme::{self, Spacing};
use sqlr_ui::{ObjectEditorAction, TreeAction, kind_label, sql_view, template_label};

use crate::admin::tab_actions_blocked;
use crate::app::{SqlrApp, tab_mut};
use crate::closed_tabs::ClosedTab;
use crate::confirm::{ConfirmSpec, confirm_modal, confirmation, prompt_lines, with_rebuild};
use blocked_database::{DatabaseDrop, DatabaseDropDialog};
use create::CreateDialog;

/// Where an apply's outcome goes.
#[derive(Clone, Debug)]
pub(crate) enum AfterApply {
    /// The object tab with this key follows it.
    Tab(u64),
    /// An action of the explorer's menu.
    Explorer(Box<Changed>),
    /// A database drop retains its target so a failure can show its server sessions.
    DropDatabase { database: String, what: String },
    /// The users and roles tab with this key follows it.
    Admin(u64),
    /// The object tab with this key follows it as a change of the object's grants.
    Grants(u64),
}

/// An object changed from the explorer's menu.
#[derive(Clone, Debug)]
pub(crate) struct Changed {
    /// What is said once it succeeded.
    done: String,
    /// Open tabs and the selection follow a rename.
    renamed: Option<Renamed>,
}

#[derive(Clone, Debug)]
pub(crate) struct Renamed {
    conn: String,
    object: ObjectRef,
    node: Node,
    to: String,
}

/// An explorer action waiting for its job.
enum ExplorerJob {
    /// Open the template in a new editor tab.
    Generate {
        conn: String,
        template: SqlTemplate,
        title: String,
        database: Option<String>,
    },
    CopyDdl {
        conn: String,
    },
    /// The drop or truncate that was confirmed: a failure asks again.
    Destroyed(Box<DestructiveDialog>),
    Changed(Box<Changed>),
    DropDatabase(DatabaseDrop),
}

/// DDL waiting for the profile's confirmation.
struct ConfirmDdl {
    conn: String,
    prompt: String,
    lines: Vec<String>,
    statements: Vec<String>,
    options: ApplyOptions,
    then: AfterApply,
}

/// Drop or truncate: always asked first, with the statements shown.
#[derive(Clone)]
struct DestructiveDialog {
    conn: String,
    object: ObjectRef,
    /// The dialog's title ("Drop table orders").
    heading: String,
    /// What it does, in its body.
    title: String,
    statements: Vec<String>,
    /// The statements with `CASCADE`, when the dialect has it, and whether it is checked.
    cascade: Option<(Vec<String>, bool)>,
    options: ApplyOptions,
    done: String,
    cascade_label: &'static str,
    /// The confirming button's label.
    verb: &'static str,
    drop_database: Option<String>,
    /// Why the last try failed: the question comes back with it.
    error: Option<String>,
}

/// The texts of a drop or truncate confirmation.
struct Destructive {
    heading: String,
    title: String,
    cascade_label: &'static str,
    done: String,
    verb: &'static str,
}

#[derive(Default)]
pub(crate) struct ObjectsUi {
    create: Option<CreateDialog>,
    destructive: Option<DestructiveDialog>,
    confirm: Option<ConfirmDdl>,
    /// The object tab whose pending DDL is previewed, and the statements.
    preview: Option<(u64, Result<Vec<String>, ObjectTabError>)>,
    jobs: Vec<(JobId, ExplorerJob)>,
    blocked_database: Option<DatabaseDropDialog>,
    /// An object or users tab whose pending edits would be lost, and what then happens.
    pub(crate) discard: Option<(u64, Discard)>,
}

/// What discarding a tab's pending edits is for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Discard {
    Refresh,
    Close,
    /// An object tab's Data page is to be read again, dropping its row edits.
    Data,
    /// An action of the users and roles tab.
    Users(crate::admin::UsersDiscard),
    /// A sort or filter on the server replaces a Result that has pending edits.
    ServerRerun {
        q: sqlr_engine::QueryId,
        order: Option<Vec<(usize, bool)>>,
        filter: Option<String>,
    },
    /// An editor tab's result is to run again (Refresh), dropping its changeset.
    Rerun(sqlr_engine::QueryId),
    /// The tab is to run its statement, or its whole script: the new results replace the
    /// ones holding edits.
    Run {
        script: bool,
    },
    /// The session is to become read-only, which leaves nothing to edit.
    ReadOnly(sqlr_engine::SessionKey),
    /// The app is to close.
    Quit,
}

/// "1 pending change", "2 pending changes".
fn changes(n: usize) -> String {
    format!("{n} pending {}", if n == 1 { "change" } else { "changes" })
}

impl SqlrApp {
    /// What the tabs of `conn` hold and have not applied: "2 pending changes of orders".
    pub(crate) fn pending_of_connection(&mut self, conn: &str) -> Option<String> {
        let (mut pending, mut holders) = (0, Vec::new());
        for (_, tab) in self.dock.iter_all_tabs_mut() {
            if tab.conn.as_deref() != Some(conn) {
                continue;
            }
            let n = tab.unapplied();
            if n > 0 {
                pending += n;
                holders.push(tab.title.clone());
            }
        }
        (pending > 0).then(|| format!("{} of {}", changes(pending), names(&holders)))
    }
}

/// The first three of `titles`, and how many more there are.
fn names(titles: &[String]) -> String {
    const SHOWN: usize = 3;
    match titles.len().checked_sub(SHOWN) {
        Some(more) if more > 0 => format!("{} and {more} more", titles[..SHOWN].join(", ")),
        _ => titles.join(", "),
    }
}

/// `path` without its last segment.
fn parent(path: &NodePath) -> NodePath {
    let s = path.segments();
    NodePath(s[..s.len().saturating_sub(1)].to_vec())
}

impl SqlrApp {
    /// The driver's object editing support for `conn`.
    pub(crate) fn editing_for(&self, conn: &str) -> Option<ObjectEditing> {
        let cfg = self.connection(conn)?;
        self.engine.object_editing(conn, &cfg.driver)
    }

    /// Object editing support of every saved connection whose driver has it.
    pub(crate) fn editing_by_conn(&self) -> std::collections::HashMap<String, ObjectEditing> {
        self.connections
            .iter()
            .filter_map(|c| Some((c.id.clone(), self.engine.object_editing(&c.id, &c.driver)?)))
            .collect()
    }

    fn syntax_of(&self, conn: &str) -> std::sync::Arc<SqlSyntax> {
        self.dialects
            .get(conn)
            .map_or_else(SqlSyntax::ansi, |d| d.syntax())
    }

    /// The object tab with `key`.
    fn object_tab(&mut self, key: u64) -> Option<&mut ObjectTab> {
        tab_mut(&mut self.dock, key).and_then(|t| t.object.as_deref_mut())
    }

    /// The kind of the explorer node at `path`, from the loaded tree.
    fn node_kind_at(&self, conn: &str, path: &NodePath) -> Option<NodeKind> {
        match self.engine.children(conn, &parent(path))? {
            LoadState::Ready(nodes) => nodes.iter().find(|n| n.path == *path).map(|n| n.kind),
            _ => None,
        }
    }

    /// The schema a node is in (its nearest schema node), and the table it belongs to (a
    /// table node, or its "indexes"/"triggers" folder).
    pub(crate) fn location(
        &self,
        conn: &str,
        node: Option<&Node>,
    ) -> (Option<String>, Option<String>) {
        let Some(node) = node else {
            let schema = self
                .dialects
                .get(conn)
                .and_then(|d| d.default_schemas().into_iter().next());
            return (schema, None);
        };
        let segments = node.path.segments();
        let mut schema = None;
        for k in (1..=segments.len()).rev() {
            let path = NodePath(segments[..k].to_vec());
            let kind = if path == node.path {
                Some(node.kind)
            } else {
                self.node_kind_at(conn, &path)
            };
            if kind == Some(NodeKind::Schema) {
                schema = Some(segments[k - 1].clone());
                break;
            }
        }
        if schema.is_none() {
            schema = self
                .dialects
                .get(conn)
                .and_then(|d| d.default_schemas().into_iter().next());
        }
        let table = match node.kind {
            NodeKind::Table => Some(node.name.clone()),
            NodeKind::Folder if segments.len() >= 2 => {
                let up = parent(&node.path);
                (self.node_kind_at(conn, &up) == Some(NodeKind::Table))
                    .then(|| segments[segments.len() - 2].clone())
            }
            _ => None,
        };
        (schema, table)
    }

    /// The table names of `schema` in the connection's catalog (asked for when missing), or
    /// why there is none to choose.
    fn catalog_tables(&self, conn: &str, schema: Option<&str>) -> Result<Vec<String>, String> {
        let Some(schema) = schema else {
            return Err("No tables here".into());
        };
        let catalog = self.engine.catalog(conn);
        match catalog.as_ref().and_then(|c| c.schema.get(schema)) {
            Some(LoadState::Ready(c)) => {
                let tables: Vec<String> = c
                    .relations
                    .iter()
                    .filter(|r| r.kind == RelationKind::Table)
                    .map(|r| r.name.clone())
                    .collect();
                if tables.is_empty() {
                    return Err(format!("No tables in {schema}"));
                }
                Ok(tables)
            }
            Some(LoadState::Failed(e)) => {
                Err(format!("The tables could not be read: {}", e.message))
            }
            Some(LoadState::Loading) => Err("Loading tables…".into()),
            None => {
                self.engine
                    .load_catalog(conn, CatalogNeed::Schema(schema.to_string()));
                Err("Loading tables…".into())
            }
        }
    }

    /// Handles the explorer's object actions.
    pub(crate) fn object_tree_action(&mut self, action: TreeAction) {
        match action {
            TreeAction::OpenObject { conn, node } => self.open_object(&conn, &node),
            TreeAction::NewObject { conn, node, kind } => self.new_object(&conn, node, kind),
            TreeAction::DropObject { conn, node } => self.drop_object(&conn, &node),
            TreeAction::Truncate { conn, node } => self.truncate(&conn, &node),
            TreeAction::RefreshView { conn, node } => self.refresh_view(&conn, &node),
            TreeAction::RenameObject { conn, node, to } => self.rename_object(&conn, &node, &to),
            TreeAction::GenerateSql {
                conn,
                node,
                template,
            } => {
                if let Some(object) = self.node_object(&conn, &node) {
                    let title = format!("{} {}", template_label(template), node.name);
                    let database = object.database.clone();
                    let id = self.engine.load_object(&conn, object);
                    self.objects.jobs.push((
                        id,
                        ExplorerJob::Generate {
                            conn,
                            template,
                            title,
                            database,
                        },
                    ));
                }
            }
            TreeAction::CopyDdl { conn, node } => {
                if let Some(object) = self.node_object(&conn, &node) {
                    let id = self.engine.load_object(&conn, object);
                    self.objects.jobs.push((id, ExplorerJob::CopyDdl { conn }));
                }
            }
            _ => {}
        }
    }

    /// The object `node` stands for, or a notice.
    fn node_object(&mut self, conn: &str, node: &Node) -> Option<ObjectRef> {
        let object = self.engine.object_ref(conn, node);
        if object.is_none() {
            self.notify(format!("{} is not an object sqlr can edit", node.name));
        }
        object
    }

    /// Opens (or focuses) the object editor of `node`.
    pub(crate) fn open_object(&mut self, conn: &str, node: &Node) {
        let Some(object) = self.node_object(conn, node) else {
            return;
        };
        let Some(editing) = self.editing_for(conn) else {
            return;
        };
        if self.wake_restored(|t| {
            matches!(t, ClosedTab::Object { conn: c, object: o, .. } if c == conn && *o == object)
        }) {
            return;
        }
        if let Some(path) = self.dock.find_tab_from(|t| {
            t.object
                .as_ref()
                .is_some_and(|o| o.conn == conn && o.object == object)
        }) {
            self.focus_path(path);
            return;
        }
        let tab = ObjectTab::open(
            &self.engine,
            conn,
            object,
            editing,
            vec![parent(&node.path)],
        );
        self.push_object_tab(conn, tab);
    }

    /// Opens (or focuses) the object editor of `object` on `page`: a closed tab reopened.
    pub(crate) fn reopen_object(
        &mut self,
        conn: &str,
        object: ObjectRef,
        refresh: Vec<NodePath>,
        page: Option<sqlr_ui::ObjectSubTab>,
    ) {
        if self.wake_restored(|t| {
            matches!(t, ClosedTab::Object { conn: c, object: o, .. } if c == conn && *o == object)
        }) {
            return;
        }
        if let Some(path) = self.dock.find_tab_from(|t| {
            t.object
                .as_ref()
                .is_some_and(|o| o.conn == conn && o.object == object)
        }) {
            if let Some(page) = page
                && let Ok(leaf) = self.dock.leaf_mut(path.node_path())
                && let Some(open) = leaf
                    .tabs
                    .get_mut(path.tab.0)
                    .and_then(|t| t.object.as_mut())
            {
                open.open_on(page);
            }
            self.focus_path(path);
            return;
        }
        let Some(editing) = self.editing_for(conn) else {
            return;
        };
        let mut tab = ObjectTab::open(&self.engine, conn, object, editing, refresh);
        if let Some(page) = page {
            tab.open_on(page);
        }
        self.push_object_tab(conn, tab);
    }

    fn push_object_tab(&mut self, conn: &str, object: ObjectTab) {
        let key = self.new_tab(Some(object.title()), Some(conn.to_string()), "");
        if let Some(tab) = tab_mut(&mut self.dock, key) {
            tab.database = object.database();
            tab.object = Some(Box::new(object));
        }
    }

    pub(crate) fn new_object(&mut self, conn: &str, node: Option<Node>, kind: ObjectKind) {
        if kind == ObjectKind::Role {
            self.notify_as(
                ToastKind::Info,
                "Roles are created in the administration panel",
            );
            return;
        }
        let Some(cfg) = self.connection(conn).cloned() else {
            return;
        };
        let dialect = self
            .engine
            .manifest(&cfg.driver)
            .map(|m| m.dialect)
            .unwrap_or_default();
        let (schema, table) = match kind {
            // Databases and schemas are not inside a schema.
            ObjectKind::Database | ObjectKind::Schema => (None, None),
            _ => self.location(conn, node.as_ref()),
        };
        let database = node
            .as_ref()
            .and_then(|n| self.engine.database_for_path(conn, &n.path));
        let tables = if matches!(kind, ObjectKind::Index | ObjectKind::Trigger) {
            self.catalog_tables(conn, schema.as_deref())
                .unwrap_or_default()
        } else {
            Vec::new()
        };
        // A new database is a sibling of the one its menu was opened on.
        let refresh = vec![match node {
            Some(node) if kind != ObjectKind::Database => node.path,
            _ => NodePath::root(),
        }];
        self.objects.create = Some(CreateDialog::new(
            conn, kind, schema, database, table, tables, refresh, &dialect,
        ));
    }

    fn drop_object(&mut self, conn: &str, node: &Node) {
        let Some(object) = self.node_object(conn, node) else {
            return;
        };
        let what = kind_label(object.kind).to_lowercase();
        let change = |cascade| SchemaChange::Drop {
            object: object.clone(),
            cascade,
        };
        let dialog = Destructive {
            heading: format!("Drop {what} {}", node.name),
            title: match object.kind {
                ObjectKind::Table | ObjectKind::MaterializedView => {
                    format!("The {what} and its rows are deleted.")
                }
                ObjectKind::Database => "The database and all it holds are deleted.".into(),
                _ => format!("The {what} is deleted."),
            },
            cascade_label: "Cascade: also drop the objects that depend on it",
            done: format!("Dropped {what} {}", node.name),
            verb: "Drop",
        };
        self.ask_destructive(conn, node, &object, change, dialog);
    }

    fn truncate(&mut self, conn: &str, node: &Node) {
        let Some(object) = self.node_object(conn, node) else {
            return;
        };
        let table = object.table_ref();
        let change = |cascade| SchemaChange::Truncate {
            table: table.clone(),
            cascade,
        };
        let dialog = Destructive {
            heading: format!("Truncate {}", node.name),
            title: format!("Delete every row of {}?", node.name),
            cascade_label: "Cascade: also empty the tables that reference it",
            done: format!("Truncated {}", node.name),
            verb: "Truncate",
        };
        self.ask_destructive(conn, node, &object, change, dialog);
    }

    /// Opens the confirmation of a drop or truncate: the dialect's statements, and a
    /// CASCADE checkbox when its statements with `cascade` differ.
    fn ask_destructive(
        &mut self,
        conn: &str,
        node: &Node,
        object: &ObjectRef,
        change: impl Fn(bool) -> SchemaChange,
        dialog: Destructive,
    ) {
        let plain = match self.engine.preview_ddl(conn, &[change(false)]) {
            Ok(s) => s,
            Err(e) => {
                self.notify(e.message);
                return;
            }
        };
        let cascade = self
            .engine
            .preview_ddl(conn, &[change(true)])
            .ok()
            .filter(|c| *c != plain)
            .map(|c| (c, false));
        self.objects.destructive = Some(DestructiveDialog {
            conn: conn.to_string(),
            object: object.clone(),
            heading: dialog.heading,
            title: dialog.title,
            statements: plain,
            cascade,
            cascade_label: dialog.cascade_label,
            options: self.explorer_options(conn, object, node),
            done: dialog.done,
            verb: dialog.verb,
            drop_database: (dialog.verb == "Drop" && object.kind == ObjectKind::Database)
                .then(|| object.name.clone()),
            error: None,
        });
    }

    fn rename_object(&mut self, conn: &str, node: &Node, to: &str) {
        let Some(object) = self.node_object(conn, node) else {
            return;
        };
        let change = SchemaChange::Rename {
            object: object.clone(),
            to: to.to_string(),
        };
        let changed = Changed {
            done: format!("Renamed {} to {to}", node.name),
            renamed: Some(Renamed {
                conn: conn.to_string(),
                object: object.clone(),
                node: node.clone(),
                to: to.to_string(),
            }),
        };
        self.change_object(conn, node, &object, change, changed);
    }

    /// Runs the query of the materialized view `node` again.
    fn refresh_view(&mut self, conn: &str, node: &Node) {
        let Some(object) = self.node_object(conn, node) else {
            return;
        };
        let change = SchemaChange::RefreshView {
            view: object.table_ref(),
        };
        let changed = Changed {
            done: format!("Refreshed {}", node.name),
            renamed: None,
        };
        self.change_object(conn, node, &object, change, changed);
    }

    /// Applies `change` to the object of `node` as an explorer action.
    fn change_object(
        &mut self,
        conn: &str,
        node: &Node,
        object: &ObjectRef,
        change: SchemaChange,
        changed: Changed,
    ) {
        match self.engine.preview_ddl(conn, &[change]) {
            Ok(statements) => {
                let options = self.explorer_options(conn, object, node);
                let then = AfterApply::Explorer(Box::new(changed));
                self.request_ddl(conn, statements, options, then);
            }
            Err(e) => self.notify(e.message),
        }
    }

    /// How an explorer action on `node` applies: the driver's transaction support, the
    /// object's database, and a reload of the node's parent.
    fn explorer_options(&self, conn: &str, object: &ObjectRef, node: &Node) -> ApplyOptions {
        ApplyOptions {
            transactional: self.editing_for(conn).is_some_and(|e| e.transactional_ddl),
            database: object.database.clone(),
            refresh: vec![parent(&node.path)],
            masking: None,
        }
    }

    /// Applies `statements` after the profile's confirmation, when it asks for one (a
    /// `REVOKE` or `DROP ROLE` is destructive). The confirmation lists the statements as
    /// the user may see them: passwords masked.
    pub(crate) fn request_ddl(
        &mut self,
        conn: &str,
        statements: Vec<String>,
        options: ApplyOptions,
        then: AfterApply,
    ) {
        if let AfterApply::Tab(key) | AfterApply::Admin(key) | AfterApply::Grants(key) = then
            && let Some(why) = tab_actions_blocked(&self.engine, conn, key, true)
        {
            self.notify(why.to_string());
            return;
        }
        let Some(cfg) = self.connection(conn).cloned() else {
            return;
        };
        let profile = self.profile_for(&cfg);
        let syntax = self.syntax_of(conn);
        let shown = options.masking.as_ref().map_or(&statements, |m| &m.shown);
        let sql: Vec<&str> = shown.iter().map(String::as_str).collect();
        match confirmation(&profile, &cfg.name, &syntax, &sql) {
            Some((prompt, lines)) => {
                let prompt = match then {
                    AfterApply::Tab(key) => {
                        let tab = tab_mut(&mut self.dock, key).and_then(|t| t.object.as_deref());
                        with_rebuild(prompt, &tab.map_or(Vec::new(), |t| t.deleted_columns()))
                    }
                    _ => prompt,
                };
                self.objects.confirm = Some(ConfirmDdl {
                    conn: conn.to_string(),
                    prompt,
                    lines,
                    statements,
                    options,
                    then,
                })
            }
            None => self.start_ddl(conn, statements, options, then),
        }
    }

    fn start_ddl(
        &mut self,
        conn: &str,
        statements: Vec<String>,
        options: ApplyOptions,
        then: AfterApply,
    ) {
        match then {
            AfterApply::Tab(key) => {
                let engine = &self.engine;
                if let Some(tab) =
                    tab_mut(&mut self.dock, key).and_then(|t| t.object.as_deref_mut())
                {
                    tab.start_apply(engine, statements, options);
                }
            }
            AfterApply::Explorer(changed) => {
                let id = self
                    .engine
                    .apply_ddl(&SessionKey::meta(conn), statements, options);
                self.objects.jobs.push((id, ExplorerJob::Changed(changed)));
            }
            AfterApply::DropDatabase { database, what } => {
                let request = DatabaseDrop {
                    conn: conn.to_string(),
                    database,
                    statements,
                    options,
                    what,
                };
                let id = request.start(&self.engine);
                self.objects
                    .jobs
                    .push((id, ExplorerJob::DropDatabase(request)));
            }
            AfterApply::Admin(key) => self.start_admin_apply(key, statements, options),
            AfterApply::Grants(key) => {
                let engine = &self.engine;
                if let Some(tab) =
                    tab_mut(&mut self.dock, key).and_then(|t| t.object.as_deref_mut())
                {
                    tab.start_grant_apply(engine, statements, options);
                }
            }
        }
    }

    /// Applies the object tab's pending changes (Apply, ⌘S).
    pub(crate) fn apply_object_tab(&mut self, key: u64) {
        let engine = &self.engine;
        let Some(tab) = tab_mut(&mut self.dock, key).and_then(|t| t.object.as_deref_mut()) else {
            return;
        };
        let Some(state) = &mut tab.state else {
            return;
        };
        if tab.apply.is_some() || state.pending() == 0 {
            return;
        }
        if state
            .problems(&tab.editing.column_types)
            .iter()
            .any(|p| p.error)
        {
            tab.message = Some(("Fix the problems listed first".into(), true));
            return;
        }
        let conn = tab.conn.clone();
        match tab.statements(engine) {
            Ok(statements) => {
                let options = tab.apply_options();
                self.request_ddl(&conn, statements, options, AfterApply::Tab(key));
            }
            Err(e) => tab.message = Some((e.to_string(), true)),
        }
    }

    /// Handles an object tab's editor action.
    pub(crate) fn object_action(&mut self, key: u64, action: ObjectEditorAction) {
        let engine = &self.engine;
        let dialects = &self.dialects;
        let Some(host) = tab_mut(&mut self.dock, key) else {
            return;
        };
        let rows_pending = host.grid_pending();
        let Some(tab) = host.object.as_deref_mut() else {
            return;
        };
        match action {
            ObjectEditorAction::Preview => {
                let statements = tab.statements(engine);
                self.objects.preview = Some((key, statements));
            }
            ObjectEditorAction::Apply => self.apply_object_tab(key),
            ObjectEditorAction::CancelApply => {
                if let Some(job) = tab.apply {
                    engine.cancel_job(job);
                }
            }
            ObjectEditorAction::Revert => tab.message = None,
            ObjectEditorAction::Refresh if tab.pending() + rows_pending > 0 => {
                self.objects.discard = Some((key, Discard::Refresh));
            }
            ObjectEditorAction::Refresh => tab.reload(engine),
            ObjectEditorAction::OpenData => {
                let (conn, database, title) = (tab.conn.clone(), tab.database(), tab.title());
                match tab.select_sql(engine) {
                    Some(sql) => self.open_and_run(title, &conn, database, &sql),
                    None => self.notify("Cannot open this object's data"),
                }
            }
            ObjectEditorAction::GenerateSql(template) => {
                let before = tab.state.as_ref().and_then(|s| s.before.clone());
                let (conn, database, name) = (tab.conn.clone(), tab.database(), tab.title());
                if let Some(def) = before {
                    match engine.generate_sql(&conn, template, &def) {
                        Ok(sql) => {
                            let title = format!("{} {name}", template_label(template));
                            self.open_sql_tab(title, &conn, database, &sql);
                        }
                        Err(e) => self.notify(e.message),
                    }
                }
            }
            ObjectEditorAction::PickTable => tab.load_tables(engine, dialects.get(&tab.conn)),
            ObjectEditorAction::LoadData => self.load_object_data(key),
            ObjectEditorAction::LoadPermissions => tab.load_permissions(engine),
            ObjectEditorAction::LoadStats => tab.load_stats(engine),
        }
    }

    /// Applies the object tab's grant changes (its Permissions' "Apply grants").
    pub(crate) fn apply_object_grants(&mut self, key: u64) {
        let engine = &self.engine;
        let Some(tab) = tab_mut(&mut self.dock, key).and_then(|t| t.object.as_deref()) else {
            return;
        };
        let conn = tab.conn.clone();
        let transactional = tab.editing.transactional_ddl;
        match tab.grant_statements(engine) {
            Ok(statements) if statements.is_empty() => {}
            Ok(statements) => {
                let options = ApplyOptions {
                    transactional,
                    ..Default::default()
                };
                self.request_ddl(&conn, statements, options, AfterApply::Grants(key));
            }
            Err(e) => self.notify(e.to_string()),
        }
    }

    /// Runs the object's first page as the hosting tab's run: the Data sub-tab shows it
    /// with the result tabs' grid, edit buffer, changes bar and changeset apply.
    fn load_object_data(&mut self, key: u64) {
        let engine = &self.engine;
        let Some(host) = tab_mut(&mut self.dock, key) else {
            return;
        };
        if host.grid_pending() > 0 {
            // A new page would drop the row edits of this one.
            self.objects.discard = Some((key, Discard::Data));
            return;
        }
        let Some(object) = host.object.as_deref() else {
            return;
        };
        let (conn, sql) = (object.conn.clone(), object.select_sql(engine));
        match sql {
            Some(sql) => {
                host.run_page(engine, &conn, sql);
            }
            None => self.notify("Cannot open this object's data"),
        }
    }

    /// Opens `sql` in a new editor tab on `conn` without running it.
    pub(crate) fn open_sql_tab(
        &mut self,
        title: String,
        conn: &str,
        database: Option<String>,
        sql: &str,
    ) {
        let key = self.new_tab(Some(title), Some(conn.to_string()), sql);
        if let Some(tab) = tab_mut(&mut self.dock, key) {
            tab.database = database;
        }
    }

    /// Follows explorer jobs and draws the object dialogs (every frame).
    pub(crate) fn objects_ui(&mut self, ctx: &egui::Context) {
        self.poll_object_jobs(ctx);
        self.blocked_database_ui(ctx);
        self.create_ui(ctx);
        self.destructive_ui(ctx);
        self.confirm_ddl_ui(ctx);
        self.preview_ui(ctx);
        self.discard_ui(ctx);
    }

    /// Asks before the stale Data page of object tab `key` drops its row edits.
    pub(crate) fn ask_discard_data(&mut self, key: u64) {
        if self.objects.discard.is_none() {
            self.objects.discard = Some((key, Discard::Data));
        }
    }

    /// Whether closing tab `key` must first ask to discard its pending edits; asks if so.
    pub(crate) fn ask_discard_on_close(&mut self, key: u64) -> bool {
        let pending = tab_mut(&mut self.dock, key).map_or(0, |t| t.unapplied());
        if pending > 0 {
            self.objects.discard = Some((key, Discard::Close));
        }
        pending > 0
    }

    /// Whether running tab `key` must first ask to discard the edits on the results the run
    /// replaces; asks if so.
    pub(crate) fn ask_discard_on_run(&mut self, key: u64, script: bool) -> bool {
        let pending = tab_mut(&mut self.dock, key).is_some_and(|t| {
            t.object.is_none() && t.admin.is_none() && t.redis.is_none() && t.unapplied() > 0
        });
        if pending {
            self.objects.discard = Some((key, Discard::Run { script }));
        }
        pending
    }

    /// The unapplied changes of tab `key`, counted: "2 pending changes".
    fn unapplied_text(&mut self, key: u64) -> Option<String> {
        let pending = tab_mut(&mut self.dock, key)?.unapplied();
        (pending > 0).then(|| changes(pending))
    }

    /// What the discard question calls the edits of tab `key`.
    fn discard_name(&mut self, key: u64) -> Option<String> {
        let tab = tab_mut(&mut self.dock, key)?;
        if let Some(object) = tab.object.as_deref() {
            return Some(object.title());
        }
        match tab.admin.as_deref()? {
            crate::admin::AdminTab::Users(users) => Some(users.edited_name()),
            _ => None,
        }
    }

    /// The question, title, icon and confirming button of the discard prompt for tab `key`;
    /// `None` once there is nothing to ask about.
    fn discard_prompt(
        &mut self,
        key: u64,
        then: &Discard,
    ) -> Option<(String, &'static str, &'static str, &'static str)> {
        if let Discard::ServerRerun { q, filter, .. } = then {
            let pending = tab_mut(&mut self.dock, key)?
                .grids
                .get(q)?
                .edits
                .as_ref()?
                .pending();
            let noun = if pending == 1 { "change" } else { "changes" };
            let what = if filter.is_some() { "filter" } else { "sort" };
            return Some((
                format!("Discard {pending} pending {noun} and {what}?"),
                "Discard changes",
                theme::icons::UNDO,
                if filter.is_some() { "Filter" } else { "Sort" },
            ));
        }
        if let Discard::Rerun(q) = then {
            let pending = tab_mut(&mut self.dock, key)?
                .grids
                .get(q)?
                .edits
                .as_ref()?
                .pending();
            let noun = if pending == 1 { "change" } else { "changes" };
            return Some((
                format!("Discard {pending} pending {noun} and refresh?"),
                "Refresh",
                theme::icons::REFRESH,
                "Refresh",
            ));
        }
        match then {
            Discard::Run { .. } => {
                let changes = self.unapplied_text(key)?;
                return Some((
                    format!("Discard {changes} and run?"),
                    "Discard changes",
                    theme::icons::UNDO,
                    "Run",
                ));
            }
            Discard::ReadOnly(session) => {
                let engine = &self.engine;
                let pending: usize = self
                    .dock
                    .iter_all_tabs()
                    .filter(|(_, t)| {
                        t.conn
                            .as_deref()
                            .is_some_and(|c| t.session(engine, c) == *session)
                    })
                    .map(|(_, t)| t.grid_pending())
                    .sum();
                return (pending > 0).then(|| {
                    (
                        format!(
                            "Discard {} and make the session read-only?",
                            changes(pending)
                        ),
                        "Discard changes",
                        theme::icons::READ_ONLY,
                        "Make read-only",
                    )
                });
            }
            Discard::Quit => {
                let mut pending = 0;
                let mut holders = Vec::new();
                for (_, tab) in self.dock.iter_all_tabs_mut() {
                    let n = tab.unapplied();
                    if n > 0 {
                        pending += n;
                        holders.push(tab.title.clone());
                    }
                }
                let queries = self.running_query_tabs();
                let mut stops = self.running_jobs();
                if !queries.is_empty() {
                    let noun = if queries.len() == 1 {
                        "query"
                    } else {
                        "queries"
                    };
                    stops.insert(0, format!("the {noun} of {}", names(&queries)));
                }
                let mut what = Vec::new();
                if pending > 0 {
                    what.push(format!(
                        "discard {} of {}",
                        changes(pending),
                        names(&holders)
                    ));
                }
                if !stops.is_empty() {
                    let last = stops.pop().unwrap_or_default();
                    what.push(if stops.is_empty() {
                        format!("stop {last}")
                    } else {
                        format!("stop {} and {last}", stops.join(", "))
                    });
                }
                return (!what.is_empty()).then(|| {
                    (
                        format!("Quit and {}?", what.join(" and ")),
                        "Quit sqlr",
                        theme::icons::WARNING,
                        "Quit",
                    )
                });
            }
            _ => {}
        }
        let Some(name) = self.discard_name(key) else {
            let changes = self.unapplied_text(key)?;
            let title = tab_mut(&mut self.dock, key)?.title.clone();
            return Some((
                format!("Discard {changes} of {title}?"),
                "Discard changes",
                theme::icons::UNDO,
                "Discard",
            ));
        };
        Some((
            format!("Discard the pending changes of {name}?"),
            "Discard changes",
            theme::icons::UNDO,
            "Discard",
        ))
    }

    fn discard_ui(&mut self, ctx: &egui::Context) {
        let Some((key, then)) = self.objects.discard.clone() else {
            return;
        };
        let Some((question, title, icon, confirm)) = self.discard_prompt(key, &then) else {
            self.objects.discard = None;
            return;
        };
        let answer = confirm_modal(
            ctx,
            ConfirmSpec::new(Id::new("discard_object_edits"), icon, title, confirm),
            |ui| {
                ui.label(question);
            },
            |_| {},
        );
        let Some(discard) = answer else {
            return;
        };
        self.objects.discard = None;
        if !discard {
            self.closing.clear();
            return;
        }
        match then {
            Discard::Refresh => {
                let engine = &self.engine;
                if let Some(host) = tab_mut(&mut self.dock, key) {
                    host.close_run(engine);
                    if let Some(tab) = host.object.as_deref_mut() {
                        tab.reload(engine);
                    }
                }
            }
            Discard::Data => {
                if let Some(host) = tab_mut(&mut self.dock, key) {
                    host.close_run(&self.engine);
                }
                self.load_object_data(key);
            }
            // The Data sub-tab runs on the tab's own session: its transaction is still
            // to end.
            Discard::Close => self.close_without_discard(key),
            Discard::Users(action) => {
                let engine = &self.engine;
                if let Some(crate::admin::AdminTab::Users(users)) =
                    tab_mut(&mut self.dock, key).and_then(|t| t.admin.as_deref_mut())
                {
                    users.perform(engine, action);
                }
            }
            Discard::ServerRerun { q, order, filter } => {
                self.changes_action(key, q, sqlr_ui::ChangesAction::Discard);
                self.server_rerun(key, q, order, filter);
            }
            Discard::Rerun(q) => {
                self.changes_action(key, q, sqlr_ui::ChangesAction::Discard);
                self.rerun_result(key, q);
            }
            Discard::Run { script } => {
                if let Some(tab) = tab_mut(&mut self.dock, key) {
                    tab.discard_run_edits();
                }
                if script {
                    self.run_script_tab(key);
                } else {
                    self.run_tab(key);
                }
            }
            Discard::ReadOnly(session) => self.engine.set_read_only(&session, true),
            Discard::Quit => self.quit_discarding(),
        }
    }

    fn poll_object_jobs(&mut self, ctx: &egui::Context) {
        let jobs = std::mem::take(&mut self.objects.jobs);
        for (id, job) in jobs {
            let state = self.engine.job(id);
            if state.as_ref().is_some_and(|s| s.outcome.is_none()) {
                self.objects.jobs.push((id, job));
                continue;
            }
            self.engine.forget_job(id);
            match (state.and_then(|s| s.outcome), job) {
                (
                    Some(JobOutcome::Object(def)),
                    ExplorerJob::Generate {
                        conn,
                        template,
                        title,
                        database,
                    },
                ) => match self.engine.generate_sql(&conn, template, &def) {
                    Ok(sql) => self.open_sql_tab(title, &conn, database, &sql),
                    Err(e) => self.notify(e.message),
                },
                (Some(JobOutcome::Object(def)), ExplorerJob::CopyDdl { conn }) => {
                    match self.engine.create_ddl(&conn, &def) {
                        Ok(ddl) => {
                            ctx.copy_text(ddl);
                            self.notify_as(ToastKind::Success, "DDL copied");
                        }
                        Err(e) => self.notify(e.message),
                    }
                }
                (Some(JobOutcome::DdlApplied(report)), ExplorerJob::Destroyed(dialog)) => {
                    if report.ok() {
                        self.notify_as(ToastKind::Success, dialog.done.clone());
                        if dialog.verb == "Drop" {
                            self.object_dropped(&dialog.conn, &dialog.object);
                        }
                    } else {
                        self.ask_again(dialog, report.summary());
                    }
                }
                (Some(JobOutcome::Failed(e)), ExplorerJob::Destroyed(dialog)) => {
                    self.ask_again(dialog, e.message);
                }
                (Some(JobOutcome::DdlApplied(report)), ExplorerJob::Changed(changed)) => {
                    if report.ok() {
                        self.notify_as(ToastKind::Success, changed.done);
                        if let Some(renamed) = &changed.renamed {
                            self.object_renamed(renamed);
                        }
                    } else {
                        self.notify(report.summary());
                    }
                }
                (Some(JobOutcome::DdlApplied(report)), ExplorerJob::DropDatabase(request)) => {
                    if report.ok() {
                        self.notify_as(ToastKind::Success, request.what);
                        self.database_dropped(&request.conn, &request.database);
                    } else {
                        self.database_drop_failed(request, report.summary());
                    }
                }
                (Some(JobOutcome::Failed(e)), ExplorerJob::DropDatabase(request)) => {
                    self.database_drop_failed(request, e.message);
                }
                (Some(JobOutcome::Failed(e)), _) => self.notify(e.message),
                _ => {}
            }
        }
    }

    fn create_ui(&mut self, ctx: &egui::Context) {
        let Some(dialog) = &mut self.objects.create else {
            return;
        };
        if dialog.needs_tables() {
            let (conn, schema) = (dialog.conn.clone(), dialog.schema.clone());
            let tables = self.catalog_tables(&conn, schema.as_deref());
            if let Some(dialog) = &mut self.objects.create {
                match tables {
                    Ok(tables) => dialog.tables = tables,
                    Err(why) => dialog.no_tables = why,
                }
            }
        }
        let Some(dialog) = &mut self.objects.create else {
            return;
        };
        let Some(create) = dialog.show(ctx) else {
            return;
        };
        let Some(dialog) = self.objects.create.take() else {
            return;
        };
        if !create {
            return;
        }
        let Some(editing) = self.editing_for(&dialog.conn) else {
            return;
        };
        let Some(def) = dialog.definition() else {
            return;
        };
        let tab = ObjectTab::create(
            &dialog.conn,
            def,
            dialog.database.clone(),
            editing,
            dialog.refresh.clone(),
        );
        self.push_object_tab(&dialog.conn, tab);
    }

    /// Shows a failed drop or truncate in its own question again, where Cascade can be
    /// chosen; anything else says why it failed.
    fn ask_again(&mut self, mut dialog: Box<DestructiveDialog>, why: String) {
        if self.objects.destructive.is_some() {
            self.notify(why);
            return;
        }
        dialog.error = Some(why);
        self.objects.destructive = Some(*dialog);
    }

    /// Open tabs of an object the explorer renamed follow it, and so does the selection.
    fn object_renamed(&mut self, renamed: &Renamed) {
        let Renamed {
            conn,
            object,
            node,
            to,
        } = renamed;
        let engine = &self.engine;
        for (_, tab) in self.dock.iter_all_tabs_mut() {
            if let Some(open) = tab.object.as_deref_mut()
                && open.conn == *conn
                && open.object == *object
            {
                open.renamed(engine, to);
                tab.title = open.title();
            }
            if let Some(restored) = tab.restored.as_deref_mut()
                && let ClosedTab::Object {
                    conn: of,
                    object: closed,
                    ..
                } = &mut restored.tab
                && of == conn
                && closed == object
            {
                closed.name.clone_from(to);
                tab.title.clone_from(to);
            }
        }
        let selected = (conn.clone(), node.path.clone());
        if node.path.last() == Some(node.name.as_str())
            && self.tree.selected.as_ref() == Some(&selected)
        {
            self.tree.selected = Some((conn.clone(), parent(&node.path).child(to)));
        }
    }

    /// Closes the tabs of an object the explorer dropped. One with pending edits stays:
    /// they are the user's to throw away.
    fn object_dropped(&mut self, conn: &str, object: &ObjectRef) {
        self.close_dropped(conn, |open| open == object);
    }

    /// As [`SqlrApp::object_dropped`], with the tabs of what the database held.
    fn database_dropped(&mut self, conn: &str, database: &str) {
        self.close_dropped(conn, |open| {
            open.database.as_deref() == Some(database)
                || (open.kind == ObjectKind::Database && open.name == database)
        });
    }

    fn close_dropped(&mut self, conn: &str, dropped: impl Fn(&ObjectRef) -> bool) {
        let keys: Vec<u64> = self
            .dock
            .iter_all_tabs_mut()
            .filter_map(|(_, tab)| {
                let open = tab.object.as_deref();
                let same = open.is_some_and(|o| o.conn == conn && dropped(&o.object));
                (same && tab.unapplied() == 0).then_some(tab.key)
            })
            .collect();
        for key in keys {
            self.request_close_tab(key);
        }
    }

    fn destructive_ui(&mut self, ctx: &egui::Context) {
        let Some(dialog) = &mut self.objects.destructive else {
            return;
        };
        let syntax = self
            .dialects
            .get(&dialog.conn)
            .map_or_else(SqlSyntax::ansi, |d| d.syntax());
        let verb = dialog.verb;
        let heading = dialog.heading.clone();
        let icon = if verb == "Drop" {
            theme::icons::DROP
        } else {
            theme::icons::TRUNCATE
        };
        let answer = confirm_modal(
            ctx,
            ConfirmSpec::new(Id::new("destructive_object"), icon, &heading, verb).width(560.0),
            |ui| {
                if let Some(why) = &dialog.error {
                    egui::ScrollArea::vertical()
                        .id_salt("destructive_error")
                        .max_height(140.0)
                        .show(ui, |ui| {
                            ui.colored_label(theme::palette(ui.ctx()).error, why);
                        });
                    ui.add_space(Spacing::S);
                }
                ui.label(&dialog.title);
                ui.add_space(Spacing::S);
                if let Some((_, on)) = &mut dialog.cascade {
                    ui.checkbox(on, dialog.cascade_label);
                }
                let statements = match &dialog.cascade {
                    Some((cascade, true)) => cascade,
                    _ => &dialog.statements,
                };
                sql_view(ui, "destructive_sql", &script(statements), &syntax, 160.0);
            },
            |_| {},
        );
        let Some(run) = answer else {
            return;
        };
        let Some(dialog) = self.objects.destructive.take() else {
            return;
        };
        if run {
            let statements = match &dialog.cascade {
                Some((cascade, true)) => cascade.clone(),
                _ => dialog.statements.clone(),
            };
            let options = dialog.options.clone();
            if let Some(database) = dialog.drop_database {
                let then = AfterApply::DropDatabase {
                    database,
                    what: dialog.done,
                };
                self.start_ddl(&dialog.conn, statements, options, then);
                return;
            }
            let session = SessionKey::meta(&dialog.conn);
            let id = self.engine.apply_ddl(&session, statements, options);
            self.objects
                .jobs
                .push((id, ExplorerJob::Destroyed(Box::new(dialog))));
        }
    }

    fn confirm_ddl_ui(&mut self, ctx: &egui::Context) {
        let Some(pending) = &self.objects.confirm else {
            return;
        };
        let mut show_all = false;
        let answer = confirm_modal(
            ctx,
            ConfirmSpec::new(
                Id::new("confirm_ddl"),
                theme::icons::SQL,
                "Apply DDL",
                "Apply",
            )
            .width(560.0),
            |ui| prompt_lines(ui, &pending.prompt, &pending.lines),
            |f| {
                // The lines above are cut: the whole script is one click away.
                if matches!(pending.then, AfterApply::Tab(_)) && f.secondary("Show full DDL", true)
                {
                    show_all = true;
                }
            },
        );
        if show_all
            && let Some(ConfirmDdl {
                then: AfterApply::Tab(key),
                statements,
                ..
            }) = self.objects.confirm.take()
        {
            // The preview's Apply asks again.
            self.objects.preview = Some((key, Ok(statements)));
            return;
        }
        let Some(run) = answer else {
            return;
        };
        let Some(pending) = self.objects.confirm.take() else {
            return;
        };
        if run {
            self.start_ddl(
                &pending.conn,
                pending.statements,
                pending.options,
                pending.then,
            );
        }
    }

    fn preview_ui(&mut self, ctx: &egui::Context) {
        let Some(key) = self.objects.preview.as_ref().map(|(k, _)| *k) else {
            return;
        };
        let syntax = self
            .object_tab(key)
            .map(|t| t.conn.clone())
            .map_or_else(SqlSyntax::ansi, |c| self.syntax_of(&c));
        // What keeps the editor's own Apply off.
        let engine = &self.engine;
        let blocked = tab_mut(&mut self.dock, key)
            .and_then(|t| t.object.as_deref_mut())
            .and_then(|tab| {
                let state = tab.state.as_mut()?;
                let problems = state.problems(&tab.editing.column_types);
                let wrong = problems.into_iter().find(|p| p.error).map(|p| p.text);
                wrong
                    .or_else(|| tab_actions_blocked(engine, &tab.conn, key, true).map(String::from))
            });
        let Some((_, statements)) = &self.objects.preview else {
            return;
        };
        let mut apply = false;
        let text = statements.as_ref().ok().map(|s| script(s));
        let blocked = blocked.as_deref();
        let response = theme::Dialog::new("preview_ddl", theme::icons::SQL, "Pending DDL")
            .subtitle("The statements Apply runs")
            .width(680.0)
            .show(ctx, |d| {
                d.body(|ui| match (&text, statements) {
                    (Some(text), _) => sql_view(ui, "preview_sql", text, &syntax, 360.0),
                    (None, Err(e)) => {
                        ui.colored_label(theme::palette(ui.ctx()).error, e.to_string());
                    }
                    (None, Ok(_)) => {}
                });
                d.footer(|f| {
                    if let Some(text) = &text {
                        if f.secondary("Copy", true) {
                            f.left().ctx().copy_text(text.clone());
                        }
                        apply = f.primary("Apply", blocked);
                    }
                    f.cancel_as("Close");
                });
            });
        if apply || response.closed {
            self.objects.preview = None;
        }
        if apply {
            self.apply_object_tab(key);
        }
    }
}

impl CreateDialog {
    fn needs_tables(&self) -> bool {
        matches!(self.kind, ObjectKind::Index | ObjectKind::Trigger) && self.tables.is_empty()
    }
}
