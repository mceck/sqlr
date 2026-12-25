//! Query tabs: a `QueryEditor` above the tab's run (one statement or a script), inside the
//! dock area, and the app's run, run-script and stop actions.

use sqlr_ui::ToastKind;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Instant;

use egui::text::{LayoutJob, TextFormat};
use egui::{Color32, FontId, Id, RichText, Stroke, WidgetText};
use sqlr_core::{
    ConnectionConfig, Dialect, DriverError, ErrorKind, PlanTree, SqlSyntax, StatementClass,
};
use sqlr_engine::{
    Engine, JobId, JobOutcome, QueryId, QueryStatus, ScriptId, ScriptOnError, SessionKey,
    SessionStatus,
};
use sqlr_ui::theme::{self, Palette, Spacing, icons};
use sqlr_ui::{
    ChangesAction, EditorState, GridAction, GridInput, GridState, Marker, PlanChrome,
    PlanViewState, ResultBarAction, ResultBarView, RunRequest, data_grid, plan_view, query_editor,
    result_bar, result_bar_frame,
};

use crate::app::{SqlrApp, tab_mut};
use crate::catalog_source::TabCatalog;
use crate::confirm::PendingKind;
use crate::messages::messages_view;
use crate::objects::ObjectTab;
use crate::parameters::Asked;
use crate::shell::status::running_since;

/// What a tab last ran.
pub enum TabRun {
    /// One statement; `origin` is the buffer char offset of its first char (`None` for SQL
    /// that is not in the buffer, like a server-side sort or filter of it).
    Single { q: QueryId, origin: Option<usize> },
    /// A script; `origins[i]` is where statement `i` starts in the buffer.
    Script {
        id: ScriptId,
        origins: Vec<usize>,
        pane: ScriptPane,
    },
}

/// The part of a script's run shown below the editor.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScriptPane {
    /// The script's `n`th rows result (by order of arrival).
    Result(usize),
    Output,
    Messages,
    Plan,
}

/// The part of a single statement's run shown below the editor.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SinglePane {
    #[default]
    Result,
    /// The `n`th result of a statement that returned several, from 1.
    Later(usize),
    Messages,
    Plan,
}

/// An Analyze of a statement that writes, waiting for the user's confirmation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlanRequest {
    pub sql: String,
    pub analyze: bool,
}

/// The Plan pane of a tab: the last plan, the job computing a new one, and the confirmation
/// an Analyze of a write needs.
#[derive(Default)]
pub struct PlanPane {
    pub job: Option<JobId>,
    pub tree: Option<PlanTree>,
    pub error: Option<DriverError>,
    /// The 1-based line and column of `error` in the editor, when the server placed it.
    pub error_at: Option<(usize, usize)>,
    /// The statement of the last attempt.
    pub sql: String,
    /// Where `sql` starts in the editor (chars), when it came from there.
    pub origin: Option<usize>,
    /// The statement `tree` is the plan of: another one when the last attempt failed.
    pub tree_sql: String,
    /// The last plan was computed with ANALYZE.
    pub analyzed: bool,
    pub pending: Option<PlanRequest>,
    pub view: PlanViewState,
    pub started: Option<Instant>,
}

impl PlanPane {
    /// Whether the pane has anything to show (or to wait for).
    pub fn has_content(&self) -> bool {
        self.job.is_some() || self.tree.is_some() || self.error.is_some() || self.pending.is_some()
    }

    /// Whether the statement at the caret differs from the one the plan is about.
    pub(crate) fn stale(
        &self,
        current: Option<&str>,
        filled: &crate::parameters::FilledStatements,
    ) -> bool {
        self.tree.is_some() && current.is_none_or(|sql| !filled.same(sql, &self.tree_sql))
    }

    /// Starts explaining `sql`, keeping the previous plan visible until the new one arrives.
    pub fn start(
        &mut self,
        engine: &Engine,
        key: &SessionKey,
        database: Option<&str>,
        sql: String,
        analyze: bool,
    ) {
        self.release(engine);
        self.error = None;
        self.error_at = None;
        self.sql = sql.clone();
        self.analyzed = analyze;
        self.pending = None;
        self.started = Some(Instant::now());
        self.view.selected = None;
        self.view.collapsed.clear();
        self.view.scroll_to = None;
        self.job = Some(engine.explain_in(key, database, sql, analyze));
    }

    /// Collects the job's outcome, once it has one.
    pub fn poll(&mut self, engine: &Engine) {
        let Some(job) = self.job else {
            return;
        };
        let Some(outcome) = engine.job(job).and_then(|state| state.outcome) else {
            return;
        };
        engine.forget_job(job);
        self.job = None;
        self.started = None;
        match outcome {
            JobOutcome::Plan(plan) => {
                self.tree = Some(plan);
                self.tree_sql.clone_from(&self.sql);
                self.error = None;
            }
            JobOutcome::Failed(e) => self.error = Some(e),
            _ => {}
        }
    }

    /// Asks the server to stop the running explain.
    pub fn cancel(&self, engine: &Engine) {
        if let Some(job) = self.job {
            engine.cancel_job(job);
        }
    }

    /// Stops and forgets the job; the plan itself stays.
    pub fn release(&mut self, engine: &Engine) {
        if let Some(job) = self.job.take() {
            engine.cancel_job(job);
            engine.forget_job(job);
        }
        self.started = None;
    }

    /// The elapsed time of a running explain.
    pub fn elapsed_ms(&self) -> Option<u128> {
        self.started.map(|started| started.elapsed().as_millis())
    }
}

/// The editing state of one result: the table its rows come from, why it is read-only,
/// and the changeset being applied.
#[derive(Clone, Debug, Default)]
pub struct ResultEdit {
    pub table: Option<sqlr_core::TableRef>,
    /// The table's columns, once they were read, whether the rows can be edited or not.
    pub info: Option<std::sync::Arc<sqlr_core::TableInfo>>,
    /// Why the rows cannot be edited; `None` while editable or still being worked out.
    pub read_only: Option<String>,
    /// They cannot because the table has no key.
    pub no_key: bool,
    /// They cannot in any tab: the driver edits no result, or the session is read-only.
    pub nowhere: bool,
    pub applying: Option<sqlr_engine::JobId>,
    /// Why the last Apply changed nothing, until the next one or until it is dismissed.
    pub failed: Option<ApplyFailure>,
}

/// An Apply that was undone; its edits are still in the grid.
#[derive(Clone, Debug, PartialEq)]
pub struct ApplyFailure {
    pub message: String,
    pub detail: Option<String>,
    pub hint: Option<String>,
}

impl ApplyFailure {
    /// The text **Copy** puts on the clipboard.
    fn text(&self) -> String {
        let mut out = self.message.clone();
        for line in [&self.detail, &self.hint].into_iter().flatten() {
            out.push('\n');
            out.push_str(line);
        }
        out
    }
}

/// A server-side sort or filter of the statement the tab ran (§7.5).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ServerView {
    /// The statement as the user ran it.
    pub base: String,
    /// `(column index, column name, descending)`.
    pub order: Vec<(usize, String, bool)>,
    pub filter: String,
}

impl ServerView {
    /// The statement wrapped with the filter and the order.
    pub fn sql(&self, dialect: &dyn Dialect) -> String {
        let mut sql = self.base.clone();
        if !self.filter.is_empty() {
            sql = dialect.wrap_where(&sql, &self.filter);
        }
        if !self.order.is_empty() {
            let order: Vec<(String, bool)> =
                self.order.iter().map(|(_, n, d)| (n.clone(), *d)).collect();
            sql = dialect.wrap_order(&sql, &order);
        }
        sql
    }
}

/// A server-side sort or filter running while the previous Result stays on screen: it
/// replaces the Result when it succeeds, and reports its error under the filter bar when it
/// fails.
pub struct PendingRerun {
    pub q: QueryId,
    pub view: ServerView,
    /// It came from the WHERE field, which keeps the keyboard.
    pub typed: bool,
}

pub struct QueryTab {
    /// Unique for the app's lifetime; the dock and the widgets inside key on it.
    pub key: u64,
    pub title: String,
    pub conn: Option<String>,
    /// The server database this tab targets, when it is not the connection's own.
    pub database: Option<String>,
    pub editor: EditorState,
    pub run: Option<TabRun>,
    /// Grid state per result of the run.
    pub grids: HashMap<QueryId, GridState>,
    /// The column widths of the statement's last grid, for the next run's.
    last_widths: Option<GridState>,
    /// Editing state per result of the run.
    pub edits: HashMap<QueryId, ResultEdit>,
    /// The pane of a single statement's run.
    pub pane: SinglePane,
    /// The Plan pane: the last plan and the job computing one.
    pub plan: PlanPane,
    /// The server-side sort and filter the current run applies.
    pub server: Option<ServerView>,
    /// The server-side sort or filter being run, if any.
    pub rerun: Option<PendingRerun>,
    /// Why the last server-side sort or filter failed; the previous Result stays shown.
    pub filter_error: Option<String>,
    /// A cell edited in the value panel.
    pub value_edit: Option<(QueryId, sqlr_ui::ValueEdit)>,
    /// Rows per fetch for this tab's results.
    pub page_size: usize,
    /// The buffer changed since the tab opened; agent edits and typed edits set it.
    pub dirty: bool,
    /// Error sources of the run already turned into markers: 1 once a failed single query
    /// was marked, else the script output lines read.
    marked: usize,
    /// The line of the Output pane to scroll to when it is next drawn.
    output_row: Option<usize>,
    /// Per statement of the run (0 for a single query), the 1-based line and column its
    /// server error pointed at in the buffer when it arrived. Later edits don't move it.
    error_at: HashMap<usize, (usize, usize)>,
    /// The Redis browser this tab shows in place of an editor.
    pub redis: Option<Box<crate::nosql::RedisTab>>,
    /// Set when the tab is an object editor instead of a query editor.
    pub object: Option<Box<ObjectTab>>,
    /// Set when the tab runs document statements (MongoDB, Elasticsearch).
    pub doc: Option<Box<crate::nosql::DocTab>>,
    /// Set when the tab is an administration panel.
    pub admin: Option<Box<crate::admin::AdminTab>>,
    /// Set when the tab shows an object's DDL instead of an editor.
    pub ddl: Option<Box<crate::ddl_tab::DdlTab>>,
    pub(crate) er: Option<Box<crate::schema_tools::ErDialog>>,
    /// Set while a tab of the last session waits for its connection to open.
    pub(crate) restored: Option<Box<crate::open_tabs::RestoredTab>>,
    /// Its text was written for a connection that was deleted since: a run asks for one
    /// instead of taking the explorer's, which may be another database altogether.
    pub(crate) lost_connection: bool,
    /// The statements sent with values in place of their parameters.
    pub(crate) filled: crate::parameters::FilledStatements,
}

/// The color an object kind has in a palette.
type KindColor = fn(&theme::Palette) -> Color32;

impl QueryTab {
    pub fn new(
        key: u64,
        title: String,
        conn: Option<String>,
        sql: &str,
        syntax: Arc<SqlSyntax>,
        page_size: usize,
    ) -> Self {
        let mut editor = EditorState::new(sql, syntax);
        editor.set_snippet_menu(true);
        Self {
            key,
            title,
            conn,
            database: None,
            editor,
            run: None,
            grids: HashMap::new(),
            last_widths: None,
            edits: HashMap::new(),
            pane: SinglePane::Result,
            plan: PlanPane::default(),
            server: None,
            rerun: None,
            filter_error: None,
            value_edit: None,
            page_size,
            dirty: false,
            marked: 0,
            output_row: None,
            error_at: HashMap::new(),
            redis: None,
            object: None,
            doc: None,
            admin: None,
            ddl: None,
            er: None,
            restored: None,
            lost_connection: false,
            filled: Default::default(),
        }
    }

    /// The result the tab shows: the single query, or the selected script result.
    pub fn shown_query(&self, engine: &Engine) -> Option<QueryId> {
        match self.run.as_ref()? {
            TabRun::Single { q, .. } => match self.pane {
                SinglePane::Later(n) => engine.results_from(*q).get(n).copied(),
                _ => Some(*q),
            },
            TabRun::Script { id, pane, .. } => {
                let ScriptPane::Result(n) = pane else {
                    return None;
                };
                let results = script_results(engine, *id);
                results.get(*n).map(|(_, q)| *q)
            }
        }
    }

    /// Whether this is a SQL Editor tab, the only kind agents read, edit and run: not an
    /// object editor, DDL viewer, ER diagram, administration, document or Redis tab.
    pub(crate) fn is_sql_editor(&self) -> bool {
        self.redis.is_none()
            && self.object.is_none()
            && self.doc.is_none()
            && self.admin.is_none()
            && self.ddl.is_none()
            && self.er.is_none()
            && self.restored.is_none()
    }

    /// Whether the tab has a text to type in: a SQL Editor's or a document query's.
    pub(crate) fn has_editor(&self) -> bool {
        self.is_sql_editor() || self.doc.is_some()
    }

    /// The icon of what the tab holds, and its color when it is the kind's own rather than
    /// the connection's. A tab of the last session has the one it will have once opened.
    pub(crate) fn icon(&self) -> (&'static str, Option<KindColor>) {
        use crate::closed_tabs::ClosedTab;
        let admin = |panel: sqlr_ui::AdminPanel| match panel {
            sqlr_ui::AdminPanel::Users => icons::KEY,
            sqlr_ui::AdminPanel::Sessions => icons::CONNECTION,
            sqlr_ui::AdminPanel::Server => icons::SETTINGS,
        };
        let object = |kind| {
            let (icon, color) = sqlr_ui::kind_icon(kind);
            (icon, Some(color))
        };
        if let Some(tab) = self.object.as_deref() {
            return object(tab.state.as_ref().map_or(tab.object.kind, |s| s.kind()));
        }
        if let Some(tab) = self.admin.as_deref() {
            return (admin(tab.panel()), None);
        }
        let icon = match self.restored.as_deref().map(|r| &r.tab) {
            Some(ClosedTab::Object { object: o, .. }) => return object(o.kind),
            Some(ClosedTab::Admin { panel, .. }) => admin(*panel),
            Some(ClosedTab::Er { .. }) => icons::SCHEMA,
            Some(ClosedTab::Ddl { .. }) => icons::SQL,
            None if self.er.is_some() => icons::SCHEMA,
            None if self.ddl.is_some() => icons::SQL,
            _ => icons::DATABASE,
        };
        (icon, None)
    }

    pub fn is_running(&self, engine: &Engine) -> bool {
        if let Some(doc) = &self.doc {
            return doc.is_running(engine);
        }
        if self.redis.is_some() {
            return self
                .conn
                .as_deref()
                .is_some_and(|conn| engine.kv_console(conn, self.key).running);
        }
        match &self.run {
            None => false,
            Some(TabRun::Single { q, .. }) => running_result(engine, *q).is_some(),
            Some(TabRun::Script { id, .. }) => engine.script(*id).is_some_and(|s| !s.read().done),
        }
    }

    /// Interrupts the run: the running script statement, or the query.
    pub fn stop(&self, engine: &Engine) {
        if let Some(doc) = &self.doc {
            return doc.stop(engine);
        }
        if self.redis.is_some() {
            if let Some(conn) = &self.conn {
                engine.kv_cancel_console(conn);
            }
            return;
        }
        match &self.run {
            None => {}
            Some(TabRun::Single { q, .. }) => {
                if let Some(q) = running_result(engine, *q) {
                    engine.cancel(q);
                }
            }
            Some(TabRun::Script { id, .. }) => engine.cancel_script(*id),
        }
    }

    /// Collects a finished explain job, whether its pane is shown or not.
    pub fn poll_plan(&mut self, engine: &Engine) {
        let waiting = self.plan.job.is_some();
        self.plan.poll(engine);
        if waiting
            && let Some(error) = &self.plan.error
            && let (Some(position), Some(origin)) = (error.position, self.plan.origin)
        {
            let at = self.filled.place(origin, position);
            let message = error.message.clone();
            self.plan.error_at = Some(self.line_col(at));
            let mut markers = self.editor.markers().to_vec();
            markers.push(Marker { at, message });
            self.editor.set_markers(markers);
        }
    }

    /// Starts the explain job, forgetting the mark the last one left in the editor.
    fn run_explain(&mut self, engine: &Engine, conn: &str, request: PlanRequest) {
        if let Some(old) = self.plan.error.take()
            && self.plan.error_at.is_some()
        {
            let mut markers = self.editor.markers().to_vec();
            markers.retain(|m| m.message != old.message);
            self.editor.set_markers(markers);
        }
        self.plan.origin = self
            .editor
            .run_target()
            .filter(|target| self.filled.same(&target.sql, &request.sql))
            .map(|target| target.origin);
        let key = self.session(engine, conn);
        self.plan.start(
            engine,
            &key,
            self.database.as_deref(),
            request.sql,
            request.analyze,
        );
    }

    /// Explains `sql` in this tab's session and shows the Plan pane. An Analyze of a
    /// statement that writes waits for the confirmation banner instead of starting.
    pub fn start_explain(
        &mut self,
        engine: &Engine,
        conn: &str,
        sql: String,
        analyze: bool,
        writes: bool,
    ) {
        self.pane = SinglePane::Plan;
        if let Some(TabRun::Script { pane, .. }) = &mut self.run {
            *pane = ScriptPane::Plan;
        }
        if analyze && writes {
            self.plan.pending = Some(PlanRequest { sql, analyze });
            return;
        }
        self.run_explain(engine, conn, PlanRequest { sql, analyze });
    }

