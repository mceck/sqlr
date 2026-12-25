//! Asks for the values of a statement's `:name` parameters before it runs. The values are
//! remembered for this App session only, by name, and never logged.

use std::collections::HashMap;

use egui::{RichText, TextEdit, UiBuilder, vec2};
use sqlr_core::{Dialect, FilledSpot, ParameterKind, ParameterValue, SqlSyntax};
use sqlr_core::{fill_parameters, parameters, written_position};
use sqlr_ui::RunRequest;
use sqlr_ui::theme::{self, Spacing};

use crate::app::SqlrApp;
use crate::confirm::PendingKind;

/// What waits for the values.
#[derive(Clone)]
pub(crate) enum Asked {
    Run(PendingKind),
    Explain { target: RunRequest, analyze: bool },
}

impl Asked {
    fn targets(&mut self) -> &mut [RunRequest] {
        match self {
            Self::Run(PendingKind::Single(target)) | Self::Explain { target, .. } => {
                std::slice::from_mut(target)
            }
            Self::Run(PendingKind::Script(targets)) => targets,
            Self::Run(PendingKind::Redis(_) | PendingKind::Doc(_)) => &mut [],
        }
    }
}

pub(crate) struct ParameterAsk {
    tab: u64,
    conn: String,
    run: Asked,
    /// Each name once, as first written.
    rows: Vec<(String, ParameterValue)>,
    opened: bool,
}

#[derive(Default)]
pub(crate) struct Parameters {
    pub(crate) ask: Option<ParameterAsk>,
    /// By lowercase name.
    last: HashMap<String, ParameterValue>,
}

/// A statement of the editor that was sent with values in place of its parameters.
pub(crate) struct Filled {
    origin: usize,
    written: String,
    sent: String,
    spots: Vec<FilledSpot>,
}

/// The filled statements of a tab, by where they start in the editor.
#[derive(Default)]
pub(crate) struct FilledStatements(Vec<Filled>);

impl FilledStatements {
    fn forget(&mut self, origin: usize) {
        self.0.retain(|f| f.origin != origin);
    }

    /// Where char `position` of the statement sent from `origin` is in the editor.
    pub(crate) fn place(&self, origin: usize, position: usize) -> usize {
        let filled = self.0.iter().find(|f| f.origin == origin);
        origin + filled.map_or(position, |f| written_position(&f.spots, position))
    }

    /// Whether `sent` is what ran for the editor's statement `written`.
    pub(crate) fn same(&self, written: &str, sent: &str) -> bool {
        written.trim() == sent.trim()
            || self
                .0
                .iter()
                .any(|f| f.written.trim() == written.trim() && f.sent.trim() == sent.trim())
    }
}

impl SqlrApp {
    /// Starts `run` on tab `key`, once the values of its parameters are known.
    pub(crate) fn run_asked(&mut self, key: u64, conn: &str, mut run: Asked) {
        let Some(tab) = self.tab(key) else {
            return;
        };
        let syntax = tab.editor.syntax().clone();
        let mut names: Vec<String> = Vec::new();
        for target in run.targets() {
            tab.filled.forget(target.origin);
            for parameter in parameters(&syntax, &target.sql) {
                let known = |n: &String| n.to_lowercase() == parameter.name.to_lowercase();
                if !names.iter().any(known) {
                    names.push(parameter.name);
                }
            }
        }
        if names.is_empty() {
            self.start_asked(key, conn, run);
            return;
        }
        let last = &self.parameters.last;
        let rows = names
            .into_iter()
            .map(|n| {
                let value = last.get(&n.to_lowercase()).cloned().unwrap_or_default();
                (n, value)
            })
            .collect();
        self.parameters.ask = Some(ParameterAsk {
            tab: key,
            conn: conn.to_string(),
            run,
            rows,
            opened: true,
        });
    }

    fn start_asked(&mut self, key: u64, conn: &str, run: Asked) {
        match run {
            Asked::Run(kind) => match self.needs_confirmation(key, conn, &kind) {
                Some(pending) => self.confirm = Some(pending),
                None => self.start_kind(key, conn, kind),
            },
            Asked::Explain { target, analyze } => self.start_explain(key, conn, target, analyze),
        }
    }

    /// Writes the values in the statements of `run`, remembering what was written.
    fn fill(&mut self, key: u64, run: &mut Asked, literals: &HashMap<String, String>) {
        let engine = self.engine.clone();
        let Some(tab) = self.tab(key) else {
            return;
        };
        let syntax: std::sync::Arc<SqlSyntax> = tab.editor.syntax().clone();
        for target in run.targets() {
            let value = |name: &str| literals.get(&name.to_lowercase()).cloned();
            let (sent, spots) = fill_parameters(&syntax, &target.sql, value);
            if spots.is_empty() {
                continue;
            }
            engine.hide_values(&sent, &target.sql);
            let written = std::mem::replace(&mut target.sql, sent.clone());
            tab.filled.0.push(Filled {
                origin: target.origin,
                written,
                sent,
                spots,
            });
        }
    }

