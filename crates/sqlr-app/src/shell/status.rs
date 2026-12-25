//! The bottom status bar: the tab's connection state, its transaction or commit mode, row
//! count and timing, the "Fetch: N" selector and "Fetch all", a running export or copy with
//! its Cancel, a warning while history and snippets are kept in memory only, and the
//! caret's line and column.

use std::time::Duration;

use egui::{Button, ComboBox, DragValue, RichText, Sense};
use sqlr_engine::{Engine, QueryId, QueryStatus, SessionStatus};
use sqlr_store::PAGE_SIZES;
use sqlr_ui::status_segment;
use sqlr_ui::theme::{self, Palette, Spacing, icons};

use crate::transaction::TxLine;

const PRESETS: [usize; 5] = [100, 200, 500, 1000, 5000];
/// Appended to a result whose stream ended before its last row, so its row count is not
/// mistaken for the query's total; "Run again" next to it says why and reads the rest.
const CUT_SHORT: &str = " · stopped early";

/// What the status bar shows of one result, copied out of the result lock.
#[derive(Clone, Debug, PartialEq)]
pub struct ResultInfo {
    pub status: QueryStatus,
    pub rows: usize,
    pub affected: Option<u64>,
    pub elapsed: Duration,
    pub cut_short: bool,
    pub capped: bool,
}

impl ResultInfo {
    /// Reads the result and releases its lock before returning.
    pub fn read(engine: &Engine, q: QueryId) -> Option<Self> {
        let running = engine.running_for(q);
        let result = engine.result(q)?;
        let r = result.read();
        Some(Self {
            status: r.status.clone(),
            rows: r.rows.row_count(),
            affected: r.affected,
            elapsed: running.unwrap_or(r.elapsed),
            cut_short: r.cut_short,
            capped: r.capped,
        })
    }

    pub fn more_available(&self) -> bool {
        self.status == QueryStatus::Ready { more: true }
    }

    /// The status bar's two segments: what came back, and the time (or the run's state).
    pub fn parts(&self) -> (String, String) {
        let took = sqlr_core::format_duration(self.elapsed.as_millis() as u64);
        match (&self.status, self.affected) {
            (QueryStatus::Failed(_), _) => ("Failed".into(), took),
            (QueryStatus::Running, _) => {
                let since = running_since(self.elapsed);
                (
                    sqlr_core::counted(self.rows, "row"),
                    format!("running…{since}"),
                )
            }
            (QueryStatus::Cancelled, _) => {
                (sqlr_core::counted(self.rows, "row"), "cancelled".into())
            }
            (QueryStatus::Ready { .. }, Some(_)) => ("Done".into(), took),
            (QueryStatus::Ready { more }, None) => {
                let more = if *more {
                    " (more available)"
                } else if self.capped {
                    " (row limit reached)"
                } else {
                    ""
                };
                let cut = if self.cut_short { CUT_SHORT } else { "" };
                (
                    format!("{}{more}", sqlr_core::counted(self.rows, "row")),
                    format!("{took}{cut}"),
                )
            }
        }
    }
}

/// How long something has been running, after " ": nothing in the first second, then whole
/// seconds, so that the text does not flicker.
pub(crate) fn running_since(elapsed: Duration) -> String {
    match elapsed.as_secs() {
        0 => String::new(),
        s @ 1..60 => format!(" {s} s"),
        s => format!(" {} m {:02} s", s / 60, s % 60),
    }
}

/// The active tab's connection, for the status bar's state dot.
#[derive(Clone, Debug, PartialEq)]
pub struct ConnInfo {
    pub name: String,
    /// The driver's name.
    pub driver: String,
    /// `None` when the connection has no session.
    pub status: Option<SessionStatus>,
}

impl ConnInfo {
    fn state(&self, p: &Palette) -> (egui::Color32, &'static str) {
        match &self.status {
            Some(SessionStatus::Connected(_)) => (p.success, "Connected"),
            Some(SessionStatus::Connecting) => (p.warning, "Connecting…"),
            Some(SessionStatus::Failed(_)) => (p.error, "Connection failed"),
            Some(SessionStatus::Disconnected) | None => (p.text_disabled, "Offline"),
        }
    }
}

