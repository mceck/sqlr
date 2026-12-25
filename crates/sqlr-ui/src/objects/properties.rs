//! The Properties sub-tab (owner, comment, driver options), the Partitions sub-tab
//! (PostgreSQL: attach and detach existing tables) and the sequence form.

use egui::TextEdit;
use sqlr_core::{
    ObjectDef, ObjectEditing, ObjectOption, PartitionDef, SequenceDef, TableDef, TableRef,
};

use super::{
    ObjectEditorAction, ObjectEditorContext, caption, check_field, form_grid, optional_text,
    text_field,
};
use crate::picker::{Picked, PickerText, name_picker};
use crate::theme::{self, Spacing, icons};

pub(super) fn properties_tab(
    ui: &mut egui::Ui,
    def: &mut ObjectDef,
    editing: &ObjectEditing,
    is_new: bool,
) {
    let kind = def.object_ref().kind;
    // One grid, so that the comment's field and the options' line up.
    let page = |ui: &mut egui::Ui,
                comment: Option<&mut Option<String>>,
                values: &mut Vec<(String, String)>| {
        form_grid(ui, "properties", |ui| {
            if let Some(comment) = comment {
                comment_row(ui, comment, editing);
            }
            if let Some(known) = &editing.forms.options {
                let known: Vec<&ObjectOption> =
                    known.iter().filter(|o| o.kinds.contains(&kind)).collect();
                known_options(ui, &known, values, is_new);
            }
        });
        if editing.forms.options.is_none() {
            free_options(ui, values);
        }
    };
    match def {
        ObjectDef::Table(t) => page(ui, Some(&mut t.comment), &mut t.options),
        ObjectDef::View(v) => {
            let comment = editing.forms.view_comments.then_some(&mut v.comment);
            page(ui, comment, &mut v.options)
        }
        ObjectDef::Routine(r) => page(ui, None, &mut r.options),
        ObjectDef::Schema(s) => form_grid(ui, "schema", |ui| {
            caption(ui, "Owner");
            optional_text(ui, &mut s.owner, 240.0, "the current role");
            ui.end_row();
            comment_row(ui, &mut s.comment, editing);
        }),
        ObjectDef::Database(d) => page(ui, None, &mut d.options),
        ObjectDef::Sequence(s) => form_grid(ui, "sequence", |ui| {
            comment_row(ui, &mut s.comment, editing);
        }),
        _ => {
            caption(ui, "No properties");
        }
    }
}

/// The comment's row of a form grid, where the database keeps comments.
fn comment_row(ui: &mut egui::Ui, comment: &mut Option<String>, editing: &ObjectEditing) {
    if !editing.comments {
        return;
    }
    caption(ui, "Comment");
    optional_text(ui, comment, 420.0, "no comment");
    ui.end_row();
}

/// The rows of the options the driver declares for this kind, each with a control for its values. One
/// the definition has and the driver does not declare is shown as it is.
fn known_options(
    ui: &mut egui::Ui,
    known: &[&ObjectOption],
    values: &mut Vec<(String, String)>,
    is_new: bool,
) {
    let others: Vec<(String, String)> = values
        .iter()
        .filter(|(key, _)| !known.iter().any(|o| o.key == *key))
        .cloned()
        .collect();
    for option in known {
        let label = caption(ui, &option.label);
        let mut value = values
            .iter()
            .find(|(key, _)| *key == option.key)
            .map(|(_, value)| value.clone());
        let before = value.clone();
        let enabled = is_new || !option.create_only;
        let row = ui.add_enabled_ui(enabled, |ui| option_field(ui, option, &mut value));
        row.inner.labelled_by(label.id);
        row.response
            .on_disabled_hover_text("Set only when the object is created");
        if value != before {
            match (values.iter().position(|(key, _)| *key == option.key), value) {
                (Some(i), Some(value)) => values[i].1 = value,
                (Some(i), None) => {
                    values.remove(i);
                }
                (None, Some(value)) => values.push((option.key.clone(), value)),
                (None, None) => {}
            }
        }
        ui.end_row();
    }
    for (key, value) in &others {
        let words = key.replace('_', " ");
        let first = words.chars().next().map(|c| c.to_ascii_uppercase());
        let name: String = first.into_iter().chain(words.chars().skip(1)).collect();
        caption(ui, &name);
        ui.label(value);
        ui.end_row();
    }
}

