//! Read-only detail view of one cell: pretty JSON and XML, a hex dump for bytes, and a
//! preview when the bytes are a PNG, JPEG, GIF or WebP image.

use std::hash::{Hash, Hasher};
use std::sync::Arc;

use egui::{Id, RichText, TextEdit};
use sqlr_core::{Cell, ColumnMeta, DisplayHint, QueryLanguage, SqlSyntax};

use crate::editor::{Caret, EditorState, Marker, NoCatalog, Pos, query_editor};
use crate::grid::InputError;
use crate::theme;

/// Why the value panel's edited text is not a valid value.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ValueEditError {
    /// The text is not hex bytes.
    #[error("Not hex bytes: 0x followed by pairs of hex digits")]
    NotHex,
    /// The text is no geometry.
    #[error("Not a geometry: write it as POINT(1 2), or as hex bytes after 0x")]
    NotGeometry,
    /// The text is not JSON.
    #[error("Invalid JSON: {message}")]
    InvalidJson {
        /// The parser's complaint.
        message: String,
    },
    /// The text is not a value of the column's kind.
    #[error(transparent)]
    Input(#[from] InputError),
}

/// Bytes shown in the hex dump; the rest is counted.
pub(crate) const HEX_DUMP_MAX: usize = 64 * 1024;
/// Larger text is shown as is, without pretty-printing.
const PRETTY_MAX: usize = 4 * 1024 * 1024;
/// Larger JSON is checked on Save only: parsing it after every keystroke would stall the
/// frame.
pub(crate) const LIVE_JSON_MAX: usize = 1024 * 1024;

/// Shows the column name, its type and the full value of the selected cell.
pub fn value_panel(ui: &mut egui::Ui, value: Option<(&ColumnMeta, Cell<'_>)>) {
    let palette = theme::palette(ui.ctx());
    let Some((meta, cell)) = value else {
        theme::empty_panel(
            ui,
            theme::icons::PREVIEW,
            "No cell selected",
            "Select a cell in a result to inspect its full value, JSON or binary contents here.",
        );
        return;
    };
    ui.label(RichText::new(&meta.name).font(theme::semibold(ui.ctx(), 13.0)));
    ui.label(RichText::new(&meta.type_name).color(palette.text_muted));
    ui.separator();

    let key = cell_key(meta, cell);
    let font = theme::monospace(ui.ctx());
    let glyph = ui.fonts_mut(|f| f.glyph_width(&font, '0'));
    // A full line of 16 bytes takes 57 characters, and a wrapped dump cannot be read.
    let per_line = if ui.available_width() > glyph * 60.0 {
        16
    } else {
        8
    };
    let text = cached_text(ui.ctx(), (key, per_line), || {
        panel_text(meta, cell, per_line)
    });
    let image = match cell {
        Cell::Bytes(bytes) => {
            image_format(bytes).map(|ext| (ext, image_uri(ui.ctx(), key, ext, bytes)))
        }
        _ => None,
    };
    egui::ScrollArea::vertical()
        .id_salt("value_panel_scroll")
        .auto_shrink(false)
        .show(ui, |ui| {
            if let Some((ext, uri)) = image {
                let image = egui::Image::new(uri)
                    .max_width(ui.available_width())
                    .max_height(320.0)
                    .fit_to_original_size(1.0);
                // A damaged image would be a red triangle and nothing else.
                match image.load_for_size(ui.ctx(), ui.available_size()) {
                    Ok(_) => {
                        ui.add(image);
                    }
                    Err(_) => {
                        let ext = if ext == "webp" {
                            "WebP".into()
                        } else {
                            ext.to_uppercase()
                        };
                        theme::hint(
                            ui,
                            &format!("These bytes look like a {ext} image, but it cannot be shown"),
                        );
                    }
                }
                ui.separator();
            }
            // `&str` as `TextBuffer` is read-only but still selectable.
            let mut shown: &str = &text;
            crate::text_menu::text_edit_read_only(
                ui,
                TextEdit::multiline(&mut shown)
                    .font(font)
                    .desired_width(f32::INFINITY),
            );
        });
}

/// How the value editor shows a value.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ValueEditMode {
    Text,
    /// Pretty-printed, highlighted and checked as you type.
    Json,
    /// `0x` and hex digits, for bytes.
    Hex,
    /// Well-known text, as the grid shows it; hex bytes too.
    Geometry {
        /// MySQL's bytes start with the SRID.
        srid_first: bool,
    },
}