/// What the status bar shows this frame.
#[derive(Default)]
pub struct StatusView<'a> {
    pub conn: Option<ConnInfo>,
    /// The active tab's open transaction.
    pub transaction: Option<TxLine>,
    /// The active editor's caret, 1-based line and column.
    pub caret: Option<(usize, usize)>,
    /// The active tab's page size; `None` without a tab.
    pub page_size: Option<usize>,
    pub info: Option<&'a ResultInfo>,
    pub selection: Option<&'a str>,
    /// Why history and snippets will not be saved, while that holds.
    pub storage_warning: Option<&'a str>,
    /// A running export or copy: its progress line.
    pub job: Option<&'a str>,
    /// How many operations are running.
    pub operations: usize,
    /// The MCP server's state, including when it is disabled.
    pub mcp: Option<McpView>,
    /// Whether the terminal panel is open.
    pub terminal_open: bool,
}

/// What the status bar shows of the MCP server.
#[derive(Clone, Debug, PartialEq)]
pub struct McpView {
    pub enabled: bool,
    pub running: bool,
    /// It is on but could not start; `detail` says why.
    pub failed: bool,
    pub sessions: usize,
    pub detail: String,
}

#[derive(Clone, Debug, PartialEq)]
pub enum StatusAction {
    SetPageSize(usize),
    FetchAll,
    /// Run the statement of a Result that stopped early again.
    RunAgain,
    /// Cancel the running job.
    CancelJob,
    OpenAgents,
    ToggleMcp,
    /// Start the MCP server that could not start again.
    RetryMcp,
    /// Open the command palette.
    OpenCommands,
    ToggleTerminal,
    /// Show or hide the Operations panel.
    ToggleOperations,
}

#[derive(Default)]
pub struct StatusBarState {
    /// The value being edited in the "Custom…" popup, while it is open.
    custom: Option<usize>,
    /// Its field has had the keyboard.
    custom_focused: bool,
}

impl StatusBarState {
    /// Opens the "Custom…" popup on `size`.
    fn ask_custom(&mut self, size: usize) {
        self.custom = Some(size);
        self.custom_focused = false;
    }
}

/// The widest a text segment of the left group grows before its ellipsis.
const SEGMENT_MAX: f32 = 260.0;

/// Room for the page size's combo, and for "Load all rows" or "Run again" after it.
const FETCH_WIDTH: f32 = 140.0;
const AGAIN_WIDTH: f32 = 105.0;

/// The least of the connection's name worth showing.
const NAME_MIN: f32 = 70.0;

/// Room for a job's line and its Cancel, more important than the paging buttons.
const JOB_WIDTH: f32 = 260.0;
const CANCEL_WIDTH: f32 = 90.0;

/// Room for "Operations (12)" and its spinner.
const OPERATIONS_WIDTH: f32 = 130.0;

/// Room for a control of about `width` points: a control that does not fit is left out
/// rather than drawn past the bar's right group.
fn fits(ui: &egui::Ui, width: f32) -> bool {
    ui.available_width() >= width
}

/// A text segment cut with an ellipsis at [`SEGMENT_MAX`] or the room left after
/// `reserve` points.
fn segment_leaving(ui: &mut egui::Ui, text: &str, color: Option<egui::Color32>, reserve: f32) {
    let width = (ui.available_width() - reserve).min(SEGMENT_MAX);
    if width < 24.0 {
        return;
    }
    ui.scope(|ui| {
        ui.set_max_width(width);
        status_segment(ui, text, color);
    });
}

/// How wide a segment would like to be.
fn natural_width(ui: &egui::Ui, text: &str) -> f32 {
    let text = egui::WidgetText::from(text).into_galley(
        ui,
        Some(egui::TextWrapMode::Extend),
        f32::INFINITY,
        egui::TextStyle::Body,
    );
    text.size().x.min(SEGMENT_MAX)
}

