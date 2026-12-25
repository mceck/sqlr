use std::sync::Arc;

use egui::{Event, Key, Modifiers, PointerButton, Pos2, vec2};
use egui_kittest::Harness;
use egui_kittest::kittest::Queryable;
use sqlr_core::{Cell, ChunkBuilder, ColumnKind, ColumnMeta, DisplayHint, RowBuffer};
use sqlr_ui::{GridOutput, GridState, MAX_CELL_CHARS, cell_display, result_grid};

fn columns() -> Arc<[ColumnMeta]> {
    Arc::from(vec![
        ColumnMeta::new("id", "int8", ColumnKind::Int, DisplayHint::Number),
        ColumnMeta::new("name", "text", ColumnKind::Text, DisplayHint::Plain),
    ])
}

fn buffer(rows: usize, chunk_rows: usize) -> RowBuffer {
    let cols = columns();
    let mut buf = RowBuffer::new(cols.clone());
    let mut next = 0;
    while next < rows {
        let end = (next + chunk_rows).min(rows);
        let mut b = ChunkBuilder::new(cols.clone());
        for i in next..end {
            let name = format!("name {i}");
            b.push_row(&[Cell::Int(i as i64), Cell::Text(&name)])
                .unwrap();
        }
        buf.push_chunk(b.finish());
        next = end;
    }
    buf
}

struct App {
    state: GridState,
    rows: RowBuffer,
    more: bool,
    out: GridOutput,
}

fn harness(rows: usize, more: bool) -> Harness<'static, App> {
    let app = App {
        state: GridState::default(),
        rows: buffer(rows, 500),
        more,
        out: GridOutput {
            need_more: false,
            selection_changed: false,
        },
    };
    let mut h = Harness::builder()
        .with_size(vec2(1000.0, 600.0))
        .build_ui_state(
            |ui, app: &mut App| {
                app.out = result_grid(ui, &mut app.state, &app.rows, app.more);
            },
            app,
        );
    h.run_steps(2);
    h
}

#[test]
fn an_empty_result_says_so() {
    harness(0, false).get_by_label("No rows");
    // Rows may still come.
    assert!(harness(0, true).query_by_label("No rows").is_none());

    let mut h = harness(0, false);
    h.state_mut().state.where_filter = "id > 10".into();
    h.run_steps(2);
    h.get_by_label("No rows match the filter");
}

fn click(h: &mut Harness<'static, App>, pos: Pos2) {
    for pressed in [true, false] {
        h.event(Event::PointerButton {
            pos,
            button: PointerButton::Primary,
            pressed,
            modifiers: Modifiers::NONE,
        });
    }
    h.run_steps(2);
}

fn double_click(h: &mut Harness<'static, App>, pos: Pos2) {
    // The harness advances a quarter second per frame.
    h.ctx
        .options_mut(|o| o.input_options.max_double_click_delay = 2.0);
    for _ in 0..2 {
        for pressed in [true, false] {
            h.event(Event::PointerButton {
                pos,
                button: PointerButton::Primary,
                pressed,
                modifiers: Modifiers::NONE,
            });
        }
        // One frame apart is 0.25 s, inside egui's double-click delay.
        h.run_steps(1);
    }
    h.run_steps(1);
}

fn drag(h: &mut Harness<'static, App>, from: Pos2, to: Pos2) {
    h.event(Event::PointerMoved(from));
    h.run_steps(1);
    h.event(Event::PointerButton {
        pos: from,
        button: PointerButton::Primary,
        pressed: true,
        modifiers: Modifiers::NONE,
    });
    h.run_steps(1);
    h.event(Event::PointerMoved(to));
    h.run_steps(1);
    h.event(Event::PointerButton {
        pos: to,
        button: PointerButton::Primary,
        pressed: false,
        modifiers: Modifiers::NONE,
    });
    h.run_steps(2);
}

