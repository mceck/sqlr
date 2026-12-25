use std::sync::Arc;
use std::time::{Duration, Instant};

use egui::accesskit::Role;
use egui::{Key, Modifiers};
use egui_kittest::Harness;
use egui_kittest::kittest::{By, NodeT, Queryable};
use sqlr_app::{AppDeps, SqlrApp};
use sqlr_core::{
    CatalogColumn, CatalogRelation, ConnectionConfig, ConnectionProfile, DriverError, ErrorKind,
    HistoryEntry, HistoryOutcome, Node, NodeKind, NodePath, RecentObject, RelationKind,
    SchemaCatalog, Secrets,
};
use sqlr_engine::{DriverRegistry, Engine, ReleaseSource};
use sqlr_store::{ConnectionRepo, Db, MemorySecretStore, Settings};
use sqlr_testkit::{FakeDriver, FakeScript};
use sqlr_ui::theme::ThemePref;

const TIMEOUT: Duration = Duration::from_secs(5);

fn node(parent: &NodePath, name: &str, kind: NodeKind, has_children: bool) -> Node {
    Node {
        path: parent.child(name),
        name: name.into(),
        kind,
        has_children,
        detail: None,
    }
}

fn catalog() -> Vec<SchemaCatalog> {
    let column = |name: &str| CatalogColumn {
        name: name.into(),
        type_name: "int4".into(),
    };
    vec![SchemaCatalog {
        routines: Vec::new(),
        schema: "s".into(),
        relations: vec![CatalogRelation {
            name: "orders".into(),
            kind: RelationKind::Table,
            columns: vec![column("id"), column("total")],
        }],
    }]
}

fn deps_with(dir: &std::path::Path, script: FakeScript) -> (AppDeps, Arc<FakeDriver>) {
    deps_with_db(dir, script, None)
}

/// [`deps_with`], with the engine's library backed by `db` when given.
fn deps_with_db(
    dir: &std::path::Path,
    script: FakeScript,
    db: Option<Arc<Db>>,
) -> (AppDeps, Arc<FakeDriver>) {
    let root = NodePath::root();
    let s = node(&root, "s", NodeKind::Schema, true);
    let tables = node(&s.path, "tables", NodeKind::Folder, true);
    let orders = node(&tables.path, "orders", NodeKind::Table, true);
    let mut tree = vec![s, tables, orders];
    tree.extend(script.tree.iter().cloned());
    let driver = FakeDriver::new(FakeScript {
        rows: 1200,
        tree,
        catalog: if script.catalog.is_empty() {
            catalog()
        } else {
            script.catalog.clone()
        },
        default_schemas: vec!["s".into()],
        ..script
    });
    let mut drivers = DriverRegistry::default();
    drivers.register(driver.clone());
    let repaint: Arc<dyn Fn() + Send + Sync> = Arc::new(|| {});
    let engine = match db {
        Some(db) => Engine::with_db(drivers, repaint, db),
        None => Engine::new(drivers, repaint),
    };
    // The repo writes and the engine reads the same in-memory keychain, so a test can seed
    // stored secrets without touching the OS keychain.
    let secrets = Arc::new(MemorySecretStore::default());
    engine.set_secret_store(secrets.clone());

    let repo = ConnectionRepo::open(dir, Box::new(secrets)).unwrap();
    let cfg = ConnectionConfig {
        id: "c1".into(),
        name: "fake-conn".into(),
        driver: "fake".into(),
        group: None,
        color: None,
        values: [("host".to_string(), "fake-host".to_string())].into(),
        profile: None,
        save_secrets: true,
        agent_access: Default::default(),
    };
    repo.save(&cfg, &Secrets::default()).unwrap();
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
    (deps, driver)
}

fn harness_with_driver(dir: &tempfile::TempDir) -> (Harness<'static, SqlrApp>, Arc<FakeDriver>) {
    harness_with_script(dir, FakeScript::default())
}

fn harness_with_script(
    dir: &tempfile::TempDir,
    script: FakeScript,
) -> (Harness<'static, SqlrApp>, Arc<FakeDriver>) {
    let (deps, driver) = deps_with(dir.path(), script);
    let app = SqlrApp::new(deps, &egui::Context::default());
    let mut h = Harness::builder()
        .with_size((1400.0, 900.0))
        .with_step_dt(0.01)
        .build_ui_state(|ui, app: &mut SqlrApp| app.ui(ui), app);
    // Editor scenarios explicitly open their initial query; startup shows the homepage.
    h.run_steps(2);
    h.key_press_modifiers(egui::Modifiers::COMMAND, egui::Key::T);
    h.run_steps(2);
    (h, driver)
}

fn harness(dir: &tempfile::TempDir) -> Harness<'static, SqlrApp> {
    harness_with_driver(dir).0
}

/// A harness whose saved connection uses the connection profile `profile`.
fn harness_with_profile(
    dir: &tempfile::TempDir,
    profile: &str,
) -> (Harness<'static, SqlrApp>, Arc<FakeDriver>) {
    let (deps, driver) = deps_with(dir.path(), FakeScript::default());
    let mut cfg = deps.repo.list().unwrap().remove(0);
    cfg.profile = Some(profile.into());
    deps.repo.save(&cfg, &Secrets::default()).unwrap();
    let app = SqlrApp::new(deps, &egui::Context::default());
    let mut h = Harness::builder()
        .with_size((1400.0, 900.0))
        .with_step_dt(0.01)
        .build_ui_state(|ui, app: &mut SqlrApp| app.ui(ui), app);
    // Editor scenarios explicitly open their initial query; startup shows the homepage.
    h.run_steps(2);
    h.key_press_modifiers(egui::Modifiers::COMMAND, egui::Key::T);
    h.run_steps(2);
    (h, driver)
}

/// Steps the harness (the engine works on its own thread) until `done` holds.
fn step_until(
    h: &mut Harness<'static, SqlrApp>,
    what: &str,
    done: impl Fn(&Harness<'static, SqlrApp>) -> bool,
) {
    step_until_within(h, TIMEOUT, what, done);
}

fn step_until_within(
    h: &mut Harness<'static, SqlrApp>,
    timeout: Duration,
    what: &str,
    done: impl Fn(&Harness<'static, SqlrApp>) -> bool,
) {
    let deadline = Instant::now() + timeout;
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
    // An earlier click less than 0.6 s (virtual) ago would turn this into a triple click.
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
                modifiers: egui::Modifiers::NONE,
            });
        }
        h.step();
    }
}

/// The explorer row of `label`: the leftmost node of that name (the toolbar's chip and the
/// breadcrumb name the tab's connection too).
fn explorer_row<'a>(h: &'a Harness<'static, SqlrApp>, label: &'a str) -> egui_kittest::Node<'a> {
    h.get_all_by_label(label)
        .min_by(|a, b| a.rect().left().total_cmp(&b.rect().left()))
        .unwrap()
}

/// Drags `from`'s row onto `to` and releases there.
fn drag_onto(h: &mut Harness<'static, SqlrApp>, from: &str, to: &str) {
    h.run_steps(100);
    let start = explorer_row(h, from).rect().center();
    let end = explorer_row(h, to).rect().center();
    h.event(egui::Event::PointerMoved(start));
    h.step();
    h.event(egui::Event::PointerButton {
        pos: start,
        button: egui::PointerButton::Primary,
        pressed: true,
        modifiers: egui::Modifiers::NONE,
    });
    h.step();
    for i in 1..=12 {
        let t = i as f32 / 12.0;
        let pos = egui::pos2(
            start.x + (end.x - start.x) * t,
            start.y + (end.y - start.y) * t,
        );
        h.event(egui::Event::PointerMoved(pos));
        h.step();
    }
    h.event(egui::Event::PointerButton {
        pos: end,
        button: egui::PointerButton::Primary,
        pressed: false,
        modifiers: egui::Modifiers::NONE,
    });
    h.step();
}

fn expand_to_orders(h: &mut Harness<'static, SqlrApp>) {
    h.get_by_label("Expand fake-conn").click();
    // The only schema opens with its connection; one of several waits for its click.
    step_until(h, "the schema", |h| {
        h.query_by_label("Collapse s").is_some() || h.query_by_label("Expand s").is_some()
    });
    if h.query_by_label("Expand s").is_some() {
        h.get_by_label("Expand s").click();
    }
    wait_for_label(h, "Expand tables");
    h.get_by_label("Expand tables").click();
    wait_for_label(h, "orders");
}

/// Opens `label`'s context menu and clicks its `item`.
fn context_menu(h: &mut Harness<'static, SqlrApp>, label: &str, item: &str) {
    h.run_steps(100);
    // The explorer row: the leftmost node of that name (the toolbar chip and the editor's
    // breadcrumb name the tab's connection too).
    h.get_all_by_label(label)
        .min_by(|a, b| a.rect().left().total_cmp(&b.rect().left()))
        .unwrap_or_else(|| panic!("no node labeled {label}"))
        .click_secondary();
    step_until(h, item, |h| h.query_all_by_label(item).next().is_some());
    h.run_steps(3);
    // The last one: the menu bar has an "Edit" too.
    h.get_all_by_label(item).last().unwrap().click();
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

fn open_orders(h: &mut Harness<'static, SqlrApp>) {
    expand_to_orders(h);
    double_click(h, "orders");
    step_until(h, "the first page", |h| {
        h.query_by_label_contains("200 rows (more available)")
            .is_some()
    });
}

#[test]
fn shows_saved_connection() {
    let dir = tempfile::tempdir().unwrap();
    let h = harness(&dir);
    explorer_row(&h, "fake-conn");
}

#[test]
fn database_menu_offers_native_dump_and_restore() {
    let dir = tempfile::tempdir().unwrap();
    let database = node(&NodePath::root(), "app", NodeKind::Database, true);
    let (mut h, _) = harness_with_script(
        &dir,
        FakeScript {
            tree: vec![database],
            dump: true,
            ..Default::default()
        },
    );
    h.get_by_label("Expand fake-conn").click();
    wait_for_label(&mut h, "app");
    h.get_by_label("app").click_secondary();
    wait_for_label(&mut h, "Dump database…");
    wait_for_label(&mut h, "Restore database…");
}

#[test]
fn explorer_copies_names_and_connection_urls() {
    let dir = tempfile::tempdir().unwrap();
    let mut h = harness(&dir);
    expand_to_orders(&mut h);
    context_menu(&mut h, "orders", "Copy name");
    wait_for_label(&mut h, "Copied orders");
    context_menu(&mut h, "fake-conn", "Copy connection URL");
    wait_for_label(&mut h, "fake-conn has no connection URL");
    context_menu(&mut h, "fake-conn", "New query tab");
    h.run_steps(5);
    assert!(!h.state().tab_titles().is_empty());
}

#[test]
fn connection_menu_duplicates_it_with_its_stored_secrets() {
    let dir = tempfile::tempdir().unwrap();
    let script = FakeScript {
        password: Some("hunter2".into()),
        ..FakeScript::default()
    };
    let (deps, _) = deps_with(dir.path(), script);
    let cfg = deps.repo.list().unwrap().remove(0);
    let secrets = Secrets([("password".to_string(), "hunter2".to_string())].into());
    deps.repo.save(&cfg, &secrets).unwrap();
    let app = SqlrApp::new(deps, &egui::Context::default());
    let mut h = Harness::builder()
        .with_size((1400.0, 900.0))
        .with_step_dt(0.01)
        .build_ui_state(|ui, app: &mut SqlrApp| app.ui(ui), app);
    // Editor scenarios explicitly open their initial query; startup shows the homepage.
    h.run_steps(2);
    h.key_press_modifiers(egui::Modifiers::COMMAND, egui::Key::T);
    h.run_steps(2);

    // The store thread saves the copy.
    context_menu(&mut h, "fake-conn", "Duplicate");
    wait_for_label(&mut h, "fake-conn copy");
    // A second duplicate takes the next free name.
    context_menu(&mut h, "fake-conn", "Duplicate");
    wait_for_label(&mut h, "fake-conn copy 2");

    // The copy kept the stored password: it connects without asking for one.
    h.get_by_label("Expand fake-conn copy").click();
    wait_for_label(&mut h, "connected");
    assert_eq!(h.get_all_by_label("connected").count(), 1);
}

#[test]
fn open_table_runs_query_and_shows_rows() {
    let dir = tempfile::tempdir().unwrap();
    let (mut h, driver) = harness_with_driver(&dir);
    open_orders(&mut h);
    // Paging bounds what is fetched, so the generated SQL has no LIMIT.
    assert_eq!(driver.executed(), vec!["SELECT * FROM orders".to_string()]);
}

#[test]
fn fetch_all_completes() {
    let dir = tempfile::tempdir().unwrap();
    let mut h = harness(&dir);
    open_orders(&mut h);
    h.get_by_label("Load all rows").click();
    step_until(&mut h, "all rows", |h| {
        h.query_by_label_contains("1200 rows").is_some()
            && h.query_by_label_contains("more available").is_none()
    });
}

#[test]
fn new_connection_dialog_validates() {
    let dir = tempfile::tempdir().unwrap();
    let mut h = harness(&dir);
    assert!(h.query_by_label("Save").is_none());
    h.get_by_label("File").click();
    h.run_steps(2);
    h.get_by_label("New connection…").click();
    h.run_steps(2);
    // The defaults are enough, the name included; an emptied required field is not.
    assert!(!h.get_by_label("Save").accesskit_node().is_disabled());
    h.get(text_field("fake-host")).click();
    h.run_steps(2);
    press(&mut h, Modifiers::COMMAND, Key::A);
    press(&mut h, Modifiers::NONE, Key::Backspace);
    let save = h.get_by_label("Save");
    assert!(save.accesskit_node().is_disabled());
    // The footer says why Save is disabled, beside the button.
    let save = save.rect();
    assert!(
        h.get_all_by_label("Host is required").any(|n| {
            n.rect().right() <= save.left() && (n.rect().center().y - save.center().y).abs() < 4.0
        }),
        "Save does not say why it is disabled"
    );
}

/// Opens the new-connection dialog and names the connection.
fn start_new_connection(h: &mut Harness<'static, SqlrApp>, name: &str) {
    h.get_by_label("New connection").click();
    h.run_steps(3);
    // The empty field on the row of the "Name" caption.
    let caption = h.get_by_label("Name").rect().center().y;
    h.get_all_by_role(Role::TextInput)
        .find(|n| (n.rect().center().y - caption).abs() < 4.0)
        .expect("the Name field")
        .click();
    h.run_steps(2);
    type_text(h, name);
}

#[test]
fn a_saved_new_connection_is_selected_in_the_explorer() {
    let dir = tempfile::tempdir().unwrap();
    let (mut h, driver) = harness_with_driver(&dir);
    start_new_connection(&mut h, "second");
    h.get_by_label("Save").click();
    wait_for_label(&mut h, "Expand second");
    h.run_steps(2);
    assert!(h.query_by_label("Save and connect").is_none());
    let (selected, path) = h.state().explorer_selection_for_tests().unwrap();
    assert_ne!(selected, "c1");
    assert!(path.is_empty());
    assert!(driver.connects().is_empty(), "Save does not connect");
}

#[test]
fn save_and_connect_opens_the_new_connection() {
    let dir = tempfile::tempdir().unwrap();
    let (mut h, driver) = harness_with_driver(&dir);
    start_new_connection(&mut h, "second");
    h.get_by_label("Save and connect").click();
    wait_for_label(&mut h, "Collapse second");
    wait_for_label(&mut h, "connected");
    assert_eq!(driver.connects().len(), 1);
}

/// A long error is told in full under the form; it used to push the dialog off the window.
#[test]
fn a_failed_test_is_told_inside_the_dialog() {
    let dir = tempfile::tempdir().unwrap();
    let long = "the server refused the certificate it was asked for ".repeat(20);
    let (mut h, _) = harness_with_script(
        &dir,
        FakeScript {
            connect_error: Some(
                DriverError::new(ErrorKind::Connection, long.trim()).with_hint("Turn on trust"),
            ),
            ..Default::default()
        },
    );
    start_new_connection(&mut h, "second");
    h.get_by_label("Test connection").click();
    wait_for_label(&mut h, "Could not connect");
    h.run_steps(3);
    let window = h.ctx.content_rect();
    let told = h.get_by_label_contains("Turn on trust").rect();
    assert!(told.width() < 700.0, "{told:?}");
    for button in ["Test connection", "Save", "Save and connect"] {
        let rect = h.get_by_label(button).rect();
        assert!(
            window.contains_rect(rect),
            "{button} is out of sight: {rect:?}"
        );
    }
}

/// The step after a failed connection is to correct it and try again.
#[test]
fn saving_a_connection_that_failed_tries_it_again() {
    let dir = tempfile::tempdir().unwrap();
    let (mut h, driver) = harness_with_script(
        &dir,
        FakeScript {
            connect_error: Some(DriverError::new(ErrorKind::Connection, "refused")),
            ..Default::default()
        },
    );
    h.get_by_label("Expand fake-conn").click();
    wait_for_label(&mut h, "Refused");
    let before = driver.connects().len();
    h.get_all_by_label("Edit").last().unwrap().click();
    wait_for_label(&mut h, "Save and connect");
    h.get_by_label("Save and connect").click();
    step_until(&mut h, "another connect", |_| {
        driver.connects().len() > before
    });
}

#[test]
fn closing_the_connection_dialog_asks_before_dropping_what_was_typed() {
    let dir = tempfile::tempdir().unwrap();
    let mut h = harness(&dir);
    // Nothing typed: it just closes.
    h.get_by_label("New connection").click();
    h.run_steps(3);
    h.get_by_label("Cancel").click();
    h.run_steps(3);
    assert!(h.query_by_label("Save and connect").is_none());

    start_new_connection(&mut h, "second");
    h.get_all_by_label("Cancel").last().unwrap().click();
    h.run_steps(3);
    h.get_by_label("Keep editing").click();
    h.run_steps(3);
    assert!(h.query_by_label("Keep editing").is_none());
    h.get(text_field("second"));
    h.get_by_label("Cancel").click();
    h.run_steps(3);
    h.get_by_label("Discard").click();
    h.run_steps(3);
    assert!(h.query_by_label("Save and connect").is_none());
}

#[test]
fn refresh_reloads_expanded_descendants() {
    let dir = tempfile::tempdir().unwrap();
    let mut h = harness(&dir);
    expand_to_orders(&mut h);
    h.run_steps(100);
    h.get_by_label("s").click();
    h.run_steps(2);
    h.get_by_label("Refresh selected").click();
    // The click lands while the tree draws; the next frame shows the dropped subtree.
    h.step();
    h.step();
    assert!(
        h.query_by_label("orders").is_none(),
        "the refresh dropped s's subtree"
    );
    wait_for_label(&mut h, "Collapse tables");
    wait_for_label(&mut h, "orders");
}

#[test]
fn reconnect_reloads_expanded_nodes() {
    let dir = tempfile::tempdir().unwrap();
    let (mut h, driver) = harness_with_driver(&dir);
    expand_to_orders(&mut h);
    let before = driver.connects().len();
    explorer_row(&h, "fake-conn").hover();
    h.run_steps(2);
    h.get_by_label("Reconnect").click();
    step_until(&mut h, "the reconnecting session", |_| {
        driver.connects().len() > before
    });
    wait_for_label(&mut h, "orders");
    h.get_by_label("connected");
}

#[test]
fn disconnecting_collapses_the_connection() {
    let dir = tempfile::tempdir().unwrap();
    let mut h = harness(&dir);
    expand_to_orders(&mut h);
    context_menu(&mut h, "fake-conn", "Disconnect");
    wait_for_label(&mut h, "disconnected");
    // The disconnection collapses the tree, so one click reconnects and expands it.
    h.get_by_label("Expand fake-conn").click();
    wait_for_label(&mut h, "s");
    h.get_by_label("connected");
}

/// Clicks into the active editor and moves the caret to the end of its text.
fn focus_editor_end(h: &mut Harness<'static, SqlrApp>) {
    h.run_steps(100);
    h.get_by_label("SQL editor").click();
    h.run_steps(2);
    h.key_press_modifiers(Modifiers::COMMAND, Key::ArrowDown);
    h.run_steps(2);
}

fn type_text(h: &mut Harness<'static, SqlrApp>, text: &str) {
    h.event(egui::Event::Text(text.into()));
    h.run_steps(2);
}

fn press(h: &mut Harness<'static, SqlrApp>, modifiers: Modifiers, key: Key) {
    h.key_press_modifiers(modifiers, key);
    h.run_steps(2);
}

/// Replaces the active editor's text.
fn replace_text(h: &mut Harness<'static, SqlrApp>, text: &str) {
    focus_editor_end(h);
    press(h, Modifiers::COMMAND, Key::A);
    type_text(h, text);
}

/// What is typed goes to the tab that the commands act on, also when the tab that had the
/// keyboard stays in sight in another group.
#[test]
fn the_keyboard_follows_the_active_tab_across_groups_and_restarts() {
    let dir = tempfile::tempdir().unwrap();
    let (mut h, _driver) = harness_with_driver(&dir);
    replace_text(&mut h, "one");
    press(&mut h, Modifiers::COMMAND, Key::T);
    type_text(&mut h, "two");
    h.get_by_label("Tab: Query 2").click_secondary();
    wait_for_label(&mut h, "Split right");
    h.get_by_label("Split right").click();
    h.run_steps(5);

    // Both editors are drawn: the keyboard must leave the one it was in.
    let typed_into_the_active_tab = |h: &mut Harness<'static, SqlrApp>, text: &str| {
        type_text(h, text);
        let (_, title, active, _) = h.state_mut().active_tab_for_tests().unwrap();
        assert!(
            active.contains(text),
            "{title} is active and holds {active:?}"
        );
        title
    };
    let first = typed_into_the_active_tab(&mut h, "a1");
    press(&mut h, Modifiers::CTRL, Key::Tab);
    let second = typed_into_the_active_tab(&mut h, "b2");
    assert_ne!(first, second);
    press(&mut h, Modifiers::CTRL, Key::Tab);
    assert_eq!(typed_into_the_active_tab(&mut h, "c3"), first);

    // The other group's tab is the last one restored, and is not the active one.
    for _ in 0..2 {
        press(&mut h, Modifiers::CTRL, Key::Tab);
        let active = typed_into_the_active_tab(&mut h, "d4");
        h.run_steps(300);
        assert!(close_window(&mut h));
        drop(h);
        h = start_again(dir.path()).0;
        assert_eq!(typed_into_the_active_tab(&mut h, "e5"), active);
    }

    // A click on a tab, and closing one, leave the keyboard with the tab in front.
    press(&mut h, Modifiers::COMMAND, Key::T);
    typed_into_the_active_tab(&mut h, "f6");
    for title in ["Query 1", "Query 2"] {
        h.get_by_label(&format!("Tab: {title}")).click();
        h.run_steps(3);
        assert_eq!(typed_into_the_active_tab(&mut h, "g7"), title);
    }
    press(&mut h, Modifiers::COMMAND, Key::T);
    press(&mut h, Modifiers::COMMAND, Key::W);
    h.run_steps(3);
    typed_into_the_active_tab(&mut h, "h8");
}

/// The explorer, the editor and the result, without the mouse.
#[test]
fn f6_goes_from_pane_to_pane() {
    let dir = tempfile::tempdir().unwrap();
    let (mut h, driver) = harness_with_driver(&dir);
    open_orders(&mut h);
    replace_text(&mut h, "select 1");
    let copied = |h: &mut Harness<'static, SqlrApp>| {
        h.event(egui::Event::Copy);
        let mut text = None;
        // Encoded on a worker.
        for _ in 0..500 {
            if text.is_some() {
                break;
            }
            std::thread::sleep(Duration::from_millis(2));
            h.step();
            for command in &h.output().platform_output.commands {
                if let egui::OutputCommand::CopyText(t) = command {
                    text = Some(t.clone());
                }
            }
        }
        text
    };
    press(&mut h, Modifiers::NONE, Key::F6);
    assert_eq!(copied(&mut h).as_deref(), Some("0"), "the first cell");
    press(&mut h, Modifiers::NONE, Key::ArrowDown);
    assert_eq!(copied(&mut h).as_deref(), Some("1"));
    press(&mut h, Modifiers::NONE, Key::F6);
    // On the row of the table: its folder, then closed.
    press(&mut h, Modifiers::NONE, Key::ArrowLeft);
    press(&mut h, Modifiers::NONE, Key::ArrowLeft);
    wait_for_label(&mut h, "Expand tables");
    press(&mut h, Modifiers::NONE, Key::F6);
    type_text(&mut h, "0");
    press(&mut h, Modifiers::SHIFT, Key::F6);
    press(&mut h, Modifiers::NONE, Key::ArrowRight);
    wait_for_label(&mut h, "Collapse tables");
    press(&mut h, Modifiers::NONE, Key::F6);
    press(&mut h, Modifiers::COMMAND, Key::Enter);
    step_until(&mut h, "the statement to run", |_| {
        driver.executed().len() == 2
    });
    let sql = driver.executed().last().cloned().unwrap();
    assert!(sql == "select 10" || sql == "0select 1", "{sql}");
}

#[test]
fn run_statement_under_caret() {
    let dir = tempfile::tempdir().unwrap();
    let (mut h, driver) = harness_with_driver(&dir);
    open_orders(&mut h);
    replace_text(&mut h, "select 1;\nselect 2;");
    press(&mut h, Modifiers::COMMAND, Key::Enter);
    step_until(&mut h, "the statement to run", |_| {
        driver.executed().len() == 2
    });
    assert_eq!(
        driver.executed().last().map(String::as_str),
        Some("select 2")
    );
}

#[test]
fn shift_cmd_enter_runs_script() {
    let dir = tempfile::tempdir().unwrap();
    let (mut h, driver) = harness_with_driver(&dir);
    open_orders(&mut h);
    let before = driver.executed().len();
    replace_text(&mut h, "select 1; select 2;");
    press(&mut h, Modifiers::COMMAND | Modifiers::SHIFT, Key::Enter);
    step_until(&mut h, "the script to finish", |h| {
        h.query_by_label("Result 2").is_some()
    });
    h.run_steps(20);
    let executed = driver.executed();
    assert_eq!(executed.len(), before + 2, "{executed:?}");
    assert_eq!(executed[before..], ["select 1", "select 2"]);
    h.get_by_label("Result 1");
    h.get_by_label("Output");
}

/// Runs the editor's text and waits for the dialog that asks for its parameters.
fn run_with_parameters(h: &mut Harness<'static, SqlrApp>, text: &str, title: &str) {
    replace_text(h, text);
    press(h, Modifiers::COMMAND, Key::Enter);
    wait_for_label(h, &format!("{title} dialog"));
    h.run_steps(3);
}

#[test]
fn a_parameter_is_asked_for_and_remembered() {
    let dir = tempfile::tempdir().unwrap();
    let (mut h, driver) = harness_with_driver(&dir);
    open_orders(&mut h);
    let ran = |h: &mut Harness<'static, SqlrApp>, n: usize| {
        step_until(h, "the statement to run", |_| driver.executed().len() == n);
        driver.executed().last().cloned().unwrap()
    };
    run_with_parameters(
        &mut h,
        "select * from t where a = :who and b > :n and c = :WHO",
        "Parameter values",
    );
    assert_eq!(driver.executed().len(), 1, "nothing ran yet");
    // The first value has the keyboard, Tab goes to the next one, Enter runs.
    type_text(&mut h, "O'Hara");
    press(&mut h, Modifiers::NONE, Key::Tab);
    type_text(&mut h, "10");
    press(&mut h, Modifiers::NONE, Key::Enter);
    assert_eq!(
        ran(&mut h, 2),
        "select * from t where a = 'O''Hara' and b > 10 and c = 'O''Hara'"
    );
    assert!(h.query_by_label("Parameter values dialog").is_none());

    // The value is there again, selected; Escape runs nothing.
    run_with_parameters(&mut h, "select :n", "Parameter value");
    press(&mut h, Modifiers::NONE, Key::Escape);
    h.run_steps(10);
    assert!(h.query_by_label("Parameter value dialog").is_none());
    assert_eq!(driver.executed().len(), 2);
    run_with_parameters(&mut h, "select :n", "Parameter value");
    press(&mut h, Modifiers::NONE, Key::Enter);
    assert_eq!(ran(&mut h, 3), "select 10");

    // NULL from the keyboard-free way, and the statement as it is.
    run_with_parameters(&mut h, "select :n", "Parameter value");
    h.get_by_label("Kind of :n").click();
    h.run_steps(5);
    h.get_by_label("NULL").click();
    h.run_steps(5);
    // The toolbar has a Run too.
    h.get_all_by_label("Run").last().unwrap().click();
    assert_eq!(ran(&mut h, 4), "select NULL");
    run_with_parameters(&mut h, "select :n", "Parameter value");
    h.get_by_label("Run as written").click();
    assert_eq!(ran(&mut h, 5), "select :n");
}

