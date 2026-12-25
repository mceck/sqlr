//! The explorer's native dump and restore dialogs (spec §8.5): the options,
//! the command's log, progress and cancellation.
//!
//! The engine runs the tools; this module only collects the options and a path.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use egui::{ComboBox, DragValue, RichText, TextEdit, vec2};
use sqlr_core::{
    ArchiveInfo, ArchiveKind, DumpFormat, DumpOptions, NodePath, RestoreOptions, ToolFix, ToolJob,
    diagnose_tool_failure,
};
use sqlr_engine::{Engine, JobId, JobOutcome, JobProgress};
use sqlr_ui::theme::{self, Spacing};

use crate::app::SqlrApp;
use crate::background::{Background, JobDialog, RUN_IN_BACKGROUND, Step};
use crate::job_failure::JobFailure;
use crate::transfer_dialogs::{FileAsk, suggested_name};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DumpKind {
    Postgres,
    Mysql,
    Sqlite,
    Mongo,
}

impl DumpKind {
    fn driver(self) -> &'static str {
        match self {
            DumpKind::Postgres => "postgres",
            DumpKind::Mysql => "mysql",
            DumpKind::Sqlite => "sqlite",
            DumpKind::Mongo => "mongodb",
        }
    }

    fn of(driver: &str) -> Option<Self> {
        match driver {
            "postgres" => Some(DumpKind::Postgres),
            "mysql" => Some(DumpKind::Mysql),
            "sqlite" => Some(DumpKind::Sqlite),
            "mongodb" => Some(DumpKind::Mongo),
            _ => None,
        }
    }

    fn formats(self) -> &'static [DumpFormat] {
        match self {
            DumpKind::Postgres => &[
                DumpFormat::Plain,
                DumpFormat::Custom,
                DumpFormat::Tar,
                DumpFormat::Directory,
            ],
            DumpKind::Mysql => &[DumpFormat::MysqlSql],
            DumpKind::Sqlite => &[DumpFormat::Plain, DumpFormat::SqliteBinary],
            DumpKind::Mongo => &[DumpFormat::MongoArchive, DumpFormat::MongoDirectory],
        }
    }

    fn format_label(self, format: DumpFormat) -> &'static str {
        match format {
            DumpFormat::Plain => "SQL script",
            DumpFormat::Custom => "Custom archive",
            DumpFormat::Tar => "Tar archive",
            DumpFormat::Directory => "Directory (parallel)",
            DumpFormat::MysqlSql => "SQL script",
            DumpFormat::SqliteBinary => "Copy of the database file",
            DumpFormat::MongoArchive => "Archive file",
            DumpFormat::MongoDirectory => "Directory of BSON files",
        }
    }
}

/// The state of a dump or restore dialog, including its running job.
struct ToolDialog {
    conn: String,
    conn_name: String,
    database: String,
    kind: DumpKind,
    path: String,
    ask: Option<FileAsk>,
    job: Option<JobId>,
    progress: JobProgress,
    /// What `progress` counts toward, when the job knows.
    total: Option<u64>,
    log: Vec<String>,
    outcome: Option<Result<String, JobFailure>>,
    /// What stopping the job leaves behind.
    left: String,
    /// The outcome has just come: bring it into view.
    news: bool,
    /// When Stop was pressed: the button that starts the job takes its place.
    stopped_at: Option<Instant>,
    background: Background,
}

/// A second click this soon after Stop is the same gesture, not a new start.
const DOUBLE_CLICK: Duration = Duration::from_millis(600);

impl ToolDialog {
    fn new(conn: &str, conn_name: &str, database: &str, kind: DumpKind) -> Self {
        Self {
            conn: conn.to_string(),
            conn_name: conn_name.to_string(),
            database: database.to_string(),
            kind,
            path: String::new(),
            ask: None,
            job: None,
            progress: JobProgress::default(),
            total: None,
            log: Vec::new(),
            outcome: None,
            left: String::new(),
            news: false,
            stopped_at: None,
            background: Background::default(),
        }
    }

    /// Polls the running job: keeps its log and turns its outcome into a message.
    fn poll(&mut self, engine: &Engine) {
        let Some(id) = self.job else {
            return;
        };
        let Some(state) = engine.job(id) else {
            self.job = None;
            self.outcome = Some(Err(JobFailure::Disappeared));
            self.news = true;
            return;
        };
        self.progress = state.progress;
        self.total = state.total;
        self.log = state.log.clone();
        let Some(outcome) = state.outcome else {
            return;
        };
        engine.forget_job(id);
        self.job = None;
        self.news = true;
        self.outcome = Some(match outcome {
            JobOutcome::Dumped { path } => Ok(format!("Dumped to {}", path.display())),
            JobOutcome::Restored { path } => Ok(format!("Restored from {}", path.display())),
            JobOutcome::Failed(e) => Err(e.into()),
            JobOutcome::Cancelled => Err(JobFailure::Cancelled(self.left.clone())),
            _ => Ok("Done".into()),
        });
    }

    fn running(&self) -> bool {
        self.job.is_some()
    }

    fn progress_text(&self) -> String {
        let done = if self.progress.bytes > 0 {
            format!("{} processed", human_bytes(self.progress.bytes))
        } else if self.progress.rows > 0 {
            format!("{} log lines", self.progress.rows)
        } else {
            "Working…".into()
        };
        match self.fraction() {
            Some(fraction) => format!("{:.0}% · {done}", fraction * 100.0),
            None => done,
        }
    }

    /// How far the job is, when it knows its total: bytes when it reports bytes, its
    /// counted lines (archive items, SQLite pages) otherwise.
    fn fraction(&self) -> Option<f32> {
        let total = self.total.filter(|t| *t > 0)?;
        let done = if self.progress.bytes > 0 {
            self.progress.bytes
        } else {
            self.progress.rows
        };
        Some((done as f64 / total as f64).min(1.0) as f32)
    }

    fn progress_ui(&self, ui: &mut egui::Ui) {
        if !self.running() {
            return;
        }
        if let Some(fraction) = self.fraction() {
            ui.add_space(Spacing::S);
            ui.add(
                egui::ProgressBar::new(fraction)
                    .show_percentage()
                    .desired_width(ui.available_width()),
            );
        }
    }

