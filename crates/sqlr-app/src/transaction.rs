//! Transaction controls (§7.9): the toolbar's commit mode, read-only, Commit, Rollback and
//! savepoint controls, the status bar's transaction line, and the prompts that end open
//! transactions before a tab closes, a connection disconnects, the app quits, auto-commit
//! is switched on, or an idle transaction times out.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use egui::ComboBox;
use sqlr_core::CommitMode;
use sqlr_engine::{SessionKey, Slot, TxPhase, TxState};
use sqlr_ui::theme::{self, icons};
use sqlr_ui::{ToastKind, format_when};

use crate::app::{SqlrApp, tab_mut};
use crate::availability::NO_TRANSACTION;

/// How often the UI wakes while a transaction is open, to notice an idle timeout.
const IDLE_CHECK: Duration = Duration::from_secs(15);

/// How long a disconnect waits for its transactions to end before forcing it through; a
/// dropped connection or a VPN change can leave a commit or rollback waiting forever.
const FORCE_DISCONNECT: Duration = Duration::from_secs(5);

/// What happens once the listed transactions are committed or rolled back.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum EndTarget {
    CloseTab(u64),
    Disconnect(String),
    /// Disconnect and connect again, reloading the connection.
    Reconnect(String),
    /// Delete the connection.
    Delete(String),
    Quit,
    /// Switch the session to auto-commit.
    AutoCommit(SessionKey),
    /// An idle transaction: nothing else happens.
    Idle(SessionKey),
    /// Point a tab at another connection.
    SwitchConnection {
        tab: u64,
        conn: Option<String>,
    },
}

/// A prompt to commit or roll back open transactions, and then do `target`.
pub(crate) struct PendingEnd {
    target: EndTarget,
    sessions: Vec<SessionKey>,
    /// `Some(commit)` once the user chose; the target runs when every session is idle.
    chosen: Option<bool>,
    /// A disconnect or reconnect runs anyway at this time, even if a transaction is still
    /// waiting on an unreachable server.
    force_at: Option<Instant>,
}

impl EndTarget {
    /// Why the transaction has to end now.
    fn reason(&self) -> &'static str {
        match self {
            Self::CloseTab(_) => "Closing the tab ends it",
            Self::Disconnect(_) => "Disconnecting ends it",
            Self::Reconnect(_) => "The connection has to reconnect, which ends it",
            Self::Delete(_) => "Deleting the connection ends it",
            Self::Quit => "Quitting ends it",
            Self::SwitchConnection { .. } => "Moving the tab to another connection ends it",
            Self::AutoCommit(_) => "Commit or roll back to go on",
            Self::Idle(_) => "It keeps its locks on the server until it ends",
        }
    }

    /// Whether the target forces through when its transactions do not end in time.
    fn force_on_timeout(&self) -> bool {
        matches!(
            self,
            Self::Disconnect(_) | Self::Reconnect(_) | Self::Delete(_)
        )
    }
}

/// The status bar's transaction line.
#[derive(Clone, Debug, PartialEq)]
pub struct TxLine {
    pub text: String,
    pub failed: bool,
}

impl TxLine {
    pub fn of(tx: &TxState) -> Option<Self> {
        match tx.phase {
            TxPhase::Idle => None,
            TxPhase::Failed => Some(Self {
                text: "Transaction failed — only Rollback is possible".into(),
                failed: true,
            }),
            TxPhase::Open => {
                let n = tx.statements;
                let noun = if n == 1 { "statement" } else { "statements" };
                let since = tx
                    .since_ms
                    .map(|ms| format!(" · since {}", hh_mm(ms)))
                    .unwrap_or_default();
                Some(Self {
                    text: format!("Transaction: {n} {noun}{since}"),
                    failed: false,
                })
            }
        }
    }
}

/// The next free savepoint name: `sp1`, `sp2`, …, skipping the names in use.
fn next_savepoint_name(savepoints: &[String]) -> String {
    (1..)
        .map(|n| format!("sp{n}"))
        .find(|name| !savepoints.contains(name))
        .unwrap_or_default()
}

/// Local `HH:MM` of a Unix-milliseconds time.
fn hh_mm(ms: i64) -> String {
    let when = format_when(ms);
    when.get(11..16).unwrap_or(&when).to_string()
}

/// The words for a commit mode, in the toolbar's commit-mode menu.
pub(crate) fn commit_mode_status(mode: CommitMode) -> &'static str {
    match mode {
        CommitMode::Auto => "Auto-commit",
        CommitMode::Manual => "Manual commit",
        CommitMode::Smart => "Smart commit",
    }
}

/// One line on what a commit mode does, for its menu and tooltip.
pub(crate) fn mode_help(mode: CommitMode) -> &'static str {
    match mode {
        CommitMode::Auto => "Every statement is committed as soon as it runs",
        CommitMode::Manual => "Changes wait in a transaction until you commit or roll back",
        CommitMode::Smart => {
            "Reads run in auto-commit; the first change opens a transaction to commit"
        }
    }
}

impl SqlrApp {
    /// The active tab's session and its transaction state, when the tab has a connection.
    /// A Redis tab never opens a session of its own: its scans, edits and console lines run
    /// on the connection's explorer session, so that is the one its controls act on.
    pub(crate) fn active_session(&mut self) -> Option<(SessionKey, Option<TxState>)> {
        let key = self.active_key()?;
        let tab = tab_mut(&mut self.dock, key)?;
        let conn = tab.conn.clone()?;
        let session = if tab.redis.is_some() {
            SessionKey::meta(&conn)
        } else {
            self.engine.session(&conn, Some(key))
        };
        let tx = self.engine.transaction(&session);
        Some((session, tx))
    }

    /// Profile colors of the saved connections that have one, by connection id.
    pub(crate) fn profile_tints(&self) -> HashMap<String, [u8; 3]> {
        self.connections
            .iter()
            .filter_map(|c| Some((c.id.clone(), self.profile_for(c).color?)))
            .collect()
    }