    /// Runs the Analyze the confirmation banner was waiting for.
    pub fn confirm_plan(&mut self, engine: &Engine, conn: &str) {
        let Some(request) = self.plan.pending.take() else {
            return;
        };
        self.run_explain(engine, conn, request);
    }

    /// Stops and forgets a plan job when the tab closes.
    pub fn close_plan(&mut self, engine: &Engine) {
        self.plan.release(engine);
    }

    /// Closes the previous run's results and forgets its grids and markers.
    pub fn close_run(&mut self, engine: &Engine) {
        if let Some(rerun) = self.rerun.take() {
            engine.close_result(rerun.q);
        }
        self.filter_error = None;
        match self.run.take() {
            None => {}
            Some(TabRun::Single { q, .. }) => {
                if let Some(mut old) = self.grids.remove(&q) {
                    let mut widths = GridState::default();
                    widths.continue_from(&mut old, false);
                    self.last_widths = Some(widths);
                }
                engine.close_result(q);
            }
            Some(TabRun::Script { id, .. }) => engine.close_script(id),
        }
        self.grids.clear();
        self.edits.clear();
        self.value_edit = None;
        self.marked = 0;
        self.output_row = None;
        self.error_at.clear();
        self.editor.set_markers(Vec::new());
        self.editor.close_completion();
    }

    /// The row edits staged in the run's grids and not applied yet, and the value typed in the
    /// Value panel: `close_run` drops them.
    pub fn grid_pending(&self) -> usize {
        let typed = self.value_edit.as_ref().is_some_and(|(_, e)| e.changed());
        self.grids
            .values()
            .filter_map(|g| g.edits.as_ref())
            .map(|e| e.pending())
            .sum::<usize>()
            + usize::from(typed)
    }

    /// Stages what was typed in the Value panel for result `q` and closes its editor; an
    /// untouched one just closes. `false` when the text is not a value of the column: the
    /// editor stays, with the reason.
    pub(crate) fn commit_value_edit(&mut self, q: QueryId, rows: &sqlr_core::RowBuffer) -> bool {
        let Some((_, edit)) = &mut self.value_edit else {
            return true;
        };
        let staged = if edit.changed() {
            rows.columns()
                .get(edit.col)
                .ok_or_else(|| "The result is closed".to_owned())
                .and_then(|meta| edit.save(meta).map_err(|e| e.to_string()))
                .and_then(|value| {
                    let grid = self.grids.get_mut(&q).ok_or("The result is closed")?;
                    grid.set_cell(rows, edit.row, edit.col, value)
                        .map_err(|e| e.to_string())
                })
        } else {
            Ok(())
        };
        match staged {
            Ok(()) => {
                self.value_edit = None;
                true
            }
            Err(e) => {
                edit.error = Some(e);
                false
            }
        }
    }

    /// Everything typed in the tab and not applied or saved yet: row edits, an object's or
    /// role's pending changes, a Redis value, a document's JSON. Closing the tab drops it.
    pub(crate) fn unapplied(&mut self) -> usize {
        self.grid_pending()
            + self.object.as_deref_mut().map_or(0, |o| o.pending())
            + self.admin.as_deref().map_or(0, |a| a.pending())
            + self
                .redis
                .as_deref()
                .map_or(0, |r| usize::from(r.has_unsaved_edit()))
            + self.doc.as_deref().map_or(0, |d| d.unsaved())
    }

    /// Drops what a run replaces: the grids' row edits and a document's open JSON editor.
    pub(crate) fn discard_run_edits(&mut self) {
        for grid in self.grids.values_mut() {
            grid.discard_edits();
        }
        self.value_edit = None;
        if let Some(doc) = self.doc.as_deref_mut() {
            doc.discard_json();
        }
    }

    /// The session this tab runs on, on `conn`.
    pub fn session(&self, engine: &Engine, conn: &str) -> SessionKey {
        engine.session(conn, Some(self.key))
    }

    /// Runs one statement on `conn` in place of the previous run.
    pub fn run_single(&mut self, engine: &Engine, conn: &str, target: RunRequest) {
        self.run_sql(engine, conn, target.sql, Some(target.origin));
    }

    /// Runs `sql` as the tab's single statement; `origin` locates it in the buffer.
    pub fn run_sql(
        &mut self,
        engine: &Engine,
        conn: &str,
        sql: String,
        origin: Option<usize>,
    ) -> QueryId {
        self.close_run(engine);
        self.pane = SinglePane::Result;
        let key = self.session(engine, conn);
        let q = engine.execute_in(&key, self.database.as_deref(), sql, self.page_size);
        self.run = Some(TabRun::Single { q, origin });
        self.keep_widths(q);
        q
    }

    /// The single result whose rows a rollback undid and that can be read again unasked: a
    /// table's rows, with no edit pending.
    pub fn undone_rows(&self, engine: &Engine) -> Option<QueryId> {
        let Some(TabRun::Single { q, .. }) = self.run else {
            return None;
        };
        let edits = self.grids.get(&q)?.edits.as_ref()?;
        let applying = self.edits.get(&q).is_some_and(|e| e.applying.is_some());
        if edits.pending() > 0 || applying || self.rerun.is_some() {
            return None;
        }
        let result = engine.result(q)?;
        let result = result.read();
        (result.undone && self.editor.syntax().classify_script(&result.sql) == StatementClass::Read)
            .then_some(q)
    }

    /// Runs a server-side sort or filter (`sql`) while the current Result stays shown.
    /// `typed`: it was asked for in the WHERE field, which keeps the keyboard.
    pub fn start_rerun(
        &mut self,
        engine: &Engine,
        conn: &str,
        sql: String,
        view: ServerView,
        typed: bool,
    ) {
        if let Some(previous) = self.rerun.take() {
            engine.close_result(previous.q);
        }
        self.filter_error = None;
        let key = self.session(engine, conn);
        let q = engine.execute_in(&key, self.database.as_deref(), sql, self.page_size);
        self.rerun = Some(PendingRerun { q, view, typed });
    }

    /// Swaps in the server-side sort or filter once its first page arrived, or keeps the
    /// previous Result and remembers the error when it failed.
    pub fn poll_rerun(&mut self, engine: &Engine) {
        let Some(q) = self.rerun.as_ref().map(|r| r.q) else {
            return;
        };
        let status = engine.result(q).map(|r| r.read().status.clone());
        match status {
            Some(QueryStatus::Running) => {}
            Some(QueryStatus::Failed(e)) => {
                self.rerun = None;
                engine.close_result(q);
                self.filter_error = Some(e.message);
            }
            None | Some(QueryStatus::Cancelled) => {
                self.rerun = None;
                engine.close_result(q);
            }
            Some(_) => {
                let Some(rerun) = self.rerun.take() else {
                    return;
                };
                let mut old = match &self.run {
                    Some(TabRun::Single { q, .. }) => self.grids.remove(q),
                    _ => None,
                };
                self.close_run(engine);
                self.pane = SinglePane::Result;
                self.run = Some(TabRun::Single {
                    q: rerun.q,
                    origin: None,
                });
                let grid = self.grids.entry(rerun.q).or_default();
                if let Some(old) = &mut old {
                    grid.continue_from(old, false);
                }
                grid.refocus_filter = rerun.typed;
                grid.sort = rerun.view.order.iter().map(|(c, _, d)| (*c, *d)).collect();
                grid.server_sort = Some(grid.sort.clone());
                grid.where_filter = rerun.view.filter.clone();
                self.server = Some(rerun.view);
            }
        }
    }

    /// Runs an object's Data page (`sql`, a read) in place of the previous run: it opens no
    /// Manual transaction, so the editor's own applies are not refused for it.
    pub fn run_page(&mut self, engine: &Engine, conn: &str, sql: String) -> QueryId {
        self.close_run(engine);
        self.pane = SinglePane::Result;
        let key = self.session(engine, conn);
        let q = engine.read_in(&key, self.database.as_deref(), sql, self.page_size);
        self.run = Some(TabRun::Single { q, origin: None });
        self.keep_widths(q);
        q
    }

    /// Gives the grid of `q` the widths the previous one was left with; a different column
    /// set starts with measured ones.
    fn keep_widths(&mut self, q: QueryId) {
        if let Some(mut last) = self.last_widths.take() {
            let grid = self.grids.entry(q).or_default();
            grid.continue_from(&mut last, false);
        }
    }

    /// Runs `targets` as a script on `conn` in place of the previous run.
    pub fn run_script(
        &mut self,
        engine: &Engine,
        conn: &str,
        targets: Vec<RunRequest>,
        on_error: ScriptOnError,
    ) {
        self.close_run(engine);
        self.pane = SinglePane::Result;
        let origins = targets.iter().map(|t| t.origin).collect();
        let statements = targets.into_iter().map(|t| t.sql).collect();
        let id = engine.execute_script_in(
            &self.session(engine, conn),
            self.database.as_deref(),
            statements,
            self.page_size,
            on_error,
        );
        self.run = Some(TabRun::Script {
            id,
            origins,
            pane: ScriptPane::Result(0),
        });
    }

    /// Turns new server error positions of the run into editor markers.
    fn update_markers(&mut self, engine: &Engine) {
        let mut new = Vec::new();
        let mut failure = false;
        match &self.run {
            None => return,
            Some(TabRun::Single { q, origin }) => {
                if self.marked > 0 {
                    return;
                }
                let Some(origin) = *origin else {
                    return;
                };
                for (n, q) in engine.results_from(*q).into_iter().enumerate() {
                    let Some(result) = engine.result(q) else {
                        return;
                    };
                    let r = result.read();
                    let QueryStatus::Failed(e) = &r.status else {
                        continue;
                    };
                    self.marked = 1;
                    // The results before it would look like the whole statement went well.
                    if n > 0 {
                        self.pane = SinglePane::Later(n);
                    }
                    if let Some(pos) = e.position {
                        let place = self.filled.place(origin, pos);
                        let at = self.line_col(place);
                        self.error_at.insert(0, at);
                        new.push(Marker {
                            at: place,
                            message: e.message.clone(),
                        });
                    }
                }
            }
            Some(TabRun::Script { id, origins, .. }) => {
                let Some(script) = engine.script(*id) else {
                    return;
                };
                let s = script.read();
                // The first failure brings its message forward: the result of a statement
                // before it would look like the whole script went well.
                let first = s.output.iter().position(|l| l.error.is_some());
                failure = first.is_some_and(|line| line >= self.marked);
                if failure {
                    self.output_row = first;
                }
                for line in s.output.iter().skip(self.marked) {
                    if let Some(e) = &line.error
                        && let (Some(pos), Some(origin)) = (e.position, origins.get(line.statement))
                    {
                        let place = self.filled.place(*origin, pos);
                        let at = self.line_col(place);
                        self.error_at.insert(line.statement, at);
                        new.push(Marker {
                            at: place,
                            message: e.message.clone(),
                        });
                    }
                }
                self.marked = s.output.len();
                drop(s);
                let results = script_results(engine, *id);
                // A rows result can also fail later, on a fetch: locate that error too.
                for (statement, q) in results {
                    if self.error_at.contains_key(&statement) {
                        continue;
                    }
                    let Some(result) = engine.result(q) else {
                        continue;
                    };
                    let r = result.read();
                    if let QueryStatus::Failed(e) = &r.status
                        && let (Some(pos), Some(origin)) = (e.position, origins.get(statement))
                    {
                        let at = self.line_col(self.filled.place(*origin, pos));
                        self.error_at.insert(statement, at);
                    }
                }
            }
        }
        if failure && let Some(TabRun::Script { pane, .. }) = &mut self.run {
            *pane = ScriptPane::Output;
        }
        if !new.is_empty() {
            let mut markers = self.editor.markers().to_vec();
            markers.extend(new);
            self.editor.set_markers(markers);
        }
    }

    /// The 1-based line and column of the server error of the run's statement `statement`
    /// (0 for a single query), once it has arrived.
    fn error_at(&self, statement: usize) -> Option<(usize, usize)> {
        self.error_at.get(&statement).copied()
    }

    /// Puts the caret at a 1-based line and column of the editor, and the keyboard there.
    fn go_to(&mut self, line: usize, column: usize) {
        go_to(&mut self.editor, line, column);
    }

    /// 1-based line and column of buffer char offset `at`.
    fn line_col(&self, at: usize) -> (usize, usize) {
        line_col(&self.editor, at)
    }
}

/// The result of `q`'s statement that is being read now.
fn running_result(engine: &Engine, q: QueryId) -> Option<QueryId> {
    let running = |q: &QueryId| {
        engine
            .result(*q)
            .is_some_and(|r| r.read().status == QueryStatus::Running)
    };
    engine.results_from(q).into_iter().find(running)
}

/// Every rows result of a script with its statement's index: a statement can return several.
fn script_results(engine: &Engine, id: ScriptId) -> Vec<(usize, QueryId)> {
    let Some(script) = engine.script(id) else {
        return Vec::new();
    };
    // Copied out: no script guard is held while the engine is called.
    let results = script.read().results.clone();
    results
        .into_iter()
        .flat_map(|(i, q)| engine.results_from(q).into_iter().map(move |q| (i, q)))
        .collect()
}

/// Whether Explain Analyze of `sql` changes data, which the user confirms first. A database
/// that refuses to analyze it says so at once instead.
fn analyze_writes(dialect: Option<&dyn Dialect>, sql: &str) -> bool {
    dialect.is_none_or(|d| {
        d.syntax().classify(sql) != StatementClass::Read
            && !matches!(d.explain_spec(sql, true), Err(e) if e.kind == ErrorKind::Unsupported)
    })
}

/// Puts the caret of `editor` at a 1-based line and column, and the keyboard there.
pub(crate) fn go_to(editor: &mut EditorState, line: usize, column: usize) {
    let text = editor.text();
    let offset = text
        .split('\n')
        .take(line.saturating_sub(1))
        .map(|l| l.chars().count() + 1)
        .sum::<usize>()
        + column.saturating_sub(1);
    editor.set_caret_char(offset);
    editor.request_focus();
}

/// 1-based line and column of char offset `at` of `editor`'s buffer.
pub(crate) fn line_col(editor: &EditorState, at: usize) -> (usize, usize) {
    let p = editor.model().buffer().pos_of_char(at);
    (p.line + 1, p.col + 1)
}

/// Work the dock area asks for; applied once the dock is drawn (and no result guard is held).
pub enum TabCommand {
    /// Explains the statement at the caret of `tab`.
    Explain {
        tab: u64,
        analyze: bool,
    },
    /// A toast.
    Notify(sqlr_ui::ToastKind, String),
    /// A toast about a file just written: what it holds, and where it is.
    Exported(String, std::path::PathBuf),
    /// Opens a table's data (a double-click in the ER diagram).
    OpenTable {
        conn: String,
        database: Option<String>,
        schema: String,
        name: String,
    },
    FetchMore(QueryId),
    /// Reads a result again, asking first when it holds edits.
    Refresh {
        tab: u64,
        q: QueryId,
    },
    /// From the error of a run that reached no server.
    Reconnect(String),
    EditConnection(String),
    OpenResultTable {
        tab: u64,
        q: QueryId,
    },
    /// "Add a key…" on a result whose table has none.
    AddResultKey {
        tab: u64,
        q: QueryId,
    },
    /// The changes bar of a result.
    Changes {
        tab: u64,
        q: QueryId,
        action: ChangesAction,
    },
    /// An action of a result's grid.
    Grid {
        tab: u64,
        q: QueryId,
        action: GridAction,
    },
    /// "Export…" in a result's status bar.
    Export {
        tab: u64,
        q: QueryId,
    },
    /// The tab's close button: the app asks first when its transaction is open.
    RequestClose(u64),
    /// "Close tabs to the left" from the tab's context menu.
    CloseTabsLeft(u64),
    /// "Close tabs to the right" from the tab's context menu.
    CloseTabsRight(u64),
    CloseAllTabs(u64),
    CloseOtherTabs(u64),
    /// "Rename…" from the tab's context menu.
    RenameTab(u64),
    /// Moves the tab to a group of its own beside the one it is in.
    SplitTab(u64, egui_dock::Split),
    /// "Move to its own window".
    DetachTab(u64),
    AttachTab(u64),
    /// "Save as snippet…" from the tab's editor context menu.
    SaveSnippet(u64),
    /// The breadcrumb's connection or database: select the tab's connection in the explorer.
    RevealConnection(u64),
    /// Selects the database used by this query tab.
    ChangeDatabase {
        tab: u64,
        database: String,
    },
    Add,
    /// A change from a Redis tab.
    Redis {
        tab: u64,
        command: crate::nosql::RedisCommand,
    },
    /// An object tab's editor action.
    Object {
        key: u64,
        action: sqlr_ui::ObjectEditorAction,
    },
    /// A run or an edit from a document tab.
    Doc {
        tab: u64,
        command: crate::nosql::DocCommand,
    },
    /// Opens a tab of the last session; `asked` is a click on its button.
    OpenRestored {
        key: u64,
        asked: bool,
    },
    /// An object tab's "Apply grants" (Permissions).
    ApplyGrants(u64),
    /// An object tab's Data page is stale but holds row edits: ask before dropping them.
    DiscardData(u64),
    /// A DDL tab's toolbar action.
    Ddl {
        key: u64,
        action: crate::ddl_tab::DdlAction,
    },
    /// An administration tab's command.
    Admin {
        key: u64,
        command: crate::admin::AdminCommand,
    },
}

