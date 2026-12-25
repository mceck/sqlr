//! The macOS menu bar: File, Edit, View, Query and Help in the system menu, next to the
//! application menu.
//!
//! eframe/winit only install the minimal AppKit application menu (About, Services, Hide,
//! Quit), so the app's menus would stay in the toolbar. `muda` replaces that menu; the
//! commands are the same [`AppCommand`]s the in-window menus and ⌘⇧P use, queued from the
//! AppKit callback and drained at the start of the next frame.
//!
//! Only the real binary installs this (`main.rs`): tests and other platforms keep the
//! in-window menus.

use parking_lot::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};

use egui::Context;
use muda::accelerator::{Accelerator, Code, Modifiers};
use muda::{CheckMenuItem, Menu, MenuEvent, MenuId, MenuItem, PredefinedMenuItem, Submenu};
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, Imp, Sel};
use objc2::{AllocAnyThread, MainThreadMarker, sel};
use objc2_app_kit::{
    NSAboutPanelOptionApplicationIcon, NSAboutPanelOptionApplicationName,
    NSAboutPanelOptionApplicationVersion, NSAboutPanelOptionCredits, NSApplication,
    NSApplicationTerminateReply, NSImage, NSRequestUserAttentionType,
};
use objc2_foundation::{NSAttributedString, NSData, NSDictionary, NSString};

use crate::availability::Availability;
use crate::data_tools::DataTool;
use crate::palette::AppCommand;

/// The native menu and the state the app needs to keep in sync with it.
pub struct NativeMenu {
    /// Dropping the root menu removes it from `NSApp`.
    _menu: Menu,
    key_items: Vec<(MenuItem, sqlr_core::ActionId)>,
    keymap_seen: std::cell::RefCell<Option<sqlr_core::Keymap>>,
    explorer: CheckMenuItem,
    value_panel: CheckMenuItem,
    history: CheckMenuItem,
    terminal: CheckMenuItem,
    soft_wrap: CheckMenuItem,
    /// Enter or Exit Full Screen: AppKit names it only in menus that it validates itself.
    full_screen: PredefinedMenuItem,
    in_full_screen: std::cell::Cell<bool>,
    /// Commands sent by the AppKit callback, drained by the app once per frame.
    pending: Arc<Mutex<Vec<AppCommand>>>,
    /// The items a command of which can have nothing to act on.
    gated: Vec<(MenuItem, AppCommand)>,
}

