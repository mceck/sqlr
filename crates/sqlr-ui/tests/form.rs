use egui::Event;
use egui::vec2;
use egui_kittest::Harness;
use egui_kittest::kittest::{NodeT, Queryable};
use sqlr_core::{Capabilities, Driver, DriverManifest, Family, FieldSpec, FieldType, Secrets};
use sqlr_testkit::{FakeDriver, FakeScript};
use sqlr_ui::{FormAction, FormState, TestStatus, connection_form};

fn manifest() -> DriverManifest {
    FakeDriver::new(FakeScript::default()).manifest().clone()
}

#[test]
fn defaults_from_manifest() {
    let s = FormState::new(&manifest());
    assert_eq!(s.values["host"], "fake-host");
    assert_eq!(s.values["port"], "1");
    assert_eq!(s.name, "");
    assert!(!s.values.contains_key("password"));
}

#[test]
fn validate_required_and_port() {
    let m = manifest();
    let mut s = FormState::new(&m);
    s.values.insert("port".into(), "70000".into());
    let errors = s.validate(&m);
    assert!(errors.contains(&"Port must be 1–65535".to_string()));
    s.name = "x".into();
    s.values.insert("port".into(), "5432".into());
    s.values.insert("host".into(), " ".into());
    assert_eq!(s.validate(&m), vec!["Host is required".to_string()]);
    // Nothing to name it after.
    s.name = String::new();
    assert!(s.validate(&m).contains(&"Name is required".to_string()));
}

#[test]
fn a_connection_without_a_name_is_named_after_its_database() {
    let m = rich_manifest();
    let mut s = FormState::new(&m);
    assert_eq!(s.suggested_name(&m).as_deref(), Some("localhost"));
    s.values.insert("database".into(), "shop".into());
    // A key file does not name a server connection.
    s.values.insert("path".into(), "/keys/id.pem".into());
    assert!(!s.validate(&m).contains(&"Name is required".to_string()));
    assert_eq!(s.to_config("id".into(), &m).0.name, "shop@localhost");
    // A numbered database (Redis) is named as the explorer names it.
    s.values.insert("database".into(), "9".into());
    assert_eq!(s.suggested_name(&m).as_deref(), Some("db9@localhost"));
    s.name = " mine ".into();
    assert_eq!(s.to_config("id".into(), &m).0.name, "mine");

    // Oracle has a service where others have a database.
    let mut oracle = rich_manifest();
    let field = oracle.fields.iter_mut().find(|f| f.key == "database");
    field.unwrap().key = "service".into();
    let mut s = FormState::new(&oracle);
    s.values.insert("service".into(), "FREEPDB1".into());
    let name = s.suggested_name(&oracle);
    assert_eq!(name.as_deref(), Some("FREEPDB1@localhost"));

    let mut file = rich_manifest();
    file.fields.retain(|f| f.key == "path");
    let mut s = FormState::new(&file);
    assert_eq!(s.suggested_name(&file), None);
    s.values.insert("path".into(), "/data/shop.db".into());
    assert_eq!(s.suggested_name(&file).as_deref(), Some("shop"));

    // Two connections with one name could not be told apart in a menu.
    let kind = &file.name;
    s.taken_names = vec!["shop".into()];
    assert_eq!(s.suggested_name(&file), Some(format!("shop ({kind})")));
    s.taken_names.push(format!("shop ({kind})"));
    assert_eq!(s.suggested_name(&file), Some(format!("shop ({kind} 2)")));
}

#[test]
fn a_form_knows_what_closing_it_would_lose() {
    let m = manifest();
    let mut s = FormState::new(&m);
    s.mark_clean();
    // Drawing a field adds its empty entry; stored secrets arrive later.
    s.values.insert("database".into(), String::new());
    s.stored_secret("password".into(), "stored".into());
    assert!(!s.is_changed());
    assert_eq!(s.secrets["password"], "stored");
    s.secrets.insert("password".into(), "typed".into());
    assert!(s.is_changed());
}

