//! The Tree view of document results: one row per document, nested objects and arrays
//! expanded one level at a time. Only expanded documents are decoded (and kept); the rows
//! are virtualised, and rebuilt only when the documents or the expansion change.

use std::collections::{HashMap, HashSet};

use egui::{Key, RichText, Sense, WidgetInfo, WidgetType, vec2};
use sqlr_core::{DocChunk, DocValue, Value, counted, doc_field_value};

use crate::theme::{self, Spacing, icons, menu};

const INDENT: f32 = 16.0;
const ARROW_WIDTH: f32 = 16.0;
/// Chars of a value shown on its row.
const VALUE_CHARS: usize = 120;

/// What the document views ask of their caller.
#[derive(Clone, Debug, PartialEq)]
pub enum DocAction {
    /// The document became the selected one (the JSON view and the value panel follow).
    Select(usize),
    /// Open the document in the JSON view, editable.
    Edit(usize),
    /// Save the document's new content (replaced by its `_id`).
    Save(usize, DocValue),
    /// Insert a new document.
    Insert(DocValue),
    /// Open a copy of the document, without its `_id`, as a new one.
    Duplicate(usize),
    /// Delete the documents (after a confirmation).
    Delete(Vec<usize>),
    /// Copy the document as JSON.
    CopyJson(usize),
    /// Show the value panel.
    ShowValue,
    /// The table's selection has too many cells to copy.
    CopyTooLarge,
    /// Fetch the next page.
    LoadMore,
}

/// A step into a nested value.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum Seg {
    Key(usize, String),
    Index(usize),
}

#[derive(Clone)]
struct Row {
    doc: usize,
    path: Vec<Seg>,
}

#[derive(Default)]
pub struct DocTreeState {
    /// The selected document.
    pub selected: Option<usize>,
    field: Option<(usize, Vec<Seg>)>,
    expanded: HashSet<(usize, Vec<Seg>)>,
    /// Expanded documents, decoded.
    decoded: HashMap<usize, DocValue>,
    /// One line per document row seen (its `_id` and field count), and whether it has an
    /// `_id` (only then can it be edited or deleted).
    summaries: HashMap<usize, (String, bool)>,
    rows: Vec<Row>,
    /// Documents the rows were built for; `None` forces a rebuild.
    built_for: Option<usize>,
    /// The selection moved with the keyboard: its row is scrolled into view.
    reveal: bool,
}

/// The `i`-th document of `chunks`.
fn doc_at(chunks: &[DocChunk], mut i: usize) -> Option<DocValue> {
    for chunk in chunks {
        if i < chunk.len() {
            return Some(chunk.doc(i));
        }
        i -= chunk.len();
    }
    None
}

fn child<'a>(v: &'a DocValue, seg: &Seg) -> Option<&'a DocValue> {
    match (v, seg) {
        (DocValue::Document(fields), Seg::Key(i, _)) => fields.get(*i).map(|(_, v)| v),
        (DocValue::Array(items), Seg::Index(i)) => items.get(*i),
        _ => None,
    }
}

fn at<'a>(doc: &'a DocValue, path: &[Seg]) -> Option<&'a DocValue> {
    path.iter().try_fold(doc, |v, seg| child(v, seg))
}

fn children(v: &DocValue) -> Vec<Seg> {
    match v {
        DocValue::Document(fields) => fields
            .iter()
            .enumerate()
            .map(|(i, (k, _))| Seg::Key(i, k.clone()))
            .collect(),
        DocValue::Array(items) => (0..items.len()).map(Seg::Index).collect(),
        _ => Vec::new(),
    }
}

fn seg_label(seg: &Seg) -> String {
    match seg {
        Seg::Key(_, k) => k.clone(),
        Seg::Index(i) => format!("[{i}]"),
    }
}

/// `a.b[2].c`.
fn path_text(path: &[Seg]) -> String {
    let mut out = String::new();
    for seg in path {
        match seg {
            Seg::Key(_, k) => {
                if !out.is_empty() {
                    out.push('.');
                }
                out.push_str(k);
            }
            Seg::Index(i) => out.push_str(&format!("[{i}]")),
        }
    }
    out
}

