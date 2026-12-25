//! Administration in the app, on the fake driver: the users and roles
//! tab (preview, apply, masked passwords), the sessions tab (confirmations, auto-refresh),
//! the server tab, the menus that open them, and the object editor's Permissions.

use std::sync::Arc;
use std::time::{Duration, Instant};

use egui::accesskit::{Role, Toggled};
use egui_kittest::Harness;
use egui_kittest::kittest::{By, NodeT, Queryable};
use sqlr_app::{AppDeps, SqlrApp};
use sqlr_core::{
    AdminSupport, CatalogColumn, CatalogRelation, ColumnDef, ConnectionConfig, DriverError,
    ErrorKind, Grant, LockInfo, Node, NodeKind, NodePath, ObjectDef, ObjectEditing, ObjectKind,
    ObjectRef, RelationKind, RoleDef, RoleField, SchemaCatalog, Secrets, ServerProperty,
    SessionInfo, TableDef, TableRef, TableStats,
};
use sqlr_engine::{DriverRegistry, Engine};
use sqlr_store::{ConnectionRepo, MemorySecretStore, Settings};
use sqlr_testkit::{FakeAdmin, FakeDriver, FakeScript};

const TIMEOUT: Duration = Duration::from_secs(5);

fn node(parent: &NodePath, name: &str, kind: NodeKind) -> Node {
    Node {
        path: parent.child(name),
        name: name.into(),
        kind,
        has_children: kind != NodeKind::Table,
        detail: None,
    }
}

fn orders_ref() -> ObjectRef {
    ObjectRef {
        kind: ObjectKind::Table,
        database: None,
        schema: Some("s".into()),
        name: "orders".into(),
        parent: None,
        signature: None,
    }
}

fn session(id: &str, user: &str, state: &str, query: &str) -> SessionInfo {
    SessionInfo {
        id: id.into(),
        user: user.into(),
        database: Some("app".into()),
        state: state.into(),
        query: Some(query.into()),
        ..Default::default()
    }
}

fn full_admin() -> FakeAdmin {
    FakeAdmin {
        support: AdminSupport {
            roles: true,
            grants: true,
            sessions: true,
            locks: true,
            properties: true,
            statistics: true,
            privileges: vec![(ObjectKind::Table, vec!["SELECT".into(), "INSERT".into()])],
            role_fields: vec![RoleField::Login, RoleField::MemberOf, RoleField::Password],
            hosts: false,
            members_of_roles_only: false,
        },
        roles: vec![
            RoleDef {
                name: "reader".into(),
                ..Default::default()
            },
            RoleDef {
                name: "me".into(),
                login: true,
                ..Default::default()
            },
        ],
        grants: vec![Grant {
            grantee: "reader".into(),
            object: orders_ref(),
            privilege: "SELECT".into(),
            grantable: false,
        }],
        // The explorer session's fake connection is number 1.
        sessions: vec![
            session("1", "me", "idle", "SELECT 1"),
            session("7", "other", "active", "select pg_sleep(30)"),
        ],
        locks: vec![LockInfo {
            session: "7".into(),
            blocked_by: vec!["1".into()],
            mode: "ShareLock".into(),
            object: Some("orders".into()),
            granted: false,
        }],
        properties: vec![
            ServerProperty {
                name: "max_connections".into(),
                value: "100".into(),
                category: Some("Connections".into()),
                ..Default::default()
            },
            ServerProperty {
                name: "work_mem".into(),
                value: "4096".into(),
                unit: Some("kB".into()),
                category: Some("Memory".into()),
                ..Default::default()
            },
        ],
        sizes: vec![("app".into(), 20 * 1024 * 1024)],
        stats: vec![TableStats {
            table: TableRef {
                database: None,
                schema: Some("s".into()),
                name: "orders".into(),
            },
            rows_estimate: Some(1234),
            total_bytes: Some(16384),
            table_bytes: Some(8192),
            index_bytes: Some(8192),
            extra: vec![("Last analyze".into(), "yesterday".into())],
        }],
        current_user: Some("me".into()),
        ..Default::default()
    }
}

fn orders() -> TableDef {
    let mut def = TableDef::new(TableRef {
        database: None,
        schema: Some("s".into()),
        name: "orders".into(),
    });
    def.columns = vec![ColumnDef {
        name: "id".into(),
        type_name: "integer".into(),
        ..Default::default()
    }];
    def
}

fn harness(
    admin: FakeAdmin,
) -> (
    Harness<'static, SqlrApp>,
    Arc<FakeDriver>,
    tempfile::TempDir,
) {
    harness_with(admin, false, None)
}

/// A harness whose server has no transactional DDL and refuses the statements that hold
/// `refused`: those before it stay applied.
fn harness_step_by_step(
    admin: FakeAdmin,
    refused: &str,
) -> (
    Harness<'static, SqlrApp>,
    Arc<FakeDriver>,
    tempfile::TempDir,
) {
    harness_on(admin, false, Some(refused), false)
}

