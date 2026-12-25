//! Document tabs and index administration in the app, on the fake
//! document driver.

use std::sync::Arc;
use std::time::{Duration, Instant};

use egui::Modifiers;
use egui::accesskit::Role;
use egui_kittest::Harness;
use egui_kittest::kittest::Queryable;
use sqlr_app::{AppDeps, SqlrApp};
use sqlr_core::{
    ConnectionConfig, DocValue, DriverError, ErrorKind, Node, NodeKind, NodePath, Secrets,
};
use sqlr_engine::{DriverRegistry, Engine};
use sqlr_store::{ConnectionRepo, MemorySecretStore, Settings};
use sqlr_testkit::{FakeDocDriver, FakeDocScript};

const TIMEOUT: Duration = Duration::from_secs(20);

fn node(parent: &NodePath, seg: &str, name: &str, kind: NodeKind, children: bool) -> Node {
    Node {
        path: parent.child(seg),
        name: name.into(),
        kind,
        has_children: children,
        detail: None,
    }
}

fn script() -> FakeDocScript {
    let root = NodePath::root();
    let app = root.child("app");
    let colls = app.child("collections");
    let users = colls.child("users");
    let doc = |fields: Vec<(&str, DocValue)>| {
        DocValue::Document(fields.into_iter().map(|(k, v)| (k.into(), v)).collect())
    };
    FakeDocScript {
        docs: vec![
            doc(vec![
                ("_id", DocValue::Int32(1)),
                ("name", DocValue::String("ann".into())),
                (
                    "address",
                    doc(vec![("city", DocValue::String("Rome".into()))]),
                ),
            ]),
            doc(vec![
                ("_id", DocValue::Int32(2)),
                ("name", DocValue::String("bob".into())),
            ]),
        ],
        tree: vec![
            node(&root, "app", "app", NodeKind::Database, true),
            node(&app, "collections", "Collections", NodeKind::Folder, true),
            node(&colls, "users", "users", NodeKind::Table, true),
            node(&users, "email_1", "email_1", NodeKind::Index, false),
        ],
        ..Default::default()
    }
}

fn app(dir: &std::path::Path) -> (Harness<'static, SqlrApp>, Arc<FakeDocDriver>) {
    app_with(dir, script())
}

fn app_with(
    dir: &std::path::Path,
    script: FakeDocScript,
) -> (Harness<'static, SqlrApp>, Arc<FakeDocDriver>) {
    let driver = FakeDocDriver::new(script);
    let mut drivers = DriverRegistry::default();
    drivers.register(driver.clone());
    let engine = Engine::new(drivers, Arc::new(|| {}));
    let repo = ConnectionRepo::open(dir, Box::new(MemorySecretStore::default())).unwrap();
    repo.save(
        &ConnectionConfig {
            id: "m1".into(),
            name: "mongo-conn".into(),
            driver: "fakedoc".into(),
            group: None,
            color: None,
            values: Default::default(),
            profile: None,
            save_secrets: true,
            agent_access: Default::default(),
        },
        &Secrets::default(),
    )
    .unwrap();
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
    (h, driver)
}

