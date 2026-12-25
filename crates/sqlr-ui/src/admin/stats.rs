//! Statistics: the table statistics of a schema (sortable by any column, sizes in human
//! units), database sizes, and one table's statistics for the object editor.

use std::cmp::Ordering;

use egui::{Rect, Response, RichText, Sense, TextEdit, vec2};
use sqlr_core::TableStats;

use super::{ROW, caption, cell, count_of, empty_line, follow, headings, no_match, row};
use crate::theme::{self, Spacing, icons};

/// `bytes` in binary units: "512 B", "1.5 KB", "20 MB" (one decimal under 10).
pub fn human_bytes(bytes: i64) -> String {
    if bytes.abs() < 1024 {
        return format!("{bytes} B");
    }
    let mut value = bytes as f64;
    for unit in ["KB", "MB", "GB", "TB", "PB"] {
        value /= 1024.0;
        if value.abs() < 1024.0 || unit == "PB" {
            return if value.abs() < 10.0 {
                format!("{value:.1} {unit}")
            } else {
                format!("{value:.0} {unit}")
            };
        }
    }
    unreachable!("the last unit returns")
}

fn bytes_text(bytes: Option<i64>) -> String {
    bytes.map(human_bytes).unwrap_or_default()
}

/// A driver's own detail as it is shown: one whose name ends in "(bytes)" is a size.
fn detail((key, value): &(String, String)) -> (&str, String) {
    match (key.strip_suffix(" (bytes)"), value.parse()) {
        (Some(key), Ok(bytes)) => (key, human_bytes(bytes)),
        _ => (key, value.clone()),
    }
}

/// A sortable column of the statistics table.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StatsColumn {
    Table,
    Rows,
    Total,
    Data,
    Indexes,
}

impl StatsColumn {
    const ALL: [StatsColumn; 5] = [
        StatsColumn::Table,
        StatsColumn::Rows,
        StatsColumn::Total,
        StatsColumn::Data,
        StatsColumn::Indexes,
    ];

    fn label(self) -> &'static str {
        match self {
            StatsColumn::Table => "Table",
            StatsColumn::Rows => "Rows",
            StatsColumn::Total => "Total size",
            StatsColumn::Data => "Data",
            StatsColumn::Indexes => "Indexes",
        }
    }

    fn width(self) -> f32 {
        match self {
            StatsColumn::Table => 260.0,
            _ => 110.0,
        }
    }

    fn number(self, s: &TableStats) -> Option<i64> {
        match self {
            StatsColumn::Table => None,
            StatsColumn::Rows => s.rows_estimate,
            StatsColumn::Total => s.total_bytes,
            StatsColumn::Data => s.table_bytes,
            StatsColumn::Indexes => s.index_bytes,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct StatsState {
    /// `(column, descending)`.
    pub sort: Option<(StatsColumn, bool)>,
    /// Case-insensitive substring of the table names.
    pub filter: String,
}

/// The order of `a` and `b` by `column`; numbers missing sort last either way.
fn compare(column: StatsColumn, desc: bool, a: &TableStats, b: &TableStats) -> Ordering {
    let ord = match column {
        StatsColumn::Table => a
            .table
            .name
            .to_lowercase()
            .cmp(&b.table.name.to_lowercase()),
        _ => match (column.number(a), column.number(b)) {
            (Some(x), Some(y)) => x.cmp(&y),
            (Some(_), None) => return Ordering::Less,
            (None, Some(_)) => return Ordering::Greater,
            (None, None) => Ordering::Equal,
        },
    };
    if desc { ord.reverse() } else { ord }
}

pub fn table_stats_view(ui: &mut egui::Ui, state: &mut StatsState, stats: &[TableStats]) {
    let filter = state.filter.to_lowercase();
    let mut shown: Vec<&TableStats> = stats
        .iter()
        .filter(|s| filter.is_empty() || s.table.name.to_lowercase().contains(&filter))
        .collect();
    if let Some((column, desc)) = state.sort {
        shown.sort_by(|a, b| compare(column, desc, a, b));
    }
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = Spacing::S;
        icons::paint(ui, icons::SEARCH, theme::palette(ui.ctx()).text_muted);
        ui.add(
            TextEdit::singleline(&mut state.filter)
                .hint_text("Filter tables")
                .desired_width(180.0),
        );
        let total: i64 = shown.iter().filter_map(|s| s.total_bytes).sum();
        caption(
            ui,
            &format!(
                "{} · {}",
                count_of(shown.len(), stats.len(), "table", "tables"),
                human_bytes(total)
            ),
        );
    });
    headings(ui, "table_stats", |ui| {
        for column in StatsColumn::ALL {
            let sorted = state.sort.filter(|(c, _)| *c == column);
            let label = match sorted {
                Some((_, true)) => format!("{} ▼", column.label()),
                Some((_, false)) => format!("{} ▲", column.label()),
                None => column.label().to_string(),
            };
            let mut text = RichText::new(label).strong();
            if sorted.is_some() {
                text = text.color(theme::palette(ui.ctx()).accent);
            }
            let button = egui::Button::new(text).frame_when_inactive(false);
            let header = if column == StatsColumn::Table {
                left(ui, column.width(), |ui| {
                    // The label starts where the names do.
                    ui.spacing_mut().button_padding.x = 0.0;
                    ui.add(button)
                })
            } else {
                right(ui, column.width(), |ui| ui.add(button))
            };
            if header.clicked() {
                state.sort = match sorted {
                    Some((_, false)) => Some((column, true)),
                    Some((_, true)) => None,
                    None => Some((column, column != StatsColumn::Table)),
                };
            }
            if let Some((_, desc)) = sorted {
                header.on_hover_text(if desc { "Descending" } else { "Ascending" });
            }
        }
        ui.add_space(Spacing::M);
        ui.label(RichText::new("Details").strong());
    });
    ui.spacing_mut().item_spacing.y = 0.0;
    if stats.is_empty() {
        empty_line(ui, "This schema has no tables");
    } else if shown.is_empty() {
        no_match(ui, "table", &state.filter);
    }
    let table = egui::ScrollArea::both()
        .id_salt("table_stats")
        .auto_shrink([false, false])
        .show_rows(ui, ROW, shown.len(), |ui, range| {
            for s in &shown[range] {
                row(ui, None, |ui| {
                    cell(ui, StatsColumn::Table.width(), &s.table.name);
                    let rows = s.rows_estimate.map(|n| n.to_string()).unwrap_or_default();
                    number(ui, StatsColumn::Rows, rows);
                    number(ui, StatsColumn::Total, bytes_text(s.total_bytes));
                    number(ui, StatsColumn::Data, bytes_text(s.table_bytes));
                    number(ui, StatsColumn::Indexes, bytes_text(s.index_bytes));
                    ui.add_space(Spacing::M);
                    let details: Vec<String> = s
                        .extra
                        .iter()
                        .map(detail)
                        .map(|(k, v)| format!("{k}: {v}"))
                        .collect();
                    let muted = theme::palette(ui.ctx()).text_muted;
                    ui.label(RichText::new(details.join(" · ")).color(muted));
                });
            }
        });
    follow(ui, "table_stats", &table.state);
}

