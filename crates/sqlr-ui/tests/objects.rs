//! Object editor widgets.

use egui::accesskit::Role;
use egui::{Event, Key, Modifiers, vec2};
use egui_kittest::Harness;
use egui_kittest::kittest::{By, NodeT, Queryable};
use sqlr_core::{
    ColumnDef, ConstraintDef, ObjectDef, ObjectEditing, ObjectKind, SchemaChange, SqlSyntax,
    TableDef, TableRef,
};
use sqlr_ui::{
    ObjectEditorAction, ObjectEditorContext, ObjectEditorState, ObjectSubTab, object_editor,
};

fn t(name: &str) -> TableRef {
    TableRef {
        database: None,
        schema: Some("public".into()),
        name: name.into(),
    }
}

fn column(name: &str) -> ColumnDef {
    ColumnDef {
        name: name.into(),
        type_name: "integer".into(),
        nullable: true,
        ..Default::default()
    }
}

fn orders(columns: &[&str]) -> TableDef {
    let mut def = TableDef::new(t("orders"));
    def.columns = columns.iter().map(|c| column(c)).collect();
    def.constraints.push(ConstraintDef::PrimaryKey {
        name: Some("orders_pkey".into()),
        columns: vec!["id".into()],
    });
    def
}

fn editing(column_order: bool) -> ObjectEditing {
    ObjectEditing {
        create: vec![ObjectKind::Table],
        alter: vec![ObjectKind::Table],
        drop: vec![ObjectKind::Table],
        rename: vec![ObjectKind::Table],
        transactional_ddl: true,
        column_types: vec!["integer".into(), "text".into()],
        comments: true,
        column_order,
        forms: Default::default(),
    }
}

struct App {
    state: ObjectEditorState,
    editing: ObjectEditing,
    tables: Vec<(TableRef, Vec<String>)>,
    schemas: Vec<sqlr_ui::PickerGroup>,
    wanted: Option<String>,
    actions: Vec<ObjectEditorAction>,
}

fn harness(def: TableDef, editing: ObjectEditing) -> Harness<'static, App> {
    let app = App {
        state: ObjectEditorState::new(ObjectDef::Table(def)),
        editing,
        tables: vec![
            (t("customers"), vec!["id".into(), "name".into()]),
            (t("orders"), vec!["id".into(), "customer".into()]),
        ],
        schemas: Vec::new(),
        wanted: None,
        actions: Vec::new(),
    };
    let mut h = Harness::builder()
        .with_size(vec2(1300.0, 800.0))
        .with_step_dt(0.01)
        .build_ui_state(
            |ui, app: &mut App| {
                let ctx = ObjectEditorContext {
                    applying: false,
                    tables: &app.tables,
                    schema: Some("public"),
                    no_tables: "Loading tables…",
                    other_schemas: &app.schemas,
                    wanted_schema: Default::default(),
                    syntax: SqlSyntax::ansi(),
                    current_ddl: Some("CREATE TABLE orders ();"),
                    pending_ddl: None,
                    busy: None,
                    apply_blocked: None,
                    message: None,
                    stats: None,
                };
                if let Some(a) = object_editor(ui, &mut app.state, &app.editing, &ctx) {
                    app.actions.push(a);
                }
                app.wanted = ctx.wanted_schema.take().or(app.wanted.take());
            },
            app,
        );
    h.run_steps(2);
    h
}

/// The text field showing `value`.
fn field(value: &str) -> By<'_> {
    By::new().role(Role::TextInput).value(value)
}

/// Clicks the text field showing `value`, selects its text and types `text` over it.
fn retype(h: &mut Harness<'static, App>, value: &str, text: &str) {
    h.get(field(value)).click();
    h.run_steps(2);
    h.key_press_modifiers(Modifiers::COMMAND, Key::A);
    if text.is_empty() {
        h.key_press(Key::Backspace);
    } else {
        h.event(Event::Text(text.into()));
    }
    h.run_steps(2);
}

fn pending(h: &mut Harness<'static, App>) -> usize {
    h.state_mut().state.pending()
}

/// The name is in the editor's first line only, and what is still to do is no error.
#[test]
fn a_new_index_or_trigger_says_what_comes_next() {
    let index = ObjectDef::Index {
        table: t("orders"),
        index: sqlr_core::IndexDef {
            name: "orders_new".into(),
            ..Default::default()
        },
    };
    let trigger = ObjectDef::Trigger(sqlr_core::TriggerDef {
        name: "orders_new".into(),
        table: t("orders"),
        timing: "BEFORE".into(),
        events: vec!["INSERT".into()],
        for_each_row: true,
        condition: None,
        body: String::new(),
    });
    for (def, step) in [
        (index, "Add the first key column"),
        (trigger, "Write the trigger's action"),
    ] {
        let mut h = harness(orders(&["id"]), editing(true));
        h.state_mut().state = ObjectEditorState::new_object(def);
        h.run_steps(3);
        h.get_by_label(step);
        assert_eq!(h.get_all(field("orders_new")).count(), 1, "{step}");
    }
}

