//! Editing a result (§7.7, Decisions "Inline editing scope" and "Apply"): whether it can be
//! edited and why not, the Preview dialog, applying the changeset and re-running the
//! result; plus the grid's other requests (server sort and filter, large copies, the value
//! panel's editor).

use sqlr_core::{Changeset, SqlSyntax, TableRef};
use sqlr_engine::{Engine, JobOutcome, LoadState, QueryId};
use sqlr_ui::theme::{self, Spacing};
use sqlr_ui::{
    ChangesAction, CopyFormat, EditBuffer, GridAction, MAX_COPY_CELLS, ToastKind, ValueEdit,
    ValueEditAction, sql_view, value_editor, value_panel,
};

use crate::app::{SqlrApp, tab_mut};
use crate::tabs::{ApplyFailure, QueryTab, ServerView, TabRun};
use crate::transfer_dialogs::{JobWhat, TrackedJob};

/// Why the pending edits of a result cannot be turned into a changeset.
#[derive(Debug, thiserror::Error)]
enum PendingEditsError {
    #[error("The tab is closed")]
    TabClosed,
    #[error("The result's table is unknown")]
    UnknownTable,
    #[error("The result cannot be edited")]
    NotEditable,
    #[error("The result is closed")]
    ResultClosed,
    #[error(transparent)]
    Edit(#[from] sqlr_ui::EditError),
}

/// Whether a result can be edited, as far as it is known this frame.
enum Editability {
    ReadOnly(String),
    /// Waiting for the table's description.
    Pending(TableRef),
    Editable(TableRef, sqlr_core::TableInfo),
}

/// Works out (each frame, cheaply) whether the result `q` can be edited, asks the engine for
/// its table's description when it has none yet, and gives the grid an edit buffer once it
/// can. Call it without holding the result's guard.
pub(crate) fn refresh_editability(
    tab: &mut QueryTab,
    engine: &Engine,
    q: QueryId,
    driver_edits: bool,
) {
    let Some(conn) = tab.conn.clone() else {
        // Its connection was deleted.
        let edit = tab.edits.entry(q).or_default();
        edit.read_only = Some("this tab has no connection".into());
        edit.nowhere = true;
        let grid = tab.grids.entry(q).or_default();
        grid.discard_edits();
        grid.edits = None;
        return;
    };
    let (columns, sql) = {
        let Some(result) = engine.result(q) else {
            return;
        };
        let r = result.read();
        if r.rows.columns().is_empty() || matches!(r.status, sqlr_engine::QueryStatus::Failed(_)) {
            return;
        }
        (r.rows.columns().to_vec(), r.sql.clone())
    };
    let syntax = tab.editor.syntax().clone();
    let key = tab.session(engine, &conn);
    let mut origins = columns.iter().filter_map(|c| c.origin.as_ref());
    let first = origins.next();
    let session_read_only = engine.transaction(&key).is_some_and(|t| t.read_only);
    let state = if !driver_edits {
        Editability::ReadOnly("this driver cannot edit rows".into())
    } else if session_read_only {
        Editability::ReadOnly("session is read-only".into())
    } else {
        match first {
            None => Editability::ReadOnly("computed columns".into()),
            Some(o) if origins.any(|other| other.table != o.table) => {
                Editability::ReadOnly("columns from several tables".into())
            }
            Some(o) => {
                let mut table = o.table.clone();
                if table.database.is_none() {
                    table.database = tab.database.clone();
                }
                if sqlr_core::repeats_table(&sql, &syntax, &table.name) {
                    // The statement refers to this table from more than one relation (a
                    // self-join): a row's key cannot be attributed to the edited alias, and
                    // writing it could modify the wrong row. Refuse rather than guess.
                    Editability::ReadOnly(format!(
                        "the statement joins {} to itself; edit the table on its own",
                        table.name
                    ))
                } else {
                    match engine.table_info(&conn, &table) {
                        None => {
                            engine.describe(&key, table.clone());
                            Editability::Pending(table)
                        }
                        Some(LoadState::Loading) => Editability::Pending(table),
                        // A failed reload of the description must not drop staged edits.
                        Some(LoadState::Failed(_)) if tab.grid_pending() > 0 => {
                            Editability::Pending(table)
                        }
                        Some(LoadState::Failed(e)) => Editability::ReadOnly(format!(
                            "the description of {} failed: {}",
                            table.name, e.message
                        )),
                        Some(LoadState::Ready(info)) => Editability::Editable(table, info),
                    }
                }
            }
        }
    };
    // Rows that cannot be edited can still be copied as INSERTs, which need to know the
    // columns the server fills.
    let read_only_info = match (&state, first) {
        (Editability::ReadOnly(_), Some(o)) => {
            let mut table = o.table.clone();
            if table.database.is_none() {
                table.database = tab.database.clone();
            }
            match engine.table_info(&conn, &table) {
                None => {
                    engine.describe(&key, table);
                    None
                }
                Some(LoadState::Ready(info)) => Some(info),
                Some(_) => None,
            }
        }
        _ => None,
    };
    let edit = tab.edits.entry(q).or_default();
    let grid = tab.grids.entry(q).or_default();
    edit.info = read_only_info.map(std::sync::Arc::new);
    edit.no_key = false;
    edit.nowhere = !driver_edits || session_read_only;
    match state {
        Editability::ReadOnly(reason) => {
            edit.read_only = Some(reason);
            edit.table = first.map(|o| o.table.clone());
            grid.discard_edits();
            grid.edits = None;
        }
        Editability::Pending(table) => {
            edit.table = Some(table);
            edit.read_only = None;
        }
        Editability::Editable(table, info) => {
            edit.table = Some(table);
            edit.info = Some(std::sync::Arc::new(info.clone()));
            match EditBuffer::for_table(&columns, &info) {
                Ok(buffer) => {
                    edit.read_only = None;
                    if grid.edits.is_none() {
                        grid.edits = Some(buffer);
                    }
                }
                Err(reason) => {
                    edit.no_key = matches!(reason, sqlr_ui::EditError::NoRowKey { .. });
                    edit.read_only = Some(reason.to_string());
                    grid.discard_edits();
                    grid.edits = None;
                }
            }
        }
    }
    grid.read_only.clone_from(&edit.read_only);
}

/// Whether `table` is a table, which can be given a key, and not a view. The catalog knows:
/// this asks for it once and says no until it answers; when it cannot answer, the table's
/// editor may still open, so it says yes.
pub(crate) fn takes_a_key(engine: &Engine, conn: &str, table: &sqlr_core::TableRef) -> bool {
    use sqlr_engine::LoadState;
    // Where databases are the schema level, only the database is known.
    let (database, schema) = match (&table.database, &table.schema) {
        (database, Some(schema)) => (database.as_deref(), schema),
        (Some(schema), None) => (None, schema),
        (None, None) => return true,
    };
    let catalog = engine.catalog_in(conn, database);
    match catalog.as_ref().and_then(|c| c.schema.get(schema)) {
        Some(LoadState::Ready(c)) => c
            .relations
            .iter()
            .find(|r| r.name == table.name)
            .is_none_or(|r| r.kind == sqlr_core::RelationKind::Table),
        Some(LoadState::Failed(_)) => true,
        Some(LoadState::Loading) => false,
        None => {
            engine.load_catalog_in(
                conn,
                database,
                sqlr_core::CatalogNeed::Schema(schema.clone()),
            );
            false
        }
    }
}

/// The Preview dialog: the changeset's statements in a read-only editor, and Apply.
pub(crate) struct ChangesDialog {
    tab: u64,
    q: QueryId,
    text: String,
    syntax: std::sync::Arc<SqlSyntax>,
    /// Opened by Apply because the profile asks before writing.
    confirm: bool,
}

/// A copy too large to start without asking.
pub(crate) struct PendingCopy {
    q: QueryId,
    source: sqlr_core::ClipboardSource,
    format: sqlr_core::TextFormat,
}

impl PendingCopy {
    fn cells(&self) -> usize {
        self.source
            .order
            .len()
            .saturating_mul(self.source.cols.len())
    }
}

impl SqlrApp {
    pub(crate) fn open_result_table(&mut self, tab: u64, q: QueryId) {
        let target = tab_mut(&mut self.dock, tab)
            .and_then(|t| Some((t.conn.clone()?, t.edits.get(&q)?.table.clone()?)));
        let Some((conn, table)) = target else {
            self.reveal_tab_connection(tab);
            self.notify_as(
                ToastKind::Info,
                "Open a table from the explorer to edit its rows",
            );
            return;
        };
        let Some(dialect) = self.dialects.get(&conn) else {
            return;
        };
        let qualified = table
            .schema
            .iter()
            .chain(std::iter::once(&table.name))
            .map(|part| dialect.quote_ident(part))
            .collect::<Vec<_>>()
            .join(".");
        let sql = format!("SELECT * FROM {qualified}");
        self.open_and_run(
            format!("Data · {}", table.name),
            &conn,
            table.database,
            &sql,
        );
    }