    /// Why the run button is disabled: `missing_file` when no file is chosen.
    fn blocked(&self, missing_file: &'static str, both: bool) -> Option<&'static str> {
        if self.path.trim().is_empty() {
            Some(missing_file)
        } else if both {
            Some("Choose Schema only or Data only, not both")
        } else {
            None
        }
    }

    /// The shared footer: progress and a stop button while
    /// the job runs, otherwise Cancel and the `verb` primary. `true` when it was clicked.
    fn footer(
        &mut self,
        f: &mut theme::DialogFooter,
        engine: &Engine,
        verb: &str,
        blocked: Option<&str>,
        danger: bool,
    ) -> bool {
        if let Some(id) = self.job {
            f.left().spinner();
            f.left().label(self.progress_text());
            if f.button(&format!("Stop {}", verb.to_lowercase()), true) {
                engine.cancel_job(id);
                self.stopped_at = Some(Instant::now());
            }
            f.cancel_as(RUN_IN_BACKGROUND);
            return false;
        }
        let same_gesture = self
            .stopped_at
            .is_some_and(|at| at.elapsed() < DOUBLE_CLICK);
        let run = if danger {
            f.danger(verb, blocked)
        } else {
            f.primary(verb, blocked)
        };
        f.cancel_as(if self.outcome.is_some() {
            "Close"
        } else {
            "Cancel"
        });
        run && !same_gesture
    }

    fn log_ui(&self, ui: &mut egui::Ui) {
        if self.log.is_empty() {
            return;
        }
        let text = self.log.join("\n");
        ui.add_space(Spacing::S);
        ui.horizontal(|ui| {
            ui.label(RichText::new("Log").strong());
            if ui
                .small_button("Copy log")
                .on_hover_text("Copy the whole log to the clipboard")
                .clicked()
            {
                ui.ctx().copy_text(text.clone());
            }
        });
        egui::ScrollArea::vertical()
            .max_height(190.0)
            .stick_to_bottom(true)
            .show(ui, |ui| {
                // A read-only text field: the user can select and copy part of the log.
                ui.add(
                    TextEdit::multiline(&mut text.as_str())
                        .code_editor()
                        .frame(egui::Frame::NONE)
                        .desired_width(f32::INFINITY),
                );
            });
    }

    /// Scrolls to what was drawn since `top` once, when an outcome has just come: below the
    /// options it would go unseen in a small window.
    fn reveal(&mut self, ui: &egui::Ui, top: egui::Pos2) {
        if std::mem::take(&mut self.news) {
            let bottom = ui.cursor().min + vec2(0.0, Spacing::XL);
            ui.scroll_to_rect(egui::Rect::from_min_max(top, bottom), None);
        }
    }

    fn outcome_ui(&self, ui: &mut egui::Ui) {
        let Some(outcome) = &self.outcome else {
            return;
        };
        ui.add_space(Spacing::S);
        match outcome {
            Ok(message) => {
                ui.colored_label(theme::palette(ui.ctx()).success, message);
            }
            Err(failure) => {
                ui.colored_label(
                    failure.color(&theme::palette(ui.ctx())),
                    failure.to_string(),
                );
                if let JobFailure::Failed(error) = failure
                    && let Some(hint) = &error.hint
                {
                    theme::hint(ui, hint);
                }
            }
        }
    }
}

fn contents(ui: &mut egui::Ui, schema: &mut bool, data: &mut bool) {
    let mut choice = if *schema {
        1
    } else if *data {
        2
    } else {
        0
    };
    for (value, label) in [
        (0, "Everything"),
        (1, "Schema only (no rows)"),
        (2, "Data only (no definitions)"),
    ] {
        if ui.radio_value(&mut choice, value, label).changed() {
            *schema = choice == 1;
            *data = choice == 2;
        }
    }
}

/// One group of options: its name in a left column, its controls stacked on the right.
fn option_group(ui: &mut egui::Ui, name: &str, add: impl FnOnce(&mut egui::Ui)) {
    ui.add_space(Spacing::S);
    ui.horizontal_top(|ui| {
        ui.allocate_ui_with_layout(
            vec2(110.0, ui.spacing().interact_size.y),
            egui::Layout::left_to_right(egui::Align::Center),
            |ui| {
                ui.set_min_width(110.0);
                ui.label(RichText::new(name).color(theme::palette(ui.ctx()).text_muted));
            },
        );
        ui.vertical(|ui| {
            ui.spacing_mut().item_spacing.y = Spacing::XS;
            add(ui);
        });
    });
}

/// An option that only applies when the one above it is on: indented and enabled with it.
fn dependent(ui: &mut egui::Ui, enabled: bool, add: impl FnOnce(&mut egui::Ui)) {
    ui.horizontal(|ui| {
        ui.add_space(22.0);
        ui.add_enabled_ui(enabled, add);
    });
}

/// The program to run instead of the one that is found, and what to add to its command line.
fn tool_fields(ui: &mut egui::Ui, executable: &mut String, extra_args: &mut String) {
    egui::Grid::new("tool_fields")
        .num_columns(2)
        .spacing([Spacing::L, Spacing::S])
        .show(ui, |ui| {
            ui.label("Executable");
            ui.add(
                TextEdit::singleline(executable)
                    .desired_width(400.0)
                    .hint_text("Found automatically"),
            )
            .on_hover_text("Empty searches PATH, Homebrew, Postgres.app and /usr/local/bin");
            ui.end_row();
            ui.label("Extra arguments");
            ui.add(
                TextEdit::singleline(extra_args)
                    .desired_width(400.0)
                    .hint_text("Optional"),
            )
            .on_hover_text("Arguments are shown in the log: do not put passwords here.");
            ui.end_row();
        });
}

/// A text field for the encoding, empty meaning the server's.
fn encoding_field(ui: &mut egui::Ui, encoding: &mut Option<String>) {
    let mut text = encoding.clone().unwrap_or_default();
    if ui
        .add(
            TextEdit::singleline(&mut text)
                .hint_text("Server default (UTF-8)")
                .desired_width(200.0),
        )
        .changed()
    {
        *encoding = (!text.trim().is_empty()).then_some(text);
    }
}

fn confirm_tool(
    ctx: &egui::Context,
    state: &ToolDialog,
    restore: bool,
    warning: &str,
) -> Option<bool> {
    let title = if restore {
        "Confirm restore"
    } else {
        "Confirm backup with DROP statements"
    };
    let primary = if restore {
        "Restore now"
    } else {
        "Create backup"
    };
    let spec = crate::confirm::ConfirmSpec::new(
        egui::Id::new(("confirm_database_tool", restore)),
        theme::icons::WARNING,
        title,
        primary,
    );
    crate::confirm::confirm_modal(
        ctx,
        spec,
        |ui| {
            ui.label(format!(
                "Database: {} on {}",
                state.database, state.conn_name
            ));
            ui.label(format!("File: {}", state.path));
            ui.colored_label(theme::palette(ui.ctx()).error, warning);
        },
        |_| {},
    )
}

/// The "Dump database…" dialog.
pub(crate) struct DumpDialog {
    state: ToolDialog,
    options: DumpOptions,
    confirming: bool,
    /// The dump stopped at a file already there: asks whether to replace it.
    replacing: bool,
    /// The path the save dialog returned: the system asked about replacing it.
    agreed: Option<String>,
}

impl JobDialog for DumpDialog {
    fn background(&mut self) -> &mut Background {
        &mut self.state.background
    }

    fn running_job(&self) -> Option<(JobId, String)> {
        self.state.job.map(|id| (id, self.name()))
    }
}

impl DumpDialog {
    /// A dialog that follows `job` as its running dump.
    #[cfg(test)]
    pub(crate) fn with_job(conn: &str, database: &str, job: JobId) -> Self {
        let mut dialog = Self::new(conn, conn, database, "postgres").expect("a dump tool");
        dialog.state.job = Some(job);
        dialog
    }

    fn name(&self) -> String {
        format!("Dump of {}", self.state.database)
    }

    pub fn new(conn: &str, conn_name: &str, database: &str, driver: &str) -> Option<Self> {
        let kind = DumpKind::of(driver)?;
        let format = kind.formats()[0];
        Some(Self {
            state: ToolDialog::new(conn, conn_name, database, kind),
            options: DumpOptions {
                format,
                ..Default::default()
            },
            confirming: false,
            replacing: false,
            agreed: None,
        })
    }

    /// Returns `false` once the dialog should close.
    pub fn show(&mut self, ctx: &egui::Context, engine: &Engine, answer: Option<&PathBuf>) -> bool {
        if let Some(id) = self.state.job
            && let Some(JobOutcome::TargetExists { .. }) = engine.job(id).and_then(|j| j.outcome)
        {
            engine.forget_job(id);
            self.state.job = None;
            self.replacing = true;
            // The question needs the dialog, wherever the job was.
            self.state.background = Background::default();
        }
        self.state.poll(engine);
        let name = self.name();
        match self.state.background.step(
            ctx,
            &name,
            self.state.job.is_some(),
            self.state.outcome.as_ref(),
        ) {
            Step::Draw => {}
            Step::Hidden => return true,
            Step::Close => return false,
        }
        if let Some(ask) = &mut self.state.ask {
            match ask.poll(ctx) {
                None => {}
                Some(None) => self.state.ask = None,
                Some(Some(path)) => {
                    self.state.ask = None;
                    self.state.path = path.display().to_string();
                    self.agreed = Some(self.state.path.clone());
                }
            }
        }
        let title = format!("Dump {}", self.state.database);
        let subtitle = format!(
            "Back up {} on {} to a file or archive",
            self.state.database, self.state.conn_name
        );
        let response = theme::Dialog::new("dump_dialog", theme::icons::EXPORT, &title)
            .subtitle(&subtitle)
            .width(680.0)
            .show(ctx, |d| {
                d.body(|ui| self.body(ui, answer));
                let blocked = self.state.blocked(
                    "Choose where to save the backup",
                    self.options.schema_only && self.options.data_only,
                );
                d.footer(|f| {
                    if self
                        .state
                        .footer(f, engine, "Dump", blocked, self.options.clean)
                    {
                        if self.options.clean {
                            self.confirming = true;
                        } else {
                            self.start(engine, false);
                        }
                    }
                });
            });
        if self.replacing {
            let answer = crate::confirm::confirm_modal(
                ctx,
                crate::confirm::ConfirmSpec::new(
                    egui::Id::new("dump_replaces_file"),
                    theme::icons::WARNING,
                    "Replace the file?",
                    "Replace",
                ),
                |ui| {
                    ui.label(format!("{} already exists.", self.state.path.trim()));
                    ui.colored_label(
                        theme::palette(ui.ctx()).error,
                        "The dump replaces it, and what it holds now is lost.",
                    );
                },
                |_| {},
            );
            if let Some(confirmed) = answer {
                self.replacing = false;
                if confirmed {
                    self.start(engine, true);
                }
            }
        }
        if self.confirming {
            let answer = confirm_tool(
                ctx,
                &self.state,
                false,
                "This backup includes DROP statements that delete objects when restored.",
            );
            if let Some(confirmed) = answer {
                self.confirming = false;
                if confirmed {
                    self.start(engine, false);
                }
            }
        }
        !response.closed || self.state.background.hide(self.state.job.is_some())
    }

    /// The extension of the suggested file name: a compressed MongoDB archive is `.gz`.
    fn suggested_extension(&self) -> &'static str {
        if self.options.format == DumpFormat::MongoArchive && self.options.mongo_gzip {
            "archive.gz"
        } else {
            self.options.format.extension()
        }
    }

    /// `replace`: the person agreed to lose the file at the target.
    fn start(&mut self, engine: &Engine, replace: bool) {
        let path = PathBuf::from(self.state.path.trim());
        // What the save dialog asked holds for one dump: the next one finds its result.
        let agreed = self.agreed.take().is_some_and(|p| p == self.state.path);
        let id = engine.run_dump(
            &self.state.conn,
            &self.state.database,
            DumpOptions {
                replace: replace || agreed,
                ..self.options.clone()
            },
            path,
        );
        self.state.job = Some(id);
        self.state.left = "no file was written".into();
        self.state.log.clear();
        self.state.outcome = None;
    }

    /// Changes the format, and the chosen file's extension with it: a custom archive would
    /// otherwise take the name of the script written a moment ago, and replace it.
    fn set_format(&mut self, format: DumpFormat) {
        let before = format!(".{}", self.suggested_extension());
        self.options.format = format;
        if let Some(stem) = self.state.path.trim_end().strip_suffix(&before) {
            self.state.path = format!("{stem}.{}", self.suggested_extension());
        }
    }