/// A value on one line: containers by size, ids, dates and numbers bare, other scalars as
/// relaxed JSON (cut).
pub(crate) fn value_line(v: &DocValue) -> String {
    match v {
        DocValue::Document(f) => format!("{{ {} }}", counted(f.len(), "field")),
        DocValue::Array(items) => format!("[ {} ]", counted(items.len(), "item")),
        other => {
            // The row names the type: `{"$oid": …}` around the value would only hide it.
            let text = match other {
                DocValue::ObjectId(_)
                | DocValue::DateTime(_)
                | DocValue::Decimal128(_)
                | DocValue::Binary { subtype: 3 | 4, .. }
                | DocValue::Int64(_) => match doc_field_value(Some(other)) {
                    Value::Text(t) => t,
                    Value::Int(n) => n.to_string(),
                    _ => other.to_relaxed_json(),
                },
                DocValue::Double(d) if !d.is_finite() => d.to_string().replace("inf", "Infinity"),
                _ => other.to_relaxed_json(),
            };
            match text.char_indices().nth(VALUE_CHARS) {
                Some((cut, _)) => format!("{}…", &text[..cut]),
                None => text,
            }
        }
    }
}

fn summary(doc: &DocValue) -> String {
    let n = match doc {
        DocValue::Document(f) => f.len(),
        _ => 0,
    };
    let fields = counted(n, "field");
    match doc.get("_id") {
        Some(id) => format!("_id: {} · {fields}", value_line(id)),
        None => fields,
    }
}

impl DocTreeState {
    /// Documents decoded for display (only the expanded ones).
    pub fn decoded(&self) -> usize {
        self.decoded.len()
    }

    /// The selected field: its dotted path and value.
    pub fn selected_field(&self) -> Option<(String, DocValue)> {
        let (doc, path) = self.field.as_ref()?;
        let value = at(self.decoded.get(doc)?, path)?.clone();
        Some((path_text(path), value))
    }

    /// Forgets everything shown (a new result).
    pub fn reset(&mut self) {
        *self = Self::default();
    }

    fn toggle(&mut self, chunks: &[DocChunk], doc: usize, path: Vec<Seg>) {
        let key = (doc, path);
        if !self.expanded.remove(&key) {
            if key.1.is_empty()
                && !self.decoded.contains_key(&doc)
                && let Some(d) = doc_at(chunks, doc)
            {
                self.decoded.insert(doc, d);
            }
            self.expanded.insert(key);
        } else if key.1.is_empty() {
            // A collapsed document is decoded again when it is next expanded.
            self.expanded.retain(|(d, _)| *d != doc);
            self.decoded.remove(&doc);
            if self.field.as_ref().is_some_and(|(d, _)| *d == doc) {
                self.field = None;
            }
        }
        self.built_for = None;
    }

    /// The selected row: a field, or a whole document.
    fn current(&self) -> Option<usize> {
        self.rows.iter().position(|row| match &self.field {
            Some((doc, path)) => row.doc == *doc && row.path == *path,
            None => row.path.is_empty() && Some(row.doc) == self.selected,
        })
    }

    /// Selects a whole document, as another view did, and shows its row.
    pub fn follow(&mut self, doc: usize) {
        self.selected = Some(doc);
        self.field = None;
        self.reveal = true;
    }

    fn select_row(&mut self, at: usize) -> DocAction {
        let Row { doc, path } = self.rows[at].clone();
        self.selected = Some(doc);
        self.field = (!path.is_empty()).then_some((doc, path));
        DocAction::Select(doc)
    }

    /// Whether the row holds others, and whether it is open.
    fn container(&self, row: &Row) -> (bool, bool) {
        let value = self
            .decoded
            .get(&row.doc)
            .and_then(|doc| at(doc, &row.path));
        let holds = row.path.is_empty()
            || matches!(value, Some(DocValue::Document(_) | DocValue::Array(_)));
        let open = self.expanded.contains(&(row.doc, row.path.clone()));
        (holds, open)
    }

    /// The arrows, Home, End and the Page keys move the selection; Right and Left also open
    /// and close, as in the explorer; Enter does either.
    fn keys(&mut self, ui: &egui::Ui, chunks: &[DocChunk], page: usize) -> Option<DocAction> {
        let last = self.rows.len().checked_sub(1)?;
        let key = ui.input_mut(|i| {
            [
                Key::ArrowDown,
                Key::ArrowUp,
                Key::ArrowLeft,
                Key::ArrowRight,
                Key::Home,
                Key::End,
                Key::PageDown,
                Key::PageUp,
                Key::Enter,
            ]
            .into_iter()
            .find(|key| i.consume_key(egui::Modifiers::NONE, *key))
        })?;
        let Some(current) = self.current() else {
            self.reveal = true;
            return Some(self.select_row(0));
        };
        let row = self.rows[current].clone();
        let (holds, open) = self.container(&row);
        let to = match key {
            Key::ArrowDown => current + 1,
            Key::ArrowUp => current.saturating_sub(1),
            Key::Home => 0,
            Key::End => last,
            Key::PageDown => current + page,
            Key::PageUp => current.saturating_sub(page),
            Key::ArrowRight if open => current + 1,
            Key::ArrowLeft if !open => (0..current).rev().find(|i| {
                let above = &self.rows[*i];
                above.doc == row.doc && above.path.len() < row.path.len()
            })?,
            _ if holds => {
                self.toggle(chunks, row.doc, row.path);
                return None;
            }
            _ => return None,
        };
        self.reveal = true;
        Some(self.select_row(to.min(last)))
    }

