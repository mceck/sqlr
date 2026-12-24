//! What a connect the user asked for is followed by: a login the server refused asks for the
//! password again, with what the server said, and the run that waited for it goes on; a new
//! password that worked replaces the saved one when the user wants that.

use std::collections::{HashMap, HashSet};

use sqlr_core::{ErrorKind, Secrets};
use sqlr_engine::{QueryStatus, SessionStatus};

use crate::app::{SqlrApp, tab_mut};
use crate::confirm::PendingKind;
use crate::dialogs::SecretPrompt;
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
            if down && self.secret_prompt.is_none() && !self.logins.for_dialog.contains(&id) {
                self.logins.for_dialog.insert(id.clone());
                self.connect(&id);
            }
        }
    }

    /// Follows the connects the user asked for (called each frame, after
    /// [`SqlrApp::forget_failed_secrets`]).
    pub(crate) fn poll_logins(&mut self) {
        if self.compare_dialog.is_none() && self.transfer_wizard.is_none() {
            self.logins.for_dialog.clear();
        }
        let mut connected = Vec::new();
        let mut refused = Vec::new();
        for id in self.logins.awaited.keys() {
            match self.engine.session_status(id) {
                Some(SessionStatus::Connecting) => {}
                Some(SessionStatus::Connected(_)) => connected.push(id.clone()),
                // One question at a time: the others wait for the open one.
                Some(SessionStatus::Failed(e)) if e.kind == ErrorKind::Auth => {
                    if self.secret_prompt.is_none() && refused.is_empty() {
                        refused.push((id.clone(), Some(e.message)));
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
        for (id, message) in refused {
            let run = self.logins.awaited.remove(&id).flatten();
            self.logins.save.remove(&id);
            if let Some(message) = message {
                self.ask_refused_secrets(&id, message, run);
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
        let prompt = SecretPrompt::refused(&cfg, &manifest, message, run);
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
        tab.last_run_ids(engine).iter().all(|q| {
            engine.result(*q).is_none_or(
                |r| matches!(&r.read().status, QueryStatus::Failed(e) if e.kind == ErrorKind::Auth),
            )
        })
    }

    /// The secrets the prompt gave are used from now on (over the saved ones).
    pub(crate) fn enter_secrets(&mut self, conn: &str, secrets: Secrets, save: bool) {
        self.logins.save_when_connected(conn, save);
        self.entered_secrets.insert(conn.to_string(), secrets);
    }
}