    fn body(&mut self, ui: &mut egui::Ui, answer: Option<&PathBuf>) {
        ui.label(
            RichText::new(
                if self.state.kind == DumpKind::Sqlite { "Back up the SQLite database to a SQL script or a consistent copy of its file." } else { "Back up the database with its native tool. Passwords are never included in command-line arguments." },
            )
            .small()
            .color(theme::palette(ui.ctx()).text_muted),
        );
        ui.add_space(Spacing::M);

        let mut format = self.options.format;
        let kind = self.state.kind;
        option_group(ui, "Format", |ui| {
            ComboBox::from_id_salt("dump_format")
                .selected_text(kind.format_label(format))
                .width(200.0)
                .show_ui(ui, |ui| {
                    for candidate in kind.formats() {
                        ui.selectable_value(&mut format, *candidate, kind.format_label(*candidate));
                    }
                });
        });
        let running = self.state.running();
        if format != self.options.format && !running {
            self.set_format(format);
        }

        let mut browse = false;
        option_group(ui, "Save to", |ui| {
            ui.horizontal(|ui| {
                ui.add_enabled(
                    !running,
                    TextEdit::singleline(&mut self.state.path)
                        .desired_width((ui.available_width() - 90.0).max(80.0))
                        .hint_text("Choose where to save the backup…"),
                );
                browse = ui
                    .add_enabled(!running, egui::Button::new("Browse…"))
                    .clicked();
            });
        });
        if browse {
            let name = suggested_name(&self.state.database, self.suggested_extension());
            self.state.ask = Some(FileAsk::save(answer, "Dump to", &name));
        }
        if self.options.format == DumpFormat::Directory {
            ui.label(
                RichText::new(
                    "The directory is created by pg_dump; it must not exist or be empty.",
                )
                .small()
                .color(theme::palette(ui.ctx()).text_muted),
            );
        }

        ui.add_space(Spacing::L);
        theme::section_title(ui, "Backup options");
        ui.add_space(Spacing::S);
        match self.state.kind {
            DumpKind::Postgres => self.postgres_options(ui),
            DumpKind::Mysql => self.mysql_options(ui),
            DumpKind::Sqlite => self.sqlite_options(ui),
            DumpKind::Mongo => self.mongo_options(ui),
        }
        self.advanced(ui);
        self.state.log_ui(ui);
        let top = ui.cursor().min;
        self.state.outcome_ui(ui);
        self.state.reveal(ui, top);
    }

    fn postgres_options(&mut self, ui: &mut egui::Ui) {
        let error = theme::palette(ui.ctx()).error;
        option_group(ui, "Contents", |ui| {
            contents(
                ui,
                &mut self.options.schema_only,
                &mut self.options.data_only,
            );
        });
        option_group(ui, "Statements", |ui| {
            ui.checkbox(
                &mut self.options.clean,
                RichText::new("Add DROP statements").color(error),
            )
            .on_hover_text("Restoring the backup drops each object before creating it again");
            let clean = self.options.clean;
            dependent(ui, clean, |ui| {
                ui.checkbox(&mut self.options.if_exists, "Use IF EXISTS")
                    .on_hover_text("The DROP statements skip objects that do not exist");
            });
            ui.checkbox(&mut self.options.create, "Include CREATE DATABASE");
        });
        option_group(ui, "Ownership", |ui| {
            ui.checkbox(&mut self.options.no_owner, "Leave out owners")
                .on_hover_text("No ALTER … OWNER: restored objects belong to whoever restores");
            ui.checkbox(&mut self.options.no_privileges, "Leave out privileges")
                .on_hover_text("No GRANT or REVOKE statements");
        });
        option_group(ui, "Encoding", |ui| {
            encoding_field(ui, &mut self.options.encoding);
        });
        let compressed = self.options.format == DumpFormat::Custom
            || self.options.format == DumpFormat::Directory;
        if compressed {
            option_group(ui, "Compression", |ui| {
                ui.horizontal(|ui| {
                    let mut enabled = self.options.compression.is_some();
                    ui.checkbox(&mut enabled, "Set the level").on_hover_text(
                        "From 0, no compression, to 9, the smallest and slowest. When off, \
                         pg_dump chooses.",
                    );
                    let mut level = self.options.compression.unwrap_or(6);
                    if enabled {
                        ui.add(DragValue::new(&mut level).range(0..=9));
                    }
                    self.options.compression = enabled.then_some(level);
                });
            });
        }
        if self.options.format == DumpFormat::Directory {
            option_group(ui, "Parallel jobs", |ui| {
                let mut jobs = self.options.jobs.unwrap_or(1);
                if ui.add(DragValue::new(&mut jobs).range(1..=64)).changed() {
                    self.options.jobs = Some(jobs);
                }
            });
        }
    }

    fn mysql_options(&mut self, ui: &mut egui::Ui) {
        let error = theme::palette(ui.ctx()).error;
        option_group(ui, "Contents", |ui| {
            contents(
                ui,
                &mut self.options.schema_only,
                &mut self.options.data_only,
            );
        });
        option_group(ui, "Statements", |ui| {
            ui.checkbox(
                &mut self.options.clean,
                RichText::new("Add DROP statements").color(error),
            )
            .on_hover_text("Restoring the backup drops each table before creating it again");
            ui.checkbox(&mut self.options.create, "Include CREATE DATABASE");
        });
        option_group(ui, "Objects", |ui| {
            ui.checkbox(&mut self.options.mysql_routines, "Routines");
            ui.checkbox(&mut self.options.mysql_events, "Events");
            ui.checkbox(&mut self.options.mysql_triggers, "Triggers");
        });
        option_group(ui, "Consistency", |ui| {
            ui.checkbox(
                &mut self.options.mysql_single_transaction,
                "Consistent snapshot",
            )
            .on_hover_text(
                "Reads every transactional (InnoDB) table as of one moment, without locking",
            );
        });
        option_group(ui, "Encoding", |ui| {
            encoding_field(ui, &mut self.options.encoding);
        });
    }

    fn mongo_options(&mut self, ui: &mut egui::Ui) {
        option_group(ui, "Output", |ui| {
            ui.checkbox(&mut self.options.mongo_gzip, "Compress with gzip");
        });
    }

    fn sqlite_options(&mut self, ui: &mut egui::Ui) {
        if self.options.format == DumpFormat::SqliteBinary {
            theme::hint(
                ui,
                "Writes a consistent copy of the database file, even while it is in use.",
            );
            return;
        }
        option_group(ui, "Contents", |ui| {
            ui.checkbox(&mut self.options.schema_only, "Schema only (no rows)");
        });
    }

    fn advanced(&mut self, ui: &mut egui::Ui) {
        let header = egui::CollapsingHeader::new("Advanced").id_salt("dump_advanced");
        theme::collapsing(ui, header, |ui| {
            tool_fields(
                ui,
                &mut self.options.executable,
                &mut self.options.extra_args,
            );
        });
    }
}

/// The "Restore database…" dialog.
pub(crate) struct RestoreDialog {
    state: ToolDialog,
    options: RestoreOptions,
    confirming: bool,
    /// What the engine found in the chosen file.
    archive: Option<ProbedArchive>,
    /// A Retry fix the user clicked, applied on the next frame.
    retry: Option<ToolFix>,
    /// The path being typed and when it last changed: the probe waits until it settles.
    typed: Option<(String, Instant)>,
    /// Just opened: the file is the first thing to give.
    opened: bool,
}

/// How long the path must stay unchanged before the engine probes it, so typing a path
/// does not start a probe per keystroke.
const PROBE_SETTLE: Duration = Duration::from_millis(300);

/// The engine's answer about one path: the probe job while it runs, then the Archive info
/// or why the file could not be read.
struct ProbedArchive {
    path: String,
    job: Option<JobId>,
    info: Option<ArchiveInfo>,
    error: Option<String>,
}

impl JobDialog for RestoreDialog {
    fn background(&mut self) -> &mut Background {
        &mut self.state.background
    }

    fn running_job(&self) -> Option<(JobId, String)> {
        self.state.job.map(|id| (id, self.name()))
    }
}

impl RestoreDialog {
    fn name(&self) -> String {
        format!("Restore of {}", self.state.database)
    }

    pub fn new(conn: &str, conn_name: &str, database: &str, driver: &str) -> Option<Self> {
        let kind = DumpKind::of(driver)?;
        Some(Self {
            state: ToolDialog::new(conn, conn_name, database, kind),
            options: RestoreOptions::default(),
            confirming: false,
            archive: None,
            retry: None,
            typed: None,
            opened: true,
        })
    }

    /// Asks the engine what the chosen file holds whenever the path changes, and collects
    /// the answer.
    fn poll_archive(&mut self, ctx: &egui::Context, engine: &Engine) {
        let path = self.state.path.trim();
        if path.is_empty() {
            if let Some(job) = self.archive.take().and_then(|a| a.job) {
                engine.forget_job(job);
            }
            self.typed = None;
            return;
        }
        if self.archive.as_ref().is_none_or(|a| a.path != path) {
            let now = Instant::now();
            match &self.typed {
                Some((typed, since)) if typed == path => {
                    if now.duration_since(*since) < PROBE_SETTLE {
                        ctx.request_repaint_after(PROBE_SETTLE);
                        return;
                    }
                }
                _ => {
                    self.typed = Some((path.to_string(), now));
                    ctx.request_repaint_after(PROBE_SETTLE);
                    return;
                }
            }
            if let Some(job) = self.archive.take().and_then(|a| a.job) {
                engine.forget_job(job);
            }
            self.archive = Some(ProbedArchive {
                path: path.to_string(),
                job: Some(engine.probe_archive(PathBuf::from(path))),
                info: None,
                error: None,
            });
        }
        let Some(archive) = &mut self.archive else {
            return;
        };
        let Some(id) = archive.job else {
            return;
        };
        let Some(outcome) = engine.job(id).and_then(|state| state.outcome) else {
            return;
        };
        engine.forget_job(id);
        archive.job = None;
        match outcome {
            JobOutcome::ArchiveProbed(info) => archive.info = Some(info),
            JobOutcome::Failed(e) => archive.error = Some(e.message),
            _ => {}
        }
    }

