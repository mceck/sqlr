//! Drivers that do not ship with the app: downloads from the sqlr release on GitHub,
//! manual installs from a local driver file, version rollbacks, and the sidecars registered
//! from the install directory at startup and after every change, with no restart.
//!
//! Every method returns immediately; a job runs on the engine runtime and the UI reads the
//! state each frame. Nothing is fetched until a caller asks (spec §1.2: no background
//! update checks).

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

use parking_lot::Mutex;
use sqlr_core::{DriverError, ErrorKind};
use sqlr_registry::{InstalledDriver, ManualInspection, Registry, ReleaseSource};
use sqlr_sidecar::{SidecarDriver, SidecarSpec};

use crate::engine::{Command, Engine, Shared};
use crate::registry::DriverRegistry;

/// The runtime state of one installed sidecar driver, for diagnostics.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SidecarState {
    pub id: String,
    pub version: String,
    pub running: bool,
    pub restarts: u64,
}

/// Where an install, update or removal stands.
#[derive(Clone, Debug, PartialEq)]
pub enum DriverJobState {
    Running { done: u64, total: Option<u64> },
    Done,
    Failed(String),
}

/// An install from a file the user picked: first inspected, then confirmed.
#[derive(Clone, Debug, PartialEq)]
pub enum ManualState {
    None,
    Inspecting,
    /// The file's id, version and checksum, waiting for "Install anyway".
    Review(ManualInspection),
    Failed(String),
}

struct Hub {
    registry: Option<Arc<Registry>>,
    /// Where "Download" fetches driver files from.
    release: ReleaseSource,
    idle: Duration,
    installed: Vec<InstalledDriver>,
    jobs: BTreeMap<String, DriverJobState>,
    manual: ManualState,
    /// The sidecars this hub registered, to restart them.
    sidecars: HashMap<String, Arc<SidecarDriver>>,
}

pub(crate) struct DriverHub {
    inner: Mutex<Hub>,
    drivers: DriverRegistry,
    revision: AtomicU64,
    loaded: AtomicBool,
}

impl DriverHub {
    pub(crate) fn new(drivers: DriverRegistry) -> Self {
        Self {
            inner: Mutex::new(Hub {
                registry: None,
                release: ReleaseSource::github(env!("CARGO_PKG_VERSION")),
                idle: Duration::from_secs(300),
                installed: Vec::new(),
                jobs: BTreeMap::new(),
                manual: ManualState::None,
                sidecars: HashMap::new(),
            }),
            drivers,
            revision: AtomicU64::new(0),
            loaded: AtomicBool::new(false),
        }
    }

    /// The driver `id` as it is installed now.
    pub(crate) fn current(&self, id: &str) -> Option<Arc<dyn sqlr_core::Driver>> {
        self.drivers.get(id)
    }

    fn bump(&self, shared: &Shared) {
        self.revision.fetch_add(1, Ordering::AcqRel);
        shared.repaint();
    }

    fn registry(&self) -> Option<Arc<Registry>> {
        self.inner.lock().registry.clone()
    }