    pub(crate) fn parameters_ui(&mut self, ctx: &egui::Context) {
        let Some(mut ask) = self.parameters.ask.take() else {
            return;
        };
        let Some(dialect) = self.dialects.get(&ask.conn).cloned() else {
            return;
        };
        let conn = self.connection(&ask.conn).map(|c| c.name.clone());
        let action = match ask.run {
            Asked::Run(_) => "Run",
            Asked::Explain { analyze: false, .. } => "Explain",
            Asked::Explain { analyze: true, .. } => "Explain Analyze",
        };
        let title = match ask.rows.as_slice() {
            [_] => "Parameter value",
            _ => "Parameter values",
        };
        let mut go = false;
        let mut as_written = false;
        let subtitle = conn.map(|c| format!("{action} on {c}")).unwrap_or_default();
        let response = theme::Dialog::new("parameters", theme::icons::RUN, title)
            .subtitle(&subtitle)
            .width(520.0)
            .show(ctx, |d| {
                d.body(|ui| rows_ui(ui, &mut ask.rows, std::mem::take(&mut ask.opened)));
                let wrong = blocked(&ask.rows, &*dialect);
                d.footer(|f| {
                    go = f.primary(action, wrong.as_deref());
                    f.cancel();
                    as_written = f.secondary(&format!("{action} as written"), true);
                });
            });
        if response.closed {
            return;
        }
        if as_written {
            self.start_asked(ask.tab, &ask.conn, ask.run);
        } else if go {
            let mut literals = HashMap::new();
            for (name, value) in ask.rows {
                let name = name.to_lowercase();
                if let Ok(literal) = value.literal(&*dialect) {
                    literals.insert(name.clone(), literal);
                }
                self.parameters.last.insert(name, value);
            }
            let mut run = ask.run;
            self.fill(ask.tab, &mut run, &literals);
            self.start_asked(ask.tab, &ask.conn, run);
        } else {
            self.parameters.ask = Some(ask);
        }
    }
}

/// Why the values cannot be used yet.
fn blocked(rows: &[(String, ParameterValue)], dialect: &dyn Dialect) -> Option<String> {
    rows.iter().find_map(|(name, value)| {
        let wrong = value.literal(dialect).err()?;
        Some(format!(":{name}: {}", wrong.to_lowercase()))
    })
}

/// A row for each parameter: its name, its value and the kind of the value. Tab goes from
/// value to value, then to the kinds.
fn rows_ui(ui: &mut egui::Ui, rows: &mut [(String, ParameterValue)], opened: bool) {
    const ROW: f32 = 28.0;
    const KIND: f32 = 96.0;
    ui.spacing_mut().item_spacing.y = Spacing::S;
    let p = theme::palette(ui.ctx());
    let full = ui.available_width();
    let name_w = (full * 0.32).floor();
    let lines: Vec<egui::Rect> = rows
        .iter()
        .map(|_| {
            ui.allocate_exact_size(vec2(full, ROW), egui::Sense::hover())
                .0
        })
        .collect();
    let part = |line: egui::Rect, from: f32, to: f32| {
        egui::Rect::from_x_y_ranges(line.left() + from..=line.left() + to, line.y_range())
    };
    let layout = egui::Layout::left_to_right(egui::Align::Center);
    for (i, ((name, value), line)) in rows.iter_mut().zip(&lines).enumerate() {
        let at = part(*line, 0.0, name_w);
        let label = ui
            .scope_builder(UiBuilder::new().max_rect(at).layout(layout), |ui| {
                let text = RichText::new(format!(":{name}")).monospace();
                ui.add(egui::Label::new(text).truncate())
            })
            .inner;
        let at = part(*line, name_w + Spacing::S, full - KIND - Spacing::M);
        ui.scope_builder(UiBuilder::new().max_rect(at).layout(layout), |ui| {
            let kind = value.kind();
            let hint = match kind {
                ParameterKind::Text => "Empty text",
                ParameterKind::Number => "0",
                ParameterKind::Null => "NULL",
                ParameterKind::Sql => "1, 2, 3 or CURRENT_DATE",
            };
            ui.add_enabled_ui(kind != ParameterKind::Null, |ui| {
                let mut nothing = String::new();
                let text = if kind == ParameterKind::Null {
                    &mut nothing
                } else {
                    &mut value.text
                };
                let edit = TextEdit::singleline(text)
                    .id_salt(("parameter", i))
                    .hint_text(RichText::new(hint).color(p.text_muted))
                    .min_size(vec2(0.0, 26.0))
                    .vertical_align(egui::Align::Center)
                    .desired_width(f32::INFINITY);
                let field = sqlr_ui::text_edit(ui, edit).labelled_by(label.id);
                if opened && i == 0 {
                    sqlr_ui::focus_and_select(&field, &value.text);
                }
            });
        });
    }
    for (i, ((name, value), line)) in rows.iter_mut().zip(&lines).enumerate() {
        let at = part(*line, full - KIND, full);
        ui.scope_builder(UiBuilder::new().max_rect(at).layout(layout), |ui| {
            let mut kind = value.kind();
            let combo = egui::ComboBox::from_id_salt(("parameter_kind", i))
                .width(KIND)
                .selected_text(kind.label())
                .show_ui(ui, |ui| {
                    for k in ParameterKind::ALL {
                        if ui.selectable_value(&mut kind, k, k.label()).clicked() {
                            value.chosen = Some(k);
                        }
                    }
                });
            combo.response.widget_info(|| {
                egui::WidgetInfo::labeled(
                    egui::WidgetType::ComboBox,
                    true,
                    format!("Kind of :{name}"),
                )
            });
        });
    }
    ui.add_space(Spacing::S);
    theme::hint(
        ui,
        "SQL is written as typed: a list for IN, a date, a function. Values are kept until sqlr closes.",
    );
}