    fn rebuild(&mut self, total: usize) {
        if self.built_for == Some(total) {
            return;
        }
        let mut rows = Vec::with_capacity(total);
        for doc in 0..total {
            rows.push(Row {
                doc,
                path: Vec::new(),
            });
            if let Some(value) = self
                .decoded
                .get(&doc)
                .filter(|_| self.expanded.contains(&(doc, Vec::new())))
            {
                self.push_children(doc, value, &[], &mut rows);
            }
        }
        self.rows = rows;
        self.built_for = Some(total);
    }

    fn push_children(&self, doc: usize, value: &DocValue, path: &[Seg], rows: &mut Vec<Row>) {
        let Some(v) = at(value, path) else {
            return;
        };
        for seg in children(v) {
            let mut p = path.to_vec();
            p.push(seg);
            rows.push(Row {
                doc,
                path: p.clone(),
            });
            if self.expanded.contains(&(doc, p.clone())) {
                self.push_children(doc, value, &p, rows);
            }
        }
    }
}

/// Draws the documents of `chunks` as a tree. With `editable`, each document's menu offers
/// edit, duplicate and delete.
pub fn doc_tree(
    ui: &mut egui::Ui,
    state: &mut DocTreeState,
    chunks: &[DocChunk],
    editable: bool,
) -> Option<DocAction> {
    let total: usize = chunks.iter().map(DocChunk::len).sum();
    state.rebuild(total);
    let p = theme::palette(ui.ctx());
    let mut action = None;
    let mut toggle: Option<(usize, Vec<Seg>)> = None;
    let row_height = Spacing::ROW_TREE;
    // A focusable place of no size, as for the history list: only some rows are drawn.
    let list = ui.id().with("doc_tree_keys");
    let corner = egui::Rect::from_min_size(ui.cursor().min, egui::Vec2::ZERO);
    let focus = ui.interact(corner, list, Sense::focusable_noninteractive());
    let height = ui.available_height();
    if focus.has_focus() {
        ui.memory_mut(|m| {
            m.set_focus_lock_filter(
                list,
                egui::EventFilter {
                    vertical_arrows: true,
                    horizontal_arrows: true,
                    ..Default::default()
                },
            );
        });
        let page = ((height / row_height) as usize).max(1);
        action = state.keys(ui, chunks, page);
        state.rebuild(total);
    }
    let mut area = egui::ScrollArea::both()
        .id_salt("doc_tree")
        .auto_shrink(false);
    if std::mem::take(&mut state.reveal)
        && let Some(at) = state.current()
    {
        let id = ui.make_persistent_id(egui::IdSalt::new("doc_tree"));
        // `show_rows` spaces the rows.
        let step = row_height + ui.spacing().item_spacing.y;
        let top = at as f32 * step;
        let shown = egui::scroll_area::State::load(ui.ctx(), id).map_or(0.0, |s| s.offset.y);
        if top < shown {
            area = area.vertical_scroll_offset(top);
        } else if top + step > shown + height {
            area = area.vertical_scroll_offset(top + step - height);
        }
    }
    let shown = area.show_rows(ui, row_height, state.rows.len(), |ui, range| {
        for r in range {
            let Row { doc, path } = state.rows[r].clone();
            ui.horizontal(|ui| {
                ui.set_min_height(row_height);
                ui.add_space(path.len() as f32 * INDENT);
                let value = state.decoded.get(&doc).and_then(|d| at(d, &path));
                let container = path.is_empty()
                    || matches!(value, Some(DocValue::Document(_) | DocValue::Array(_)));
                let name = if path.is_empty() {
                    format!("document {}", doc + 1)
                } else {
                    seg_label(path.last().expect("a field row has a path"))
                };
                if container {
                    let open = state.expanded.contains(&(doc, path.clone()));
                    let (rect, arrow) =
                        ui.allocate_exact_size(vec2(ARROW_WIDTH, row_height), Sense::click());
                    let verb = if open { "Collapse" } else { "Expand" };
                    arrow.widget_info(|| {
                        WidgetInfo::labeled(WidgetType::Button, true, format!("{verb} {name}"))
                    });
                    ui.painter().text(
                        rect.center(),
                        egui::Align2::CENTER_CENTER,
                        if open {
                            icons::CARET_DOWN
                        } else {
                            icons::CARET_RIGHT
                        },
                        icons::font(ui, 12.0),
                        p.text_muted,
                    );
                    if arrow.clicked() {
                        ui.memory_mut(|m| m.request_focus(list));
                        toggle = Some((doc, path.clone()));
                    }
                } else {
                    ui.add_space(ARROW_WIDTH);
                }
                if path.is_empty() {
                    let (line, has_id) = state
                        .summaries
                        .entry(doc)
                        .or_insert_with(|| {
                            doc_at(chunks, doc).map_or_else(
                                || (String::new(), false),
                                |d| (summary(&d), d.get("_id").is_some()),
                            )
                        })
                        .clone();
                    // A document without `_id` cannot be found again: read-only.
                    let editable = editable && has_id;
                    let selected = state.selected == Some(doc);
                    let label = ui.selectable_label(selected, format!("({}) {line}", doc + 1));
                    if label.clicked() {
                        ui.memory_mut(|m| m.request_focus(list));
                        state.selected = Some(doc);
                        state.field = None;
                        action = Some(DocAction::Select(doc));
                    }
                    theme::context_menu(&label, |ui| {
                        if editable && menu::item(ui, icons::EDIT, "Edit document", None).clicked()
                        {
                            action = Some(DocAction::Edit(doc));
                            ui.close();
                        }
                        if menu::item(ui, icons::JSON, "Copy JSON", None).clicked() {
                            action = Some(DocAction::CopyJson(doc));
                            ui.close();
                        }
                        if editable && menu::item(ui, icons::DUPLICATE, "Duplicate", None).clicked()
                        {
                            action = Some(DocAction::Duplicate(doc));
                            ui.close();
                        }
                        if editable {
                            menu::separator(ui);
                        }
                        if editable
                            && menu::danger_item(ui, icons::DELETE, "Delete document…").clicked()
                        {
                            action = Some(DocAction::Delete(vec![doc]));
                            ui.close();
                        }
                    });
                } else {
                    let selected = state.field.as_ref() == Some(&(doc, path.clone()));
                    if ui.selectable_label(selected, &name).clicked() {
                        ui.memory_mut(|m| m.request_focus(list));
                        state.field = Some((doc, path.clone()));
                        state.selected = Some(doc);
                        action = Some(DocAction::Select(doc));
                    }
                    if let Some(v) = value {
                        ui.label(RichText::new(value_line(v)).monospace());
                        ui.label(RichText::new(v.type_name()).small().color(p.text_muted));
                    }
                }
            });
        }
    });
    // A click beside the text of a row gives the tree the keyboard too.
    if ui.rect_contains_pointer(shown.inner_rect) && ui.input(|i| i.pointer.primary_clicked()) {
        ui.memory_mut(|m| m.request_focus(list));
    }
    if let Some((doc, path)) = toggle {
        state.toggle(chunks, doc, path);
    }
    action
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn typed_scalars_show_their_value_bare() {
        for (value, text) in [
            (DocValue::ObjectId([7; 12]), "070707070707070707070707"),
            (DocValue::Int64(5), "5"),
            (DocValue::Decimal128("1.50".into()), "1.50"),
            (
                DocValue::Binary {
                    subtype: 4,
                    bytes: vec![0x11; 16],
                },
                "11111111-1111-1111-1111-111111111111",
            ),
            (DocValue::DateTime(0), "1970-01-01T00:00:00Z"),
            (DocValue::Double(f64::NAN), "NaN"),
            (DocValue::Double(f64::NEG_INFINITY), "-Infinity"),
            (DocValue::String("5".into()), "\"5\""),
        ] {
            assert_eq!(value_line(&value), text);
        }
    }

    #[test]
    fn one_field_and_one_item_are_singular() {
        let doc = DocValue::Document(vec![("_id".into(), DocValue::Int32(7))]);
        assert_eq!(value_line(&doc), "{ 1 field }");
        assert_eq!(summary(&doc), "_id: 7 · 1 field");
        assert_eq!(value_line(&DocValue::Array(vec![doc])), "[ 1 item ]");
        assert_eq!(value_line(&DocValue::Array(vec![])), "[ 0 items ]");
    }
}
