//! The Columns sub-tab: a virtualized table of a table's columns (only visible rows are
//! built, so a thousand columns stay cheap), with add, duplicate, delete and move.

use egui::{ComboBox, RichText, TextEdit};
use sqlr_core::{ColumnDef, ConstraintDef, Identity, LoadedAs, ObjectEditing, SqlSyntax, TableDef};

use super::{caption, expr_field, known_type, optional_text};
use crate::theme::{self, Spacing, icons};

/// Row height of the column table.
pub(crate) const ROW: f32 = 26.0;

const W_NUM: f32 = 28.0;
const W_PK: f32 = 52.0;
const W_NULL: f32 = 44.0;
const W_IDENTITY: f32 = 120.0;
/// The button beside the type field and the gap before it.
const W_TYPE_PICKER: f32 = 20.0 + Spacing::S;

/// The widths of the cells that hold text: they shrink a little to fit a small window and
/// share the room a wide one leaves.
#[derive(Clone, Copy)]
struct Widths {
    name: f32,
    /// The type field alone.
    kind: f32,
    /// The default and the generated expression.
    expr: f32,
    /// `None` where columns have no comment.
    comment: Option<f32>,
}

impl Widths {
    fn new(available: f32, comments: bool) -> Self {
        let mut narrowest = Self {
            name: 112.0,
            kind: 172.0,
            expr: 124.0,
            comment: comments.then_some(110.0),
        };
        // The first room goes to the type, until "character varying(255)" is whole.
        narrowest.kind += (available - narrowest.row()).clamp(0.0, 18.0);
        let text = narrowest.name
            + narrowest.kind
            + 2.0 * narrowest.expr
            + narrowest.comment.unwrap_or(0.0);
        let scale = 1.0 + (available - narrowest.row()).max(0.0) / text;
        Self {
            name: narrowest.name * scale,
            kind: narrowest.kind * scale,
            expr: narrowest.expr * scale,
            comment: narrowest.comment.map(|w| w * scale),
        }
    }

    /// One row: every cell plus the gaps between them.
    fn row(&self) -> f32 {
        let gaps = if self.comment.is_some() { 8.0 } else { 7.0 };
        let fixed = W_NUM + W_TYPE_PICKER + W_PK + W_NULL + W_IDENTITY + gaps * Spacing::S;
        fixed + self.name + self.kind + 2.0 * self.expr + self.comment.unwrap_or(0.0)
    }
}

/// Names a control of a row for the accessibility tree, and brings it in sight when the
/// keyboard gets to it.
fn named(response: &egui::Response, name: String) {
    response
        .ctx
        .accesskit_node_builder(response.id, |node| node.set_label(name));
    if response.gained_focus() {
        response.scroll_to_me(None);
    }
}

fn identity_label(identity: Option<Identity>) -> &'static str {
    match identity {
        None => "—",
        Some(Identity::Always) => "Always",
        Some(Identity::ByDefault) => "By default",
        Some(Identity::AutoIncrement) => "Auto increment",
    }
}

/// A column name not used by `table` yet.
fn fresh_name(table: &TableDef, base: &str) -> String {
    (1..)
        .map(|n| format!("{base}{n}"))
        .find(|name| table.column(name).is_none())
        .unwrap_or_default()
}

