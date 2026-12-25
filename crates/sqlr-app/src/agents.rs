//! The MCP server's application side: the `AgentHost` bridge, its lifecycle and approvals.

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use serde_json::Value;
use sqlr_core::{ConnectionProfile, DriverManifest, Level, SettingValue};
use sqlr_engine::Engine;
use sqlr_mcp::error::{ToolError, ToolResult};
use sqlr_mcp::host::{
    AgentConnection, AgentHost, ApprovalRequest, ConnectionWrite, FolderOp, GridCell, KeymapEntry,
    OpenTab, Risk, RunTarget, SettingEntry, SettingLevel, ShowView, Shown, TabDetail, TabEdit,
    TabResultRef, TabSummary,
};
use sqlr_mcp::server::{McpServer, StartError, StartOptions, TokenError};
use sqlr_store::McpTokenStore;
use sqlr_ui::ToastKind;
use tokio::sync::oneshot;

use crate::app::SqlrApp;

pub type HostTask = Box<dyn FnOnce(&mut SqlrApp) + Send>;
pub type PendingConnectionWrite = (oneshot::Sender<ToolResult<()>>, String);

/// The `AgentHost` the MCP runtime calls. Each call is enqueued for the UI thread and
/// answered through a one-shot, so the UI never performs I/O for the agent.
#[derive(Clone)]
pub struct AppHostClient {
    tx: mpsc::Sender<HostTask>,
    repaint: Arc<dyn Fn() + Send + Sync>,
}

impl AppHostClient {
    pub fn new(tx: mpsc::Sender<HostTask>, repaint: Arc<dyn Fn() + Send + Sync>) -> Self {
        Self { tx, repaint }
    }

    async fn request<R, F>(&self, f: F) -> ToolResult<R>
    where
        R: Send + 'static,
        F: FnOnce(&mut SqlrApp) -> ToolResult<R> + Send + 'static,
    {
        let (tx, rx) = oneshot::channel();
        if self
            .tx
            .send(Box::new(move |app| {
                let _ = tx.send(f(app));
            }))
            .is_err()
        {
            return Err(ToolError::internal("the application is shutting down"));
        }
        (self.repaint)();
        rx.await
            .map_err(|_| ToolError::internal("the application is shutting down"))?
    }
}

#[async_trait]
impl AgentHost for AppHostClient {
    async fn connection(&self, id: &str) -> ToolResult<AgentConnection> {
        let id = id.to_string();
        self.request(move |app| app.agent_connection(&id)).await
    }

    async fn connections(&self) -> ToolResult<Vec<sqlr_core::ConnectionConfig>> {
        self.request(|app| Ok(app.agent_connections())).await
    }

    async fn folders(&self) -> ToolResult<Vec<String>> {
        self.request(|app| Ok(app.folders.clone())).await
    }

    async fn profiles(&self) -> ToolResult<Vec<ConnectionProfile>> {
        self.request(|app| Ok(app.profiles.clone())).await
    }

    async fn save_profile(&self, profile: ConnectionProfile) -> ToolResult<()> {
        self.request(move |app| {
            app.engine.save_profile(app.config_dir.clone(), profile);
            app.reload_profiles();
            Ok(())
        })
        .await
    }

    async fn delete_profile(&self, id: &str) -> ToolResult<()> {
        let id = id.to_string();
        self.request(move |app| {
            app.engine
                .delete_profile(app.config_dir.clone(), id.clone());
            app.layered.forget(&Level::Profile(id));
            app.reload_profiles();
            Ok(())
        })
        .await
    }

    async fn drivers(&self) -> ToolResult<Vec<DriverManifest>> {
        self.request(|app| Ok(app.engine.manifests())).await
    }

    async fn secret_presence(&self, id: &str) -> ToolResult<BTreeMap<String, bool>> {
        let id = id.to_string();
        let (connection, secrets) = self
            .request(move |app| Ok((app.agent_connection(&id)?, app.secret_store.clone())))
            .await?;
        let id = connection.config.id.clone();
        let fields: Vec<String> = connection
            .manifest
            .fields
            .iter()
            .filter(|field| field.secret)
            .map(|field| field.key.clone())
            .collect();
        let save = connection.config.save_secrets;
        let entered = connection.secrets.clone();
        if !save {
            return Ok(fields
                .into_iter()
                .map(|key| {
                    let stored = entered.0.get(&key).is_some_and(|value| !value.is_empty());
                    (key, stored)
                })
                .collect());
        }
        tokio::task::spawn_blocking(move || {
            fields
                .into_iter()
                .map(|key| {
                    let stored = secrets.get(&id, &key).ok().flatten().is_some();
                    (key, stored)
                })
                .collect::<BTreeMap<_, _>>()
        })
        .await
        .map_err(|e| ToolError::internal(format!("reading secret presence failed: {e}")))
    }

    async fn settings(&self) -> ToolResult<Vec<SettingEntry>> {
        self.request(|app| Ok(app.agent_settings())).await
    }

    async fn set_setting(
        &self,
        id: &str,
        level: SettingLevel,
        level_id: Option<&str>,
        value: Option<SettingValue>,
    ) -> ToolResult<()> {
        let id = id.to_string();
        let level_id = level_id.map(str::to_string);
        self.request(move |app| {
            let level = match level {
                SettingLevel::Global => Level::Global,
                SettingLevel::Profile => Level::Profile(level_id.unwrap_or_default()),
                SettingLevel::Connection => Level::Connection(level_id.unwrap_or_default()),
            };
            app.layered
                .set(&id, &level, value)
                .map_err(|e| ToolError::invalid(e.to_string()))?;
            app.reload_live_settings();
            app.save_settings_now();
            app.notify_as(ToastKind::Info, format!("Agent updated setting {id}"));
            Ok(())
        })
        .await
    }

    async fn keymap(&self) -> ToolResult<Vec<KeymapEntry>> {
        self.request(|app| Ok(app.agent_keymap())).await
    }

    async fn set_keymap(&self, action: &str, chords: Option<Vec<String>>) -> ToolResult<()> {
        let action = action.to_string();
        self.request(move |app| {
            let action_id = sqlr_core::ActionId::from_id(&action)
                .ok_or_else(|| ToolError::invalid("unknown action"))?;
            match chords {
                Some(chords) => {
                    let parsed: Vec<sqlr_core::Chord> = chords
                        .iter()
                        .filter_map(|chord| sqlr_core::Chord::parse(chord))
                        .collect();
                    app.keymap.keymap.set_chords(action_id, parsed);
                }
                None => app.keymap.keymap.unbind(action_id),
            }
            app.keymap
                .save(&app.config_dir)
                .map_err(|e| ToolError::internal(e.to_string()))?;
            app.notify_as(ToastKind::Info, format!("Agent updated shortcut {action}"));
            Ok(())
        })
        .await
    }

    async fn write_connection(&self, write: ConnectionWrite) -> ToolResult<()> {
        let (tx, rx) = oneshot::channel();
        if self
            .tx
            .send(Box::new(move |app| {
                if let Err(error) = app.agent_write_connection(write, tx) {
                    // The ack sender moved into the app; report a failure that never reached it.
                    tracing::warn!(%error.message, "agent connection write was refused");
                }
            }))
            .is_err()
        {
            return Err(ToolError::internal("the application is shutting down"));
        }
        (self.repaint)();
        rx.await
            .map_err(|_| ToolError::internal("the application is shutting down"))?
    }

    async fn folder(&self, op: FolderOp) -> ToolResult<()> {
        self.request(move |app| {
            app.agent_folder(op);
            Ok(())
        })
        .await
    }

    async fn delete(&self, target: &str, id: &str) -> ToolResult<()> {
        let target = target.to_string();
        let id = id.to_string();
        self.request(move |app| app.agent_delete(&target, &id))
            .await
    }

    async fn approve(&self, request: ApprovalRequest) -> ToolResult<()> {
        let (tx, rx) = oneshot::channel();
        self.request(move |app| {
            app.queue_approval(request, tx);
            Ok(())
        })
        .await?;
        rx.await.unwrap_or_else(|_| Err(ToolError::denied()))
    }

    async fn tabs(&self) -> ToolResult<Vec<TabSummary>> {
        self.request(|app| Ok(app.agent_tabs())).await
    }

    async fn tab(&self, id: u64) -> ToolResult<TabDetail> {
        self.request(move |app| app.agent_tab(id)).await
    }