    /// The Archive info of the current path, once the engine answered.
    fn detected(&self) -> Option<&ArchiveInfo> {
        self.archive
            .as_ref()
            .filter(|a| a.path == self.state.path.trim())
            .and_then(|a| a.info.as_ref())
    }

    /// The detected kind, or until the engine answers, the kind the extension suggests.
    fn archive_kind(&self) -> ArchiveKind {
        if let Some(info) = self.detected() {
            return info.kind;
        }
        let full = self.state.path.trim().to_ascii_lowercase();
        let path = full.strip_suffix(".gz").unwrap_or(&full);
        match self.state.kind {
            DumpKind::Mysql => ArchiveKind::Sql,
            DumpKind::Sqlite if path.ends_with(".sql") => ArchiveKind::Sql,
            DumpKind::Sqlite => ArchiveKind::SqliteDatabase,
            DumpKind::Postgres if path.ends_with(".sql") => ArchiveKind::Sql,
            DumpKind::Postgres if path.ends_with(".tar") => ArchiveKind::PgTar,
            DumpKind::Postgres => ArchiveKind::PgCustom,
            DumpKind::Mongo if path.ends_with(".archive") || full.ends_with(".gz") => {
                ArchiveKind::MongoArchive
            }
            DumpKind::Mongo => ArchiveKind::MongoDirectory,
        }
    }

    pub fn show(&mut self, ctx: &egui::Context, engine: &Engine, answer: Option<&PathBuf>) -> bool {
        let ran = self.state.running();
        self.state.poll(engine);
        if ran && !self.state.running() {
            // It may have created or replaced objects, however it ended.
            engine.refresh(&self.state.conn, NodePath::root());
        }
        let name = self.name();
        match self.state.background.step(
            ctx,
            &name,
            self.state.job.is_some(),
            self.state.outcome.as_ref(),
        ) {
            Step::Draw => {}
            Step::Hidden => return true,
            Step::Close => return false,
        }
        if let Some(ask) = &mut self.state.ask {
            match ask.poll(ctx) {
                None => {}
                Some(None) => self.state.ask = None,
                Some(Some(path)) => {
                    self.state.ask = None;
                    self.state.path = path.display().to_string();
                }
            }
        }
        self.poll_archive(ctx, engine);
        if let Some(fix) = self.retry.take() {
            fix.apply(&mut self.options);
            if self.needs_confirmation() {
                self.confirming = true;
            } else {
                self.start(engine);
            }
        }
        let title = format!("Restore {}", self.state.database);
        let subtitle = format!(
            "Restore objects and data into {} on {} from a backup",
            self.state.database, self.state.conn_name
        );
        let response = theme::Dialog::new("restore_dialog", theme::icons::IMPORT, &title)
            .subtitle(&subtitle)
            .width(680.0)
            .show(ctx, |d| {
                d.body(|ui| self.body(ui, answer));
                let blocked = self.state.blocked(
                    "Choose a backup file",
                    self.options.schema_only && self.options.data_only,
                );
                d.footer(|f| {
                    // Nothing to lose before a file is chosen: Cancel leaves the keyboard to it.
                    let danger = blocked.is_none() && self.needs_confirmation();
                    if self.state.footer(f, engine, "Restore", blocked, danger) {
                        if self.needs_confirmation() {
                            self.confirming = true;
                        } else {
                            self.start(engine);
                        }
                    }
                });
            });
        if self.confirming {
            let warning = self.confirmation_warning();
            let answer = confirm_tool(ctx, &self.state, true, &warning);
            if let Some(confirmed) = answer {
                self.confirming = false;
                if confirmed {
                    self.start(engine);
                }
            }
        }
        !response.closed || self.state.background.hide(self.state.job.is_some())
    }

    /// What a restore stopped halfway leaves in the database.
    fn left_when_stopped(&self) -> String {
        let kind = self.archive_kind();
        let once = self.state.kind == DumpKind::Postgres
            && self.options.single_transaction
            && (kind == ArchiveKind::Sql || !self.options.create);
        if once {
            "nothing was restored".into()
        } else if kind == ArchiveKind::SqliteDatabase {
            "the database is as it was".into()
        } else {
            format!("what was already restored stays in {}", self.state.database)
        }
    }

    fn start(&mut self, engine: &Engine) {
        let path = PathBuf::from(self.state.path.trim());
        let id = engine.run_restore(
            &self.state.conn,
            &self.state.database,
            self.options.clone(),
            path,
        );
        self.state.job = Some(id);
        self.state.left = self.left_when_stopped();
        self.state.log.clear();
        self.state.outcome = None;
    }

    fn body(&mut self, ui: &mut egui::Ui, answer: Option<&PathBuf>) {
        ui.label(
            RichText::new(
                "Restores an archive with the database's native tool. Restoring can replace \
                 existing objects.",
            )
            .small()
            .color(theme::palette(ui.ctx()).text_muted),
        );
        ui.add_space(Spacing::M);
        ui.horizontal(|ui| {
            ui.label("File");
            let file = ui.add_enabled(
                !self.state.running(),
                TextEdit::singleline(&mut self.state.path)
                    .desired_width((ui.available_width() - 130.0).max(80.0))
                    .hint_text("Choose a backup file…"),
            );
            if std::mem::take(&mut self.opened) {
                file.request_focus();
            }
            if ui
                .add_enabled(!self.state.running(), egui::Button::new("Browse…"))
                .clicked()
            {
                let extensions: &[&str] = match self.state.kind {
                    DumpKind::Postgres => &["sql", "dump", "tar", "backup", "gz"],
                    DumpKind::Mysql => &["sql", "gz"],
                    DumpKind::Sqlite => &["sql", "db", "sqlite", "sqlite3", "gz"],
                    DumpKind::Mongo => &["archive", "gz"],
                };
                self.state.ask = Some(FileAsk::open(answer, "Restore from", extensions));
            }
        });
        if self.state.kind == DumpKind::Sqlite {
            ui.label(
                RichText::new(
                    "A .sql file runs through sqlite3; a database file is copied over the \
                     connection's file.",
                )
                .small()
                .color(theme::palette(ui.ctx()).text_muted),
            );
        }
        let formats = match self.state.kind {
            DumpKind::Postgres => {
                "Accepts SQL scripts, custom, tar and directory archives, gzip-compressed or \
                 not; the kind is read from the file."
            }
            DumpKind::Mysql => "Accepts SQL scripts, gzip-compressed or not.",
            DumpKind::Mongo => {
                "Accepts mongodump archives, gzip-compressed or not, and dump directories; \
                 every collection is restored into this database."
            }
            DumpKind::Sqlite => {
                "Accepts SQL scripts, gzip-compressed or not, and SQLite database files."
            }
        };
        self.detected_ui(ui, formats);
        if self.state.kind == DumpKind::Sqlite {
            if self.is_plain_sql() {
                theme::hint(
                    ui,
                    "The script runs on the database as it is now: it stops at a table that \
                     already exists.",
                );
            } else if !self.state.path.trim().is_empty() {
                ui.colored_label(
                    theme::palette(ui.ctx()).error,
                    "Restoring a database file replaces the entire connected database. You \
                     will confirm before it runs.",
                );
            }
        }
        ui.add_space(Spacing::L);
        match self.state.kind {
            DumpKind::Postgres => {
                theme::section_title(ui, "Restore options");
                ui.add_space(Spacing::S);
                if self.is_plain_sql() {
                    self.psql_options(ui);
                } else {
                    self.postgres_options(ui);
                }
            }
            DumpKind::Mysql => {
                theme::section_title(ui, "Restore options");
                ui.add_space(Spacing::S);
                self.mysql_options(ui);
            }
            DumpKind::Mongo => {
                theme::section_title(ui, "Restore options");
                ui.add_space(Spacing::S);
                self.mongo_options(ui);
            }
            DumpKind::Sqlite => {}
        }
        self.advanced(ui);
        self.state.progress_ui(ui);
        self.state.log_ui(ui);
        let top = ui.cursor().min;
        self.state.outcome_ui(ui);
        self.retry_ui(ui);
        self.state.reveal(ui, top);
    }

    /// "Detected: …" once the engine answered, the formats hint before, and the warning for
    /// a script that creates another database.
    fn detected_ui(&self, ui: &mut egui::Ui, formats: &str) {
        let archive = self
            .archive
            .as_ref()
            .filter(|a| a.path == self.state.path.trim());
        match (self.detected(), archive.and_then(|a| a.error.as_deref())) {
            (Some(info), _) => {
                let size = if info.size > 0 {
                    format!(" · {}", human_bytes(info.size))
                } else {
                    String::new()
                };
                theme::hint(ui, &format!("Detected: {}{size}", info.describe()));
                if let Some(name) = &info.creates_database
                    && *name != self.state.database
                {
                    ui.colored_label(
                        theme::palette(ui.ctx()).warning,
                        format!(
                            "This script creates the database {name} and connects to it: it \
                             restores into {name}, not into {}.",
                            self.state.database
                        ),
                    );
                }
            }
            (None, Some(error)) => theme::hint(ui, error),
            (None, None) => theme::hint(ui, formats),
        }
    }