/// A harness whose connection uses a read-only profile when `read_only`, and whose server
/// refuses the statements that hold `refused`.
fn harness_with(
    admin: FakeAdmin,
    read_only: bool,
    refused: Option<&str>,
) -> (
    Harness<'static, SqlrApp>,
    Arc<FakeDriver>,
    tempfile::TempDir,
) {
    harness_on(admin, read_only, refused, true)
}

fn harness_on(
    admin: FakeAdmin,
    read_only: bool,
    refused: Option<&str>,
    transactional_ddl: bool,
) -> (
    Harness<'static, SqlrApp>,
    Arc<FakeDriver>,
    tempfile::TempDir,
) {
    let dir = tempfile::tempdir().unwrap();
    if read_only {
        let profile = sqlr_core::ConnectionProfile {
            id: "ro".into(),
            name: "Read only".into(),
            read_only: true,
            ..sqlr_core::ConnectionProfile::development()
        };
        sqlr_store::ProfileRepo::open(dir.path())
            .save(&profile)
            .unwrap();
    }
    let root = NodePath::root();
    let s = node(&root, "s", NodeKind::Schema);
    let tables = node(&s.path, "tables", NodeKind::Folder);
    let orders_node = node(&tables.path, "orders", NodeKind::Table);
    let driver = FakeDriver::new(FakeScript {
        admin: Some(admin),
        editing: Some(ObjectEditing {
            create: vec![ObjectKind::Table],
            alter: vec![ObjectKind::Table],
            drop: vec![ObjectKind::Table],
            rename: vec![ObjectKind::Table],
            transactional_ddl,
            column_types: vec!["integer".into()],
            comments: false,
            column_order: false,
            forms: Default::default(),
        }),
        objects: vec![ObjectDef::Table(orders())],
        tables_folder: Some(tables.path.clone()),
        tree: vec![s, tables, orders_node],
        default_schemas: vec!["s".into()],
        fail_matching: refused.map(String::from),
        catalog: vec![SchemaCatalog {
            routines: Vec::new(),
            schema: "s".into(),
            relations: vec![CatalogRelation {
                name: "orders".into(),
                kind: RelationKind::Table,
                columns: vec![CatalogColumn {
                    name: "id".into(),
                    type_name: "integer".into(),
                }],
            }],
        }],
        ..Default::default()
    });
    let mut drivers = DriverRegistry::default();
    drivers.register(driver.clone());
    let engine = Engine::new(drivers, Arc::new(|| {}));
    let repo = ConnectionRepo::open(dir.path(), Box::new(MemorySecretStore::default())).unwrap();
    let cfg = ConnectionConfig {
        id: "c1".into(),
        name: "fake-conn".into(),
        driver: "fake".into(),
        group: None,
        color: None,
        values: [("host".to_string(), "fake-host".to_string())].into(),
        profile: read_only.then(|| "ro".to_string()),
        save_secrets: true,
        agent_access: Default::default(),
    };
    repo.save(&cfg, &Secrets::default()).unwrap();
    let deps = AppDeps {
        check_updates: false,
        engine,
        repo,
        settings: Settings::default(),
        config_dir: dir.path().to_path_buf(),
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
    // Editor scenarios explicitly open their initial query; startup shows the homepage.
    h.run_steps(2);
    h.key_press_modifiers(egui::Modifiers::COMMAND, egui::Key::T);
    h.run_steps(2);
    (h, driver, dir)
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

/// Selects a session by id.
fn select_session(h: &mut Harness<'static, SqlrApp>, id: &str) {
    wait_for_label(h, id);
    h.get_by_label(id).click_accesskit();
    step_until(h, &format!("session {id} to be selected"), |h| {
        h.query_by_label(id)
            .is_some_and(|n| n.accesskit_node().toggled() == Some(Toggled::True))
    });
}

fn connect(h: &mut Harness<'static, SqlrApp>) {
    h.get_by_label("Expand fake-conn").click();
    wait_for_label(h, "connected");
    wait_for_label(h, "Collapse s");
}

/// Opens `label`'s context menu and clicks `item`.
fn context_menu(h: &mut Harness<'static, SqlrApp>, label: &str, item: &str) {
    h.run_steps(100);
    // The explorer row: the leftmost node of that name (the toolbar chip and the editor's
    // breadcrumb name the tab's connection too).
    h.get_all_by_label(label)
        .min_by(|a, b| a.rect().left().total_cmp(&b.rect().left()))
        .unwrap_or_else(|| panic!("no node labeled {label}"))
        .click_secondary();
    h.run_steps(2);
    wait_for_label(h, item);
    h.get_by_label(item).click();
    h.run_steps(2);
}

/// Clicks `label` in a modal: a modal is laid out on its first frame, and a click in that
/// frame lands on its backdrop.
fn click_in_modal(h: &mut Harness<'static, SqlrApp>, label: &str) {
    wait_for_label(h, label);
    h.run_steps(5);
    h.get_by_label(label).click();
    h.run_steps(2);
}

fn has_value(h: &Harness<'static, SqlrApp>, text: &str) -> bool {
    h.query_all(By::new().predicate(|n| n.value().is_some_and(|v| v.contains(text))))
        .next()
        .is_some()
}

fn open_users(h: &mut Harness<'static, SqlrApp>) {
    connect(h);
    context_menu(h, "fake-conn", "Users and roles");
    step_until(h, "the users tab", |h| {
        h.state().tab_titles() == ["Query 1", "Users and roles (fake-conn)"]
    });
    wait_for_label(h, "reader");
}

#[test]
fn users_tab_preview_apply() {
    let (mut h, driver, _dir) = harness(full_admin());
    open_users(&mut h);
    // The current user is marked.
    h.get_by_label("me (you)");

    h.get_by_label("New role").click();
    h.run_steps(2);
    // The name field has the focus.
    h.event(egui::Event::Text("app".into()));
    h.run_steps(2);
    h.get(By::new().role(Role::PasswordInput)).click();
    h.run_steps(2);
    h.event(egui::Event::Text("s3cret".into()));
    h.run_steps(2);
    // A privilege on a catalog table, in the same apply.
    wait_for_label(&mut h, "SELECT on s.orders");
    h.get_by_label("SELECT on s.orders").click();
    h.run_steps(2);
    wait_for_label(&mut h, "2 pending changes");

    h.get_by_label("Preview").click();
    step_until(&mut h, "the preview", |h| {
        has_value(h, "PASSWORD '********'")
    });
    assert!(has_value(&h, "GRANT SELECT ON s.orders TO app"));
    assert!(!has_value(&h, "s3cret"), "the password is never shown");

    h.get_by_label("Apply").click();
    step_until(&mut h, "the apply", |h| {
        h.query_by_label_contains("2 statements applied").is_some()
    });
    assert_eq!(
        driver.executed(),
        [
            "BEGIN",
            "CREATE ROLE app LOGIN PASSWORD 's3cret'",
            "GRANT SELECT ON s.orders TO app",
            "COMMIT"
        ]
    );
    assert!(!has_value(&h, "s3cret"));
    // The roles load again after the apply.
    step_until(&mut h, "the reload", |_| {
        driver
            .admin_calls()
            .iter()
            .filter(|c| *c == "roles")
            .count()
            >= 2
    });
}

/// Beside the Explorer and the role list little room is left: every action stays on
/// screen, and the page scrolls down to the privileges.
#[test]
fn the_users_tab_fits_a_small_window() {
    let (mut h, _driver, _dir) = harness(full_admin());
    open_users(&mut h);
    edit_reader(&mut h);
    h.set_size(egui::vec2(640.0, 400.0));
    h.run_steps(10);
    for label in [
        "Preview",
        "Apply",
        "Revert",
        "Drop role…",
        "1 pending change",
    ] {
        let rect = h.get_by_label(label).rect();
        assert!(rect.right() <= 640.0, "{label}: {rect:?}");
    }
    let over = h.get_by_label("Attributes").rect().center();
    for _ in 0..10 {
        h.event(egui::Event::PointerMoved(over));
        h.event(egui::Event::MouseWheel {
            unit: egui::MouseWheelUnit::Point,
            delta: egui::vec2(0.0, -200.0),
            phase: egui::TouchPhase::Move,
            modifiers: egui::Modifiers::NONE,
        });
        h.run_steps(20);
    }
    let cell = h.get_by_label("SELECT on s.orders").rect();
    let status = h.get_by_label("MCP 0").rect();
    assert!(cell.bottom() < status.top(), "{cell:?} {status:?}");
}

#[test]
fn account_privileges_say_global_ones_are_not_shown() {
    let mut admin = full_admin();
    admin.support.hosts = true;
    let (mut h, _, _dir) = harness(admin);
    connect(&mut h);
    context_menu(&mut h, "fake-conn", "Users and roles");
    wait_for_label(&mut h, "New role");
    h.get_by_label("New role").click();
    wait_for_label(&mut h, "Global privileges (ON *.*) are not listed here");
}

/// A click on a cell changes what is written above the grid; the next click must find the
/// same cell, not the one of the table below.
#[test]
fn the_privileges_stay_where_they_are_while_they_change() {
    let (mut h, driver, _dir) = harness(full_admin());
    open_users(&mut h);
    h.get_by_label("reader").click();
    step_until(&mut h, "the grants", |_| {
        driver.admin_calls().iter().any(|c| c == "grants reader")
    });
    h.run_steps(5);
    let cell = "INSERT on s.orders";
    h.get_by_label(cell).click();
    h.run_steps(3);
    h.get_by_label("Preview").click();
    h.run_steps(3);
    let place = h.get_by_label(cell).rect();
    h.get_by_label("SELECT on s.orders").click();
    h.run_steps(3);
    // Two statements fit in the least the preview takes; this makes three.
    h.get_by_label("Login").click();
    h.run_steps(3);
    assert_eq!(h.get_by_label(cell).rect(), place, "with the preview open");

    h.get_by_label("Apply").click();
    wait_for_label(&mut h, "3 statements applied");
    h.run_steps(5);
    let place = h.get_by_label(cell).rect();
    h.get_by_label(cell).click();
    h.run_steps(3);
    assert!(h.query_by_label("3 statements applied").is_none());
    assert_eq!(h.get_by_label(cell).rect(), place, "after an apply");
}

/// The first edit takes the message away: the field keeps the keyboard. So it does when an
/// empty name replaces the previewed statements with the reason.
#[test]
fn a_field_keeps_the_keyboard_when_the_message_goes() {
    let (mut h, _driver, _dir) = harness_with(full_admin(), false, Some("RENAME"));
    open_users(&mut h);
    h.get_by_label("reader").click();
    wait_for_label(&mut h, "Login");
    h.run_steps(5);
    let name = |h: &Harness<'static, SqlrApp>| {
        let field = h.get_all_by_role(Role::TextInput);
        let mut values = field.filter_map(|n| n.value());
        values.find(|v| v.starts_with('r')).unwrap_or_default()
    };
    h.get_by(|n| n.role() == Role::TextInput && n.value().as_deref() == Some("reader"))
        .click();
    h.run_steps(2);
    h.key_press(egui::Key::End);
    h.event(egui::Event::Text("s".into()));
    h.run_steps(2);
    h.get_by_label("Apply").click();
    step_until(&mut h, "the refusal", |h| {
        h.query_by_label_contains("RENAME").is_some()
    });
    h.get_by(|n| n.role() == Role::TextInput && n.value().as_deref() == Some("readers"))
        .click();
    h.run_steps(2);
    h.key_press(egui::Key::End);
    for _ in 0..3 {
        h.key_press(egui::Key::Backspace);
        h.run_steps(2);
    }
    assert_eq!(name(&h), "read");

    h.get_by_label("Preview").click();
    h.run_steps(3);
    h.get_by(|n| n.role() == Role::TextInput && n.value().as_deref() == Some("read"))
        .click();
    h.run_steps(2);
    h.key_press(egui::Key::End);
    for _ in 0..4 {
        h.key_press(egui::Key::Backspace);
        h.run_steps(2);
    }
    h.event(egui::Event::Text("rx".into()));
    h.run_steps(2);
    assert_eq!(name(&h), "rx");
}

#[test]
fn revoking_and_dropping_ask_first() {
    let (mut h, driver, _dir) = harness(full_admin());
    open_users(&mut h);
    h.get_by_label("reader").click();
    wait_for_label(&mut h, "SELECT on s.orders");
    step_until(&mut h, "the grants", |_| {
        driver.admin_calls().iter().any(|c| c == "grants reader")
    });
    h.run_steps(5);
    // Granted → grantable → none: a revoke, which the development profile confirms.
    h.get_by_label("SELECT on s.orders").click();
    h.run_steps(2);
    h.get_by_label("SELECT on s.orders").click();
    h.run_steps(2);
    wait_for_label(&mut h, "1 pending change");
    h.get_by_label("Apply").click();
    wait_for_label(
        &mut h,
        "Check this before it runs on fake-conn (development profile): REVOKE.",
    );
    click_in_modal(&mut h, "Cancel");
    assert!(driver.executed().is_empty());
    // The revoke stays pending until reverted.
    h.get_by_label("Revert").click();
    h.run_steps(2);
    wait_for_label(&mut h, "No pending changes");

    // Dropping a role always asks; dropping the connected one asks twice.
    h.get_by_label("me (you)").click();
    h.run_steps(5);
    h.get_by_label("Drop role…").click();
    wait_for_label(&mut h, "Drop role me?");
    click_in_modal(&mut h, "Drop role");
    wait_for_label(&mut h, "You are connected as me. Drop it anyway?");
    click_in_modal(&mut h, "Drop it anyway");
    step_until(&mut h, "the drop", |_| {
        driver.executed().contains(&"DROP ROLE me".to_string())
    });
}

/// Why the last change was refused says nothing about the next one.
#[test]
fn the_reason_of_a_refused_drop_goes_with_the_next_change() {
    let (mut h, _driver, _dir) = harness_with(full_admin(), false, Some("DROP ROLE"));
    open_users(&mut h);
    h.get_by_label("reader").click();
    wait_for_label(&mut h, "Login");
    h.run_steps(5);
    h.get_by_label("Drop role…").click();
    wait_for_label(&mut h, "Drop role reader?");
    click_in_modal(&mut h, "Drop role");
    let refused = |h: &Harness<'static, SqlrApp>| {
        h.query_by_label_contains("error near \"DROP ROLE\"")
            .is_some()
    };
    step_until(&mut h, "the refusal", refused);
    h.run_steps(5);
    assert!(refused(&h), "it stays until something changes");
    h.get_by_label("Login").click();
    h.run_steps(3);
    wait_for_label(&mut h, "1 pending change");
    assert!(!refused(&h));
}

