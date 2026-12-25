//! Schema tree: connections with lazily loaded, filterable node subtrees.
//!
//! The widget only reads through [`SchemaSource`] and only emits [`TreeAction`]s; it does no
//! I/O. Rows are flattened first and painted with `show_rows`, so cost follows the number of
//! visible rows, not the size of the schema.

use std::collections::{HashMap, HashSet};

use egui::{
    Align2, Color32, DragAndDrop, Id, Key, Margin, Rect, RichText, Sense, Stroke, TextEdit,
    WidgetInfo, WidgetType, vec2,
};
use sqlr_core::{
    DatabaseTools, Node, NodeKind, NodePath, ObjectKind, SqlTemplate, is_database_node,
};

use crate::admin::AdminPanel;
use crate::theme::{self, Palette, Spacing, icons, menu};

/// How far the scroll bar reaches past the rows.
const SCROLL_BAR_ROOM: f32 = 4.0;
const INDENT: f32 = Spacing::XL;
const ARROW_WIDTH: f32 = 16.0;
/// Room for a live connection's Reconnect and Disconnect buttons.
const ROW_BUTTONS_WIDTH: f32 = 52.0;
/// Room a folder row keeps for the number of its children.
const COUNT_WIDTH: f32 = 36.0;
/// The widest a connection row's detail (driver or file name) gets.
const DETAIL_MAX: f32 = 90.0;

#[derive(Clone, Debug, PartialEq)]
pub enum ConnBadge {
    Disconnected,
    Connecting,
    Connected,
    Failed(String),
    /// The connection's driver is not installed (a connection file from another machine):
    /// the row offers to install it.
    MissingDriver,
}

pub struct TreeConn<'a> {
    pub id: &'a str,
    pub name: &'a str,
    /// The driver id; selects the database icon shown before the name.
    pub driver: &'a str,
    /// Shown muted after the name: the driver's name, or a SQLite connection's file name.
    pub detail: Option<&'a str>,
    pub group: Option<&'a str>,
    /// The connection's own color: its root row is tinted with it.
    pub color: Option<[u8; 3]>,
    pub badge: ConnBadge,
    /// The connection profile's color: the row falls back to it when the connection has no
    /// color of its own.
    pub tint: Option<[u8; 3]>,
    /// A session of the connection has an open transaction (a `●` mark).
    pub open_transaction: bool,
    /// Whether agents may reach the connection, and how.
    pub agent_access: sqlr_core::AgentAccess,
}

pub enum Children<'a> {
    NotLoaded,
    Loading,
    Ready(&'a [Node]),
    Failed(&'a str),
}

/// The object entries of a node's context menu; the default offers none.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct NodeMenu {
    /// "Open editor".
    pub open: bool,
    /// "New ▸" kinds created under this node.
    pub new: Vec<ObjectKind>,
    /// "New collection…" (document databases).
    pub new_collection: bool,
    pub drop: bool,
    pub rename: bool,
    pub truncate: bool,
    /// "Refresh materialized view": runs its query again ("Refresh" only reloads the node).
    pub refresh_view: bool,
    /// "Generate SQL ▸" templates; with `Create`, also "Copy DDL".
    pub generate: Vec<SqlTemplate>,
}

pub trait SchemaSource {
    fn connections(&self) -> Vec<TreeConn<'_>>;
    /// Folder names in display order; a connection's `group` names its folder.
    fn folders(&self) -> Vec<&str> {
        Vec::new()
    }
    fn children(&self, conn: &str, path: &NodePath) -> Children<'_>;
    /// How many children of `path` are loaded (`None` until they are). Folder rows show it,
    /// open or closed; it never starts a load.
    fn child_count(&self, conn: &str, path: &NodePath) -> Option<usize> {
        match self.children(conn, path) {
            Children::Ready(nodes) => Some(nodes.len()),
            _ => None,
        }
    }
    /// Whether the children of the folder at `path` are still to be loaded, so its count is
    /// not known yet and may not be known for a while: false once they loaded or failed.
    fn count_pending(&self, conn: &str, path: &NodePath) -> bool {
        matches!(
            self.children(conn, path),
            Children::Loading | Children::NotLoaded
        )
    }
    /// Whether `node` is a schema or database of the server's own.
    fn is_system(&self, _conn: &str, _node: &Node) -> bool {
        false
    }
    /// Whether "Open DDL" can show the `CREATE` statement of `node`'s object.
    fn ddl(&self, _conn: &str, _node: &Node) -> bool {
        false
    }
    /// Object entries for `node`'s context menu.
    fn node_menu(&self, _conn: &str, _node: &Node) -> NodeMenu {
        NodeMenu::default()
    }
    /// Kinds "New ▸" creates at the connection's root (databases, schemas).
    fn conn_new(&self, _conn: &str) -> Vec<ObjectKind> {
        Vec::new()
    }
    /// Administration panels the connection's context menu opens.
    fn conn_admin(&self, _conn: &str) -> Vec<AdminPanel> {
        Vec::new()
    }
    /// Whether the connection is a key-value store, as its driver's manifest says: its
    /// databases, prefix groups and keys export, and nothing imports.
    fn key_value(&self, _conn: &str) -> bool {
        false
    }
    /// Whether the connection holds documents, as its driver's manifest says: a collection
    /// exports and imports, but no rows are generated for it or transferred from it.
    fn document(&self, _conn: &str) -> bool {
        false
    }
    /// Whether rows can be loaded into the connection's tables: an import, generated data.
    fn loads_rows(&self, _conn: &str) -> bool {
        true
    }
    /// Whether the connection's databases dump and restore with native tools.
    fn database_tools(&self, _conn: &str) -> DatabaseTools {
        DatabaseTools::default()
    }
    /// The database a connection-level dump uses: its configured database, or SQLite's
    /// `main`. `None` hides the entries at the connection's root.
    fn connection_database(&self, _conn: &str) -> Option<String> {
        None
    }
}

/// The menu label of an object kind.
pub fn kind_label(kind: ObjectKind) -> &'static str {
    match kind {
        ObjectKind::Database => "Database",
        ObjectKind::Schema => "Schema",
        ObjectKind::Table => "Table",
        ObjectKind::View => "View",
        ObjectKind::MaterializedView => "Materialized view",
        ObjectKind::Index => "Index",
        ObjectKind::Sequence => "Sequence",
        ObjectKind::Function => "Function",
        ObjectKind::Procedure => "Procedure",
        ObjectKind::Trigger => "Trigger",
        ObjectKind::Event => "Event",
        ObjectKind::Role => "Role",
    }
}

#[derive(Default)]
pub struct TreeState {
    /// Folder nodes whose loaded children are none stay in the tree (else they are hidden).
    pub show_empty_folders: bool,
    /// Case-insensitive substring filter over loaded node names.
    pub filter: String,
    pub selected: Option<(String, NodePath)>,
    /// The folder whose row is selected (for F2 and the context menu).
    pub selected_folder: Option<String>,
    /// The node being renamed inline (F2): connection, path and the text typed so far.
    pub renaming: Option<(String, NodePath, String)>,
    /// The folder being renamed inline: its current name and the text typed so far.
    pub renaming_folder: Option<(String, String)>,
    /// A menu asked to rename the selected folder or node.
    rename_asked: bool,
    /// The new folder name being typed in the inline row, when it is open.
    pub new_folder: Option<String>,
    /// The folder the inline row creates in (`None`: the top level).
    pub new_folder_parent: Option<String>,
    /// The inline folder field had the keyboard since it opened: only then does losing it
    /// close the field. One reopened at once still sees the last one lose it.
    folder_field_ready: bool,
    /// Folders the user expanded; every folder starts closed.
    expanded_folders: HashSet<String>,
    expanded: HashMap<String, HashSet<NodePath>>,
    /// The node to scroll to once its row is there.
    reveal: Option<(String, NodePath)>,
    /// Connections and databases opened for the first time, whose only schema opens with
    /// them as soon as it is known.
    following: Vec<(String, NodePath)>,
    /// Those already followed: closing the schema by hand is not undone.
    followed: HashSet<(String, NodePath)>,
    /// The last click was on a row, so the arrow keys walk the tree.
    keyboard: bool,
    /// The keys were given to the tree from another pane: its row comes into view.
    entered: bool,
}

impl TreeState {
    /// Renames the selected folder or node inline, as F2 does with the explorer in use.
    pub fn ask_rename(&mut self) {
        self.rename_asked = true;
    }

    /// Gives the arrow keys to the tree, as a click on its selected row does.
    pub fn enter(&mut self) {
        self.keyboard = true;
        self.entered = true;
    }

    /// Takes the arrow keys away.
    pub fn leave(&mut self) {
        self.keyboard = false;
        self.entered = false;
    }

    /// Whether the arrow keys walk the tree, while nothing else has the keyboard.
    pub fn has_keys(&self) -> bool {
        self.keyboard
    }

    /// Selects a node and scrolls to it, opening `folder` (the connection's) and what the
    /// node is in. A filter that may hide it is dropped.
    pub fn reveal(&mut self, conn: &str, folder: Option<&str>, path: NodePath) {
        if let Some(folder) = folder {
            self.expand_folder(folder);
        }
        for depth in 0..path.segments().len() {
            self.set_expanded(conn, &NodePath(path.segments()[..depth].to_vec()), true);
        }
        self.filter.clear();
        self.selected_folder = None;
        self.selected = Some((conn.to_string(), path.clone()));
        self.reveal = Some((conn.to_string(), path));
    }

    pub fn is_expanded(&self, conn: &str, path: &NodePath) -> bool {
        self.expanded.get(conn).is_some_and(|s| s.contains(path))
    }

    pub fn set_expanded(&mut self, conn: &str, path: &NodePath, open: bool) {
        if open {
            self.expanded
                .entry(conn.to_string())
                .or_default()
                .insert(path.clone());
        } else if let Some(set) = self.expanded.get_mut(conn) {
            set.remove(path);
        }
    }

    /// Opens the connection's row, and its only schema once that is known.
    pub fn open_connection(&mut self, conn: &str) {
        self.set_expanded(conn, &NodePath::root(), true);
        self.follow(conn, NodePath::root());
    }

    fn follow(&mut self, conn: &str, path: NodePath) {
        if self.followed.insert((conn.to_string(), path.clone())) {
            self.following.push((conn.to_string(), path));
        }
    }

    /// Opens the single schema (or database) inside what was just opened: with nothing to
    /// choose, a second click would only be in the way. The server's own ones do not count.
    fn open_only_schemas(&mut self, source: &dyn SchemaSource, actions: &mut Vec<TreeAction>) {
        for (conn, path) in std::mem::take(&mut self.following) {
            let nodes = match source.children(&conn, &path) {
                Children::Ready(nodes) => nodes,
                Children::Failed(_) => continue,
                Children::Loading | Children::NotLoaded => {
                    if self.is_expanded(&conn, &path) {
                        self.following.push((conn, path));
                    }
                    continue;
                }
            };
            let mut own = nodes.iter().filter(|n| !source.is_system(&conn, n));
            let (Some(node), None) = (own.next(), own.next()) else {
                continue;
            };
            if !node.has_children || !matches!(node.kind, NodeKind::Schema | NodeKind::Database) {
                continue;
            }
            if !self.is_expanded(&conn, &node.path) {
                toggle_node(&conn, node, false, self, source, actions);
            }
        }
    }