    /// "Add a key…": the table's editor, where a column can become the primary key.
    pub(crate) fn add_result_key(&mut self, tab: u64, q: QueryId) {
        let target = tab_mut(&mut self.dock, tab)
            .and_then(|t| Some((t.conn.clone()?, t.edits.get(&q)?.table.clone()?)));
        if let Some((conn, table)) = target {
            let object = sqlr_core::ObjectRef::relation(sqlr_core::ObjectKind::Table, &table);
            self.reopen_object(
                &conn,
                object,
                Vec::new(),
                Some(sqlr_ui::ObjectSubTab::Columns),
            );
        }
    }

    /// The statements of the open Preview dialog.
    #[doc(hidden)]
    pub fn changes_preview(&self) -> Option<String> {
        self.changes_dialog.as_ref().map(|d| d.text.clone())
    }

    /// Answers every native file dialog with `path` instead of opening it (tests).
    #[doc(hidden)]
    pub fn set_file_dialog_answer(&mut self, path: Option<std::path::PathBuf>) {
        self.drivers_ui.file_answer = path.clone().map(Some);
        self.file_answer = path;
    }

    /// The changeset of the result's pending edits.
    fn changeset(&mut self, tab: u64, q: QueryId) -> Result<Changeset, PendingEditsError> {
        let t = tab_mut(&mut self.dock, tab).ok_or(PendingEditsError::TabClosed)?;
        let table = t
            .edits
            .get(&q)
            .and_then(|e| e.table.clone())
            .ok_or(PendingEditsError::UnknownTable)?;
        let edits = t
            .grids
            .get(&q)
            .and_then(|g| g.edits.as_ref())
            .ok_or(PendingEditsError::NotEditable)?;
        let result = self
            .engine
            .result(q)
            .ok_or(PendingEditsError::ResultClosed)?;
        let r = result.read();
        Ok(edits.changeset(&r.rows, table)?)
    }

