//! Production safeguards (§7.9): before a run, each statement is classified and the
//! connection profile decides whether to ask first.

use std::fmt::Write as _;

use egui::{Id, RichText};
use sqlr_core::{CommitMode, ConnectionProfile, SqlSyntax, StatementClass};
use sqlr_ui::RunRequest;

use crate::nosql::RedisCommand;
use sqlr_ui::theme::{self, Spacing};

use crate::app::SqlrApp;

/// Statements listed in a confirmation.
const LISTED: usize = 10;
/// Chars of each listed statement's first line.
const LINE_CHARS: usize = 100;

/// What runs once the user confirms.
#[derive(Clone, Debug)]
pub(crate) enum PendingKind {
    Single(RunRequest),
    Script(Vec<RunRequest>),
    /// A change from a Redis tab: an edit, a key deletion or a console line.
    Redis(RedisCommand),
    /// A run or an edit of a document tab, or an index change.
    Doc(crate::nosql::DocCommand),
}

/// A run waiting for "Run" or "Cancel".
#[derive(Clone, Debug)]
pub(crate) struct PendingRun {
    pub tab: u64,
    pub conn: String,
    pub kind: PendingKind,
    pub prompt: String,
    /// The statements the prompt is about, one line each.
    pub statements: Vec<String>,
}

/// The confirmation `statements` need on `conn_name` under `profile`, if any: the prompt
/// and the statements it is about.
pub(crate) fn confirmation(
    profile: &ConnectionProfile,
    conn_name: &str,
    syntax: &SqlSyntax,
    statements: &[&str],
) -> Option<(String, Vec<String>)> {
    let classes: Vec<StatementClass> = statements
        .iter()
        .map(|s| syntax.classify_script(s))
        .collect();
    confirmation_for(profile, conn_name, &classes, statements)
}

/// The confirmation a script needs under manual commit (`mode` is Manual or Smart) when it
/// holds statements that end the transaction by themselves: `COMMIT`, `ROLLBACK` or, when the
/// server commits before DDL (`ddl_commits`), a schema change. Asked every time, whether or
/// not a transaction is open; Auto mode never asks.
pub(crate) fn transaction_confirmation(
    mode: CommitMode,
    conn_name: &str,
    syntax: &SqlSyntax,
    ddl_commits: bool,
    statements: &[&str],
) -> Option<(String, Vec<String>)> {
    if mode == CommitMode::Auto {
        return None;
    }
    let ending: Vec<&str> = statements
        .iter()
        .copied()
        .filter(|s| syntax.ends_transaction(s, ddl_commits))
        .collect();
    if ending.is_empty() {
        return None;
    }
    let mode = if mode == CommitMode::Manual {
        "manual commit"
    } else {
        "smart commit"
    };
    // A typed COMMIT or ROLLBACK, or only schema changes the server commits before.
    let prompt = if ending.iter().any(|s| syntax.ends_transaction(s, false)) {
        let what = if statements.len() == 1 {
            "statement"
        } else {
            "script"
        };
        format!(
            "{conn_name} is in {mode} mode and this {what} ends the transaction by itself. \
             Run it anyway?"
        )
    } else {
        format!(
            "{conn_name} is in {mode} mode, but its server commits before a schema change. \
             The changes made so far in the transaction cannot be rolled back after it. \
             Run it anyway?"
        )
    };
    Some((prompt, lines(&ending)))
}

/// The question for the changes of a table's editor. The editor never drops its table: one
/// that `ALTER TABLE` cannot change (SQLite) is rebuilt, and dropping the old one is a step.
/// No statement names the columns that are left out (`deleted`), so the question does.
pub(crate) fn with_rebuild(mut prompt: String, deleted: &[String]) -> String {
    if !prompt.contains("DROP TABLE") {
        return prompt;
    }
    prompt.push_str(" The table is rebuilt: a new one takes its rows, then its place.");
    match deleted {
        [] => {}
        [one] => {
            let _ = write!(prompt, " Column {one} is deleted with its values.");
        }
        several => {
            let names = several.join(", ");
            let _ = write!(prompt, " Columns {names} are deleted with their values.");
        }
    }
    prompt
}

