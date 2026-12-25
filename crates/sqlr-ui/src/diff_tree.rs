//! The schema compare views (spec §8.6): the tree of differing objects with a status filter,
//! a name filter and an include checkbox per object, and the side-by-side text diff of an
//! object's DDL.

use std::collections::HashSet;

use egui::{Color32, Id, RichText, TextEdit, WidgetInfo, WidgetType};
use similar::{DiffOp, TextDiff};
use sqlr_core::{DiffKind, ObjectDiff, ObjectKind, ObjectRef};

use crate::theme::{self, Spacing};

/// Which differences the tree lists.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Filter {
    status: Option<DiffKind>,
    /// Only views (and materialized views).
    views_only: bool,
    text: String,
}

impl Filter {
    fn keeps(&self, d: &ObjectDiff) -> bool {
        if self.status.is_some_and(|s| s != d.kind) {
            return false;
        }
        if self.views_only
            && !matches!(
                d.object.kind,
                ObjectKind::View | ObjectKind::MaterializedView
            )
        {
            return false;
        }
        self.text.trim().is_empty()
            || d.object
                .name
                .to_lowercase()
                .contains(&self.text.trim().to_lowercase())
    }
}

fn sign(kind: DiffKind) -> &'static str {
    match kind {
        DiffKind::Added => "+",
        DiffKind::Removed => "−",
        DiffKind::Changed => "~",
    }
}

/// Draws the differences: filters on top, then one row per object (virtualized: a schema of
/// thousands of tables stays smooth). Clicking a name sets `selected` (an index into
/// `diffs`); unchecking an object adds it to `excluded`.
pub fn diff_tree(
    ui: &mut egui::Ui,
    diffs: &[ObjectDiff],
    excluded: &mut HashSet<ObjectRef>,
    selected: &mut Option<usize>,
) {
    let p = theme::palette(ui.ctx());
    let id = Id::new("diff-tree-filter");
    let mut filter: Filter = ui.data_mut(|d| d.get_temp(id)).unwrap_or_default();
    ui.horizontal_wrapped(|ui| {
        for (label, status) in [
            ("All", None),
            ("Create", Some(DiffKind::Added)),
            ("Drop", Some(DiffKind::Removed)),
            ("Change", Some(DiffKind::Changed)),
        ] {
            if ui
                .selectable_label(!filter.views_only && filter.status == status, label)
                .clicked()
            {
                filter.status = status;
                filter.views_only = false;
            }
        }
        if ui.selectable_label(filter.views_only, "Views").clicked() {
            filter.views_only = !filter.views_only;
        }
    });
    ui.add(
        TextEdit::singleline(&mut filter.text)
            .hint_text("Filter by name")
            .desired_width(f32::INFINITY),
    );
    ui.data_mut(|d| d.insert_temp(id, filter.clone()));
    let visible: Vec<usize> = (0..diffs.len())
        .filter(|&i| filter.keeps(&diffs[i]))
        .collect();
    let counts = format!(
        "{} of {}{}",
        visible.len(),
        sqlr_core::counted(diffs.len(), "object"),
        if excluded.is_empty() {
            String::new()
        } else {
            format!(" · {} excluded", excluded.len())
        }
    );
    ui.label(RichText::new(counts).small().color(p.text_muted));
    theme::hairline(ui);
    let row_height = ui.text_style_height(&egui::TextStyle::Body) + Spacing::M;
    egui::ScrollArea::vertical()
        .id_salt("diff-tree-rows")
        .auto_shrink([false, false])
        .show_rows(ui, row_height, visible.len(), |ui, range| {
            for &i in &visible[range] {
                let d = &diffs[i];
                ui.horizontal(|ui| {
                    let mut included = !excluded.contains(&d.object);
                    let name = d.object.name.clone();
                    let check = ui.add(egui::Checkbox::without_text(&mut included));
                    check.widget_info(|| {
                        WidgetInfo::selected(
                            WidgetType::Checkbox,
                            true,
                            included,
                            format!("Include {name}"),
                        )
                    });
                    if check.clicked() {
                        if included {
                            excluded.remove(&d.object);
                        } else {
                            excluded.insert(d.object.clone());
                        }
                    }
                    let color = match d.kind {
                        DiffKind::Added => p.success,
                        DiffKind::Removed => p.error,
                        DiffKind::Changed => p.warning,
                    };
                    ui.label(RichText::new(sign(d.kind)).color(color).monospace());
                    ui.label(
                        RichText::new(d.object.kind.keyword().to_lowercase())
                            .small()
                            .color(p.text_muted),
                    );
                    if d.destructive {
                        let warn = ui.label(RichText::new("⚠").color(p.warning));
                        let name = d.object.name.clone();
                        warn.widget_info(|| {
                            WidgetInfo::labeled(
                                WidgetType::Label,
                                true,
                                format!("Destructive: {name}"),
                            )
                        });
                    }
                    // Last, and cut where the list ends: a long name must not push the
                    // definitions aside.
                    let label = egui::Button::selectable(*selected == Some(i), &d.object.name);
                    let label = ui.add(label.truncate());
                    if label.on_hover_text(&d.object.name).clicked() {
                        *selected = Some(i);
                    }
                });
            }
        });
}