#[test]
fn to_config_splits_secrets() {
    let m = manifest();
    let mut s = FormState::new(&m);
    s.name = "db".into();
    s.group = "prod".into();
    s.secrets.insert("password".into(), "hunter2".into());
    let (cfg, secrets) = s.to_config("id1".into(), &m);
    assert_eq!(cfg.id, "id1");
    assert_eq!(cfg.driver, "fake");
    assert_eq!(cfg.group.as_deref(), Some("prod"));
    assert!(!cfg.values.contains_key("password"));
    assert!(!cfg.values.values().any(|v| v == "hunter2"));
    assert_eq!(secrets.0["password"], "hunter2");
    assert!(!format!("{s:?}").contains("hunter2"));
}

#[test]
fn from_config_round_trips() {
    let m = manifest();
    let mut s = FormState::new(&m);
    s.name = "db".into();
    s.color = Some([1, 2, 3]);
    s.values.insert("host".into(), "h".into());
    s.secrets.insert("password".into(), "pw".into());
    let (cfg, secrets) = s.to_config("id".into(), &m);
    let back = FormState::from_config(&cfg, &secrets, &m);
    assert_eq!(back.name, "db");
    assert_eq!(back.color, Some([1, 2, 3]));
    assert_eq!(back.values["host"], "h");
    assert_eq!(back.secrets["password"], "pw");
    let empty = FormState::from_config(&cfg, &Secrets::default(), &m);
    assert!(empty.secrets.is_empty());
}

struct App {
    state: FormState,
    manifest: DriverManifest,
    test: Option<TestStatus>,
    last: FormAction,
}

fn harness(name: &str) -> Harness<'static, App> {
    let manifest = manifest();
    let mut state = FormState::new(&manifest);
    state.name = name.into();
    let app = App {
        state,
        manifest,
        test: None,
        last: FormAction::None,
    };
    let mut h = Harness::builder()
        .with_size(vec2(500.0, 600.0))
        .build_ui_state(
            |ui, app: &mut App| {
                let a = connection_form(ui, &mut app.state, &app.manifest, app.test.as_ref());
                if a != FormAction::None {
                    app.last = a;
                }
            },
            app,
        );
    h.run_steps(2);
    h
}

#[test]
fn save_disabled_until_valid() {
    let mut h = harness("");
    let values = &mut h.state_mut().state.values;
    values.insert("host".into(), String::new());
    h.run_steps(2);
    assert!(h.get_by_label("Save").accesskit_node().is_disabled());
    h.get_by_label("Save").click();
    h.run_steps(2);
    assert_eq!(h.state().last, FormAction::None);
    h.get_by_label("Host is required");

    let mut h = harness("db");
    assert!(!h.get_by_label("Save").accesskit_node().is_disabled());
    h.get_by_label("Save").click();
    h.run_steps(2);
    assert_eq!(h.state().last, FormAction::Save);
}

#[test]
fn test_and_cancel_buttons() {
    let mut h = harness("db");
    h.get_by_label("Test").click();
    h.run_steps(2);
    assert_eq!(h.state().last, FormAction::Test);
    h.get_by_label("Cancel").click();
    h.run_steps(2);
    assert_eq!(h.state().last, FormAction::Cancel);
}

#[test]
fn test_status_is_shown() {
    let mut h = harness("db");
    h.state_mut().test = Some(TestStatus::Ok("16.1".into()));
    h.run_steps(2);
    h.get_by_label("Connected: 16.1");
    h.state_mut().test = Some(TestStatus::Failed("refused".into()));
    h.run_steps(2);
    h.get_by_label("refused");
}

#[test]
fn a_wrong_value_is_named_under_its_field() {
    let mut h = harness("db");
    h.state_mut()
        .state
        .values
        .insert("port".into(), "70000".into());
    h.run_steps(2);
    let field = h
        .get_all_by_label_contains("Port")
        .find(|n| n.value().as_deref() == Some("70000"))
        .unwrap()
        .rect();
    let said = h
        .get_all_by_label("Port must be 1–65535")
        .map(|n| n.rect().top() - field.bottom())
        .fold(f32::MAX, f32::min);
    assert!((0.0..16.0).contains(&said), "{said} below the field");
}

