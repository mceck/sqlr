//! A document tab (MongoDB, Elasticsearch): the tab's editor in the connection's language
//! (no SQL completion), and below it the run's results as Table, Tree or JSON (the choice
//! is the tab's), a Messages pane, and a status bar with counts and Fetch more / Fetch all.
//! Edits open the JSON view; saving, inserting and deleting go through the app, so the
//! connection profile can confirm them, and the result is read again once they are done.

use std::collections::HashMap;

use egui::RichText;
use sqlr_core::{
    Cell, ColumnKind, ColumnMeta, ConnectionConfig, DisplayHint, DocTarget, DocValue, DriverError,
    QueryLanguage,
};
use sqlr_engine::{DocResult, Engine, JobId, JobOutcome, QueryId, QueryStatus};
use sqlr_ui::theme::{self, Spacing};
use sqlr_ui::{
    DocAction, DocTableState, DocTreeState, EditorState, GridAction, GridInput, GridState,
    JsonViewState, Selection, data_grid, doc_table, doc_tree, json_view, value_panel,
};

use super::DocCommand;
use crate::messages::messages_view;
use crate::tabs::{ErrorLink, Failure, TabCommand, failure_ui};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum DocView {
    #[default]
    Table,
    Tree,
    Json,
}

impl DocView {
    const ALL: [(DocView, &'static str); 3] = [
        (DocView::Table, "Table"),
        (DocView::Tree, "Tree"),
        (DocView::Json, "JSON"),
    ];
}

/// The widgets' state for one result.
#[derive(Default)]
struct Views {
    table: DocTableState,
    tree: DocTreeState,
    json: JsonViewState,
    /// The grid of a tabular result.
    grid: GridState,
    /// The selected document.
    selected: usize,
}

impl Views {
    /// The views of a result read again, where `old` left them.
    fn continue_from(mut old: Views) -> Self {
        let mut views = Self {
            selected: old.selected,
            ..Self::default()
        };
        for (new, old) in [
            (&mut views.table.grid, &mut old.table.grid),
            (&mut views.grid, &mut old.grid),
        ] {
            new.continue_from(old, true);
            new.sort = std::mem::take(&mut old.sort);
            // One cell: after a delete, the rows below took the deleted ones' place.
            if let Some((_, col)) = old.selected {
                let row = *old.selection.rows().start();
                new.selection = Selection::cell(row, col);
                new.selected = Some((row, col));
            }
        }
        views.tree.selected = old.tree.selected;
        views
    }
}

/// Document ids to delete, by target.
type DeleteGroups = Vec<(DocTarget, Vec<DocValue>)>;

/// What an edit does, for the status line.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DocWork {
    Save,
    Insert,
    Delete,
}

impl DocWork {
    fn name(self) -> &'static str {
        match self {
            Self::Save => "Save",
            Self::Insert => "Insert",
            Self::Delete => "Delete",
        }
    }

    fn done(self) -> &'static str {
        match self {
            Self::Save => "saved",
            Self::Insert => "inserted",
            Self::Delete => "deleted",
        }
    }
}

/// An edit job of the tab.
pub(crate) struct DocJob {
    pub id: JobId,
    pub what: DocWork,
    /// The user action it belongs to: the result is read again once all its jobs worked.
    pub action: u64,
    /// The result whose JSON editor it saves (closed once it worked).
    pub result: Option<QueryId>,
}

pub(crate) struct DocTab {
    pub conn: String,
    /// The connection's language: Elasticsearch documents are identified by `_index` too.
    pub language: QueryLanguage,
    /// The last run's results, one per statement.
    results: Vec<QueryId>,
    /// The statements of the last run, to read the result again after an edit.
    statements: Vec<String>,
    /// Where each statement of the last run asked for starts in the editor (char offsets).
    pub origins: Vec<usize>,
    /// Failed statements of the last run already looked at: the 1-based line and column of
    /// their error, when it has a position.
    error_at: HashMap<usize, Option<(usize, usize)>>,
    /// The result shown (index into `results`); `None` shows the Messages pane.
    shown: Option<usize>,
    pub view: DocView,
    /// The user chose the view: it holds for every result of the tab.
    view_chosen: bool,
    views: HashMap<QueryId, Views>,
    pub page_size: usize,
    /// Documents waiting for the delete confirmation, grouped by target, and how many.
    delete: Option<(DeleteGroups, usize)>,
    /// Edits running.
    pub jobs: Vec<DocJob>,
    /// The last user action given to the app (`pending_action`), and the actions with a
    /// failed job.
    next_action: u64,
    pub pending_action: Option<(u64, Option<QueryId>)>,
    failed_actions: Vec<u64>,
    /// The outcome of the last edit.
    status: Option<(bool, String)>,
}