fn step_until(
    h: &mut Harness<'static, SqlrApp>,
    what: &str,
    done: impl Fn(&Harness<'static, SqlrApp>) -> bool,
) {
    let deadline = Instant::now() + TIMEOUT;
    loop {
        h.step();
        if done(h) {
            return;
        }
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn wait_for_label(h: &mut Harness<'static, SqlrApp>, label: &str) {
    step_until(h, label, |h| h.query_by_label(label).is_some());
}

fn double_click(h: &mut Harness<'static, SqlrApp>, label: &str) {
    h.run_steps(100);
    let pos = h.get_by_label(label).rect().center();
    h.event(egui::Event::PointerMoved(pos));
    h.step();
    for _ in 0..2 {
        for pressed in [true, false] {
            h.event(egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: Modifiers::NONE,
            });
        }
        h.step();
    }
}

fn context_menu(h: &mut Harness<'static, SqlrApp>, label: &str, submenu: Option<&str>, item: &str) {
    h.run_steps(100);
    h.get_by_label(label).click_secondary();
    h.run_steps(2);
    if let Some(sub) = submenu {
        h.get_by_label(&format!("{sub} ⏵")).hover();
        h.run_steps(30);
    }
    wait_for_label(h, item);
    h.get_by_label(item).click();
    h.run_steps(2);
}

fn expand_to_users(h: &mut Harness<'static, SqlrApp>) {
    h.get_by_label("Expand mongo-conn").click();
    wait_for_label(h, "Collapse app");
    wait_for_label(h, "Expand Collections");
    h.get_by_label("Expand Collections").click();
    wait_for_label(h, "users");
}

#[test]
fn mongo_tab_find_and_switch_views() {
    let dir = tempfile::tempdir().unwrap();
    let (mut h, driver) = app(dir.path());
    expand_to_users(&mut h);
    double_click(&mut h, "users");
    step_until(&mut h, "the document tab", |h| {
        h.state().tab_titles().iter().any(|t| t == "users (app)")
    });
    wait_for_label(&mut h, "2 documents");
    assert_eq!(
        driver.runs(),
        [(Some("app".to_string()), "db.users.find({})".to_string())],
        "the whole collection, a page at a time"
    );
    // Table is the default view; the tree shows the documents collapsed.
    h.get_by_label("Table");
    h.get_by_label("Tree").click();
    wait_for_label(&mut h, "Expand document 1");
    h.get_by_label("Expand document 1").click();
    wait_for_label(&mut h, "address");
    // The JSON view shows the selected document.
    h.get_by_label("JSON").click();
    step_until(&mut h, "the JSON", |h| {
        h.query_by_label_contains("\"Rome\"").is_some()
    });
    h.get_by_label("Messages").click();
    step_until(&mut h, "the outcome message", |h| {
        h.query_by_label_contains("2 documents").is_some()
    });
    // The view is remembered per tab.
    h.get_by_label("Result").click();
    step_until(&mut h, "the JSON again", |h| {
        h.query_by_label_contains("\"Rome\"").is_some()
    });
}

/// A blank tab beside a document connection runs its statements: one of SQL would find no
/// connection to choose.
#[test]
fn cmd_t_opens_a_tab_of_the_document_connection() {
    let dir = tempfile::tempdir().unwrap();
    let (mut h, driver) = app(dir.path());
    h.key_press_modifiers(Modifiers::COMMAND, egui::Key::T);
    h.run_steps(5);
    run_text(&mut h, "db.users.find({})");
    wait_for_label(&mut h, "2 documents");
    assert_eq!(driver.runs().len(), 1);

    // On the database of the tab in front.
    expand_to_users(&mut h);
    double_click(&mut h, "users");
    step_until(&mut h, "the data", |_| driver.runs().len() == 2);
    h.key_press_modifiers(Modifiers::COMMAND, egui::Key::T);
    h.run_steps(5);
    run_text(&mut h, "db.users.countDocuments({})");
    step_until(&mut h, "the count", |_| driver.runs().len() == 3);
    assert_eq!(driver.runs()[2].0.as_deref(), Some("app"));
}

/// Opens `users` with `text` in its editor in place of the statement it opened with, and
/// runs it.
fn run_text(h: &mut Harness<'static, SqlrApp>, text: &str) {
    h.key_press_modifiers(Modifiers::COMMAND, egui::Key::A);
    h.event(egui::Event::Text(text.into()));
    h.run_steps(3);
    h.key_press_modifiers(Modifiers::COMMAND, egui::Key::Enter);
    h.run_steps(3);
}

#[test]
fn a_failed_statement_says_where_and_goes_there() {
    let dir = tempfile::tempdir().unwrap();
    let error = DriverError::new(ErrorKind::Syntax, "unknown operator: $foo").with_position(14);
    let (mut h, driver) = app_with(
        dir.path(),
        FakeDocScript {
            run_error: Some(error),
            ..script()
        },
    );
    expand_to_users(&mut h);
    context_menu(&mut h, "app", None, "New query");
    step_until(&mut h, "the query tab", |h| {
        h.state().tab_titles().iter().any(|t| t == "Query (app)")
    });
    h.run_steps(5);
    run_text(&mut h, "// first\ndb.users.find({a: {$foo: 1}})");
    step_until(&mut h, "the run", |_| !driver.runs().is_empty());
    wait_for_label(&mut h, "Query failed");
    h.get_by_label("unknown operator: $foo");
    h.get_by_label("at line 2, column 15").click();
    h.run_steps(3);
    assert!(h.query_by_label("Ln 2, Col 15").is_some(), "{:?}", h.root());
    // Rows and errors have no views to choose.
    assert!(h.query_by_label("Tree").is_none());
}

#[test]
fn enter_on_a_row_edits_its_document_and_the_json_view_steps() {
    let dir = tempfile::tempdir().unwrap();
    let (mut h, _) = app(dir.path());
    expand_to_users(&mut h);
    double_click(&mut h, "users");
    wait_for_label(&mut h, "2 documents");
    double_click(&mut h, "bob");
    wait_for_label(&mut h, "Editing document 2");
    h.get_by_label("Cancel").click();
    wait_for_label(&mut h, "Document 2 of 2");
    h.get_by_label("Previous document").click();
    wait_for_label(&mut h, "Document 1 of 2");

    // A second edit never replaces one that was changed.
    h.get_by_label("Edit document").click();
    wait_for_label(&mut h, "Editing document 1");
    let pos = h.get_by_label("Editing document 1").rect().left_bottom() + egui::vec2(80.0, 40.0);
    h.event(egui::Event::PointerMoved(pos));
    for pressed in [true, false] {
        h.event(egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: Modifiers::NONE,
        });
    }
    h.run_steps(2);
    h.event(egui::Event::Text(" ".into()));
    h.run_steps(2);
    h.get_by_label("Table").click();
    h.run_steps(5);
    double_click(&mut h, "bob");
    wait_for_label(
        &mut h,
        "This document has unsaved changes: save or cancel them first",
    );
    h.get_by_label("Editing document 1");

    // The message was about the edit: it goes with it.
    h.get_by_label("Cancel").click();
    h.run_steps(5);
    assert!(h.query_by_label_contains("unsaved changes").is_none());
}

#[test]
fn a_collection_offers_only_the_transfers_it_supports() {
    let dir = tempfile::tempdir().unwrap();
    let (mut h, _) = app(dir.path());
    expand_to_users(&mut h);
    h.run_steps(100);
    h.get_by_label("users").click_secondary();
    h.run_steps(2);
    h.get_by_label("Import/Export ⏵").hover();
    h.run_steps(30);
    wait_for_label(&mut h, "Export data…");
    h.get_by_label("Import data…");
    assert!(h.query_by_label("Generate data…").is_none());
    assert!(h.query_by_label("Transfer data…").is_none());
}

#[test]
fn stop_in_the_toolbar_stops_a_document_statement() {
    let dir = tempfile::tempdir().unwrap();
    let (mut h, driver) = app_with(
        dir.path(),
        FakeDocScript {
            until_cancelled: true,
            ..script()
        },
    );
    expand_to_users(&mut h);
    double_click(&mut h, "users");
    step_until(&mut h, "the statement to run", |_| driver.runs().len() == 1);
    wait_for_label(&mut h, "Running…");
    // The toolbar's Stop, as in a SQL tab.
    h.get_by_label("Stop").click();
    wait_for_label(&mut h, "Cancelled before the first document");
}

#[test]
fn a_session_made_read_only_edits_nothing_and_asks_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let (mut h, driver) = app(dir.path());
    expand_to_users(&mut h);
    double_click(&mut h, "users");
    wait_for_label(&mut h, "Insert document");
    h.get_by_label("Read-only").click();
    // The documents already shown follow the session.
    wait_for_label(&mut h, "Read-only: The session is read-only");
    assert!(h.query_by_label("Insert document").is_none());
    // Into the editor, above the results.
    let pos = h.get_by_label("Result").rect().center() - egui::vec2(0.0, 60.0);
    h.event(egui::Event::PointerMoved(pos));
    for pressed in [true, false] {
        h.event(egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: Modifiers::NONE,
        });
    }
    h.run_steps(2);
    run_text(&mut h, "db.users.deleteMany({})");
    wait_for_label(&mut h, "Query failed");
    assert_eq!(
        driver.runs().len(),
        1,
        "the delete never reached the server"
    );
    // Documents read meanwhile can be edited as soon as the session can write again.
    run_text(&mut h, "db.users.find({})");
    wait_for_label(&mut h, "Read-only: The session is read-only");
    h.get_by_label("Read-only").click();
    wait_for_label(&mut h, "Insert document");
    assert!(
        h.query_by_label("Read-only: The session is read-only")
            .is_none()
    );
}

