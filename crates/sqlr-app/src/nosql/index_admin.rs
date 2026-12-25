//! Index administration of document databases from the explorer: "New ▸ Index" on a
//! MongoDB collection (keys and directions, unique, TTL, partial filter) or on
//! Elasticsearch's Indices folder (an index with settings and mappings JSON), "New
//! collection" and "Rename" on MongoDB, and "Drop…"
//! on a MongoDB index or collection, or an Elasticsearch index. The statements are the connection's own
//! (`createIndex`, `PUT /index`, …), run as jobs; creating follows the profile's
//! confirmation, dropping always asks.

use egui::{ComboBox, TextEdit, WidgetInfo, WidgetType};
use sqlr_core::{
    DocTarget, IndexDirection, MongoIndexSpec, Node, NodeKind, NodePath, ObjectKind, QueryLanguage,
    es_create_index, es_drop_index, mongo_create_collection, mongo_create_index,
    mongo_drop_collection, mongo_drop_index, mongo_rename_collection,
};
use sqlr_engine::{Engine, JobId, JobOutcome};
use sqlr_ui::NodeMenu;
use sqlr_ui::ToastKind;
use sqlr_ui::theme::{self, Spacing};

use super::DocCommand;
use crate::app::SqlrApp;

/// The explorer menu entries of a document connection's node: index creation and drops.
pub(crate) fn node_menu(engine: &Engine, conn: &str, node: &Node) -> NodeMenu {
    // A read-only explorer session changes no indexes (as for the admin panels).
    let read_only = engine
        .transaction(&sqlr_engine::SessionKey::meta(conn))
        .is_none_or(|t| t.read_only);
    match engine.doc_language(conn) {
        Some(language) => menu_for(language, node, read_only),
        None => NodeMenu::default(),
    }
}

/// The index entries of `node` for a connection speaking `language`; none while the
/// session is read-only.
fn menu_for(language: QueryLanguage, node: &Node, read_only: bool) -> NodeMenu {
    if read_only {
        return NodeMenu::default();
    }
    let segs = node.path.segments();
    let mut menu = NodeMenu::default();
    let (new, drop) = match language {
        QueryLanguage::MongoShell => {
            // Collections only: not views, not system collections.
            let collection = node.kind == NodeKind::Table
                && segs.len() == 3
                && segs.get(1).map(String::as_str) == Some("collections");
            // Every collection keeps the index of its `_id`.
            let index = node.kind == NodeKind::Index && node.name != "_id_";
            menu.rename = collection;
            menu.new_collection = match segs {
                [_] => node.kind == NodeKind::Database,
                [_, folder] => folder == "collections",
                _ => false,
            };
            (collection, collection || index)
        }
        QueryLanguage::EsConsole => (
            node.kind == NodeKind::Folder && segs == ["indices"],
            node.kind == NodeKind::Table && segs.first().map(String::as_str) == Some("indices"),
        ),
        _ => (false, false),
    };
    NodeMenu {
        new: if new {
            vec![ObjectKind::Index]
        } else {
            Vec::new()
        },
        drop,
        ..menu
    }
}

/// The path of the node `path` is under.
fn parent_of(path: &NodePath) -> NodePath {
    let segments = path.segments();
    segments[..segments.len().saturating_sub(1)]
        .iter()
        .fold(NodePath::root(), |p, s| p.child(s))
}

enum Form {
    Collection {
        database: String,
        name: String,
    },
    Mongo {
        target: DocTarget,
        keys: Vec<(String, IndexDirection)>,
        name: String,
        unique: bool,
        ttl: Option<i64>,
        partial: String,
    },
    Es {
        name: String,
        settings: String,
        mappings: String,
    },
}

struct CreateDialog {
    conn: String,
    form: Form,
    refresh: NodePath,
    error: Option<String>,
    /// The first field takes the keyboard when the dialog opens.
    focus: bool,
}

