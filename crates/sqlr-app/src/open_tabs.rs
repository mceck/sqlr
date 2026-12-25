//! The open tabs across restarts: what each open tab needs to open again is written to
//! `open-tabs.json` in the data directory a moment after it changes and when the app
//! closes, and read back at startup. Results, pending edits and secrets are never written.

use std::fs::File;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use sqlr_engine::SessionStatus;
use sqlr_ui::ToastKind;
use sqlr_ui::theme::{self, Spacing};

use crate::app::{SqlrApp, tab_mut};
use crate::closed_tabs::ClosedTab;
use crate::tab_layout::SavedLayout;
use crate::tabs::{QueryTab, TabCommand};
use crate::view_layout::ViewLayout;

const FILE: &str = "open-tabs.json";
/// Held by the window that owns `open-tabs.json`: a second window neither restores nor
/// overwrites the first one's tabs.
const LOCK: &str = "open-tabs.lock";
/// How long after a change the tabs are written; further changes do not push it back.
const SAVE_AFTER: Duration = Duration::from_secs(2);
/// How long closing the app waits for the last write.
const FLUSH_TIMEOUT: Duration = Duration::from_secs(3);

/// One open tab as written.
#[derive(Clone, serde::Serialize, serde::Deserialize)]
struct SavedTab {
    title: String,
    tab: ClosedTab,
}

#[derive(serde::Serialize)]
struct Snapshot {
    /// Index of the active tab in `tabs`.
    active: Option<usize>,
    tabs: Vec<SavedTab>,
    /// How the tabs are arranged in groups; none for a single group.
    #[serde(skip_serializing_if = "Option::is_none")]
    layout: Option<SavedLayout>,
    view: ViewLayout,
}

/// The file as read: each tab is parsed on its own, so one this version does not know
/// costs only itself.
#[derive(Default, serde::Deserialize)]
struct Stored {
    active: Option<usize>,
    tabs: Vec<serde_json::Value>,
    #[serde(default)]
    layout: Option<serde_json::Value>,
    #[serde(default)]
    view: Option<serde_json::Value>,
}

/// A restored tab that shows an object, a diagram or a panel of its connection: it opens
/// once the connection is live, which only the user starts.
pub(crate) struct RestoredTab {
    pub tab: ClosedTab,
    /// Opening it did not work: the user has to ask again.
    failed: bool,
    /// It is being opened: [`SqlrApp::wake_restored`] leaves it alone.
    opening: bool,
    /// The line a Redis browser shows in its console once open.
    pub(crate) console: Option<String>,
}

/// The thread that writes the file. It ends when `jobs` is dropped, and `errors` closes
/// with it.
struct Writer {
    jobs: mpsc::Sender<Snapshot>,
    errors: mpsc::Receiver<String>,
}

/// What keeps `open-tabs.json` in step with the open tabs.
pub(crate) struct OpenTabs {
    dir: PathBuf,
    /// The lock file; `None` while another window holds it.
    lock: Option<File>,
    writer: Option<Writer>,
    /// The tabs as last written or read.
    seen: u64,
    save_at: Option<Instant>,
    /// A failed write is told once.
    told: bool,
}

impl OpenTabs {
    pub(crate) fn new(dir: &Path) -> Self {
        Self {
            dir: dir.to_path_buf(),
            lock: lock(dir),
            writer: None,
            seen: 0,
            save_at: None,
            told: false,
        }
    }

    fn send(&mut self, snapshot: Snapshot) {
        let dir = &self.dir;
        let writer = self.writer.get_or_insert_with(|| spawn_writer(dir.clone()));
        let _ = writer.jobs.send(snapshot);
    }
}

/// Takes the lock file of `dir`. A file system without locks counts as taken by us.
fn lock(dir: &Path) -> Option<File> {
    std::fs::create_dir_all(dir).ok()?;
    let file = File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .open(dir.join(LOCK))
        .ok()?;
    match file.try_lock() {
        Err(std::fs::TryLockError::WouldBlock) => None,
        Ok(()) | Err(std::fs::TryLockError::Error(_)) => Some(file),
    }
}

fn spawn_writer(dir: PathBuf) -> Writer {
    let (jobs, queue) = mpsc::channel::<Snapshot>();
    let (error_tx, errors) = mpsc::channel();
    let spawned = std::thread::Builder::new()
        .name("sqlr-open-tabs".into())
        .spawn(move || {
            while let Ok(mut snapshot) = queue.recv() {
                // Only the newest state matters.
                while let Ok(newer) = queue.try_recv() {
                    snapshot = newer;
                }
                if let Err(e) = write(&dir, &snapshot) {
                    let _ = error_tx.send(e.to_string());
                }
            }
        });
    if let Err(e) = spawned {
        tracing::warn!(error = %e, "the open tabs' writer did not start");
    }
    Writer { jobs, errors }
}