    pub(crate) fn changes_action(&mut self, tab: u64, q: QueryId, action: ChangesAction) {
        match action {
            ChangesAction::Preview => self.open_changes(tab, q, false),
            ChangesAction::Apply => {
                let confirm = tab_mut(&mut self.dock, tab)
                    .and_then(|t| t.conn.clone())
                    .and_then(|c| self.connection(&c).cloned())
                    .is_some_and(|c| self.profile_for(&c).confirm_writes);
                if confirm {
                    self.open_changes(tab, q, true);
                } else {
                    self.start_apply(tab, q);
                }
            }
            ChangesAction::Discard => {
                if let Some(t) = tab_mut(&mut self.dock, tab) {
                    if let Some(grid) = t.grids.get_mut(&q) {
                        grid.clear_edits();
                    }
                    if let Some(edit) = t.edits.get_mut(&q) {
                        edit.failed = None;
                    }
                    t.value_edit = None;
                }
            }
        }
    }

    fn open_changes(&mut self, tab: u64, q: QueryId, confirm: bool) {
        let changeset = match self.changeset(tab, q) {
            Ok(c) => c,
            Err(e) => {
                self.notify(e.to_string());
                return;
            }
        };
        let Some(conn) = tab_mut(&mut self.dock, tab).and_then(|t| t.conn.clone()) else {
            return;
        };
        let Some(dialect) = self.dialects.get(&conn).cloned() else {
            self.notify("No SQL dialect for this connection");
            return;
        };
        let text = match changeset.preview(&*dialect) {
            Ok(text) => text,
            Err(e) => {
                self.notify(e.to_string());
                return;
            }
        };
        let syntax = dialect.syntax();
        self.changes_dialog = Some(ChangesDialog {
            tab,
            q,
            text,
            syntax,
            confirm,
        });
    }

    fn start_apply(&mut self, tab: u64, q: QueryId) {
        let changeset = match self.changeset(tab, q) {
            Ok(c) => c,
            Err(e) => {
                self.notify(e.to_string());
                return;
            }
        };
        let engine = &self.engine;
        let Some(t) = tab_mut(&mut self.dock, tab) else {
            return;
        };
        let Some(conn) = t.conn.clone() else {
            return;
        };
        let key = t.session(engine, &conn);
        let job = engine.apply_changeset(&key, changeset);
        let edit = t.edits.entry(q).or_default();
        edit.applying = Some(job);
        edit.failed = None;
    }