/// The control of one option: a switch, a choice or a text.
fn option_field(
    ui: &mut egui::Ui,
    option: &ObjectOption,
    value: &mut Option<String>,
) -> egui::Response {
    match option.values.as_slice() {
        [] => optional_text(ui, value, 260.0, &option.hint),
        [only] if only == "true" => {
            let mut on = value.as_deref() == Some("true");
            let response = ui.checkbox(&mut on, "").on_hover_text(&option.hint);
            if response.changed() {
                *value = on.then(|| "true".to_string());
            }
            let enabled = ui.is_enabled();
            response.widget_info(|| {
                egui::WidgetInfo::selected(egui::WidgetType::Checkbox, enabled, on, &option.label)
            });
            response
        }
        choices => egui::ComboBox::from_id_salt(("object_option", &option.key))
            .selected_text(value.as_deref().unwrap_or("default"))
            .width(180.0)
            .show_ui(ui, |ui| {
                ui.selectable_value(value, None, "default");
                for choice in choices {
                    ui.selectable_value(value, Some(choice.clone()), choice);
                }
            })
            .response
            .on_hover_text(&option.hint),
    }
}

/// Options as key/value rows, for a driver that does not declare its own.
fn free_options(ui: &mut egui::Ui, options: &mut Vec<(String, String)>) {
    ui.add_space(Spacing::S);
    caption(ui, "Options");
    let mut remove = None;
    egui::Grid::new("object_options")
        .num_columns(3)
        .spacing([Spacing::S, Spacing::S])
        .show(ui, |ui| {
            for (i, (key, value)) in options.iter_mut().enumerate() {
                crate::text_menu::text_edit(
                    ui,
                    TextEdit::singleline(key)
                        .desired_width(160.0)
                        .hint_text("option"),
                );
                crate::text_menu::text_edit(
                    ui,
                    TextEdit::singleline(value)
                        .desired_width(260.0)
                        .hint_text("value"),
                );
                if icons::row_button(ui, icons::CLOSE, "Remove").clicked() {
                    remove = Some(i);
                }
                ui.end_row();
            }
        });
    if let Some(i) = remove {
        options.remove(i);
    }
    if ui.button("Add option").clicked() {
        options.push((String::new(), String::new()));
    }
}

/// Partitions of a partitioned table: detach one, or attach an existing table.
pub(super) fn partitions_tab(
    ui: &mut egui::Ui,
    t: &mut TableDef,
    attach: &mut (String, String),
    ctx: &ObjectEditorContext,
) -> Option<ObjectEditorAction> {
    if let Some(key) = t.option("partition_by") {
        caption(ui, &format!("Partitioned by {key}"));
    }
    // A partition can be in another schema: its name alone would mean another table.
    let own = t.table.schema.clone();
    let label = |table: &TableRef| match &table.schema {
        Some(schema) if table.schema != own => format!("{schema}.{}", table.name),
        _ => table.name.clone(),
    };
    ui.add_space(Spacing::S);
    let mut detach = None;
    egui::Grid::new("object_partitions")
        .num_columns(3)
        .striped(true)
        .spacing([Spacing::L, Spacing::S])
        .show(ui, |ui| {
            for (i, p) in t.partitions.iter().enumerate() {
                ui.label(label(&p.table));
                ui.label(egui::RichText::new(&p.bound).font(theme::monospace(ui.ctx())));
                if ui.small_button("Detach").clicked() {
                    detach = Some(i);
                }
                ui.end_row();
            }
        });
    if let Some(i) = detach {
        t.partitions.remove(i);
    }
    ui.add_space(Spacing::M);
    caption(ui, "Attach an existing table");
    ui.horizontal(|ui| {
        let same = |a: &TableRef, b: &TableRef| a.schema == b.schema && a.name == b.name;
        let offered = || {
            ctx.tables
                .iter()
                .map(|(table, _)| table)
                .filter(|x| !same(x, &t.table))
                .filter(|x| !t.partitions.iter().any(|p| same(x, &p.table)))
        };
        let names = || offered().map(label).collect::<Vec<String>>();
        let text = PickerText {
            shown: match attach.0.as_str() {
                "" => "Choose a table…",
                name => name,
            },
            empty: if ctx.tables.is_empty() {
                ctx.no_tables
            } else {
                "No other table in this schema"
            },
            groups: "Other schemas",
        };
        match name_picker(ui, "attach_table", text, 200.0, names, ctx.other_schemas).1 {
            Some(Picked::Name(i)) => attach.0 = names().swap_remove(i),
            Some(Picked::Group(i)) => {
                *ctx.wanted_schema.borrow_mut() = Some(ctx.other_schemas[i].name.clone());
            }
            None => {}
        }
        // Room for a range of dates, which is the usual bound.
        let bound = crate::text_menu::text_edit(
            ui,
            TextEdit::singleline(&mut attach.1)
                .desired_width(420.0)
                .font(theme::monospace(ui.ctx()))
                .hint_text(bound_hint(t.option("partition_by"))),
        );
        crate::key_browser::name_edit(&bound, "Partition bound");
        let chosen = offered().find(|table| label(table) == attach.0).cloned();
        let ready = chosen.is_some() && !attach.1.trim().is_empty();
        let button = ui
            .add_enabled(ready, egui::Button::new("Attach"))
            .on_disabled_hover_text("Choose a table and write its bound");
        if let (true, Some(table)) = (button.clicked(), chosen) {
            t.partitions.push(PartitionDef {
                table: TableRef {
                    database: t.table.database.clone(),
                    ..table
                },
                bound: std::mem::take(&mut attach.1).trim().to_string(),
            });
            attach.0.clear();
        }
    });
    ctx.tables
        .is_empty()
        .then_some(ObjectEditorAction::PickTable)
}

