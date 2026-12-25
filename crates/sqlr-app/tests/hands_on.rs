//! Drives the whole app from a script, offscreen: the real engine and drivers, secrets and
//! the MCP token in memory only. For reviewing a feature by hand; it asserts nothing.
//!
//! SQLR_HANDS=<dir> cargo test -p sqlr-app --test hands_on -- --ignored
//!
//! It runs every `<dir>/in/*.txt` as it appears, answers in `<dir>/out/<same name>` and
//! writes the shots to `<dir>/shots`. A script holds one command per line (see `run`) and
//! stops at the first one that finds nothing.
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use egui::{Event, Key, Modifiers, PointerButton, Pos2, pos2};
use egui_kittest::{Harness, kittest::NodeT};
use sqlr_app::{AppDeps, SqlrApp};
use sqlr_engine::{DriverRegistry, Engine};
use sqlr_store::{
    ConnectionRepo, MemoryMcpTokenStore, MemorySecretStore, SecretStore, Settings, StoreError,
};

type App = Harness<'static, SqlrApp>;

/// Secrets in memory, refused while the file `keychain-locked` is in the profile: the
/// states of a keychain that does not answer, without touching the real one.
struct LockableStore {
    memory: MemorySecretStore,
    lock: PathBuf,
}

impl LockableStore {
    fn open(&self) -> Result<&MemorySecretStore, StoreError> {
        if self.lock.exists() {
            return Err(StoreError::Secret(
                "User interaction is not allowed.".into(),
            ));
        }
        Ok(&self.memory)
    }
}

impl SecretStore for LockableStore {
    fn get(&self, conn: &str, field: &str) -> Result<Option<String>, StoreError> {
        self.open()?.get(conn, field)
    }
    fn set(&self, conn: &str, field: &str, value: &str) -> Result<(), StoreError> {
        self.open()?.set(conn, field, value)
    }
    fn delete(&self, conn: &str, field: &str) -> Result<(), StoreError> {
        self.open()?.delete(conn, field)
    }
}

fn app(dir: &Path) -> SqlrApp {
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
    let db = Arc::new(sqlr_store::Db::open(&dir.join("sqlr.db")).expect("local database"));
    let engine = Engine::with_db(drivers, Arc::new(|| {}), db);
    engine.configure_drivers(dir, 5);
    engine.set_known_hosts(dir.join("known_hosts"));
    let secrets = LockableStore {
        memory: MemorySecretStore::default(),
        lock: dir.join("keychain-locked"),
    };
    let repo = ConnectionRepo::open(dir, Box::new(secrets)).expect("repo");
    engine.set_secret_store(repo.secret_store());
    let diagnostics = Arc::new(sqlr_app::diagnostics::Diagnostics::open(Some(dir)));
    SqlrApp::new(
        AppDeps {
            engine,
            repo,
            settings: Settings::load(dir).unwrap_or_default(),
            config_dir: dir.into(),
            data_dir: Some(dir.into()),
            startup_notice: None,
            storage_warning: None,
            mcp_token_store: Some(Arc::new(MemoryMcpTokenStore::default())),
            diagnostics: Some(diagnostics),
            diagnostics_warning: None,
            check_updates: false,
        },
        &egui::Context::default(),
    )
}

fn frames(h: &mut App, for_ms: u64, copied: &mut String) {
    let end = Instant::now() + Duration::from_millis(for_ms);
    loop {
        step(h, copied);
        if Instant::now() >= end {
            return;
        }
        std::thread::sleep(Duration::from_millis(4));
    }
}

/// `(label, rect, role)` of every named node, top to bottom.
fn nodes(h: &App) -> Vec<(String, egui::Rect, String, bool)> {
    fn walk(node: egui_kittest::Node<'_>, all: &mut Vec<(String, egui::Rect, String, bool)>) {
        let inner = node.accesskit_node();
        let name = inner
            .label()
            .or_else(|| inner.placeholder().map(str::to_owned))
            .unwrap_or_default();
        let mut role = format!("{:?}", inner.role());
        let value = inner.value().unwrap_or_default();
        // egui gives plain text as the value of a label, repeated by its text runs.
        let name = if name.is_empty() { value.clone() } else { name };
        if role == "TextRun" {
            return;
        }
        if !value.is_empty() && value != name {
            let _ = write!(role, " value={value:?}");
        }
        if let Some(on) = inner.toggled() {
            let _ = write!(role, " {on:?}");
        }
        if inner.raw_bounds().is_some() {
            all.push((name, node.rect(), role, inner.is_disabled()));
        }
        for child in node.children() {
            walk(child, all);
        }
    }
    let mut all = Vec::new();
    walk(h.root(), &mut all);
    all
}