/// How a row of a side-by-side diff reads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DiffRowKind {
    Same,
    /// Both sides have a line, and they differ.
    Changed,
    /// Only the right side has the line.
    Added,
    /// Only the left side has the line.
    Removed,
}

/// One row: the left and right lines with their 1-based numbers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DiffRow {
    pub left: Option<(usize, String)>,
    pub right: Option<(usize, String)>,
    pub kind: DiffRowKind,
}

/// `left` against `right` line by line, a replaced block's lines paired up.
pub fn diff_rows(left: &str, right: &str) -> Vec<DiffRow> {
    let old: Vec<&str> = left.lines().collect();
    let new: Vec<&str> = right.lines().collect();
    let diff = TextDiff::from_slices(&old, &new);
    let line = |lines: &[&str], i: usize| (i + 1, lines.get(i).copied().unwrap_or("").to_string());
    let mut rows = Vec::new();
    for op in diff.ops() {
        match *op {
            DiffOp::Equal {
                old_index,
                new_index,
                len,
            } => {
                for k in 0..len {
                    rows.push(DiffRow {
                        left: Some(line(&old, old_index + k)),
                        right: Some(line(&new, new_index + k)),
                        kind: DiffRowKind::Same,
                    });
                }
            }
            DiffOp::Delete {
                old_index, old_len, ..
            } => {
                for k in 0..old_len {
                    rows.push(DiffRow {
                        left: Some(line(&old, old_index + k)),
                        right: None,
                        kind: DiffRowKind::Removed,
                    });
                }
            }
            DiffOp::Insert {
                new_index, new_len, ..
            } => {
                for k in 0..new_len {
                    rows.push(DiffRow {
                        left: None,
                        right: Some(line(&new, new_index + k)),
                        kind: DiffRowKind::Added,
                    });
                }
            }
            DiffOp::Replace {
                old_index,
                old_len,
                new_index,
                new_len,
            } => {
                for k in 0..old_len.max(new_len) {
                    let l = (k < old_len).then(|| line(&old, old_index + k));
                    let r = (k < new_len).then(|| line(&new, new_index + k));
                    let kind = match (&l, &r) {
                        (Some(_), Some(_)) => DiffRowKind::Changed,
                        (Some(_), None) => DiffRowKind::Removed,
                        _ => DiffRowKind::Added,
                    };
                    rows.push(DiffRow {
                        left: l,
                        right: r,
                        kind,
                    });
                }
            }
        }
    }
    rows
}