#[test]
fn a_script_asks_once_for_all_its_parameters() {
    let dir = tempfile::tempdir().unwrap();
    let (mut h, driver) = harness_with_driver(&dir);
    open_orders(&mut h);
    let before = driver.executed().len();
    replace_text(&mut h, "select :a; select 2; select :b, :a;");
    press(&mut h, Modifiers::COMMAND | Modifiers::SHIFT, Key::Enter);
    wait_for_label(&mut h, "Parameter values dialog");
    h.run_steps(3);
    type_text(&mut h, "1");
    press(&mut h, Modifiers::NONE, Key::Tab);
    type_text(&mut h, "x");
    press(&mut h, Modifiers::NONE, Key::Enter);
    step_until(&mut h, "the script to finish", |h| {
        h.query_by_label("Result 3").is_some()
    });
    assert_eq!(
        driver.executed()[before..],
        ["select 1", "select 2", "select 'x', 1"]
    );
}

/// The server counts in the statement it got: the mark goes where the user wrote.
#[test]
fn an_error_after_a_parameter_is_marked_in_its_place() {
    let dir = tempfile::tempdir().unwrap();
    let mut error = DriverError::new(ErrorKind::Syntax, "no such column: nope");
    let sent = "select * from t where a = 'a long value' and nope = 1";
    error.position = sent.find("nope");
    let (mut h, _) = harness_with_script(
        &dir,
        FakeScript {
            query_error: Some(error),
            ..FakeScript::default()
        },
    );
    expand_to_orders(&mut h);
    h.get_by_label("orders").click();
    h.run_steps(3);
    run_with_parameters(
        &mut h,
        "select * from t where a = :a and nope = 1",
        "Parameter value",
    );
    type_text(&mut h, "a long value");
    press(&mut h, Modifiers::NONE, Key::Enter);
    wait_for_label(&mut h, "at line 1, column 34");
}

/// Another statement starts at its first row, whatever the last result was scrolled to; the
/// same one run again (F5) keeps its place.
#[test]
fn a_new_result_starts_at_the_top_and_a_refresh_stays() {
    let dir = tempfile::tempdir().unwrap();
    let (mut h, driver) = harness_with_driver(&dir);
    open_orders(&mut h);
    let grid = h.get_by_label("Row 3").rect().center() + egui::vec2(60.0, 0.0);
    h.event(egui::Event::PointerMoved(grid));
    h.event(egui::Event::MouseWheel {
        unit: egui::MouseWheelUnit::Point,
        delta: egui::vec2(0.0, -2000.0),
        phase: egui::TouchPhase::Move,
        modifiers: Modifiers::NONE,
    });
    step_until(&mut h, "the scrolled rows", |h| {
        h.query_by_label("Row 1").is_none() && h.query_by_label("Row 90").is_some()
    });
    let before = driver.executed().len();
    press(&mut h, Modifiers::NONE, Key::F5);
    step_until(&mut h, "the refresh", |h| {
        driver.executed().len() > before && h.query_by_label("Row 90").is_some()
    });
    replace_text(&mut h, "SELECT * FROM other");
    press(&mut h, Modifiers::COMMAND, Key::Enter);
    step_until(&mut h, "the first row", |h| {
        h.query_by_label("Row 1").is_some()
    });
}

#[test]
fn running_closes_the_completion_list() {
    let dir = tempfile::tempdir().unwrap();
    let mut h = harness(&dir);
    open_orders(&mut h);
    focus_editor_end(&mut h);
    type_text(&mut h, " WHERE orders.");
    // A row of the list is named by its column and the column's type.
    let open = |h: &Harness<'static, SqlrApp>| h.query_by_label_contains("total  ").is_some();
    step_until(&mut h, "the column completion", open);
    press(&mut h, Modifiers::COMMAND, Key::Enter);
    h.run_steps(5);
    assert!(!open(&h), "the list hides the statement that runs");
}

#[test]
fn completion_uses_catalog() {
    let dir = tempfile::tempdir().unwrap();
    let mut h = harness(&dir);
    open_orders(&mut h);
    focus_editor_end(&mut h);
    type_text(&mut h, " WHERE orders.");
    step_until(&mut h, "the column completion", |h| {
        h.query_by_label_contains("total").is_some()
    });
}

#[test]
fn history_panel_lists_runs() {
    let dir = tempfile::tempdir().unwrap();
    let mut h = harness(&dir);
    open_orders(&mut h);
    h.get_by_label("View").click();
    h.run_steps(2);
    h.get_by_label("History").click();
    step_until(&mut h, "the history entry", |h| {
        h.query_by_label_contains("SELECT * FROM orders").is_some()
    });
}

#[test]
fn palette_opens_object() {
    let dir = tempfile::tempdir().unwrap();
    let (mut h, driver) = harness_with_driver(&dir);
    open_orders(&mut h);
    let before = driver.executed().len();
    press(&mut h, Modifiers::COMMAND, Key::P);
    wait_for_label(&mut h, "s.orders");
    type_text(&mut h, "ord");
    press(&mut h, Modifiers::NONE, Key::Enter);
    step_until(&mut h, "the palette's query to run", |_| {
        driver.executed().len() == before + 1
    });
    assert_eq!(h.state().tab_titles(), ["Query 1", "orders", "orders"]);
}

/// A harness whose engine library is backed by `db`, with an empty editor tab open.
fn harness_on_db(
    dir: &tempfile::TempDir,
    script: FakeScript,
    db: Arc<Db>,
) -> (Harness<'static, SqlrApp>, Arc<FakeDriver>) {
    let (deps, driver) = deps_with_db(dir.path(), script, Some(db));
    let app = SqlrApp::new(deps, &egui::Context::default());
    let mut h = Harness::builder()
        .with_size((1400.0, 900.0))
        .with_step_dt(0.01)
        .build_ui_state(|ui, app: &mut SqlrApp| app.ui(ui), app);
    h.run_steps(2);
    h.key_press_modifiers(egui::Modifiers::COMMAND, egui::Key::T);
    h.run_steps(2);
    (h, driver)
}

fn recent_table(schema: &str, name: &str) -> RecentObject {
    RecentObject {
        conn_id: "c1".into(),
        database: None,
        schema: schema.into(),
        name: name.into(),
        kind: RelationKind::Table,
        used_at_ms: 1,
    }
}

#[test]
fn palette_lists_recent_objects_of_closed_connections_but_not_their_cached_catalog() {
    let dir = tempfile::tempdir().unwrap();
    let db = Arc::new(Db::open_in_memory().unwrap());
    db.save_schema_catalog("c1", &catalog()[0]).unwrap();
    db.touch_recent_object(&recent_table("s", "archived"))
        .unwrap();
    let (mut h, driver) = harness_on_db(&dir, FakeScript::default(), db);
    press(&mut h, Modifiers::COMMAND, Key::P);
    // The recent objects load after the catalog cache is restored.
    wait_for_label(&mut h, "s.archived");
    h.run_steps(5);
    h.get_by_label("Recent");
    assert!(
        h.query_by_label("s.orders").is_none(),
        "a closed connection's cached catalog is listed"
    );
    // Choosing it connects and opens its data.
    press(&mut h, Modifiers::NONE, Key::Enter);
    step_until(&mut h, "the recent object's query to run", |_| {
        !driver.executed().is_empty()
    });
    assert_eq!(h.state().tab_titles(), ["Query 1", "archived"]);
}

#[test]
fn palette_opens_a_recent_object_of_another_database_on_that_database() {
    let dir = tempfile::tempdir().unwrap();
    let db = Arc::new(Db::open_in_memory().unwrap());
    db.touch_recent_object(&RecentObject {
        database: Some("other".into()),
        ..recent_table("s", "orders")
    })
    .unwrap();
    let script = FakeScript {
        databases: vec!["other".into()],
        ..FakeScript::default()
    };
    let (mut h, driver) = harness_on_db(&dir, script, db);
    press(&mut h, Modifiers::COMMAND, Key::P);
    wait_for_label(&mut h, "other.s.orders");
    press(&mut h, Modifiers::NONE, Key::Enter);
    step_until(&mut h, "the recent object's query to run", |_| {
        !driver.executed_on().is_empty()
    });
    assert_eq!(
        driver.executed_on().last().map(|(db, _)| db.clone()),
        Some(Some("other".to_string()))
    );
    assert_eq!(h.state().tab_titles(), ["Query 1", "orders (other)"]);
}

#[test]
fn palette_lists_every_schema_and_other_database_of_a_live_connection() {
    let dir = tempfile::tempdir().unwrap();
    let root = NodePath::root();
    let audit = node(&root, "audit", NodeKind::Schema, true);
    let other = node(&root, "other", NodeKind::Database, true);
    let column = CatalogColumn {
        name: "id".into(),
        type_name: "int4".into(),
    };
    let mut schemas = catalog();
    schemas.push(SchemaCatalog {
        routines: Vec::new(),
        schema: "audit".into(),
        relations: vec![CatalogRelation {
            name: "events".into(),
            kind: RelationKind::Table,
            columns: vec![column],
        }],
    });
    let script = FakeScript {
        tree: vec![audit, other],
        catalog: schemas,
        databases: vec!["other".into()],
        ..FakeScript::default()
    };
    let (mut h, _) = harness_with_script(&dir, script);
    h.get_by_label("Expand fake-conn").click();
    wait_for_label(&mut h, "Expand audit");
    press(&mut h, Modifiers::COMMAND, Key::P);
    wait_for_label(&mut h, "s.orders");
    wait_for_label(&mut h, "audit.events");
    wait_for_label(&mut h, "other.s.orders");
    wait_for_label(&mut h, "other.audit.events");
}

#[test]
fn opening_a_table_remembers_it_for_the_palette() {
    let dir = tempfile::tempdir().unwrap();
    let db = Arc::new(Db::open_in_memory().unwrap());
    let (mut h, _) = harness_on_db(&dir, FakeScript::default(), db.clone());
    open_orders(&mut h);
    step_until(&mut h, "the opened table to be remembered", |_| {
        db.recent_objects().unwrap().first().is_some_and(|o| {
            (o.conn_id.as_str(), o.schema.as_str(), o.name.as_str()) == ("c1", "s", "orders")
        })
    });
}

#[test]
fn command_palette_runs_command() {
    let dir = tempfile::tempdir().unwrap();
    let mut h = harness(&dir);
    press(&mut h, Modifiers::COMMAND | Modifiers::SHIFT, Key::P);
    type_text(&mut h, "new query");
    press(&mut h, Modifiers::NONE, Key::Enter);
    assert_eq!(h.state().tab_titles(), ["Query 1", "Query 2"]);
}

#[test]
fn the_tools_menu_and_the_palette_act_on_the_explorer_selection() {
    let dir = tempfile::tempdir().unwrap();
    let script = FakeScript {
        dump: true,
        ..FakeScript::default()
    };
    let (mut h, _) = harness_with_script(&dir, script);
    let open_tools = |h: &mut Harness<'static, SqlrApp>| {
        h.get_by_label("Tools").click();
        h.run_steps(2);
    };
    let disabled = |h: &Harness<'static, SqlrApp>, label: &str| {
        h.get_by_label(label).accesskit_node().is_disabled()
    };
    // Nothing is selected yet: the tools wait for a selection.
    open_tools(&mut h);
    for tool in ["Import data…", "ER diagram", "Dump database…"] {
        assert!(disabled(&h, tool), "{tool}");
    }
    press(&mut h, Modifiers::NONE, Key::Escape);

    expand_to_orders(&mut h);
    // Still nothing selected, but the tab in front runs on a connection with one schema.
    replace_text(&mut h, "select 1");
    press(&mut h, Modifiers::COMMAND, Key::Enter);
    h.run_steps(5);
    open_tools(&mut h);
    assert!(!disabled(&h, "ER diagram"));
    assert!(disabled(&h, "Import data…"), "a table is still a choice");
    press(&mut h, Modifiers::NONE, Key::Escape);

    h.run_steps(100);
    h.get_by_label("orders").click();
    h.run_steps(2);
    open_tools(&mut h);
    // A table: its own data, and the schema it is in.
    assert!(!disabled(&h, "Generate data…"));
    assert!(!disabled(&h, "ER diagram"));
    h.get_by_label("Import data…").click();
    h.run_steps(3);
    wait_for_label(&mut h, "Choose file…");
    h.get_by_label("Cancel").click();
    h.run_steps(3);

    press(&mut h, Modifiers::COMMAND | Modifiers::SHIFT, Key::P);
    type_text(&mut h, "er diagram");
    press(&mut h, Modifiers::NONE, Key::Enter);
    step_until(&mut h, "the diagram tab", |h| {
        h.state().tab_titles().iter().any(|t| t == "ER · s")
    });
}

#[test]
fn snippet_save_and_insert() {
    let dir = tempfile::tempdir().unwrap();
    let mut h = harness(&dir);
    replace_text(&mut h, "select 42");
    h.get_by_label("Query").click();
    h.run_steps(2);
    h.get_by_label("Save as snippet…").click();
    h.run_steps(3);
    // The suggested name is selected: typing replaces it.
    type_text(&mut h, "mine");
    h.get_by_label("Save").click();
    h.run_steps(2);
    h.get_by_label("Snippets").click();
    wait_for_label(&mut h, "mine");
    double_click(&mut h, "mine");
    h.run_steps(2);
    let text = h.state_mut().active_text().unwrap();
    assert_eq!(text.matches("select 42").count(), 2, "{text:?}");
}

#[test]
fn a_global_snippet_opens_on_the_connection_a_new_tab_would_take() {
    let dir = tempfile::tempdir().unwrap();
    let mut h = harness(&dir);
    let before = h.state().tab_conns();
    assert!(before[0].is_some());
    replace_text(&mut h, "select 42");
    press(&mut h, Modifiers::COMMAND | Modifiers::SHIFT, Key::S);
    h.run_steps(3);
    type_text(&mut h, "mine");
    h.get_by_label("Save").click();
    h.run_steps(2);
    h.get_by_label("Snippets").click();
    wait_for_label(&mut h, "mine");
    h.get_by_label("mine").click_secondary();
    h.run_steps(3);
    h.get_by_label("Open in new tab").click();
    h.run_steps(5);
    let after = h.state().tab_conns();
    assert_eq!(after, [before[0].clone(), before[0].clone()]);
}

#[test]
fn a_snippet_with_a_password_is_refused_with_its_text_at_hand() {
    let dir = tempfile::tempdir().unwrap();
    let mut h = harness(&dir);
    replace_text(&mut h, "create user u password 'x'");
    press(&mut h, Modifiers::COMMAND | Modifiers::SHIFT, Key::S);
    h.run_steps(3);
    h.get_by_label_contains("It may hold a password");
    let save = h.get_by_label("Save");
    assert!(save.accesskit_node().is_disabled());
}

#[test]
fn a_new_snippet_is_in_sight_in_its_folder() {
    let dir = tempfile::tempdir().unwrap();
    let mut h = harness(&dir);
    replace_text(&mut h, "select 42");
    press(&mut h, Modifiers::COMMAND | Modifiers::SHIFT, Key::S);
    h.run_steps(3);
    type_text(&mut h, "mine");
    press(&mut h, Modifiers::NONE, Key::Tab);
    type_text(&mut h, " a / b ");
    h.get_by_label("Save").click();
    h.run_steps(2);
    h.get_by_label("Snippets").click();
    wait_for_label(&mut h, "mine");
}

/// The text input holding `value`.
fn text_field(value: &str) -> By<'_> {
    By::new().role(Role::TextInput).value(value)
}

#[test]
fn snippet_context_menu_uses_the_editor_text_and_a_suggested_name() {
    let dir = tempfile::tempdir().unwrap();
    let mut h = harness(&dir);
    replace_text(&mut h, "select 42");
    h.run_steps(2);
    h.get_by_label("SQL editor").click_secondary();
    wait_for_label(&mut h, "Save as snippet…");
    h.get_by_label("Save as snippet…").click();
    h.run_steps(3);
    h.get(text_field("select 42"));
    h.get_by_label("Cancel").click();
    h.run_steps(2);
}

#[test]
fn snippet_context_menu_saves_only_the_selection() {
    let dir = tempfile::tempdir().unwrap();
    let mut h = harness(&dir);
    replace_text(&mut h, "select 42");
    press(&mut h, Modifiers::SHIFT, Key::ArrowLeft);
    press(&mut h, Modifiers::SHIFT, Key::ArrowLeft);
    h.get_by_label("SQL editor").click_secondary();
    wait_for_label(&mut h, "Save as snippet…");
    h.get_by_label("Save as snippet…").click();
    h.run_steps(3);
    // The name starts from the selection.
    let values: Vec<String> = h
        .get_all(By::new().role(Role::TextInput))
        .filter_map(|node| node.value())
        .collect();
    assert!(
        values.iter().any(|value| value == "42"),
        "the selection did not reach the snippet dialog: {values:?}"
    );
    assert!(
        !values.iter().any(|value| value == "select 42"),
        "the whole editor text reached the snippet dialog: {values:?}"
    );
    h.get_by_label("Cancel").click();
    h.run_steps(2);
}

#[test]
fn snippet_shortcut_opens_the_dialog() {
    let dir = tempfile::tempdir().unwrap();
    let mut h = harness(&dir);
    replace_text(&mut h, "select 42");
    press(&mut h, Modifiers::COMMAND | Modifiers::SHIFT, Key::S);
    h.run_steps(3);
    h.get(text_field("select 42"));
    h.get_by_label("Cancel").click();
    h.run_steps(2);
}

#[test]
fn saving_from_an_empty_editor_opens_a_new_snippet_draft() {
    let dir = tempfile::tempdir().unwrap();
    let mut h = harness(&dir);
    focus_editor_end(&mut h);
    press(&mut h, Modifiers::COMMAND, Key::A);
    press(&mut h, Modifiers::NONE, Key::Backspace);
    h.get_by_label("SQL editor").click_secondary();
    wait_for_label(&mut h, "Save as snippet…");
    h.get_by_label("Save as snippet…").click();
    h.run_steps(3);
    h.get_by_label("New snippet");
    h.get_by_label("Cancel");
}

#[test]
fn syntax_error_marks_editor() {
    let dir = tempfile::tempdir().unwrap();
    let error = DriverError {
        position: Some(7),
        ..DriverError::new(ErrorKind::Syntax, "syntax error at or near \"FROM\"")
    };
    let (mut h, _) = harness_with_script(
        &dir,
        FakeScript {
            query_error: Some(error),
            ..Default::default()
        },
    );
    expand_to_orders(&mut h);
    double_click(&mut h, "orders");
    wait_for_label(&mut h, "at line 1, column 8");
    h.get_by_label("Error");
    h.get_by_label("at line 1, column 8").click();
    h.run_steps(2);
}

#[test]
fn script_runs_on_the_tab_database() {
    let dir = tempfile::tempdir().unwrap();
    let (mut h, driver) = harness_with_script(
        &dir,
        FakeScript {
            tree: vec![node(&NodePath::root(), "other", NodeKind::Database, true)],
            databases: vec!["other".into()],
            ..Default::default()
        },
    );
    h.get_by_label("Expand fake-conn").click();
    wait_for_label(&mut h, "other");
    context_menu(&mut h, "other", "New query");
    replace_text(&mut h, "select 1; select 2;");
    press(&mut h, Modifiers::COMMAND | Modifiers::SHIFT, Key::Enter);
    step_until(&mut h, "the script", |_| driver.executed_on().len() == 2);
    let other = Some("other".to_string());
    assert_eq!(
        driver.executed_on(),
        [
            (other.clone(), "select 1".to_string()),
            (other, "select 2".to_string())
        ]
    );
}

/// A procedure can return several results: each has its place, run alone or in a script.
#[test]
fn every_result_of_a_statement_is_shown() {
    let result = |name: &str, rows: &[&str]| sqlr_testkit::FakeResult {
        columns: vec![sqlr_core::ColumnMeta::new(
            name,
            "text",
            sqlr_core::ColumnKind::Text,
            sqlr_core::DisplayHint::Plain,
        )],
        rows: rows
            .iter()
            .map(|r| vec![sqlr_core::Value::Text((*r).into())])
            .collect(),
    };
    let dir = tempfile::tempdir().unwrap();
    let (mut h, _driver) = harness_with_script(
        &dir,
        FakeScript {
            result: Some(result("a", &["first"])),
            more_results: vec![result("b", &["second"]), result("c", &["third"])],
            tree: vec![node(&NodePath::root(), "other", NodeKind::Database, true)],
            databases: vec!["other".into()],
            ..Default::default()
        },
    );
    h.get_by_label("Expand fake-conn").click();
    wait_for_label(&mut h, "other");
    context_menu(&mut h, "other", "New query");
    replace_text(&mut h, "select p");
    for modifiers in [Modifiers::COMMAND, Modifiers::COMMAND | Modifiers::SHIFT] {
        press(&mut h, modifiers, Key::Enter);
        wait_for_label(&mut h, "Result 3");
        for (label, shown) in [("Result 3", "third"), ("Result 2", "second")] {
            h.get_by_label(label).click();
            wait_for_label(&mut h, shown);
        }
        h.get_by_label("Messages").click();
        wait_for_label(&mut h, "Result 1");
    }
}

#[test]
fn startup_notice_shows_as_a_toast() {
    let dir = tempfile::tempdir().unwrap();
    let (mut deps, _) = deps_with(dir.path(), FakeScript::default());
    deps.startup_notice = Some("History and snippets will not be saved: locked".into());
    let app = SqlrApp::new(deps, &egui::Context::default());
    let mut h = Harness::builder()
        .with_size((1400.0, 900.0))
        .build_ui_state(|ui, app: &mut SqlrApp| app.ui(ui), app);
    // Editor scenarios explicitly open their initial query; startup shows the homepage.
    h.run_steps(2);
    h.key_press_modifiers(egui::Modifiers::COMMAND, egui::Key::T);
    h.run_steps(2);
    h.get_by_label("History and snippets will not be saved: locked");
}

#[test]
fn appearance_switch_applies() {
    let dir = tempfile::tempdir().unwrap();
    let mut h = harness(&dir);
    assert!(
        h.ctx.global_style().visuals.dark_mode,
        "System falls back to dark"
    );
    h.get_by_label("File").click();
    h.run_steps(2);
    h.get_by_label_contains("Settings…").click();
    h.run_steps(2);
    h.get_by_label("Appearance").click();
    h.run_steps(2);
    h.get_by_label("Theme");
    h.get_by_label("Light").click_accesskit();
    h.run_steps(2);
    h.get_by_label("Apply").click_accesskit();
    step_until(&mut h, "the light theme", |h| {
        !h.ctx.global_style().visuals.dark_mode
    });
    step_until(&mut h, "preferences saved to disk", |_| {
        Settings::load(dir.path()).is_ok_and(|s| s.theme == ThemePref::Light)
    });
    // Apply persists the change; dismissing the unchanged dialog keeps it.
    h.get_by_label("Cancel").click_accesskit();
    step_until(&mut h, "the settings dialog closes", |h| {
        h.query_by_label("Apply").is_none()
    });
    assert!(!h.ctx.global_style().visuals.dark_mode);
}

#[test]
fn storage_warning_outlives_the_startup_notice() {
    let dir = tempfile::tempdir().unwrap();
    let (mut deps, driver) = deps_with(dir.path(), FakeScript::default());
    let reason = "History and snippets will not be saved: locked";
    deps.startup_notice = Some(reason.into());
    deps.storage_warning = Some(reason.into());
    let app = SqlrApp::new(deps, &egui::Context::default());
    let mut h = Harness::builder()
        .with_size((1400.0, 900.0))
        .with_step_dt(0.01)
        .build_ui_state(|ui, app: &mut SqlrApp| app.ui(ui), app);
    // Editor scenarios explicitly open their initial query; startup shows the homepage.
    h.run_steps(2);
    h.key_press_modifiers(egui::Modifiers::COMMAND, egui::Key::T);
    h.run_steps(2);
    h.get_by_label(reason);
    h.get_by_label("Not saved");
    // The notice is a toast that goes away; the warning stays.
    open_orders(&mut h);
    assert_eq!(driver.executed().len(), 1);
    h.run_steps(900);
    assert!(h.query_by_label(reason).is_none(), "the toast expired");
    h.get_by_label("Not saved").hover();
    h.run_steps(100);
    h.get_by_label(reason);
}

#[test]
fn script_result_error_uses_its_statement_origin() {
    let dir = tempfile::tempdir().unwrap();
    let error = DriverError {
        position: Some(7),
        ..DriverError::new(ErrorKind::Syntax, "fetch failed")
    };
    let (mut h, _) = harness_with_script(
        &dir,
        FakeScript {
            fail_after_chunks: Some((1, error)),
            ..Default::default()
        },
    );
    open_orders(&mut h);
    replace_text(&mut h, "select 1;\nselect 2;");
    press(&mut h, Modifiers::COMMAND | Modifiers::SHIFT, Key::Enter);
    wait_for_label(&mut h, "Result 2");
    h.get_by_label("Result 2").click();
    h.run_steps(2);
    // The second statement's next page fails; its position is inside statement 2.
    h.get_by_label("Load all rows").click();
    wait_for_label(&mut h, "fetch failed");
    // The position comes from the run's state and may reach the panel one frame after the
    // message, depending on when the worker reports the failure.
    wait_for_label(&mut h, "at line 2, column 8");
}

fn is_disabled(h: &Harness<'static, SqlrApp>, label: &str) -> bool {
    h.get_by_label(label).accesskit_node().is_disabled()
}

#[test]
fn a_read_only_session_refuses_without_asking_first() {
    let dir = tempfile::tempdir().unwrap();
    let (mut h, driver) = harness_with_profile(&dir, "production");
    open_orders(&mut h);
    h.get_by_label("Read-only").click();
    h.run_steps(5);
    replace_text(&mut h, "delete from t");
    press(&mut h, Modifiers::COMMAND, Key::Enter);
    // Asking "run it?" and then refusing would be a question for nothing.
    wait_for_label(&mut h, "The session is read-only");
    assert!(h.query_by_label_contains("This will").is_none());
    h.get_by_label_contains("Turn read-only off");
    assert!(!driver.executed().iter().any(|s| s.contains("delete")));
}

#[test]
fn production_confirms_destructive() {
    let dir = tempfile::tempdir().unwrap();
    let (mut h, driver) = harness_with_profile(&dir, "production");
    open_orders(&mut h);
    replace_text(&mut h, "delete from t");
    press(&mut h, Modifiers::COMMAND, Key::Enter);
    wait_for_label(
        &mut h,
        "Check this before it runs on fake-conn (production profile): DELETE without WHERE.",
    );
    h.get_by_label("Cancel").click();
    h.run_steps(5);
    assert!(h.query_by_label_contains("This will").is_none());
    assert!(
        !driver.executed().iter().any(|s| s.contains("delete")),
        "{:?}",
        driver.executed()
    );
}

#[test]
fn production_confirms_writes_and_runs_on_confirm() {
    let dir = tempfile::tempdir().unwrap();
    let (mut h, driver) = harness_with_profile(&dir, "production");
    open_orders(&mut h);
    replace_text(&mut h, "update t set a = 1 where id = 2");
    press(&mut h, Modifiers::COMMAND, Key::Enter);
    wait_for_label(&mut h, "Run 1 statement that may modify data on fake-conn?");
    // The dialog's "Run" comes after the toolbar's.
    h.get_all_by_label("Run").last().unwrap().click();
    step_until(&mut h, "the update to run", |_| {
        driver.executed().iter().any(|s| s.starts_with("update"))
    });
}