    pub(crate) fn changes_dialog_ui(&mut self, ctx: &egui::Context) {
        let Some(dialog) = &mut self.changes_dialog else {
            return;
        };
        let (tab, q) = (dialog.tab, dialog.q);
        let response = theme::Dialog::new("pending_changes", theme::icons::EDIT, "Pending changes")
            .subtitle("Review the SQL before applying your edits")
            .width(720.0)
            .show(ctx, |d| {
                d.body(|ui| {
                    if dialog.confirm {
                        ui.colored_label(
                            theme::palette(ui.ctx()).warning,
                            "This connection's profile asks before writing: review the changes.",
                        );
                        ui.add_space(Spacing::S);
                    }
                    sql_view(
                        ui,
                        "pending_changes_sql",
                        dialog.text.trim_end(),
                        &dialog.syntax,
                        320.0,
                    );
                });
                d.footer(|f| {
                    let apply = f.primary("Apply changes", None);
                    f.cancel_as("Close");
                    apply
                })
            });
        if response.inner {
            self.changes_dialog = None;
            self.start_apply(tab, q);
        } else if response.closed {
            self.changes_dialog = None;
        }
    }

    /// Ends the changesets that finished applying: a success clears the edits and re-runs
    /// the result; a failure keeps them and says why.
    pub(crate) fn poll_applies(&mut self) {
        let engine = &self.engine;
        let mut done = Vec::new();
        for (_, tab) in self.dock.iter_all_tabs_mut() {
            for (q, edit) in &mut tab.edits {
                let Some(job) = edit.applying else {
                    continue;
                };
                if let Some(outcome) = engine.job(job).and_then(|j| j.outcome) {
                    edit.applying = None;
                    engine.forget_job(job);
                    done.push((tab.key, *q, outcome));
                }
            }
        }
        for (tab, q, outcome) in done {
            match outcome {
                JobOutcome::Applied(report) => match report.failed {
                    None => {
                        let noun = if report.applied == 1 {
                            "change"
                        } else {
                            "changes"
                        };
                        self.notify_as(
                            ToastKind::Success,
                            format!("Applied {} {noun}", report.applied),
                        );
                        let order = self.key_order(tab, q);
                        self.rerun_ordered(tab, q, order, false);
                    }
                    Some((row, mut e)) => {
                        if let Some(result) = self.engine.result(q)
                            && let Some(grid) =
                                tab_mut(&mut self.dock, tab).and_then(|t| t.grids.get_mut(&q))
                        {
                            grid.reveal_labelled(&result.read().rows, &row);
                        }
                        if !e.message.contains(&row) {
                            e.message = format!("{row}: {}", e.message);
                        }
                        self.apply_failed(tab, q, e);
                    }
                },
                JobOutcome::Failed(e) => {
                    self.apply_failed(tab, q, e);
                }
                _ => {}
            }
        }
    }

    /// Reads again the tables whose rows a rollback undid, so no grid goes on showing (and
    /// editing) values that never came to be.
    pub(crate) fn reread_undone(&mut self) {
        let engine = &self.engine;
        let undone: Vec<_> = self
            .dock
            .iter_all_tabs()
            .filter_map(|(_, t)| Some((t.key, t.undone_rows(engine)?)))
            .collect();
        for (tab, q) in undone {
            self.rerun_ordered(tab, q, None, true);
        }
    }

    /// Says above the result's grid why its changeset was undone.
    fn apply_failed(&mut self, tab: u64, q: QueryId, e: sqlr_core::DriverError) {
        if let Some(edit) = tab_mut(&mut self.dock, tab).and_then(|t| t.edits.get_mut(&q)) {
            edit.failed = Some(ApplyFailure {
                message: e.message,
                detail: e.detail,
                hint: e.hint,
            });
        }
    }

    /// Runs the result's statement again as the tab's run, keeping its server sort and
    /// filter and the grid's local ones.
    pub(crate) fn rerun_result(&mut self, tab: u64, q: QueryId) {
        self.rerun_ordered(tab, q, None, false);
    }

    /// The row key as a server order, for the rerun after an apply: where an update moves
    /// its row, a changed row stays where the user left it instead of going past the loaded
    /// page. `None` unless the rows on screen came in that order without being asked to.
    fn key_order(&mut self, tab: u64, q: QueryId) -> Option<Vec<(usize, String, bool)>> {
        let t = tab_mut(&mut self.dock, tab)?;
        let dialect = self.dialects.get(t.conn.as_deref()?)?;
        if !dialect.updates_move_rows() || !matches!(t.run, Some(TabRun::Single { .. })) {
            return None;
        }
        let grid = t.grids.get(&q)?;
        if !grid.sort.is_empty() || t.server.as_ref().is_some_and(|s| !s.order.is_empty()) {
            return None;
        }
        let keys = grid.edits.as_ref()?.key_columns();
        let result = self.engine.result(q)?;
        let result = result.read();
        if has_order_by(&result.sql) || !in_key_order(&result.rows, keys) {
            return None;
        }
        let columns = result.rows.columns();
        keys.iter()
            .map(|c| Some((*c, columns.get(*c)?.name.clone(), false)))
            .collect()
    }