pub struct Viewer<'a> {
    pub engine: &'a Engine,
    /// Answers a native file dialog instead of opening it (tests).
    pub file_answer: Option<&'a std::path::PathBuf>,
    /// Dialects of the saved connections, by connection id.
    pub dialects: &'a HashMap<String, Arc<dyn Dialect>>,
    pub connections: &'a [ConnectionConfig],
    /// Connections whose driver edits results.
    pub editable: &'a HashSet<String>,
    /// Connections whose driver produces query plans.
    pub explain: &'a HashSet<String>,
    /// Profile colors of the saved connections that have one, by connection id.
    pub tints: &'a HashMap<String, [u8; 3]>,
    /// The grids' display formats, per connection.
    pub formats: &'a crate::prefs::Formats,
    pub show_value_panel: bool,
    /// Failed statements are included in the error panel's copied details.
    pub include_sql: bool,
    /// The keys of each leaf's active tab (their titles are underlined).
    pub active: HashSet<u64>,
    /// The one of them the toolbar and the menus act on.
    pub focused: Option<u64>,
    /// Each leaf's tab keys, left to right, so the tab context menu knows whether there
    /// are neighbours to close.
    pub leaves: &'a HashMap<egui_dock::NodePath, Vec<u64>>,
    pub palette: Palette,
    /// The icon font of tab titles.
    pub icon_font: FontId,
    pub commands: Vec<TabCommand>,
    /// Where the title of each leaf's active tab was drawn, even when scrolled out of sight.
    pub title_rects: HashMap<u64, egui::Rect>,
}

/// The database a tab's statements run on, when it is not the connection's own database
/// (`own_database`, when the session names one).
pub(crate) fn target_database<'a>(
    tab_database: Option<&'a str>,
    own_database: Option<&str>,
) -> Option<&'a str> {
    tab_database.filter(|db| own_database != Some(*db))
}

impl egui_dock::TabViewer for Viewer<'_> {
    type Tab = QueryTab;

    fn id(&mut self, tab: &mut QueryTab) -> Id {
        Id::new(("query_tab", tab.key))
    }

    /// A database icon in the connection's color, or else its profile's, then the title
    /// (underlined in the accent on the active tab; the tab's text color applies to it).
    fn title(&mut self, tab: &mut QueryTab) -> WidgetText {
        let p = self.palette;
        let conn = tab
            .conn
            .as_ref()
            .and_then(|id| self.connections.iter().find(|c| &c.id == id));
        let tint = tab.conn.as_ref().and_then(|id| self.tints.get(id)).copied();
        let icon_color = match conn {
            Some(c) => c
                .color
                .or(tint)
                .map_or(p.icon_table, |[r, g, b]| Color32::from_rgb(r, g, b)),
            None => p.text_disabled,
        };
        let font = FontId::proportional(13.0);
        // Whatever the tab holds, what closing it would drop is counted beside its name.
        let unapplied = tab.unapplied();
        if let Some(object) = tab.object.as_deref() {
            tab.title = object.title();
        }
        let (icon, kind_color) = tab.icon();
        let icon_color = kind_color.map_or(icon_color, |color| color(&p));
        let mut job = LayoutJob::default();
        job.append(
            icon,
            0.0,
            TextFormat::simple(self.icon_font.clone(), icon_color),
        );
        job.append(
            &tab.title,
            Spacing::S + 2.0,
            TextFormat::simple(font.clone(), Color32::PLACEHOLDER),
        );
        if unapplied > 0 {
            let badge = format!(" ● {unapplied}");
            job.append(&badge, 0.0, TextFormat::simple(font, p.warning));
        }
        job.into()
    }

    fn on_tab_button(&mut self, tab: &mut QueryTab, response: &egui::Response) {
        let active = self.active.contains(&tab.key);
        // An object's title is its name; the others are only labels.
        let renames = tab.object.is_none();
        response.context_menu(|ui| {
            tab_context_menu(ui, tab.key, renames, self.leaves, &mut self.commands);
        });
        let pending = match tab.unapplied() {
            0 => String::new(),
            n => format!(", {}", sqlr_core::counted(n, "pending change")),
        };
        // The dock draws the title as text only: this names the tab for a screen reader.
        response.widget_info(|| {
            egui::WidgetInfo::selected(
                egui::WidgetType::SelectableLabel,
                true,
                active,
                format!("Tab: {}{pending}", tab.title),
            )
        });
        let rect = response.rect;
        // The color of the profile, on tabs whose icon has one of its own too.
        if let Some([r, g, b]) = tab.conn.as_ref().and_then(|id| self.tints.get(id)) {
            let stripe = egui::Rect::from_center_size(
                egui::pos2(rect.left() + 4.0, rect.center().y),
                egui::vec2(3.0, 14.0),
            );
            response
                .ctx
                .layer_painter(response.layer_id)
                .with_clip_rect(response.interact_rect)
                .rect_filled(stripe, 1.5, Color32::from_rgb(*r, *g, *b));
        }
        if active {
            self.title_rects.insert(tab.key, rect);
            // With the work area split, only one of the tabs in front takes the commands.
            let color = if self.focused == Some(tab.key) {
                self.palette.accent
            } else {
                self.palette.text_disabled
            };
            // Only over the part in sight: the strip scrolls.
            response
                .ctx
                .layer_painter(response.layer_id)
                .with_clip_rect(response.interact_rect)
                .hline(rect.x_range(), rect.bottom() - 1.0, Stroke::new(2.0, color));
        }
    }

    fn ui(&mut self, ui: &mut egui::Ui, tab: &mut QueryTab) {
        // The grids below read the formats of this tab's connection.
        let formats = self.formats.for_conn(tab.conn.as_deref());
        sqlr_ui::set_data_formats(ui.ctx(), formats.clone());
        if let Some(restored) = tab.restored.as_deref() {
            let conn = tab.conn.as_deref().unwrap_or_default();
            let name = self
                .connections
                .iter()
                .find(|c| c.id == conn)
                .map_or(conn, |c| c.name.as_str());
            crate::open_tabs::restored_ui(ui, tab, restored, self.engine, name, &mut self.commands);
            return;
        }
        tab.poll_plan(self.engine);
        tab.poll_rerun(self.engine);
        if let (Some(redis), Some(conn)) = (tab.redis.as_deref_mut(), tab.conn.as_deref()) {
            crate::nosql::redis_ui(ui, tab.key, conn, redis, self.engine, &mut self.commands);
            return;
        }
        if tab.object.is_some() {
            self.object_ui(ui, tab);
            return;
        }
        if let Some(doc) = tab.doc.as_deref_mut() {
            let conn = tab.conn.as_deref().unwrap_or_default();
            let mut cx = crate::nosql::DocCx {
                tab: tab.key,
                engine: self.engine,
                connections: self.connections,
                conn,
                link: error_link(self.engine, conn, tab.key),
                database: tab.database.as_deref(),
                include_sql: self.include_sql,
                show_value_panel: self.show_value_panel,
                commands: &mut self.commands,
            };
            crate::nosql::doc_ui(ui, &mut tab.editor, doc, &mut cx);
            return;
        }
        if let Some(er) = tab.er.as_deref_mut() {
            use crate::schema_tools::ErEvent;
            match er.show_ui(ui, self.engine, self.file_answer) {
                Some(ErEvent::Notice(kind, text)) => {
                    self.commands.push(TabCommand::Notify(kind, text));
                }
                Some(ErEvent::Exported(path)) => {
                    self.commands
                        .push(TabCommand::Exported("the diagram".into(), path));
                }
                Some(ErEvent::OpenTable(table)) => {
                    let (database, schema) = er.schema();
                    self.commands.push(TabCommand::OpenTable {
                        conn: er.conn().to_string(),
                        database: table.database.or(database),
                        schema: table.schema.unwrap_or(schema),
                        name: table.name,
                    });
                }
                Some(ErEvent::Reload) => er.reload(self.engine),
                None => {}
            }
            return;
        }
        if let Some(ddl) = tab.ddl.as_deref_mut() {
            let syntax = self
                .dialects
                .get(&ddl.conn)
                .map_or_else(SqlSyntax::ansi, |d| d.syntax());
            if let Some(action) = ddl.show(ui, self.engine, &syntax) {
                self.commands.push(TabCommand::Ddl {
                    key: tab.key,
                    action,
                });
            }
            return;
        }
        if let Some(admin) = tab.admin.as_deref_mut() {
            let dialect = self.dialects.get(admin.conn()).map(|d| &**d);
            if let Some(command) = admin.show(ui, self.engine, dialect, tab.key) {
                self.commands.push(TabCommand::Admin {
                    key: tab.key,
                    command,
                });
            }
            return;
        }
        tab.update_markers(self.engine);
        let conn = tab.conn.as_deref();
        // The database the tab's statements run on, when it is not the connection's own.
        let own = conn.and_then(|c| self.engine.session_database(c));
        let database = target_database(tab.database.as_deref(), own.as_deref());
        let dialect = tab.conn.as_ref().and_then(|c| self.dialects.get(c));
        let catalog = TabCatalog::new(self.engine, conn, database, dialect.map(|d| &**d));
        if let Some(conn) = conn {
            catalog.prefetch(self.engine, conn, database);
        }
        egui::Panel::top(Id::new(("breadcrumb", tab.key)))
            .exact_size(Spacing::BREADCRUMB)
            .frame(
                egui::Frame::NONE
                    .fill(self.palette.bg_editor)
                    .inner_margin(egui::Margin::symmetric(Spacing::M as i8, 0)),
            )
            .show(ui, |ui| {
                let cfg = conn.and_then(|c| self.connections.iter().find(|x| x.id == c));
                let name = cfg.map(|c| c.name.as_str());
                if let Some(command) = crate::shell::tab_breadcrumb(ui, self.engine, tab, name) {
                    self.commands.push(command);
                }
            });
        // The results get the larger share by default; the editor can still be dragged
        // taller.
        let split = Id::new(("editor_split", tab.key));
        theme::editor_split(ui, split, self.palette.bg_editor, |ui| {
            let output = query_editor(ui, &mut tab.editor, &catalog);
            let rect = ui.max_rect();
            let p = theme::palette(ui.ctx());
            ui.painter()
                .hline(rect.x_range(), rect.bottom(), Stroke::new(1.0, p.border));
            ui.painter().hline(
                (rect.center().x - 14.0)..=(rect.center().x + 14.0),
                rect.bottom() - 2.0,
                Stroke::new(2.0, p.text_disabled),
            );
            tab.dirty |= output.changed;
            if let Some(notice) = output.notice {
                self.commands
                    .push(TabCommand::Notify(ToastKind::Info, notice.into()));
            }
            if output.save_snippet {
                self.commands.push(TabCommand::SaveSnippet(tab.key));
            }
            if let Some(conn) = conn {
                for need in output.needs {
                    self.engine.load_catalog_in(conn, database, need);
                }
            }
        });
        let mut cx = ViewCx {
            engine: self.engine,
            dialect: dialect.map(|d| &**d),
            editable: tab.conn.as_ref().is_some_and(|c| self.editable.contains(c)),
            explain: tab.conn.as_ref().is_some_and(|c| self.explain.contains(c)),
            connections: self.connections,
            include_sql: self.include_sql,
            commands: &mut self.commands,
        };
        run_view(ui, tab, &mut cx);
    }

    /// The app closes the tab itself (after asking, when its transaction is open).
    fn on_close(&mut self, tab: &mut QueryTab) -> egui_dock::tab_viewer::OnCloseResponse {
        self.commands.push(TabCommand::RequestClose(tab.key));
        egui_dock::tab_viewer::OnCloseResponse::Ignore
    }

    fn on_add(&mut self, _path: egui_dock::NodePath) {
        self.commands.push(TabCommand::Add);
    }

    /// The editor and the grid scroll themselves.
    fn scroll_bars(&self, _tab: &QueryTab) -> [bool; 2] {
        [false, false]
    }
}

/// A tab's context menu. What needs a neighbour in the same group is off without one.
fn tab_context_menu(
    ui: &mut egui::Ui,
    key: u64,
    renames: bool,
    leaves: &HashMap<egui_dock::NodePath, Vec<u64>>,
    commands: &mut Vec<TabCommand>,
) {
    use sqlr_ui::theme::menu;
    let Some((path, keys)) = leaves.iter().find(|(_, keys)| keys.contains(&key)) else {
        return;
    };
    let index = keys.iter().position(|tab| *tab == key);
    let left = index.is_some_and(|i| i > 0);
    let right = index.is_some_and(|i| i + 1 < keys.len());
    let others = left || right;
    type Shortcut = Option<sqlr_core::ActionId>;
    let mut item = |ui: &mut egui::Ui, label: &str, action: Shortcut, on: bool, command| {
        let shortcut = action.and_then(|a| sqlr_ui::keymap::shortcut(ui.ctx(), a));
        let entry = menu::MenuItem::new(label).shortcut(shortcut).enabled(on);
        if entry.ui(ui).clicked() {
            commands.push(command);
            ui.close();
        }
    };
    let close = Some(sqlr_core::ActionId::CloseTab);
    item(ui, "Close tab", close, true, TabCommand::RequestClose(key));
    let command = TabCommand::CloseOtherTabs(key);
    item(ui, "Close other tabs", None, others, command);
    let command = TabCommand::CloseTabsLeft(key);
    item(ui, "Close tabs to the left", None, left, command);
    let command = TabCommand::CloseTabsRight(key);
    item(ui, "Close tabs to the right", None, right, command);
    let command = TabCommand::CloseAllTabs(key);
    item(ui, "Close all tabs", None, others, command);
    menu::separator(ui);
    if renames {
        item(ui, "Rename…", None, true, TabCommand::RenameTab(key));
    }
    // The last tab of a group has nothing to be split from.
    let command = TabCommand::SplitTab(key, egui_dock::Split::Right);
    item(ui, "Split right", None, others, command);
    let command = TabCommand::SplitTab(key, egui_dock::Split::Below);
    item(ui, "Split down", None, others, command);
    let detach = path.surface.is_main() || others;
    let command = TabCommand::DetachTab(key);
    item(ui, "Move to its own window", None, detach, command);
    if !path.surface.is_main() {
        let command = TabCommand::AttachTab(key);
        item(ui, "Move back to the main window", None, true, command);
    }
}

impl Viewer<'_> {
    /// An object tab: the object editor, and below it, on the Data sub-tab, the tab's run
    /// (the object's first page) drawn like any result, with the same grid editing.
    fn object_ui(&mut self, ui: &mut egui::Ui, tab: &mut QueryTab) {
        let Some(object) = tab.object.as_deref_mut() else {
            return;
        };
        let conn = object.conn.clone();
        let dialect = self.dialects.get(&conn);
        let syntax = dialect.map_or_else(SqlSyntax::ansi, |d| d.syntax());
        let action = object.show(ui, self.engine, tab.key, syntax);
        if object.take_apply_grants() {
            self.commands.push(TabCommand::ApplyGrants(tab.key));
        }
        let (stale, data) = (object.take_data_stale(), object.data_shown());
        if let Some(action) = action {
            self.commands.push(TabCommand::Object {
                key: tab.key,
                action,
            });
        }
        if stale {
            if tab.grid_pending() > 0 {
                // The app asks before the Data page's row edits are dropped.
                self.commands.push(TabCommand::DiscardData(tab.key));
            } else {
                tab.close_run(self.engine);
            }
        }
        if !data {
            return;
        }
        let mut cx = ViewCx {
            engine: self.engine,
            dialect: dialect.map(|d| &**d),
            editable: self.editable.contains(&conn),
            explain: false,
            connections: self.connections,
            include_sql: self.include_sql,
            commands: &mut self.commands,
        };
        match &tab.run {
            Some(TabRun::Single { q, .. }) => {
                let q = *q;
                result_view(ui, tab, &mut cx, q, 0);
            }
            _ => hint(ui, "Loading…"),
        }
    }
}

fn run_view(ui: &mut egui::Ui, tab: &mut QueryTab, cx: &mut ViewCx<'_>) {
    match &tab.run {
        None => single_view(ui, tab, cx, None),
        Some(TabRun::Single { q, .. }) => {
            let q = *q;
            single_view(ui, tab, cx, Some(q));
        }
        Some(TabRun::Script { id, pane, .. }) => {
            let (id, pane) = (*id, *pane);
            script_view(ui, tab, cx, id, pane);
        }
    }
}

/// What a tab's run view needs besides the tab.
pub(crate) struct ViewCx<'a> {
    pub engine: &'a Engine,
    /// The tab connection's dialect.
    pub dialect: Option<&'a dyn Dialect>,
    /// The tab connection's driver edits results.
    pub editable: bool,
    /// The tab connection's driver produces query plans.
    pub explain: bool,
    /// Saved connections, for the names the error details carry.
    pub connections: &'a [ConnectionConfig],
    /// Whether failed statements are copied with their details.
    pub include_sql: bool,
    pub commands: &'a mut Vec<TabCommand>,
}