/// Like [`confirmation`], for statements already classified (by a driver that is not SQL).
pub(crate) fn confirmation_for(
    profile: &ConnectionProfile,
    conn_name: &str,
    classes: &[StatementClass],
    statements: &[&str],
) -> Option<(String, Vec<String>)> {
    if profile.confirm_destructive {
        let destructive: Vec<(usize, &String)> = classes
            .iter()
            .enumerate()
            .filter_map(|(i, c)| match c {
                StatementClass::Destructive(reason) => Some((i, reason)),
                _ => None,
            })
            .collect();
        if !destructive.is_empty() {
            let mut reasons: Vec<&str> = Vec::new();
            for (_, reason) in &destructive {
                if !reasons.contains(&reason.as_str()) {
                    reasons.push(reason);
                }
            }
            // A reason is a command ("DROP TABLE") or a sentence, by the driver.
            let prompt = format!(
                "Check this before it runs on {conn_name} ({} profile): {}.",
                profile.name.to_lowercase(),
                reasons.join("; ")
            );
            let listed: Vec<&str> = destructive.iter().map(|(i, _)| statements[*i]).collect();
            return Some((prompt, lines(&listed)));
        }
    }
    if profile.confirm_writes {
        let writes: Vec<&str> = classes
            .iter()
            .zip(statements)
            .filter(|(c, _)| c.modifies())
            .map(|(_, s)| *s)
            .collect();
        let n = writes.len();
        if n > 0 {
            let prompt = if n == 1 {
                format!("Run 1 statement that may modify data on {conn_name}?")
            } else {
                format!("Run {n} statements that may modify data on {conn_name}?")
            };
            return Some((prompt, lines(&writes)));
        }
    }
    None
}

/// Where a run goes: the connection, and the database the tab chose on it.
fn place(conn_name: &str, database: Option<&str>) -> String {
    match database.filter(|d| !d.is_empty()) {
        Some(database) => format!("{conn_name} · {database}"),
        None => conn_name.to_string(),
    }
}

/// A prompt above muted monospace lines (the statements a confirmation is about).
pub(crate) fn prompt_lines(ui: &mut egui::Ui, prompt: &str, lines: &[String]) {
    ui.label(prompt);
    ui.add_space(Spacing::S);
    let p = theme::palette(ui.ctx());
    for line in lines {
        ui.label(RichText::new(line).monospace().color(p.text_muted));
    }
}

/// How a confirmation looks: its header, buttons and width.
#[derive(Clone, Copy)]
pub(crate) struct ConfirmSpec<'a> {
    pub id: Id,
    pub icon: &'a str,
    /// Names the action and its object ("Delete connection", "Run on Northwind").
    pub title: &'a str,
    /// The confirming button, in the error color unless [`ConfirmSpec::harmless`].
    pub confirm: &'a str,
    pub dismiss: &'a str,
    pub width: f32,
    pub danger: bool,
}

impl<'a> ConfirmSpec<'a> {
    pub fn new(id: Id, icon: &'a str, title: &'a str, confirm: &'a str) -> Self {
        Self {
            id,
            icon,
            title,
            confirm,
            dismiss: "Cancel",
            width: 460.0,
            danger: true,
        }
    }

    /// For an action that only adds: nothing in the error color.
    pub fn harmless(mut self) -> Self {
        self.danger = false;
        self
    }

    pub fn dismiss(mut self, dismiss: &'a str) -> Self {
        self.dismiss = dismiss;
        self
    }

    pub fn width(mut self, width: f32) -> Self {
        self.width = width;
        self
    }
}

/// A confirmation in the shared dialog: `body`, then the dismiss button and a red `confirm`
/// button (the dismiss button holds the focus); `extra` adds secondary actions on the
/// footer's left. `Some(true)` once confirmed, `Some(false)` once dismissed (the button, ✕,
/// Escape or a click outside), `None` while open.
pub(crate) fn confirm_modal(
    ctx: &egui::Context,
    spec: ConfirmSpec<'_>,
    body: impl FnOnce(&mut egui::Ui),
    extra: impl FnOnce(&mut theme::DialogFooter),
) -> Option<bool> {
    let mut dialog = theme::Dialog::new(spec.id, spec.icon, spec.title)
        .width(spec.width)
        .dismiss_on_backdrop();
    if spec.danger {
        dialog = dialog.danger();
    }
    let response = dialog.show(ctx, |d| {
        d.body(body);
        d.footer(|f| {
            let confirmed = if spec.danger {
                f.danger(spec.confirm, None)
            } else {
                f.primary(spec.confirm, None)
            };
            f.cancel_as(spec.dismiss);
            extra(f);
            confirmed
        })
    });
    if response.inner {
        Some(true)
    } else if response.closed {
        Some(false)
    } else {
        None
    }
}