/// The editor of a document tab: the connection's language, no SQL completion.
pub(crate) fn doc_editor(editor: &mut EditorState, language: QueryLanguage) {
    editor.set_language(language);
    editor.set_completion(false);
    editor.set_snippet_menu(true);
}

impl DocTab {
    pub(crate) fn new(conn: String, language: QueryLanguage, page_size: usize) -> Self {
        Self {
            conn,
            language,
            results: Vec::new(),
            statements: Vec::new(),
            origins: Vec::new(),
            error_at: HashMap::new(),
            shown: Some(0),
            view: DocView::default(),
            view_chosen: false,
            views: HashMap::new(),
            page_size,
            delete: None,
            jobs: Vec::new(),
            next_action: 0,
            pending_action: None,
            failed_actions: Vec::new(),
            status: None,
        }
    }

    /// The view a result shows. An aggregation or a command's reply is no row of a table:
    /// it is JSON until the user chooses.
    fn view_of(&self, nested_reply: bool) -> DocView {
        if nested_reply && !self.view_chosen {
            DocView::Json
        } else {
            self.view
        }
    }

    /// Starts a user action (a save, an insert, a delete) whose jobs the app adds.
    fn begin_action(&mut self, result: Option<QueryId>) {
        self.next_action += 1;
        self.pending_action = Some((self.next_action, result));
    }

    /// Forgets the last run's results.
    pub(crate) fn close(&mut self, engine: &Engine) {
        for q in self.results.drain(..) {
            engine.close_docs(q);
        }
        self.views.clear();
        self.error_at.clear();
        self.delete = None;
    }

    /// Reads `n` documents at a time, from the next page on.
    pub(crate) fn set_page_size(&mut self, engine: &Engine, n: usize) {
        self.page_size = n;
        for result in self.results.iter().filter_map(|q| engine.doc_result(*q)) {
            result.write().page_size = n;
        }
    }

    /// Finds where the errors that arrived are in the editor, and underlines them.
    fn locate_errors(&mut self, editor: &mut EditorState, engine: &Engine) {
        let quiet = self.error_at.is_empty();
        for (i, q) in self.results.iter().enumerate() {
            if self.error_at.contains_key(&i) {
                continue;
            }
            let Some(result) = engine.doc_result(*q) else {
                continue;
            };
            let r = result.read();
            let QueryStatus::Failed(e) = &r.status else {
                continue;
            };
            let at = e
                .position
                .zip(self.origins.get(i))
                .map(|(pos, origin)| origin + pos);
            if let Some(at) = at {
                let mut markers = editor.markers().to_vec();
                markers.push(sqlr_ui::Marker {
                    at,
                    message: e.message.clone(),
                });
                editor.set_markers(markers);
            }
            self.error_at
                .insert(i, at.map(|at| crate::tabs::line_col(editor, at)));
        }
        // The first failure comes forward: the result before it would look like the whole
        // script went well.
        if quiet && let Some(first) = self.error_at.keys().min() {
            self.shown = Some(*first);
        }
    }

    /// Documents loaded in result `i`.
    pub(crate) fn loaded(&self, engine: &Engine, i: usize) -> usize {
        self.results
            .get(i)
            .and_then(|q| engine.doc_result(*q))
            .map_or(0, |r| r.read().len())
    }

    /// Adopts a new run; the same statements read again (`again`) keep the last edit's
    /// outcome and each result's place: the selected document, the scroll, the sort.
    pub(crate) fn set_run(
        &mut self,
        engine: &Engine,
        statements: Vec<String>,
        results: Vec<QueryId>,
        again: bool,
    ) {
        let mut old: Vec<Option<Views>> =
            self.results.iter().map(|q| self.views.remove(q)).collect();
        self.close(engine);
        self.statements = statements;
        self.results = results;
        if again {
            for (q, old) in self.results.iter().zip(&mut old) {
                if let Some(old) = old.take() {
                    self.views.insert(*q, Views::continue_from(old));
                }
            }
        } else {
            self.shown = Some(0);
            self.status = None;
        }
    }

    /// Whether the server refused the login every statement of the last run needed.
    pub(crate) fn run_failed(&self, engine: &Engine) -> bool {
        let connect = engine.session_status(&self.conn);
        self.results.iter().all(|q| {
            engine
                .doc_result(*q)
                .is_none_or(|r| crate::login::met_refused_connect(&r.read().status, &connect))
        })
    }