/// Whether the table editor can alter the tables of connection `conn`.
fn alters_tables(engine: &Engine, connections: &[ConnectionConfig], conn: Option<&str>) -> bool {
    connections
        .iter()
        .find(|c| Some(c.id.as_str()) == conn)
        .and_then(|c| engine.manifest(&c.driver)?.editing)
        .is_some_and(|e| e.alter.contains(&sqlr_core::ObjectKind::Table))
}

/// What the strip keeps at its right for the Explain button, and for the progress of a
/// script.
const EXPLAIN_WIDTH: f32 = 148.0;
/// The Explain button without its name.
const EXPLAIN_ICON_WIDTH: f32 = 64.0 + Spacing::S;
/// The least the results of a run scroll in.
const RESULTS_WIDTH: f32 = 100.0;
const PROGRESS_WIDTH: f32 = 130.0;

/// The strip of panes above a run: `labels` as selectable tabs (returns the one clicked).
/// A label is `(text, selected, enabled)`. The first `scrolling` of them, the results,
/// scroll sideways when they do not fit beside the others and `extra`, which takes `progress`
/// besides the Explain button; in a group too narrow for the others, all of them scroll.
fn pane_strip(
    ui: &mut egui::Ui,
    labels: &[(String, bool, bool)],
    scrolling: usize,
    progress: f32,
    extra: impl FnOnce(&mut egui::Ui),
) -> Option<usize> {
    let mut picked = None;
    // The tab brought into view last: only another one is, so the wheel can leave it.
    let seen_id = ui.id().with("pane_strip_selected");
    let seen: Option<usize> = ui.data(|d| d.get_temp(seen_id));
    let selected = labels.iter().position(|(_, selected, _)| *selected);
    let mut tab = |ui: &mut egui::Ui, i: usize| {
        let (label, on, enabled) = &labels[i];
        let response = ui
            .add_enabled_ui(*enabled, |ui| ui.selectable_label(*on, label))
            .inner;
        if response.clicked() {
            picked = Some(i);
        }
        response
    };
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = Spacing::S;
        let font = egui::TextStyle::Button.resolve(ui.style());
        let around = 2.0 * ui.spacing().button_padding.x + Spacing::S;
        let rest: f32 = labels[scrolling..]
            .iter()
            .map(|(label, ..)| {
                let text = ui.painter().layout_no_wrap(
                    label.clone(),
                    font.clone(),
                    egui::Color32::PLACEHOLDER,
                );
                text.size().x + around
            })
            .sum();
        let free = ui.available_width() - progress;
        // Explain gives its name up before the results lose their place.
        let (scrolling, room) = if free - rest - EXPLAIN_WIDTH >= RESULTS_WIDTH {
            (scrolling, free - rest - EXPLAIN_WIDTH)
        } else if free - rest - EXPLAIN_ICON_WIDTH >= RESULTS_WIDTH {
            (scrolling, free - rest - EXPLAIN_ICON_WIDTH)
        } else {
            (labels.len(), (free - EXPLAIN_ICON_WIDTH).max(40.0))
        };
        // The wheel scrolls them too, though they only go sideways.
        let wheel = std::mem::replace(&mut ui.style_mut().always_scroll_the_only_direction, true);
        egui::ScrollArea::horizontal()
            .id_salt("results")
            // It would underline the names; a cut one says that there is more.
            .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysHidden)
            .max_width(room)
            .show(ui, |ui| {
                for i in 0..scrolling {
                    let response = tab(ui, i);
                    if response.gained_focus() || (selected == Some(i) && seen != selected) {
                        response.scroll_to_me(None);
                    }
                }
            });
        ui.style_mut().always_scroll_the_only_direction = wheel;
        for i in scrolling..labels.len() {
            tab(ui, i);
        }
        extra(ui);
    });
    if seen != selected
        && let Some(selected) = selected
    {
        ui.data_mut(|d| d.insert_temp(seen_id, selected));
    }
    picked
}

/// Why the database cannot run `sql` to measure its plan; `None` when it can, or when it
/// has no plan of it at all.
pub(crate) fn no_analyze(dialect: Option<&dyn Dialect>, sql: &str) -> Option<String> {
    let dialect = dialect?;
    let refused = dialect.explain_spec(sql, true).err()?;
    dialect
        .explain_spec(sql, false)
        .ok()
        .map(|_| refused.message)
}

/// The Explain split button at the right of a run's strip: `Explain` on a click, the
/// chevron for `Explain Analyze`.
fn explain_controls(ui: &mut egui::Ui, tab: &mut QueryTab, cx: &mut ViewCx<'_>) {
    let p = theme::palette(ui.ctx());
    let target = tab.editor.run_target();
    let conn = tab.conn.clone();
    let enabled = cx.explain && conn.is_some() && target.is_some();
    let tip = if !cx.explain {
        crate::availability::NO_PLANS.to_string()
    } else if conn.is_none() {
        "Open a connection to explain this statement".to_string()
    } else if let Some(target) = &target {
        format!(
            "{}\n{}",
            sqlr_ui::keymap::tooltip(
                ui.ctx(),
                "Explain the statement at the caret",
                sqlr_core::ActionId::Explain
            ),
            sqlr_core::statement_line(&target.sql)
        )
    } else {
        "Put the caret in a statement to explain".to_string()
    };
    let mut requested: Option<bool> = None;
    // In a narrow group the icon alone, rather than a button over the panes' names.
    let named = ui.available_width() >= 136.0;
    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
        ui.spacing_mut().item_spacing.x = 0.0;
        let arrow = icons::text(ui, icons::CARET_DOWN, 12.0).color(if enabled {
            p.text
        } else {
            p.text_disabled
        });
        let chevron = ui
            .add_enabled(
                enabled,
                egui::Button::new(arrow)
                    .fill(p.bg_raised)
                    .stroke(egui::Stroke::new(1.0, p.border))
                    .corner_radius(egui::CornerRadius {
                        nw: 0,
                        sw: 0,
                        ne: Spacing::RADIUS_S,
                        se: Spacing::RADIUS_S,
                    })
                    .min_size(egui::vec2(32.0, 28.0)),
            )
            .on_hover_text(if enabled {
                "Explain options"
            } else {
                tip.as_str()
            });
        chevron.widget_info(|| {
            egui::WidgetInfo::labeled(egui::WidgetType::Button, enabled, "Explain options")
        });
        if enabled {
            egui::Popup::menu(&chevron)
                .style(theme::menu_style(ui.ctx()))
                .show(|ui| {
                    if icons::menu_item(ui, icons::PLAN, "Explain").clicked() {
                        requested = Some(false);
                        ui.close();
                    }
                    let missing = target.as_ref().and_then(|t| no_analyze(cx.dialect, &t.sql));
                    let item = theme::menu::MenuItem::new("Explain Analyze")
                        .icon(icons::PLAN)
                        .enabled(missing.is_none())
                        .ui(ui)
                        .on_disabled_hover_text(missing.unwrap_or_default());
                    if item.clicked() {
                        requested = Some(true);
                        ui.close();
                    }
                });
        }
        let glyph = icons::text(ui, icons::PLAN, icons::SIZE).color(if enabled {
            p.text_muted
        } else {
            p.text_disabled
        });
        let label = RichText::new("Explain").color(if enabled { p.text } else { p.text_disabled });
        let content = if named {
            egui::Button::new((glyph, label)).min_size(egui::vec2(100.0, 28.0))
        } else {
            egui::Button::new(glyph).min_size(egui::vec2(32.0, 28.0))
        };
        let primary = content
            .fill(p.bg_raised)
            .stroke(egui::Stroke::new(1.0, p.border))
            .corner_radius(egui::CornerRadius {
                nw: Spacing::RADIUS_S,
                sw: Spacing::RADIUS_S,
                ne: 0,
                se: 0,
            });
        let response = ui.add_enabled(enabled, primary).on_hover_text(tip.as_str());
        response.widget_info(|| {
            egui::WidgetInfo::labeled(egui::WidgetType::Button, enabled, "Explain")
        });
        if response.clicked() {
            requested = Some(false);
        }
    });
    if let Some(analyze) = requested {
        cx.commands.push(TabCommand::Explain {
            tab: tab.key,
            analyze,
        });
        // The statement explained is the one at the caret: typing goes on there.
        tab.editor.request_focus();
    }
}

/// "Messages", with how many notices and warnings are in it, so they are not missed behind
/// the pane in front.
fn messages_label(messages: &[sqlr_engine::RunMessage]) -> String {
    use sqlr_engine::MessageLevel::{Notice, Warning};
    let told = messages
        .iter()
        .filter(|m| matches!(m.level, Notice | Warning))
        .count();
    match told {
        0 => "Messages".into(),
        n => format!("Messages ({n})"),
    }
}

fn single_view(ui: &mut egui::Ui, tab: &mut QueryTab, cx: &mut ViewCx<'_>, q: Option<QueryId>) {
    let has_plan = tab.plan.has_content();
    let run = q.is_some();
    let results = q.map_or_else(Vec::new, |q| cx.engine.results_from(q));
    let messages: Vec<_> = results
        .iter()
        .filter_map(|q| cx.engine.result(*q))
        .flat_map(|r| r.read().messages.clone())
        .collect();
    let mut panes = vec![SinglePane::Result];
    panes.extend((1..results.len()).map(SinglePane::Later));
    let of_results = panes.len();
    panes.push(SinglePane::Messages);
    if has_plan {
        panes.push(SinglePane::Plan);
    }
    let labels: Vec<_> = panes
        .iter()
        .map(|pane| {
            let result = |n: usize| {
                let failed = results
                    .get(n)
                    .and_then(|q| cx.engine.result(*q))
                    .is_some_and(|r| matches!(r.read().status, QueryStatus::Failed(_)));
                match (failed, n) {
                    (true, 0) => "Error".to_string(),
                    (true, n) => format!("Error {}", n + 1),
                    (false, n) => format!("Result {}", n + 1),
                }
            };
            let label = match pane {
                SinglePane::Result => result(0),
                SinglePane::Later(n) => result(*n),
                SinglePane::Messages => messages_label(&messages),
                SinglePane::Plan => return ("Plan".to_string(), tab.pane == *pane, true),
            };
            (label, tab.pane == *pane && run, run)
        })
        .collect();
    let picked = pane_strip(ui, &labels, of_results, 0.0, |ui| {
        explain_controls(ui, tab, cx)
    });
    if let Some(pane) = picked.map(|i| panes[i])
        && (run || pane == SinglePane::Plan)
    {
        tab.pane = pane;
    }
    ui.separator();
    match tab.pane {
        SinglePane::Plan => plan_pane(ui, tab, cx),
        _ => match q {
            None => {
                let text = crate::tabs::run_hint(ui.ctx());
                hint(ui, &text)
            }
            Some(_) if tab.pane == SinglePane::Messages => {
                messages_view(ui, ("messages", tab.key), &messages);
            }
            Some(q) => {
                let shown = tab.shown_query(cx.engine).unwrap_or(q);
                result_view(ui, tab, cx, shown, 0);
            }
        },
    }
}

/// The Plan pane: the confirmation an Analyze of a write needs, the running job, an error,
/// then the plan itself.
fn plan_pane(ui: &mut egui::Ui, tab: &mut QueryTab, cx: &mut ViewCx<'_>) {
    egui::Frame::NONE
        .inner_margin(Spacing::L)
        .show(ui, |ui| plan_pane_content(ui, tab, cx));
}

/// Whether explaining the same statement again can end differently: not when the database has
/// no plan for it, or when the server objects to a place in its text.
fn retry_may_help(error: &DriverError) -> bool {
    error.position.is_none() && !matches!(error.kind, ErrorKind::Unsupported | ErrorKind::Syntax)
}

fn plan_pane_content(ui: &mut egui::Ui, tab: &mut QueryTab, cx: &mut ViewCx<'_>) {
    let p = theme::palette(ui.ctx());
    let engine = cx.engine;
    let conn = tab.conn.clone();
    let current = tab
        .plan
        .tree
        .is_some()
        .then(|| tab.editor.run_target().map(|target| target.sql))
        .flatten();
    let mut confirm = false;
    let mut discard = false;
    let mut stop = false;
    let mut retry = false;
    let mut reveal = None;
    let mut recompute = false;
    let mut analyze = false;

    if let Some(request) = &tab.plan.pending {
        egui::Frame::new()
            .fill(p.warning.gamma_multiply(0.12))
            .corner_radius(egui::CornerRadius::same(Spacing::RADIUS_M))
            .inner_margin(egui::Margin::same(Spacing::M as i8))
            .show(ui, |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing.x = Spacing::S;
                    icons::paint(ui, icons::WARNING, p.warning);
                    ui.label(
                        RichText::new(format!(
                            "Explain Analyze runs this statement: {}",
                            sqlr_core::statement_line(&request.sql)
                        ))
                        .color(p.warning),
                    );
                });
                theme::hint(
                    ui,
                    "Its changes are rolled back, but triggers and other side effects still happen.",
                );
                ui.horizontal(|ui| {
                    if ui
                        .add(theme::primary_button(ui.ctx(), "Run Explain Analyze"))
                        .clicked()
                    {
                        confirm = true;
                    }
                    if ui.button("Cancel").clicked() {
                        discard = true;
                    }
                });
            });
    }

    if tab.plan.job.is_some() {
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = Spacing::S;
            ui.spinner();
            let elapsed = tab.plan.elapsed_ms().unwrap_or_default();
            let since = running_since(std::time::Duration::from_millis(elapsed as u64));
            ui.label(format!("Explaining…{since}"));
            if icons::button(ui, true, icons::STOP, Some(p.error), "Stop").clicked() {
                stop = true;
            }
        });
    }
    if let Some(error) = &tab.plan.error {
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing.x = Spacing::S;
            icons::paint(ui, icons::FAILED, p.error);
            ui.label(RichText::new(&error.message).color(p.error));
            if let Some((line, column)) = tab.plan.error_at {
                let link = ui
                    .link(format!("at line {line}, column {column}"))
                    .on_hover_text("Go to the error in the editor");
                if link.clicked() {
                    reveal = Some((line, column));
                }
            }
            if retry_may_help(error) && ui.button("Retry").clicked() {
                retry = true;
            }
        });
        for more in [&error.detail, &error.hint].into_iter().flatten() {
            ui.label(RichText::new(more).color(p.text_muted));
        }
    }
    if let Some((line, column)) = reveal {
        tab.go_to(line, column);
    }

    let stale = tab.plan.stale(current.as_deref(), &tab.filled);
    let running = tab.plan.job.is_some() || tab.plan.pending.is_some();
    let sql = tab.plan.sql.clone();
    let analyzed = tab.plan.analyzed;
    let refused = no_analyze(cx.dialect, &sql);
    if let Some(tree) = &tab.plan.tree {
        if let Some(action) = plan_view(
            ui,
            tree,
            &mut tab.plan.view,
            PlanChrome {
                sql: &tab.plan.tree_sql,
                stale,
                running,
                no_analyze: refused.as_deref(),
            },
        ) {
            match action {
                sqlr_ui::PlanAction::CopyRaw => ui.ctx().copy_text(tree.raw.clone()),
                sqlr_ui::PlanAction::Recompute => recompute = true,
                sqlr_ui::PlanAction::Analyze => analyze = true,
            }
        }
    } else if tab.plan.job.is_none() && tab.plan.error.is_none() && tab.plan.pending.is_none() {
        theme::hint(
            ui,
            "The plan of the statement at the caret appears here. Press Explain.",
        );
    }

    if confirm && let Some(conn) = &conn {
        tab.confirm_plan(engine, conn);
    }
    if discard {
        tab.plan.pending = None;
    }
    if stop {
        tab.plan.cancel(engine);
    }
    if retry && let Some(conn) = &conn {
        let writes = analyze_writes(cx.dialect, &sql);
        tab.start_explain(engine, conn, sql, analyzed, writes);
    }
    if recompute || analyze {
        cx.commands.push(TabCommand::Explain {
            tab: tab.key,
            analyze: analyzed || analyze,
        });
    }
}