/// Selects `reader` and gives it a pending edit (its Login flag).
fn edit_reader(h: &mut Harness<'static, SqlrApp>) {
    h.get_by_label("reader").click();
    wait_for_label(h, "Login");
    h.run_steps(5);
    h.get_by_label("Login").click();
    h.run_steps(2);
    wait_for_label(h, "1 pending change");
}

/// Without transactional DDL the statements before a refused one stay applied: what is left to
/// do is the rest, not everything again.
#[test]
fn an_apply_stopped_halfway_leaves_the_rest_to_do() {
    let mut admin = full_admin();
    // What the server lists once `CREATE ROLE` has run.
    admin.roles.push(RoleDef {
        name: "writer".into(),
        login: true,
        inherit: true,
        ..Default::default()
    });
    let (mut h, driver, _dir) = harness_step_by_step(admin, "GRANT reader");
    open_users(&mut h);
    h.get_by_label("New role").click();
    h.run_steps(5);
    h.event(egui::Event::Text("writer".into()));
    h.run_steps(2);
    let member = h.get_all_by_label("reader").last().unwrap();
    member.click();
    h.run_steps(2);
    h.get_by_label("INSERT on s.orders").click();
    h.run_steps(2);
    let stopped = "Statement 2 of 3 failed";
    h.get_by_label("Apply").click();
    step_until(&mut h, "the refusal", |h| {
        h.query_by_label_contains(stopped).is_some()
    });
    let ran = |sql: &str| driver.executed().iter().filter(|s| s.contains(sql)).count();
    let reads = || {
        let calls = driver.admin_calls();
        calls.iter().filter(|c| *c == "grants writer").count()
    };
    step_until(&mut h, "the role to be read again", |_| reads() == 1);
    h.run_steps(10);
    // The reason stays, and both changes that are missing.
    h.get_by_label_contains(stopped);
    h.get_by_label("2 pending changes");

    h.get_by_label("Apply").click();
    step_until(&mut h, "the second apply", |_| {
        ran("GRANT reader TO writer") == 2
    });
    assert_eq!(ran("CREATE ROLE writer"), 1);
}