#[test]
fn dragging_a_header_boundary_resizes_cells_without_sorting() {
    let mut h = harness(50, false);
    let before = h.get_by_label("0").rect();
    let header = h.get_by_label("id").rect();
    let from = header.right_center();
    drag(&mut h, from, from + vec2(150.0, 0.0));
    let after = h.get_by_label("0").rect();
    assert!(
        (after.width() - before.width() - 150.0).abs() < 1.0,
        "{before:?} -> {after:?}"
    );
    assert!(h.state().state.sort.is_empty());
    assert_eq!(h.state().state.selected, None);
    assert!((h.get_by_label("name 0").rect().left() - after.right()).abs() < 1.0);

    // A newly fetched page changes the width sample but keeps the user's width.
    let columns = h.state().rows.columns().to_vec().into();
    let mut chunk = ChunkBuilder::new(columns);
    chunk
        .push_row(&[
            Cell::Int(50),
            Cell::Text("a much longer name arriving on a new page"),
        ])
        .unwrap();
    h.state_mut().rows.push_chunk(chunk.finish());
    h.run_steps(2);
    assert!((h.get_by_label("0").rect().width() - after.width()).abs() < 1.0);
}

#[test]
fn last_column_can_grow_past_automatic_width_and_shrink_to_minimum() {
    let mut h = harness(50, false);
    let from = h.get_by_label("name").rect().right_center();
    drag(&mut h, from, from + vec2(550.0, 0.0));
    assert!(h.get_by_label("name 0").rect().width() > 550.0);
    let from = h.get_by_label("name").rect().right_center();
    drag(&mut h, from, from - vec2(900.0, 0.0));
    assert!((h.get_by_label("name 0").rect().width() - 60.0).abs() < 1.0);
    assert!(h.state().state.sort.is_empty());
}

#[test]
fn double_clicking_a_header_boundary_fits_the_column_to_its_values() {
    let mut h = harness(50, false);
    let fitted = h.get_by_label("name 0").rect().width();

    // Widen the column, then fit it back.
    let from = h.get_by_label("name").rect().right_center();
    drag(&mut h, from, from + vec2(300.0, 0.0));
    assert!(h.get_by_label("name 0").rect().width() > fitted + 250.0);
    let at = h.get_by_label("name").rect().right_center();
    h.event(Event::PointerMoved(at));
    h.run_steps(1);
    double_click(&mut h, at);
    assert!((h.get_by_label("name 0").rect().width() - fitted).abs() < 1.0);
    assert!(h.state().state.sort.is_empty());
}

#[test]
fn fitting_a_column_reads_rows_past_the_initial_width_sample() {
    let mut h = harness(50, false);
    let fitted = h.get_by_label("name 0").rect().width();
    let columns = h.state().rows.columns().to_vec().into();
    let mut chunk = ChunkBuilder::new(columns);
    chunk
        .push_row(&[Cell::Int(50), Cell::Text(&"w".repeat(150))])
        .unwrap();
    h.state_mut().rows.push_chunk(chunk.finish());
    h.run_steps(2);
    let at = h.get_by_label("name").rect().right_center();
    h.event(Event::PointerMoved(at));
    h.run_steps(1);
    double_click(&mut h, at);
    assert!(h.get_by_label("name 0").rect().width() > fitted + 500.0);
}

#[test]
fn cell_display_rules() {
    assert_eq!(cell_display(Cell::Null), "NULL");
    assert_eq!(cell_display(Cell::Text("a\nb")), "a⏎b");
    assert_eq!(cell_display(Cell::Int(5)), "5");
}

#[test]
fn long_multiline_cell_is_truncated_single_line() {
    let text = "x".repeat(5000) + "\nmore";
    let shown = cell_display(Cell::Text(&text));
    assert_eq!(shown.chars().count(), MAX_CELL_CHARS + 1);
    assert!(shown.ends_with('…'));
    assert!(!shown.contains('\n'));
    // Multi-byte characters never split.
    let emoji = "😀".repeat(1000);
    assert_eq!(
        cell_display(Cell::Text(&emoji)).chars().count(),
        MAX_CELL_CHARS + 1
    );
}