    async fn edit_tab(
        &self,
        id: u64,
        expected_revision: u64,
        edit: TabEdit,
    ) -> ToolResult<TabDetail> {
        self.request(move |app| app.agent_edit_tab(id, expected_revision, edit))
            .await
    }

    async fn tab_statements(&self, id: u64, target: RunTarget) -> ToolResult<Vec<String>> {
        self.request(move |app| app.agent_tab_statements(id, target))
            .await
    }

    async fn run_tab(
        &self,
        id: u64,
        target: RunTarget,
        max_rows: usize,
        statements: Vec<String>,
    ) -> ToolResult<Vec<u64>> {
        self.request(move |app| app.run_tab_for_agent(id, target, max_rows, &statements))
            .await
    }

    async fn tab_result(&self, id: u64, query: u64) -> ToolResult<TabResultRef> {
        self.request(move |app| app.agent_tab_result(id, query))
            .await
    }

    async fn open_tab(&self, open: OpenTab) -> ToolResult<TabDetail> {
        self.request(move |app| app.agent_open_tab(open)).await
    }

    async fn show(&self, view: ShowView, open_allowed: bool) -> ToolResult<Shown> {
        self.request(move |app| app.agent_show(view, open_allowed))
            .await
    }

    async fn toast(&self, text: &str) {
        let text = text.to_string();
        let _ = self
            .request(move |app| {
                app.notify(text);
                Ok(())
            })
            .await;
    }
}

/// Seconds a request is on screen before it can be allowed.
const ALLOW_AFTER: f64 = 0.7;

pub struct PendingApproval {
    pub request: ApprovalRequest,
    pub reply: Option<oneshot::Sender<ToolResult<()>>>,
    pub deadline: Instant,
}

impl PendingApproval {
    pub fn answer(&mut self, result: ToolResult<()>) {
        if let Some(reply) = self.reply.take() {
            let _ = reply.send(result);
        }
    }
}

/// A running server and the runtime that owns its tasks.
pub struct RunningMcp {
    pub server: McpServer,
    pub runtime: Option<tokio::runtime::Runtime>,
}

impl Drop for RunningMcp {
    fn drop(&mut self) {
        // `McpServer::drop` cancels the listener and removes the discovery file; the runtime
        // is shut down without waiting for a stuck client.
        if let Some(runtime) = self.runtime.take() {
            runtime.shutdown_background();
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum McpStatus {
    #[default]
    Stopped,
    Starting,
    Running,
    PortBusy,
    KeychainError,
    Error,
}

impl McpStatus {
    pub fn label(&self) -> &'static str {
        match self {
            Self::Stopped => "Stopped",
            Self::Starting => "Starting",
            Self::Running => "Running",
            Self::PortBusy => "Port busy",
            Self::KeychainError => "Keychain error",
            Self::Error => "Error",
        }
    }

    pub fn is_running(&self) -> bool {
        *self == Self::Running
    }
}

/// What Settings → Agents shows of the running server.
#[derive(Clone, Debug, Default)]
pub struct McpPrefs {
    pub status: McpStatus,
    pub url: Option<String>,
    pub sessions: usize,
    pub error: Option<String>,
    pub token_present: bool,
    /// A token rotation is in progress.
    pub rotating: bool,
}

/// One connection in Settings → Agents' access list.
#[derive(Clone, Debug)]
pub struct AgentAccessRow {
    pub id: String,
    pub name: String,
    pub driver: String,
    pub driver_name: String,
    pub folder: Option<String>,
    pub profile: Option<String>,
    pub access: sqlr_core::AgentAccess,
}

type StartResult = Result<RunningMcp, (McpStatus, String)>;

/// A token rotation in progress: the server is with the rotation thread until it answers.
struct Rotation {
    result: mpsc::Receiver<(RunningMcp, Result<(), TokenError>)>,
    url: String,
}

pub struct AgentsUi {
    pub status: McpStatus,
    pub running: Option<RunningMcp>,
    pub last_error: Option<String>,
    start: Option<mpsc::Receiver<StartResult>>,
    rotation: Option<Rotation>,
    seen_enabled: bool,
    seen_port: u16,
    failed_port: Option<u16>,
    /// When a busy port is tried again: the program holding it may have quit.
    retry_at: Option<Instant>,
}

impl Default for AgentsUi {
    fn default() -> Self {
        Self {
            status: McpStatus::Stopped,
            running: None,
            last_error: None,
            start: None,
            rotation: None,
            seen_enabled: false,
            seen_port: 0,
            failed_port: None,
            retry_at: None,
        }
    }
}

/// How long a busy port is left alone before the server tries it again.
const PORT_RETRY: Duration = Duration::from_secs(30);

impl AgentsUi {
    /// Tries the port that failed again at the next [`Self::sync`].
    pub fn retry(&mut self) {
        self.failed_port = None;
        self.retry_at = None;
    }

    /// Whether the server is on but could not start.
    pub fn failed(&self) -> bool {
        matches!(
            self.status,
            McpStatus::PortBusy | McpStatus::KeychainError | McpStatus::Error
        )
    }

    pub fn url(&self) -> Option<String> {
        match (&self.running, &self.rotation) {
            (Some(running), _) => Some(running.server.url().to_string()),
            (None, Some(rotation)) => Some(rotation.url.clone()),
            (None, None) => None,
        }
    }

    /// Whether a token rotation is in progress.
    pub fn rotating(&self) -> bool {
        self.rotation.is_some()
    }

    pub fn sessions(&self) -> usize {
        self.running
            .as_ref()
            .map_or(0, |r| r.server.session_count())
    }

    pub fn token(&self) -> Option<String> {
        self.running.as_ref().map(|r| r.server.token().to_string())
    }

    pub fn client_config(&self) -> Option<String> {
        self.running.as_ref().map(|r| r.server.client_config())
    }

    /// Starts or stops the server to follow the settings. Called after every frame that
    /// changes them.
    #[expect(
        clippy::too_many_arguments,
        reason = "the enabled flag, port, engine, host, data directory, token store and repaint callback are independent dependencies handed over once per frame by the app; a parameter struct would be built per frame only to be unpacked here"
    )]
    pub fn sync(
        &mut self,
        enabled: bool,
        port: u16,
        engine: Arc<Engine>,
        host: Arc<dyn AgentHost>,
        data_dir: std::path::PathBuf,
        token_store: Arc<dyn McpTokenStore>,
        repaint: Arc<dyn Fn() + Send + Sync>,
    ) {
        let result = self
            .start
            .as_ref()
            .and_then(|receiver| match receiver.try_recv() {
                Ok(result) => Some(result),
                Err(mpsc::TryRecvError::Empty) => None,
                Err(mpsc::TryRecvError::Disconnected) => Some(Err((
                    McpStatus::Error,
                    "internal panic: MCP startup worker stopped".into(),
                ))),
            });
        if let Some(result) = result {
            self.start = None;
            match result {
                Ok(running) => {
                    self.status = McpStatus::Running;
                    self.last_error = None;
                    self.running = Some(running);
                }
                Err((status, error)) => {
                    // The retries of a busy port are not worth a line each.
                    if self.last_error.as_ref() != Some(&error) {
                        tracing::warn!(
                            target: "sqlr_mcp",
                            ?status,
                            error = %error,
                            "MCP server did not start"
                        );
                    }
                    self.retry_at =
                        (status == McpStatus::PortBusy).then(|| Instant::now() + PORT_RETRY);
                    self.status = status;
                    self.last_error = Some(error);
                    self.failed_port = Some(self.seen_port);
                }
            }
        }
        if !enabled {
            self.running = None;
            self.start = None;
            self.rotation = None;
            self.status = McpStatus::Stopped;
            self.seen_enabled = false;
            self.seen_port = port;
            self.failed_port = None;
            self.last_error = None;
            return;
        }
        // The server is with the rotation thread: it comes back before anything changes.
        if self.rotation.is_some() {
            return;
        }
        let port_changed = self.seen_port != 0 && self.seen_port != port;
        self.seen_enabled = true;
        self.seen_port = port;
        if self.start.is_some() {
            return;
        }
        if port_changed {
            self.running = None;
            self.status = McpStatus::Stopped;
            self.failed_port = None;
        }
        if self.failed_port == Some(port) {
            if self.retry_at.is_none_or(|at| Instant::now() < at) {
                return;
            }
            self.retry();
        }
        if self.running.is_some() {
            self.status = McpStatus::Running;
            return;
        }
        // A port still busy keeps saying so while it is tried again.
        if self.status != McpStatus::PortBusy {
            self.status = McpStatus::Starting;
        }
        let (tx, rx) = mpsc::channel();
        self.start = Some(rx);
        std::thread::Builder::new()
            .name("sqlr-mcp-start".into())
            .spawn(move || {
                let runtime = tokio::runtime::Builder::new_multi_thread()
                    .worker_threads(2)
                    .thread_name("sqlr-mcp")
                    .enable_all()
                    .build();
                let result = match runtime {
                    Ok(runtime) => {
                        let options = StartOptions {
                            port,
                            data_dir,
                            engine,
                            host,
                            token_store,
                            app_version: env!("CARGO_PKG_VERSION").to_string(),
                        };
                        match runtime.block_on(McpServer::start(options)) {
                            Ok(server) => Ok(RunningMcp {
                                server,
                                runtime: Some(runtime),
                            }),
                            Err(error) => Err(start_error(error)),
                        }
                    }
                    Err(error) => Err((McpStatus::Error, error.to_string())),
                };
                let _ = tx.send(result);
                repaint();
            })
            .ok();
    }