    /// The statements to read the result again after an edit (the app runs them only when
    /// they all read).
    pub(crate) fn rerun(&self) -> Vec<String> {
        self.statements.clone()
    }

    /// The JSON view of the shown result, while the JSON view is shown.
    fn shown_json(&mut self) -> Option<&mut JsonViewState> {
        if self.view != DocView::Json {
            return None;
        }
        let last = self.results.len().checked_sub(1)?;
        let q = *self.results.get(self.shown?.min(last))?;
        self.views.get_mut(&q).map(|v| &mut v.json)
    }

    /// Saves the shown JSON view's edit or insert (Apply), as its Save button would.
    pub(crate) fn save_json(&mut self) {
        if let Some(json) = self.shown_json() {
            json.request_save();
        }
    }

    /// Closes the shown JSON view's editor without saving (Discard), as Cancel would.
    pub(crate) fn cancel_json(&mut self) {
        if let Some(json) = self.shown_json() {
            json.cancel();
        }
        forget_failure(&mut self.status);
    }

    /// Closes every JSON editor without saving.
    pub(crate) fn discard_json(&mut self) {
        for view in self.views.values_mut() {
            view.json.cancel();
        }
    }

    /// Whether a JSON view is editing or inserting a document.
    pub(crate) fn json_editing(&self) -> bool {
        self.views.values().any(|v| v.json.editing())
    }

    /// The documents whose JSON was changed and not saved.
    pub(crate) fn unsaved(&self) -> usize {
        self.views.values().filter(|v| v.json.changed()).count()
    }

    /// Whether the last run, or an edit of its documents, is still running.
    pub(crate) fn is_running(&self, engine: &Engine) -> bool {
        !self.jobs.is_empty()
            || self.results.iter().any(|q| {
                engine
                    .doc_result(*q)
                    .is_some_and(|r| r.read().status == QueryStatus::Running)
            })
    }

    /// Interrupts the last run: its running statement and the ones after it.
    pub(crate) fn stop(&self, engine: &Engine) {
        for q in self.results.iter().rev() {
            engine.cancel_docs(*q);
        }
    }
}

/// Why a document cannot be edited.
#[derive(Debug, thiserror::Error)]
enum IdentityError {
    /// The result is read-only, for the reason the driver gave.
    #[error("{0}")]
    ReadOnly(String),
    /// The result is read-only, for no stated reason.
    #[error("the result is read-only")]
    ResultReadOnly,
    /// The document carries no `_id`.
    #[error("the document has no `_id`: it is read-only")]
    NoId,
}

/// Where a document of `r` is and its `_id`: the result's target, and on Elasticsearch
/// (`es`) its hit's own `_index`; why it cannot be edited otherwise.
fn identity(
    r: &DocResult,
    doc: &DocValue,
    es: bool,
) -> Result<(DocTarget, DocValue), IdentityError> {
    let mut target = r.target.clone().ok_or_else(|| {
        r.read_only
            .clone()
            .map_or(IdentityError::ResultReadOnly, IdentityError::ReadOnly)
    })?;
    let id = doc.get("_id").cloned().ok_or(IdentityError::NoId)?;
    if es && let Some(DocValue::String(index)) = doc.get("_index") {
        target.collection = index.clone();
        target.database = None;
    }
    Ok((target, id))
}

/// What a frame of the result asks for, applied once no result guard is held.
enum After {
    FetchMore(QueryId),
    FetchAll(QueryId),
    Cancel(QueryId),
    RowsMore(QueryId),
    /// Show the value panel for the result.
    ShowValue(QueryId),
    Command(DocCommand),
    /// Put the caret at a line and column of the editor.
    GoTo(usize, usize),
}

/// What a document tab is drawn with.
pub(crate) struct DocCx<'a> {
    /// The tab's key.
    pub tab: u64,
    pub engine: &'a Engine,
    /// Saved connections, for the names the error details carry.
    pub connections: &'a [ConnectionConfig],
    pub conn: &'a str,
    /// How the connection is doing, read before any result is.
    pub link: ErrorLink,
    pub database: Option<&'a str>,
    /// Whether failed statements are copied with their details.
    pub include_sql: bool,
    pub show_value_panel: bool,
    pub commands: &'a mut Vec<TabCommand>,
}