#[test]
fn column_edit_produces_alter_change() {
    let mut h = harness(orders(&["id", "total"]), editing(true));
    assert_eq!(pending(&mut h), 0);
    h.get_by_label("No pending changes");
    retype(&mut h, "total", "amount");
    assert_eq!(pending(&mut h), 1);
    let changes = h.state_mut().state.changes().to_vec();
    assert!(
        matches!(&changes[..], [SchemaChange::AlterColumn { before, after, .. }]
            if before.name == "total" && after.name == "amount"),
        "{changes:?}"
    );
    h.run_steps(2);
    h.get_by_label("1 pending change");
    // Typing the old name back leaves nothing pending.
    retype(&mut h, "amount", "total");
    assert_eq!(pending(&mut h), 0);
    h.run_steps(2);
    h.get_by_label("No pending changes");
    assert!(h.get_by_label("Apply").accesskit_node().is_disabled());
}

#[test]
fn a_new_column_is_ready_to_be_named() {
    let mut h = harness(orders(&["id", "total"]), editing(true));
    h.get_by_label("Add column").click();
    h.run_steps(4);
    h.event(Event::Text("status".into()));
    h.run_steps(2);
    let changes = h.state_mut().state.changes().to_vec();
    assert!(
        matches!(&changes[..], [SchemaChange::AddColumn { column, .. }] if column.name == "status"),
        "{changes:?}"
    );
}

/// The type a new column starts with is a proposal: typing replaces it, once.
#[test]
fn typing_replaces_the_type_of_a_new_column() {
    let mut h = harness(orders(&["id", "total"]), editing(true));
    h.get_by_label("Add column").click();
    h.run_steps(4);
    h.event(Event::Text("status".into()));
    h.run_steps(2);
    h.get_by_label("Type of status").click();
    h.run_steps(3);
    for text in ["big", "int"] {
        h.event(Event::Text(text.into()));
        h.run_steps(2);
    }
    let changes = h.state_mut().state.changes().to_vec();
    assert!(
        matches!(&changes[..], [SchemaChange::AddColumn { column, .. }] if column.type_name == "bigint"),
        "{changes:?}"
    );
}

/// PostgreSQL before 18 has no virtual columns.
#[test]
fn a_new_generated_column_is_stored_where_the_driver_says_so() {
    for stored in [true, false] {
        let mut own = editing(true);
        own.forms.generated_stored = stored;
        let mut h = harness(orders(&["id"]), own);
        h.get_by_label("Generated expression of id").click();
        h.run_steps(2);
        h.event(Event::Text("id * 2".into()));
        h.run_steps(2);
        let ObjectDef::Table(t) = &h.state().state.after else {
            panic!("a table");
        };
        assert_eq!(t.columns[0].generated.as_deref(), Some("id * 2"));
        assert_eq!(t.columns[0].generated_stored, stored);
    }
}

/// The line that says what is wrong appears and goes above the field being typed in.
#[test]
fn a_problem_line_does_not_take_the_focus() {
    let mut h = harness(orders(&["id", "total"]), editing(true));
    h.get(field("total")).click();
    h.run_steps(2);
    h.key_press_modifiers(Modifiers::COMMAND, Key::A);
    h.key_press(Key::Backspace);
    h.run_steps(3);
    h.get_by_label("Column 2 has no name");
    let row = h.get(field("id")).rect();
    for letter in ["a", "b"] {
        h.event(Event::Text(letter.into()));
        h.run_steps(3);
    }
    h.get(field("ab"));
    // It comes and goes beside the name: the rows stay where they are.
    assert!(h.query_by_label("Column 2 has no name").is_none());
    assert_eq!(h.get(field("id")).rect(), row);
}

/// Every control of a column's row says what it is and which column it belongs to.
#[test]
fn the_controls_of_a_column_have_names() {
    let mut h = harness(orders(&["id", "total"]), editing(true));
    for name in [
        "Name of column 2",
        "Type of total",
        "Default of total",
        "Generated expression of total",
        "Comment of total",
        "Choose the type of total",
        "total is in the primary key",
        "total can be NULL",
    ] {
        h.get_by_label(name);
    }
    // The hints of the empty fields show on the row in use only.
    h.get(field("total")).click();
    h.run_steps(3);
    h.get_by_label("total can be NULL").click();
    h.run_steps(3);
    assert_eq!(pending(&mut h), 1);
}

/// The keyboard never types out of sight.
#[test]
fn tab_brings_the_next_field_of_a_row_in_sight() {
    let mut h = harness(orders(&["id", "total"]), editing(true));
    h.set_size(vec2(700.0, 800.0));
    h.run_steps(3);
    h.get_by_label("Generated expression of total")
        .click_accesskit();
    h.get_by_label("Generated expression of total").focus();
    h.run_steps(3);
    for _ in 0..2 {
        h.key_press(Key::Tab);
        h.run_steps(20);
    }
    let comment = h.get_by_label("Comment of total");
    assert!(comment.accesskit_node().is_focused());
    assert!(comment.rect().right() <= 700.0, "{:?}", comment.rect());
}

/// A wide window gives its room to the columns instead of leaving it empty.
#[test]
fn the_columns_grow_with_the_window() {
    let mut h = harness(orders(&["id", "total"]), editing(true));
    let narrow = h.get_by_label("Type of total").rect().width();
    h.set_size(vec2(2000.0, 800.0));
    h.run_steps(3);
    let wide = h.get_by_label("Type of total").rect().width();
    assert!(wide > narrow + 40.0, "{narrow} then {wide}");
    let end = h.get_by_label("Comment of total").rect().right();
    assert!((1900.0..=2000.0).contains(&end), "{end}");
}

