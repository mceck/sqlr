//! Schema compare (spec §8.6): pick two schemas of one kind of database, see the tree of
//! differences with a side-by-side DDL diff, exclude objects and open the migration script in
//! an editor tab bound to the target. Compare never writes to either database.

use std::collections::HashSet;

use egui::{Align, ComboBox, Layout, RichText, vec2};
use sqlr_core::{DiffKind, ObjectDiff, ObjectRef};
use sqlr_engine::{Engine, JobId, JobOutcome, SessionStatus};
use sqlr_ui::theme::{self, Spacing};
use sqlr_ui::{TreeAction, diff_tree, text_diff};

use crate::app::SqlrApp;
use crate::data_tools::DataTool;
use crate::transfer_wizard::ConnChoice;

/// What the dialog asks of the app.
pub(crate) enum CompareEvent {
    None,
    Close,
    /// Open `text` in an editor tab on `conn`, in `database` (the connection's own when
    /// `None`).
    OpenScript {
        conn: String,
        database: Option<String>,
        title: String,
        text: String,
    },
}

pub(crate) struct CompareDialog {
    s_conn: String,
    s_database: String,
    s_schema: String,
    t_conn: String,
    t_database: String,
    t_schema: String,
    job: Option<JobId>,
    diffs: Option<Vec<ObjectDiff>>,
    error: Option<String>,
    excluded: HashSet<ObjectRef>,
    selected: Option<usize>,
    /// The result covers tables and views only.
    tables_only: bool,
    /// Partitions in a third schema, which the result says nothing about.
    left_out: Vec<String>,
}

impl CompareDialog {
    /// A dialog with the source schema filled in (the explorer's "Compare with…"). The target
    /// proposed is another connection that is `connected`: one that is down would ask for its
    /// password as soon as the dialog opens.
    pub fn new(
        conns: &[ConnChoice],
        conn: Option<&str>,
        database: Option<String>,
        schema: Option<String>,
        connected: impl Fn(&str) -> bool,
    ) -> Self {
        let known = conn.filter(|id| conns.iter().any(|c| c.id == *id));
        let (database, schema) = match known {
            Some(_) => (database, schema),
            None => (None, None),
        };
        let first = known
            .map(str::to_string)
            .or_else(|| conns.first().map(|c| c.id.clone()))
            .unwrap_or_default();
        // The other side needs the same database; without one, another schema of this one.
        let driver = conns.iter().find(|c| c.id == first).map(|c| &c.driver);
        let other = conns
            .iter()
            .find(|c| c.id != first && Some(&c.driver) == driver && connected(&c.id))
            .map_or(first.clone(), |c| c.id.clone());
        let target = schema.clone().filter(|_| other != first);
        Self {
            s_conn: first,
            s_database: database.unwrap_or_default(),
            // The target's schema usually has the same name.
            t_schema: target.unwrap_or_default(),
            s_schema: schema.unwrap_or_default(),
            t_conn: other,
            t_database: String::new(),
            job: None,
            diffs: None,
            error: None,
            excluded: HashSet::new(),
            selected: None,
            tables_only: false,
            left_out: Vec::new(),
        }
    }

    /// The connections the dialog reads.
    pub fn needed_connections(&self) -> Vec<String> {
        let mut ids = vec![self.s_conn.clone()];
        if self.t_conn != self.s_conn {
            ids.push(self.t_conn.clone());
        }
        ids.into_iter().filter(|i| !i.is_empty()).collect()
    }

    fn side(conn: &str, database: &str, schema: &str) -> (String, Option<String>, String) {
        (
            conn.to_string(),
            Some(database.trim().to_string()).filter(|d| !d.is_empty()),
            schema.trim().to_string(),
        )
    }

    fn poll(&mut self, engine: &Engine) {
        let Some(id) = self.job else {
            return;
        };
        let Some(state) = engine.job(id) else {
            self.job = None;
            return;
        };
        let Some(outcome) = state.outcome else {
            return;
        };
        engine.forget_job(id);
        self.job = None;
        match outcome {
            JobOutcome::Compared { diffs, left_out } => {
                self.left_out = left_out;
                self.excluded.clear();
                self.selected = (!diffs.is_empty()).then_some(0);
                self.diffs = Some(diffs);
                self.tables_only = !engine.compares_programs(&self.t_conn);
            }
            JobOutcome::Failed(e) => self.error = Some(e.message),
            _ => {}
        }
    }