/// Draws a document tab: its editor above, the results below.
pub(crate) fn doc_ui(
    ui: &mut egui::Ui,
    editor: &mut EditorState,
    d: &mut DocTab,
    cx: &mut DocCx<'_>,
) {
    let tab = cx.tab;
    d.locate_errors(editor, cx.engine);
    let p = theme::palette(ui.ctx());
    // The results get the larger share by default, as in a SQL tab.
    let split = egui::Id::new(("editor_split", tab));
    theme::editor_split(ui, split, p.bg_editor, |ui| {
        let output = sqlr_ui::query_editor(ui, editor, &sqlr_ui::NoCatalog);
        if output.save_snippet {
            cx.commands.push(TabCommand::SaveSnippet(tab));
        }
    });
    if let Some((line, column)) = doc_results_ui(ui, d, cx) {
        crate::tabs::go_to(editor, line, column);
    }
}

/// Draws the result area; returns the error position clicked (1-based line and column).
fn doc_results_ui(ui: &mut egui::Ui, d: &mut DocTab, cx: &mut DocCx<'_>) -> Option<(usize, usize)> {
    let (tab, engine) = (cx.tab, cx.engine);
    poll_jobs(d, engine, tab, cx.commands);
    let p = theme::palette(ui.ctx());
    if d.results.is_empty() {
        crate::tabs::hint(ui, &crate::tabs::run_hint(ui.ctx()));
        return None;
    }
    // Rows (`distinct`, SQL) have one view.
    let shown = d
        .shown
        .and_then(|i| d.results.get(i))
        .and_then(|q| engine.doc_result(*q));
    let documents = shown.as_ref().is_some_and(|r| {
        let r = r.read();
        !r.tabular && !matches!(r.status, QueryStatus::Failed(_))
    });
    let view_shown = d.view_of(shown.is_some_and(|r| r.read().nested_reply));
    // Panes: one per result, then Messages; the view switch on the right.
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = Spacing::S;
        let many = d.results.len() > 1;
        for i in 0..d.results.len() {
            let label = if many {
                format!("Result {}", i + 1)
            } else {
                "Result".to_string()
            };
            if ui.selectable_label(d.shown == Some(i), label).clicked() {
                d.shown = Some(i);
            }
        }
        if ui.selectable_label(d.shown.is_none(), "Messages").clicked() {
            d.shown = None;
        }
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if !documents {
                return;
            }
            ui.add_space(Spacing::S);
            for (view, label) in DocView::ALL.iter().rev() {
                if ui.selectable_label(view_shown == *view, *label).clicked() {
                    d.view_chosen = true;
                    d.view = *view;
                }
            }
        });
    });
    theme::hairline(ui);
    if let Some((ok, text)) = &d.status {
        ui.horizontal_wrapped(|ui| {
            ui.add_space(Spacing::M);
            ui.colored_label(if *ok { p.text_muted } else { p.error }, text);
        });
    }
    let Some(shown) = d.shown else {
        let messages: Vec<_> = d
            .results
            .iter()
            .filter_map(|q| {
                let mut messages = engine.doc_result(*q)?.read().messages.clone();
                if let Some(rows) = engine.result(*q) {
                    messages.extend(rows.read().messages.iter().cloned());
                }
                Some(messages)
            })
            .flatten()
            .collect();
        messages_view(ui, ("doc_messages", tab), &messages);
        return None;
    };
    let shown = shown.min(d.results.len() - 1);
    let mut after = Vec::new();
    result_ui(ui, d, cx, shown, &mut after);
    let mut go_to = None;
    for a in after {
        match a {
            After::FetchMore(q) => engine.fetch_more_docs(q),
            After::FetchAll(q) => engine.fetch_all_docs(q),
            After::Cancel(q) => engine.cancel_docs(q),
            After::RowsMore(q) => engine.fetch_more(q),
            After::ShowValue(q) => cx.commands.push(TabCommand::Grid {
                tab,
                q,
                action: GridAction::OpenValue { row: 0, col: 0 },
            }),
            After::Command(command) => cx.commands.push(TabCommand::Doc { tab, command }),
            After::GoTo(line, column) => go_to = Some((line, column)),
        }
    }
    delete_confirm(ui, d, tab, cx.commands);
    go_to
}