/// The connection, transaction, result, fetch and job segments, in priority order: each
/// one is shown only while there is room left for it. Returns where the group would end with
/// its page size control, so the right group can give up its room for it.
fn left_group(
    ui: &mut egui::Ui,
    state: &mut StatusBarState,
    view: &StatusView<'_>,
    palette: &Palette,
    action: &mut Option<StatusAction>,
) -> f32 {
    // Priority: the state word, the row count, the transaction line, then the connection's
    // name. The earlier segments leave room for the more important later ones.
    let reserve = if view.info.is_some() { 230.0 } else { 0.0 };
    // Paging only means something for a result that returned rows.
    let rows_result = view
        .info
        .is_some_and(|i| i.affected.is_none() && !matches!(i.status, QueryStatus::Failed(_)));
    let again = rows_result && view.info.is_some_and(|i| i.more_available() || i.cut_short);
    let paging = match (view.page_size, rows_result) {
        (Some(_), true) => FETCH_WIDTH + if again { AGAIN_WIDTH } else { 0.0 },
        _ => 0.0,
    };
    // The connection's name, which the toolbar has too, gives way to everything else: what
    // comes after it took so much room in the last frame.
    let rest_id = ui.id().with("status_after_name");
    let name_reserve = ui
        .data(|d| d.get_temp::<f32>(rest_id))
        .unwrap_or(reserve + paging);
    let segment = |ui: &mut egui::Ui, text: &str, color| segment_leaving(ui, text, color, 0.0);
    let squeezed = |ui: &mut egui::Ui, text: &str, color| segment_leaving(ui, text, color, reserve);
    if let Some(conn) = &view.conn {
        let (color, word) = conn.state(palette);
        let (rect, dot) = ui.allocate_exact_size(egui::vec2(12.0, 12.0), Sense::hover());
        ui.painter().circle_filled(rect.center(), 4.0, color);
        dot.on_hover_text(format!("{}: {word}", conn.name));
        segment(ui, word, Some(palette.text));
        // A few letters of it would say nothing.
        if fits(ui, name_reserve + NAME_MIN) {
            segment_leaving(
                ui,
                &format!("· {} · {}", conn.name, conn.driver),
                None,
                name_reserve,
            );
        }
    }
    let after_name = ui.cursor().left();
    // What the transaction line lost to the name in this frame is asked for in the next.
    let mut cut = 0.0;
    if let Some(tx) = &view.transaction {
        cut = natural_width(ui, &tx.text);
    }
    if let Some(tx) = &view.transaction
        && fits(ui, 60.0 + reserve)
    {
        let color = if tx.failed {
            palette.error
        } else {
            palette.warning
        };
        ui.separator();
        let start = ui.cursor().left();
        squeezed(ui, &tx.text, Some(color));
        cut = (start + cut - ui.min_rect().right()).max(0.0);
    }
    if let Some(info) = view.info
        && fits(ui, 120.0)
    {
        let (rows, time) = info.parts();
        ui.separator();
        icons::paint(ui, icons::ROWS, palette.text_muted);
        segment(ui, &rows, Some(palette.text));
        if fits(ui, 60.0) {
            icons::paint(ui, icons::TIMER, palette.text_muted);
            segment(ui, &time, Some(palette.text));
        }
    }
    if let Some(selection) = view.selection
        && fits(ui, 120.0)
    {
        ui.separator();
        segment(ui, selection, Some(palette.text));
    }
    // Where the group ends with its paging controls, drawn or not.
    let wanted = ui.cursor().left() + paging;
    let job_width = if view.job.is_some() { JOB_WIDTH } else { 0.0 };
    if let Some(page_size) = view.page_size.filter(|_| rows_result)
        && fits(ui, FETCH_WIDTH + job_width)
    {
        ui.separator();
        ComboBox::from_id_salt("fetch_page_size")
            .selected_text(format!("Fetch {page_size} rows"))
            .show_ui(ui, |ui| {
                for n in PRESETS {
                    if ui.selectable_label(page_size == n, n.to_string()).clicked() {
                        *action = Some(StatusAction::SetPageSize(n));
                    }
                }
                let custom = !PRESETS.contains(&page_size);
                if ui.selectable_label(custom, "Custom…").clicked() {
                    state.ask_custom(page_size);
                }
            })
            .response
            .on_hover_text(
                "Rows loaded at a time; scrolling to the end loads the next page. \
                 Sorting and filtering re-run the query on the server.",
            );
        if view.info.is_some_and(ResultInfo::more_available) && fits(ui, AGAIN_WIDTH + job_width) {
            let all = ui
                .button("Load all rows")
                .on_hover_text(format!("Only the first {page_size} rows are loaded so far"));
            if all.clicked() {
                *action = Some(StatusAction::FetchAll);
            }
        }
        if view.info.is_some_and(|i| i.cut_short)
            && fits(ui, AGAIN_WIDTH + job_width)
            && ui
                .button("Run again")
                .on_hover_text(
                    "Another statement ran on this connection, so the remaining rows can no \
                     longer be read. Run the query again to load them.",
                )
                .clicked()
        {
            *action = Some(StatusAction::RunAgain);
        }
    }
    ui.data_mut(|d| d.insert_temp(rest_id, wanted + cut + job_width - after_name));
    if let Some(job) = view.job
        && fits(ui, 140.0)
    {
        ui.separator();
        ui.spinner();
        segment_leaving(ui, job, None, CANCEL_WIDTH);
        if fits(ui, 70.0) && ui.button("Cancel job").clicked() {
            *action = Some(StatusAction::CancelJob);
        }
    }
    wanted
}