#[test]
fn commit_rollback_buttons_follow_state() {
    let dir = tempfile::tempdir().unwrap();
    let (mut h, driver) = harness_with_profile(&dir, "production");
    // Nothing ran yet: there is nothing to end.
    assert!(is_disabled(&h, "Commit") && is_disabled(&h, "Rollback"));
    open_orders(&mut h);
    // Manual commit: the explorer's query opened a transaction.
    step_until(&mut h, "Commit to enable", |h| !is_disabled(h, "Commit"));
    assert!(!is_disabled(&h, "Rollback"));
    h.get_by_label_contains("Transaction: 1 statement");
    assert_eq!(driver.executed()[0], "BEGIN");
    h.get_by_label("Commit").click();
    step_until(&mut h, "the commit", |h| is_disabled(h, "Commit"));
    assert_eq!(driver.executed().last().map(String::as_str), Some("COMMIT"));
    assert!(h.query_by_label_contains("Transaction:").is_none());
}

#[test]
fn close_tab_with_a_transaction_that_wrote_nothing_rolls_back_silently() {
    let dir = tempfile::tempdir().unwrap();
    let (mut h, driver) = harness_with_profile(&dir, "production");
    open_orders(&mut h);
    step_until(&mut h, "the transaction", |h| !is_disabled(h, "Commit"));
    press(&mut h, Modifiers::COMMAND, Key::W);
    step_until(&mut h, "the tab to close", |h| {
        h.state().tab_titles() == ["Query 1"]
    });
    assert!(driver.executed().iter().any(|s| s == "ROLLBACK"));
    assert!(h.query_by_label("Roll back").is_none(), "nothing was asked");
}

#[test]
fn profile_color_tints_tab() {
    let dir = tempfile::tempdir().unwrap();
    let (mut h, _) = harness_with_profile(&dir, "test");
    open_orders(&mut h);
    // The blank tab took the only connection there is.
    assert_eq!(h.state().tab_tints(), [Some([0xE0, 0xA0, 0x30]); 2]);
}

/// Types `password` into the secrets prompt and connects.
fn enter_password(h: &mut Harness<'static, SqlrApp>, password: &str) {
    wait_for_label(h, "Connect to fake-conn");
    h.run_steps(3);
    // The field is labelled by its caption.
    h.get_by_label("Password").click();
    h.run_steps(2);
    type_text(h, password);
    h.get_by_label("Connect").click();
    h.run_steps(2);
}

#[test]
fn unsaved_password_is_asked_on_connect() {
    let dir = tempfile::tempdir().unwrap();
    let script = FakeScript {
        password: Some("hunter2".into()),
        ..Default::default()
    };
    let (deps, _) = deps_with(dir.path(), script);
    let mut cfg = deps.repo.list().unwrap().remove(0);
    cfg.save_secrets = false;
    deps.repo.save(&cfg, &Secrets::default()).unwrap();
    let app = SqlrApp::new(deps, &egui::Context::default());
    let mut h = Harness::builder()
        .with_size((1400.0, 900.0))
        .with_step_dt(0.01)
        .build_ui_state(|ui, app: &mut SqlrApp| app.ui(ui), app);
    // Editor scenarios explicitly open their initial query; startup shows the homepage.
    h.run_steps(2);
    h.key_press_modifiers(egui::Modifiers::COMMAND, egui::Key::T);
    h.run_steps(2);
    h.get_by_label("Expand fake-conn").click();
    // A mistyped password fails the connect and is asked for again.
    enter_password(&mut h, "wrong");
    wait_for_label(&mut h, "failed");
    context_menu(&mut h, "fake-conn", "Connect");
    enter_password(&mut h, "hunter2");
    wait_for_label(&mut h, "connected");
    // Asked once per app run.
    context_menu(&mut h, "fake-conn", "Disconnect");
    context_menu(&mut h, "fake-conn", "Connect");
    wait_for_label(&mut h, "connected");
    assert!(h.query_by_label("Connect to fake-conn").is_none());
}

/// A fake whose `SELECT`s return `s.orders` (`id` primary key, `total`) with origins.
fn orders_table_script() -> FakeScript {
    use sqlr_core::{
        ColumnKind, ColumnMeta, ColumnOrigin, DisplayHint, TableColumn, TableInfo, TableRef, Value,
    };
    let table = TableRef {
        database: None,
        schema: Some("s".into()),
        name: "orders".into(),
    };
    let column = |name: &str| {
        ColumnMeta::new(name, "int8", ColumnKind::Int, DisplayHint::Number).with_origin(Some(
            ColumnOrigin {
                table: table.clone(),
                column: name.into(),
            },
        ))
    };
    let table_column = |name: &str, nullable| TableColumn {
        automatic: false,
        name: name.into(),
        type_name: "int8".into(),
        nullable,
        default: None,
        generated: false,
    };
    FakeScript {
        editable: true,
        quote_idents: true,
        result: Some(sqlr_testkit::FakeResult {
            columns: vec![column("id"), column("total")],
            rows: vec![
                vec![Value::Int(1), Value::Int(10)],
                vec![Value::Int(2), Value::Int(20)],
            ],
        }),
        tables: vec![TableInfo {
            table,
            columns: vec![table_column("id", false), table_column("total", true)],
            primary_key: vec!["id".into()],
            unique_keys: vec![],
        }],
        ..Default::default()
    }
}

#[test]
fn edit_preview_apply_flow() {
    let dir = tempfile::tempdir().unwrap();
    let (mut h, driver) = harness_with_script(&dir, orders_table_script());
    expand_to_orders(&mut h);
    double_click(&mut h, "orders");
    wait_for_label(&mut h, "20");
    wait_for_label(&mut h, "No pending changes");
    double_click(&mut h, "10");
    h.event(egui::Event::Text("15".into()));
    h.run_steps(2);
    press(&mut h, Modifiers::NONE, Key::Enter);
    wait_for_label(&mut h, "1 pending change");
    h.get_by_label("Preview SQL").click();
    h.run_steps(5);
    let preview = h
        .state()
        .changes_preview()
        .expect("the preview dialog is open");
    assert!(
        preview.contains("UPDATE \"s\".\"orders\" SET \"total\" = 15 WHERE \"id\" = 1;"),
        "{preview}"
    );
    let selects_before = driver
        .executed()
        .iter()
        .filter(|s| s.starts_with("SELECT"))
        .count();
    h.get_by_label("Apply changes").click();
    step_until(&mut h, "the changes to apply and the data to reload", |h| {
        h.query_by_label("No pending changes").is_some()
            && driver
                .executed()
                .iter()
                .filter(|s| s.starts_with("SELECT"))
                .count()
                > selects_before
    });
    let executed = driver.executed();
    let begin = executed.iter().position(|s| s == "BEGIN").unwrap();
    assert_eq!(
        executed[begin..begin + 3],
        [
            "BEGIN",
            "UPDATE \"s\".\"orders\" SET \"total\" = ? WHERE \"id\" = ?",
            "COMMIT"
        ]
    );
    let with = driver.executed_with();
    assert_eq!(
        with.last().unwrap().1,
        vec![sqlr_core::Value::Int(15), sqlr_core::Value::Int(1)]
    );
    assert!(h.state().changes_preview().is_none());
}

#[test]
fn discarding_pending_edits_clears_them() {
    let dir = tempfile::tempdir().unwrap();
    let (mut h, _driver) = harness_with_script(&dir, orders_table_script());
    expand_to_orders(&mut h);
    double_click(&mut h, "orders");
    wait_for_label(&mut h, "20");
    double_click(&mut h, "10");
    h.event(egui::Event::Text("15".into()));
    h.run_steps(2);
    press(&mut h, Modifiers::NONE, Key::Enter);
    wait_for_label(&mut h, "1 pending change");
    // The tab says it too, also while another one is in front.
    h.get_by_label("Tab: orders, 1 pending change");
    h.get_by_label("Discard").click();
    wait_for_label(&mut h, "No pending changes");
    h.get_by_label("Tab: orders");
}

/// Opens the editable `orders` and types `15` over `10` in the grid's inline editor;
/// `commit` presses Enter so the edit is staged.
fn type_total(h: &mut Harness<'static, SqlrApp>, commit: bool) {
    expand_to_orders(h);
    open_and_type_total(h, commit);
}

fn open_and_type_total(h: &mut Harness<'static, SqlrApp>, commit: bool) {
    double_click(h, "orders");
    wait_for_label(h, "20");
    wait_for_label(h, "No pending changes");
    double_click(h, "10");
    h.event(egui::Event::Text("15".into()));
    h.run_steps(2);
    if commit {
        press(h, Modifiers::NONE, Key::Enter);
        wait_for_label(h, "1 pending change");
    }
}

fn updates(driver: &FakeDriver) -> usize {
    driver
        .executed()
        .iter()
        .filter(|s| s.starts_with("UPDATE"))
        .count()
}

fn selects(driver: &FakeDriver) -> usize {
    driver
        .executed()
        .iter()
        .filter(|s| s.starts_with("SELECT"))
        .count()
}

#[test]
fn cmd_s_applies_the_shown_results_changeset() {
    let dir = tempfile::tempdir().unwrap();
    let (mut h, driver) = harness_with_script(&dir, orders_table_script());
    type_total(&mut h, true);
    press(&mut h, Modifiers::COMMAND, Key::S);
    step_until(&mut h, "the changes to apply", |h| {
        updates(&driver) == 1 && h.query_by_label("No pending changes").is_some()
    });
    let with = driver.executed_with();
    assert_eq!(
        with.last().unwrap().1,
        vec![sqlr_core::Value::Int(15), sqlr_core::Value::Int(1)]
    );
}

#[test]
fn cmd_s_commits_the_open_cell_editor_first() {
    let dir = tempfile::tempdir().unwrap();
    let (mut h, driver) = harness_with_script(&dir, orders_table_script());
    type_total(&mut h, false);
    press(&mut h, Modifiers::COMMAND, Key::S);
    step_until(&mut h, "the typed value to apply", |_| {
        updates(&driver) == 1
    });
    assert_eq!(
        driver.executed_with().last().unwrap().1,
        vec![sqlr_core::Value::Int(15), sqlr_core::Value::Int(1)]
    );
}

/// [`orders_table_script`] with bytes in `total`, which are edited in the Value panel.
fn blobs_table_script() -> FakeScript {
    use sqlr_core::{ColumnKind, DisplayHint, Value};
    let mut script = orders_table_script();
    let result = script.result.as_mut().unwrap();
    result.columns[1].kind = ColumnKind::Bytes;
    result.columns[1].hint = DisplayHint::Binary;
    result.rows[0][1] = Value::Bytes(vec![0xab]);
    result.rows[1][1] = Value::Bytes(vec![0xef]);
    script
}

/// Opens `orders`, then the Value panel's editor on its first row's bytes with Enter, and
/// types `text` over them.
fn type_bytes(h: &mut Harness<'static, SqlrApp>, text: &str) {
    expand_to_orders(h);
    double_click(h, "orders");
    wait_for_label(h, "0xab (1 byte)");
    wait_for_label(h, "No pending changes");
    h.get_by_label("0xab (1 byte)").click();
    h.run_steps(2);
    press(h, Modifiers::NONE, Key::Enter);
    h.run_steps(3);
    press(h, Modifiers::COMMAND, Key::A);
    h.event(egui::Event::Text(text.into()));
    h.run_steps(3);
}

#[test]
fn the_value_editor_takes_the_keyboard_and_cmd_s_applies_it() {
    let dir = tempfile::tempdir().unwrap();
    let (mut h, driver) = harness_with_script(&dir, blobs_table_script());
    type_bytes(&mut h, "0xcd");
    press(&mut h, Modifiers::COMMAND, Key::S);
    step_until(&mut h, "the typed bytes to apply", |_| {
        updates(&driver) == 1
    });
    assert_eq!(
        driver.executed_with().last().unwrap().1,
        vec![
            sqlr_core::Value::Bytes(vec![0xcd]),
            sqlr_core::Value::Int(1)
        ]
    );
}

#[test]
fn leaving_the_value_editor_keeps_what_was_typed() {
    let dir = tempfile::tempdir().unwrap();
    let (mut h, _driver) = harness_with_script(&dir, blobs_table_script());
    type_bytes(&mut h, "0xcd");
    h.get_by_label("0xef (1 byte)").click();
    wait_for_label(&mut h, "1 pending change");
    assert!(h.query_by_label("Cancel").is_none(), "the editor is closed");
    // What is not a value stays in the editor, with the reason.
    h.get_by_label("0xcd (1 byte)").click();
    h.run_steps(2);
    press(&mut h, Modifiers::NONE, Key::Enter);
    h.run_steps(3);
    h.event(egui::Event::Text("zz".into()));
    h.run_steps(3);
    h.get_by_label("0xef (1 byte)").click();
    h.run_steps(3);
    h.get_by_label_contains("Not hex bytes");
    h.get_by_label("Cancel");
}

#[test]
fn escape_closes_the_value_editor_and_goes_back_to_the_grid() {
    let dir = tempfile::tempdir().unwrap();
    let (mut h, _driver) = harness_with_script(&dir, blobs_table_script());
    type_bytes(&mut h, "0xcd");
    press(&mut h, Modifiers::NONE, Key::Escape);
    h.run_steps(3);
    assert!(h.query_by_label("Cancel").is_none(), "the editor is closed");
    h.get_by_label("No pending changes");
    // The grid has the keyboard: Enter opens the same cell again.
    press(&mut h, Modifiers::NONE, Key::Enter);
    h.run_steps(3);
    h.get_by_label("Cancel");
}

#[test]
fn cmd_s_keeps_an_invalid_cell_editor_open_and_applies_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let (mut h, driver) = harness_with_script(&dir, orders_table_script());
    expand_to_orders(&mut h);
    double_click(&mut h, "orders");
    wait_for_label(&mut h, "20");
    double_click(&mut h, "10");
    h.event(egui::Event::Text("abc".into()));
    h.run_steps(2);
    press(&mut h, Modifiers::COMMAND, Key::S);
    wait_for_label(&mut h, "Not an integer");
    h.run_steps(10);
    assert_eq!(updates(&driver), 0);
    h.get_by_label("No pending changes");
}

#[test]
fn cmd_s_with_nothing_pending_does_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let (mut h, driver) = harness_with_script(&dir, orders_table_script());
    expand_to_orders(&mut h);
    double_click(&mut h, "orders");
    wait_for_label(&mut h, "No pending changes");
    let executed = driver.executed().len();
    press(&mut h, Modifiers::COMMAND, Key::S);
    h.run_steps(10);
    assert_eq!(driver.executed().len(), executed);
    assert!(
        h.state().toast_texts().is_empty(),
        "{:?}",
        h.state().toast_texts()
    );
}

#[test]
fn cmd_s_reviews_first_when_the_profile_confirms_writes() {
    let dir = tempfile::tempdir().unwrap();
    let (deps, driver) = deps_with(dir.path(), orders_table_script());
    let mut cfg = deps.repo.list().unwrap().remove(0);
    cfg.profile = Some("production".into());
    deps.repo.save(&cfg, &Secrets::default()).unwrap();
    let app = SqlrApp::new(deps, &egui::Context::default());
    let mut h = Harness::builder()
        .with_size((1400.0, 900.0))
        .with_step_dt(0.01)
        .build_ui_state(|ui, app: &mut SqlrApp| app.ui(ui), app);
    h.run_steps(2);
    type_total(&mut h, true);
    press(&mut h, Modifiers::COMMAND, Key::S);
    wait_for_label(
        &mut h,
        "This connection's profile asks before writing: review the changes.",
    );
    assert_eq!(updates(&driver), 0);
    h.get_by_label("Apply changes").click();
    step_until(&mut h, "the reviewed changes to apply", |_| {
        updates(&driver) == 1
    });
}

#[test]
fn deleting_a_connection_says_which_pending_changes_go() {
    let dir = tempfile::tempdir().unwrap();
    let (mut h, _driver) = harness_with_script(&dir, orders_table_script());
    type_total(&mut h, true);
    context_menu(&mut h, "fake-conn", "Delete…");
    wait_for_label(&mut h, "Delete connection");
    h.get_by_label("Delete the connection \"fake-conn\" and discard 1 pending change of orders?");
    h.get_by_label("Cancel").click();
    h.run_steps(3);
    h.get_by_label("Tab: orders, 1 pending change");
    h.get_by_label("Discard").click();
    wait_for_label(&mut h, "No pending changes");
    context_menu(&mut h, "fake-conn", "Delete…");
    wait_for_label(&mut h, "Delete the connection \"fake-conn\"?");
}

#[test]
fn shortcuts_wait_while_a_modal_dialog_is_open() {
    let dir = tempfile::tempdir().unwrap();
    let (mut h, driver) = harness_with_script(&dir, orders_table_script());
    type_total(&mut h, true);
    let before = selects(&driver);
    context_menu(&mut h, "fake-conn", "Delete…");
    wait_for_label(&mut h, "Delete connection");
    h.run_steps(3);
    // Under the prompt, the chords do not reach the tab behind it.
    press(&mut h, Modifiers::COMMAND, Key::S);
    press(&mut h, Modifiers::NONE, Key::F5);
    h.run_steps(10);
    assert_eq!((updates(&driver), selects(&driver)), (0, before));
    assert!(h.query_by_label_contains("and refresh?").is_none());
    h.get_by_label("Cancel").click();
    h.run_steps(5);
    press(&mut h, Modifiers::COMMAND, Key::S);
    step_until(&mut h, "the changes to apply", |_| updates(&driver) == 1);
}

#[test]
fn a_user_binding_discards_the_pending_changeset() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("keymap.toml"),
        "preset = \"sqlr\"\n[bindings]\ndiscard_changes = [\"Cmd+Alt+D\"]\n",
    )
    .unwrap();
    let (mut h, driver) = harness_with_script(&dir, orders_table_script());
    type_total(&mut h, true);
    press(&mut h, Modifiers::COMMAND | Modifiers::ALT, Key::D);
    wait_for_label(&mut h, "No pending changes");
    assert_eq!(updates(&driver), 0);
}

#[test]
fn f5_and_cmd_r_run_the_shown_result_again() {
    let dir = tempfile::tempdir().unwrap();
    let (mut h, driver) = harness_with_script(&dir, orders_table_script());
    expand_to_orders(&mut h);
    double_click(&mut h, "orders");
    wait_for_label(&mut h, "No pending changes");
    let before = selects(&driver);
    press(&mut h, Modifiers::NONE, Key::F5);
    step_until(&mut h, "the refresh", |_| selects(&driver) == before + 1);
    wait_for_label(&mut h, "No pending changes");
    press(&mut h, Modifiers::COMMAND, Key::R);
    step_until(&mut h, "the second refresh", |_| {
        selects(&driver) == before + 2
    });
    let executed = driver.executed();
    let mut runs = executed.iter().filter(|s| s.starts_with("SELECT"));
    let first = runs.next().unwrap();
    assert!(runs.all(|s| s == first), "{executed:?}");
}

#[test]
fn refresh_asks_before_dropping_a_pending_changeset() {
    let dir = tempfile::tempdir().unwrap();
    let (mut h, driver) = harness_with_script(&dir, orders_table_script());
    type_total(&mut h, true);
    let before = selects(&driver);
    press(&mut h, Modifiers::NONE, Key::F5);
    wait_for_label(&mut h, "Discard 1 pending change and refresh?");
    h.run_steps(3);
    h.get_by_label("Cancel").click();
    h.run_steps(5);
    assert_eq!(selects(&driver), before);
    h.get_by_label("1 pending change");
    press(&mut h, Modifiers::NONE, Key::F5);
    wait_for_label(&mut h, "Discard 1 pending change and refresh?");
    h.run_steps(3);
    h.get_all_by_label("Refresh").last().unwrap().click();
    step_until(&mut h, "the refresh", |h| {
        selects(&driver) == before + 1 && h.query_by_label("No pending changes").is_some()
    });
    assert_eq!(updates(&driver), 0);
}

#[test]
fn closing_a_blank_or_applied_tab_asks_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let (mut h, _driver) = harness_with_script(&dir, orders_table_script());
    replace_text(&mut h, "select 1");
    press(&mut h, Modifiers::COMMAND, Key::W);
    step_until(&mut h, "the tab to close", |h| {
        h.state().tab_titles().is_empty()
    });
}

/// Clicks the last `label` (a prompt draws over what it asks about).
fn answer(h: &mut Harness<'static, SqlrApp>, label: &str) {
    h.run_steps(3);
    h.get_all_by_label(label).last().unwrap().click();
    h.run_steps(5);
}

#[test]
fn a_run_asks_before_dropping_pending_changes() {
    let dir = tempfile::tempdir().unwrap();
    let (mut h, driver) = harness_with_script(&dir, orders_table_script());
    type_total(&mut h, true);
    let before = selects(&driver);
    let runs = [Modifiers::COMMAND, Modifiers::COMMAND | Modifiers::SHIFT];
    for modifiers in runs {
        press(&mut h, modifiers, Key::Enter);
        wait_for_label(&mut h, "Discard 1 pending change and run?");
        answer(&mut h, "Cancel");
        assert_eq!(selects(&driver), before);
        h.get_by_label("1 pending change");
    }
    press(&mut h, Modifiers::COMMAND, Key::Enter);
    wait_for_label(&mut h, "Discard 1 pending change and run?");
    answer(&mut h, "Run");
    step_until(&mut h, "the run", |h| {
        selects(&driver) == before + 1 && h.query_by_label("No pending changes").is_some()
    });
    assert_eq!(updates(&driver), 0);
}

#[test]
fn closing_a_query_tab_asks_before_dropping_pending_changes() {
    let dir = tempfile::tempdir().unwrap();
    let (mut h, _driver) = harness_with_script(&dir, orders_table_script());
    type_total(&mut h, true);
    press(&mut h, Modifiers::COMMAND, Key::W);
    wait_for_label(&mut h, "Discard 1 pending change of orders?");
    answer(&mut h, "Cancel");
    h.get_by_label("1 pending change");
    press(&mut h, Modifiers::COMMAND, Key::W);
    wait_for_label(&mut h, "Discard 1 pending change of orders?");
    answer(&mut h, "Discard");
    step_until(&mut h, "the tab to close", |h| {
        h.state().tab_titles() == ["Query 1"]
    });
}

/// Each edited tab is asked about, one question at a time, and Cancel keeps the rest.
#[test]
fn closing_all_tabs_asks_about_each_edited_one() {
    let dir = tempfile::tempdir().unwrap();
    let (mut h, _driver) = harness_with_script(&dir, orders_table_script());
    let close_all = |h: &mut Harness<'static, SqlrApp>| {
        h.get_all_by_label("Tab: orders, 1 pending change")
            .last()
            .unwrap()
            .click_secondary();
        h.run_steps(3);
        h.get_by_label("Close all tabs").click();
        h.run_steps(5);
    };
    type_total(&mut h, true);
    h.get_by_label("Tab: Query 1").click();
    h.run_steps(3);
    open_and_type_total(&mut h, true);
    assert_eq!(h.state().tab_titles(), ["Query 1", "orders", "orders"]);

    let all = ["Query 1", "orders", "orders"];
    close_all(&mut h);
    answer(&mut h, "Cancel");
    assert_eq!(h.query_all_by_label("Discard changes").count(), 0);
    assert_eq!(h.state().tab_titles(), all);

    close_all(&mut h);
    answer(&mut h, "Discard");
    assert_eq!(h.state().tab_titles(), ["orders"]);
    wait_for_label(&mut h, "Discard 1 pending change of orders?");
    answer(&mut h, "Discard");
    assert!(h.state().tab_titles().is_empty());
}

#[test]
fn read_only_asks_before_dropping_pending_changes() {
    let dir = tempfile::tempdir().unwrap();
    let (mut h, _driver) = harness_with_script(&dir, orders_table_script());
    type_total(&mut h, true);
    h.get_by_label("Read-only").click();
    wait_for_label(
        &mut h,
        "Discard 1 pending change and make the session read-only?",
    );
    answer(&mut h, "Cancel");
    h.get_by_label("1 pending change");
    h.get_by_label("Read-only").click();
    wait_for_label(
        &mut h,
        "Discard 1 pending change and make the session read-only?",
    );
    answer(&mut h, "Make read-only");
    step_until(&mut h, "the edits to go", |h| {
        h.query_by_label("1 pending change").is_none()
    });
    // The table on its own is just as read-only.
    wait_for_label(&mut h, "Read-only: session is read-only");
    assert!(h.query_by_label("Open table to edit").is_none());
}

#[test]
fn undo_brings_back_discarded_changes() {
    let dir = tempfile::tempdir().unwrap();
    let (mut h, _driver) = harness_with_script(&dir, orders_table_script());
    type_total(&mut h, true);
    h.get_by_label("Discard").click();
    wait_for_label(&mut h, "No pending changes");
    h.get_by_label("20").click();
    h.run_steps(3);
    press(&mut h, Modifiers::COMMAND, Key::Z);
    wait_for_label(&mut h, "1 pending change");
}

/// Asks the window to close, as its close button does, and tells whether it may.
fn close_window(h: &mut Harness<'static, SqlrApp>) -> bool {
    h.input_mut()
        .viewports
        .entry(egui::ViewportId::ROOT)
        .or_default()
        .events
        .push(egui::ViewportEvent::Close);
    h.step();
    let stays = h.output().viewport_output.values().any(|v| {
        v.commands
            .iter()
            .any(|c| matches!(c, egui::ViewportCommand::CancelClose))
    });
    if let Some(root) = h.input_mut().viewports.get_mut(&egui::ViewportId::ROOT) {
        root.events.clear();
    }
    !stays
}

/// Another start of the app on the same directories, without the first ⌘T.
fn start_again(dir: &std::path::Path) -> (Harness<'static, SqlrApp>, Arc<FakeDriver>) {
    let (deps, driver) = deps_with(dir, orders_table_script());
    let app = SqlrApp::new(deps, &egui::Context::default());
    let mut h = Harness::builder()
        .with_size((1400.0, 900.0))
        .with_step_dt(0.01)
        .build_ui_state(|ui, app: &mut SqlrApp| app.ui(ui), app);
    h.run_steps(5);
    (h, driver)
}

#[test]
fn quitting_asks_before_dropping_pending_changes() {
    let dir = tempfile::tempdir().unwrap();
    let (mut h, _driver) = harness_with_script(&dir, orders_table_script());
    type_total(&mut h, true);
    assert!(!close_window(&mut h));
    wait_for_label(&mut h, "Quit and discard 1 pending change of orders?");
    answer(&mut h, "Cancel");
    h.get_by_label("1 pending change");
    assert!(!close_window(&mut h));
    wait_for_label(&mut h, "Quit and discard 1 pending change of orders?");
    answer(&mut h, "Quit");
    assert!(close_window(&mut h));
}

#[test]
fn the_panels_keep_their_size_after_a_restart_and_leave_room_in_a_small_window() {
    let dir = tempfile::tempdir().unwrap();
    let (mut h, _driver) = harness_with_driver(&dir);
    let width = |h: &Harness<'static, SqlrApp>| h.get_by_label("Tab: Query 1").rect().left();
    replace_text(&mut h, "select 1");
    let before = width(&h);
    // The edge between the explorer and the tabs, dragged to the right.
    let from = egui::pos2(before - 8.0, 500.0);
    h.event(egui::Event::PointerMoved(from));
    h.step();
    h.drag_at(from);
    h.step();
    for i in 1..=6 {
        h.event(egui::Event::PointerMoved(
            from + egui::vec2(20.0 * i as f32, 0.0),
        ));
        h.step();
    }
    h.drop_at(from + egui::vec2(120.0, 0.0));
    h.run_steps(3);
    let wide = width(&h);
    assert!(wide > before + 80.0, "{before} -> {wide}");
    h.get_by_label("Toggle history panel").click();
    wait_for_label(&mut h, "Query history");
    assert!(close_window(&mut h));
    drop(h);

    let (mut h, _driver) = start_again(dir.path());
    assert!((width(&h) - wide).abs() < 2.0, "{} of {wide}", width(&h));
    h.get_by_label("Query history");
    h.set_size(egui::vec2(640.0, 400.0));
    h.run_steps(4);
    assert!(width(&h) < 340.0, "the explorer takes {}", width(&h));
}