    /// Forgets every expanded path under `conn`, closing its whole subtree.
    pub fn collapse_connection(&mut self, conn: &str) {
        self.expanded.remove(conn);
    }

    /// Folders start closed; only opening one is remembered.
    pub fn is_folder_expanded(&self, folder: &str) -> bool {
        self.expanded_folders.contains(folder)
    }

    pub fn set_folder_expanded(&mut self, folder: &str, open: bool) {
        if open {
            self.expand_folder(folder);
        } else {
            self.expanded_folders.remove(folder);
        }
    }

    /// Opens `folder` and every ancestor, so a nested folder becomes visible.
    pub fn expand_folder(&mut self, folder: &str) {
        let mut prefix = String::new();
        for segment in folder.split('/').filter(|s| !s.is_empty()) {
            if !prefix.is_empty() {
                prefix.push('/');
            }
            prefix.push_str(segment);
            self.expanded_folders.insert(prefix.clone());
        }
    }

    /// Keeps the expanded folders, the selection and any open inline row with a folder after
    /// it (and its subfolders) was renamed.
    pub fn folders_renamed(&mut self, from: &str, to: &str) {
        let map = |path: &str| rewrite_folder_path(path, from, to);
        self.expanded_folders = self.expanded_folders.iter().map(|p| map(p)).collect();
        if let Some(folder) = &mut self.selected_folder {
            *folder = map(folder);
        }
        if let Some((folder, _)) = &mut self.renaming_folder {
            *folder = map(folder);
        }
        if let Some(parent) = &mut self.new_folder_parent {
            *parent = map(parent);
        }
    }

    /// Drops everything the tree remembered about a deleted folder's subtree.
    pub fn folder_deleted(&mut self, path: &str) {
        let prefix = format!("{path}/");
        let inside = |folder: &str| folder == path || folder.starts_with(&prefix);
        self.expanded_folders.retain(|folder| !inside(folder));
        if self.selected_folder.as_deref().is_some_and(inside) {
            self.selected_folder = None;
        }
        if self
            .renaming_folder
            .as_ref()
            .is_some_and(|(folder, _)| inside(folder))
        {
            self.renaming_folder = None;
        }
        if self.new_folder_parent.as_deref().is_some_and(inside) {
            self.new_folder_parent = None;
        }
    }

    /// Selects and reveals a folder the store just created.
    pub fn folder_created(&mut self, path: &str) {
        self.selected_folder = Some(path.to_string());
        self.selected = None;
        self.expand_folder(path);
    }

    /// Puts the rename field back with what was typed after the store refused the rename.
    pub fn folder_rename_failed(&mut self, from: &str, to: &str) {
        let typed = folder_parent(from)
            .and_then(|parent| to.strip_prefix(parent)?.strip_prefix('/'))
            .unwrap_or(to);
        self.renaming_folder = Some((from.to_string(), typed.to_string()));
    }

    /// Reopens the inline row, in the right folder, after the store refused to create it.
    pub fn folder_create_failed(&mut self, path: &str) {
        self.new_folder = Some(folder_leaf(path).to_string());
        self.new_folder_parent = folder_parent(path).map(str::to_string);
        if let Some(parent) = self.new_folder_parent.clone() {
            self.expand_folder(&parent);
        }
    }

    /// Opens the inline row that names a new folder: inside the selected folder, or at the
    /// top level when the selection is not a folder.
    pub fn start_new_folder(&mut self) {
        let parent = self.selected_folder.clone();
        self.start_new_folder_in(parent.as_deref());
    }

    /// Opens the inline row inside `parent` (`None`: the top level), revealing it.
    pub fn start_new_folder_in(&mut self, parent: Option<&str>) {
        self.renaming_folder = None;
        self.new_folder = Some(String::new());
        self.new_folder_parent = parent.map(str::to_string);
        if let Some(parent) = parent {
            self.expand_folder(parent);
            self.selected_folder = Some(parent.to_string());
            self.selected = None;
        }
    }

    fn is_selected(&self, conn: &str, path: &NodePath) -> bool {
        self.selected
            .as_ref()
            .is_some_and(|(c, p)| c == conn && p == path)
    }
}

/// The last segment of a folder path.
fn folder_leaf(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

/// The folder that contains `path`, or the top level.
fn folder_parent(path: &str) -> Option<&str> {
    path.rsplit_once('/').map(|(parent, _)| parent)
}

/// `parent/name`, or `name` at the top level.
fn join_folder(parent: Option<&str>, name: &str) -> String {
    match parent {
        Some(parent) if !parent.is_empty() => format!("{parent}/{name}"),
        _ => name.to_string(),
    }
}

/// `path` with the `from` prefix replaced by `to`; other paths are unchanged.
fn rewrite_folder_path(path: &str, from: &str, to: &str) -> String {
    if path == from {
        return to.to_string();
    }
    match path.strip_prefix(&format!("{from}/")) {
        Some(tail) => format!("{to}/{tail}"),
        None => path.to_string(),
    }
}

/// Where a dragged row lands among its new siblings.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TreeDrop {
    Before(String),
    After(String),
    End,
    /// The end of the contents of a folder.
    Into(String),
}

/// What a row drag carries. Only one kind of item is dragged at a time.
#[derive(Clone, Debug, PartialEq, Eq)]
enum TreeDrag {
    Connection(String),
    Folder(String),
}

#[derive(Clone, Debug, PartialEq)]
pub enum TreeAction {
    NewConnection,
    /// From the empty state: open the bundled demo database.
    OpenDemo,
    /// From the empty state: bring connections over from another client.
    ImportConnections,
    /// Look for a table in every schema, those not loaded in the tree included.
    SearchTables(String),
    /// A menu asked to rename the selection, which has no name to edit.
    NothingToRename,
    /// Open the new-connection dialog with this folder prefilled.
    NewConnectionIn(String),
    /// The user typed the name of a new folder.
    CreateFolder(String),
    RenameFolder {
        from: String,
        to: String,
    },
    DeleteFolder(String),
    /// Move a connection to `folder` (`None`: the top level).
    MoveConnection {
        conn: String,
        folder: Option<String>,
        target: TreeDrop,
    },
    /// Reorder a folder.
    MoveFolder {
        folder: String,
        target: TreeDrop,
    },
    Connect(String),
    /// Install the driver (by driver id) a connection needs.
    InstallDriver(String),
    /// Connect again after a failed connect (the inline "Retry").
    Retry(String),
    /// Open an editor tab on the connection.
    NewEditorTab(String),
    /// Copy the connection's URL, without its password.
    CopyUrl(String),
    Disconnect(String),
    Reconnect(String),
    Edit(String),
    /// Copy a saved connection and its stored secrets under a new name.
    Duplicate(String),
    Delete(String),
    /// Change a connection's agent exposure (human-only).
    SetAgentAccess {
        conn: String,
        access: sqlr_core::AgentAccess,
    },
    Expand {
        conn: String,
        path: NodePath,
    },
    OpenData {
        conn: String,
        node: Node,
    },
    /// Open the first `limit` rows of a table or view.
    SelectRows {
        conn: String,
        node: Node,
        limit: usize,
    },
    /// Open a tab showing the `CREATE` statement of the node's object.
    OpenDdl {
        conn: String,
        node: Node,
    },
    /// Copy the node's name, or its schema-qualified, quoted name.
    CopyName {
        conn: String,
        node: Node,
        qualified: bool,
    },
    NewQuery {
        conn: String,
        database: String,
    },
    Refresh {
        conn: String,
        path: NodePath,
    },
    /// Open the object editor of `node`.
    OpenObject {
        conn: String,
        node: Node,
    },
    /// Create an object of `kind` under `node` (`None`: the connection's root).
    NewObject {
        conn: String,
        node: Option<Node>,
        kind: ObjectKind,
    },
    /// Create a collection in the database of `node`.
    NewCollection {
        conn: String,
        node: Node,
    },
    DropObject {
        conn: String,
        node: Node,
    },
    RenameObject {
        conn: String,
        node: Node,
        to: String,
    },
    Truncate {
        conn: String,
        node: Node,
    },
    RefreshView {
        conn: String,
        node: Node,
    },
    GenerateSql {
        conn: String,
        node: Node,
        template: SqlTemplate,
    },
    CopyDdl {
        conn: String,
        node: Node,
    },
    /// "Export data…" on a table or view.
    ExportData {
        conn: String,
        node: Node,
    },
    /// "Import data…" on a table.
    ImportData {
        conn: String,
        node: Node,
    },
    /// "Generate data…" on a table.
    GenerateData {
        conn: String,
        node: Node,
    },
    /// "ER diagram" on a schema or database node.
    ErDiagram {
        conn: String,
        node: Node,
    },
    /// "Compare with…" on a schema or database node: the compare dialog with it as the source.
    CompareSchema {
        conn: String,
        node: Node,
    },
    /// "Transfer data…" on a table: the transfer wizard with it as the source.
    TransferData {
        conn: String,
        node: Node,
    },
    /// "Dump database…" on a database node (SQLite: its `main` schema).
    DumpDatabase {
        conn: String,
        database: String,
    },
    /// "Restore database…" on a database node.
    RestoreDatabase {
        conn: String,
        database: String,
    },
    /// Open an administration panel of the connection.
    OpenAdmin {
        conn: String,
        panel: AdminPanel,
    },
}

enum Row<'a> {
    Folder {
        /// The full `/`-joined path.
        path: String,
        /// The leaf name shown on the row.
        name: String,
        depth: usize,
        open: bool,
    },
    /// The inline row that names a new folder.
    NewFolder {
        depth: usize,
    },
    Conn {
        conn: &'a TreeConn<'a>,
        depth: usize,
        open: bool,
    },
    /// Under a connection whose connect failed: the error's first line, then (`actions`) a
    /// second row with Retry, Edit and Details.
    ConnFailed {
        conn: &'a TreeConn<'a>,
        message: &'a str,
        depth: usize,
        actions: bool,
    },
    /// Under a connection whose driver is not installed: the message, then (`actions`) a
    /// second row with Install and Edit.
    ConnMissingDriver {
        conn: &'a TreeConn<'a>,
        depth: usize,
        actions: bool,
    },
    Node {
        conn: &'a str,
        /// The connection's driver id.
        driver: &'a str,
        node: &'a Node,
        depth: usize,
        open: bool,
    },
    Empty {
        depth: usize,
    },
    Loading {
        depth: usize,
        connecting: bool,
    },
    Failed {
        conn: &'a str,
        path: &'a NodePath,
        message: &'a str,
        depth: usize,
    },
    /// The invisible target under the last row that moves an item to the end.
    DropEnd,
}

/// Flattens the visible part of the tree. `filter` is lowercase; empty means no filtering.
struct Flattener<'a, 's> {
    source: &'a dyn SchemaSource,
    state: &'s TreeState,
    filter: &'s str,
}

