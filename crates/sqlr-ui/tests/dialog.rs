//! The shared dialog: header, body, footer and keyboard behaviour.

use egui::Key;
use egui_kittest::Harness;
use egui_kittest::kittest::{NodeT, Queryable};
use sqlr_ui::theme::{self, Dialog, Palette, icons};

#[derive(Default)]
struct State {
    /// The reason the primary is disabled, if it is.
    blocked: Option<&'static str>,
    danger: bool,
    rows: usize,
    primary: usize,
    closed: usize,
    secondary: usize,
}

fn harness(size: (f32, f32), state: State) -> Harness<'static, State> {
    Harness::builder().with_size(size).build_ui_state(
        |ui, s: &mut State| {
            theme::apply(ui.ctx(), &Palette::dark(), 13.0);
            let mut dialog = Dialog::new("test", icons::EXPORT, "Export orders")
                .subtitle("Choose the format of the file")
                .width(460.0);
            if s.danger {
                dialog = dialog.danger();
            }
            let response = dialog.show(ui.ctx(), |d| {
                d.body(|ui| {
                    ui.label("Body text");
                    for i in 0..s.rows {
                        ui.label(format!("Row {i}"));
                    }
                });
                d.footer(|f| {
                    if f.secondary("Save as task", true) {
                        s.secondary += 1;
                    }
                    let clicked = if s.danger {
                        f.danger("Delete", s.blocked)
                    } else {
                        f.primary("Export", s.blocked)
                    };
                    if clicked {
                        s.primary += 1;
                    }
                    f.cancel();
                });
            });
            if response.closed {
                s.closed += 1;
            }
        },
        state,
    )
}

#[test]
fn the_header_names_the_dialog_and_its_close_button_closes_it() {
    let mut h = harness((900.0, 700.0), State::default());
    h.run_steps(3);
    h.get_by_label("Export orders");
    h.get_by_label("Choose the format of the file");
    h.get_by_label("Export orders dialog");
    h.get_by_label("Close Export orders").click();
    h.run();
    assert_eq!(h.state().closed, 1);
    assert_eq!(h.state().primary, 0);
}

#[test]
fn escape_and_cancel_close_the_dialog() {
    let mut h = harness((900.0, 700.0), State::default());
    h.run_steps(3);
    h.key_press(Key::Escape);
    h.run();
    assert_eq!(h.state().closed, 1);
    h.get_by_label("Cancel").click();
    h.run();
    assert_eq!(h.state().closed, 2);
    assert_eq!(h.state().primary, 0);
}

#[test]
fn the_footer_puts_secondary_actions_left_and_cancel_before_the_primary() {
    let mut h = harness((900.0, 700.0), State::default());
    h.run_steps(3);
    let secondary = h.get_by_label("Save as task").rect();
    let cancel = h.get_by_label("Cancel").rect();
    let primary = h.get_by_label("Export").rect();
    assert!(
        secondary.right() < cancel.left(),
        "{secondary:?} {cancel:?}"
    );
    assert!(cancel.right() < primary.left(), "{cancel:?} {primary:?}");
    assert!(
        (cancel.center().y - primary.center().y).abs() < 1.0
            && (secondary.center().y - primary.center().y).abs() < 1.0
    );
    h.get_by_label("Save as task").click();
    h.run();
    assert_eq!(h.state().secondary, 1);
    assert_eq!(h.state().closed, 0);
}

#[test]
fn enter_presses_the_enabled_primary() {
    let mut h = harness((900.0, 700.0), State::default());
    h.run_steps(3);
    h.key_press(Key::Enter);
    h.run();
    assert_eq!(h.state().primary, 1);
    h.get_by_label("Export").click();
    h.run();
    assert_eq!(h.state().primary, 2);
}