struct DropDialog {
    /// "Drop index", "Drop collection", …
    title: &'static str,
    question: String,
    command: DocCommand,
}

/// A statement running: the explorer path to read again once it worked.
struct AdminJob {
    id: JobId,
    conn: String,
    refresh: NodePath,
    creates: bool,
    done: String,
}

#[derive(Default)]
pub(crate) struct IndexAdmin {
    create: Option<CreateDialog>,
    /// The form of the index being created: it comes back with the error if that fails.
    submitted: Option<CreateDialog>,
    drop: Option<DropDialog>,
    jobs: Vec<AdminJob>,
}

fn labeled_field(
    ui: &mut egui::Ui,
    text: &mut String,
    label: &str,
    hint: &str,
    width: f32,
) -> egui::Response {
    let edit = TextEdit::singleline(text)
        .hint_text(hint)
        .desired_width(width);
    let response = ui.add(edit);
    response.widget_info(|| WidgetInfo::labeled(WidgetType::TextEdit, true, label));
    response
}

fn json_field(ui: &mut egui::Ui, text: &mut String, label: &str, example: &str) {
    ui.label(label);
    let response = ui.add(
        TextEdit::multiline(text)
            .code_editor()
            .hint_text(example)
            .desired_rows(4)
            .desired_width(f32::INFINITY),
    );
    response.widget_info(|| WidgetInfo::labeled(WidgetType::TextEdit, true, label));
}

impl CreateDialog {
    /// The statement to run, or why the form is not complete.
    fn statement(&self) -> Result<(Option<String>, String), sqlr_core::DocAdminError> {
        match &self.form {
            Form::Collection { database, name } => {
                Ok((Some(database.clone()), mongo_create_collection(name)?))
            }
            Form::Mongo {
                target,
                keys,
                name,
                unique,
                ttl,
                partial,
            } => {
                let spec = MongoIndexSpec {
                    keys: keys.clone(),
                    name: name.clone(),
                    unique: *unique,
                    ttl_seconds: *ttl,
                    partial_filter: partial.clone(),
                };
                Ok((target.database.clone(), mongo_create_index(target, &spec)?))
            }
            Form::Es {
                name,
                settings,
                mappings,
            } => Ok((None, es_create_index(name.trim(), settings, mappings)?)),
        }
    }

    /// Draws the form; `Some(true)` on "Create", `Some(false)` on "Cancel".
    fn ui(&mut self, ui: &mut egui::Ui) {
        let focus = std::mem::take(&mut self.focus);
        match &mut self.form {
            Form::Collection { name, .. } => {
                ui.horizontal(|ui| {
                    ui.label("Name");
                    let input = labeled_field(ui, name, "Collection name", "", 240.0);
                    if focus {
                        input.request_focus();
                    }
                });
            }
            Form::Mongo {
                keys,
                name,
                unique,
                ttl,
                partial,
                ..
            } => {
                theme::section_title(ui, "Indexed fields");
                theme::hint(
                    ui,
                    "Add fields in index order and choose ascending or descending for each.",
                );
                ui.add_space(Spacing::M);
                let mut remove = None;
                for (i, (field, direction)) in keys.iter_mut().enumerate() {
                    ui.horizontal(|ui| {
                        let label = format!("Key {}", i + 1);
                        let input = labeled_field(ui, field, &label, "field or a.b", 200.0);
                        if i == 0 && focus {
                            input.request_focus();
                        }
                        ComboBox::from_id_salt(("index_dir", i))
                            .selected_text(direction.label())
                            .show_ui(ui, |ui| {
                                for d in IndexDirection::ALL {
                                    ui.selectable_value(direction, d, d.label());
                                }
                            });
                        if i > 0 && ui.button("Remove").clicked() {
                            remove = Some(i);
                        }
                    });
                }
                if let Some(i) = remove {
                    keys.remove(i);
                }
                if ui.button("Add field").clicked() {
                    keys.push((String::new(), IndexDirection::Asc));
                }
                ui.add_space(Spacing::S);
                ui.horizontal(|ui| {
                    ui.label("Name");
                    labeled_field(ui, name, "Index name", "named after its fields", 200.0);
                });
                ui.checkbox(unique, "Unique");
                let mut expires = ttl.is_some();
                ui.horizontal(|ui| {
                    ui.checkbox(&mut expires, "Expire documents after (seconds)");
                    if expires {
                        let mut secs = ttl.unwrap_or(3600);
                        ui.add(egui::DragValue::new(&mut secs).range(0..=i64::MAX));
                        *ttl = Some(secs);
                    } else {
                        *ttl = None;
                    }
                });
                json_field(
                    ui,
                    partial,
                    "Partial filter (a document; optional)",
                    r#"{"age": {"$gt": 18}}"#,
                );
            }
            Form::Es {
                name,
                settings,
                mappings,
            } => {
                ui.horizontal(|ui| {
                    ui.label("Name");
                    let input = labeled_field(ui, name, "Index name", "", 240.0);
                    if focus {
                        input.request_focus();
                    }
                });
                json_field(
                    ui,
                    settings,
                    "Settings (JSON; optional)",
                    r#"{"number_of_shards": 1}"#,
                );
                json_field(
                    ui,
                    mappings,
                    "Mappings (JSON; optional)",
                    r#"{"properties": {"name": {"type": "keyword"}}}"#,
                );
            }
        }
        if let Some(e) = &self.error {
            ui.colored_label(theme::palette(ui.ctx()).error, e);
        }
    }
}