impl NativeMenu {
    /// Builds the menu bar and makes it the application's main menu.
    ///
    /// Must run on the main thread, after AppKit has an `NSApplication`.
    pub fn install(
        ctx: &Context,
        explorer: bool,
        value_panel: bool,
        history: bool,
        terminal: bool,
        soft_wrap: bool,
    ) -> muda::Result<Self> {
        // The application menu. Winit's default menu is replaced, so About, Services,
        // Hide/Hide Others/Show All and Quit must be recreated here. About is custom: the
        // stock panel has no icon or version for a cargo binary, so it opens our own
        // standard AppKit panel with the app's icon and credits.
        let about = MenuItem::new("About sqlr", true, None);
        let settings = MenuItem::new("Settings…", true, Some(cmd(Code::Comma)));
        let quit = MenuItem::new("Quit sqlr", true, Some(cmd(Code::KeyQ)));
        let app = Submenu::with_items(
            "sqlr",
            true,
            &[
                &about,
                &PredefinedMenuItem::separator(),
                &settings,
                &PredefinedMenuItem::separator(),
                &PredefinedMenuItem::services(Some("Services")),
                &PredefinedMenuItem::separator(),
                &PredefinedMenuItem::hide(Some("Hide sqlr")),
                &PredefinedMenuItem::hide_others(Some("Hide Others")),
                &PredefinedMenuItem::show_all(Some("Show All")),
                &PredefinedMenuItem::separator(),
                &quit,
            ],
        )?;

        // File.
        // Items whose accelerator comes from the keymap get none here: `sync_keymap` sets it.
        let item = |label: &str| MenuItem::new(label, true, None);
        let new_tab = MenuItem::new("New query tab", true, Some(cmd(Code::KeyT)));
        let new_tab_on_connection = item("New query tab on the current connection");
        let close_tab = MenuItem::new("Close tab", true, Some(cmd(Code::KeyW)));
        let reopen_tab = item("Reopen closed tab");
        let new_connection = MenuItem::new("New connection…", true, None);
        let profiles = MenuItem::new("Connection profiles…", true, None);
        let import_connections = MenuItem::new("Import connections…", true, None);
        let export_connections = MenuItem::new("Export connections…", true, None);
        let operations = MenuItem::new("Operations", true, None);
        let refresh = item("Refresh");
        let file = Submenu::with_items(
            "File",
            true,
            &[
                &new_tab,
                &new_tab_on_connection,
                &close_tab,
                &reopen_tab,
                &PredefinedMenuItem::separator(),
                &new_connection,
                &profiles,
                &PredefinedMenuItem::separator(),
                &import_connections,
                &export_connections,
            ],
        )?;

        // Edit. These are custom items: AppKit's predefined Cut/Copy/Paste send selectors
        // to the responder chain, which egui does not implement. The commands push egui
        // events instead, so they work in the editor and in dialog text fields alike.
        let undo = MenuItem::new("Undo", true, Some(cmd(Code::KeyZ)));
        let redo = MenuItem::new("Redo", true, Some(cmd_shift(Code::KeyZ)));
        let cut = MenuItem::new("Cut", true, Some(cmd(Code::KeyX)));
        let copy = MenuItem::new("Copy", true, Some(cmd(Code::KeyC)));
        let paste = MenuItem::new("Paste", true, Some(cmd(Code::KeyV)));
        let delete = MenuItem::new("Delete", true, None);
        let select_all = MenuItem::new("Select All", true, Some(cmd(Code::KeyA)));
        let find = item("Find…");
        let replace = item("Find and replace…");
        let comment = item("Toggle line comment");
        let duplicate = item("Copy line down");
        let rename = item("Rename…");
        let delete_rows = item("Delete selected rows");
        let edit = Submenu::with_items(
            "Edit",
            true,
            &[
                &undo,
                &redo,
                &PredefinedMenuItem::separator(),
                &cut,
                &copy,
                &paste,
                &delete,
                &PredefinedMenuItem::separator(),
                &select_all,
                &PredefinedMenuItem::separator(),
                &find,
                &replace,
                &comment,
                &duplicate,
                &PredefinedMenuItem::separator(),
                &rename,
                &delete_rows,
            ],
        )?;

        // View.
        let explorer_item = CheckMenuItem::new("Explorer", true, explorer, None);
        let value_panel_item = CheckMenuItem::new("Value panel", true, value_panel, None);
        let history_item = CheckMenuItem::new("History", true, history, None);
        let terminal_item = CheckMenuItem::new("Terminal", true, terminal, None);
        let soft_wrap_item = CheckMenuItem::new("Soft wrap", true, soft_wrap, None);
        let commands = item("Command palette…");
        let open_object = item("Go to a table or view…");
        let view = Submenu::with_items(
            "View",
            true,
            &[
                &commands,
                &open_object,
                &PredefinedMenuItem::separator(),
                &explorer_item,
                &value_panel_item,
                &history_item,
                &terminal_item,
                &soft_wrap_item,
                &PredefinedMenuItem::separator(),
                &refresh,
                &operations,
            ],
        )?;

        // Query.
        let run = MenuItem::new("Run statement", true, Some(cmd(Code::Enter)));
        let run_script = MenuItem::new("Run script", true, Some(cmd_shift(Code::Enter)));
        let stop = MenuItem::new("Stop", true, None);
        let explain = item("Explain");
        let explain_analyze = item("Explain analyze");
        let commit = item("Commit");
        let rollback = item("Rollback");
        let format = item("Format SQL");
        let save_snippet = MenuItem::new("Save as snippet…", true, None);
        let query = Submenu::with_items(
            "Query",
            true,
            &[
                &run,
                &run_script,
                &PredefinedMenuItem::separator(),
                &stop,
                &PredefinedMenuItem::separator(),
                &explain,
                &explain_analyze,
                &PredefinedMenuItem::separator(),
                &commit,
                &rollback,
                &PredefinedMenuItem::separator(),
                &format,
                &save_snippet,
            ],
        )?;

        // Tools: the data tools that otherwise hide in the explorer's context menus. One
        // that needs another selection says so when chosen.
        let data_tools = DataTool::ALL.map(|tool| (MenuItem::new(tool.label(), true, None), tool));
        let transfer = MenuItem::new("Transfer data…", true, None);
        let compare = MenuItem::new("Compare schemas…", true, None);
        let export_result = MenuItem::new("Export result…", true, None);
        let drivers = MenuItem::new("Driver Manager…", true, None);
        let tools = Submenu::with_items(
            "Tools",
            true,
            &[
                &transfer,
                &compare,
                &export_result,
                &PredefinedMenuItem::separator(),
                &data_tools[0].0,
                &data_tools[1].0,
                &data_tools[2].0,
                &data_tools[3].0,
                &data_tools[4].0,
                &PredefinedMenuItem::separator(),
                &drivers,
            ],
        )?;

        // Window: AppKit runs these on the key window, and lists the open ones below them.
        let full_screen = PredefinedMenuItem::fullscreen(Some("Enter Full Screen"));
        let window = Submenu::with_items(
            "Window",
            true,
            &[
                &PredefinedMenuItem::minimize(Some("Minimize")),
                &PredefinedMenuItem::maximize(Some("Zoom")),
                &full_screen,
                &PredefinedMenuItem::separator(),
                &PredefinedMenuItem::bring_all_to_front(Some("Bring All to Front")),
            ],
        )?;

        // Help.
        let shortcuts = MenuItem::new("Keyboard Shortcuts", true, None);
        let check_updates = MenuItem::new("Check for Updates…", true, None);
        let diagnostics = MenuItem::new("Diagnostics…", true, None);
        let report = MenuItem::new("Report a Problem…", true, None);
        let help_about = MenuItem::new("About sqlr", true, None);
        let help = Submenu::with_items(
            "Help",
            true,
            &[
                &shortcuts,
                &PredefinedMenuItem::separator(),
                &check_updates,
                &diagnostics,
                &report,
                &PredefinedMenuItem::separator(),
                &help_about,
            ],
        )?;

        let menu = Menu::with_items(&[&app, &file, &edit, &view, &query, &tools, &window, &help])?;

        // The AppKit callback only knows the item id, so the ids are mapped to commands
        // once, here.
        use sqlr_core::ActionId as A;
        let mut actions: Vec<(MenuId, AppCommand)> = vec![
            (
                new_tab_on_connection.id().clone(),
                AppCommand::NewTabOnConnection,
            ),
            (find.id().clone(), AppCommand::Key(A::Find)),
            (replace.id().clone(), AppCommand::Key(A::Replace)),
            (comment.id().clone(), AppCommand::Key(A::ToggleComment)),
            (duplicate.id().clone(), AppCommand::Key(A::DuplicateLine)),
            (rename.id().clone(), AppCommand::Key(A::RenameSelection)),
            (delete_rows.id().clone(), AppCommand::Key(A::DeleteRows)),
            (commands.id().clone(), AppCommand::Commands),
            (open_object.id().clone(), AppCommand::OpenObject),
            (transfer.id().clone(), AppCommand::TransferData),
            (compare.id().clone(), AppCommand::CompareSchemas),
            (export_result.id().clone(), AppCommand::ExportResult),
            (drivers.id().clone(), AppCommand::DriverManager),
            (explain.id().clone(), AppCommand::Explain),
            (explain_analyze.id().clone(), AppCommand::ExplainAnalyze),
            (commit.id().clone(), AppCommand::Commit),
            (rollback.id().clone(), AppCommand::Rollback),
            (format.id().clone(), AppCommand::Key(A::FormatSql)),
            (about.id().clone(), AppCommand::About),
            (settings.id().clone(), AppCommand::Settings),
            (quit.id().clone(), AppCommand::Quit),
            (new_tab.id().clone(), AppCommand::NewTab),
            (close_tab.id().clone(), AppCommand::CloseTab),
            (reopen_tab.id().clone(), AppCommand::ReopenClosedTab),
            (refresh.id().clone(), AppCommand::Refresh),
            (new_connection.id().clone(), AppCommand::NewConnection),
            (profiles.id().clone(), AppCommand::Profiles),
            (
                import_connections.id().clone(),
                AppCommand::ImportConnections,
            ),
            (
                export_connections.id().clone(),
                AppCommand::ExportConnections,
            ),
            (operations.id().clone(), AppCommand::ShowOperations),
            (undo.id().clone(), AppCommand::Undo),
            (redo.id().clone(), AppCommand::Redo),
            (cut.id().clone(), AppCommand::Cut),
            (copy.id().clone(), AppCommand::Copy),
            (paste.id().clone(), AppCommand::Paste),
            (delete.id().clone(), AppCommand::Delete),
            (select_all.id().clone(), AppCommand::SelectAll),
            (run.id().clone(), AppCommand::Run),
            (run_script.id().clone(), AppCommand::RunScript),
            (stop.id().clone(), AppCommand::Stop),
            (save_snippet.id().clone(), AppCommand::SaveSnippet),
            (shortcuts.id().clone(), AppCommand::Shortcuts),
            (check_updates.id().clone(), AppCommand::CheckUpdates),
            (diagnostics.id().clone(), AppCommand::Diagnostics),
            (report.id().clone(), AppCommand::ReportProblem),
            (help_about.id().clone(), AppCommand::About),
            (explorer_item.id().clone(), AppCommand::ToggleExplorer),
            (value_panel_item.id().clone(), AppCommand::ToggleValuePanel),
            (history_item.id().clone(), AppCommand::ToggleHistory),
            (terminal_item.id().clone(), AppCommand::ToggleTerminal),
            (soft_wrap_item.id().clone(), AppCommand::ToggleSoftWrap),
        ];
        actions.extend(
            data_tools
                .iter()
                .map(|(item, tool)| (item.id().clone(), AppCommand::DataTool(*tool))),
        );

        let pending: Arc<Mutex<Vec<AppCommand>>> = Arc::new(Mutex::new(Vec::new()));
        let queue = Arc::clone(&pending);
        let ctx = ctx.clone();
        let key_items = vec![
            (new_tab_on_connection, A::NewTabOnConnection),
            (find, A::Find),
            (replace, A::Replace),
            (comment, A::ToggleComment),
            (duplicate, A::DuplicateLine),
            (rename, A::RenameSelection),
            (delete_rows, A::DeleteRows),
            (commands, A::Commands),
            (open_object, A::OpenObject),
            (explain, A::Explain),
            (explain_analyze, A::ExplainAnalyze),
            (commit, A::Commit),
            (rollback, A::Rollback),
            (format, A::FormatSql),
            // Not Stop: its Esc would be taken from every popup and dialog.
            (save_snippet, A::SaveSnippet),
            (settings, A::Settings),
            (new_tab, A::NewTab),
            (close_tab, A::CloseTab),
            (reopen_tab, A::ReopenClosedTab),
            (refresh, A::Refresh),
            (operations, A::ShowOperations),
            (run, A::RunStatement),
            (run_script, A::RunScript),
            (undo, A::Undo),
            (redo, A::Redo),
            (select_all, A::SelectAll),
            (cut, A::Cut),
            (copy, A::Copy),
            (paste, A::Paste),
        ];
        let mut gated: Vec<_> = key_items
            .iter()
            .map(|(item, _)| item)
            .chain([
                &stop,
                &transfer,
                &compare,
                &export_result,
                &export_connections,
            ])
            .filter_map(|item| {
                let (_, command) = actions.iter().find(|(id, _)| id == item.id())?;
                Some((item.clone(), command.clone()))
            })
            .collect();
        // Only the commands that can have nothing to act on are looked at every frame.
        let nothing = Availability::default();
        gated.retain(|(_, command)| nothing.blocked(command).is_some());
        MenuEvent::set_event_handler(Some(move |event: MenuEvent| {
            if let Some((_, command)) = actions.iter().find(|(id, _)| id == event.id()) {
                queue.lock().push(command.clone());
                // The event loop is idle between frames; wake it for the next pass.
                ctx.request_repaint();
            }
        }));

        menu.init_for_nsapp();
        window.set_as_windows_menu_for_nsapp();
        // AppKit names the first menu after the process (`sqlr-app` for a cargo binary).
        // The app is called sqlr everywhere else, so keep the menu bar consistent.
        app.set_text("sqlr");

        // AppKit does not use winit's window icon: set the application icon explicitly so
        // the Dock and the About panel show sqlr's icon.
        if let Some(icon) = load_icon()
            && let Some(mtm) = MainThreadMarker::new()
        {
            let app = NSApplication::sharedApplication(mtm);
            // SAFETY: `icon` is a valid NSImage, and this runs on the main thread.
            unsafe { app.setApplicationIconImage(Some(&icon)) };
        }

        Ok(Self {
            _menu: menu,
            key_items,
            keymap_seen: Default::default(),
            explorer: explorer_item,
            value_panel: value_panel_item,
            history: history_item,
            terminal: terminal_item,
            soft_wrap: soft_wrap_item,
            full_screen,
            in_full_screen: Default::default(),
            pending,
            gated,
        })
    }