    fn conn_combo(ui: &mut egui::Ui, id: &str, conns: &[ConnChoice], current: &mut String) {
        let shown = conns
            .iter()
            .find(|c| c.id == *current)
            .map_or("choose a connection", |c| c.name.as_str());
        ComboBox::from_id_salt(id)
            .selected_text(shown)
            .width(ui.available_width())
            .show_ui(ui, |ui| {
                for c in conns {
                    if ui.selectable_label(*current == c.id, &c.name).clicked() {
                        *current = c.id.clone();
                    }
                }
            });
    }

    fn status(ui: &mut egui::Ui, engine: &Engine, id: &str) {
        let p = theme::palette(ui.ctx());
        match engine.session_status(id) {
            Some(SessionStatus::Connected(_)) => {
                ui.label(RichText::new("connected").small().color(p.success));
            }
            Some(SessionStatus::Failed(e)) => {
                ui.label(RichText::new(e.message).small().color(p.error));
            }
            Some(SessionStatus::Connecting) => {
                ui.label(RichText::new("connecting…").small().color(p.text_muted));
            }
            _ if !id.is_empty() => {
                ui.label(RichText::new("not connected").small().color(p.text_muted));
            }
            _ => {}
        }
    }

    pub fn show(
        &mut self,
        ctx: &egui::Context,
        engine: &Engine,
        conns: &[ConnChoice],
    ) -> CompareEvent {
        self.poll(engine);
        let mut event = CompareEvent::None;
        // Two definitions side by side take what the window has.
        let width = if self.diffs.as_ref().is_some_and(|d| !d.is_empty()) {
            (ctx.content_rect().width() - 80.0).clamp(900.0, 1400.0)
        } else {
            900.0
        };
        let response =
            theme::Dialog::new("compare_dialog", theme::icons::COMPARE, "Compare schemas")
                .subtitle("Compare a reference schema with the schema you want to update")
                .width(width)
                .show(ctx, |d| {
                    d.body(|ui| {
                        if self.diffs.is_none() {
                            self.header(ui, engine, conns);
                        }
                        if let Some(e) = &self.error {
                            ui.colored_label(theme::palette(ui.ctx()).error, e);
                        }
                        if self.diffs.is_some() {
                            self.results(ui, conns);
                        }
                    });
                    let blocked = self.compare_blocked(conns);
                    let script_blocked = self.script_blocked();
                    d.footer(|f| {
                        if self.diffs.is_some() {
                            if f.primary("Open migration script", script_blocked) {
                                event = self.open_script(engine, conns);
                            }
                            f.cancel_as("Close");
                            return;
                        }
                        if f.primary("Compare", blocked) {
                            self.error = None;
                            self.diffs = None;
                            self.job = Some(engine.compare_schemas(
                                Self::side(&self.s_conn, &self.s_database, &self.s_schema),
                                Self::side(&self.t_conn, &self.t_database, &self.t_schema),
                            ));
                        }
                        f.cancel();
                        if self.job.is_some() {
                            f.right().spinner();
                        }
                    });
                });
        if response.closed {
            return CompareEvent::Close;
        }
        event
    }

