//! Soft-wrap row index: how many visual rows each buffer line takes at the current width.
//!
//! Counts come from a simulation of egui's own line breaking: a row ends after the last space
//! that fits, and inside a word only when the word alone is longer than the row. It uses the
//! real glyph advances (ASCII takes the monospace advance, so a line of a large document costs
//! a scan of its bytes), so wide chars such as CJK or emoji count for what they draw. The
//! galleys laid out for the visible lines then correct any line the simulation got wrong; a
//! Fenwick tree keeps a correction an O(log n) update and maps an absolute visual row back to
//! its `(line, row within line)` in O(log n). An edit recomputes only the lines it touched.

use std::collections::HashMap;

use egui::FontId;
use egui::epaint::text::FontsView;

use crate::editor::buffer::{Change, TextBuffer};
use crate::editor::syntax::LONG_LINE_BYTES;

/// The width given to egui for a view `available` points wide: whole columns and a half, so
/// that the rounding of the glyphs to pixels never decides whether one more char fits. A whole
/// number, as egui would round it.
pub(crate) fn wrap_width(available: f32, cw: f32) -> f32 {
    let cw = cw.max(0.001);
    (((available / cw + 1e-3).floor().max(1.0) + 0.5) * cw - 0.5).round()
}

/// What the rows of a line depend on, beside its text.
#[derive(Clone, Copy, Default, PartialEq)]
struct Measure {
    width: f32,
    /// The font size.
    size: f32,
    /// The advance of an ASCII char: the editor's font is monospace.
    cw: f32,
    pixels_per_point: f32,
}

/// Per-line visual row counts at one width and font size.
#[derive(Default)]
pub(crate) struct WrapIndex {
    measure: Measure,
    counts: Vec<u32>,
    /// Fenwick tree over `counts`, 1-based.
    tree: Vec<u32>,
    /// Advances of the non-ASCII chars seen so far (CJK fallback, emoji).
    widths: HashMap<char, f32>,
}

impl WrapIndex {
    /// Rebuilds the counts, or splices in the edited lines when `changes` are consistent
    /// with this index.
    pub(crate) fn update(
        &mut self,
        fonts: &mut FontsView<'_>,
        font: &FontId,
        buf: &TextBuffer,
        width: f32,
        pixels_per_point: f32,
        changes: &[Change],
    ) {
        let measure = Measure {
            width: width.max(1.0).round(),
            size: font.size,
            cw: fonts.glyph_width(font, 'M'),
            pixels_per_point,
        };
        // One change can be spliced whatever its shape: its line numbers are valid on the
        // buffer we see. Several changes may not: each was computed against the buffer
        // before the later ones, so only line-preserving edits (typing on several carets)
        // can be applied to the final line numbering.
        let simple =
            changes.len() <= 1 || changes.iter().all(|c| c.old_lines == 1 && c.new_lines == 1);
        let rebuild = self.measure != measure || self.counts.is_empty() || !simple;
        if !rebuild {
            for c in changes {
                self.splice(fonts, font, buf, c);
            }
            if self.counts.len() == buf.len_lines() {
                self.rebuild_tree();
                return;
            }
        }
        self.measure = measure;
        self.rebuild(fonts, font, buf);
    }

    /// Counts every line from scratch, in one pass over the rope's chunks (a rope line slice
    /// per line would dominate a large document).
    fn rebuild(&mut self, fonts: &mut FontsView<'_>, font: &FontId, buf: &TextBuffer) {
        self.widths.clear();
        let mut counts = Vec::with_capacity(buf.len_lines());
        // The start of a line that goes on in the next chunk.
        let mut head = String::new();
        for chunk in buf.rope().chunks() {
            let mut rest = chunk;
            while let Some(end) = rest.find('\n') {
                let line = if head.is_empty() {
                    &rest[..end]
                } else {
                    head.push_str(&rest[..end]);
                    head.as_str()
                };
                // The `\r` of a CRLF terminator is hidden, like the `\n`.
                let line = line.strip_suffix('\r').unwrap_or(line);
                counts.push(self.rows_of(line, fonts, font));
                head.clear();
                rest = &rest[end + 1..];
            }
            head.push_str(rest);
        }
        counts.push(self.rows_of(&head, fonts, font));
        self.counts = counts;
        self.rebuild_tree();
    }

