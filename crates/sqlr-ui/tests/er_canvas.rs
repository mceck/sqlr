use egui::{Event, Modifiers, PointerButton, pos2, vec2};
use egui_kittest::Harness;
use egui_kittest::kittest::Queryable;
use sqlr_core::{ErColumn, ErEdge, ErModel, ErTable, TableRef, er_layout};
use sqlr_ui::theme::{self, Palette};
use sqlr_ui::{ColumnsShown, ErAction, ErView, er_canvas, er_measure};

fn table(name: &str, columns: usize) -> ErTable {
    ErTable {
        table: TableRef {
            database: None,
            schema: None,
            name: name.into(),
        },
        columns: (0..columns)
            .map(|i| ErColumn {
                name: format!("c{i}"),
                type_name: "int".into(),
                pk: i == 0,
                fk: i == 1,
                nullable: true,
            })
            .collect(),
    }
}

struct App {
    model: ErModel,
    layout: sqlr_core::ErLayout,
    view: ErView,
    actions: Vec<ErAction>,
}

fn app(tables: usize) -> App {
    let model = ErModel {
        tables: (0..tables).map(|i| table(&format!("t{i:03}"), 4)).collect(),
        edges: (1..tables)
            .map(|i| ErEdge {
                from: i,
                to: i - 1,
                columns: vec![("c1".into(), "c0".into())],
                unique: false,
                nullable: true,
            })
            .collect(),
    };
    let layout = er_layout(&model, &|t| er_measure(t, ColumnsShown::All));
    App {
        model,
        layout,
        view: ErView::default(),
        actions: Vec::new(),
    }
}

fn harness(tables: usize) -> Harness<'static, App> {
    let mut h = Harness::builder()
        .with_size(vec2(900.0, 600.0))
        .with_step_dt(0.01)
        .build_ui_state(
            |ui, app: &mut App| {
                theme::apply(ui.ctx(), &Palette::dark(), 13.0);
                if let Some(a) = er_canvas(ui, &app.model, &mut app.layout, &mut app.view) {
                    app.actions.push(a);
                }
            },
            app(tables),
        );
    h.run_steps(3);
    h
}

/// Beside another group the diagram is narrow: its buttons wrap and nothing leaves the panel.
#[test]
fn the_toolbar_wraps_in_a_narrow_panel() {
    let mut h = harness(2);
    for width in [470.0, 360.0, 240.0] {
        h.set_size(vec2(width, 600.0));
        h.run_steps(3);
        let right = h.get_by_label("Export SVG").rect().right();
        assert!(right <= width, "Export ends at {right} of {width}");
    }
}

#[test]
fn er_canvas_drag_moves_table() {
    let mut h = harness(2);
    let before = h.state().layout.positions[0];
    // The canvas draws the diagram's origin at its own top-left corner plus the pan; the
    // first table's header is a little inside its box.
    let origin = h.state().view.screen_origin;
    let grab = pos2(origin.x + before.0 + 20.0, origin.y + before.1 + 8.0);
    h.event(Event::PointerMoved(grab));
    h.step();
    h.event(Event::PointerButton {
        pos: grab,
        button: PointerButton::Primary,
        pressed: true,
        modifiers: Modifiers::NONE,
    });
    h.step();
    for k in 1..=5 {
        h.event(Event::PointerMoved(
            grab + vec2(10.0 * k as f32, 6.0 * k as f32),
        ));
        h.step();
    }
    h.event(Event::PointerButton {
        pos: grab + vec2(50.0, 30.0),
        button: PointerButton::Primary,
        pressed: false,
        modifiers: Modifiers::NONE,
    });
    h.run_steps(2);
    let moved = h
        .state()
        .actions
        .iter()
        .find_map(|a| match a {
            ErAction::Moved(0, to) => Some(*to),
            _ => None,
        })
        .expect("a Moved action for the first table");
    assert!(
        (moved.0 - (before.0 + 50.0)).abs() < 2.0,
        "{moved:?} from {before:?}"
    );
    assert!(
        (moved.1 - (before.1 + 30.0)).abs() < 2.0,
        "{moved:?} from {before:?}"
    );
    assert_eq!(h.state().layout.positions[0], moved);
}