impl SqlrApp {
    /// "New ▸ Index" on `node` of a document connection.
    pub(crate) fn open_index_dialog(&mut self, conn: &str, node: &Node) {
        let form = match self.engine.doc_language(conn) {
            Some(QueryLanguage::EsConsole) => Form::Es {
                name: String::new(),
                settings: String::new(),
                mappings: String::new(),
            },
            Some(QueryLanguage::MongoShell) => {
                let Some((target, _)) = self.engine.open_doc_target(conn, &node.path, 0) else {
                    return;
                };
                Form::Mongo {
                    target,
                    keys: vec![(String::new(), IndexDirection::Asc)],
                    name: String::new(),
                    unique: false,
                    ttl: None,
                    partial: String::new(),
                }
            }
            _ => return,
        };
        self.index_admin.create = Some(CreateDialog {
            conn: conn.to_string(),
            form,
            refresh: node.path.clone(),
            error: None,
            focus: true,
        });
    }

    /// "New collection…" on a database or its Collections folder.
    pub(crate) fn open_collection_dialog(&mut self, conn: &str, node: &Node) {
        let Some(database) = node.path.segments().first() else {
            return;
        };
        self.index_admin.create = Some(CreateDialog {
            conn: conn.to_string(),
            form: Form::Collection {
                database: database.clone(),
                name: String::new(),
            },
            refresh: node.path.clone(),
            error: None,
            focus: true,
        });
    }

    /// Renames the collection of `node`, following the profile's confirmation.
    pub(crate) fn rename_collection(&mut self, conn: &str, node: &Node, to: &str) {
        let Some(database) = node.path.segments().first() else {
            return;
        };
        match mongo_rename_collection(database, &node.name, to) {
            Ok(text) => self.run_doc_command(
                0,
                DocCommand::CreateIndex {
                    conn: conn.to_string(),
                    database: Some("admin".into()),
                    text,
                    refresh: parent_of(&node.path),
                    done: format!("Renamed {} to {}", node.name, to.trim()),
                },
            ),
            Err(e) => self.notify_as(ToastKind::Error, e.to_string()),
        }
    }