/// The forms offer what the database has, not every option some database has.
#[test]
fn the_forms_show_only_what_the_database_has() {
    let mut own = editing(true);
    own.create.extend([ObjectKind::Index, ObjectKind::Trigger]);
    let forms = &mut own.forms;
    forms.index_methods.clear();
    forms.index_include = false;
    forms.deferrable = false;
    forms.on_update.clear();
    forms.trigger_events = vec!["INSERT".into(), "UPDATE".into()];
    forms.trigger_single_event = true;
    forms.trigger_per_statement = false;
    forms.trigger_when = false;
    let mut h = harness(orders(&["id", "customer"]), own);
    h.get_by_label("Indexes").click();
    h.run_steps(2);
    h.get_by_label("Add index").click();
    h.run_steps(2);
    h.get_by_label("Where");
    assert!(h.query_by_label("Method").is_none());
    assert!(h.query_by_label("Include").is_none());
    h.get_by_label("Foreign keys").click();
    h.run_steps(2);
    h.get_by_label("Add foreign key").click();
    h.run_steps(2);
    h.get_by_label("On delete");
    assert!(h.query_by_label("On update").is_none());
    assert!(h.query_by_label("Deferrable").is_none());
    h.get_by_label("Triggers").click();
    h.run_steps(2);
    h.get_by_label("Add trigger").click();
    h.run_steps(2);
    assert!(h.query_by_label("TRUNCATE").is_none());
    assert!(h.query_by_label("When").is_none());
    assert!(h.query_by_label("For each row").is_none());
    // One event only: choosing another replaces it.
    h.get_by_label("UPDATE").click();
    h.run_steps(2);
    h.get_by_label("orders_trigger1 (BEFORE UPDATE)");
}

#[test]
fn a_partition_is_attached_from_the_schema_it_is_in() {
    let mut parent = orders(&["id", "day"]);
    parent
        .options
        .push(("partition_by".into(), "LIST (day)".into()));
    parent.partitions.push(sqlr_core::PartitionDef {
        table: t("customers"),
        bound: "FOR VALUES IN (1)".into(),
    });
    let mut h = harness(parent, editing(true));
    h.state_mut().tables.push((
        TableRef {
            schema: Some("old".into()),
            ..t("orders")
        },
        Vec::new(),
    ));
    h.get_by_label("Partitions").click();
    h.run_steps(2);
    h.get_by_value("Choose a table…").click();
    h.run_steps(4);
    // Not the table itself, nor what is a partition of it already.
    let button = |name| By::new().role(Role::Button).label(name);
    assert!(h.query(button("orders")).is_none());
    assert!(h.query(button("customers")).is_none());
    h.get(button("old.orders")).click();
    h.run_steps(4);
    h.get(By::new().role(Role::TextInput).label("Partition bound"))
        .click();
    h.run_steps(2);
    h.event(Event::Text("FOR VALUES IN (2)".into()));
    h.run_steps(2);
    h.get_by_label("Attach").click();
    h.run_steps(2);
    let changes = h.state_mut().state.changes().to_vec();
    assert!(
        matches!(&changes[..], [SchemaChange::AttachPartition { partition, .. }]
            if partition.table.schema.as_deref() == Some("old")),
        "{changes:?}"
    );
}

/// What the server would refuse is said before Apply.
#[test]
fn properties_offer_the_options_the_driver_declares() {
    use sqlr_core::ObjectOption;
    let mut editing = editing(true);
    editing.comments = false;
    editing.forms.options = Some(vec![
        ObjectOption::new(&[ObjectKind::Table], "engine", "Engine", "InnoDB", &[]),
        ObjectOption::new(&[ObjectKind::Table], "strict", "Strict", "", &["true"]),
        ObjectOption::new(&[ObjectKind::Table], "parts", "Partition by", "", &[]).create_only(),
        ObjectOption::new(&[ObjectKind::View], "check", "Check option", "", &["LOCAL"]),
    ]);
    let mut def = orders(&["id"]);
    def.options = vec![("Odd".into(), "kept".into())];
    let mut h = harness(def, editing);
    h.get_by_label("Properties").click();
    h.run_steps(2);
    assert!(h.query_by_label("Add option").is_none());
    assert!(
        h.query_by_label("Check option").is_none(),
        "a view's option"
    );
    // One the driver does not declare stays, and shows.
    h.get_by_label("Odd");
    h.get_by_label("kept");
    let parts = h.get(By::new().role(Role::TextInput).label("Partition by"));
    assert!(parts.accesskit_node().is_disabled());

    h.get(By::new().role(Role::CheckBox).label("Strict"))
        .click();
    h.run_steps(2);
    h.get(By::new().role(Role::TextInput).label("Engine"))
        .click();
    h.run_steps(2);
    h.event(Event::Text("MyISAM".into()));
    h.run_steps(2);
    let changes = h.state_mut().state.changes().to_vec();
    let [SchemaChange::SetOptions { options, .. }] = &changes[..] else {
        panic!("{changes:?}");
    };
    let mut options = options.clone();
    options.sort();
    assert_eq!(
        options,
        [
            ("engine".to_string(), Some("MyISAM".to_string())),
            ("strict".to_string(), Some("true".to_string())),
        ]
    );
}

#[test]
fn an_object_that_cannot_change_says_what_to_do() {
    let mut fixed = editing(true);
    fixed.alter.clear();
    let h = harness(orders(&["id"]), fixed);
    h.get_by_label(
        "You can rename or drop it here. To change this table, run your own statement in an editor tab.",
    );
}