    /// Stops the server; pending approvals are denied by the app when it is dropped.
    pub fn stop(&mut self) {
        self.running = None;
        self.start = None;
        self.rotation = None;
        self.status = McpStatus::Stopped;
    }

    /// Starts a token rotation on a background thread: the keychain write and the session
    /// drop never block the UI. [`Self::poll_rotation`] hands the server back with the
    /// outcome; `repaint` wakes the UI when it is ready.
    pub fn rotate(&mut self, repaint: Arc<dyn Fn() + Send + Sync>) -> Result<(), RotateError> {
        if self.rotation.is_some() {
            return Err(RotateError::InProgress);
        }
        let Some(mut running) = self.running.take() else {
            return Err(RotateError::NotRunning);
        };
        let url = running.server.url().to_string();
        let (tx, rx) = mpsc::channel();
        std::thread::Builder::new()
            .name("sqlr-mcp-rotate".into())
            .spawn(move || {
                let result = running
                    .runtime
                    .as_ref()
                    .expect("a running runtime")
                    .block_on(running.server.rotate_token());
                let _ = tx.send((running, result));
                repaint();
            })
            .map_err(RotateError::Spawn)?;
        self.rotation = Some(Rotation { result: rx, url });
        Ok(())
    }

    /// The outcome of the rotation in progress once it finished, with the server running
    /// again; `None` while it runs or when none was started.
    pub fn poll_rotation(&mut self) -> Option<Result<(), RotateError>> {
        let rotation = self.rotation.as_ref()?;
        let outcome = match rotation.result.try_recv() {
            Ok((running, result)) => {
                self.running = Some(running);
                result.map_err(RotateError::from)
            }
            Err(mpsc::TryRecvError::Empty) => return None,
            Err(mpsc::TryRecvError::Disconnected) => Err(RotateError::Stopped),
        };
        self.rotation = None;
        Some(outcome)
    }
}