#[test]
fn role_edits_are_not_dropped_without_asking() {
    let (mut h, _driver, _dir) = harness(full_admin());
    open_users(&mut h);
    edit_reader(&mut h);

    // Another role: asks; Cancel keeps the edit.
    h.get_by_label("me (you)").click();
    wait_for_label(&mut h, "Discard the pending changes of reader?");
    click_in_modal(&mut h, "Cancel");
    h.run_steps(5);
    h.get_by_label("1 pending change");

    // New role: asks; Discard drops the edit and opens the new role.
    h.get_by_label("New role").click();
    wait_for_label(&mut h, "Discard the pending changes of reader?");
    click_in_modal(&mut h, "Discard");
    step_until(&mut h, "the new role", |h| {
        h.query(By::new().role(Role::PasswordInput)).is_some()
            && h.query_by_label("Discard the pending changes of reader?")
                .is_none()
    });

    // Reload with the new role pending: asks too.
    h.get_by_label("Reload").click();
    wait_for_label(&mut h, "Discard the pending changes of the new role?");
    click_in_modal(&mut h, "Discard");
    wait_for_label(&mut h, "Select a role, or create one with New role");
}

#[test]
fn closing_a_users_tab_with_edits_asks() {
    let (mut h, _driver, _dir) = harness(full_admin());
    open_users(&mut h);
    edit_reader(&mut h);
    h.key_press_modifiers(egui::Modifiers::COMMAND, egui::Key::W);
    wait_for_label(&mut h, "Discard the pending changes of reader?");
    click_in_modal(&mut h, "Cancel");
    assert_eq!(
        h.state().tab_titles(),
        ["Query 1", "Users and roles (fake-conn)"]
    );
    h.key_press_modifiers(egui::Modifiers::COMMAND, egui::Key::W);
    click_in_modal(&mut h, "Discard");
    step_until(&mut h, "the close", |h| {
        h.state().tab_titles() == ["Query 1"]
    });
}