    /// Turns off the items that have nothing to act on.
    pub(crate) fn sync_enabled(&self, now: &Availability) {
        for (item, command) in &self.gated {
            let enabled = now.blocked(command).is_none();
            if item.is_enabled() != enabled {
                item.set_enabled(enabled);
            }
        }
    }

    /// Has macOS ask sqlr before it ends it: the Dock's Quit, a logout and a shutdown do not
    /// close the window, so the questions of a quit would be skipped.
    ///
    /// winit's application delegate lets everything end the app and cannot be replaced, so
    /// the method it lacks is added to its class.
    pub(crate) fn ask_before_terminating(&self, ctx: &Context) {
        let hook = QuitHook {
            pending: Arc::clone(&self.pending),
            ctx: ctx.clone(),
            asks: AtomicBool::new(false),
        };
        let Some(mtm) = MainThreadMarker::new() else {
            return;
        };
        if QUIT_HOOK.set(hook).is_err() {
            return;
        }
        let app = NSApplication::sharedApplication(mtm);
        let Some(delegate) = app.delegate() else {
            tracing::warn!("no application delegate: a quit from the Dock will not ask");
            return;
        };
        let object: &AnyObject = (*delegate).as_ref();
        let class: *const objc2::runtime::AnyClass = object.class();
        type ShouldTerminate =
            extern "C-unwind" fn(&AnyObject, Sel, &AnyObject) -> NSApplicationTerminateReply;
        // SAFETY: the function has the signature AppKit calls this method with, which the
        // type string spells: an `NSUInteger` from the receiver, the selector and an object.
        // Adding a method to a registered class is allowed; one already there is kept.
        let added = unsafe {
            objc2::ffi::class_addMethod(
                class.cast_mut(),
                sel!(applicationShouldTerminate:),
                std::mem::transmute::<ShouldTerminate, Imp>(should_terminate),
                c"Q@:@".as_ptr(),
            )
        };
        if !added.as_bool() {
            tracing::warn!("a quit from the Dock will not ask");
        }
        // AppKit may remember which methods its delegate has: set it again.
        app.setDelegate(Some(&delegate));
    }