#[test]
fn create_and_drop_mongo_index() {
    let dir = tempfile::tempdir().unwrap();
    let (mut h, driver) = app(dir.path());
    expand_to_users(&mut h);
    context_menu(&mut h, "users", None, "New index");
    wait_for_label(&mut h, "New index on users");
    h.get_by_role_and_label(Role::TextInput, "Key 1").focus();
    h.run_steps(2);
    h.event(egui::Event::Text("email".into()));
    h.run_steps(2);
    h.get_by_label("Unique").click();
    h.run_steps(2);
    h.get_by_label("Create").click();
    step_until(&mut h, "the createIndex run", |_| !driver.runs().is_empty());
    assert_eq!(
        driver.runs(),
        [(
            Some("app".to_string()),
            "db.getCollection(\"users\").createIndex({\"email\": 1}, {\"unique\": true})"
                .to_string()
        )]
    );
    step_until(&mut h, "the dialog to close", |h| {
        h.query_by_label("New index on users").is_none()
    });

    wait_for_label(&mut h, "Expand users");
    h.get_by_label("Expand users").click();
    wait_for_label(&mut h, "email_1");
    context_menu(&mut h, "email_1", None, "Drop…");
    wait_for_label(&mut h, "Drop index email_1 of users?");
    h.get_by_label("Drop").click();
    step_until(&mut h, "the dropIndex run", |_| driver.runs().len() == 2);
    assert_eq!(
        driver.runs()[1],
        (
            Some("app".to_string()),
            "db.getCollection(\"users\").dropIndex(\"email_1\")".to_string()
        )
    );
}