/// `width` points with `add` at their left.
fn left(ui: &mut egui::Ui, width: f32, add: impl FnOnce(&mut egui::Ui) -> Response) -> Response {
    aligned(
        ui,
        width,
        egui::Layout::left_to_right(egui::Align::Center),
        add,
    )
}

/// `width` points with `add` at their right, where numbers line up.
fn right(ui: &mut egui::Ui, width: f32, add: impl FnOnce(&mut egui::Ui) -> Response) -> Response {
    aligned(
        ui,
        width,
        egui::Layout::right_to_left(egui::Align::Center),
        add,
    )
}

fn aligned(
    ui: &mut egui::Ui,
    width: f32,
    layout: egui::Layout,
    add: impl FnOnce(&mut egui::Ui) -> Response,
) -> Response {
    ui.allocate_ui_with_layout(egui::vec2(width, ROW), layout, |ui| {
        ui.set_width(width);
        add(ui)
    })
    .inner
}

fn number(ui: &mut egui::Ui, column: StatsColumn, text: String) {
    right(ui, column.width(), |ui| {
        // As far from the edge as the heading's text.
        ui.add_space(ui.spacing().button_padding.x);
        ui.label(text)
    });
}

/// Each database's size, the largest first, with a bar relative to it.
pub fn database_sizes_view(ui: &mut egui::Ui, sizes: &[(String, i64)]) {
    let mut sizes: Vec<&(String, i64)> = sizes.iter().collect();
    sizes.sort_by(|(a, x), (b, y)| y.cmp(x).then_with(|| a.cmp(b)));
    let largest = sizes.iter().map(|(_, b)| *b).max().unwrap_or(0).max(1);
    egui::ScrollArea::vertical()
        .id_salt("database_sizes")
        .auto_shrink([false, false])
        .show(ui, |ui| {
            egui::Grid::new("database_sizes_grid")
                .num_columns(3)
                .spacing([Spacing::L, Spacing::S])
                .striped(true)
                .show(ui, |ui| {
                    for (name, bytes) in sizes {
                        ui.label(name);
                        ui.label(human_bytes(*bytes));
                        let (bar, _) = ui.allocate_exact_size(vec2(200.0, 8.0), Sense::hover());
                        let part = *bytes as f32 / largest as f32;
                        let palette = theme::palette(ui.ctx());
                        ui.painter().rect_filled(bar, 2.0, palette.bg_subtle);
                        let filled = Rect::from_min_size(bar.min, vec2(bar.width() * part, 8.0));
                        ui.painter().rect_filled(filled, 2.0, palette.accent);
                        ui.end_row();
                    }
                });
        });
}

/// One table's statistics as a form (the object editor's Properties).
pub fn table_stats_detail(ui: &mut egui::Ui, stats: &TableStats) {
    let muted = theme::palette(ui.ctx()).text_muted;
    egui::Grid::new("table_stats_detail")
        .num_columns(2)
        .spacing([Spacing::L, Spacing::S])
        .show(ui, |ui| {
            let line = |ui: &mut egui::Ui, key: &str, value: String| {
                ui.label(RichText::new(key).color(muted));
                ui.label(value);
                ui.end_row();
            };
            let rows = stats
                .rows_estimate
                .map(|n| n.to_string())
                .unwrap_or_default();
            line(ui, "Rows (estimate)", rows);
            line(ui, "Total size", bytes_text(stats.total_bytes));
            line(ui, "Data", bytes_text(stats.table_bytes));
            line(ui, "Indexes", bytes_text(stats.index_bytes));
            for extra in &stats.extra {
                let (key, value) = detail(extra);
                line(ui, key, value);
            }
        });
}