/// Why the MCP token could not be rotated.
#[derive(Debug, thiserror::Error)]
pub enum RotateError {
    /// There is no running server to rotate for.
    #[error("The MCP server is not running")]
    NotRunning,
    /// A rotation is already in progress.
    #[error("The token is already being rotated")]
    InProgress,
    /// The rotation thread could not start.
    #[error("{0}")]
    Spawn(#[source] std::io::Error),
    /// The rotation thread ended without an answer.
    #[error("The rotation stopped without an answer")]
    Stopped,
    /// The server could not replace the keychain token.
    #[error(transparent)]
    Token(#[from] TokenError),
}

fn start_error(error: StartError) -> (McpStatus, String) {
    match error {
        StartError::PortBusy { port } => (McpStatus::PortBusy, format!("Port {port} is in use")),
        StartError::Keychain(error) => (McpStatus::KeychainError, error.to_string()),
        StartError::DataDir(error) | StartError::Other(error) => {
            (McpStatus::Error, error.to_string())
        }
        StartError::Discovery(error) => (McpStatus::Error, error.to_string()),
    }
}

impl SqlrApp {
    fn reload_live_settings(&mut self) {
        self.settings = sqlr_store::Settings::resolve(&self.layered, None);
        self.apply_engine_settings();
    }

    fn save_settings_now(&mut self) {
        if let Some(ctx) = self.ui_ctx.clone() {
            self.save_settings(&ctx);
        }
    }

    pub(crate) fn agent_connection(&self, id: &str) -> ToolResult<AgentConnection> {
        let config = self
            .connections
            .iter()
            .find(|config| config.id == id)
            .cloned()
            .ok_or_else(|| ToolError::not_found("Unknown connection"))?;
        let manifest = self
            .engine
            .manifest(&config.driver)
            .ok_or_else(|| ToolError::invalid("The driver is not installed"))?;
        let profile = self.profile_for(&config);
        let secrets = self.entered_secrets.get(id).cloned().unwrap_or_default();
        Ok(AgentConnection {
            config,
            secrets,
            profile,
            manifest,
        })
    }

    fn agent_connections(&self) -> Vec<sqlr_core::ConnectionConfig> {
        self.connections.clone()
    }

    /// Every saved connection as Settings → Agents lists it, with the names a person
    /// recognizes rather than driver and profile ids.
    pub(crate) fn agent_access_rows(&self) -> Vec<AgentAccessRow> {
        self.connections
            .iter()
            .map(|cfg| AgentAccessRow {
                id: cfg.id.clone(),
                name: cfg.name.clone(),
                driver: cfg.driver.clone(),
                driver_name: self
                    .engine
                    .manifest(&cfg.driver)
                    .map_or_else(|| cfg.driver.clone(), |manifest| manifest.name),
                folder: cfg.group.clone(),
                profile: cfg.profile.as_deref().and_then(|id| {
                    self.profiles
                        .iter()
                        .find(|profile| profile.id == id)
                        .map(|profile| profile.name.clone())
                }),
                access: cfg.agent_access,
            })
            .collect()
    }

    fn agent_settings(&self) -> Vec<SettingEntry> {
        let stored = self.layered.stored_values();
        let mut values_by_id: BTreeMap<String, BTreeMap<String, Value>> = BTreeMap::new();
        for (level, id, value) in stored {
            values_by_id
                .entry(id)
                .or_default()
                .insert(level, value.to_json());
        }
        sqlr_core::setting_defs()
            .iter()
            .filter(|def| def.agent_readable)
            .map(|def| {
                let mut values = values_by_id.remove(def.id).unwrap_or_default();
                if !values.contains_key("global") {
                    values.insert("global".into(), def.default.to_json());
                }
                SettingEntry {
                    id: def.id.to_string(),
                    section: def.section.to_string(),
                    label: def.label.to_string(),
                    description: def.description.to_string(),
                    kind: sqlr_mcp::policy::setting_kind_json(def.kind),
                    default: def.default.to_json(),
                    allowed_levels: match def.levels {
                        sqlr_core::Levels::GlobalOnly => vec!["global".into()],
                        sqlr_core::Levels::All => {
                            vec!["global".into(), "profile".into(), "connection".into()]
                        }
                    },
                    safety: match def.safety {
                        sqlr_core::Safety::None => "none",
                        sqlr_core::Safety::TightenOnly => "tighten_only",
                    }
                    .into(),
                    agent_readable: def.agent_readable,
                    agent_writable: def.agent_writable,
                    values,
                }
            })
            .collect()
    }

    fn agent_keymap(&self) -> Vec<KeymapEntry> {
        let parts = self.keymap.keymap.to_parts(&self.keymap.preset);
        let differs: HashMap<&str, Vec<String>> = parts
            .iter()
            .map(|(id, chords)| (*id, chords.clone()))
            .collect();
        sqlr_core::ActionId::ALL
            .iter()
            .map(|action| KeymapEntry {
                action: action.id().to_string(),
                label: action.label().to_string(),
                group: action.group().to_string(),
                chords: self
                    .keymap
                    .keymap
                    .chords_for(*action)
                    .iter()
                    .map(|chord| chord.to_text())
                    .collect(),
                differs_from_preset: differs.contains_key(action.id()),
            })
            .collect()
    }

    fn agent_write_connection(
        &mut self,
        write: ConnectionWrite,
        ack: oneshot::Sender<ToolResult<()>>,
    ) -> ToolResult<()> {
        let id = write.config.id.clone();
        // Defence in depth: exposure is changed only from the dialog or the explorer.
        match self.connection(&id) {
            Some(existing) if write.config.agent_access != existing.agent_access => {
                return Err(ToolError::invalid(
                    "agent_access is human-only and cannot be written by an agent",
                ));
            }
            None if write.config.agent_access != sqlr_core::AgentAccess::None => {
                return Err(ToolError::invalid(
                    "an agent-created connection is never exposed",
                ));
            }
            _ => {}
        }
        tracing::info!(
            target: "sqlr_mcp",
            connection = %id,
            fields = ?write.secrets.keys().collect::<Vec<_>>(),
            removed_fields = ?write.remove_secrets,
            "agent connection write"
        );
        let mut secrets = sqlr_core::Secrets::default();
        for (key, value) in write.secrets {
            secrets.0.insert(key, value);
        }
        for key in write.remove_secrets {
            secrets.0.insert(key, String::new());
        }
        if !write.config.save_secrets {
            let entered = self.entered_secrets.entry(id.clone()).or_default();
            for (key, value) in &secrets.0 {
                if value.is_empty() {
                    entered.0.remove(key);
                } else {
                    entered.0.insert(key.clone(), value.clone());
                    self.entered_with_edit.insert(id.clone());
                }
            }
            if entered.0.is_empty() {
                self.entered_secrets.remove(&id);
            }
        }
        let name = write.config.name.clone();
        self.store.send(crate::store_worker::StoreOp::Save {
            cfg: write.config,
            secrets,
            editing: true,
        });
        self.pending_connection_writes
            .entry(id)
            .or_default()
            .push((ack, name));
        Ok(())
    }

    fn agent_folder(&mut self, op: FolderOp) {
        use crate::store_worker::StoreOp;
        let target = match op {
            FolderOp::Create { name } => StoreOp::CreateFolder(name),
            FolderOp::Rename { from, to } => StoreOp::RenameFolder { from, to },
            FolderOp::Move { name, target } => {
                let target = match target {
                    sqlr_mcp::host::MoveTarget::End => sqlr_store::MoveTarget::End,
                    sqlr_mcp::host::MoveTarget::Before { id } => sqlr_store::MoveTarget::Before(id),
                    sqlr_mcp::host::MoveTarget::After { id } => sqlr_store::MoveTarget::After(id),
                    sqlr_mcp::host::MoveTarget::Into { id } => sqlr_store::MoveTarget::Into(id),
                };
                StoreOp::MoveFolder {
                    folder: name,
                    target,
                }
            }
        };
        self.store.send(target);
        self.notify_as(ToastKind::Info, "Agent updated a folder".to_string());
    }

    fn agent_delete(&mut self, target: &str, id: &str) -> ToolResult<()> {
        use crate::store_worker::StoreOp;
        match target {
            "connection" => {
                let Some(cfg) = self.connection(id).cloned() else {
                    return Err(ToolError::not_found("Unknown connection"));
                };
                let Some(manifest) = self.engine.manifest(&cfg.driver) else {
                    return Err(ToolError::invalid("The driver is not installed"));
                };
                let name = cfg.name.clone();
                self.store.send(StoreOp::Delete { cfg, manifest });
                self.connections.retain(|config| config.id != id);
                self.engine.disconnect(id);
                self.engine.invalidate_catalog(id);
                self.notify_as(ToastKind::Info, format!("Agent deleted connection {name}"));
                Ok(())
            }
            "folder" => {
                self.store.send(StoreOp::DeleteFolder(id.to_string()));
                self.notify_as(ToastKind::Info, format!("Agent deleted folder {id}"));
                Ok(())
            }
            "profile" => {
                let name = self
                    .profiles
                    .iter()
                    .find(|p| p.id == id)
                    .map_or(id, |p| p.name.as_str())
                    .to_string();
                self.engine
                    .delete_profile(self.config_dir.clone(), id.to_string());
                self.layered.forget(&Level::Profile(id.to_string()));
                self.reload_profiles();
                self.notify_as(ToastKind::Info, format!("Agent deleted profile {name}"));
                Ok(())
            }
            _ => Err(ToolError::invalid("Unknown delete target")),
        }
    }

    fn agent_tabs(&self) -> Vec<TabSummary> {
        self.dock
            .iter_all_tabs()
            .filter(|(_, tab)| tab.is_sql_editor())
            .map(|(_, tab)| TabSummary {
                id: tab.key,
                title: tab.title.clone(),
                connection_id: tab.conn.clone(),
                database: tab.database.clone(),
                dirty: tab.dirty,
                revision: tab.editor.revision(),
                busy: tab.is_running(&self.engine),
            })
            .collect()
    }

    fn agent_tab(&self, id: u64) -> ToolResult<TabDetail> {
        let tab = self
            .dock
            .iter_all_tabs()
            .find(|(_, tab)| tab.key == id)
            .map(|(_, tab)| tab)
            .ok_or_else(|| ToolError::not_found("Unknown tab"))?;
        if !tab.is_sql_editor() {
            return Err(ToolError::invalid("Only SQL query tabs are available"));
        }
        Ok(self.agent_tab_detail(tab))
    }

    /// A tab as the host reports it. The run, the transaction and the selection are read
    /// from memory only; the MCP layer passes them on for exposed Connections alone.
    fn agent_tab_detail(&self, tab: &crate::tabs::QueryTab) -> TabDetail {
        let engine = &self.engine;
        let transaction_open = tab.conn.as_deref().is_some_and(|conn| {
            engine
                .transaction(&tab.session(engine, conn))
                .is_some_and(|tx| tx.is_open())
        });
        TabDetail {
            id: tab.key,
            title: tab.title.clone(),
            connection_id: tab.conn.clone(),
            database: tab.database.clone(),
            dirty: tab.dirty,
            revision: tab.editor.revision(),
            busy: tab.is_running(engine),
            text: tab.editor.text(),
            caret: tab.editor.caret_char(),
            selection: tab.editor.selection_chars(),
            last_run: tab.last_run_ids(engine).iter().map(|q| q.0).collect(),
            transaction_open,
            grid_selection: grid_selection(engine, tab),
        }
    }

    fn agent_edit_tab(
        &mut self,
        id: u64,
        expected_revision: u64,
        edit: TabEdit,
    ) -> ToolResult<TabDetail> {
        let Some(tab) = crate::app::tab_mut(&mut self.dock, id) else {
            return Err(ToolError::not_found("Unknown tab"));
        };
        let current = tab.editor.revision();
        if current != expected_revision {
            return Err(ToolError::conflict(current));
        }
        tab.dirty = true;
        let changes = match edit {
            TabEdit::Replace(text) => tab.editor.replace_all(&text),
            TabEdit::Edits(edits) => tab.editor.replace_ranges(
                &edits
                    .into_iter()
                    .map(|edit| (edit.start..edit.end, edit.text))
                    .collect::<Vec<_>>(),
            ),
        };
        if let Some(first) = changes.first() {
            tab.editor.highlight_agent_edit(first.start_char);
        }
        self.agent_tab(id)
    }

    fn agent_tab_result(&self, id: u64, query: u64) -> ToolResult<TabResultRef> {
        let tab = self
            .dock
            .iter_all_tabs()
            .find(|(_, tab)| tab.key == id)
            .map(|(_, tab)| tab)
            .ok_or_else(|| ToolError::not_found("The tab is closed"))?;
        if !tab.last_run_ids(&self.engine).iter().any(|q| q.0 == query) {
            return Err(ToolError::not_found(
                "The tab ran again or no longer shows this result",
            ));
        }
        Ok(TabResultRef {
            connection_id: tab.conn.clone(),
            query,
        })
    }

    /// Opens a new unsaved SQL Editor tab for an agent, beside the active one.
    fn agent_open_tab(&mut self, open: OpenTab) -> ToolResult<TabDetail> {
        if self.connection(&open.connection_id).is_none() {
            return Err(ToolError::not_found("Unknown connection"));
        }
        let key = self.new_tab(
            open.title.clone(),
            Some(open.connection_id.clone()),
            &open.text,
        );
        let title = match crate::app::tab_mut(&mut self.dock, key) {
            Some(tab) => {
                tab.database = open.database;
                tab.dirty = true;
                tab.title.clone()
            }
            None => return Err(ToolError::internal("the new tab is missing")),
        };
        self.notify_as(
            ToastKind::Info,
            format!("Agent opened the tab \u{201c}{title}\u{201d}"),
        );
        self.agent_tab(key)
    }

    /// Whether showing `view` opens a new tab rather than focusing an open one.
    fn show_opens_tab(&self, view: &ShowView) -> bool {
        match view {
            ShowView::Explorer { .. } | ShowView::Explain { .. } => false,
            ShowView::Ddl {
                connection_id,
                node,
            } => self.ddl_tab(connection_id, node).is_none(),
            ShowView::TableData { .. } => true,
            ShowView::ErDiagram {
                connection_id,
                database,
                schema,
                tables,
            } => self
                .er_diagram_tab(connection_id, database.as_deref(), schema, Some(tables))
                .is_none(),
        }
    }

    /// Brings a view to the front for an agent, with a toast naming it. Without
    /// `open_allowed` a view that would open a new tab answers the tab limit.
    fn agent_show(&mut self, view: ShowView, open_allowed: bool) -> ToolResult<Shown> {
        if !open_allowed && self.show_opens_tab(&view) {
            return Err(ToolError::tab_limit());
        }
        let before: std::collections::HashSet<u64> =
            self.dock.iter_all_tabs().map(|(_, tab)| tab.key).collect();
        let notice = match view {
            ShowView::Explorer {
                connection_id,
                path,
            } => {
                let (name, group) = self
                    .connection(&connection_id)
                    .map(|cfg| (cfg.name.clone(), cfg.group.clone()))
                    .ok_or_else(|| ToolError::not_found("Unknown connection"))?;
                self.show_connections();
                self.tree.reveal(
                    &connection_id,
                    group.as_deref(),
                    sqlr_core::NodePath(path.clone()),
                );
                let target = path.last().cloned().unwrap_or(name);
                self.notify_as(
                    ToastKind::Info,
                    format!("Agent showed {target} in the Explorer"),
                );
                return Ok(Shown::default());
            }
            ShowView::Ddl {
                connection_id,
                node,
            } => {
                self.open_ddl(&connection_id, &node);
                format!("Agent opened the DDL of {}", node.name)
            }
            ShowView::TableData {
                connection_id,
                node,
            } => {
                self.open_data(&connection_id, &node);
                format!("Agent opened the data of {}", node.name)
            }
            ShowView::ErDiagram {
                connection_id,
                database,
                schema,
                tables,
            } => {
                self.open_er_diagram(&connection_id, database, schema, Some(tables));
                "Agent opened an ER diagram".to_string()
            }
            ShowView::Explain {
                tab_id,
                statement,
                analyze,
            } => {
                let engine = self.engine.clone();
                let Some(tab) = self.agent_sql_tab(tab_id)? else {
                    return Err(ToolError::not_found("Unknown tab"));
                };
                let Some(conn) = tab.conn.clone() else {
                    return Err(ToolError::invalid("The tab has no connection"));
                };
                // The MCP layer obtained the Approval an Analyze of a write needs.
                tab.start_explain(&engine, &conn, statement, analyze, false);
                let title = tab.title.clone();
                self.focus_tab(tab_id);
                self.notify_as(
                    ToastKind::Info,
                    format!("Agent explained a statement in \u{201c}{title}\u{201d}"),
                );
                return Ok(Shown {
                    tab_id: Some(tab_id),
                    opened: false,
                });
            }
        };
        let active = self.active_key();
        self.notify_as(ToastKind::Info, notice);
        Ok(Shown {
            tab_id: active,
            opened: active.is_some_and(|key| !before.contains(&key)),
        })
    }
}

/// The selected cells of the result grid `tab` shows, in the result value mapping, within
/// the cell and byte caps. Reads memory only; the result's read guard is released before
/// returning.
fn grid_selection(engine: &Engine, tab: &crate::tabs::QueryTab) -> Vec<GridCell> {
    use sqlr_mcp::results::{MAX_SELECTION_BYTES, MAX_SELECTION_CELLS, cell_json};
    let Some(q) = tab.shown_query(engine) else {
        return Vec::new();
    };
    let Some(grid) = tab.grids.get(&q) else {
        return Vec::new();
    };
    let cells = grid.selection_cells(MAX_SELECTION_CELLS);
    if cells.is_empty() {
        return Vec::new();
    }
    let Some(result) = engine.result(q) else {
        return Vec::new();
    };
    let result = result.read();
    let columns = result.rows.columns();
    let mut out = Vec::new();
    let mut bytes = 0usize;
    for (row, col) in cells {
        let (Some(column), Some(cell)) = (columns.get(col), result.rows.cell(row, col)) else {
            continue;
        };
        let value = cell_json(cell, column.hint);
        bytes += serde_json::to_string(&value).map_or(0, |text| text.len());
        if bytes > MAX_SELECTION_BYTES {
            break;
        }
        out.push(GridCell {
            column: column.name.clone(),
            row,
            value,
        });
    }
    out
}

impl SqlrApp {
    /// Handles the agent requests queued for the UI thread, then syncs the server lifecycle.
    #[doc(hidden)]
    pub fn mcp_stopped_for_tests(&self) -> bool {
        self.mcp.status == McpStatus::Stopped
    }

    #[doc(hidden)]
    pub fn mcp_running_for_tests(&self) -> bool {
        self.mcp.status.is_running()
    }

    #[doc(hidden)]
    pub fn agents_enabled_for_tests(&self) -> bool {
        self.settings.agents_enabled
    }

    #[doc(hidden)]
    pub fn agent_access_for_tests(&self, id: &str) -> sqlr_core::AgentAccess {
        self.connection(id)
            .map_or(sqlr_core::AgentAccess::None, |config| config.agent_access)
    }

    /// Turns the MCP server on or off from the toolbar toggle and saves the setting in the
    /// background (the server follows it on the next tick).
    pub(crate) fn set_agents_enabled(&mut self, enabled: bool, ctx: &egui::Context) {
        if self.settings.agents_enabled == enabled {
            return;
        }
        self.settings.agents_enabled = enabled;
        if let Err(error) = self.layered.set(
            "agents.enabled",
            &Level::Global,
            Some(SettingValue::Bool(enabled)),
        ) {
            self.notify(format!("Could not change agent access: {error}"));
            return;
        }
        self.save_settings(ctx);
    }

    #[doc(hidden)]
    pub fn set_mcp_enabled_for_tests(&mut self, enabled: bool) {
        self.settings.agents_enabled = enabled;
    }

    #[doc(hidden)]
    pub fn queue_approval_for_tests(&mut self) -> tokio::sync::oneshot::Receiver<ToolResult<()>> {
        let (tx, rx) = tokio::sync::oneshot::channel();
        let request = ApprovalRequest {
            session_id: "test-session".into(),
            client_name: "test-agent".into(),
            client_version: "1.0".into(),
            risk: Risk::Destructive,
            connection: Some("Production".into()),
            profile: Some("Production".into()),
            database: Some("app".into()),
            exposure: Some("write".into()),
            statement: Some("drop table users".into()),
            target: None,
            consequences: None,
        };
        self.queue_approval(request, tx);
        rx
    }

    /// Puts every queued approval past its deadline, as if nobody answered in time.
    #[doc(hidden)]
    pub fn expire_approvals_for_tests(&mut self) {
        for pending in &mut self.pending_approvals {
            pending.deadline = Instant::now();
        }
    }

    /// An MCP server state on this app's engine and host, without a listener: a test calls
    /// `sqlr_mcp::tools::call` with it and steps the app to answer the host requests.
    #[doc(hidden)]
    pub fn agent_server_for_tests(&self) -> Arc<sqlr_mcp::state::ServerState> {
        let host = Arc::new(AppHostClient::new(self.host_tx.clone(), Arc::new(|| {})));
        Arc::new(sqlr_mcp::state::ServerState::new(
            self.engine.clone(),
            host,
            0,
            "test".into(),
        ))
    }

    /// The Explorer's selected Node, as a Connection and a path.
    #[doc(hidden)]
    pub fn explorer_selection_for_tests(&self) -> Option<(String, Vec<String>)> {
        self.tree
            .selected
            .as_ref()
            .map(|(conn, path)| (conn.clone(), path.segments().to_vec()))
    }

    /// The active tab's key, title, text and dirty flag.
    #[doc(hidden)]
    pub fn active_tab_for_tests(&mut self) -> Option<(u64, String, String, bool)> {
        let key = self.active_key()?;
        self.dock
            .iter_all_tabs()
            .find(|(_, tab)| tab.key == key)
            .map(|(_, tab)| (tab.key, tab.title.clone(), tab.editor.text(), tab.dirty))
    }

    #[doc(hidden)]
    pub fn open_agents_settings_for_tests(&mut self) {
        self.open_preferences_section("Agents");
    }

    #[doc(hidden)]
    pub fn terminal_shell_for_tests(&self) -> String {
        self.terminal.config().shell.clone()
    }

    #[doc(hidden)]
    pub fn terminal_visible_for_tests(&self) -> bool {
        self.terminal.is_open()
    }

    #[doc(hidden)]
    pub fn terminal_focused_for_tests(&self) -> bool {
        self.terminal.focused()
    }

    #[doc(hidden)]
    pub fn terminal_rect_for_tests(&self) -> egui::Rect {
        self.terminal.canvas_rect()
    }

    #[doc(hidden)]
    pub fn terminal_text_for_tests(&self) -> String {
        let Some(session) = self.terminal.session() else {
            return String::new();
        };
        let snapshot = session.snapshot(0);
        snapshot.text_between((0, 0), (snapshot.rows - 1, snapshot.cols - 1))
    }

    /// Queues a request for the Approval dialog, starting its timeout.
    fn queue_approval(&mut self, request: ApprovalRequest, reply: oneshot::Sender<ToolResult<()>>) {
        self.pending_approvals.push_back(PendingApproval {
            request,
            reply: Some(reply),
            deadline: Instant::now() + Duration::from_secs(60),
        });
        self.approval_alert.request_arrived();
    }

    pub(crate) fn agents_tick(&mut self, ctx: &egui::Context) {
        self.ui_ctx = Some(ctx.clone());
        while let Ok(task) = self.host_jobs.try_recv() {
            task(self);
        }
        let now = Instant::now();
        let toasts = &mut self.toasts;
        self.pending_approvals.retain_mut(|pending| {
            if pending
                .reply
                .as_ref()
                .is_some_and(oneshot::Sender::is_closed)
            {
                return false;
            }
            if now >= pending.deadline {
                tracing::info!(
                    target: "sqlr_mcp",
                    client = %pending.request.client_name,
                    session = %pending.request.session_id,
                    risk = pending.request.risk.label(),
                    allowed = false,
                    reason = "timeout",
                    "agent approval decided"
                );
                pending.answer(Err(ToolError::timeout()));
                let on = pending.request.connection.as_ref();
                toasts.push_kept(
                    ToastKind::Info,
                    format!(
                        "Denied, as nobody answered in time: a request of {}{}",
                        pending.request.client_name,
                        on.map(|name| format!(" on {name}")).unwrap_or_default()
                    ),
                );
                return false;
            }
            true
        });
        if !self.settings.agents_enabled && self.mcp.status != McpStatus::Stopped {
            while let Some(mut pending) = self.pending_approvals.pop_front() {
                pending.answer(Err(ToolError::denied()));
            }
        }
        self.approval_alert_tick(ctx);
        match self.mcp.poll_rotation() {
            Some(Ok(())) => self.notify_as(
                ToastKind::Success,
                "MCP token rotated; active agents were disconnected",
            ),
            Some(Err(error)) => self.notify(format!("Could not rotate the token: {error}")),
            None if self.mcp.rotating() => {
                ctx.request_repaint_after(Duration::from_millis(50));
            }
            None => {}
        }
        let repaint: Arc<dyn Fn() + Send + Sync> = {
            let ctx = ctx.clone();
            Arc::new(move || ctx.request_repaint())
        };
        let host = Arc::new(AppHostClient::new(self.host_tx.clone(), repaint.clone()));
        self.mcp.sync(
            self.settings.agents_enabled,
            self.settings.agents_port,
            self.engine.clone(),
            host,
            self.data_dir.clone(),
            self.mcp_token_store.clone(),
            repaint,
        );
        self.terminal_workspace.sync();
        self.agent_installs_tick();
        if self.settings.agents_enabled || self.terminal.is_open() {
            ctx.request_repaint_after(Duration::from_millis(250));
        }
    }

    pub(crate) fn approval_ui(&mut self, ctx: &egui::Context) {
        let Some(pending) = self.pending_approvals.front() else {
            return;
        };
        let request = pending.request.clone();
        let remaining = pending
            .deadline
            .saturating_duration_since(Instant::now())
            .as_secs();
        let mut decision: Option<ToolResult<()>> = None;
        let p = sqlr_ui::theme::palette(ctx);
        // Enough to tell two sessions of one client apart.
        let session: String = request.session_id.chars().take(8).collect();
        let subtitle = format!("{} · MCP session {session}", request.client_name);
        // A request takes the place of the one before: a click meant for that one, or for
        // the window under it, must not allow this one.
        let now = ctx.input(|i| i.time);
        let deadline = pending.deadline;
        let focus_deny = self.approval_shown.is_none_or(|(of, _)| of != deadline);
        if focus_deny {
            self.approval_shown = Some((deadline, now));
        }
        let since = self.approval_shown.map_or(0.0, |(_, since)| now - since);
        let too_early = since < ALLOW_AFTER;
        if too_early {
            ctx.request_repaint_after(Duration::from_secs_f64(ALLOW_AFTER - since));
        }
        let waiting = match self.pending_approvals.len() - 1 {
            0 => String::new(),
            1 => " 1 more request is waiting.".to_string(),
            n => format!(" {n} more requests are waiting."),
        };
        let response = sqlr_ui::theme::Dialog::new(
            "agent_approval",
            sqlr_ui::theme::icons::MCP,
            "Agent request",
        )
        .subtitle(&subtitle)
        .width(580.0)
        .show(ctx, |d| {
            d.body(|ui| {
                ui.label(
                    egui::RichText::new(format!("Risk: {}", request.risk.label()))
                        .small()
                        .strong()
                        .color(match request.risk {
                            Risk::Destructive => p.error,
                            _ => p.warning,
                        }),
                );
                ui.add_space(sqlr_ui::theme::Spacing::XS);
                let mut target = String::new();
                if let Some(connection) = &request.connection {
                    target.push_str(connection);
                }
                if let Some(profile) = &request.profile {
                    target.push_str(&format!(" · profile {profile}"));
                }
                if let Some(database) = &request.database {
                    target.push_str(&format!(" · database {database}"));
                }
                if let Some(exposure) = &request.exposure {
                    target.push_str(&format!(" · agents: {exposure}"));
                }
                if !target.is_empty() {
                    ui.label(egui::RichText::new(target).small().weak());
                }
                ui.add_space(8.0);
                if let Some(statement) = &request.statement {
                    egui::ScrollArea::vertical()
                        .id_salt("agent_statement")
                        .max_height(260.0)
                        .auto_shrink([false, true])
                        .show(ui, |ui| {
                            ui.add(
                                egui::Label::new(
                                    egui::RichText::new(statement).monospace().size(13.0),
                                )
                                .wrap(),
                            );
                        });
                } else {
                    if let Some(target) = &request.target {
                        ui.label(egui::RichText::new(target).monospace());
                    }
                    if let Some(consequences) = &request.consequences {
                        ui.add_space(4.0);
                        ui.label(egui::RichText::new(consequences).small().weak());
                    }
                }
            });
            d.footer(|f| {
                // Approving takes a click: Enter never allows, and the safe answer holds the
                // focus when a request appears. Escape and ✕ deny.
                f.without_enter();
                f.left().label(
                    egui::RichText::new(format!(
                        "Denied automatically in {remaining}s if you do not answer.{waiting}"
                    ))
                    .small()
                    .weak(),
                );
                if f.primary("Allow", too_early.then_some("")) {
                    decision = Some(Ok(()));
                }
                f.cancel_as("Deny");
                if focus_deny {
                    f.focus_cancel();
                }
            });
        });
        if response.closed && decision.is_none() {
            decision = Some(Err(ToolError::denied()));
        }
        if let Some(result) = decision
            && let Some(mut pending) = self.pending_approvals.pop_front()
        {
            tracing::info!(
                target: "sqlr_mcp",
                client = %pending.request.client_name,
                session = %pending.request.session_id,
                risk = pending.request.risk.label(),
                allowed = result.is_ok(),
                "agent approval decided"
            );
            pending.answer(result);
        }
    }

    pub(crate) fn terminal_ui(&mut self, ui: &mut egui::Ui) {
        let cwd = if self.settings.terminal_cwd.trim().is_empty() {
            self.terminal_workspace.start(&self.config_dir, ui.ctx());
            self.terminal_workspace.sync();
            if let Some(error) = self.terminal_workspace.error() {
                ui.colored_label(sqlr_ui::theme::palette(ui.ctx()).error, error);
                if !self.terminal.started() && ui.button("Retry").clicked() {
                    self.terminal_workspace = Default::default();
                    ui.ctx().request_repaint();
                }
                if !self.terminal.started() {
                    return;
                }
            }
            if !self.terminal_workspace.ready() && !self.terminal.started() {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label("Preparing terminal workspace…");
                });
                return;
            }
            let Some(path) = self.terminal_workspace.path() else {
                return;
            };
            path.to_string_lossy().into_owned()
        } else {
            self.settings.terminal_cwd.clone()
        };
        let palette = sqlr_ui::theme::palette(ui.ctx());
        let ansi = [
            palette.bg_editor,
            palette.error,
            palette.success,
            palette.warning,
            palette.accent,
            palette.text_muted,
            palette.text_muted,
            palette.text,
            palette.text_disabled,
            palette.error,
            palette.success,
            palette.warning,
            palette.accent,
            palette.text_muted,
            palette.text_muted,
            palette.text,
        ];
        let theme = sqlr_terminal::TerminalTheme {
            background: palette.bg_editor,
            foreground: palette.text,
            cursor: palette.accent,
            selection: palette.selection,
            ansi,
            font_size: self.settings.terminal_font_size,
            icon_font: sqlr_ui::theme::fonts::icons(ui.ctx(), sqlr_ui::theme::icons::SIZE),
            restart_icon: sqlr_ui::theme::icons::REFRESH,
            close_icon: sqlr_ui::theme::icons::CLOSE,
            hide_icon: sqlr_ui::theme::icons::CARET_DOWN,
            shell_icon: sqlr_ui::theme::icons::TERMINAL,
        };
        self.terminal
            .set_agent_name(crate::prefs::terminal::agent_name(&self.settings));
        self.terminal.set_config(sqlr_terminal::SessionConfig {
            shell: crate::prefs::terminal::command(&self.settings),
            cwd,
            scrollback: self.settings.terminal_scrollback,
            ..Default::default()
        });
        let repaint: Arc<dyn Fn() + Send + Sync> = {
            let ctx = ui.ctx().clone();
            Arc::new(move || ctx.request_repaint())
        };
        let actions = self.terminal.show(ui, &theme, repaint);
        for action in actions {
            if self.terminal.busy_in(&action) > 0 {
                self.terminal_ask = Some(TerminalAsk::Action(action));
            } else {
                self.terminal_action(&action, ui.ctx());
            }
        }
    }