#[test]
fn an_empty_check_or_trigger_cannot_be_applied() {
    let mut own = editing(true);
    own.create.push(ObjectKind::Trigger);
    let mut h = harness(orders(&["id"]), own);
    h.get_by_label("Constraints").click();
    h.run_steps(2);
    h.get_by_label("Add check").click();
    h.run_steps(3);
    h.get_by_label("A check has no condition");
    assert!(h.get_by_label("Apply").accesskit_node().is_disabled());
    h.get_by_label("Delete constraint").click();
    h.get_by_label("Triggers").click();
    h.run_steps(3);
    h.get_by_label("Add trigger").click();
    h.run_steps(3);
    h.get_by_label("Trigger \"orders_trigger1\" has no action");
    // From another page the problem leads to where it is.
    h.get_by_label("Columns").click();
    h.run_steps(3);
    h.get_by_label("Trigger \"orders_trigger1\" has no action")
        .click();
    h.run_steps(3);
    h.get_by_label("Delete trigger");
}

/// What is added is named, or given its condition, without reaching for the mouse.
#[test]
fn a_new_part_is_ready_to_be_typed() {
    let mut h = harness(orders(&["id"]), editing(true));
    h.get_by_label("Indexes").click();
    h.run_steps(2);
    h.get_by_label("Add index").click();
    h.run_steps(4);
    h.event(Event::Text("by_id".into()));
    h.run_steps(2);
    h.get_by_label("by_id (id)");
    h.get_by_label("Constraints").click();
    h.run_steps(2);
    h.get_by_label("Add check").click();
    h.run_steps(4);
    h.event(Event::Text("id > 0".into()));
    h.run_steps(2);
    h.get_by_label("CHECK (id > 0)");
}

#[test]
fn add_fk_with_picker() {
    let mut h = harness(orders(&["id", "customer"]), editing(true));
    h.get_by_label("Foreign keys").click();
    h.run_steps(2);
    h.get_by_label("Add foreign key").click();
    h.run_steps(2);
    // A new key starts from the first column outside the primary key, without a target.
    h.get(By::new().role(Role::ComboBox).value("Choose a table…"))
        .click();
    h.run_steps(2);
    h.get_by_label("customers").click();
    h.run_steps(3);
    let ObjectDef::Table(after) = &h.state().state.after else {
        unreachable!()
    };
    let fk = after
        .constraints
        .iter()
        .find(|c| c.is_foreign_key())
        .expect("a foreign key");
    match fk {
        ConstraintDef::ForeignKey {
            columns,
            target,
            target_columns,
            ..
        } => {
            assert_eq!(columns, &["customer"]);
            assert_eq!(target, &t("customers"));
            assert_eq!(target_columns, &["id"]);
        }
        other => panic!("{other:?}"),
    }
    assert_eq!(pending(&mut h), 1);
    assert!(
        h.state_mut().state.problems(&[]).iter().all(|p| !p.error),
        "{:?}",
        h.state_mut().state.problems(&[])
    );
}

/// A schema can have thousands of tables, and the one to point at can be in another schema.
#[test]
fn a_long_list_of_tables_is_filtered_and_reaches_other_schemas() {
    let mut h = harness(orders(&["id", "customer"]), editing(true));
    h.state_mut().tables = (0..1500)
        .map(|i| (t(&format!("table_{i}")), vec!["id".into()]))
        .collect();
    h.state_mut().schemas = vec![sqlr_ui::PickerGroup {
        name: "billing".into(),
        loading: false,
    }];
    h.get_by_label("Foreign keys").click();
    h.run_steps(2);
    h.get_by_label("Add foreign key").click();
    h.run_steps(2);
    h.get(By::new().role(Role::ComboBox).value("Choose a table…"))
        .click();
    h.run_steps(3);
    h.get_by_label("…and 1300 more: type to filter");
    // The filter has the keyboard: the arrows move, Enter chooses.
    h.event(Event::Text("TABLE_149".into()));
    h.run_steps(3);
    assert_eq!(h.query_all_by_label_contains("table_149").count(), 11);
    h.key_press(Key::ArrowDown);
    h.run_steps(2);
    h.key_press(Key::Enter);
    h.run_steps(3);
    h.get_by_label("(customer) → table_1490");
    // Another schema's tables are asked for from the same list.
    h.get(By::new().role(Role::ComboBox).value("table_1490"))
        .click();
    h.run_steps(3);
    h.event(Event::Text("bill".into()));
    h.run_steps(3);
    h.get_by_label("billing…").click();
    h.run_steps(3);
    assert_eq!(h.state().wanted.as_deref(), Some("billing"));
}

#[test]
fn column_editor_thousand_columns() {
    let names: Vec<String> = (0..1000).map(|i| format!("c{i}")).collect();
    let refs: Vec<&str> = std::iter::once("id")
        .chain(names.iter().map(String::as_str))
        .collect();
    let mut h = harness(orders(&refs), editing(true));
    h.get_by_label("1001 columns");
    // Only the visible rows are built.
    let built = h.query_all(field("c10")).count() + h.query_all(field("c900")).count();
    assert_eq!(built, 1, "c10 is visible, c900 is not");
    h.state_mut().state.scroll_to_column = Some(901);
    h.run_steps(3);
    assert!(h.query(field("c10")).is_none());
    retype(&mut h, "c900", "renamed");
    let ObjectDef::Table(after) = &h.state().state.after else {
        unreachable!()
    };
    assert_eq!(after.columns[901].name, "renamed");
    assert_eq!(pending(&mut h), 1);
}