pub(super) fn columns_tab(
    ui: &mut egui::Ui,
    table: &mut TableDef,
    selected: &mut Option<usize>,
    scroll_to: &mut Option<usize>,
    editing: &ObjectEditing,
    column_order: bool,
    syntax: &SqlSyntax,
) {
    if selected.is_some_and(|i| i >= table.columns.len()) {
        *selected = None;
    }
    let p = theme::palette(ui.ctx());
    // Row actions.
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = Spacing::S;
        if icons::add_button(ui, "Add column").clicked() {
            let column = ColumnDef {
                name: fresh_name(table, "column"),
                type_name: editing
                    .column_types
                    .first()
                    .cloned()
                    .unwrap_or_else(|| "text".into()),
                nullable: true,
                loaded_as: LoadedAs::New,
                ..Default::default()
            };
            let at = selected.map_or(table.columns.len(), |i| i + 1);
            table.columns.insert(at, column);
            *selected = Some(at);
            *scroll_to = Some(at);
            // The next thing to type is its name.
            ui.data_mut(|d| {
                d.insert_temp(name_focus_id(), at);
                d.insert_temp(new_type_id(), at);
            });
        }
        let has = selected.is_some();
        if icons::short_button(ui, has, icons::DUPLICATE, None, "Duplicate", "Duplicate").clicked()
            && let Some(i) = *selected
        {
            let mut copy = table.columns[i].clone();
            copy.name = fresh_name(table, &format!("{}_", copy.name));
            copy.identity = None;
            copy.loaded_as = LoadedAs::New;
            table.columns.insert(i + 1, copy);
            *selected = Some(i + 1);
            ui.data_mut(|d| d.insert_temp(name_focus_id(), i + 1));
        }
        if icons::delete_button(ui, has, "Delete").clicked()
            && let Some(i) = *selected
        {
            table.columns.remove(i);
            *selected = (!table.columns.is_empty()).then(|| i.min(table.columns.len() - 1));
        }
        ui.separator();
        let why = "This database keeps columns in the order they were added";
        let up = selected.is_some_and(|i| i > 0);
        let up = icons::short_button(
            ui,
            column_order && up,
            icons::MOVE_UP,
            None,
            "Up",
            "Move up",
        )
        .on_disabled_hover_text(if column_order { "" } else { why });
        if up.clicked()
            && let Some(i) = *selected
        {
            table.columns.swap(i, i - 1);
            *selected = Some(i - 1);
        }
        let down = selected.is_some_and(|i| i + 1 < table.columns.len());
        let down = icons::short_button(
            ui,
            column_order && down,
            icons::MOVE_DOWN,
            None,
            "Down",
            "Move down",
        )
        .on_disabled_hover_text(if column_order { "" } else { why });
        if down.clicked()
            && let Some(i) = *selected
        {
            table.columns.swap(i, i + 1);
            *selected = Some(i + 1);
        }
        caption(ui, &sqlr_core::counted(table.columns.len(), "column"));
    });
    ui.add_space(Spacing::S);

    // Header band: it follows the rows' horizontal scroll (the offset of the previous frame).
    let visible = ui.available_width();
    let widths = Widths::new(visible, editing.comments);
    let width = widths.row();
    let offset_id = egui::Id::new("object_columns_x");
    let x = ui.data(|d| d.get_temp::<f32>(offset_id)).unwrap_or(0.0);
    egui::ScrollArea::horizontal()
        .id_salt("object_columns_head")
        .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysHidden)
        .scroll_source(egui::scroll_area::ScrollSource::NONE)
        .horizontal_scroll_offset(x)
        .show(ui, |ui| {
            egui::Frame::new()
                .fill(p.bg_subtle)
                .corner_radius(Spacing::RADIUS_S)
                .show(ui, |ui| {
                    ui.set_min_width(width);
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = Spacing::S;
                        let head = |ui: &mut egui::Ui, text: &str, width: f32| {
                            cell(ui, width, 22.0, |ui| {
                                ui.label(
                                    RichText::new(text.to_uppercase())
                                        .small()
                                        .color(p.text_muted),
                                );
                            });
                        };
                        head(ui, "#", W_NUM);
                        head(ui, "Name", widths.name);
                        head(ui, "Type", widths.kind + W_TYPE_PICKER);
                        head(ui, "PK", W_PK);
                        head(ui, "Null", W_NULL);
                        head(ui, "Default", widths.expr);
                        head(ui, "Generated", widths.expr);
                        head(ui, "Identity", W_IDENTITY);
                        if let Some(width) = widths.comment {
                            head(ui, "Comment", width);
                        }
                    });
                });
        });

    let mut area = egui::ScrollArea::both()
        .id_salt("object_columns")
        .auto_shrink([false, false]);
    if let Some(row) = scroll_to.take() {
        area = area.vertical_scroll_offset(row as f32 * ROW);
    }
    let names: Vec<String> = table.columns.iter().map(|c| c.name.clone()).collect();
    // Rows touch, so row `i` starts at `i * ROW` (what `scroll_to` relies on).
    ui.spacing_mut().item_spacing.y = 0.0;
    let out = area.show_rows(ui, ROW, table.columns.len(), |ui, range| {
        for i in range {
            ui.allocate_ui_with_layout(
                egui::vec2(width, ROW),
                egui::Layout::left_to_right(egui::Align::Center),
                |ui| {
                    ui.set_min_height(ROW);
                    ui.spacing_mut().item_spacing.x = Spacing::S;
                    let duplicate = names[..i].contains(&names[i]);
                    // While the typed name is empty or another column's, keys and indexes
                    // keep the last good one.
                    let renaming = egui::Id::new(("object_columns_renaming", &table.table.name, i));
                    let old_name = ui
                        .data(|d| d.get_temp::<String>(renaming))
                        .unwrap_or_else(|| names[i].clone());
                    let mut pk = in_primary_key(table, &old_name);
                    let was_pk = pk;
                    column_row(
                        ui,
                        i,
                        &mut table.columns[i],
                        &mut pk,
                        selected,
                        duplicate,
                        &widths,
                        editing,
                        syntax,
                    );
                    let new_name = table.columns[i].name.clone();
                    let taken = names
                        .iter()
                        .enumerate()
                        .any(|(j, n)| j != i && *n == new_name);
                    if new_name != old_name && (taken || new_name.is_empty()) {
                        ui.data_mut(|d| d.insert_temp(renaming, old_name.clone()));
                    } else {
                        ui.data_mut(|d| d.remove::<String>(renaming));
                        if new_name != old_name {
                            rename_references(table, &old_name, &new_name);
                        }
                        if pk != was_pk {
                            set_primary_key(table, &new_name, pk);
                        }
                    }
                },
            );
        }
    });
    let new_x = out.state.offset.x;
    if (new_x - x).abs() > 0.5 {
        ui.data_mut(|d| d.insert_temp(offset_id, new_x));
        ui.ctx().request_repaint();
    }
}