#[test]
fn only_what_the_server_sees_makes_another_connection() {
    let m = manifest();
    let tested = FormState::new(&m);
    let mut now = tested.clone();
    now.name = "x".into();
    now.secrets.insert("password".into(), String::new());
    assert!(now.connects_like(&tested));
    now.secrets.insert("password".into(), "p".into());
    assert!(!now.connects_like(&tested));
}

fn rich_field(
    key: &str,
    label: &str,
    ty: FieldType,
    default: Option<&str>,
    group: &str,
) -> FieldSpec {
    FieldSpec {
        free_form: false,
        key: key.into(),
        label: label.into(),
        secret: ty == FieldType::Password,
        ty,
        default: default.map(String::from),
        required: false,
        group: group.into(),
    }
}

fn rich_manifest() -> DriverManifest {
    DriverManifest {
        id: "rich".into(),
        name: "Rich".into(),
        family: Family::Relational,
        capabilities: Capabilities::default(),
        fields: vec![
            rich_field("host", "Host", FieldType::Text, Some("localhost"), "Main"),
            rich_field("port", "Port", FieldType::Port, Some("5432"), "Main"),
            rich_field("database", "Database", FieldType::Text, None, "Main"),
            rich_field("user", "User", FieldType::Text, None, "Main"),
            rich_field(
                "path",
                "Key file",
                FieldType::File {
                    save: false,
                    extensions: vec!["pem".into()],
                },
                None,
                "Main",
            ),
            rich_field(
                "ssl_mode",
                "SSL mode",
                FieldType::Choice(vec![
                    ("disable".into(), "Disable".into()),
                    ("require".into(), "Require".into()),
                    ("verify_full".into(), "Verify full".into()),
                ]),
                Some("disable"),
                "TLS",
            ),
            rich_field(
                "ssh_enabled",
                "Use SSH tunnel",
                FieldType::Bool,
                Some("false"),
                "SSH",
            ),
            rich_field("ssh_host", "SSH host", FieldType::Text, None, "SSH"),
            rich_field(
                "ssh_auth",
                "Authentication",
                FieldType::Choice(vec![
                    ("password".into(), "Password".into()),
                    ("key".into(), "Key file".into()),
                ]),
                Some("password"),
                "SSH",
            ),
            FieldSpec {
                secret: true,
                ..rich_field(
                    "ssh_password",
                    "SSH password",
                    FieldType::Password,
                    None,
                    "SSH",
                )
            },
            rich_field("ssh_key_path", "Private key", FieldType::Text, None, "SSH"),
            rich_field(
                "timeout",
                "Timeout",
                FieldType::Number,
                Some("15"),
                "Advanced",
            ),
        ],
        dialect: "rich".into(),
        url_schemes: vec!["postgresql".into(), "postgres".into()],
        default_port: Some(5432),
        editing: None,
    }
}

fn rich_harness() -> Harness<'static, App> {
    let manifest = rich_manifest();
    let mut state = FormState::new(&manifest);
    state.name = "db".into();
    let app = App {
        state,
        manifest,
        test: None,
        last: FormAction::None,
    };
    let mut h = Harness::builder()
        .with_size(vec2(600.0, 700.0))
        .build_ui_state(
            |ui, app: &mut App| {
                let a = connection_form(ui, &mut app.state, &app.manifest, app.test.as_ref());
                if a != FormAction::None {
                    app.last = a;
                }
            },
            app,
        );
    h.run_steps(2);
    h
}

/// The box of a yes or no starts where the fields above and below it do.
#[test]
fn a_checkbox_lines_up_with_the_fields() {
    use egui::accesskit::Role;
    let mut h = rich_harness();
    h.get_by_label("SSH").click();
    h.run_steps(2);
    let check = h.get_by_role_and_label(Role::CheckBox, "Use SSH tunnel");
    let width = check.rect().width();
    assert!(width <= 16.0, "the box is centred in {width} points");
}