impl<'a> Flattener<'a, '_> {
    fn name_matches(&self, name: &str) -> bool {
        self.filter.is_empty() || name.to_lowercase().contains(self.filter)
    }

    /// Any loaded descendant of `node` matches.
    fn descendant_matches(&self, conn: &str, node: &Node) -> bool {
        if !node.has_children {
            return false;
        }
        match self.source.children(conn, &node.path) {
            Children::Ready(children) => children
                .iter()
                .any(|c| self.name_matches(&c.name) || self.descendant_matches(conn, c)),
            _ => false,
        }
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "one recursive walk over the tree: the connection, driver, path, depth, the connecting flag, the parent's kind and the output rows are independent values of each level"
    )]
    fn children(
        &self,
        conn: &'a str,
        driver: &'a str,
        path: &'a NodePath,
        depth: usize,
        badge_connecting: bool,
        parent: Option<NodeKind>,
        rows: &mut Vec<Row<'a>>,
    ) {
        let loading = || Row::Loading {
            depth,
            connecting: badge_connecting,
        };
        match self.source.children(conn, path) {
            Children::Ready(nodes) => {
                if nodes.is_empty() {
                    rows.push(Row::Empty { depth });
                }
                // The folders of an open schema or database load ahead to learn which are
                // empty. Until every count is known they are held back behind a spinner,
                // so the tree never shows a folder that then disappears.
                let holding = !self.state.show_empty_folders
                    && matches!(parent, Some(NodeKind::Schema | NodeKind::Database))
                    && nodes.iter().any(|n| {
                        n.hides_when_empty()
                            && n.has_children
                            && self.source.count_pending(conn, &n.path)
                    });
                for node in nodes {
                    if !self.state.show_empty_folders
                        && node.hides_when_empty()
                        && (holding || self.source.child_count(conn, &node.path) == Some(0))
                    {
                        continue;
                    }
                    let below = !self.filter.is_empty() && self.descendant_matches(conn, node);
                    if !(self.filter.is_empty() || below || self.name_matches(&node.name)) {
                        continue;
                    }
                    let open =
                        node.has_children && (self.state.is_expanded(conn, &node.path) || below);
                    rows.push(Row::Node {
                        conn,
                        driver,
                        node,
                        depth,
                        open,
                    });
                    if open {
                        // Inside a node that is itself the match, and holds no other,
                        // everything shows: it was opened to be looked into.
                        let inside = Flattener {
                            source: self.source,
                            state: self.state,
                            filter: if below { self.filter } else { "" },
                        };
                        inside.children(
                            conn,
                            driver,
                            &node.path,
                            depth + 1,
                            false,
                            Some(node.kind),
                            rows,
                        );
                    }
                }
                if holding {
                    rows.push(loading());
                }
            }
            Children::Loading => rows.push(loading()),
            Children::NotLoaded if badge_connecting => rows.push(loading()),
            Children::NotLoaded => {}
            Children::Failed(message) => rows.push(Row::Failed {
                conn,
                path,
                message,
                depth,
            }),
        }
    }
}

fn flatten<'a>(
    source: &'a dyn SchemaSource,
    state: &TreeState,
    conns: &'a [TreeConn<'a>],
    folders: &'a [&'a str],
    filter: &str,
    dragging: bool,
) -> Vec<Row<'a>> {
    // Every folder path, in display order: explicit folders first, then groups only
    // connections name (old connections.toml files).
    let mut paths = Vec::new();
    for name in folders {
        add_folder_path(&mut paths, name);
    }
    let groups: Vec<(usize, Option<String>)> = conns
        .iter()
        .enumerate()
        .map(|(i, conn)| (i, conn.group.and_then(clean_folder_path)))
        .collect();
    for (_, group) in &groups {
        if let Some(group) = group {
            add_folder_path(&mut paths, group);
        }
    }

    // Children by parent path, in first-appearance order.
    let mut children: HashMap<String, Vec<String>> = HashMap::new();
    let mut known = HashSet::new();
    for path in &paths {
        if !known.insert(path.clone()) {
            continue;
        }
        let parent = folder_parent(path).unwrap_or("").to_string();
        children.entry(parent).or_default().push(path.clone());
    }
    let mut members: HashMap<&str, Vec<&'a TreeConn>> = HashMap::new();
    for (i, group) in &groups {
        if let Some(group) = group {
            members.entry(group).or_default().push(&conns[*i]);
        }
    }

    let mut rows = Vec::new();
    // Ungrouped connections first, then folders in the user's order.
    for conn in conns
        .iter()
        .filter(|c| c.group.and_then(clean_folder_path).is_none())
    {
        push_conn(source, state, filter, conn, 0, &mut rows);
    }
    if state.new_folder.is_some() && state.new_folder_parent.is_none() {
        rows.push(Row::NewFolder { depth: 0 });
    }
    if let Some(top) = children.get("") {
        for path in top {
            push_folder(
                source, state, filter, path, 0, &children, &members, &mut rows,
            );
        }
    }
    if dragging {
        rows.push(Row::DropEnd);
    }
    rows
}

/// A folder path with trimmed, non-empty `/`-separated segments.
fn clean_folder_path(name: &str) -> Option<String> {
    let segments: Vec<&str> = name
        .split('/')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    (!segments.is_empty()).then(|| segments.join("/"))
}

/// Adds `name` and each missing ancestor, keeping the first appearance's order.
fn add_folder_path(out: &mut Vec<String>, name: &str) {
    let Some(name) = clean_folder_path(name) else {
        return;
    };
    let mut prefix = String::new();
    for segment in name.split('/') {
        if !prefix.is_empty() {
            prefix.push('/');
        }
        prefix.push_str(segment);
        if !out.contains(&prefix) {
            out.push(prefix.clone());
        }
    }
}

fn push_conn<'a>(
    source: &'a dyn SchemaSource,
    state: &TreeState,
    filter: &str,
    conn: &'a TreeConn<'a>,
    depth: usize,
    rows: &mut Vec<Row<'a>>,
) {
    let root = &ROOT;
    let open = state.is_expanded(conn.id, root);
    rows.push(Row::Conn { conn, depth, open });
    if let ConnBadge::Failed(message) = &conn.badge {
        // In place of its tree, whose loads failed the same way; collapsing the connection
        // hides the error.
        if open {
            for actions in [false, true] {
                rows.push(Row::ConnFailed {
                    conn,
                    message,
                    depth: depth + 1,
                    actions,
                });
            }
        }
        return;
    }
    if conn.badge == ConnBadge::MissingDriver {
        for actions in [false, true] {
            rows.push(Row::ConnMissingDriver {
                conn,
                depth: depth + 1,
                actions,
            });
        }
        return;
    }
    if open {
        Flattener {
            source,
            state,
            filter,
        }
        .children(
            conn.id,
            conn.driver,
            root,
            depth + 1,
            conn.badge == ConnBadge::Connecting,
            None,
            rows,
        );
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "the source, tree state, filter, path, depth and the two lookup maps plus the output rows are independent borrows of one recursive walk; a parameter struct would be rebuilt at every recursion level"
)]
fn push_folder<'a>(
    source: &'a dyn SchemaSource,
    state: &TreeState,
    filter: &str,
    path: &str,
    depth: usize,
    children: &HashMap<String, Vec<String>>,
    members: &HashMap<&str, Vec<&'a TreeConn<'a>>>,
    rows: &mut Vec<Row<'a>>,
) {
    let open = state.is_folder_expanded(path);
    rows.push(Row::Folder {
        path: path.to_string(),
        name: folder_leaf(path).to_string(),
        depth,
        open,
    });
    if !open {
        return;
    }
    if state.new_folder.as_ref().is_some() && state.new_folder_parent.as_deref() == Some(path) {
        rows.push(Row::NewFolder { depth: depth + 1 });
    }
    if let Some(kids) = children.get(path) {
        for kid in kids {
            push_folder(
                source,
                state,
                filter,
                kid,
                depth + 1,
                children,
                members,
                rows,
            );
        }
    }
    if let Some(conns) = members.get(path) {
        for conn in conns {
            push_conn(source, state, filter, conn, depth + 1, rows);
        }
    }
}

/// The sidebar with no saved connection: what it is for and the ways to get one.
fn empty_state(ui: &mut egui::Ui, actions: &mut Vec<TreeAction>) {
    let p = theme::palette(ui.ctx());
    ui.add_space(Spacing::XL);
    ui.vertical_centered(|ui| {
        ui.label(icons::text(ui, icons::DATA_SOURCE, 28.0).color(p.text_muted));
        ui.add_space(Spacing::M);
        theme::section_title(ui, "No connections yet");
        ui.add_space(Spacing::XS);
        ui.label(
            RichText::new("Connect to a database to browse its tables and run queries.")
                .small()
                .color(p.text_muted),
        );
        ui.add_space(Spacing::L);
        if ui
            .add(theme::primary_button(ui.ctx(), "New connection…"))
            .clicked()
        {
            actions.push(TreeAction::NewConnection);
        }
        ui.add_space(Spacing::S);
        if ui.link("Open the demo database").clicked() {
            actions.push(TreeAction::OpenDemo);
        }
        if ui.link("Import from another client…").clicked() {
            actions.push(TreeAction::ImportConnections);
        }
    });
}

/// A shared empty path, so rows can borrow the root without allocating.
static ROOT: NodePath = NodePath(Vec::new());

