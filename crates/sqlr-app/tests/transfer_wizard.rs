//! The data transfer wizard, end to end on two SQLite files.

use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use egui::accesskit::Role;
use egui_kittest::Harness;
use egui_kittest::kittest::{By, NodeT, Queryable};
use sqlr_app::{AppDeps, SqlrApp};
use sqlr_core::{ConnectionConfig, Secrets};
use sqlr_driver_sqlite::SqliteDriver;
use sqlr_engine::{DriverRegistry, Engine};
use sqlr_store::{ConnectionRepo, MemorySecretStore, Settings};

const TIMEOUT: Duration = Duration::from_secs(20);

fn sqlite_config(id: &str, name: &str, path: &Path) -> ConnectionConfig {
    ConnectionConfig {
        id: id.into(),
        name: name.into(),
        driver: "sqlite".into(),
        group: None,
        color: None,
        values: [("path".to_string(), path.display().to_string())].into(),
        profile: None,
        save_secrets: true,
        agent_access: Default::default(),
    }
}

/// An app with two saved SQLite connections: `db-a` (with `src`: three rows) and `db-b` (with
/// an empty `src` of the same shape).
fn harness(dir: &Path) -> Harness<'static, SqlrApp> {
    harness_with(dir, None)
}

/// [`harness`] with one more connection, of a driver registered next to SQLite.
fn harness_with(
    dir: &Path,
    more: Option<(Arc<dyn sqlr_core::Driver>, ConnectionConfig)>,
) -> Harness<'static, SqlrApp> {
    let a = dir.join("a.db");
    let b = dir.join("b.db");
    rusqlite::Connection::open(&a)
        .unwrap()
        .execute_batch(
            "CREATE TABLE src (id INTEGER PRIMARY KEY, name TEXT, score REAL);
             INSERT INTO src VALUES (1, 'ann', 1.5), (2, 'bob', NULL), (3, 'cy', 3.0);",
        )
        .unwrap();
    rusqlite::Connection::open(&b)
        .unwrap()
        .execute_batch("CREATE TABLE src (id INTEGER, name TEXT, score REAL);")
        .unwrap();
    let mut drivers = DriverRegistry::default();
    drivers.register(SqliteDriver::new());
    let more = more.map(|(driver, config)| {
        drivers.register(driver);
        config
    });
    let repaint: Arc<dyn Fn() + Send + Sync> = Arc::new(|| {});
    let engine = Engine::new(drivers, repaint);
    let secrets = Arc::new(MemorySecretStore::default());
    engine.set_secret_store(secrets.clone());
    let repo = ConnectionRepo::open(dir, Box::new(secrets)).unwrap();
    repo.save(&sqlite_config("a", "db-a", &a), &Secrets::default())
        .unwrap();
    repo.save(&sqlite_config("b", "db-b", &b), &Secrets::default())
        .unwrap();
    if let Some(config) = more {
        repo.save(&config, &Secrets::default()).unwrap();
    }
    let deps = AppDeps {
        check_updates: false,
        engine,
        repo,
        settings: Settings::default(),
        config_dir: dir.to_path_buf(),
        data_dir: None,
        startup_notice: None,
        storage_warning: None,
        mcp_token_store: None,
        diagnostics: None,
        diagnostics_warning: None,
    };
    let app = SqlrApp::new(deps, &egui::Context::default());
    let mut h = Harness::builder()
        .with_size((1400.0, 900.0))
        .with_step_dt(0.01)
        .build_ui_state(|ui, app: &mut SqlrApp| app.ui(ui), app);
    h.run_steps(2);
    h
}