#[test]
fn form_groups_as_tabs() {
    let mut h = rich_harness();
    for tab in ["Main", "TLS", "SSH", "Advanced"] {
        h.get_by_label(tab);
    }
    assert!(h.query_by_label("SSH host").is_none());
    h.get_by_label("SSH").click();
    h.run_steps(2);
    h.get_by_label("Use SSH tunnel");
    assert!(h.query_by_label("Host").is_none());
    // A single group shows no tabs.
    let h = harness("db");
    assert!(h.query_by_label("Main").is_none());
}

/// The tunnel's fields come with its switch, and only the ones its authentication uses.
#[test]
fn ssh_fields_follow_the_switch_and_the_authentication() {
    let mut h = rich_harness();
    h.get_by_label("SSH").click();
    h.run_steps(2);
    for hidden in [
        "SSH host *",
        "Authentication",
        "SSH password",
        "Show secrets",
    ] {
        assert!(h.query_by_label(hidden).is_none(), "{hidden}");
    }
    h.get_by_label("Use SSH tunnel").click();
    h.run_steps(2);
    // The caption names the field.
    let host = h.get_by_label("SSH host *");
    assert_eq!(
        host.accesskit_node().role(),
        egui::accesskit::Role::TextInput
    );
    h.get_by_label("SSH password");
    h.get_by_label("Show secrets");
    assert!(h.query_by_label("Private key *").is_none());
    // The engine opens no tunnel without a host.
    let app = h.state();
    let errors = app.state.validate(&app.manifest);
    assert!(errors.contains(&"SSH host is required".to_string()));
    h.state_mut()
        .state
        .values
        .insert("ssh_auth".into(), "key".into());
    h.run_steps(2);
    h.get_by_label("Private key *");
    assert!(h.query_by_label("SSH password").is_none());
    let app = h.state();
    let errors = app.state.validate(&app.manifest);
    assert!(errors.contains(&"Private key is required".to_string()));
}

#[test]
fn form_file_field_emits_pick() {
    let mut h = rich_harness();
    h.get_by_label("Browse…").click();
    h.run_steps(2);
    assert_eq!(h.state().last, FormAction::PickFile { key: "path".into() });
}

#[test]
fn an_in_memory_database_is_explained() {
    let mut h = rich_harness();
    let note = "Kept in memory: it is empty at every connection.";
    assert!(h.query_by_label(note).is_none());
    let values = &mut h.state_mut().state.values;
    values.insert("path".into(), ":memory:".into());
    h.run_steps(2);
    h.get_by_label(note);
}

/// The generic JDBC form keeps a whole URL as a value, saved in the clear: its password goes
/// to the Password field's place.
#[test]
fn a_jdbc_url_is_saved_without_its_password() {
    let mut manifest = rich_manifest();
    manifest.url_schemes.clear();
    let text = |key: &str, ty, secret| FieldSpec {
        key: key.into(),
        label: key.into(),
        ty,
        default: None,
        required: false,
        secret,
        group: "Main".into(),
        free_form: false,
    };
    manifest.fields = vec![
        text("jdbc_url", FieldType::Text, false),
        text("user", FieldType::Text, false),
        text("password", FieldType::Password, true),
    ];
    let mut form = FormState::new(&manifest);
    form.enter_url("jdbc:foo://h/d?user=me&password=s3cret".into(), &manifest);
    assert_eq!(form.values["jdbc_url"], "jdbc:foo://h/d?user=me");
    // Typed in the field itself.
    form.secrets.clear();
    form.values
        .insert("jdbc_url".into(), "jdbc:foo://h/d;password=s3cret".into());
    let (config, secrets) = form.to_config("c".into(), &manifest);
    assert_eq!(config.values["jdbc_url"], "jdbc:foo://h/d");
    assert_eq!(secrets.0["password"], "s3cret");
}