pub fn status_bar(
    ui: &mut egui::Ui,
    state: &mut StatusBarState,
    view: &StatusView<'_>,
) -> Option<StatusAction> {
    let mut action = None;
    let palette = theme::palette(ui.ctx());
    // How wide the left group was in the last frame.
    let left_id = ui.id().with("status_left_width");
    // The right group first, so the left one gets what is left and never runs under it.
    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
        ui.spacing_mut().item_spacing.x = Spacing::S;
        // The palette's shortcut, in view so it is learned; the first to go in a narrow window.
        if let Some(keys) = sqlr_ui::keymap::shortcut(ui.ctx(), sqlr_core::ActionId::Commands)
            .filter(|_| fits(ui, 900.0))
        {
            let response = ui
                .add(
                    Button::new(
                        RichText::new(format!("{keys}  Commands"))
                            .small()
                            .color(palette.text_muted),
                    )
                    .frame(false),
                )
                .on_hover_text("Open the command palette");
            if response.clicked() {
                action = Some(StatusAction::OpenCommands);
            }
            ui.separator();
        }
        if let Some(mcp) = view.mcp.as_ref().filter(|_| fits(ui, 90.0)) {
            let color = if mcp.enabled && mcp.failed {
                palette.error
            } else if mcp.enabled && mcp.running {
                palette.success
            } else {
                palette.text_disabled
            };
            let response = ui
                .add(
                    Button::new(if mcp.enabled && mcp.failed {
                        RichText::new("MCP off").small().color(palette.error)
                    } else {
                        RichText::new(format!("MCP {}", mcp.sessions)).small()
                    })
                        .frame(false),
                )
                .on_hover_text(&mcp.detail);
            if response.clicked() {
                action = Some(StatusAction::OpenAgents);
            }
            // Allocate the dot's own hit area so its paint stays inside its segment.
            let (rect, toggle) = ui.allocate_exact_size(egui::vec2(16.0, 20.0), Sense::click());
            ui.painter().circle_filled(rect.center(), 3.0, color);
            toggle.widget_info(|| {
                egui::WidgetInfo::labeled(
                    egui::WidgetType::Button,
                    true,
                    if mcp.enabled && mcp.failed {
                        "Retry agent access (MCP)"
                    } else {
                        "Toggle agent access (MCP)"
                    },
                )
            });
            let detail = if mcp.enabled && mcp.failed {
                "The server for AI assistants could not start. Click to try again; turn it off in Settings → Agents."
            } else if mcp.enabled {
                "AI assistants on this computer can query the connections you chose. Click to turn it off."
            } else {
                "Let AI assistants on this computer query the connections you choose. Click to turn it on."
            };
            if toggle.on_hover_text(detail).clicked() {
                action = Some(if mcp.enabled && mcp.failed {
                    StatusAction::RetryMcp
                } else {
                    StatusAction::ToggleMcp
                });
            }
            ui.separator();
        }
        // Right to left: the label, then its icon before it.
        let color = if view.terminal_open {
            palette.text
        } else {
            palette.text_muted
        };
        let compact = ui.max_rect().width() < 700.0;
        let terminal = if compact {
            let response = ui.add(
                Button::new(RichText::new(icons::TERMINAL)
                    .font(sqlr_ui::theme::fonts::icons(ui.ctx(), icons::SIZE))
                    .color(color))
                    .frame(false)
                    .selected(view.terminal_open),
            );
            response.widget_info(|| {
                egui::WidgetInfo::labeled(egui::WidgetType::Button, true, "Terminal")
            });
            response
        } else {
            let response = ui.add(
                Button::new(RichText::new("Terminal").small().color(color))
                    .frame(false)
                    .selected(view.terminal_open),
            );
            icons::paint(ui, icons::TERMINAL, color);
            response
        };
        let terminal = terminal.on_hover_text(
            match sqlr_ui::keymap::shortcut(ui.ctx(), sqlr_core::ActionId::ToggleTerminal) {
                Some(keys) => format!("Show or hide the terminal ({keys})"),
                None => "Show or hide the terminal".to_string(),
            },
        );
        if terminal.clicked() {
            action = Some(StatusAction::ToggleTerminal);
        }
        // The editor's segments, only while an editor is in front and where the left group
        // does not need their room.
        let mut left = ui.data(|d| d.get_temp::<f32>(left_id)).unwrap_or(0.0);
        if view.operations > 0 {
            left += OPERATIONS_WIDTH;
        }
        if let Some((line, col)) = view.caret {
            if fits(ui, left + 190.0) {
                ui.separator();
                status_segment(ui, "UTF-8", None);
            }
            if fits(ui, left + 110.0) {
                ui.separator();
                status_segment(ui, &format!("Ln {line}, Col {col}"), None);
            }
        }
        // At the end of the group: it comes and goes, and must not move the others.
        if view.operations > 0 {
            ui.separator();
            let label = RichText::new(format!("Operations ({})", view.operations)).small();
            if ui
                .add(Button::new(label).frame(false))
                .on_hover_text("Show or hide what is running")
                .clicked()
            {
                action = Some(StatusAction::ToggleOperations);
            }
            ui.add(egui::Spinner::new().size(12.0));
        }
        if let Some(reason) = view.storage_warning {
            ui.separator();
            ui.label(RichText::new("Not saved").color(palette.warning))
                .on_hover_text(reason);
            icons::paint(ui, icons::WARNING, palette.warning);
        }
        ui.separator();
        ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
            ui.spacing_mut().item_spacing.x = Spacing::S;
            let start = ui.cursor().left();
            let wanted = left_group(ui, state, view, &palette, &mut action);
            let width = ui.min_rect().right().max(wanted) - start;
            ui.data_mut(|d| d.insert_temp(left_id, width));
        });
    });
    if let Some(value) = &mut state.custom {
        let response = theme::Dialog::new("custom_fetch_size", icons::ROWS, "Custom fetch size")
            .subtitle("Choose how many rows to load in each result page")
            .width(420.0)
            .show(ui.ctx(), |d| {
                d.body(|ui| {
                    ui.horizontal(|ui| {
                        let label = ui.label("Rows per fetch");
                        let field = ui
                            .add(DragValue::new(value).range(PAGE_SIZES))
                            .labelled_by(label.id);
                        if !std::mem::replace(&mut state.custom_focused, true) {
                            field.request_focus();
                            // The first digit typed replaces the size in use.
                            let digits = value.to_string().len();
                            sqlr_ui::select_all(ui.ctx(), field.id, digits);
                        }
                    });
                });
                d.footer(|f| {
                    let apply = f.primary("Apply", None);
                    f.cancel();
                    apply
                })
            });
        if response.inner {
            action = Some(StatusAction::SetPageSize(*value)).or(action);
            state.custom = None;
        } else if response.closed {
            state.custom = None;
        }
    }
    action
}