    /// Why Compare is disabled, if it is.
    fn compare_blocked(&self, conns: &[ConnChoice]) -> Option<&'static str> {
        let driver = |id: &str| conns.iter().find(|c| c.id == id).map(|c| &c.driver);
        if self.job.is_some() {
            Some("Comparing…")
        } else if self.s_conn.is_empty() {
            Some("Choose the source connection")
        } else if self.s_schema.trim().is_empty() {
            Some(match ConnChoice::schema_label(conns, &self.s_conn) {
                "Schema" => "Enter the source schema",
                _ => "Enter the source database",
            })
        } else if self.t_conn.is_empty() {
            Some("Choose the target connection")
        } else if self.t_schema.trim().is_empty() {
            Some(match ConnChoice::schema_label(conns, &self.t_conn) {
                "Schema" => "Enter the target schema",
                _ => "Enter the target database",
            })
        } else if driver(&self.s_conn) != driver(&self.t_conn) {
            Some("Choose two connections of the same kind of database")
        } else if Self::side(&self.s_conn, &self.s_database, &self.s_schema)
            == Self::side(&self.t_conn, &self.t_database, &self.t_schema)
        {
            Some("Source and target are the same schema: choose another one")
        } else {
            None
        }
    }

    fn header(&mut self, ui: &mut egui::Ui, engine: &Engine, conns: &[ConnChoice]) {
        if ui.button("Swap source and target").clicked() {
            std::mem::swap(&mut self.s_conn, &mut self.t_conn);
            std::mem::swap(&mut self.s_database, &mut self.t_database);
            std::mem::swap(&mut self.s_schema, &mut self.t_schema);
            self.diffs = None;
            self.error = None;
        }
        let muted = theme::palette(ui.ctx()).text_muted;
        ui.columns(2, |columns| {
            for (ui, (title, hint, id, conn, database, schema)) in columns.iter_mut().zip([
                (
                    "Source",
                    "Reference schema",
                    "cmp-source",
                    &mut self.s_conn,
                    &mut self.s_database,
                    &mut self.s_schema,
                ),
                (
                    "Target",
                    "Schema to update",
                    "cmp-target",
                    &mut self.t_conn,
                    &mut self.t_database,
                    &mut self.t_schema,
                ),
            ]) {
                egui::Frame::new()
                    .fill(theme::palette(ui.ctx()).bg_subtle)
                    .corner_radius(Spacing::RADIUS_M)
                    .inner_margin(egui::Margin::same(12))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        theme::section_title(ui, title);
                        theme::hint(ui, hint);
                        ui.add_space(Spacing::M);
                        theme::field_label(ui, "Connection");
                        let before = conn.clone();
                        Self::conn_combo(ui, id, conns, conn);
                        if *conn != before {
                            database.clear();
                        }
                        Self::status(ui, engine, conn);
                        let label = ConnChoice::schema_label(conns, conn);
                        // Where a database is a schema, one field names both.
                        if label == "Schema" {
                            theme::field_label(ui, "Database");
                            let names = crate::catalog_picker::database_names(engine, conn);
                            crate::catalog_picker::name(
                                ui,
                                &format!("{id}-database"),
                                database,
                                &names,
                                "The connection's default",
                                ui.available_width(),
                            );
                        }
                        theme::field_label(ui, label);
                        let names = crate::catalog_picker::schema_names(
                            engine,
                            conn,
                            (!database.is_empty()).then_some(database.as_str()),
                        );
                        crate::catalog_picker::name(
                            ui,
                            id,
                            schema,
                            &names,
                            if label == "Schema" {
                                "Schema name"
                            } else {
                                "Database name"
                            },
                            ui.available_width(),
                        );
                    });
            }
        });
        ui.add_space(Spacing::M);
        ui.label(
            RichText::new("Compare only reads: the migration script opens in an editor.")
                .small()
                .color(muted),
        );
    }

    /// Why there is no script to open, if so.
    fn script_blocked(&self) -> Option<&'static str> {
        let diffs = self.diffs.as_ref()?;
        if diffs.is_empty() {
            Some("There is nothing to change")
        } else if diffs.iter().all(|d| self.excluded.contains(&d.object)) {
            Some("Every object is left out: tick one")
        } else {
            None
        }
    }

    fn open_script(&mut self, engine: &Engine, conns: &[ConnChoice]) -> CompareEvent {
        let Some(diffs) = &self.diffs else {
            return CompareEvent::None;
        };
        let header = self.script_header(conns);
        match engine.migration_script(&self.t_conn, diffs, &self.excluded, &header) {
            Ok(text) => self.script_tab(conns, text),
            Err(e) => {
                self.error = Some(e.message);
                CompareEvent::None
            }
        }
    }

    /// The script's first line, naming both sides in full.
    fn script_header(&self, conns: &[ConnChoice]) -> String {
        let source = Self::side_name(conns, &self.s_conn, &self.s_database, &self.s_schema);
        let target = Self::side_name(conns, &self.t_conn, &self.t_database, &self.t_schema);
        let mut header = format!("-- Migration of {target} to match {source}");
        if let Some(note) = self.left_out_note() {
            header.push_str(". ");
            header.push_str(&note);
        }
        header.replace(['\n', '\r'], " ")
    }

    /// The tab of the script: in the target's database, the one the script changes.
    fn script_tab(&self, conns: &[ConnChoice], text: String) -> CompareEvent {
        let one = conns
            .iter()
            .any(|c| c.id == self.t_conn && c.database_is_schema);
        let database = if one {
            &self.t_schema
        } else {
            &self.t_database
        }
        .trim();
        CompareEvent::OpenScript {
            conn: self.t_conn.clone(),
            database: (!database.is_empty()).then(|| database.to_string()),
            title: format!("Migrate {}.sql", self.t_schema.trim()),
            text,
        }
    }

    /// "shop · main": one side as the result names it.
    fn side_name(conns: &[ConnChoice], conn: &str, database: &str, schema: &str) -> String {
        let conn = conns.iter().find(|c| c.id == conn);
        let name = conn.map_or("", |c| c.name.as_str());
        // Where the database is the schema, it is one name.
        let one = conn.is_some_and(|c| c.database_is_schema);
        [name, if one { "" } else { database }, schema]
            .iter()
            .map(|part| part.trim())
            .filter(|part| !part.is_empty())
            .collect::<Vec<_>>()
            .join(" · ")
    }

    fn left_out_note(&self) -> Option<String> {
        const NAMED: usize = 5;
        let names = &self.left_out;
        if names.is_empty() {
            return None;
        }
        let mut listed = names[..names.len().min(NAMED)].join(", ");
        if names.len() > NAMED {
            listed.push_str(&format!(" and {} more", names.len() - NAMED));
        }
        Some(format!(
            "Partitions in another schema are not compared: {listed}"
        ))
    }

    /// What the result says nothing about.
    fn not_compared(&self, ui: &mut egui::Ui) {
        if self.tables_only {
            theme::hint(
                ui,
                "Sequences, functions, procedures and triggers are not compared for this database.",
            );
        }
        if let Some(note) = self.left_out_note() {
            theme::hint(ui, &note);
        }
    }

    fn results(&mut self, ui: &mut egui::Ui, conns: &[ConnChoice]) {
        let p = theme::palette(ui.ctx());
        let source = Self::side_name(conns, &self.s_conn, &self.s_database, &self.s_schema);
        let target = Self::side_name(conns, &self.t_conn, &self.t_database, &self.t_schema);
        let mut change = false;
        ui.horizontal(|ui| {
            ui.label("To make");
            ui.label(RichText::new(&target).strong());
            ui.label("like");
            ui.label(RichText::new(&source).strong());
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                change = ui
                    .button("Change…")
                    .on_hover_text("Choose other schemas, or swap these")
                    .clicked();
            });
        });
        let Some(diffs) = &self.diffs else {
            return;
        };
        if diffs.is_empty() {
            ui.add_space(Spacing::M);
            ui.label(if self.tables_only {
                "Nothing to do: the tables and views are the same."
            } else {
                "Nothing to do: the schemas are the same."
            });
            self.not_compared(ui);
        } else {
            let counts = |kind: DiffKind| diffs.iter().filter(|d| d.kind == kind).count();
            ui.label(
                RichText::new(format!(
                    "{} to create, {} to change, {} to drop",
                    counts(DiffKind::Added),
                    counts(DiffKind::Changed),
                    counts(DiffKind::Removed)
                ))
                .color(p.text_muted),
            );
            self.not_compared(ui);
            ui.add_space(Spacing::M);
            // A scrolled body has no height limit: size the panes from the window.
            let height = (ui.ctx().content_rect().height() * 0.5).clamp(240.0, 560.0);
            let pane = Layout::top_down(Align::Min);
            ui.horizontal_top(|ui| {
                ui.allocate_ui_with_layout(vec2(320.0, height), pane, |ui| {
                    ui.set_min_size(vec2(320.0, height));
                    diff_tree(ui, diffs, &mut self.excluded, &mut self.selected);
                });
                ui.separator();
                let rest = vec2(ui.available_width(), height);
                ui.allocate_ui_with_layout(rest, pane, |ui| {
                    ui.set_min_size(rest);
                    let Some(d) = self.selected.and_then(|i| diffs.get(i)) else {
                        ui.label("Select an object to see its definitions.");
                        return;
                    };
                    ui.label(RichText::new(&d.object.name).strong());
                    ui.columns(2, |sides| {
                        for (ui, side) in sides.iter_mut().zip([
                            format!("Now, in {target}"),
                            format!("After, as in {source}"),
                        ]) {
                            let text = RichText::new(side).small().color(p.text_muted);
                            ui.add(egui::Label::new(text).truncate());
                        }
                    });
                    text_diff(
                        ui,
                        d.target_ddl.as_deref().unwrap_or(""),
                        d.source_ddl.as_deref().unwrap_or(""),
                    );
                });
            });
        }
        if change {
            self.diffs = None;
        }
    }
}

