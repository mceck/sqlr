//! The DDL tab: the `CREATE` statement of an explorer object, read-only, with "Open in new
//! editor tab" and "Copy". The statement is written by the engine (`Engine::load_ddl`).

use egui::RichText;
use sqlr_core::{Node, NodeKind, SqlSyntax};
use sqlr_engine::{Engine, JobId, JobOutcome, SessionKey};
use sqlr_ui::theme::{self, Spacing, icons};
use sqlr_ui::{ToastKind, sql_view};

use crate::app::{SqlrApp, tab_mut};
use crate::closed_tabs::ClosedTab;

/// Where the tab's statement is.
#[derive(Clone, Debug, PartialEq)]
pub enum DdlState {
    Loading,
    Ready(String),
    Failed(String),
}

pub struct DdlTab {
    pub conn: String,
    pub node: Node,
    /// The object's database, when the connection spans several.
    database: Option<String>,
    pub state: DdlState,
    /// The engine job writing the statement, until it ends.
    job: Option<JobId>,
    formatted: bool,
}

/// A DDL tab's toolbar action.
#[derive(Clone, Debug, PartialEq)]
pub enum DdlAction {
    OpenInEditor(String),
    Copied,
    Reload,
}

/// Split a table definition at top-level column commas, preserving quoted text and nested
/// type/default expressions through the driver's lexer.
fn formatted_ddl(syntax: &SqlSyntax, text: &str) -> String {
    // The server or the generator laid it out, one column per line.
    if text
        .find('(')
        .is_some_and(|at| text[at + 1..].starts_with('\n'))
    {
        return text.to_string();
    }
    let text = sqlr_core::format_sql(syntax, text, &sqlr_core::FormatOptions::default());
    if !text
        .trim_start()
        .to_ascii_uppercase()
        .starts_with("CREATE TABLE")
    {
        return text;
    }
    let mut tokens = Vec::new();
    let end = syntax.lex(&text, sqlr_core::LexState::Normal, &mut tokens);
    if end.state != sqlr_core::LexState::Normal {
        return text;
    }
    let mut depth = 0;
    let mut at = 0;
    let mut out = String::new();
    for token in tokens
        .iter()
        .filter(|t| t.kind == sqlr_core::TokenKind::Punct)
    {
        match &text[token.start..token.end] {
            "(" => {
                if depth == 0 {
                    out.push_str(text[..token.start].trim_end());
                    out.push_str(" (\n    ");
                    at = token.end;
                }
                depth += 1;
            }
            "," if depth == 1 => {
                out.push_str(text[at..token.end].trim());
                out.push_str("\n    ");
                at = token.end;
            }
            ")" if depth > 0 => {
                depth -= 1;
                if depth == 0 {
                    out.push_str(text[at..token.start].trim());
                    out.push_str("\n)");
                    out.push_str(&text[token.end..]);
                    return out;
                }
            }
            _ => {}
        }
    }
    text
}

impl DdlTab {
    pub fn open(engine: &Engine, conn: &str, node: Node) -> Self {
        let job = engine.load_ddl(&SessionKey::meta(conn), node.clone());
        Self {
            conn: conn.to_string(),
            database: engine.object_ref(conn, &node).and_then(|o| o.database),
            node,
            state: DdlState::Loading,
            job: Some(job),
            formatted: false,
        }
    }

    pub fn title(&self) -> String {
        format!("DDL · {}", self.node.name)
    }

    /// Writes the statement again (the object may have changed).
    pub fn reload(&mut self, engine: &Engine) {
        if let Some(id) = self.job.take() {
            engine.forget_job(id);
        }
        *self = Self::open(engine, &self.conn, self.node.clone());
    }

    /// Takes the job's outcome once it ended.
    fn poll(&mut self, engine: &Engine) {
        let Some(id) = self.job else {
            return;
        };
        let state = engine.job(id);
        if state.as_ref().is_some_and(|s| s.outcome.is_none()) {
            return;
        }
        self.job = None;
        engine.forget_job(id);
        self.state = match state.and_then(|s| s.outcome) {
            Some(JobOutcome::Ddl(text)) => DdlState::Ready(text),
            Some(JobOutcome::Failed(e)) => DdlState::Failed(e.message),
            _ => DdlState::Failed("The DDL could not be written".into()),
        };
    }

