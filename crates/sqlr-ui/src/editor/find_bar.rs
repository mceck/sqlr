//! The find bar (⌘F) and its replace row (⌥⌘F), above the editor's text so that it never
//! covers a match. It only collects input; the editor runs the [`FindAction`]s on its model.

use std::ops::Range;

use egui::{Id, Key, TextEdit, Ui};

use crate::editor::find::FindOptions;
use crate::theme::{Spacing, icons};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FindAction {
    /// The needle or an option changed: go to the match at or after the selection.
    Follow,
    Next,
    Previous,
    Replace,
    ReplaceAll,
    Close,
}

/// What a list of matches was found for: needle, options and text revision.
type MatchKey = (String, FindOptions, u64);

#[derive(Default)]
pub(crate) struct FindBar {
    pub(crate) open: bool,
    pub(crate) replace: bool,
    pub(crate) needle: String,
    pub(crate) replacement: String,
    pub(crate) opts: FindOptions,
    /// The matches of the needle in a revision of the text.
    pub(crate) matches: Option<(MatchKey, Vec<Range<usize>>)>,
    /// How many matches Replace all changed, and the text revision it left.
    pub(crate) replaced: Option<(usize, u64)>,
    focus_needle: bool,
    /// One of the bar's fields had keyboard focus in the last frame.
    focused: bool,
    /// The replacement was the last of them.
    in_replacement: bool,
}

impl FindBar {
    /// Opens the bar (with the replace row if `replace`), focusing the needle field with its
    /// text selected; a one-line selection becomes the needle.
    pub(crate) fn open(&mut self, replace: bool, selection: &str) {
        self.open = true;
        self.replace = replace;
        if !selection.is_empty() && !selection.contains('\n') {
            self.needle = selection.to_string();
        }
        self.focus_needle = true;
        self.replaced = None;
    }

    pub(crate) fn close(&mut self) {
        self.open = false;
        self.focused = false;
    }