/// The last matching node, dialogs and menus being drawn last; `label#2` picks the second
/// and `x,y` is a place.
fn find(h: &App, what: &str) -> Option<Pos2> {
    let mut pair = what.split(',').map(|n| n.trim().parse::<f32>());
    if let (Some(Ok(x)), Some(Ok(y)), None) = (pair.next(), pair.next(), pair.next()) {
        return Some(pos2(x, y));
    }
    // `@Label`: the control on the label's right.
    if let Some(label) = what.strip_prefix('@') {
        let all = nodes(h);
        let (_, from, ..) = all.iter().rfind(|(l, ..)| l == label)?;
        return all
            .iter()
            .filter(|(_, r, role, _)| {
                (r.center().y - from.center().y).abs() < 9.0
                    && r.left() >= from.right() - 1.0
                    && !role.starts_with("Label")
            })
            .min_by(|a, b| a.1.left().total_cmp(&b.1.left()))
            .map(|(_, r, ..)| r.center());
    }
    let (label, nth) = what
        .rsplit_once('#')
        .and_then(|(l, n)| Some((l, n.parse::<usize>().ok()?)))
        .map_or((what, None), |(l, n)| (l, Some(n)));
    let all = nodes(h);
    let visible = |r: &egui::Rect| r.width() > 0.0 && h.ctx.content_rect().intersects(*r);
    let pick = |exact: bool| {
        let hits: Vec<Pos2> = all
            .iter()
            .filter(|(l, r, ..)| visible(r) && if exact { l == label } else { l.contains(label) })
            .map(|(_, r, ..)| r.center())
            .collect();
        nth.map_or_else(|| hits.last().copied(), |n| hits.get(n.max(1) - 1).copied())
    };
    pick(true).or_else(|| pick(false))
}

/// One frame, with what it copied.
fn step(h: &mut App, copied: &mut String) {
    h.step();
    for command in &h.output().platform_output.commands {
        let _ = writeln!(copied, "  -> {command:?}");
    }
}

fn click(
    h: &mut App,
    at: Pos2,
    button: PointerButton,
    modifiers: Modifiers,
    times: usize,
    copied: &mut String,
) {
    h.event(Event::PointerMoved(at));
    h.step();
    for _ in 0..times {
        for pressed in [true, false] {
            // Not `event`, which draws one more frame and drops what this one copies.
            h.input_mut().events.extend([
                Event::ModifiersChanged(modifiers),
                Event::PointerButton {
                    pos: at,
                    button,
                    pressed,
                    modifiers,
                },
                Event::ModifiersChanged(Modifiers::NONE),
            ]);
            step(h, copied);
        }
    }
}

fn chord(text: &str) -> Option<(Modifiers, Key)> {
    let mut modifiers = Modifiers::NONE;
    let mut key = None;
    for part in text.split('+') {
        match part {
            "cmd" => modifiers = modifiers.plus(Modifiers::MAC_CMD).plus(Modifiers::COMMAND),
            "shift" => modifiers.shift = true,
            "alt" => modifiers.alt = true,
            "ctrl" => modifiers.ctrl = true,
            name => key = Key::from_name(name),
        }
    }
    Some((modifiers, key?))
}