#[test]
fn a_renamed_column_stays_in_its_indexes_and_keys() {
    let mut table = orders(&["id", "total"]);
    table.indexes.push(sqlr_core::IndexDef {
        name: "ix_total".into(),
        columns: vec![sqlr_core::IndexColumn::column("total")],
        ..Default::default()
    });
    table.constraints.push(ConstraintDef::Unique {
        name: None,
        columns: vec!["total".into()],
    });
    let mut h = harness(table, editing(true));
    retype(&mut h, "total", "");
    // "id" on the way to "idle" is the name of another column.
    for letter in ["i", "d", "l", "e"] {
        h.event(Event::Text(letter.into()));
        h.run_steps(2);
    }
    // Only the column changes: the database carries its name into the index and the key.
    let changes = h.state_mut().state.changes().to_vec();
    assert!(
        matches!(&changes[..], [SchemaChange::AlterColumn { after, .. }] if after.name == "idle"),
        "{changes:?}"
    );
    let ObjectDef::Table(after) = &h.state().state.after else {
        unreachable!()
    };
    assert_eq!(after.indexes.last().unwrap().columns[0].expr, "idle");
}

#[test]
fn pg_disables_column_reorder() {
    let mut h = harness(orders(&["id", "a", "b"]), editing(false));
    // Select row 2 through its number.
    h.get_by_label("2").click();
    h.run_steps(2);
    assert!(h.get_by_label("Move up").accesskit_node().is_disabled());
    assert!(h.get_by_label("Move down").accesskit_node().is_disabled());
    // Where the database keeps an order, the row moves and the reorder is pending.
    let mut h = harness(orders(&["id", "a", "b"]), editing(true));
    h.get_by_label("2").click();
    h.run_steps(2);
    assert!(!h.get_by_label("Move down").accesskit_node().is_disabled());
    h.get_by_label("Move down").click();
    h.run_steps(2);
    let ObjectDef::Table(after) = &h.state().state.after else {
        unreachable!()
    };
    let names: Vec<&str> = after.columns.iter().map(|c| c.name.as_str()).collect();
    assert_eq!(names, ["id", "b", "a"]);
    assert_eq!(pending(&mut h), 1);
}

#[test]
fn the_types_a_table_already_has_are_no_problem() {
    let types = ["INTEGER".to_string(), "TEXT".to_string()];
    let mut def = TableDef::new(t("loose"));
    def.columns = [("id", "INTEGER"), ("any", ""), ("at", "datetime")]
        .map(|(name, type_name)| sqlr_core::ColumnDef {
            name: name.into(),
            type_name: type_name.into(),
            ..Default::default()
        })
        .to_vec();
    let mut state = ObjectEditorState::new(ObjectDef::Table(def));
    assert!(state.problems(&types).is_empty());
    // A new mistake is still told.
    let ObjectDef::Table(after) = &mut state.after else {
        unreachable!()
    };
    after.columns[0].type_name = "intger".into();
    let problems = state.problems(&types);
    assert_eq!(problems.len(), 1);
    assert!(problems[0].text.contains("intger"), "{problems:?}");
    // Applied and loaded again, the table has it: nothing to tell any more.
    let applied = state.after.clone();
    state.reload(applied);
    assert!(state.problems(&types).is_empty());
}

#[test]
fn a_column_is_numbered_the_ways_the_driver_has() {
    let mut own = editing(true);
    own.forms.identities = vec![sqlr_core::Identity::AutoIncrement];
    let mut h = harness(orders(&["id"]), own);
    h.get_all_by_role(Role::ComboBox).next().unwrap().click();
    h.run_steps(3);
    h.get_by_label("Auto increment");
    assert!(h.query_by_label("Always").is_none());
    assert!(h.query_by_label("By default").is_none());
}

/// What is wrong shows in a line that is always there: the tabs stay under the mouse.
#[test]
fn a_problem_does_not_move_the_tabs() {
    let mut h = harness(orders(&["id", "total"]), editing(true));
    let before = h.get_by_label("Foreign keys").rect();
    for name in ["total", "id"] {
        h.get(field(name)).click();
        h.run_steps(2);
        h.key_press_modifiers(Modifiers::COMMAND, Key::A);
        h.key_press(Key::Backspace);
        h.run_steps(3);
    }
    h.get_by_label("Column 1 has no name (and 1 more)");
    assert_eq!(h.get_by_label("Foreign keys").rect(), before);
}

/// MySQL indexes a long text by its first characters.
#[test]
fn an_index_takes_a_prefix_length_where_the_database_has_it() {
    for has in [true, false] {
        let mut own = editing(true);
        own.create.push(ObjectKind::Index);
        own.forms.index_prefix = has;
        let mut h = harness(orders(&["id"]), own);
        h.get_by_label("Indexes").click();
        h.run_steps(2);
        h.get_by_label("Add index").click();
        h.run_steps(3);
        assert_eq!(h.query_by_label("Prefix length").is_some(), has);
        if has {
            h.get_by_label("Prefix length").click();
            h.run_steps(2);
            h.event(Event::Text("12".into()));
            h.run_steps(2);
            let changes = h.state_mut().state.changes().to_vec();
            assert!(
                matches!(&changes[..], [SchemaChange::AddIndex { index, .. }]
                    if index.columns[0].prefix == Some(12)),
                "{changes:?}"
            );
        }
    }
}