#[test]
fn an_index_that_fails_brings_its_form_back() {
    let dir = tempfile::tempdir().unwrap();
    let (mut h, driver) = app_with(
        dir.path(),
        FakeDocScript {
            run_error: Some(DriverError::new(ErrorKind::Other, "duplicate values")),
            ..script()
        },
    );
    expand_to_users(&mut h);
    context_menu(&mut h, "users", None, "New index");
    wait_for_label(&mut h, "New index on users");
    h.run_steps(3);
    // The first field has the keyboard already.
    h.event(egui::Event::Text("email".into()));
    h.run_steps(2);
    h.get_by_label("Create").click();
    step_until(&mut h, "the createIndex run", |_| !driver.runs().is_empty());
    wait_for_label(&mut h, "duplicate values");
    h.get_by_label("New index on users");
    assert!(driver.runs()[0].1.contains("email"));
}

#[test]
fn a_collection_is_dropped_after_a_question() {
    let dir = tempfile::tempdir().unwrap();
    let (mut h, driver) = app(dir.path());
    expand_to_users(&mut h);
    context_menu(&mut h, "users", None, "Drop…");
    wait_for_label(&mut h, "Drop collection users and all its documents?");
    assert!(driver.runs().is_empty());
    h.get_by_label("Drop").click();
    step_until(&mut h, "the drop run", |_| driver.runs().len() == 1);
    assert_eq!(driver.runs()[0].1, "db.getCollection(\"users\").drop()");
}

fn open_users_json(h: &mut Harness<'static, SqlrApp>) {
    expand_to_users(h);
    double_click(h, "users");
    wait_for_label(h, "2 documents");
    h.get_by_label("JSON").click();
    step_until(h, "the JSON", |h| {
        h.query_by_label_contains("\"Rome\"").is_some()
    });
}