#[test]
fn a_disabled_primary_says_why() {
    let state = State {
        blocked: Some("Choose a file to import"),
        ..State::default()
    };
    let mut h = harness((900.0, 700.0), state);
    h.run_steps(3);
    assert!(h.get_by_label("Export").accesskit_node().is_disabled());
    let reason = h.get_by_label("Choose a file to import").rect();
    assert!(reason.right() < h.get_by_label("Cancel").rect().left());
    h.key_press(Key::Enter);
    h.run();
    assert_eq!(
        h.state().primary,
        0,
        "Enter must not press a disabled primary"
    );
}

#[test]
fn a_destructive_dialog_focuses_cancel_and_ignores_enter() {
    let state = State {
        danger: true,
        ..State::default()
    };
    let mut h = harness((900.0, 700.0), state);
    h.run_steps(3);
    assert!(h.get_by_label("Cancel").accesskit_node().is_focused());
    h.get_by_label("Delete");
    // Enter presses the focused Cancel, never Delete.
    h.key_press(Key::Enter);
    h.run();
    assert_eq!(h.state().primary, 0);
    assert_eq!(h.state().closed, 1);
    h.get_by_label("Delete").click();
    h.run();
    assert_eq!(h.state().primary, 1);
}

#[test]
fn a_long_body_scrolls_and_keeps_the_footer_on_a_small_window() {
    let state = State {
        rows: 80,
        ..State::default()
    };
    let mut h = harness((520.0, 360.0), state);
    h.run_steps(6);
    let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(520.0, 360.0));
    let dialog = h.get_by_label("Export orders dialog").rect();
    assert!(
        screen.contains_rect(dialog),
        "dialog {dialog:?} leaves the window"
    );
    for action in ["Cancel", "Export", "Close Export orders"] {
        let rect = h.get_by_label(action).rect();
        assert!(
            dialog.contains_rect(rect),
            "{action} {rect:?} outside {dialog:?}"
        );
    }
    // The last rows are scrolled away, not drawn past the footer.
    let last = h.query_by_label("Row 79");
    assert!(
        last.is_none_or(|n| n.rect().top() >= dialog.bottom()
            || !dialog.contains_rect(n.rect())
            || n.rect().bottom() <= h.get_by_label("Cancel").rect().top()),
        "Row 79 overlaps the footer"
    );
}

#[test]
fn a_short_dialog_fits_its_content() {
    let mut h = harness((900.0, 900.0), State::default());
    h.run_steps(4);
    let dialog = h.get_by_label("Export orders dialog").rect();
    assert!(
        dialog.height() < 220.0,
        "a one-line body should not leave empty space: {dialog:?}"
    );
    // Centered on the window.
    assert!((dialog.center().x - 450.0).abs() < 2.0, "{dialog:?}");
    assert!((dialog.center().y - 450.0).abs() < 2.0, "{dialog:?}");
}

/// It opens at its final size: one that grows for a few frames moves its buttons from under
/// a click.
/// A dialog opened again starts at its first field, wherever it was left.
#[test]
fn a_dialog_opens_at_the_top() {
    struct Open(bool);
    let mut h = Harness::builder().with_size((520.0, 360.0)).build_ui_state(
        |ui, open: &mut Open| {
            theme::apply(ui.ctx(), &Palette::dark(), 13.0);
            if open.0 {
                Dialog::new("again", icons::EXPORT, "Export")
                    .width(460.0)
                    .show(ui.ctx(), |d| {
                        d.body(|ui| {
                            for i in 0..60 {
                                ui.label(format!("Row {i}"));
                            }
                        });
                        d.footer(|f| {
                            f.cancel();
                        });
                    });
            }
        },
        Open(true),
    );
    h.run_steps(4);
    let top = h.get_by_label("Row 0").rect();
    h.hover_at(egui::pos2(260.0, 180.0));
    h.event(egui::Event::MouseWheel {
        unit: egui::MouseWheelUnit::Point,
        delta: egui::vec2(0.0, -400.0),
        modifiers: egui::Modifiers::NONE,
        phase: egui::TouchPhase::Move,
    });
    h.run_steps(30);
    assert_ne!(h.get_by_label("Row 0").rect(), top, "it scrolled");
    h.state_mut().0 = false;
    h.run_steps(3);
    h.state_mut().0 = true;
    h.run_steps(4);
    assert_eq!(h.get_by_label("Row 0").rect(), top);
}