    /// "Drop…" on an index node: asks first, always.
    pub(crate) fn ask_drop_index(&mut self, conn: &str, node: &Node) {
        let refresh = parent_of(&node.path);
        let (title, question, database, text) = match self.engine.doc_language(conn) {
            Some(QueryLanguage::MongoShell) => {
                let Some((target, _)) = self.engine.open_doc_target(conn, &node.path, 0) else {
                    return;
                };
                let database = target.database.clone();
                if node.kind == NodeKind::Index {
                    (
                        "Drop index",
                        format!("Drop index {} of {}?", node.name, target.collection),
                        database,
                        mongo_drop_index(&target, &node.name),
                    )
                } else {
                    (
                        "Drop collection",
                        format!(
                            "Drop collection {} and all its documents?",
                            target.collection
                        ),
                        database,
                        mongo_drop_collection(&target),
                    )
                }
            }
            Some(QueryLanguage::EsConsole) => match es_drop_index(&node.name) {
                Ok(text) => (
                    "Drop index",
                    format!("Drop index {} and all its documents?", node.name),
                    None,
                    text,
                ),
                Err(e) => {
                    self.notify(e.to_string());
                    return;
                }
            },
            _ => return,
        };
        self.index_admin.drop = Some(DropDialog {
            title,
            question,
            command: DocCommand::DropIndex {
                conn: conn.to_string(),
                database,
                text,
                refresh,
                done: "Dropped".into(),
            },
        });
    }

    pub(crate) fn track_admin_job(
        &mut self,
        id: JobId,
        conn: String,
        refresh: NodePath,
        creates: bool,
        done: String,
    ) {
        self.index_admin.jobs.push(AdminJob {
            id,
            conn,
            refresh,
            creates,
            done,
        });
    }