#[cfg(test)]
mod tests {
    use super::*;
    use sqlr_core::{DriverError, ErrorKind};

    impl ResultInfo {
        fn summary(&self) -> String {
            let (rows, time) = self.parts();
            format!("{rows} · {time}")
        }
    }

    fn info(status: QueryStatus, rows: usize, affected: Option<u64>) -> ResultInfo {
        ResultInfo {
            status,
            rows,
            affected,
            elapsed: Duration::from_millis(42),
            cut_short: false,
            capped: false,
        }
    }

    #[test]
    fn summary_per_status() {
        let ready = |more| QueryStatus::Ready { more };
        assert_eq!(
            info(ready(true), 500, None).summary(),
            "500 rows (more available) · 42 ms"
        );
        assert_eq!(
            info(ready(false), 1200, None).summary(),
            "1200 rows · 42 ms"
        );
        assert_eq!(info(ready(false), 0, Some(3)).summary(), "Done · 42 ms");
        assert_eq!(
            info(QueryStatus::Running, 700, None).summary(),
            "700 rows · running…"
        );
        let long = ResultInfo {
            elapsed: Duration::from_millis(75_900),
            ..info(QueryStatus::Running, 700, None)
        };
        assert_eq!(long.summary(), "700 rows · running… 1 m 15 s");
        let failed = QueryStatus::Failed(DriverError::new(ErrorKind::Syntax, "x"));
        assert_eq!(info(failed, 0, None).summary(), "Failed · 42 ms");
        assert!(info(ready(true), 1, None).more_available());
        assert!(!info(QueryStatus::Running, 1, None).more_available());
    }