#[test]
fn object_permission_edits_are_pending_changes() {
    let (mut h, _driver, _dir) = harness(full_admin());
    connect(&mut h);
    wait_for_label(&mut h, "Expand tables");
    h.get_by_label("Expand tables").click();
    wait_for_label(&mut h, "orders");
    context_menu(&mut h, "orders", "Open editor");
    wait_for_label(&mut h, "Permissions");
    h.get_by_label("Permissions").click();
    wait_for_label(&mut h, "INSERT on reader");
    h.get_by_label("INSERT on reader").click();
    h.run_steps(2);
    h.key_press_modifiers(egui::Modifiers::COMMAND, egui::Key::W);
    wait_for_label(&mut h, "Discard the pending changes of orders?");
    click_in_modal(&mut h, "Discard");
    step_until(&mut h, "the close", |h| {
        h.state().tab_titles() == ["Query 1"]
    });
}

#[test]
fn read_only_sessions_disable_administration_actions() {
    let (mut h, driver, _dir) = harness_with(full_admin(), true, None);
    // The profiles are read in the background: let them arrive before connecting.
    for _ in 0..20 {
        h.step();
        std::thread::sleep(Duration::from_millis(10));
    }
    open_sessions(&mut h);
    h.get_by_label("7").click();
    h.run_steps(2);
    assert!(h.get_by_label("Terminate").accesskit_node().is_disabled());
    assert!(
        h.get_by_label("Cancel query")
            .accesskit_node()
            .is_disabled()
    );

    context_menu(&mut h, "fake-conn", "Users and roles");
    wait_for_label(&mut h, "reader");
    edit_reader(&mut h);
    assert!(h.get_by_label("Apply").accesskit_node().is_disabled());
    assert!(h.get_by_label("Drop role…").accesskit_node().is_disabled());
    assert!(
        driver
            .executed()
            .iter()
            .all(|s| s.contains("READ ONLY") || s.is_empty())
    );
}