pub fn schema_tree(
    ui: &mut egui::Ui,
    state: &mut TreeState,
    source: &dyn SchemaSource,
) -> Vec<TreeAction> {
    let mut actions = Vec::new();

    let palette = theme::palette(ui.ctx());
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = Spacing::XS;
        if icons::row_button(ui, icons::ADD, "New connection").clicked() {
            actions.push(TreeAction::NewConnection);
        }
        if icons::row_button(ui, icons::FOLDER_PLUS, "New folder").clicked() {
            state.start_new_folder();
        }
        // Refreshes the selected node, or the selected connection's whole tree.
        let refresh = ui
            .add_enabled_ui(state.selected.is_some(), |ui| {
                icons::row_button(ui, icons::REFRESH, "Refresh selected")
            })
            .inner
            .on_disabled_hover_text("Select a connection or an object to refresh it");
        if refresh.clicked()
            && let Some((conn, path)) = &state.selected
        {
            actions.push(TreeAction::Refresh {
                conn: conn.clone(),
                path: path.clone(),
            });
        }
        ui.add_space(Spacing::S);
        icons::paint(ui, icons::SEARCH, palette.text_muted);
        let clear = !state.filter.is_empty();
        let width = if clear {
            (ui.available_width() - 26.0).max(40.0)
        } else {
            ui.available_width()
        };
        let filter = crate::text_menu::text_edit(
            ui,
            TextEdit::singleline(&mut state.filter)
                .hint_text("Filter objects…")
                .desired_width(width),
        )
        .on_hover_text("Filters the loaded tables, views and other objects by name");
        if clear && icons::icon_button(ui, icons::CLOSE, None, "Clear filter").clicked() {
            state.filter.clear();
            filter.request_focus();
        }
        if filter.lost_focus() && ui.input(|i| i.key_pressed(Key::Escape)) {
            state.filter.clear();
        }
    });
    ui.add_space(Spacing::S);

    state.open_only_schemas(source, &mut actions);
    let conns = source.connections();
    let folders = source.folders();
    if conns.is_empty() && folders.is_empty() && state.new_folder.is_none() {
        empty_state(ui, &mut actions);
        return actions;
    }
    let filter = state.filter.to_lowercase();
    let dragging = DragAndDrop::has_payload_of_type::<TreeDrag>(ui.ctx());
    let rows = flatten(source, state, &conns, &folders, &filter, dragging);
    if !filter.trim().is_empty() {
        let found = rows.iter().any(|r| matches!(r, Row::Node { .. }));
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = vec2(Spacing::S, 0.0);
            ui.spacing_mut().interact_size.y = 18.0;
            if !found {
                theme::hint(ui, "Not among the loaded objects.");
            }
            if row_link(ui, "Search every table")
                .on_hover_text("Go to a table, in the schemas not opened here too")
                .clicked()
            {
                actions.push(TreeAction::SearchTables(state.filter.trim().to_string()));
            }
        });
        ui.add_space(Spacing::XS);
    }

    // F2 renames the selected folder or node inline, when nothing else has the keyboard;
    // the menu's command does wherever it is.
    let asked = std::mem::take(&mut state.rename_asked);
    let keymap = crate::keymap::ui_keymap(ui.ctx());
    let f2 = state.renaming.is_none()
        && state.renaming_folder.is_none()
        && state.new_folder.is_none()
        && (asked
            || ui.memory(|m| m.focused().is_none())
                && ui.input_mut(|i| keymap.consume(i, sqlr_core::ActionId::RenameSelection)));
    if f2 {
        if let Some(folder) = state.selected_folder.clone() {
            state.renaming_folder = Some((folder.clone(), folder_leaf(&folder).to_string()));
        } else if let Some((conn, path)) = state.selected.clone() {
            let node = rows.iter().find_map(|r| match r {
                Row::Node { conn: c, node, .. } if *c == conn && node.path == path => Some(*node),
                _ => None,
            });
            if let Some(node) = node
                && source.node_menu(&conn, node).rename
            {
                state.renaming = Some((conn, path, node.name.clone()));
            }
        }
        if asked && state.renaming.is_none() && state.renaming_folder.is_none() {
            actions.push(TreeAction::NothingToRename);
        }
    }

    // Selecting something else ends the wait for a row that has not loaded.
    if state.reveal.is_some() && state.reveal != state.selected {
        state.reveal = None;
    }
    let reveal = state.reveal.as_ref().and_then(|(conn, path)| {
        rows.iter().position(|row| match row {
            Row::Conn { conn: c, .. } => c.id == conn && path.is_root(),
            Row::Node { conn: c, node, .. } => c == conn && node.path == *path,
            _ => false,
        })
    });
    if reveal.is_some() {
        state.reveal = None;
    }
    let reveal = walk_with_keys(ui, &rows, state, source, &mut actions).or(reveal);

    // Rows are separated by a micro gap so adjacent connections and nodes stay distinct.
    ui.spacing_mut().item_spacing.y = Spacing::XS;
    // The scroll bar reaches into the panel's margin, clear of the counts at the end of the
    // rows, which keep their width.
    let area = ui.available_rect_before_wrap();
    let wider = area.with_max_x(area.right() + SCROLL_BAR_ROOM);
    ui.advance_cursor_after_rect(area);
    let mut ui = ui.new_child(egui::UiBuilder::new().max_rect(wider));
    ui.set_clip_rect(ui.clip_rect().union(wider));
    egui::ScrollArea::vertical()
        .id_salt("schema_tree_scroll")
        .auto_shrink(false)
        // A selectable label's hover background is 1 px taller than its row; without the
        // margin, the first row's background is clipped at the top of the scroll area.
        .content_margin(Margin {
            right: SCROLL_BAR_ROOM as i8,
            ..Margin::symmetric(0, 1)
        })
        .show_rows(&mut ui, Spacing::ROW_TREE, rows.len(), |ui, range| {
            ui.spacing_mut().item_spacing.x = 6.0;
            if let Some(row) = reveal {
                let step = Spacing::ROW_TREE + ui.spacing().item_spacing.y;
                let top = ui.max_rect().top() + (row as f32 - range.start as f32) * step;
                let rect = egui::Rect::from_min_size(
                    egui::pos2(ui.max_rect().left(), top),
                    vec2(1.0, Spacing::ROW_TREE),
                );
                ui.scroll_to_rect(rect, None);
            }
            for row in &rows[range] {
                render_row(ui, row, state, source, &palette, &mut actions);
            }
        });
    actions
}

fn render_row(
    ui: &mut egui::Ui,
    row: &Row<'_>,
    state: &mut TreeState,
    source: &dyn SchemaSource,
    palette: &Palette,
    actions: &mut Vec<TreeAction>,
) {
    match row {
        Row::Folder {
            path,
            name,
            depth,
            open,
        } => {
            folder_row(ui, path, name, *depth, *open, state, palette, actions);
        }
        Row::Empty { depth } => {
            row_ui(ui, |ui| {
                ui.add_space(*depth as f32 * INDENT + ARROW_WIDTH);
                ui.label(RichText::new("No objects").color(palette.text_muted));
            });
        }
        Row::NewFolder { depth } => new_folder_row(ui, *depth, state, palette, actions),
        Row::Conn { conn, depth, open } => {
            conn_row(ui, conn, *depth, *open, state, source, palette, actions);
        }
        Row::Node {
            conn,
            driver,
            node,
            depth,
            open,
        } => node_row(
            ui, conn, driver, node, *depth, *open, state, source, palette, actions,
        ),
        Row::ConnFailed {
            message,
            depth,
            actions: false,
            ..
        } => {
            row_ui(ui, |ui| {
                ui.add_space(*depth as f32 * INDENT + ARROW_WIDTH);
                icons::paint(ui, icons::WARNING, palette.error);
                // The reason alone: there is little room, and the red says that it failed.
                let text = crate::text::sentence(message);
                let text = crate::text::first_line(&text, 200);
                ui.add(
                    egui::Label::new(RichText::new(text).color(palette.error))
                        .selectable(false)
                        .truncate(),
                )
                .on_hover_text(*message);
            });
        }
        Row::ConnFailed {
            conn,
            message,
            depth,
            actions: true,
        } => {
            row_ui(ui, |ui| {
                ui.add_space(*depth as f32 * INDENT + ARROW_WIDTH + icons::SIZE + 6.0);
                ui.spacing_mut().item_spacing.x = Spacing::M;
                if row_link(ui, "Retry").clicked() {
                    actions.push(TreeAction::Retry(conn.id.to_string()));
                }
                if row_link(ui, "Edit").clicked() {
                    actions.push(TreeAction::Edit(conn.id.to_string()));
                }
                let details = row_link(ui, "Details");
                egui::Popup::from_toggle_button_response(&details)
                    .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
                    .show(|ui| {
                        ui.set_max_width(360.0);
                        theme::section_title(ui, "Could not connect");
                        ui.add_space(Spacing::S);
                        ui.add(egui::Label::new(crate::sentence(message)).wrap());
                        ui.add_space(Spacing::M);
                        if ui.button("Copy error").clicked() {
                            ui.ctx().copy_text(message.to_string());
                            ui.close();
                        }
                    });
            });
        }
        Row::ConnMissingDriver {
            conn,
            depth,
            actions: false,
        } => {
            row_ui(ui, |ui| {
                ui.add_space(*depth as f32 * INDENT + ARROW_WIDTH);
                icons::paint(ui, icons::WARNING, palette.warning);
                let name = sqlr_core::known_databases()
                    .iter()
                    .find(|db| db.driver() == Some(conn.driver))
                    .map_or(conn.driver, |db| db.name);
                let text = format!("Driver {name} is not installed");
                ui.add(
                    egui::Label::new(RichText::new(text).color(palette.warning))
                        .selectable(false)
                        .truncate(),
                );
            });
        }
        Row::ConnMissingDriver {
            conn,
            depth,
            actions: true,
        } => {
            row_ui(ui, |ui| {
                ui.add_space(*depth as f32 * INDENT + ARROW_WIDTH + icons::SIZE + 6.0);
                ui.spacing_mut().item_spacing.x = Spacing::M;
                if row_link(ui, "Install…")
                    .on_hover_text("Install the driver")
                    .clicked()
                {
                    actions.push(TreeAction::InstallDriver(conn.driver.to_string()));
                }
                if row_link(ui, "Edit").clicked() {
                    actions.push(TreeAction::Edit(conn.id.to_string()));
                }
            });
        }
        Row::Loading { depth, connecting } => {
            row_ui(ui, |ui| {
                ui.add_space(*depth as f32 * INDENT + ARROW_WIDTH);
                loading_ring(ui);
                let text = if *connecting {
                    "Connecting…"
                } else {
                    "Loading…"
                };
                ui.label(RichText::new(text).color(palette.text_muted));
            });
        }
        Row::Failed {
            conn,
            path,
            message,
            depth,
        } => {
            row_ui(ui, |ui| {
                ui.add_space(*depth as f32 * INDENT + ARROW_WIDTH);
                // The button first: a long message must not push it out of the panel.
                if ui.small_button("Retry").clicked() {
                    actions.push(TreeAction::Refresh {
                        conn: conn.to_string(),
                        path: (*path).clone(),
                    });
                }
                ui.add(egui::Label::new(RichText::new(*message).color(palette.error)).truncate())
                    .on_hover_text(*message);
            });
        }
        Row::DropEnd => drop_end_row(ui, palette, actions),
    }
}

