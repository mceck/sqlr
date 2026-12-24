//! Tells the person about an Approval that arrives while sqlr is in the background.
//!
//! The window comes to the front, and the Dock or taskbar asks for attention as well: the
//! system may refuse to hand over the focus (Wayland always, macOS and Windows at times).

use std::time::{Duration, Instant};

use egui::{UserAttentionType, ViewportCommand};

use crate::SqlrApp;

/// How long typing is ignored after the window came forward by itself. The person may be
/// typing in another app, and Enter, Space or Escape would deny the request unseen.
const KEY_GUARD: Duration = Duration::from_secs(1);

#[derive(Default)]
pub(crate) struct ApprovalAlert {
    /// A request arrived since the last tick.
    arrived: bool,
    /// The attention signal is on.
    signalled: bool,
    ignore_keys_until: Option<Instant>,
    /// The Dock request to cancel.
    #[cfg(target_os = "macos")]
    dock_request: Option<isize>,
}

impl ApprovalAlert {
    pub(crate) fn request_arrived(&mut self) {
        self.arrived = true;
    }
}

impl SqlrApp {
    /// Brings the window forward for a new request, and ends the attention signal when none
    /// is left. Runs with the window hidden too.
    pub(crate) fn approval_alert_tick(&mut self, ctx: &egui::Context) {
        let arrived = std::mem::take(&mut self.approval_alert.arrived);
        if self.pending_approvals.is_empty() {
            if std::mem::take(&mut self.approval_alert.signalled) {
                self.end_attention(ctx);
            }
            return;
        }
        let (focused, minimized) = ctx.input(|i| {
            let window = i.raw.viewport();
            (
                window.focused.unwrap_or(i.raw.focused),
                window.minimized == Some(true),
            )
        });
        if !arrived || focused {
            return;
        }
        if minimized {
            ctx.send_viewport_cmd(ViewportCommand::Minimized(false));
        }
        self.ask_attention(ctx);
        ctx.send_viewport_cmd(ViewportCommand::Focus);
        self.approval_alert.signalled = true;
        self.approval_alert.ignore_keys_until = Some(Instant::now() + KEY_GUARD);
    }

    fn ask_attention(&mut self, ctx: &egui::Context) {
        // winit cannot cancel a Dock request, nor raise the window when the app is hidden or
        // macOS refuses to activate it. The native menu exists only in the real binary, so
        // tests never touch the Dock.
        #[cfg(target_os = "macos")]
        if self.native_menu.is_some() {
            crate::native_menu::cancel_attention(self.approval_alert.dock_request.take());
            self.approval_alert.dock_request = crate::native_menu::request_attention();
            crate::native_menu::bring_to_front();
            return;
        }
        ctx.send_viewport_cmd(ViewportCommand::RequestUserAttention(
            UserAttentionType::Critical,
        ));
    }

    fn end_attention(&mut self, ctx: &egui::Context) {
        #[cfg(target_os = "macos")]
        if self.native_menu.is_some() {
            crate::native_menu::cancel_attention(self.approval_alert.dock_request.take());
            return;
        }
        ctx.send_viewport_cmd(ViewportCommand::RequestUserAttention(
            UserAttentionType::Reset,
        ));
    }

    /// Drops what was typed just after a request brought the window forward.
    pub fn filter_raw_input(&mut self, raw: &mut egui::RawInput) {
        let Some(until) = self.approval_alert.ignore_keys_until else {
            return;
        };
        if Instant::now() >= until {
            self.approval_alert.ignore_keys_until = None;
            return;
        }
        raw.events.retain(|event| {
            !matches!(
                event,
                egui::Event::Key { pressed: true, .. }
                    | egui::Event::Text(_)
                    | egui::Event::Ime(_)
                    | egui::Event::Paste(_)
                    | egui::Event::Cut
                    | egui::Event::Copy
            )
        });
    }

    #[doc(hidden)]
    pub fn end_approval_key_guard_for_tests(&mut self) {
        self.approval_alert.ignore_keys_until = Some(Instant::now());
    }
}