    /// Commit mode, read-only, Commit, Rollback, Savepoint and "Rollback to ▾"; only
    /// read-only for drivers without transactions. `folded` when drawn inside the
    /// toolbar's overflow popup: the commit mode is then a row of segments, since a combo's
    /// own popup would close the overflow one.
    pub(crate) fn transaction_controls(&mut self, ui: &mut egui::Ui, folded: bool) {
        let session = self.active_session();
        let (key, tx) = match &session {
            Some((key, tx)) => (Some(key.clone()), tx.clone()),
            None => (None, None),
        };
        // Before the session opens, the controls show the profile's settings.
        let profile = key
            .as_ref()
            .and_then(|k| self.connection(&k.conn))
            .map(|c| self.profile_for(c));
        // Without a session (or a known driver) the controls stay, disabled.
        let transactions = key
            .as_ref()
            .and_then(|key| self.connection(&key.conn))
            .and_then(|cfg| self.engine.manifest(&cfg.driver))
            .is_none_or(|manifest| manifest.capabilities.transactions);
        let mode = tx
            .as_ref()
            .map(|t| t.mode)
            .or(profile.as_ref().map(|p| p.commit_mode))
            .unwrap_or_default();
        let read_only = tx
            .as_ref()
            .map(|t| t.read_only)
            .or(profile.as_ref().map(|p| p.read_only))
            .unwrap_or(false);
        let phase = tx.as_ref().map_or(TxPhase::Idle, |t| t.phase.clone());
        let connected = tx.is_some();
        let mut picked = None;
        let palette = theme::palette(ui.ctx());
        if transactions {
            ui.add_enabled_ui(connected, |ui| {
                if folded {
                    for m in [CommitMode::Auto, CommitMode::Manual, CommitMode::Smart] {
                        if theme::segment(ui, m == mode, commit_mode_status(m))
                            .on_hover_text(mode_help(m))
                            .clicked()
                        {
                            picked = Some(m);
                        }
                    }
                    return;
                }
                ComboBox::from_id_salt("commit_mode")
                    .selected_text(commit_mode_status(mode))
                    .width(116.0)
                    .show_ui(ui, |ui| {
                        ui.set_min_width(280.0);
                        for m in [CommitMode::Auto, CommitMode::Manual, CommitMode::Smart] {
                            if theme::described_choice(
                                ui,
                                m == mode,
                                commit_mode_status(m),
                                mode_help(m),
                            )
                            .clicked()
                            {
                                picked = Some(m);
                            }
                        }
                    })
                    .response
                    .on_hover_text(format!("Commit mode: {}", mode_help(mode)))
                    .on_disabled_hover_text("Connect to change the commit mode");
            });
        }
        let toggled = icons::toolbar_button(
            ui,
            connected,
            icons::READ_ONLY,
            None,
            read_only,
            "Read-only",
        );
        let toggled = theme::tooltip(
            toggled,
            "Read-only session",
            None,
            Some(if connected {
                "Refuse statements that modify data"
            } else {
                "Connect to change it"
            }),
        )
        .clicked();
        if !transactions {
            if let (Some(key), true) = (&key, toggled) {
                self.request_read_only(key, !read_only);
            }
            return;
        }
        let open = phase != TxPhase::Idle;
        // A button that is off says why.
        let or_why =
            |ok: bool, help: &'static str, why: &'static str| Some(if ok { help } else { why });
        let commit = icons::toolbar_button(
            ui,
            open,
            icons::COMMIT,
            Some(palette.success),
            false,
            "Commit",
        );
        let commit = theme::tooltip_for(
            commit,
            "Commit",
            sqlr_core::ActionId::Commit,
            or_why(
                open,
                "Make the open transaction's changes permanent",
                NO_TRANSACTION,
            ),
        )
        .clicked();
        let rollback = icons::toolbar_button(ui, open, icons::ROLLBACK, None, false, "Rollback");
        let rollback = theme::tooltip_for(
            rollback,
            "Rollback",
            sqlr_core::ActionId::Rollback,
            or_why(
                open,
                "Discard the open transaction's changes",
                NO_TRANSACTION,
            ),
        )
        .clicked();
        let savepoints = tx
            .as_ref()
            .map(|t| t.savepoints.clone())
            .unwrap_or_default();
        let has_savepoints = key
            .as_ref()
            .and_then(|key| self.dialects.get(&key.conn))
            .is_none_or(|dialect| dialect.has_savepoints());
        let mut savepoint = false;
        let mut rollback_to = None;
        if has_savepoints {
            let can_savepoint = phase == TxPhase::Open && mode != CommitMode::Auto;
            let button = icons::toolbar_button(
                ui,
                can_savepoint,
                icons::SAVEPOINT,
                None,
                false,
                "Savepoint",
            );
            savepoint = theme::tooltip(
                button,
                "Savepoint",
                None,
                or_why(
                    can_savepoint,
                    "Mark a point in the transaction to roll back to",
                    if open {
                        "The transaction cannot take a savepoint now"
                    } else {
                        NO_TRANSACTION
                    },
                ),
            )
            .clicked();
            let can_rollback_to = open && !savepoints.is_empty();
            // A flat toolbar button like its neighbours; its popup lists the savepoints.
            let menu = icons::toolbar_button(
                ui,
                can_rollback_to,
                icons::ROLLBACK_TO,
                None,
                false,
                "Rollback to savepoint",
            );
            egui::Popup::menu(&menu)
                .style(theme::menu_style(ui.ctx()))
                .show(|ui| {
                    for name in &savepoints {
                        if theme::menu::item(ui, icons::ROLLBACK_TO, name, None).clicked() {
                            rollback_to = Some(name.clone());
                            ui.close();
                        }
                    }
                });
            theme::tooltip(
                menu,
                "Roll back to a savepoint",
                None,
                or_why(
                    can_rollback_to,
                    "Undo the changes made after a savepoint, keeping the transaction open",
                    if open {
                        "The transaction has no savepoint"
                    } else {
                        NO_TRANSACTION
                    },
                ),
            );
        }
        let Some(key) = key else {
            return;
        };
        if let Some(m) = picked {
            if m == CommitMode::Auto && open {
                self.ask_end(EndTarget::AutoCommit(key.clone()), vec![key.clone()]);
            } else {
                self.engine.set_commit_mode(&key, m);
            }
        }
        if toggled {
            self.request_read_only(&key, !read_only);
        }
        if commit {
            self.engine.commit(&key);
        }
        if rollback {
            self.engine.rollback(&key);
        }
        if savepoint {
            self.engine
                .savepoint(&key, next_savepoint_name(&savepoints));
        }
        if let Some(name) = rollback_to {
            self.engine.rollback_to(&key, name);
        }
    }

    /// Commits (or rolls back) the active tab's transaction.
    pub(crate) fn commit_active(&mut self, commit: bool) {
        if let Some((key, _)) = self.active_session() {
            if commit {
                self.engine.commit(&key);
            } else {
                self.engine.rollback(&key);
            }
        }
    }

    /// The active tab's transaction line for the status bar.
    pub(crate) fn tx_line(&mut self) -> Option<TxLine> {
        let (_, tx) = self.active_session()?;
        TxLine::of(&tx?)
    }