/// A compact text action inside a tree row: accent text, underlined on hover.
fn row_link(ui: &mut egui::Ui, label: &str) -> egui::Response {
    let accent = theme::palette(ui.ctx()).accent;
    ui.add(
        egui::Button::new(RichText::new(label).small().color(accent))
            .frame(false)
            .small(),
    )
    .on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// One row: left to right, vertically centered, `ROW_TREE` high.
fn row_ui(ui: &mut egui::Ui, add: impl FnOnce(&mut egui::Ui)) {
    ui.allocate_ui_with_layout(
        vec2(ui.available_width(), Spacing::ROW_TREE),
        egui::Layout::left_to_right(egui::Align::Center),
        |ui| {
            ui.set_min_height(Spacing::ROW_TREE);
            add(ui);
        },
    );
}

/// [`row_ui`] with a stable id, returning the whole row as a drop target.
fn row_ui_hit(ui: &mut egui::Ui, id: Id, add: impl FnOnce(&mut egui::Ui)) -> egui::Response {
    let inner = ui.allocate_ui_with_layout(
        vec2(ui.available_width(), Spacing::ROW_TREE),
        egui::Layout::left_to_right(egui::Align::Center),
        |ui| {
            ui.set_min_height(Spacing::ROW_TREE);
            add(ui);
        },
    );
    ui.interact(inner.response.rect, id, Sense::hover())
}

/// The ring on a row whose children are loading. It is a row icon across and thin-stroked,
/// so it fits in the `ROW_TREE` row instead of growing it, and it turns while shown.
fn loading_ring(ui: &mut egui::Ui) -> egui::Response {
    let (rect, response) = ui.allocate_exact_size(
        vec2(icons::SIZE + Spacing::XS, Spacing::ROW_TREE),
        Sense::hover(),
    );
    response.widget_info(|| WidgetInfo::new(WidgetType::ProgressIndicator));
    if ui.is_rect_visible(rect) {
        ui.request_repaint(); // because it is animated
        let color = ui.visuals().strong_text_color();
        let ring = Rect::from_center_size(rect.center(), vec2(icons::SIZE, icons::SIZE));
        let radius = ring.width() / 2.0 - 1.0;
        let time = ui.input(|i| i.time);
        let start_angle = time * std::f64::consts::TAU;
        let sweep = 240f64.to_radians() * time.sin();
        const POINTS: usize = 24;
        let points: Vec<egui::Pos2> = (0..=POINTS)
            .map(|i| {
                let angle = start_angle + sweep * (i as f64 / POINTS as f64);
                let (sin, cos) = angle.sin_cos();
                ring.center() + radius * vec2(cos as f32, sin as f32)
            })
            .collect();
        ui.painter()
            .add(egui::Shape::line(points, Stroke::new(1.5, color)));
    }
    response
}

/// The expand/collapse arrow; `None` for a leaf (space is kept so names align).
fn arrow(ui: &mut egui::Ui, name: &str, expandable: bool, open: bool, color: Color32) -> bool {
    let size = vec2(ARROW_WIDTH, Spacing::ROW_TREE);
    if !expandable {
        ui.allocate_exact_size(size, Sense::hover());
        return false;
    }
    let (rect, response) = ui.allocate_exact_size(size, Sense::click());
    let verb = if open { "Collapse" } else { "Expand" };
    response
        .widget_info(|| WidgetInfo::labeled(WidgetType::Button, true, format!("{verb} {name}")));
    ui.painter().text(
        rect.center(),
        Align2::CENTER_CENTER,
        if open {
            icons::CARET_DOWN
        } else {
            icons::CARET_RIGHT
        },
        icons::font(ui, 12.0),
        color,
    );
    response.clicked()
}

/// A folder row: arrow, folder mark, name. Drop target for connections and folders; drag
/// source for reordering and nesting folders.
#[expect(
    clippy::too_many_arguments,
    reason = "the UI, folder path and name, depth, open flag, state, palette and action sink are independent per-row inputs borrowed from the tree walk; a parameter struct would be built per row only to be unpacked here"
)]
fn folder_row(
    ui: &mut egui::Ui,
    path: &str,
    name: &str,
    depth: usize,
    open: bool,
    state: &mut TreeState,
    palette: &Palette,
    actions: &mut Vec<TreeAction>,
) {
    let row_rect = Rect::from_min_size(
        ui.cursor().min,
        vec2(ui.available_width(), Spacing::ROW_TREE),
    );
    let payload = DragAndDrop::payload::<TreeDrag>(ui.ctx());
    let pointer = ui.ctx().pointer_hover_pos();
    let hovered = payload.is_some() && pointer.is_some_and(|p| row_rect.contains(p));
    if hovered && matches!(payload.as_deref(), Some(TreeDrag::Connection(_))) {
        ui.painter().rect_filled(row_rect, 4.0, palette.accent_soft);
    }

    let renaming = state
        .renaming_folder
        .as_ref()
        .is_some_and(|(folder, _)| folder == path);
    let selected = state.selected_folder.as_deref() == Some(path);
    let mut toggle = false;
    let row = theme::list_row(
        ui,
        Id::new(("tree_folder", path)),
        selected && !renaming,
        Spacing::ROW_TREE,
        Sense::click_and_drag(),
        |ui| {
            ui.add_space(depth as f32 * INDENT);
            toggle |= arrow(ui, name, true, open, palette.text_muted);
            icons::paint(ui, icons::FOLDER, palette.icon_schema);
            if renaming {
                rename_folder_field(ui, path, state, actions);
                return;
            }
            ui.spacing_mut().item_spacing.x = Spacing::XS;
            let label = ui.add(egui::Label::new(name).selectable(false).truncate());
            if path != name {
                label.on_hover_text(path);
            }
        },
    );
    let response = row.response;
    if !renaming {
        response.dnd_set_drag_payload(TreeDrag::Folder(path.to_string()));
        if response.clicked() {
            state.keyboard = true;
            state.selected_folder = Some(path.to_string());
            state.selected = None;
        }
        toggle |= response.double_clicked();
        theme::row_context_menu(&response, |ui| {
            let new_connection =
                crate::keymap::shortcut(ui.ctx(), sqlr_core::ActionId::NewConnection);
            if menu::item(
                ui,
                icons::CONNECTION,
                "New connection",
                new_connection.as_deref(),
            )
            .clicked()
            {
                actions.push(TreeAction::NewConnectionIn(path.to_string()));
                ui.close();
            }
            if menu::item(ui, icons::FOLDER_PLUS, "New folder", None).clicked() {
                state.start_new_folder_in(Some(path));
                ui.close();
            }
            let rename = rename_shortcut(ui);
            if menu::item(ui, icons::EDIT, "Rename", rename.as_deref()).clicked() {
                state.selected_folder = Some(path.to_string());
                state.selected = None;
                state.renaming_folder = Some((path.to_string(), name.to_string()));
                ui.close();
            }
            menu::separator(ui);
            if menu::danger_item(ui, icons::DELETE, "Delete folder").clicked() {
                actions.push(TreeAction::DeleteFolder(path.to_string()));
                ui.close();
            }
        });
    }
    if toggle {
        state.set_folder_expanded(path, !open);
    }
    drop_on_folder(ui, &response, path, state, palette, actions);
}

/// The F2 hint of a Rename entry, from the active keymap.
fn rename_shortcut(ui: &egui::Ui) -> Option<String> {
    crate::keymap::ui_keymap(ui.ctx()).label(sqlr_core::ActionId::RenameSelection)
}

/// Gives an inline folder field the keyboard when it opens; true once it lost it again.
fn folder_field_done(response: &egui::Response, ready: &mut bool) -> bool {
    if *ready && response.lost_focus() {
        *ready = false;
        return true;
    }
    if response.has_focus() {
        *ready = true;
    } else {
        response.request_focus();
    }
    false
}

/// The inline rename field for a folder, showing its leaf name; true when it was drawn.
fn rename_folder_field(
    ui: &mut egui::Ui,
    path: &str,
    state: &mut TreeState,
    actions: &mut Vec<TreeAction>,
) -> bool {
    let Some((folder, text)) = &mut state.renaming_folder else {
        return false;
    };
    if folder != path {
        return false;
    }
    let response = crate::text_menu::text_edit(
        ui,
        TextEdit::singleline(text)
            .desired_width(180.0)
            .hint_text("Folder name"),
    );
    let (enter, escape) = ui.input(|i| (i.key_pressed(Key::Enter), i.key_pressed(Key::Escape)));
    if folder_field_done(&response, &mut state.folder_field_ready) || escape {
        let name = text.trim().to_string();
        let to = join_folder(folder_parent(path), &name);
        if enter && !escape && !name.is_empty() && to != path {
            actions.push(TreeAction::RenameFolder {
                from: path.to_string(),
                to,
            });
        }
        state.renaming_folder = None;
    }
    true
}

/// The inline row that names a new folder (opened by the header's button or a folder's menu).
fn new_folder_row(
    ui: &mut egui::Ui,
    depth: usize,
    state: &mut TreeState,
    palette: &Palette,
    actions: &mut Vec<TreeAction>,
) {
    row_ui(ui, |ui| {
        ui.add_space(depth as f32 * INDENT + ARROW_WIDTH);
        icons::paint(ui, icons::FOLDER, palette.icon_schema);
        let Some(text) = &mut state.new_folder else {
            return;
        };
        let response = crate::text_menu::text_edit(
            ui,
            TextEdit::singleline(text)
                .desired_width(180.0)
                .hint_text("Folder name"),
        );
        let (enter, escape) = ui.input(|i| (i.key_pressed(Key::Enter), i.key_pressed(Key::Escape)));
        if folder_field_done(&response, &mut state.folder_field_ready) || escape {
            let name = text.trim().to_string();
            if enter && !escape && !name.is_empty() {
                let path = join_folder(state.new_folder_parent.as_deref(), &name);
                actions.push(TreeAction::CreateFolder(path));
            }
            state.new_folder = None;
            state.new_folder_parent = None;
        }
    });
}

/// The trailing drop target that moves a dragged row to the end of its list.
fn drop_end_row(ui: &mut egui::Ui, palette: &Palette, actions: &mut Vec<TreeAction>) {
    let payload = DragAndDrop::payload::<TreeDrag>(ui.ctx());
    let hint = match payload.as_deref() {
        Some(TreeDrag::Connection(_)) => "Drop here to move to the top level",
        Some(TreeDrag::Folder(_)) => "Drop here to move to the end",
        None => "",
    };
    let hit = row_ui_hit(ui, Id::new("tree_drop_end"), |ui| {
        ui.label(RichText::new(hint).small().color(palette.text_muted));
    });
    if let Some(pointer) = ui.ctx().pointer_hover_pos()
        && hit.rect.contains(pointer)
    {
        ui.painter().hline(
            hit.rect.x_range(),
            hit.rect.top(),
            Stroke::new(2.0, palette.accent),
        );
    }
    if let Some(payload) = hit.dnd_release_payload::<TreeDrag>() {
        match payload.as_ref() {
            TreeDrag::Connection(conn) => actions.push(TreeAction::MoveConnection {
                conn: conn.clone(),
                folder: None,
                target: TreeDrop::End,
            }),
            TreeDrag::Folder(folder) => actions.push(TreeAction::MoveFolder {
                folder: folder.clone(),
                target: TreeDrop::End,
            }),
        }
    }
}

/// Accepts a connection dropped onto a connection row: insert before or after it, in that
/// connection's folder.
fn drop_on_connection(
    ui: &egui::Ui,
    hit: &egui::Response,
    conn: &TreeConn<'_>,
    state: &mut TreeState,
    palette: &Palette,
    actions: &mut Vec<TreeAction>,
) {
    let Some(payload) = hit.dnd_hover_payload::<TreeDrag>() else {
        return;
    };
    let TreeDrag::Connection(dragged) = payload.as_ref() else {
        return;
    };
    if dragged == conn.id {
        return;
    }
    let pointer = ui.ctx().pointer_hover_pos().unwrap_or(hit.rect.center());
    let before = pointer.y < hit.rect.center().y;
    ui.painter().hline(
        hit.rect.x_range(),
        if before {
            hit.rect.top()
        } else {
            hit.rect.bottom()
        },
        Stroke::new(2.0, palette.accent),
    );
    if let Some(payload) = hit.dnd_release_payload::<TreeDrag>() {
        let TreeDrag::Connection(dragged) = payload.as_ref() else {
            return;
        };
        actions.push(TreeAction::MoveConnection {
            conn: dragged.clone(),
            folder: conn.group.map(str::to_string),
            target: if before {
                TreeDrop::Before(conn.id.to_string())
            } else {
                TreeDrop::After(conn.id.to_string())
            },
        });
        if let Some(folder) = conn.group {
            state.set_folder_expanded(folder, true);
        }
    }
}