    fn terminal_action(&mut self, action: &sqlr_terminal::TerminalAction, ctx: &egui::Context) {
        use sqlr_terminal::TerminalAction as T;
        match action {
            T::NewTab => self.terminal.new_tab(),
            T::NewShellTab => self.terminal.new_shell_tab(),
            T::SelectTab(id) => self.terminal.select(*id),
            T::CloseTab(id) => self.terminal.close_tab(*id),
            T::CloseTabsLeft(id) => self.terminal.close_tabs_left(*id),
            T::CloseTabsRight(id) => self.terminal.close_tabs_right(*id),
            T::Restart => {
                let ctx = ctx.clone();
                self.terminal
                    .restart(Arc::new(move || ctx.request_repaint()));
            }
            T::Hide => self.terminal.close(),
            T::OpenSettings => {
                self.prefs = Some(crate::prefs::PrefsWindow::new_for_section(
                    &self.layered,
                    sqlr_core::Level::Global,
                    "Terminal",
                ));
            }
        }
    }

    /// The question before commands running in the terminal are ended. One that ended by
    /// itself meanwhile needs no answer.
    pub(crate) fn terminal_ask_ui(&mut self, ctx: &egui::Context) {
        let Some(ask) = &self.terminal_ask else {
            return;
        };
        let (busy, end) = match ask {
            TerminalAsk::Quit => (self.terminal.busy(), "Quitting sqlr"),
            TerminalAsk::Action(action) => (
                self.terminal.busy_in(action),
                match action {
                    sqlr_terminal::TerminalAction::Restart => "Starting it again",
                    sqlr_terminal::TerminalAction::CloseTab(_) => "Closing the tab",
                    _ => "Closing the tabs",
                },
            ),
        };
        let (text, button) = match busy {
            0 | 1 => (
                format!("A command is still running in this terminal. {end} ends it."),
                "End command",
            ),
            n => (
                format!("Commands are still running in {n} terminals. {end} ends them."),
                "End commands",
            ),
        };
        let text = match ask {
            TerminalAsk::Quit => text.replace("in this terminal", "in the terminal"),
            TerminalAsk::Action(_) => text,
        };
        let answer = if busy == 0 {
            Some(true)
        } else {
            let icon = sqlr_ui::theme::icons::TERMINAL;
            let dialog =
                sqlr_ui::theme::Dialog::new("terminal_ask", icon, "Command running").width(420.0);
            sqlr_ui::theme::confirm(ctx, dialog, button, |ui| {
                ui.label(text);
            })
        };
        let Some(end) = answer else {
            return;
        };
        match self.terminal_ask.take() {
            Some(TerminalAsk::Action(action)) if end => self.terminal_action(&action, ctx),
            Some(TerminalAsk::Quit) if end => {
                self.terminal_quit = true;
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
            _ => {}
        }
    }
}

/// What waits for the answer to [`SqlrApp::terminal_ask_ui`].
pub(crate) enum TerminalAsk {
    Action(sqlr_terminal::TerminalAction),
    Quit,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::AppDeps;
    use sqlr_engine::DriverRegistry;
    use sqlr_store::{ConnectionRepo, MemorySecretStore, Settings};