#[test]
fn a_dialog_opens_at_its_size() {
    let mut moved = Vec::new();
    for rows in (0..60).step_by(3) {
        let mut h = harness(
            (900.0, 700.0),
            State {
                rows,
                ..State::default()
            },
        );
        // `build_ui_state` ran the first frame.
        let opened = h.get_by_label("Cancel").rect();
        h.run_steps(12);
        let settled = h.get_by_label("Cancel").rect();
        if settled != opened {
            moved.push(format!("{rows} rows: {opened:?} then {settled:?}"));
        }
    }
    assert!(moved.is_empty(), "{}", moved.join("\n"));
}

/// Tab brings the control it goes to into view, down and back up.
#[test]
fn the_body_follows_the_keyboard() {
    let mut h = Harness::builder().with_size((520.0, 360.0)).build_ui_state(
        |ui, _: &mut ()| {
            theme::apply(ui.ctx(), &Palette::dark(), 13.0);
            Dialog::new("follow", icons::EXPORT, "Export")
                .width(460.0)
                .show(ui.ctx(), |d| {
                    d.body(|ui| {
                        for i in 0..30 {
                            let _ = ui.button(format!("Choice {i}"));
                        }
                    });
                    d.footer(|f| {
                        f.cancel();
                    });
                });
        },
        (),
    );
    h.run_steps(4);
    let visible = |h: &Harness<'_, ()>, name: &str| {
        let row = h.get_by_label(name).rect();
        row.top() > h.get_by_label("Close Export").rect().bottom()
            && row.bottom() < h.get_by_label("Cancel").rect().top()
    };
    h.get_by_label("Choice 0").focus();
    h.run_steps(3);
    for (key, last) in [
        (egui::Modifiers::NONE, "Choice 20"),
        (egui::Modifiers::SHIFT, "Choice 0"),
    ] {
        assert!(!visible(&h, last), "{last} is out of view at first");
        for _ in 0..20 {
            h.key_press_modifiers(key, Key::Tab);
            h.run_steps(2);
        }
        h.run_steps(40);
        assert!(h.get_by_label(last).is_focused(), "{last}");
        assert!(visible(&h, last), "{last}");
    }
}

/// A field that asks for the keyboard as a click opens the dialog gets it and keeps it.
#[test]
fn a_dialog_opens_on_its_first_field() {
    #[derive(Default)]
    struct Open {
        open: bool,
        asked: bool,
        text: String,
    }
    let mut h = Harness::builder().with_size((900.0, 700.0)).build_ui_state(
        |ui, state: &mut Open| {
            theme::apply(ui.ctx(), &Palette::dark(), 13.0);
            state.open |= ui.button("Open").clicked();
            if !state.open {
                return;
            }
            Dialog::new("first", icons::EXPORT, "Export")
                .width(460.0)
                .show(ui.ctx(), |d| {
                    d.body(|ui| {
                        theme::scroll_body(ui, "form", 300.0, 300.0, |ui| {
                            let field = ui.text_edit_singleline(&mut state.text);
                            if !std::mem::replace(&mut state.asked, true) {
                                field.request_focus();
                            }
                        });
                    });
                    d.footer(|f| {
                        f.cancel();
                    });
                });
        },
        Open::default(),
    );
    h.run_steps(4);
    h.get_by_label("Open").click();
    h.run_steps(4);
    h.event(egui::Event::Text("shop".into()));
    h.run_steps(2);
    assert_eq!(h.state().text, "shop");
}