#[test]
fn renders_only_visible_rows() {
    let mut h = Harness::builder()
        .with_size(vec2(1000.0, 600.0))
        .build_ui_state(
            |ui, app: &mut App| {
                app.out = result_grid(ui, &mut app.state, &app.rows, app.more);
            },
            App {
                state: GridState::default(),
                rows: buffer(100_000, 500),
                more: false,
                out: GridOutput {
                    need_more: false,
                    selection_changed: false,
                },
            },
        );
    h.step();
    let visible = &h.state().state.last_visible_rows;
    assert!(visible.len() < 60, "{visible:?}");
    assert_eq!(visible.start, 0);
}

#[test]
fn need_more_near_end() {
    let mut h = harness(120, true);
    assert!(!h.state().out.need_more);
    h.state_mut().state.scroll_to_row = Some(119);
    h.run_steps(2);
    assert!(h.state().out.need_more);
}

#[test]
fn no_need_more_when_complete() {
    let mut h = harness(120, false);
    h.state_mut().state.scroll_to_row = Some(119);
    h.run_steps(2);
    assert!(!h.state().out.need_more);
}

/// The center of the first data cell (id 0), right of the row numbers.
fn first_cell_pos(h: &Harness<'static, App>) -> Pos2 {
    h.get_by_label("0").rect().center()
}

/// The ends of a long result are one key away.
#[test]
fn command_and_an_arrow_go_to_the_edges() {
    let mut h = harness(5000, false);
    let pos = first_cell_pos(&h);
    click(&mut h, pos);
    let cols = h.state().rows.columns().len();
    let mut go = |modifiers: Modifiers, key: Key| {
        h.key_press_modifiers(modifiers, key);
        h.run_steps(3);
        let state = &h.state().state;
        (state.selection.cursor, state.last_visible_rows.clone())
    };
    let command = Modifiers::COMMAND;
    let (cursor, seen) = go(command, Key::ArrowDown);
    assert_eq!(cursor, (4999, 0));
    assert!(seen.contains(&4999), "{seen:?}");
    assert_eq!(go(command, Key::ArrowRight).0, (4999, cols - 1));
    assert_eq!(go(command, Key::ArrowUp).0, (0, cols - 1));
    assert_eq!(go(command, Key::ArrowLeft).0, (0, 0));
    assert_eq!(go(command, Key::End).0, (4999, cols - 1));
    assert_eq!(go(command, Key::Home).0, (0, 0));
    // With Shift it selects up to there.
    go(command | Modifiers::SHIFT, Key::ArrowDown);
    let selection = h.state().state.selection;
    assert_eq!((selection.anchor, selection.cursor), ((0, 0), (4999, 0)));
}

#[test]
fn click_selects_cell() {
    let mut h = harness(50, false);
    let pos = first_cell_pos(&h);
    h.state_mut().out.selection_changed = false;
    for pressed in [true, false] {
        h.event(Event::PointerButton {
            pos,
            button: PointerButton::Primary,
            pressed,
            modifiers: Modifiers::NONE,
        });
    }
    // `selection_changed` is reported on the frame that handles the click.
    h.step();
    assert!(h.state().out.selection_changed);
    assert_eq!(h.state().state.selected, Some((0, 0)));
}

#[test]
fn arrow_moves_selection() {
    let mut h = harness(50, false);
    let pos = first_cell_pos(&h);
    click(&mut h, pos);
    assert_eq!(h.state().state.selected, Some((0, 0)));
    h.key_press(Key::ArrowDown);
    h.run_steps(2);
    h.key_press(Key::ArrowRight);
    h.run_steps(2);
    assert_eq!(h.state().state.selected, Some((1, 1)));
}