    /// Registers the active version of every installed driver (a bundled driver with the
    /// same id wins) and forgets the sidecars of drivers that are gone. Returns the ids whose
    /// process ended, with what happened to the driver.
    fn sync_drivers(&self, installed: &[InstalledDriver]) -> Vec<(String, &'static str)> {
        let mut hub = self.inner.lock();
        let idle = hub.idle;
        let gone: Vec<String> = hub
            .sidecars
            .keys()
            .filter(|id| !installed.iter().any(|d| &d.id == *id))
            .cloned()
            .collect();
        for id in &gone {
            if let Some(old) = hub.sidecars.remove(id) {
                old.restart();
            }
            self.drivers.unregister(id);
        }
        let mut ended: Vec<_> = gone.into_iter().map(|id| (id, "removed")).collect();
        for driver in installed {
            let Some(exe) = driver.executable() else {
                continue;
            };
            // Evaluated under the lock already held: never lock the hub again from here.
            if self.drivers.get(&driver.id).is_some() && !hub.sidecars.contains_key(&driver.id) {
                tracing::warn!(driver = %driver.id, "an installed driver shadows a bundled one; ignored");
                continue;
            }
            let same = hub
                .sidecars
                .get(&driver.id)
                .is_some_and(|s| s.spec().version == driver.active && s.spec().program == exe);
            if same {
                continue;
            }
            let mut spec = SidecarSpec::new(driver.id.clone(), driver.active.clone(), exe);
            spec.args = driver.args();
            spec.idle_timeout = idle;
            let sidecar = Arc::new(SidecarDriver::with_manifest(spec, driver.manifest.clone()));
            if let Some(old) = hub.sidecars.insert(driver.id.clone(), sidecar.clone()) {
                old.restart();
                ended.push((driver.id.clone(), "updated"));
            }
            self.drivers.register_shared(sidecar);
        }
        hub.installed = installed.to_vec();
        ended
    }
}

impl Engine {
    /// Points the engine at the install directory and registers the drivers installed
    /// there (on the runtime: the UI thread never reads the disk). `idle_minutes` is how
    /// long a sidecar outlives its last connection. Nothing is fetched here: a download
    /// starts only with [`Engine::download_driver`].
    pub fn configure_drivers(&self, data_dir: &Path, idle_minutes: u32) {
        let registry = Arc::new(Registry::new(data_dir.to_path_buf(), String::new(), ""));
        {
            let mut hub = self.shared.drivers_hub.inner.lock();
            hub.registry = Some(registry.clone());
            hub.idle = Duration::from_secs(u64::from(idle_minutes.max(1)) * 60);
        }
        self.reload_installed(registry);
    }

    /// Reads the install directory again and registers what it holds.
    fn reload_installed(&self, registry: Arc<Registry>) {
        let shared = self.shared.clone();
        self.shared.send(Command::Spawn(Box::pin(async move {
            let installed = tokio::task::spawn_blocking(move || registry.installed())
                .await
                .map_err(|e| e.to_string())
                .and_then(|r| r.map_err(|e| e.to_string()));
            match installed {
                Ok(installed) => {
                    shared.drivers_hub.sync_drivers(&installed);
                }
                Err(e) => tracing::warn!(error = %e, "reading installed drivers failed"),
            }
            shared.drivers_hub.loaded.store(true, Ordering::Release);
            shared.drivers_hub.bump(&shared);
        })));
    }

    /// Whether the install directory was read, so a missing driver is really missing.
    pub fn drivers_loaded(&self) -> bool {
        self.shared.drivers_hub.loaded.load(Ordering::Acquire)
    }

    /// Changes whenever the installed drivers, a job or a manual install did.
    pub fn drivers_revision(&self) -> u64 {
        self.shared.drivers_hub.revision.load(Ordering::Acquire)
    }

    pub fn installed_drivers(&self) -> Vec<InstalledDriver> {
        self.shared.drivers_hub.inner.lock().installed.clone()
    }

    /// The sidecar processes of the installed drivers, and how often they restarted.
    pub fn sidecar_states(&self) -> Vec<SidecarState> {
        let hub = self.shared.drivers_hub.inner.lock();
        let mut states: Vec<SidecarState> = hub
            .sidecars
            .values()
            .map(|sidecar| SidecarState {
                id: sidecar.spec().id.clone(),
                version: sidecar.spec().version.clone(),
                running: sidecar.is_running(),
                restarts: sidecar.restart_count(),
            })
            .collect();
        states.sort_by(|a, b| a.id.cmp(&b.id));
        states
    }

    /// Install, update, remove and activate jobs by driver id (the last state of each).
    pub fn driver_jobs(&self) -> Vec<(String, DriverJobState)> {
        let hub = self.shared.drivers_hub.inner.lock();
        hub.jobs
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect()
    }

    pub fn manual_install(&self) -> ManualState {
        self.shared.drivers_hub.inner.lock().manual.clone()
    }

