//! The Indexes sub-tab and the form of a standalone index.

use egui::TextEdit;
use sqlr_core::{EditingForms, IndexColumn, IndexDef, SqlSyntax, TableRef};

use super::{
    ObjectEditorContext, caption, captioned, check_field, choice, expr_field, focus_and_select,
    focus_new_part, form_grid, master_detail, part_name, sql_view, take_new_part_focus, text_field,
};
use crate::picker::{Picked, PickerText, name_picker};
use crate::theme::{self, Spacing, icons};

fn index_label(i: &IndexDef) -> String {
    let unique = if i.unique { "unique " } else { "" };
    let columns: Vec<&str> = i.columns.iter().map(|c| c.expr.as_str()).collect();
    format!("{} ({unique}{})", i.name, columns.join(", "))
}

pub(super) fn indexes_tab(
    ui: &mut egui::Ui,
    indexes: &mut Vec<IndexDef>,
    table: &str,
    selected: &mut Option<usize>,
    columns: &[String],
    forms: &EditingForms,
    syntax: &SqlSyntax,
) {
    ui.horizontal(|ui| {
        if icons::add_button(ui, "Add index").clicked() {
            let name = part_name(table, "idx", |n| indexes.iter().any(|i| i.name == n));
            focus_new_part(ui);
            indexes.push(IndexDef {
                name,
                columns: columns
                    .first()
                    .map(|c| vec![IndexColumn::column(c)])
                    .unwrap_or_default(),
                ..Default::default()
            });
            *selected = Some(indexes.len() - 1);
        }
        if icons::delete_button(ui, selected.is_some(), "Delete index").clicked()
            && let Some(i) = selected.take()
        {
            indexes.remove(i);
        }
    });
    ui.add_space(Spacing::S);
    let names: Vec<String> = indexes.iter().map(index_label).collect();
    master_detail(ui, "indexes", &names, selected, "No indexes", |ui, i| {
        index_form(
            ui,
            &mut indexes[i],
            columns,
            forms,
            syntax,
            "index",
            |ui, i| {
                caption(ui, "Name");
                let name = TextEdit::singleline(&mut i.name).desired_width(240.0);
                let name = text_field(ui, name);
                take_new_part_focus(ui, &name, &i.name);
            },
        );
    });
}

/// The fields of one index; `columns` are the table's columns and `head` draws the first
/// row: the name of a table's index, the table of a standalone one.
pub(super) fn index_form(
    ui: &mut egui::Ui,
    index: &mut IndexDef,
    columns: &[String],
    forms: &EditingForms,
    syntax: &SqlSyntax,
    id: &str,
    head: impl FnOnce(&mut egui::Ui, &mut IndexDef),
) {
    if let Some(definition) = index.definition.clone() {
        form_grid(ui, id, |ui| {
            head(ui, index);
            ui.end_row();
        });
        caption(
            ui,
            "This index uses options the form cannot show; it is written as the server prints it:",
        );
        sql_view(ui, id, &definition, syntax, 120.0);
        return;
    }
    form_grid(ui, id, |ui| {
        head(ui, index);
        ui.end_row();
        check_field(ui, "Unique", &mut index.unique);
        ui.end_row();
        // An option the database lacks is still shown when the index has it.
        if !forms.index_methods.is_empty() || index.method.is_some() {
            caption(ui, "Method");
            let mut method = index.method.clone().unwrap_or_default();
            if choice(
                ui,
                (id, "method"),
                &mut method,
                &forms.index_methods,
                Some("default"),
            ) {
                index.method = (!method.is_empty()).then_some(method);
            }
            ui.end_row();
        }
        if forms.index_where || index.predicate.is_some() {
            caption(ui, "Where");
            expr_field(
                ui,
                &mut index.predicate,
                syntax,
                320.0,
                "predicate expression",
            );
            ui.end_row();
        }
        if !forms.index_include && index.include.is_empty() {
            return;
        }
        caption(ui, "Include");
        let mut include = index.include.join(", ");
        let response = text_field(
            ui,
            TextEdit::singleline(&mut include)
                .desired_width(320.0)
                .hint_text("columns, comma separated"),
        );
        if response.changed() {
            index.include = include
                .split(',')
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect();
        }
        ui.end_row();
    });
    ui.add_space(Spacing::S);
    caption(
        ui,
        "Key columns (a column name, or an expression in parentheses)",
    );
    let mut remove = None;
    let added = egui::Id::new(("object_new_key", id));
    let last = index.columns.len().saturating_sub(1);
    for (k, part) in index.columns.iter_mut().enumerate() {
        ui.horizontal(|ui| {
            let response = crate::text_menu::text_edit(
                ui,
                TextEdit::singleline(&mut part.expr)
                    .desired_width(200.0)
                    .font(theme::monospace(ui.ctx())),
            );
            if k == last && ui.data_mut(|d| d.remove_temp::<bool>(added)).is_some() {
                focus_and_select(ui, &response, &part.expr);
            }
            if response.changed() {
                part.expression = !columns.contains(&part.expr)
                    && part.expr.starts_with('(')
                    && part.expr.ends_with(')');
            }
            let text = PickerText {
                shown: "Choose",
                empty: "No columns",
                ..Default::default()
            };
            let names = || columns.to_vec();
            if let (_, Some(Picked::Name(c))) =
                name_picker(ui, (id, "key", k), text, 90.0, names, &[])
            {
                part.expr = columns[c].clone();
                part.expression = false;
            }
            if forms.index_prefix || part.prefix.is_some() {
                let mut length = part.prefix.map(i64::from);
                let field = super::properties::number_field(ui, &mut length, "whole", 60.0)
                    .on_hover_text("Index only this many characters of the column");
                field.widget_info(|| {
                    egui::WidgetInfo::labeled(egui::WidgetType::TextEdit, true, "Prefix length")
                });
                part.prefix = length
                    .and_then(|n| u32::try_from(n).ok())
                    .filter(|n| *n > 0);
            }
            ui.checkbox(&mut part.desc, "descending");
            if icons::row_button(ui, icons::CLOSE, "Remove").clicked() {
                remove = Some(k);
            }
        });
    }
    if let Some(k) = remove {
        index.columns.remove(k);
    }
    if ui.button("Add key column").clicked() {
        let next = columns
            .iter()
            .find(|c| !index.columns.iter().any(|p| &p.expr == *c))
            .or(columns.first())
            .cloned()
            .unwrap_or_default();
        index.columns.push(IndexColumn::column(&next));
        ui.data_mut(|d| d.insert_temp(added, true));
    }
}