/// Writes the file through a temp file and a rename; both are readable by their owner only
/// (a tab's SQL may hold anything the user typed).
fn write(dir: &Path, snapshot: &Snapshot) -> std::io::Result<()> {
    let mut temp = tempfile::Builder::new()
        .prefix(".open-tabs-")
        .tempfile_in(dir)?;
    serde_json::to_writer(&mut temp, snapshot)?;
    temp.flush()?;
    temp.persist(dir.join(FILE)).map_err(|e| e.error)?;
    Ok(())
}

/// The file's content. One that cannot be parsed is kept beside it, and `Err` says where.
fn read(dir: &Path) -> Result<Stored, String> {
    let path = dir.join(FILE);
    let bytes = match std::fs::read(&path) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Stored::default()),
        Err(e) => return Err(format!("The open tabs could not be restored: {e}")),
    };
    serde_json::from_slice(&bytes).map_err(|_| {
        let kept = dir.join("open-tabs.unreadable.json");
        match std::fs::rename(&path, &kept) {
            Ok(()) => format!(
                "The open tabs could not be restored. Their file is kept at {}",
                kept.display()
            ),
            Err(e) => format!("The open tabs could not be restored: {e}"),
        }
    })
}

/// The window and panel sizes in the file, if it can be read.
pub(crate) fn read_view(dir: &Path) -> Option<ViewLayout> {
    let stored: Stored = serde_json::from_slice(&std::fs::read(dir.join(FILE)).ok()?).ok()?;
    serde_json::from_value(stored.view?).ok()
}

/// The `n` of a title "Query n".
fn query_number(title: &str) -> Option<u64> {
    title.strip_prefix("Query ")?.parse().ok()
}

impl SqlrApp {
    /// Opens the tabs of the last session again: text tabs with their text, the others as
    /// [`RestoredTab`]. Nothing runs or connects. `listed` tells whether the saved
    /// connections could be read: only then is a missing connection a deleted one.
    pub(crate) fn restore_open_tabs(&mut self, listed: bool) {
        if self.open_tabs.lock.is_none() {
            return;
        }
        let stored = match read(&self.open_tabs.dir) {
            Ok(stored) => stored,
            Err(message) => {
                tracing::warn!("the open tabs could not be restored");
                self.notify(message);
                return;
            }
        };
        if let Some(view) = stored
            .view
            .and_then(|v| serde_json::from_value::<ViewLayout>(v).ok())
        {
            self.show_value_panel = view.show_value;
            self.show_history = view.show_history;
            self.view = view;
        }
        let layout = stored
            .layout
            .and_then(|l| serde_json::from_value::<SavedLayout>(l).ok());
        let mut keys = Vec::new();
        let mut active = None;
        let mut number = 0;
        for (i, value) in stored.tabs.into_iter().enumerate() {
            keys.push(None);
            let Ok(saved) = serde_json::from_value::<SavedTab>(value) else {
                continue;
            };
            let gone = listed
                && saved
                    .tab
                    .conn()
                    .is_some_and(|c| self.connection(c).is_none());
            number = number.max(query_number(&saved.title).unwrap_or(0));
            if let Some(key) = self.restore_tab(saved, gone) {
                keys[i] = Some(key);
                if active.is_none() || stored.active == Some(i) {
                    active = Some(key);
                }
            }
        }
        // A new tab's "Query n" does not repeat a restored one's.
        self.next_tab = self.next_tab.max(number);
        if let Some(layout) = layout.and_then(|l| l.with_keys(&keys)) {
            layout.apply(&mut self.dock);
        }
        if let Some(key) = active {
            self.go_to(key);
        }
        self.open_tabs.seen = self.open_tabs_mark();
    }

    /// Opens one saved tab; a text tab whose connection is `gone` keeps its text without it.
    fn restore_tab(&mut self, saved: SavedTab, gone: bool) -> Option<u64> {
        match saved.tab {
            ClosedTab::Editor {
                title,
                conn,
                database,
                text,
            } => {
                let key = self.new_tab(Some(title), conn.filter(|_| !gone), &text);
                let tab = self.tab(key)?;
                tab.database = database.filter(|_| !gone);
                tab.lost_connection = tab.conn.is_none();
                Some(key)
            }
            ClosedTab::Doc { title, text, .. } if gone => {
                let key = self.new_tab(Some(title), None, &text);
                self.tab(key)?.lost_connection = true;
                Some(key)
            }
            ClosedTab::Doc {
                title,
                conn,
                database,
                text,
            } => {
                let key = self.open_doc_tab(title, &conn, database, &text, false);
                // It connects when it runs.
                self.auto_connected.insert(key);
                Some(key)
            }
            _ if gone => None,
            tab => {
                let conn = tab.conn().map(str::to_string);
                let key = self.new_tab(Some(saved.title), conn, "");
                self.tab(key)?.restored = Some(Box::new(RestoredTab {
                    tab,
                    failed: false,
                    opening: false,
                    console: None,
                }));
                Some(key)
            }
        }
    }