    /// Makes `version` of `id` the active one (rollback).
    pub fn activate_driver(&self, id: &str, version: &str) {
        let Some(registry) = self.shared.drivers_hub.registry() else {
            return;
        };
        let (shared, id, version) = (self.shared.clone(), id.to_string(), version.to_string());
        self.shared.send(Command::Spawn(Box::pin(async move {
            let (r, i, v) = (registry.clone(), id.clone(), version);
            let result = tokio::task::spawn_blocking(move || r.activate(&i, &v)).await;
            let state = match result {
                Ok(Ok(())) => DriverJobState::Done,
                Ok(Err(e)) => DriverJobState::Failed(e.to_string()),
                Err(e) => DriverJobState::Failed(e.to_string()),
            };
            finish_job(&shared, &registry, &id, state).await;
        })));
    }

    /// Removes one version of `id`, or all of them with `None`.
    pub fn remove_driver(&self, id: &str, version: Option<&str>) {
        let Some(registry) = self.shared.drivers_hub.registry() else {
            return;
        };
        let (shared, id, version) = (
            self.shared.clone(),
            id.to_string(),
            version.map(str::to_string),
        );
        self.shared.send(Command::Spawn(Box::pin(async move {
            let (r, i) = (registry.clone(), id.clone());
            let result =
                tokio::task::spawn_blocking(move || r.remove(&i, version.as_deref())).await;
            let state = match result {
                Ok(Ok(())) => DriverJobState::Done,
                Ok(Err(e)) => DriverJobState::Failed(e.to_string()),
                Err(e) => DriverJobState::Failed(e.to_string()),
            };
            finish_job(&shared, &registry, &id, state).await;
        })));
    }

    /// The release driver downloads come from: this version's GitHub release by default.
    pub fn driver_release(&self) -> ReleaseSource {
        self.shared.drivers_hub.inner.lock().release.clone()
    }

    /// Downloads come from `release` from now on (a local mirror, tests).
    pub fn set_driver_release(&self, release: ReleaseSource) {
        self.shared.drivers_hub.inner.lock().release = release;
    }

    /// Downloads driver `id` from the release, checks it against the release's checksums,
    /// installs it and makes it active. A download already running for `id` is left alone.
    pub fn download_driver(&self, id: &str) {
        let hub = &self.shared.drivers_hub;
        let (registry, release) = {
            let mut inner = hub.inner.lock();
            let Some(registry) = inner.registry.clone() else {
                return;
            };
            if matches!(inner.jobs.get(id), Some(DriverJobState::Running { .. })) {
                return;
            }
            inner.jobs.insert(
                id.to_string(),
                DriverJobState::Running {
                    done: 0,
                    total: None,
                },
            );
            (registry, inner.release.clone())
        };
        hub.bump(&self.shared);
        let (shared, id) = (self.shared.clone(), id.to_string());
        self.shared.send(Command::Spawn(Box::pin(async move {
            let progress = {
                let (shared, id) = (shared.clone(), id.clone());
                move |done: u64, total: Option<u64>| {
                    // Only the job moves: the installed drivers did not change yet.
                    shared
                        .drivers_hub
                        .inner
                        .lock()
                        .jobs
                        .insert(id.clone(), DriverJobState::Running { done, total });
                    shared.repaint();
                }
            };
            let state = match registry.install_release(&release, &id, progress).await {
                Ok(_) => DriverJobState::Done,
                Err(e) => {
                    tracing::warn!(driver = %id, version = %release.version, error = %e, "driver download failed");
                    DriverJobState::Failed(e.to_string())
                }
            };
            finish_job(&shared, &registry, &id, state).await;
        })));
    }