/// Accepts a connection dropped onto a folder (moving it there) or a folder dropped onto a
/// folder (reordering, or nesting it when dropped in the middle of the row).
fn drop_on_folder(
    ui: &egui::Ui,
    hit: &egui::Response,
    path: &str,
    state: &mut TreeState,
    palette: &Palette,
    actions: &mut Vec<TreeAction>,
) {
    let Some(payload) = hit.dnd_hover_payload::<TreeDrag>() else {
        return;
    };
    match payload.as_ref() {
        TreeDrag::Connection(_) => {
            if let Some(payload) = hit.dnd_release_payload::<TreeDrag>() {
                let TreeDrag::Connection(dragged) = payload.as_ref() else {
                    return;
                };
                state.set_folder_expanded(path, true);
                actions.push(TreeAction::MoveConnection {
                    conn: dragged.clone(),
                    folder: Some(path.to_string()),
                    target: TreeDrop::End,
                });
            }
        }
        TreeDrag::Folder(dragged) => {
            if dragged == path || path.starts_with(&format!("{dragged}/")) {
                return;
            }
            let pointer = ui.ctx().pointer_hover_pos().unwrap_or(hit.rect.center());
            let edge = hit.rect.height() * 0.3;
            let before = pointer.y < hit.rect.top() + edge;
            let after = pointer.y > hit.rect.bottom() - edge;
            let target = if before {
                ui.painter().hline(
                    hit.rect.x_range(),
                    hit.rect.top(),
                    Stroke::new(2.0, palette.accent),
                );
                TreeDrop::Before(path.to_string())
            } else if after {
                ui.painter().hline(
                    hit.rect.x_range(),
                    hit.rect.bottom(),
                    Stroke::new(2.0, palette.accent),
                );
                TreeDrop::After(path.to_string())
            } else {
                ui.painter().rect_filled(hit.rect, 4.0, palette.accent_soft);
                TreeDrop::Into(path.to_string())
            };
            if let Some(payload) = hit.dnd_release_payload::<TreeDrag>() {
                let TreeDrag::Folder(dragged) = payload.as_ref() else {
                    return;
                };
                if matches!(target, TreeDrop::Into(_)) {
                    state.set_folder_expanded(path, true);
                }
                actions.push(TreeAction::MoveFolder {
                    folder: dragged.clone(),
                    target,
                });
            }
        }
    }
}

/// The connection's state as a dot on the corner of its database mark, ringed in the panel
/// color so it reads on any icon: green connected, amber connecting, red failed, a hollow ring
/// offline, and a warning triangle when the driver is missing. Its accessible label and
/// tooltip spell the state out.
fn state_badge(ui: &mut egui::Ui, mark: egui::Rect, badge: &ConnBadge, palette: &Palette) {
    let (color, label, filled) = match badge {
        ConnBadge::Disconnected => (palette.text_disabled, "disconnected", false),
        ConnBadge::Connecting => (palette.warning, "connecting…", true),
        ConnBadge::Connected => (palette.success, "connected", true),
        ConnBadge::Failed(_) => (palette.error, "failed", true),
        ConnBadge::MissingDriver => (palette.warning, "driver missing", true),
    };
    let center = mark.right_bottom() + vec2(-1.0, -2.0);
    let rect = egui::Rect::from_center_size(center, vec2(9.0, 9.0));
    let response = ui.interact(rect, ui.id().with(("state", label)), Sense::hover());
    let painter = ui.painter();
    if matches!(badge, ConnBadge::MissingDriver) {
        painter.circle_filled(center, 5.5, palette.bg_panel);
        painter.text(
            center,
            Align2::CENTER_CENTER,
            icons::WARNING,
            icons::font(ui, 10.0),
            color,
        );
    } else {
        painter.circle_filled(center, 4.5, palette.bg_panel);
        if filled {
            painter.circle_filled(center, 3.0, color);
        } else {
            painter.circle_stroke(center, 2.5, Stroke::new(1.0, color));
        }
    }
    response.widget_info(|| WidgetInfo::labeled(WidgetType::Label, true, label));
    let tip = match badge {
        ConnBadge::Failed(message) => format!("Connection failed: {message}"),
        _ => label.to_string(),
    };
    response.on_hover_text(tip);
}

#[expect(
    clippy::too_many_arguments,
    reason = "the UI, connection, depth, open flag, state, schema source, palette and action sink are independent per-row inputs borrowed from the tree walk; a parameter struct would be built per row only to be unpacked here"
)]
fn conn_row(
    ui: &mut egui::Ui,
    conn: &TreeConn<'_>,
    depth: usize,
    open: bool,
    state: &mut TreeState,
    source: &dyn SchemaSource,
    palette: &Palette,
    actions: &mut Vec<TreeAction>,
) {
    let root = NodePath::root();
    let mut toggle = false;
    let selected = state.is_selected(conn.id, &root);
    let row = theme::list_row(
        ui,
        Id::new(("tree_conn", conn.id)),
        selected,
        Spacing::ROW_TREE,
        Sense::click_and_drag(),
        |ui| {
            ui.add_space(depth as f32 * INDENT);
            if let Some([r, g, b]) = conn.color.or(conn.tint) {
                let rect = ui.max_rect();
                let fill = Color32::from_rgba_unmultiplied(r, g, b, 40);
                ui.painter().rect_filled(rect, 4.0, fill);
            }
            toggle |= arrow(ui, conn.name, true, open, palette.text_muted);
            let live = matches!(conn.badge, ConnBadge::Connected | ConnBadge::Connecting);
            // The row's actions show while it is hovered or selected, so at rest the name gets
            // the whole width.
            let hot = selected || ui.rect_contains_pointer(ui.max_rect());
            let actions_shown = live && hot;
            let trailing = if actions_shown {
                ROW_BUTTONS_WIDTH
            } else {
                0.0
            } + if conn.open_transaction { 16.0 } else { 0.0 };
            let budget = (ui.available_width() - trailing).max(60.0);
            let name = ui.horizontal(|ui| {
                ui.set_max_width(budget);
                // Keep the database mark close to the name; the row's other gaps stay wider.
                ui.spacing_mut().item_spacing.x = Spacing::XS;
                let mark = icons::paint_database(ui, conn.driver);
                state_badge(ui, mark.rect, &conn.badge, palette);
                ui.add_space(Spacing::XS);
                ui.add(egui::Label::new(conn.name).selectable(false).truncate())
            });
            if name.response.rect.width() >= budget - 1.0 {
                name.inner.on_hover_text(conn.name);
            }
            // The detail takes what is left, if that is enough to read.
            let room = (ui.available_width() - trailing).min(DETAIL_MAX);
            if let Some(detail) = conn.detail.filter(|_| room >= 28.0) {
                ui.scope(|ui| {
                    ui.set_max_width(room);
                    ui.add(
                        egui::Label::new(RichText::new(detail).small().color(palette.text_muted))
                            .selectable(false)
                            .truncate(),
                    );
                });
            }
            // The row's actions stay anchored to the right edge, away from the name.
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if actions_shown {
                    let stop = if conn.badge == ConnBadge::Connecting {
                        "Stop connecting"
                    } else {
                        "Disconnect connection"
                    };
                    if icons::row_button(ui, icons::DISCONNECT, stop).clicked() {
                        actions.push(TreeAction::Disconnect(conn.id.to_string()));
                    }
                    if icons::row_button(ui, icons::REFRESH, "Reconnect").clicked() {
                        actions.push(TreeAction::Reconnect(conn.id.to_string()));
                    }
                }
                if conn.open_transaction {
                    ui.add(
                        egui::Label::new(RichText::new("●").color(palette.warning))
                            .selectable(false),
                    )
                    .on_hover_text("Open transaction");
                }
            });
        },
    );
    let response = row.response;
    response.dnd_set_drag_payload(TreeDrag::Connection(conn.id.to_string()));
    state.keyboard |= response.clicked();
    if response.clicked() || response.secondary_clicked() {
        state.selected = Some((conn.id.to_string(), root));
        state.selected_folder = None;
    }
    toggle |= response.double_clicked();
    theme::row_context_menu(&response, |ui| {
        connection_menu(ui, conn, source, actions);
    });
    drop_on_connection(ui, &response, conn, state, palette, actions);
    if toggle {
        toggle_connection(conn, open, state, source, actions);
    }
}

/// Opens a closed connection, connecting it and loading its root when needed, or closes it.
fn toggle_connection(
    conn: &TreeConn<'_>,
    open: bool,
    state: &mut TreeState,
    source: &dyn SchemaSource,
    actions: &mut Vec<TreeAction>,
) {
    let root = NodePath::root();
    state.set_expanded(conn.id, &root, !open);
    if open {
        return;
    }
    state.follow(conn.id, root.clone());
    let expand = TreeAction::Expand {
        conn: conn.id.to_string(),
        path: root.clone(),
    };
    match conn.badge {
        ConnBadge::MissingDriver => {}
        ConnBadge::Disconnected | ConnBadge::Failed(_) => {
            actions.push(TreeAction::Connect(conn.id.to_string()));
            actions.push(expand);
        }
        _ => {
            if matches!(source.children(conn.id, &root), Children::NotLoaded) {
                actions.push(expand);
            }
        }
    }
}