impl SqlrApp {
    /// "Compare schemas…" from the Tools menu or ⌘⇧P: the source is the schema selected in
    /// the explorer, else the selected connection.
    pub(crate) fn compare_from_selection(&mut self) {
        if let Ok((_, TreeAction::ErDiagram { conn, node })) =
            self.data_tool_now(DataTool::ErDiagram)
        {
            let (database, schema) = self.schema_target(&conn, &node);
            self.open_compare(Some(&conn), database, Some(schema));
            return;
        }
        let selected = self.tree.selected.as_ref().map(|(conn, _)| conn.clone());
        self.open_compare(selected.as_deref(), None, None);
    }

    /// "Compare with…" on a schema or database node, or ⌘⇧P "Compare schemas…".
    pub(crate) fn open_compare(
        &mut self,
        conn: Option<&str>,
        database: Option<String>,
        schema: Option<String>,
    ) {
        let conns = self.wizard_connections();
        if conns.is_empty() {
            self.notify_as(
                sqlr_ui::ToastKind::Info,
                "Add a connection to a relational database first",
            );
            return;
        }
        let connected = |id: &str| {
            matches!(
                self.engine.session_status(id),
                Some(SessionStatus::Connected(_))
            )
        };
        self.compare_dialog = Some(CompareDialog::new(
            &conns, conn, database, schema, connected,
        ));
    }

