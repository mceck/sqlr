//! The Definition sub-tab of a view or materialized view: its query and column names.

use egui::TextEdit;
use sqlr_core::{ObjectEditing, ViewDef};

use super::pending::page_editor;
use super::{ObjectEditorContext, caption, form_grid, text_field};
use crate::theme::Spacing;

pub(super) fn view_tab(
    ui: &mut egui::Ui,
    v: &mut ViewDef,
    _editing: &ObjectEditing,
    ctx: &ObjectEditorContext,
) {
    form_grid(ui, "view", |ui| {
        caption(ui, "Column names");
        let mut columns = v.columns.join(", ");
        let response = text_field(
            ui,
            TextEdit::singleline(&mut columns)
                .desired_width(420.0)
                .hint_text("as the query names them"),
        );
        if response.changed() {
            v.columns = columns
                .split(',')
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect();
        }
        ui.end_row();
    });
    ui.add_space(Spacing::S);
    caption(ui, "Query");
    let indexes = v.materialized && !v.indexes.is_empty();
    let below = if indexes { 24.0 } else { 0.0 };
    page_editor(ui, &mut v.query, &ctx.syntax, "SELECT …", below);
    if indexes {
        let names: Vec<&str> = v.indexes.iter().map(|i| i.name.as_str()).collect();
        caption(
            ui,
            &format!("Indexes (recreated with the view): {}", names.join(", ")),
        );
    }
}