#[test]
fn quitting_names_the_tab_whose_query_runs() {
    let dir = tempfile::tempdir().unwrap();
    let (mut h, _driver) = blocking_harness(&dir);
    start_blocking_run(&mut h);
    let title = h.state_mut().active_tab_for_tests().unwrap().1;
    assert!(!close_window(&mut h));
    wait_for_label(&mut h, &format!("Quit and stop the query of {title}?"));
    answer(&mut h, "Cancel");
    assert!(!is_disabled(&h, "Stop"), "it still runs");
}

#[test]
fn the_open_tabs_come_back_after_a_restart_without_running() {
    let dir = tempfile::tempdir().unwrap();
    let (mut h, _driver) = harness_with_driver(&dir);
    replace_text(&mut h, "select 'first'");
    open_orders(&mut h);
    replace_text(&mut h, "select 'second'");
    // A blank tab has nothing to bring back.
    press(&mut h, Modifiers::COMMAND, Key::T);
    h.run_steps(3);
    let first = h.state().tab_titles();
    assert_eq!(first.len(), 3, "{first:?}");
    assert!(close_window(&mut h));
    drop(h);

    let (mut h, driver) = start_again(dir.path());
    assert_eq!(h.state().tab_titles(), first[..2]);
    assert_eq!(h.state().tab_conns()[1].as_deref(), Some("c1"));
    let (_, _, text, _) = h.state_mut().active_tab_for_tests().unwrap();
    assert!(text.starts_with("select '"), "{text}");
    h.run_steps(30);
    assert!(driver.executed().is_empty(), "{:?}", driver.executed());
    assert_eq!(driver.open_connections(), 0);
    // A new tab does not repeat a restored title.
    press(&mut h, Modifiers::COMMAND, Key::T);
    h.run_steps(3);
    let titles = h.state().tab_titles();
    assert_ne!(titles[2], titles[0], "{titles:?}");
}

#[test]
fn typed_sql_survives_a_crash() {
    let dir = tempfile::tempdir().unwrap();
    let (mut h, _driver) = harness_with_script(&dir, orders_table_script());
    replace_text(&mut h, "select 'typed'");
    let file = dir.path().join("open-tabs.json");
    step_until(&mut h, "the tabs to be saved", |_| {
        std::fs::read_to_string(&file).is_ok_and(|t| t.contains("select 'typed'"))
    });
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&file).unwrap().permissions().mode();
        assert_eq!(mode & 0o077, 0, "{mode:o}");
    }
    drop(h);
    let (mut h, _driver) = start_again(dir.path());
    let (_, _, text, _) = h.state_mut().active_tab_for_tests().unwrap();
    assert_eq!(text, "select 'typed'");
}

#[test]
fn a_restored_tab_of_a_deleted_connection_keeps_its_sql() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("open-tabs.json"),
        r#"{"active":2,"tabs":[
            {"title":"kept","tab":{"Editor":{"title":"kept","conn":"gone","database":"d","text":"select 1"}}},
            {"title":"from the future","tab":{"Hologram":{}}},
            {"title":"admin","tab":{"Admin":{"conn":"gone","panel":"Users"}}}
        ]}"#,
    )
    .unwrap();
    let (mut h, _driver) = start_again(dir.path());
    assert_eq!(h.state().tab_titles(), ["kept"]);
    assert_eq!(h.state().tab_conns(), [None]);
    let (_, _, text, _) = h.state_mut().active_tab_for_tests().unwrap();
    assert_eq!(text, "select 1");
    // Another connection is there, but the text was not written for it.
    press(&mut h, Modifiers::COMMAND, Key::Enter);
    h.run_steps(5);
    assert_eq!(h.state().tab_conns(), [None]);
}

#[test]
fn a_restored_object_tab_waits_for_a_click_to_connect() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("open-tabs.json"),
        r#"{"active":0,"tabs":[
            {"title":"DDL","tab":{"Ddl":{"conn":"c1","node":{"path":["s","tables","orders"],
              "name":"orders","kind":"Table","has_children":true,"detail":null}}}},
            {"title":"after","tab":{"Editor":{"title":"after","conn":"c1","database":null,"text":"select 1"}}}
        ]}"#,
    )
    .unwrap();
    let (mut h, driver) = start_again(dir.path());
    assert_eq!(h.state().tab_titles(), ["DDL", "after"]);
    h.run_steps(20);
    assert_eq!(driver.open_connections(), 0);
    h.get_by_label("Connect and open").click();
    step_until(&mut h, "the DDL tab to open", |h| {
        h.query_by_label("Open in new editor tab").is_some()
    });
    assert_eq!(h.state().tab_titles(), ["DDL · orders", "after"]);
}

/// With more tabs than fit, the active one's title is scrolled into sight.
#[test]
fn the_active_tab_is_always_in_sight() {
    let dir = tempfile::tempdir().unwrap();
    let (mut h, _) = harness_with_driver(&dir);
    for _ in 0..20 {
        press(&mut h, Modifiers::COMMAND, Key::T);
        h.run_steps(2);
    }
    h.run_steps(3);
    let right = h.ctx.content_rect().right();
    let title = |h: &Harness<'static, SqlrApp>, at: usize| {
        let name = format!("Tab: {}", h.state().tab_titles()[at]);
        h.get_by_label(&name).rect()
    };
    let last = h.state().tab_titles().len() - 1;
    assert!(title(&h, 0).left() < 0.0, "the first one is scrolled away");
    assert!(title(&h, last).right() <= right, "{:?}", title(&h, last));
    press(&mut h, Modifiers::COMMAND, Key::Num1);
    h.run_steps(5);
    let explorer = explorer_row(&h, "fake-conn").rect().right();
    assert!(title(&h, 0).left() >= explorer, "{:?}", title(&h, 0));
}

/// A restored window starts with its tabs, and may get its saved size a frame later.
#[test]
fn the_active_tab_stays_in_sight_after_a_restart_and_in_a_narrower_window() {
    let dir = tempfile::tempdir().unwrap();
    let tab = |i: usize| {
        format!(
            r#"{{"title":"a query {i}","tab":{{"Editor":{{"title":"a query {i}","conn":"c1","database":null,"text":"select {i}"}}}}}}"#
        )
    };
    let tabs = (0..20).map(tab).collect::<Vec<_>>().join(",");
    std::fs::write(
        dir.path().join("open-tabs.json"),
        format!(r#"{{"active":12,"tabs":[{tabs}]}}"#),
    )
    .unwrap();
    let (mut h, _driver) = start_again(dir.path());
    h.run_steps(5);
    for width in [1400.0, 900.0] {
        h.set_size(egui::vec2(width, 600.0));
        h.run_steps(5);
        let title = h.get_by_label("Tab: a query 12").rect();
        let explorer = explorer_row(&h, "fake-conn").rect().right();
        assert!(title.left() >= explorer, "{width}: {title:?}");
        assert!(title.right() <= width, "{width}: {title:?}");
    }
}

/// The restored tab nobody looked at yet opens in its place, not a second one beside it.
#[test]
fn opening_what_a_restored_tab_waits_for_does_not_open_it_twice() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("open-tabs.json"),
        r#"{"active":1,"tabs":[
            {"title":"DDL","tab":{"Ddl":{"conn":"c1","node":{"path":["s","tables","orders"],
              "name":"orders","kind":"Table","has_children":true,"detail":null}}}},
            {"title":"after","tab":{"Editor":{"title":"after","conn":"c1","database":null,"text":"select 1"}}}
        ]}"#,
    )
    .unwrap();
    let (mut h, _) = harness_with_script(&dir, ddl_script());
    expand_to_orders(&mut h);
    let before = h.state().tab_titles().len();
    context_menu(&mut h, "orders", "Open DDL");
    step_until(&mut h, "the DDL tab to open", |h| {
        h.query_by_label("Open in new editor tab").is_some()
    });
    let titles = h.state().tab_titles();
    assert_eq!(titles.len(), before, "{titles:?}");
    assert_eq!(titles[0], "DDL · orders");
}

#[test]
fn an_unreadable_tabs_file_is_kept_aside() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("open-tabs.json"), "{ not json").unwrap();
    let (h, _driver) = start_again(dir.path());
    assert!(h.state().tab_titles().is_empty());
    let kept = dir.path().join("open-tabs.unreadable.json");
    assert_eq!(std::fs::read_to_string(kept).unwrap(), "{ not json");
}

#[test]
fn cmd_shift_t_reopens_a_closed_editor_tab_without_running_it() {
    let dir = tempfile::tempdir().unwrap();
    let (mut h, driver) = harness_with_driver(&dir);
    open_orders(&mut h);
    replace_text(&mut h, "select 7");
    let executed = driver.executed().len();
    press(&mut h, Modifiers::COMMAND, Key::W);
    step_until(&mut h, "the tab to close", |h| {
        h.state().tab_titles() == ["Query 1"]
    });
    press(&mut h, Modifiers::COMMAND | Modifiers::SHIFT, Key::T);
    step_until(&mut h, "the tab to reopen", |h| {
        h.state().tab_titles() == ["Query 1", "orders"]
    });
    let (_, title, text, _) = h.state_mut().active_tab_for_tests().unwrap();
    assert_eq!((title.as_str(), text.as_str()), ("orders", "select 7"));
    assert_eq!(h.state().tab_conns()[1].as_deref(), Some("c1"));
    h.run_steps(20);
    assert_eq!(driver.executed().len(), executed, "nothing ran");
    // Nothing else was closed.
    press(&mut h, Modifiers::COMMAND | Modifiers::SHIFT, Key::T);
    assert_eq!(h.state().tab_titles(), ["Query 1", "orders"]);
}

#[test]
fn reopening_a_tab_of_a_deleted_connection_says_so() {
    let dir = tempfile::tempdir().unwrap();
    let mut h = harness(&dir);
    open_orders(&mut h);
    press(&mut h, Modifiers::COMMAND, Key::W);
    step_until(&mut h, "the tab to close", |h| {
        h.state().tab_titles() == ["Query 1"]
    });
    context_menu(&mut h, "fake-conn", "Delete…");
    wait_for_label(&mut h, "Delete connection");
    h.run_steps(3);
    h.get_all_by_label("Delete").last().unwrap().click();
    step_until(&mut h, "the connection to go", |h| {
        h.state().saved_connections().is_empty()
    });
    press(&mut h, Modifiers::COMMAND | Modifiers::SHIFT, Key::T);
    let message = "The connection of the closed tab no longer exists";
    step_until(&mut h, "the toast", |h| {
        h.state().toast_texts().iter().any(|t| t == message)
    });
    assert_eq!(h.state().tab_titles(), ["Query 1"]);
}

/// The text was written for the deleted connection: it must not run on the one selected in
/// the explorer.
#[test]
fn a_query_whose_connection_was_deleted_asks_for_another_one() {
    let dir = tempfile::tempdir().unwrap();
    let (mut h, driver) = harness_with_driver(&dir);
    open_orders(&mut h);
    replace_text(&mut h, "delete from orders");
    context_menu(&mut h, "fake-conn", "Delete…");
    wait_for_label(&mut h, "Delete connection");
    h.run_steps(3);
    h.get_all_by_label("Delete").last().unwrap().click();
    step_until(&mut h, "the tab to lose its connection", |h| {
        h.state().tab_conns().iter().all(Option::is_none)
    });
    let (_, _, text, _) = h.state_mut().active_tab_for_tests().unwrap();
    assert_eq!(text, "delete from orders");
    wait_for_label(&mut h, "Read-only: this tab has no connection");
    let ran = driver.executed().len();
    press(&mut h, Modifiers::COMMAND, Key::Enter);
    let message = "The connection of this tab was deleted: choose another one";
    step_until(&mut h, "the toast", |h| {
        h.state().toast_texts().iter().any(|t| t == message)
    });
    assert_eq!(driver.executed().len(), ran);
}

#[test]
fn a_driver_without_editing_shows_the_result_read_only() {
    let dir = tempfile::tempdir().unwrap();
    let (mut h, _driver) = harness_with_script(
        &dir,
        FakeScript {
            editable: false,
            ..Default::default()
        },
    );
    open_orders(&mut h);
    wait_for_label(&mut h, "Read-only: this driver cannot edit rows");
}

#[test]
fn status_bar_add_row_adds_a_pending_row() {
    let dir = tempfile::tempdir().unwrap();
    let (mut h, _driver) = harness_with_script(&dir, orders_table_script());
    expand_to_orders(&mut h);
    double_click(&mut h, "orders");
    wait_for_label(&mut h, "No pending changes");
    h.get_by_label("Add row").click_accesskit();
    wait_for_label(&mut h, "1 pending change");
}

#[test]
fn an_opened_schema_settles_to_its_non_empty_folders_without_a_stuck_spinner() {
    let dir = tempfile::tempdir().unwrap();
    let s = NodePath::root().child("s");
    let views = node(&s, "views", NodeKind::Folder, true);
    let functions = node(&s, "functions", NodeKind::Folder, true);
    let function = node(&functions.path, "f", NodeKind::Function, false);
    let (mut h, _driver) = harness_with_script(
        &dir,
        FakeScript {
            tree: vec![views, functions, function],
            ..Default::default()
        },
    );
    h.get_by_label("Expand fake-conn").click();
    wait_for_label(&mut h, "Collapse s");
    wait_for_label(&mut h, "functions");
    h.run_steps(20);
    h.get_by_label("Expand tables");
    assert!(
        h.query_by_label("views").is_none(),
        "the empty folder shows"
    );
    assert!(h.query_by_label("Loading…").is_none(), "the spinner stayed");
}

#[test]
fn server_filter_asks_before_discarding_pending_changes() {
    let dir = tempfile::tempdir().unwrap();
    let (mut h, driver) = harness_with_script(&dir, orders_table_script());
    expand_to_orders(&mut h);
    double_click(&mut h, "orders");
    wait_for_label(&mut h, "20");
    double_click(&mut h, "10");
    h.event(egui::Event::Text("15".into()));
    h.run_steps(2);
    press(&mut h, Modifiers::NONE, Key::Enter);
    wait_for_label(&mut h, "1 pending change");
    let runs = driver.executed().len();
    // The WHERE field has only a hint: it is the last empty text input on screen (the
    // explorer's filter comes earlier).
    let field = h
        .get_all(
            egui_kittest::kittest::By::new()
                .role(egui::accesskit::Role::TextInput)
                .value(""),
        )
        .last()
        .expect("the WHERE field");
    field.click();
    h.run_steps(2);
    h.event(egui::Event::Text("id > 1".into()));
    h.run_steps(2);
    press(&mut h, Modifiers::NONE, Key::Enter);
    h.run_steps(5);
    wait_for_label(&mut h, "Discard 1 pending change and filter?");
    assert_eq!(driver.executed().len(), runs, "nothing re-ran yet");
    h.get_by_label("Filter").click_accesskit();
    step_until(&mut h, "the filtered query", |_| {
        driver.executed().iter().any(|s| s.contains("id > 1"))
    });
    wait_for_label(&mut h, "No pending changes");
}

#[test]
fn a_failed_server_filter_keeps_the_previous_result_and_shows_the_error() {
    let dir = tempfile::tempdir().unwrap();
    let (mut h, _driver) = harness_with_script(
        &dir,
        FakeScript {
            fail_matching: Some("boom".into()),
            ..orders_table_script()
        },
    );
    expand_to_orders(&mut h);
    double_click(&mut h, "orders");
    wait_for_label(&mut h, "20");
    let field = h
        .get_all(
            egui_kittest::kittest::By::new()
                .role(egui::accesskit::Role::TextInput)
                .value(""),
        )
        .last()
        .expect("the WHERE field");
    field.click();
    h.run_steps(2);
    h.event(egui::Event::Text("boom > 1".into()));
    h.run_steps(2);
    press(&mut h, Modifiers::NONE, Key::Enter);
    wait_for_label(&mut h, "Remove filter");
    // The rows of the previous result are still there, and the filter text can be edited.
    h.get_by_label("20");
    assert!(
        h.query_by_label("Query failed").is_none(),
        "the error panel did not replace the grid"
    );
}

/// The WHERE field above the grid, by its place: it has only a hint.
fn filter_rows(h: &mut Harness<'static, SqlrApp>, condition: &str) {
    h.get_all(
        egui_kittest::kittest::By::new()
            .role(egui::accesskit::Role::TextInput)
            .value(""),
    )
    .last()
    .expect("the WHERE field")
    .click();
    h.run_steps(2);
    h.event(egui::Event::Text(condition.into()));
    h.run_steps(2);
    press(h, Modifiers::NONE, Key::Enter);
}

#[test]
fn the_keyboard_goes_on_sorting_what_the_server_sorted() {
    let dir = tempfile::tempdir().unwrap();
    let (mut h, driver) = harness_with_driver(&dir);
    open_orders(&mut h);
    h.get_by_label("7").click();
    h.run_steps(3);
    for order in ["ORDER BY", "DESC"] {
        press(&mut h, Modifiers::COMMAND | Modifiers::ALT, Key::S);
        step_until(&mut h, order, |_| {
            driver.executed().last().is_some_and(|s| s.contains(order))
        });
        wait_for_label(&mut h, "200 rows (more available)");
        h.run_steps(3);
    }
}

#[test]
fn a_filter_keeps_the_sort_and_the_focus() {
    let dir = tempfile::tempdir().unwrap();
    let (mut h, driver) = harness_with_script(&dir, orders_table_script());
    expand_to_orders(&mut h);
    double_click(&mut h, "orders");
    wait_for_label(&mut h, "20");
    // Every row is here, so the header sorts them without asking the server.
    h.get_by_label("total").click();
    h.run_steps(5);
    filter_rows(&mut h, "id > 0");
    step_until(&mut h, "the filtered and sorted query", |_| {
        driver
            .executed()
            .iter()
            .any(|s| s.contains("id > 0") && s.contains("ORDER BY") && s.contains("total"))
    });
    h.run_steps(10);
    // The field is still the one being typed in.
    h.event(egui::Event::Text(" AND id < 9".into()));
    h.run_steps(3);
    assert!(h.query_all_by_value("id > 0 AND id < 9").next().is_some());
}

#[test]
fn a_failed_filter_leaves_the_caret_in_the_field() {
    let dir = tempfile::tempdir().unwrap();
    let (mut h, _driver) = harness_with_script(
        &dir,
        FakeScript {
            fail_matching: Some("boom".into()),
            ..orders_table_script()
        },
    );
    expand_to_orders(&mut h);
    double_click(&mut h, "orders");
    wait_for_label(&mut h, "20");
    filter_rows(&mut h, "boom");
    wait_for_label(&mut h, "Remove filter");
    h.event(egui::Event::Text("s".into()));
    h.run_steps(3);
    assert!(h.query_all_by_value("booms").next().is_some());
}

/// PostgreSQL returns an updated row after the others: on a large table it would leave the
/// page the user is on.
#[test]
fn a_changed_row_stays_in_place_after_apply() {
    for (moves, sql) in [
        (
            true,
            "SELECT * FROM (\nselect * from \"orders\"\n) sqlr_q ORDER BY \"id\" NULLS LAST",
        ),
        (false, "select * from \"orders\""),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let (mut h, driver) = harness_with_script(
            &dir,
            FakeScript {
                updates_move_rows: moves,
                ..orders_table_script()
            },
        );
        type_total(&mut h, true);
        let before = selects(&driver);
        h.get_by_label("Apply").click();
        step_until(&mut h, "the rerun", |_| selects(&driver) > before);
        let last = driver
            .executed()
            .into_iter()
            .rfind(|s| s.to_lowercase().starts_with("select"));
        assert_eq!(last.unwrap().to_lowercase(), sql.to_lowercase());
        wait_for_label(&mut h, "No pending changes");
    }
}

/// The grid must not go on showing a value the rollback undid.
#[test]
fn a_rollback_reads_the_changed_table_again() {
    let dir = tempfile::tempdir().unwrap();
    let (mut h, driver) = harness_with_script(&dir, orders_table_script());
    type_total(&mut h, true);
    h.get_by_value("Auto-commit").click();
    h.run_steps(5);
    h.get_by_label_contains("Manual commit").click();
    h.run_steps(5);
    let before = selects(&driver);
    h.get_by_label("Apply").click();
    step_until(&mut h, "the rerun", |_| selects(&driver) > before);
    wait_for_label(&mut h, "No pending changes");
    let before = selects(&driver);
    h.get_by_label("Rollback").click();
    step_until(&mut h, "the rows read again", |_| selects(&driver) > before);
    h.run_steps(20);
    assert_eq!(selects(&driver), before + 1, "once");
    assert!(
        is_disabled(&h, "Commit"),
        "no transaction was opened for it"
    );
    assert!(h.query_by_label("Rolled back").is_none());
}

#[test]
fn undoing_the_edit_that_failed_drops_its_error() {
    // The button gives the keyboard back to the grid.
    for by_key in [true, false] {
        let dir = tempfile::tempdir().unwrap();
        let (mut h, _driver) = harness_with_script(
            &dir,
            FakeScript {
                fail_matching: Some("UPDATE".into()),
                ..orders_table_script()
            },
        );
        type_total(&mut h, true);
        if by_key {
            press(&mut h, Modifiers::COMMAND, Key::S);
        } else {
            h.get_by_label("Apply").click();
        }
        wait_for_label(&mut h, "Nothing was applied");
        press(&mut h, Modifiers::COMMAND, Key::Z);
        wait_for_label(&mut h, "No pending changes");
        h.run_steps(3);
        assert!(h.query_by_label("Nothing was applied").is_none());
    }
}

#[test]
fn server_filter_reruns_the_statement() {
    let dir = tempfile::tempdir().unwrap();
    let (mut h, driver) = harness_with_script(&dir, orders_table_script());
    expand_to_orders(&mut h);
    double_click(&mut h, "orders");
    wait_for_label(&mut h, "20");
    let field = h
        .get_all(
            egui_kittest::kittest::By::new()
                .role(egui::accesskit::Role::TextInput)
                .value(""),
        )
        .last()
        .expect("the WHERE field");
    field.click();
    h.run_steps(2);
    h.event(egui::Event::Text("total > 10".into()));
    h.run_steps(2);
    press(&mut h, Modifiers::NONE, Key::Enter);
    step_until(&mut h, "the filtered query", |_| {
        driver
            .executed()
            .iter()
            .any(|sql| sql.contains("total > 10"))
    });
}

#[test]
fn result_without_origins_explains_why_it_is_read_only() {
    let dir = tempfile::tempdir().unwrap();
    let (mut h, _driver) = harness_with_script(
        &dir,
        FakeScript {
            editable: true,
            ..Default::default()
        },
    );
    open_orders(&mut h);
    replace_text(&mut h, "select count(*) from orders");
    press(&mut h, Modifiers::COMMAND, Key::Enter);
    wait_for_label(&mut h, "Read-only: computed columns");
}

#[test]
fn a_read_only_session_does_not_offer_to_open_the_table_to_edit_it() {
    let dir = tempfile::tempdir().unwrap();
    let script = FakeScript {
        editable: true,
        ..Default::default()
    };
    let (mut h, _driver) = harness_with_script(&dir, script);
    open_orders(&mut h);
    wait_for_label(&mut h, "Open table to edit");
    h.get_by_label("Read-only").click();
    wait_for_label(&mut h, "Read-only: session is read-only");
    assert!(h.query_by_label("Open table to edit").is_none());
}

#[test]
fn a_script_with_a_failure_brings_its_error_forward() {
    let dir = tempfile::tempdir().unwrap();
    let (mut h, _driver) = harness_with_script(
        &dir,
        FakeScript {
            fail_matching: Some("boom".into()),
            ..Default::default()
        },
    );
    open_orders(&mut h);
    replace_text(&mut h, "select 1; select boom;");
    press(&mut h, Modifiers::COMMAND | Modifiers::SHIFT, Key::Enter);
    wait_for_label(&mut h, "Output (1 error)");
    h.run_steps(3);
    h.get_by_label_contains("Statement 2:");
}

/// The error of a long script is in sight, not below the lines of what went well.
#[test]
fn the_error_of_a_long_script_is_in_sight() {
    let dir = tempfile::tempdir().unwrap();
    let (mut h, _driver) = harness_with_script(
        &dir,
        FakeScript {
            fail_matching: Some("boom".into()),
            ..Default::default()
        },
    );
    open_orders(&mut h);
    replace_text(&mut h, &format!("{}select boom;", "select 1;\n".repeat(60)));
    press(&mut h, Modifiers::COMMAND | Modifiers::SHIFT, Key::Enter);
    wait_for_label(&mut h, "Output (1 error)");
    h.run_steps(60);
    h.get_by_label_contains("Statement 61:");
}

#[test]
fn running_without_a_connection_opens_the_list_to_choose_one() {
    let dir = tempfile::tempdir().unwrap();
    let (deps, _driver) = deps_with(dir.path(), FakeScript::default());
    // Two connections: no obvious one to take.
    let other = ConnectionConfig {
        id: "c2".into(),
        name: "other-conn".into(),
        driver: "fake".into(),
        group: None,
        color: None,
        values: Default::default(),
        profile: None,
        save_secrets: true,
        agent_access: Default::default(),
    };
    deps.repo.save(&other, &Secrets::default()).unwrap();
    let app = SqlrApp::new(deps, &egui::Context::default());
    let mut h = Harness::builder()
        .with_size((1400.0, 900.0))
        .with_step_dt(0.01)
        .build_ui_state(|ui, app: &mut SqlrApp| app.ui(ui), app);
    h.run_steps(2);
    h.key_press_modifiers(Modifiers::COMMAND, Key::T);
    h.run_steps(2);
    replace_text(&mut h, "select 1");
    press(&mut h, Modifiers::COMMAND, Key::Enter);
    wait_for_label(&mut h, "New connection…");
}

#[test]
fn messages_tab_lists_statements() {
    let dir = tempfile::tempdir().unwrap();
    let (mut h, _driver) = harness_with_driver(&dir);
    open_orders(&mut h);
    h.get_by_label("Messages").click();
    h.run_steps(2);
    h.get_by_label_contains("SELECT * FROM orders · 200 rows (more available)");
    replace_text(&mut h, "select 1; select 2;");
    press(&mut h, Modifiers::COMMAND | Modifiers::SHIFT, Key::Enter);
    step_until(&mut h, "the script", |h| {
        h.query_by_label("Result 2").is_some()
    });
    h.get_by_label("Messages").click();
    h.run_steps(2);
    h.get_by_label_contains("select 1 · 200 rows");
    h.get_by_label_contains("select 2 · 200 rows");
    h.get_by_label("Copy");
}

#[test]
fn export_dialog_writes_file() {
    let dir = tempfile::tempdir().unwrap();
    let (mut h, _driver) = harness_with_driver(&dir);
    let path = dir.path().join("orders.csv");
    h.state_mut().set_file_dialog_answer(Some(path.clone()));
    open_orders(&mut h);
    h.get_by_label("Export…").click();
    h.run_steps(2);
    h.get_by_label("Whole result (re-run)");
    h.get_by_label("Export").click();
    h.run_steps(2);
    step_until(&mut h, "the export", |_| path.exists());
    wait_for_label(&mut h, "Exported 1200 rows to orders.csv");
    let opened = Arc::new(parking_lot::Mutex::new(None));
    let seen = opened.clone();
    h.state_mut()
        .set_folder_opener(move |folder| *seen.lock() = Some(folder.to_path_buf()));
    h.get_by_label("Show in folder").click();
    h.run_steps(3);
    assert_eq!(opened.lock().as_deref(), path.parent());
    let text = std::fs::read_to_string(&path).unwrap();
    assert_eq!(text.lines().count(), 1201);
    assert_eq!(text.lines().next(), Some("n"));
}

#[test]
fn export_of_a_writing_statement_offers_only_loaded_rows() {
    let dir = tempfile::tempdir().unwrap();
    let (mut h, driver) = harness_with_driver(&dir);
    let path = dir.path().join("out.csv");
    h.state_mut().set_file_dialog_answer(Some(path.clone()));
    expand_to_orders(&mut h);
    double_click(&mut h, "orders");
    wait_for_label(&mut h, "Export…");
    replace_text(&mut h, "INSERT INTO t VALUES (1) RETURNING *");
    press(&mut h, Modifiers::COMMAND, Key::Enter);
    step_until(&mut h, "the INSERT", |_| {
        driver
            .executed()
            .last()
            .is_some_and(|s| s.starts_with("INSERT"))
    });
    wait_for_label(&mut h, "200 rows (more available)");
    h.get_by_label("Export…").click();
    h.run_steps(2);
    h.get_by_label("Loaded rows (200)");
    assert!(h.query_by_label("Whole result (re-run)").is_none());
    let runs = driver.executed().len();
    h.get_by_label("Export").click_accesskit();
    step_until(&mut h, "the export", |_| path.exists());
    assert_eq!(
        driver.executed().len(),
        runs,
        "the INSERT did not run again"
    );
}

