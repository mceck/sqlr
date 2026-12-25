//! Controls of the preferences window: one editor per setting type and the marker of an
//! overridden value. They edit a [`SettingValue`] and know nothing about where it is stored.

use egui::{DragValue, Ui};
use sqlr_core::{SettingDef, SettingKind, SettingValue};

use crate::theme::{self, Spacing, icons};

/// What the number of decimals shows for -1.
const ALL_DECIMALS: &str = "All";

/// Edits `value` with the control the setting's type calls for. Returns whether it changed.
pub fn setting_editor(ui: &mut Ui, def: &SettingDef, value: &mut SettingValue) -> bool {
    let mut changed = false;
    match (def.kind, &mut *value) {
        (SettingKind::Bool, SettingValue::Bool(b)) => {
            // The label belongs to the box, so a screen reader names it.
            changed |= ui.checkbox(b, def.label).changed();
        }
        (SettingKind::Int { min, max }, SettingValue::Int(i)) => {
            let limited = def.id == "grid.row_cap" || def.id.ends_with("memory_mib");
            let id = ui.make_persistent_id(("last_limit", def.id));
            let mut unlimited = limited && *i == 0;
            let speed = ((*i).unsigned_abs() as f64 * 0.01).max(1.0);
            changed |= ui
                .add_enabled_ui(!unlimited, |ui| {
                    ui.add_sized(
                        egui::vec2(100.0, ui.spacing().interact_size.y),
                        // -1 stands for the number as it comes.
                        DragValue::new(i)
                            .range(min..=max)
                            .speed(speed)
                            .custom_formatter(move |n, _| match n as i64 {
                                -1 if min == -1 => ALL_DECIMALS.to_string(),
                                n => n.to_string(),
                            })
                            .custom_parser(move |s| match s.trim() {
                                s if min == -1 && s.eq_ignore_ascii_case(ALL_DECIMALS) => {
                                    Some(-1.0)
                                }
                                s => s.parse().ok(),
                            }),
                    )
                })
                .inner
                .changed();
            if def.id.ends_with("memory_mib") {
                ui.label("MiB")
                    .on_hover_text("One mebibyte is 1,048,576 bytes");
            }
            if limited && ui.checkbox(&mut unlimited, "No limit").changed() {
                if unlimited {
                    ui.ctx().data_mut(|d| d.insert_temp(id, *i));
                    *i = 0;
                } else {
                    *i = ui
                        .ctx()
                        .data(|d| d.get_temp::<i64>(id))
                        .unwrap_or_else(|| def.default.as_i64().max(1));
                }
                changed = true;
            }
        }
        (SettingKind::Float { min, max, step }, SettingValue::Float(f)) => {
            if def.id == "appearance.ui_scale" {
                // The usual zoom steps, then the exact value: tighter gaps keep them on one
                // line within the settings row.
                ui.spacing_mut().item_spacing.x = Spacing::S;
                for pct in [75, 100, 125, 150, 200] {
                    let scale = f64::from(pct) / 100.0;
                    let selected = (*f - scale).abs() < 0.001;
                    if theme::segment(ui, selected, &format!("{pct}%")).clicked() {
                        *f = scale;
                        changed = true;
                    }
                }
            }
            let decimals = if step >= 1.0 {
                0
            } else if step < 0.1 {
                2
            } else {
                1
            };
            let value = DragValue::new(f)
                .range(min..=max)
                .speed(step)
                .fixed_decimals(decimals);
            changed |= if def.id == "appearance.ui_scale" {
                // One group: it goes to the next line whole, with the name beside the value.
                let height = ui.spacing().interact_size.y;
                ui.allocate_ui_with_layout(
                    egui::vec2(110.0, height),
                    egui::Layout::left_to_right(egui::Align::Center),
                    |ui| {
                        ui.label("Custom");
                        ui.add(value)
                    },
                )
                .inner
                .changed()
            } else {
                ui.add(value).changed()
            };
        }
        (SettingKind::Text, SettingValue::Text(s))
        | (SettingKind::Path { .. }, SettingValue::Path(s)) => {
            if def.id.starts_with("drivers.") && def.id.ends_with(".properties") {
                changed |= properties_editor(ui, def.id, s);
            } else if def.id.starts_with("formats.") {
                let (placeholder, presets): (&str, &[(&str, &str)]) = match def.id {
                    "formats.date" => (
                        "Server format",
                        &[
                            ("ISO · 2026-10-25", "%Y-%m-%d"),
                            ("European · 25/10/2026", "%d/%m/%Y"),
                            ("US · 10/25/2026", "%m/%d/%Y"),
                        ],
                    ),
                    "formats.time" => (
                        "Server format",
                        &[
                            ("24 hour · 14:35:20", "%H:%M:%S"),
                            ("Short · 14:35", "%H:%M"),
                            ("12 hour · 02:35 PM", "%I:%M %p"),
                        ],
                    ),
                    "formats.timestamptz" => (
                        "Server format (UTC)",
                        &[
                            ("ISO with zone", "%Y-%m-%d %H:%M:%S %:z"),
                            ("European with zone", "%d/%m/%Y %H:%M:%S %:z"),
                        ],
                    ),
                    _ => (
                        "Server format",
                        &[
                            ("ISO date and time", "%Y-%m-%d %H:%M:%S"),
                            ("European date and time", "%d/%m/%Y %H:%M:%S"),
                        ],
                    ),
                };
                changed |= crate::text_edit(
                    ui,
                    egui::TextEdit::singleline(s)
                        .hint_text(placeholder)
                        .desired_width(170.0),
                )
                .changed();
                let response = egui::ComboBox::from_id_salt(("format_preset", def.id))
                    .selected_text("Presets")
                    .width(78.0)
                    .show_ui(ui, |ui| {
                        if ui.selectable_label(s.is_empty(), "Server format").clicked() {
                            s.clear();
                            changed = true;
                        }
                        for (name, pattern) in presets {
                            if ui.selectable_label(s == pattern, *name).clicked() {
                                *s = pattern.to_string();
                                changed = true;
                            }
                        }
                    })
                    .response;
                response.widget_info(|| {
                    egui::WidgetInfo::labeled(
                        egui::WidgetType::ComboBox,
                        true,
                        if def.id == "formats.date" {
                            "Date presets"
                        } else {
                            "Format presets"
                        },
                    )
                });
            } else {
                // An empty driver property is not sent.
                let hint = match def.id {
                    id if id.starts_with("drivers.sqlite.") => "SQLite's default",
                    id if id.starts_with("drivers.") => "Server default",
                    _ => "",
                };
                let field = egui::TextEdit::singleline(s)
                    .hint_text(hint)
                    .desired_width(200.0);
                changed |= crate::text_edit(ui, field).changed();
            }
        }
        (SettingKind::Choice(options), SettingValue::Choice(current)) => {
            for (id, label) in options {
                if theme::segment(ui, current == id, label).clicked() && current != id {
                    *current = (*id).to_string();
                    changed = true;
                }
            }
        }
        (SettingKind::Color, SettingValue::Color(c)) => {
            for (name, preset) in ACCENTS {
                if crate::form::color_dot(ui, name, preset, *c == preset).clicked() && *c != preset
                {
                    *c = preset;
                    changed = true;
                }
            }
            let custom = ui.color_edit_button_srgb(c);
            custom.widget_info(|| {
                egui::WidgetInfo::labeled(egui::WidgetType::ColorButton, true, "Custom color")
            });
            changed |= custom.on_hover_text("Custom color").changed();
        }
        // A value of the wrong type is replaced by the default, which the caller stores.
        _ => {
            *value = def.default.clone();
            changed = true;
        }
    }
    changed
}