    /// Asks to commit or roll back `sessions` before `target`; without open transactions
    /// `target` happens at once.
    pub(crate) fn ask_end(&mut self, target: EndTarget, sessions: Vec<SessionKey>) {
        // One end prompt at a time. A second request while one is being resolved (a chord,
        // the connection chip, a menu, a window close) must not replace the action the
        // user chose, nor be lost: it is asked once the pending one is resolved.
        if let Some(pending) = &self.ending {
            let repeated = pending.target == target
                || self.queued_ends.iter().any(|(queued, _)| *queued == target);
            if !repeated {
                self.queued_ends.push_back((target, sessions));
            }
            return;
        }
        let mut all = Vec::new();
        let mut decide = false;
        for key in sessions {
            let Some(tx) = self.engine.transaction(&key) else {
                continue;
            };
            if tx.phase == TxPhase::Idle {
                continue;
            }
            decide |= tx.needs_decision();
            all.push(key);
        }
        if all.is_empty() {
            self.finish_end(target);
            return;
        }
        if !decide {
            // Failed and clean transactions end with a rollback and no question. Beside
            // one to decide they wait for the answer: Cancel leaves what runs in them.
            for key in &all {
                self.engine.rollback(key);
            }
        }
        let force_at =
            (!decide && target.force_on_timeout()).then(|| Instant::now() + FORCE_DISCONNECT);
        self.ending = Some(PendingEnd {
            target,
            sessions: all,
            chosen: (!decide).then_some(false),
            force_at,
        });
    }

    /// The open transactions of `conn`'s sessions.
    pub(crate) fn open_sessions_of(&self, conn: &str) -> Vec<SessionKey> {
        self.engine
            .open_transactions()
            .into_iter()
            .map(|(k, _)| k)
            .filter(|k| k.conn == conn)
            .collect()
    }

    /// A tab's close: asks first when its own session has an open transaction.
    pub(crate) fn request_close_tab(&mut self, key: u64) {
        if self.ask_discard_on_close(key) {
            return;
        }
        self.close_without_discard(key);
    }

    /// A tab's close once its pending edits are dropped: asks first when its own session
    /// has an open transaction.
    pub(crate) fn close_without_discard(&mut self, key: u64) {
        // A Redis tab opens no session of its own.
        let Some(conn) = tab_mut(&mut self.dock, key)
            .filter(|t| t.redis.is_none())
            .and_then(|t| t.conn.clone())
        else {
            self.close_tab_now(key);
            return;
        };
        let session = self.engine.session(&conn, Some(key));
        if session.slot == Slot::Meta {
            // A shared session outlives the tab.
            self.close_tab_now(key);
            return;
        }
        self.ask_end(EndTarget::CloseTab(key), vec![session]);
    }

    /// Deletes `conn` once its open transactions ended.
    pub(crate) fn request_delete(&mut self, conn: &str) {
        let sessions = self.open_sessions_of(conn);
        self.ask_end(EndTarget::Delete(conn.to_string()), sessions);
    }

    pub(crate) fn request_disconnect(&mut self, conn: &str) {
        let sessions = self.open_sessions_of(conn);
        self.ask_end(EndTarget::Disconnect(conn.to_string()), sessions);
    }

    /// Disconnects and reconnects `conn`, reloading its config, secrets and explorer.
    pub(crate) fn request_reconnect(&mut self, conn: &str) {
        let sessions = self.open_sessions_of(conn);
        self.ask_end(EndTarget::Reconnect(conn.to_string()), sessions);
    }

    /// Closes the tab, its results and its session; Reopen closed tab can open it again.
    pub(crate) fn close_tab_now(&mut self, key: u64) {
        let Some(path) = self.dock.find_tab_from(|t| t.key == key) else {
            return;
        };
        self.remember_closed_tab(key);
        if let Some(tab) = tab_mut(&mut self.dock, key) {
            if let (Some(redis), Some(conn)) = (&tab.redis, &tab.conn) {
                self.engine.kv_close_console(conn, key);
                self.engine.kv_release(conn, redis.db());
            }
            tab.close_run(&self.engine);
            tab.close_plan(&self.engine);
            if let Some(er) = &mut tab.er {
                er.close(&self.engine);
            }
            if let Some(doc) = &mut tab.doc {
                doc.close(&self.engine);
            }
            if let Some(object) = &mut tab.object {
                object.close(&self.engine);
            }
            if let Some(admin) = &mut tab.admin {
                admin.close(&self.engine);
            }
            if let Some(conn) = tab.conn.clone() {
                // Its own session, whatever the per-tab setting is now (a no-op if none).
                let session = SessionKey {
                    conn,
                    slot: Slot::Tab(key),
                };
                self.engine.close_session(&session);
            }
        }
        let _ = self.dock.remove_tab(path);
    }

    /// Closes `keys` in turn. Each close asks first when it would drop edits or an open
    /// transaction, like a click on its close button; Cancel keeps that tab and the rest.
    fn close_tabs(&mut self, keys: Vec<u64>) {
        self.closing = keys.into();
        self.close_next_tabs();
    }

    /// Goes on with [`Self::close_tabs`] until one asks.
    fn close_next_tabs(&mut self) {
        while self.ending.is_none()
            && self.objects.discard.is_none()
            && let Some(key) = self.closing.pop_front()
        {
            self.request_close_tab(key);
        }
    }

    /// Closes the tabs left of `key` in its leaf, nearest first.
    pub(crate) fn close_tabs_left(&mut self, key: u64) {
        self.close_tabs(self.tabs_beside(key, true));
    }

    /// Closes the tabs right of `key` in its leaf, nearest first.
    pub(crate) fn close_tabs_right(&mut self, key: u64) {
        self.close_tabs(self.tabs_beside(key, false));
    }

    pub(crate) fn close_other_tabs(&mut self, key: u64) {
        let mut keys = self.tabs_beside(key, true);
        keys.extend(self.tabs_beside(key, false));
        self.close_tabs(keys);
    }

    /// Closes every tab of the leaf `key` is in, `key` last.
    pub(crate) fn close_all_tabs(&mut self, key: u64) {
        let mut keys = self.tabs_beside(key, false);
        keys.extend(self.tabs_beside(key, true));
        keys.push(key);
        self.close_tabs(keys);
    }

    /// The keys of the tabs left (or right) of `key` in its leaf, nearest first.
    fn tabs_beside(&self, key: u64, left: bool) -> Vec<u64> {
        let Some(path) = self.dock.find_tab_from(|t| t.key == key) else {
            return Vec::new();
        };
        let Some(leaf) = self.dock[path.node_path()].get_leaf() else {
            return Vec::new();
        };
        let Some(index) = leaf.tabs().iter().position(|t| t.key == key) else {
            return Vec::new();
        };
        let tabs = leaf.tabs();
        if left {
            tabs[..index].iter().rev().map(|t| t.key).collect()
        } else {
            tabs[index + 1..].iter().map(|t| t.key).collect()
        }
    }