fn script_view(
    ui: &mut egui::Ui,
    tab: &mut QueryTab,
    cx: &mut ViewCx<'_>,
    id: ScriptId,
    pane: ScriptPane,
) {
    let engine = cx.engine;
    let Some(script) = engine.script(id) else {
        hint(ui, "Script closed");
        return;
    };
    // Copied out so no script guard is held while a result is drawn (that calls the engine).
    let results = script_results(engine, id);
    let (running, failures, messages) = {
        let s = script.read();
        let failures = s.output.iter().filter(|l| l.error.is_some()).count();
        (s.running, failures, messages_label(&s.messages))
    };
    let muted = theme::palette(ui.ctx()).text_muted;
    let shown = match pane {
        ScriptPane::Result(n) if n < results.len() => ScriptPane::Result(n),
        ScriptPane::Messages => ScriptPane::Messages,
        ScriptPane::Plan => ScriptPane::Plan,
        _ => ScriptPane::Output,
    };
    let mut panes: Vec<ScriptPane> = (0..results.len()).map(ScriptPane::Result).collect();
    panes.push(ScriptPane::Output);
    panes.push(ScriptPane::Messages);
    if tab.plan.has_content() {
        panes.push(ScriptPane::Plan);
    }
    let labels: Vec<(String, bool, bool)> = panes
        .iter()
        .map(|p| {
            let label = match p {
                ScriptPane::Result(n) => {
                    if results
                        .get(*n)
                        .and_then(|(_, q)| engine.result(*q))
                        .is_some_and(|r| matches!(r.read().status, QueryStatus::Failed(_)))
                    {
                        format!("Error {}", n + 1)
                    } else {
                        format!("Result {}", n + 1)
                    }
                }
                ScriptPane::Output if failures > 0 => {
                    format!("Output ({})", sqlr_core::counted(failures as u64, "error"))
                }
                ScriptPane::Output => "Output".to_string(),
                ScriptPane::Messages => messages.clone(),
                ScriptPane::Plan => "Plan".to_string(),
            };
            (label, *p == shown, true)
        })
        .collect();
    let progress = running.map_or(0.0, |_| PROGRESS_WIDTH);
    let picked = pane_strip(ui, &labels, results.len(), progress, |ui| {
        if let Some(n) = running {
            ui.spinner();
            ui.label(RichText::new(format!("statement {}", n + 1)).color(muted));
        }
        explain_controls(ui, tab, cx);
    })
    .map(|i| panes[i]);
    if let Some(p) = picked
        && let Some(TabRun::Script { pane, .. }) = &mut tab.run
    {
        if p == ScriptPane::Plan {
            tab.pane = SinglePane::Plan;
        }
        *pane = p;
    }
    ui.separator();
    match picked.unwrap_or(shown) {
        ScriptPane::Result(n) if n < results.len() => {
            let (statement, q) = results[n];
            result_view(ui, tab, cx, q, statement);
        }
        ScriptPane::Messages => {
            let messages = script.read().messages.clone();
            messages_view(ui, ("messages", tab.key), &messages);
        }
        ScriptPane::Plan => plan_pane(ui, tab, cx),
        _ => {
            // Drawing the log calls no engine method, so the guard may be held.
            let s = script.read();
            let show = tab.output_row.take();
            let mut go_to = None;
            let row = |ui: &mut egui::Ui, i: usize| {
                let line = &s.output[i];
                if line.error.is_none() {
                    ui.add(egui::Label::new(&line.text).wrap());
                    return;
                }
                let error = theme::palette(ui.ctx()).error;
                icons::paint(ui, icons::FAILED, error);
                let at = tab.error_at(line.statement);
                ui.scope(|ui| {
                    ui.set_max_width(ui.available_width() - OUTPUT_LINK_WIDTH);
                    ui.add(egui::Label::new(RichText::new(&line.text).color(error)).wrap());
                });
                if let Some((l, c)) = at
                    && ui
                        .link(format!("line {l}, column {c}"))
                        .on_hover_text("Go to the error in the editor")
                        .clicked()
                {
                    go_to = Some((l, c));
                }
            };
            crate::messages::log_rows(
                ui,
                ("script_output", tab.key),
                OUTPUT_LINK_WIDTH + 30.0,
                show,
                s.output.len(),
                |i| &s.output[i].text,
                row,
            );
            drop(s);
            if let Some((line, column)) = go_to {
                tab.go_to(line, column);
            }
        }
    }
}

/// Kept beside an error in the Output pane for the link to its position.
const OUTPUT_LINK_WIDTH: f32 = 150.0;

/// One result: its edit strip and grid, row count, error or progress. `statement` is its
/// index in the run (0 for a single query), which locates its error in the buffer.
fn result_view(
    ui: &mut egui::Ui,
    tab: &mut QueryTab,
    cx: &mut ViewCx<'_>,
    q: QueryId,
    statement: usize,
) {
    let engine = cx.engine;
    let since = engine.running_for(q).map(running_since).unwrap_or_default();
    if engine.result(q).is_none() {
        hint(ui, "Result closed");
        return;
    }
    let link = tab
        .conn
        .as_deref()
        .map_or(ErrorLink::None, |id| error_link(engine, id, tab.key));
    let connecting = tab.conn.as_deref().is_some_and(|id| {
        link == ErrorLink::Connecting
            || engine.session_connecting(&engine.session(id, Some(tab.key)))
    });
    // Before the result guard is taken: this may ask the engine for a table description.
    crate::results::refresh_editability(tab, engine, q, cx.editable);
    let Some(result) = engine.result(q) else {
        hint(ui, "Result closed");
        return;
    };
    // The guard lives only for this frame's drawing; engine calls are deferred.
    let r = result.read();
    match &r.status {
        QueryStatus::Failed(e) => {
            let at = tab.error_at(statement);
            let text = engine.without_values(&r.sql);
            let failure = Failure {
                error: e,
                at,
                conn: tab.conn.as_deref(),
                link,
                database: r.database.as_deref(),
                text: &text,
                elapsed_ms: r.elapsed.as_millis() as u64,
            };
            if failure_ui(ui, &failure, cx.connections, cx.include_sql, cx.commands)
                && let Some((line, column)) = at
            {
                tab.go_to(line, column);
            }
        }
        status => {
            if let Some(n) = r.affected {
                hint(
                    ui,
                    &format!(
                        "{} · {}",
                        sqlr_engine::outcome_text(&r.sql, n),
                        sqlr_core::format_duration(r.elapsed.as_millis() as u64)
                    ),
                );
            } else if *status == QueryStatus::Running && r.rows.row_count() == 0 {
                ui.add_space(Spacing::M);
                ui.horizontal(|ui| {
                    ui.add_space(Spacing::M);
                    ui.spinner();
                    let doing = if connecting {
                        "Waiting for the connection…"
                    } else {
                        "Running…"
                    };
                    ui.label(format!("{doing}{since}"));
                });
            } else if *status == QueryStatus::Cancelled && r.rows.row_count() == 0 {
                hint(ui, "Cancelled before the first row");
            } else {
                let more = *status == QueryStatus::Ready { more: true };
                let edit = tab.edits.get(&q).cloned().unwrap_or_default();
                if tab.rerun.is_some() {
                    ui.horizontal(|ui| {
                        ui.add_space(Spacing::M);
                        ui.spinner();
                        ui.label("Applying…");
                    });
                }
                if let Some(error) = tab.filter_error.clone() {
                    let mut clear = false;
                    ui.horizontal_wrapped(|ui| {
                        ui.add_space(Spacing::M);
                        let p = theme::palette(ui.ctx());
                        icons::paint(ui, icons::FAILED, p.error);
                        ui.label(RichText::new(error).color(p.error));
                        clear = ui.button("Remove filter").clicked();
                    });
                    if clear {
                        tab.filter_error = None;
                        tab.grids.entry(q).or_default().where_filter.clear();
                        cx.commands.push(TabCommand::Grid {
                            tab: tab.key,
                            q,
                            action: sqlr_ui::GridAction::FilterOnServer(String::new()),
                        });
                    }
                }
                // Undoing the edits that failed leaves nothing the error is about.
                let pending = tab
                    .grids
                    .get(&q)
                    .and_then(|g| g.edits.as_ref())
                    .is_some_and(|e| e.pending() > 0);
                if !pending && let Some(edit) = tab.edits.get_mut(&q) {
                    edit.failed = None;
                }
                if let Some(failure) = edit.failed.as_ref().filter(|_| pending) {
                    apply_failure_strip(ui, tab, cx, q, failure);
                }
                if r.undone {
                    undone_strip(ui, tab, cx, q, &r.sql);
                }
                let grid = tab.grids.entry(q).or_default();
                let applying = edit.applying.is_some();
                let view = ResultBarView {
                    pending: grid.edits.as_ref().map_or(0, |e| e.pending()),
                    applying,
                    editable: grid.edits.is_some(),
                    exportable: !r.rows.columns().is_empty(),
                    read_only: grid
                        .edits
                        .is_none()
                        .then_some(edit.read_only.as_deref())
                        .flatten(),
                    // The table on its own can be just as read-only.
                    can_open_table: edit.table.is_some() && !edit.no_key && !edit.nowhere,
                    can_add_key: edit.no_key
                        && alters_tables(cx.engine, cx.connections, tab.conn.as_deref())
                        && tab.conn.as_deref().is_some_and(|conn| {
                            edit.table
                                .as_ref()
                                .is_some_and(|t| crate::results::takes_a_key(cx.engine, conn, t))
                        }),
                };
                let bar = egui::Panel::bottom(egui::Id::new(("result_bar", tab.key, q)))
                    .exact_size(Spacing::STATUS)
                    .frame(result_bar_frame(ui.ctx()))
                    .show(ui, |ui| result_bar(ui, &view))
                    .inner;
                match bar {
                    Some(ResultBarAction::Changes(action)) => {
                        grid.focus();
                        cx.commands.push(TabCommand::Changes {
                            tab: tab.key,
                            q,
                            action,
                        });
                    }
                    Some(ResultBarAction::OpenTable) => cx
                        .commands
                        .push(TabCommand::OpenResultTable { tab: tab.key, q }),
                    Some(ResultBarAction::AddKey) => cx
                        .commands
                        .push(TabCommand::AddResultKey { tab: tab.key, q }),
                    Some(ResultBarAction::AddRow) => grid.add_row(),
                    Some(ResultBarAction::Export) => {
                        cx.commands.push(TabCommand::Export { tab: tab.key, q });
                    }
                    None => {}
                }
                let input = GridInput {
                    rows: &r.rows,
                    more_available: more,
                    incomplete: r.capped
                        || r.cut_short
                        || matches!(status, QueryStatus::Running | QueryStatus::Cancelled),
                    dialect: cx.dialect,
                    table: edit.table.as_ref(),
                    table_info: edit.info.as_deref(),
                };
                let output = data_grid(ui, grid, &input);
                if output.need_more {
                    cx.commands.push(TabCommand::FetchMore(q));
                }
                for action in grid.take_actions() {
                    cx.commands.push(TabCommand::Grid {
                        tab: tab.key,
                        q,
                        action,
                    });
                }
            }
        }
    }
}

/// "Run the statement at the caret with ⌘↵, or the script with ⇧⌘↵", from the keymap.
pub(crate) fn run_hint(ctx: &egui::Context) -> String {
    use sqlr_core::ActionId;
    let keys = sqlr_ui::keymap::ui_keymap(ctx);
    match (
        keys.label(ActionId::RunStatement),
        keys.label(ActionId::RunScript),
    ) {
        (Some(run), Some(script)) => {
            format!("Run the statement at the caret with {run}, or the script with {script}")
        }
        (Some(run), None) => format!("Run the statement at the caret with {run}"),
        _ => "Run the statement at the caret with the Run button".to_string(),
    }
}

pub(crate) fn hint(ui: &mut egui::Ui, text: &str) {
    ui.add_space(Spacing::M);
    ui.horizontal(|ui| {
        ui.add_space(Spacing::M);
        let text = RichText::new(text).color(theme::palette(ui.ctx()).text_muted);
        ui.add(egui::Label::new(text).wrap());
    });
}

/// Above the grid: why Apply changed nothing. It stays until the next Apply, or until it is
/// dismissed.
fn apply_failure_strip(
    ui: &mut egui::Ui,
    tab: &mut QueryTab,
    cx: &mut ViewCx<'_>,
    q: QueryId,
    failure: &ApplyFailure,
) {
    let p = theme::palette(ui.ctx());
    let mut dismiss = false;
    // The buttons keep their place at the right, however long the message is.
    const BUTTONS: f32 = 210.0;
    ui.horizontal_top(|ui| {
        // Outside the text, so that its second line starts under the first.
        ui.add_space(Spacing::M);
        let text = (ui.available_width() - BUTTONS).max(120.0);
        ui.allocate_ui(egui::vec2(text, 0.0), |ui| {
            ui.horizontal_wrapped(|ui| {
                ui.set_min_width(text);
                icons::paint(ui, icons::FAILED, p.error);
                ui.label(RichText::new("Nothing was applied").strong().color(p.error));
                ui.label(failure.message.as_str());
                for line in [&failure.detail, &failure.hint].into_iter().flatten() {
                    ui.label(RichText::new(line).color(p.text_muted));
                }
            });
        });
        if ui
            .button("Refresh")
            .on_hover_text("Read the rows again; asks before dropping your edits")
            .clicked()
        {
            cx.commands.push(TabCommand::Refresh { tab: tab.key, q });
        }
        if ui.button("Copy").clicked() {
            ui.ctx().copy_text(failure.text());
        }
        dismiss = ui.button("Dismiss").clicked();
    });
    if dismiss && let Some(edit) = tab.edits.get_mut(&q) {
        edit.failed = None;
    }
}

/// Above the grid: the rows on screen come from a transaction that was rolled back.
fn undone_strip(ui: &mut egui::Ui, tab: &QueryTab, cx: &mut ViewCx<'_>, q: QueryId, sql: &str) {
    let p = theme::palette(ui.ctx());
    ui.horizontal_wrapped(|ui| {
        ui.add_space(Spacing::M);
        icons::paint(ui, icons::WARNING, p.warning);
        ui.label(RichText::new("Rolled back").strong().color(p.warning));
        ui.label("These rows were read before the rollback and may show undone changes.");
        if tab.editor.syntax().classify_script(sql) == StatementClass::Read
            && ui
                .button("Refresh")
                .on_hover_text("Read the rows again")
                .clicked()
        {
            cx.commands.push(TabCommand::Refresh { tab: tab.key, q });
        }
    });
}

/// The error with everything needed to copy a useful report.
struct ErrorDetails<'a> {
    error: &'a DriverError,
    at: Option<(usize, usize)>,
    connection: Option<String>,
    database: Option<&'a str>,
    sql: Option<&'a str>,
    elapsed_ms: u64,
}

impl ErrorDetails<'_> {
    /// The text **Copy details** puts on the clipboard.
    fn text(&self) -> String {
        let mut out = format!("Error: {}\n", self.error.message);
        if let Some(detail) = &self.error.detail {
            out.push_str(&format!("Detail: {detail}\n"));
        }
        if let Some(hint) = &self.error.hint {
            out.push_str(&format!("Hint: {hint}\n"));
        }
        if let Some(connection) = &self.connection {
            out.push_str(&format!("Connection: {connection}\n"));
        }
        if let Some(database) = self.database {
            out.push_str(&format!("Database: {database}\n"));
        }
        if let Some((line, column)) = self.at {
            out.push_str(&format!("At: line {line}, column {column}\n"));
        }
        if let Some(sql) = self.sql {
            out.push_str(&format!(
                "Statement: {}\n",
                crate::logging::truncate_sql(sql).0
            ));
        }
        out.push_str(&format!("Elapsed: {} ms", self.elapsed_ms));
        out
    }
}

/// How the connection of a failed run is doing.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum ErrorLink {
    /// The error is not about the connection.
    None,
    Down,
    Connecting,
    /// It is up (again).
    Up,
}

/// How the connection `id` is doing for the tab `key`, whose own session may be gone while
/// the connection is up. Not to be called while a result is being read.
pub(crate) fn error_link(engine: &Engine, id: &str, key: u64) -> ErrorLink {
    let own = engine.session(id, Some(key));
    match engine.session_status(id) {
        Some(SessionStatus::Connecting) => ErrorLink::Connecting,
        Some(SessionStatus::Connected(_)) if !engine.session_failed(&own) => ErrorLink::Up,
        _ => ErrorLink::Down,
    }
}

/// What the user asked for in an error panel.
#[derive(Clone, Copy, PartialEq, Eq)]
enum ErrorAction {
    /// Show the error's position in the editor.
    Reveal,
    Reconnect,
    EditConnection,
}

/// A run that failed, for [`failure_ui`].
pub(crate) struct Failure<'a> {
    pub error: &'a DriverError,
    /// The 1-based line and column of the error position, in the editor's buffer.
    pub at: Option<(usize, usize)>,
    pub conn: Option<&'a str>,
    /// How that connection is doing, from [`error_link`].
    pub link: ErrorLink,
    pub database: Option<&'a str>,
    /// The statement.
    pub text: &'a str,
    pub elapsed_ms: u64,
}

/// Draws a failed run: the error with everything needed to report it, and the way back when
/// the connection is down. Returns whether the error's position was clicked.
pub(crate) fn failure_ui(
    ui: &mut egui::Ui,
    failure: &Failure<'_>,
    connections: &[ConnectionConfig],
    include_sql: bool,
    commands: &mut Vec<TabCommand>,
) -> bool {
    let e = failure.error;
    let connection = failure.conn.map(|id| {
        connections
            .iter()
            .find(|connection| connection.id == id)
            .map_or_else(
                || id.to_string(),
                |connection| format!("{} ({id})", connection.name),
            )
    });
    let details = ErrorDetails {
        error: e,
        at: failure.at,
        connection,
        database: failure.database,
        sql: include_sql.then_some(failure.text),
        elapsed_ms: failure.elapsed_ms,
    };
    // A timeout may be the statement's: only without a connection is it the server's.
    let unreachable = matches!(e.kind, ErrorKind::Connection | ErrorKind::Auth)
        || (e.kind == ErrorKind::Timeout
            && matches!(failure.link, ErrorLink::Down | ErrorLink::Connecting));
    let link = if unreachable {
        failure.link
    } else {
        ErrorLink::None
    };
    let action = error_panel(ui, &details, link);
    if let Some(conn) = failure.conn {
        match action {
            Some(ErrorAction::Reconnect) => commands.push(TabCommand::Reconnect(conn.to_string())),
            Some(ErrorAction::EditConnection) => {
                commands.push(TabCommand::EditConnection(conn.to_string()));
            }
            _ => {}
        }
    }
    action == Some(ErrorAction::Reveal)
}