/// An example of a partition's bounds for the way the table is partitioned.
fn bound_hint(partition_by: Option<&str>) -> &'static str {
    let by = partition_by.unwrap_or_default().trim().to_uppercase();
    if by.starts_with("LIST") {
        "FOR VALUES IN ('a', 'b')"
    } else if by.starts_with("HASH") {
        "FOR VALUES WITH (MODULUS 4, REMAINDER 0)"
    } else {
        "FOR VALUES FROM (1) TO (10)"
    }
}

fn number(ui: &mut egui::Ui, value: &mut Option<i64>, hint: &str) {
    number_field(ui, value, hint, 160.0);
}

pub(super) fn number_field(
    ui: &mut egui::Ui,
    value: &mut Option<i64>,
    hint: &str,
    width: f32,
) -> egui::Response {
    let mut text = value.map(|v| v.to_string()).unwrap_or_default();
    let ok = text.is_empty() || text.parse::<i64>().is_ok();
    let mut edit = TextEdit::singleline(&mut text)
        .desired_width(width)
        .hint_text(hint);
    if !ok {
        edit = edit.text_color(theme::palette(ui.ctx()).error);
    }
    let response = text_field(ui, edit);
    if response.changed() {
        if text.trim().is_empty() {
            *value = None;
        } else if let Ok(v) = text.trim().parse() {
            *value = Some(v);
        }
    }
    response
}

/// A sequence's fields; only a new sequence changes them (existing ones are renamed and
/// commented only).
pub(super) fn sequence_tab(
    ui: &mut egui::Ui,
    s: &mut SequenceDef,
    editing: &ObjectEditing,
    is_new: bool,
) {
    form_grid(ui, "sequence", |ui| {
        caption(ui, "Data type");
        optional_text(ui, &mut s.data_type, 160.0, "bigint");
        ui.end_row();
        caption(ui, "Start");
        ui.horizontal(|ui| {
            number(ui, &mut s.start, "1");
            if !is_new {
                theme::hint(ui, "For a restart: the next value stays the same");
            }
        });
        ui.end_row();
        caption(ui, "Increment");
        number(ui, &mut s.increment, "1");
        ui.end_row();
        caption(ui, "Minimum");
        number(ui, &mut s.min_value, "default");
        ui.end_row();
        caption(ui, "Maximum");
        number(ui, &mut s.max_value, "default");
        ui.end_row();
        caption(ui, "Cache");
        number(ui, &mut s.cache, "1");
        ui.end_row();
        check_field(ui, "Cycle", &mut s.cycle);
        ui.end_row();
        comment_row(ui, &mut s.comment, editing);
    });
}