/// Accents that go with both themes, the built-in one first.
const ACCENTS: [(&str, [u8; 3]); 7] = [
    ("Blue", theme::Palette::DEFAULT_ACCENT),
    ("Teal", [0x0E, 0x8A, 0x92]),
    ("Green", [0x2F, 0x8F, 0x4E]),
    ("Orange", [0xD0, 0x6A, 0x1B]),
    ("Red", [0xD6, 0x45, 0x45]),
    ("Pink", [0xC8, 0x4A, 0x9A]),
    ("Purple", [0x85, 0x5F, 0xE0]),
];

/// The dot beside a value that is set at the level being edited.
pub fn override_dot(ui: &mut Ui, tooltip: &str) {
    let p = theme::palette(ui.ctx());
    theme::dot(ui, p.accent, "Changed here").on_hover_text(tooltip);
}

#[derive(Clone)]
struct PropertyDraft {
    source: String,
    pending: Option<String>,
    rows: Vec<(String, String)>,
}

fn properties_editor(ui: &mut Ui, key: &str, text: &mut String) -> bool {
    let id = ui.make_persistent_id(("property_editor", key));
    let stored = ui.ctx().data_mut(|d| d.get_temp::<PropertyDraft>(id));
    let mut draft = match stored {
        Some(draft) if draft.source == *text || draft.pending.as_deref() == Some(text.as_str()) => {
            draft
        }
        _ => {
            let rows = serde_json::from_str::<std::collections::BTreeMap<String, String>>(text)
                .unwrap_or_default()
                .into_iter()
                .collect();
            PropertyDraft {
                source: text.clone(),
                pending: None,
                rows,
            }
        }
    };
    if draft.pending.as_deref() == Some(text.as_str()) {
        draft.source = text.clone();
        draft.pending = None;
    }
    let mut changed = false;
    let mut remove = None;
    ui.vertical(|ui| {
        for (index, (name, value)) in draft.rows.iter_mut().enumerate() {
            ui.horizontal(|ui| {
                changed |= crate::text_edit(
                    ui,
                    egui::TextEdit::singleline(name)
                        .id_salt((id, index, "key"))
                        .hint_text("Property")
                        .desired_width(115.0),
                )
                .changed();
                changed |= crate::text_edit(
                    ui,
                    egui::TextEdit::singleline(value)
                        .id_salt((id, index, "value"))
                        .hint_text("Value")
                        .desired_width(145.0),
                )
                .changed();
                if icons::icon_button(ui, icons::DELETE, None, "Remove property").clicked() {
                    remove = Some(index);
                }
            });
        }
        if ui.button("Add property").clicked() {
            draft.rows.push((String::new(), String::new()));
        }
    });
    if let Some(index) = remove {
        draft.rows.remove(index);
        changed = true;
    }
    let mut names = std::collections::HashSet::new();
    let valid = draft
        .rows
        .iter()
        .all(|(key, _)| !key.trim().is_empty() && names.insert(key.trim()));
    if changed && valid {
        let map: std::collections::BTreeMap<_, _> = draft
            .rows
            .iter()
            .map(|(k, v)| (k.trim(), v.as_str()))
            .collect();
        *text = serde_json::to_string(&map).expect("string properties serialize");
        draft.pending = Some(text.clone());
    } else if !valid && draft.rows.iter().any(|(k, _)| !k.is_empty()) {
        ui.colored_label(
            theme::palette(ui.ctx()).warning,
            "Use a unique name for each property",
        );
    }
    ui.ctx().data_mut(|d| d.insert_temp(id, draft));
    changed && valid
}

#[cfg(test)]
mod color_tests {
    use super::*;
    use egui_kittest::kittest::Queryable;

    #[test]
    fn an_accent_is_one_click_and_reads_in_both_themes() {
        for (name, rgb) in ACCENTS {
            for base in [theme::Palette::dark(), theme::Palette::light()] {
                let [r, g, b] = rgb;
                let chosen = egui::Color32::from_rgb(r, g, b);
                assert_eq!(base.with_accent(rgb).accent, chosen, "{name}");
            }
        }
        let def = sqlr_core::setting_def("appearance.accent").unwrap();
        let mut h = egui_kittest::Harness::new_ui_state(
            |ui, value: &mut SettingValue| {
                ui.horizontal(|ui| setting_editor(ui, def, value));
            },
            def.default.clone(),
        );
        h.get_by_label("Custom color");
        h.get_by_label("Teal").click();
        h.run_steps(2);
        assert_eq!(*h.state(), SettingValue::Color([0x0E, 0x8A, 0x92]));
    }
}
