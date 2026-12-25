//! A combo box over a list of any length: past a dozen names it has a filter, and only as
//! many matches as one can read are drawn.

use egui::{ComboBox, Key, Modifiers, PopupCloseBehavior, TextEdit};

use crate::theme::{self, Spacing};

/// With fewer names than this, all are in sight and a filter would only be in the way.
const FILTER_FROM: usize = 12;
/// The height of the list.
const LIST_HEIGHT: f32 = 280.0;
/// The matches drawn at once.
const SHOWN: usize = 200;

/// What was chosen in a [`name_picker`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Picked {
    /// The name at this position.
    Name(usize),
    /// The group at this position, whose names the caller loads. The list stays open.
    Group(usize),
}

/// Names that are not loaded yet, offered under the list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PickerGroup {
    pub name: String,
    pub loading: bool,
}

/// The list and what stands around it.
#[derive(Clone, Copy, Debug, Default)]
pub struct PickerText<'a> {
    /// The text of the closed box.
    pub shown: &'a str,
    /// What to say when there is no name at all.
    pub empty: &'a str,
    /// The title over the groups.
    pub groups: &'a str,
}

#[derive(Clone, Default)]
struct PickerState {
    filter: String,
    /// The match the arrow keys are on.
    at: usize,
    /// The filter took the keyboard when it appeared.
    focused: bool,
    /// The list keeps its whole height, whatever is in it.
    steady: bool,
}

/// A combo box of `names`, called only while it is open. Typing filters them, the arrows
/// move and Enter chooses.
pub fn name_picker(
    ui: &mut egui::Ui,
    id: impl std::hash::Hash + std::fmt::Debug,
    text: PickerText,
    width: f32,
    names: impl FnOnce() -> Vec<String>,
    groups: &[PickerGroup],
) -> (egui::Response, Option<Picked>) {
    let id = ui.make_persistent_id(id);
    let mut picked = None;
    let combo = ComboBox::from_id_salt(id)
        .selected_text(text.shown)
        .width(width)
        .height(340.0)
        .truncate()
        .close_behavior(PopupCloseBehavior::CloseOnClickOutside)
        .show_ui(ui, |ui| {
            ui.set_max_width(width.max(280.0));
            picked = list(ui, id, text, &names(), groups);
            if let Some(Picked::Name(_)) = picked {
                ui.close();
            }
        });
    if combo.inner.is_none() || matches!(picked, Some(Picked::Name(_))) {
        ui.data_mut(|d| d.remove::<PickerState>(id));
    }
    (combo.response, picked)
}

fn list(
    ui: &mut egui::Ui,
    id: egui::Id,
    text: PickerText,
    names: &[String],
    groups: &[PickerGroup],
) -> Option<Picked> {
    let state = ui.data(|d| d.get_temp::<PickerState>(id));
    let first_frame = state.is_none();
    let mut state = state.unwrap_or_default();
    let mut picked = None;
    let mut moved = false;
    let filtered = names.len() + groups.len() >= FILTER_FROM;
    if filtered {
        // Before the field sees them: it would move its caret.
        let (down, up) = ui.input_mut(|i| {
            (
                i.consume_key(Modifiers::NONE, Key::ArrowDown),
                i.consume_key(Modifiers::NONE, Key::ArrowUp),
            )
        });
        moved = down || up;
        if down {
            state.at += 1;
        }
        if up {
            state.at = state.at.saturating_sub(1);
        }
        let field = crate::text_menu::text_edit(
            ui,
            TextEdit::singleline(&mut state.filter)
                .hint_text("Type to filter")
                .desired_width(f32::INFINITY),
        );
        if !std::mem::replace(&mut state.focused, true) {
            field.request_focus();
        }
        if field.changed() {
            state.at = 0;
        }
        ui.add_space(Spacing::XS);
    }
    let filter = state.filter.trim().to_lowercase();
    let matches = |name: &str| filter.is_empty() || name.to_lowercase().contains(&filter);
    let found: Vec<usize> = (0..names.len()).filter(|&i| matches(&names[i])).collect();
    let mut others: Vec<usize> = (0..groups.len())
        .filter(|&i| matches(&groups[i].name))
        .collect();
    let none = found.is_empty() && others.is_empty();
    if none {
        // The name can be in one of those not loaded.
        others = (0..groups.len()).collect();
    }
    let shown = found.len().min(SHOWN);
    state.at = state.at.min((shown + others.len()).saturating_sub(1));
    let enter = ui.input(|i| i.key_pressed(Key::Enter)) && !first_frame;
    let marked = !filter.is_empty() || state.at > 0;
    egui::ScrollArea::vertical()
        .max_height(LIST_HEIGHT)
        .show(ui, |ui| {
            // A popup never grows past its first size: a list that can get longer has the
            // whole room from the start.
            if filtered || !groups.is_empty() || state.steady {
                state.steady = true;
                ui.set_min_height(LIST_HEIGHT);
            }
            if names.is_empty() && !text.empty.is_empty() {
                theme::hint(ui, text.empty);
            } else if none && groups.is_empty() {
                theme::hint(ui, "No matches");
            } else if none {
                theme::hint(ui, "No matches in the tables loaded");
            }
            for (row, &i) in found.iter().take(shown).enumerate() {
                let on = marked && row == state.at;
                let choice = ui.selectable_label(on || names[i] == text.shown, &names[i]);
                if on && moved {
                    choice.scroll_to_me(None);
                }
                if choice.clicked() || on && enter {
                    picked = Some(Picked::Name(i));
                }
            }
            if found.len() > shown {
                let left = found.len() - shown;
                theme::hint(ui, &format!("…and {left} more: type to filter"));
            }
            if !others.is_empty() {
                ui.separator();
                ui.horizontal(|ui| {
                    ui.add_space(ui.spacing().button_padding.x);
                    theme::hint(ui, text.groups);
                });
            }
            for (row, &i) in others.iter().enumerate() {
                let on = marked && shown + row == state.at;
                let group = &groups[i];
                ui.horizontal(|ui| {
                    let choice = ui.selectable_label(on, format!("{}…", group.name));
                    if on && moved {
                        choice.scroll_to_me(None);
                    }
                    if group.loading {
                        ui.spinner();
                    } else if choice.clicked() || on && enter {
                        picked = Some(Picked::Group(i));
                    }
                });
            }
        });
    if let Some(Picked::Group(_)) = picked {
        // Its names come into the list above, under the same filter: they start with its name.
        state.at = 0;
    }
    ui.data_mut(|d| d.insert_temp(id, state));
    picked
}