    fn finish_end(&mut self, target: EndTarget) {
        match target {
            EndTarget::CloseTab(key) => self.close_tab_now(key),
            EndTarget::Disconnect(conn) => {
                self.engine.disconnect(&conn);
                // A disconnected connection shows no children; collapse it so the next
                // click expands and reconnects instead of only closing it.
                self.tree.collapse_connection(&conn);
            }
            EndTarget::Reconnect(conn) => {
                self.reconnect(&conn);
            }
            EndTarget::Delete(conn) => self.delete_connection(&conn),
            EndTarget::Quit => {
                self.quit_confirmed = true;
                self.quit_now = true;
            }
            EndTarget::AutoCommit(key) => self.engine.set_commit_mode(&key, CommitMode::Auto),
            EndTarget::Idle(_) => {}
            EndTarget::SwitchConnection { tab, conn } => self.set_tab_conn(tab, conn),
        }
    }

    /// Turns read-only on or off for session `key`. Turning it on drops the row edits
    /// staged on it, so it asks first when there are any.
    fn request_read_only(&mut self, key: &SessionKey, read_only: bool) {
        if read_only {
            let engine = &self.engine;
            let holder = self.dock.iter_all_tabs().find_map(|(_, t)| {
                let conn = t.conn.as_deref()?;
                (t.grid_pending() > 0 && t.session(engine, conn) == *key).then_some(t.key)
            });
            if let Some(tab) = holder {
                self.objects.discard = Some((tab, crate::objects::Discard::ReadOnly(key.clone())));
                return;
            }
        }
        self.engine.set_read_only(key, read_only);
    }

    /// Intercepts the window's close while something typed is not applied yet, jobs
    /// run or transactions are open (§7.9), and saves the open tabs once it goes on.
    pub(crate) fn guard_quit(&mut self, ctx: &egui::Context) {
        if self.quit_now {
            self.quit_now = false;
            self.mcp.stop();
            self.terminal.kill();
            while let Some(mut pending) = self.pending_approvals.pop_front() {
                pending.answer(Err(sqlr_mcp::error::ToolError::denied()));
            }
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            return;
        }
        if !ctx.input(|i| i.viewport().close_requested()) {
            return;
        }
        if self.quit_confirmed {
            self.finish_open_tabs();
            return;
        }
        if !std::mem::take(&mut self.terminal_quit) && self.terminal.busy() > 0 {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            self.terminal_ask = Some(crate::agents::TerminalAsk::Quit);
            return;
        }
        let holder = self
            .dock
            .iter_all_tabs_mut()
            .find_map(|(_, t)| (t.unapplied() > 0).then_some(t.key));
        if holder.is_some()
            || !self.running_jobs().is_empty()
            || !self.running_query_tabs().is_empty()
        {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            // The question is about the whole app; the key only names a tab for the others.
            self.objects.discard = Some((holder.unwrap_or(0), crate::objects::Discard::Quit));
            return;
        }
        self.quit_or_end(ctx);
    }

    /// What cannot wait for a window that is not drawn, minimized or covered: eframe then runs
    /// the logic alone, and neither the menu bar's commands nor a close reach the interface.
    pub(crate) fn hidden_window_tick(&mut self, ctx: &egui::Context) {
        #[cfg(target_os = "macos")]
        if self.native_menu.is_some() {
            let asks = self.quit_would_ask();
            crate::native_menu::set_quit_asks(asks);
        }
        if ctx.input(|i| i.raw.viewport().visible()) != Some(false) {
            return;
        }
        #[cfg(target_os = "macos")]
        if let Some(menu) = &self.native_menu {
            if menu.take_quit() {
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                ctx.request_repaint();
            }
            // The others open something: they run once the window is back.
            if menu.has_commands() {
                self.show_window(ctx);
            }
        }
        if ctx.input(|i| i.raw.viewport().close_requested()) {
            if self.quit_would_ask() && !self.quit_confirmed {
                self.show_window(ctx);
            }
            self.guard_quit(ctx);
        }
    }

    /// Brings a minimized or hidden window back in front.
    fn show_window(&self, ctx: &egui::Context) {
        #[cfg(target_os = "macos")]
        if self.native_menu.is_some() {
            crate::native_menu::bring_to_front();
            ctx.request_repaint();
            return;
        }
        ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
        ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
    }

    /// Whether a quit now would stop or lose something, so that it has to ask. An open
    /// transaction without writes counts, although it then ends without a question.
    pub(crate) fn quit_would_ask(&mut self) -> bool {
        self.terminal.busy() > 0
            || self
                .dock
                .iter_all_tabs_mut()
                .any(|(_, t)| t.unapplied() > 0)
            || !self.running_jobs().is_empty()
            || !self.running_query_tabs().is_empty()
            || !self.engine.open_transactions().is_empty()
    }

    /// The rest of a quit once nothing unapplied is left to ask about.
    fn quit_or_end(&mut self, ctx: &egui::Context) {
        let open: Vec<SessionKey> = self
            .engine
            .open_transactions()
            .into_iter()
            .map(|(k, _)| k)
            .collect();
        if !open.is_empty() {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            self.ask_end(EndTarget::Quit, open);
        } else {
            self.finish_open_tabs();
        }
    }

    /// Quits although edits are not applied: the user chose to discard them. Open
    /// transactions are still asked about.
    pub(crate) fn quit_discarding(&mut self) {
        let open: Vec<SessionKey> = self
            .engine
            .open_transactions()
            .into_iter()
            .map(|(k, _)| k)
            .collect();
        // With none open this quits at once.
        self.ask_end(EndTarget::Quit, open);
    }

