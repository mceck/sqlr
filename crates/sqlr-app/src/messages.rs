//! The Messages tab of a run: each statement's outcome and timing, server notices and
//! transaction notes, with their time and level, and a button that copies them.

use egui::RichText;
use sqlr_engine::{MessageLevel, RunMessage};
use sqlr_ui::format_when;
use sqlr_ui::theme::{self, Spacing};

fn level_name(level: MessageLevel) -> &'static str {
    match level {
        MessageLevel::Info => "info",
        MessageLevel::Notice => "notice",
        MessageLevel::Warning => "warning",
        MessageLevel::Error => "error",
    }
}

/// `HH:MM:SS` of Unix milliseconds, in local time.
fn clock(ms: i64) -> String {
    let when = format_when(ms);
    when.get(11..).unwrap_or(&when).to_string()
}

/// The messages as text, one per line: time, level and text.
pub(crate) fn messages_text(messages: &[RunMessage]) -> String {
    messages
        .iter()
        .map(|m| {
            format!(
                "{}  {:<7}  {}\n",
                clock(m.at_ms),
                level_name(m.level),
                m.text
            )
        })
        .collect()
}

pub(crate) fn messages_view(
    ui: &mut egui::Ui,
    id: impl std::hash::Hash + std::fmt::Debug,
    messages: &[RunMessage],
) {
    let palette = theme::palette(ui.ctx());
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = Spacing::S;
        ui.add_space(Spacing::S);
        let n = messages.len();
        let noun = if n == 1 { "message" } else { "messages" };
        ui.label(RichText::new(format!("{n} {noun}")).color(palette.text_muted));
        if ui.add_enabled(n > 0, egui::Button::new("Copy")).clicked() {
            ui.ctx().copy_text(messages_text(messages));
        }
    });
    let row = |ui: &mut egui::Ui, i: usize| {
        let m = &messages[i];
        ui.add(egui::Label::new(
            RichText::new(clock(m.at_ms))
                .monospace()
                .color(palette.text_muted),
        ));
        let color = match m.level {
            MessageLevel::Info => palette.text,
            MessageLevel::Notice => palette.accent,
            MessageLevel::Warning => palette.warning,
            MessageLevel::Error => palette.error,
        };
        ui.add(egui::Label::new(RichText::new(&m.text).color(color)).wrap());
    };
    log_rows(
        ui,
        id,
        CLOCK_WIDTH,
        None,
        messages.len(),
        |i| &messages[i].text,
        row,
    );
}

/// What the time of a message takes from its line.
const CLOCK_WIDTH: f32 = 90.0;

/// A log: one row per entry, as high as its wrapped text needs. Only the rows in view are
/// drawn, and only a text that may not fit on one line is measured. `taken` is the width
/// that a row uses for anything but its text; `show` is a row to scroll to.
pub(crate) fn log_rows<'a>(
    ui: &mut egui::Ui,
    id: impl std::hash::Hash + std::fmt::Debug,
    taken: f32,
    show: Option<usize>,
    count: usize,
    text: impl Fn(usize) -> &'a str,
    mut row: impl FnMut(&mut egui::Ui, usize),
) {
    let line = ui.spacing().interact_size.y;
    let font = egui::TextStyle::Body.resolve(ui.style());
    egui::ScrollArea::vertical()
        .id_salt(id)
        .auto_shrink(false)
        .show_viewport(ui, |ui, viewport| {
            let area = ui.max_rect();
            let width = (area.width() - taken - 2.0 * Spacing::M).max(80.0);
            let mut y = 0.0;
            for i in 0..count {
                let text = text(i);
                // No letter of the font is wider than its size.
                let one_line = !text.contains('\n') && text.len() as f32 * font.size <= width;
                let height = if one_line {
                    line
                } else {
                    let galley = ui.painter().layout(
                        text.to_owned(),
                        font.clone(),
                        egui::Color32::PLACEHOLDER,
                        width,
                    );
                    line.max(galley.size().y + Spacing::S)
                };
                let rect = egui::Rect::from_min_size(
                    area.min + egui::vec2(Spacing::M, y),
                    egui::vec2(area.width() - 2.0 * Spacing::M, height),
                );
                if show == Some(i) {
                    ui.scroll_to_rect(rect, Some(egui::Align::Center));
                }
                if y + height >= viewport.min.y && y <= viewport.max.y {
                    let layout = egui::Layout::left_to_right(egui::Align::Center);
                    let builder = egui::UiBuilder::new()
                        .id_salt(i)
                        .max_rect(rect)
                        .layout(layout);
                    let mut child = ui.new_child(builder);
                    child.spacing_mut().item_spacing.x = Spacing::M;
                    row(&mut child, i);
                }
                y += height;
            }
            ui.allocate_space(egui::vec2(area.width(), y));
        });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn copied_text_has_one_line_per_message() {
        let messages = vec![
            RunMessage::new(MessageLevel::Info, "select 1 · 1 row · 2 ms"),
            RunMessage::new(MessageLevel::Error, "boom"),
        ];
        let text = messages_text(&messages);
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 2);
        assert!(
            lines[0].ends_with("info     select 1 · 1 row · 2 ms"),
            "{}",
            lines[0]
        );
        assert!(lines[1].ends_with("error    boom"));
    }
}
