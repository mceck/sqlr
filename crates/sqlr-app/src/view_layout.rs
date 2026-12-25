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