/// A connection's context menu, in groups: open (tab, connect, refresh, new objects) · edit,
/// duplicate, copy, move · database tools and server panels · agent access · delete.
fn connection_menu(
    ui: &mut egui::Ui,
    conn: &TreeConn<'_>,
    source: &dyn SchemaSource,
    actions: &mut Vec<TreeAction>,
) {
    let id = || conn.id.to_string();
    let mut act = |ui: &mut egui::Ui, action: TreeAction| {
        actions.push(action);
        ui.close();
    };
    let connected = matches!(conn.badge, ConnBadge::Connected | ConnBadge::Connecting);
    let keymap = crate::keymap::ui_keymap(ui.ctx());

    // Open.
    let new_tab = keymap.label(sqlr_core::ActionId::NewTab);
    if menu::item(ui, icons::QUERY, "New query tab", new_tab.as_deref()).clicked() {
        act(ui, TreeAction::NewEditorTab(id()));
    }
    if connected {
        let stop = if conn.badge == ConnBadge::Connecting {
            "Stop connecting"
        } else {
            "Disconnect"
        };
        if menu::item(ui, icons::DISCONNECT, stop, None).clicked() {
            act(ui, TreeAction::Disconnect(id()));
        }
    } else if menu::item(ui, icons::CONNECTION, "Connect", None).clicked() {
        act(ui, TreeAction::Connect(id()));
    }
    if connected && menu::item(ui, icons::REFRESH, "Refresh", None).clicked() {
        act(
            ui,
            TreeAction::Refresh {
                conn: id(),
                path: NodePath::root(),
            },
        );
    }
    let kinds = if connected {
        source.conn_new(conn.id)
    } else {
        Vec::new()
    };
    if let Some(kind) = new_menu(ui, &kinds) {
        act(
            ui,
            TreeAction::NewObject {
                conn: id(),
                node: None,
                kind,
            },
        );
    }

    // Edit, duplicate, copy, move.
    menu::separator(ui);
    if menu::item(ui, icons::EDIT, "Edit", None).clicked() {
        act(ui, TreeAction::Edit(id()));
    }
    if menu::item(ui, icons::DUPLICATE, "Duplicate", None).clicked() {
        act(ui, TreeAction::Duplicate(id()));
    }
    if menu::item(ui, icons::LINK, "Copy connection URL", None)
        .on_hover_text("Without its password")
        .clicked()
    {
        act(ui, TreeAction::CopyUrl(id()));
    }
    let folders = source.folders();
    if !folders.is_empty() {
        menu::submenu(ui, Some(icons::FOLDER), "Move to folder", |ui| {
            if conn.group.is_some() && menu::item(ui, icons::FOLDER, "Top level", None).clicked() {
                act(
                    ui,
                    TreeAction::MoveConnection {
                        conn: id(),
                        folder: None,
                        target: TreeDrop::End,
                    },
                );
            }
            for folder in folders {
                if conn.group == Some(folder) {
                    continue;
                }
                if menu::item(ui, icons::FOLDER, folder, None).clicked() {
                    act(
                        ui,
                        TreeAction::MoveConnection {
                            conn: id(),
                            folder: Some(folder.to_string()),
                            target: TreeDrop::End,
                        },
                    );
                }
            }
        });
    }

    // Database tools and server panels.
    let tools = if connected {
        source.database_tools(conn.id)
    } else {
        DatabaseTools::default()
    };
    let database = connected
        .then(|| source.connection_database(conn.id))
        .flatten();
    let panels = if connected {
        source.conn_admin(conn.id)
    } else {
        Vec::new()
    };
    let dump = tools.dump && database.is_some();
    if dump || !panels.is_empty() {
        menu::separator(ui);
    }
    if let Some(database) = database.filter(|_| tools.dump) {
        if menu::item(ui, icons::EXPORT, "Dump database…", None).clicked() {
            act(
                ui,
                TreeAction::DumpDatabase {
                    conn: id(),
                    database: database.clone(),
                },
            );
        }
        if tools.restore && menu::item(ui, icons::IMPORT, "Restore database…", None).clicked() {
            act(
                ui,
                TreeAction::RestoreDatabase {
                    conn: id(),
                    database,
                },
            );
        }
    }
    for panel in panels {
        let icon = match panel {
            AdminPanel::Users => icons::ROLE,
            AdminPanel::Sessions => icons::SESSIONS,
            AdminPanel::Server => icons::SETTINGS,
        };
        if menu::item(ui, icon, panel.label(), None).clicked() {
            act(ui, TreeAction::OpenAdmin { conn: id(), panel });
        }
    }

    // Agent access.
    menu::separator(ui);
    menu::submenu(ui, Some(icons::MCP), "Agent access", |ui| {
        for (access, label) in [
            (sqlr_core::AgentAccess::None, "None"),
            (sqlr_core::AgentAccess::Read, "Read"),
            (sqlr_core::AgentAccess::Write, "Write"),
        ] {
            if menu::check_item(ui, conn.agent_access == access, label).clicked() {
                act(ui, TreeAction::SetAgentAccess { conn: id(), access });
            }
        }
    });

    // Delete.
    menu::separator(ui);
    if menu::danger_item(ui, icons::DELETE, "Delete…").clicked() {
        act(ui, TreeAction::Delete(id()));
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "the UI, connection id, driver, node, depth, open flag, state, schema source, palette and action sink are independent per-row inputs borrowed from the tree walk; a parameter struct would be built per row only to be unpacked here"
)]
fn node_row(
    ui: &mut egui::Ui,
    conn: &str,
    driver: &str,
    node: &Node,
    depth: usize,
    open: bool,
    state: &mut TreeState,
    source: &dyn SchemaSource,
    palette: &Palette,
    actions: &mut Vec<TreeAction>,
) {
    let mut toggle = false;
    let renaming = state
        .renaming
        .as_ref()
        .is_some_and(|(c, p, _)| c == conn && *p == node.path);
    let selected = state.is_selected(conn, &node.path) && !renaming;
    let row = theme::list_row(
        ui,
        Id::new(("tree_node", conn, &node.path)),
        selected,
        Spacing::ROW_TREE,
        Sense::click(),
        |ui| {
            ui.add_space(depth as f32 * INDENT);
            toggle |= arrow(ui, &node.name, node.has_children, open, palette.text_muted);
            let (icon, color) = icons::for_node(node.kind);
            if renaming {
                icons::paint(ui, icon, color(palette));
                rename_field(ui, conn, node, state, actions);
                return;
            }
            let count = (node.kind == NodeKind::Folder)
                .then(|| source.child_count(conn, &node.path))
                .flatten();
            let trailing = if count.is_some() { COUNT_WIDTH } else { 0.0 };
            let budget = (ui.available_width() - trailing).max(60.0);
            ui.horizontal(|ui| {
                ui.set_max_width(budget);
                // Match the connection rows: the icon sits right next to its name.
                ui.spacing_mut().item_spacing.x = Spacing::XS;
                icons::paint(ui, icon, color(palette));
                ui.add_space(Spacing::XS);
                ui.add(egui::Label::new(&node.name).selectable(false).truncate());
            });
            if let Some(detail) = &node.detail
                && ui.available_width() >= 28.0
            {
                ui.add(
                    egui::Label::new(RichText::new(detail).small().color(palette.text_muted))
                        .selectable(false)
                        .truncate(),
                )
                .on_hover_text(detail);
            }
            // A folder shows how many children it holds once they are loaded.
            if let Some(count) = count {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.add_space(Spacing::S);
                    ui.add(
                        egui::Label::new(
                            RichText::new(count.to_string())
                                .small()
                                .color(palette.text_muted),
                        )
                        .selectable(false),
                    );
                });
            }
        },
    );
    let response = row.response;
    if !renaming {
        state.keyboard |= response.clicked();
        if response.clicked() || response.secondary_clicked() {
            state.selected = Some((conn.to_string(), node.path.clone()));
            state.selected_folder = None;
        }
        if response.double_clicked() {
            match open_action(conn, node, source) {
                Some(action) => actions.push(action),
                None => toggle |= node.has_children,
            }
        }
        theme::row_context_menu(&response, |ui| {
            // "Open editor" leads the object entries, before the data actions.
            let menu = source.node_menu(conn, node);
            if menu.open && icons::menu_item(ui, icons::EDIT, "Open editor").clicked() {
                actions.push(TreeAction::OpenObject {
                    conn: conn.to_string(),
                    node: node.clone(),
                });
                ui.close();
            }
            // Key-value stores (the driver's manifest says so, spec §5.3) export keys (a
            // database, a prefix group or a key) but take no imports.
            let redis = source.key_value(conn);
            if node.kind.opens_data() && icons::menu_item(ui, icons::ROWS, "Open data").clicked() {
                actions.push(TreeAction::OpenData {
                    conn: conn.to_string(),
                    node: node.clone(),
                });
                ui.close();
            }
            if source.ddl(conn, node) && icons::menu_item(ui, icons::SQL, "Open DDL").clicked() {
                actions.push(TreeAction::OpenDdl {
                    conn: conn.to_string(),
                    node: node.clone(),
                });
                ui.close();
            }
            // A key-value database has no queries: it opens the key browser.
            let (open_label, open_icon) = if redis {
                ("Open key browser", icons::KEY)
            } else {
                ("New query", icons::QUERY)
            };
            if node.kind == NodeKind::Database
                && icons::menu_item(ui, open_icon, open_label).clicked()
            {
                actions.push(TreeAction::NewQuery {
                    conn: conn.to_string(),
                    database: node.name.clone(),
                });
                ui.close();
            }
            let exports = if redis {
                matches!(
                    node.kind,
                    NodeKind::Database | NodeKind::Folder | NodeKind::Table
                )
            } else {
                node.kind.opens_data()
            };
            let table = !redis && node.kind == NodeKind::Table;
            let imports = table && source.loads_rows(conn);
            let rows = table && !source.document(conn);
            let tools = source.database_tools(conn);
            if exports || table {
                icons::menu_button(ui, icons::EXPORT, "Import/Export", |ui| {
                    if exports && icons::menu_item(ui, icons::EXPORT, "Export data…").clicked() {
                        actions.push(TreeAction::ExportData {
                            conn: conn.to_string(),
                            node: node.clone(),
                        });
                        ui.close();
                    }
                    if imports && icons::menu_item(ui, icons::IMPORT, "Import data…").clicked() {
                        actions.push(TreeAction::ImportData {
                            conn: conn.to_string(),
                            node: node.clone(),
                        });
                        ui.close();
                    }
                    if imports
                        && rows
                        && tools.schema
                        && icons::menu_item(ui, icons::IMPORT, "Generate data…").clicked()
                    {
                        actions.push(TreeAction::GenerateData {
                            conn: conn.to_string(),
                            node: node.clone(),
                        });
                        ui.close();
                    }
                    if rows && icons::menu_item(ui, icons::EXPORT, "Transfer data…").clicked() {
                        actions.push(TreeAction::TransferData {
                            conn: conn.to_string(),
                            node: node.clone(),
                        });
                        ui.close();
                    }
                });
            }
            if tools.schema
                && matches!(node.kind, NodeKind::Schema | NodeKind::Database)
                && icons::menu_item(ui, icons::TABLE, "ER diagram").clicked()
            {
                actions.push(TreeAction::ErDiagram {
                    conn: conn.to_string(),
                    node: node.clone(),
                });
                ui.close();
            }
            if tools.schema
                && matches!(node.kind, NodeKind::Schema | NodeKind::Database)
                && icons::menu_item(ui, icons::COMPARE, "Compare with…").clicked()
            {
                actions.push(TreeAction::CompareSchema {
                    conn: conn.to_string(),
                    node: node.clone(),
                });
                ui.close();
            }
            if is_database_node(driver, node) && tools.dump {
                if icons::menu_item(ui, icons::EXPORT, "Dump database…").clicked() {
                    actions.push(TreeAction::DumpDatabase {
                        conn: conn.to_string(),
                        database: node.name.clone(),
                    });
                    ui.close();
                }
                if tools.restore
                    && icons::menu_item(ui, icons::IMPORT, "Restore database…").clicked()
                {
                    actions.push(TreeAction::RestoreDatabase {
                        conn: conn.to_string(),
                        database: node.name.clone(),
                    });
                    ui.close();
                }
            }
            menu::separator(ui);
            if node.has_children && menu::item(ui, icons::REFRESH, "Refresh", None).clicked() {
                actions.push(TreeAction::Refresh {
                    conn: conn.to_string(),
                    path: node.path.clone(),
                });
                ui.close();
            }
            // A folder such as "tables" has no name of its own; a prefix of keys has.
            let named = redis || node.kind != NodeKind::Folder;
            if named && menu::item(ui, icons::COPY, "Copy name", None).clicked() {
                actions.push(TreeAction::CopyName {
                    conn: conn.to_string(),
                    node: node.clone(),
                    qualified: false,
                });
                ui.close();
            }
            object_menu(ui, conn, node, state, &menu, actions);
        });
    }
    if toggle {
        toggle_node(conn, node, open, state, source, actions);
    }
}