/// Where the row whose name field takes the focus is kept until that row is drawn.
fn name_focus_id() -> egui::Id {
    egui::Id::new("object_columns_name_focus")
}

/// Where the row of the column just added is kept until its type is chosen: that type is only
/// a proposal, which the first thing typed replaces.
fn new_type_id() -> egui::Id {
    egui::Id::new("object_columns_new_type")
}

/// A fixed-width, vertically centered cell, so header and rows line up.
fn cell(ui: &mut egui::Ui, width: f32, height: f32, add: impl FnOnce(&mut egui::Ui)) {
    // The cell takes exactly `width`, whatever its content measures, so columns never drift.
    let (rect, _) = ui.allocate_exact_size(egui::vec2(width, height), egui::Sense::hover());
    let mut child = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(rect)
            .layout(egui::Layout::left_to_right(egui::Align::Center)),
    );
    child.set_clip_rect(rect.intersect(ui.clip_rect()));
    child.spacing_mut().item_spacing.x = Spacing::S;
    add(&mut child);
}

/// Whether `name` is one of the primary key columns.
fn in_primary_key(table: &TableDef, name: &str) -> bool {
    table
        .primary_key()
        .is_some_and(|pk| pk.iter().any(|c| c == name))
}

/// Adds `name` to the primary key (creating it) or removes it (dropping an empty key).
fn set_primary_key(table: &mut TableDef, name: &str, on: bool) {
    let at = table
        .constraints
        .iter()
        .position(|c| matches!(c, ConstraintDef::PrimaryKey { .. }));
    match (at, on) {
        (Some(i), true) => {
            if let ConstraintDef::PrimaryKey { columns, .. } = &mut table.constraints[i]
                && !columns.iter().any(|c| c == name)
            {
                columns.push(name.to_string());
            }
        }
        (Some(i), false) => {
            let empty = match &mut table.constraints[i] {
                ConstraintDef::PrimaryKey { columns, .. } => {
                    columns.retain(|c| c != name);
                    columns.is_empty()
                }
                _ => false,
            };
            if empty {
                table.constraints.remove(i);
            }
        }
        (None, true) => table.constraints.insert(
            0,
            ConstraintDef::PrimaryKey {
                name: None,
                columns: vec![name.to_string()],
            },
        ),
        (None, false) => {}
    }
}