    /// Recomputes the lines one edit touched.
    fn splice(&mut self, fonts: &mut FontsView<'_>, font: &FontId, buf: &TextBuffer, c: &Change) {
        let start = c.line.min(self.counts.len());
        let old_end = (start + c.old_lines).min(self.counts.len());
        let new_end = (start + c.new_lines).min(buf.len_lines());
        let fresh: Vec<u32> = (start..new_end)
            .map(|line| self.rows_of(&buf.line(line), fonts, font))
            .collect();
        self.counts.splice(start..old_end, fresh);
    }

    /// Visual rows of the line `text`.
    fn rows_of(&mut self, text: &str, fonts: &mut FontsView<'_>, font: &FontId) -> u32 {
        let mut rows = 1;
        let widths = &mut self.widths;
        let advance = |c| {
            *widths
                .entry(c)
                .or_insert_with(|| drawn_width(fonts, font, c))
        };
        break_line(text, self.measure, advance, |_| rows += 1);
        rows
    }

    /// The row of `col` within the line `text`, one of the counted ones, and the char that
    /// row starts at.
    pub(crate) fn row_in_line(&self, text: &str, col: usize) -> (usize, usize) {
        let mut at = (0, 0);
        let advance = |c| self.widths.get(&c).copied().unwrap_or(self.measure.cw);
        break_line(text, self.measure, advance, |start| {
            if start <= col {
                at = (at.0 + 1, start);
            }
        });
        at
    }

    fn rebuild_tree(&mut self) {
        let n = self.counts.len();
        self.tree = vec![0; n + 1];
        for (i, &c) in self.counts.iter().enumerate() {
            let mut j = i + 1;
            while j <= n {
                self.tree[j] += c;
                j += j.isolate_lowest_one();
            }
        }
    }

    /// Visual rows of `line`, if it exists.
    pub(crate) fn rows(&self, line: usize) -> Option<usize> {
        self.counts.get(line).map(|&c| c as usize)
    }

    /// Absolute visual row at which `line` starts.
    pub(crate) fn row_start(&self, line: usize) -> usize {
        let mut sum = 0u32;
        let mut i = line.min(self.counts.len());
        while i > 0 {
            sum += self.tree[i];
            i -= i.isolate_lowest_one();
        }
        sum as usize
    }

    /// Total visual rows.
    pub(crate) fn total(&self) -> usize {
        self.row_start(self.counts.len())
    }

    /// The `(line, row within line)` of absolute visual row `row`, clamped into the text.
    pub(crate) fn line_of_row(&self, row: usize) -> (usize, usize) {
        let n = self.counts.len();
        if n == 0 {
            return (0, 0);
        }
        let row = row.min(self.total().saturating_sub(1)) as u32;
        let mut idx = 0usize;
        let mut rem = row;
        let mut bit = 1usize;
        while bit * 2 <= n {
            bit *= 2;
        }
        while bit > 0 {
            let next = idx + bit;
            if next <= n && self.tree[next] <= rem {
                idx = next;
                rem -= self.tree[next];
            }
            bit /= 2;
        }
        let line = idx.min(n - 1);
        (
            line,
            (rem as usize).min(self.counts[line].saturating_sub(1) as usize),
        )
    }

    /// Records `line`'s actual row count from its laid-out galley; true if it changed.
    pub(crate) fn set_rows(&mut self, line: usize, rows: usize) -> bool {
        let Some(count) = self.counts.get_mut(line) else {
            return false;
        };
        let rows = rows.max(1) as u32;
        let old = *count;
        if old == rows {
            return false;
        }
        *count = rows;
        let n = self.counts.len();
        let mut j = line + 1;
        while j <= n {
            self.tree[j] = self.tree[j] - old + rows;
            j += j.isolate_lowest_one();
        }
        true
    }
}

/// The advance of `c` as it is drawn: `glyph_width` knows neither the scale of a fallback font
/// (emoji) nor the box shown for a char no font has.
fn drawn_width(fonts: &mut FontsView<'_>, font: &FontId, c: char) -> f32 {
    let galley = fonts.layout_no_wrap(c.into(), font.clone(), egui::Color32::PLACEHOLDER);
    let glyphs = galley.rows.iter().flat_map(|row| &row.glyphs);
    glyphs.map(|glyph| glyph.advance_width).sum()
}