/// MySQL has no comment on a view, and one language for its routines.
#[test]
fn a_view_and_a_routine_show_the_fields_the_database_has() {
    for has in [true, false] {
        let mut own = editing(true);
        let kinds = [ObjectKind::View, ObjectKind::Function];
        own.alter.extend(kinds);
        own.forms.view_comments = has;
        own.forms.routine_language = has;
        let mut h = harness(orders(&["id"]), own);
        h.state_mut().state = ObjectEditorState::new(ObjectDef::View(sqlr_core::ViewDef {
            view: t("v"),
            query: "SELECT 1".into(),
            materialized: false,
            columns: Vec::new(),
            comment: None,
            options: Vec::new(),
            indexes: Vec::new(),
        }));
        h.run_steps(2);
        h.get_by_label("Properties").click();
        h.run_steps(2);
        assert_eq!(h.query_by_label("Comment").is_some(), has);
        h.state_mut().state = ObjectEditorState::new(ObjectDef::Routine(sqlr_core::RoutineDef {
            schema: None,
            name: "f".into(),
            kind: ObjectKind::Function,
            arguments: String::new(),
            identity_arguments: None,
            returns: Some("int".into()),
            language: None,
            body: "RETURN 1".into(),
            options: Vec::new(),
        }));
        h.run_steps(2);
        h.get_by_label("Returns");
        assert_eq!(h.query_by_label("Language").is_some(), has);
    }
}

#[test]
fn only_a_type_nobody_uses_here_is_doubted() {
    let column = |type_name: &str| ColumnDef {
        name: type_name.into(),
        type_name: type_name.into(),
        ..Default::default()
    };
    let suggested = [
        "int".to_string(),
        "double precision".into(),
        "timestamp".into(),
    ];
    let mut def = TableDef::new(t("things"));
    // The server gave this one, so it knows it.
    def.columns = vec![column("shop.mood")];
    let mut state = ObjectEditorState::new(ObjectDef::Table(def.clone()));
    for known in [
        "shop.mood",
        "INT(11) unsigned",
        "timestamp(3) without time zone",
    ] {
        def.columns.push(column(known));
    }
    def.columns[1].name = "again".into();
    state.after = ObjectDef::Table(def.clone());
    assert_eq!(state.problems(&suggested), []);
    def.columns.push(column("intt"));
    state.after = ObjectDef::Table(def);
    let problems = state.problems(&suggested);
    assert_eq!(problems.len(), 1);
    assert!(!problems[0].error);
    assert_eq!(
        problems[0].text,
        "Check the type \"intt\" of column \"intt\": it is not a usual one"
    );
}

#[test]
fn new_object_counts_its_creation_and_validates() {
    let mut def = TableDef::new(t("fresh"));
    def.columns.clear();
    let mut state = ObjectEditorState::new_object(ObjectDef::Table(def));
    assert!(state.is_new());
    assert_eq!(state.pending(), 1);
    assert!(matches!(state.changes(), [SchemaChange::Create(_)]));
    let problems = state.problems(&[]);
    assert!(
        problems
            .iter()
            .any(|p| p.error && p.text.contains("no column"))
    );
    assert_eq!(state.sub_tabs()[0], ObjectSubTab::Columns);
    assert!(!state.sub_tabs().contains(&ObjectSubTab::Data));
    // Once created and loaded again, nothing is pending (the count follows `before` too).
    let created = state.after.clone();
    state.reload(created);
    assert!(!state.is_new());
    assert_eq!(state.pending(), 0);
}

#[test]
fn toolbar_actions() {
    let mut h = harness(orders(&["id", "total"]), editing(true));
    retype(&mut h, "total", "amount");
    h.get_by_label("Preview DDL").click();
    h.run_steps(2);
    h.get_by_label("Apply").click();
    h.run_steps(2);
    h.get_by_label("Revert").click();
    h.run_steps(2);
    assert_eq!(
        h.state().actions,
        [
            ObjectEditorAction::Preview,
            ObjectEditorAction::Apply,
            ObjectEditorAction::Revert
        ]
    );
    assert_eq!(pending(&mut h), 0);
}

#[test]
fn data_is_asked_for_once() {
    let mut h = harness(orders(&["id", "total"]), editing(true));
    h.get_by_label("Data").click();
    h.run_steps(5);
    let asked = |h: &Harness<'static, App>| {
        h.state()
            .actions
            .iter()
            .filter(|a| **a == ObjectEditorAction::LoadData)
            .count()
    };
    assert_eq!(asked(&h), 1);
    // The caller draws the page below the editor (the result tab's grid and changes bar).
    assert!(h.state().state.data_shown());
    assert!(h.query_by_label("Loading…").is_none());
    // A reload (Refresh, an apply) asks again.
    let def = h.state().state.after.clone();
    h.state_mut().state.reload(def);
    h.run_steps(3);
    assert_eq!(asked(&h), 2);
}

#[test]
fn problems_of_many_columns_are_cheap() {
    let mut def = TableDef::new(t("wide"));
    def.columns = (0..20_000).map(|i| column(&format!("c{i}"))).collect();
    def.columns.push(column("c7"));
    let mut state = ObjectEditorState::new(ObjectDef::Table(def));
    let started = std::time::Instant::now();
    for _ in 0..10 {
        let problems = state.problems(&[]);
        assert_eq!(problems.len(), 1, "{problems:?}");
        assert!(problems[0].text.contains("\"c7\" appears twice"));
    }
    assert!(
        started.elapsed() < std::time::Duration::from_millis(500),
        "{:?}",
        started.elapsed()
    );
}