    /// The Retry action a known failure offers.
    fn retry_ui(&mut self, ui: &mut egui::Ui) {
        if self.state.running() || !matches!(self.state.outcome, Some(Err(JobFailure::Failed(_)))) {
            return;
        }
        let job = ToolJob::Restore(self.archive_kind());
        let Some(fix) = diagnose_tool_failure(self.state.kind.driver(), job, &self.state.log)
            .and_then(|d| d.fix)
        else {
            return;
        };
        ui.add_space(Spacing::S);
        if ui.button(format!("Retry: {}", fix.label())).clicked() {
            self.retry = Some(fix);
        }
    }

    fn mongo_options(&mut self, ui: &mut egui::Ui) {
        let error = theme::palette(ui.ctx()).error;
        option_group(ui, "Existing data", |ui| {
            ui.checkbox(
                &mut self.options.clean,
                RichText::new("Drop each collection before restoring it").color(error),
            )
            .on_hover_text("The backup replaces the collections of the same name");
        });
        option_group(ui, "Indexes", |ui| {
            ui.checkbox(&mut self.options.mongo_no_indexes, "Leave out indexes")
                .on_hover_text("Restores the documents only; build the indexes later");
        });
        option_group(ui, "Execution", |ui| {
            ui.checkbox(&mut self.options.exit_on_error, "Stop at the first error");
            ui.horizontal(|ui| {
                ui.label("Parallel collections");
                let mut jobs = self.options.jobs.unwrap_or(4);
                if ui.add(DragValue::new(&mut jobs).range(1..=64)).changed() {
                    self.options.jobs = Some(jobs);
                }
            });
        });
    }

    fn mysql_options(&mut self, ui: &mut egui::Ui) {
        option_group(ui, "Definers", |ui| {
            ui.checkbox(&mut self.options.mysql_no_definers, "Leave out definers")
                .on_hover_text(
                    "Views, triggers and routines are created for the restoring user instead \
                     of the account named in the script",
                );
        });
    }

    /// Whether the restore destroys something the user must confirm first: a SQLite file,
    /// a recreated database, or objects dropped by a clean archive restore. Options hidden
    /// for the chosen file do not count.
    fn needs_confirmation(&self) -> bool {
        match self.state.kind {
            DumpKind::Sqlite => !self.is_plain_sql(),
            DumpKind::Postgres if self.is_plain_sql() => self.options.recreate,
            DumpKind::Postgres | DumpKind::Mysql | DumpKind::Mongo => self.options.clean,
        }
    }

    fn confirmation_warning(&self) -> String {
        match self.state.kind {
            DumpKind::Sqlite => {
                "The current database file will be replaced. Existing data will be lost.".into()
            }
            DumpKind::Postgres if self.is_plain_sql() => format!(
                "{} will be dropped and created again empty, closing its open sessions. \
                 Everything in it is lost before the script runs.",
                self.state.database
            ),
            DumpKind::Mongo => "Each collection in the backup is dropped from the database \
                 before it is restored. Its current documents are lost."
                .into(),
            _ => "Existing database objects will be dropped before restoring the backup.".into(),
        }
    }

    fn is_plain_sql(&self) -> bool {
        self.archive_kind() == ArchiveKind::Sql
    }

    fn psql_options(&mut self, ui: &mut egui::Ui) {
        theme::hint(
            ui,
            "A plain SQL file runs through psql: DROP and CREATE statements come from the \
             file itself. A script without DROP statements fails on objects that already \
             exist unless the database is recreated first.",
        );
        let error = theme::palette(ui.ctx()).error;
        option_group(ui, "Existing objects", |ui| {
            ui.checkbox(
                &mut self.options.recreate,
                RichText::new("Recreate the database first").color(error),
            )
            .on_hover_text(
                "Drops the database (closing its sessions) and creates it empty for the same \
                 owner, then runs the script",
            );
        });
        option_group(ui, "Ownership", |ui| {
            ui.checkbox(&mut self.options.no_owner, "Leave out owners")
                .on_hover_text("Skips ALTER … OWNER TO, for roles that do not exist here");
            ui.checkbox(&mut self.options.no_privileges, "Leave out privileges")
                .on_hover_text("Skips GRANT and REVOKE, for roles that do not exist here");
        });
        option_group(ui, "Execution", |ui| {
            ui.checkbox(
                &mut self.options.single_transaction,
                "Single transaction (all or nothing)",
            );
            ui.checkbox(&mut self.options.exit_on_error, "Stop at the first error");
        });
    }

    fn postgres_options(&mut self, ui: &mut egui::Ui) {
        let error = theme::palette(ui.ctx()).error;
        option_group(ui, "Contents", |ui| {
            contents(
                ui,
                &mut self.options.schema_only,
                &mut self.options.data_only,
            );
        });
        option_group(ui, "Existing objects", |ui| {
            ui.checkbox(
                &mut self.options.clean,
                RichText::new("Drop them before restoring").color(error),
            )
            .on_hover_text("Objects in the backup replace the ones of the same name");
            let clean = self.options.clean;
            dependent(ui, clean, |ui| {
                ui.checkbox(&mut self.options.if_exists, "Use IF EXISTS")
                    .on_hover_text("The drops skip objects that do not exist");
            });
            ui.checkbox(&mut self.options.create, "Create the database");
            if self.options.create {
                theme::hint(
                    ui,
                    "Connects to postgres and lets the backup create its own database.",
                );
            }
        });
        option_group(ui, "Ownership", |ui| {
            ui.checkbox(&mut self.options.no_owner, "Leave out owners");
            ui.checkbox(&mut self.options.no_privileges, "Leave out privileges");
        });
        option_group(ui, "Execution", |ui| {
            ui.checkbox(
                &mut self.options.single_transaction,
                "Single transaction (all or nothing)",
            );
            ui.checkbox(&mut self.options.exit_on_error, "Stop at the first error");
            if !self.options.single_transaction && !self.options.create {
                ui.horizontal(|ui| {
                    ui.label("Parallel jobs");
                    let mut jobs = self.options.jobs.unwrap_or(1);
                    if ui.add(DragValue::new(&mut jobs).range(1..=64)).changed() {
                        self.options.jobs = Some(jobs);
                    }
                });
            }
        });
    }

    fn advanced(&mut self, ui: &mut egui::Ui) {
        let header = egui::CollapsingHeader::new("Advanced").id_salt("restore_advanced");
        theme::collapsing(ui, header, |ui| {
            tool_fields(
                ui,
                &mut self.options.executable,
                &mut self.options.extra_args,
            );
        });
    }
}

pub(crate) fn human_bytes(bytes: u64) -> String {
    const UNITS: [&str; 4] = ["B", "KB", "MB", "GB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit + 1 < UNITS.len() {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} B")
    } else {
        format!("{value:.1} {}", UNITS[unit])
    }
}

impl SqlrApp {
    /// "Dump database…" on a database node.
    pub(crate) fn open_database_dump(&mut self, conn: &str, database: &str) {
        // One that runs in the background is shown again.
        if self
            .dump_dialog
            .as_mut()
            .is_some_and(|d| d.background().reveal())
        {
            return;
        }
        let Some((name, driver)) = self
            .connection(conn)
            .map(|c| (c.name.clone(), c.driver.clone()))
        else {
            return;
        };
        self.dump_dialog = DumpDialog::new(conn, &name, database, &driver);
    }

    /// "Restore database…" on a database node.
    pub(crate) fn open_database_restore(&mut self, conn: &str, database: &str) {
        // One that runs in the background is shown again.
        if self
            .restore_dialog
            .as_mut()
            .is_some_and(|d| d.background().reveal())
        {
            return;
        }
        let Some((name, driver)) = self
            .connection(conn)
            .map(|c| (c.name.clone(), c.driver.clone()))
        else {
            return;
        };
        self.restore_dialog = RestoreDialog::new(conn, &name, database, &driver);
    }