    /// The left group never runs under the right one, whatever it has to say.
    #[test]
    fn the_paging_buttons_stop_before_the_terminal() {
        use egui_kittest::kittest::Queryable;
        for width in (600..1500).step_by(50) {
            let result = ResultInfo {
                elapsed: Duration::from_millis(1234),
                ..info(QueryStatus::Ready { more: true }, 200, None)
            };
            let mut state = StatusBarState::default();
            let mut h = egui_kittest::Harness::builder()
                .with_size((width as f32, 40.0))
                .build_ui(|ui| {
                    let view = StatusView {
                        conn: Some(ConnInfo {
                            name: "uxtour@localhost".into(),
                            driver: "PostgreSQL".into(),
                            status: None,
                        }),
                        transaction: Some(TxLine {
                            text: "Transaction: 2 statements · since 20:19".into(),
                            failed: false,
                        }),
                        page_size: Some(200),
                        info: Some(&result),
                        ..StatusView::default()
                    };
                    status_bar(ui, &mut state, &view);
                });
            h.run_steps(4);
            let terminal = h.get_by_label("Terminal").rect().left();
            for label in ["Load all rows", "200 rows (more available)"] {
                if let Some(node) = h.query_by_label(label) {
                    assert!(node.rect().right() <= terminal, "{label} at {width}");
                }
            }
            if width >= 1100 {
                h.get_by_label("Load all rows");
            }
        }
    }

    /// A transaction, a long time, a selection and a result with more rows, all at once in a
    /// window of the usual size: the connection's name is what gives way.
    #[test]
    fn the_connection_name_gives_way_to_the_paging_buttons() {
        use egui_kittest::kittest::Queryable;
        let info = ResultInfo {
            elapsed: Duration::from_millis(701),
            ..info(QueryStatus::Ready { more: true }, 200, None)
        };
        let mut state = StatusBarState::default();
        let mut h = egui_kittest::Harness::builder()
            .with_size((1280.0, 40.0))
            .build_ui(|ui| {
                let view = StatusView {
                    conn: Some(ConnInfo {
                        name: "uxtour rinominata".into(),
                        driver: "PostgreSQL".into(),
                        status: None,
                    }),
                    transaction: Some(TxLine {
                        text: "Transaction: 2 statements · since 09:37".into(),
                        failed: false,
                    }),
                    caret: Some((1, 1)),
                    page_size: Some(200),
                    info: Some(&info),
                    selection: Some("9 cells · Sum 22.5"),
                    mcp: Some(McpView {
                        enabled: true,
                        running: true,
                        failed: false,
                        sessions: 0,
                        detail: String::new(),
                    }),
                    ..StatusView::default()
                };
                status_bar(ui, &mut state, &view);
            });
        for _ in 0..4 {
            h.run_steps(2);
            h.get_by_label("Load all rows");
            h.get_by_label("9 cells · Sum 22.5");
        }
    }

    /// The time a transaction has been open is read in full while there is a name to cut.
    #[test]
    fn the_connection_name_gives_way_to_the_transaction() {
        use egui_kittest::kittest::Queryable;
        let text = "Transaction: 1 statement · since 09:58";
        let info = info(QueryStatus::Ready { more: false }, 1, Some(1));
        let mut state = StatusBarState::default();
        let mut h = egui_kittest::Harness::builder()
            .with_size((1264.0, 26.0))
            .build_ui(|ui| {
                let view = StatusView {
                    conn: Some(ConnInfo {
                        name: "uxtour rinominata".into(),
                        driver: "PostgreSQL".into(),
                        status: None,
                    }),
                    transaction: Some(TxLine {
                        text: text.into(),
                        failed: false,
                    }),
                    caret: Some((1, 58)),
                    info: Some(&info),
                    operations: 1,
                    mcp: Some(McpView {
                        enabled: true,
                        running: true,
                        failed: false,
                        sessions: 0,
                        detail: String::new(),
                    }),
                    ..StatusView::default()
                };
                status_bar(ui, &mut state, &view);
            });
        h.run_steps(6);
        let line = h.get_by_label(text).rect().width();
        let whole = natural_width_of(&h, text);
        assert!(line >= whole - 1.0, "{line} of {whole}");
    }

