//! The preferences window: search, per-connection overrides, live
//! preview with Cancel, and the data formats reaching the grids.

use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use egui_kittest::Harness;
use egui_kittest::kittest::Queryable;
use sqlr_app::{AppDeps, SqlrApp};
use sqlr_core::{ConnectionConfig, Secrets};
use sqlr_engine::{DriverRegistry, Engine};
use sqlr_store::{ConnectionRepo, MemorySecretStore, Settings};
use sqlr_testkit::{FakeDriver, FakeScript};

fn app(dir: &Path) -> Harness<'static, SqlrApp> {
    let mut drivers = DriverRegistry::default();
    drivers.register(FakeDriver::new(FakeScript {
        rows: 3,
        ..Default::default()
    }));
    let engine = Engine::new(drivers, Arc::new(|| {}));
    let secrets = Arc::new(MemorySecretStore::default());
    engine.set_secret_store(secrets.clone());
    let repo = ConnectionRepo::open(dir, Box::new(secrets)).unwrap();
    let cfg = ConnectionConfig {
        id: "c1".into(),
        name: "fake-conn".into(),
        driver: "fake".into(),
        group: None,
        color: None,
        values: Default::default(),
        profile: None,
        save_secrets: true,
        agent_access: Default::default(),
    };
    repo.save(&cfg, &Secrets::default()).unwrap();
    let deps = AppDeps {
        check_updates: false,
        engine,
        repo,
        settings: Settings::load(dir).unwrap(),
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
    // Editor scenarios explicitly open their initial query; startup shows the homepage.
    h.run_steps(2);
    h.key_press_modifiers(egui::Modifiers::COMMAND, egui::Key::T);
    h.run_steps(3);
    h
}

fn open_preferences(h: &mut Harness<'static, SqlrApp>) {
    h.get_by_label("File").click();
    h.run_steps(2);
    h.get_by_label_contains("Settings…").click();
    h.run_steps(3);
}

const STOP_ON_ERROR: &str = "Stop a script at its first error";

#[test]
fn prefs_sections_keep_the_window_width() {
    let dir = tempfile::tempdir().unwrap();
    let mut h = app(dir.path());
    open_preferences(&mut h);
    h.run_steps(3);
    let width = |h: &Harness<'static, SqlrApp>| h.get_by_label("Close Settings").rect().right();
    let general = width(&h);
    for section in ["Appearance", "Data formats"] {
        h.get_by_label(section).click();
        h.run_steps(3);
        assert!(
            (width(&h) - general).abs() < 0.5,
            "{section} widened the preferences window"
        );
    }
}

#[test]
fn a_small_window_reaches_every_section_and_keeps_the_choices_on_a_row() {
    let dir = tempfile::tempdir().unwrap();
    let mut h = app(dir.path());
    // A 1280x800 window at a UI scale of 2.
    h.set_size(egui::vec2(640.0, 400.0));
    h.run_steps(3);
    h.key_press_modifiers(egui::Modifiers::COMMAND, egui::Key::Comma);
    h.run_steps(5);
    h.get_by_label("Appearance").click();
    h.run_steps(3);
    let row = |h: &Harness<'static, SqlrApp>, label: &str| h.get_by_label(label).rect().center().y;
    assert_eq!(row(&h, "System"), row(&h, "Light"));
    assert_eq!(row(&h, "System"), row(&h, "Dark"));
    // The last section scrolls into view.
    h.get_by_label("Drivers").scroll_to_me();
    h.run_steps(20);
    let footer = h.get_by_label("Open settings folder").rect().top();
    assert!(h.get_by_label("Drivers").rect().bottom() < footer);
}

#[test]
fn prefs_search_filters_sections() {
    let dir = tempfile::tempdir().unwrap();
    let mut h = app(dir.path());
    open_preferences(&mut h);
    h.get_by_label(STOP_ON_ERROR);
    assert!(h.query_by_label("Theme").is_none(), "another section");

    // The search field has the keyboard: a keyword finds a setting in another section.
    h.event(egui::Event::Text("zoom".into()));
    h.run_steps(3);
    h.get_by_label("UI scale");
    assert!(h.query_by_label(STOP_ON_ERROR).is_none());
    assert!(h.query_by_label("Theme").is_none());

    h.event(egui::Event::Text("qqqq".into()));
    h.run_steps(3);
    h.get_by_label("No setting matches the search.");
}

