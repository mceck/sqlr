//! Recovery for an explorer database drop: inspect its server sessions, terminate a
//! confirmed session, and retry the original drop. All server work uses engine Jobs.

use std::collections::VecDeque;

use sqlr_core::SessionInfo;
use sqlr_engine::{
    AdminAction, AdminQuery, AdminSnapshot, ApplyOptions, Engine, JobId, JobOutcome, SessionKey,
};
use sqlr_ui::theme::{self, Spacing};

use super::ExplorerJob;
use crate::admin::{actions_blocked, take};
use crate::app::SqlrApp;

pub(super) struct DatabaseDrop {
    pub conn: String,
    pub database: String,
    pub statements: Vec<String>,
    pub options: ApplyOptions,
    pub what: String,
}

impl DatabaseDrop {
    pub fn start(&self, engine: &Engine) -> JobId {
        engine.apply_ddl(
            &SessionKey::meta(&self.conn),
            self.statements.clone(),
            self.options.clone(),
        )
    }
}

struct Terminate {
    /// One, or all those that are not sqlr's.
    sessions: Vec<SessionInfo>,
    again: bool,
}

pub(super) struct DatabaseDropDialog {
    request: DatabaseDrop,
    error: String,
    sessions: Option<Vec<SessionInfo>>,
    snapshot: Option<JobId>,
    action: Option<JobId>,
    /// The sessions to terminate after the one `action` is ending.
    queue: VecDeque<SessionInfo>,
    /// A session was terminated here: with none left, `error` is no longer true.
    ended: bool,
    message: Option<String>,
    ask: Option<Terminate>,
}

impl DatabaseDropDialog {
    fn new(engine: &Engine, request: DatabaseDrop, error: String) -> Self {
        let snapshot = Some(engine.admin_snapshot(&request.conn, AdminQuery::Sessions));
        Self {
            request,
            error,
            sessions: None,
            snapshot,
            action: None,
            queue: VecDeque::new(),
            ended: false,
            message: None,
            ask: None,
        }
    }

    fn refresh(&mut self, engine: &Engine) {
        self.sessions = None;
        self.snapshot = Some(engine.admin_snapshot(&self.request.conn, AdminQuery::Sessions));
    }

    fn poll(&mut self, engine: &Engine) {
        if let Some(outcome) = take(engine, &mut self.snapshot) {
            match outcome {
                JobOutcome::Admin(AdminSnapshot::Sessions(sessions)) => {
                    self.sessions = Some(
                        sessions
                            .into_iter()
                            .filter(|s| s.database.as_deref() == Some(&self.request.database))
                            .collect(),
                    );
                }
                JobOutcome::Failed(e) => self.message = Some(e.message),
                JobOutcome::Cancelled => self.message = Some("Session refresh cancelled".into()),
                _ => {}
            }
        }
        if let Some(outcome) = take(engine, &mut self.action) {
            match outcome {
                JobOutcome::Done => self.ended = true,
                // One that ended by itself meanwhile is no reason to leave the others.
                JobOutcome::Failed(e) => self.message = Some(e.message),
                JobOutcome::Cancelled => {
                    self.message = Some("Termination cancelled".into());
                    self.queue.clear();
                }
                _ => {}
            }
            self.terminate_next(engine);
            if self.action.is_none() {
                self.refresh(engine);
            }
        }
    }

    fn terminate_next(&mut self, engine: &Engine) {
        self.action = self.queue.pop_front().map(|session| {
            engine.admin_action(
                &self.request.conn,
                AdminAction::TerminateSession {
                    id: session.id,
                    started_ms: session.started_ms,
                },
            )
        });
    }

    fn close(&self, engine: &Engine) {
        for id in [self.snapshot, self.action].into_iter().flatten() {
            engine.cancel_job(id);
            engine.forget_job(id);
        }
    }

    fn confirm_termination(&mut self, ctx: &egui::Context, engine: &Engine) {
        let Some(ask) = &self.ask else {
            return;
        };
        let one = match ask.sessions.as_slice() {
            [one] => Some(one),
            _ => None,
        };
        let prompt = match one {
            Some(s) if ask.again => {
                format!("Session {} belongs to sqlr. Terminate it anyway?", s.id)
            }
            Some(s) => format!("Terminate session {}?", s.id),
            None => format!(
                "Terminate the {} sessions connected to {}?",
                ask.sessions.len(),
                self.request.database
            ),
        };
        let blocked = actions_blocked(engine, &self.request.conn, false);
        let response = theme::Dialog::new(
            ("drop_database_terminate", ask.again),
            theme::icons::WARNING,
            if one.is_some() {
                "Terminate session"
            } else {
                "Terminate sessions"
            },
        )
        .danger()
        .width(560.0)
        .show(ctx, |d| {
            d.body(|ui| {
                ui.label(&prompt);
                if let Some(session) = one {
                    ui.label(format!(
                        "User: {} · Database: {}",
                        session.user, self.request.database
                    ));
                }
                ui.add_space(Spacing::S);
                ui.label("This interrupts active work and rolls back open transactions.");
            });
            d.footer(|f| {
                let yes = f.danger(
                    if ask.again {
                        "Terminate it anyway"
                    } else if one.is_some() {
                        "Terminate"
                    } else {
                        "Terminate all"
                    },
                    blocked,
                );
                f.cancel();
                yes
            })
        });
        if !response.inner && !response.closed {
            return;
        }
        let yes = response.inner;
        let Some(mut ask) = self.ask.take() else {
            return;
        };
        if yes {
            if ask.sessions.iter().any(|s| s.own) && !ask.again {
                ask.again = true;
                self.ask = Some(ask);
            } else {
                self.message = None;
                self.queue = ask.sessions.into();
                self.terminate_next(engine);
            }
        }
    }
}