/// H2 takes its settings, the password with them, inside the path.
#[test]
fn an_h2_path_is_saved_without_its_password() {
    let mut manifest = rich_manifest();
    let mut path = manifest.fields[0].clone();
    path.key = "path".into();
    path.secret = false;
    path.ty = FieldType::Text;
    let mut password = path.clone();
    password.key = "password".into();
    password.secret = true;
    password.ty = FieldType::Password;
    manifest.fields = vec![path, password];
    manifest.url_schemes = vec!["h2".into()];
    let mut form = FormState::new(&manifest);
    form.enter_url("jdbc:h2:mem:x;PASSWORD=s3cret;MODE=DB2".into(), &manifest);
    assert_eq!(form.url, "h2:mem:x;MODE=DB2");
    assert_eq!(form.values["path"], "mem:x;MODE=DB2");
    let name = |form: &FormState| form.suggested_name(&manifest).unwrap();
    assert_eq!(name(&form), "x in memory");
    form.values
        .insert("path".into(), "/data/shop.v2;MODE=DB2".into());
    assert_eq!(name(&form), "shop.v2");
    form.values.insert("path".into(), "/data/shop.mv.db".into());
    assert_eq!(name(&form), "shop");
    assert_eq!(form.secrets["password"], "s3cret");
    form.secrets.clear();
    form.values
        .insert("path".into(), "mem:x;PASSWORD=s3cret".into());
    let (config, secrets) = form.to_config("c".into(), &manifest);
    assert_eq!(config.values["path"], "mem:x");
    assert_eq!(secrets.0["password"], "s3cret");
    // In the form of another driver it can be read, without the password.
    manifest.url_schemes = vec!["duckdb".into()];
    form.enter_url("jdbc:h2:mem:x;PASSWORD=s3cret".into(), &manifest);
    assert_eq!(form.url, "h2:mem:x");
}

#[test]
fn form_choice_field() {
    let mut h = rich_harness();
    assert_eq!(h.state().state.values["ssl_mode"], "disable");
    h.get_by_label("TLS").click();
    h.run_steps(2);
    h.get_by_label("SSL mode").click();
    h.run_steps(2);
    h.get_by_label("Require").click();
    h.run_steps(2);
    assert_eq!(h.state().state.values["ssl_mode"], "require");

    let m = rich_manifest();
    let mut s = FormState::new(&m);
    s.name = "x".into();
    assert!(s.validate(&m).is_empty(), "{:?}", s.validate(&m));
    s.values.insert("timeout".into(), "1.5".into());
    s.values.insert("ssl_mode".into(), "bogus".into());
    let errors = s.validate(&m);
    assert!(
        errors.contains(&"Timeout must be a whole number".to_string()),
        "{errors:?}"
    );
    assert!(
        errors.contains(&"SSL mode has an unknown value".to_string()),
        "{errors:?}"
    );
}

fn paste_url(h: &mut Harness<'static, App>, url: &str) {
    h.get_by_label("URL").click();
    h.run_steps(2);
    h.event(Event::Paste(url.into()));
    h.run_steps(2);
}

/// The box and the fields never name two different servers.
#[test]
fn the_url_follows_a_field_that_is_edited() {
    let mut h = rich_harness();
    paste_url(&mut h, "postgresql://bob@db.example:6543/shop");
    h.get_by_label("Host").click();
    h.run_steps(2);
    h.event(Event::Text("2".into()));
    h.run_steps(2);
    let state = &h.state().state;
    let host = state.values["host"].clone();
    assert_ne!(host, "db.example");
    assert_eq!(state.url, format!("postgresql://bob@{host}:6543/shop"));

    // Nobody entered one: the box keeps its example.
    let mut h = rich_harness();
    h.get_by_label("Host").click();
    h.run_steps(2);
    h.event(Event::Text("2".into()));
    h.run_steps(2);
    assert_eq!(h.state().state.url, "");
}

/// The first URL asked for TLS and the second does not: nothing on screen would tell why the
/// connection still does.
#[test]
fn a_url_without_an_option_takes_back_what_the_one_before_asked() {
    let mut h = rich_harness();
    let App {
        state, manifest, ..
    } = h.state_mut();
    state.enter_url("postgresql://h/db?sslmode=require".into(), manifest);
    assert_eq!(state.values["ssl_mode"], "require");
    state.enter_url("postgresql://h/other".into(), manifest);
    assert_eq!(state.values["ssl_mode"], "disable");
    // Chosen in its own field, it is not the URL's to take back.
    state.values.insert("ssl_mode".into(), "verify_full".into());
    state.enter_url("postgresql://h/third".into(), manifest);
    assert_eq!(state.values["ssl_mode"], "verify_full");
}