#[test]
fn prefs_override_per_connection_shows_dot() {
    let dir = tempfile::tempdir().unwrap();
    let mut h = app(dir.path());
    assert_eq!(
        h.state()
            .setting_text("general.stop_script_on_error", Some("c1")),
        "true"
    );
    h.state_mut().open_preferences_for_connection("c1");
    h.run_steps(3);
    // Only settings that can differ per connection are listed, with no dot yet.
    h.get_by_label(STOP_ON_ERROR);
    assert!(h.query_by_label("Theme").is_none() && h.query_by_label("Line numbers").is_none());
    assert!(h.query_by_label("Changed here").is_none());

    h.get_by_label(STOP_ON_ERROR).click();
    h.run_steps(3);
    h.get_by_label("Changed here");
    assert_eq!(
        h.state()
            .setting_text("general.stop_script_on_error", Some("c1")),
        "false"
    );
    // Another resolution, global, is untouched.
    assert_eq!(
        h.state().setting_text("general.stop_script_on_error", None),
        "true"
    );

    // Reset clears the override and its dot.
    h.get_by_label("Reset").click();
    h.run_steps(3);
    assert!(h.query_by_label("Changed here").is_none());
    assert_eq!(
        h.state()
            .setting_text("general.stop_script_on_error", Some("c1")),
        "true"
    );

    // Save writes the overrides next to the global file, on a background thread.
    h.get_by_label(STOP_ON_ERROR).click();
    h.run_steps(2);
    h.get_by_label("Save").click();
    h.run_steps(3);
    let deadline = Instant::now() + Duration::from_secs(5);
    while h.query_by_label("Apply").is_some() {
        assert!(Instant::now() < deadline, "timed out saving preferences");
        h.run_steps(1);
        std::thread::sleep(Duration::from_millis(5));
    }
    let overrides = std::fs::read_to_string(dir.path().join("overrides.toml")).unwrap();
    assert!(overrides.contains("[connection.c1]"), "{overrides}");
}

#[test]
fn prefs_cancel_reverts_live_preview() {
    let dir = tempfile::tempdir().unwrap();
    let mut h = app(dir.path());
    assert!(
        h.ctx.global_style().visuals.dark_mode,
        "System falls back to dark"
    );
    open_preferences(&mut h);
    h.get_by_label("Appearance").click();
    h.run_steps(2);
    h.get_by_label("Light").click();
    h.run_steps(3);
    assert!(
        !h.ctx.global_style().visuals.dark_mode,
        "the preview shows at once"
    );
    assert!(
        !dir.path().join("settings.toml").exists(),
        "nothing is written yet"
    );

    h.get_by_label("Cancel").click();
    h.run_steps(3);
    assert!(
        h.ctx.global_style().visuals.dark_mode,
        "Cancel puts the theme back"
    );
    assert!(h.query_by_label("Apply").is_none(), "the window closed");
    assert!(!dir.path().join("settings.toml").exists());
}

/// Escape is a slip away: what was changed is not lost without a question.
#[test]
fn escape_asks_before_dropping_changed_settings() {
    let dir = tempfile::tempdir().unwrap();
    let mut h = app(dir.path());
    open_preferences(&mut h);
    h.key_press(egui::Key::Escape);
    h.run_steps(5);
    assert!(h.query_by_label("Apply").is_none(), "nothing to lose");

    open_preferences(&mut h);
    h.get_by_label("Appearance").click();
    h.run_steps(2);
    h.get_by_label("Light").click();
    h.run_steps(3);
    h.key_press(egui::Key::Escape);
    h.run_steps(5);
    h.get_by_label("What you changed in the settings is not saved.");
    h.get_by_label("Keep editing").click();
    h.run_steps(5);
    h.get_by_label("Unsaved changes");
    h.key_press(egui::Key::Escape);
    h.run_steps(5);
    h.get_by_label("Discard").click();
    h.run_steps(5);
    assert!(h.query_by_label("Apply").is_none(), "the window closed");
    assert!(h.ctx.global_style().visuals.dark_mode);
}

/// Enter ends the edit of a field; it does not save and close everything.
#[test]
fn enter_in_a_field_keeps_the_settings_open() {
    let dir = tempfile::tempdir().unwrap();
    let mut h = app(dir.path());
    open_preferences(&mut h);
    h.get_by_label(STOP_ON_ERROR).click();
    h.run_steps(2);
    // The search field has the keyboard again.
    let search = egui_kittest::kittest::By::new()
        .role(egui::accesskit::Role::TextInput)
        .predicate(|n| n.placeholder() == Some("Search settings"));
    h.get(search).click();
    h.run_steps(2);
    h.key_press(egui::Key::Enter);
    h.run_steps(5);
    h.get_by_label("Unsaved changes");
    assert!(!dir.path().join("settings.toml").exists());
}