    /// [`Self::rerun_result`], sorted by `order` when given; `outside_tx` opens no Manual
    /// transaction for it.
    fn rerun_ordered(
        &mut self,
        tab: u64,
        q: QueryId,
        order: Option<Vec<(usize, String, bool)>>,
        outside_tx: bool,
    ) {
        let engine = &self.engine;
        let Some(t) = tab_mut(&mut self.dock, tab) else {
            return;
        };
        let Some(conn) = t.conn.clone() else {
            return;
        };
        let Some(mut sql) = engine.result(q).map(|r| r.read().sql.clone()) else {
            return;
        };
        let origin = match &t.run {
            Some(TabRun::Single { q: current, origin }) if *current == q => *origin,
            _ => None,
        };
        let old = t.grids.remove(&q);
        let mut server = t.server.clone();
        let sort = order
            .as_ref()
            .map(|o| o.iter().map(|(c, _, desc)| (*c, *desc)).collect());
        if let Some(order) = order
            && let Some(dialect) = self.dialects.get(&conn)
        {
            let view = server.get_or_insert_with(|| ServerView {
                base: sql.clone(),
                ..ServerView::default()
            });
            view.order = order;
            sql = view.sql(&**dialect);
        }
        let pane = t.pane;
        let new = if outside_tx {
            t.run_page(engine, &conn, sql)
        } else {
            t.run_sql(engine, &conn, sql, origin)
        };
        t.server = server;
        t.pane = pane;
        if let Some(mut old) = old {
            let grid = t.grids.entry(new).or_default();
            grid.continue_from(&mut old, true);
            grid.server_sort = sort.clone().or(old.server_sort.take());
            grid.sort = sort.unwrap_or(old.sort);
            grid.where_filter = old.where_filter;
        }
    }

    pub(crate) fn grid_action(&mut self, tab: u64, q: QueryId, action: GridAction) {
        match action {
            GridAction::SortOnServer(order) => self.server_rerun(tab, q, Some(order), None),
            GridAction::FilterOnServer(filter) => self.server_rerun(tab, q, None, Some(filter)),
            GridAction::Copy(format) => self.copy_request(tab, q, format),
            GridAction::CopyAll => self.copy_all_results(tab, q),
            GridAction::EditCell { row, col } => {
                let engine = &self.engine;
                let Some(t) = tab_mut(&mut self.dock, tab) else {
                    return;
                };
                let Some(result) = engine.result(q) else {
                    return;
                };
                let r = result.read();
                let (Some(meta), Some(grid)) = (r.rows.columns().get(col), t.grids.get(&q)) else {
                    return;
                };
                let value = grid
                    .edits
                    .as_ref()
                    .and_then(|e| e.value(&r.rows, row, col))
                    .unwrap_or(sqlr_core::Value::Null);
                let srid_first = t
                    .conn
                    .as_deref()
                    .and_then(|c| self.dialects.get(c))
                    .is_some_and(|d| d.geometry_srid_first());
                let edit = ValueEdit::new(row, col, meta, &value).geometry_srid_first(srid_first);
                t.value_edit = Some((q, edit));
                drop(r);
                self.show_value_panel = true;
            }
            GridAction::OpenValue { .. } => self.show_value_panel = true,
            GridAction::EditRefused(why) => self.notify_as(ToastKind::Info, why),
            GridAction::PasteFailed(message) => self.notify_as(ToastKind::Error, message),
            GridAction::EditsChanged
            | GridAction::Sort(_)
            | GridAction::SetCell { .. }
            | GridAction::AddRow
            | GridAction::DuplicateRow(_)
            | GridAction::DeleteRows(_)
            | GridAction::RevertRows(_) => {}
        }
    }