/// A sub-tab with nothing to say is not there: triggers the driver does not read would look
/// like none, and Properties would be a blank page.
#[test]
fn sub_tabs_without_content_are_not_shown() {
    let mut bare = editing(true);
    bare.comments = false;
    bare.forms.options = Some(Vec::new());
    let h = harness(orders(&["id"]), bare);
    h.get_by_label("Foreign keys");
    h.get_by_label("DDL");
    assert!(h.query_by_label("Triggers").is_none());
    assert!(h.query_by_label("Properties").is_none());

    let mut full = editing(true);
    full.create.push(ObjectKind::Trigger);
    let h = harness(orders(&["id"]), full);
    h.get_by_label("Triggers");
    h.get_by_label("Properties");
}

/// The caption beside a field is its name for assistive tools.
#[test]
fn the_fields_of_an_index_are_named() {
    let mut h = harness(orders(&["id", "total"]), editing(true));
    h.get_by_label("Indexes").click();
    h.run_steps(3);
    h.get_by_label("Add index").click();
    h.run_steps(5);
    let name = h.get(By::new().role(Role::TextInput).label("Name"));
    assert_eq!(
        name.accesskit_node().value().as_deref(),
        Some("orders_idx1")
    );
    h.get(By::new().role(Role::CheckBox).label("Unique"))
        .click();
    h.run_steps(3);
    let changes = h.state_mut().state.changes().to_vec();
    assert!(
        matches!(&changes[..], [SchemaChange::AddIndex { index, .. }] if index.unique),
        "{changes:?}"
    );
}

/// The body of a routine has the page, and a long one scrolls inside it.
#[test]
fn a_routine_body_fills_the_page_and_scrolls() {
    let routine = |body: String| {
        ObjectDef::Routine(sqlr_core::RoutineDef {
            schema: Some("public".into()),
            name: "add".into(),
            kind: ObjectKind::Function,
            arguments: "a integer".into(),
            identity_arguments: None,
            returns: Some("integer".into()),
            language: Some("sql".into()),
            body,
            options: Vec::new(),
        })
    };
    let editing = ObjectEditing {
        alter: vec![ObjectKind::Table, ObjectKind::Function],
        ..editing(true)
    };
    let mut h = harness(orders(&["id"]), editing);
    h.state_mut().state = ObjectEditorState::new(routine("select 1".into()));
    h.run_steps(3);
    let body = h.get(By::new().role(Role::MultilineTextInput).label("Body"));
    let rect = body.rect();
    assert!(rect.height() > 400.0 && rect.bottom() <= 800.0, "{rect:?}");
    h.state_mut().state = ObjectEditorState::new(routine("select 1;\n".repeat(300)));
    h.run_steps(3);
    let body = |h: &Harness<'static, App>| {
        h.get(By::new().role(Role::MultilineTextInput).label("Body"))
            .rect()
    };
    let top = body(&h).top();
    assert!(body(&h).height() > 800.0);
    h.hover_at(egui::pos2(600.0, 600.0));
    h.event(Event::MouseWheel {
        unit: egui::MouseWheelUnit::Point,
        delta: vec2(0.0, -300.0),
        phase: egui::TouchPhase::Move,
        modifiers: Modifiers::NONE,
    });
    h.run_steps(60);
    assert!(body(&h).top() < top - 100.0, "it scrolled");
}

/// The comment's field starts where the options' do.
#[test]
fn the_fields_of_the_properties_line_up() {
    let mut editing = editing(true);
    editing.forms.options = Some(vec![sqlr_core::ObjectOption {
        kinds: vec![ObjectKind::Table],
        key: "tablespace".into(),
        label: "A rather long option name".into(),
        hint: String::new(),
        values: Vec::new(),
        create_only: false,
    }]);
    let mut h = harness(orders(&["id"]), editing);
    h.get_by_label("Properties").click();
    h.run_steps(3);
    let left = |label: &str| {
        h.get(By::new().role(Role::TextInput).label(label))
            .rect()
            .left()
    };
    assert_eq!(left("Comment"), left("A rather long option name"));
}

/// The tables to attach are asked for like a foreign key's, and the table itself and its
/// partitions are not among them.
#[test]
fn a_partition_is_chosen_among_the_other_tables() {
    let mut def = orders(&["id"]);
    def.options
        .push(("partition_by".into(), "LIST (region)".into()));
    def.partitions.push(sqlr_core::PartitionDef {
        table: t("orders_eu"),
        bound: "FOR VALUES IN ('eu')".into(),
    });
    let mut h = harness(def, editing(true));
    h.state_mut().tables.clear();
    h.get_by_label("Partitions").click();
    h.run_steps(3);
    assert!(h.state().actions.contains(&ObjectEditorAction::PickTable));
    h.state_mut().tables = ["orders", "orders_eu", "orders_us"]
        .map(|n| (t(n), Vec::new()))
        .to_vec();
    h.run_steps(2);
    h.get_by_value("Choose a table…").click();
    h.run_steps(3);
    assert!(h.query_by_label("orders").is_none());
    h.get_by_label("orders_us").click();
    h.run_steps(3);
    h.get_by_value("orders_us");
}

/// The changes of the columns, in short: "-a" drops, "+a" adds, "a>b" turns a into b.
fn column_changes(h: &mut Harness<'static, App>) -> Vec<String> {
    let changes = h.state_mut().state.changes().to_vec();
    changes
        .iter()
        .filter_map(|c| match c {
            SchemaChange::DropColumn { name, .. } => Some(format!("-{name}")),
            SchemaChange::AddColumn { column, .. } => Some(format!("+{}", column.name)),
            SchemaChange::AlterColumn { before, after, .. } => {
                Some(format!("{}>{}", before.name, after.name))
            }
            _ => None,
        })
        .collect()
}