/// A cell being edited in the value panel (values too long or multi-line for the grid's
/// inline editor, JSON and bytes).
pub struct ValueEdit {
    /// The grid's source row and column of the cell.
    pub row: usize,
    pub col: usize,
    pub mode: ValueEditMode,
    pub text: String,
    pub error: Option<String>,
    /// The text the editor opened with.
    original: String,
    /// The text field takes the keyboard on the next frame.
    focus: bool,
    /// The query editor of a JSON value: same highlighting, editing and error markers as a
    /// query tab. Created on the first frame.
    editor: Option<Box<EditorState>>,
}

impl Clone for ValueEdit {
    /// Clones the value as text; the in-flight editor (carets, undo) starts fresh.
    fn clone(&self) -> Self {
        Self {
            row: self.row,
            col: self.col,
            mode: self.mode,
            text: self.text.clone(),
            error: self.error.clone(),
            original: self.original.clone(),
            focus: self.focus,
            editor: None,
        }
    }
}

impl PartialEq for ValueEdit {
    fn eq(&self, other: &Self) -> bool {
        self.row == other.row
            && self.col == other.col
            && self.mode == other.mode
            && self.text == other.text
            && self.error == other.error
    }
}

impl std::fmt::Debug for ValueEdit {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ValueEdit")
            .field("row", &self.row)
            .field("col", &self.col)
            .field("mode", &self.mode)
            .field("text", &self.text)
            .field("error", &self.error)
            .finish_non_exhaustive()
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum ValueEditAction {
    Save(sqlr_core::Value),
    SetNull,
    Cancel,
}

impl ValueEdit {
    pub fn new(row: usize, col: usize, meta: &ColumnMeta, value: &sqlr_core::Value) -> Self {
        use sqlr_core::Value;
        let (mode, text) = match value {
            Value::Bytes(b)
                if meta.hint == DisplayHint::Geometry
                    && b.len() <= PRETTY_MAX
                    && let Some(text) = sqlr_core::geometry_text(b) =>
            {
                let srid_first = sqlr_core::geometry_has_srid_first(b);
                (ValueEditMode::Geometry { srid_first }, text)
            }
            Value::Null
                if meta.hint == DisplayHint::Geometry
                    && meta.kind == sqlr_core::ColumnKind::Bytes =>
            {
                (ValueEditMode::Geometry { srid_first: false }, String::new())
            }
            Value::Bytes(b) => (ValueEditMode::Hex, sqlr_core::hex_bytes(b)),
            _ if meta.kind == sqlr_core::ColumnKind::Bytes => (ValueEditMode::Hex, "0x".into()),
            Value::Text(t) if meta.hint == DisplayHint::Json => (
                ValueEditMode::Json,
                sqlr_core::pretty_json(t).unwrap_or_else(|| t.clone()),
            ),
            Value::Null if meta.hint == DisplayHint::Json => (ValueEditMode::Json, String::new()),
            Value::Null => (ValueEditMode::Text, String::new()),
            other => (ValueEditMode::Text, other.display().into_owned()),
        };
        Self {
            row,
            col,
            mode,
            original: text.clone(),
            text,
            error: None,
            focus: true,
            editor: None,
        }
    }

    /// How the database writes a geometry, for a cell whose value does not show it.
    pub fn geometry_srid_first(mut self, first: bool) -> Self {
        if let ValueEditMode::Geometry { srid_first } = &mut self.mode
            && self.original.is_empty()
        {
            *srid_first = first;
        }
        self
    }

    /// Whether the text differs from the one the editor opened with.
    pub fn changed(&self) -> bool {
        self.text != self.original
    }

    /// Replaces the text, dropping the JSON editor's undo history with it.
    pub fn set_text(&mut self, text: impl Into<String>) {
        self.text = text.into();
        self.error = None;
        self.editor = None;
    }