/// `text` in pieces of at most `width` characters, cut after a space where there is one in
/// the second half of a piece. The pieces after the first keep the indent of the line.
fn wrapped(text: &str, width: usize) -> Vec<String> {
    let chars: Vec<char> = text.chars().collect();
    let indent = chars.iter().take_while(|c| **c == ' ').count() + 2;
    let indent = indent.min(width / 3);
    let mut pieces = Vec::new();
    let mut start = 0;
    loop {
        let lead = if start == 0 { 0 } else { indent };
        let room = (width - lead).max(1);
        let rest = &chars[start..];
        let len = if rest.len() <= room {
            rest.len()
        } else {
            let space = rest[..room].iter().rposition(|c| *c == ' ');
            space
                .map(|i| i + 1)
                .filter(|i| *i > room / 2)
                .unwrap_or(room)
        };
        let piece: String = rest[..len].iter().collect();
        pieces.push(format!("{}{piece}", " ".repeat(lead)));
        start += len;
        if start >= chars.len() {
            return pieces;
        }
    }
}

/// Draws `left` and `right` side by side with line numbers; changed lines are tinted, and a
/// long line goes on below.
pub fn text_diff(ui: &mut egui::Ui, left: &str, right: &str) {
    let p = theme::palette(ui.ctx());
    let font = egui::TextStyle::Monospace.resolve(ui.style());
    let glyph = ui.fonts_mut(|f| f.glyph_width(&font, '0')).max(1.0);
    let half = (ui.available_width() - ui.spacing().scroll.allocated_width() - Spacing::S) / 2.0;
    // The line number takes six characters.
    let width = ((half / glyph) as usize).saturating_sub(6).max(12);
    // One per line on the screen, so that they are all of one height.
    let mut rows: Vec<(DiffRowKind, [Option<String>; 2])> = Vec::new();
    for row in diff_rows(left, right) {
        let cell = |side: Option<(usize, String)>| {
            side.map_or(Vec::new(), |(n, text)| {
                let mut pieces = wrapped(&text, width);
                for (i, piece) in pieces.iter_mut().enumerate() {
                    let n = if i == 0 { n.to_string() } else { String::new() };
                    *piece = format!("{n:>4}  {piece}");
                }
                pieces
            })
        };
        let (mut left, mut right) = (cell(row.left).into_iter(), cell(row.right).into_iter());
        for _ in 0..left.len().max(right.len()) {
            rows.push((row.kind, [left.next(), right.next()]));
        }
    }
    let tint = |kind: DiffRowKind, left_side: bool| -> Color32 {
        match (kind, left_side) {
            (DiffRowKind::Same, _) => Color32::TRANSPARENT,
            (DiffRowKind::Removed, true) | (DiffRowKind::Changed, true) => {
                p.error.gamma_multiply(0.18)
            }
            (DiffRowKind::Added, false) | (DiffRowKind::Changed, false) => {
                p.success.gamma_multiply(0.18)
            }
            _ => Color32::TRANSPARENT,
        }
    };
    let row_height = ui.text_style_height(&egui::TextStyle::Monospace) + 2.0;
    let spacing = std::mem::take(&mut ui.spacing_mut().item_spacing.y);
    egui::ScrollArea::vertical()
        .id_salt("text-diff")
        .auto_shrink([false, false])
        .show_rows(ui, row_height, rows.len(), |ui, range| {
            for (kind, cells) in &rows[range] {
                let size = egui::vec2(ui.available_width(), row_height);
                let (line, _) = ui.allocate_exact_size(size, egui::Sense::hover());
                for (is_left, cell) in [true, false].into_iter().zip(cells) {
                    // Half each, with a gap: the tint fills the whole half.
                    let half = (line.width() - Spacing::S) / 2.0;
                    let left = if is_left {
                        line.left()
                    } else {
                        line.right() - half
                    };
                    let rect = egui::Rect::from_min_size(
                        egui::pos2(left, line.top()),
                        egui::vec2(half, row_height),
                    );
                    ui.painter().rect_filled(rect, 0.0, tint(*kind, is_left));
                    let Some(text) = cell else {
                        continue;
                    };
                    let mut cell = ui.new_child(
                        egui::UiBuilder::new()
                            .max_rect(rect)
                            .layout(egui::Layout::left_to_right(egui::Align::Center)),
                    );
                    let text = RichText::new(text).monospace();
                    cell.add(egui::Label::new(text).truncate());
                }
            }
        });
    ui.spacing_mut().item_spacing.y = spacing;
}