    /// Shows the bar at the top of `ui`; returns what the user asked for. `matches` is the
    /// selected match (0 for none) and how many there are, when counted, in the text of
    /// `revision`.
    pub(crate) fn show(
        &mut self,
        ui: &mut Ui,
        id: Id,
        matches: Option<(usize, usize)>,
        revision: u64,
    ) -> Vec<FindAction> {
        let mut actions = Vec::new();
        if !self.open {
            return actions;
        }
        let needle_id = id.with("needle");
        let replace_id = id.with("replacement");
        let had_focus = self.focused;
        let mut now_focused = false;
        let mut pressed = false;
        let can_find = !self.needle.is_empty() && matches.is_none_or(|(_, n)| n > 0);
        let palette = crate::theme::palette(ui.ctx());
        // With both rows open the names are as wide as the longer one: the fields are in line.
        let label_width = if self.replace { 84.0 } else { 28.0 };
        let frame = egui::Frame::new()
            .fill(palette.bg_panel)
            .inner_margin(egui::Margin::symmetric(Spacing::M as i8, Spacing::S as i8));
        let bar = frame.show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            let field = |ui: &mut Ui, text: &mut String, id: Id| {
                let label = if id == needle_id {
                    "Find"
                } else {
                    "Replace with"
                };
                let label = ui
                    .allocate_ui_with_layout(
                        egui::vec2(label_width, ui.spacing().interact_size.y),
                        egui::Layout::left_to_right(egui::Align::Center),
                        |ui| {
                            ui.set_min_width(label_width);
                            ui.label(label)
                        },
                    )
                    .inner;
                // The rest of the first row takes about this much.
                let width = (ui.available_width() - 430.0).clamp(120.0, 260.0);
                crate::text_menu::text_edit(
                    ui,
                    TextEdit::singleline(text)
                        .id(id)
                        .desired_width(width)
                        .return_key(None),
                )
                .labelled_by(label.id)
            };
            ui.horizontal_wrapped(|ui| {
                let needle = field(ui, &mut self.needle, needle_id);
                if std::mem::take(&mut self.focus_needle) {
                    needle.request_focus();
                    crate::text_menu::select_all(ui.ctx(), needle_id, self.needle.chars().count());
                }
                if needle.has_focus() {
                    now_focused = true;
                    self.in_replacement = false;
                }
                let mut follow = needle.changed();
                for (button, action) in [
                    ((icons::MOVE_UP, "Previous"), FindAction::Previous),
                    ((icons::MOVE_DOWN, "Next"), FindAction::Next),
                ] {
                    let button = ui
                        .add_enabled_ui(can_find, |ui| {
                            icons::icon_button(ui, button.0, None, button.1)
                        })
                        .inner;
                    if button.clicked() {
                        actions.push(action);
                        pressed = true;
                    }
                }
                follow |= ui
                    .checkbox(&mut self.opts.case_sensitive, "Match case")
                    .clicked();
                follow |= ui
                    .checkbox(&mut self.opts.whole_word, "Whole word")
                    .clicked();
                if follow && !self.needle.is_empty() {
                    actions.push(FindAction::Follow);
                }
                if follow {
                    self.replaced = None;
                }
                pressed |= follow && !needle.changed();
                let replaced = self.replaced.filter(|(_, at)| *at == revision);
                let (count, none) = match (replaced, matches) {
                    (Some((n, _)), _) => (format!("{n} replaced"), false),
                    (None, None) => (String::new(), false),
                    (None, Some((_, 0))) => ("No results".to_string(), true),
                    (None, Some((0, 1))) => ("1 match".to_string(), false),
                    (None, Some((0, n))) => (format!("{n} matches"), false),
                    (None, Some((i, n))) => (format!("{i} of {n}"), false),
                };
                if !count.is_empty() {
                    let color = if none {
                        palette.error
                    } else {
                        palette.text_muted
                    };
                    let count = egui::RichText::new(count).small().color(color);
                    ui.add(egui::Label::new(count).extend());
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if icons::icon_button(ui, icons::CLOSE, None, "Close find").clicked() {
                        actions.push(FindAction::Close);
                    }
                });
            });
            if self.replace {
                ui.horizontal_wrapped(|ui| {
                    let field = field(ui, &mut self.replacement, replace_id);
                    if field.has_focus() {
                        now_focused = true;
                        self.in_replacement = true;
                    }
                    for (label, action) in [
                        ("Replace", FindAction::Replace),
                        ("Replace all", FindAction::ReplaceAll),
                    ] {
                        let button = ui.add_enabled(can_find, egui::Button::new(label));
                        if button.clicked() {
                            actions.push(action);
                            // After Replace all the editor takes it.
                            pressed |= action == FindAction::Replace;
                        }
                    }
                });
            }
        });
        let line = bar.response.rect;
        ui.painter().hline(
            line.x_range(),
            line.bottom(),
            egui::Stroke::new(1.0, palette.border),
        );
        if pressed {
            let id = if self.in_replacement && self.replace {
                replace_id
            } else {
                needle_id
            };
            ui.memory_mut(|m| m.request_focus(id));
        }
        // Keys typed into the bar's fields. egui drops a field's focus on Esc before the
        // frame runs, so Esc counts when a field had focus in the last frame.
        let keymap = crate::keymap::ui_keymap(ui.ctx());
        if now_focused || had_focus {
            ui.ctx().input_mut(|i| {
                if i.consume_key(egui::Modifiers::SHIFT, Key::Enter)
                    || keymap.consume(i, sqlr_core::ActionId::FindPrevious)
                {
                    actions.push(FindAction::Previous);
                }
                if i.consume_key(egui::Modifiers::NONE, Key::Enter) {
                    actions.push(if self.in_replacement {
                        FindAction::Replace
                    } else {
                        FindAction::Next
                    });
                }
                if keymap.consume(i, sqlr_core::ActionId::FindNext) {
                    actions.push(FindAction::Next);
                }
                if keymap.consume(i, sqlr_core::ActionId::Replace) {
                    self.replace = true;
                }
                if keymap.consume(i, sqlr_core::ActionId::Find) {
                    self.focus_needle = true;
                }
                if i.consume_key(egui::Modifiers::NONE, Key::Escape) {
                    actions.push(FindAction::Close);
                }
            });
        }
        self.focused = now_focused;
        actions
    }
}