    /// Whether the open tabs still are what was last written: everything [`ClosedTab`]
    /// keeps, hashed, with the text by its revision.
    fn open_tabs_mark(&mut self) -> u64 {
        let mut h = DefaultHasher::new();
        self.active_key().hash(&mut h);
        self.view_now().mark().hash(&mut h);
        SavedLayout::of(&self.dock, &|tab| Some(tab.key as usize)).hash(&mut h);
        for (_, tab) in self.dock.iter_all_tabs() {
            (tab.key, &tab.title, &tab.conn, &tab.database).hash(&mut h);
            tab.editor.revision().hash(&mut h);
            if let Some(redis) = &tab.redis {
                (redis.db(), redis.selected()).hash(&mut h);
            }
            if let Some(object) = &tab.object {
                (object.is_new(), &object.object, object.page()).hash(&mut h);
            }
        }
        h.finish()
    }

    fn view_now(&self) -> ViewLayout {
        ViewLayout {
            show_value: self.show_value_panel,
            show_history: self.show_history,
            ..self.view
        }
    }

    fn open_tabs_snapshot(&mut self) -> Snapshot {
        let focused = self.active_key();
        let mut active = None;
        let mut tabs = Vec::new();
        let mut places = std::collections::HashMap::new();
        for (_, tab) in self.dock.iter_all_tabs() {
            let Some(closed) = ClosedTab::of(tab) else {
                continue;
            };
            // A blank tab holds nothing to bring back.
            if closed.text().is_some_and(|t| t.trim().is_empty()) {
                continue;
            }
            if focused == Some(tab.key) {
                active = Some(tabs.len());
            }
            places.insert(tab.key, tabs.len());
            tabs.push(SavedTab {
                title: tab.title.clone(),
                tab: closed,
            });
        }
        let layout = SavedLayout::of(&self.dock, &|tab| places.get(&tab.key).copied());
        Snapshot {
            active,
            tabs,
            layout: layout.filter(|l| matches!(l, SavedLayout::Split { .. })),
            view: self.view_now(),
        }
    }

    /// Writes the open tabs a moment after they changed (every frame, drawn or not).
    pub(crate) fn open_tabs_tick(&mut self, ctx: &egui::Context) {
        if self.open_tabs.lock.is_none() {
            return;
        }
        let failed = self
            .open_tabs
            .writer
            .as_ref()
            .and_then(|w| w.errors.try_recv().ok());
        if let Some(e) = failed {
            tracing::warn!(error = %e, "saving the open tabs failed");
            if !std::mem::replace(&mut self.open_tabs.told, true) {
                self.notify(format!(
                    "The open tabs could not be saved and will not come back after a restart: {e}"
                ));
            }
        }
        let mark = self.open_tabs_mark();
        let state = &mut self.open_tabs;
        if mark != state.seen {
            state.seen = mark;
            if state.save_at.is_none() {
                state.save_at = Some(Instant::now() + SAVE_AFTER);
                ctx.request_repaint_after(SAVE_AFTER);
            }
        }
        if state.save_at.is_some_and(|at| at <= Instant::now()) {
            state.save_at = None;
            let snapshot = self.open_tabs_snapshot();
            self.open_tabs.send(snapshot);
        }
    }

    /// Writes the open tabs a last time, waits for the write and hands the file over to
    /// the next window. For the app's exit, the one moment the UI thread may wait; calling
    /// it again does nothing.
    pub fn finish_open_tabs(&mut self) {
        let Some(lock) = self.open_tabs.lock.take() else {
            return;
        };
        let snapshot = self.open_tabs_snapshot();
        self.open_tabs.send(snapshot);
        if let Some(Writer { jobs, errors }) = self.open_tabs.writer.take() {
            drop(jobs);
            let deadline = Instant::now() + FLUSH_TIMEOUT;
            // The channel closes once the thread wrote everything.
            while let Ok(e) =
                errors.recv_timeout(deadline.saturating_duration_since(Instant::now()))
            {
                tracing::warn!(error = %e, "saving the open tabs failed");
            }
        }
        drop(lock);
    }

    /// Leaves nothing behind when the process ends without dropping the app: saves the open
    /// tabs, stops the agents' server and the shells, and marks the session as ended well.
    pub fn shut_down(&mut self) {
        self.finish_open_tabs();
        self.mcp.stop();
        self.terminal.kill();
        if let Some(diagnostics) = &self.diagnostics {
            diagnostics.clean_exit();
        }
    }