/// Ends the edits that finished: their outcome shows. Once every job of an action worked,
/// its JSON editor closes and the result is read again; after a failure the editor keeps
/// the text and nothing is read again.
fn poll_jobs(d: &mut DocTab, engine: &Engine, tab: u64, commands: &mut Vec<TabCommand>) {
    let mut done = Vec::new();
    d.jobs
        .retain(|job| match engine.job(job.id).and_then(|j| j.outcome) {
            Some(outcome) => {
                done.push((job.id, job.what, job.action, job.result, outcome));
                false
            }
            None => engine.job(job.id).is_some(),
        });
    for (id, what, action, result, outcome) in done {
        engine.forget_job(id);
        let ok = matches!(outcome, JobOutcome::DocsWritten { .. });
        d.status = Some(match outcome {
            JobOutcome::DocsWritten {
                requested, written, ..
            } if written < requested => (
                true,
                format!(
                    "{written} of {requested} documents {} (the others no longer existed)",
                    what.done()
                ),
            ),
            JobOutcome::DocsWritten { written, .. } => {
                let noun = if written == 1 {
                    "document"
                } else {
                    "documents"
                };
                (true, format!("{written} {noun} {}", what.done()))
            }
            JobOutcome::Failed(e) => (false, format!("{} failed: {}", what.name(), e.message)),
            _ => (false, format!("{}: cancelled", what.name())),
        });
        if !ok {
            d.failed_actions.push(action);
        }
        // The action's last job: close its editor and read again, unless one failed.
        if d.jobs.iter().any(|j| j.action == action) {
            continue;
        }
        if d.failed_actions.contains(&action) {
            d.failed_actions.retain(|a| *a != action);
            continue;
        }
        if let Some(views) = result.and_then(|q| d.views.get_mut(&q)) {
            views.json.cancel();
        }
        let statements = d.rerun();
        if !statements.is_empty() {
            commands.push(TabCommand::Doc {
                tab,
                command: DocCommand::Rerun {
                    conn: d.conn.clone(),
                    statements,
                },
            });
        }
    }
}

fn running_bar(ui: &mut egui::Ui, q: QueryId, after: &mut Vec<After>) {
    ui.add_space(Spacing::M);
    ui.horizontal(|ui| {
        ui.add_space(Spacing::M);
        ui.spinner();
        ui.label("Running…");
        if ui.button("Cancel").clicked() {
            after.push(After::Cancel(q));
        }
    });
}

/// The column the value panel shows a field under.
fn field_meta(name: &str) -> ColumnMeta {
    ColumnMeta::new(name, "field", ColumnKind::Text, DisplayHint::Json)
}