fn open_sessions(h: &mut Harness<'static, SqlrApp>) {
    connect(h);
    context_menu(h, "fake-conn", "Sessions and locks");
    step_until(h, "the sessions tab", |h| {
        h.state().tab_titles() == ["Query 1", "Sessions and locks (fake-conn)"]
    });
    wait_for_label(h, "this connection");
}

/// The locks give way to the sessions in a low window, and their pane scrolls as a whole.
#[test]
fn the_sessions_tab_fits_a_small_window() {
    let (mut h, _driver, _dir) = harness(full_admin());
    open_sessions(&mut h);
    h.set_size(egui::vec2(640.0, 400.0));
    h.run_steps(10);
    let locks = h.get_by_label("Blocking").rect();
    for label in ["Refresh", "Terminate", "1"] {
        let rect = h.get_by_label(label).rect();
        assert!(rect.bottom() <= locks.top(), "{label}: {rect:?} {locks:?}");
    }
    for _ in 0..10 {
        h.event(egui::Event::PointerMoved(locks.center()));
        h.event(egui::Event::MouseWheel {
            unit: egui::MouseWheelUnit::Point,
            delta: egui::vec2(0.0, -200.0),
            phase: egui::TouchPhase::Move,
            modifiers: egui::Modifiers::NONE,
        });
        h.run_steps(20);
    }
    let lock = h.get_by_label("ShareLock").rect();
    let status = h.get_by_label("MCP 0").rect();
    assert!(lock.bottom() < status.top(), "{lock:?} {status:?}");
}

/// "No session waits" would be a guess when the server does not show the locks. What an
/// action said stays, too: the refusal comes back with every refresh.
#[test]
fn locks_that_cannot_be_read_say_so_in_their_pane() {
    let refused = "SELECT command denied to user 'low' for table 'data_locks'";
    let mut admin = full_admin();
    admin.locks_error = Some(DriverError::new(ErrorKind::Other, refused));
    let (mut h, _driver, _dir) = harness(admin);
    open_sessions(&mut h);
    wait_for_label(&mut h, refused);
    let pane = h.get_by_label("Blocking").rect();
    assert!(h.get_by_label(refused).rect().top() > pane.top());
    assert!(h.query_by_label("No session waits for another").is_none());
    assert!(h.query_by_label("0 locks").is_none());

    select_session(&mut h, "7");
    h.get_by_label("Terminate").click_accesskit();
    click_in_modal(&mut h, "Terminate the session");
    wait_for_label(&mut h, "Terminated session 7");
    h.get_by_label("Refresh").click_accesskit();
    h.run_steps(20);
    h.get_by_label("Terminated session 7");
}

/// The list a login without the rights gets looks complete: the tab says that it is not, and
/// says it again once a message has gone.
#[test]
fn sessions_the_login_cannot_see_are_mentioned() {
    let note = "Only this login's sessions are listed: PROCESS is needed to see the others.";
    let mut admin = full_admin();
    admin.sessions_note = Some(note.into());
    let (mut h, _driver, _dir) = harness(admin);
    open_sessions(&mut h);
    wait_for_label(&mut h, note);
}

/// Tab stops once at a session, and a button that is off says what it needs.
#[test]
fn a_session_is_one_stop_and_the_actions_say_what_they_need() {
    let (mut h, _driver, _dir) = harness(full_admin());
    open_sessions(&mut h);
    h.get_by_label("Terminate").hover();
    wait_for_label(&mut h, "Select a session first");
    h.get_by_label("1").focus();
    h.run_steps(3);
    h.key_press(egui::Key::Tab);
    h.run_steps(3);
    assert!(h.get_by_label("7").is_focused());
}

