//! SQL text in object editors: highlighted read-only views (the DDL sub-tab, the preview
//! dialog) and multi-line code fields (view queries, routine and trigger bodies).

use egui::text::{LayoutJob, TextFormat};
use egui::{Color32, TextEdit};
use sqlr_core::{LexState, SqlSyntax, Token, script};

use super::{ObjectEditorContext, caption};
use crate::theme::{self, EditorColors, Spacing};

/// `text` laid out in the code font, colored by the lexer of `syntax`.
pub fn highlighted(ctx: &egui::Context, syntax: &SqlSyntax, text: &str) -> LayoutJob {
    let palette = theme::palette(ctx);
    let colors = EditorColors::for_palette(&palette);
    let font = theme::monospace(ctx);
    let mut tokens: Vec<Token> = Vec::new();
    syntax.lex(text, LexState::Normal, &mut tokens);
    let mut job = LayoutJob::default();
    let plain = |color: Color32| TextFormat::simple(font.clone(), color);
    let mut at = 0;
    for t in &tokens {
        if t.start > at {
            job.append(&text[at..t.start], 0.0, plain(colors.plain));
        }
        job.append(&text[t.start..t.end], 0.0, plain(colors.token(t.kind)));
        at = t.end;
    }
    if at < text.len() {
        job.append(&text[at..], 0.0, plain(colors.plain));
    }
    job
}

/// `text` highlighted, selectable and copyable but not editable, in a scroll area.
pub fn sql_view(ui: &mut egui::Ui, id: &str, text: &str, syntax: &SqlSyntax, max_height: f32) {
    let mut layouter = |ui: &egui::Ui, buf: &dyn egui::TextBuffer, wrap: f32| {
        let mut job = highlighted(ui.ctx(), syntax, buf.as_str());
        job.wrap.max_width = wrap;
        ui.fonts_mut(|f| f.layout_job(job))
    };
    let bg = theme::palette(ui.ctx()).bg_editor;
    egui::Frame::new()
        .fill(bg)
        .inner_margin(Spacing::M)
        .corner_radius(Spacing::RADIUS_S)
        .show(ui, |ui| {
            egui::ScrollArea::both()
                .id_salt(("sql_view", id))
                .max_height(max_height)
                .auto_shrink([false, true])
                .show(ui, |ui| {
                    ui.horizontal_top(|ui| {
                        let mut text = text;
                        let font = theme::monospace(ui.ctx());
                        let digits = text.lines().count().max(1).to_string().len();
                        let gutter =
                            digits as f32 * ui.fonts_mut(|f| f.glyph_width(&font, '0')).ceil();
                        // A line that wraps takes several rows: only its first has the number.
                        let wrap = ui.available_width()
                            - gutter
                            - Spacing::S
                            - 2.0 * ui.spacing().item_spacing.x;
                        let galley = layouter(ui, &text, wrap);
                        let numbers = row_numbers(galley.rows.iter().map(|r| r.ends_with_newline));
                        let numbers = egui::RichText::new(numbers)
                            .font(font)
                            .color(theme::palette(ui.ctx()).text_muted);
                        ui.allocate_ui_with_layout(
                            egui::vec2(gutter, galley.size().y),
                            egui::Layout::top_down(egui::Align::Max),
                            |ui| {
                                ui.set_min_width(gutter);
                                ui.add(egui::Label::new(numbers).extend().selectable(false));
                            },
                        );
                        ui.add_space(Spacing::S);
                        crate::text_menu::text_edit(
                            ui,
                            TextEdit::multiline(&mut text)
                                .code_editor()
                                .desired_width(wrap)
                                .margin(egui::Margin::ZERO)
                                .frame(egui::Frame::NONE)
                                .layouter(&mut layouter),
                        );
                    });
                });
        });
}

/// The text of the gutter: a number on the first row of each line, nothing on the rows it
/// wraps into. `ends` tells for each row whether a line break ends it.
fn row_numbers(ends: impl Iterator<Item = bool>) -> String {
    let mut out = String::new();
    let (mut line, mut first) = (1, true);
    for (row, end) in ends.enumerate() {
        if row > 0 {
            out.push('\n');
        }
        if first {
            out.push_str(&line.to_string());
            line += 1;
        }
        first = end;
    }
    out
}

/// An editable multi-line code field, highlighted with `syntax`.
pub fn code_editor(
    ui: &mut egui::Ui,
    text: &mut String,
    syntax: &SqlSyntax,
    rows: usize,
    hint: &str,
) -> egui::Response {
    let mut layouter = |ui: &egui::Ui, buf: &dyn egui::TextBuffer, wrap: f32| {
        let mut job = highlighted(ui.ctx(), syntax, buf.as_str());
        job.wrap.max_width = wrap;
        ui.fonts_mut(|f| f.layout_job(job))
    };
    super::text_field(
        ui,
        TextEdit::multiline(text)
            .code_editor()
            .desired_rows(rows)
            .desired_width(f32::INFINITY)
            .hint_text(hint)
            .layouter(&mut layouter),
    )
}

/// A [`code_editor`] that takes the rest of the page, less `below` points, and scrolls when
/// the text is longer.
pub(super) fn page_editor(
    ui: &mut egui::Ui,
    text: &mut String,
    syntax: &SqlSyntax,
    hint: &str,
    below: f32,
) {
    let height = (ui.available_height() - below - Spacing::S).max(120.0);
    let row = ui.text_style_height(&egui::TextStyle::Monospace);
    let rows = ((height - 2.0 * Spacing::XS) / row) as usize;
    let caption = super::take_caption(ui);
    egui::ScrollArea::vertical()
        .id_salt("object_page_editor")
        .max_height(height)
        .auto_shrink([false, true])
        .show(ui, |ui| {
            // Room for its border.
            ui.add_space(1.0);
            let editor = code_editor(ui, text, syntax, rows, hint);
            if let Some(caption) = caption {
                editor.labelled_by(caption);
            }
        });
}

/// The DDL sub-tab: the object's DDL as loaded, then the pending statements.
/// `wrong`: what the edited definition misses to be written as statements.
pub(super) fn ddl_tab(ui: &mut egui::Ui, ctx: &ObjectEditorContext, wrong: Option<&str>) {
    // The current definition has the whole page while nothing is pending.
    let pending = !matches!(&ctx.pending_ddl, None | Some(Ok([])));
    let room = if pending {
        ui.available_height() / 2.0 - 40.0
    } else {
        ui.available_height() - 100.0
    };
    let half = room.max(80.0);
    caption(ui, "Current DDL");
    match ctx.current_ddl {
        Some(ddl) => sql_view(ui, "current_ddl", ddl, &ctx.syntax, half),
        None => {
            caption(ui, "None: the object does not exist yet");
        }
    }
    ui.add_space(Spacing::M);
    caption(ui, "Pending DDL");
    if let Some(wrong) = wrong {
        caption(ui, wrong);
        return;
    }
    match &ctx.pending_ddl {
        None => {
            caption(ui, "No pending changes");
        }
        Some(Ok([])) => {
            caption(ui, "No pending changes");
        }
        Some(Ok(statements)) => sql_view(ui, "pending_ddl", &script(statements), &ctx.syntax, half),
        Some(Err(e)) => {
            ui.colored_label(theme::palette(ui.ctx()).error, *e);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_wrapped_line_has_one_number() {
        let rows = [true, false, false, true, true];
        assert_eq!(row_numbers(rows.into_iter()), "1\n2\n\n\n3");
        assert_eq!(row_numbers([false].into_iter()), "1");
    }
}