/// Each statement on one line, cut; at most `LISTED`, then how many more.
fn lines(statements: &[&str]) -> Vec<String> {
    let mut out: Vec<String> = statements
        .iter()
        .take(LISTED)
        .map(|s| sqlr_ui::first_line(&sqlr_core::statement_line(s), LINE_CHARS).into_owned())
        .collect();
    if statements.len() > LISTED {
        out.push(format!("…and {} more", statements.len() - LISTED));
    }
    out
}

impl SqlrApp {
    /// The confirmation a run of `kind` on tab `tab` needs, if the profile asks for one.
    pub(crate) fn needs_confirmation(
        &mut self,
        tab: u64,
        conn: &str,
        kind: &PendingKind,
    ) -> Option<PendingRun> {
        let cfg = self.connection(conn)?.clone();
        let profile = self.profile_for(&cfg);
        let tab_state = self.tab(tab)?;
        let syntax = tab_state.editor.syntax().clone();
        let name = place(&cfg.name, tab_state.database.as_deref());
        let sql: Vec<&str> = match kind {
            PendingKind::Single(t) => vec![t.sql.as_str()],
            PendingKind::Script(ts) => ts.iter().map(|t| t.sql.as_str()).collect(),
            // Redis commands are confirmed where they are issued (`run_redis_command`).
            PendingKind::Redis(_) => return None,
            // So are document commands (`run_doc_command`).
            PendingKind::Doc(_) => return None,
        };
        let session = self.engine.session(conn, Some(tab));
        let (mode, read_only) = self
            .engine
            .transaction(&session)
            .map_or((profile.commit_mode, profile.read_only), |tx| {
                (tx.mode, tx.read_only)
            });
        // A read-only session refuses every write: there is nothing to ask about it.
        let ddl_commits = !read_only
            && self
                .dialects
                .get(conn)
                .is_some_and(|d| d.ddl_commits_transaction());
        let ending = transaction_confirmation(mode, &name, &syntax, ddl_commits, &sql);
        let writes = if read_only {
            None
        } else {
            confirmation(&profile, &name, &syntax, &sql)
        };
        let (prompt, statements) = match (ending, writes) {
            (Some((p, mut lines)), Some((p2, lines2))) => {
                lines.extend(lines2);
                (format!("{p}\n\n{p2}"), lines)
            }
            (Some(ending), None) => ending,
            (None, Some(other)) => other,
            (None, None) => return None,
        };
        Some(PendingRun {
            tab,
            conn: conn.to_string(),
            kind: kind.clone(),
            prompt,
            statements,
        })
    }