#[test]
fn export_of_a_complete_result_defaults_to_loaded_rows() {
    let dir = tempfile::tempdir().unwrap();
    let (mut h, driver) = harness_with_script(&dir, orders_table_script());
    let path = dir.path().join("orders.csv");
    h.state_mut().set_file_dialog_answer(Some(path.clone()));
    expand_to_orders(&mut h);
    double_click(&mut h, "orders");
    wait_for_label(&mut h, "2 rows");
    h.get_by_label("Export…").click();
    h.run_steps(2);
    // Offered, with the note that it runs on another session; not the default.
    assert!(h.query_by_label_contains("separate session").is_none());
    h.get_by_label("Whole result (re-run)").click_accesskit();
    h.run_steps(2);
    h.get_by_label_contains("separate session");
    h.get_by_label("Loaded rows (2)").click_accesskit();
    h.run_steps(2);
    assert!(h.query_by_label_contains("separate session").is_none());
    let runs = driver.executed().len();
    h.get_by_label("Export").click_accesskit();
    step_until(&mut h, "the export", |_| path.exists());
    assert_eq!(
        driver.executed().len(),
        runs,
        "the loaded rows were written"
    );
}

/// A computed column refuses a value, so a script with it would not run.
#[test]
fn inserts_leave_out_a_computed_column() {
    let dir = tempfile::tempdir().unwrap();
    let mut script = orders_table_script();
    script.tables[0].columns[1].generated = true;
    let (mut h, _driver) = harness_with_script(&dir, script);
    let path = dir.path().join("orders.sql");
    h.state_mut().set_file_dialog_answer(Some(path.clone()));
    expand_to_orders(&mut h);
    double_click(&mut h, "orders");
    wait_for_label(&mut h, "2 rows");
    h.get_by_label("Export…").click();
    h.run_steps(2);
    h.get_all_by_role(egui::accesskit::Role::ComboBox)
        .find(|n| n.value().as_deref() == Some("CSV"))
        .expect("the format")
        .click_accesskit();
    wait_for_label(&mut h, "SQL INSERT");
    h.get_by_label("SQL INSERT").click();
    wait_for_label(&mut h, "Left out");
    h.get_by_label("Export").click_accesskit();
    step_until(&mut h, "the export", |_| path.exists());
    assert_eq!(
        std::fs::read_to_string(&path).unwrap(),
        "INSERT INTO \"s\".\"orders\" (\"id\") VALUES (1);\n\
         INSERT INTO \"s\".\"orders\" (\"id\") VALUES (2);\n"
    );
}

/// The file can be read before the server has described the table.
#[test]
fn an_import_maps_the_columns_when_the_table_is_described_last() {
    let dir = tempfile::tempdir().unwrap();
    let gate = std::sync::Arc::new(tokio::sync::Semaphore::new(0));
    let script = FakeScript {
        describe_gate: Some(gate.clone()),
        ..orders_table_script()
    };
    let (mut h, _driver) = harness_with_script(&dir, script);
    let path = dir.path().join("in.csv");
    std::fs::write(&path, "ID,Total\n7,70\n8,80\n").unwrap();
    h.state_mut().set_file_dialog_answer(Some(path));
    expand_to_orders(&mut h);
    context_menu_sub(&mut h, "orders", "Import/Export", "Import data…");
    h.get_by_label("Choose file…").click();
    wait_for_label(&mut h, "80");
    // Beside the mapping and beside the button.
    step_until(&mut h, "the wait for the columns", |h| {
        h.query_all_by_label("Reading the table's columns…").count() == 2
    });
    assert!(h.query_by_label("Map at least one column").is_none());
    gate.add_permits(10);
    wait_for_label(&mut h, "Table column");
    h.get_by_label("Run import").click_accesskit();
    wait_for_label(&mut h, "Read 2 rows, wrote 2, rejected 0");
}

#[test]
fn an_import_tells_that_the_table_could_not_be_described() {
    let dir = tempfile::tempdir().unwrap();
    let script = FakeScript {
        tables: Vec::new(),
        ..orders_table_script()
    };
    let (mut h, _driver) = harness_with_script(&dir, script);
    let path = dir.path().join("in.csv");
    std::fs::write(&path, "ID,Total\n7,70\n8,80\n").unwrap();
    h.state_mut().set_file_dialog_answer(Some(path));
    expand_to_orders(&mut h);
    context_menu_sub(&mut h, "orders", "Import/Export", "Import data…");
    h.get_by_label("Choose file…").click();
    wait_for_label(&mut h, "80");
    wait_for_label(
        &mut h,
        "The table's columns could not be read: no such table",
    );
}

#[test]
fn explorer_import_runs_with_a_mapping() {
    let dir = tempfile::tempdir().unwrap();
    let script = orders_table_script();
    let (mut h, driver) = harness_with_script(&dir, script);
    let path = dir.path().join("in.csv");
    std::fs::write(&path, "ID,Total,extra\n7,70,x\n8,80,y\n").unwrap();
    h.state_mut().set_file_dialog_answer(Some(path));
    expand_to_orders(&mut h);
    context_menu_sub(&mut h, "orders", "Import/Export", "Import data…");
    h.get_by_label("Choose file…").click();
    // The preview shows the file's rows; columns are mapped by name.
    wait_for_label(&mut h, "80");
    h.get_by_label("Run import").click_accesskit();
    wait_for_label(&mut h, "Read 2 rows, wrote 2, rejected 0");
    let inserts: Vec<_> = driver
        .executed_with()
        .into_iter()
        .filter(|(sql, _)| sql.starts_with("INSERT"))
        .collect();
    assert_eq!(inserts.len(), 2);
    assert_eq!(
        inserts[0].0,
        "INSERT INTO \"s\".\"orders\" (\"id\", \"total\") VALUES (?, ?)"
    );
    assert_eq!(
        inserts[1].1,
        vec![sqlr_core::Value::Int(8), sqlr_core::Value::Int(80)]
    );
}

/// The form is taller than the window: what became of the import is not left below it.
#[test]
fn an_import_brings_its_outcome_into_view() {
    let dir = tempfile::tempdir().unwrap();
    let (mut h, _driver) = harness_with_script(&dir, orders_table_script());
    let path = dir.path().join("in.csv");
    std::fs::write(&path, "id,total\n7,70\n8,80\n").unwrap();
    h.state_mut().set_file_dialog_answer(Some(path));
    expand_to_orders(&mut h);
    context_menu_sub(&mut h, "orders", "Import/Export", "Import data…");
    h.get_by_label("Choose file…").click();
    wait_for_label(&mut h, "80");
    h.set_size(egui::vec2(1000.0, 560.0));
    h.run_steps(3);
    h.get_by_label("Run import").click_accesskit();
    wait_for_label(&mut h, "Read 2 rows, wrote 2, rejected 0");
    h.run_steps(60);
    let outcome = h.get_by_label("Read 2 rows, wrote 2, rejected 0").rect();
    let footer = h.get_by_label("Close").rect();
    assert!(outcome.bottom() <= footer.top(), "{outcome:?} {footer:?}");
}

/// A column the table cannot fill by itself is named before the server refuses the rows.
#[test]
fn import_warns_about_a_column_that_needs_a_value() {
    let dir = tempfile::tempdir().unwrap();
    let (mut h, _driver) = harness_with_script(&dir, orders_table_script());
    let path = dir.path().join("in.csv");
    std::fs::write(&path, "number,total\n7,70\n").unwrap();
    h.state_mut().set_file_dialog_answer(Some(path));
    expand_to_orders(&mut h);
    context_menu_sub(&mut h, "orders", "Import/Export", "Import data…");
    h.get_by_label("Choose file…").click();
    wait_for_label(
        &mut h,
        "id needs a value and has no default: map a column to it, or the table may refuse the rows.",
    );
}

#[test]
fn import_asks_first_when_the_profile_confirms_writes() {
    let dir = tempfile::tempdir().unwrap();
    let (deps, driver) = deps_with(dir.path(), orders_table_script());
    let mut cfg = deps.repo.list().unwrap().remove(0);
    cfg.profile = Some("production".into());
    deps.repo.save(&cfg, &Secrets::default()).unwrap();
    let app = SqlrApp::new(deps, &egui::Context::default());
    let mut h = Harness::builder()
        .with_size((1400.0, 900.0))
        .with_step_dt(0.01)
        .build_ui_state(|ui, app: &mut SqlrApp| app.ui(ui), app);
    // Editor scenarios explicitly open their initial query; startup shows the homepage.
    h.run_steps(2);
    h.key_press_modifiers(egui::Modifiers::COMMAND, egui::Key::T);
    h.run_steps(2);
    let path = dir.path().join("in.csv");
    std::fs::write(&path, "id,total\n7,70\n8,80\n").unwrap();
    h.state_mut().set_file_dialog_answer(Some(path));
    expand_to_orders(&mut h);
    context_menu_sub(&mut h, "orders", "Import/Export", "Import data…");
    h.get_by_label("Choose file…").click();
    wait_for_label(&mut h, "80");
    h.get_by_label("Run import").click_accesskit();
    wait_for_label(
        &mut h,
        "Insert the file's rows into orders? The profile confirms writes.",
    );
    h.run_steps(5);
    assert!(
        !driver.executed().iter().any(|s| s.starts_with("INSERT")),
        "nothing is written before the answer"
    );
    h.get_by_label("Import").click_accesskit();
    wait_for_label(&mut h, "Read 2 rows, wrote 2, rejected 0");
}

/// With many columns the button is far below the place of the message.
#[test]
fn a_failed_import_shows_its_message_in_a_scrolled_dialog() {
    let dir = tempfile::tempdir().unwrap();
    let (mut h, _driver) = harness_with_script(&dir, orders_table_script());
    let input = dir.path().join("in.csv");
    let extra: Vec<String> = (0..40).map(|i| format!("extra{i}")).collect();
    let commas = ",".repeat(extra.len());
    std::fs::write(
        &input,
        format!("id,total,{}\nabc,80{commas}\n", extra.join(",")),
    )
    .unwrap();
    h.state_mut().set_file_dialog_answer(Some(input));
    expand_to_orders(&mut h);
    context_menu_sub(&mut h, "orders", "Import/Export", "Import data…");
    h.get_by_label("Choose file…").click();
    wait_for_label(&mut h, "abc");
    h.get_by_label("Skip bad rows and report them")
        .scroll_to_me();
    h.run_steps(30);
    h.get_by_label("Run import").click_accesskit();
    step_until(&mut h, "the error", |h| {
        h.query_by_label_contains("nothing was written").is_some()
    });
    h.run_steps(60);
    let message = h.get_by_label_contains("nothing was written").rect();
    let title = h.get_by_label("Import into orders").rect();
    assert!(
        message.top() > title.bottom(),
        "{message:?} under {title:?}"
    );
}

#[test]
fn import_saves_its_rejected_rows() {
    let dir = tempfile::tempdir().unwrap();
    let (mut h, _driver) = harness_with_script(&dir, orders_table_script());
    let input = dir.path().join("in.csv");
    std::fs::write(&input, "id,total\n7,70\nabc,80\n").unwrap();
    h.state_mut().set_file_dialog_answer(Some(input));
    expand_to_orders(&mut h);
    context_menu_sub(&mut h, "orders", "Import/Export", "Import data…");
    h.get_by_label("Choose file…").click();
    wait_for_label(&mut h, "abc");
    h.get_by_label("Skip bad rows and report them")
        .click_accesskit();
    h.run_steps(2);
    h.get_by_label("Run import").click_accesskit();
    wait_for_label(&mut h, "Read 2 rows, wrote 1, rejected 1");
    h.run_steps(2);
    let saved = dir.path().join("rejected.csv");
    h.state_mut().set_file_dialog_answer(Some(saved.clone()));
    h.get_by_label("Save rejected rows…").click_accesskit();
    wait_for_label(
        &mut h,
        &format!("Saved the rejected rows to {}", saved.display()),
    );
    let text = std::fs::read_to_string(&saved).unwrap();
    // The engine's file: line, reason and the source values, ready to fix and import again.
    let mut lines = text.lines();
    assert_eq!(lines.next(), Some("line,reason,id,total"), "{text}");
    let row = lines.next().unwrap_or_default();
    assert!(row.starts_with("3,") && row.ends_with(",abc,80"), "{text}");
    assert_eq!(lines.next(), None, "{text}");
}

/// Renders the configuration windows to `docs/media/screenshots/` (needs a GPU adapter):
/// `cargo test -p sqlr-app --test smoke config_screenshots -- --ignored`.
#[test]
#[ignore = "writes screenshots; needs a wgpu adapter"]
fn config_screenshots() {
    let out = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/media/screenshots");
    std::fs::create_dir_all(&out).unwrap();
    render_config_screens(&out, ThemePref::Dark, "dark");
    render_config_screens(&out, ThemePref::Light, "light");
}

fn render_config_screens(out: &std::path::Path, theme: ThemePref, suffix: &str) {
    let dir = tempfile::tempdir().unwrap();
    let (mut deps, _) = deps_with(dir.path(), FakeScript::default());
    deps.settings.theme = theme;
    let app = SqlrApp::new(deps, &egui::Context::default());
    let mut h = Harness::builder()
        .with_size((1400.0, 900.0))
        .with_step_dt(0.01)
        .build_ui_state(|ui, app: &mut SqlrApp| app.ui(ui), app);
    // Editor scenarios explicitly open their initial query; startup shows the homepage.
    h.run_steps(2);
    h.key_press_modifiers(egui::Modifiers::COMMAND, egui::Key::T);
    sqlr_ui::theme::install_fonts(&h.ctx, &[]);
    h.run_steps(2);

    h.get_by_label("File").click();
    h.run_steps(2);
    h.get_by_label_contains("Settings…").click();
    h.run_steps(5);
    h.event(egui::Event::PointerMoved(egui::pos2(1390.0, 890.0)));
    h.run_steps(2);
    h.render()
        .expect("render")
        .save(out.join(format!("config-settings-{suffix}.png")))
        .unwrap();
    h.get_by_label("Cancel").click();
    h.run_steps(3);

    h.get_by_label("File").click();
    h.run_steps(2);
    h.get_by_label("New connection…").click();
    h.run_steps(5);
    h.event(egui::Event::PointerMoved(egui::pos2(1390.0, 890.0)));
    h.run_steps(2);
    h.render()
        .expect("render")
        .save(out.join(format!("config-connection-{suffix}.png")))
        .unwrap();
    h.get_by_label("Cancel").click();
    h.run_steps(3);

    h.get_by_label("File").click();
    h.run_steps(2);
    h.get_by_label("Connection profiles…").click();
    h.run_steps(5);
    h.event(egui::Event::PointerMoved(egui::pos2(1390.0, 890.0)));
    h.run_steps(2);
    h.render()
        .expect("render")
        .save(out.join(format!("config-profiles-{suffix}.png")))
        .unwrap();
}

/// Renders the main window in both themes to `docs/media/screenshots/` (needs a GPU adapter):
/// `cargo test -p sqlr-app --test smoke screenshots -- --ignored`.
#[test]
#[ignore = "writes screenshots; needs a wgpu adapter"]
fn screenshots() {
    let out = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/media/screenshots");
    std::fs::create_dir_all(&out).unwrap();
    for (name, pref) in [("dark", ThemePref::Dark), ("light", ThemePref::Light)] {
        let dir = tempfile::tempdir().unwrap();
        let (mut deps, _) = deps_with(dir.path(), FakeScript::default());
        deps.settings.theme = pref;
        let app = SqlrApp::new(deps, &egui::Context::default());
        let mut h = Harness::builder()
            .with_size((1400.0, 860.0))
            .with_step_dt(0.01)
            .build_ui_state(|ui, app: &mut SqlrApp| app.ui(ui), app);
        // Editor scenarios explicitly open their initial query; startup shows the homepage.
        h.run_steps(2);
        h.key_press_modifiers(egui::Modifiers::COMMAND, egui::Key::T);
        sqlr_ui::theme::install_fonts(&h.ctx, &[]);
        h.run_steps(2);
        open_orders(&mut h);
        replace_text(
            &mut h,
            "-- Orders of the last week\nSELECT o.id, o.total, 'paid' AS state\nFROM orders o\nWHERE o.total > 100\n  AND o.created_at > now() - interval '7 days'\nORDER BY o.total DESC;",
        );
        // The tree row and the result both carry the name: take the first (the tree).
        h.get_all_by_label("orders")
            .next()
            .expect("the orders row")
            .click();
        h.run_steps(60);
        let image = h.render().expect("render");
        image.save(out.join(format!("main-{name}.png"))).unwrap();
    }
}

/// Renders the editor (line numbers, statement tint, a selected statement) in both themes to
/// `docs/media/screenshots/editing-{dark,light}.png` (needs a GPU adapter):
/// `cargo test -p sqlr-app --test smoke editing_screenshots -- --ignored`.
#[test]
#[ignore = "writes screenshots; needs a wgpu adapter"]
fn editing_screenshots() {
    let out = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/media/screenshots");
    std::fs::create_dir_all(&out).unwrap();
    for (name, pref) in [("dark", ThemePref::Dark), ("light", ThemePref::Light)] {
        let dir = tempfile::tempdir().unwrap();
        let (mut deps, _) = deps_with(dir.path(), FakeScript::default());
        deps.settings.theme = pref;
        let app = SqlrApp::new(deps, &egui::Context::default());
        let mut h = Harness::builder()
            .with_size((1400.0, 860.0))
            .with_step_dt(0.01)
            .build_ui_state(|ui, app: &mut SqlrApp| app.ui(ui), app);
        // Editor scenarios explicitly open their initial query; startup shows the homepage.
        h.run_steps(2);
        h.key_press_modifiers(egui::Modifiers::COMMAND, egui::Key::T);
        sqlr_ui::theme::install_fonts(&h.ctx, &[]);
        h.run_steps(2);
        open_orders(&mut h);
        replace_text(
            &mut h,
            "-- Weekly revenue\nSELECT date_trunc('week', o.created_at) AS week,\n       count(*) AS orders,\n       sum(o.total) AS revenue\nFROM orders o\nWHERE o.status = 'paid'\nGROUP BY 1\nORDER BY 1;\n\n-- Follow-up: the biggest orders\nSELECT o.id, o.total\nFROM orders o\nORDER BY o.total DESC\nLIMIT 20;",
        );
        h.run_steps(10);
        let image = h.render().expect("render");
        image.save(out.join(format!("editing-{name}.png"))).unwrap();
    }
}

/// Renders the shell (toolbar, chip, breadcrumb, status bar and a toast) in both themes to
/// `docs/media/screenshots/shell-{dark,light}.png` (needs a GPU adapter):
/// `cargo test -p sqlr-app --test smoke shell_screenshots -- --ignored`.
#[test]
#[ignore = "writes screenshots; needs a wgpu adapter"]
fn shell_screenshots() {
    let out = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/media/screenshots");
    std::fs::create_dir_all(&out).unwrap();
    for (name, pref) in [("dark", ThemePref::Dark), ("light", ThemePref::Light)] {
        let dir = tempfile::tempdir().unwrap();
        let (mut deps, _) = deps_with(dir.path(), FakeScript::default());
        deps.settings.theme = pref;
        deps.startup_notice = Some("Could not read connection folders: permission denied".into());
        let app = SqlrApp::new(deps, &egui::Context::default());
        let mut h = Harness::builder()
            .with_size((1400.0, 860.0))
            .with_step_dt(0.01)
            .build_ui_state(|ui, app: &mut SqlrApp| app.ui(ui), app);
        // Editor scenarios explicitly open their initial query; startup shows the homepage.
        h.run_steps(2);
        h.key_press_modifiers(egui::Modifiers::COMMAND, egui::Key::T);
        sqlr_ui::theme::install_fonts(&h.ctx, &[]);
        h.run_steps(2);
        open_orders(&mut h);
        replace_text(
            &mut h,
            "-- Orders of the last week\nSELECT o.id, o.total\nFROM orders o\nWHERE o.total > 100;",
        );
        h.run_steps(60);
        let image = h.render().expect("render");
        image.save(out.join(format!("shell-{name}.png"))).unwrap();
    }
}

#[test]
fn toolbar_button_shows_a_single_tooltip() {
    let dir = tempfile::tempdir().unwrap();
    let mut h = harness(&dir);
    open_orders(&mut h);
    h.run_steps(100);
    h.get_by_label("Run").hover();
    h.run_steps(100);
    // The button plus its one tooltip; a second tooltip would duplicate "Run".
    assert_eq!(
        h.get_all_by_label("Run").count(),
        1,
        "the toolbar button stacks two tooltips"
    );
}

#[test]
fn completion_uses_the_tabs_database() {
    let dir = tempfile::tempdir().unwrap();
    let column = |name: &str| CatalogColumn {
        name: name.into(),
        type_name: "int4".into(),
    };
    let (mut h, _driver) = harness_with_script(
        &dir,
        FakeScript {
            tree: vec![node(&NodePath::root(), "other", NodeKind::Database, true)],
            databases: vec!["other".into()],
            own_database: Some("s".into()),
            default_schemas: vec!["s".into()],
            database_is_schema: true,
            catalog: vec![
                SchemaCatalog {
                    routines: Vec::new(),
                    schema: "s".into(),
                    relations: vec![CatalogRelation {
                        name: "orders".into(),
                        kind: RelationKind::Table,
                        columns: vec![column("id"), column("total")],
                    }],
                },
                SchemaCatalog {
                    routines: Vec::new(),
                    schema: "other".into(),
                    relations: vec![CatalogRelation {
                        name: "orders".into(),
                        kind: RelationKind::Table,
                        columns: vec![column("id"), column("other_total")],
                    }],
                },
            ],
            ..Default::default()
        },
    );
    h.get_by_label("Expand fake-conn").click();
    wait_for_label(&mut h, "other");
    context_menu(&mut h, "other", "New query");

    // Ctrl+Space lists the tables of the database the tab runs on, not the connection's own.
    focus_editor_end(&mut h);
    type_text(&mut h, "select * from ");
    press(&mut h, Modifiers::CTRL, Key::Space);
    step_until(&mut h, "the tab database's tables", |h| {
        h.query_by_label_contains("orders").is_some()
    });
    // Ctrl+Space toggles: the second press closes the popup, the third reopens it.
    press(&mut h, Modifiers::CTRL, Key::Space);
    assert!(
        h.query_by_label_contains("orders").is_none(),
        "the second Ctrl+Space closes the popup"
    );
    press(&mut h, Modifiers::CTRL, Key::Space);
    step_until(&mut h, "the reopened table list", |h| {
        h.query_by_label_contains("orders").is_some()
    });
    press(&mut h, Modifiers::NONE, Key::Escape);

    // Columns after an alias resolve in that database too.
    replace_text(&mut h, "select * from orders as p");
    focus_editor_end(&mut h);
    press(&mut h, Modifiers::NONE, Key::Home);
    for _ in 0..7 {
        press(&mut h, Modifiers::NONE, Key::ArrowRight);
    }
    press(&mut h, Modifiers::NONE, Key::Delete);
    type_text(&mut h, "p.");
    press(&mut h, Modifiers::NONE, Key::Escape);
    press(&mut h, Modifiers::CTRL, Key::Space);
    step_until(&mut h, "the tab database's columns", |h| {
        h.query_by_label_contains("other_total").is_some()
    });
}

#[test]
fn connections_can_be_organized_in_folders_by_dragging() {
    let dir = tempfile::tempdir().unwrap();
    let (mut h, _) = harness_with_driver(&dir);

    h.get_by_label("New folder").click();
    h.run_steps(3);
    let field = h
        .get_all(
            egui_kittest::kittest::By::new()
                .role(egui::accesskit::Role::TextInput)
                .value(""),
        )
        .last()
        .expect("the new folder field");
    field.focus();
    h.run_steps(1);
    h.event(egui::Event::Text("Prod".into()));
    h.run_steps(1);
    h.key_press(Key::Enter);
    wait_for_label(&mut h, "Prod");

    drag_onto(&mut h, "fake-conn", "Prod");
    let repo = ConnectionRepo::open(dir.path(), Box::new(MemorySecretStore::default())).unwrap();
    step_until(&mut h, "the connection moved into its folder", |_| {
        repo.list()
            .is_ok_and(|list| list[0].group.as_deref() == Some("Prod"))
    });
    assert_eq!(repo.folders().unwrap(), vec!["Prod"]);
    explorer_row(&h, "fake-conn");
}

#[test]
fn folders_can_be_nested_from_the_explorer() {
    let dir = tempfile::tempdir().unwrap();
    let (mut h, _) = harness_with_driver(&dir);

    // A top-level folder, then one inside it.
    h.get_by_label("New folder").click();
    h.run_steps(3);
    let field = h
        .get_all(
            egui_kittest::kittest::By::new()
                .role(egui::accesskit::Role::TextInput)
                .value(""),
        )
        .last()
        .expect("the new folder field");
    field.focus();
    h.run_steps(1);
    h.event(egui::Event::Text("Prod".into()));
    h.run_steps(1);
    h.key_press(Key::Enter);
    wait_for_label(&mut h, "Prod");

    h.get_by_label("Prod").click_secondary();
    h.run_steps(2);
    h.get_all_by_label("New folder")
        .last()
        .expect("the folder menu entry")
        .click();
    h.run_steps(3);
    let field = h
        .get_all(
            egui_kittest::kittest::By::new()
                .role(egui::accesskit::Role::TextInput)
                .value(""),
        )
        .last()
        .expect("the nested folder field");
    field.focus();
    h.run_steps(1);
    h.event(egui::Event::Text("Team".into()));
    h.run_steps(1);
    h.key_press(Key::Enter);

    let repo = ConnectionRepo::open(dir.path(), Box::new(MemorySecretStore::default())).unwrap();
    step_until(&mut h, "the nested folder", |_| {
        repo.folders().is_ok_and(|f| f == vec!["Prod", "Prod/Team"])
    });
    h.run_steps(2);
    h.get_by_label("Team");

    // A connection dropped on the nested folder belongs to its full path.
    drag_onto(&mut h, "fake-conn", "Team");
    step_until(&mut h, "the connection in the nested folder", |_| {
        repo.list()
            .is_ok_and(|list| list[0].group.as_deref() == Some("Prod/Team"))
    });
}

/// A harness whose statements containing `pg_sleep` stream until cancelled.
fn blocking_harness(dir: &tempfile::TempDir) -> (Harness<'static, SqlrApp>, Arc<FakeDriver>) {
    harness_with_script(
        dir,
        FakeScript {
            block_fetch_matching: Some("pg_sleep".into()),
            ..FakeScript::default()
        },
    )
}

/// Opens `orders` and starts a statement that runs until it is stopped.
fn start_blocking_run(h: &mut Harness<'static, SqlrApp>) {
    open_orders(h);
    replace_text(h, "select pg_sleep(60)");
    press(h, Modifiers::COMMAND, Key::Enter);
    step_until(h, "the run starts", |h| !is_disabled(h, "Stop"));
}

#[test]
fn toolbar_run_stop_toggles() {
    let dir = tempfile::tempdir().unwrap();
    let (mut h, _) = blocking_harness(&dir);
    open_orders(&mut h);
    replace_text(&mut h, "select pg_sleep(60)");
    h.get_by_label("Run").click();
    step_until(&mut h, "the run starts", |h| !is_disabled(h, "Stop"));
    h.get_by_label("Stop").click();
    step_until(&mut h, "the run is cancelled", |h| is_disabled(h, "Stop"));
    h.get_by_label_contains("cancelled");
    // Not "No rows": nobody knows how many there would have been.
    h.get_by_label("Cancelled before the first row");
    assert!(h.query_by_label("No rows").is_none());
}

