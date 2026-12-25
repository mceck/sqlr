//! Short-lived notices stacked at the bottom right of the window, or at its top over a dialog.

use std::collections::VecDeque;
use std::path::{Path, PathBuf};

use egui::{Align2, CornerRadius, Id, Margin, Order, Rect, RichText, Sense, vec2};

use crate::theme::{self, Spacing, icons};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ToastKind {
    Info,
    Success,
    Error,
}

impl ToastKind {
    /// Seconds a toast stays, its fade included.
    fn life(self) -> f64 {
        match self {
            Self::Info | Self::Success => 4.0,
            Self::Error => 8.0,
        }
    }
}

/// The most toasts shown at once; later ones wait for a free slot.
const MAX_TOASTS: usize = 3;
/// Seconds over which a toast fades out at the end of its life.
const FADE: f64 = 0.6;

struct Toast {
    kind: ToastKind,
    text: String,
    /// The `input.time` it was first shown at.
    born: Option<f64>,
    /// It stays until it is dismissed.
    kept: bool,
    /// The file it is about: its folder is one click away.
    file: Option<PathBuf>,
    id: u64,
}

impl Toast {
    /// Seconds left at `now`, its fade included.
    fn left(&self, now: f64) -> f64 {
        if self.kept {
            return f64::INFINITY;
        }
        // Something to click needs the time to reach it.
        let life = if self.file.is_some() {
            ToastKind::Error.life()
        } else {
            self.kind.life()
        };
        life - (now - self.born.unwrap_or(now))
    }
}

/// The toast queue: [`Toasts::push`] from anywhere, [`Toasts::show`] once per frame.
#[derive(Default)]
pub struct Toasts {
    items: VecDeque<Toast>,
    next_id: u64,
    show_in_folder: Option<PathBuf>,
}

impl Toasts {
    /// Adds a toast. A notice or an error already there starts its time again instead of
    /// standing twice; each success is an event of its own.
    pub fn push(&mut self, kind: ToastKind, text: impl Into<String>) {
        self.add(kind, text.into(), false, None);
    }

    /// Adds a toast that stays until it is dismissed: for what happens while the person is
    /// away.
    pub fn push_kept(&mut self, kind: ToastKind, text: impl Into<String>) {
        self.add(kind, text.into(), true, None);
    }

    /// Adds the success of a written `file`, with a link that shows it in its folder.
    pub fn push_file(&mut self, text: impl Into<String>, file: &Path) {
        self.add(ToastKind::Success, text.into(), false, Some(file.into()));
    }

    /// The file whose "Show in folder" was clicked, once.
    pub fn take_show_in_folder(&mut self) -> Option<PathBuf> {
        self.show_in_folder.take()
    }

    fn add(&mut self, kind: ToastKind, text: String, kept: bool, file: Option<PathBuf>) {
        if kind != ToastKind::Success
            && let Some(same) = self
                .items
                .iter_mut()
                .find(|t| t.kind == kind && t.text == text)
        {
            same.born = None;
            same.kept |= kept;
            return;
        }
        self.next_id += 1;
        self.items.push_back(Toast {
            kind,
            text,
            born: None,
            kept,
            file,
            id: self.next_id,
        });
    }

    /// The texts of the toasts shown and waiting, oldest first.
    pub fn texts(&self) -> Vec<String> {
        self.items.iter().map(|t| t.text.clone()).collect()
    }