    /// Reads a driver archive the user picked. Nothing is installed or run: the result is
    /// [`ManualState::Review`], waiting for [`Engine::confirm_manual_install`].
    pub fn inspect_manual_install(&self, file: PathBuf) {
        let Some(registry) = self.shared.drivers_hub.registry() else {
            return;
        };
        self.shared.drivers_hub.inner.lock().manual = ManualState::Inspecting;
        let shared = self.shared.clone();
        self.shared.send(Command::Spawn(Box::pin(async move {
            let state = match registry.install_manual(&file).await {
                Ok(inspection) => ManualState::Review(inspection),
                Err(e) => ManualState::Failed(e.to_string()),
            };
            shared.drivers_hub.inner.lock().manual = state;
            shared.drivers_hub.bump(&shared);
        })));
        self.shared.repaint();
    }

    /// Installs the inspected file ("Install anyway").
    pub fn confirm_manual_install(&self) {
        let hub = &self.shared.drivers_hub;
        let (Some(registry), ManualState::Review(inspection)) =
            (hub.registry(), self.manual_install())
        else {
            return;
        };
        let key = inspection.id.clone();
        hub.inner.lock().jobs.insert(
            key.clone(),
            DriverJobState::Running {
                done: 0,
                total: None,
            },
        );
        hub.inner.lock().manual = ManualState::None;
        let shared = self.shared.clone();
        self.shared.send(Command::Spawn(Box::pin(async move {
            let state = match registry.confirm_manual(&inspection).await {
                Ok(_) => DriverJobState::Done,
                Err(e) => DriverJobState::Failed(e.to_string()),
            };
            finish_job(&shared, &registry, &key, state).await;
        })));
        self.shared.repaint();
    }

    pub fn cancel_manual_install(&self) {
        self.shared.drivers_hub.inner.lock().manual = ManualState::None;
        self.shared.repaint();
    }

    /// "Restart driver": kills the sidecar process of `id`; its connections fail and the
    /// next connect starts a fresh process.
    pub fn restart_driver(&self, id: &str) {
        if let Some(sidecar) = self.shared.drivers_hub.inner.lock().sidecars.get(id) {
            sidecar.restart();
        }
        let (shared, id) = (self.shared.clone(), id.to_string());
        self.shared.send(Command::Spawn(Box::pin(async move {
            shared.driver_ended(&id, "restarted");
        })));
        self.shared.repaint();
    }

    /// Clears a finished job's state (the user dismissed it).
    pub fn clear_driver_job(&self, id: &str) {
        let mut hub = self.shared.drivers_hub.inner.lock();
        if !matches!(hub.jobs.get(id), Some(DriverJobState::Running { .. })) {
            hub.jobs.remove(id);
        }
        drop(hub);
        self.shared.drivers_hub.bump(&self.shared);
    }
}

/// Records a job's end, re-reads the install directory and registers the drivers it holds.
impl Shared {
    /// The sessions of `driver` lost their process, because it was `how`: they say so now, not
    /// at the next statement.
    fn driver_ended(self: &Arc<Self>, driver: &str, how: &str) {
        let lost: Vec<_> = {
            let inner = self.inner.lock();
            let of_driver = |conn: &str| {
                inner
                    .conns
                    .get(conn)
                    .is_some_and(|c| c.cfg.driver == driver)
            };
            inner
                .sessions
                .iter()
                .filter(|(key, s)| s.is_connected() && of_driver(&key.conn))
                .map(|(key, s)| (key.clone(), s.io.clone()))
                .collect()
        };
        let e = DriverError::new(
            ErrorKind::Connection,
            format!("The driver of this connection was {how}"),
        );
        for (key, io) in lost {
            self.on_error(&key, &io, &e);
        }
    }
}

async fn finish_job(
    shared: &Arc<Shared>,
    registry: &Arc<Registry>,
    id: &str,
    state: DriverJobState,
) {
    let r = registry.clone();
    if let Ok(Ok(installed)) = tokio::task::spawn_blocking(move || r.installed()).await {
        for (id, how) in shared.drivers_hub.sync_drivers(&installed) {
            shared.driver_ended(&id, how);
        }
    }
    shared
        .drivers_hub
        .inner
        .lock()
        .jobs
        .insert(id.to_string(), state);
    shared.drivers_hub.bump(shared);
}