/// Calls `row` with the char every row after the first starts at, as egui breaks `text`
/// (`epaint`'s `line_break`); `advance` is that of a char outside ASCII. A long line is laid out over a window and never wrapped, so it has one row.
fn break_line(
    text: &str,
    measure: Measure,
    mut advance: impl FnMut(char) -> f32,
    mut row: impl FnMut(usize),
) {
    if text.len() > LONG_LINE_BYTES {
        return;
    }
    // egui lets a row be this much wider than asked.
    let width = measure.width + 0.5;
    let cw = measure.cw.max(0.001);
    let bytes = text.as_bytes();
    let per_row = ((width / cw + 1e-4).floor() as usize).max(1);
    let tabs = bytes.iter().filter(|&&b| b == b'\t').count();
    let printable = bytes.iter().filter(|b| (0x20..0x7f).contains(*b)).count();
    if printable + tabs == bytes.len() && printable + 4 * tabs <= per_row {
        return;
    }
    if printable == bytes.len() {
        // Every char takes the same advance: a row is a slice of the line.
        let mut start = 0;
        while bytes.len() - start > per_row {
            let fits = &bytes[start..start + per_row];
            let last = |found: fn(&u8) -> bool| fits.iter().rposition(found);
            let kept = last(|&b| b == b' ')
                .or_else(|| last(|&b| b == b'-'))
                .or_else(|| last(u8::is_ascii_punctuation));
            start += kept.map_or(per_row, |i| i + 1);
            row(start);
        }
        return;
    }
    let width_of = |c: char, advance: &mut dyn FnMut(char) -> f32| match c {
        '\t' => 4.0 * cw,
        ' '..='~' => cw,
        _ => advance(c),
    };
    // A glyph is drawn from a whole pixel: the one before, unless the next is very near.
    let ppp = measure.pixels_per_point;
    let drawn = |c: char, x: f32| {
        let bias = if is_cjk(c) { 0.5 } else { 0.125 };
        (x * ppp + bias).floor() / ppp
    };
    // The last places where a row may end, best first: each is the first char of the next row.
    let (mut word, mut dash, mut punctuation) = (0, 0, 0);
    // The row being filled, and the x of each of its chars.
    let mut start = 0;
    let mut xs: Vec<f32> = Vec::new();
    let mut x = 0.0;
    let mut wraps = false;
    let mut chars = text.chars();
    let mut i = 0;
    while let Some(c) = chars.next() {
        let w = width_of(c, &mut advance);
        let at = drawn(c, x);
        if at + w - xs.first().copied().unwrap_or(at) > width && i > start {
            if !wraps {
                // A line that fits as a whole is never broken, whatever the rounding says.
                let rest: f32 = chars.clone().map(|c| width_of(c, &mut advance)).sum();
                if x + w + rest <= width {
                    return;
                }
                wraps = true;
            }
            let next = [word, dash, punctuation, i]
                .into_iter()
                .find(|&next| next > start)
                .unwrap_or(i);
            xs.drain(..next - start);
            start = next;
            row(start);
        }
        xs.push(at);
        x += w;
        i += 1;
        let next = chars.clone().next();
        if c.is_whitespace() && c != '\u{a0}' || is_cjk(c) && next.is_none_or(may_start_a_row) {
            word = i;
        } else if c == '-' {
            dash = i;
        } else if c.is_ascii_punctuation() {
            punctuation = i;
        } else if next.is_some_and(is_cjk) {
            word = i;
        }
    }
}

/// Ideographs and kana: a row may end next to them, as `epaint` has it.
fn is_cjk(c: char) -> bool {
    matches!(c, '\u{3040}'..='\u{30ff}' | '\u{3400}'..='\u{4dbf}' | '\u{4e00}'..='\u{9fff}' | '\u{2b740}'..='\u{2b81f}')
}