    /// The edited value, or why it is invalid.
    pub fn save(&self, meta: &ColumnMeta) -> Result<sqlr_core::Value, ValueEditError> {
        match self.mode {
            ValueEditMode::Hex => crate::grid::parse_hex(&self.text)
                .map(sqlr_core::Value::Bytes)
                .ok_or(ValueEditError::NotHex),
            ValueEditMode::Geometry { srid_first } => {
                sqlr_core::geometry_bytes(&self.text, srid_first)
                    .or_else(|| crate::grid::parse_hex(&self.text))
                    .map(sqlr_core::Value::Bytes)
                    .ok_or(ValueEditError::NotGeometry)
            }
            ValueEditMode::Json => match sqlr_core::json_error(&self.text) {
                None => Ok(sqlr_core::Value::Text(self.text.clone())),
                Some(err) => Err(ValueEditError::InvalidJson {
                    message: err.message,
                }),
            },
            ValueEditMode::Text => Ok(crate::grid::parse_input(meta, &self.text)?),
        }
    }
}

/// The value panel in edit mode: the column, a multi-line editor that takes the keyboard, and
/// Save, Set NULL (disabled on a `NOT NULL` column) and Cancel (also Esc).
pub fn value_editor(
    ui: &mut egui::Ui,
    meta: &ColumnMeta,
    edit: &mut ValueEdit,
    not_null: bool,
) -> Option<ValueEditAction> {
    let palette = theme::palette(ui.ctx());
    let mut action = None;
    ui.label(RichText::new(&meta.name).font(theme::semibold(ui.ctx(), 13.0)));
    let mode = match edit.mode {
        ValueEditMode::Text => "text",
        ValueEditMode::Json => "JSON",
        ValueEditMode::Hex => "hex bytes",
        ValueEditMode::Geometry { .. } => "a geometry",
    };
    let mut beautify = false;
    ui.horizontal(|ui| {
        ui.label(
            RichText::new(format!("{} · editing {mode}", meta.type_name)).color(palette.text_muted),
        );
        if edit.mode == ValueEditMode::Json {
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui
                    .small_button("Beautify")
                    .on_hover_text("Reformat the JSON with two-space indentation")
                    .clicked()
                {
                    beautify = true;
                }
            });
        }
    });
    ui.horizontal(|ui| {
        if ui.button("Save").clicked() {
            match edit.save(meta) {
                Ok(value) => action = Some(ValueEditAction::Save(value)),
                Err(e) => {
                    edit.error = Some(e.to_string());
                    edit.focus = true;
                }
            }
        }
        let null = ui
            .add_enabled(!not_null, egui::Button::new("Set NULL"))
            .on_disabled_hover_text("The column is NOT NULL");
        if null.clicked() {
            action = Some(ValueEditAction::SetNull);
        }
        if ui.button("Cancel").clicked() {
            action = Some(ValueEditAction::Cancel);
        }
    });
    if beautify {
        beautify_json(edit);
    }
    if let Some(error) = &edit.error {
        ui.colored_label(palette.error, error);
    }
    ui.separator();
    if edit.mode == ValueEditMode::Json {
        // Esc also closes the editor's own find bar.
        let find_open = edit.editor.as_ref().is_some_and(|e| e.find_open());
        json_editor(ui, edit);
        let focused = edit.editor.as_ref().is_some_and(|e| e.has_focus());
        if focused && !find_open && ui.input(|i| i.key_pressed(egui::Key::Escape)) {
            action = Some(ValueEditAction::Cancel);
        }
        return action;
    }
    egui::ScrollArea::vertical()
        .id_salt("value_editor_scroll")
        .auto_shrink(false)
        .show(ui, |ui| {
            let response = crate::text_menu::text_edit(
                ui,
                TextEdit::multiline(&mut edit.text)
                    // Its own caret and undo history for every cell.
                    .id_salt(("value_editor", edit.row, edit.col))
                    .font(theme::monospace(ui.ctx()))
                    .desired_width(f32::INFINITY),
            );
            if std::mem::take(&mut edit.focus) {
                response.request_focus();
            }
            if response.changed() {
                edit.error = None;
            }
            // Esc takes the focus from the field.
            if response.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                action = Some(ValueEditAction::Cancel);
            }
        });
    action
}

