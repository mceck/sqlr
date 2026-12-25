use egui::accesskit::Role;
use egui::vec2;
use egui_kittest::Harness;
use egui_kittest::kittest::{By, Queryable};
use sqlr_core::{ColumnGen, Generator, TableRef};
use sqlr_ui::datagen_table;
use sqlr_ui::theme::{self, Palette};

struct App {
    columns: Vec<ColumnGen>,
    types: Vec<(String, String)>,
    lookups: Vec<sqlr_ui::LookupTable>,
    changed: usize,
}

fn colgen(name: &str, generator: Generator) -> ColumnGen {
    ColumnGen {
        column: name.into(),
        generator,
        null_ratio: 0.0,
        unique: false,
    }
}

fn harness() -> Harness<'static, App> {
    let mut h = Harness::builder()
        .with_size(vec2(900.0, 300.0))
        .with_step_dt(0.01)
        .build_ui_state(
            |ui, app: &mut App| {
                theme::apply(ui.ctx(), &Palette::dark(), 13.0);
                if datagen_table(ui, &mut app.columns, &app.types, &app.lookups) {
                    app.changed += 1;
                }
            },
            App {
                columns: vec![
                    colgen("id", Generator::Sequence { start: 1, step: 1 }),
                    colgen("name", Generator::FullName),
                    colgen("code", Generator::Pattern("C-##".into())),
                ],
                types: vec![
                    ("id".into(), "integer".into()),
                    ("name".into(), "text".into()),
                    ("code".into(), "text".into()),
                ],
                lookups: vec![sqlr_ui::LookupTable {
                    table: TableRef {
                        database: None,
                        schema: Some("public".into()),
                        name: "users".into(),
                    },
                    columns: vec!["id".into(), "email".into()],
                }],
                changed: 0,
            },
        );
    h.run_steps(3);
    h
}

#[test]
fn datagen_column_table_edits() {
    let mut h = harness();
    // Each column lists its name and type, and the generator chosen for it.
    for name in ["Write id", "Write name", "Write code"] {
        h.get_by_label(name);
    }
    assert_eq!(h.get_all_by_role(Role::ComboBox).count(), 3);

    // Unchecking "Unique" on a column marks it unique in the spec.
    h.get_by_label("Unique code").click();
    h.run_steps(2);
    assert!(h.state().columns[2].unique);
    assert!(h.state().changed > 0);

    // A column the database fills is switched to Default and left out.
    h.get_by_label("Write id").click();
    h.run_steps(2);
    assert_eq!(h.state().columns[0].generator, Generator::Default);
}

#[test]
fn any_column_can_take_values_from_another_table() {
    let mut h = harness();
    // `name` is not a foreign key, but can still take a value from `users`.
    h.get(By::new().role(Role::ComboBox).value("Full name"))
        .click();
    h.run_steps(2);
    h.get_by_label("From table").click_accesskit();
    h.run_steps(3);
    assert!(
        matches!(
            &h.state().columns[1].generator,
            Generator::ForeignKey { table, column }
                if table.name == "users" && column == "id"
        ),
        "{:?}",
        h.state().columns[1].generator
    );
    // Its target and column are editable: the column drop-down lists the table's columns.
    h.get_by_label("Browse columns").click_accesskit();
    h.run_steps(2);
    h.get_by_label("email").click_accesskit();
    h.run_steps(2);
    assert!(
        matches!(
            &h.state().columns[1].generator,
            Generator::ForeignKey { table, column }
                if table.name == "users" && column == "email"
        ),
        "{:?}",
        h.state().columns[1].generator
    );
}

/// The bounds are dates to read and to type, not the day numbers the generator keeps.
#[test]
fn date_bounds_read_as_dates() {
    let mut h = harness();
    h.state_mut().columns = vec![
        colgen(
            "born",
            Generator::DateRange {
                from: 0,
                to: 19_159,
            },
        ),
        colgen(
            "seen",
            Generator::TimestampRange {
                from: 0,
                to: 90_061,
            },
        ),
    ];
    h.run_steps(3);
    let shown: Vec<String> = h
        .query_all(By::new().role(Role::SpinButton))
        .filter_map(|n| n.value())
        .collect();
    for text in [
        "from 1970-01-01",
        "to 2022-06-16",
        "from 1970-01-01 00:00:00",
        "to 1970-01-02 01:01:01",
    ] {
        assert!(shown.iter().any(|s| s == text), "{text}: {shown:?}");
    }
}