/// A second click where Stop was must not run the script.
#[test]
fn the_run_controls_stay_in_place_while_something_runs() {
    let dir = tempfile::tempdir().unwrap();
    let (mut h, _) = blocking_harness(&dir);
    open_orders(&mut h);
    replace_text(&mut h, "select pg_sleep(60)");
    for width in [1400.0, 900.0] {
        h.set_size(egui::vec2(width, 600.0));
        h.run_steps(4);
        let place = |h: &Harness<'static, SqlrApp>, label: &str| h.get_by_label(label).rect();
        let labels = ["Stop", "Run script", "Settings", "Toggle history panel"];
        let before = labels.map(|l| place(&h, l));
        press(&mut h, Modifiers::COMMAND, Key::Enter);
        step_until(&mut h, "the operation is shown", |h| {
            h.query_by_label("Operations (1)").is_some()
        });
        h.run_steps(2);
        assert_eq!(labels.map(|l| place(&h, l)), before, "{width}");
        h.get_by_label("Stop").click();
        step_until(&mut h, "the run is cancelled", |h| is_disabled(h, "Stop"));
        step_until(&mut h, "the operation is gone", |h| {
            h.query_by_label("Operations (1)").is_none()
        });
    }
}

/// Whether the toolbar's Stop (the topmost "Stop": the palette lists one too) is disabled.
fn stop_disabled(h: &Harness<'static, SqlrApp>) -> bool {
    h.get_all_by_label("Stop")
        .min_by(|a, b| a.rect().top().total_cmp(&b.rect().top()))
        .expect("the toolbar's Stop")
        .accesskit_node()
        .is_disabled()
}

/// Esc reaches the shell this frame, and the run is still going afterwards.
fn esc_leaves_run(h: &mut Harness<'static, SqlrApp>, why: &str) {
    press(h, Modifiers::NONE, Key::Escape);
    h.run_steps(10);
    assert!(!stop_disabled(h), "Esc stopped the run: {why}");
}

/// Esc with the editor focused and nothing else to dismiss stops the run.
fn esc_stops(h: &mut Harness<'static, SqlrApp>) {
    focus_editor_end(h);
    press(h, Modifiers::NONE, Key::Escape);
    step_until(h, "the run is cancelled", stop_disabled);
}

#[test]
fn esc_stops_run() {
    let dir = tempfile::tempdir().unwrap();
    let (mut h, _) = blocking_harness(&dir);
    start_blocking_run(&mut h);
    // The first Esc clears the selection, the second stops the run.
    press(&mut h, Modifiers::COMMAND, Key::A);
    esc_leaves_run(&mut h, "it had a selection to clear");
    press(&mut h, Modifiers::NONE, Key::Escape);
    step_until(&mut h, "the run is cancelled", stop_disabled);
}

#[test]
fn esc_closes_the_palette_before_stopping() {
    let dir = tempfile::tempdir().unwrap();
    let (mut h, _) = blocking_harness(&dir);
    start_blocking_run(&mut h);
    press(&mut h, Modifiers::COMMAND | Modifiers::SHIFT, Key::P);
    h.run_steps(5);
    assert!(h.state().palette_open(), "⌘⇧P opens the palette");
    esc_leaves_run(&mut h, "the palette was open");
    assert!(!h.state().palette_open(), "Esc closed the palette");
    esc_stops(&mut h);
}

#[test]
fn esc_closes_a_modal_before_stopping() {
    let dir = tempfile::tempdir().unwrap();
    let (mut h, _) = blocking_harness(&dir);
    start_blocking_run(&mut h);
    context_menu(&mut h, "fake-conn", "Delete…");
    wait_for_label(&mut h, "Cancel");
    esc_leaves_run(&mut h, "the delete confirmation was open");
    assert!(h.query_by_label("Cancel").is_none(), "Esc closed the modal");
    esc_stops(&mut h);
}

#[test]
fn esc_closes_the_chip_popup_before_stopping() {
    let dir = tempfile::tempdir().unwrap();
    let (mut h, _) = blocking_harness(&dir);
    start_blocking_run(&mut h);
    focus_editor_end(&mut h);
    let chip = h
        .get_all_by_label("fake-conn")
        .min_by(|a, b| a.rect().top().total_cmp(&b.rect().top()))
        .unwrap()
        .accesskit_node()
        .id();
    h.get_all_by_label("fake-conn")
        .find(|n| n.accesskit_node().id() == chip)
        .unwrap()
        .click();
    h.run_steps(2);
    h.get_by_label("CONNECTIONS");
    esc_leaves_run(&mut h, "the chip popup was open");
    assert!(
        h.query_by_label("CONNECTIONS").is_none(),
        "Esc closed the popup"
    );
    esc_stops(&mut h);
}

#[test]
fn status_shows_connection_and_caret() {
    let dir = tempfile::tempdir().unwrap();
    let mut h = harness(&dir);
    open_orders(&mut h);
    replace_text(&mut h, "select 1;\nsele");
    h.get_by_label("Connected");
    h.get_by_label("Ln 2, Col 5");
    h.get_by_label("UTF-8");
}

#[test]
fn cmd_n_and_cmd_w() {
    let dir = tempfile::tempdir().unwrap();
    let mut h = harness(&dir);
    open_orders(&mut h);
    let before = h.state().tab_titles().len();
    h.key_press_modifiers(Modifiers::COMMAND, Key::N);
    h.run_steps(3);
    let titles = h.state().tab_titles();
    assert_eq!(titles.len(), before + 1, "{titles:?}");
    // The new tab (focused, last in the dock) is on the active tab's connection.
    let conns = h.state().tab_conns();
    assert_eq!(conns.last(), Some(&Some("c1".to_string())), "{conns:?}");
    h.key_press_modifiers(Modifiers::COMMAND, Key::W);
    h.run_steps(3);
    assert_eq!(h.state().tab_titles().len(), before);
}

#[test]
fn cmd_comma_opens_settings() {
    let dir = tempfile::tempdir().unwrap();
    let mut h = harness(&dir);
    h.key_press_modifiers(Modifiers::COMMAND, Key::Comma);
    h.run_steps(3);
    h.get_by_label("Close Settings");
    assert!(h.query_by_label("Theme").is_none());
}

#[test]
fn notices_become_toasts() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("profiles.toml"), "this is = = not toml").unwrap();
    let mut h = harness(&dir);
    step_until(&mut h, "the profiles notice", |h| {
        h.state()
            .toast_texts()
            .iter()
            .any(|t| t.contains("connection profiles"))
    });
    h.run_steps(2);
    assert!(
        h.query_by_label_contains("connection profiles").is_some(),
        "the toast is on screen"
    );
}

#[test]
fn breadcrumb_switches_the_query_database() {
    let dir = tempfile::tempdir().unwrap();
    let (mut h, driver) = harness_with_script(
        &dir,
        FakeScript {
            own_database: Some("original".into()),
            tree: vec![
                node(&NodePath::root(), "original", NodeKind::Database, true),
                node(&NodePath::root(), "other", NodeKind::Database, true),
            ],
            databases: vec!["other".into()],
            ..Default::default()
        },
    );
    expand_to_orders(&mut h);
    context_menu(&mut h, "original", "New query");
    replace_text(&mut h, "select 42");
    h.get_all_by_label("original")
        .find(|n| n.rect().left() > 270.0)
        .expect("database breadcrumb")
        .click();
    step_until(&mut h, "database dropdown", |h| {
        h.get_all_by_label("other").any(|n| n.rect().left() > 270.0)
    });
    h.get_all_by_label("other")
        .find(|n| n.rect().left() > 270.0)
        .expect("database menu item")
        .click();
    h.run_steps(3);
    assert_eq!(
        h.state().tab_databases().last(),
        Some(&Some("other".into()))
    );
    let previous = driver.executed_on().len();
    press(&mut h, Modifiers::COMMAND, Key::Enter);
    step_until(&mut h, "query on the selected database", |_| {
        driver.executed_on().len() > previous
    });
    assert_eq!(
        driver.executed_on().last(),
        Some(&(Some("other".into()), "select 42".into()))
    );
    // And back to the connection's own.
    step_until(&mut h, "the end of the query", |h| {
        h.query_by_label("Stop")
            .is_some_and(|n| n.accesskit_node().is_disabled())
    });
    h.get_all_by_label("other")
        .find(|n| n.rect().left() > 270.0)
        .expect("database breadcrumb")
        .click();
    step_until(&mut h, "the own database in the list", |h| {
        h.get_all_by_label("original")
            .any(|n| n.rect().left() > 270.0)
    });
}

#[test]
fn many_databases_can_be_filtered_in_the_breadcrumb() {
    let dir = tempfile::tempdir().unwrap();
    let names: Vec<String> = (0..40).map(|i| format!("base_{i:02}")).collect();
    let mut tree = vec![node(&NodePath::root(), "zeta", NodeKind::Database, true)];
    tree.extend(
        names
            .iter()
            .map(|n| node(&NodePath::root(), n, NodeKind::Database, true)),
    );
    let (mut h, _) = harness_with_script(
        &dir,
        FakeScript {
            own_database: Some("zeta".into()),
            tree,
            databases: names,
            ..Default::default()
        },
    );
    expand_to_orders(&mut h);
    context_menu(&mut h, "zeta", "New query");
    h.run_steps(3);
    let item = |h: &Harness<'static, SqlrApp>, label: &str| {
        h.query_all_by_label(label)
            .map(|n| n.rect())
            .find(|r| r.left() > 270.0 && r.top() > 110.0)
    };
    h.get_all_by_label("zeta")
        .find(|n| n.rect().left() > 270.0)
        .expect("database breadcrumb")
        .click();
    step_until(&mut h, "the list", |h| item(h, "base_00").is_some());
    // The one in use comes first, wherever its name falls.
    let current = item(&h, "zeta").expect("the current database");
    assert!(current.top() < item(&h, "base_00").unwrap().top());
    // The filter has the keyboard; Enter takes the first match.
    type_text(&mut h, "SE_3");
    h.run_steps(2);
    assert!(item(&h, "base_00").is_none());
    assert!(item(&h, "base_31").is_some());
    press(&mut h, Modifiers::NONE, Key::Enter);
    h.run_steps(3);
    assert_eq!(
        h.state().tab_databases().last(),
        Some(&Some("base_30".into()))
    );
    assert!(item(&h, "base_31").is_none(), "the list is closed");
}

#[test]
fn breadcrumb_reveals_the_connection() {
    let dir = tempfile::tempdir().unwrap();
    let mut h = harness(&dir);
    open_orders(&mut h);
    // Right of the explorer, below the toolbar.
    let breadcrumb = h
        .get_all_by_label("fake-conn")
        .find(|n| n.rect().left() > 270.0 && n.rect().top() > 50.0)
        .expect("the breadcrumb's connection");
    assert_ne!(
        h.state().explorer_selection(),
        Some(("c1".to_string(), NodePath::root()))
    );
    breadcrumb.click();
    h.run_steps(2);
    assert_eq!(
        h.state().explorer_selection(),
        Some(("c1".to_string(), NodePath::root())),
        "the explorer selects the connection"
    );
}

#[test]
fn chip_switches_and_disconnects() {
    let dir = tempfile::tempdir().unwrap();
    let mut h = harness(&dir);
    open_orders(&mut h);
    // The toolbar chip is the topmost "fake-conn".
    let chip = |h: &Harness<'static, SqlrApp>| {
        h.get_all_by_label("fake-conn")
            .min_by(|a, b| a.rect().top().total_cmp(&b.rect().top()))
            .unwrap()
            .accesskit_node()
            .id()
    };
    let id = chip(&h);
    h.get_all_by_label("fake-conn")
        .find(|n| n.accesskit_node().id() == id)
        .unwrap()
        .click();
    h.run_steps(2);
    h.get_by_label("CONNECTIONS");
    h.get_by_label("Disconnect").click();
    step_until(&mut h, "the connection closes", |h| {
        h.query_by_label("Offline").is_some()
    });
}

/// A 1280x800 window at a UI scale of 2: every dialog and the palette stay inside it.
#[test]
fn dialogs_fit_a_small_window() {
    let dir = tempfile::tempdir().unwrap();
    let mut h = harness(&dir);
    expand_to_orders(&mut h);
    h.set_size(egui::vec2(640.0, 400.0));
    h.run_steps(5);
    let window = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(640.0, 400.0));
    let mut out = Vec::new();
    for command in [
        "New connection…",
        "Import connections…",
        "Export connections…",
        "Settings…",
        "Keyboard shortcuts",
        "Driver Manager…",
        "Connection profiles…",
        "Transfer data…",
        "Compare schemas…",
        "Save as snippet…",
        "Diagnostics…",
        "Report a problem…",
        "About sqlr",
    ] {
        press(&mut h, Modifiers::COMMAND | Modifiers::SHIFT, Key::P);
        h.run_steps(3);
        let palette = h
            .ctx
            .memory(|m| m.area_rect(egui::Id::new("sqlr_palette")))
            .expect("the palette");
        if !window.contains_rect(palette) {
            out.push(format!("palette for {command}: {palette:?}"));
        }
        type_text(&mut h, command);
        h.run_steps(3);
        press(&mut h, Modifiers::NONE, Key::Enter);
        h.run_steps(8);
        let dialogs: Vec<_> = h
            .query_all(By::new().role(Role::Dialog))
            .map(|n| n.rect())
            .collect();
        if dialogs.is_empty() {
            out.push(format!("{command}: no dialog"));
        }
        for rect in dialogs {
            // Wider than its share, its content does not fit: a part of it is cut off.
            if !window.contains_rect(rect) || rect.width() > 640.0 - 2.0 * 24.0 + 2.5 {
                out.push(format!("{command}: {rect:?}"));
            }
        }
        press(&mut h, Modifiers::NONE, Key::Escape);
        h.run_steps(5);
    }
    assert!(out.is_empty(), "{}", out.join("\n"));
}

#[test]
fn chrome_fits_small_window() {
    let dir = tempfile::tempdir().unwrap();
    let (mut deps, _) = deps_with(dir.path(), FakeScript::default());
    deps.settings.ui_scale = 1.5;
    // Production commits manually: the run below leaves a transaction line.
    let mut cfg = deps.repo.list().unwrap().remove(0);
    cfg.profile = Some("production".into());
    deps.repo.save(&cfg, &Secrets::default()).unwrap();
    let app = SqlrApp::new(deps, &egui::Context::default());
    let mut h = Harness::builder()
        .with_size((800.0, 600.0))
        .with_step_dt(0.01)
        .build_ui_state(|ui, app: &mut SqlrApp| app.ui(ui), app);
    // Editor scenarios explicitly open their initial query; startup shows the homepage.
    h.run_steps(2);
    h.key_press_modifiers(egui::Modifiers::COMMAND, egui::Key::T);
    h.run_steps(5);
    assert_eq!(h.ctx.zoom_factor(), 1.5);
    let window = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(800.0, 600.0));
    let labels = [
        "fake-conn",
        "Command palette",
        "Toggle history panel",
        "Toggle value panel",
        "Settings",
    ];
    let mut rects = Vec::new();
    for label in labels {
        // The toolbar chip and the breadcrumb share this label: the chip is the ComboBox.
        let rect = if label == "fake-conn" {
            h.query_all(By::new().role(Role::ComboBox))
                .find(|n| {
                    let node = n.accesskit_node();
                    node.label().is_some_and(|l| l.starts_with(label))
                })
                .expect("the connection chip")
                .rect()
        } else {
            h.get_by_label(label).rect()
        };
        assert!(
            window.contains_rect(rect),
            "{label} at {rect:?} leaves the window"
        );
        rects.push((label, rect));
    }
    // The menus fold into one button, or stay whole.
    let menu = h
        .query_by_label("Menu")
        .or_else(|| h.query_by_label("File"))
        .expect("a menu")
        .rect();
    rects.push(("menu", menu));
    for (i, (a, ra)) in rects.iter().enumerate() {
        for (b, rb) in &rects[i + 1..] {
            assert!(
                ra.intersect(*rb).area() < 1.0,
                "{a} {ra:?} overlaps {b} {rb:?}"
            );
        }
    }

    // The status bar with a connection, a transaction, a result and the fetch controls.
    // The explorer and the value panel at their default widths would leave no room for
    // the editor in a 533-point-wide window, but the panel starts hidden.
    open_orders(&mut h);
    replace_text(&mut h, "select 1;\nsele");
    h.get_by_label_contains("Transaction: 1 statement");
    // On a connection the toolbar gains the run controls, still inside the window.
    let mut toolbar = Vec::new();
    for label in ["Run", "Run script", "Stop", "Command palette", "Settings"] {
        let rect = h.get_by_label(label).rect();
        assert!(
            window.contains_rect(rect),
            "{label} at {rect:?} leaves the window"
        );
        toolbar.push((label, rect));
    }
    for (i, (a, ra)) in toolbar.iter().enumerate() {
        for (b, rb) in &toolbar[i + 1..] {
            assert!(
                ra.intersect(*rb).area() < 1.0,
                "{a} {ra:?} overlaps {b} {rb:?}"
            );
        }
    }
    let mut rects = Vec::new();
    h.get_by_label("Connected");
    for label in ["Connected", "Ln 2, Col 5", "UTF-8"] {
        // The caret and the encoding give way to the result's controls.
        let Some(node) = h.query_by_label(label) else {
            continue;
        };
        let rect = node.rect();
        assert!(
            window.contains_rect(rect),
            "{label} at {rect:?} leaves the window"
        );
        rects.push((label.to_string(), rect));
    }
    // Whatever else the bar shows stays inside it and clear of those.
    for label in ["Load all rows", "Terminal"] {
        if let Some(node) = h.query_by_label(label) {
            rects.push((label.to_string(), node.rect()));
        }
    }
    if let Some(node) = h.query_by_label_contains("Transaction:") {
        rects.push(("transaction".into(), node.rect()));
    }
    if let Some(node) = h.query_by_label_contains("200 rows") {
        rects.push(("200 rows".into(), node.rect()));
    }
    for (label, rect) in &rects {
        assert!(
            window.contains_rect(*rect),
            "{label} at {rect:?} leaves the window"
        );
    }
    for (i, (a, ra)) in rects.iter().enumerate() {
        for (b, rb) in &rects[i + 1..] {
            assert!(
                ra.intersect(*rb).area() < 1.0,
                "{a} {ra:?} overlaps {b} {rb:?}"
            );
        }
    }
}

#[test]
fn folded_transaction_controls_still_switch_the_commit_mode() {
    let dir = tempfile::tempdir().unwrap();
    let (mut deps, _) = deps_with(dir.path(), FakeScript::default());
    deps.settings.ui_scale = 1.5;
    let app = SqlrApp::new(deps, &egui::Context::default());
    let mut h = Harness::builder()
        .with_size((800.0, 600.0))
        .with_step_dt(0.01)
        .build_ui_state(|ui, app: &mut SqlrApp| app.ui(ui), app);
    // Editor scenarios explicitly open their initial query; startup shows the homepage.
    h.run_steps(2);
    h.key_press_modifiers(egui::Modifiers::COMMAND, egui::Key::T);
    h.run_steps(5);
    h.get_by_label("Toggle value panel").click();
    h.run_steps(2);
    open_orders(&mut h);
    if let Some(more) = h.query_by_label("More tools") {
        more.click();
        h.run_steps(3);
    }
    if h.query_by_label("Manual commit").is_none() {
        h.get_by_label("Auto-commit").click();
        h.run_steps(2);
    }
    h.get_by_label("Manual commit").click();
    h.run_steps(3);
    if h.query_by_label("Manual commit").is_none() {
        if let Some(more) = h.query_by_label("More tools") {
            more.click();
        } else if let Some(mode) = h.query_by_label("Manual commit") {
            mode.click();
        }
        h.run_steps(3);
    }
    step_until(&mut h, "the manual commit mode", |h| {
        h.get_by_label("Manual commit").accesskit_node().toggled()
            == Some(egui::accesskit::Toggled::True)
    });
}

#[test]
fn chip_selects_another_connection_for_the_tab() {
    let dir = tempfile::tempdir().unwrap();
    let (deps, _) = deps_with(dir.path(), FakeScript::default());
    let mut other = deps.repo.list().unwrap().remove(0);
    other.id = "c2".into();
    other.name = "other-conn".into();
    deps.repo.save(&other, &Secrets::default()).unwrap();
    let app = SqlrApp::new(deps, &egui::Context::default());
    let mut h = Harness::builder()
        .with_size((1400.0, 900.0))
        .with_step_dt(0.01)
        .build_ui_state(|ui, app: &mut SqlrApp| app.ui(ui), app);
    // Editor scenarios explicitly open their initial query; startup shows the homepage.
    h.run_steps(2);
    h.key_press_modifiers(egui::Modifiers::COMMAND, egui::Key::T);
    h.run_steps(2);
    open_orders(&mut h);
    let chip = h
        .get_all_by_label("fake-conn")
        .min_by(|a, b| a.rect().top().total_cmp(&b.rect().top()))
        .unwrap()
        .accesskit_node()
        .id();
    h.get_all_by_label("fake-conn")
        .find(|n| n.accesskit_node().id() == chip)
        .unwrap()
        .click();
    h.run_steps(2);
    h.get_by_label("CONNECTIONS");
    // The popup's row, below the explorer's.
    h.get_all_by_label("other-conn")
        .max_by(|a, b| a.rect().left().total_cmp(&b.rect().left()))
        .unwrap()
        .click();
    h.run_steps(3);
    let conns = h.state().tab_conns();
    assert!(conns.contains(&Some("c2".to_string())), "{conns:?}");
}

/// A fake driver whose `orders` table has a definition, so its DDL can be written.
fn ddl_script() -> FakeScript {
    let mut orders = sqlr_core::TableDef::new(sqlr_core::TableRef {
        database: None,
        schema: None,
        name: "orders".into(),
    });
    orders.columns = ["id", "total"]
        .iter()
        .map(|c| sqlr_core::ColumnDef {
            name: c.to_string(),
            type_name: "integer".into(),
            nullable: true,
            ..Default::default()
        })
        .collect();
    FakeScript {
        editing: Some(sqlr_core::ObjectEditing {
            create: vec![sqlr_core::ObjectKind::Table],
            ..Default::default()
        }),
        objects: vec![sqlr_core::ObjectDef::Table(orders)],
        ..Default::default()
    }
}

#[test]
fn open_ddl_tab() {
    let dir = tempfile::tempdir().unwrap();
    let (mut h, _) = harness_with_script(&dir, ddl_script());
    expand_to_orders(&mut h);
    context_menu(&mut h, "orders", "Open DDL");
    step_until(&mut h, "the DDL", |h| h.state().ddl_text().is_some());
    assert!(
        h.state().tab_titles().contains(&"DDL · orders".to_string()),
        "{:?}",
        h.state().tab_titles()
    );
    let text = h.state().ddl_text().unwrap();
    assert!(
        text.lines().count() > 2,
        "DDL columns should be on separate lines: {text}"
    );
    assert!(
        text.contains("CREATE TABLE orders")
            && text.contains("id integer")
            && text.contains("total integer"),
        "{text}"
    );

    // Opening it again focuses the same tab.
    let tabs = h.state().tab_titles().len();
    context_menu(&mut h, "orders", "Open DDL");
    h.run_steps(3);
    assert_eq!(h.state().tab_titles().len(), tabs);

    // "Open in new editor tab" copies it into an editor tab.
    h.get_by_label("Open in new editor tab").click();
    h.run_steps(3);
    assert_eq!(h.state_mut().active_text().as_deref(), Some(text.as_str()));
}

#[test]
fn failed_connection_retries_inline() {
    let dir = tempfile::tempdir().unwrap();
    let (mut h, driver) = harness_with_script(
        &dir,
        FakeScript {
            connect_error: Some(DriverError::new(
                ErrorKind::Connection,
                "connection refused\nis the server running?",
            )),
            ..Default::default()
        },
    );
    h.get_by_label("Expand fake-conn").click();
    wait_for_label(
        &mut h,
        "Nothing is listening at fake-host (connection refused). Check the port and that the server is running.",
    );
    let before = driver.connects().len();
    h.get_by_label("Retry").click();
    step_until(&mut h, "the second connect", |_| {
        driver.connects().len() > before
    });
}

#[test]
fn connection_menu_opens_an_editor_tab() {
    let dir = tempfile::tempdir().unwrap();
    let mut h = harness(&dir);
    let tabs = h.state().tab_titles().len();
    context_menu(&mut h, "fake-conn", "New query tab");
    assert_eq!(h.state().tab_titles().len(), tabs + 1);
    assert_eq!(h.state().tab_conns().last(), Some(&Some("c1".to_string())));
}

/// Renders `docs/media/screenshots/explorer-{dark,light}.png` (folder counts, the table
/// menu): `cargo test -p sqlr-app --test smoke explorer_screenshots -- --ignored`.
#[test]
#[ignore = "writes screenshots; needs a wgpu adapter"]
fn explorer_screenshots() {
    let out = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/media/screenshots");
    std::fs::create_dir_all(&out).unwrap();
    for (name, pref) in [("dark", ThemePref::Dark), ("light", ThemePref::Light)] {
        let dir = tempfile::tempdir().unwrap();
        let (mut deps, _) = deps_with(dir.path(), ddl_script());
        deps.settings.theme = pref;
        let app = SqlrApp::new(deps, &egui::Context::default());
        let mut h = Harness::builder()
            .with_size((1400.0, 860.0))
            .with_step_dt(0.01)
            .build_ui_state(|ui, app: &mut SqlrApp| app.ui(ui), app);
        // Editor scenarios explicitly open their initial query; startup shows the homepage.
        h.run_steps(2);
        h.key_press_modifiers(egui::Modifiers::COMMAND, egui::Key::T);
        sqlr_ui::theme::install_fonts(&h.ctx, &[]);
        h.run_steps(2);
        expand_to_orders(&mut h);
        context_menu(&mut h, "orders", "Open DDL");
        step_until(&mut h, "the DDL", |h| h.state().ddl_text().is_some());
        h.run_steps(100);
        h.get_all_by_label("orders")
            .min_by(|a, b| a.rect().left().total_cmp(&b.rect().left()))
            .unwrap()
            .click_secondary();
        h.run_steps(60);
        let image = h.render().expect("render");
        image
            .save(out.join(format!("explorer-{name}.png")))
            .unwrap();
    }
}

fn history_entry(conn: &str, sql: &str, database: Option<&str>) -> HistoryEntry {
    HistoryEntry {
        id: 0,
        conn_id: conn.into(),
        database: database.map(Into::into),
        sql: sql.into(),
        started_at_ms: 1_700_000_000_000,
        duration_ms: 5,
        outcome: HistoryOutcome::Rows(1),
    }
}

/// Opens the right panel and switches it to the history list.
fn open_history(h: &mut Harness<'static, SqlrApp>) {
    h.get_by_label("View").click();
    h.run_steps(2);
    h.get_by_label("History").click();
    h.run_steps(2);
}

#[test]
fn history_context_menu_saves_the_query_as_a_snippet() {
    let dir = tempfile::tempdir().unwrap();
    let db = Arc::new(Db::open_in_memory().unwrap());
    let sql = "select 42\n-- saved from history";
    db.add_history(&history_entry("c1", sql, Some("analytics")))
        .unwrap();
    let (deps, _) = deps_with_db(dir.path(), FakeScript::default(), Some(db.clone()));
    let app = SqlrApp::new(deps, &egui::Context::default());
    let mut h = Harness::builder()
        .with_size((1400.0, 900.0))
        .with_step_dt(0.01)
        .build_ui_state(|ui, app: &mut SqlrApp| app.ui(ui), app);
    h.run_steps(2);
    open_history(&mut h);
    wait_for_label(&mut h, "select 42");
    // The panel's layout settles first, as in `context_menu`.
    h.run_steps(100);
    h.get_by_label("select 42").click_secondary();
    wait_for_label(&mut h, "Save as snippet…");
    h.run_steps(2);
    h.get_by_label("Save as snippet…").click();
    wait_for_label(&mut h, "New snippet");
    h.get(text_field("select 42"));
    h.get(By::new().role(Role::MultilineTextInput).value(sql));
    h.get(By::new().role(Role::ComboBox).value("fake-conn"));
    type_text(&mut h, "History snippet");
    h.get_by_label("Save").click();
    step_until(&mut h, "the snippet is saved", |_| {
        !db.list_snippets().unwrap().is_empty()
    });
    let snippets = db.list_snippets().unwrap();
    assert_eq!(snippets.len(), 1);
    assert_eq!(snippets[0].name, "History snippet");
    assert_eq!(snippets[0].sql, sql);
    assert_eq!(snippets[0].conn_id.as_deref(), Some("c1"));
    assert!(h.state().tab_titles().is_empty());
}