#[test]
fn form_url_paste_fills_fields() {
    let mut h = rich_harness();
    paste_url(
        &mut h,
        "postgresql://bob@db.example:6543/shop?sslmode=require",
    );
    let values = &h.state().state.values;
    assert_eq!(values["host"], "db.example");
    assert_eq!(values["port"], "6543");
    assert_eq!(values["database"], "shop");
    assert_eq!(values["user"], "bob");
    assert_eq!(values["ssl_mode"], "require");

    // A parameter without a field is named: it is not kept.
    let mut h = rich_harness();
    paste_url(&mut h, "postgresql://bob@h/shop?sslmode=no&strange=1&odd=2");
    h.get_by_label("Not used by this driver: sslmode=no, strange, odd");

    // The scheme was left out, or names something the driver cannot look up.
    let mut h = rich_harness();
    paste_url(&mut h, "db.example:5432/shop");
    h.get_by_label("Start the URL with its kind: postgresql://db.example:5432/shop");
    assert_eq!(h.state().last, FormAction::None);
    let mut h = rich_harness();
    h.state_mut().manifest.url_schemes = vec!["mongodb".into()];
    paste_url(&mut h, "mongodb+srv://cluster.example/shop");
    h.get_by_label_contains("mongodb:// URL of one server");

    // The password goes to its own masked field; the rest of the URL is used.
    let mut h = rich_harness();
    h.state_mut().manifest.fields.push(FieldSpec {
        secret: true,
        ..rich_field("password", "Password", FieldType::Password, None, "Main")
    });
    h.run_steps(1);
    paste_url(&mut h, "postgresql://bob:s%20ecret@h/db");
    h.get_by_label("The password moved to the Password field");
    let state = &h.state().state;
    assert_eq!(state.values["host"], "h");
    assert_eq!(state.secrets["password"], "s ecret");
    assert_eq!(state.url, "postgresql://bob@h/db");
    assert!(!format!("{state:?}").contains("s ecret"));

    // Without a field to hold it, it is refused and does not stay on screen.
    let mut h = rich_harness();
    paste_url(&mut h, "postgresql://bob:secret@h/db");
    h.get_by_label("Remove the password from the URL; enter it in the Password field");
    assert_eq!(h.state().state.values["host"], "localhost");
    let dbg = format!("{:?}", h.state().state);
    assert!(!dbg.contains("bob:secret"), "{dbg}");
    assert_eq!(h.state().state.url, "postgresql://bob:***@h/db");

    // A password typed before the `@` is never echoed.
    let mut h = rich_harness();
    paste_url(&mut h, "postgresql://bob:secr");
    let dbg = format!("{:?}", h.state().state);
    assert!(!dbg.contains("secr\"") && !dbg.contains(":secr"), "{dbg}");
    assert!(h.query_by_label_contains("secr").is_none());

    let mut h = rich_harness();
    paste_url(&mut h, "mysql://h/db");
    h.get_by_label("This connection takes postgresql:// or postgres:// URLs");
    assert_eq!(
        h.state().last,
        FormAction::OtherDriver {
            scheme: "mysql".into()
        }
    );
    assert_eq!(
        h.state_mut().state.take_other_url().as_deref(),
        Some("mysql://h/db")
    );
    // The way Java tools write it, whatever the driver of the form.
    let mut h = rich_harness();
    h.state_mut().manifest.fields.push(FieldSpec {
        secret: true,
        ..rich_field("password", "Password", FieldType::Password, None, "Main")
    });
    h.run_steps(1);
    paste_url(
        &mut h,
        "jdbc:postgresql://db.example/shop?user=bob&password=hush",
    );
    assert_eq!(h.state().state.values["host"], "db.example");
    assert_eq!(h.state().state.values["user"], "bob");
    assert_eq!(h.state().state.secrets["password"], "hush");
    let mut h = rich_harness();
    paste_url(
        &mut h,
        "jdbc:sqlserver://db;databaseName=shop;user=sa;password=hush",
    );
    assert_eq!(
        h.state().last,
        FormAction::OtherDriver {
            scheme: "sqlserver".into()
        }
    );
    assert!(!h.state().state.url.contains("hush"));
    // As it was entered: the form of the other driver reads it, or the generic JDBC one.
    assert_eq!(
        h.state_mut().state.take_other_url().as_deref(),
        Some("jdbc:sqlserver://db;databaseName=shop;user=sa;password=hush")
    );
    // The fake driver declares no URL schemes, so its form has no URL box.
    let h = harness("db");
    assert!(h.query_by_label("URL").is_none());
}