/// Keeps the keys, foreign keys and indexes pointing at a renamed column, as the database
/// does.
fn rename_references(table: &mut TableDef, old: &str, new: &str) {
    let rename = |names: &mut Vec<String>| {
        for name in names.iter_mut().filter(|n| *n == old) {
            *name = new.to_string();
        }
    };
    for c in &mut table.constraints {
        match c {
            ConstraintDef::PrimaryKey { columns, .. }
            | ConstraintDef::Unique { columns, .. }
            | ConstraintDef::ForeignKey { columns, .. } => rename(columns),
            _ => {}
        }
    }
    for index in &mut table.indexes {
        for part in index
            .columns
            .iter_mut()
            .filter(|c| !c.is_expression() && c.expr == old)
        {
            part.expr = new.to_string();
        }
        rename(&mut index.include);
    }
}

/// Shows the whole `text` of a field on hover when the field cuts it.
fn on_hover_if_cut(ui: &egui::Ui, response: egui::Response, text: &str) {
    let font = theme::monospace(ui.ctx());
    let galley =
        ui.fonts_mut(|f| f.layout_no_wrap(text.to_string(), font, egui::Color32::PLACEHOLDER));
    if galley.size().x > response.rect.width() - 2.0 * Spacing::S {
        response.on_hover_text(text);
    }
}