    /// The index dialogs, and the statements they started.
    pub(crate) fn index_admin_ui(&mut self, ctx: &egui::Context) {
        let mut finished = Vec::new();
        let engine = &self.engine;
        let jobs = std::mem::take(&mut self.index_admin.jobs);
        for job in jobs {
            if let Some(j) = engine.job(job.id) {
                match j.outcome {
                    Some(outcome) => finished.push((job, outcome)),
                    None => self.index_admin.jobs.push(job),
                }
            }
        }
        for (job, outcome) in finished {
            self.engine.forget_job(job.id);
            let submitted = self
                .index_admin
                .submitted
                .take_if(|_| job.creates && self.index_admin.create.is_none());
            match outcome {
                JobOutcome::Done => {
                    self.engine.refresh(&job.conn, job.refresh);
                    self.notify_as(ToastKind::Success, job.done);
                }
                JobOutcome::Failed(e) => match submitted {
                    // The form comes back with everything typed in it.
                    Some(mut dialog) => {
                        dialog.error = Some(e.message);
                        self.index_admin.create = Some(dialog);
                    }
                    None => self.notify_as(ToastKind::Error, format!("Failed: {}", e.message)),
                },
                _ => self.notify_as(ToastKind::Info, "Cancelled".to_string()),
            }
        }
        if let Some(dialog) = &mut self.index_admin.create {
            let title = match &dialog.form {
                Form::Collection { database, .. } => format!("New collection in {database}"),
                Form::Mongo { target, .. } => format!("New index on {}", target.collection),
                Form::Es { .. } => "New index".to_string(),
            };
            let icon = match &dialog.form {
                Form::Collection { .. } => theme::icons::TABLE,
                _ => theme::icons::KEY,
            };
            let response = theme::Dialog::new("create_index", icon, &title)
                .subtitle(match &dialog.form {
                    Form::Collection { .. } => "An empty collection, without documents",
                    Form::Mongo { .. } => {
                        "Choose the indexed fields and review optional index settings"
                    }
                    Form::Es { .. } => "Name the index; its settings and mappings are optional",
                })
                .width(580.0)
                .show(ctx, |d| {
                    d.body(|ui| dialog.ui(ui));
                    d.footer(|f| {
                        let create = f.primary("Create", None);
                        f.cancel();
                        create
                    })
                });
            let answer = if response.inner {
                Some(true)
            } else if response.closed {
                Some(false)
            } else {
                None
            };
            match answer {
                Some(false) => self.index_admin.create = None,
                Some(true) => match dialog.statement() {
                    Err(e) => dialog.error = Some(e.to_string()),
                    Ok((database, text)) => {
                        let command = DocCommand::CreateIndex {
                            conn: dialog.conn.clone(),
                            database,
                            text,
                            refresh: dialog.refresh.clone(),
                            done: match &dialog.form {
                                Form::Collection { .. } => "Collection created",
                                _ => "Index created",
                            }
                            .into(),
                        };
                        dialog.error = None;
                        self.index_admin.submitted = self.index_admin.create.take();
                        self.run_doc_command(0, command);
                    }
                },
                None => {}
            }
        }
        if let Some(dialog) = &self.index_admin.drop {
            let spec = crate::confirm::ConfirmSpec::new(
                egui::Id::new("drop_index"),
                theme::icons::DROP,
                dialog.title,
                "Drop",
            );
            let answer = crate::confirm::confirm_modal(
                ctx,
                spec,
                |ui| {
                    ui.label(&dialog.question);
                },
                |_| {},
            );
            if let Some(yes) = answer
                && let Some(dialog) = self.index_admin.drop.take()
                && yes
            {
                self.apply_doc(0, dialog.command);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn node(segs: &[&str], kind: NodeKind) -> Node {
        Node {
            path: segs.iter().fold(NodePath::root(), |p, s| p.child(s)),
            name: segs.last().unwrap().to_string(),
            kind,
            has_children: false,
            detail: None,
        }
    }

    #[test]
    fn new_index_only_on_collections() {
        let mongo =
            |segs: &[&str], kind| menu_for(QueryLanguage::MongoShell, &node(segs, kind), false);
        assert_eq!(
            mongo(&["app", "collections", "users"], NodeKind::Table).new,
            [ObjectKind::Index]
        );
        assert!(mongo(&["app", "views", "v"], NodeKind::View).new.is_empty());
        assert!(
            mongo(&["app", "system", "system.views"], NodeKind::Table)
                .new
                .is_empty(),
            "system collections are not administered"
        );
        assert!(mongo(&["app", "collections", "users", "email_1"], NodeKind::Index).drop);
        assert!(!mongo(&["app", "collections", "users", "_id_"], NodeKind::Index).drop);
        assert!(mongo(&["app", "collections", "users"], NodeKind::Table).drop);
        assert!(!mongo(&["app", "system", "system.views"], NodeKind::Table).drop);
        let users = mongo(&["app", "collections", "users"], NodeKind::Table);
        assert!(users.rename && !users.new_collection);
        assert!(!mongo(&["app", "system", "system.views"], NodeKind::Table).rename);
        assert!(!mongo(&["app", "views", "v"], NodeKind::View).rename);
        assert!(mongo(&["app"], NodeKind::Database).new_collection);
        assert!(mongo(&["app", "collections"], NodeKind::Folder).new_collection);
        assert!(!mongo(&["app", "views"], NodeKind::Folder).new_collection);
        let es = |segs: &[&str], kind| menu_for(QueryLanguage::EsConsole, &node(segs, kind), false);
        assert_eq!(es(&["indices"], NodeKind::Folder).new, [ObjectKind::Index]);
        assert!(es(&["indices", "logs"], NodeKind::Table).drop);
        assert!(!es(&["aliases", "logs"], NodeKind::View).drop);
        assert!(!es(&["data_streams", "d"], NodeKind::Table).drop);
    }

    #[test]
    fn read_only_sessions_offer_no_index_changes() {
        let users = node(&["app", "collections", "users"], NodeKind::Table);
        let index = node(&["app", "collections", "users", "email_1"], NodeKind::Index);
        assert_eq!(
            menu_for(QueryLanguage::MongoShell, &users, true),
            NodeMenu::default()
        );
        assert!(!menu_for(QueryLanguage::MongoShell, &index, true).drop);
    }
}