#[test]
fn a_pattern_code_that_means_nothing_is_pointed_out() {
    let dir = tempfile::tempdir().unwrap();
    let mut h = app(dir.path());
    open_preferences(&mut h);
    h.event(egui::Event::Text("date pattern".into()));
    h.run_steps(3);
    let field = egui_kittest::kittest::By::new()
        .role(egui::accesskit::Role::TextInput)
        .predicate(|n| n.placeholder() == Some("Server format"));
    h.get_all(field).next().unwrap().click();
    h.run_steps(2);
    h.event(egui::Event::Text("%d/%H".into()));
    h.run_steps(3);
    h.get_by_label("\"%H\" means nothing in a date: it is shown as it is.");
}

#[test]
fn grid_uses_data_formats() {
    let dir = tempfile::tempdir().unwrap();
    let mut h = app(dir.path());
    assert!(
        sqlr_ui::data_formats(&h.ctx).is_none(),
        "defaults leave the grid alone"
    );
    open_preferences(&mut h);
    // Searching brings the setting to the top of the page.
    h.event(egui::Event::Text("booleans".into()));
    h.run_steps(3);
    h.get_by_label("✓ / ✗").click();
    h.run_steps(3);
    assert!(
        sqlr_ui::data_formats(&h.ctx).is_some(),
        "the grids follow the preferences"
    );
    h.get_by_label("Cancel").click();
    h.run_steps(3);
    assert!(
        sqlr_ui::data_formats(&h.ctx).is_none(),
        "and Cancel puts them back"
    );
}

#[test]
fn corrupt_settings_show_a_toast_and_keep_the_file() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("settings.toml"), "page_size = [broken\n").unwrap();
    let h = app(dir.path());
    let toasts = h.state().toast_texts();
    assert!(
        toasts.iter().any(|t| t.contains("settings.toml.corrupt")),
        "{toasts:?}"
    );
    assert!(dir.path().join("settings.toml.corrupt").exists());
}

#[test]
fn saving_preferences_waits_for_background_persistence() {
    let dir = tempfile::tempdir().unwrap();
    let mut h = app(dir.path());
    open_preferences(&mut h);
    h.get_by_label(STOP_ON_ERROR).click();
    h.run_steps(2);
    h.get_by_label("Save").click();
    h.run_steps(1);
    h.get_by_label("Saving preferences…");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while h.query_by_label("Apply").is_some() {
        assert!(std::time::Instant::now() < deadline);
        h.run_steps(1);
        std::thread::yield_now();
    }
    assert!(dir.path().join("settings.toml").exists());
    assert!(dir.path().join("keymap.toml").exists());
}

#[test]
fn preferences_start_on_general_and_keep_save_disabled_until_a_change() {
    use egui_kittest::kittest::NodeT;
    let dir = tempfile::tempdir().unwrap();
    let mut h = app(dir.path());
    open_preferences(&mut h);
    assert!(h.query_by_label("Theme").is_none());
    assert!(h.get_by_label("Apply").accesskit_node().is_disabled());
}

/// The mark of a changed value appears at the first character; the field it stands beside
/// must stay the same field, or the rest of the typing is lost.
#[test]
fn a_changed_setting_keeps_the_focus_of_its_field() {
    use egui_kittest::kittest::By;
    let dir = tempfile::tempdir().unwrap();
    let mut h = app(dir.path());
    open_preferences(&mut h);
    h.get_by_label("Data formats").click();
    h.run_steps(3);
    h.get_all(By::new().predicate(|n| n.placeholder() == Some("Server format")))
        .next()
        .expect("the date pattern")
        .focus();
    h.run_steps(2);
    for c in ["%", "d", "/", "%", "m"] {
        h.event(egui::Event::Text(c.into()));
        h.run_steps(2);
    }
    assert!(
        h.query_all_by_value("%d/%m").next().is_some(),
        "every character reaches the field"
    );
}

/// The origin of a value stays on one line beside a wide control.
#[test]
fn the_origin_of_a_setting_is_one_line() {
    let dir = tempfile::tempdir().unwrap();
    let mut h = app(dir.path());
    open_preferences(&mut h);
    h.get_by_label("Data formats").click();
    h.run_steps(3);
    h.get_by_value("Global").click();
    h.run_steps(3);
    h.get_by_label("Connection: fake-conn").click();
    h.run_steps(3);
    let rows: Vec<usize> = h
        .output()
        .shapes
        .iter()
        .filter_map(|s| match &s.shape {
            egui::Shape::Text(t) if t.galley.text() == "from Global" => Some(t.galley.rows.len()),
            _ => None,
        })
        .collect();
    assert!(rows.len() > 4 && rows.iter().all(|n| *n == 1), "{rows:?}");
}