    #[test]
    fn a_busy_port_is_an_error_until_a_retry_finds_it_free() {
        let dir = tempfile::tempdir().unwrap();
        let mut app = app_for_agent_tests(dir.path());
        // Never the person's own keychain.
        app.mcp_token_store = Arc::new(sqlr_store::MemoryMcpTokenStore::default());
        let holder = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        app.settings.agents_port = holder.local_addr().unwrap().port();
        app.settings.agents_enabled = true;
        let ctx = egui::Context::default();
        let deadline = Instant::now() + Duration::from_secs(10);
        while !app.mcp.failed() {
            app.agents_tick(&ctx);
            assert!(Instant::now() < deadline, "{:?}", app.mcp.status);
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(app.mcp.status, McpStatus::PortBusy);
        assert!(app.mcp.last_error.is_some());
        drop(holder);
        app.mcp.retry();
        while !app.mcp.status.is_running() {
            app.agents_tick(&ctx);
            assert!(Instant::now() < deadline, "{:?}", app.mcp.status);
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(app.mcp.last_error, None);
        app.mcp.stop();
    }

    fn app_for_agent_tests(dir: &std::path::Path) -> SqlrApp {
        let mut drivers = DriverRegistry::default();
        drivers.register(sqlr_testkit::FakeDriver::new(Default::default()));
        let repo = ConnectionRepo::open(dir, Box::new(MemorySecretStore::default())).unwrap();
        repo.save(
            &sqlr_core::ConnectionConfig {
                id: "c1".into(),
                name: "Test".into(),
                driver: "fake".into(),
                group: None,
                color: None,
                profile: None,
                values: Default::default(),
                save_secrets: false,
                agent_access: sqlr_core::AgentAccess::Read,
            },
            &Default::default(),
        )
        .unwrap();
        SqlrApp::new(
            AppDeps {
                check_updates: false,
                engine: Engine::new(drivers, Arc::new(|| {})),
                repo,
                settings: Settings::default(),
                config_dir: dir.into(),
                data_dir: None,
                startup_notice: None,
                storage_warning: None,
                mcp_token_store: None,
                diagnostics: None,
                diagnostics_warning: None,
            },
            &egui::Context::default(),
        )
    }

    #[test]
    fn agent_edits_update_real_tabs_and_reject_stale_revisions() {
        let dir = tempfile::tempdir().unwrap();
        let mut app = app_for_agent_tests(dir.path());
        app.new_tab(Some("Agent query".into()), Some("c1".into()), "SELECT 1");
        let id = app.active_key().unwrap();
        let tab = app.agent_tab(id).unwrap();
        assert_eq!(tab.text, "SELECT 1");
        assert!(
            app.agent_tabs()
                .iter()
                .any(|tab| tab.id == id && tab.connection_id.as_deref() == Some("c1"))
        );
        let edited = app
            .agent_edit_tab(id, tab.revision, TabEdit::Replace("SELECT 22".into()))
            .unwrap();
        assert_eq!(edited.text, "SELECT 22");
        assert!(edited.dirty);
        assert!(edited.revision > tab.revision);
        assert_eq!(
            app.agent_edit_tab(id, tab.revision, TabEdit::Replace("lost update".into()))
                .unwrap_err()
                .code,
            "conflict"
        );
        let edited = app
            .agent_edit_tab(
                id,
                edited.revision,
                TabEdit::Edits(vec![sqlr_mcp::host::EditRange {
                    start: 7,
                    end: 9,
                    text: "3".into(),
                }]),
            )
            .unwrap();
        assert_eq!(edited.text, "SELECT 3");
        assert_eq!(app.agent_tab(id).unwrap().text, "SELECT 3");
        assert_eq!(app.agent_tab(u64::MAX).unwrap_err().code, "not_found");
        assert_eq!(
            app.agent_edit_tab(u64::MAX, 0, TabEdit::Replace(String::new()))
                .unwrap_err()
                .code,
            "not_found"
        );
    }

    #[test]
    fn agent_metadata_and_folder_changes_match_the_live_application() {
        let dir = tempfile::tempdir().unwrap();
        let mut app = app_for_agent_tests(dir.path());
        let settings = app.agent_settings();
        let wrap = settings
            .iter()
            .find(|entry| entry.id == "editor.soft_wrap")
            .unwrap();
        assert_eq!(wrap.kind, serde_json::json!({"type":"bool"}));
        assert_eq!(
            wrap.values.get("global"),
            Some(&serde_json::json!(app.settings.soft_wrap))
        );
        let keymap = app.agent_keymap();
        let new_tab = keymap
            .iter()
            .find(|entry| entry.action == sqlr_core::ActionId::NewTab.id())
            .unwrap();
        assert!(!new_tab.chords.is_empty());
        assert!(!new_tab.differs_from_preset);
        assert_eq!(app.agent_connections()[0].id, "c1");
        assert_eq!(
            app.agent_connection("missing").err().unwrap().code,
            "not_found"
        );
        app.agent_folder(FolderOp::Create {
            name: "work".into(),
        });
        app.agent_folder(FolderOp::Rename {
            from: "work".into(),
            to: "renamed".into(),
        });
        app.agent_folder(FolderOp::Create {
            name: "parent".into(),
        });
        for target in [
            sqlr_mcp::host::MoveTarget::End,
            sqlr_mcp::host::MoveTarget::Before {
                id: "parent".into(),
            },
            sqlr_mcp::host::MoveTarget::After {
                id: "parent".into(),
            },
            sqlr_mcp::host::MoveTarget::Into {
                id: "parent".into(),
            },
        ] {
            app.agent_folder(FolderOp::Move {
                name: "renamed".into(),
                target,
            });
        }
        app.agent_delete("folder", "parent/renamed").unwrap();
        assert_eq!(
            app.agent_delete("connection", "missing").unwrap_err().code,
            "not_found"
        );
        assert_eq!(
            app.agent_delete("unsupported", "c1").unwrap_err().code,
            "invalid"
        );
        app.agent_delete("connection", "c1").unwrap();
        assert!(app.agent_connections().is_empty());
        // The same worker persists the folder operations in order.
        let ctx = egui::Context::default();
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            app.logic(&ctx);
            let repo =
                ConnectionRepo::open(dir.path(), Box::new(MemorySecretStore::default())).unwrap();
            if repo.list().unwrap().is_empty() {
                assert_eq!(repo.folders().unwrap(), vec!["parent".to_string()]);
                break;
            }
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn secret_presence_reads_the_applications_injected_store() {
        use sqlr_core::{ConnectionConfig, Secrets};
        use sqlr_store::SecretStore as _;

        let dir = tempfile::tempdir().unwrap();
        let ctx = egui::Context::default();
        let mut drivers = DriverRegistry::default();
        drivers.register(sqlr_testkit::FakeDriver::new(Default::default()));
        let secrets = Arc::new(MemorySecretStore::default());
        secrets.set("c1", "password", "saved-password").unwrap();
        let repo = ConnectionRepo::open(dir.path(), Box::new(secrets)).unwrap();
        repo.save(
            &ConnectionConfig {
                id: "c1".into(),
                name: "fake".into(),
                driver: "fake".into(),
                group: None,
                color: None,
                values: Default::default(),
                profile: None,
                save_secrets: true,
                agent_access: Default::default(),
            },
            &Secrets::default(),
        )
        .unwrap();
        let mut app = SqlrApp::new(
            AppDeps {
                check_updates: false,
                engine: Engine::new(drivers, Arc::new(|| {})),
                repo,
                settings: Settings::default(),
                config_dir: dir.path().into(),
                data_dir: None,
                startup_notice: None,
                storage_warning: None,
                mcp_token_store: None,
                diagnostics: None,
                diagnostics_warning: None,
            },
            &ctx,
        );
        let host = AppHostClient::new(app.host_tx.clone(), Arc::new(|| {}));
        let (tx, rx) = mpsc::channel();
        let worker = std::thread::spawn(move || {
            let runtime = tokio::runtime::Runtime::new().unwrap();
            tx.send(runtime.block_on(host.secret_presence("c1")))
                .unwrap();
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        let presence = loop {
            app.agents_tick(&ctx);
            match rx.try_recv() {
                Ok(result) => break result.unwrap(),
                Err(mpsc::TryRecvError::Empty) => {
                    assert!(Instant::now() < deadline, "secret presence timed out");
                    std::thread::sleep(Duration::from_millis(5));
                }
                Err(error) => panic!("presence worker failed: {error}"),
            }
        };
        worker.join().unwrap();
        assert_eq!(presence.get("password"), Some(&true));
    }

    #[test]
    fn hidden_logic_expires_queued_approvals_and_discards_disconnected_requests() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = egui::Context::default();
        let mut app = SqlrApp::new(
            AppDeps {
                check_updates: false,
                engine: Engine::new(DriverRegistry::default(), Arc::new(|| {})),
                repo: ConnectionRepo::open(dir.path(), Box::new(MemorySecretStore::default()))
                    .unwrap(),
                settings: Settings::default(),
                config_dir: dir.path().into(),
                data_dir: None,
                startup_notice: None,
                storage_warning: None,
                mcp_token_store: None,
                diagnostics: None,
                diagnostics_warning: None,
            },
            &ctx,
        );
        let mut waiting = app.queue_approval_for_tests();
        let mut expired = app.queue_approval_for_tests();
        app.pending_approvals.back_mut().unwrap().deadline =
            Instant::now() - Duration::from_secs(1);
        drop(app.queue_approval_for_tests());

        let _ = ctx.run_logic(&egui::RawInput::default(), |ctx| app.logic(ctx));
        assert_eq!(
            expired
                .try_recv()
                .expect("an expired approval must be answered while hidden")
                .unwrap_err()
                .code,
            "timeout"
        );
        assert!(matches!(
            waiting.try_recv(),
            Err(oneshot::error::TryRecvError::Empty)
        ));
        assert_eq!(app.pending_approvals.len(), 1);
    }
}

#[cfg(test)]
mod rotate_error_tests {
    use super::*;

    #[test]
    fn rotating_without_a_server_says_so() {
        let mut host = AgentsUi::default();
        assert_eq!(
            host.rotate(Arc::new(|| {})).unwrap_err().to_string(),
            "The MCP server is not running"
        );
    }
}