    pub fn show(
        &mut self,
        ui: &mut egui::Ui,
        engine: &Engine,
        syntax: &SqlSyntax,
    ) -> Option<DdlAction> {
        self.poll(engine);
        if !self.formatted
            && let DdlState::Ready(text) = &mut self.state
        {
            // A routine reads as its author wrote it.
            if !matches!(
                self.node.kind,
                NodeKind::Function | NodeKind::Procedure | NodeKind::Trigger | NodeKind::Event
            ) {
                *text = formatted_ddl(syntax, text);
            }
            self.formatted = true;
        }
        let palette = theme::palette(ui.ctx());
        let mut action = None;
        egui::Frame::NONE
            .fill(palette.bg_editor)
            .inner_margin(Spacing::M)
            .show(ui, |ui| {
                ui.set_min_size(ui.available_size());
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = Spacing::S;
                    let ready = match &self.state {
                        DdlState::Ready(text) => Some(text.clone()),
                        _ => None,
                    };
                    let enabled = ready.is_some();
                    if icons::button(ui, enabled, icons::SQL, None, "Open in new editor tab")
                        .clicked()
                        && let Some(text) = &ready
                    {
                        action = Some(DdlAction::OpenInEditor(text.clone()));
                    }
                    if icons::button(ui, enabled, icons::COPY, None, "Copy").clicked()
                        && let Some(text) = ready
                    {
                        ui.ctx().copy_text(text);
                        action = Some(DdlAction::Copied);
                    }
                    let idle = self.state != DdlState::Loading;
                    if icons::button(ui, idle, icons::REFRESH, None, "Refresh")
                        .on_hover_text("Read the DDL again")
                        .clicked()
                    {
                        action = Some(DdlAction::Reload);
                    }
                    ui.label(RichText::new("Read-only").color(palette.text_muted));
                });
                ui.add_space(Spacing::S);
                match &self.state {
                    DdlState::Loading => {
                        ui.horizontal(|ui| {
                            ui.spinner();
                            ui.label(RichText::new("Writing the DDL…").color(palette.text_muted));
                        });
                    }
                    DdlState::Failed(message) => {
                        let title = format!("Could not read the DDL of {}", self.node.name);
                        if sqlr_ui::empty_state(ui, &title, message, Some("Retry")) {
                            action = Some(DdlAction::Reload);
                        }
                    }
                    DdlState::Ready(text) => {
                        let height = ui.available_height();
                        let id = format!("ddl_{}_{:?}", self.conn, self.node.path);
                        sql_view(ui, &id, text, syntax, height);
                    }
                }
            });
        action
    }
}

impl SqlrApp {
    /// Where the DDL tab of `node` is, when one is open.
    pub(crate) fn ddl_tab(&self, conn: &str, node: &sqlr_core::Node) -> Option<egui_dock::TabPath> {
        self.dock.find_tab_from(|t| {
            t.ddl
                .as_ref()
                .is_some_and(|d| d.conn == conn && d.node.path == node.path)
        })
    }

    /// Opens (or focuses) the DDL tab of `node`.
    pub(crate) fn open_ddl(&mut self, conn: &str, node: &sqlr_core::Node) {
        if self.wake_restored(|t| {
            matches!(t, ClosedTab::Ddl { conn: c, node: n } if c == conn && n.path == node.path)
        }) {
            return;
        }
        if let Some(path) = self.ddl_tab(conn, node) {
            self.focus_path(path);
            return;
        }
        let ddl = DdlTab::open(&self.engine, conn, node.clone());
        let key = self.new_tab(Some(ddl.title()), Some(conn.to_string()), "");
        if let Some(tab) = tab_mut(&mut self.dock, key) {
            tab.ddl = Some(Box::new(ddl));
        }
    }