    /// The compare dialog; connects what it needs.
    pub(crate) fn compare_ui(&mut self, ctx: &egui::Context) {
        let conns = self.wizard_connections();
        let Some(dialog) = &self.compare_dialog else {
            return;
        };
        let needed = dialog.needed_connections();
        self.connect_for_dialog(needed);
        let Some(dialog) = &mut self.compare_dialog else {
            return;
        };
        match dialog.show(ctx, &self.engine, &conns) {
            CompareEvent::None => {}
            CompareEvent::Close => self.compare_dialog = None,
            CompareEvent::OpenScript {
                conn,
                database,
                title,
                text,
            } => {
                self.open_sql_tab(title, &conn, database, &text);
                // The tab opens behind the dialog.
                self.compare_dialog = None;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;

    fn conns(drivers: &[(&str, &str)]) -> Vec<ConnChoice> {
        drivers
            .iter()
            .map(|(id, driver)| ConnChoice {
                id: (*id).into(),
                name: id.to_uppercase(),
                driver: (*driver).into(),
                database_is_schema: *driver == "mysql",
                loads_rows: true,
                updates_by_key: true,
                switches_keys_off: true,
            })
            .collect()
    }

    #[test]
    fn the_target_is_another_connection_of_the_same_database() {
        let conns = conns(&[("a", "sqlite"), ("b", "postgres"), ("c", "sqlite")]);
        let dialog = CompareDialog::new(&conns, Some("a"), None, Some("main".into()), |_| true);
        assert_eq!(
            (dialog.t_conn.as_str(), dialog.t_schema.as_str()),
            ("c", "main")
        );
        assert_eq!(dialog.compare_blocked(&conns), None);
    }

    #[test]
    fn the_target_proposed_is_a_connected_one_when_there_is_one() {
        let conns = conns(&[("a", "sqlite"), ("down", "sqlite"), ("up", "sqlite")]);
        let main = || Some("main".to_string());
        let dialog = CompareDialog::new(&conns, Some("a"), None, main(), |id| id != "down");
        assert_eq!(dialog.t_conn, "up");
        // With no other one connected, another schema of the source's own.
        let dialog = CompareDialog::new(&conns, Some("a"), None, main(), |id| id == "a");
        assert_eq!(dialog.needed_connections(), ["a"]);
        assert_eq!(dialog.t_schema, "");
    }

    #[test]
    fn a_result_names_the_partitions_it_left_out() {
        use egui_kittest::kittest::Queryable;
        let conns = conns(&[("a", "postgres")]);
        let mut dialog = CompareDialog::new(&conns, Some("a"), None, Some("shop".into()), |_| true);
        dialog.diffs = Some(Vec::new());
        dialog.left_out = vec!["archive.s2020".into()];
        assert!(
            dialog
                .script_header(&conns)
                .ends_with("Partitions in another schema are not compared: archive.s2020")
        );
        let mut harness = egui_kittest::Harness::new_ui(|ui| dialog.results(ui, &conns));
        harness.run();
        harness.get_by_label_contains("not compared: archive.s2020");
    }

    #[test]
    fn mysql_asks_for_one_database_only() {
        use egui_kittest::kittest::Queryable;
        let engine = Engine::new(sqlr_engine::DriverRegistry::default(), Arc::new(|| {}));
        for (driver, databases, schemas) in [("mysql", 2, 0), ("postgres", 2, 2)] {
            let conns = conns(&[("a", driver)]);
            let mut dialog = CompareDialog::new(&conns, Some("a"), None, None, |_| true);
            let mut h = egui_kittest::Harness::new_ui(|ui| dialog.header(ui, &engine, &conns));
            h.run_steps(2);
            assert_eq!(h.query_all_by_label("Database").count(), databases);
            assert_eq!(h.query_all_by_label("Schema").count(), schemas);
        }
    }

    #[test]
    fn the_script_opens_in_the_targets_database() {
        let conns = conns(&[("a", "postgres")]);
        let mut dialog = CompareDialog::new(&conns, Some("a"), None, Some("shop".into()), |_| true);
        dialog.t_schema = "shop".into();
        dialog.t_database = "copy".into();
        assert_eq!(
            dialog.script_header(&conns),
            "-- Migration of A · copy · shop to match A · shop"
        );
        // MySQL has no schema beside the database: the name is not said twice.
        let mysql = self::conns(&[("a", "mysql")]);
        assert_eq!(
            CompareDialog::side_name(&mysql, "a", "shop", "shop"),
            "A · shop"
        );
        let CompareEvent::OpenScript { database, .. } = dialog.script_tab(&conns, String::new())
        else {
            panic!("a script to open");
        };
        assert_eq!(database.as_deref(), Some("copy"));
        let CompareEvent::OpenScript { database, .. } = dialog.script_tab(&mysql, String::new())
        else {
            panic!("a script to open");
        };
        assert_eq!(database.as_deref(), Some("shop"));
    }

    #[test]
    fn a_result_says_what_was_not_compared() {
        use egui_kittest::kittest::Queryable;
        let conns = conns(&[("a", "oracle")]);
        let mut dialog = CompareDialog::new(&conns, Some("a"), None, Some("SHOP".into()), |_| true);
        dialog.diffs = Some(Vec::new());
        dialog.tables_only = true;
        let mut harness = egui_kittest::Harness::new_ui(|ui| dialog.results(ui, &conns));
        harness.run();
        harness.get_by_label_contains("the tables and views are the same");
        harness.get_by_label_contains("procedures and triggers are not compared");
    }

    #[test]
    fn a_schema_is_not_compared_with_itself_or_across_databases() {
        let conns = conns(&[("a", "sqlite"), ("b", "postgres")]);
        let mut dialog = CompareDialog::new(&conns, Some("a"), None, Some("main".into()), |_| true);
        // The only SQLite connection: another of its schemas, still to be named.
        assert_eq!(
            (dialog.t_conn.as_str(), dialog.t_schema.as_str()),
            ("a", "")
        );
        dialog.t_schema = "main".into();
        assert!(
            dialog
                .compare_blocked(&conns)
                .is_some_and(|b| b.contains("the same schema"))
        );
        dialog.t_schema = "other".into();
        assert_eq!(dialog.compare_blocked(&conns), None);
        dialog.t_conn = "b".into();
        assert!(
            dialog
                .compare_blocked(&conns)
                .is_some_and(|b| b.contains("same kind of database"))
        );
    }
}