    /// Re-runs the tab's statement sorted and filtered by the server (§7.5): `Dialect::
    /// wrap_where` and `wrap_order` over the statement as the user ran it.
    pub(crate) fn server_rerun(
        &mut self,
        tab: u64,
        q: QueryId,
        order: Option<Vec<(usize, bool)>>,
        filter: Option<String>,
    ) {
        let engine = &self.engine;
        let Some(t) = tab_mut(&mut self.dock, tab) else {
            return;
        };
        let Some(conn) = t.conn.clone() else {
            return;
        };
        if engine.result(q).is_some_and(|r| r.read().one_of_several()) {
            self.notify_as(ToastKind::Info, ONE_OF_SEVERAL);
            return;
        }
        // A re-run replaces the result, and its pending edits with it.
        let pending = t
            .grids
            .get(&q)
            .and_then(|g| g.edits.as_ref())
            .is_some_and(|e| e.pending() > 0);
        if pending {
            self.objects.discard = Some((
                tab,
                crate::objects::Discard::ServerRerun { q, order, filter },
            ));
            return;
        }
        let Some(dialect) = self.dialects.get(&conn).cloned() else {
            self.notify("No SQL dialect for this connection");
            return;
        };
        let Some((sql, names)) = engine.result(q).map(|r| {
            let r = r.read();
            let names: Vec<String> = r.rows.columns().iter().map(|c| c.name.clone()).collect();
            (r.sql.clone(), names)
        }) else {
            return;
        };
        let local_order = t.grids.get(&q).map(|g| g.sort.clone()).unwrap_or_default();
        let mut view = t.server.clone().unwrap_or(ServerView {
            base: sql,
            ..ServerView::default()
        });
        if let Some(order) = order {
            view.order = order
                .iter()
                .filter_map(|(c, desc)| Some((*c, names.get(*c)?.clone(), *desc)))
                .collect();
        }
        let typed = filter.is_some();
        if let Some(filter) = filter {
            view.filter = filter;
            // A complete Result is sorted by the grid alone: the server has to sort the
            // filtered one the same way.
            view.order = local_order
                .iter()
                .filter_map(|(c, desc)| Some((*c, names.get(*c)?.clone(), *desc)))
                .collect();
        }
        let sql = view.sql(&*dialect);
        t.start_rerun(engine, &conn, sql, view, typed);
    }

    fn copy_request(&mut self, tab: u64, q: QueryId, format: CopyFormat) {
        let Some(t) = tab_mut(&mut self.dock, tab) else {
            return;
        };
        let Some(grid) = t.grids.get(&q) else {
            return;
        };
        let edit = t.edits.get(&q);
        let table = edit.and_then(|e| e.table.clone());
        let info = edit.and_then(|e| e.info.clone());
        let Some(result) = self.engine.result(q) else {
            return;
        };
        let source = {
            let result = result.read();
            grid.clipboard_source(&result.rows)
        };
        let pending = PendingCopy {
            q,
            source,
            format: format.text_format(grid.whole_columns(), table.as_ref(), info.as_deref()),
        };
        if pending.cells() > MAX_COPY_CELLS {
            self.copy_pending = Some(pending);
        } else {
            self.start_copy(pending);
        }
    }

    fn copy_all_results(&mut self, tab: u64, q: QueryId) {
        let Some(t) = tab_mut(&mut self.dock, tab) else {
            return;
        };
        if t.grids
            .get(&q)
            .and_then(|g| g.edits.as_ref())
            .is_some_and(|e| !e.is_empty())
        {
            self.notify_as(
                ToastKind::Info,
                "Apply or discard pending changes before copying all results",
            );
            return;
        }
        let Some(conn) = t.conn.clone() else {
            return;
        };
        let database = t.database.clone();
        let Some((sql, several)) = self.engine.result(q).map(|r| {
            let r = r.read();
            (r.sql.clone(), r.one_of_several())
        }) else {
            return;
        };
        if several {
            self.notify_as(ToastKind::Info, ONE_OF_SEVERAL);
            return;
        }
        let id = self
            .engine
            .copy_query(&sqlr_engine::SessionKey::meta(&conn), database, sql);
        self.jobs.push(TrackedJob {
            id,
            what: JobWhat::Copy { cells: 0 },
        });
    }

    fn start_copy(&mut self, pending: PendingCopy) {
        let cells = pending.cells();
        let id = self
            .engine
            .copy_grid(pending.q, pending.source, pending.format);
        self.jobs.push(TrackedJob {
            id,
            what: JobWhat::Copy { cells },
        });
    }

    /// Asks before copying more than [`MAX_COPY_CELLS`] cells.
    pub(crate) fn copy_confirm_ui(&mut self, ctx: &egui::Context) {
        let Some(pending) = &self.copy_pending else {
            return;
        };
        let cells = pending.cells();
        let response = theme::Dialog::new(
            "copy_large_selection",
            theme::icons::COPY,
            "Copy a large selection",
        )
        .width(420.0)
        .dismiss_on_backdrop()
        .show(ctx, |d| {
            d.body(|ui| {
                ui.label(format!("Copy {cells} cells to the clipboard?"));
            });
            d.footer(|f| {
                let copy = f.primary("Copy", None);
                f.cancel();
                copy
            })
        });
        let choice = if response.inner {
            Some(true)
        } else if response.closed {
            Some(false)
        } else {
            None
        };
        match choice {
            Some(true) => {
                if let Some(pending) = self.copy_pending.take() {
                    self.start_copy(pending);
                }
            }
            Some(false) => self.copy_pending = None,
            None => {}
        }
    }