    /// Whether the menu produced commands that wait for a frame.
    pub(crate) fn has_commands(&self) -> bool {
        !self.pending.lock().is_empty()
    }

    /// Takes Quit out of the waiting commands: whether it was there.
    pub(crate) fn take_quit(&self) -> bool {
        let mut pending = self.pending.lock();
        let before = pending.len();
        pending.retain(|command| !matches!(command, AppCommand::Quit));
        pending.len() != before
    }

    /// The commands the menu produced since the last frame.
    pub fn drain(&self) -> Vec<AppCommand> {
        std::mem::take(&mut *self.pending.lock())
    }

    pub fn sync_keymap(&self, map: &sqlr_core::Keymap) {
        if self.keymap_seen.borrow().as_ref() == Some(map) {
            return;
        }
        for (item, action) in &self.key_items {
            if let Err(e) = item.set_accelerator(accelerator(map, *action)) {
                tracing::warn!("could not update shortcut: {e}");
            }
        }
        use sqlr_core::ActionId as A;
        for (item, action) in [
            (&self.explorer, A::ToggleExplorer),
            (&self.value_panel, A::ToggleValuePanel),
            (&self.history, A::ToggleHistory),
            (&self.terminal, A::ToggleTerminal),
            (&self.soft_wrap, A::ToggleSoftWrap),
        ] {
            if let Err(e) = item.set_accelerator(accelerator(map, action)) {
                tracing::warn!("could not update shortcut: {e}");
            }
        }
        *self.keymap_seen.borrow_mut() = Some(map.clone());
    }