    /// The dump and restore dialogs and the jobs they run.
    pub(crate) fn database_tools_ui(&mut self, ctx: &egui::Context) {
        let engine = &self.engine;
        let answer = self.file_answer.as_ref();
        let mut notices = Vec::new();
        if let Some(dialog) = &mut self.dump_dialog
            && !dialog.show(ctx, engine, answer)
        {
            notices.extend(dialog.background().take_notice());
            self.dump_dialog = None;
        }
        if let Some(dialog) = &mut self.restore_dialog
            && !dialog.show(ctx, engine, answer)
        {
            notices.extend(dialog.background().take_notice());
            self.restore_dialog = None;
        }
        for (kind, text) in notices {
            self.notify_as(kind, text);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    use sqlr_core::{DriverError, ErrorKind};
    use sqlr_engine::DriverRegistry;

    fn engine() -> Engine {
        Engine::new(DriverRegistry::default(), Arc::new(|| {}))
    }

    fn frame(engine: &Engine, show: impl FnMut(&egui::Context)) {
        let ctx = egui::Context::default();
        let mut once = Some(show);
        let mut out = ctx.run_ui(Default::default(), |ui| {
            let show = once.as_mut().expect("one frame");
            show(ui.ctx());
        });
        // No renderer consumes the font atlas upload here.
        out.textures_delta.clear();
        let _ = engine;
    }

    /// The options alone fill a small window; the outcome comes below them.
    #[test]
    fn an_outcome_is_brought_into_view() {
        use egui_kittest::kittest::Queryable;
        let engine = engine();
        let mut dialog = DumpDialog::new("c", "c", "shop", "postgres").unwrap();
        dialog.state.path = "/tmp/shop.sql".into();
        let mut h = egui_kittest::Harness::builder()
            .with_size(vec2(640.0, 400.0))
            .build_ui_state(
                |ui, dialog: &mut DumpDialog| {
                    dialog.show(ui.ctx(), &engine, None);
                },
                dialog,
            );
        h.run_steps(3);
        // A job the engine does not know ends as one that disappeared.
        h.state_mut().state.job = Some(JobId(99));
        h.run_steps(60);
        let outcome = h.get_by_label(&JobFailure::Disappeared.to_string()).rect();
        let footer = h.get_by_label("Dump").rect();
        assert!(outcome.bottom() < footer.top(), "{outcome:?} {footer:?}");
    }

    #[test]
    fn a_clean_restore_waits_for_confirmation_before_starting() {
        use egui_kittest::kittest::Queryable;
        let engine = Engine::new(
            sqlr_engine::DriverRegistry::default(),
            std::sync::Arc::new(|| {}),
        );
        let mut dialog = RestoreDialog::new("c", "Production", "orders", "postgres").unwrap();
        dialog.state.path = "/tmp/orders.dump".into();
        dialog.options.clean = true;
        let mut h = egui_kittest::Harness::builder()
            .with_size((1100.0, 900.0))
            .build_ui_state(
                |ui, dialog: &mut RestoreDialog| {
                    dialog.show(ui.ctx(), &engine, None);
                },
                dialog,
            );
        h.run_steps(3);
        h.get_by_label("Restore").click();
        h.run_steps(2);
        assert!(
            h.state().state.job.is_none(),
            "no restore starts before confirmation"
        );
        h.get_by_label("Confirm restore");
    }

    #[test]
    fn a_dump_asks_before_it_replaces_a_file() {
        use egui_kittest::kittest::Queryable;

        let dir = tempfile::tempdir().unwrap();
        let mut drivers = sqlr_engine::DriverRegistry::default();
        drivers.register(sqlr_driver_sqlite::SqliteDriver::new());
        let engine = Engine::new(drivers, std::sync::Arc::new(|| {}));
        let path = dir.path().join("app.db").display().to_string();
        let cfg = sqlr_core::ConnectionConfig {
            id: "s".into(),
            name: "s".into(),
            driver: "sqlite".into(),
            group: None,
            color: None,
            values: [("path".to_string(), path)].into(),
            profile: None,
            save_secrets: false,
            agent_access: Default::default(),
        };
        let profile = sqlr_core::ConnectionProfile::builtins().remove(0);
        engine.connect(cfg, sqlr_core::Secrets::default(), profile);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
        while !matches!(
            engine.session_status("s"),
            Some(sqlr_engine::SessionStatus::Connected(_))
        ) {
            assert!(std::time::Instant::now() < deadline, "not connected");
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        let target = dir.path().join("out.sql");
        std::fs::write(&target, "precious").unwrap();
        let mut dump = DumpDialog::new("s", "s", "main", "sqlite").unwrap();
        dump.state.path = target.display().to_string();
        let mut h = egui_kittest::Harness::builder()
            .with_size((900.0, 700.0))
            .build_ui_state(
                |ui, dialog: &mut DumpDialog| {
                    dialog.show(ui.ctx(), &engine, None);
                },
                dump,
            );
        let wait = |h: &mut egui_kittest::Harness<'_, DumpDialog>, text: &str| {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
            while h.query_by_label_contains(text).is_none() {
                assert!(std::time::Instant::now() < deadline, "no {text:?}");
                std::thread::sleep(std::time::Duration::from_millis(5));
                h.step();
            }
        };
        h.run_steps(2);
        h.get_by_label("Dump").click();
        wait(&mut h, "already exists");
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "precious");
        h.get_by_label("Replace").click();
        wait(&mut h, "Dumped to");
        assert_ne!(std::fs::read_to_string(&target).unwrap(), "precious");
    }

    #[test]
    fn database_tools_offer_execution_without_task_saving() {
        use egui_kittest::kittest::Queryable;

        let engine = engine();
        let mut dump = DumpDialog::new("c", "conn", "app", "postgres").unwrap();
        dump.state.path = "/tmp/out.sql".into();
        let mut h = egui_kittest::Harness::builder()
            .with_size((900.0, 700.0))
            .build_ui_state(
                |ui, dialog: &mut DumpDialog| {
                    dialog.show(ui.ctx(), &engine, None);
                },
                dump,
            );
        h.run_steps(2);
        assert!(h.query_by_label("Save as task").is_none());
        h.get_by_label("Dump");

        let mut restore = RestoreDialog::new("c", "conn", "app", "postgres").unwrap();
        restore.state.path = "/tmp/in.sql".into();
        let mut h = egui_kittest::Harness::builder()
            .with_size((900.0, 700.0))
            .build_ui_state(
                |ui, dialog: &mut RestoreDialog| {
                    dialog.show(ui.ctx(), &engine, None);
                },
                restore,
            );
        h.run_steps(2);
        assert!(h.query_by_label("Save as task").is_none());
        h.get_by_label("Restore");
    }

    #[test]
    fn the_drivers_with_native_tools_offer_the_dialogs() {
        assert!(DumpDialog::new("c", "conn", "app", "postgres").is_some());
        assert!(DumpDialog::new("c", "conn", "app", "mysql").is_some());
        assert!(DumpDialog::new("c", "conn", "app", "sqlite").is_some());
        assert!(DumpDialog::new("c", "conn", "app", "mongodb").is_some());
        assert!(DumpDialog::new("c", "conn", "app", "elasticsearch").is_none());
        assert!(RestoreDialog::new("c", "conn", "app", "postgres").is_some());
        assert!(RestoreDialog::new("c", "conn", "app", "redis").is_none());
    }

    #[test]
    fn the_first_format_matches_the_driver() {
        let pg = DumpDialog::new("c", "conn", "app", "postgres").unwrap();
        assert_eq!(pg.options.format, DumpFormat::Plain);
        let mysql = DumpDialog::new("c", "conn", "app", "mysql").unwrap();
        assert_eq!(mysql.options.format, DumpFormat::MysqlSql);
        let sqlite = DumpDialog::new("c", "conn", "app", "sqlite").unwrap();
        assert_eq!(sqlite.options.format, DumpFormat::Plain);
    }

    #[test]
    fn every_format_has_a_label_for_its_driver() {
        for kind in [DumpKind::Postgres, DumpKind::Mysql, DumpKind::Sqlite] {
            for format in kind.formats() {
                let label = kind.format_label(*format);
                assert!(!label.is_empty());
            }
        }
        assert_eq!(
            DumpKind::Sqlite.format_label(DumpFormat::Plain),
            "SQL script"
        );
        assert_eq!(
            DumpKind::Sqlite.format_label(DumpFormat::SqliteBinary),
            "Copy of the database file"
        );
        assert_eq!(
            DumpKind::Postgres.format_label(DumpFormat::Directory),
            "Directory (parallel)"
        );
    }

    #[test]
    fn every_dump_dialog_draws_its_options_and_log() {
        let engine = engine();
        for (driver, formats) in [
            (
                "postgres",
                &[
                    DumpFormat::Plain,
                    DumpFormat::Custom,
                    DumpFormat::Tar,
                    DumpFormat::Directory,
                ][..],
            ),
            ("mysql", &[DumpFormat::MysqlSql][..]),
            ("sqlite", &[DumpFormat::Plain, DumpFormat::SqliteBinary][..]),
        ] {
            let mut dialog = DumpDialog::new("c", "conn", "app", driver).unwrap();
            dialog.state.path = "/tmp/backup".into();
            dialog.state.log = vec!["writing rows".into(), "done".into()];
            dialog.state.progress = JobProgress {
                bytes: 2048,
                rows: 3,
            };
            for format in formats {
                dialog.options.format = *format;
                frame(&engine, |ctx| {
                    assert!(dialog.show(ctx, &engine, None));
                });
            }
            dialog.state.progress = JobProgress { bytes: 0, rows: 7 };
            dialog.state.outcome = Some(Err(JobFailure::Cancelled("no file was written".into())));
            frame(&engine, |ctx| {
                dialog.show(ctx, &engine, None);
            });
            dialog.state.outcome = Some(Ok("Dumped to /tmp/backup".into()));
            frame(&engine, |ctx| {
                dialog.show(ctx, &engine, None);
            });
        }
    }

    #[test]
    fn every_restore_dialog_draws_its_options() {
        let engine = engine();
        let mut pg = RestoreDialog::new("c", "conn", "app", "postgres").unwrap();
        for path in ["backup.sql", "backup.dump", "backup.tar"] {
            pg.state.path = path.into();
            frame(&engine, |ctx| {
                pg.show(ctx, &engine, None);
            });
        }
        for flag in [true, false] {
            pg.options.single_transaction = flag;
            pg.options.create = !flag;
            frame(&engine, |ctx| {
                pg.show(ctx, &engine, None);
            });
        }
        for driver in ["mysql", "sqlite"] {
            let mut dialog = RestoreDialog::new("c", "conn", "app", driver).unwrap();
            dialog.state.path = "backup.sql".into();
            frame(&engine, |ctx| {
                dialog.show(ctx, &engine, None);
            });
        }
    }

    fn restore_harness(
        engine: &Engine,
        dialog: RestoreDialog,
    ) -> egui_kittest::Harness<'_, RestoreDialog> {
        egui_kittest::Harness::builder()
            .with_size((1100.0, 900.0))
            .build_ui_state(
                |ui, dialog: &mut RestoreDialog| {
                    dialog.show(ui.ctx(), engine, None);
                },
                dialog,
            )
    }