/// A standalone index: its table (chosen while it is new) and its fields. The editor's name
/// line has its name.
pub(super) fn index_object_tab(
    ui: &mut egui::Ui,
    table: &mut TableRef,
    index: &mut IndexDef,
    forms: &EditingForms,
    ctx: &ObjectEditorContext,
    is_new: bool,
) {
    let columns = ctx
        .columns_of(table)
        .map(<[String]>::to_vec)
        .unwrap_or_default();
    index_form(
        ui,
        index,
        &columns,
        forms,
        &ctx.syntax,
        "index_object",
        |ui, _| table_row(ui, "index_table_pick", table, ctx, is_new),
    );
}

/// The table of a standalone index or trigger: chosen while it is new, then only named.
pub(super) fn table_row(
    ui: &mut egui::Ui,
    id: &str,
    table: &mut TableRef,
    ctx: &ObjectEditorContext,
    is_new: bool,
) {
    caption(ui, "Table");
    if is_new {
        table_picker(ui, id, table, ctx);
    } else {
        ui.label(&table.name);
    }
}

/// A picker over the catalog's tables; keeps the schema of `table` when it has one.
pub(super) fn table_picker(
    ui: &mut egui::Ui,
    id: &str,
    table: &mut TableRef,
    ctx: &ObjectEditorContext,
) -> bool {
    // The tables of the object's own schema go without it.
    let own = ctx.schema;
    let label = |t: &TableRef| match &t.schema {
        Some(s) if own != Some(s.as_str()) => format!("{s}.{}", t.name),
        _ => t.name.clone(),
    };
    let shown = if table.name.is_empty() {
        "Choose a table…".to_string()
    } else {
        label(table)
    };
    let text = PickerText {
        shown: &shown,
        empty: ctx.no_tables,
        groups: "Other schemas",
    };
    let names = || ctx.tables.iter().map(|(t, _)| label(t)).collect();
    let (picker, picked) = name_picker(ui, id, text, 240.0, names, ctx.other_schemas);
    captioned(ui, picker);
    match picked {
        Some(Picked::Name(i)) => {
            let changed = ctx.tables[i].0 != *table;
            *table = ctx.tables[i].0.clone();
            changed
        }
        Some(Picked::Group(i)) => {
            *ctx.wanted_schema.borrow_mut() = Some(ctx.other_schemas[i].name.clone());
            false
        }
        None => false,
    }
}