    /// Names the full screen item after what it does now.
    pub(crate) fn sync_full_screen(&self, on: bool) {
        if self.in_full_screen.replace(on) != on {
            self.full_screen.set_text(if on {
                "Exit Full Screen"
            } else {
                "Enter Full Screen"
            });
        }
    }

    /// Mirrors the app's panel state in the View menu's check marks.
    pub fn sync(
        &self,
        explorer: bool,
        value_panel: bool,
        history: bool,
        terminal: bool,
        soft_wrap: bool,
    ) {
        if self.explorer.is_checked() != explorer {
            self.explorer.set_checked(explorer);
        }
        if self.value_panel.is_checked() != value_panel {
            self.value_panel.set_checked(value_panel);
        }
        if self.terminal.is_checked() != terminal {
            self.terminal.set_checked(terminal);
        }
        if self.soft_wrap.is_checked() != soft_wrap {
            self.soft_wrap.set_checked(soft_wrap);
        }
        if self.history.is_checked() != history {
            self.history.set_checked(history);
        }
    }
}

/// The keys of `action` as AppKit takes them; `None` when it has none, or one that a menu
/// cannot show.
fn accelerator(map: &sqlr_core::Keymap, action: sqlr_core::ActionId) -> Option<Accelerator> {
    let chord = map.chord_for(action)?;
    let name = match chord.key.as_str() {
        // The names of egui and of the menu library differ for these.
        "Backtick" => "Backquote".to_string(),
        "OpenBracket" => "BracketLeft".to_string(),
        "CloseBracket" => "BracketRight".to_string(),
        "Equals" => "Equal".to_string(),
        key if key.len() == 1 && key.as_bytes()[0].is_ascii_alphabetic() => format!("Key{key}"),
        key if key.len() == 1 && key.as_bytes()[0].is_ascii_digit() => format!("Digit{key}"),
        key => key.to_string(),
    };
    let code = name.parse::<Code>().ok()?;
    let mut mods = Modifiers::empty();
    mods.set(Modifiers::META, chord.mods.cmd);
    mods.set(Modifiers::CONTROL, chord.mods.ctrl);
    mods.set(Modifiers::ALT, chord.mods.alt);
    mods.set(Modifiers::SHIFT, chord.mods.shift);
    Some(Accelerator::new(mods, code))
}

