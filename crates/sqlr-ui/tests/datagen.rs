use egui::accesskit::Role;
use egui::vec2;
use egui_kittest::Harness;
use egui_kittest::kittest::{By, NodeT, Queryable};
use sqlr_core::{ColumnGen, Generator, TableRef};
use sqlr_ui::theme::{self, Palette};
use sqlr_ui::{DatagenColumn, datagen_table};

struct App {
    columns: Vec<ColumnGen>,
    about: Vec<DatagenColumn>,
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

fn about(type_name: &str, nullable: bool, start: Generator) -> DatagenColumn {
    DatagenColumn {
        type_name: type_name.into(),
        nullable,
        start,
    }
}

fn harness() -> Harness<'static, App> {
    let mut h = Harness::builder()
        .with_size(vec2(900.0, 300.0))
        .with_step_dt(0.01)
        .build_ui_state(
            |ui, app: &mut App| {
                theme::apply(ui.ctx(), &Palette::dark(), 13.0);
                if datagen_table(ui, &mut app.columns, &app.about, &app.lookups) {
                    app.changed += 1;
                }
            },
            App {
                columns: vec![
                    colgen("id", Generator::Sequence { start: 1, step: 1 }),
                    colgen("name", Generator::FullName),
                    colgen("code", Generator::Pattern("C-##".into())),
                ],
                about: vec![
                    about("integer", false, Generator::Sequence { start: 1, step: 1 }),
                    about("text", true, Generator::FullName),
                    about("text", true, Generator::Pattern("C-##".into())),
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

/// A comma ends a value before the next one is typed.
#[test]
fn a_list_of_values_is_typed_one_key_at_a_time() {
    let mut h = harness();
    h.state_mut().columns[1].generator = Generator::OneOf(vec!["a".into()]);
    h.run_steps(2);
    h.get(By::new().role(Role::TextInput).value("a")).click();
    h.run_steps(2);
    h.key_press(egui::Key::End);
    for key in [",", " ", "b", "c", ","] {
        h.event(egui::Event::Text(key.into()));
        h.run_steps(2);
    }
    let list = |values: &[&str]| Generator::OneOf(values.iter().map(|v| v.to_string()).collect());
    assert_eq!(h.state().columns[1].generator, list(&["a", "bc"]));
    h.get(By::new().role(Role::TextInput).value("a, bc,"));
}

/// Taking a column out and back does not turn a name into a number.
#[test]
fn a_column_included_again_gets_its_generator_back() {
    let mut h = harness();
    for expected in [Generator::Default, Generator::FullName] {
        h.get_by_label("Write name").click();
        h.run_steps(2);
        assert_eq!(h.state().columns[1].generator, expected);
    }
}

#[test]
fn a_required_column_has_no_share_of_nulls() {
    let mut h = harness();
    let disabled = |h: &Harness<'static, App>| -> Vec<bool> {
        h.query_all(By::new().role(Role::SpinButton).value("0 %"))
            .map(|n| n.accesskit_node().is_disabled())
            .collect()
    };
    assert_eq!(disabled(&h), [true, false, false]);
    // Nor has one that the database fills, which is not checked for repeats either.
    h.get_by_label("Write name").click();
    h.run_steps(2);
    assert_eq!(disabled(&h), [true, true, false]);
    assert!(h.get_by_label("Unique name").accesskit_node().is_disabled());
}

/// The bounds are dates to read and to type, not the day numbers the generator keeps.
#[test]
fn date_bounds_read_as_dates() {
    let mut h = harness();
    h.state_mut().about[0].nullable = true;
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