/// Whether a row may start with `c` after an ideograph, as `epaint` has it.
fn may_start_a_row(c: char) -> bool {
    !")]｝〕〉》」』】〙〗〟'\"｠»ヽヾーァィゥェォッャュョヮヵヶぁぃぅぇぉっゃゅょゎゕゖㇰㇱㇲㇳㇴㇵㇶㇷㇸㇹㇺㇻㇼㇽㇾㇿ々〻‐゠–〜?!‼⁇⁈⁉・、:;,。."
        .contains(c)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn index_for(text: &str) -> WrapIndex {
        let ctx = egui::Context::default();
        let mut index = WrapIndex::default();
        let mut out = ctx.run_ui(Default::default(), |ui| {
            let font = egui::FontId::monospace(13.0);
            let buf = TextBuffer::from_str(text);
            let cw = ui.ctx().fonts_mut(|f| f.glyph_width(&font, 'M'));
            ui.ctx()
                .fonts_mut(|f| index.update(f, &font, &buf, cw * 2.5, 1.0, &[]));
        });
        // No renderer consumes the font atlas upload here.
        out.textures_delta.clear();
        index
    }

    /// The rows the index counts are the rows the editor draws, for every line: nothing off
    /// screen is corrected by a galley.
    #[test]
    fn the_counted_rows_are_the_drawn_ones() {
        let lines = [
            "select customer_id, first_name, last_name from sales.customers where city = 'Rome'",
            "    and very_long_identifier_that_does_not_fit_in_the_row_at_all.column_name = 12",
            "\tselect\ta,\tb from t -- a comment with tabs\tin it",
            "one two  three   four    five     six      seven       eight        nine",
            "2026-12-25T10:11:12+01:00/2026-12-26T10:11:12+01:00,2026-12-27T10:11:12+01:00",
            "caffè è pronto, perché no? così è più bello — naïve façade",
            "日本語のテキストを、ここで「折り返す」。データベース・クライアント",
            "select '日本語 mixed with latin words' as データ, 数据表查询 from 表",
            "launch 🚀 now and then 🚀🚀 again, with more words after the rockets",
            "word\u{a0}word\u{a0}word\u{a0}word\u{a0}word\u{a0}word\u{a0}word\u{a0}word",
            "                                                                        x",
            "exactly-ten exactly-ten exactly-ten",
            "",
        ];
        let text = lines.join("\n");
        let buf = TextBuffer::from_str(&text);
        let colors = crate::theme::EditorColors::dark();
        for (ppp, app_fonts) in [(1.0, false), (1.0, true), (1.3, true), (2.0, true)] {
            for size in [9.0, 13.0, 18.0] {
                let ctx = egui::Context::default();
                if app_fonts {
                    crate::theme::install_fonts(&ctx, &[]);
                }
                ctx.set_pixels_per_point(ppp);
                let font = egui::FontId::monospace(size);
                let mut out = ctx.run_ui(Default::default(), |_| {});
                out.textures_delta.clear();
                let mut out = ctx.run_ui(Default::default(), |ui| {
                    let ctx = ui.ctx();
                    let mut cache = crate::editor::layout::LineLayoutCache::new(4096);
                    let cw = ctx.fonts_mut(|f| f.glyph_width(&font, 'M'));
                    for columns in 6..90 {
                        let width = wrap_width(columns as f32 * cw + 1.0, cw);
                        let mut index = WrapIndex::default();
                        ctx.fonts_mut(|f| index.update(f, &font, &buf, width, ppp, &[]));
                        for (line, text) in lines.iter().enumerate() {
                            let galley =
                                cache.get(ctx, text, None, 0, Some(width), None, &font, &colors);
                            let what = format!("{columns} columns of {size} at {ppp}: {text}");
                            assert_eq!(index.rows(line), Some(galley.rows.len()), "{what}");
                            let mut start = 0;
                            for (i, row) in galley.rows.iter().enumerate() {
                                let at = index.row_in_line(text, start);
                                assert_eq!(at, (i, start), "{what}");
                                start += row.char_count_including_newline().0;
                            }
                        }
                    }
                });
                out.textures_delta.clear();
            }
        }
    }

    #[test]
    fn crlf_terminators_do_not_count_toward_wrapping() {
        // Both lines hold two visible chars: a hidden `\r` must not make the CRLF one wrap.
        let lf = index_for("ab\ncd");
        let crlf = index_for("ab\r\ncd");
        assert_eq!(lf.rows(0), Some(1));
        assert_eq!(crlf.rows(0), Some(1));
        assert_eq!(crlf.rows(1), Some(1));
        assert_eq!(crlf.total(), 2);
    }
}