/// ⌘<key> on macOS.
fn cmd(code: Code) -> Accelerator {
    Accelerator::new(Modifiers::META, code)
}

/// ⇧⌘<key> on macOS.
fn cmd_shift(code: Code) -> Accelerator {
    Accelerator::new(Modifiers::META | Modifiers::SHIFT, code)
}

/// What the application delegate needs to answer a request to end the app.
struct QuitHook {
    pending: Arc<Mutex<Vec<AppCommand>>>,
    ctx: Context,
    /// Whether a quit now has something to ask.
    asks: AtomicBool,
}

static QUIT_HOOK: OnceLock<QuitHook> = OnceLock::new();

/// Tells the application delegate whether a quit now has something to ask.
pub(crate) fn set_quit_asks(asks: bool) {
    if let Some(hook) = QUIT_HOOK.get() {
        hook.asks.store(asks, Ordering::Relaxed);
    }
}

/// `applicationShouldTerminate:`. With nothing to ask the app ends at once, so that it never
/// holds up a logout; otherwise the quit becomes the menu's, which asks.
extern "C-unwind" fn should_terminate(
    _delegate: &AnyObject,
    _selector: Sel,
    _app: &AnyObject,
) -> NSApplicationTerminateReply {
    match QUIT_HOOK.get() {
        Some(hook) if hook.asks.load(Ordering::Relaxed) => {
            hook.pending.lock().push(AppCommand::Quit);
            bring_to_front();
            hook.ctx.request_repaint();
            NSApplicationTerminateReply::TerminateCancel
        }
        _ => NSApplicationTerminateReply::TerminateNow,
    }
}