fn result_ui(
    ui: &mut egui::Ui,
    d: &mut DocTab,
    cx: &mut DocCx<'_>,
    shown: usize,
    after: &mut Vec<After>,
) {
    let p = theme::palette(ui.ctx());
    let (engine, show_value_panel) = (cx.engine, cx.show_value_panel);
    let Some(&q) = d.results.get(shown) else {
        return;
    };
    let Some(result) = engine.doc_result(q) else {
        crate::tabs::hint(ui, "Result closed");
        return;
    };
    let tabular = result.read().tabular;
    if tabular {
        rows_ui(ui, d, cx, shown, after);
        return;
    }
    // The guard lives for this frame's drawing; engine calls are deferred (`after`).
    let r = result.read();
    let view = d.view_of(r.nested_reply);
    let views = d.views.entry(q).or_default();
    match &r.status {
        QueryStatus::Failed(e) => {
            let at = d.error_at.get(&shown).copied().flatten();
            failed_ui(ui, e, at, &r.text, r.elapsed, cx, after);
            return;
        }
        QueryStatus::Cancelled if r.skipped => {
            crate::tabs::hint(ui, "Not run: an earlier statement failed");
            return;
        }
        QueryStatus::Cancelled if r.is_empty() => {
            crate::tabs::hint(ui, "Cancelled before the first document");
            return;
        }
        QueryStatus::Running if r.is_empty() => {
            running_bar(ui, q, after);
            return;
        }
        _ => {}
    }
    // The session may have become read-only since the statement ran.
    let locked = engine
        .transaction(&engine.session(cx.conn, Some(cx.tab)))
        .is_some_and(|tx| tx.read_only);
    let read_only = r
        .read_only
        .as_deref()
        .or(locked.then_some("The session is read-only"));
    // The status bar: counts, fetch, the reason the documents are read-only.
    let more = r.status == QueryStatus::Ready { more: true };
    egui::Panel::bottom(egui::Id::new(("doc_status", q.0)))
        .exact_size(Spacing::STATUS)
        .frame(sqlr_ui::result_bar_frame(ui.ctx()))
        .show(ui, |ui| {
            ui.horizontal_centered(|ui| {
                let n = r.len();
                let noun = if n == 1 { "document" } else { "documents" };
                match &r.written {
                    Some(what) => ui.label(what),
                    None => ui.label(format!("{n} {noun}")),
                };
                if more {
                    ui.label(RichText::new("more available").color(p.text_muted));
                    if ui.button("Fetch more").clicked() {
                        after.push(After::FetchMore(q));
                    }
                    if ui.button("Fetch all").clicked() {
                        after.push(After::FetchAll(q));
                    }
                }
                if r.status == QueryStatus::Running {
                    ui.spinner();
                    if ui.button("Cancel").clicked() {
                        after.push(After::Cancel(q));
                    }
                }
                ui.label(
                    RichText::new(sqlr_core::format_duration(r.elapsed.as_millis() as u64))
                        .color(p.text_muted),
                );
                if r.cut_short {
                    ui.label(RichText::new("Stopped early").color(p.text_muted))
                        .on_hover_text(
                            "Another statement ran on this connection, or it closed: run this \
                             one again to read the other documents",
                        );
                }
                if r.written.is_some() {
                    // The counts say it all.
                } else if let Some(reason) = read_only {
                    ui.label(RichText::new(format!("Read-only: {reason}")).color(p.text_muted));
                } else if ui.button("Insert document").clicked() {
                    open_insert(views, Vec::new(), &mut d.view, &mut d.status);
                }
            });
        });
    if let Some(e) = &r.fetch_error {
        ui.horizontal_wrapped(|ui| {
            ui.add_space(Spacing::M);
            theme::icons::paint(ui, theme::icons::FAILED, p.error);
            let text = format!("The other documents could not be read: {}", e.message);
            ui.label(RichText::new(text).color(p.error));
        });
    }
    let editable = read_only.is_none();
    let es = d.language == QueryLanguage::EsConsole;
    let action = match view {
        DocView::Table | DocView::Tree if r.is_empty() => {
            crate::tabs::hint(ui, "No documents");
            None
        }
        DocView::Table => {
            if show_value_panel {
                egui::Panel::right(egui::Id::new(("doc_value", q.0)))
                    .resizable(true)
                    .default_size(260.0)
                    .show(ui, |ui| {
                        let selected = views.table.grid.selected;
                        let rows = views.table.rows(&r.chunks, r.page_size);
                        let cell = selected.and_then(|(row, col)| {
                            Some((rows.columns().get(col)?, rows.cell(row, col)?))
                        });
                        value_panel(ui, cell);
                    });
            }
            doc_table(ui, &mut views.table, &r.chunks, r.page_size, more, editable)
        }
        DocView::Tree => {
            if show_value_panel {
                egui::Panel::right(egui::Id::new(("doc_field", q.0)))
                    .resizable(true)
                    .default_size(260.0)
                    .show(ui, |ui| match views.tree.selected_field() {
                        Some((path, value)) => {
                            let text = value.to_relaxed_json_pretty();
                            value_panel(ui, Some((&field_meta(&path), Cell::Text(&text))));
                        }
                        None => value_panel(ui, None),
                    });
            }
            doc_tree(ui, &mut views.tree, &r.chunks, editable)
        }
        DocView::Json => {
            let i = views.selected.min(r.len().saturating_sub(1));
            let was_editing = views.json.editing();
            let action = match r.doc(i) {
                Some(doc) => {
                    let can_edit = editable && doc.get("_id").is_some();
                    json_view(ui, &mut views.json, (i, r.len()), &doc, can_edit)
                }
                None if views.json.editing() => json_view(
                    ui,
                    &mut views.json,
                    (0, 0),
                    &DocValue::Document(Vec::new()),
                    editable,
                ),
                None => {
                    crate::tabs::hint(ui, "No documents");
                    None
                }
            };
            if was_editing && !views.json.editing() {
                forget_failure(&mut d.status);
            }
            action
        }
    };
    let Some(action) = action else {
        return;
    };
    match action {
        DocAction::Select(i) => {
            views.selected = i;
            if view != DocView::Tree {
                views.tree.follow(i);
            }
        }
        DocAction::LoadMore => {
            if more {
                after.push(After::FetchMore(q));
            }
        }
        DocAction::ShowValue => after.push(After::ShowValue(q)),
        DocAction::CopyTooLarge => d.status = Some((false, copy_too_large())),
        DocAction::Edit(i) => {
            if views.json.changed() {
                d.status = Some((false, finish_edit_first()));
                d.view = DocView::Json;
                return;
            }
            views.selected = i;
            if let Some(doc) = r.doc(i) {
                match identity(&r, &doc, es) {
                    Ok(_) => {
                        views.json.begin_edit(i, &doc);
                        d.view = DocView::Json;
                    }
                    Err(why) => d.status = Some((false, format!("Document {}: {why}", i + 1))),
                }
            }
        }
        DocAction::CopyJson(i) => {
            if let Some(doc) = r.doc(i) {
                ui.ctx().copy_text(doc.to_relaxed_json_pretty());
            }
        }
        DocAction::Save(i, doc) => match r.doc(i).map(|old| (identity(&r, &old, es), old)) {
            Some((Ok((target, id)), old)) => {
                d.begin_action(Some(q));
                after.push(After::Command(DocCommand::Save {
                    conn: d.conn.clone(),
                    target,
                    id: Some(id),
                    read: Some(old),
                    doc,
                }));
            }
            Some((Err(why), _)) => d.status = Some((false, format!("Not saved: {why}"))),
            None => d.status = Some((false, "Not saved: the document is gone".into())),
        },
        DocAction::Insert(doc) => {
            if let Some(target) = r.target.clone() {
                d.begin_action(Some(q));
                after.push(After::Command(DocCommand::Save {
                    conn: d.conn.clone(),
                    target,
                    id: None,
                    read: None,
                    doc,
                }));
            }
        }
        DocAction::Duplicate(i) => {
            if let Some(DocValue::Document(mut fields)) = r.doc(i) {
                fields.retain(|(k, _)| k != "_id");
                open_insert(views, fields, &mut d.view, &mut d.status);
            }
        }
        DocAction::Delete(docs) => {
            // Identities first: the confirmation counts what will be deleted.
            let mut groups: DeleteGroups = Vec::new();
            let mut skipped = 0;
            for i in docs {
                match r.doc(i).map(|doc| identity(&r, &doc, es)) {
                    Some(Ok((target, id))) => match groups.iter_mut().find(|(t, _)| *t == target) {
                        Some((_, ids)) => ids.push(id),
                        None => groups.push((target, vec![id])),
                    },
                    _ => skipped += 1,
                }
            }
            let n: usize = groups.iter().map(|(_, ids)| ids.len()).sum();
            if skipped > 0 {
                d.status = Some((
                    false,
                    if skipped == 1 {
                        "1 document without `_id` is read-only".to_string()
                    } else {
                        format!("{skipped} documents without `_id` are read-only")
                    },
                ));
            }
            if n > 0 {
                d.delete = Some((groups, n));
            }
        }
    }
}