    /// Keeps saving after [`Self::finish_open_tabs`]: the app did not close after all.
    pub(crate) fn resume_open_tabs(&mut self) {
        self.open_tabs = OpenTabs::new(&self.data_dir);
    }

    fn set_opening(&mut self, key: u64, opening: bool) {
        if let Some(restored) = self.tab(key).and_then(|t| t.restored.as_deref_mut()) {
            restored.opening = opening;
        }
    }

    /// Opens the restored tab that stands for what the user is opening, if there is one, so
    /// it does not open twice. True when that tab has to wait for its connection: it is in
    /// front, and the caller has nothing left to do.
    pub(crate) fn wake_restored(&mut self, same: impl Fn(&ClosedTab) -> bool) -> bool {
        let key = self
            .dock
            .iter_all_tabs()
            .map(|(_, t)| t)
            .find(|t| {
                t.restored
                    .as_ref()
                    .is_some_and(|r| !r.opening && same(&r.tab))
            })
            .map(|t| t.key);
        let Some(key) = key else {
            return false;
        };
        self.focus_tab(key);
        self.open_restored(key, true);
        self.tab(key).is_some_and(|t| t.restored.is_some())
    }

    /// Opens what the restored tab `key` stands for, connecting first. `asked` is a click;
    /// otherwise the tab opens because its connection is live.
    pub(crate) fn open_restored(&mut self, key: u64, asked: bool) {
        let Some(restored) = self.tab(key).and_then(|t| t.restored.as_deref_mut()) else {
            return;
        };
        if asked {
            restored.failed = false;
        }
        let tab = restored.tab.clone();
        let console = restored.console.clone();
        let Some(conn) = tab.conn().map(str::to_string) else {
            return;
        };
        if self.connection(&conn).is_none() {
            self.notify_as(
                ToastKind::Info,
                "The connection of this tab no longer exists",
            );
            return;
        }
        if !matches!(
            self.engine.session_status(&conn),
            Some(SessionStatus::Connected(_))
        ) {
            if !self.is_live(&conn) {
                self.connect(&conn);
            }
            return;
        }
        let before = self.next_tab;
        self.set_opening(key, true);
        self.open_closed(tab);
        self.set_opening(key, false);
        let opened = self.next_tab;
        if opened == before {
            if self.active_key() == Some(key) {
                // It could not open, and said why.
                if let Some(restored) = self.tab(key).and_then(|t| t.restored.as_deref_mut()) {
                    restored.failed = true;
                }
            } else if let Some(path) = self.dock.find_tab_from(|t| t.key == key) {
                // The same object is already open in a tab, now in front.
                let _ = self.dock.remove_tab(path);
            }
            return;
        }
        // The opened tab takes this one's place.
        if let Some(path) = self.dock.find_tab_from(|t| t.key == opened)
            && let Some(tab) = self.dock.remove_tab(path)
            && let Some(place) = tab_mut(&mut self.dock, key)
        {
            *place = tab;
        }
        self.focus_tab(opened);
        if let Some(line) = console
            && let Some(redis) = self.tab(opened).and_then(|t| t.redis.as_mut())
        {
            redis.console_with(&line);
        }
    }
}

/// Draws a restored tab that is not open yet; a live connection opens it.
pub(crate) fn restored_ui(
    ui: &mut egui::Ui,
    tab: &QueryTab,
    restored: &RestoredTab,
    engine: &sqlr_engine::Engine,
    name: &str,
    commands: &mut Vec<TabCommand>,
) {
    let status = tab.conn.as_deref().and_then(|c| engine.session_status(c));
    let open = |asked| TabCommand::OpenRestored {
        key: tab.key,
        asked,
    };
    let (hint, action) = match status {
        Some(SessionStatus::Connecting) => {
            ui.vertical_centered(|ui| {
                ui.add_space(Spacing::XL);
                ui.spinner();
                ui.label(format!("Connecting to {name}…"));
            });
            return;
        }
        Some(SessionStatus::Connected(_)) if !restored.failed => {
            commands.push(open(false));
            return;
        }
        Some(SessionStatus::Connected(_)) => {
            (format!("It could not be opened on {name}."), "Try again")
        }
        Some(SessionStatus::Failed(e)) => (
            format!("Could not connect to {name}: {}", e.message),
            "Try again",
        ),
        _ => (
            format!("This tab is from your last session. Connect to {name} to open it."),
            "Connect and open",
        ),
    };
    egui::Frame::NONE
        .fill(theme::palette(ui.ctx()).bg_editor)
        .inner_margin(Spacing::M)
        .show(ui, |ui| {
            ui.set_min_size(ui.available_size());
            if sqlr_ui::empty_state(ui, &tab.title, &hint, Some(action)) {
                commands.push(open(true));
            }
        });
}
