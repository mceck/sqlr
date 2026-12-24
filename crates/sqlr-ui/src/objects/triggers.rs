//! The Triggers sub-tab and the form of a standalone trigger.

use egui::TextEdit;
use sqlr_core::{EditingForms, SqlSyntax, TableRef, TriggerDef};

use super::indexes::table_row;
use super::{
    ObjectEditorContext, caption, check_field, choice, code_editor, expr_field, focus_new_part,
    form_grid, master_detail, part_name, take_new_part_focus, text_field,
};
use crate::theme::{Spacing, icons};

pub(super) fn new_trigger(table: &TableRef, name: String) -> TriggerDef {
    TriggerDef {
        name,
        table: table.clone(),
        timing: "BEFORE".into(),
        events: vec!["INSERT".into()],
        for_each_row: true,
        condition: None,
        body: String::new(),
    }
}

pub(super) fn triggers_tab(
    ui: &mut egui::Ui,
    triggers: &mut Vec<TriggerDef>,
    table: &TableRef,
    selected: &mut Option<usize>,
    forms: &EditingForms,
    syntax: &SqlSyntax,
) {
    ui.horizontal(|ui| {
        if icons::add_button(ui, "Add trigger").clicked() {
            let name = part_name(&table.name, "trigger", |n| {
                triggers.iter().any(|t| t.name == n)
            });
            focus_new_part(ui);
            triggers.push(new_trigger(table, name));
            *selected = Some(triggers.len() - 1);
        }
        if icons::delete_button(ui, selected.is_some(), "Delete trigger").clicked()
            && let Some(i) = selected.take()
        {
            triggers.remove(i);
        }
    });
    ui.add_space(Spacing::S);
    let names: Vec<String> = triggers
        .iter()
        .map(|t| format!("{} ({} {})", t.name, t.timing, t.events.join(" OR ")))
        .collect();
    master_detail(ui, "triggers", &names, selected, "No triggers", |ui, i| {
        trigger_form(ui, &mut triggers[i], forms, syntax, "trigger", |ui, t| {
            caption(ui, "Name");
            let name = text_field(ui, TextEdit::singleline(&mut t.name).desired_width(240.0));
            take_new_part_focus(ui, &name, &t.name);
        });
    });
}

pub(super) fn trigger_form(
    ui: &mut egui::Ui,
    t: &mut TriggerDef,
    forms: &EditingForms,
    syntax: &SqlSyntax,
    id: &str,
    head: impl FnOnce(&mut egui::Ui, &mut TriggerDef),
) {
    form_grid(ui, id, |ui| {
        head(ui, t);
        ui.end_row();
        caption(ui, "Timing");
        choice(
            ui,
            (id, "timing"),
            &mut t.timing,
            &forms.trigger_timings,
            None,
        );
        ui.end_row();
        let single = forms.trigger_single_event;
        caption(ui, if single { "Event" } else { "Events" });
        ui.horizontal(|ui| {
            for event in &forms.trigger_events {
                let mut on = t.events.iter().any(|e| e.eq_ignore_ascii_case(event));
                if single {
                    if ui.radio(on, event).clicked() {
                        t.events = vec![event.clone()];
                    }
                } else if ui.checkbox(&mut on, event).changed() {
                    if on {
                        t.events.push(event.to_string());
                    } else {
                        t.events.retain(|e| !e.eq_ignore_ascii_case(event));
                    }
                }
            }
            // Events the checkboxes do not name (`UPDATE OF a`) stay as written.
            for other in t.events.iter().filter(|e| {
                !forms
                    .trigger_events
                    .iter()
                    .any(|k| e.eq_ignore_ascii_case(k))
            }) {
                caption(ui, other);
            }
        });
        ui.end_row();
        if forms.trigger_per_statement || !t.for_each_row {
            check_field(ui, "For each row", &mut t.for_each_row);
            ui.end_row();
        }
        if forms.trigger_when || t.condition.is_some() {
            caption(ui, "When");
            expr_field(ui, &mut t.condition, syntax, 360.0, "condition expression");
            ui.end_row();
        }
    });
    ui.add_space(Spacing::S);
    caption(ui, "Action");
    code_editor(ui, &mut t.body, syntax, 8, &forms.trigger_action);
}

/// A standalone trigger: its table (chosen while it is new) and its fields. The editor's
/// name line has its name.
pub(super) fn trigger_object_tab(
    ui: &mut egui::Ui,
    t: &mut TriggerDef,
    forms: &EditingForms,
    ctx: &ObjectEditorContext,
    is_new: bool,
) {
    trigger_form(ui, t, forms, &ctx.syntax, "trigger_object", |ui, t| {
        table_row(ui, "trigger_table_pick", &mut t.table, ctx, is_new);
    });
}