/// What a double-click or Enter opens: a relation's data, or the editor of an object that
/// has nothing under it (a function, a sequence). `None` for a node that expands instead.
fn open_action(conn: &str, node: &Node, source: &dyn SchemaSource) -> Option<TreeAction> {
    let conn_id = || conn.to_string();
    if node.kind.opens_data() {
        Some(TreeAction::OpenData {
            conn: conn_id(),
            node: node.clone(),
        })
    } else if !node.has_children && source.node_menu(conn, node).open {
        Some(TreeAction::OpenObject {
            conn: conn_id(),
            node: node.clone(),
        })
    } else if !node.has_children && source.ddl(conn, node) {
        Some(TreeAction::OpenDdl {
            conn: conn_id(),
            node: node.clone(),
        })
    } else {
        None
    }
}

/// The arrow keys, Home, End and Enter, after a click on a row: they move the selection, open
/// and close rows, and open what is selected. Returns the row to scroll to.
fn walk_with_keys(
    ui: &mut egui::Ui,
    rows: &[Row<'_>],
    state: &mut TreeState,
    source: &dyn SchemaSource,
    actions: &mut Vec<TreeAction>,
) -> Option<usize> {
    // A press anywhere takes the keys away; the click on a row gives them back.
    if ui.input(|i| i.pointer.any_pressed()) {
        state.keyboard = false;
    }
    let idle = ui.is_enabled()
        && state.renaming.is_none()
        && state.renaming_folder.is_none()
        && state.new_folder.is_none()
        && !egui::Popup::is_any_open(ui.ctx())
        && ui.memory(|m| m.focused().is_none() && m.top_modal_layer().is_none());
    if !state.keyboard || !idle {
        return None;
    }
    let current = rows.iter().position(|row| match row {
        Row::Folder { path, .. } => state.selected_folder.as_deref() == Some(path),
        Row::Conn { conn, .. } => state.is_selected(conn.id, &ROOT),
        Row::Node { conn, node, .. } => state.is_selected(conn, &node.path),
        _ => false,
    });
    if std::mem::take(&mut state.entered) {
        return current.or_else(|| {
            let first = rows.iter().position(|row| {
                matches!(
                    row,
                    Row::Folder { .. } | Row::Conn { .. } | Row::Node { .. }
                )
            })?;
            select_row(&rows[first], state);
            Some(first)
        });
    }
    let current = current?;
    let key = ui.input_mut(|i| {
        [
            Key::ArrowDown,
            Key::ArrowUp,
            Key::ArrowLeft,
            Key::ArrowRight,
            Key::Home,
            Key::End,
            Key::Enter,
        ]
        .into_iter()
        .find(|key| i.consume_key(egui::Modifiers::NONE, *key))
    })?;
    // The depth and the open state of the rows that can be selected.
    let stop = |i: usize| match &rows[i] {
        Row::Folder { depth, open, .. }
        | Row::Conn { depth, open, .. }
        | Row::Node { depth, open, .. } => Some((*depth, *open)),
        _ => None,
    };
    let (depth, open) = stop(current)?;
    let below = (current + 1..rows.len()).find(|i| stop(*i).is_some());
    let target = match key {
        Key::ArrowDown => below,
        Key::ArrowUp => (0..current).rev().find(|i| stop(*i).is_some()),
        Key::Home => (0..rows.len()).find(|i| stop(*i).is_some()),
        Key::End => (0..rows.len()).rev().find(|i| stop(*i).is_some()),
        Key::ArrowLeft if !open => (0..current)
            .rev()
            .find(|i| stop(*i).is_some_and(|(d, _)| d < depth)),
        Key::ArrowRight if open => below.filter(|i| stop(*i).is_some_and(|(d, _)| d > depth)),
        // Left on an open row, right on a closed one, or Enter.
        _ => {
            match &rows[current] {
                Row::Folder { path, .. } => state.set_folder_expanded(path, !open),
                Row::Conn { conn, .. } => toggle_connection(conn, open, state, source, actions),
                Row::Node { conn, node, .. } => {
                    let action = (key == Key::Enter)
                        .then(|| open_action(conn, node, source))
                        .flatten();
                    match action {
                        Some(action) => actions.push(action),
                        None if node.has_children => {
                            toggle_node(conn, node, open, state, source, actions);
                        }
                        None => {}
                    }
                }
                _ => {}
            }
            None
        }
    }?;
    select_row(&rows[target], state);
    Some(target)
}

fn select_row(row: &Row<'_>, state: &mut TreeState) {
    state.selected = None;
    state.selected_folder = None;
    match row {
        Row::Folder { path, .. } => state.selected_folder = Some(path.clone()),
        Row::Conn { conn, .. } => state.selected = Some((conn.id.to_string(), ROOT.clone())),
        Row::Node { conn, node, .. } => {
            state.selected = Some((conn.to_string(), node.path.clone()));
        }
        _ => {}
    }
}

/// Opens a closed node, loading its children when needed, or closes it.
fn toggle_node(
    conn: &str,
    node: &Node,
    open: bool,
    state: &mut TreeState,
    source: &dyn SchemaSource,
    actions: &mut Vec<TreeAction>,
) {
    state.set_expanded(conn, &node.path, !open);
    if !open && node.kind == NodeKind::Database {
        state.follow(conn, node.path.clone());
    }
    if !open && matches!(source.children(conn, &node.path), Children::NotLoaded) {
        actions.push(TreeAction::Expand {
            conn: conn.to_string(),
            path: node.path.clone(),
        });
    }
}

/// The inline rename field, when `node` is being renamed; true when it was drawn.
fn rename_field(
    ui: &mut egui::Ui,
    conn: &str,
    node: &Node,
    state: &mut TreeState,
    actions: &mut Vec<TreeAction>,
) -> bool {
    let Some((c, path, text)) = &mut state.renaming else {
        return false;
    };
    if c != conn || *path != node.path {
        return false;
    }
    let response = crate::text_menu::text_edit(
        ui,
        TextEdit::singleline(text)
            .desired_width(180.0)
            .hint_text("new name"),
    );
    if !response.has_focus() && !response.lost_focus() {
        response.request_focus();
    }
    let (enter, escape) = ui.input(|i| (i.key_pressed(Key::Enter), i.key_pressed(Key::Escape)));
    if response.lost_focus() || escape {
        let to = text.trim().to_string();
        if enter && !escape && !to.is_empty() && to != node.name {
            actions.push(TreeAction::RenameObject {
                conn: conn.to_string(),
                node: node.clone(),
                to,
            });
        }
        state.renaming = None;
    }
    true
}

/// The kinds that can be created: one entry when there is one, else the "New" submenu.
/// Returns the chosen kind.
fn new_menu(ui: &mut egui::Ui, kinds: &[ObjectKind]) -> Option<ObjectKind> {
    if let [kind] = kinds {
        let label = format!("New {}", kind_label(*kind).to_lowercase());
        return icons::menu_item(ui, icons::ADD, &label)
            .clicked()
            .then_some(*kind);
    }
    let mut chosen = None;
    if !kinds.is_empty() {
        icons::menu_button(ui, icons::ADD, "New", |ui| {
            for kind in kinds {
                if icons::menu_item(ui, icons::for_object(*kind), kind_label(*kind)).clicked() {
                    chosen = Some(*kind);
                }
            }
        });
    }
    chosen
}

/// The object entries of a node's context menu, as `menu` allows them.
fn object_menu(
    ui: &mut egui::Ui,
    conn: &str,
    node: &Node,
    state: &mut TreeState,
    menu: &NodeMenu,
    actions: &mut Vec<TreeAction>,
) {
    // "Open editor" is drawn above, ahead of the data actions.
    if menu.new.is_empty()
        && !menu.new_collection
        && menu.generate.is_empty()
        && !menu.rename
        && !menu.truncate
        && !menu.refresh_view
        && !menu.drop
    {
        return;
    }
    ui.separator();
    let action = |a: TreeAction, actions: &mut Vec<TreeAction>, ui: &mut egui::Ui| {
        actions.push(a);
        ui.close();
    };
    let (c, n) = (conn.to_string(), node.clone());
    if menu.new_collection && icons::menu_item(ui, icons::ADD, "New collection…").clicked() {
        action(
            TreeAction::NewCollection {
                conn: c.clone(),
                node: n.clone(),
            },
            actions,
            ui,
        );
    }
    if let Some(kind) = new_menu(ui, &menu.new) {
        action(
            TreeAction::NewObject {
                conn: c.clone(),
                node: Some(n.clone()),
                kind,
            },
            actions,
            ui,
        );
    }
    if !menu.generate.is_empty() {
        icons::menu_button(ui, icons::QUERY, "Generate SQL", |ui| {
            for template in &menu.generate {
                if icons::menu_item(
                    ui,
                    icons::for_template(*template),
                    crate::objects::template_label(*template),
                )
                .clicked()
                {
                    action(
                        TreeAction::GenerateSql {
                            conn: c.clone(),
                            node: n.clone(),
                            template: *template,
                        },
                        actions,
                        ui,
                    );
                }
            }
        });
        if menu.generate.contains(&SqlTemplate::Create)
            && icons::menu_item(ui, icons::COPY, "Copy DDL").clicked()
        {
            action(
                TreeAction::CopyDdl {
                    conn: c.clone(),
                    node: n.clone(),
                },
                actions,
                ui,
            );
        }
    }
    let rename = rename_shortcut(ui);
    if menu.rename && menu::item(ui, icons::EDIT, "Rename", rename.as_deref()).clicked() {
        state.selected = Some((c.clone(), n.path.clone()));
        state.selected_folder = None;
        state.renaming = Some((c.clone(), n.path.clone(), n.name.clone()));
        ui.close();
    }
    if menu.refresh_view
        && icons::menu_item(ui, icons::REFRESH, "Refresh materialized view").clicked()
    {
        action(
            TreeAction::RefreshView {
                conn: c.clone(),
                node: n.clone(),
            },
            actions,
            ui,
        );
    }
    let others =
        !menu.new.is_empty() || !menu.generate.is_empty() || menu.rename || menu.refresh_view;
    if others && (menu.truncate || menu.drop) {
        menu::separator(ui);
    }
    if menu.truncate && menu::danger_item(ui, icons::TRUNCATE, "Truncate…").clicked() {
        action(
            TreeAction::Truncate {
                conn: c.clone(),
                node: n.clone(),
            },
            actions,
            ui,
        );
    }
    if menu.drop && menu::danger_item(ui, icons::DELETE, "Drop…").clicked() {
        action(TreeAction::DropObject { conn: c, node: n }, actions, ui);
    }
}