/// Whether sqlr is the active app and its main window is the key window (not a panel
/// such as a file dialog).
pub fn main_window_is_key() -> bool {
    let Some(mtm) = MainThreadMarker::new() else {
        return false;
    };
    let app = NSApplication::sharedApplication(mtm);
    app.isActive()
        && app
            .keyWindow()
            .zip(app.mainWindow())
            .is_some_and(|(key, main)| Retained::as_ptr(&key) == Retained::as_ptr(&main))
}

/// Bounces the Dock icon until sqlr is active; the id cancels it. Does nothing while active.
pub fn request_attention() -> Option<isize> {
    let app = NSApplication::sharedApplication(MainThreadMarker::new()?);
    Some(app.requestUserAttention(NSRequestUserAttentionType::CriticalRequest))
}

/// Stops the bounce of [`request_attention`].
pub fn cancel_attention(request: Option<isize>) {
    if let (Some(request), Some(mtm)) = (request, MainThreadMarker::new()) {
        NSApplication::sharedApplication(mtm).cancelUserAttentionRequest(request);
    }
}

/// Puts the main window above the other apps' windows, showing sqlr again when it was hidden
/// with ⌘H, and makes sqlr the active app when macOS lets it.
pub fn bring_to_front() {
    let Some(mtm) = MainThreadMarker::new() else {
        return;
    };
    let app = NSApplication::sharedApplication(mtm);
    app.unhide(None);
    #[allow(
        deprecated,
        reason = "its replacement, `activate`, only works when the active app yields to sqlr"
    )]
    app.activateIgnoringOtherApps(true);
    // macOS refuses the activation while the person uses another app, and an inactive app has
    // no main window to ask for.
    if let Some(window) = app.windows().iter().find(|w| w.canBecomeMainWindow()) {
        if window.isMiniaturized() {
            window.deminiaturize(None);
        }
        window.orderFrontRegardless();
    }
}