/// The values of a renamed column stay its own, whatever happens to the columns around it.
#[test]
fn a_column_renamed_after_deleting_another_keeps_its_values() {
    let mut h = harness(orders(&["id", "note", "total"]), editing(true));
    h.run();
    h.get(field("note")).click();
    h.run();
    h.get_by_label("Delete").click();
    h.run();
    retype(&mut h, "total", "amount");
    assert_eq!(column_changes(&mut h), ["-note", "total>amount"]);
}

/// A column added in the place of a deleted one is a new column, without its values.
#[test]
fn a_column_added_after_deleting_the_last_one_is_new() {
    let mut h = harness(orders(&["id", "total", "note"]), editing(true));
    h.run();
    h.get(field("note")).click();
    h.run();
    h.get_by_label("Delete").click();
    h.run();
    h.get_by_label("Add column").click();
    h.run();
    assert_eq!(column_changes(&mut h), ["-note", "+column1"]);
}

/// The key column just added can be typed over at once, like any other new part.
#[test]
fn a_new_key_column_is_ready_to_be_typed() {
    let mut h = harness(orders(&["id", "total"]), editing(true));
    h.get_by_label("Indexes").click();
    h.run_steps(2);
    h.get_by_label("Add index").click();
    h.run_steps(4);
    h.get_by_label("Add key column").click();
    h.run_steps(4);
    h.event(Event::Text("(id + 1)".into()));
    h.run_steps(2);
    h.get_by_label("orders_idx1 (id, (id + 1))");
}

/// There is no statement for a foreign key that names no table yet.
#[test]
fn what_is_not_complete_has_no_preview() {
    let mut h = harness(orders(&["id", "customer"]), editing(true));
    h.get_by_label("Foreign keys").click();
    h.run_steps(2);
    h.get_by_label("Add foreign key").click();
    h.run_steps(2);
    assert!(h.get_by_label("Preview DDL").accesskit_node().is_disabled());
    h.get_by_label("DDL").click();
    h.run_steps(2);
    assert!(
        h.query_all_by_label("A foreign key has no target table")
            .count()
            >= 2,
        "beside the name, and in place of the statement"
    );
}

/// The names of a schema that is not loaded can be the ones looked for.
#[test]
fn a_filter_without_matches_leaves_the_schemas_to_load() {
    let mut h = harness(orders(&["id", "customer"]), editing(true));
    h.state_mut().tables = (0..20)
        .map(|i| (t(&format!("table_{i}")), vec!["id".into()]))
        .collect();
    h.state_mut().schemas = vec![sqlr_ui::PickerGroup {
        name: "billing".into(),
        loading: false,
    }];
    h.get_by_label("Foreign keys").click();
    h.run_steps(2);
    h.get_by_label("Add foreign key").click();
    h.run_steps(2);
    h.get(By::new().role(Role::ComboBox).value("Choose a table…"))
        .click();
    h.run_steps(3);
    h.event(Event::Text("invoice".into()));
    h.run_steps(3);
    h.get_by_label("No matches in the tables loaded");
    h.get_by_label("billing…").click();
    h.run_steps(3);
    assert_eq!(h.state().wanted.as_deref(), Some("billing"));
    // Its tables come in under the same filter.
    let mut invoice = t("invoice");
    invoice.schema = Some("billing".into());
    h.state_mut().tables.push((invoice, vec!["id".into()]));
    h.state_mut().schemas.clear();
    h.run_steps(3);
    h.get_by_label("billing.invoice").click();
    h.run_steps(3);
    h.get_by_label("(customer) → billing.invoice");
}

/// The list of a short schema grows with the tables of the schema chosen in it.
#[test]
fn a_list_that_grows_shows_its_rows() {
    let mut h = harness(orders(&["id", "customer"]), editing(true));
    h.state_mut().tables.clear();
    h.state_mut().schemas = vec![sqlr_ui::PickerGroup {
        name: "billing".into(),
        loading: false,
    }];
    h.get_by_label("Foreign keys").click();
    h.run_steps(2);
    h.get_by_label("Add foreign key").click();
    h.run_steps(2);
    h.get(By::new().role(Role::ComboBox).value("Choose a table…"))
        .click();
    h.run_steps(3);
    h.get_by_label("billing…").click();
    h.run_steps(3);
    h.state_mut().tables = (0..10)
        .map(|i| (t(&format!("table_{i}")), vec!["id".into()]))
        .collect();
    h.state_mut().schemas.clear();
    h.run_steps(3);
    h.get_by_label("table_7").click();
    h.run_steps(3);
    h.get_by_label("(customer) → table_7");
}

/// A sequence that exists says what its start is for: the next value does not change.
#[test]
fn an_existing_sequence_is_edited() {
    let sequence = sqlr_core::SequenceDef {
        sequence: t("seq"),
        data_type: Some("bigint".into()),
        start: Some(1),
        increment: Some(1),
        min_value: Some(1),
        max_value: Some(100),
        cache: Some(7),
        cycle: false,
        comment: None,
    };
    let mut own = editing(true);
    own.alter.push(ObjectKind::Sequence);
    let mut h = harness(orders(&["id"]), own);
    h.state_mut().state = ObjectEditorState::new(ObjectDef::Sequence(sequence));
    h.run_steps(2);
    h.get_by_label_contains("the next value stays");
    retype(&mut h, "7", "20");
    assert_eq!(pending(&mut h), 1);
}