#[test]
fn blank_optional_properties_are_not_saved() {
    let mut manifest = manifest();
    manifest
        .fields
        .extend(sqlr_core::driver_property_fields("sqlite"));
    let mut state = FormState::new(&manifest);
    state.name = "test".into();
    let (cfg, _) = state.to_config("id".into(), &manifest);
    assert!(!cfg.values.keys().any(|k| k.starts_with("property.")));
    state
        .values
        .insert("property.cache_size".into(), "not a number".into());
    assert!(
        state
            .validate(&manifest)
            .iter()
            .any(|s| s.contains("cache_size"))
    );
}

#[test]
fn free_form_properties_validate_and_round_trip() {
    let mut manifest = manifest();
    manifest.fields = sqlr_core::driver_property_fields("postgres");
    let mut state = FormState::new(&manifest);
    state.name = "test".into();
    state
        .values
        .insert("property.work_mem".into(), "8MB".into());
    assert!(state.validate(&manifest).is_empty());
    let (cfg, _) = state.to_config("id".into(), &manifest);
    assert_eq!(
        cfg.values.get("property.work_mem").map(String::as_str),
        Some("8MB")
    );
    let loaded = FormState::from_config(&cfg, &Secrets::default(), &manifest);
    assert_eq!(loaded.values["property.work_mem"], "8MB");
    state.values.insert("property.bad;key".into(), "8MB".into());
    assert!(!state.validate(&manifest).is_empty());
}

/// The caption of a checkbox can be clicked, but takes no place in the order of Tab.
#[test]
fn tab_goes_on_past_a_checkbox() {
    let mut manifest = rich_manifest();
    manifest.fields = vec![
        rich_field("host", "Host", FieldType::Text, Some("localhost"), "Main"),
        rich_field("all", "Show all", FieldType::Bool, Some("false"), "Main"),
        rich_field("user", "User", FieldType::Text, None, "Main"),
    ];
    let mut h = rich_harness();
    h.state_mut().state = FormState::new(&manifest);
    h.state_mut().manifest = manifest;
    h.run_steps(2);
    let host = h.get_by_label("Host").accesskit_node().id();
    h.get_all_by_label("Host").last().unwrap().focus();
    h.run_steps(2);
    for _ in 0..2 {
        h.key_press(egui::Key::Tab);
        h.run_steps(2);
    }
    assert_ne!(h.get_by_label("User").accesskit_node().id(), host);
    assert!(h.get_by_label("User").is_focused());
    h.get_all_by_label("Show all").next().unwrap().click();
    h.run_steps(2);
    assert_eq!(h.state().state.values["all"], "true");
}