    /// Prompts for idle transactions and draws the pending end prompt; runs its target
    /// once every session ended. `failed` is set when the engine reported a failure this
    /// frame (a commit that did not go through stops the pending target).
    pub(crate) fn end_prompts(&mut self, ctx: &egui::Context, failed: bool) {
        let open = self.engine.open_transactions();
        if !open.is_empty() {
            ctx.request_repaint_after(IDLE_CHECK);
        }
        self.close_next_tabs();
        // A request that waited for the previous prompt is asked now, with the
        // transactions as they are now (it may need no prompt at all any more).
        while self.ending.is_none()
            && let Some((target, sessions)) = self.queued_ends.pop_front()
        {
            self.ask_end(target, sessions);
        }
        if self.ending.is_none()
            && let Some((key, tx)) = open.iter().find(|(k, tx)| {
                tx.idle_timeout && self.kept_open.get(k) != Some(&tx.last_activity_ms)
            })
        {
            self.kept_open.insert(key.clone(), tx.last_activity_ms);
            if tx.needs_decision() {
                self.ending = Some(PendingEnd {
                    target: EndTarget::Idle(key.clone()),
                    sessions: vec![key.clone()],
                    chosen: None,
                    force_at: None,
                });
            } else {
                // Nothing was written: let the locks go without asking.
                let name = self
                    .connection(&key.conn)
                    .map_or(key.conn.clone(), |c| c.name.clone());
                self.engine.rollback(key);
                self.toasts.push(
                    ToastKind::Info,
                    format!("Transaction on {name} closed (idle, no changes)"),
                );
            }
        }
        let Some(pending) = &self.ending else {
            return;
        };
        let now = Instant::now();
        if pending.force_at.is_some_and(|at| now >= at) {
            // The server never answered the commit or rollback: disconnect anyway.
            if let Some(pending) = self.ending.take() {
                self.finish_end(pending.target);
            }
            return;
        }
        if let Some(at) = pending.force_at {
            ctx.request_repaint_after(at.saturating_duration_since(now));
        }
        if pending.chosen.is_some() {
            if failed {
                self.ending = None;
                self.closing.clear();
                return;
            }
            let done = pending.sessions.iter().all(|k| {
                self.engine
                    .transaction(k)
                    .is_none_or(|t| t.phase == TxPhase::Idle)
            });
            if done && let Some(pending) = self.ending.take() {
                self.finish_end(pending.target);
            }
            return;
        }
        let asked = pending.sessions.iter().any(|k| {
            self.engine
                .transaction(k)
                .is_some_and(|t| t.needs_decision())
        });
        if !asked {
            // Those to decide ended on their own while the prompt was due.
            self.answer_end(false);
            return;
        }
        let names: Vec<String> = pending
            .sessions
            .iter()
            .filter(|k| {
                self.engine
                    .transaction(k)
                    .is_some_and(|t| t.needs_decision())
            })
            .map(|k| {
                let name = self
                    .connection(&k.conn)
                    .map_or(k.conn.clone(), |c| c.name.clone());
                match &k.slot {
                    Slot::Meta => name,
                    Slot::Tab(t) => {
                        match self.dock.iter_all_tabs().find(|(_, tab)| tab.key == *t) {
                            Some((_, tab)) => format!("{name} ({})", tab.title),
                            None => name,
                        }
                    }
                    Slot::Agent(_) => format!("{name} (agent)"),
                }
            })
            .collect();
        let (prompt, keep_label) = match &pending.target {
            EndTarget::Idle(_) => {
                let minutes = self
                    .connection(&pending.sessions[0].conn)
                    .map(|c| self.profile_for(c))
                    .and_then(|p| p.idle_tx_timeout_min)
                    .unwrap_or(0);
                (
                    format!(
                        "The transaction on {} has been idle for {minutes} min.",
                        names.join(", ")
                    ),
                    "Keep open",
                )
            }
            EndTarget::AutoCommit(_) => (
                format!(
                    "Auto-commit ends the open transaction on {}.",
                    names.join(", ")
                ),
                "Cancel",
            ),
            _ => (
                match names.as_slice() {
                    [one] => format!("There is an open transaction on {one}."),
                    all => format!("There are open transactions on {}.", all.join(", ")),
                },
                "Cancel",
            ),
        };
        let response =
            theme::Dialog::new("end_transactions", theme::icons::COMMIT, "Open transaction")
                .subtitle(pending.target.reason())
                .width(480.0)
                .show(ctx, |d| {
                    d.body(|ui| {
                        ui.label(&prompt);
                    });
                    d.footer(|f| {
                        if f.primary("Commit", None) {
                            return Some(true);
                        }
                        if f.button("Roll back", true) {
                            return Some(false);
                        }
                        f.cancel_as(keep_label);
                        None
                    })
                });
        let answer = match response.inner {
            Some(commit) => Some(Some(commit)),
            None if response.closed => Some(None),
            None => None,
        };
        match answer {
            None => {}
            Some(None) => {
                self.ending = None;
                self.closing.clear();
            }
            Some(Some(commit)) => self.answer_end(commit),
        }
    }