#[test]
fn terminate_confirms_twice_for_own_session() {
    let (mut h, driver, _dir) = harness(full_admin());
    open_sessions(&mut h);
    // The lock list shows who waits on whom.
    h.get_by_label("7 waits for 1");

    // Cancel asks once for another session.
    select_session(&mut h, "7");
    h.get_by_label("Cancel query").click_accesskit();
    wait_for_label(&mut h, "Cancel the running query of session 7?");
    click_in_modal(&mut h, "Cancel the query");
    step_until(&mut h, "the cancel", |_| {
        driver.admin_calls().contains(&"cancel 7".to_string())
    });

    // Another session: one confirmation.
    select_session(&mut h, "7");
    h.get_by_label("Terminate").click_accesskit();
    wait_for_label(&mut h, "Terminate session 7?");
    click_in_modal(&mut h, "Terminate the session");
    step_until(&mut h, "the terminate", |_| {
        driver.admin_calls().contains(&"terminate 7".to_string())
    });
    // The outcome appears without moving the rows: a click meant for one session must not
    // land on another.
    let before = h.get_by_label("1").rect();
    wait_for_label(&mut h, "Terminated session 7");
    h.run_steps(2);
    assert_eq!(h.get_by_label("1").rect(), before);

    // The app's own session: asked twice, and "Close" stops it.
    select_session(&mut h, "1");
    h.get_by_label("Terminate").click_accesskit();
    wait_for_label(&mut h, "Terminate session 1?");
    click_in_modal(&mut h, "Terminate the session");
    wait_for_label(&mut h, "Session 1 is this connection. Terminate it anyway?");
    click_in_modal(&mut h, "Close");
    h.run_steps(20);
    assert!(!driver.admin_calls().contains(&"terminate 1".to_string()));

    h.get_by_label("Terminate").click_accesskit();
    click_in_modal(&mut h, "Terminate the session");
    click_in_modal(&mut h, "Terminate it anyway");
    step_until(&mut h, "the own terminate", |_| {
        driver.admin_calls().contains(&"terminate 1".to_string())
    });
}

#[test]
fn sessions_refresh_only_while_shown() {
    let (mut h, driver, _dir) = harness(full_admin());
    open_sessions(&mut h);
    let polls = |driver: &FakeDriver| {
        driver
            .admin_calls()
            .iter()
            .filter(|c| *c == "sessions")
            .count()
    };
    let first = polls(&driver);
    // Every 2 s while the tab is shown (10 ms per step).
    for _ in 0..450 {
        h.step();
    }
    step_until(&mut h, "two more polls", |_| polls(&driver) >= first + 2);

    // Paused: no more polls.
    h.get_by_label("Pause").click();
    h.run_steps(2);
    let paused = polls(&driver);
    for _ in 0..300 {
        h.step();
    }
    assert_eq!(polls(&driver), paused);
    h.get_by_label("Resume").click();
    h.run_steps(2);

    // Hidden behind another tab: no more polls.
    h.key_press_modifiers(egui::Modifiers::COMMAND, egui::Key::T);
    h.run_steps(5);
    std::thread::sleep(Duration::from_millis(200));
    h.run_steps(5);
    let hidden = polls(&driver);
    for _ in 0..450 {
        h.step();
    }
    assert_eq!(polls(&driver), hidden, "a hidden tab does not poll");
}

#[test]
fn server_tab_shows_properties_sizes_and_stats() {
    let (mut h, driver, _dir) = harness(full_admin());
    connect(&mut h);
    context_menu(&mut h, "fake-conn", "Server properties");
    step_until(&mut h, "the server tab", |h| {
        h.state().tab_titles() == ["Query 1", "Server properties (fake-conn)"]
    });
    wait_for_label(&mut h, "max_connections");
    h.get_by_label("Memory");
    h.get_by_label("4096 kB");
    h.get_by_label("Database sizes").click();
    wait_for_label(&mut h, "20 MB");
    h.get_by_label("Table statistics").click();
    wait_for_label(&mut h, "orders");
    h.get_by_label("1234");
    assert!(driver.admin_calls().contains(&"stats s".to_string()));
}

#[test]
fn panels_follow_the_drivers_support() {
    // A SQLite-like driver: properties and statistics only.
    let sqlite_like = FakeAdmin {
        support: AdminSupport {
            properties: true,
            statistics: true,
            ..Default::default()
        },
        ..full_admin()
    };
    let (mut h, _driver, _dir) = harness(sqlite_like);
    connect(&mut h);
    h.run_steps(100);
    h.get_all_by_label("fake-conn")
        .min_by(|a, b| a.rect().left().total_cmp(&b.rect().left()))
        .unwrap()
        .click_secondary();
    h.run_steps(2);
    wait_for_label(&mut h, "Server properties");
    assert!(h.query_by_label("Users and roles").is_none());
    assert!(h.query_by_label("Sessions and locks").is_none());
    h.key_press(egui::Key::Escape);
    h.run_steps(2);

    // ⌘⇧P lists the panels of the active tab's connection.
    let (mut h, _driver, _dir) = harness(full_admin());
    connect(&mut h);
    h.key_press_modifiers(
        egui::Modifiers::COMMAND | egui::Modifiers::SHIFT,
        egui::Key::P,
    );
    h.run_steps(2);
    h.event(egui::Event::Text("sessions and".into()));
    wait_for_label(&mut h, "Sessions and locks: fake-conn");
    h.key_press(egui::Key::Enter);
    step_until(&mut h, "the sessions tab", |h| {
        h.state().tab_titles() == ["Query 1", "Sessions and locks (fake-conn)"]
    });
}