/// Centres the window's traffic lights in a custom title bar `height` points tall, as VS Code
/// does. The window content runs behind the title bar, so the toolbar is the title bar and the
/// buttons must sit on its middle line. AppKit resets the layout on resize and full screen, so
/// the caller repeats this every frame; it writes only when something moved.
pub fn center_traffic_lights(height: f32) {
    use objc2_app_kit::NSWindowButton;
    let Some(mtm) = MainThreadMarker::new() else {
        return;
    };
    let app = NSApplication::sharedApplication(mtm);
    let Some(window) = app.mainWindow().or_else(|| app.keyWindow()) else {
        return;
    };
    let height = f64::from(height);
    let Some(close) = window.standardWindowButton(NSWindowButton::CloseButton) else {
        return;
    };
    // SAFETY: on the main thread, reading a live view's superview.
    let Some(bar) = (unsafe { close.superview() }) else {
        return;
    };
    // SAFETY: as above.
    let Some(container) = (unsafe { bar.superview() }) else {
        return;
    };
    // Full screen hides the title bar: nothing to place.
    if window
        .styleMask()
        .contains(objc2_app_kit::NSWindowStyleMask::FullScreen)
    {
        return;
    }
    let window_height = window.frame().size.height;
    let mut frame = container.frame();
    let top = window_height - height;
    if (frame.size.height - height).abs() > 0.5 || (frame.origin.y - top).abs() > 0.5 {
        frame.size.height = height;
        frame.origin.y = top;
        container.setFrame(frame);
        let mut inner = bar.frame();
        inner.size.height = height;
        bar.setFrame(inner);
    }
    for kind in [
        NSWindowButton::CloseButton,
        NSWindowButton::MiniaturizeButton,
        NSWindowButton::ZoomButton,
    ] {
        if let Some(button) = window.standardWindowButton(kind) {
            let mut f = button.frame();
            let y = ((height - f.size.height) / 2.0).round();
            if (f.origin.y - y).abs() > 0.5 {
                f.origin.y = y;
                button.setFrame(f);
            }
        }
    }
}

/// Shows the standard AppKit About panel with sqlr's icon, version and credits.
pub fn show_about() {
    let Some(mtm) = MainThreadMarker::new() else {
        return;
    };
    let app = NSApplication::sharedApplication(mtm);

    let name = NSString::from_str("sqlr");
    let version = NSString::from_str(env!("CARGO_PKG_VERSION"));
    let credits = NSString::from_str(
        "A lightweight, fast, universal database client.\n\
         Native Rust + egui · MIT License",
    );
    let credits = NSAttributedString::initWithString(NSAttributedString::alloc(), &credits);
    let Some(icon) = load_icon() else {
        return;
    };

    let objects: [Retained<AnyObject>; 4] = [
        name.into_super().into_super(),
        version.into_super().into_super(),
        credits.into_super().into_super(),
        icon.into_super().into_super(),
    ];
    // SAFETY: These are the documented `NSAboutPanelOptionKey`s, and each value has the
    // type AppKit expects for it.
    let keys = unsafe {
        [
            NSAboutPanelOptionApplicationName,
            NSAboutPanelOptionApplicationVersion,
            NSAboutPanelOptionCredits,
            NSAboutPanelOptionApplicationIcon,
        ]
    };
    let object_refs: [&AnyObject; 4] = [&objects[0], &objects[1], &objects[2], &objects[3]];
    let options = NSDictionary::from_slices(&keys, &object_refs);

    // SAFETY: The dictionary is keyed by `NSAboutPanelOptionKey`s with matching values.
    unsafe { app.orderFrontStandardAboutPanelWithOptions(&options) };
}

fn load_icon() -> Option<Retained<NSImage>> {
    let bytes = crate::icon::native_icon_png()?;
    let data = NSData::with_bytes(&bytes);
    NSImage::initWithData(NSImage::alloc(), &data)
}

#[cfg(test)]
mod tests {
    use super::*;
    use sqlr_core::{ActionId as A, Keymap};

    #[test]
    fn a_menu_shows_the_keys_of_the_keymap() {
        let map = Keymap::preset("sqlr").unwrap();
        let keys = |action| accelerator(&map, action);
        assert_eq!(keys(A::ToggleExplorer), Some(cmd(Code::KeyB)));
        assert_eq!(
            keys(A::ToggleTerminal),
            Some(Accelerator::new(Modifiers::CONTROL, Code::Backquote))
        );
        assert_eq!(keys(A::GoToTab1), Some(cmd(Code::Digit1)));
        assert_eq!(keys(A::OutdentLine), Some(cmd(Code::BracketLeft)));
        assert_eq!(keys(A::ToggleHistory), None);
    }
}