/// `details.at` is the 1-based line and column of the error position, in the editor's buffer.
fn error_panel(
    ui: &mut egui::Ui,
    details: &ErrorDetails<'_>,
    link: ErrorLink,
) -> Option<ErrorAction> {
    let p = theme::palette(ui.ctx());
    let mut action = None;
    egui::Frame::NONE.inner_margin(Spacing::L).show(ui, |ui| {
        egui::Frame::new()
            .fill(p.error.gamma_multiply(0.08))
            .stroke(egui::Stroke::new(1.0, p.error.gamma_multiply(0.35)))
            .corner_radius(Spacing::RADIUS_M)
            .inner_margin(Spacing::L)
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    icons::paint(ui, icons::FAILED, p.error);
                    let title = if link == ErrorLink::None {
                        "Query failed"
                    } else {
                        "Connection failed"
                    };
                    ui.label(RichText::new(title).strong().color(p.error));
                });
                ui.add_space(Spacing::S);
                ui.add(egui::Label::new(&details.error.message).wrap());
                if let Some(detail) = &details.error.detail {
                    ui.add(egui::Label::new(detail).wrap());
                }
                if let Some(hint) = &details.error.hint {
                    ui.label(format!("Hint: {hint}"));
                }
                if let Some((line, column)) = details.at {
                    let link = ui
                        .link(format!("at line {line}, column {column}"))
                        .on_hover_text("Go to the error in the editor");
                    if link.clicked() {
                        action = Some(ErrorAction::Reveal);
                    }
                }
                if let Some(sql) = details.sql {
                    ui.add_space(Spacing::S);
                    ui.add(egui::Label::new(RichText::new(sql).monospace()).wrap());
                }
                ui.add_space(Spacing::S);
                ui.horizontal_wrapped(|ui| {
                    if link == ErrorLink::Down && ui.button("Reconnect").clicked() {
                        action = Some(ErrorAction::Reconnect);
                    }
                    if matches!(link, ErrorLink::Down | ErrorLink::Connecting)
                        && ui.button("Edit connection…").clicked()
                    {
                        action = Some(ErrorAction::EditConnection);
                    }
                    if ui.button("Copy details").clicked() {
                        ui.ctx().copy_text(details.text());
                    }
                    match link {
                        ErrorLink::Up => {
                            ui.label(
                                RichText::new("Run the statement again to retry")
                                    .color(p.text_muted),
                            );
                        }
                        ErrorLink::Connecting => {
                            ui.spinner();
                            ui.label(RichText::new("Connecting…").color(p.text_muted));
                        }
                        ErrorLink::None | ErrorLink::Down => {}
                    }
                });
            });
    });
    action
}

const NOTHING_TO_RUN: &str = "Nothing to run: write a statement first";

impl SqlrApp {
    /// Opens `sql` in a new tab on `conn` (and `database`) and runs it.
    pub(crate) fn open_and_run(
        &mut self,
        title: String,
        conn: &str,
        database: Option<String>,
        sql: &str,
    ) {
        let key = self.new_tab(Some(title), Some(conn.to_string()), sql);
        if let Some(tab) = self.tab(key) {
            tab.database = database;
        }
        self.run_tab(key);
    }

    pub(crate) fn run_active(&mut self) {
        if let Some(key) = self.active_key() {
            self.run_tab(key);
        }
    }

    pub(crate) fn run_script_active(&mut self) {
        if let Some(key) = self.active_key() {
            self.run_script_tab(key);
        }
    }

    /// Runs the selection's statements, or the whole buffer, of tab `key` as a script.
    pub(crate) fn run_script_tab(&mut self, key: u64) {
        if self.tab(key).is_some_and(|t| {
            t.redis.is_some() || t.ddl.is_some() || t.er.is_some() || t.restored.is_some()
        }) {
            return;
        }
        if self.tab(key).is_some_and(|t| t.doc.is_some()) {
            if !self.ask_discard_on_run(key, true) {
                self.run_doc_tab(key, true);
            }
            return;
        }
        let Some(conn) = self.runnable_conn(key) else {
            return;
        };
        let targets: Vec<RunRequest> = self
            .tab(key)
            .map(|t| t.editor.script_targets())
            .unwrap_or_default()
            .into_iter()
            .filter_map(trimmed)
            .collect();
        if targets.is_empty() {
            self.notify_as(ToastKind::Info, NOTHING_TO_RUN);
            return;
        }
        if self.ask_discard_on_run(key, true) {
            return;
        }
        self.run_asked(key, &conn, Asked::Run(PendingKind::Script(targets)));
    }

    /// Starts a confirmed run of `kind` on tab `key`.
    pub(crate) fn start_kind(&mut self, key: u64, conn: &str, kind: PendingKind) {
        match kind {
            PendingKind::Single(target) => self.start_single(key, conn, target),
            PendingKind::Script(targets) => self.start_script(key, conn, targets),
            PendingKind::Redis(command) => self.apply_redis(command),
            PendingKind::Doc(command) => self.apply_doc(key, command),
        }
    }

    /// Runs `targets` as a script on tab `key` (connecting first if needed).
    pub(crate) fn start_script(&mut self, key: u64, conn: &str, targets: Vec<RunRequest>) {
        if !self.start_run(conn) {
            self.resume_after_secrets(key, conn, PendingKind::Script(targets));
            return;
        }
        self.logins
            .run_waits(conn, (key, PendingKind::Script(targets.clone())));
        let stop = self
            .setting_for("general.stop_script_on_error", Some(conn))
            .as_bool();
        let on_error = if stop {
            ScriptOnError::Stop
        } else {
            ScriptOnError::Continue
        };
        if let Some(tab) = tab_mut(&mut self.dock, key) {
            tab.server = None;
            tab.run_script(&self.engine, conn, targets, on_error);
        }
    }

    /// Runs one statement on tab `key` (connecting first if needed).
    pub(crate) fn start_single(&mut self, key: u64, conn: &str, target: RunRequest) {
        if !self.start_run(conn) {
            self.resume_after_secrets(key, conn, PendingKind::Single(target));
            return;
        }
        self.logins
            .run_waits(conn, (key, PendingKind::Single(target.clone())));
        if let Some(tab) = tab_mut(&mut self.dock, key) {
            tab.server = None;
            tab.run_single(&self.engine, conn, target);
        }
    }

    pub(crate) fn stop_active(&mut self) {
        if let Some(key) = self.active_key()
            && let Some(tab) = tab_mut(&mut self.dock, key)
        {
            tab.stop(&self.engine);
        }
    }

    pub(crate) fn run_tab(&mut self, key: u64) {
        // A Redis or DDL tab has no editor to run.
        if self.tab(key).is_some_and(|t| {
            t.redis.is_some() || t.ddl.is_some() || t.er.is_some() || t.restored.is_some()
        }) {
            return;
        }
        if self.tab(key).is_some_and(|t| t.doc.is_some()) {
            if !self.ask_discard_on_run(key, false) {
                self.run_doc_tab(key, false);
            }
            return;
        }
        let Some(conn) = self.runnable_conn(key) else {
            return;
        };
        let Some(target) = self
            .tab(key)
            .and_then(|t| t.editor.run_target())
            .and_then(trimmed)
        else {
            self.notify_as(ToastKind::Info, NOTHING_TO_RUN);
            return;
        };
        if self.ask_discard_on_run(key, false) {
            return;
        }
        self.run_asked(key, &conn, Asked::Run(PendingKind::Single(target)));
    }

    /// The tab's connection, or `None` (and a notice) when it has none.
    fn runnable_conn(&mut self, key: u64) -> Option<String> {
        let mut conn = self.tab(key)?.conn.clone();
        if conn.is_none() && self.tab(key)?.lost_connection {
            self.notify_as(
                ToastKind::Info,
                "The connection of this tab was deleted: choose another one",
            );
            self.choose_connection = true;
        } else if conn.is_none() {
            // A blank tab runs on the connection a new tab would have taken.
            conn = self.default_tab_connection();
            match &conn {
                Some(id) => self.set_tab_conn(key, Some(id.clone())),
                None => {
                    self.notify_as(ToastKind::Info, "Choose a connection for this tab first");
                    self.choose_connection = true;
                }
            }
        }
        conn
    }

    /// Connects the session if it is not live; `false` while the connection waits for
    /// secrets the user has to enter.
    fn start_run(&mut self, conn: &str) -> bool {
        self.is_live(conn) || self.connect(conn)
    }
}

/// `target` without surrounding whitespace (its origin moved past the leading part); `None`
/// when nothing is left.
#[expect(
    clippy::needless_pass_by_value,
    reason = "used as an iterator adapter function pointer (`filter_map`, `and_then`), which passes each `RunRequest` by value"
)]
fn trimmed(target: RunRequest) -> Option<RunRequest> {
    let rest = target.sql.trim_start();
    let lead = target.sql[..target.sql.len() - rest.len()].chars().count();
    let sql = rest.trim_end();
    (!sql.is_empty()).then(|| RunRequest {
        sql: sql.to_string(),
        origin: target.origin + lead,
    })
}

impl QueryTab {
    /// The engine results of the most recent run: every one of each executed statement, in
    /// order.
    pub fn last_run_ids(&self, engine: &Engine) -> Vec<QueryId> {
        let statements = match &self.run {
            None => Vec::new(),
            Some(TabRun::Single { q, .. }) => vec![*q],
            Some(TabRun::Script { id, .. }) => engine.script_queries(*id),
        };
        statements
            .into_iter()
            .flat_map(|q| engine.results_from(q))
            .collect()
    }

    /// What a run of `target` executes, from the current buffer: the whole buffer, one of
    /// its statements, the selection (`invalid` without one), or the selection or the
    /// statement at the caret.
    pub(crate) fn agent_targets(
        &mut self,
        target: sqlr_mcp::host::RunTarget,
    ) -> sqlr_mcp::error::ToolResult<Vec<RunRequest>> {
        use sqlr_mcp::error::ToolError;
        use sqlr_mcp::host::RunTarget;
        match target {
            RunTarget::Script => Ok(self.editor.buffer_targets()),
            RunTarget::Statement(index) => {
                let targets = self.editor.buffer_targets();
                let count = targets.len();
                targets
                    .into_iter()
                    .nth(index)
                    .map(|t| vec![t])
                    .ok_or_else(|| {
                        ToolError::invalid(format!(
                            "Statement {index} does not exist; the tab has {count}"
                        ))
                    })
            }
            RunTarget::Selection => {
                if self.editor.selection_chars().is_none() {
                    return Err(ToolError::invalid("The tab has no selection"));
                }
                self.editor
                    .run_target()
                    .map(|t| vec![t])
                    .ok_or_else(|| ToolError::invalid("The selection is empty"))
            }
            RunTarget::Caret => self
                .editor
                .run_target()
                .map(|t| vec![t])
                .ok_or_else(|| ToolError::invalid("The caret is in no statement")),
        }
    }
}

impl SqlrApp {
    /// The statements an agent run of `target` would execute in tab `key`.
    pub(crate) fn agent_tab_statements(
        &mut self,
        key: u64,
        target: sqlr_mcp::host::RunTarget,
    ) -> sqlr_mcp::error::ToolResult<Vec<String>> {
        let Some(tab) = self.agent_sql_tab(key)? else {
            return Err(sqlr_mcp::error::ToolError::not_found("Unknown tab"));
        };
        Ok(tab
            .agent_targets(target)?
            .into_iter()
            .map(|t| t.sql)
            .collect())
    }

    /// The SQL Editor tab `key`; `invalid` for another kind of tab.
    pub(crate) fn agent_sql_tab(
        &mut self,
        key: u64,
    ) -> sqlr_mcp::error::ToolResult<Option<&mut QueryTab>> {
        let Some(tab) = tab_mut(&mut self.dock, key) else {
            return Ok(None);
        };
        if !tab.is_sql_editor() {
            return Err(sqlr_mcp::error::ToolError::invalid(
                "Only SQL query tabs are available",
            ));
        }
        Ok(Some(tab))
    }