    /// The value panel: the cell being edited, else the selected cell (its pending value
    /// when it has one).
    pub(crate) fn value_ui(&mut self, ui: &mut egui::Ui) {
        let Some(key) = self.active_key() else {
            value_panel(ui, None);
            return;
        };
        let engine = &self.engine;
        let Some(tab) = tab_mut(&mut self.dock, key) else {
            value_panel(ui, None);
            return;
        };
        // The sessions tab shows the selected session's query.
        if let Some(admin) = &tab.admin {
            let meta = crate::admin::query_meta();
            let query = admin
                .selected_query()
                .map(|q| (&meta, sqlr_core::Cell::Text(q)));
            value_panel(ui, query);
            return;
        }
        let Some(q) = tab.shown_query(engine) else {
            value_panel(ui, None);
            return;
        };
        let Some(result) = engine.result(q) else {
            value_panel(ui, None);
            return;
        };
        // Going to another cell keeps what was typed, as the grid's own editor does.
        let left = tab.value_edit.as_ref().is_some_and(|(edit_q, edit)| {
            *edit_q == q
                && edit.error.is_none()
                && tab
                    .grids
                    .get(&q)
                    .is_some_and(|g| g.selected != Some((edit.row, edit.col)))
        });
        if left {
            tab.commit_value_edit(q, &result.read().rows);
        }
        if let Some((edit_q, edit)) = &mut tab.value_edit
            && *edit_q == q
        {
            let r = result.read();
            let Some(meta) = r.rows.columns().get(edit.col).cloned() else {
                drop(r);
                tab.value_edit = None;
                return;
            };
            let not_null = tab
                .grids
                .get(&q)
                .and_then(|g| g.edits.as_ref())
                .is_some_and(|e| e.not_null(edit.col));
            let action = value_editor(ui, &meta, edit, not_null);
            let (row, col) = (edit.row, edit.col);
            let value = match action {
                None => return,
                Some(ValueEditAction::Cancel) => {
                    tab.value_edit = None;
                    if let Some(grid) = tab.grids.get_mut(&q) {
                        grid.take_focus();
                    }
                    return;
                }
                Some(ValueEditAction::Save(v)) => v,
                Some(ValueEditAction::SetNull) => sqlr_core::Value::Null,
            };
            let outcome = match tab.grids.get_mut(&q) {
                Some(grid) => grid
                    .set_cell(&r.rows, row, col, value)
                    .map_err(|e| e.to_string()),
                None => Err("The result is closed".to_string()),
            };
            drop(r);
            match outcome {
                Ok(()) => {
                    tab.value_edit = None;
                    if let Some(grid) = tab.grids.get_mut(&q) {
                        grid.take_focus();
                    }
                }
                Err(e) => {
                    if let Some((_, edit)) = &mut tab.value_edit {
                        edit.error = Some(e);
                    }
                }
            }
            return;
        }
        let Some(grid) = tab.grids.get(&q) else {
            value_panel(ui, None);
            return;
        };
        let Some((row, col)) = grid.selected else {
            value_panel(ui, None);
            return;
        };
        let r = result.read();
        let Some(meta) = r.rows.columns().get(col) else {
            value_panel(ui, None);
            return;
        };
        let edited = grid.edits.as_ref().and_then(|e| e.value(&r.rows, row, col));
        match edited {
            Some(value) => value_panel(ui, Some((meta, value.as_cell()))),
            None => value_panel(ui, r.rows.cell(row, col).map(|cell| (meta, cell))),
        }
    }
}

/// Whether `sql` may set an order of its own (also in a subquery or a string: a wrong yes
/// only leaves the statement as it is).
fn has_order_by(sql: &str) -> bool {
    let words: Vec<&str> = sql.split_whitespace().collect();
    words
        .windows(2)
        .any(|w| w[0].eq_ignore_ascii_case("order") && w[1].eq_ignore_ascii_case("by"))
}

/// Why a result of a statement with several cannot be sorted, filtered or copied by the
/// server: running the statement again would return the first one.
const ONE_OF_SEVERAL: &str = "This is one of several results of the statement: it has no filter, \
     and all its rows must be loaded to sort or copy them";
/// The first rows say in which order the server returned them.
const ORDER_SAMPLE: usize = 10_000;

/// Whether the rows came sorted by the whole-number columns `keys`. Text keys say no: the
/// server sorts them by a collation unknown here.
fn in_key_order(rows: &sqlr_core::RowBuffer, keys: &[usize]) -> bool {
    let key = |row: usize| -> Option<Vec<i64>> {
        keys.iter()
            .map(|c| match rows.cell(row, *c) {
                Some(sqlr_core::Cell::Int(i)) => Some(i),
                _ => None,
            })
            .collect()
    };
    let mut last = None;
    !keys.is_empty()
        && (0..rows.row_count().min(ORDER_SAMPLE)).all(|row| {
            let next = key(row);
            let ordered = next.is_some() && last <= next;
            last = next;
            ordered
        })
}

#[cfg(test)]
mod changeset_error_tests {
    use super::*;

