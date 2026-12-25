//! What a connect the user asked for is followed by: a login the server refused asks for the
//! password again, with what the server said, and the run that waited for it goes on; a new
//! password that worked replaces the saved one when the user wants that.

use std::collections::{HashMap, HashSet};

use sqlr_core::{ErrorKind, Secrets};
use sqlr_engine::{QueryStatus, SessionStatus};

use crate::app::{SqlrApp, tab_mut};
use crate::confirm::PendingKind;
use crate::dialogs::SecretPrompt;
use crate::host_key::HostKeyPrompt;
use crate::store_worker::StoreOp;

/// A run on a tab, by its key.
pub(crate) type WaitingRun = (u64, PendingKind);

/// The connects waiting for the server's answer.
#[derive(Default)]
pub(crate) struct Logins {
    /// By connection id, with the run that made the app connect.
    awaited: HashMap<String, Option<WaitingRun>>,
    /// Connections whose entered secrets replace the saved ones once they worked.
    save: HashSet<String>,
    /// Connections an open dialog already connected, or asked the secrets of: a prompt the
    /// user cancelled does not come back at every frame.
    for_dialog: HashSet<String>,
    /// Connections whose secrets are asked once the open prompt was answered, in order, with
    /// the run that waits for each.
    ask_later: Vec<(String, Option<WaitingRun>)>,
}

impl Logins {
    /// The app connects `conn` for the user.
    pub(crate) fn started(&mut self, conn: &str) {
        self.awaited.insert(conn.to_string(), None);
    }

    /// `run` waits for the connect of `conn`.
    pub(crate) fn run_waits(&mut self, conn: &str, run: WaitingRun) {
        if let Some(waiting) = self.awaited.get_mut(conn) {
            *waiting = Some(run);
        }
    }

    /// `conn` needs its secrets while the prompt is open for another connection.
    pub(crate) fn ask_later(&mut self, conn: &str) {
        if !self.ask_later.iter().any(|(id, _)| id == conn) {
            self.ask_later.push((conn.to_string(), None));
        }
    }

    /// `run` waits for the prompt of `conn`, which is not open yet.
    pub(crate) fn run_waits_for_prompt(&mut self, conn: &str, run: WaitingRun) {
        if let Some((_, waiting)) = self.ask_later.iter_mut().find(|(id, _)| id == conn) {
            *waiting = Some(run);
        }
    }

    /// The entered secrets of `conn` are to be saved once they worked, or not.
    pub(crate) fn save_when_connected(&mut self, conn: &str, save: bool) {
        if save {
            self.save.insert(conn.to_string());
        } else {
            self.save.remove(conn);
        }
    }

    pub(crate) fn forget(&mut self, conn: &str) {
        self.awaited.remove(conn);
        self.save.remove(conn);
        self.ask_later.retain(|(id, _)| id != conn);
    }
}

/// Whether a run ended because its connection could not log in, or with the very answer the
/// explorer's `connect` got: it reached no database.
pub(crate) fn met_refused_connect(run: &QueryStatus, connect: &Option<SessionStatus>) -> bool {
    match (run, connect) {
        (QueryStatus::Failed(e), _) if e.kind == ErrorKind::Auth => true,
        (QueryStatus::Failed(e), Some(SessionStatus::Failed(c))) => e.message == c.message,
        _ => false,
    }
}

impl SqlrApp {
    /// Connects what an open dialog works on. A connection that failed is left to the dialog,
    /// which shows why.
    pub(crate) fn connect_for_dialog(&mut self, ids: Vec<String>) {
        for id in ids {
            let down = matches!(
                self.engine.session_status(&id),
                None | Some(SessionStatus::Disconnected)
            );
            // One secrets prompt at a time.
            if down && !self.asking_about_connect() && !self.logins.for_dialog.contains(&id) {
                self.logins.for_dialog.insert(id.clone());
                self.connect(&id);
            }
        }
    }

    /// One question about a connect is open: the others wait.
    fn asking_about_connect(&self) -> bool {
        self.secret_prompt.is_some() || self.host_key_prompt.is_some()
    }