/// An empty property leaves the choice to the settings or the driver, and says so.
#[test]
fn a_property_that_is_not_set_says_default_and_can_go_back_to_it() {
    use egui::accesskit::Role;
    let mut manifest = manifest();
    manifest.id = "sqlite".into();
    manifest.fields = sqlr_core::driver_property_fields("sqlite");
    let mut h = rich_harness();
    h.state_mut().state = FormState::new(&manifest);
    h.state_mut().manifest = manifest;
    h.run_steps(2);
    for (name, chosen, stored) in [
        ("foreign_keys", "Off", "false"),
        ("journal_mode", "WAL", "WAL"),
    ] {
        let shown = |h: &Harness<'static, App>| {
            let combo = h.get_by_role_and_label(Role::ComboBox, name);
            combo.accesskit_node().value().unwrap_or_default()
        };
        assert_eq!(shown(&h), "Default", "{name}");
        for (pick, value) in [(chosen, stored), ("Default", "")] {
            h.get_by_role_and_label(Role::ComboBox, name).click();
            h.run_steps(3);
            h.get_by_role_and_label(Role::Button, pick).click();
            h.run_steps(3);
            assert_eq!(shown(&h), pick, "{name}");
            let key = format!("property.{name}");
            assert_eq!(h.state().state.values[&key], value, "{name}");
        }
    }
    // The label is the property's name; what it does comes with the pointer.
    h.get_by_role_and_label(Role::Label, "cache_size").hover();
    h.run_steps(30);
    h.get_by_label_contains("Pages kept in memory");
}

#[test]
fn every_field_ends_at_the_same_edge() {
    use egui::accesskit::Role;
    let mut h = rich_harness();
    let right = h.get_by_role_and_label(Role::TextInput, "Host").rect();
    let browse = h.get_by_label("Browse…").rect();
    assert!(
        (browse.right() - right.right()).abs() < 1.0,
        "{browse:?} {right:?}"
    );
    h.get_by_label("TLS").click();
    h.run_steps(2);
    let combo = h.get_by_role_and_label(Role::ComboBox, "SSL mode").rect();
    assert!(
        (combo.right() - right.right()).abs() < 1.0,
        "{combo:?} {right:?}"
    );
}

#[test]
fn a_jdbc_connection_is_named_after_its_url() {
    let mut m = rich_manifest();
    m.fields = vec![rich_field(
        "jdbc_url",
        "JDBC URL",
        FieldType::Text,
        None,
        "Main",
    )];
    let mut s = FormState::new(&m);
    assert_eq!(s.suggested_name(&m), None);
    for (url, name) in [
        (
            "jdbc:teradata://td.example:1025/shop;MODE=1",
            Some("shop@td.example"),
        ),
        ("jdbc:trino://trino.example?user=a", Some("trino.example")),
        ("jdbc:odd:thing", None),
    ] {
        s.values.insert("jdbc_url".into(), url.into());
        assert_eq!(s.suggested_name(&m).as_deref(), name, "{url}");
    }
}

#[test]
fn a_chosen_file_reaches_the_url() {
    let mut m = rich_manifest();
    m.fields.retain(|f| f.key == "path");
    m.url_schemes = vec!["sqlite".into()];
    let mut s = FormState::new(&m);
    s.set_value("path", "/data/a.db".into(), &m);
    assert_eq!(s.url, "", "nobody asked for one");
    s.enter_url("sqlite:/data/a.db".into(), &m);
    s.set_value("path", "/data/b.db".into(), &m);
    assert_eq!(s.url, "sqlite:///data/b.db");
}

/// In a narrow window the notes under the URL wrap instead of making the dialog wider.
#[test]
fn the_notes_under_the_url_wrap() {
    let mut m = rich_manifest();
    m.fields.push(FieldSpec {
        secret: true,
        ..rich_field("password", "Password", FieldType::Password, None, "Main")
    });
    let scheme = m.url_schemes[0].clone();
    for (rest, note) in [
        ("u:pw@h/shop", "The password moved"),
        ("h/shop?first_unknown=1&second_unknown=2", "Not used by"),
        ("h1:1,h2:2/shop", "Keep one host"),
    ] {
        let mut s = FormState::new(&m);
        s.enter_url(format!("{scheme}://{rest}"), &m);
        let m = m.clone();
        let mut h = Harness::builder().with_size((330.0, 700.0)).build_ui_state(
            move |ui, s: &mut FormState| {
                connection_form(ui, s, &m, None);
            },
            s,
        );
        h.run_steps(3);
        let rect = h.get_by_label_contains(note).rect();
        assert!(rect.right() <= 330.0, "{note}: {rect:?}");
    }
}