#[test]
fn save_from_the_json_view_then_delete() {
    let dir = tempfile::tempdir().unwrap();
    let (mut h, driver) = app(dir.path());
    open_users_json(&mut h);
    h.get_by_label("Edit document").click();
    wait_for_label(&mut h, "Editing document 1");
    let runs = driver.runs().len();
    h.get_by_label("Save").click();
    // Saved, the editor closes and the result is read again.
    step_until(&mut h, "the save", |h| {
        h.query_by_label("Editing document 1").is_none()
    });
    step_until(&mut h, "the re-read", |_| driver.runs().len() > runs);
    assert_eq!(driver.docs().len(), 2);
    wait_for_label(&mut h, "1 document saved");

    h.get_by_label("Tree").click();
    wait_for_label(&mut h, "Expand document 2");
    h.run_steps(50);
    h.get_by_label_contains("(2)").click_secondary();
    h.run_steps(3);
    wait_for_label(&mut h, "Delete document…");
    h.get_by_label("Delete document…").click();
    wait_for_label(&mut h, "Delete 1 document of users?");
    // Let the modal settle where it is shown before clicking in it.
    h.run_steps(5);
    h.get_by_label("Delete").click();
    step_until(&mut h, "the delete", |_| driver.docs().len() == 1);
}

#[test]
fn a_save_keeps_the_place_past_the_first_page() {
    let dir = tempfile::tempdir().unwrap();
    let docs = (1..=700)
        .map(|n| {
            DocValue::Document(vec![
                ("_id".into(), DocValue::Int32(n)),
                ("name".into(), DocValue::String(format!("n{n}"))),
            ])
        })
        .collect();
    let (mut h, driver) = app_with(dir.path(), FakeDocScript { docs, ..script() });
    expand_to_users(&mut h);
    double_click(&mut h, "users");
    wait_for_label(&mut h, "200 documents");
    h.get_by_label("Fetch more").click();
    wait_for_label(&mut h, "400 documents");
    h.get_by_label("JSON").click();
    wait_for_label(&mut h, "Document 1 of 400");
    h.get_by_label("Next document").click();
    wait_for_label(&mut h, "Document 2 of 400");
    h.get_by_label("Edit document").click();
    wait_for_label(&mut h, "Editing document 2");
    let runs = driver.runs().len();
    h.get_by_label("Save").click();
    step_until(&mut h, "the re-read", |_| driver.runs().len() > runs);
    wait_for_label(&mut h, "Document 2 of 400");
}

#[test]
fn cmd_s_saves_the_json_edit_and_f5_reads_again() {
    let dir = tempfile::tempdir().unwrap();
    let (mut h, driver) = app(dir.path());
    open_users_json(&mut h);
    h.get_by_label("Edit document").click();
    wait_for_label(&mut h, "Editing document 1");
    let runs = driver.runs().len();
    // While the JSON view edits, Refresh leaves the tab alone.
    h.key_press(egui::Key::F5);
    h.run_steps(10);
    assert_eq!(driver.runs().len(), runs);
    h.key_press_modifiers(egui::Modifiers::COMMAND, egui::Key::S);
    step_until(&mut h, "the save", |h| {
        h.query_by_label("Editing document 1").is_none()
    });
    step_until(&mut h, "the re-read", |_| driver.runs().len() > runs);
    let runs = driver.runs().len();
    h.run_steps(5);
    h.key_press(egui::Key::F5);
    step_until(&mut h, "the refresh", |_| driver.runs().len() > runs);
}

#[test]
fn a_failed_save_keeps_the_text_and_says_why() {
    let dir = tempfile::tempdir().unwrap();
    let (mut h, driver) = app(dir.path());
    open_users_json(&mut h);
    h.get_by_label("Edit document").click();
    wait_for_label(&mut h, "Editing document 1");
    // Someone else deletes the documents meanwhile.
    driver.set_docs(Vec::new());
    let runs = driver.runs().len();
    h.get_by_label("Save").click();
    step_until(&mut h, "the failure", |h| {
        h.query_by_label_contains("no longer exists").is_some()
    });
    h.run_steps(20);
    h.get_by_label("Editing document 1");
    h.get_by_label_contains("no longer exists");
    assert_eq!(
        driver.runs().len(),
        runs,
        "a failed save reads nothing again"
    );
}