    /// Drops expired toasts and paints the oldest three above the status bar and a result's
    /// own bar (its Export button stays in reach), each with a
    /// 3 px bar in its kind's color and a Dismiss button, fading out over its last 0.6 s.
    /// A toast's time starts when it is first shown; a hovered error stays.
    pub fn show(&mut self, ctx: &egui::Context) {
        let now = ctx.input(|i| i.time);
        self.items.retain(|t| t.left(now) > 0.0);
        for t in self.items.iter_mut().take(MAX_TOASTS) {
            t.born.get_or_insert(now);
        }
        if self.items.is_empty() {
            return;
        }
        let p = theme::palette(ctx);
        // Over a dialog they stand at the top, on it: at the bottom are its buttons.
        let dialog = ctx.memory(|m| m.top_modal_layer().is_some());
        let (id, align, offset, order) = if dialog {
            let offset = vec2(0.0, Spacing::S);
            (
                "sqlr_toasts_dialog",
                Align2::CENTER_TOP,
                offset,
                Order::Tooltip,
            )
        } else {
            let offset = vec2(-Spacing::XL, -(2.0 * Spacing::STATUS + Spacing::M));
            (
                "sqlr_toasts",
                Align2::RIGHT_BOTTOM,
                offset,
                Order::Foreground,
            )
        };
        let mut dismissed = Vec::new();
        egui::Area::new(Id::new(id))
            .anchor(align, offset)
            .order(order)
            .show(ctx, |ui| {
                ui.set_width(Spacing::TOAST_WIDTH);
                ui.spacing_mut().item_spacing.y = Spacing::S;
                for t in self.items.iter_mut().take(MAX_TOASTS) {
                    let born = t.born.unwrap_or(now);
                    let left = t.left(now);
                    let bar = match t.kind {
                        ToastKind::Info => p.accent,
                        ToastKind::Success => p.success,
                        ToastKind::Error => p.error,
                    };
                    let rect = ui
                        .scope(|ui| {
                            ui.set_opacity((left / FADE).clamp(0.0, 1.0) as f32);
                            egui::Frame::new()
                                .fill(p.bg_raised)
                                .stroke(egui::Stroke::new(1.0, p.border_input))
                                .corner_radius(CornerRadius::same(Spacing::RADIUS_M))
                                .shadow(ui.visuals().popup_shadow)
                                .inner_margin(Margin {
                                    left: (Spacing::L + Spacing::TOAST_BAR) as i8,
                                    right: Spacing::L as i8,
                                    top: Spacing::M as i8,
                                    bottom: Spacing::M as i8,
                                })
                                .show(ui, |ui| {
                                    ui.set_width(ui.available_width());
                                    ui.horizontal_top(|ui| {
                                        let text = ui.available_width() - 20.0 - Spacing::S;
                                        // The link goes under the text, however long that is.
                                        ui.vertical(|ui| {
                                            ui.set_width(text);
                                            let label = ui.add(
                                                egui::Label::new(
                                                    RichText::new(&t.text).color(p.text),
                                                )
                                                .wrap(),
                                            );
                                            if let Some(file) = &t.file {
                                                label.on_hover_text(file.display().to_string());
                                                if ui.link("Show in folder").clicked() {
                                                    self.show_in_folder = Some(file.clone());
                                                }
                                            }
                                        });
                                        if icons::row_button(ui, icons::CLOSE, "Dismiss").clicked()
                                        {
                                            dismissed.push(t.id);
                                        }
                                    });
                                })
                                .response
                                .rect
                        })
                        .inner;
                    let stripe = Rect::from_min_size(
                        rect.min + vec2(1.0, 1.0),
                        vec2(Spacing::TOAST_BAR, rect.height() - 2.0),
                    );
                    ui.painter().rect_filled(
                        stripe,
                        CornerRadius {
                            nw: Spacing::RADIUS_M,
                            sw: Spacing::RADIUS_M,
                            ne: 0,
                            se: 0,
                        },
                        bar.gamma_multiply((left / FADE).clamp(0.0, 1.0) as f32),
                    );
                    let hovered = ui
                        .interact(rect, Id::new(("sqlr_toast", t.id)), Sense::hover())
                        .contains_pointer();
                    if hovered && (t.kind == ToastKind::Error || t.file.is_some()) {
                        // Keep at least a second before the fade starts.
                        t.born = Some(born.max(now - (ToastKind::Error.life() - FADE - 1.0)));
                    }
                }
            });
        self.items.retain(|t| !dismissed.contains(&t.id));
        // Wake up for the next fade step, or when the next toast starts fading.
        let next = self
            .items
            .iter()
            .take(MAX_TOASTS)
            .map(|t| t.left(now) - FADE)
            .fold(f64::INFINITY, f64::min);
        // No toast left: nothing to wake up for (infinity is not a Duration).
        if next.is_finite() {
            let wait = if next <= 0.0 { 1.0 / 30.0 } else { next };
            ctx.request_repaint_after(std::time::Duration::from_secs_f64(wait));
        }
    }
}