/// Opens the JSON view on a new document of `fields`, unless it holds unsaved changes.
fn open_insert(
    views: &mut Views,
    fields: Vec<(String, DocValue)>,
    view: &mut DocView,
    status: &mut Option<(bool, String)>,
) {
    if views.json.changed() {
        *status = Some((false, finish_edit_first()));
    } else {
        views.json.begin_insert(&DocValue::Document(fields));
    }
    *view = DocView::Json;
}

/// Drops the message of a failure, which goes with the edit it was about.
fn forget_failure(status: &mut Option<(bool, String)>) {
    if matches!(status, Some((false, _))) {
        *status = None;
    }
}

fn finish_edit_first() -> String {
    "This document has unsaved changes: save or cancel them first".to_string()
}

/// A failed statement, as in a SQL tab.
fn failed_ui(
    ui: &mut egui::Ui,
    error: &DriverError,
    at: Option<(usize, usize)>,
    text: &str,
    elapsed: std::time::Duration,
    cx: &mut DocCx<'_>,
    after: &mut Vec<After>,
) {
    let conn = cx.conn.to_string();
    let failure = Failure {
        error,
        at,
        conn: Some(&conn),
        link: cx.link,
        database: cx.database,
        text,
        elapsed_ms: elapsed.as_millis() as u64,
    };
    if failure_ui(ui, &failure, cx.connections, cx.include_sql, cx.commands)
        && let Some((line, column)) = at
    {
        after.push(After::GoTo(line, column));
    }
}

fn copy_too_large() -> String {
    format!(
        "Select fewer cells to copy (at most {}), or export the data to a file",
        sqlr_ui::MAX_COPY_CELLS
    )
}