/// Replaces the edited JSON with its pretty-printed form, as one undoable edit.
fn beautify_json(edit: &mut ValueEdit) {
    let Some(pretty) = sqlr_core::pretty_json(&edit.text) else {
        edit.error = Some("Invalid JSON: cannot beautify it".into());
        return;
    };
    if let Some(editor) = &mut edit.editor {
        let end = editor
            .model()
            .buffer()
            .pos_of_char(editor.model().buffer().len_chars());
        editor.set_carets(vec![Caret {
            anchor: Pos::default(),
            head: end,
        }]);
        editor.insert_text(&pretty);
        editor.set_carets(vec![Caret::at(Pos::default())]);
        editor.set_markers(json_markers(&pretty));
        editor.request_focus();
    }
    edit.text = pretty;
    edit.error = None;
}

/// The JSON value editor: the query editor in the JSON language, with the parser's first
/// error underlined (hover for the message) after every edit.
fn json_editor(ui: &mut egui::Ui, edit: &mut ValueEdit) {
    let text = edit.text.clone();
    let editor = edit.editor.get_or_insert_with(|| {
        let mut state = EditorState::new(&text, SqlSyntax::ansi());
        state.set_language(QueryLanguage::Json);
        // A JSON value has no names to complete.
        state.set_completion(false);
        state.set_markers(json_markers(&text));
        Box::new(state)
    });
    if std::mem::take(&mut edit.focus) {
        editor.request_focus();
    }
    let out = query_editor(ui, editor, &NoCatalog);
    if out.changed {
        edit.text = editor.text();
        edit.error = None;
        // Parse once per edit, not once per frame. The marker is painted on the next
        // frame, so ask for it.
        editor.set_markers(json_markers(&edit.text));
        ui.ctx().request_repaint();
    }
}

/// The JSON parser's first error as an editor marker, if any. An empty value is what a NULL
/// starts as, so it is not marked red until the user types something; Save still refuses it.
fn json_markers(text: &str) -> Vec<Marker> {
    if text.trim().is_empty() || text.len() > LIVE_JSON_MAX {
        return Vec::new();
    }
    sqlr_core::json_error(text)
        .map(|err| {
            vec![Marker {
                at: err.at,
                message: err.message,
            }]
        })
        .unwrap_or_default()
}

/// Identifies a cell by its content: a re-run result can reuse the same addresses for
/// other values, so addresses cannot be the key.
fn cell_key(meta: &ColumnMeta, cell: Cell<'_>) -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    meta.name.hash(&mut h);
    (meta.hint as u8).hash(&mut h);
    match cell {
        Cell::Text(t) => (0u8, t).hash(&mut h),
        Cell::Bytes(b) => (1u8, b).hash(&mut h),
        other => (2u8, other.to_string()).hash(&mut h),
    }
    h.finish()
}

/// The panel text for `key`, computed once while the same cell stays selected.
fn cached_text(
    ctx: &egui::Context,
    key: (u64, usize),
    make: impl FnOnce() -> String,
) -> Arc<String> {
    let id = Id::new("value_panel_text");
    if let Some((k, text)) = ctx.data(|d| d.get_temp::<((u64, usize), Arc<String>)>(id))
        && k == key
    {
        return text;
    }
    let text = Arc::new(make());
    ctx.data_mut(|d| d.insert_temp(id, (key, text.clone())));
    text
}

/// Registers the image bytes once under a URI for the selected cell, forgetting the
/// previous cell's image.
fn image_uri(ctx: &egui::Context, key: u64, ext: &str, bytes: &[u8]) -> String {
    let uri = format!("bytes://sqlr-value-{key:016x}.{ext}");
    let id = Id::new("value_panel_image");
    let previous = ctx.data(|d| d.get_temp::<String>(id));
    if previous.as_deref() != Some(uri.as_str()) {
        if let Some(old) = previous {
            ctx.forget_image(&old);
        }
        ctx.include_bytes(uri.clone(), bytes.to_vec());
        ctx.data_mut(|d| d.insert_temp(id, uri.clone()));
    }
    uri
}