#[test]
fn object_permissions_and_statistics() {
    let (mut h, driver, _dir) = harness(full_admin());
    connect(&mut h);
    wait_for_label(&mut h, "Expand tables");
    h.get_by_label("Expand tables").click();
    wait_for_label(&mut h, "orders");
    context_menu(&mut h, "orders", "Open editor");
    wait_for_label(&mut h, "Permissions");
    // Properties shows the table's statistics.
    h.get_by_label("Properties").click();
    wait_for_label(&mut h, "1234");
    h.get_by_label("16 KB");

    // Permissions: one row per role.
    h.get_by_label("Permissions").click();
    wait_for_label(&mut h, "INSERT on reader");
    h.get_by_label("INSERT on reader").click();
    h.run_steps(2);
    wait_for_label(&mut h, "1 pending change");
    h.get_by_label("Apply grants").click();
    step_until(&mut h, "the grant", |_| {
        driver
            .executed()
            .contains(&"GRANT INSERT ON s.orders TO reader".to_string())
    });
}

#[test]
fn cmd_s_applies_the_role_changes() {
    let (mut h, driver, _dir) = harness(full_admin());
    open_users(&mut h);
    edit_reader(&mut h);
    h.key_press_modifiers(egui::Modifiers::COMMAND, egui::Key::S);
    step_until(&mut h, "the apply", |_| {
        driver
            .executed()
            .iter()
            .any(|s| s.starts_with("ALTER ROLE reader"))
    });
    wait_for_label(&mut h, "No pending changes");
}

#[test]
fn f5_reloads_the_roles_and_asks_when_edits_are_pending() {
    let (mut h, driver, _dir) = harness(full_admin());
    open_users(&mut h);
    let loads = |driver: &FakeDriver| {
        driver
            .admin_calls()
            .iter()
            .filter(|c| *c == "roles")
            .count()
    };
    let before = loads(&driver);
    edit_reader(&mut h);
    h.key_press(egui::Key::F5);
    wait_for_label(&mut h, "Discard the pending changes of reader?");
    click_in_modal(&mut h, "Discard");
    step_until(&mut h, "the roles to load again", |_| {
        loads(&driver) == before + 1
    });
    assert!(driver.executed().is_empty());
}

#[test]
fn cmd_s_applies_the_grants_on_the_permissions_page() {
    let (mut h, driver, _dir) = harness(full_admin());
    connect(&mut h);
    wait_for_label(&mut h, "Expand tables");
    h.get_by_label("Expand tables").click();
    wait_for_label(&mut h, "orders");
    context_menu(&mut h, "orders", "Open editor");
    wait_for_label(&mut h, "Permissions");
    h.get_by_label("Permissions").click();
    wait_for_label(&mut h, "INSERT on reader");
    h.get_by_label("INSERT on reader").click();
    h.run_steps(2);
    wait_for_label(&mut h, "1 pending change");
    h.key_press_modifiers(egui::Modifiers::COMMAND, egui::Key::S);
    step_until(&mut h, "the grant", |_| {
        driver
            .executed()
            .contains(&"GRANT INSERT ON s.orders TO reader".to_string())
    });
}

use crate::visual;

#[test]
#[ignore = "visual audit; needs a GPU adapter"]
fn admin_visual_audit() {
    for light in [false, true] {
        let (mut h, _, _dir) = harness(full_admin());
        visual::set_theme(&mut h, light);
        open_users(&mut h);
        h.get_by_label("reader").click();
        h.run_steps(5);
        visual::capture(&mut h, "admin-roles", light);
        h.get_by_label("New role").click();
        h.run_steps(3);
        visual::capture(&mut h, "admin-new-role", light);

        let (mut h, _, _dir) = harness(full_admin());
        visual::set_theme(&mut h, light);
        open_sessions(&mut h);
        visual::capture(&mut h, "admin-sessions-locks", light);

        let (mut h, _, _dir) = harness(full_admin());
        visual::set_theme(&mut h, light);
        connect(&mut h);
        context_menu(&mut h, "fake-conn", "Server properties");
        wait_for_label(&mut h, "max_connections");
        visual::capture(&mut h, "admin-properties", light);
        h.get_by_label("Database sizes").click();
        wait_for_label(&mut h, "20 MB");
        visual::capture(&mut h, "admin-database-sizes", light);
        h.get_by_label("Table statistics").click();
        wait_for_label(&mut h, "1234");
        visual::capture(&mut h, "admin-table-statistics", light);
    }
}

/// The panels of a renamed connection carry its new name.
#[test]
fn a_panel_follows_the_name_of_its_connection() {
    let (mut h, _driver, _dir) = harness(full_admin());
    open_sessions(&mut h);
    h.run_steps(100);
    h.get_all_by_label("fake-conn")
        .min_by(|a, b| a.rect().left().total_cmp(&b.rect().left()))
        .unwrap()
        .click_secondary();
    h.run_steps(4);
    // The menu bar has an "Edit" too.
    h.get_all_by_label("Edit").last().unwrap().click();
    h.run_steps(5);
    h.get_all_by_value("fake-conn")
        .find(|n| n.accesskit_node().role() == egui::accesskit::Role::TextInput)
        .unwrap()
        .focus();
    h.run_steps(2);
    h.key_press_modifiers(egui::Modifiers::COMMAND, egui::Key::A);
    h.event(egui::Event::Text("shop".into()));
    h.run_steps(2);
    h.get_by_label("Save").click();
    step_until(&mut h, "the panel's new title", |h| {
        h.state().tab_titles() == ["Query 1", "Sessions and locks (shop)"]
    });
}