    /// Restore takes the place of "Stop restore", under the pointer.
    #[test]
    fn the_second_click_of_a_stop_does_not_start_again() {
        use egui_kittest::kittest::Queryable;
        let engine = engine();
        let mut dialog = RestoreDialog::new("c", "Production", "orders", "postgres").unwrap();
        dialog.state.path = "/tmp/orders.sql".into();
        dialog.options.recreate = true;
        dialog.state.stopped_at = Some(Instant::now());
        let mut h = restore_harness(&engine, dialog);
        h.run_steps(2);
        h.get_by_label("Restore").click();
        h.run_steps(2);
        assert!(!h.state().confirming && h.state().state.job.is_none());

        h.state_mut().state.stopped_at = Instant::now().checked_sub(DOUBLE_CLICK);
        h.get_by_label("Restore").click();
        h.run_steps(2);
        assert!(h.state().confirming);
    }

    #[test]
    fn a_stopped_restore_says_what_stays_in_the_database() {
        let left = |driver: &str, path: &str, once: bool| {
            let mut dialog = RestoreDialog::new("c", "conn", "app", driver).unwrap();
            dialog.state.path = path.into();
            dialog.options.single_transaction = once;
            dialog.left_when_stopped()
        };
        let stays = "what was already restored stays in app";
        assert_eq!(left("mysql", "/tmp/a.sql", true), stays);
        assert_eq!(left("sqlite", "/tmp/a.sql", true), stays);
        assert_eq!(left("mongodb", "/tmp/a.archive", true), stays);
        assert_eq!(left("postgres", "/tmp/a.sql", false), stays);
        assert_eq!(left("postgres", "/tmp/a.sql", true), "nothing was restored");
        assert_eq!(
            left("postgres", "/tmp/a.dump", true),
            "nothing was restored"
        );
        assert_eq!(
            left("sqlite", "/tmp/a.db", true),
            "the database is as it was"
        );
        // An archive that creates its database cannot run in one transaction.
        let mut dialog = RestoreDialog::new("c", "conn", "app", "postgres").unwrap();
        dialog.state.path = "/tmp/a.dump".into();
        dialog.options.create = true;
        assert_eq!(dialog.left_when_stopped(), stays);
    }

    #[test]
    fn a_restore_opens_with_the_keyboard_in_its_file_field() {
        let engine = engine();
        for driver in ["postgres", "mysql", "sqlite", "mongodb"] {
            let dialog = RestoreDialog::new("c", "conn", "orders", driver).unwrap();
            let mut h = restore_harness(&engine, dialog);
            h.run_steps(3);
            h.event(egui::Event::Text("/tmp/orders.sql".into()));
            h.run_steps(2);
            assert_eq!(h.state().state.path, "/tmp/orders.sql", "{driver}");
        }
    }

    #[test]
    fn a_plain_sql_restore_offers_to_recreate_the_database_and_confirms_it() {
        use egui_kittest::kittest::Queryable;
        let engine = engine();
        let mut dialog = RestoreDialog::new("c", "Production", "orders", "postgres").unwrap();
        dialog.state.path = "/tmp/orders.sql".into();
        let mut h = restore_harness(&engine, dialog);
        h.run_steps(3);
        h.get_by_label("Recreate the database first").click();
        h.run_steps(2);
        assert!(h.state().options.recreate);
        h.get_by_label("Restore").click();
        h.run_steps(2);
        assert!(
            h.state().state.job.is_none(),
            "no restore starts before confirmation"
        );
        h.get_by_label("Confirm restore");
        h.get_by_label_contains("orders will be dropped and created again empty");
    }

    #[test]
    fn a_hidden_clean_option_does_not_ask_to_confirm_a_plain_sql_restore() {
        let mut dialog = RestoreDialog::new("c", "conn", "app", "postgres").unwrap();
        dialog.options.clean = true;
        dialog.state.path = "/tmp/app.sql".into();
        assert!(!dialog.needs_confirmation());
        dialog.options.recreate = true;
        assert!(dialog.needs_confirmation());
        dialog.state.path = "/tmp/app.dump".into();
        dialog.options.clean = false;
        assert!(
            !dialog.needs_confirmation(),
            "recreate only applies to .sql"
        );
    }

    #[test]
    fn the_tool_log_is_selectable_text_and_can_be_copied() {
        use egui_kittest::kittest::Queryable;
        let engine = engine();
        let mut dialog = RestoreDialog::new("c", "conn", "app", "postgres").unwrap();
        dialog.state.path = "/tmp/app.sql".into();
        dialog.state.log = vec!["SET".into(), "ERROR: relation exists".into()];
        let mut h = restore_harness(&engine, dialog);
        h.run_steps(3);
        // A read-only text field, so the user can select part of it with the mouse.
        h.get_by_value("SET\nERROR: relation exists");
        h.get_by_label("Copy log").click();
        let mut copied = None;
        for _ in 0..5 {
            h.step();
            for command in &h.output().platform_output.commands {
                if let egui::OutputCommand::CopyText(text) = command {
                    copied = Some(text.clone());
                }
            }
        }
        assert_eq!(copied.as_deref(), Some("SET\nERROR: relation exists"));
    }

    fn probed(path: &str, info: ArchiveInfo) -> ProbedArchive {
        ProbedArchive {
            path: path.into(),
            job: None,
            info: Some(info),
            error: None,
        }
    }

    fn info(kind: ArchiveKind) -> ArchiveInfo {
        ArchiveInfo {
            kind,
            compressed: false,
            size: 2048,
            dumped_by: None,
            creates_database: None,
        }
    }

    #[test]
    fn the_detected_kind_not_the_extension_picks_the_options() {
        use egui_kittest::kittest::Queryable;
        let engine = engine();
        let mut dialog = RestoreDialog::new("c", "conn", "app", "postgres").unwrap();
        dialog.state.path = "/tmp/backup.sql".into();
        dialog.archive = Some(probed("/tmp/backup.sql", info(ArchiveKind::PgCustom)));
        let mut h = restore_harness(&engine, dialog);
        h.run_steps(3);
        h.get_by_label_contains("Detected: PostgreSQL custom archive");
        h.get_by_label("Drop them before restoring");
        assert!(h.query_by_label("Recreate the database first").is_none());
    }

    /// Only a database file takes the place of the connected one: a script adds to it.
    #[test]
    fn a_sqlite_script_does_not_claim_to_replace_the_database() {
        use egui_kittest::kittest::Queryable;
        let engine = engine();
        for (path, kind, replaces) in [
            ("/tmp/shop.sql", ArchiveKind::Sql, false),
            ("/tmp/shop.sqlite", ArchiveKind::SqliteDatabase, true),
        ] {
            let mut dialog = RestoreDialog::new("c", "conn", "main", "sqlite").unwrap();
            dialog.state.path = path.into();
            dialog.archive = Some(probed(path, info(kind)));
            let mut h = restore_harness(&engine, dialog);
            h.run_steps(3);
            let warned = h.query_by_label_contains("replaces the entire").is_some();
            assert_eq!(warned, replaces, "{path}");
            assert_eq!(h.state().needs_confirmation(), replaces, "{path}");
        }
    }

    #[test]
    fn a_plain_script_offers_leaving_out_owners_and_privileges() {
        use egui_kittest::kittest::Queryable;
        let engine = engine();
        let mut dialog = RestoreDialog::new("c", "conn", "app", "postgres").unwrap();
        dialog.state.path = "/tmp/backup.sql.gz".into();
        let mut h = restore_harness(&engine, dialog);
        h.run_steps(3);
        h.get_by_label("Leave out owners").click();
        h.get_by_label("Leave out privileges").click();
        h.run_steps(2);
        assert!(h.state().options.no_owner);
        assert!(h.state().options.no_privileges);
    }

    #[test]
    fn a_mysql_restore_offers_leaving_out_definers() {
        use egui_kittest::kittest::Queryable;
        let engine = engine();
        let mut dialog = RestoreDialog::new("c", "conn", "shop", "mysql").unwrap();
        dialog.state.path = "/tmp/shop.sql".into();
        let mut h = restore_harness(&engine, dialog);
        h.run_steps(3);
        h.get_by_label("Leave out definers").click();
        h.run_steps(2);
        assert!(h.state().options.mysql_no_definers);
    }

    #[test]
    fn a_script_that_creates_another_database_warns_where_it_restores() {
        use egui_kittest::kittest::Queryable;
        let engine = engine();
        let mut dialog = RestoreDialog::new("c", "conn", "orders", "postgres").unwrap();
        dialog.state.path = "/tmp/kep.sql".into();
        dialog.archive = Some(probed(
            "/tmp/kep.sql",
            ArchiveInfo {
                creates_database: Some("kep".into()),
                ..info(ArchiveKind::Sql)
            },
        ));
        let mut h = restore_harness(&engine, dialog);
        h.run_steps(3);
        h.get_by_label_contains("restores into kep, not into orders");
    }