    /// Draws the pending confirmation; "Run" starts the run.
    pub(crate) fn confirm_ui(&mut self, ctx: &egui::Context) {
        let Some(pending) = &self.confirm else {
            return;
        };
        let name = self
            .connection(&pending.conn)
            .map_or_else(|| pending.conn.clone(), |c| c.name.clone());
        let database = match pending.kind {
            PendingKind::Single(_) | PendingKind::Script(_) => self
                .dock
                .iter_all_tabs()
                .find(|(_, t)| t.key == pending.tab)
                .and_then(|(_, t)| t.database.as_deref()),
            PendingKind::Redis(_) | PendingKind::Doc(_) => None,
        };
        let title = format!("Run on {}", place(&name, database));
        let answer = confirm_modal(
            ctx,
            ConfirmSpec::new(Id::new("confirm_run"), theme::icons::RUN, &title, "Run").width(560.0),
            |ui| prompt_lines(ui, &pending.prompt, &pending.statements),
            |_| {},
        );
        let Some(run) = answer else {
            return;
        };
        let Some(pending) = self.confirm.take() else {
            return;
        };
        if run {
            match pending.kind {
                PendingKind::Single(target) => {
                    self.start_single(pending.tab, &pending.conn, target)
                }
                PendingKind::Script(targets) => {
                    self.start_script(pending.tab, &pending.conn, targets)
                }
                PendingKind::Redis(command) => self.apply_redis(command),
                PendingKind::Doc(command) => self.apply_doc(pending.tab, command),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn production() -> ConnectionProfile {
        ConnectionProfile::builtins().remove(2)
    }

    #[test]
    fn a_table_rebuild_is_said() {
        let drop = "This will DROP TABLE on db (production profile).".to_string();
        assert_eq!(
            with_rebuild(drop.clone(), &[]),
            format!("{drop} The table is rebuilt: a new one takes its rows, then its place.")
        );
        let told = |names: &[&str]| {
            let names: Vec<String> = names.iter().map(|n| n.to_string()).collect();
            with_rebuild(drop.clone(), &names)
        };
        assert!(told(&["note"]).ends_with(" Column note is deleted with its values."));
        assert!(told(&["a", "b"]).ends_with(" Columns a, b are deleted with their values."));
        let other = "This will DROP COLUMN on db (production profile).".to_string();
        assert_eq!(with_rebuild(other.clone(), &["note".into()]), other);
    }

    #[test]
    fn destructive_first_then_writes() {
        let syntax = SqlSyntax::ansi();
        let (prompt, listed) =
            confirmation(&production(), "db", &syntax, &["select 1", "drop table t"]).unwrap();
        assert_eq!(
            prompt,
            "Check this before it runs on db (production profile): DROP TABLE."
        );
        assert_eq!(listed, ["drop table t"]);
        // Every kind of statement is named, once.
        let (prompt, _) = confirmation(
            &production(),
            &place("db", Some("copy")),
            &syntax,
            &["delete from a", "drop table t", "drop table u"],
        )
        .unwrap();
        assert_eq!(
            prompt,
            "Check this before it runs on db · copy (production profile): DELETE without WHERE; DROP TABLE."
        );
        let (prompt, listed) = confirmation(
            &production(),
            "db",
            &syntax,
            &[
                "insert into t values (1)",
                "select 1",
                "update t set a = 1 where b",
            ],
        )
        .unwrap();
        assert_eq!(prompt, "Run 2 statements that may modify data on db?");
        assert_eq!(listed.len(), 2);
        assert!(confirmation(&production(), "db", &syntax, &["select 1"]).is_none());
    }

    #[test]
    fn development_asks_only_before_destruction() {
        let dev = ConnectionProfile::development();
        let syntax = SqlSyntax::ansi();
        assert!(confirmation(&dev, "db", &syntax, &["insert into t values (1)"]).is_none());
        assert!(confirmation(&dev, "db", &syntax, &["truncate t"]).is_some());
        let quiet = ConnectionProfile {
            confirm_destructive: false,
            ..dev
        };
        assert!(confirmation(&quiet, "db", &syntax, &["truncate t"]).is_none());
    }

    #[test]
    fn a_batch_is_confirmed_as_a_whole() {
        let syntax = SqlSyntax::ansi();
        let dev = ConnectionProfile::development();
        let (prompt, listed) = confirmation(
            &dev,
            "db",
            &syntax,
            &[
                "select 1\ndelete from t",
                "select 2\nbegin delete from t end",
            ],
        )
        .unwrap();
        assert!(prompt.contains("batch"), "{prompt}");
        assert_eq!(listed.len(), 2);
        // A single, harmless statement is still not confirmed.
        assert!(confirmation(&dev, "db", &syntax, &["select 1"]).is_none());
    }

    #[test]
    fn manual_and_smart_ask_before_a_script_ends_the_transaction() {
        let syntax = SqlSyntax::ansi();
        let script = ["insert into t values (1)", "commit"];
        for mode in [CommitMode::Manual, CommitMode::Smart] {
            let (prompt, listed) =
                transaction_confirmation(mode, "db", &syntax, false, &script).unwrap();
            assert!(prompt.contains("ends the transaction"), "{prompt}");
            assert_eq!(listed, ["commit"]);
        }
        assert!(
            transaction_confirmation(CommitMode::Auto, "db", &syntax, false, &script).is_none()
        );
        assert!(
            transaction_confirmation(CommitMode::Manual, "db", &syntax, false, &["select 1"])
                .is_none()
        );
        // DDL counts only where the server commits before it.
        let ddl = ["create table t (a int)"];
        assert!(transaction_confirmation(CommitMode::Manual, "db", &syntax, false, &ddl).is_none());
        assert!(transaction_confirmation(CommitMode::Manual, "db", &syntax, true, &ddl).is_some());
    }

    #[test]
    fn long_scripts_are_summarized() {
        let many: Vec<String> = (0..12)
            .map(|i| format!("insert into t values ({i})"))
            .collect();
        let refs: Vec<&str> = many.iter().map(String::as_str).collect();
        let (_, listed) = confirmation(&production(), "db", &SqlSyntax::ansi(), &refs).unwrap();
        assert_eq!(listed.len(), LISTED + 1);
        assert_eq!(listed.last().unwrap(), "…and 2 more");
    }
}