#[test]
fn er_canvas_500_tables_frame_budget() {
    // Zoomed in on a corner, most of 500 tables are off screen and are not painted.
    let mut h = harness(500);
    h.state_mut().view.zoom = 1.0;
    h.run_steps(3);
    let painted = h.state().view.painted;
    assert!(painted > 0, "something is on screen");
    assert!(
        painted < 100,
        "{painted} of 500 tables painted: off-screen boxes are culled"
    );
    // The edges are culled alike.
    assert!(h.state().view.painted_edges < 100);
}

#[test]
fn the_texts_of_a_column_do_not_touch_when_zoomed_out() {
    let mut h = harness(1);
    let app = h.state_mut();
    let column = &mut app.model.tables[0].columns[0];
    column.name = "customer_id".into();
    column.type_name = "TIMESTAMP(6) WITH TIME ZONE".into();
    column.fk = true;
    app.layout = er_layout(&app.model, &|t| er_measure(t, ColumnsShown::All));
    app.view.fit = false;
    app.view.zoom = 0.45;
    h.run_steps(2);
    let place = |text: &str| {
        let shapes = &h.output().shapes;
        let found = shapes.iter().find_map(|s| match &s.shape {
            egui::Shape::Text(t) if t.galley.text() == text => Some(t.visual_bounding_rect()),
            _ => None,
        });
        found.unwrap_or_else(|| panic!("{text} is not drawn"))
    };
    let (mark, name) = (place("PK FK"), place("customer_id"));
    let kind = place("TIMESTAMP(6) WITH TIME ZONE");
    assert!(mark.right() < name.left(), "{mark:?} {name:?}");
    assert!(name.right() < kind.left(), "{name:?} {kind:?}");
}

/// Zoomed out, a box still says which table it is, inside its own edges.
#[test]
fn a_small_box_keeps_the_name_of_its_table() {
    let mut h = harness(1);
    let app = h.state_mut();
    app.model.tables[0].table.name = "a_rather_long_name_of_a_table".into();
    app.layout = er_layout(&app.model, &|t| er_measure(t, ColumnsShown::All));
    app.view.fit = false;
    app.view.zoom = 0.38;
    h.run_steps(2);
    let shapes = &h.output().shapes;
    let texts: Vec<_> = shapes
        .iter()
        .filter_map(|s| match &s.shape {
            egui::Shape::Text(t) => Some((t.galley.text().to_string(), t.visual_bounding_rect())),
            _ => None,
        })
        .collect();
    let (_, name) = texts
        .iter()
        .find(|(t, _)| t == "a_rather_long_name_of_a_table")
        .unwrap_or_else(|| panic!("the name is not drawn: {texts:?}"));
    let (width, _) = er_measure(&h.state().model.tables[0], ColumnsShown::All);
    assert!(name.width() <= width * 0.38, "{name:?} in {width}");
}

/// Of many tables the names cannot be read: the pointer asks for one.
#[test]
fn a_tiny_box_tells_its_name_under_the_pointer() {
    let mut h = harness(1);
    let app = h.state_mut();
    app.model.tables[0].table.name = "orders".into();
    app.view.fit = false;
    app.view.zoom = 0.1;
    h.run_steps(2);
    let (x, y) = h.state().layout.positions[0];
    let at = h.state().view.screen_origin + vec2(x, y) * 0.1;
    h.event(Event::PointerMoved(at + vec2(3.0, 2.0)));
    h.run_steps(60);
    h.get_by_label("orders");
}

/// Two fingers on a trackpad zoom the diagram.
#[test]
fn a_pinch_zooms() {
    let mut h = harness(2);
    let before = h.state().view.zoom;
    let at = h.state().view.screen_origin + vec2(30.0, 30.0);
    h.event(Event::PointerMoved(at));
    h.step();
    h.event(Event::Zoom(0.5));
    h.run_steps(2);
    assert!((h.state().view.zoom - before * 0.5).abs() < 0.01);
}

#[test]
fn a_schema_without_tables_says_so() {
    let mut h = harness(0);
    h.run_steps(2);
    let shapes = &h.output().shapes;
    assert!(shapes.iter().any(|s| matches!(
        &s.shape,
        egui::Shape::Text(t) if t.galley.text() == "This schema has no tables"
    )));
}