/// The image format the bytes start with, when egui can show it.
pub(crate) fn image_format(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some("png")
    } else if bytes.starts_with(&[0xff, 0xd8, 0xff]) {
        Some("jpeg")
    } else if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        Some("gif")
    } else if bytes.len() >= 12 && bytes.starts_with(b"RIFF") && &bytes[8..12] == b"WEBP" {
        Some("webp")
    } else {
        None
    }
}

/// The value laid out for reading; bytes as a dump of `per_line` bytes a line.
fn panel_text(meta: &ColumnMeta, cell: Cell<'_>, per_line: usize) -> String {
    match (meta.hint, cell) {
        (DisplayHint::Geometry, Cell::Bytes(bytes)) if bytes.len() <= PRETTY_MAX => {
            sqlr_core::geometry_text(bytes).unwrap_or_else(|| hex_dump(bytes, per_line))
        }
        (_, Cell::Bytes(bytes)) => hex_dump(bytes, per_line),
        (DisplayHint::Json, Cell::Text(raw)) if raw.len() <= PRETTY_MAX => {
            sqlr_core::pretty_json(raw).unwrap_or_else(|| raw.to_string())
        }
        // JSON is often kept in a plain text column: an object or a list reads better laid out.
        (_, Cell::Text(raw)) if looks_like_json(raw) => {
            sqlr_core::pretty_json(raw).unwrap_or_else(|| raw.to_string())
        }
        (DisplayHint::Xml, Cell::Text(raw)) if raw.len() <= PRETTY_MAX => {
            pretty_xml(raw).unwrap_or_else(|| raw.to_string())
        }
        _ => cell.to_string(),
    }
}

/// A JSON object or list, by its brackets.
fn looks_like_json(raw: &str) -> bool {
    let t = raw.trim();
    raw.len() <= PRETTY_MAX
        && ((t.starts_with('{') && t.ends_with('}')) || (t.starts_with('[') && t.ends_with(']')))
}

/// `N bytes`, then lines of `offset hex bytes ASCII`, `per_line` bytes each.
fn hex_dump(bytes: &[u8], per_line: usize) -> String {
    use std::fmt::Write;
    let unit = if bytes.len() == 1 { "byte" } else { "bytes" };
    let mut out = format!("{} {unit}", bytes.len());
    let shown = &bytes[..bytes.len().min(HEX_DUMP_MAX)];
    for (n, line) in shown.chunks(per_line).enumerate() {
        let _ = write!(out, "\n{:04x} ", n * per_line);
        for i in 0..per_line {
            match line.get(i) {
                Some(b) => {
                    let _ = write!(out, "{b:02x}");
                }
                None => out.push_str("  "),
            }
            if i % 4 == 3 {
                out.push(' ');
            }
        }
        out.extend(line.iter().map(|&b| {
            if b.is_ascii_graphic() || b == b' ' {
                char::from(b)
            } else {
                '.'
            }
        }));
    }
    if bytes.len() > shown.len() {
        let _ = write!(out, "\n… {} more bytes", bytes.len() - shown.len());
    }
    out
}

/// The end (just past `>`) of the tag, comment or CDATA section starting at `rest`.
/// A `>` inside a quoted attribute value does not end the tag.
fn tag_end(rest: &str) -> Option<usize> {
    let close = if rest.starts_with("<!--") {
        Some("-->")
    } else if rest.starts_with("<![CDATA[") {
        Some("]]>")
    } else {
        None
    };
    if let Some(close) = close {
        return rest.find(close).map(|at| at + close.len());
    }
    let mut quote = None;
    for (i, c) in rest.char_indices() {
        match quote {
            Some(q) if c == q => quote = None,
            Some(_) => {}
            None if c == '"' || c == '\'' => quote = Some(c),
            None if c == '>' => return Some(i + 1),
            None => {}
        }
    }
    None
}