#[test]
fn copy_event_copies_selected_cell_text() {
    let mut h = harness(50, false);
    let pos = first_cell_pos(&h);
    click(&mut h, pos);
    h.event(Event::Copy);
    h.step();
    let copied = h
        .output()
        .platform_output
        .commands
        .iter()
        .any(|c| matches!(c, egui::OutputCommand::CopyText(t) if t == "0"));
    assert!(copied);
}

#[test]
fn grid_renders_bytes_and_null_italic() {
    assert_eq!(cell_display(Cell::Bytes(&[1, 2])), "0x0102 (2 bytes)");
    let long: Vec<u8> = (0..40).collect();
    let shown = cell_display(Cell::Bytes(&long));
    assert_eq!(
        shown,
        format!(
            "0x{}… (40 bytes)",
            "00010203040506070809".to_string()
                + &(10..32u8).map(|b| format!("{b:02x}")).collect::<String>()
        )
    );

    let cols: Arc<[ColumnMeta]> = Arc::from(vec![
        ColumnMeta::new("b", "bytea", ColumnKind::Bytes, DisplayHint::Binary),
        ColumnMeta::new("n", "text", ColumnKind::Text, DisplayHint::Plain),
        ColumnMeta::new("j", "jsonb", ColumnKind::Text, DisplayHint::Json),
    ]);
    let mut rows = RowBuffer::new(cols.clone());
    let mut b = ChunkBuilder::new(cols);
    b.push_row(&[
        Cell::Bytes(&[1, 2]),
        Cell::Null,
        Cell::Text("{\n  \"a\": 1\n}"),
    ])
    .unwrap();
    rows.push_chunk(b.finish());
    let mut h = Harness::builder()
        .with_size(vec2(1000.0, 600.0))
        .build_ui_state(
            |ui, app: &mut App| {
                app.out = result_grid(ui, &mut app.state, &app.rows, app.more);
            },
            App {
                state: GridState::default(),
                rows,
                more: false,
                out: GridOutput {
                    need_more: false,
                    selection_changed: false,
                },
            },
        );
    h.run_steps(2);
    h.get_by_label("0x0102 (2 bytes)");
    h.get_by_label("NULL");
    // JSON is compacted to one line.
    h.get_by_label("{\"a\":1}");
    // NULL is painted in italics.
    let mut null_italic = None;
    for clipped in &h.output().shapes {
        visit_text(&clipped.shape, &mut |galley| {
            if galley.text() == "NULL" {
                null_italic = Some(galley.job.sections.iter().all(|s| s.format.italics));
            }
        });
    }
    assert_eq!(null_italic, Some(true));
}

fn visit_text(shape: &egui::Shape, f: &mut dyn FnMut(&egui::Galley)) {
    match shape {
        egui::Shape::Text(t) => f(&t.galley),
        egui::Shape::Vec(shapes) => shapes.iter().for_each(|s| visit_text(s, f)),
        _ => {}
    }
}

#[test]
fn grid_json_keeps_numbers_as_written() {
    let cols: Arc<[ColumnMeta]> = Arc::from(vec![ColumnMeta::new(
        "j",
        "jsonb",
        ColumnKind::Text,
        DisplayHint::Json,
    )]);
    let mut rows = RowBuffer::new(cols.clone());
    let mut b = ChunkBuilder::new(cols);
    b.push_row(&[Cell::Text(
        "{\"n\": 123456789012345678901234,\n \"d\": 1.10}",
    )])
    .unwrap();
    rows.push_chunk(b.finish());
    let mut h = Harness::builder()
        .with_size(vec2(1000.0, 600.0))
        .build_ui_state(
            |ui, app: &mut App| {
                app.out = result_grid(ui, &mut app.state, &app.rows, app.more);
            },
            App {
                state: GridState::default(),
                rows,
                more: false,
                out: GridOutput {
                    need_more: false,
                    selection_changed: false,
                },
            },
        );
    h.run_steps(2);
    h.get_by_label("{\"n\":123456789012345678901234,\"d\":1.10}");
}

