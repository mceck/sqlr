//! The About window, where there is no system panel for it.

use sqlr_ui::theme::{self, Spacing, icons};

use crate::app::SqlrApp;

impl SqlrApp {
    /// About sqlr: the system panel with the macOS menu bar, a window of its own elsewhere.
    pub(crate) fn show_about(&mut self) {
        #[cfg(target_os = "macos")]
        if self.native_menu.is_some() {
            crate::native_menu::show_about();
            return;
        }
        self.about_open = true;
    }

    pub(crate) fn about_ui(&mut self, ctx: &egui::Context) {
        if !self.about_open {
            return;
        }
        let response = theme::Dialog::new("about", icons::CONNECTED, "About sqlr")
            .width(400.0)
            .show(ctx, |d| {
                d.body(|ui| {
                    ui.horizontal(|ui| {
                        if let Some(texture) = crate::icon::logo_texture(ui.ctx()) {
                            let size = egui::vec2(64.0, 64.0);
                            ui.image(egui::load::SizedTexture::new(texture, size));
                            ui.add_space(Spacing::M);
                        }
                        ui.vertical(|ui| {
                            ui.strong("sqlr");
                            ui.label(concat!("Version ", env!("CARGO_PKG_VERSION")));
                            theme::hint(ui, "A lightweight, fast, universal database client.");
                            theme::hint(ui, "Native Rust + egui · MIT License");
                        });
                    });
                });
                d.footer(|f| f.cancel_as("Close"));
            });
        self.about_open = !response.closed;
    }
}