    /// Follows the connects the user asked for (called each frame, after
    /// [`SqlrApp::forget_failed_secrets`]).
    pub(crate) fn poll_logins(&mut self) {
        if self.compare_dialog.is_none() && self.transfer_wizard.is_none() {
            self.logins.for_dialog.clear();
        }
        self.ask_next_secrets();
        let mut connected = Vec::new();
        let mut refused = Vec::new();
        let mut unknown = None;
        for id in self.logins.awaited.keys() {
            match self.engine.session_status(id) {
                Some(SessionStatus::Connecting) => {}
                Some(SessionStatus::Connected(_)) => connected.push(id.clone()),
                // One question at a time: the others wait for the open one.
                Some(SessionStatus::Failed(e)) if e.kind == ErrorKind::Auth => {
                    if !self.asking_about_connect() && refused.is_empty() && unknown.is_none() {
                        refused.push((id.clone(), Some(e.message)));
                    }
                }
                Some(SessionStatus::Failed(_))
                    if let Some(key) = self.engine.unknown_host_key(id) =>
                {
                    if !self.asking_about_connect() && refused.is_empty() && unknown.is_none() {
                        unknown = Some((id.clone(), key));
                    }
                }
                _ => refused.push((id.clone(), None)),
            }
        }
        for id in connected {
            self.logins.awaited.remove(&id);
            if self.logins.save.remove(&id) {
                self.save_entered_secrets(&id);
            }
        }
        if let Some((conn, key)) = unknown {
            let resume = self.logins.awaited.remove(&conn).flatten();
            self.host_key_prompt = Some(HostKeyPrompt { conn, key, resume });
        }
        for (id, message) in refused {
            let run = self.logins.awaited.remove(&id).flatten();
            self.logins.save.remove(&id);
            if let Some(message) = message {
                self.ask_refused_secrets(&id, message, run);
            }
        }
    }

    /// Opens the prompt of the next connection that waits for one, unless it connected or was
    /// deleted meanwhile.
    fn ask_next_secrets(&mut self) {
        while !self.asking_about_connect() && !self.logins.ask_later.is_empty() {
            let (id, run) = self.logins.ask_later.remove(0);
            if self.connection(&id).is_none() || self.is_live(&id) {
                continue;
            }
            let connects = self.connect(&id);
            if let Some((tab, kind)) = run {
                if connects {
                    self.start_kind(tab, &id, kind);
                } else {
                    self.resume_after_secrets(tab, &id, kind);
                }
            }
        }
    }

    fn save_entered_secrets(&mut self, id: &str) {
        let (Some(cfg), Some(secrets)) = (
            self.connection(id).cloned(),
            self.entered_secrets.get(id).cloned(),
        ) else {
            return;
        };
        // Not an edit of the connection: it is up already, with these secrets.
        self.store.send(StoreOp::Save {
            cfg,
            secrets,
            editing: false,
        });
    }

    /// Opens the secrets prompt with the server's answer, unless the driver has no secret to
    /// ask for.
    fn ask_refused_secrets(&mut self, id: &str, message: String, run: Option<WaitingRun>) {
        let Some(cfg) = self.connection(id).cloned() else {
            return;
        };
        let Some(manifest) = self.manifest(&cfg.driver) else {
            return;
        };
        let prompt = SecretPrompt::refused(
            &cfg,
            &manifest,
            message,
            self.engine.sent_no_secret(id),
            self.engine.tunnel_failed(id),
            run,
        );
        if prompt.asks() {
            self.secret_prompt = Some(prompt);
        }
    }

    /// Whether the last run of tab `key` reached no server, so running it again repeats
    /// nothing.
    pub(crate) fn run_never_started(&mut self, key: u64) -> bool {
        let engine = &self.engine;
        let Some(tab) = tab_mut(&mut self.dock, key) else {
            return false;
        };
        if let Some(doc) = &tab.doc {
            return doc.run_failed(engine);
        }
        let connect = tab.conn.as_ref().and_then(|c| engine.session_status(c));
        tab.last_run_ids(engine).iter().all(|q| {
            engine
                .result(*q)
                .is_none_or(|r| met_refused_connect(&r.read().status, &connect))
        })
    }

    /// The secrets the prompt gave are used from now on (over the saved ones), with those
    /// entered before that it did not ask for.
    pub(crate) fn enter_secrets(&mut self, conn: &str, secrets: Secrets, save: bool) {
        self.logins.save_when_connected(conn, save);
        let entered = self.entered_secrets.entry(conn.to_string()).or_default();
        entered.0.extend(secrets.0);
    }
}
