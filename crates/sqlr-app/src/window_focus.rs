//! Keeps egui's window focus in step with AppKit.
//!
//! On macOS egui-winit does not trust the value of winit's focus event and asks the window
//! whether it is key when the event arrives (winit#4371). A window that becomes key only
//! after that event, as on the first launch of a newly installed bundle while macOS checks
//! it, leaves egui believing it has no focus: text fields draw no caret, and
//! `Response::has_focus` is false for every widget. The frame hook corrects the flag.

/// Marks `raw` focused when the app's window is key but egui was told otherwise.
pub fn correct(raw: &mut egui::RawInput, window_is_key: bool) {
    if window_is_key {
        raw.focused = true;
    }
}

/// Corrects `raw` from the window AppKit reports as key; does nothing elsewhere.
pub fn hook(raw: &mut egui::RawInput) {
    #[cfg(target_os = "macos")]
    if !raw.focused {
        correct(raw, crate::native_menu::main_window_is_key());
    }
    #[cfg(not(target_os = "macos"))]
    let _ = raw;
}

/// Gives the keyboard back to the editor or the grid after a click on the toolbar or its
/// menus, and after a dialog: egui takes it from them on the press, and a click on Run, a
/// menu command or a closed dialog is not a reason to click the text again.
#[derive(Default)]
pub(crate) struct WorkFocus {
    taken_from: Option<egui::Id>,
    /// Given back in this frame, before the widget is drawn.
    given_back: Option<egui::Id>,
    /// Who had the keyboard when no dialog was open, for when the last one closes.
    outside: Option<egui::Id>,
    /// A dialog was open in the last frame.
    modal: bool,
}

impl WorkFocus {
    /// At the start of a frame, before any widget sees the press.
    pub(crate) fn begin(&mut self, ctx: &egui::Context) {
        let focused = ctx.memory(|m| m.focused());
        let modal = ctx.memory(|m| m.top_modal_layer()).is_some();
        let closed = std::mem::replace(&mut self.modal, modal) && !modal;
        if closed && focused.is_none() {
            self.taken_from = self.outside.take();
            self.restore(ctx);
            return;
        }
        if !modal {
            self.outside = focused.or(self.taken_from);
        }
        let (pressed, down) = ctx.input(|i| {
            let at = i
                .pointer
                .any_pressed()
                .then(|| i.pointer.interact_pos())
                .flatten();
            (at, i.pointer.any_down())
        });
        if let Some(at) = pressed {
            let menu_open = egui::Popup::is_any_open(ctx);
            if at.y > sqlr_ui::theme::Spacing::TOOLBAR && !menu_open {
                self.taken_from = None;
            } else if focused.is_some() {
                self.taken_from = focused;
            }
            return;
        }
        if focused.is_some() || modal {
            if focused != self.taken_from {
                self.taken_from = None;
            }
        } else if !down && !egui::Popup::is_any_open(ctx) {
            self.restore(ctx);
        }
    }

    /// The keyboard went elsewhere on purpose: nobody gets it back.
    pub(crate) fn forget(&mut self) {
        self.taken_from = None;
        self.outside = None;
    }

    /// Now, for a menu command that is a key press in the widget the click took the focus
    /// from.
    pub(crate) fn restore(&mut self, ctx: &egui::Context) {
        if let Some(id) = self.taken_from.take()
            && ctx.memory(|m| m.focused()).is_none()
        {
            ctx.memory_mut(|m| m.request_focus(id));
            self.given_back = Some(id);
        }
    }

    /// At the end of a frame. The same click may have taken the widget away (a panel it
    /// closed): egui keeps a focus asked for in this frame, and the accessibility tree would
    /// name a widget it does not hold, on which its consumers panic.
    pub(crate) fn end(&mut self, ctx: &egui::Context) {
        if let Some(id) = self.given_back.take()
            && !ctx.viewport(|v| v.this_pass.widgets.contains(id))
        {
            ctx.memory_mut(|m| m.surrender_focus(id));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::correct;

    #[test]
    fn a_key_window_is_focused_even_when_egui_was_told_otherwise() {
        let mut raw = egui::RawInput {
            focused: false,
            ..Default::default()
        };
        correct(&mut raw, true);
        assert!(raw.focused);
    }

    #[test]
    fn a_window_that_is_not_key_keeps_what_egui_was_told() {
        for told in [false, true] {
            let mut raw = egui::RawInput {
                focused: told,
                ..Default::default()
            };
            correct(&mut raw, false);
            assert_eq!(raw.focused, told);
        }
    }
}