#[test]
fn read_only_context_menu_offers_copy_without_disabled_edit_actions() {
    let mut h = harness(2, false);
    h.get_by_label("0").click_secondary();
    h.run_steps(2);
    h.get_by_label("Copy");
    assert!(h.query_by_label("Edit cell").is_none());
    assert!(h.query_by_label("Paste").is_none());
    assert!(h.query_by_label("Delete row").is_none());
}

#[test]
fn the_menu_says_why_a_result_cannot_be_edited() {
    let mut h = harness(2, false);
    h.state_mut().state.read_only = Some("session is read-only".into());
    h.get_by_label("0").click_secondary();
    h.run_steps(2);
    h.get_by_label("Read-only: session is read-only");
}

/// Drivers hand decimals over as text: the sum has them too, to the last digit.
#[test]
fn the_sum_of_a_selection_has_its_decimals() {
    let cols: Arc<[ColumnMeta]> = Arc::from(vec![
        ColumnMeta::new("qty", "int4", ColumnKind::Int, DisplayHint::Number),
        ColumnMeta::new("price", "numeric", ColumnKind::Text, DisplayHint::Decimal),
        ColumnMeta::new("zip", "text", ColumnKind::Text, DisplayHint::Plain),
    ]);
    let mut b = ChunkBuilder::new(cols.clone());
    for (qty, price) in [(1, "0.10"), (2, "0.20")] {
        b.push_row(&[Cell::Int(qty), Cell::Text(price), Cell::Text("20100")])
            .unwrap();
    }
    let mut rows = RowBuffer::new(cols);
    rows.push_chunk(b.finish());
    let mut h = harness(0, false);
    h.state_mut().rows = rows;
    h.run_steps(2);
    let pos = h.get_by_label("0.10").rect().center();
    click(&mut h, pos);
    h.key_press_modifiers(Modifiers::COMMAND, Key::A);
    h.run_steps(2);
    assert_eq!(
        h.state()
            .state
            .selection_summary(&h.state().rows)
            .as_deref(),
        Some("6 cells · Sum 3.30")
    );
}

#[test]
fn selection_summary_uses_view_order_and_sums_numeric_cells() {
    let mut h = harness(3, false);
    let pos = first_cell_pos(&h);
    click(&mut h, pos);
    h.key_press_modifiers(Modifiers::SHIFT, Key::ArrowDown);
    h.run_steps(2);
    assert_eq!(
        h.state()
            .state
            .selection_summary(&h.state().rows)
            .as_deref(),
        Some("2 cells · Sum 1")
    );
}

/// A number wider than its column ends in an ellipsis: cut on the left it would read as
/// another number, without its sign.
#[test]
fn a_number_too_wide_for_its_column_keeps_its_first_digits() {
    let cols: Arc<[ColumnMeta]> = Arc::from(vec![ColumnMeta::new(
        "n",
        "Int256",
        ColumnKind::Text,
        DisplayHint::Decimal,
    )]);
    let number = format!("-5{}", "7896044618".repeat(8));
    let mut b = ChunkBuilder::new(cols.clone());
    b.push_row(&[Cell::Text(&number)]).unwrap();
    b.push_row(&[Cell::Text("-42")]).unwrap();
    let mut rows = RowBuffer::new(cols);
    rows.push_chunk(b.finish());
    let mut h = harness(0, false);
    h.state_mut().rows = rows;
    h.run_steps(2);
    let shown = |text: &str| {
        let mut found = None;
        for clipped in &h.output().shapes {
            visit_text(&clipped.shape, &mut |galley| {
                if galley.text() == text {
                    found = Some((galley.elided, galley.size().x));
                }
            });
        }
        found.unwrap()
    };
    let (elided, width) = shown(&number);
    assert!(elided && width <= 400.0, "{elided} {width}");
    assert!(!shown("-42").0);
}