/// The end of the element whose start tag ends at `open`, when it holds nothing but text.
fn text_element_end(rest: &str, open: usize) -> Option<usize> {
    let close = open + rest[open..].find('<')?;
    let inline = rest[close..].starts_with("</") && !rest[open..close].contains('\n');
    inline.then(|| tag_end(&rest[close..]).map(|end| close + end))?
}

/// One element, comment or text run per line, indented by nesting; `None` when `raw` does
/// not look like well-nested XML.
fn pretty_xml(raw: &str) -> Option<String> {
    let raw = raw.trim();
    if !raw.starts_with('<') {
        return None;
    }
    let mut out = String::new();
    let mut depth: usize = 0;
    let mut rest = raw;
    let line = |depth: usize, text: &str, out: &mut String| {
        if !out.is_empty() {
            out.push('\n');
        }
        out.push_str(&"  ".repeat(depth));
        out.push_str(text);
    };
    while !rest.is_empty() {
        if rest.starts_with('<') {
            let end = tag_end(rest)?;
            let tag = &rest[..end];
            if tag.starts_with("</") {
                depth = depth.checked_sub(1)?;
                line(depth, tag, &mut out);
            } else if tag.starts_with("<?") || tag.starts_with("<!") || tag.ends_with("/>") {
                line(depth, tag, &mut out);
            } else if let Some(end) = text_element_end(rest, end) {
                // An element that holds only text stays on its line.
                line(depth, &rest[..end], &mut out);
                rest = &rest[end..];
                continue;
            } else {
                line(depth, tag, &mut out);
                depth += 1;
            }
            rest = &rest[end..];
        } else {
            let end = rest.find('<').unwrap_or(rest.len());
            let text = rest[..end].trim();
            if !text.is_empty() {
                line(depth, text, &mut out);
            }
            rest = &rest[end..];
        }
    }
    (depth == 0).then_some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use sqlr_core::ColumnKind;

    fn meta(hint: DisplayHint) -> ColumnMeta {
        ColumnMeta::new("c", "jsonb", ColumnKind::Text, hint)
    }

    #[test]
    fn bytes_show_a_hex_dump_with_offsets() {
        let m = ColumnMeta::new("b", "bytea", ColumnKind::Bytes, DisplayHint::Binary);
        let bytes: Vec<u8> = (0x41..0x41 + 18).collect();
        assert_eq!(
            panel_text(&m, Cell::Bytes(&bytes), 16),
            "18 bytes\n\
             0000 41424344 45464748 494a4b4c 4d4e4f50 ABCDEFGHIJKLMNOP\n\
             0010 5152                                QR"
        );
        assert_eq!(
            panel_text(&m, Cell::Bytes(&[0, 0xff]), 8)
                .lines()
                .nth(1)
                .unwrap(),
            "0000 00ff              .."
        );
        let big = vec![0u8; HEX_DUMP_MAX + 100];
        let text = panel_text(&m, Cell::Bytes(&big), 16);
        assert!(
            text.ends_with("… 100 more bytes"),
            "{}",
            &text[text.len() - 40..]
        );
        assert_eq!(text.lines().count(), 1 + HEX_DUMP_MAX / 16 + 1);
    }

    #[test]
    fn a_geometry_is_shown_as_text() {
        let m = ColumnMeta::new("g", "geometry", ColumnKind::Bytes, DisplayHint::Geometry);
        let mut point = vec![1, 1, 0, 0, 0];
        point.extend(1.5f64.to_le_bytes());
        point.extend(2f64.to_le_bytes());
        assert_eq!(panel_text(&m, Cell::Bytes(&point), 8), "POINT(1.5 2)");
        assert_eq!(
            panel_text(&m, Cell::Bytes(&[1]), 8),
            "1 byte\n0000 01                ."
        );
        assert_eq!(
            crate::grid::grid_text(None, &m, Cell::Bytes(&point)),
            "POINT(1.5 2)"
        );
    }

    #[test]
    fn xml_is_indented() {
        let m = ColumnMeta::new("x", "xml", ColumnKind::Text, DisplayHint::Xml);
        assert_eq!(
            panel_text(
                &m,
                Cell::Text("<?xml version=\"1.0\"?><a x=\"1\"><b>text</b><c/><!-- n --></a>"),
                16
            ),
            "<?xml version=\"1.0\"?>\n<a x=\"1\">\n  <b>text</b>\n  <c/>\n  <!-- n -->\n</a>"
        );
        assert_eq!(panel_text(&m, Cell::Text("not xml"), 16), "not xml");
    }

    #[test]
    fn xml_attributes_may_hold_greater_than_signs() {
        let m = ColumnMeta::new("x", "xml", ColumnKind::Text, DisplayHint::Xml);
        assert_eq!(
            panel_text(&m, Cell::Text(r#"<a b="x>y"><c/></a>"#), 16),
            "<a b=\"x>y\">\n  <c/>\n</a>"
        );
    }

    #[test]
    fn image_formats_by_magic_bytes() {
        assert_eq!(image_format(b"\x89PNG\r\n\x1a\nrest"), Some("png"));
        assert_eq!(image_format(&[0xff, 0xd8, 0xff, 0xe0]), Some("jpeg"));
        assert_eq!(image_format(b"GIF89a.."), Some("gif"));
        assert_eq!(image_format(b"RIFF\0\0\0\0WEBPVP8 "), Some("webp"));
        assert_eq!(image_format(b"RIFF\0\0\0\0WAVE"), None);
        assert_eq!(image_format(&[1, 2]), None);
    }

    #[test]
    fn json_numbers_are_shown_as_written() {
        let m = meta(DisplayHint::Json);
        assert_eq!(
            panel_text(
                &m,
                Cell::Text("{\"n\": 123456789012345678901234, \"d\": 1.10}"),
                16
            ),
            "{\n  \"n\": 123456789012345678901234,\n  \"d\": 1.10\n}"
        );
    }

    #[test]
    fn cache_key_follows_content_not_address() {
        let m = meta(DisplayHint::Plain);
        let mut buf = String::from("aaa");
        let before = cell_key(&m, Cell::Text(&buf));
        buf.replace_range(.., "bbb");
        assert_ne!(before, cell_key(&m, Cell::Text(&buf)));
        let mut bytes = vec![1u8, 2];
        let before = cell_key(&m, Cell::Bytes(&bytes));
        bytes[1] = 3;
        assert_ne!(before, cell_key(&m, Cell::Bytes(&bytes)));
    }

    #[test]
    fn json_is_pretty_printed_only_when_valid() {
        let m = meta(DisplayHint::Json);
        assert_eq!(
            panel_text(&m, Cell::Text(r#"{"a":1}"#), 16),
            "{\n  \"a\": 1\n}"
        );
        assert_eq!(panel_text(&m, Cell::Text("{oops"), 16), "{oops");
        assert_eq!(
            panel_text(&meta(DisplayHint::Plain), Cell::Text(r#"{"a":1}"#), 16),
            "{\n  \"a\": 1\n}",
            "JSON kept in a text column"
        );
        assert_eq!(
            panel_text(
                &meta(DisplayHint::Plain),
                Cell::Text("[draft] call back"),
                16
            ),
            "[draft] call back"
        );
        assert_eq!(
            panel_text(&meta(DisplayHint::Plain), Cell::Text("[1, 2"), 16),
            "[1, 2"
        );
        assert_eq!(panel_text(&m, Cell::Null, 16), "NULL");
    }

    /// Here no image loader is installed; a damaged image fails the same way in the app.
    #[test]
    fn an_image_that_cannot_be_shown_says_so() {
        let meta = ColumnMeta::new("img", "bytea", ColumnKind::Bytes, DisplayHint::Plain);
        let mut h = egui_kittest::Harness::builder()
            .with_size(egui::vec2(400.0, 300.0))
            .build_ui(move |ui| {
                value_panel(ui, Some((&meta, Cell::Bytes(b"\x89PNG\r\n\x1a\nrest"))));
            });
        h.run_steps(3);
        use egui_kittest::kittest::Queryable;
        h.get_by_label("These bytes look like a PNG image, but it cannot be shown");
    }
}
