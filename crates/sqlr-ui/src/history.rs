//! The query history panel: search, a connection filter and a virtualized list of entries.
//!
//! The widget asks for entries through [`HistoryAction::Search`] and shows whatever the caller
//! passes back; it does no I/O.

use std::sync::OnceLock;

use egui::{ComboBox, Key, RichText, TextEdit};
use jiff::Timestamp;
use jiff::tz::TimeZone;
use sqlr_core::{HistoryEntry, HistoryOutcome, HistoryQuery, statement_line};

use crate::first_line;
use crate::theme::{self, Spacing, icons};

/// Entries asked for per search.
const SEARCH_LIMIT: usize = 200;
/// Chars of a statement shown in a row.
const LINE_CHARS: usize = 200;

#[derive(Default)]
pub struct HistoryPanelState {
    pub search: String,
    /// The connection id to show; `None` shows every connection.
    pub conn_filter: Option<String>,
    selected: Option<i64>,
    /// The selection moved by key: its row is scrolled into view.
    reveal: bool,
    /// The `(search, conn_filter)` of the last emitted `Search`; `None` before the first.
    issued: Option<(String, Option<String>)>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum HistoryAction {
    Search(HistoryQuery),
    Open(HistoryEntry),
    Insert(HistoryEntry),
    /// Put the entry's SQL on the clipboard.
    Copy(HistoryEntry),
    /// Open a new snippet draft with the entry's SQL.
    SaveSnippet(HistoryEntry),
    /// Delete stored history, for one connection or (`None`) every connection.
    Clear {
        conn_id: Option<String>,
    },
}

/// `conns` are `(id, name)` pairs; `entries` is `None` while the search runs.
pub fn history_panel(
    ui: &mut egui::Ui,
    state: &mut HistoryPanelState,
    conns: &[(String, String)],
    entries: Option<&[HistoryEntry]>,
) -> Vec<HistoryAction> {
    let mut actions = Vec::new();
    let mut to_list = false;
    ui.horizontal_wrapped(|ui| {
        let search = crate::text_menu::text_edit(
            ui,
            TextEdit::singleline(&mut state.search)
                .hint_text("Search history")
                .desired_width(ui.available_width().min(320.0)),
        );
        to_list = search.has_focus() && ui.input(|i| i.key_pressed(Key::ArrowDown));
        let current = state
            .conn_filter
            .as_ref()
            .and_then(|id| conns.iter().find(|(i, _)| i == id))
            .map_or("All connections", |(_, name)| name.as_str());
        if entries.is_some_and(|e| !e.is_empty())
            && icons::icon_button(ui, icons::DELETE, None, "Clear history").clicked()
        {
            actions.push(HistoryAction::Clear {
                conn_id: state.conn_filter.clone(),
            });
        }
        ComboBox::from_id_salt("history_conn_filter")
            .selected_text(current)
            .show_ui(ui, |ui| {
                if ui
                    .selectable_label(state.conn_filter.is_none(), "All connections")
                    .clicked()
                {
                    state.conn_filter = None;
                }
                for (id, name) in conns {
                    let selected = state.conn_filter.as_ref() == Some(id);
                    if ui.selectable_label(selected, name).clicked() {
                        state.conn_filter = Some(id.clone());
                    }
                }
            });
    });
    let wanted = (state.search.clone(), state.conn_filter.clone());
    if state.issued.as_ref() != Some(&wanted) {
        actions.push(HistoryAction::Search(HistoryQuery {
            text: wanted.0.clone(),
            conn_id: wanted.1.clone(),
            limit: SEARCH_LIMIT,
        }));
        state.issued = Some(wanted);
    }
    ui.add_space(2.0);

    let muted = theme::palette(ui.ctx()).text_muted;
    let Some(entries) = entries else {
        ui.horizontal(|ui| {
            ui.spinner();
            ui.label(RichText::new("Loading…").color(muted));
        });
        return actions;
    };
    if entries.is_empty() && !state.search.trim().is_empty() {
        theme::empty_panel(
            ui,
            icons::HISTORY,
            "No matching queries",
            "Try another search, or all connections.",
        );
        return actions;
    }
    if entries.is_empty() {
        theme::empty_panel(
            ui,
            icons::HISTORY,
            "No history",
            "Queries you run appear here.",
        );
        let hint = crate::keymap::tooltip(
            ui.ctx(),
            "Past queries also appear in Commands",
            sqlr_core::ActionId::Commands,
        );
        ui.vertical_centered(|ui| theme::hint(ui, &hint));
        return actions;
    }
    let list = ui.id().with("history_list");
    if to_list {
        ui.memory_mut(|m| m.request_focus(list));
        select(state, entries, 0);
    }
    // A focusable place of no size: the rows are many and only some are drawn.
    let corner = egui::Rect::from_min_size(ui.cursor().min, egui::Vec2::ZERO);
    let focus = ui.interact(corner, list, egui::Sense::focusable_noninteractive());
    if focus.has_focus() {
        list_keys(ui, list, state, entries, to_list, &mut actions);
    }
    ui.spacing_mut().item_spacing.y = 0.0;
    let row_height = Spacing::ROW_TREE;
    let mut area = egui::ScrollArea::vertical()
        .id_salt("history_rows")
        .auto_shrink(false);
    if std::mem::take(&mut state.reveal)
        && let Some(at) = position(state, entries)
    {
        let id = ui.make_persistent_id(egui::IdSalt::new("history_rows"));
        let top = at as f32 * row_height;
        let shown = egui::scroll_area::State::load(ui.ctx(), id).map_or(0.0, |s| s.offset.y);
        let height = ui.available_height();
        if top < shown {
            area = area.vertical_scroll_offset(top);
        } else if top + row_height > shown + height {
            area = area.vertical_scroll_offset(top + row_height - height);
        }
    }
    area.show_rows(ui, row_height, entries.len(), |ui, range| {
        for entry in &entries[range] {
            entry_row(ui, state, conns, entry, list, &mut actions);
        }
    });
    actions
}

fn position(state: &HistoryPanelState, entries: &[HistoryEntry]) -> Option<usize> {
    let id = state.selected?;
    entries.iter().position(|e| e.id == id)
}

fn select(state: &mut HistoryPanelState, entries: &[HistoryEntry], at: usize) {
    state.selected = entries.get(at.min(entries.len() - 1)).map(|e| e.id);
    state.reveal = true;
}

/// The arrows, Home, End and Page keys move the selection; Enter opens it.
fn list_keys(
    ui: &egui::Ui,
    list: egui::Id,
    state: &mut HistoryPanelState,
    entries: &[HistoryEntry],
    entered: bool,
    actions: &mut Vec<HistoryAction>,
) {
    ui.memory_mut(|m| {
        m.set_focus_lock_filter(
            list,
            egui::EventFilter {
                vertical_arrows: true,
                ..Default::default()
            },
        );
    });
    if entered {
        return;
    }
    let page = ((ui.available_height() / Spacing::ROW_TREE) as usize).max(1);
    let pressed = |key| ui.input(|i| i.key_pressed(key));
    let at = position(state, entries);
    let to = if pressed(Key::ArrowDown) {
        Some(at.map_or(0, |i| i + 1))
    } else if pressed(Key::ArrowUp) {
        Some(at.map_or(0, |i| i.saturating_sub(1)))
    } else if pressed(Key::PageDown) {
        Some(at.map_or(0, |i| i + page))
    } else if pressed(Key::PageUp) {
        Some(at.map_or(0, |i| i.saturating_sub(page)))
    } else if pressed(Key::Home) {
        Some(0)
    } else if pressed(Key::End) {
        Some(entries.len() - 1)
    } else {
        None
    };
    if let Some(to) = to {
        select(state, entries, to);
    } else if pressed(Key::Enter)
        && let Some(at) = at
    {
        actions.push(HistoryAction::Open(entries[at].clone()));
    }
}

/// The widths of the columns before the statement, which takes the rest.
const WHEN_W: f32 = 132.0;
const CONN_W: f32 = 110.0;
const TOOK_W: f32 = 60.0;
const OUTCOME_W: f32 = 104.0;

fn column<R>(ui: &mut egui::Ui, width: f32, add: impl FnOnce(&mut egui::Ui) -> R) -> R {
    ui.allocate_ui_with_layout(
        egui::vec2(width, ui.available_height()),
        egui::Layout::left_to_right(egui::Align::Center),
        |ui| {
            ui.set_min_width(width);
            ui.set_max_width(width);
            add(ui)
        },
    )
    .inner
}

fn entry_row(
    ui: &mut egui::Ui,
    state: &mut HistoryPanelState,
    conns: &[(String, String)],
    entry: &HistoryEntry,
    list: egui::Id,
    actions: &mut Vec<HistoryAction>,
) {
    let palette = theme::palette(ui.ctx());
    let muted = palette.text_muted;
    let selected = state.selected == Some(entry.id);
    let plain = |text: RichText| egui::Label::new(text).selectable(false);
    let response = theme::list_row(
        ui,
        egui::Id::new(("history_row", entry.id)),
        selected,
        Spacing::ROW_TREE,
        egui::Sense::click(),
        |ui| {
            ui.add_space(Spacing::XS);
            let when = plain(RichText::new(format_when(entry.started_at_ms)).color(muted));
            column(ui, WHEN_W, |ui| ui.add(when.truncate()));
            let conn = conns
                .iter()
                .find(|(id, _)| *id == entry.conn_id)
                .map_or(entry.conn_id.as_str(), |(_, name)| name.as_str());
            column(ui, CONN_W, |ui| {
                ui.add(plain(RichText::new(conn)).truncate());
            });
            let took = plain(RichText::new(format_duration(entry.duration_ms)).color(muted));
            column(ui, TOOK_W, |ui| ui.add(took.truncate()));
            let (icon, icon_color, badge, color) = match &entry.outcome {
                HistoryOutcome::Rows(n) => (
                    icons::SUCCESS,
                    palette.success,
                    sqlr_core::counted(n, "row"),
                    muted,
                ),
                HistoryOutcome::Affected(n) => (
                    icons::AFFECTED,
                    palette.success,
                    format!("{n} affected"),
                    muted,
                ),
                HistoryOutcome::Failed(_) => (
                    icons::FAILED,
                    palette.error,
                    "failed".to_string(),
                    palette.error,
                ),
                HistoryOutcome::Cancelled => {
                    (icons::CANCELLED, muted, "cancelled".to_string(), muted)
                }
            };
            let badge = column(ui, OUTCOME_W, |ui| {
                icons::paint(ui, icon, icon_color);
                ui.add(plain(RichText::new(badge).small().color(color)).truncate())
            });
            if let HistoryOutcome::Failed(message) = &entry.outcome {
                badge.on_hover_text(message);
            }
            ui.add(
                plain(
                    RichText::new(first_line(&statement_line(&entry.sql), LINE_CHARS)).monospace(),
                )
                .truncate(),
            )
            .on_hover_text(&entry.sql);
        },
    )
    .response;
    if response.clicked() {
        state.selected = Some(entry.id);
        ui.memory_mut(|m| m.request_focus(list));
    }
    if response.double_clicked() {
        actions.push(HistoryAction::Open(entry.clone()));
    }
    theme::row_context_menu(&response, |ui| {
        if icons::menu_item(ui, icons::OPEN, "Open in new tab").clicked() {
            actions.push(HistoryAction::Open(entry.clone()));
            ui.close();
        }
        if icons::menu_item(ui, icons::INSERT, "Insert into editor").clicked() {
            actions.push(HistoryAction::Insert(entry.clone()));
            ui.close();
        }
        if icons::menu_item(ui, icons::COPY, "Copy SQL").clicked() {
            actions.push(HistoryAction::Copy(entry.clone()));
            ui.close();
        }
        if icons::menu_item(ui, icons::SNIPPET, "Save as snippet…").clicked() {
            actions.push(HistoryAction::SaveSnippet(entry.clone()));
            ui.close();
        }
    });
}

/// Unix milliseconds as local time, `YYYY-MM-DD HH:MM:SS`.
pub fn format_when(started_at_ms: i64) -> String {
    // Looked up once: the system zone is read from disk.
    static ZONE: OnceLock<TimeZone> = OnceLock::new();
    let zone = ZONE.get_or_init(TimeZone::system);
    match Timestamp::from_millisecond(started_at_ms) {
        Ok(ts) => ts
            .to_zoned(zone.clone())
            .strftime("%Y-%m-%d %H:%M:%S")
            .to_string(),
        Err(_) => String::new(),
    }
}

/// `850 ms`, `1.2 s`, `2 m 05 s`.
pub fn format_duration(ms: u64) -> String {
    if ms < 1000 {
        format!("{ms} ms")
    } else if ms < 60_000 {
        format!("{}.{} s", ms / 1000, (ms % 1000) / 100)
    } else {
        format!("{} m {:02} s", ms / 60_000, (ms % 60_000) / 1000)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn duration_boundaries() {
        assert_eq!(format_duration(0), "0 ms");
        assert_eq!(format_duration(999), "999 ms");
        assert_eq!(format_duration(1000), "1.0 s");
        assert_eq!(format_duration(59_999), "59.9 s");
        assert_eq!(format_duration(60_000), "1 m 00 s");
    }
}