impl SqlrApp {
    pub(super) fn database_drop_failed(&mut self, request: DatabaseDrop, error: String) {
        if self
            .engine
            .admin_support(&request.conn)
            .is_some_and(|s| s.sessions)
        {
            if let Some(previous) = self.objects.blocked_database.take() {
                previous.close(&self.engine);
            }
            self.objects.blocked_database =
                Some(DatabaseDropDialog::new(&self.engine, request, error));
        } else {
            self.notify(error);
        }
    }

    pub(super) fn blocked_database_ui(&mut self, ctx: &egui::Context) {
        let Some(dialog) = &mut self.objects.blocked_database else {
            return;
        };
        dialog.poll(&self.engine);
        // Keep the recovery dialog state while a confirmation replaces it on screen.
        if dialog.ask.is_some() {
            dialog.confirm_termination(ctx, &self.engine);
            return;
        }
        let busy = dialog.snapshot.is_some() || dialog.action.is_some();
        let blocked = actions_blocked(&self.engine, &dialog.request.conn, false);
        let retry_blocked = actions_blocked(&self.engine, &dialog.request.conn, true).or(if busy {
            Some("Wait for the current operation")
        } else {
            None
        });
        let freed = dialog.ended && dialog.sessions.as_ref().is_some_and(|s| s.is_empty());
        let title = if dialog.sessions.as_ref().is_some_and(|s| !s.is_empty()) {
            "Database in use"
        } else if freed {
            "Database no longer in use"
        } else {
            "Could not drop database"
        };
        let mut terminate = None;
        let mut refresh = false;
        let mut retry = false;
        let response = theme::Dialog::new("blocked_database", theme::icons::DATABASE, title)
            .subtitle(&dialog.request.database)
            .width(740.0)
            .show(ctx, |d| {
                d.body(|ui| {
                    if !freed {
                        ui.colored_label(theme::palette(ui.ctx()).error, &dialog.error);
                    }
                    if let Some(message) = &dialog.message {
                        ui.add_space(Spacing::S);
                        ui.colored_label(theme::palette(ui.ctx()).error, message);
                    }
                    ui.add_space(Spacing::M);
                    if dialog.action.is_some() {
                        ui.label("Terminating session…");
                    } else if dialog.snapshot.is_some() {
                        ui.label("Loading server sessions…");
                    } else if let Some(sessions) = &dialog.sessions {
                        if freed {
                            ui.label("Its sessions are closed. You can drop it now.");
                        } else if sessions.is_empty() {
                            ui.label("No visible sessions are connected to this database. You can retry the drop.");
                        } else {
                            ui.label("These server sessions are connected to the database:");
                            ui.add_space(Spacing::S);
                            egui::Grid::new("database_blockers")
                                .striped(true)
                                .num_columns(5)
                                .min_col_width(60.0)
                                .spacing(egui::vec2(Spacing::M, Spacing::S))
                                .show(ui, |ui| {
                                    for label in ["PID / ID", "User", "Client", "State", ""] {
                                        ui.strong(label);
                                    }
                                    ui.end_row();
                                    for session in sessions {
                                        ui.label(&session.id);
                                        ui.label(&session.user);
                                        ui.label(session.client.as_deref().unwrap_or("Unknown"));
                                        ui.label(&session.state);
                                        ui.vertical(|ui| {
                                            ui.set_min_width(160.0);
                                            if session.own {
                                                ui.label("sqlr session");
                                            }
                                            let button = ui.add_enabled(
                                                blocked.is_none(),
                                                egui::Button::new(format!("Terminate session {}", session.id))
                                                    .wrap_mode(egui::TextWrapMode::Extend),
                                            );
                                            let button = if let Some(reason) = blocked {
                                                button.on_disabled_hover_text(reason)
                                            } else {
                                                button
                                            };
                                            if button.clicked() {
                                                terminate = Some(vec![session.clone()]);
                                            }
                                        });
                                        ui.end_row();
                                    }
                                });
                        }
                    }
                });
                d.footer(|f| {
                    refresh = f.secondary("Refresh", !busy);
                    // Those of sqlr are asked about one by one.
                    let others = dialog.sessions.iter().flatten().filter(|s| !s.own);
                    if others.clone().count() > 1
                        && f.secondary("Terminate all", !busy && blocked.is_none())
                    {
                        terminate = Some(others.cloned().collect());
                    }
                    retry = f.danger("Retry drop", retry_blocked);
                    f.cancel_as("Close");
                });
            });
        if let Some(sessions) = terminate {
            dialog.ask = Some(Terminate {
                sessions,
                again: false,
            });
        }
        if refresh {
            dialog.message = None;
            dialog.refresh(&self.engine);
        }
        if (response.closed || retry)
            && let Some(dialog) = self.objects.blocked_database.take()
        {
            dialog.close(&self.engine);
            if retry {
                let id = dialog.request.start(&self.engine);
                self.objects
                    .jobs
                    .push((id, ExplorerJob::DropDatabase(dialog.request)));
            }
        }
    }
}