    #[test]
    fn changeset_errors_keep_their_messages() {
        assert_eq!(
            PendingEditsError::TabClosed.to_string(),
            "The tab is closed"
        );
        assert_eq!(
            PendingEditsError::UnknownTable.to_string(),
            "The result's table is unknown"
        );
        assert_eq!(
            PendingEditsError::NotEditable.to_string(),
            "The result cannot be edited"
        );
        assert_eq!(
            PendingEditsError::ResultClosed.to_string(),
            "The result is closed"
        );
    }

    #[test]
    fn only_a_table_takes_a_key() {
        use sqlr_core::{
            CatalogRelation, ConnectionConfig, ConnectionProfile, RelationKind, SchemaCatalog,
            Secrets, TableRef,
        };
        use sqlr_testkit::{FakeDriver, FakeScript};

        let relation = |name: &str, kind| CatalogRelation {
            name: name.into(),
            kind,
            columns: vec![],
        };
        let mut drivers = sqlr_engine::DriverRegistry::default();
        drivers.register(FakeDriver::new(FakeScript {
            catalog: vec![SchemaCatalog {
                routines: Vec::new(),
                schema: "s".into(),
                relations: vec![
                    relation("t", RelationKind::Table),
                    relation("v", RelationKind::View),
                    relation("mv", RelationKind::MaterializedView),
                ],
            }],
            default_schemas: vec!["s".into()],
            ..Default::default()
        }));
        let engine = Engine::new(drivers, std::sync::Arc::new(|| {}));
        let cfg = ConnectionConfig {
            id: "c".into(),
            name: "c".into(),
            driver: "fake".into(),
            group: None,
            color: None,
            values: Default::default(),
            profile: None,
            save_secrets: true,
            agent_access: Default::default(),
        };
        engine.connect(cfg, Secrets::default(), ConnectionProfile::development());
        let table = |name: &str| TableRef {
            database: None,
            schema: Some("s".into()),
            name: name.into(),
        };
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
        while !takes_a_key(&engine, "c", &table("t")) {
            assert!(std::time::Instant::now() < deadline, "the catalog");
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(!takes_a_key(&engine, "c", &table("v")));
        assert!(!takes_a_key(&engine, "c", &table("mv")));
    }
}

#[cfg(test)]
mod key_order_tests {
    use super::*;
    use sqlr_core::{ChunkBuilder, ColumnKind, ColumnMeta, DisplayHint, RowBuffer};

    #[test]
    fn an_order_in_the_statement_is_found_on_any_line() {
        assert!(has_order_by("select * from t\nORDER\n  by id"));
        assert!(!has_order_by("select * from orders"));
    }

    fn rows(ids: &[Option<i64>]) -> RowBuffer {
        let columns: std::sync::Arc<[ColumnMeta]> = vec![ColumnMeta::new(
            "id",
            "int8",
            ColumnKind::Int,
            DisplayHint::Number,
        )]
        .into();
        let mut b = ChunkBuilder::new(columns.clone());
        for id in ids {
            let cell = id.map_or(sqlr_core::Cell::Null, sqlr_core::Cell::Int);
            b.push_row(&[cell]).unwrap();
        }
        let mut rows = RowBuffer::new(columns);
        rows.push_chunk(b.finish());
        rows
    }

    #[test]
    fn rows_are_in_key_order_only_when_every_key_grows() {
        assert!(in_key_order(&rows(&[Some(1), Some(2), Some(9)]), &[0]));
        assert!(!in_key_order(&rows(&[Some(2), Some(1)]), &[0]));
        assert!(!in_key_order(&rows(&[Some(1), None]), &[0]));
        assert!(!in_key_order(&rows(&[Some(1)]), &[]));
    }
}