    #[test]
    fn a_probe_finds_what_the_chosen_file_holds() {
        let engine = engine();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("backup.bin");
        std::fs::write(&path, b"PGDMP\x01\x10rest").unwrap();
        let mut dialog = RestoreDialog::new("c", "conn", "app", "postgres").unwrap();
        dialog.state.path = path.display().to_string();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while dialog.detected().is_none() && std::time::Instant::now() < deadline {
            frame(&engine, |ctx| {
                dialog.show(ctx, &engine, None);
            });
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert_eq!(
            dialog.detected().map(|i| i.kind),
            Some(ArchiveKind::PgCustom)
        );
        assert!(!dialog.is_plain_sql());
    }

    #[test]
    fn the_compression_level_can_be_turned_on() {
        use egui_kittest::kittest::Queryable;
        let mut dialog = DumpDialog::new("c", "conn", "app", "postgres").unwrap();
        dialog.set_format(DumpFormat::Custom);
        let mut h = egui_kittest::Harness::new_ui_state(
            |ui, dialog: &mut DumpDialog| dialog.postgres_options(ui),
            dialog,
        );
        h.get_by_label("Set the level").click();
        h.run();
        assert_eq!(h.state().options.compression, Some(6));
        h.get_by_label("Set the level").click();
        h.run();
        assert_eq!(h.state().options.compression, None);
    }

    #[test]
    fn another_format_changes_the_extension_of_the_chosen_file() {
        let mut dialog = DumpDialog::new("c", "conn", "app", "postgres").unwrap();
        dialog.state.path = "/tmp/app.sql".into();
        dialog.set_format(DumpFormat::Custom);
        assert_eq!(dialog.state.path, "/tmp/app.dump");
        dialog.set_format(DumpFormat::Directory);
        assert_eq!(dialog.state.path, "/tmp/app.dir");
        // A name of the user's own stays.
        dialog.state.path = "/tmp/monday".into();
        dialog.set_format(DumpFormat::Tar);
        assert_eq!(dialog.state.path, "/tmp/monday");
    }

    #[test]
    fn the_probe_waits_until_the_typed_path_settles() {
        let engine = engine();
        // Without drawing the dialog, whose first frame may take longer than the wait.
        let ctx = egui::Context::default();
        let mut dialog = RestoreDialog::new("c", "conn", "app", "postgres").unwrap();
        dialog.state.path = "/tmp/backup.du".into();
        dialog.poll_archive(&ctx, &engine);
        assert!(dialog.archive.is_none(), "no probe while the path is typed");
        dialog.state.path = "/tmp/backup.dump".into();
        dialog.poll_archive(&ctx, &engine);
        assert!(dialog.archive.is_none());
        std::thread::sleep(PROBE_SETTLE + Duration::from_millis(50));
        dialog.poll_archive(&ctx, &engine);
        assert_eq!(
            dialog.archive.as_ref().map(|a| a.path.as_str()),
            Some("/tmp/backup.dump")
        );
    }

    #[test]
    fn a_known_failure_offers_a_retry_that_changes_the_options_and_starts_again() {
        use egui_kittest::kittest::Queryable;
        let engine = engine();
        let mut dialog = RestoreDialog::new("c", "conn", "app", "postgres").unwrap();
        dialog.state.path = "/tmp/app.sql".into();
        dialog.state.log = vec![
            "ERROR:  42704: role \"ghost\" does not exist".into(),
            "STATEMENT:  ALTER TABLE g OWNER TO ghost;".into(),
        ];
        dialog.state.outcome = Some(Err(JobFailure::Failed(DriverError::new(
            ErrorKind::Other,
            "ERROR:  42704: role \"ghost\" does not exist",
        ))));
        let mut h = restore_harness(&engine, dialog);
        h.run_steps(3);
        h.get_by_label("Retry: Leave out owners and privileges")
            .click();
        h.run_steps(2);
        assert!(h.state().options.no_owner && h.state().options.no_privileges);
        // A new run started: the earlier log and failure are gone (this engine has no
        // connection, so the new run ends at once with its own error).
        let state = &h.state().state;
        assert!(
            state.job.is_some() || !state.log.iter().any(|l| l.contains("42704")),
            "the restore started again: {:?}",
            state.log
        );
        assert!(!matches!(
            &state.outcome,
            Some(Err(JobFailure::Failed(e))) if e.message.contains("42704")
        ));
    }

    #[test]
    fn a_destructive_retry_asks_for_confirmation_first() {
        use egui_kittest::kittest::Queryable;
        let engine = engine();
        let mut dialog = RestoreDialog::new("c", "conn", "app", "postgres").unwrap();
        dialog.state.path = "/tmp/app.sql".into();
        dialog.state.log = vec!["ERROR:  42P07: relation \"t\" already exists".into()];
        dialog.state.outcome = Some(Err(JobFailure::Failed(DriverError::new(
            ErrorKind::Other,
            "ERROR:  42P07: relation \"t\" already exists",
        ))));
        let mut h = restore_harness(&engine, dialog);
        h.run_steps(3);
        h.get_by_label("Retry: Recreate the database first").click();
        h.run_steps(2);
        assert!(h.state().options.recreate);
        assert!(h.state().state.job.is_none());
        h.get_by_label("Confirm restore");
    }

    #[test]
    fn a_failure_shows_its_hint() {
        use egui_kittest::kittest::Queryable;
        let engine = engine();
        let mut dialog = RestoreDialog::new("c", "conn", "app", "postgres").unwrap();
        dialog.state.path = "/tmp/app.dump".into();
        let mut error = DriverError::new(
            ErrorKind::Other,
            "pg_restore: error: unsupported version (1.16) in file header",
        );
        error.hint = Some("Install a newer PostgreSQL client".into());
        dialog.state.outcome = Some(Err(JobFailure::Failed(error)));
        let mut h = restore_harness(&engine, dialog);
        h.run_steps(3);
        h.get_by_label("pg_restore: error: unsupported version (1.16) in file header");
        h.get_by_label("Install a newer PostgreSQL client");
    }

    #[test]
    fn progress_shows_a_percentage_when_the_job_knows_its_total() {
        let mut state = ToolDialog::new("c", "conn", "app", DumpKind::Postgres);
        state.total = Some(4096);
        state.progress = JobProgress {
            bytes: 1024,
            rows: 3,
        };
        assert_eq!(state.fraction(), Some(0.25));
        assert_eq!(state.progress_text(), "25% · 1.0 KB processed");
        state.progress = JobProgress { bytes: 0, rows: 3 };
        state.total = Some(4);
        assert_eq!(state.fraction(), Some(0.75));
        state.total = None;
        assert_eq!(state.fraction(), None);
    }

    #[test]
    fn a_mongo_dump_writes_a_gzip_archive_by_default() {
        use egui_kittest::kittest::Queryable;
        let engine = engine();
        let dialog = DumpDialog::new("c", "conn", "shop", "mongodb").unwrap();
        assert_eq!(dialog.options.format, DumpFormat::MongoArchive);
        assert_eq!(dialog.suggested_extension(), "archive.gz");
        let mut h = egui_kittest::Harness::builder()
            .with_size((1100.0, 900.0))
            .build_ui_state(
                |ui, dialog: &mut DumpDialog| {
                    dialog.show(ui.ctx(), &engine, None);
                },
                dialog,
            );
        h.run_steps(3);
        h.get_by_label("Compress with gzip").click();
        h.run_steps(2);
        assert!(!h.state().options.mongo_gzip);
        assert_eq!(h.state().suggested_extension(), "archive");
    }

    #[test]
    fn a_mongo_restore_offers_drop_and_indexes_and_confirms_a_drop() {
        use egui_kittest::kittest::Queryable;
        let engine = engine();
        let mut dialog = RestoreDialog::new("c", "conn", "shop", "mongodb").unwrap();
        dialog.state.path = "/tmp/shop.archive.gz".into();
        assert_eq!(dialog.archive_kind(), ArchiveKind::MongoArchive);
        let mut h = restore_harness(&engine, dialog);
        h.run_steps(3);
        h.get_by_label("Leave out indexes").click();
        h.get_by_label("Drop each collection before restoring it")
            .click();
        h.run_steps(2);
        assert!(h.state().options.mongo_no_indexes);
        assert!(h.state().options.clean);
        h.get_by_label("Restore").click();
        h.run_steps(2);
        assert!(h.state().state.job.is_none());
        h.get_by_label("Confirm restore");
        h.get_by_label_contains("collection in the backup is dropped");
    }

    #[test]
    fn a_mongo_folder_is_a_dump_directory_until_the_probe_answers() {
        let mut dialog = RestoreDialog::new("c", "conn", "shop", "mongodb").unwrap();
        dialog.state.path = "/backups/shop-dump".into();
        assert_eq!(dialog.archive_kind(), ArchiveKind::MongoDirectory);
    }

    #[test]
    fn progress_prefers_bytes_then_lines() {
        let mut state = ToolDialog::new("c", "conn", "app", DumpKind::Sqlite);
        assert_eq!(state.progress_text(), "Working…");
        state.progress = JobProgress { bytes: 0, rows: 4 };
        assert_eq!(state.progress_text(), "4 log lines");
        state.progress = JobProgress {
            bytes: 1536,
            rows: 4,
        };
        assert_eq!(state.progress_text(), "1.5 KB processed");
    }

    #[test]
    fn bytes_are_human_readable() {
        assert_eq!(human_bytes(0), "0 B");
        assert_eq!(human_bytes(1023), "1023 B");
        assert_eq!(human_bytes(1024), "1.0 KB");
        assert_eq!(human_bytes(1536), "1.5 KB");
        assert_eq!(human_bytes(1024 * 1024), "1.0 MB");
        assert_eq!(human_bytes(3 * 1024 * 1024 * 1024), "3.0 GB");
    }
}