    /// Handles a DDL tab's toolbar action.
    pub(crate) fn ddl_action(&mut self, key: u64, action: DdlAction) {
        match action {
            DdlAction::OpenInEditor(text) => {
                let Some((conn, database, name)) = self
                    .tab(key)
                    .and_then(|t| t.ddl.as_deref())
                    .map(|d| (d.conn.clone(), d.database.clone(), d.node.name.clone()))
                else {
                    return;
                };
                self.open_sql_tab(format!("{name}.sql"), &conn, database, &text);
            }
            DdlAction::Copied => self.notify_as(ToastKind::Success, "DDL copied"),
            DdlAction::Reload => {
                let engine = &self.engine;
                if let Some(ddl) = tab_mut(&mut self.dock, key).and_then(|t| t.ddl.as_deref_mut()) {
                    ddl.reload(engine);
                }
            }
        }
    }

    /// The statement of the last DDL tab (in dock order), once written.
    #[doc(hidden)]
    pub fn ddl_text(&self) -> Option<String> {
        self.dock
            .iter_all_tabs()
            .filter_map(|(_, t)| t.ddl.as_deref())
            .last()
            .and_then(|d| match &d.state {
                DdlState::Ready(text) => Some(text.clone()),
                _ => None,
            })
    }
}

#[cfg(test)]
mod tests {
    use sqlr_core::{NodeKind, NodePath};

    use super::*;

    fn table_node() -> Node {
        Node {
            path: NodePath(vec!["s".into(), "tables".into(), "t".into()]),
            name: "t".into(),
            kind: NodeKind::Table,
            has_children: true,
            detail: None,
        }
    }

    #[test]
    fn a_failed_ddl_can_be_tried_again() {
        use egui_kittest::kittest::Queryable;
        let (app, _dir) = crate::palette::tests::bare_app();
        let mut tab = DdlTab {
            conn: "c1".into(),
            node: table_node(),
            database: None,
            state: DdlState::Failed("table t not found".into()),
            job: None,
            formatted: false,
        };
        let mut h = egui_kittest::Harness::new_ui_state(
            |ui, action: &mut Option<DdlAction>| {
                let done = tab.show(ui, &app.engine, &SqlSyntax::ansi());
                *action = action.take().or(done);
            },
            None,
        );
        h.get_by_label("Could not read the DDL of t");
        h.get_by_label("table t not found");
        h.get_by_label("Retry").click();
        h.run_steps(3);
        assert_eq!(*h.state(), Some(DdlAction::Reload));
    }

    #[test]
    fn a_ddl_opens_in_an_editor_on_the_objects_database() {
        let (mut app, _dir) = crate::palette::tests::bare_app();
        app.open_ddl("c1", &table_node());
        let ddl = app.active_key().unwrap();
        app.tab(ddl).unwrap().ddl.as_mut().unwrap().database = Some("other".into());
        app.ddl_action(ddl, DdlAction::OpenInEditor("CREATE TABLE t ()".into()));
        let editor = app.active_key().unwrap();
        assert_eq!(app.tab(editor).unwrap().database.as_deref(), Some("other"));
    }

    #[test]
    fn a_definition_the_server_laid_out_is_left_alone() {
        let syntax = SqlSyntax::ansi();
        let text = "CREATE TABLE t\n(\n    a Int32,\n    INDEX i a TYPE set(100)\n)\nENGINE = Log;";
        assert_eq!(formatted_ddl(&syntax, text), text);
        assert_eq!(
            formatted_ddl(&syntax, "create table t(a int, b int)"),
            "CREATE TABLE t (\n    a int,\n    b int\n)"
        );
    }

    #[test]
    fn reopening_a_ddl_tab_in_another_group_focuses_it() {
        let (mut app, _dir) = crate::palette::tests::bare_app();
        app.dock = egui_dock::DockState::new(vec![]);
        let first = app.new_tab(Some("first".into()), None, "");
        let node = table_node();
        app.open_ddl("c1", &node);
        let ddl = app.active_key().unwrap();
        assert_ne!(ddl, first);

        // Move the DDL tab to a second group, then focus the first tab.
        let path = app.dock.find_tab_from(|t| t.key == ddl).unwrap();
        let tab = app.dock.remove_tab(path).unwrap();
        app.dock
            .main_surface_mut()
            .split_right(egui_dock::NodeIndex::root(), 0.5, vec![tab]);
        app.focus_tab(first);
        assert_eq!(app.active_key(), Some(first));

        // Opening the same DDL again focuses the tab that is already open.
        app.open_ddl("c1", &node);
        assert_eq!(app.active_key(), Some(ddl));
    }
}