    /// Runs a tab for an MCP agent: the whole buffer as a script, one statement by index,
    /// or the selection. The MCP layer has checked the run and obtained any Approval for
    /// `statements`; a buffer that no longer holds them answers `conflict` and nothing
    /// runs. Exposure and profile read-only are enforced again here. Returns the engine
    /// results started.
    pub(crate) fn run_tab_for_agent(
        &mut self,
        key: u64,
        target: sqlr_mcp::host::RunTarget,
        max_rows: usize,
        statements: &[String],
    ) -> sqlr_mcp::error::ToolResult<Vec<u64>> {
        use sqlr_mcp::error::ToolError;
        let mut pending = 0;
        let Some((busy, conn)) = self
            .dock
            .iter_all_tabs()
            .find(|(_, tab)| tab.key == key)
            .map(|(_, tab)| {
                pending = tab.grid_pending();
                (tab.is_running(&self.engine), tab.conn.clone())
            })
        else {
            return Err(ToolError::not_found("Unknown tab"));
        };
        if busy {
            return Err(ToolError::busy());
        }
        if pending > 0 {
            return Err(ToolError::new(
                "busy",
                "The tab's result holds edits the user has not applied; running would drop them",
            ));
        }
        let Some(conn) = conn else {
            return Err(ToolError::invalid("The tab has no connection"));
        };
        let Some(cfg) = self.connection(&conn).cloned() else {
            return Err(ToolError::not_found("Unknown connection"));
        };
        if cfg.agent_access == sqlr_core::AgentAccess::None {
            return Err(ToolError::not_exposed(&conn));
        }
        let profile = self.profile_for(&cfg);
        let Some(tab) = self.agent_sql_tab(key)? else {
            return Err(ToolError::not_found("Unknown tab"));
        };
        let syntax = tab.editor.syntax().clone();
        let targets = tab.agent_targets(target)?;
        if targets.iter().map(|t| &t.sql).ne(statements.iter()) {
            return Err(ToolError::conflict(tab.editor.revision()));
        }
        if (cfg.agent_access == sqlr_core::AgentAccess::Read || profile.read_only)
            && targets.iter().any(|t| syntax.classify(&t.sql).modifies())
        {
            return Err(ToolError::read_only("A statement in this run"));
        }
        tab.page_size = max_rows.clamp(1, 1000);
        let kind = match target {
            sqlr_mcp::host::RunTarget::Script => PendingKind::Script(targets),
            _ => match targets.into_iter().next() {
                Some(target) => PendingKind::Single(target),
                None => return Err(ToolError::invalid("The run target holds no statement")),
            },
        };
        self.start_kind(key, &conn, kind);
        Ok(self
            .dock
            .iter_all_tabs()
            .find(|(_, tab)| tab.key == key)
            .map(|(_, tab)| tab.last_run_ids(&self.engine).iter().map(|q| q.0).collect())
            .unwrap_or_default())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sqlr_engine::DriverRegistry;

    #[test]
    fn copy_error_details_reaches_the_clipboard_with_context() {
        use egui_kittest::kittest::Queryable;
        let mut error = DriverError::new(sqlr_core::ErrorKind::Syntax, "syntax error");
        error.hint = Some("check FROM".into());
        error.detail = Some("key (id)=(1)".into());
        let mut h = egui_kittest::Harness::builder().build_ui(move |ui| {
            error_panel(
                ui,
                &ErrorDetails {
                    error: &error,
                    at: Some((2, 3)),
                    connection: Some("local".into()),
                    database: Some("app"),
                    sql: Some("select bad"),
                    elapsed_ms: 17,
                },
                ErrorLink::None,
            );
        });
        h.run_steps(2);
        h.get_by_label("Copy details").click();
        let mut copied = None;
        for _ in 0..5 {
            h.step();
            for command in &h.output().platform_output.commands {
                if let egui::OutputCommand::CopyText(text) = command {
                    copied = Some(text.clone());
                }
            }
        }
        let text = copied.expect("the clipboard command");
        for expected in [
            "syntax error",
            "check FROM",
            "key (id)=(1)",
            "local",
            "app",
            "select bad",
            "17 ms",
            "line 2, column 3",
        ] {
            assert!(text.contains(expected), "{text}");
        }
    }

    #[test]
    fn line_col_uses_buffer_coordinates() {
        let tab = QueryTab::new(1, "t".into(), None, "é\r\nü x", SqlSyntax::ansi(), 500);
        assert_eq!(tab.line_col(0), (1, 1));
        // Char 3 is the first char of line 2 ("\r\n" is two chars).
        assert_eq!(tab.line_col(3), (2, 1));
        assert_eq!(tab.line_col(5), (2, 3));
        assert_eq!(tab.line_col(99), (2, 4));
    }

    #[test]
    fn target_database_is_the_tabs_own_when_different() {
        // The tab stays on the connection's own database.
        assert_eq!(target_database(None, None), None);
        assert_eq!(target_database(None, Some("app")), None);
        // "New query" on the connection's own database.
        assert_eq!(target_database(Some("app"), Some("app")), None);
        // Another database on the same server.
        assert_eq!(target_database(Some("other"), Some("app")), Some("other"));
        // Not connected yet, so the own database is unknown.
        assert_eq!(target_database(Some("app"), None), Some("app"));
    }

    #[test]
    fn error_location_is_fixed_when_the_error_arrives() {
        use sqlr_core::{ConnectionConfig, ErrorKind, Secrets};
        use sqlr_engine::{DriverRegistry, SessionStatus};
        use sqlr_testkit::{FakeDriver, FakeScript};

        let mut error = DriverError::new(ErrorKind::Syntax, "syntax error at \"form\"");
        error.position = Some(9);
        let mut drivers = DriverRegistry::default();
        drivers.register(FakeDriver::new(FakeScript {
            query_error: Some(error),
            ..Default::default()
        }));
        let engine = Engine::new(drivers, Arc::new(|| {}));
        engine.connect(
            ConnectionConfig {
                id: "c".into(),
                name: "c".into(),
                driver: "fake".into(),
                group: None,
                color: None,
                values: Default::default(),
                profile: None,
                save_secrets: true,
                agent_access: Default::default(),
            },
            Secrets::default(),
            sqlr_core::ConnectionProfile::development(),
        );
        let wait = |done: &dyn Fn() -> bool| {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
            while !done() {
                assert!(std::time::Instant::now() < deadline);
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
        };
        wait(&|| {
            matches!(
                engine.session_status("c"),
                Some(SessionStatus::Connected(_))
            )
        });

        let text = "select 1;\nselect * form t;";
        let mut tab = QueryTab::new(
            1,
            "t".into(),
            Some("c".into()),
            text,
            SqlSyntax::ansi(),
            500,
        );
        let target = RunRequest {
            sql: "select * form t".into(),
            origin: 10,
        };
        for script in [false, true] {
            if script {
                tab.run_script(&engine, "c", vec![target.clone()], ScriptOnError::Stop);
                wait(&|| {
                    let TabRun::Script { id, .. } = tab.run.as_ref().unwrap() else {
                        unreachable!()
                    };
                    engine.script(*id).is_some_and(|s| s.read().done)
                });
            } else {
                tab.run_single(&engine, "c", target.clone());
                wait(&|| {
                    tab.shown_query(&engine)
                        .and_then(|q| engine.result(q))
                        .is_some_and(|r| matches!(r.read().status, QueryStatus::Failed(_)))
                });
            }
            tab.update_markers(&engine);
            // "form" is at line 2, column 10.
            assert_eq!(tab.error_at(0), Some((2, 10)), "script: {script}");
            // Lines typed above the statement after the error arrived don't move it.
            tab.editor
                .set_carets(vec![sqlr_ui::Caret::at(sqlr_ui::Pos::default())]);
            tab.editor.insert_text("-- note\n");
            assert_eq!(tab.error_at(0), Some((2, 10)), "script: {script}");
            tab.editor = EditorState::new(text, SqlSyntax::ansi());
        }
    }

    #[test]
    fn single_failure_marks_once() {
        use sqlr_engine::DriverRegistry;
        let engine = Engine::new(DriverRegistry::default(), Arc::new(|| {}));
        let mut tab = QueryTab::new(1, "t".into(), None, "select x", SqlSyntax::ansi(), 500);
        // No session: the query fails without a position, which marks nothing.
        tab.run_single(
            &engine,
            "missing",
            RunRequest {
                sql: "select x".into(),
                origin: 0,
            },
        );
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while !matches!(
            tab.shown_query(&engine)
                .and_then(|q| engine.result(q))
                .map(|r| r.read().status.clone()),
            Some(QueryStatus::Failed(_))
        ) {
            assert!(std::time::Instant::now() < deadline);
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        tab.update_markers(&engine);
        assert_eq!(tab.marked, 1);
        assert!(tab.editor.markers().is_empty());
        tab.close_run(&engine);
        assert_eq!(tab.marked, 0);
        assert!(tab.run.is_none());
    }

    #[test]
    fn an_analyze_of_a_write_waits_for_the_confirmation() {
        let engine = Engine::new(DriverRegistry::default(), Arc::new(|| {}));
        let mut tab = QueryTab::new(
            1,
            "t".into(),
            Some("c".into()),
            "UPDATE t SET a = 1",
            SqlSyntax::ansi(),
            500,
        );
        tab.start_explain(&engine, "c", "UPDATE t SET a = 1".into(), true, true);
        assert_eq!(tab.pane, SinglePane::Plan);
        assert!(tab.plan.job.is_none());
        assert_eq!(
            tab.plan.pending,
            Some(PlanRequest {
                sql: "UPDATE t SET a = 1".into(),
                analyze: true,
            })
        );
        assert!(tab.plan.has_content());
        // Cancelling the confirmation leaves no job behind.
        tab.plan.pending = None;
        assert!(!tab.plan.has_content());
    }

    #[test]
    fn a_plan_is_stale_when_the_statement_at_the_caret_changes() {
        let mut tab = QueryTab::new(1, "t".into(), None, "SELECT 1", SqlSyntax::ansi(), 500);
        assert!(!tab.plan.stale(Some("SELECT 1"), &tab.filled));
        tab.plan.tree = Some(PlanTree::default());
        tab.plan.tree_sql = "SELECT 1".into();
        assert!(!tab.plan.stale(Some("SELECT 1"), &tab.filled));
        assert!(tab.plan.stale(Some("SELECT 2"), &tab.filled));
        assert!(tab.plan.stale(None, &tab.filled));
    }

    fn sqlite_app(dir: &std::path::Path) -> SqlrApp {
        use crate::AppDeps;
        use sqlr_core::{ConnectionConfig, ConnectionProfile, Secrets};
        use sqlr_engine::SessionStatus;
        use sqlr_store::{ConnectionRepo, MemorySecretStore, Settings};

        let file = dir.join("plan.db");
        rusqlite::Connection::open(&file)
            .unwrap()
            .execute_batch(
                "CREATE TABLE orders (id INTEGER PRIMARY KEY, total REAL);
                 CREATE TABLE customers (id INTEGER PRIMARY KEY, name TEXT);
                 INSERT INTO orders VALUES (1, 10.0), (2, 20.0);
                 INSERT INTO customers VALUES (1, 'Ada');",
            )
            .unwrap();
        let mut drivers = DriverRegistry::default();
        drivers.register(sqlr_driver_sqlite::SqliteDriver::new());
        let engine = Engine::new(drivers, Arc::new(|| {}));
        let repo = ConnectionRepo::open(dir, Box::new(MemorySecretStore::default())).unwrap();
        let cfg = ConnectionConfig {
            id: "db".into(),
            name: "Plan DB".into(),
            driver: "sqlite".into(),
            group: None,
            color: None,
            values: [("path".into(), file.display().to_string())].into(),
            profile: None,
            save_secrets: false,
            agent_access: Default::default(),
        };
        repo.save(&cfg, &Secrets::default()).unwrap();
        engine.connect(cfg, Secrets::default(), ConnectionProfile::development());
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while !matches!(
            engine.session_status("db"),
            Some(SessionStatus::Connected(_))
        ) {
            assert!(
                std::time::Instant::now() < deadline,
                "SQLite did not connect"
            );
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        SqlrApp::new(
            AppDeps {
                check_updates: false,
                engine,
                repo,
                settings: Settings {
                    theme: sqlr_ui::theme::ThemePref::Dark,
                    ..Settings::default()
                },
                config_dir: dir.into(),
                data_dir: Some(dir.into()),
                startup_notice: None,
                storage_warning: None,
                mcp_token_store: None,
                diagnostics: None,
                diagnostics_warning: None,
            },
            &egui::Context::default(),
        )
    }

    fn app_harness(app: SqlrApp) -> egui_kittest::Harness<'static, SqlrApp> {
        let mut h = egui_kittest::Harness::builder()
            .with_size((1400.0, 900.0))
            .with_step_dt(0.01)
            .build_ui_state(|ui, app: &mut SqlrApp| app.ui(ui), app);
        sqlr_ui::theme::install_fonts(&h.ctx, &[]);
        h.run_steps(4);
        h
    }

    fn step_until(
        h: &mut egui_kittest::Harness<'static, SqlrApp>,
        what: &str,
        done: impl Fn(&egui_kittest::Harness<'static, SqlrApp>) -> bool,
    ) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while !done(h) {
            assert!(std::time::Instant::now() < deadline, "timed out: {what}");
            h.step();
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    }

    #[test]
    fn the_plan_pane_explains_before_a_run() {
        use egui_kittest::kittest::Queryable;

        let dir = tempfile::tempdir().unwrap();
        let mut app = sqlite_app(dir.path());
        app.new_tab(
            Some("plan".into()),
            Some("db".into()),
            "SELECT * FROM orders",
        );
        let mut h = app_harness(app);
        // The strip exists before the first run, with Explain enabled.
        h.get_by_label("Result 1");
        h.get_by_label("Messages");
        h.get_by_label("Explain").click();
        h.run_steps(2);
        step_until(&mut h, "the plan", |h| {
            h.query_by_label("Select SCAN orders").is_some()
        });
        h.get_by_label("Plan");
        h.get_by_label("Estimated");
        h.get_by_label("Select SCAN orders");
        // The inspector defaults to the root and names the table.
        h.get_by_label("SCAN orders");
    }

    #[test]
    fn an_explain_that_fails_shows_where_and_offers_a_retry_only_when_it_can_help() {
        use egui_kittest::kittest::Queryable;

        let dir = tempfile::tempdir().unwrap();
        let mut app = sqlite_app(dir.path());
        let key = app.new_tab(
            Some("plan".into()),
            Some("db".into()),
            "SELECT 1;\n\nSELECT * FROM orders WHERE nope = 1",
        );
        let mut h = app_harness(app);
        let explain = |h: &mut egui_kittest::Harness<'_, SqlrApp>| {
            let app = h.state_mut();
            let tab = app.tab(key).unwrap();
            let end = tab.editor.text().chars().count();
            tab.editor.set_caret_char(end);
            app.explain_active(false);
        };
        explain(&mut h);
        step_until(&mut h, "the error", |h| {
            h.query_by_label("at line 3, column 28").is_some()
        });
        assert!(h.query_by_label("Retry").is_none());
        assert_eq!(h.state_mut().tab(key).unwrap().editor.markers().len(), 1);
        // A statement that has no plan at all; the mark of the first error is gone.
        h.state_mut()
            .tab(key)
            .unwrap()
            .editor
            .replace_all("CREATE TABLE t (a)");
        explain(&mut h);
        step_until(&mut h, "the refusal", |h| {
            h.query_by_label_contains("not of this kind of statement")
                .is_some()
        });
        assert!(h.query_by_label("Retry").is_none());
        assert!(h.state_mut().tab(key).unwrap().editor.markers().is_empty());
    }

    #[test]
    fn explain_asks_for_the_parameters_and_the_plan_stays_current() {
        use egui_kittest::kittest::Queryable;

        let dir = tempfile::tempdir().unwrap();
        let mut app = sqlite_app(dir.path());
        let sql = "SELECT * FROM orders WHERE id = :id";
        app.new_tab(Some("plan".into()), Some("db".into()), sql);
        let mut h = app_harness(app);
        h.state_mut().explain_active(false);
        step_until(&mut h, "the question", |h| {
            h.query_by_label("Parameter value dialog").is_some()
        });
        h.run_steps(3);
        h.event(egui::Event::Text("7".into()));
        h.run_steps(2);
        h.key_press(egui::Key::Enter);
        step_until(&mut h, "the plan", |h| {
            h.query_by_label("Estimated").is_some()
        });
        let key = h.state_mut().active_key().unwrap();
        let tab = h.state_mut().tab(key).unwrap();
        assert_eq!(tab.plan.tree_sql, "SELECT * FROM orders WHERE id = 7");
        assert!(!tab.plan.stale(Some(sql), &tab.filled));
        assert!(tab.plan.stale(Some("SELECT :id"), &tab.filled));
    }

    #[test]
    fn a_changed_statement_recomputes_the_plan() {
        use egui_kittest::kittest::Queryable;

        let dir = tempfile::tempdir().unwrap();
        let mut app = sqlite_app(dir.path());
        let key = app.new_tab(
            Some("plan".into()),
            Some("db".into()),
            "SELECT * FROM orders",
        );
        let mut h = app_harness(app);
        h.get_by_label("Explain").click();
        step_until(&mut h, "the first plan", |h| {
            h.query_by_label("Select SCAN orders").is_some()
        });
        // The statement at the caret changes: the chip offers a recompute.
        h.state_mut()
            .tab(key)
            .unwrap()
            .editor
            .replace_all("SELECT * FROM customers");
        h.run_steps(2);
        h.get_by_label("Text changed");
        // An explain that fails leaves the plan, with the statement it is of.
        let explain = |h: &mut egui_kittest::Harness<'_, SqlrApp>, sql: &str| {
            let app = h.state_mut();
            app.tab(key).unwrap().editor.replace_all(sql);
            app.explain_active(false);
        };
        explain(&mut h, "SELECT * FROM nowhere");
        step_until(&mut h, "the error", |h| {
            h.query_by_label_contains("no such table").is_some()
        });
        h.get_by_label("SELECT * FROM orders");
        h.get_by_label("Text changed");
        h.state_mut()
            .tab(key)
            .unwrap()
            .editor
            .replace_all("SELECT * FROM customers");
        h.run_steps(2);
        h.get_by_label("Recompute").click();
        h.run_steps(2);
        step_until(&mut h, "the new plan", |h| {
            h.query_by_label("Select SCAN customers").is_some()
        });
        h.get_by_label("Select SCAN customers");
    }

    #[test]
    fn global_actions_switch_tabs_and_open_the_requested_tools() {
        use sqlr_core::ActionId as A;
        let dir = tempfile::tempdir().unwrap();
        let mut app = sqlite_app(dir.path());
        let ctx = egui::Context::default();
        app.dock = egui_dock::DockState::new(vec![]);
        app.new_tab(Some("first".into()), Some("db".into()), "SELECT 1");
        let first = app.active_key().unwrap();
        app.dispatch_action(A::NewTab, &ctx);
        let second = app.active_key().unwrap();
        assert_ne!(first, second);
        app.dispatch_action(A::PreviousTab, &ctx);
        assert_eq!(app.active_key(), Some(first));
        app.dispatch_action(A::NextTab, &ctx);
        assert_eq!(app.active_key(), Some(second));
        app.dispatch_action(A::NextTab, &ctx);
        assert_eq!(app.active_key(), Some(first));
        let history = app.show_history;
        let values = app.show_value_panel;
        app.dispatch_action(A::ToggleHistory, &ctx);
        app.dispatch_action(A::ToggleValuePanel, &ctx);
        assert!(app.show_explorer);
        app.dispatch_action(A::ToggleExplorer, &ctx);
        assert!(!app.show_explorer);
        // Going to a connection brings the explorer back.
        app.reveal_tab_connection(first);
        assert!(app.show_explorer);
        assert_eq!(app.show_history, !history);
        assert_eq!(app.show_value_panel, !values);
        app.dispatch_action(A::ShowOperations, &ctx);
        assert!(app.show_operations);
        app.dispatch_action(A::Settings, &ctx);
        assert!(app.prefs.is_some());
        app.dispatch_action(A::Profiles, &ctx);
        assert!(app.profiles_dialog.is_some());
        app.dispatch_action(A::NewConnection, &ctx);
        assert!(app.conn_dialog.is_some());
        app.dispatch_action(A::TransferData, &ctx);
        assert!(app.transfer_wizard.is_some());
        let mut other = app.connections[0].clone();
        other.id = "second-db".into();
        app.connections.push(other);
        app.dispatch_action(A::CompareSchemas, &ctx);
        assert!(app.compare_dialog.is_some());
        app.dispatch_action(A::CloseTab, &ctx);
        assert_eq!(app.dock.iter_all_tabs().count(), 1);
    }

    #[test]
    fn go_to_tab_follows_the_next_tab_order_across_groups() {
        use sqlr_core::ActionId as A;
        let dir = tempfile::tempdir().unwrap();
        let mut app = sqlite_app(dir.path());
        let ctx = egui::Context::default();
        app.dock = egui_dock::DockState::new(vec![]);
        for i in 1..=10 {
            app.new_tab(Some(format!("t{i}")), None, "");
        }
        // The last three tabs move to a second group.
        let moved: Vec<QueryTab> = (0..3)
            .filter_map(|_| {
                let path = app.dock.iter_all_tabs().last()?.0;
                app.dock.remove_tab(path)
            })
            .collect();
        app.dock
            .main_surface_mut()
            .split_right(egui_dock::NodeIndex::root(), 0.5, moved);
        let order: Vec<u64> = app.dock.iter_all_tabs().map(|(_, t)| t.key).collect();
        let go = [
            A::GoToTab1,
            A::GoToTab2,
            A::GoToTab3,
            A::GoToTab4,
            A::GoToTab5,
            A::GoToTab6,
            A::GoToTab7,
            A::GoToTab8,
        ];
        for (n, action) in go.into_iter().enumerate() {
            app.dispatch_action(action, &ctx);
            assert_eq!(app.active_key(), Some(order[n]), "tab {}", n + 1);
            // Next tab agrees with the position.
            app.dispatch_action(A::NextTab, &ctx);
            assert_eq!(app.active_key(), Some(order[n + 1]));
        }
        app.dispatch_action(A::GoToLastTab, &ctx);
        assert_eq!(app.active_key(), Some(order[9]));

        // A position past the last tab does nothing.
        app.dock = egui_dock::DockState::new(vec![]);
        let first = app.new_tab(None, None, "");
        let second = app.new_tab(None, None, "");
        app.dispatch_action(A::GoToTab5, &ctx);
        assert_eq!(app.active_key(), Some(second));
        app.dispatch_action(A::GoToTab1, &ctx);
        assert_eq!(app.active_key(), Some(first));
        app.dispatch_action(A::GoToLastTab, &ctx);
        assert_eq!(app.active_key(), Some(second));
    }

    #[test]
    fn reopen_closed_tab_pops_the_latest_of_twenty() {
        use sqlr_core::ActionId as A;
        let dir = tempfile::tempdir().unwrap();
        let mut app = sqlite_app(dir.path());
        let ctx = egui::Context::default();
        app.dock = egui_dock::DockState::new(vec![]);
        for i in 1..=22 {
            let key = app.new_tab(
                Some(format!("t{i}")),
                Some("db".into()),
                &format!("SELECT {i}"),
            );
            app.tab(key).unwrap().database = Some(format!("d{i}"));
            app.close_tab_now(key);
        }
        assert_eq!(app.dock.iter_all_tabs().count(), 0);
        for i in (3..=22).rev() {
            app.dispatch_action(A::ReopenClosedTab, &ctx);
            let tab = app.active_tab().unwrap();
            assert_eq!(tab.title, format!("t{i}"));
            assert_eq!(tab.editor.text(), format!("SELECT {i}"));
            assert_eq!(tab.conn.as_deref(), Some("db"));
            assert_eq!(tab.database, Some(format!("d{i}")));
            assert!(tab.run.is_none(), "nothing runs");
        }
        // Only twenty were kept.
        app.dispatch_action(A::ReopenClosedTab, &ctx);
        assert_eq!(app.dock.iter_all_tabs().count(), 20);
    }

    #[test]
    fn a_closed_tab_whose_connection_is_gone_is_dropped_with_a_toast() {
        use sqlr_core::ActionId as A;
        let dir = tempfile::tempdir().unwrap();
        let mut app = sqlite_app(dir.path());
        let ctx = egui::Context::default();
        app.dock = egui_dock::DockState::new(vec![]);
        let text = app.new_tab(Some("notes".into()), None, "scratch");
        app.close_tab_now(text);
        let sql = app.new_tab(Some("orders".into()), Some("db".into()), "SELECT 1");
        app.close_tab_now(sql);
        app.connections.retain(|c| c.id != "db");
        app.dispatch_action(A::ReopenClosedTab, &ctx);
        assert_eq!(app.dock.iter_all_tabs().count(), 0);
        assert_eq!(
            app.toast_texts(),
            ["The connection of the closed tab no longer exists"]
        );
        // The next press reopens the one closed before, a tab without a connection.
        app.dispatch_action(A::ReopenClosedTab, &ctx);
        let tab = app.active_tab().unwrap();
        assert_eq!((tab.title.as_str(), tab.conn.as_deref()), ("notes", None));
        assert_eq!(tab.editor.text(), "scratch");
    }

    #[test]
    fn explain_uses_the_tabs_selected_postgres_database() {
        sqlr_testkit::skip_container_tests!();
        use sqlr_core::{ConnectionConfig, ConnectionProfile, Secrets};
        use sqlr_engine::SessionStatus;
        let (host, port) = sqlr_testkit::service("POSTGRES");
        let mut drivers = DriverRegistry::default();
        drivers.register(sqlr_driver_postgres::PostgresDriver::new());
        let engine = Engine::new(drivers, Arc::new(|| {}));
        engine.connect(
            ConnectionConfig {
                id: "pg".into(),
                name: "pg".into(),
                driver: "postgres".into(),
                group: None,
                color: None,
                profile: None,
                save_secrets: false,
                agent_access: Default::default(),
                values: [
                    ("host".into(), host),
                    ("port".into(), port.to_string()),
                    ("database".into(), "postgres".into()),
                    ("user".into(), "postgres".into()),
                    ("show_all_databases".into(), "true".into()),
                ]
                .into(),
            },
            Secrets([("password".into(), "postgres".into())].into()),
            ConnectionProfile::development(),
        );
        let wait = |done: &dyn Fn() -> bool| {
            let deadline = Instant::now() + std::time::Duration::from_secs(10);
            while !done() {
                assert!(Instant::now() < deadline, "database operation timed out");
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
        };
        wait(&|| {
            matches!(
                engine.session_status("pg"),
                Some(SessionStatus::Connected(_))
            )
        });
        let run = |key: &SessionKey, database: Option<&str>, sql: String| {
            let q = engine.execute_in(key, database, sql.clone(), 100);
            wait(&|| {
                engine
                    .result(q)
                    .is_some_and(|r| r.read().status != QueryStatus::Running)
            });
            assert!(
                matches!(
                    engine.result(q).unwrap().read().status,
                    QueryStatus::Ready { .. }
                ),
                "{sql}"
            );
            q
        };
        let database = sqlr_testkit::unique_name("explain_db");
        let meta = SessionKey::meta("pg");
        run(&meta, None, format!("CREATE DATABASE \"{database}\""));
        run(
            &meta,
            Some(&database),
            "CREATE TABLE public.\"PuckDraft\" (id integer)".into(),
        );
        let mut tab = QueryTab::new(
            901,
            "Plan".into(),
            Some("pg".into()),
            "SELECT * FROM public.\"PuckDraft\"",
            SqlSyntax::ansi(),
            100,
        );
        tab.database = Some(database.clone());
        // Explain must work before the tab's first normal query, including Retry and Analyze.
        for analyze in [false, true] {
            tab.start_explain(
                &engine,
                "pg",
                "SELECT * FROM public.\"PuckDraft\"".into(),
                analyze,
                false,
            );
            wait(&|| {
                engine
                    .job(tab.plan.job.unwrap())
                    .is_some_and(|j| j.outcome.is_some())
            });
            tab.poll_plan(&engine);
            assert!(tab.plan.error.is_none(), "{:?}", tab.plan.error);
            assert!(tab.plan.tree.is_some());
            assert_eq!(tab.plan.analyzed, analyze);
        }
        tab.start_explain(
            &engine,
            "pg",
            "INSERT INTO public.\"PuckDraft\" VALUES (1)".into(),
            true,
            true,
        );
        assert!(tab.plan.pending.is_some());
        tab.confirm_plan(&engine, "pg");
        wait(&|| {
            engine
                .job(tab.plan.job.unwrap())
                .is_some_and(|j| j.outcome.is_some())
        });
        tab.poll_plan(&engine);
        assert!(tab.plan.error.is_none(), "{:?}", tab.plan.error);
        let q = run(
            &meta,
            Some(&database),
            "SELECT count(*) FROM public.\"PuckDraft\"".into(),
        );
        assert_eq!(
            engine.result(q).unwrap().read().rows.cell(0, 0),
            Some(sqlr_core::Cell::Int(0))
        );
        run(
            &meta,
            None,
            format!("DROP DATABASE \"{database}\" WITH (FORCE)"),
        );
    }

    /// One strip names every result of a script: the shown one stays in sight, clear of the
    /// Explain button, and the others are a scroll away.
    #[test]
    fn the_strip_of_a_long_script_scrolls_to_the_shown_pane() {
        use egui_kittest::kittest::Queryable;

        let dir = tempfile::tempdir().unwrap();
        let mut app = sqlite_app(dir.path());
        let sql = "SELECT id FROM orders;\n".repeat(30);
        app.new_tab(Some("long".into()), Some("db".into()), &sql);
        let mut h = app_harness(app);
        h.state_mut().run_script_active();
        step_until(&mut h, "every result", |h| {
            h.query_by_label("Result 30").is_some()
        });
        h.run_steps(20);
        let key = h.state_mut().active_key().unwrap();
        for width in [1400.0, 640.0] {
            h.set_size(egui::vec2(width, 700.0));
            for (pane, label) in [
                (ScriptPane::Messages, "Messages"),
                (ScriptPane::Result(0), "Result 1"),
                (ScriptPane::Result(29), "Result 30"),
                (ScriptPane::Output, "Output"),
            ] {
                let tab = h.state_mut().tab(key).unwrap();
                let Some(TabRun::Script { pane: shown, .. }) = &mut tab.run else {
                    panic!("no script");
                };
                *shown = pane;
                h.run_steps(60);
                let explorer = h.get_by_label("Snippets").rect().right();
                let label = h.get_by_label(label).rect();
                let explain = h.get_by_label("Explain").rect();
                assert!(label.left() >= explorer, "{width}: {label:?}");
                assert!(
                    label.right() <= explain.left(),
                    "{width}: {label:?} {explain:?}"
                );
                assert!(h.get_by_label("Explain options").rect().right() <= width);
            }
        }
    }

    /// The interface fonts have every character the window shows; one they lack is drawn as
    /// a box. (egui cannot tell for the monospace font, which holds the box itself.)
    #[test]
    fn a_tab_on_production_shows_no_missing_glyph() {
        let dir = tempfile::tempdir().unwrap();
        let mut app = sqlite_app(dir.path());
        app.connections[0].profile = Some(sqlr_core::ConnectionProfile::PRODUCTION.into());
        app.new_tab(Some("live".into()), Some("db".into()), "SELECT 1");
        let mut h = app_harness(app);
        h.run_steps(3);
        let mut drawn = Vec::new();
        for clipped in &h.output().shapes {
            let egui::Shape::Text(text) = &clipped.shape else {
                continue;
            };
            let job = &text.galley.job;
            for section in &job.sections {
                let range = section.byte_range.start.0..section.byte_range.end.0;
                let part = &job.text[range];
                if section.format.font_id.family == egui::FontFamily::Monospace {
                    continue;
                }
                drawn.push((section.format.font_id.clone(), part.to_string()));
            }
        }
        assert!(drawn.iter().any(|(_, text)| text == "live"));
        for (font, text) in drawn {
            for c in text.chars().filter(|c| !c.is_whitespace()) {
                let known = h.ctx.fonts_mut(|f| f.has_glyph(&font, c));
                assert!(known, "{c:?} of {text:?} in {font:?}");
            }
        }
    }

    /// A script with many results: their tabs scroll, and nothing is pushed out of the
    /// window.
    #[test]
    fn many_results_leave_the_rest_of_the_pane_in_place() {
        use egui_kittest::kittest::Queryable;

        let dir = tempfile::tempdir().unwrap();
        let mut app = sqlite_app(dir.path());
        let script: Vec<String> = (1..=40).map(|i| format!("select {i} as n{i};")).collect();
        let key = app.new_tab(Some("many".into()), Some("db".into()), &script.join("\n"));
        let mut h = app_harness(app);
        h.state_mut().run_script_tab(key);
        step_until(&mut h, "the last result", |h| {
            h.query_by_label("Result 40").is_some()
        });
        h.run_steps(5);
        let window = h.ctx.content_rect();
        for label in ["Result 1", "Output", "Messages", "Explain", "Export…"] {
            let rect = h.get_by_label(label).rect();
            assert!(window.contains_rect(rect), "{label} at {rect}");
        }
        // The results behind the edge come with the wheel.
        assert!(!window.contains_rect(h.get_by_label("Result 40").rect()));
        h.hover_at(h.get_by_label("Result 3").rect().center());
        h.run_steps(2);
        for _ in 0..40 {
            h.event(egui::Event::MouseWheel {
                unit: egui::MouseWheelUnit::Point,
                delta: egui::vec2(0.0, -200.0),
                phase: egui::TouchPhase::Move,
                modifiers: egui::Modifiers::NONE,
            });
            h.run_steps(2);
        }
        h.run_steps(20);
        let last = h.get_by_label("Result 40").rect();
        assert!(
            last.right() < h.get_by_label("Output").rect().left(),
            "{last}"
        );
        h.get_by_label("Result 40").click();
        h.run_steps(5);
        h.get_by_label("n40");
    }

    #[test]
    fn analyze_is_off_where_the_database_has_none() {
        use egui_kittest::kittest::{NodeT, Queryable};

        let dir = tempfile::tempdir().unwrap();
        let mut app = sqlite_app(dir.path());
        app.new_tab(
            Some("plan".into()),
            Some("db".into()),
            "SELECT * FROM orders",
        );
        let mut h = app_harness(app);
        let options = h.get_by_label("Explain options").rect();
        assert!(
            options.width() >= 30.0,
            "the options menu needs a generous click target"
        );
        // Beside the value panel in a small window it leaves the panes' names in sight.
        h.set_size(egui::vec2(820.0, 560.0));
        h.run_steps(5);
        h.get_by_label("Toggle value panel").click();
        h.run_steps(5);
        assert!(
            h.get_by_label("Messages").rect().right() <= h.get_by_label("Explain").rect().left()
        );
        h.get_by_label("Close value panel").click();
        h.set_size(egui::vec2(1280.0, 800.0));
        h.run_steps(5);
        assert!(options.height() >= 28.0);
        h.get_by_label("Explain options").click();
        h.run_steps(2);
        // SQLite has no EXPLAIN ANALYZE: the entry is off and says why.
        let item = h.get_by_label("Explain Analyze");
        assert!(item.accesskit_node().is_disabled());
        item.hover();
        step_until(&mut h, "the reason", |h| {
            h.query_by_label_contains("SQLite has no EXPLAIN ANALYZE")
                .is_some()
        });
        // So does the shortcut's command.
        h.state_mut().explain_active(true);
        h.run_steps(2);
        assert!(
            h.state().toast_texts()[0].contains("SQLite has no EXPLAIN ANALYZE"),
            "{:?}",
            h.state().toast_texts()
        );
    }

    #[test]
    fn explain_leaves_the_keyboard_in_the_editor() {
        use egui_kittest::kittest::Queryable;

        let dir = tempfile::tempdir().unwrap();
        let mut app = sqlite_app(dir.path());
        app.new_tab(
            Some("plan".into()),
            Some("db".into()),
            "SELECT * FROM orders",
        );
        let mut h = app_harness(app);
        h.run_steps(3);
        let editor = h.ctx.memory(|m| m.focused()).expect("a focused editor");
        h.get_by_label("Explain").click();
        h.run_steps(4);
        assert_eq!(h.ctx.memory(|m| m.focused()), Some(editor));
    }

    #[test]
    fn running_an_empty_editor_says_there_is_nothing_to_run() {
        let dir = tempfile::tempdir().unwrap();
        let mut app = sqlite_app(dir.path());
        for text in ["", "  \n-- only a comment\n"] {
            app.new_tab(Some("empty".into()), Some("db".into()), text);
            app.run_active();
            assert_eq!(
                app.toast_texts().last().unwrap(),
                NOTHING_TO_RUN,
                "{text:?}"
            );
            let shown = app.toast_texts().len();
            app.run_script_active();
            assert_eq!(
                app.toast_texts().last().unwrap(),
                NOTHING_TO_RUN,
                "{text:?}"
            );
            // The same notice is not stacked.
            assert_eq!(app.toast_texts().len(), shown);
        }
    }

    #[test]
    fn tab_context_menu_offers_the_neighbour_closes() {
        use egui_kittest::kittest::{NodeT, Queryable};

        let path = egui_dock::NodePath::MAIN_ROOT;
        let leaves = HashMap::from([(path, vec![1, 2, 3])]);
        let mut commands = Vec::new();
        let mut h = egui_kittest::Harness::new_ui(|ui| {
            tab_context_menu(ui, 1, true, &leaves, &mut commands);
        });
        h.run_steps(2);
        // The first tab has a right neighbour but nothing on its left.
        assert!(
            h.get_by_label("Close tabs to the left")
                .accesskit_node()
                .is_disabled()
        );
        assert!(
            !h.get_by_label("Close tabs to the right")
                .accesskit_node()
                .is_disabled()
        );
        h.get_by_label("Close other tabs");
        h.get_by_label("Close tabs to the right").click();
        h.run_steps(2);
        drop(h);
        assert!(matches!(
            commands.as_slice(),
            [TabCommand::CloseTabsRight(1)]
        ));
    }

    #[test]
    fn closing_all_tabs_leaves_none() {
        let dir = tempfile::tempdir().unwrap();
        let mut app = sqlite_app(dir.path());
        app.dock = egui_dock::DockState::new(vec![]);
        for _ in 0..3 {
            app.new_tab(None, None, "");
        }
        let key = app.active_key().unwrap();
        app.close_all_tabs(key);
        assert!(app.tab_titles().is_empty());
    }

    #[test]
    fn closing_tabs_beside_keeps_the_reference_tab() {
        let dir = tempfile::tempdir().unwrap();
        let mut app = sqlite_app(dir.path());
        app.dock = egui_dock::DockState::new(vec![]);
        app.new_tab(Some("a".into()), None, "");
        let second = app.new_tab(Some("b".into()), None, "");
        app.new_tab(Some("c".into()), None, "");
        app.close_tabs_left(second);
        assert_eq!(app.tab_titles(), ["b", "c"]);
        app.close_tabs_right(second);
        assert_eq!(app.tab_titles(), ["b"]);
        // Nothing left to close on either side.
        app.close_tabs_left(second);
        app.close_tabs_right(second);
        assert_eq!(app.tab_titles(), ["b"]);
    }
}