    /// Commits or rolls back the pending transactions. A disconnect or reconnect that the
    /// server does not let finish within [`FORCE_DISCONNECT`] is forced through anyway.
    fn answer_end(&mut self, commit: bool) {
        let Some(pending) = &mut self.ending else {
            return;
        };
        let force = pending.target.force_on_timeout();
        for k in &pending.sessions {
            let Some(tx) = self.engine.transaction(k) else {
                continue;
            };
            if tx.needs_decision() && commit {
                self.engine.commit(k);
            } else if tx.phase != TxPhase::Idle {
                self.engine.rollback(k);
            }
        }
        pending.chosen = Some(commit);
        if force {
            pending.force_at = Some(Instant::now() + FORCE_DISCONNECT);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    use sqlr_core::{ConnectionConfig, Secrets};
    use sqlr_engine::{DriverRegistry, Engine, QueryStatus, SessionStatus};
    use sqlr_store::{ConnectionRepo, MemorySecretStore, Settings};
    use sqlr_testkit::{FakeDriver, FakeScript};

    use super::*;
    use crate::app::AppDeps;

    fn wait(what: &str, done: impl Fn() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while !done() {
            assert!(Instant::now() < deadline, "timed out waiting for {what}");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn closing_a_tab_closes_its_own_session_after_the_setting_changes() {
        let dir = tempfile::tempdir().unwrap();
        let fake = FakeDriver::new(FakeScript::default());
        let mut drivers = DriverRegistry::default();
        drivers.register(fake.clone());
        let repo =
            ConnectionRepo::open(dir.path(), Box::new(MemorySecretStore::default())).unwrap();
        let cfg = ConnectionConfig {
            id: "c1".into(),
            name: "db".into(),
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
            engine: Engine::new(drivers, Arc::new(|| {})),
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
        let mut app = SqlrApp::new(deps, &egui::Context::default());
        let key = app.new_tab(None, Some("c1".into()), "select 1");
        app.run_tab(key);
        wait("the tab's own connection", || fake.open_connections() == 2);
        app.settings.session_per_tab = false;
        app.apply_engine_settings();
        app.close_tab_now(key);
        wait("the tab's session to close", || {
            fake.open_connections() == 1
        });
    }

    /// An app with the saved connection "c1" on `fake`.
    fn app_with_fake(fake: Arc<FakeDriver>) -> (SqlrApp, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        let mut drivers = DriverRegistry::default();
        drivers.register(fake);
        let repo =
            ConnectionRepo::open(dir.path(), Box::new(MemorySecretStore::default())).unwrap();
        let cfg = ConnectionConfig {
            id: "c1".into(),
            name: "db".into(),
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
            engine: Engine::new(drivers, Arc::new(|| {})),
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
        (SqlrApp::new(deps, &egui::Context::default()), dir)
    }

    #[test]
    fn closing_a_running_dump_keeps_it_going_and_quitting_asks() {
        use egui_kittest::kittest::Queryable;
        let (mut app, _dir) = app_with_fake(FakeDriver::new(FakeScript {
            affected: Some(0),
            block_on_execute: true,
            ..FakeScript::default()
        }));
        app.connect("c1");
        wait("connect", || {
            matches!(
                app.engine.session_status("c1"),
                Some(sqlr_engine::SessionStatus::Connected(_))
            )
        });
        // Any job that does not end by itself stands for the dump.
        let job = app.engine.apply_ddl(
            &SessionKey::meta("c1"),
            vec!["create table t (id int)".into()],
            Default::default(),
        );
        app.dump_dialog = Some(crate::database_tools::DumpDialog::with_job(
            "c1", "shop", job,
        ));
        let engine = app.engine.clone();
        let mut h = egui_kittest::Harness::builder()
            .with_size((1200.0, 800.0))
            .with_step_dt(0.01)
            .build_ui_state(|ui, app: &mut SqlrApp| app.ui(ui), app);
        h.run_steps(5);
        h.get_by_label("Run in background").click();
        h.run_steps(5);
        assert!(h.query_by_label("Run in background").is_none(), "hidden");
        assert!(engine.job(job).is_some_and(|j| j.outcome.is_none()), "runs");
        h.get_by_label("Dump of shop…");
        // Asking for a dump again shows the running one.
        h.state_mut().open_database_dump("c1", "other");
        h.run_steps(3);
        h.get_by_label("Dump shop");
        h.key_press(egui::Key::Escape);
        h.run_steps(5);
        assert!(engine.job(job).is_some_and(|j| j.outcome.is_none()), "runs");
        h.input_mut()
            .viewports
            .entry(egui::ViewportId::ROOT)
            .or_default()
            .events
            .push(egui::ViewportEvent::Close);
        h.run_steps(3);
        h.get_by_label("Quit and stop the dump of shop?");
        h.key_press(egui::Key::Escape);
        h.run_steps(5);
        // Once it ends a toast tells its outcome (the stand-in's), not the dialog.
        engine.cancel_job(job);
        wait("the job to stop", || {
            engine.job(job).is_none_or(|j| j.outcome.is_some())
        });
        h.run_steps(5);
        h.get_by_label("Dump of shop: Done");
        assert!(h.state().dump_dialog.is_none());
    }

    /// eframe draws nothing while the window is minimized, and only ticks the logic: a close
    /// then (the taskbar's, the menu's Quit) still asks, in a window that can be seen.
    #[test]
    fn closing_a_minimized_window_asks_too() {
        let (mut app, _dir) = app_with_fake(FakeDriver::new(FakeScript {
            affected: Some(0),
            block_on_execute: true,
            ..FakeScript::default()
        }));
        let ctx = egui::Context::default();
        let close = |app: &mut SqlrApp| {
            let mut input = egui::RawInput::default();
            let window = input.viewports.get_mut(&egui::ViewportId::ROOT).unwrap();
            window.minimized = Some(true);
            window.events.push(egui::ViewportEvent::Close);
            ctx.run_logic(&input, |ctx| app.logic(ctx))
                .viewport_commands
                .remove(&egui::ViewportId::ROOT)
                .unwrap_or_default()
                .into_iter()
                .collect::<Vec<_>>()
        };
        assert!(!app.quit_would_ask());
        assert_eq!(close(&mut app), [], "nothing to ask: it closes");
        app.connect("c1");
        wait("connect", || app.is_live("c1"));
        let job = app.engine.apply_ddl(
            &SessionKey::meta("c1"),
            vec!["create table t (id int)".into()],
            Default::default(),
        );
        app.dump_dialog = Some(crate::database_tools::DumpDialog::with_job(
            "c1", "shop", job,
        ));
        assert!(app.quit_would_ask());
        let sent = close(&mut app);
        assert!(
            sent.contains(&egui::ViewportCommand::CancelClose),
            "{sent:?}"
        );
        assert!(
            sent.contains(&egui::ViewportCommand::Minimized(false)),
            "{sent:?}"
        );
        assert!(app.objects.discard.is_some(), "the question waits there");
        app.engine.cancel_job(job);
    }

    /// Not every driver has a folder between a schema and its tables.
    #[test]
    fn a_table_right_below_its_schema_keeps_the_schema() {
        let script = FakeScript {
            editing: Some(sqlr_core::ObjectEditing::default()),
            ..FakeScript::default()
        };
        let (mut app, _dir) = app_with_fake(FakeDriver::new(script));
        app.connect("c1");
        wait("connect", || {
            matches!(
                app.engine.session_status("c1"),
                Some(SessionStatus::Connected(_))
            )
        });
        let node = |path: &[&str]| sqlr_core::Node {
            path: sqlr_core::NodePath(path.iter().map(|s| s.to_string()).collect()),
            name: "orders".into(),
            kind: sqlr_core::NodeKind::Table,
            has_children: false,
            detail: None,
        };
        for path in [&["shop", "orders"][..], &["shop", "tables", "orders"]] {
            let table = app.node_table("c1", &node(path)).unwrap();
            assert_eq!(table.schema.as_deref(), Some("shop"), "{path:?}");
        }
    }

    #[test]
    fn nontransactional_toolbar_keeps_read_only_without_transaction_controls() {
        use egui_kittest::kittest::Queryable;
        let (mut app, _dir) =
            app_with_fake(FakeDriver::without_transactions(FakeScript::default()));
        app.connect("c1");
        wait("connect", || app.is_live("c1"));
        app.new_tab(None, Some("c1".into()), "select 1");
        let mut harness = egui_kittest::Harness::builder()
            .with_size((900.0, 100.0))
            .build_ui_state(
                |ui, app: &mut SqlrApp| app.transaction_controls(ui, true),
                app,
            );
        sqlr_ui::theme::install_fonts(&harness.ctx, &[]);
        harness.run_steps(2);
        assert!(harness.query_by_label("Read-only").is_some());
        for label in ["Tx", "Manual", "Commit", "Rollback", "Savepoint"] {
            assert!(
                harness.query_by_label(label).is_none(),
                "unexpected {label} control"
            );
        }
    }

    #[test]
    fn a_database_without_savepoints_offers_none() {
        use egui_kittest::kittest::Queryable;
        for no_savepoints in [false, true] {
            let (mut app, _dir) = app_with_fake(FakeDriver::new(FakeScript {
                no_savepoints,
                ..Default::default()
            }));
            app.connect("c1");
            wait("connect", || app.is_live("c1"));
            app.new_tab(None, Some("c1".into()), "select 1");
            let mut harness = egui_kittest::Harness::builder()
                .with_size((900.0, 100.0))
                .build_ui_state(
                    |ui, app: &mut SqlrApp| app.transaction_controls(ui, true),
                    app,
                );
            sqlr_ui::theme::install_fonts(&harness.ctx, &[]);
            harness.run_steps(2);
            harness.get_by_label("Rollback");
            for label in ["Savepoint", "Rollback to savepoint"] {
                assert_eq!(harness.query_by_label(label).is_none(), no_savepoints);
            }
        }
    }

    #[test]
    fn a_second_end_request_does_not_replace_the_pending_one() {
        let (mut app, _dir) = app_with_fake(FakeDriver::new(FakeScript::default()));
        app.ending = Some(PendingEnd {
            target: EndTarget::Disconnect("c1".into()),
            sessions: Vec::new(),
            chosen: None,
            force_at: None,
        });
        app.ask_end(EndTarget::Quit, Vec::new());
        assert!(
            matches!(
                app.ending.as_ref().map(|p| &p.target),
                Some(EndTarget::Disconnect(c)) if c == "c1"
            ),
            "the pending disconnect must keep the prompt: {:?}",
            app.ending.as_ref().map(|p| &p.target)
        );
        assert!(!app.quit_now, "the quit must wait for the pending prompt");
        // The quit is not lost: it runs once the pending prompt is resolved.
        app.ending = None;
        app.end_prompts(&egui::Context::default(), false);
        assert!(
            app.quit_now,
            "the queued quit runs after the pending prompt"
        );
    }

    #[test]
    fn a_clean_transaction_beside_one_to_decide_waits_for_the_answer() {
        let (mut app, _dir) = app_with_fake(FakeDriver::new(FakeScript::default()));
        app.connect("c1");
        wait("the connect", || app.is_live("c1"));
        let run = |app: &SqlrApp, key: &SessionKey, sql: &str| {
            let q = app.engine.execute_in(key, None, sql.into(), 100);
            wait(sql, || {
                app.engine
                    .result(q)
                    .is_some_and(|r| r.read().status != QueryStatus::Running)
            });
        };
        let [clean, written] = [101, 102].map(|tab| SessionKey {
            conn: "c1".into(),
            slot: Slot::Tab(tab),
        });
        run(&app, &clean, "begin");
        run(&app, &written, "begin");
        run(&app, &written, "update orders set total = 1");
        let open = |app: &SqlrApp, key: &SessionKey| {
            app.engine
                .transaction(key)
                .is_some_and(|t| t.phase != TxPhase::Idle)
        };
        app.ask_end(EndTarget::Quit, vec![clean.clone(), written.clone()]);
        std::thread::sleep(Duration::from_millis(100));
        assert!(open(&app, &clean), "nothing ends before the answer");
        app.answer_end(true);
        wait("both to end", || {
            !open(&app, &clean) && !open(&app, &written)
        });
    }

    #[test]
    fn deleting_a_connection_asks_about_its_open_transaction() {
        let fake = FakeDriver::new(FakeScript::default());
        let (mut app, _dir) = app_with_fake(fake);
        app.connect("c1");
        wait("the connect", || app.is_live("c1"));
        let key = app.engine.session("c1", None);
        for sql in ["begin", "update orders set total = 1"] {
            let q = app.engine.execute_in(&key, None, sql.into(), 100);
            wait(sql, || {
                app.engine
                    .result(q)
                    .is_some_and(|r| r.read().status != QueryStatus::Running)
            });
        }
        app.request_delete("c1");
        assert!(app.connection("c1").is_some(), "not before the answer");
        app.answer_end(true);
        wait("the commit", || {
            app.engine
                .transaction(&key)
                .is_none_or(|t| t.phase == TxPhase::Idle)
        });
        app.end_prompts(&egui::Context::default(), false);
        assert!(app.connection("c1").is_none());
    }

    #[test]
    fn a_disconnect_starts_the_force_timer_once_the_user_chooses() {
        let fake = FakeDriver::new(FakeScript::default());
        let (mut app, _dir) = app_with_fake(fake);
        app.ending = Some(PendingEnd {
            target: EndTarget::Disconnect("c1".into()),
            sessions: Vec::new(),
            chosen: None,
            force_at: None,
        });

        app.answer_end(false);

        let force_at = app.ending.as_ref().unwrap().force_at.unwrap();
        let left = force_at.saturating_duration_since(Instant::now());
        assert!(left <= FORCE_DISCONNECT);
        assert!(left > FORCE_DISCONNECT - Duration::from_secs(1), "{left:?}");
    }

    #[test]
    fn disconnect_is_forced_when_the_transaction_never_ends() {
        let fake = FakeDriver::new(FakeScript::default());
        let (mut app, _dir) = app_with_fake(fake.clone());
        app.connect("c1");
        wait("the connect", || app.is_live("c1"));
        let key = app.engine.session("c1", None);
        let begin = app.engine.execute_in(&key, None, "begin".into(), 100);
        wait("the begin", || {
            app.engine
                .result(begin)
                .is_some_and(|r| r.read().status != QueryStatus::Running)
        });
        assert_ne!(app.engine.transaction(&key).unwrap().phase, TxPhase::Idle);

        app.ending = Some(PendingEnd {
            target: EndTarget::Disconnect("c1".into()),
            sessions: vec![key],
            chosen: Some(false),
            force_at: Some(Instant::now() - Duration::from_secs(1)),
        });
        app.end_prompts(&egui::Context::default(), false);

        assert!(app.ending.is_none(), "the prompt went away");
        assert_eq!(
            app.engine.session_status("c1"),
            Some(SessionStatus::Disconnected)
        );
        wait("the forced disconnect", || fake.open_connections() == 0);
    }

    #[test]
    fn the_reconnect_button_keeps_manual_commit() {
        let fake = FakeDriver::new(FakeScript::default());
        let (mut app, _dir) = app_with_fake(fake);
        app.connect("c1");
        wait("the connect", || app.is_live("c1"));
        let key = app.engine.session("c1", None);
        app.engine.set_commit_mode(&key, CommitMode::Manual);
        app.reconnect("c1");
        wait("the reconnect", || app.is_live("c1"));
        assert_eq!(
            app.engine.transaction(&key).unwrap().mode,
            CommitMode::Manual
        );
    }

    #[test]
    fn a_redis_tab_connects_its_connection_once() {
        let fake = FakeDriver::new(FakeScript::default());
        let (mut app, _dir) = app_with_fake(fake);
        let key = app.new_tab(None, Some("c1".into()), "");
        tab_mut(&mut app.dock, key).unwrap().redis =
            Some(Box::new(crate::nosql::RedisTab::new(0, ":".into())));

        app.auto_connect_tabs();
        wait("the connect", || app.is_live("c1"));

        // A disconnect the user asks for later is respected.
        app.engine.disconnect("c1");
        app.auto_connect_tabs();
        assert!(!app.is_live("c1"));
    }

    #[test]
    fn a_blank_tab_takes_the_only_connection() {
        let fake = FakeDriver::new(FakeScript::default());
        let (mut app, _dir) = app_with_fake(fake);
        assert_eq!(app.default_tab_connection().as_deref(), Some("c1"));
    }

    #[test]
    fn a_tab_without_a_connection_offers_the_choice_where_it_says_so() {
        use egui_kittest::kittest::Queryable;

        let fake = FakeDriver::new(FakeScript::default());
        let (mut app, _dir) = app_with_fake(fake);
        let mut other = app.connections[0].clone();
        other.id = "c2".into();
        other.name = "second".into();
        app.connections.push(other);
        app.new_tab(None, None, "select 1");
        let mut h = egui_kittest::Harness::builder()
            .with_size((1280.0, 800.0))
            .build_ui_state(|ui, app: &mut SqlrApp| app.ui(ui), app);
        h.run_steps(3);
        // The connection chip in the toolbar says it too.
        h.get_by_role_and_label(egui::accesskit::Role::Button, "No connection")
            .click();
        h.run_steps(5);
        h.get_by_label("New connection…");
    }

    #[test]
    fn a_new_tab_takes_the_connection_of_the_one_in_front() {
        let fake = FakeDriver::new(FakeScript::default());
        let (mut app, _dir) = app_with_fake(fake);
        let mut other = app.connections[0].clone();
        other.id = "c2".into();
        app.connections.push(other);
        // Two connections and nothing in front: a choice, unless only one is connected.
        assert_eq!(app.default_tab_connection(), None);
        app.connect("c2");
        wait("the connect", || app.is_live("c2"));
        assert_eq!(app.default_tab_connection().as_deref(), Some("c2"));
        app.new_tab(None, Some("c1".into()), "");
        app.run_command(
            crate::palette::AppCommand::NewTab,
            &egui::Context::default(),
        );
        assert_eq!(
            app.active_tab().and_then(|t| t.conn.clone()).as_deref(),
            Some("c1")
        );
    }

    #[test]
    fn switching_a_tab_ends_its_transaction_and_continues() {
        let fake = FakeDriver::new(FakeScript {
            affected: Some(1),
            ..Default::default()
        });
        let (mut app, _dir) = app_with_fake(fake);
        let tab = app.new_tab(None, Some("c1".into()), "");
        app.connect("c1");
        wait("the connect", || app.is_live("c1"));
        let session = app.engine.session("c1", Some(tab));
        run_in(&app, &session, "begin");
        run_in(&app, &session, "insert into t values (1)");

        app.set_tab_conn(tab, None);

        let pending = app.ending.as_ref().expect("the user is asked first");
        assert_eq!(pending.chosen, None);
        assert_eq!(app.tab(tab).unwrap().conn.as_deref(), Some("c1"));

        app.answer_end(true);
        wait("the commit", || {
            app.engine
                .transaction(&session)
                .is_some_and(|t| t.phase == TxPhase::Idle)
        });
        app.end_prompts(&egui::Context::default(), false);

        assert!(app.ending.is_none());
        assert_eq!(app.tab(tab).unwrap().conn, None, "the switch went on");
    }

    fn run_in(app: &SqlrApp, key: &SessionKey, sql: &str) {
        let q = app.engine.execute_in(key, None, sql.into(), 100);
        wait(sql, || {
            app.engine
                .result(q)
                .is_some_and(|r| r.read().status != QueryStatus::Running)
        });
    }

    #[test]
    fn a_transaction_that_wrote_nothing_ends_without_asking() {
        let fake = FakeDriver::new(FakeScript {
            affected: Some(1),
            ..Default::default()
        });
        let (mut app, _dir) = app_with_fake(fake);
        app.connect("c1");
        wait("the connect", || app.is_live("c1"));
        let key = app.engine.session("c1", None);
        run_in(&app, &key, "begin");
        run_in(&app, &key, "select 1");

        app.request_disconnect("c1");

        let pending = app
            .ending
            .as_ref()
            .expect("the disconnect waits for the rollback");
        assert_eq!(pending.chosen, Some(false), "no question was asked");
        wait("the rollback", || {
            app.engine.transaction(&key).unwrap().phase == TxPhase::Idle
        });
    }

    #[test]
    fn a_transaction_with_writes_still_asks() {
        let fake = FakeDriver::new(FakeScript {
            affected: Some(1),
            ..Default::default()
        });
        let (mut app, _dir) = app_with_fake(fake);
        app.connect("c1");
        wait("the connect", || app.is_live("c1"));
        let key = app.engine.session("c1", None);
        run_in(&app, &key, "begin");
        run_in(&app, &key, "insert into t values (1)");

        app.request_disconnect("c1");

        let pending = app.ending.as_ref().expect("the user is asked");
        assert_eq!(pending.chosen, None);
    }

    fn tx(phase: TxPhase, statements: u32) -> TxState {
        let depth = u32::from(phase != TxPhase::Idle);
        TxState {
            mode: CommitMode::Manual,
            read_only: false,
            phase,
            depth,
            statements,
            since_ms: None,
            savepoints: Vec::new(),
            last_activity_ms: 0,
            idle_timeout: false,
            wrote: false,
            started_by_savepoint: false,
            stmt_savepoint: false,
            autocommit_off: false,
        }
    }

    #[test]
    fn savepoint_names_start_at_one_and_skip_the_names_in_use() {
        assert_eq!(next_savepoint_name(&[]), "sp1");
        assert_eq!(next_savepoint_name(&["sp1".into()]), "sp2");
        assert_eq!(next_savepoint_name(&["sp2".into()]), "sp1");
        assert_eq!(next_savepoint_name(&["sp1".into(), "sp3".into()]), "sp2");
        assert_eq!(next_savepoint_name(&["named".into()]), "sp1");
    }

    #[test]
    fn status_line_per_phase() {
        assert_eq!(TxLine::of(&tx(TxPhase::Idle, 0)), None);
        assert_eq!(
            TxLine::of(&tx(TxPhase::Open, 1)).unwrap().text,
            "Transaction: 1 statement"
        );
        assert_eq!(
            TxLine::of(&tx(TxPhase::Open, 3)).unwrap().text,
            "Transaction: 3 statements"
        );
        let failed = TxLine::of(&tx(TxPhase::Failed, 3)).unwrap();
        assert!(failed.failed);
        assert_eq!(
            failed.text,
            "Transaction failed — only Rollback is possible"
        );
        let since = TxLine::of(&TxState {
            since_ms: Some(0),
            ..tx(TxPhase::Open, 2)
        })
        .unwrap();
        assert!(since.text.starts_with("Transaction: 2 statements · since "));
        assert_eq!(
            since.text.len(),
            "Transaction: 2 statements · since 00:00".len()
        );
    }
}