fn wait_for_label(h: &mut Harness<'static, SqlrApp>, label: &str) {
    let deadline = Instant::now() + TIMEOUT;
    loop {
        h.step();
        if h.query_by_label(label).is_some() {
            return;
        }
        assert!(Instant::now() < deadline, "timed out waiting for {label:?}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn wait_for_label_containing(h: &mut Harness<'static, SqlrApp>, text: &str) {
    let deadline = Instant::now() + TIMEOUT;
    loop {
        h.step();
        if h.query_by_label_contains(text).is_some() {
            return;
        }
        assert!(Instant::now() < deadline, "timed out waiting for {text:?}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn context_menu(h: &mut Harness<'static, SqlrApp>, label: &str, item: &str) {
    h.run_steps(100);
    h.get_all_by_label(label)
        .min_by(|a, b| a.rect().left().total_cmp(&b.rect().left()))
        .unwrap_or_else(|| panic!("no node labeled {label}"))
        .click_secondary();
    wait_for_label(h, item);
    // The menu settles its position over a frame or two: click it through accesskit.
    h.get_by_label(item).click_accesskit();
    h.run_steps(2);
}

fn context_menu_sub(h: &mut Harness<'static, SqlrApp>, label: &str, submenu: &str, item: &str) {
    h.run_steps(100);
    h.get_all_by_label(label)
        .min_by(|a, b| a.rect().left().total_cmp(&b.rect().left()))
        .unwrap_or_else(|| panic!("no node labeled {label}"))
        .click_secondary();
    let submenu = format!("{submenu} ⏵");
    wait_for_label(h, &submenu);
    h.get_by_label(&submenu).hover();
    h.run_steps(30);
    wait_for_label(h, item);
    h.get_by_label(item).click();
    h.run_steps(2);
}

/// Opens `src` of `db-a` in the explorer and starts "Transfer data…" on it.
fn open_wizard(h: &mut Harness<'static, SqlrApp>) {
    h.get_by_label("Expand db-a").click();
    wait_for_label(h, "Collapse main");
    wait_for_label(h, "Expand tables");
    h.get_by_label("Expand tables").click();
    wait_for_label(h, "src");
    context_menu_sub(h, "src", "Import/Export", "Transfer data…");
    wait_for_label(h, "Load preview");
}

#[test]
fn transfer_wizard_end_to_end_sqlite() {
    let dir = tempfile::tempdir().unwrap();
    let mut h = harness(dir.path());
    open_wizard(&mut h);

    // Source: the table is prefilled; the preview shows its columns and rows.
    h.get_by_label("Load preview").click();
    wait_for_label(&mut h, "3 columns, first 3 rows");
    h.get_by_label("Next").click();
    h.run_steps(3);

    // Target: validate the table on the other connection before continuing.
    wait_for_label_containing(&mut h, "Table exists");
    h.get_by_label("Next").click();
    // Mapping: columns map by name; the table's columns load first.
    wait_for_label(&mut h, "score");
    h.run_steps(3);
    h.get_by_label("Next").click();
    // Options, then the review.
    h.run_steps(3);
    h.get_by_label("Next").click();
    h.run_steps(3);
    wait_for_label_containing(&mut h, "3 of 3 mapped");
    h.get_by_label("Run transfer").click();
    wait_for_label(&mut h, "Read 3 rows, wrote 3, rejected 0");

    let copy = rusqlite::Connection::open(dir.path().join("b.db")).unwrap();
    let rows: Vec<(i64, String)> = copy
        .prepare("SELECT id, name FROM src ORDER BY id")
        .unwrap()
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    assert_eq!(
        rows,
        vec![(1, "ann".into()), (2, "bob".into()), (3, "cy".into())]
    );
}

/// A connection that is missing from the lists is not a riddle: the wizard says which and why.
#[test]
fn the_wizard_names_the_connections_it_does_not_list() {
    let dir = tempfile::tempdir().unwrap();
    let documents = ConnectionConfig {
        driver: "fakedoc".into(),
        ..sqlite_config("m", "my-mongo", dir.path())
    };
    let driver = sqlr_testkit::FakeDocDriver::new(Default::default());
    let mut h = harness_with(dir.path(), Some((driver, documents)));
    open_wizard(&mut h);
    wait_for_label(&mut h, "3 columns, first 3 rows");
    let note = "Not listed, because they have no tables: my-mongo. \
                Export and import them from the explorer.";
    h.get_by_label(note);
    h.get_by_label("Next").click();
    h.run_steps(3);
    h.get_by_label(note);
}

/// Two source columns for one target column are said where they are chosen, not after the run.
#[test]
fn a_column_mapped_twice_stops_the_mapping_step() {
    let dir = tempfile::tempdir().unwrap();
    let mut h = harness(dir.path());
    open_wizard(&mut h);
    wait_for_label(&mut h, "3 columns, first 3 rows");
    h.get_by_label("Next").click();
    h.run_steps(3);
    wait_for_label_containing(&mut h, "Table exists");
    h.get_by_label("Next").click();
    wait_for_label(&mut h, "score");
    h.run_steps(3);
    let target = |n: &egui_kittest::Node<'_>| n.accesskit_node().role() == Role::ComboBox;
    h.query_all_by_value("name").find(target).unwrap().click();
    h.run_steps(3);
    h.get_all_by_role_and_label(Role::Button, "id")
        .last()
        .unwrap()
        .click();
    h.run_steps(3);
    h.get_by_label("Column \"id\" is mapped twice");
}

/// Rows that exist are found by the target's own key, unless other columns are chosen.
#[test]
fn updating_rows_starts_from_the_targets_key() {
    let dir = tempfile::tempdir().unwrap();
    let mut h = harness(dir.path());
    let copy = rusqlite::Connection::open(dir.path().join("b.db")).unwrap();
    copy.execute_batch(
        "DROP TABLE src; CREATE TABLE src (id INTEGER PRIMARY KEY, name TEXT, score REAL);
         INSERT INTO src VALUES (1, 'old', 0);",
    )
    .unwrap();
    open_wizard(&mut h);
    wait_for_label(&mut h, "3 columns, first 3 rows");
    h.get_by_label("Next").click();
    h.run_steps(3);
    wait_for_label_containing(&mut h, "Table exists");
    h.get_by_label("Next").click();
    wait_for_label(&mut h, "score");
    h.run_steps(3);
    h.get_by_label("Next").click();
    h.run_steps(3);
    h.get_by_label("Update rows that exist, by key").click();
    h.run_steps(3);
    h.query_all_by_value("id").next().unwrap().click();
    h.run_steps(3);
    // The list stays open while several columns are ticked, and Escape closes only the list.
    for _ in 0..2 {
        h.get_by_role_and_label(Role::CheckBox, "name").click();
        h.run_steps(3);
    }
    h.key_press(egui::Key::Escape);
    h.run_steps(3);
    assert!(h.query_by_role_and_label(Role::CheckBox, "name").is_none());
    h.get_by_label("Next").click();
    h.run_steps(3);
    h.get_by_label("Run transfer").click();
    wait_for_label(&mut h, "Read 3 rows, wrote 3, rejected 0");
    let name: String = copy
        .query_row("SELECT name FROM src WHERE id = 1", [], |r| r.get(0))
        .unwrap();
    assert_eq!(name, "ann");
}

/// A path typed by hand gets the question the save dialog asks for a path chosen in it.
#[test]
fn a_transfer_asks_before_it_replaces_a_file() {
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("out.csv");
    std::fs::write(&target, "precious").unwrap();
    let mut h = harness(dir.path());
    open_wizard(&mut h);
    wait_for_label(&mut h, "3 columns, first 3 rows");
    h.get_by_label("Next").click();
    h.run_steps(3);
    // The first one is the menu.
    h.get_all_by_role_and_label(Role::Button, "File")
        .last()
        .unwrap()
        .click();
    h.run_steps(3);
    h.get_by_role_and_label(Role::TextInput, "File").click();
    h.run_steps(2);
    h.event(egui::Event::Text(target.display().to_string()));
    h.run_steps(3);
    for _ in 0..2 {
        h.get_by_label("Next").click();
        h.run_steps(3);
    }
    h.get_by_label("Run transfer").click();
    wait_for_label(&mut h, "Replace the file?");
    h.get_all_by_label("Cancel").last().unwrap().click();
    h.run_steps(3);
    assert_eq!(std::fs::read_to_string(&target).unwrap(), "precious");
    h.get_by_label("Run transfer").click();
    wait_for_label(&mut h, "Replace the file?");
    h.get_by_label("Replace").click();
    wait_for_label_containing(&mut h, "Wrote 3 rows");
    assert!(std::fs::read_to_string(&target).unwrap().starts_with("id"));
}

/// A typed name says its format as one picked in the dialog does.
#[test]
fn a_typed_file_name_chooses_the_format() {
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("out.json");
    let mut h = harness(dir.path());
    open_wizard(&mut h);
    wait_for_label(&mut h, "3 columns, first 3 rows");
    let type_path = |h: &mut Harness<'static, SqlrApp>| {
        // The first one is the menu.
        h.get_all_by_role_and_label(Role::Button, "File")
            .last()
            .unwrap()
            .click();
        h.run_steps(3);
        h.get_by_role_and_label(Role::TextInput, "File").click();
        h.run_steps(2);
        h.event(egui::Event::Text(target.display().to_string()));
        h.run_steps(3);
        assert!(
            h.query_all_by_value("JSON (array of objects)")
                .next()
                .is_some()
        );
    };
    h.get_by_label("Next").click();
    h.run_steps(3);
    type_path(&mut h);
    for _ in 0..2 {
        h.get_by_label("Next").click();
        h.run_steps(3);
    }
    h.get_by_label("Run transfer").click();
    wait_for_label_containing(&mut h, "Wrote 3 rows");
    assert!(std::fs::read_to_string(&target).unwrap().starts_with('['));
    // And as a source.
    h.get_by_label("Close").click();
    h.run_steps(3);
    context_menu_sub(&mut h, "src", "Import/Export", "Transfer data…");
    wait_for_label(&mut h, "Load preview");
    type_path(&mut h);
}

/// A target that does not open is said once, beside its connection.
#[test]
fn a_target_that_fails_says_why_once() {
    let dir = tempfile::tempdir().unwrap();
    let mut h = harness(dir.path());
    std::fs::write(
        dir.path().join("b.db"),
        "not a database, only text ".repeat(40),
    )
    .unwrap();
    open_wizard(&mut h);
    h.get_by_label("Load preview").click();
    wait_for_label(&mut h, "3 columns, first 3 rows");
    h.get_by_label("Next").click();
    wait_for_label_containing(&mut h, "not a database");
    h.run_steps(20);
    let said =
        |h: &Harness<'static, SqlrApp>| h.query_all_by_label_contains("not a database").count();
    assert_eq!(said(&h), 1);
    h.get_by_label("The target connection failed");
}

/// With one connection the wizard proposes a copy beside the table, never the table itself.
#[test]
fn a_transfer_on_one_connection_makes_a_copy() {
    let dir = tempfile::tempdir().unwrap();
    let mut h = harness(dir.path());
    context_menu(&mut h, "db-b", "Delete…");
    h.run_steps(5);
    h.get_all_by_label("Delete").last().unwrap().click();
    let deadline = Instant::now() + TIMEOUT;
    while h.query_by_label("Expand db-b").is_some() {
        assert!(Instant::now() < deadline, "db-b is still there");
        h.step();
    }
    open_wizard(&mut h);
    wait_for_label(&mut h, "3 columns, first 3 rows");
    h.get_by_label("Next").click();
    h.run_steps(3);
    assert!(h.query_all_by_value("src_copy").next().is_some());
    let next = h.get_by_label("Next").rect();
    // The table itself is refused as a target.
    h.get_by_label("Existing table").click();
    h.run_steps(3);
    let retype = |h: &mut Harness<'static, SqlrApp>, old: &str, new: &str| {
        let field = |n: &egui_kittest::Node<'_>| n.accesskit_node().role() == Role::TextInput;
        h.query_all_by_value(old).find(field).unwrap().click();
        h.run_steps(2);
        h.key_press_modifiers(egui::Modifiers::COMMAND, egui::Key::A);
        h.event(egui::Event::Text(new.into()));
        h.run_steps(3);
    };
    retype(&mut h, "src_copy", "src");
    wait_for_label(&mut h, "This is the source table: choose another one");
    // And so is its name for a new one.
    h.get_by_label("New table").click();
    wait_for_label_containing(&mut h, "src already exists");
    retype(&mut h, "src", "src2");
    h.get_by_label("Next").click();
    wait_for_label(&mut h, "score");
    h.run_steps(3);
    assert_eq!(h.get_by_label("Next").rect(), next, "Next stays in place");
    h.get_by_label("Next").click();
    h.run_steps(3);
    h.get_by_label("Skip bad rows and report them");
    assert!(h.query_by_label("Delete the target's rows first").is_none());
    h.get_by_label("Next").click();
    h.run_steps(3);
    h.get_by_label("Run transfer").click();
    wait_for_label(&mut h, "Read 3 rows, wrote 3, rejected 0");
    // The new table is in the explorer, and the panel says what was done.
    h.get_by_label("Close").click();
    wait_for_label(&mut h, "Expand src2");
    h.run_steps(5);
    h.get_by_label("View").click();
    for i in 0..60 {
        h.step();
        if h.query_all_by_label_contains("Operations").next().is_some() {
            break;
        }
        if i == 59 {
            let all: Vec<String> = h
                .query_all(By::new())
                .filter_map(|n| n.accesskit_node().label())
                .collect();
            panic!("the View menu does not offer Operations: {all:?}");
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    h.get_by_label_contains("Operations").click();
    wait_for_label(&mut h, "Transfer src to src2");
    assert!(h.query_by_label("Read a preview").is_none());
}

#[test]
fn transfer_runs_without_task_persistence() {
    let dir = tempfile::tempdir().unwrap();
    let mut h = harness(dir.path());
    open_wizard(&mut h);
    h.get_by_label("Load preview").click();
    wait_for_label(&mut h, "3 columns, first 3 rows");
    h.get_by_label("Next").click();
    h.run_steps(3);
    wait_for_label_containing(&mut h, "Table exists");
    h.get_by_label("Next").click();
    wait_for_label(&mut h, "score");
    h.run_steps(3);
    for _ in 0..2 {
        h.get_by_label("Next").click();
        h.run_steps(3);
    }
    h.get_by_label("Run transfer").click();
    wait_for_label(&mut h, "Read 3 rows, wrote 3, rejected 0");

    assert!(h.query_by_label("Save as task").is_none());
    h.get_by_label("Close").click();
    h.run_steps(3);
    assert!(h.query_by_label("Tasks").is_none());
}

/// Connects `name` and folds it again, so that its nodes are not in the way.
fn connect(h: &mut Harness<'static, SqlrApp>, name: &str) {
    h.get_by_label(&format!("Expand {name}")).click();
    wait_for_label(h, "Collapse main");
    h.get_by_label(&format!("Collapse {name}")).click();
    h.run_steps(3);
}

#[test]
fn compare_wizard_opens_script_tab() {
    let dir = tempfile::tempdir().unwrap();
    // `db-a` gets a table `db-b` lacks.
    rusqlite::Connection::open(dir.path().join("a.db"))
        .unwrap()
        .execute_batch("CREATE TABLE only_in_a (id INTEGER PRIMARY KEY);")
        .unwrap();
    let mut h = harness(dir.path());
    connect(&mut h, "db-b");
    h.get_by_label("Expand db-a").click();
    wait_for_label(&mut h, "Collapse main");
    context_menu(&mut h, "main", "Compare with…");
    wait_for_label(&mut h, "Compare");
    h.get_by_label("Compare").click_accesskit();
    wait_for_label_containing(&mut h, "1 to create");
    h.run_steps(3);
    // The filters are on one line above the objects, and the definitions beside them.
    let rect = |h: &Harness<'static, SqlrApp>, label: &str| h.get_by_label(label).rect();
    let all = rect(&h, "All");
    assert!((rect(&h, "Drop").center().y - all.center().y).abs() < 2.0);
    assert!(rect(&h, "Include src").top() > all.bottom());
    let now = h.get_by_label_contains("Now, in").rect();
    assert!(now.left() > rect(&h, "Drop").right() && now.width() > 100.0);
    h.get_by_label("Open migration script").click_accesskit();
    wait_for_label(&mut h, "Migrate main.sql");
    // The dialog does not stay over the script it opened.
    h.run_steps(3);
    assert!(h.query_by_label("Open migration script").is_none());
}

/// One connection is enough: two of its schemas can be compared, and the selected one is
/// the source.
#[test]
fn compare_from_the_menu_starts_from_the_selected_schema() {
    let dir = tempfile::tempdir().unwrap();
    let mut h = harness(dir.path());
    connect(&mut h, "db-a");
    h.get_by_label("Expand db-b").click();
    wait_for_label(&mut h, "Collapse main");
    h.get_by_label("main").click();
    h.run_steps(3);
    h.get_by_label("Tools").click();
    h.run_steps(3);
    h.get_by_label("Compare schemas…").click();
    wait_for_label(&mut h, "Compare");
    let shown = |h: &Harness<'static, SqlrApp>, value: &str| {
        h.query_all(By::new().role(Role::ComboBox))
            .any(|n| n.accesskit_node().value().as_deref() == Some(value))
    };
    assert!(shown(&h, "db-b") && shown(&h, "db-a"));
    assert_eq!(
        h.query_all(By::new().role(Role::TextInput).value("main"))
            .count(),
        2,
        "both schemas are filled in"
    );
}

#[test]
fn er_diagram_from_schema() {
    let dir = tempfile::tempdir().unwrap();
    rusqlite::Connection::open(dir.path().join("a.db"))
        .unwrap()
        .execute_batch(
            "CREATE TABLE users (id INTEGER PRIMARY KEY);
             CREATE TABLE orders (id INTEGER PRIMARY KEY, user_id INTEGER REFERENCES users(id));",
        )
        .unwrap();
    let mut h = harness(dir.path());
    h.get_by_label("Expand db-a").click();
    wait_for_label(&mut h, "Collapse main");
    context_menu(&mut h, "main", "ER diagram");
    assert!(h.state().tab_titles().contains(&"ER · main".to_string()));
    wait_for_label(&mut h, "Export SVG");
}

#[test]
fn generate_data_preview_then_run() {
    let dir = tempfile::tempdir().unwrap();
    let mut h = harness(dir.path());
    // b.db's empty `src` (id, name, score) gets 100 generated rows.
    h.get_by_label("Expand db-b").click();
    wait_for_label(&mut h, "Collapse main");
    wait_for_label(&mut h, "Expand tables");
    h.get_by_label("Expand tables").click();
    wait_for_label(&mut h, "src");
    context_menu_sub(&mut h, "src", "Import/Export", "Generate data…");
    wait_for_label(&mut h, "Preview");
    h.get_by_label("Preview").click();
    h.run_steps(3);
    h.get_by_label("Insert 100 rows").click();
    h.run_steps(3);
    h.get_by_label("Insert rows").click();
    let deadline = Instant::now() + TIMEOUT;
    loop {
        h.step();
        let count: i64 = rusqlite::Connection::open(dir.path().join("b.db"))
            .unwrap()
            .query_row("SELECT count(*) FROM src", [], |r| r.get(0))
            .unwrap();
        if count == 100 {
            break;
        }
        assert!(Instant::now() < deadline, "generated {count} rows");
        std::thread::sleep(Duration::from_millis(20));
    }
    wait_for_label_containing(&mut h, "Wrote 100 rows");
}

/// In a small window the generators alone fill the dialog.
#[test]
fn generate_data_brings_what_it_made_into_view() {
    let dir = tempfile::tempdir().unwrap();
    let mut h = harness(dir.path());
    h.get_by_label("Expand db-b").click();
    wait_for_label(&mut h, "Collapse main");
    wait_for_label(&mut h, "Expand tables");
    h.get_by_label("Expand tables").click();
    wait_for_label(&mut h, "src");
    context_menu_sub(&mut h, "src", "Import/Export", "Generate data…");
    wait_for_label(&mut h, "Write name");
    h.set_size(egui::vec2(640.0, 330.0));
    h.run_steps(5);
    let shown = |h: &Harness<'static, SqlrApp>, label: &str| {
        let (text, footer) = (
            h.get_by_label_contains(label).rect(),
            h.get_by_label("Insert 100 rows").rect(),
        );
        assert!(text.bottom() < footer.top(), "{label}: {text:?} {footer:?}");
    };
    h.get_by_label("Preview").click();
    h.run_steps(60);
    let first = h.get_all_by_label("name").last().unwrap().rect();
    assert!(first.bottom() < h.get_by_label("Insert 100 rows").rect().top());
    h.get_by_label("Insert 100 rows").click();
    h.run_steps(3);
    h.get_by_label("Insert rows").click();
    wait_for_label_containing(&mut h, "Wrote 100 rows");
    h.run_steps(60);
    shown(&h, "Wrote 100 rows");

    // With no column to write there is nothing to do, and the dialog says so.
    h.set_size(egui::vec2(1200.0, 800.0));
    h.run_steps(5);
    for name in ["Write id", "Write name", "Write score"] {
        h.get_by_label(name).click();
        h.run_steps(2);
    }
    h.get_by_label("Include at least one column");
    for button in ["Preview", "Insert 100 rows"] {
        assert!(h.get_by_label(button).accesskit_node().is_disabled());
    }
}

#[test]
fn grid_clipboard_transfers_between_databases_with_mapping_and_new_ids() {
    let dir = tempfile::tempdir().unwrap();
    let mut h = harness(dir.path());
    let b_path = dir.path().join("b.db");
    rusqlite::Connection::open(&b_path).unwrap().execute_batch(
        "DROP TABLE src; CREATE TABLE src (id INTEGER PRIMARY KEY AUTOINCREMENT, score REAL, name TEXT NOT NULL);
         INSERT INTO src VALUES (100, 0, 'seed'); DELETE FROM src;"
    ).unwrap();
    h.get_by_label("Expand db-a").click();
    wait_for_label(&mut h, "Collapse main");
    wait_for_label(&mut h, "Expand tables");
    h.get_by_label("Expand tables").click();
    wait_for_label(&mut h, "src");
    context_menu(&mut h, "src", "Open data");
    wait_for_label(&mut h, "ann");
    context_menu(&mut h, "ann", "Copy all results");
    wait_for_label(&mut h, "Copied 3 rows");
    // The native paste event carries text; sqlr keeps its typed counterpart in the context.
    let text = "id\tname\tscore\n1\tann\t1.5\n2\tbob\t\n3\tcy\t3\n";
    h.get_by_label("Collapse db-a").click();
    h.run_steps(2);
    h.get_by_label("Expand db-b").click();
    wait_for_label(&mut h, "Collapse main");
    wait_for_label(&mut h, "Expand tables");
    h.get_by_label("Expand tables").click();
    wait_for_label(&mut h, "src");
    context_menu(&mut h, "src", "Open data");
    wait_for_label(&mut h, "Paste as new rows…");
    h.get_by_label("Paste as new rows…").click();
    h.run_steps(2);
    h.event(egui::Event::Paste(text.into()));
    wait_for_label(&mut h, "Add pending rows");
    h.get_by_label("Add pending rows").click_accesskit();
    wait_for_label(&mut h, "3 pending changes");
    let db = rusqlite::Connection::open(&b_path).unwrap();
    assert_eq!(
        db.query_row("SELECT count(*) FROM src", [], |r| r.get::<_, i64>(0))
            .unwrap(),
        0
    );
    h.get_by_label("Apply").click();
    wait_for_label(&mut h, "Applied 3 changes");
    let actual: Vec<(i64, String, Option<f64>)> = db
        .prepare("SELECT id, name, score FROM src ORDER BY id")
        .unwrap()
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    assert_eq!(
        actual,
        vec![
            (101, "ann".into(), Some(1.5)),
            (102, "bob".into(), None),
            (103, "cy".into(), Some(3.0))
        ]
    );
}

/// The answer of a connection test: the whole of it, clear of the buttons, and only while the
/// form holds what was tested.
#[test]
fn a_connection_test_answers_for_the_form_it_tried() {
    let dir = tempfile::tempdir().unwrap();
    let mut h = harness(dir.path());
    h.get_by_label("New connection").click();
    h.run_steps(3);
    let missing = dir
        .path()
        .join("a folder that is not there and has a long name")
        .join("another folder with a long name")
        .join("file.db");
    let url = |h: &mut Harness<'static, SqlrApp>, text: String| {
        h.get_by_label("URL").focus();
        h.run_steps(1);
        h.key_press_modifiers(egui::Modifiers::COMMAND, egui::Key::A);
        h.event(egui::Event::Text(text));
        h.run_steps(1);
        h.key_press(egui::Key::Tab);
        h.run_steps(3);
    };
    url(&mut h, format!("sqlite:{}", missing.display()));
    h.get_by_label("Test connection").click_accesskit();
    wait_for_label_containing(&mut h, "nable to open");
    let message = h.get_by_label_contains("nable to open").rect();
    let cancel = h.get_by_label("Cancel").rect();
    assert!(!message.intersects(cancel), "{message:?} {cancel:?}");
    url(
        &mut h,
        format!("sqlite:{}", dir.path().join("a.db").display()),
    );
    assert!(h.query_by_label_contains("nable to open").is_none());
}
