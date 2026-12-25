//! The size of the window and of the panels around the tabs, kept with the open tabs from
//! one start to the next.
use std::path::Path;

/// What the user arranged. A size that was never seen is `None` and takes its default.
#[derive(Clone, Copy, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub(crate) struct ViewLayout {
    /// The window's inner size in logical pixels, whatever the UI scale.
    pub window: Option<[f32; 2]>,
    pub maximized: bool,
    pub explorer: Option<f32>,
    pub value: Option<f32>,
    pub history: Option<f32>,
    pub terminal: Option<f32>,
    pub show_value: bool,
    pub show_history: bool,
}

/// The smallest window everything fits in, in points at any UI scale.
pub const MIN_WINDOW: [f32; 2] = [640.0, 400.0];

/// Keeps the window's minimum at [`MIN_WINDOW`] points when the UI scale changes: it is set
/// in pixels, so at 200% the one of 100% would leave a dialog's buttons out of the window.
/// A screen with less room than that sets the limit instead.
pub(crate) fn follow_scale(ctx: &egui::Context, applied: &mut Option<f32>) {
    let zoom = ctx.zoom_factor();
    if *applied == Some(zoom) {
        return;
    }
    *applied = Some(zoom);
    let mut min = egui::Vec2::from(MIN_WINDOW);
    if let Some(screen) = ctx.input(|i| i.viewport().monitor_size)
        && screen.min_elem() > 1.0
    {
        min = min.min(screen * 0.9);
    }
    ctx.send_viewport_cmd(egui::ViewportCommand::MinInnerSize(min));
}

impl ViewLayout {
    /// Notes the window's size. One that is maximized or full screen says nothing about
    /// the size to go back to.
    pub fn note_window(&mut self, ctx: &egui::Context) {
        let (size, scale, maximized, fullscreen) = ctx.input(|i| {
            let v = i.viewport();
            let native = v.native_pixels_per_point.unwrap_or(i.pixels_per_point);
            (
                v.inner_rect.map(|r| r.size()),
                i.pixels_per_point / native,
                v.maximized.unwrap_or(false),
                v.fullscreen.unwrap_or(false),
            )
        });
        if fullscreen {
            return;
        }
        self.maximized = maximized;
        if let Some(size) = size.filter(|s| !maximized && s.x >= 1.0 && s.y >= 1.0) {
            self.window = Some([(size.x * scale).round(), (size.y * scale).round()]);
        }
    }

    /// The bits that tell two layouts apart when deciding whether to write them.
    pub fn mark(&self) -> impl std::hash::Hash + use<> {
        let px = |v: Option<f32>| v.map(|v| v.round() as i32);
        (
            self.window.map(|[w, h]| (w as i32, h as i32)),
            self.maximized,
            [self.explorer, self.value, self.history, self.terminal].map(px),
            self.show_value,
            self.show_history,
        )
    }
}

/// The size of the last window of `data_dir`, and whether it was maximized, for opening
/// the next one. It is read before the app exists, so any problem just means the default.
pub fn last_window(data_dir: &Path) -> Option<([f32; 2], bool)> {
    let view = crate::open_tabs::read_view(data_dir)?;
    let sane = |v: f32| v.is_finite() && (1.0..=20_000.0).contains(&v);
    let size = view.window.filter(|s| s.iter().all(|v| sane(*v)))?;
    Some((size, view.maximized))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_smallest_window_grows_with_the_ui_scale() {
        let ctx = egui::Context::default();
        let mut applied = None;
        let mut frame = |screen: Option<egui::Vec2>| {
            let mut input = egui::RawInput::default();
            let root = input.viewports.entry(egui::ViewportId::ROOT).or_default();
            root.native_pixels_per_point = Some(2.0);
            root.monitor_size = screen;
            let mut output = ctx.run_ui(input, |ui| follow_scale(ui.ctx(), &mut applied));
            output.textures_delta.clear();
            let commands = &output.viewport_output[&egui::ViewportId::ROOT].commands;
            let sent = commands.iter().find_map(|c| match c {
                egui::ViewportCommand::MinInnerSize(size) => Some(*size),
                _ => None,
            });
            sent.map(|size| size * ctx.zoom_factor())
        };
        assert_eq!(frame(None), Some(egui::vec2(640.0, 400.0)));
        assert_eq!(frame(None), None, "said once");
        ctx.set_zoom_factor(2.0);
        assert_eq!(frame(None), Some(egui::vec2(1280.0, 800.0)));
        ctx.set_zoom_factor(1.5);
        let small = Some(egui::vec2(600.0, 400.0));
        assert_eq!(frame(small), Some(egui::vec2(810.0, 540.0)));
    }

    #[test]
    fn a_damaged_size_opens_the_default_window() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(last_window(dir.path()), None);
        for (view, expected) in [
            (r#"{"window":[900,700]}"#, Some(([900.0, 700.0], false))),
            (r#"{"window":[0,700]}"#, None),
            (r#"{"window":"big"}"#, None),
        ] {
            let text = format!(r#"{{"active":null,"tabs":[],"view":{view}}}"#);
            std::fs::write(dir.path().join("open-tabs.json"), text).unwrap();
            assert_eq!(last_window(dir.path()), expected, "{view}");
        }
    }
}