/// A tabular result (`distinct`, ES|QL, SQL): the ordinary grid.
fn rows_ui(
    ui: &mut egui::Ui,
    d: &mut DocTab,
    cx: &mut DocCx<'_>,
    shown: usize,
    after: &mut Vec<After>,
) {
    let p = theme::palette(ui.ctx());
    let Some(&q) = d.results.get(shown) else {
        return;
    };
    let Some(result) = cx.engine.result(q) else {
        crate::tabs::hint(ui, "Result closed");
        return;
    };
    let r = result.read();
    if let QueryStatus::Failed(e) = &r.status {
        let at = d.error_at.get(&shown).copied().flatten();
        failed_ui(ui, e, at, &r.sql, r.elapsed, cx, after);
        return;
    }
    if r.status == QueryStatus::Running && r.rows.row_count() == 0 {
        running_bar(ui, q, after);
        return;
    }
    let more = r.status == QueryStatus::Ready { more: true };
    egui::Panel::bottom(egui::Id::new(("doc_rows_status", q.0)))
        .exact_size(Spacing::STATUS)
        .frame(sqlr_ui::result_bar_frame(ui.ctx()))
        .show(ui, |ui| {
            ui.horizontal_centered(|ui| {
                ui.label(sqlr_core::counted(r.rows.row_count(), "row"));
                if more {
                    ui.label(RichText::new("more available").color(p.text_muted));
                    if ui.button("Fetch more").clicked() {
                        after.push(After::RowsMore(q));
                    }
                }
                if r.status == QueryStatus::Running {
                    ui.spinner();
                    if ui.button("Cancel").clicked() {
                        after.push(After::Cancel(q));
                    }
                }
                ui.label(
                    RichText::new(sqlr_core::format_duration(r.elapsed.as_millis() as u64))
                        .color(p.text_muted),
                );
            });
        });
    let views = d.views.entry(q).or_default();
    views.grid.fixed_rows = true;
    let out = data_grid(
        ui,
        &mut views.grid,
        &GridInput {
            rows: &r.rows,
            more_available: more,
            incomplete: false,
            dialect: None,
            table: None,
            table_info: None,
        },
    );
    let copy = |a: &GridAction| matches!(a, GridAction::Copy(_));
    if views.grid.take_actions().iter().any(copy) {
        d.status = Some((false, copy_too_large()));
    }
    if out.need_more && more {
        after.push(After::RowsMore(q));
    }
}

/// "Delete N documents?": confirmed deletes go to the app, grouped by their target, as one
/// action (one re-read).
fn delete_confirm(ui: &mut egui::Ui, d: &mut DocTab, tab: u64, commands: &mut Vec<TabCommand>) {
    let Some((groups, n)) = &d.delete else {
        return;
    };
    let n = *n;
    let from = match groups.as_slice() {
        [(target, _)] => format!(" of {}", target.collection),
        _ => String::new(),
    };
    let noun = if n == 1 { "document" } else { "documents" };
    let spec = crate::confirm::ConfirmSpec::new(
        egui::Id::new(("doc_delete", tab)),
        sqlr_ui::theme::icons::DELETE,
        if n == 1 {
            "Delete document"
        } else {
            "Delete documents"
        },
        "Delete",
    );
    let answer = crate::confirm::confirm_modal(
        ui.ctx(),
        spec,
        |ui| {
            ui.label(format!("Delete {n} {noun}{from}?"));
        },
        |_| {},
    );
    let Some(yes) = answer else {
        return;
    };
    let Some((groups, _)) = d.delete.take() else {
        return;
    };
    if yes {
        d.begin_action(None);
        commands.push(TabCommand::Doc {
            tab,
            command: DocCommand::Delete {
                conn: d.conn.clone(),
                groups,
            },
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn result(target: &str) -> DocResult {
        let mut r = DocResult::new(String::new(), 10, QueryStatus::Ready { more: false });
        r.target = Some(DocTarget {
            database: Some("app".into()),
            collection: target.into(),
        });
        r
    }

    #[test]
    fn identity_uses_index_only_on_elasticsearch() {
        let doc = DocValue::Document(vec![
            ("_id".into(), DocValue::Int32(1)),
            ("_index".into(), DocValue::String("other".into())),
        ]);
        let r = result("users");
        let (mongo, _) = identity(&r, &doc, false).unwrap();
        assert_eq!(
            mongo.collection, "users",
            "a Mongo field named _index is data"
        );
        let (es, id) = identity(&r, &doc, true).unwrap();
        assert_eq!((es.collection.as_str(), id), ("other", DocValue::Int32(1)));
        let no_id = DocValue::Document(vec![("a".into(), DocValue::Int32(1))]);
        assert_eq!(
            identity(&r, &no_id, false).unwrap_err().to_string(),
            "the document has no `_id`: it is read-only"
        );
    }
}