#[allow(
    clippy::too_many_arguments,
    reason = "one grid row; each argument is distinct state"
)]
fn column_row(
    ui: &mut egui::Ui,
    i: usize,
    c: &mut ColumnDef,
    pk: &mut bool,
    selected: &mut Option<usize>,
    duplicate: bool,
    widths: &Widths,
    editing: &ObjectEditing,
    syntax: &SqlSyntax,
) {
    let p = theme::palette(ui.ctx());
    // The row's background sits under its fields: selection, then hover, then a hairline.
    let rect = egui::Rect::from_min_size(ui.cursor().min, egui::vec2(ui.available_width(), ROW));
    let is_selected = *selected == Some(i);
    let hovered = ui.rect_contains_pointer(rect);
    // What an empty field is for, on the row in use: on every row it would be noise.
    let hint = |text: &'static str| if is_selected || hovered { text } else { "" };
    let label = match c.name.trim() {
        "" => format!("column {}", i + 1),
        name => name.to_string(),
    };
    let fill = if is_selected {
        p.accent_soft
    } else if hovered {
        p.bg_subtle
    } else {
        egui::Color32::TRANSPARENT
    };
    ui.painter().rect_filled(rect, Spacing::RADIUS_S, fill);
    ui.painter().hline(
        rect.x_range(),
        rect.bottom() - 0.5,
        egui::Stroke::new(1.0, p.border),
    );
    // Fields are flat until hovered or focused.
    let visuals = ui.visuals_mut();
    visuals.extreme_bg_color = egui::Color32::TRANSPARENT;
    visuals.widgets.inactive.bg_stroke = egui::Stroke::NONE;
    visuals.widgets.inactive.weak_bg_fill = egui::Color32::TRANSPARENT;

    cell(ui, W_NUM, ROW, |ui| {
        let number = ui.add(
            egui::Button::new(RichText::new((i + 1).to_string()).color(p.text_muted))
                .frame(false)
                .min_size(egui::vec2(W_NUM, ROW - 4.0)),
        );
        if number.clicked() {
            *selected = Some(i);
        }
    });
    cell(ui, widths.name, ROW, |ui| {
        let bad_name = c.name.trim().is_empty() || duplicate;
        let mut name = TextEdit::singleline(&mut c.name)
            .desired_width(widths.name)
            .hint_text("name");
        if bad_name {
            name = name.text_color(p.error);
        }
        let response = crate::text_menu::text_edit(ui, name);
        named(&response, format!("Name of column {}", i + 1));
        if ui.data(|d| d.get_temp::<usize>(name_focus_id())) == Some(i) {
            ui.data_mut(|d| d.remove::<usize>(name_focus_id()));
            crate::focus_and_select(&response, &c.name);
        }
        if response.gained_focus() {
            *selected = Some(i);
        }
        if bad_name {
            response.on_hover_text(if duplicate {
                "Another column has this name"
            } else {
                "The name is empty"
            });
        }
    });
    cell(ui, widths.kind + W_TYPE_PICKER, ROW, |ui| {
        let known = known_type(&c.type_name, &editing.column_types);
        let mut type_edit = TextEdit::singleline(&mut c.type_name)
            .desired_width(widths.kind)
            .font(theme::monospace(ui.ctx()));
        if !known {
            type_edit = type_edit.text_color(p.warning);
        }
        let response = crate::text_menu::text_edit(ui, type_edit);
        named(&response, format!("Type of {label}"));
        // Once the click that gave it the keyboard is over: until then it places the caret.
        if response.has_focus()
            && ui.data(|d| d.get_temp::<usize>(new_type_id())) == Some(i)
            && !ui.input(|i| i.pointer.any_down() || i.pointer.any_released())
        {
            ui.data_mut(|d| d.remove::<usize>(new_type_id()));
            crate::text_menu::select_all(ui.ctx(), response.id, c.type_name.chars().count());
        }
        if response.gained_focus() {
            *selected = Some(i);
        }
        if !known {
            response.on_hover_text("Not a usual type of this database");
        } else if !response.has_focus() {
            on_hover_if_cut(ui, response, &c.type_name);
        }
        let caret = icons::text(ui, icons::CARET_DOWN, 12.0).color(p.text_muted);
        let picker = ui.menu_button(caret, |ui| {
            egui::ScrollArea::vertical()
                .max_height(300.0)
                .show(ui, |ui| {
                    for t in editing.column_types.iter().filter(|t| !t.is_empty()) {
                        if ui.button(t).clicked() {
                            c.type_name = t.clone();
                            ui.close();
                        }
                    }
                });
        });
        named(&picker.response, format!("Choose the type of {label}"));
    });
    cell(ui, W_PK, ROW, |ui| {
        let response = ui.checkbox(pk, "").on_hover_text("Primary key");
        named(&response, format!("{label} is in the primary key"));
        if response.changed() && *pk {
            c.nullable = false;
        }
    });
    cell(ui, W_NULL, ROW, |ui| {
        let response = ui.checkbox(&mut c.nullable, "").on_hover_text("Nullable");
        named(&response, format!("{label} can be NULL"));
    });
    let had_expression = c.generated.is_some();
    for (value, text, name) in [
        (&mut c.default, "default expression", "Default"),
        (
            &mut c.generated,
            "generated expression",
            "Generated expression",
        ),
    ] {
        cell(ui, widths.expr, ROW, |ui| {
            let response = expr_field(ui, value, syntax, widths.expr, hint(text));
            named(&response, format!("{name} of {label}"));
            if let Some(value) = value.as_ref().filter(|_| !response.has_focus()) {
                on_hover_if_cut(ui, response, value);
            }
        });
    }
    if !had_expression && c.generated.is_some() {
        c.generated_stored = editing.forms.generated_stored;
    }
    cell(ui, W_IDENTITY, ROW, |ui| {
        let response = ComboBox::from_id_salt(("column_identity", i))
            .width(W_IDENTITY - 22.0)
            .selected_text(identity_label(c.identity))
            .show_ui(ui, |ui| {
                let offered = editing.forms.identities.iter().copied().map(Some);
                for identity in std::iter::once(None).chain(offered) {
                    ui.selectable_value(&mut c.identity, identity, identity_label(identity));
                }
            })
            .response;
        named(&response, format!("Identity of {label}"));
    });
    if let Some(width) = widths.comment {
        cell(ui, width, ROW, |ui| {
            let response = optional_text(ui, &mut c.comment, width, hint("comment"));
            named(&response, format!("Comment of {label}"));
            if let Some(comment) = c.comment.as_ref().filter(|_| !response.has_focus()) {
                on_hover_if_cut(ui, response, comment);
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sqlr_core::TableRef;

    fn table() -> TableDef {
        let mut t = TableDef::new(TableRef {
            database: None,
            schema: None,
            name: "t".into(),
        });
        for n in ["a", "b"] {
            t.columns.push(ColumnDef {
                name: n.into(),
                ..Default::default()
            });
        }
        t
    }

    #[test]
    fn flag_creates_extends_and_drops_the_primary_key() {
        let mut t = table();
        set_primary_key(&mut t, "a", true);
        set_primary_key(&mut t, "b", true);
        assert_eq!(
            t.primary_key(),
            Some(&["a".to_string(), "b".to_string()][..])
        );
        set_primary_key(&mut t, "a", false);
        set_primary_key(&mut t, "b", false);
        assert!(t.primary_key().is_none());
    }

    #[test]
    fn rename_keeps_the_key() {
        let mut t = table();
        set_primary_key(&mut t, "a", true);
        rename_references(&mut t, "a", "z");
        assert!(in_primary_key(&t, "z"));
    }
}