    fn natural_width_of(h: &egui_kittest::Harness<'_>, text: &str) -> f32 {
        let font = egui::TextStyle::Body.resolve(&h.ctx.global_style());
        h.ctx.fonts_mut(|f| {
            f.layout_no_wrap(text.into(), font, egui::Color32::WHITE)
                .size()
                .x
        })
    }

    /// What runs can be cancelled from the bar, whatever else there is to say.
    #[test]
    fn a_running_job_comes_before_the_paging_buttons() {
        use egui_kittest::kittest::Queryable;
        for width in [1000.0, 1280.0, 1600.0] {
            let info = info(QueryStatus::Ready { more: true }, 200, None);
            let mut state = StatusBarState::default();
            let mut h = egui_kittest::Harness::builder()
                .with_size((width, 40.0))
                .build_ui(|ui| {
                    let view = StatusView {
                        conn: Some(ConnInfo {
                            name: "uxtour".into(),
                            driver: "PostgreSQL".into(),
                            status: None,
                        }),
                        transaction: Some(TxLine {
                            text: "Transaction: 1 statement · since 09:40".into(),
                            failed: false,
                        }),
                        page_size: Some(200),
                        info: Some(&info),
                        selection: (width > 1100.0).then_some("9 cells · Sum 22.5"),
                        job: Some("Exporting grande.csv: 1,200,000 rows"),
                        operations: 1,
                        ..StatusView::default()
                    };
                    status_bar(ui, &mut state, &view);
                });
            h.run_steps(6);
            h.get_by_label("Cancel job");
        }
    }

    #[test]
    fn a_custom_page_size_is_typed_at_once() {
        use egui_kittest::kittest::Queryable;
        let mut state = StatusBarState::default();
        state.ask_custom(200);
        let mut h = egui_kittest::Harness::builder()
            .with_size(egui::vec2(1000.0, 600.0))
            .build_ui_state(
                |ui, action: &mut Option<StatusAction>| {
                    let view = StatusView::default();
                    *action = status_bar(ui, &mut state, &view).or(action.take());
                },
                None,
            );
        h.run_steps(3);
        h.event(egui::Event::Text("37".into()));
        h.run_steps(2);
        h.key_press(egui::Key::Enter);
        h.run_steps(4);
        assert!(h.query_by_label("Custom fetch size").is_none(), "closed");
        assert!(
            matches!(h.state(), Some(StatusAction::SetPageSize(37))),
            "{:?}",
            h.state()
        );
    }

    #[test]
    fn a_selection_does_not_take_the_page_size_away() {
        use egui_kittest::kittest::Queryable;
        let info = info(QueryStatus::Ready { more: true }, 200, None);
        let conn = ConnInfo {
            name: "my-uxmy".into(),
            driver: "MySQL / MariaDB".into(),
            status: None,
        };
        for width in [900.0, 1000.0, 1100.0, 1200.0, 1280.0] {
            let mut state = StatusBarState::default();
            let mut selected = false;
            let mut h = egui_kittest::Harness::builder()
                .with_size(egui::vec2(width, 30.0))
                .build_ui_state(
                    |ui, selected: &mut bool| {
                        let view = StatusView {
                            conn: Some(conn.clone()),
                            caret: Some((1, 1)),
                            page_size: Some(200),
                            info: Some(&info),
                            selection: selected.then_some("Row 3 · Column 2 · 32 bytes"),
                            ..Default::default()
                        };
                        status_bar(ui, &mut state, &view);
                    },
                    selected,
                );
            h.run();
            let shown = h.query_by_label_contains("Fetch 200 rows").is_some();
            selected = true;
            *h.state_mut() = selected;
            h.run_steps(4);
            // The editor's segments give way first, and nothing flickers.
            for _ in 0..3 {
                h.step();
                assert_eq!(
                    h.query_by_label_contains("Fetch 200 rows").is_some(),
                    shown && width >= 1000.0,
                    "at {width}"
                );
            }
        }
    }

    #[test]
    fn summary_says_when_a_result_was_cut_short() {
        let cut = ResultInfo {
            cut_short: true,
            ..info(QueryStatus::Ready { more: false }, 500, None)
        };
        assert_eq!(cut.summary(), "500 rows · 42 ms · stopped early");
        let capped = ResultInfo {
            capped: true,
            ..info(QueryStatus::Ready { more: false }, 500, None)
        };
        assert_eq!(capped.summary(), "500 rows (row limit reached) · 42 ms");
        assert!(!cut.more_available());
    }
}