#[test]
fn palette_opens_collections_and_creates_indexes() {
    let dir = tempfile::tempdir().unwrap();
    let (mut h, driver) = app(dir.path());
    expand_to_users(&mut h);
    // ⌘P lists the collections the explorer knows.
    h.key_press_modifiers(Modifiers::COMMAND, egui::Key::P);
    h.run_steps(2);
    wait_for_label(&mut h, "app.users");
    h.event(egui::Event::Text("users".into()));
    h.run_steps(2);
    h.key_press(egui::Key::Enter);
    step_until(&mut h, "the document tab", |h| {
        h.state().tab_titles().iter().any(|t| t == "users (app)")
    });
    step_until(&mut h, "the find", |_| !driver.runs().is_empty());
    // ⌘⇧P offers "New index" on the collection selected in the explorer.
    h.get_by_label("users").click();
    h.run_steps(2);
    h.key_press_modifiers(Modifiers::COMMAND | Modifiers::SHIFT, egui::Key::P);
    h.run_steps(2);
    h.event(egui::Event::Text("new index".into()));
    h.run_steps(2);
    h.key_press(egui::Key::Enter);
    wait_for_label(&mut h, "New index on users");
}

use crate::visual;

#[test]
#[ignore = "visual audit; needs a GPU adapter"]
fn documents_visual_audit() {
    for light in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let (mut h, _) = app(dir.path());
        visual::set_theme(&mut h, light);
        expand_to_users(&mut h);
        double_click(&mut h, "users");
        wait_for_label(&mut h, "2 documents");
        visual::capture(&mut h, "documents-table", light);
        h.get_by_label("Tree").click();
        wait_for_label(&mut h, "Expand document 1");
        h.get_by_label("Expand document 1").click();
        h.run_steps(3);
        visual::capture(&mut h, "documents-tree", light);
        h.get_by_label("JSON").click();
        h.run_steps(5);
        visual::capture(&mut h, "documents-json", light);
        context_menu(&mut h, "users", None, "New index");
        wait_for_label(&mut h, "New index on users");
        visual::capture(&mut h, "documents-new-index", light);
    }
}

#[test]
fn document_results_have_one_inspector_and_respect_the_value_panel_toggle() {
    let dir = tempfile::tempdir().unwrap();
    let (mut h, _) = app(dir.path());
    expand_to_users(&mut h);
    double_click(&mut h, "users");
    wait_for_label(&mut h, "2 documents");
    h.run_steps(5);
    let inspectors = || egui_kittest::kittest::By::new().label("No cell selected");
    assert_eq!(
        h.query_all(inspectors()).count(),
        0,
        "The inspector starts closed"
    );
    h.get_by_label("Toggle value panel").click();
    h.run_steps(5);
    assert_eq!(
        h.query_all(inspectors()).count(),
        1,
        "Document results need one inspector"
    );
    h.get_by_label("View").click();
    h.run_steps(3);
    h.get_by_label("Value panel").click();
    h.key_press(egui::Key::Escape);
    h.run_steps(5);
    assert_eq!(
        h.query_all(inspectors()).count(),
        0,
        "Value panel toggle must hide the document inspector"
    );
}

/// An aggregation or a command's reply is read as JSON; a choice of the user holds.
#[test]
fn a_nested_reply_opens_as_json() {
    let dir = tempfile::tempdir().unwrap();
    let reply = DocValue::Document(vec![(
        "aggregations".into(),
        DocValue::Document(vec![("n".into(), DocValue::Int32(7))]),
    )]);
    let (mut h, _) = app_with(
        dir.path(),
        FakeDocScript {
            value: Some(reply),
            ..script()
        },
    );
    expand_to_users(&mut h);
    double_click(&mut h, "users");
    wait_for_label(&mut h, "Document 1 of 1");
    h.get_by_label("Table").click();
    wait_for_label(&mut h, "aggregations");
    assert!(h.query_by_label("Document 1 of 1").is_none());
}