#[test]
fn history_open_restores_database() {
    let dir = tempfile::tempdir().unwrap();
    let db = Arc::new(Db::open_in_memory().unwrap());
    db.add_history(&history_entry("c1", "select 42", Some("analytics")))
        .unwrap();
    let (deps, _) = deps_with_db(dir.path(), FakeScript::default(), Some(db));
    let app = SqlrApp::new(deps, &egui::Context::default());
    let mut h = Harness::builder()
        .with_size((1400.0, 900.0))
        .with_step_dt(0.01)
        .build_ui_state(|ui, app: &mut SqlrApp| app.ui(ui), app);
    // Editor scenarios explicitly open their initial query; startup shows the homepage.
    h.run_steps(2);
    h.key_press_modifiers(egui::Modifiers::COMMAND, egui::Key::T);
    h.run_steps(2);
    open_history(&mut h);
    wait_for_label(&mut h, "select 42");
    double_click(&mut h, "select 42");
    h.run_steps(2);
    assert_eq!(h.state().tab_conns().last(), Some(&Some("c1".to_string())));
    assert_eq!(
        h.state().tab_databases().last(),
        Some(&Some("analytics".to_string()))
    );
}

#[test]
fn history_open_missing_connection() {
    let dir = tempfile::tempdir().unwrap();
    let db = Arc::new(Db::open_in_memory().unwrap());
    db.add_history(&history_entry("gone", "select 7", Some("analytics")))
        .unwrap();
    let (deps, _) = deps_with_db(dir.path(), FakeScript::default(), Some(db));
    let app = SqlrApp::new(deps, &egui::Context::default());
    let mut h = Harness::builder()
        .with_size((1400.0, 900.0))
        .with_step_dt(0.01)
        .build_ui_state(|ui, app: &mut SqlrApp| app.ui(ui), app);
    // Editor scenarios explicitly open their initial query; startup shows the homepage.
    h.run_steps(2);
    h.key_press_modifiers(egui::Modifiers::COMMAND, egui::Key::T);
    h.run_steps(2);
    open_history(&mut h);
    wait_for_label(&mut h, "select 7");
    double_click(&mut h, "select 7");
    h.run_steps(2);
    assert_eq!(h.state().tab_conns().last(), Some(&None), "opened unbound");
    assert!(
        h.state()
            .toast_texts()
            .iter()
            .any(|t| t.contains("no longer saved")),
        "{:?}",
        h.state().toast_texts()
    );
}

#[test]
fn history_clear_asks_first() {
    let dir = tempfile::tempdir().unwrap();
    let db = Arc::new(Db::open_in_memory().unwrap());
    db.add_history(&history_entry("c1", "select 42", None))
        .unwrap();
    let (deps, _) = deps_with_db(dir.path(), FakeScript::default(), Some(db));
    let app = SqlrApp::new(deps, &egui::Context::default());
    let mut h = Harness::builder()
        .with_size((1400.0, 900.0))
        .with_step_dt(0.01)
        .build_ui_state(|ui, app: &mut SqlrApp| app.ui(ui), app);
    // Editor scenarios explicitly open their initial query; startup shows the homepage.
    h.run_steps(2);
    h.key_press_modifiers(egui::Modifiers::COMMAND, egui::Key::T);
    h.run_steps(2);
    open_history(&mut h);
    wait_for_label(&mut h, "select 42");
    h.get_by_label("Clear history").click_accesskit();
    h.run_steps(2);
    h.get_by_label_contains("Clear the query history");
    h.run_steps(2);
    h.get_all_by_label("Clear history")
        .last()
        .unwrap()
        .click_accesskit();
    step_until(&mut h, "the history clears", |h| {
        h.query_by_label("select 42").is_none()
    });
}

#[test]
fn settings_ui_scale_applies() {
    let dir = tempfile::tempdir().unwrap();
    let mut h = harness(&dir);
    press(&mut h, Modifiers::COMMAND, Key::Comma);
    h.run_steps(2);
    h.get_by_label("Appearance").click();
    h.run_steps(2);
    h.get_by_label("150%").click();
    h.run_steps(2);
    h.get_by_label("Save").click_accesskit();
    step_until(&mut h, "the UI scale applies", |h| {
        h.ctx.zoom_factor() == 1.5
    });
    assert_eq!(h.ctx.zoom_factor(), 1.5);
}

#[test]
fn view_menu_toggles_soft_wrap() {
    let dir = tempfile::tempdir().unwrap();
    let mut h = harness(&dir);
    assert!(!h.state().soft_wrap_enabled());
    h.get_by_label("View").click();
    h.run_steps(2);
    h.get_by_label("Soft wrap").click();
    h.run_steps(2);
    assert!(h.state().soft_wrap_enabled());
}

#[test]
fn settings_open_folder_spawns_opener() {
    use parking_lot::Mutex;

    let dir = tempfile::tempdir().unwrap();
    let (deps, _) = deps_with(dir.path(), FakeScript::default());
    let config_dir = deps.config_dir.clone();
    let app = SqlrApp::new(deps, &egui::Context::default());
    let seen: Arc<Mutex<Vec<std::path::PathBuf>>> = Arc::default();
    let app = {
        let seen = seen.clone();
        let mut app = app;
        app.set_folder_opener(move |path| seen.lock().push(path.to_path_buf()));
        app
    };
    let mut h = Harness::builder()
        .with_size((1400.0, 900.0))
        .with_step_dt(0.01)
        .build_ui_state(|ui, app: &mut SqlrApp| app.ui(ui), app);
    // Editor scenarios explicitly open their initial query; startup shows the homepage.
    h.run_steps(2);
    h.key_press_modifiers(egui::Modifiers::COMMAND, egui::Key::T);
    h.run_steps(2);
    press(&mut h, Modifiers::COMMAND, Key::Comma);
    h.run_steps(2);
    h.get_by_label("Open settings folder").click();
    h.run_steps(2);
    assert_eq!(*seen.lock(), [config_dir]);
}

// ----- Drivers that are not installed -----

/// A harness whose saved connection names a driver nobody installed.
fn harness_missing_driver(dir: &tempfile::TempDir) -> Harness<'static, SqlrApp> {
    let (deps, _driver) = deps_with(dir.path(), FakeScript::default());
    let mut cfg = deps.repo.list().unwrap().remove(0);
    cfg.driver = "ghost".into();
    cfg.name = "ghost-conn".into();
    deps.repo.save(&cfg, &Secrets::default()).unwrap();
    deps.engine.configure_drivers(&dir.path().join("data"), 5);
    let app = SqlrApp::new(deps, &egui::Context::default());
    let mut h = Harness::builder()
        .with_size((1400.0, 900.0))
        .with_step_dt(0.01)
        .build_ui_state(|ui, app: &mut SqlrApp| app.ui(ui), app);
    // Editor scenarios explicitly open their initial query; startup shows the homepage.
    h.run_steps(2);
    h.key_press_modifiers(egui::Modifiers::COMMAND, egui::Key::T);
    h.run_steps(2);
    h
}

#[test]
fn an_available_driver_downloads_only_when_asked() {
    let dir = tempfile::tempdir().unwrap();
    // A release that has no driver files at all.
    let mirror = tempfile::tempdir().unwrap();
    std::fs::write(mirror.path().join("SHA256SUMS.txt"), "").unwrap();
    let (deps, _driver) = deps_with(dir.path(), FakeScript::default());
    deps.engine.configure_drivers(&dir.path().join("data"), 5);
    deps.engine.set_driver_release(ReleaseSource {
        base_url: format!("file://{}", mirror.path().display()),
        version: "9.9.9".into(),
    });
    let app = SqlrApp::new(deps, &egui::Context::default());
    let mut h = Harness::builder()
        .with_size((1400.0, 900.0))
        .with_step_dt(0.01)
        .build_ui_state(|ui, app: &mut SqlrApp| app.ui(ui), app);
    h.run_steps(2);
    h.get_by_label("MongoDB").click();
    wait_for_label(&mut h, "Download and install");
    h.get_by_label("Download and install").click_accesskit();
    // The download ran and its failure reached the user.
    step_until(&mut h, "the download to fail", |h| {
        h.state()
            .toast_texts()
            .iter()
            .any(|t| t.contains("Could not install the MongoDB driver") && t.contains("no build"))
    });
}

/// A driver installed for a connection leads back to that connection, not to the Drivers
/// window.
#[test]
fn a_driver_installed_for_a_connection_opens_its_form() {
    let dir = tempfile::tempdir().unwrap();
    let (deps, _driver) = deps_with(dir.path(), FakeScript::default());
    deps.engine.configure_drivers(&dir.path().join("data"), 5);
    let drivers = deps.engine.drivers().clone();
    let app = SqlrApp::new(deps, &egui::Context::default());
    let mut h = Harness::builder()
        .with_size((1400.0, 900.0))
        .with_step_dt(0.01)
        .build_ui_state(|ui, app: &mut SqlrApp| app.ui(ui), app);
    h.run_steps(2);
    h.get_by_label("MongoDB").click();
    wait_for_label(&mut h, "Download and install");
    drivers.register_shared(Arc::new(MongoLike(
        sqlr_testkit::FakeDocDriver::new(Default::default()),
        {
            let fake = sqlr_testkit::FakeDocDriver::new(Default::default());
            let mut manifest = sqlr_core::Driver::manifest(&*fake).clone();
            manifest.id = "mongodb".into();
            manifest.name = "MongoDB".into();
            manifest
        },
    )));
    wait_for_label(&mut h, "Test connection");
    h.run_steps(3);
    assert!(h.query_by_label("Search drivers").is_none());
    assert!(
        h.state()
            .toast_texts()
            .contains(&"Installed the MongoDB driver".to_string())
    );
}

/// The document fake under the id of the MongoDB driver.
struct MongoLike(Arc<sqlr_testkit::FakeDocDriver>, sqlr_core::DriverManifest);

#[async_trait::async_trait]
impl sqlr_core::Driver for MongoLike {
    fn manifest(&self) -> &sqlr_core::DriverManifest {
        &self.1
    }

    async fn connect(
        &self,
        cfg: &sqlr_core::ConnectionConfig,
        secrets: &Secrets,
    ) -> Result<Arc<dyn sqlr_core::Connection>, sqlr_core::DriverError> {
        self.0.connect(cfg, secrets).await
    }
}

#[test]
fn missing_driver_offers_install() {
    let dir = tempfile::tempdir().unwrap();
    let mut h = harness_missing_driver(&dir);
    // The connection stays in the tree, with the reason and the way out; it does not vanish
    // or crash, and it does not look like a connection that failed.
    wait_for_label(&mut h, "Driver ghost is not installed");
    h.get_by_label("driver missing");
    h.state_mut().answer_driver_file(None);
    h.get_by_label("Install…").click();
    // The Drivers window opens, where the driver installs from a local file.
    wait_for_label(&mut h, "Install from file…");
    explorer_row(&h, "ghost-conn");
}

#[test]
fn a_dismissed_driver_install_does_not_block_the_next_one() {
    let dir = tempfile::tempdir().unwrap();
    let mut h = harness_missing_driver(&dir);
    wait_for_label(&mut h, "Driver ghost is not installed");
    for _ in 0..2 {
        // The file dialog is dismissed and the Drivers window closed, twice in a row.
        h.state_mut().answer_driver_file(None);
        h.get_by_label("Install…").click();
        wait_for_label(&mut h, "Install from file…");
        h.get_by_label("Close").click_accesskit();
        step_until(&mut h, "the Drivers window to close", |h| {
            h.query_by_label("Install from file…").is_none()
        });
    }
    assert!(
        !h.state()
            .toast_texts()
            .iter()
            .any(|t| t.contains("Wait for the driver") || t.contains("Another driver")),
        "{:?}",
        h.state().toast_texts()
    );
}

#[test]
fn connecting_a_connection_without_its_driver_offers_the_install() {
    let dir = tempfile::tempdir().unwrap();
    let mut h = harness_missing_driver(&dir);
    wait_for_label(&mut h, "Driver ghost is not installed");
    h.state_mut().answer_driver_file(None);
    explorer_row(&h, "ghost-conn").click_secondary();
    h.run_steps(2);
    h.get_by_label("Connect").click();
    wait_for_label(&mut h, "Install from file…");
}

/// Its form needs the driver, so Edit and Duplicate offer it; deleting needs nothing.
#[test]
fn a_connection_without_its_driver_can_be_deleted_and_offers_the_install_to_edit() {
    let dir = tempfile::tempdir().unwrap();
    let mut h = harness_missing_driver(&dir);
    wait_for_label(&mut h, "Driver ghost is not installed");
    for item in ["Edit", "Duplicate"] {
        h.state_mut().answer_driver_file(None);
        context_menu(&mut h, "ghost-conn", item);
        wait_for_label(&mut h, "Install from file…");
        h.get_by_label("Close").click_accesskit();
        step_until(&mut h, "the Drivers window to close", |h| {
            h.query_by_label("Install from file…").is_none()
        });
    }
    context_menu(&mut h, "ghost-conn", "Delete…");
    wait_for_label(&mut h, "Delete connection");
    h.run_steps(3);
    h.get_all_by_label("Delete").last().unwrap().click();
    step_until(&mut h, "the connection to go", |h| {
        h.query_all_by_label("ghost-conn").next().is_none()
    });
    h.run_steps(5);
    let saved = std::fs::read_to_string(dir.path().join("connections.toml")).unwrap();
    assert!(!saved.contains("ghost-conn"), "{saved}");
}

#[test]
fn driver_manager_opens_from_the_palette_and_lists_bundled_drivers() {
    let dir = tempfile::tempdir().unwrap();
    let mut h = harness_missing_driver(&dir);
    wait_for_label(&mut h, "Driver ghost is not installed");
    press(&mut h, Modifiers::COMMAND | Modifiers::SHIFT, Key::P);
    h.run_steps(2);
    h.get_by_label("Command palette")
        .type_text("driver manager");
    h.run_steps(3);
    press(&mut h, Modifiers::NONE, Key::Enter);
    wait_for_label(&mut h, "Search drivers");
    // Bundled drivers are listed, and the only way to add another is a local file.
    h.get_all_by_label("Fake").next().unwrap();
    h.get_by_label("Install from file…");
}

/// The sidecar driver `id` packaged by `scripts/package-driver.sh` from the workspace's
/// `exe`.
fn driver_file(dir: &std::path::Path, id: &str, exe: &str) -> std::path::PathBuf {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let binary = sqlr_testkit::workspace_binary(exe);
    let archive = dir.join(format!("{id}.tar.gz"));
    let packed = std::process::Command::new("sh")
        .arg(root.join("scripts/package-driver.sh"))
        .arg(id)
        .arg(&archive)
        .arg("--bin")
        .arg(binary)
        .output()
        .unwrap();
    assert!(
        packed.status.success(),
        "{}",
        String::from_utf8_lossy(&packed.stderr)
    );
    archive
}

/// App dependencies with the sidecar driver `id` installed from its file, like a user would.
fn deps_with_driver_file(dir: &std::path::Path, id: &str, exe: &str) -> AppDeps {
    let archive = driver_file(dir, id, exe);
    let (deps, _driver) = deps_with(dir, FakeScript::default());
    deps.engine.configure_drivers(&dir.join("data"), 5);
    deps.engine.inspect_manual_install(archive);
    let deadline = Instant::now() + Duration::from_secs(10);
    while !matches!(
        deps.engine.manual_install(),
        sqlr_engine::ManualState::Review(_)
    ) {
        assert!(
            Instant::now() < deadline,
            "{:?}",
            deps.engine.manual_install()
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    deps.engine.confirm_manual_install();
    let deadline = Instant::now() + Duration::from_secs(90);
    while deps.engine.drivers().get(id).is_none() {
        assert!(Instant::now() < deadline, "the driver never registered");
        std::thread::sleep(Duration::from_millis(10));
    }
    deps
}

/// The outcome is told on the driver's own page, and another driver's was open.
#[test]
fn installing_a_version_again_says_that_it_is_there() {
    let dir = tempfile::tempdir().unwrap();
    let deps = deps_with_driver_file(dir.path(), "hana", "sqlr-driver-hana");
    let app = SqlrApp::new(deps, &egui::Context::default());
    let mut h = Harness::builder()
        .with_size((1400.0, 900.0))
        .with_step_dt(0.01)
        .build_ui_state(|ui, app: &mut SqlrApp| app.ui(ui), app);
    h.run_steps(2);
    press(&mut h, Modifiers::COMMAND | Modifiers::SHIFT, Key::P);
    h.run_steps(2);
    h.get_by_label("Command palette")
        .type_text("driver manager");
    h.run_steps(3);
    press(&mut h, Modifiers::NONE, Key::Enter);
    wait_for_label(&mut h, "Install from file…");
    h.get_all_by_label("Fake").last().unwrap().click();
    h.run_steps(2);
    assert_eq!(
        h.query_all_by_label("Remove driver").count(),
        0,
        "the page of a driver that ships with sqlr"
    );
    h.run_steps(2);
    let archive = driver_file(dir.path(), "hana", "sqlr-driver-hana");
    h.state_mut().answer_driver_file(Some(archive));
    h.get_by_label("Install from file…").click();
    wait_for_label(&mut h, "Install anyway");
    h.get_by_label("Install anyway").click();
    let told = |h: &Harness<'_, SqlrApp>| {
        h.query_all_by_label_contains("is already installed")
            .count()
            > 0
    };
    let deadline = Instant::now() + Duration::from_secs(20);
    while !told(&h) {
        assert!(Instant::now() < deadline, "the refusal is not in sight");
        h.run_steps(1);
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn duckdb_installs_from_a_driver_file() {
    // DuckDB is not bundled (the embedded engine would double the app): its sidecar,
    // packaged and installed, announces the file form and runs queries in the engine.
    let dir = tempfile::tempdir().unwrap();
    let deps = deps_with_driver_file(dir.path(), "duckdb", "sqlr-driver-duckdb");
    let cfg = ConnectionConfig {
        id: "duck".into(),
        name: "duck".into(),
        driver: "duckdb".into(),
        group: None,
        color: None,
        values: [("path".to_string(), ":memory:".to_string())].into(),
        profile: None,
        save_secrets: true,
        agent_access: Default::default(),
    };
    deps.engine.connect(
        cfg,
        Secrets::default(),
        ConnectionProfile::builtins().remove(0),
    );
    let deadline = Instant::now() + Duration::from_secs(20);
    while !matches!(
        deps.engine.session_status("duck"),
        Some(sqlr_engine::SessionStatus::Connected(_))
    ) {
        assert!(
            Instant::now() < deadline,
            "{:?}",
            deps.engine.session_status("duck")
        );
        std::thread::sleep(Duration::from_millis(10));
    }

    let app = SqlrApp::new(deps, &egui::Context::default());
    let mut h = Harness::builder()
        .with_size((1400.0, 900.0))
        .with_step_dt(0.01)
        .build_ui_state(|ui, app: &mut SqlrApp| app.ui(ui), app);
    h.run_steps(2);
    h.state_mut().open_known_connection_for_tests("duckdb");
    h.run_steps(5);
    let (driver, values, _) = h.state().conn_dialog_form().expect("the connection dialog");
    assert_eq!(driver, "duckdb");
    assert_eq!(
        values.get("path").map(String::as_str),
        Some(":memory:"),
        "{values:?}"
    );
}

#[test]
fn a_url_waits_for_the_driver_it_needs() {
    let dir = tempfile::tempdir().unwrap();
    let archive = driver_file(dir.path(), "duckdb", "sqlr-driver-duckdb");
    let (deps, _driver) = deps_with(dir.path(), FakeScript::default());
    let postgres = sqlr_driver_postgres::PostgresDriver::new();
    deps.engine.drivers().register_shared(postgres);
    deps.engine.configure_drivers(&dir.path().join("data"), 5);
    let app = SqlrApp::new(deps, &egui::Context::default());
    let mut h = Harness::builder()
        .with_size((1400.0, 900.0))
        .with_step_dt(0.01)
        .build_ui_state(|ui, app: &mut SqlrApp| app.ui(ui), app);
    h.run_steps(2);
    h.state_mut().open_known_connection_for_tests("postgresql");
    h.run_steps(3);
    h.get(By::new().role(Role::TextInput).label("URL")).click();
    h.run_steps(2);
    h.event(egui::Event::Paste("duckdb:/data/shop.duckdb".into()));
    h.run_steps(3);
    h.get_by_label("Install it…").click();
    wait_for_label(&mut h, "Install from file…");

    // A wrong file is told as such, and the right one can still be chosen.
    let wrong = dir.path().join("shop.csv");
    std::fs::write(&wrong, "id,name\n1,Ada\n").unwrap();
    h.state_mut().answer_driver_file(Some(wrong));
    h.get_by_label("Install from file…").click_accesskit();
    step_until(&mut h, "the wrong file to be refused", |h| {
        let toasts = h.state().toast_texts();
        toasts
            .iter()
            .any(|t| t.contains("shop.csv is not a driver file"))
    });
    h.state_mut().answer_driver_file(Some(archive));
    h.get_by_label("Install from file…").click_accesskit();
    // Reading and unpacking a debug build takes long on a busy machine.
    step_until_within(&mut h, Duration::from_secs(60), "Install anyway", |h| {
        h.query_by_label("Install anyway").is_some()
    });
    h.get_by_label("Install anyway").click_accesskit();
    let deadline = Instant::now() + Duration::from_secs(120);
    let on_duckdb = |h: &Harness<'static, SqlrApp>| {
        let form = h.state().conn_dialog_form();
        form.is_some_and(|(driver, _, _)| driver == "duckdb")
    };
    while !on_duckdb(&h) {
        assert!(Instant::now() < deadline, "the form never opened");
        h.step();
        std::thread::sleep(Duration::from_millis(10));
    }
    h.run_steps(3);
    let (_, values, _) = h.state().conn_dialog_form().unwrap();
    assert_eq!(values["path"], "/data/shop.duckdb");
    // The form is in front.
    assert!(h.query_by_label("Install from file…").is_none());
}

#[test]
fn hana_connection_form_from_manifest() {
    // The real HANA sidecar, packaged and installed like a user would: its form (and its
    // TLS and redirect options) comes from the manifest it announces.
    let dir = tempfile::tempdir().unwrap();
    let deps = deps_with_driver_file(dir.path(), "hana", "sqlr-driver-hana");
    let app = SqlrApp::new(deps, &egui::Context::default());
    let mut h = Harness::builder()
        .with_size((1400.0, 900.0))
        .with_step_dt(0.01)
        .build_ui_state(|ui, app: &mut SqlrApp| app.ui(ui), app);
    // Editor scenarios explicitly open their initial query; startup shows the homepage.
    h.run_steps(2);
    h.key_press_modifiers(egui::Modifiers::COMMAND, egui::Key::T);
    h.run_steps(3);
    h.state_mut().open_known_connection_for_tests("sap-hana");
    h.run_steps(5);
    let (driver, _, _) = h.state().conn_dialog_form().expect("the connection dialog");
    assert_eq!(driver, "hana");
    // The form follows the manifest: its defaults are the announced ones.
    let (_, values, _) = h.state().conn_dialog_form().unwrap();
    assert_eq!(
        values.get("port").map(String::as_str),
        Some("30015"),
        "{values:?}"
    );
    assert_eq!(
        values.get("tls").map(String::as_str),
        Some("true"),
        "{values:?}"
    );
    assert_eq!(
        values.get("pin_redirect").map(String::as_str),
        Some("false"),
        "{values:?}"
    );
    // Its groups are tabs: TLS and Advanced hold the options the HANA notes ask for.
    for (tab, field) in [
        ("TLS", "Skip verification"),
        ("Advanced", "Pin the redirect"),
    ] {
        h.get_all_by_label(tab)
            .next()
            .unwrap_or_else(|| panic!("tab {tab}"))
            .click();
        h.run_steps(3);
        assert!(
            h.query_all_by_label(field).next().is_some(),
            "{field} under {tab}"
        );
    }
}

#[test]
fn a_sidecar_connection_gets_its_dialect_once_connected() {
    // The echo driver, installed from a file, announces its dialect only on connect.
    let examples = sqlr_testkit::workspace_binary("examples/echo_driver");
    let dir = tempfile::tempdir().unwrap();
    let pack = dir.path().join("pack");
    std::fs::create_dir_all(&pack).unwrap();
    std::fs::copy(&examples, pack.join("echo")).unwrap();
    std::fs::write(
        pack.join("driver.toml"),
        "id = \"echo\"\nversion = \"1.0.0\"\nexecutable = \"echo\"\n",
    )
    .unwrap();
    let archive = dir.path().join("echo.tar.gz");
    assert!(
        std::process::Command::new("tar")
            .arg("-czf")
            .arg(&archive)
            .arg("-C")
            .arg(&pack)
            .arg(".")
            .status()
            .unwrap()
            .success()
    );

    let (deps, _driver) = deps_with(dir.path(), FakeScript::default());
    let mut cfg = deps.repo.list().unwrap().remove(0);
    cfg.driver = "echo".into();
    deps.repo.save(&cfg, &Secrets::default()).unwrap();
    deps.engine.configure_drivers(&dir.path().join("data"), 5);
    deps.engine.inspect_manual_install(archive);
    let deadline = Instant::now() + Duration::from_secs(20);
    while !matches!(
        deps.engine.manual_install(),
        sqlr_engine::ManualState::Review(_)
    ) {
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(10));
    }
    deps.engine.confirm_manual_install();
    while deps.engine.drivers().get("echo").is_none() {
        assert!(Instant::now() < deadline, "the driver never registered");
        std::thread::sleep(Duration::from_millis(10));
    }
    let app = SqlrApp::new(deps, &egui::Context::default());
    let mut h = Harness::builder()
        .with_size((1400.0, 900.0))
        .with_step_dt(0.01)
        .build_ui_state(|ui, app: &mut SqlrApp| app.ui(ui), app);
    // Editor scenarios explicitly open their initial query; startup shows the homepage.
    h.run_steps(2);
    h.key_press_modifiers(egui::Modifiers::COMMAND, egui::Key::T);
    h.run_steps(3);
    assert!(
        !h.state().has_dialect("c1"),
        "unknown before the first connection"
    );
    h.state_mut().connect_for_tests("c1");
    step_until(&mut h, "the dialect of the connected sidecar", |h| {
        h.state().has_dialect("c1")
    });
}

#[test]
fn remapped_run_reaches_engine_and_old_binding_stops_running() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("keymap.toml"),
        "preset = 'sqlr'\n[bindings]\nrun_statement = ['Alt+R']\n",
    )
    .unwrap();
    let (mut h, driver) = harness_with_driver(&dir);
    open_orders(&mut h);
    replace_text(&mut h, "select 42");
    let before = driver.executed().len();
    press(&mut h, Modifiers::COMMAND, Key::Enter);
    h.run_steps(5);
    assert_eq!(driver.executed().len(), before);
    press(&mut h, Modifiers::ALT, Key::R);
    step_until(&mut h, "remapped run", |_| {
        driver.executed().len() == before + 1
    });
    assert_eq!(
        driver.executed().last().map(String::as_str),
        Some("select 42")
    );
}

#[test]
fn operations_panel_closes_and_reopens_from_the_view_menu() {
    let dir = tempfile::tempdir().unwrap();
    let mut h = harness(&dir);
    for _ in 0..2 {
        h.get_by_label("View").click();
        h.run_steps(2);
        h.get_by_label_contains("Operations").click();
        h.run_steps(2);
        h.get_by_label("No operations");
        h.get_by_label("Close Operations").click();
        h.run_steps(2);
        assert!(h.query_by_label("No operations").is_none());
        assert!(h.query_by_label("Close Operations").is_none());
    }
}