fn run(h: &mut App, line: &str, shots: &Path, out: &mut String) {
    let (command, rest) = line.split_once(' ').unwrap_or((line, ""));
    let mut on = |h: &mut App, button, modifiers, times| match find(h, rest) {
        Some(at) => click(h, at, button, modifiers, times, out),
        None => {
            let _ = writeln!(out, "NOT FOUND: {line}");
        }
    };
    let none = Modifiers::NONE;
    match command {
        "click" => on(h, PointerButton::Primary, none, 1),
        "double" => on(h, PointerButton::Primary, none, 2),
        "right" => on(h, PointerButton::Secondary, none, 1),
        "middle" => on(h, PointerButton::Middle, none, 1),
        "cmdclick" => on(h, PointerButton::Primary, Modifiers::COMMAND, 1),
        "shiftclick" => on(h, PointerButton::Primary, Modifiers::SHIFT, 1),
        "altclick" => on(h, PointerButton::Primary, Modifiers::ALT, 1),
        "hover" => match find(h, rest) {
            Some(at) => h.event(Event::PointerMoved(at)),
            None => {
                let _ = writeln!(out, "NOT FOUND: {line}");
            }
        },
        "drag" => {
            let ends = rest
                .split_once("->")
                .and_then(|(a, b)| Some((find(h, a.trim())?, find(h, b.trim())?)));
            let Some((from, to)) = ends else {
                let _ = writeln!(out, "NOT FOUND: {line}");
                return;
            };
            h.event(Event::PointerMoved(from));
            h.step();
            h.drag_at(from);
            h.step();
            for i in 1..=12 {
                h.event(Event::PointerMoved(from.lerp(to, i as f32 / 12.0)));
                h.step();
            }
            // A hand rests before it lets go; the dock holds its last target meanwhile.
            frames(h, 700, out);
            h.drop_at(to);
        }
        "type" => h.event(Event::Text(rest.replace("\\n", "\n"))),
        "paste" => h.event(Event::Paste(rest.replace("\\n", "\n").replace("\\t", "\t"))),
        "copy" => h.event(Event::Copy),
        "cut" => h.event(Event::Cut),
        "key" => match chord(rest) {
            Some((modifiers, key)) => h.key_press_modifiers(modifiers, key),
            None => {
                let _ = writeln!(out, "BAD KEY: {rest}");
            }
        },
        // The answer of the next file dialog, which has no window here.
        "file" => {
            let path: Option<std::path::PathBuf> = (!rest.is_empty()).then(|| rest.into());
            h.state_mut().answer_driver_file(path.clone());
            h.state_mut().set_file_dialog_answer(path);
        }
        "scroll" => {
            let v: Vec<f32> = rest
                .split_whitespace()
                .filter_map(|n| n.parse().ok())
                .collect();
            if let [x, y, dx, dy] = v[..] {
                h.event(Event::PointerMoved(pos2(x, y)));
                h.step();
                h.event(Event::MouseWheel {
                    unit: egui::MouseWheelUnit::Point,
                    delta: egui::vec2(dx, dy),
                    phase: egui::TouchPhase::Move,
                    modifiers: none,
                });
            }
        }
        "size" => {
            let v: Vec<f32> = rest
                .split_whitespace()
                .filter_map(|n| n.parse().ok())
                .collect();
            if let [w, height] = v[..] {
                h.set_size(egui::vec2(w, height));
            }
        }
        "wait" => frames(h, rest.parse().unwrap_or(300), out),
        // The window's close button; the menu's Quit asks the window for the same.
        "close" => {
            let root = egui::ViewportId::ROOT;
            let events = &mut h.input_mut().viewports.entry(root).or_default().events;
            events.push(egui::ViewportEvent::Close);
            h.step();
            let stays = h
                .output()
                .viewport_output
                .values()
                .any(|v| v.commands.contains(&egui::ViewportCommand::CancelClose));
            if let Some(info) = h.input_mut().viewports.get_mut(&root) {
                info.events.clear();
            }
            out.push_str(if stays { "stays open\n" } else { "closes\n" });
        }
        "until" | "gone" => {
            let end = Instant::now() + Duration::from_secs(20);
            while find(h, rest).is_some() != (command == "until") {
                if Instant::now() > end {
                    let _ = writeln!(out, "TIMEOUT: {line}");
                    break;
                }
                frames(h, 20, out);
            }
        }
        "tree" => {
            for (label, r, role, disabled) in nodes(h) {
                if rest.is_empty() || label.contains(rest) || role.contains(rest) {
                    let off = if disabled { " (disabled)" } else { "" };
                    let c = r.center();
                    let _ = writeln!(out, "{:.0},{:.0} {role}{off} {label:?}", c.x, c.y);
                }
            }
        }
        "shot" => {
            frames(h, 200, out);
            match h.render() {
                Ok(image) => image.save(shots.join(format!("{rest}.png"))).expect("save"),
                Err(error) => {
                    let _ = writeln!(out, "RENDER: {error}");
                }
            }
        }
        _ => {
            let _ = writeln!(out, "UNKNOWN: {line}");
        }
    }
    frames(h, 60, out);
}

#[test]
#[ignore = "an interactive review tool; needs SQLR_HANDS and a GPU adapter"]
fn hands_on() {
    let dir = PathBuf::from(std::env::var_os("SQLR_HANDS").expect("SQLR_HANDS"));
    let (scripts, answers, shots) = (dir.join("in"), dir.join("out"), dir.join("shots"));
    let profile = dir.join("profile");
    for d in [&scripts, &answers, &shots, &profile] {
        std::fs::create_dir_all(d).expect("create the folders");
    }
    let mut h: App = Harness::builder()
        .with_size((1280.0, 800.0))
        .with_os(egui::os::OperatingSystem::from_target_os())
        .with_step_dt(0.016)
        .build_ui_state(|ui, app: &mut SqlrApp| app.ui(ui), app(&profile));
    sqlr_ui::theme::install_fonts(&h.ctx, &[]);
    // The app installed them in the context it was built with, not in this one.
    egui_extras::install_image_loaders(&h.ctx);
    let mut idle = String::new();
    loop {
        frames(&mut h, 30, &mut idle);
        let mut ready: Vec<PathBuf> = std::fs::read_dir(&scripts)
            .expect("read the scripts")
            .filter_map(|e| Some(e.ok()?.path()))
            .filter(|p| p.extension().is_some_and(|e| e == "txt"))
            .collect();
        ready.sort();
        for path in ready {
            let text = std::fs::read_to_string(&path).expect("read the script");
            std::fs::remove_file(&path).expect("take the script");
            if text.trim() == "quit" {
                h.state_mut().finish_open_tabs();
                return;
            }
            let mut out = String::new();
            for line in text.lines().filter(|l| !l.trim().is_empty()) {
                let mut answer = String::new();
                run(&mut h, line, &shots, &mut answer);
                out.push_str(&answer);
                if ["NOT FOUND", "TIMEOUT", "UNKNOWN", "BAD KEY"]
                    .iter()
                    .any(|e| answer.starts_with(e))
                {
                    run(&mut h, "shot stopped", &shots, &mut out);
                    break;
                }
            }
            let name = path.file_name().expect("a file name");
            let partial = answers.join("partial");
            std::fs::write(&partial, out).expect("write the answer");
            std::fs::rename(&partial, answers.join(name)).expect("publish the answer");
        }
    }
}