#[test]
fn cancel_hung_connect_from_operations() {
    let dir = tempfile::tempdir().unwrap();
    let (mut h, _) = harness_with_script(
        &dir,
        FakeScript {
            block_on_connect: true,
            ..Default::default()
        },
    );
    // Without a tab on it, connecting is the only operation.
    press(&mut h, Modifiers::COMMAND, Key::W);
    h.run_steps(2);
    let places = |h: &Harness<'_, SqlrApp>| {
        ["Settings", "Command palette", "Terminal"].map(|l| h.get_by_label(l).rect())
    };
    let before = places(&h);
    h.state_mut().connect_for_tests("c1");
    step_until(&mut h, "activity chip", |h| {
        h.query_by_label_contains("Operations (1)").is_some()
    });
    // It appears where nothing has to move for it.
    assert_eq!(places(&h), before);
    h.get_by_label_contains("Operations (1)").click();
    h.run_steps(2);
    h.get_by_label("Cancel").click();
    step_until(&mut h, "cancelled connect", |h| {
        h.query_by_label("Cancelled").is_some()
    });
    // The failed attempt can be retried from the same explorer connection.
    h.state_mut().connect_for_tests("c1");
    step_until(&mut h, "retry", |h| {
        h.query_by_label_contains("Operations (1)").is_some()
    });
}

#[test]
fn saved_mongodb_connection_offers_install_without_downloading_or_changing_it() {
    let dir = tempfile::tempdir().unwrap();
    let (deps, _) = deps_with(dir.path(), FakeScript::default());
    let mut cfg = deps.repo.list().unwrap().remove(0);
    cfg.driver = "mongodb".into();
    cfg.name = "saved-mongo".into();
    cfg.values.insert("host".into(), "mongo.example".into());
    cfg.values.insert("tls".into(), "true".into());
    deps.repo.save(&cfg, &Secrets::default()).unwrap();
    let before = std::fs::read(dir.path().join("connections.toml")).unwrap();
    deps.engine.configure_drivers(&dir.path().join("data"), 5);
    let app = SqlrApp::new(deps, &egui::Context::default());
    let mut h = Harness::builder()
        .with_size((1400.0, 900.0))
        .with_step_dt(0.01)
        .build_ui_state(|ui, app: &mut SqlrApp| app.ui(ui), app);
    step_until(&mut h, "saved-mongo", |h| {
        h.query_all_by_label("saved-mongo").next().is_some()
    });
    wait_for_label(&mut h, "Driver MongoDB is not installed");
    h.get_by_label("saved-mongo").click_secondary();
    h.run_steps(2);
    h.get_by_label("Connect").click();
    wait_for_label(&mut h, "Download and install");
    h.run_steps(10);
    assert!(
        h.state().driver_install_jobs().is_empty(),
        "opening the install invitation downloads nothing"
    );
    assert_eq!(
        std::fs::read(dir.path().join("connections.toml")).unwrap(),
        before
    );
}

#[test]
fn saved_mongodb_connection_connects_after_installing_its_driver_file() {
    sqlr_testkit::skip_container_tests!("MONGO");
    let _lock = sqlr_testkit::TestLock::acquire("mongo");
    let dir = tempfile::tempdir().unwrap();
    let deps = deps_with_driver_file(dir.path(), "mongodb", "sqlr-driver-mongodb");
    let (host, port) = sqlr_testkit::service("MONGO");
    let cfg = ConnectionConfig {
        id: "saved-mongo".into(),
        name: "saved-mongo".into(),
        driver: "mongodb".into(),
        group: None,
        color: None,
        profile: None,
        save_secrets: true,
        agent_access: Default::default(),
        values: [
            ("host".into(), host),
            ("port".into(), port.to_string()),
            ("database".into(), "test".into()),
        ]
        .into(),
    };
    deps.repo.save(&cfg, &Secrets::default()).unwrap();
    let before = std::fs::read(dir.path().join("connections.toml")).unwrap();
    deps.engine.connect(
        cfg,
        Secrets::default(),
        ConnectionProfile::builtins().remove(0),
    );
    let deadline = Instant::now() + Duration::from_secs(20);
    while !matches!(
        deps.engine.session_status("saved-mongo"),
        Some(sqlr_engine::SessionStatus::Connected(_))
    ) {
        assert!(
            Instant::now() < deadline,
            "{:?}",
            deps.engine.session_status("saved-mongo")
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(
        std::fs::read(dir.path().join("connections.toml")).unwrap(),
        before
    );
    let app = SqlrApp::new(deps, &egui::Context::default());
    let mut h = Harness::builder()
        .with_size((1400.0, 900.0))
        .with_step_dt(0.01)
        .build_ui_state(|ui, app: &mut SqlrApp| app.ui(ui), app);
    step_until(&mut h, "saved-mongo", |h| {
        h.query_all_by_label("saved-mongo").next().is_some()
    });
    assert!(
        h.query_all_by_label("Driver MongoDB is not installed")
            .next()
            .is_none()
    );
}

/// Regenerates the manual's Driver Manager image from the running app UI.
#[test]
#[ignore = "writes a manual screenshot; needs a wgpu adapter"]
fn mongodb_driver_manager_manual_screenshot() {
    let dir = tempfile::tempdir().unwrap();
    let (mut deps, _fake) = deps_with(dir.path(), FakeScript::default());
    for cfg in deps.repo.list().unwrap() {
        deps.repo.delete(&cfg.id, &["password".into()]).unwrap();
    }
    let mut drivers = DriverRegistry::default();
    drivers.register(sqlr_driver_postgres::PostgresDriver::new());
    drivers.register(sqlr_driver_mysql::MysqlDriver::new());
    drivers.register(sqlr_driver_mssql::SqlServerDriver::new());
    drivers.register(sqlr_driver_oracle::OracleDriver::new());
    drivers.register(sqlr_driver_sqlite::SqliteDriver::new());
    drivers.register(sqlr_driver_snowflake::SnowflakeDriver::new());
    drivers.register(sqlr_driver_clickhouse::ClickHouseDriver::new());
    drivers.register(sqlr_driver_elastic::ElasticDriver::new());
    drivers.register(sqlr_driver_redis::RedisDriver::new());
    deps.engine = Engine::new(drivers, Arc::new(|| {}));
    deps.engine.configure_drivers(&dir.path().join("data"), 5);
    deps.settings.theme = ThemePref::Dark;
    let app = SqlrApp::new(deps, &egui::Context::default());
    let mut h = Harness::builder()
        .with_size((1280.0, 800.0))
        .with_step_dt(0.01)
        .build_ui_state(|ui, app: &mut SqlrApp| app.ui(ui), app);
    sqlr_ui::theme::install_fonts(&h.ctx, &[]);
    h.run_steps(3);
    press(&mut h, Modifiers::COMMAND | Modifiers::SHIFT, Key::P);
    h.run_steps(2);
    h.get_by_label("Command palette")
        .type_text("driver manager");
    h.run_steps(3);
    press(&mut h, Modifiers::NONE, Key::Enter);
    wait_for_label(&mut h, "Search drivers");
    h.get_by_label("Search drivers").click();
    h.run_steps(2);
    h.get_by_label("Search drivers").type_text("MongoDB");
    wait_for_label(&mut h, "Download and install");
    h.run_steps(8);
    h.render()
        .unwrap()
        .save(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../docs/manual/images/drivers/manager.png"),
        )
        .unwrap();
}

/// An app on a server that wants the password `hunter2`, with `saved` as the password the
/// connection saved.
fn harness_with_saved_password(
    dir: &tempfile::TempDir,
    saved: &str,
) -> (
    Harness<'static, SqlrApp>,
    Arc<FakeDriver>,
    Arc<MemorySecretStore>,
) {
    let script = FakeScript {
        password: Some("hunter2".into()),
        ..Default::default()
    };
    let (mut deps, driver) = deps_with(dir.path(), script);
    let store = Arc::new(MemorySecretStore::default());
    deps.engine.set_secret_store(store.clone());
    deps.repo = ConnectionRepo::open(dir.path(), Box::new(store.clone())).unwrap();
    let cfg = deps.repo.list().unwrap().remove(0);
    let secrets = Secrets([("password".to_string(), saved.to_string())].into());
    deps.repo.save(&cfg, &secrets).unwrap();
    let app = SqlrApp::new(deps, &egui::Context::default());
    let mut h = Harness::builder()
        .with_size((1400.0, 900.0))
        .with_step_dt(0.01)
        .build_ui_state(|ui, app: &mut SqlrApp| app.ui(ui), app);
    h.run_steps(2);
    h.key_press_modifiers(egui::Modifiers::COMMAND, egui::Key::T);
    h.run_steps(2);
    (h, driver, store)
}

fn stored_password(store: &MemorySecretStore) -> Option<String> {
    use sqlr_store::SecretStore;
    store.get("c1", "password").unwrap()
}

#[test]
fn a_refused_saved_password_is_asked_and_the_run_goes_on() {
    let dir = tempfile::tempdir().unwrap();
    let (mut h, driver, store) = harness_with_saved_password(&dir, "old");
    replace_text(&mut h, "select 1");
    press(&mut h, Modifiers::COMMAND, Key::Enter);
    // The prompt says what the server answered and is ready to type into.
    wait_for_label(&mut h, "Connect to fake-conn");
    assert!(
        h.query_all_by_label("password authentication failed")
            .next()
            .is_some()
    );
    h.run_steps(3);
    type_text(&mut h, "hunter2");
    h.get_by_label("Connect").click();
    step_until(&mut h, "the run that was waiting", |_| {
        driver.executed().iter().any(|s| s == "select 1")
    });
    // The password that worked replaced the saved one.
    step_until(&mut h, "the saved password", |_| {
        stored_password(&store).as_deref() == Some("hunter2")
    });
    assert_eq!(
        driver
            .executed()
            .iter()
            .filter(|s| *s == "select 1")
            .count(),
        1
    );
}

/// Someone who types without waiting: the first key arrives in the frame after the prompt was
/// first drawn, and Return right after the last one.
#[test]
fn a_password_typed_as_soon_as_the_prompt_shows_is_kept_whole() {
    for (from_the_editor, at_once) in [(true, false), (true, true), (false, false), (false, true)] {
        let dir = tempfile::tempdir().unwrap();
        let (mut h, _, _) = harness_with_saved_password(&dir, "old");
        replace_text(&mut h, "select 1");
        if from_the_editor {
            press(&mut h, Modifiers::COMMAND, Key::Enter);
        } else {
            h.get_by_label("Expand fake-conn").click();
        }
        for _ in 0..2_000 {
            if h.query_by_label("Connect to fake-conn").is_some() {
                break;
            }
            h.step();
        }
        let enter = |pressed| egui::Event::Key {
            key: Key::Enter,
            physical_key: None,
            pressed,
            repeat: false,
            modifiers: Modifiers::NONE,
        };
        if at_once {
            h.event(egui::Event::Text("hunter2".into()));
            h.event(enter(true));
            h.event(enter(false));
            h.step();
        } else {
            for c in "hunter2".chars() {
                h.event(egui::Event::Text(c.into()));
                h.step();
            }
            h.event(enter(true));
            h.step();
            h.event(enter(false));
        }
        let what = format!("from the editor: {from_the_editor}, at once: {at_once}");
        step_until(&mut h, &format!("the connection, {what}"), |h| {
            h.query_all_by_label("connected").next().is_some()
        });
        assert!(h.query_by_label("Connect to fake-conn").is_none(), "{what}");
        assert_eq!(h.state_mut().active_text().unwrap(), "select 1", "{what}");
    }
}

#[test]
fn the_first_password_question_does_not_speak_of_a_refusal() {
    let dir = tempfile::tempdir().unwrap();
    let (mut h, _, _) = harness_with_saved_password(&dir, "");
    context_menu(&mut h, "fake-conn", "Connect");
    wait_for_label(&mut h, "Connect to fake-conn");
    h.get_by_label("No password was sent yet");
    assert!(h.query_by_label("The server refused the login").is_none());
    h.run_steps(3);
    type_text(&mut h, "typo");
    h.get_by_label("Connect").click();
    wait_for_label(&mut h, "The server refused the login");
}

#[test]
fn a_mistyped_password_is_not_saved() {
    let dir = tempfile::tempdir().unwrap();
    let (mut h, _, store) = harness_with_saved_password(&dir, "old");
    context_menu(&mut h, "fake-conn", "Connect");
    wait_for_label(&mut h, "Connect to fake-conn");
    h.run_steps(3);
    type_text(&mut h, "typo");
    h.get_by_label("Connect").click();
    h.run_steps(5);
    // Refused again: the prompt comes back, and the saved password is still the old one.
    wait_for_label(&mut h, "Connect to fake-conn");
    assert_eq!(stored_password(&store).as_deref(), Some("old"));
    h.get_by_label("Cancel").click();
    h.run_steps(20);
    assert!(h.query_by_label("Connect to fake-conn").is_none());
}

#[test]
fn a_run_on_an_unreachable_server_offers_the_way_out() {
    let dir = tempfile::tempdir().unwrap();
    let (mut h, driver) = harness_with_script(
        &dir,
        FakeScript {
            connect_error: Some(DriverError::new(
                ErrorKind::Connection,
                "connection refused",
            )),
            ..Default::default()
        },
    );
    replace_text(&mut h, "select 1");
    press(&mut h, Modifiers::COMMAND, Key::Enter);
    wait_for_label(&mut h, "Reconnect");
    assert!(
        h.query_all_by_label_contains("Nothing is listening at fake-host")
            .next()
            .is_some()
    );
    assert!(h.query_by_label("not connected").is_none());
    let before = driver.connects().len();
    h.get_by_label("Reconnect").click();
    step_until(&mut h, "another connect", |_| {
        driver.connects().len() > before
    });
    h.get_by_label("Edit connection…").click();
    wait_for_label(&mut h, "Edit connection");
}

/// A firewall that swallows the packets: the wait is for the connection, not for the query,
/// and so is the failure.
#[test]
fn a_run_that_waits_for_the_connection_says_so() {
    let dir = tempfile::tempdir().unwrap();
    let (mut h, _) = harness_with_script(
        &dir,
        FakeScript {
            connect_error: Some(DriverError::new(ErrorKind::Timeout, "timed out")),
            connect_delay: Some(std::time::Duration::from_millis(400)),
            ..Default::default()
        },
    );
    replace_text(&mut h, "select 1");
    press(&mut h, Modifiers::COMMAND, Key::Enter);
    step_until(&mut h, "the wait", |h| {
        h.query_all_by_label("Waiting for the connection…")
            .next()
            .is_some()
    });
    wait_for_label(&mut h, "Reconnect");
    h.get_by_label("Edit connection…");
    assert!(h.query_by_label("Query failed").is_none(), "no query ran");
}

/// The explorer connected before the server went away and has not noticed yet: the tab's own
/// session decides what its error says.
#[test]
fn a_run_on_a_server_that_went_away_does_not_say_the_connection_is_up() {
    let dir = tempfile::tempdir().unwrap();
    let (mut h, driver) = harness_with_script(
        &dir,
        FakeScript {
            connect_error: Some(DriverError::new(
                ErrorKind::Connection,
                "connection refused",
            )),
            connects_before_error: 1,
            ..Default::default()
        },
    );
    h.get_by_label("Expand fake-conn").click();
    step_until(&mut h, "the explorer's connect", |_| {
        driver.connects().len() == 1
    });
    h.run_steps(5);
    replace_text(&mut h, "select 1");
    press(&mut h, Modifiers::COMMAND, Key::Enter);
    wait_for_label(&mut h, "Reconnect");
    assert!(h.query_by_label("Query failed").is_none(), "no query ran");
    assert!(
        h.query_by_label("The connection is up: run the statement again")
            .is_none()
    );
}

#[test]
fn a_failed_apply_stays_above_the_grid() {
    let dir = tempfile::tempdir().unwrap();
    let mut script = orders_table_script();
    script.fail_matching = Some("UPDATE".into());
    let (mut h, _) = harness_with_script(&dir, script);
    type_total(&mut h, true);
    h.get_by_label("Apply").click();
    wait_for_label(&mut h, "Nothing was applied");
    // It is no toast: it stays, with the edits, until it is dismissed.
    assert!(h.state().toast_texts().is_empty());
    h.get_by_label("1 pending change");
    h.get_by_label("Dismiss").click();
    h.run_steps(3);
    assert!(h.query_by_label("Nothing was applied").is_none());
}

#[test]
fn a_cancelled_password_prompt_does_not_come_back_in_a_dialog() {
    let dir = tempfile::tempdir().unwrap();
    let script = FakeScript {
        password: Some("hunter2".into()),
        ..Default::default()
    };
    let (deps, _) = deps_with(dir.path(), script);
    let mut cfg = deps.repo.list().unwrap().remove(0);
    cfg.save_secrets = false;
    deps.repo.save(&cfg, &Secrets::default()).unwrap();
    let app = SqlrApp::new(deps, &egui::Context::default());
    let mut h = Harness::builder()
        .with_size((1400.0, 900.0))
        .with_step_dt(0.01)
        .build_ui_state(|ui, app: &mut SqlrApp| app.ui(ui), app);
    h.run_steps(2);
    h.state_mut().open_compare_for_tests("c1");
    // What is typed stays typed (the prompt is not made again at every frame).
    enter_password(&mut h, "hunter2");
    step_until(&mut h, "the connection", |h| {
        h.query_all_by_label("connected").next().is_some()
    });
    assert!(h.query_by_label("Connect to fake-conn").is_none());
}

#[test]
fn a_menu_command_leaves_the_keyboard_in_the_editor() {
    let dir = tempfile::tempdir().unwrap();
    let mut h = harness(&dir);
    replace_text(&mut h, "select 1");
    h.get_by_label("Edit").click();
    h.run_steps(3);
    h.get_by_label("Toggle line comment").click();
    h.run_steps(5);
    assert_eq!(h.state_mut().active_text().unwrap(), "-- select 1");
    type_text(&mut h, "x");
    assert_eq!(h.state_mut().active_text().unwrap(), "-- select 1x");
    // A menu closed without a choice, and a toolbar button.
    h.get_by_label("View").click();
    h.run_steps(3);
    press(&mut h, Modifiers::NONE, Key::Escape);
    h.run_steps(3);
    type_text(&mut h, "y");
    h.get_by_label("Toggle value panel").click();
    h.run_steps(3);
    type_text(&mut h, "z");
    assert_eq!(h.state_mut().active_text().unwrap(), "-- select 1xyz");
}

#[test]
fn a_closed_dialog_gives_the_keyboard_back_to_the_editor() {
    let dir = tempfile::tempdir().unwrap();
    let mut h = harness(&dir);
    replace_text(&mut h, "select 1");
    // From the toolbar and from the keyboard, with a field of the dialog focused meanwhile.
    h.get_by_label("Settings").click();
    h.run_steps(5);
    press(&mut h, Modifiers::NONE, Key::Escape);
    h.run_steps(5);
    type_text(&mut h, "2");
    assert_eq!(h.state_mut().active_text().unwrap(), "select 12");
    press(&mut h, Modifiers::COMMAND, Key::Comma);
    h.run_steps(5);
    h.get_by_label("Editor");
    press(&mut h, Modifiers::NONE, Key::Escape);
    h.run_steps(5);
    type_text(&mut h, "3");
    assert_eq!(h.state_mut().active_text().unwrap(), "select 123");
}

#[test]
fn an_editor_command_of_a_menu_works_when_nothing_has_the_keyboard() {
    let dir = tempfile::tempdir().unwrap();
    let mut h = harness(&dir);
    replace_text(&mut h, "select 1");
    h.ctx.memory_mut(|m| {
        if let Some(id) = m.focused() {
            m.surrender_focus(id);
        }
    });
    h.run_steps(3);
    h.get_by_label("Edit").click();
    h.run_steps(3);
    h.get_by_label("Toggle line comment").click();
    h.run_steps(5);
    assert_eq!(h.state_mut().active_text().unwrap(), "-- select 1");
}

/// The accessibility tree must not name a focused widget that is gone: its consumers panic,
/// this harness as well as the platform's. A click that takes away the place the keyboard was
/// in must not give the keyboard back to it.
#[test]
fn a_click_that_closes_the_focused_place_leaves_no_focus_there() {
    let dir = tempfile::tempdir().unwrap();
    let mut h = harness(&dir);
    replace_text(&mut h, "select 1");
    press(&mut h, Modifiers::COMMAND, Key::Enter);
    step_until(&mut h, "the run", |h| {
        h.query_all_by_label("Connected").next().is_some()
    });
    h.get_by_label("Toggle history panel").click();
    step_until(&mut h, "the entry", |h| {
        h.query_all_by_label("select 1").next().is_some()
    });
    press(&mut h, Modifiers::NONE, Key::ArrowDown);
    h.run_steps(3);
    h.get_by_label("Toggle history panel").click();
    h.run_steps(5);
    assert!(h.query_by_label("Query history").is_none());
}

#[test]
fn a_tab_closed_from_the_menu_leaves_no_focus_in_its_editor() {
    let dir = tempfile::tempdir().unwrap();
    let mut h = harness(&dir);
    replace_text(&mut h, "select 1");
    h.get_by_label("File").click();
    h.run_steps(3);
    h.get_by_label_contains("Close tab").click();
    h.run_steps(5);
    assert!(h.state_mut().active_text().is_none());
}

#[test]
fn running_again_keeps_the_width_given_to_a_column() {
    let dir = tempfile::tempdir().unwrap();
    let mut h = harness(&dir);
    let header = |h: &Harness<'static, SqlrApp>| {
        h.query_by_role_and_label(egui::accesskit::Role::ColumnHeader, "n")
            .map(|n| n.rect())
    };
    replace_text(&mut h, "select 1");
    press(&mut h, Modifiers::COMMAND, Key::Enter);
    step_until(&mut h, "the rows", |h| header(h).is_some());
    h.run_steps(5);
    let before = header(&h).unwrap();
    let edge = before.right_center();
    for (dx, pressed) in [(0.0, Some(true)), (60.0, None), (120.0, Some(false))] {
        let pos = edge + egui::vec2(dx, 0.0);
        h.event(egui::Event::PointerMoved(pos));
        h.step();
        if let Some(pressed) = pressed {
            h.event(egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: Modifiers::NONE,
            });
            h.step();
        }
    }
    h.run_steps(3);
    let wide = header(&h).unwrap().width();
    assert!(wide > before.width() + 80.0, "{wide} after {before:?}");
    replace_text(&mut h, "select 2");
    press(&mut h, Modifiers::COMMAND, Key::Enter);
    h.run_steps(5);
    step_until(&mut h, "the rows again", |h| header(h).is_some());
    h.run_steps(5);
    assert_eq!(header(&h).unwrap().width(), wide);
}

#[test]
fn inserting_a_past_query_without_a_tab_opens_one() {
    let dir = tempfile::tempdir().unwrap();
    let mut h = harness(&dir);
    replace_text(&mut h, "select 1");
    press(&mut h, Modifiers::COMMAND, Key::Enter);
    step_until(&mut h, "the run", |h| {
        h.query_all_by_label("Connected").next().is_some()
    });
    h.run_steps(5);
    h.get_by_label("Toggle history panel").click();
    step_until(&mut h, "the entry", |h| {
        h.query_all_by_label("Insert into editor").next().is_some() || {
            h.query_all_by_label("select 1").next().is_some()
        }
    });
    press(&mut h, Modifiers::COMMAND, Key::W);
    h.run_steps(3);
    assert!(h.state_mut().active_text().is_none());
    h.get_all_by_label("select 1")
        .last()
        .unwrap()
        .click_secondary();
    h.run_steps(3);
    h.get_by_label("Insert into editor").click();
    h.run_steps(3);
    assert_eq!(h.state_mut().active_text().unwrap(), "select 1");
}

#[test]
fn the_editor_has_its_height_again_after_a_small_window() {
    let dir = tempfile::tempdir().unwrap();
    let mut h = harness(&dir);
    let height = |h: &Harness<'static, SqlrApp>| h.get_by_label("SQL editor").rect().height();
    h.run_steps(5);
    let before = height(&h);
    h.set_size(egui::vec2(900.0, 330.0));
    h.run_steps(5);
    assert!(height(&h) < before);
    h.set_size(egui::vec2(1400.0, 900.0));
    h.run_steps(5);
    assert_eq!(height(&h), before);
    // Dragged, it keeps the new height through the same.
    let edge = h.get_by_label("SQL editor").rect().center_bottom();
    h.drag_at(edge);
    h.run_steps(2);
    h.hover_at(edge + egui::vec2(0.0, 100.0));
    h.run_steps(2);
    h.drop_at(edge + egui::vec2(0.0, 100.0));
    h.run_steps(5);
    let taller = height(&h);
    assert!((taller - before - 100.0).abs() < 4.0, "{before} {taller}");
    h.set_size(egui::vec2(900.0, 330.0));
    h.run_steps(5);
    h.set_size(egui::vec2(1400.0, 900.0));
    h.run_steps(5);
    assert_eq!(height(&h), taller);
}

/// Without the system menu bar the About window is sqlr's own, in Help and in the palette.
#[test]
fn about_shows_the_version() {
    let dir = tempfile::tempdir().unwrap();
    let mut h = harness(&dir);
    h.get_by_label("Help").click();
    h.run_steps(2);
    h.get_by_label("About sqlr").click();
    h.run_steps(3);
    h.get_by_label(concat!("Version ", env!("CARGO_PKG_VERSION")));
    h.key_press(egui::Key::Escape);
    h.run_steps(5);
    assert!(h.query_by_label_contains("Version ").is_none());
}

/// The profile of a connection has flags of its own: its settings show them on, and say who
/// switched them on.
#[test]
fn the_settings_of_a_connection_show_the_flags_of_its_profile() {
    let dir = tempfile::tempdir().unwrap();
    let (mut h, _driver) = harness_with_profile(&dir, "production");
    press(&mut h, Modifiers::COMMAND, Key::Comma);
    h.run_steps(5);
    // The first one is the explorer's.
    h.get_all_by_label("Connections").last().unwrap().click();
    h.run_steps(3);
    let on = |h: &Harness<'static, SqlrApp>| {
        let flag = h.get_by_role_and_label(Role::CheckBox, "Confirm writes");
        let node = flag.accesskit_node();
        (
            node.toggled() == Some(egui::accesskit::Toggled::True),
            node.is_disabled(),
        )
    };
    assert_eq!(on(&h), (false, false), "the global value");
    let mut shown = "Global";
    for level in ["Profile: Production", "Connection: fake-conn"] {
        h.get(By::new().role(Role::ComboBox).value(shown)).click();
        shown = level;
        h.run_steps(3);
        h.get_by_role_and_label(Role::Button, level).click();
        h.run_steps(3);
        assert_eq!(on(&h), (true, true), "{level}");
        assert_eq!(
            h.query_all_by_label("on in the Production profile").count(),
            2,
            "{level}: writes and destructive statements"
        );
    }
    // Of the groups of a section only those with something to set are named.
    h.get_by_label("General").click();
    h.run_steps(3);
    h.get_by_label("Execution");
    assert!(h.query_by_label("Updates").is_none());
    assert!(h.query_by_label("Operations").is_none());
    // A section that is the same for every connection shows its settings all the same.
    h.get_by_label("Appearance").click();
    h.run_steps(3);
    h.get_by_label("Dark");
    assert!(
        h.query(By::new().role(Role::ComboBox).value(shown))
            .is_none()
    );
    // The level is still the chosen one where it counts, and a search says where to look.
    h.get_by_label("Result grid").click();
    h.run_steps(3);
    h.get(By::new().role(Role::ComboBox).value(shown));
    h.get(By::new().predicate(|n| n.placeholder() == Some("Search settings")))
        .click();
    h.run_steps(2);
    type_text(&mut h, "accent");
    h.run_steps(3);
    h.get_by_label("What matches is the same for every connection: choose Global above.");
}

#[test]
fn the_shortcuts_window_is_searched_at_once() {
    let dir = tempfile::tempdir().unwrap();
    let mut h = harness(&dir);
    replace_text(&mut h, "select 1");
    h.get_by_label("Help").click();
    h.run_steps(2);
    h.get_by_label("Keyboard Shortcuts").click();
    h.run_steps(5);
    type_text(&mut h, "savepoint-nothing");
    h.run_steps(2);
    assert!(h.query_by_label("Toggle line comment").is_none());
    press(&mut h, Modifiers::NONE, Key::Escape);
    h.run_steps(3);
    assert_eq!(h.state_mut().active_text().unwrap(), "select 1");
    // The next time it lists them all.
    h.get_by_label("Help").click();
    h.run_steps(2);
    h.get_by_label("Keyboard Shortcuts").click();
    h.run_steps(5);
    h.get_by_label("Toggle line comment");
}
