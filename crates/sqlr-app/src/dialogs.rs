//! The connection dialog, the settings window and the delete confirmation, and the app's
//! connection create/edit/delete flow around them.
//!
//! Saved connections and their secrets are read and written on the store thread
//! ([`crate::store_worker`]); `Settings::save` still runs on an explicit click.

use std::collections::HashMap;
use std::future::Future;
use std::path::Path;
use std::pin::Pin;
use std::task::{Context, Poll, Waker};
use std::time::Duration;

use egui::{
    Align, Align2, Color32, ComboBox, CornerRadius, FontId, Frame, Id, Layout, Margin, RichText,
    Sense, WidgetInfo, WidgetType, vec2,
};
use sqlr_core::{
    AgentAccess, ConnectionConfig, ConnectionProfile, DriverManifest, FieldType, KnownDatabase,
    KnownStatus, NodePath, Secrets,
};
use sqlr_engine::{Engine, SessionStatus};
use sqlr_ui::ToastKind;
use sqlr_ui::text_edit_secret;
use sqlr_ui::theme::{self, Spacing, icons};
use sqlr_ui::{
    FORM_LABEL_WIDTH, FormAction, FormState, TestStatus, combo_width, connection_form_body,
    connection_form_status, connection_identity, form_row,
};

use crate::app::SqlrApp;
use crate::prefs::Scopes;
use crate::store_worker::{StoreOp, StoreWorkerError};

/// The connection test's result line: `"<product> <version> · <ms> ms"`, and the SSH host
/// key when a tunnel was used.
pub(crate) fn test_summary(
    product: &str,
    version: &str,
    report: Option<&sqlr_engine::ConnectReport>,
) -> String {
    let mut out = format!("{product} {version}");
    if let Some(report) = report {
        out.push_str(&format!(" · {} ms", report.ms));
        if let Some(key) = &report.host_key {
            let new = if key.new { " (new, recorded)" } else { "" };
            out.push_str(&format!(" · SSH host key {}{new}", key.fingerprint));
        }
    }
    out
}

/// Whether the secret field `key` is for the SSH tunnel.
pub(crate) fn is_ssh_secret(key: &str) -> bool {
    key.starts_with("ssh_")
}

/// Asks for the secrets of a connection that does not save them, or whose secrets the server
/// refused; they are kept in memory for the app's lifetime, and saved when the user wants.
pub struct SecretPrompt {
    pub(crate) conn: String,
    name: String,
    /// `(key, label)` of each secret field asked for.
    fields: Vec<(String, String)>,
    values: std::collections::BTreeMap<String, String>,
    /// A run waiting for the connection.
    pub(crate) resume: Option<(u64, crate::confirm::PendingKind)>,
    /// What the server answered to the last connect.
    refused: Option<String>,
    /// Whether that connect had no secret to send: nothing was refused yet.
    nothing_sent: bool,
    /// It was the SSH tunnel that could not log in, not the database.
    tunnel: bool,
    /// Whether to save the secrets once they worked; `None` for a connection that keeps them
    /// in memory only.
    save: Option<bool>,
    /// The first field takes the keyboard when the prompt opens.
    focused: bool,
}

impl SecretPrompt {
    /// Asks for the manifest's secret fields that apply to `cfg` (SSH ones only with SSH on).
    pub fn new(cfg: &ConnectionConfig, manifest: &DriverManifest) -> Self {
        let ssh_on = cfg.values.get("ssh_enabled").map(String::as_str) == Some("true");
        let ssh_auth = cfg.value(manifest, "ssh_auth").unwrap_or("password");
        let fields = manifest
            .fields
            .iter()
            .filter(|f| f.secret)
            .filter(|f| match f.key.as_str() {
                "ssh_password" => ssh_on && ssh_auth == "password",
                "ssh_key_passphrase" => ssh_on && ssh_auth == "key",
                _ => f.group != "SSH",
            })
            .map(|f| (f.key.clone(), f.label.clone()))
            .collect();
        Self {
            conn: cfg.id.clone(),
            name: cfg.name.clone(),
            fields,
            values: Default::default(),
            resume: None,
            refused: None,
            nothing_sent: false,
            tunnel: false,
            save: None,
            focused: false,
        }
    }

    /// Asks again after the server answered `message` to the secrets it was given; `resume`
    /// is the run that waited for them. Only the side that refused is asked about: the
    /// `tunnel`, or the database behind it.
    pub(crate) fn refused(
        cfg: &ConnectionConfig,
        manifest: &DriverManifest,
        message: String,
        nothing_sent: bool,
        tunnel: bool,
        resume: Option<crate::login::WaitingRun>,
    ) -> Self {
        let mut prompt = Self::new(cfg, manifest);
        prompt
            .fields
            .retain(|(key, _)| is_ssh_secret(key) == tunnel);
        Self {
            tunnel,
            resume,
            refused: Some(message),
            nothing_sent,
            save: cfg.save_secrets.then_some(true),
            ..prompt
        }
    }

    /// Whether an empty field stands for the saved secret, as its hint then says. With one
    /// field there is nothing else to retype: empty is the password of a server that wants
    /// none.
    fn empty_is_saved(&self) -> bool {
        self.save.is_some() && self.fields.len() > 1
    }

    /// What was typed. A field left empty is dropped, except the only one of a refused saved
    /// secret: without it the saved one would be sent again.
    fn entered(&mut self) -> Secrets {
        let keep_empty = self.save.is_some() && !self.empty_is_saved();
        Secrets(
            std::mem::take(&mut self.values)
                .into_iter()
                .filter(|(_, v)| keep_empty || !v.is_empty())
                .collect(),
        )
    }

    /// Whether there is anything to ask for.
    pub(crate) fn asks(&self) -> bool {
        !self.fields.is_empty()
    }
}

#[derive(Debug, PartialEq)]
pub enum DialogEvent {
    None,
    Closed,
}

/// Creates or edits one saved connection.
pub struct ConnDialog {
    /// The id being edited; `None` for a new connection.
    editing: Option<String>,
    driver: String,
    form: FormState,
    /// The temporary `test:<uuid>` session of the last "Test", if any.
    test_id: Option<String>,
    /// The driver and the values of that test: its outcome says nothing about others.
    tested: Option<(String, FormState)>,
    error: Option<String>,
    /// Secret fields that held a stored value when the dialog opened. Only these may be
    /// deleted by emptying them; a failed keychain read leaves this empty.
    stored_secrets: Vec<String>,
    /// "Manage profiles…" was clicked; the app opens the profiles dialog.
    pub manage_profiles: bool,
    /// "More databases…" was clicked; the app opens the known-databases catalog.
    pub open_catalog: bool,
    /// The known database whose driver the user asked to install.
    pub install: Option<&'static str>,
    /// The URL that needs that driver, entered once it is there. It can hold a password.
    waiting_url: Option<String>,
    /// A native file dialog for a `File` field, polled every frame.
    pick: Option<PendingPick>,
    /// The drafts of the other data sources shown in the left list, keyed by connection id
    /// (`""` for the new one). Switching back keeps unsaved edits.
    others: HashMap<String, Draft>,
    /// Requests for the store thread, sent by the app after each frame.
    outbox: Vec<StoreOp>,
    /// A save was sent and has not been answered.
    saving: bool,
    /// The connection id that save was for (a fresh one for a new connection), so a store
    /// reply about another connection is not mistaken for this dialog's.
    saving_id: Option<String>,
    /// The save came from "Save and connect".
    connect_after: bool,
    /// Closing would drop edits: the question is open.
    confirm_discard: bool,
}

/// The editable state of a data source that is not the active one.
struct Draft {
    driver: String,
    form: FormState,
    error: Option<String>,
    stored_secrets: Vec<String>,
}

/// The folder of the field's current file, for the dialog to open in. No filesystem check:
/// this runs on the UI thread, and the dialog itself copes with a missing folder.
fn start_dir(current: &str) -> Option<&Path> {
    Path::new(current)
        .parent()
        .filter(|d| !d.as_os_str().is_empty())
}

/// An open file dialog and the field it fills.
struct PendingPick {
    key: String,
    file: Pin<Box<dyn Future<Output = Option<rfd::FileHandle>>>>,
}

/// One row of the data-source list: the database mark, the name and the profile color.
fn source_row(
    ui: &mut egui::Ui,
    name: &str,
    driver: &str,
    selected: bool,
    edited: bool,
    tint: Option<[u8; 3]>,
) -> egui::Response {
    let p = theme::palette(ui.ctx());
    let (rect, response) = ui.allocate_exact_size(vec2(ui.available_width(), 30.0), Sense::click());
    let fill = if selected {
        p.selection
    } else if response.hovered() {
        p.hover
    } else {
        Color32::TRANSPARENT
    };
    ui.painter().rect_filled(rect, CornerRadius::same(5), fill);
    let icon = egui::Rect::from_center_size(
        egui::pos2(rect.left() + 16.0, rect.center().y),
        vec2(16.0, 16.0),
    );
    icons::paint_database_at(ui, icon, driver);
    // The room left of the colour dot.
    let mut end = rect.right() - if tint.is_some() { 24.0 } else { 8.0 };
    if edited {
        let font = FontId::proportional(11.0);
        let at = egui::pos2(end, rect.center().y);
        let painter = ui.painter();
        let drawn = painter.text(at, Align2::RIGHT_CENTER, "Edited", font, p.text_muted);
        end = drawn.left() - Spacing::S;
    }
    let galley = egui::WidgetText::from(egui::RichText::new(name).size(13.0)).into_galley(
        ui,
        Some(egui::TextWrapMode::Truncate),
        end - rect.left() - 32.0,
        egui::FontSelection::Default,
    );
    let at = egui::pos2(rect.left() + 32.0, rect.center().y - galley.size().y / 2.0);
    ui.painter().galley(at, galley, p.text);
    if let Some([r, g, b]) = tint {
        ui.painter().circle_filled(
            egui::pos2(rect.right() - 12.0, rect.center().y),
            4.0,
            Color32::from_rgb(r, g, b),
        );
    }
    theme::focus_ring(ui, rect, &response);
    response.widget_info(|| WidgetInfo::selected(WidgetType::Button, true, selected, name));
    if edited {
        response.on_hover_text(format!("{name}: its changes are not saved yet"))
    } else {
        response.on_hover_text(name)
    }
}

/// One entry of a preferences/dialog navigation rail.
pub(crate) fn nav_item(ui: &mut egui::Ui, icon: &str, label: &str, active: bool) -> egui::Response {
    let p = theme::palette(ui.ctx());
    let (rect, response) = ui.allocate_exact_size(vec2(ui.available_width(), 30.0), Sense::click());
    let fill = if active {
        p.accent_soft
    } else if response.hovered() {
        p.hover
    } else {
        Color32::TRANSPARENT
    };
    ui.painter().rect_filled(rect, CornerRadius::same(5), fill);
    ui.painter().text(
        egui::pos2(rect.left() + 18.0, rect.center().y),
        Align2::CENTER_CENTER,
        icon,
        icons::font(ui, 15.0),
        if active { p.accent } else { p.text_muted },
    );
    ui.painter().text(
        egui::pos2(rect.left() + 32.0, rect.center().y),
        Align2::LEFT_CENTER,
        label,
        FontId::proportional(13.0),
        if active { p.text } else { p.text_muted },
    );
    theme::focus_ring(ui, rect, &response);
    response.widget_info(|| WidgetInfo::selected(WidgetType::Button, true, active, label));
    response
}

impl PendingPick {
    /// Opens the native dialog for the `File` field `key`; `None` for any other field.
    fn open(manifest: &DriverManifest, key: &str, current: &str) -> Option<Self> {
        let field = manifest.fields.iter().find(|f| f.key == key)?;
        let FieldType::File { save, extensions } = &field.ty else {
            return None;
        };
        let mut dialog = rfd::AsyncFileDialog::new().set_title(&field.label);
        if !extensions.is_empty() {
            dialog = dialog.add_filter(&field.label, extensions);
        }
        if let Some(dir) = start_dir(current) {
            dialog = dialog.set_directory(dir);
        }
        let file: Pin<Box<dyn Future<Output = Option<rfd::FileHandle>>>> = if *save {
            Box::pin(dialog.save_file())
        } else {
            Box::pin(dialog.pick_file())
        };
        Some(Self {
            key: key.to_string(),
            file,
        })
    }

    /// Polls without blocking: `Some(path)` once a file was chosen, `Some(None)` when the
    /// dialog was dismissed, `None` while it is still open.
    fn poll(&mut self) -> Option<Option<String>> {
        let mut cx = Context::from_waker(Waker::noop());
        match self.file.as_mut().poll(&mut cx) {
            Poll::Ready(file) => Some(file.map(|f| f.path().display().to_string())),
            Poll::Pending => None,
        }
    }
}

impl ConnDialog {
    pub fn create(manifest: &DriverManifest) -> Self {
        Self::create_in(manifest, None)
    }

    /// A new connection prefilled with `folder` (the explorer's "New connection" on a
    /// folder).
    pub fn create_in(manifest: &DriverManifest, folder: Option<&str>) -> Self {
        let mut dialog = Self {
            editing: None,
            driver: manifest.id.clone(),
            form: FormState::new(manifest),
            test_id: None,
            tested: None,
            error: None,
            stored_secrets: Vec::new(),
            manage_profiles: false,
            open_catalog: false,
            install: None,
            waiting_url: None,
            pick: None,
            others: HashMap::new(),
            outbox: Vec::new(),
            saving: false,
            saving_id: None,
            connect_after: false,
            confirm_discard: false,
        };
        if let Some(folder) = folder {
            dialog.form.group = folder.to_string();
        }
        dialog.form.focus_first = true;
        dialog.form.mark_clean();
        dialog
    }

    /// A new connection for a known database: its driver, and the fields it presets (a
    /// compatible database is also named after itself).
    pub fn create_known(manifest: &DriverManifest, known: &KnownDatabase) -> Self {
        let mut dialog = Self::create(manifest);
        dialog.apply_known(manifest, known);
        dialog
    }

    fn apply_known(&mut self, manifest: &DriverManifest, known: &KnownDatabase) {
        self.form.apply_preset(manifest, known.preset());
        if matches!(known.status, KnownStatus::Compatible { .. }) && self.form.name.is_empty() {
            self.form.name = known.name.to_string();
        }
        self.form.mark_clean();
    }

    /// Switches the open dialog to a new data source for a known database (picked in the
    /// catalog while the dialog was open); the current draft is kept in the list.
    pub(crate) fn start_known(
        &mut self,
        engine: &Engine,
        manifest: &DriverManifest,
        known: &KnownDatabase,
    ) {
        self.switch(engine, None, Some(manifest));
        // Already on a new data source: start it over on the known database's driver.
        let fresh = Self::create_known(manifest, known);
        self.driver = fresh.driver;
        self.form = fresh.form;
        if let Some(url) = self.waiting_url.take()
            && sqlr_core::installable_for_url(&url).is_some_and(|db| db.id == known.id)
        {
            self.form.enter_url(url, manifest);
        }
        self.error = None;
        self.stored_secrets = Vec::new();
        self.pick = None;
    }

    /// The driver, the field values and the name being edited.
    pub(crate) fn form_values(
        &self,
    ) -> (String, std::collections::BTreeMap<String, String>, String) {
        (
            self.driver.clone(),
            self.form.values.clone(),
            self.form.name.clone(),
        )
    }

    pub fn edit(cfg: &ConnectionConfig, secrets: &Secrets, manifest: &DriverManifest) -> Self {
        let mut form = FormState::from_config(cfg, secrets, manifest);
        form.show_url(cfg, manifest);
        form.mark_clean();
        Self {
            editing: Some(cfg.id.clone()),
            driver: manifest.id.clone(),
            form,
            test_id: None,
            tested: None,
            error: None,
            stored_secrets: secrets
                .0
                .iter()
                .filter(|(_, v)| !v.is_empty())
                .map(|(k, _)| k.clone())
                .collect(),
            manage_profiles: false,
            open_catalog: false,
            install: None,
            waiting_url: None,
            pick: None,
            others: HashMap::new(),
            outbox: Vec::new(),
            saving: false,
            saving_id: None,
            connect_after: false,
            confirm_discard: false,
        }
    }

    /// Edits `cfg`; its stored secrets are asked of the store thread and fill the secret
    /// fields when they arrive ([`ConnDialog::secrets_arrived`]). Until then, and if the
    /// keychain cannot be read, saving keeps whatever the keychain holds.
    pub fn open_edit(cfg: &ConnectionConfig, manifest: &DriverManifest) -> Self {
        let mut dialog = Self::edit(cfg, &Secrets::default(), manifest);
        if cfg.save_secrets {
            dialog.outbox.push(StoreOp::SecretsFor {
                cfg: cfg.clone(),
                manifest: manifest.clone(),
            });
        }
        dialog
    }

    /// The requests this dialog has for the store thread.
    pub(crate) fn take_ops(&mut self) -> Vec<StoreOp> {
        std::mem::take(&mut self.outbox)
    }

    /// The stored secrets of connection `id` (the one edited, or a draft of the list) were
    /// read: they fill the secret fields the user left empty. If the keychain could not be
    /// read, the dialog says so.
    pub(crate) fn secrets_arrived(&mut self, id: &str, result: Result<Secrets, StoreWorkerError>) {
        let (form, error, stored) = if self.editing.as_deref() == Some(id) {
            (&mut self.form, &mut self.error, &mut self.stored_secrets)
        } else if let Some(draft) = self.others.get_mut(id) {
            (&mut draft.form, &mut draft.error, &mut draft.stored_secrets)
        } else {
            return;
        };
        match result {
            Ok(secrets) => {
                for (key, value) in secrets.0 {
                    if value.is_empty() {
                        continue;
                    }
                    stored.push(key.clone());
                    form.stored_secret(key, value);
                }
            }
            Err(e) => {
                tracing::warn!(conn = %id, error = %e, "reading secrets failed");
                *error = Some(format!(
                    "Could not read the saved secrets: {e}. They are kept unless you enter new ones."
                ));
            }
        }
    }

    /// The store answered this dialog's save: `Err` keeps the dialog open with the error.
    /// `listed` is whether the connection is among the saved ones all the same.
    pub(crate) fn save_failed(&mut self, id: &str, e: &StoreWorkerError, listed: bool) {
        self.saving = false;
        self.saving_id = None;
        tracing::warn!(conn = %id, error = %e, "saving the connection failed");
        let mut message = format!("Could not save: {e}");
        if matches!(
            e,
            StoreWorkerError::Store(sqlr_store::StoreError::Secret(_))
        ) {
            message.push_str(if self.form.save_secrets && !listed {
                ". Unlock the keychain and save again, or turn \"Save password\" off."
            } else {
                ". Unlock the keychain and save again."
            });
        }
        self.error = Some(message);
        if listed {
            self.editing = Some(id.to_string());
        }
    }

    /// Whether this dialog is waiting for the store's answer about connection `id`.
    pub(crate) fn is_saving_id(&self, id: &str) -> bool {
        self.saving && self.saving_id.as_deref() == Some(id)
    }

    /// The new connection waiting for its save is to be connected, with these secrets if
    /// they are not kept in the vault.
    fn connect_after_save(&self) -> Option<Option<Secrets>> {
        self.connect_after
            .then(|| (!self.form.save_secrets).then(|| self.typed_secrets()))
    }

    fn typed_secrets(&self) -> Secrets {
        let typed = self.form.secrets.iter().filter(|(_, v)| !v.is_empty());
        Secrets(typed.map(|(k, v)| (k.clone(), v.clone())).collect())
    }

    /// The form or a draft of the list differs from what is saved.
    fn has_unsaved_edits(&self) -> bool {
        !self.unsaved_names().is_empty()
    }

    /// Whether the form or the draft of the connection `id` (`""` for the new one) differs
    /// from what is saved.
    fn is_edited(&self, id: &str) -> bool {
        if self.editing.as_deref().unwrap_or_default() == id {
            return self.form.is_changed();
        }
        self.others.get(id).is_some_and(|d| d.form.is_changed())
    }

    /// The names of the connections with unsaved edits, the new one first.
    fn unsaved_names(&self) -> Vec<String> {
        let shown = (self.editing.as_deref().unwrap_or_default(), &self.form);
        let others = self.others.iter().map(|(id, d)| (id.as_str(), &d.form));
        let mut names: Vec<(bool, String)> = others
            .chain([shown])
            .filter(|(_, form)| form.is_changed())
            .map(|(id, form)| match id {
                "" => (false, "New connection".to_string()),
                _ => (true, form.name.clone()),
            })
            .collect();
        names.sort();
        names.into_iter().map(|(_, name)| name).collect()
    }

    /// After a save: shows the next draft with unsaved edits, if there is one.
    fn next_unsaved_draft(&mut self) -> bool {
        let Some(key) = self
            .others
            .iter()
            .find(|(_, d)| d.form.is_changed())
            .map(|(key, _)| key.clone())
        else {
            return false;
        };
        let Some(draft) = self.others.remove(&key) else {
            return false;
        };
        self.driver = draft.driver;
        self.form = draft.form;
        self.error = draft.error;
        self.stored_secrets = draft.stored_secrets;
        self.editing = (!key.is_empty()).then_some(key);
        self.pick = None;
        self.saving = false;
        self.saving_id = None;
        self.connect_after = false;
        true
    }

    fn test_status(&self, engine: &Engine) -> Option<TestStatus> {
        let id = self.test_id.as_deref()?;
        match engine.session_status(id)? {
            SessionStatus::Connecting => Some(TestStatus::Running),
            SessionStatus::Connected(info) => {
                let report = engine.connect_report(id);
                Some(TestStatus::Ok(test_summary(
                    &info.product,
                    &info.version,
                    report.as_ref(),
                )))
            }
            SessionStatus::Failed(e) => Some(TestStatus::Failed(e.message_and_hint())),
            SessionStatus::Disconnected => None,
        }
    }

    /// Ends the test session, if one was started. Call when the dialog goes away.
    pub fn finish(&mut self, engine: &Engine) {
        if let Some(id) = self.test_id.take() {
            engine.disconnect(&id);
        }
    }

    /// Keeps the current draft in `others`, then edits `cfg` (or creates a data source when
    /// it is `None`). Unsaved edits survive switching back and forth.
    fn switch(
        &mut self,
        engine: &Engine,
        target: Option<(&ConnectionConfig, &DriverManifest)>,
        fallback: Option<&DriverManifest>,
    ) {
        let key = self.editing.clone().unwrap_or_default();
        let wanted = target.map_or(String::new(), |(cfg, _)| cfg.id.clone());
        if key == wanted {
            return;
        }
        self.finish(engine);
        self.others.insert(
            key,
            Draft {
                driver: self.driver.clone(),
                form: self.form.clone(),
                error: self.error.clone(),
                stored_secrets: self.stored_secrets.clone(),
            },
        );
        if let Some(draft) = self.others.remove(&wanted) {
            self.driver = draft.driver;
            self.form = draft.form;
            self.error = draft.error;
            self.stored_secrets = draft.stored_secrets;
        } else {
            let fresh = match target {
                Some((cfg, manifest)) => {
                    // Its secrets are asked for under its own id (a draft until they come).
                    if cfg.save_secrets {
                        self.outbox.push(StoreOp::SecretsFor {
                            cfg: cfg.clone(),
                            manifest: (*manifest).clone(),
                        });
                    }
                    ConnDialog::edit(cfg, &Secrets::default(), manifest)
                }
                None => match fallback {
                    Some(manifest) => ConnDialog::create(manifest),
                    None => return,
                },
            };
            self.driver = fresh.driver;
            self.form = fresh.form;
            self.error = fresh.error;
            self.stored_secrets = fresh.stored_secrets;
        }
        self.editing = target.map(|(cfg, _)| cfg.id.clone());
        self.pick = None;
        self.test_id = None;
        self.tested = None;
    }

    /// The saved data sources in the dialog's left list.
    fn source_list(
        &mut self,
        ui: &mut egui::Ui,
        connections: &[ConnectionConfig],
        profiles: &[ConnectionProfile],
        switch_to: &mut Option<String>,
        new_clicked: &mut bool,
    ) {
        ui.horizontal(|ui| {
            ui.label(RichText::new("Connections").font(theme::semibold(ui.ctx(), 12.0)));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if icons::icon_button(ui, icons::ADD, None, "Add a connection").clicked() {
                    *new_clicked = true;
                }
                if icons::icon_button(ui, icons::DATABASE, None, "More databases…").clicked() {
                    self.open_catalog = true;
                }
            });
        });
        ui.add_space(Spacing::S);
        egui::ScrollArea::vertical()
            .id_salt("conn_dialog_sources")
            .auto_shrink(false)
            .show(ui, |ui| {
                if source_row(
                    ui,
                    "New connection",
                    &self.driver,
                    self.editing.is_none(),
                    self.is_edited(""),
                    None,
                )
                .clicked()
                {
                    *new_clicked = true;
                }
                for cfg in connections {
                    let selected = self.editing.as_deref() == Some(cfg.id.as_str());
                    let tint = cfg
                        .profile
                        .as_deref()
                        .and_then(|id| profiles.iter().find(|p| p.id == id))
                        .and_then(|p| p.color);
                    let edited = self.is_edited(&cfg.id);
                    if source_row(ui, &cfg.name, &cfg.driver, selected, edited, tint).clicked() {
                        *switch_to = Some(cfg.id.clone());
                    }
                }
            });
    }

    pub fn show(
        &mut self,
        ctx: &egui::Context,
        engine: &Engine,
        connections: &[ConnectionConfig],
        profiles: &[ConnectionProfile],
    ) -> DialogEvent {
        let manifests = engine.manifests();
        self.form.taken_names = connections
            .iter()
            .filter(|c| self.editing.as_deref() != Some(c.id.as_str()))
            .map(|c| c.name.clone())
            .collect();
        if let Some(pick) = &mut self.pick {
            match pick.poll() {
                Some(chosen) => {
                    if let Some(path) = chosen {
                        match manifests.iter().find(|m| m.id == self.driver) {
                            Some(m) => self.form.set_value(&pick.key, path, m),
                            None => _ = self.form.values.insert(pick.key.clone(), path),
                        }
                    }
                    self.pick = None;
                }
                None => ctx.request_repaint_after(Duration::from_millis(100)),
            }
        }
        let p = theme::palette(ctx);
        let mut action = FormAction::None;
        let mut switch_to = None;
        let mut new_clicked = false;
        let title = if self.editing.is_some() {
            "Edit connection"
        } else {
            "New connection"
        };
        if self
            .tested
            .as_ref()
            .is_some_and(|(d, f)| *d != self.driver || !self.form.connects_like(f))
        {
            self.tested = None;
            self.finish(engine);
        }
        let test = self.test_status(engine);
        // In the form, over the buttons: a server's message can take several lines.
        let failure = self.error.clone().or_else(|| match &test {
            Some(TestStatus::Failed(message)) => Some(sqlr_ui::sentence(message).into_owned()),
            _ => None,
        });
        // A test that met an SSH server not known yet goes on once its key is trusted.
        let unknown = self
            .test_id
            .as_deref()
            .filter(|_| matches!(test, Some(TestStatus::Failed(_))))
            .and_then(|id| engine.unknown_host_key(id));
        let response = theme::Dialog::new("connection_dialog", icons::DATA_SOURCE, title)
            .subtitle("Saved connections and driver settings")
            .width(960.0)
            .body_height(540.0)
            .min_body_height(240.0)
            .body_margin(Margin::ZERO)
            .show(ctx, |d| {
                d.body(|ui| {
                    // The saved data sources.
                    egui::Panel::left(Id::new("conn_dialog_list"))
                        .resizable(false)
                        .exact_size(220.0)
                        .frame(
                            Frame::new()
                                .fill(p.bg_subtle)
                                .inner_margin(Margin::same(10)),
                        )
                        .show(ui, |ui| {
                            self.source_list(
                                ui,
                                connections,
                                profiles,
                                &mut switch_to,
                                &mut new_clicked,
                            );
                        });

                    egui::CentralPanel::no_frame().show(ui, |ui| {
                        Frame::new()
                            .fill(p.bg_raised)
                            .inner_margin(Margin::symmetric(20, 14))
                            .show(ui, |ui| {
                                let Some(manifest) = manifests.iter().find(|m| m.id == self.driver)
                                else {
                                    ui.colored_label(
                                        p.error,
                                        format!("Driver \"{}\" is not available", self.driver),
                                    );
                                    return;
                                };
                                // The whole form scrolls, with a fade where fields hide, so
                                // nothing is cut off on a short window.
                                let width = ui.available_width();
                                let room = failure.as_ref().map(|text| {
                                    let button = if unknown.is_some() {
                                        ui.spacing().interact_size.y + Spacing::L
                                    } else {
                                        0.0
                                    };
                                    theme::message_height(ui, text, width, 4) + Spacing::M + button
                                });
                                let height =
                                    (ui.available_height() - room.unwrap_or(0.0)).max(80.0);
                                theme::scroll_body(ui, "conn_dialog_form", height, height, |ui| {
                                    self.driver_row(ui, &manifests);
                                    ui.add_space(Spacing::M);
                                    let body = connection_form_body(ui, &mut self.form, manifest);
                                    if body != FormAction::None { action = body; }
                                    ui.add_space(Spacing::L);
                                    theme::section_title(ui, "Connection details");
                                    ui.add_space(Spacing::S);
                                    connection_identity(ui, &mut self.form, manifest);
                                    if manifest.fields.iter().any(|f| f.secret && (f.group != "SSH" || self.form.values.get("ssh_enabled").is_some_and(|v| v == "true"))) {
                                        ui.add_space(Spacing::S);
                                        form_row(ui, "", |ui| {
                                            // Top down, so a narrow window wraps the text.
                                            ui.vertical(|ui| {
                                                ui.checkbox(&mut self.form.save_secrets, "Save password securely on this device")
                                                    .on_hover_text("Otherwise sqlr asks for the password when it connects");
                                            });
                                            None
                                        });
                                    }
                                    let production = self.form.name.to_lowercase().contains("prod")
                                        || self.form.values.get("host").is_some_and(|h| h.to_lowercase().contains("prod"));
                                    if production && self.form.profile.as_deref() != Some(ConnectionProfile::PRODUCTION) {
                                        ui.horizontal_wrapped(|ui| {
                                            ui.label("This looks like a production connection.");
                                            if ui.link("Mark as Production").clicked() { self.form.profile = Some(ConnectionProfile::PRODUCTION.into()); }
                                        });
                                        theme::hint(ui, "The Production profile asks before writes and uses a red connection color.");
                                    }
                                    ui.add_space(Spacing::M);
                                    ui.vertical(|ui| {
                                        ui.spacing_mut().item_spacing.y = Spacing::M;
                                        self.profile_row(ui, profiles);
                                        Self::agent_access_row(ui, &mut self.form.agent_access);
                                    });
                                    ui.add_space(Spacing::M);
                                });
                                if let Some(message) = &failure {
                                    ui.add_space(Spacing::S);
                                    theme::error_message(ui, message, 4);
                                    if let Some(key) = &unknown {
                                        ui.add_space(Spacing::S);
                                        if ui.button("Trust this key and test again").clicked() {
                                            engine.trust_host_key(key);
                                            action = FormAction::Test;
                                        }
                                    }
                                }
                            });
                    });
                });
                let testable = manifests
                    .iter()
                    .find(|m| m.id == self.driver)
                    .is_some_and(|m| self.form.validate(m).iter().all(|e| e == "Name is required"));
                let blocked = match manifests.iter().find(|m| m.id == self.driver) {
                    None => Some("The driver is not available".to_string()),
                    // Saving: the button waits silently for the store.
                    Some(_) if self.saving => Some(String::new()),
                    Some(m) => self.form.validate(m).into_iter().next(),
                };
                d.footer(|f| {
                    let running = test == Some(TestStatus::Running);
                    if f.secondary("Test connection", testable && !running) {
                        action = FormAction::Test;
                    }
                    // A new connection is made to be used, and one that failed is edited to
                    // be tried again: the primary also opens it.
                    let connects = self.editing.as_ref().is_none_or(|id| {
                        matches!(engine.session_status(id), Some(SessionStatus::Failed(_)))
                    });
                    let label = if connects { "Save and connect" } else { "Save" };
                    if f.primary(label, blocked.as_deref()) {
                        action = FormAction::Save;
                        self.connect_after = connects;
                    }
                    if connects && f.button("Save", blocked.is_none()) {
                        action = FormAction::Save;
                        self.connect_after = false;
                    }
                    f.cancel();
                    let mut stop = false;
                    f.status(|ui| stop = connection_form_status(ui, test.as_ref()));
                    if stop {
                        self.finish(engine);
                    }
                });
            });
        if response.closed && action == FormAction::None {
            action = FormAction::Cancel;
        }

        if new_clicked {
            let preferred = manifests
                .iter()
                .find(|m| m.id == "postgres")
                .or_else(|| manifests.first());
            self.switch(engine, None, preferred);
            self.form.focus_first = true;
        } else if let Some(id) = switch_to
            && let Some(cfg) = connections.iter().find(|c| c.id == id)
        {
            match manifests.iter().find(|m| m.id == cfg.driver) {
                Some(manifest) => {
                    self.switch(engine, Some((cfg, manifest)), manifests.first());
                }
                // It has no form without its driver: the first thing is to install it.
                None => {
                    self.install = sqlr_core::known_databases()
                        .iter()
                        .find(|known| known.driver() == Some(cfg.driver.as_str()))
                        .map(|known| known.id);
                }
            }
        }

        let manifest = manifests.iter().find(|m| m.id == self.driver);
        match (action, manifest) {
            (FormAction::Test, Some(m)) => {
                self.test(engine, m);
                DialogEvent::None
            }
            (FormAction::Save, Some(m)) => self.save(m),
            (FormAction::PickFile { key }, Some(m)) => {
                if self.pick.is_none() {
                    let current = self.form.values.get(&key).cloned().unwrap_or_default();
                    self.pick = PendingPick::open(m, &key, &current);
                }
                DialogEvent::None
            }
            (FormAction::OtherDriver { scheme }, Some(from)) => {
                self.follow_url_scheme(&scheme, from, &manifests);
                DialogEvent::None
            }
            (FormAction::InstallDriver, _) => {
                self.install = self
                    .waiting_url
                    .as_deref()
                    .and_then(sqlr_core::installable_for_url)
                    .map(|known| known.id);
                DialogEvent::None
            }
            (FormAction::Cancel, _) if self.has_unsaved_edits() && !self.saving => {
                self.confirm_discard = true;
                DialogEvent::None
            }
            (FormAction::Cancel, _) => {
                self.finish(engine);
                DialogEvent::Closed
            }
            _ => self.discard_ui(ctx, engine),
        }
    }

    /// "Discard changes?", when closing would drop what was typed.
    fn discard_ui(&mut self, ctx: &egui::Context, engine: &Engine) -> DialogEvent {
        if !self.confirm_discard {
            return DialogEvent::None;
        }
        let spec = crate::confirm::ConfirmSpec::new(
            Id::new("connection_discard"),
            icons::DATA_SOURCE,
            "Discard changes",
            "Discard",
        )
        .dismiss("Keep editing");
        let names = self.unsaved_names().join(", ");
        match crate::confirm::confirm_modal(
            ctx,
            spec,
            |ui| {
                ui.label(format!("What you entered is not saved: {names}."));
            },
            |_| {},
        ) {
            None => {}
            Some(false) => self.confirm_discard = false,
            Some(true) => {
                self.finish(engine);
                return DialogEvent::Closed;
            }
        }
        DialogEvent::None
    }

    /// A URL of another driver was entered: a new connection switches to the driver that
    /// takes it. A saved one keeps its driver, and the form says which URLs it takes.
    fn follow_url_scheme(
        &mut self,
        scheme: &str,
        from: &DriverManifest,
        manifests: &[DriverManifest],
    ) {
        self.waiting_url = None;
        let Some(url) = self.form.take_other_url() else {
            return;
        };
        if self.editing.is_some() {
            return;
        }
        let takes = |m: &&DriverManifest| m.url_schemes.iter().any(|s| s == scheme);
        let first = |m: &&DriverManifest| m.url_schemes.first().is_some_and(|s| s == scheme);
        let target = manifests
            .iter()
            .find(first)
            .or_else(|| manifests.iter().find(takes));
        if let Some(target) = target {
            self.switch_driver(Some(from), target);
            self.form.enter_url(url, target);
        } else if let Some(known) = sqlr_core::installable_for_url(&url) {
            // Found by its JDBC URL: the generic driver names no scheme of its own.
            let installed = manifests.iter().find(
                |m| matches!(known.status, KnownStatus::Installable { driver } if driver == m.id),
            );
            if let Some(target) = installed {
                self.switch_driver(Some(from), target);
                self.form.enter_url(url, target);
                return;
            }
            self.form.missing_driver = Some(known.name.to_string());
            self.waiting_url = Some(url);
        } else {
            self.form.url_error = Some(format!("No driver reads {scheme}:// URLs"));
        }
    }

    /// The driver picker, with the database mark of the selected driver.
    fn driver_row(&mut self, ui: &mut egui::Ui, manifests: &[DriverManifest]) {
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = Spacing::M;
            ui.allocate_ui_with_layout(
                vec2(FORM_LABEL_WIDTH, ui.spacing().interact_size.y),
                Layout::left_to_right(Align::Center),
                |ui| {
                    ui.set_min_width(FORM_LABEL_WIDTH);
                    ui.label("Driver");
                },
            );
            let p = theme::palette(ui.ctx());
            let current = manifests.iter().find(|m| m.id == self.driver);
            let name = current.map_or("Unknown driver", |m| m.name.as_str());
            // The database's own mark, drawn in the room left before the name.
            let entry = |name: &str, color| {
                let mut job = egui::text::LayoutJob::default();
                let format = egui::text::TextFormat::simple(FontId::proportional(13.0), color);
                job.append(name, 22.0, format);
                job
            };
            let mark = |ui: &egui::Ui, row: egui::Rect, driver: &str| {
                let left = row.left() + ui.spacing().button_padding.x;
                let at = egui::pos2(left + 8.0, row.center().y);
                icons::paint_database_at(
                    ui,
                    egui::Rect::from_center_size(at, vec2(16.0, 16.0)),
                    driver,
                );
            };
            let width = combo_width(ui);
            let combo = ComboBox::from_id_salt("connection_driver")
                .selected_text(entry(name, p.text))
                .width(width)
                // Every bundled driver without scrolling.
                .height(420.0)
                .show_ui(ui, |ui| {
                    for m in manifests {
                        let selected = m.id == self.driver;
                        let row = ui.selectable_label(selected, entry(&m.name, p.text));
                        mark(ui, row.rect, &m.id);
                        if row.clicked() && !selected {
                            self.switch_driver(current, m);
                        }
                    }
                    ui.separator();
                    // The databases whose driver is not installed yet.
                    if ui
                        .selectable_label(false, entry("More databases…", p.text_muted))
                        .clicked()
                    {
                        self.open_catalog = true;
                    }
                });
            mark(ui, combo.response.rect, &self.driver);
        });
    }

    /// The connection profile picker and "Manage profiles…".
    fn profile_row(&mut self, ui: &mut egui::Ui, profiles: &[ConnectionProfile]) {
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = Spacing::M;
            ui.allocate_ui_with_layout(
                vec2(FORM_LABEL_WIDTH, ui.spacing().interact_size.y),
                Layout::left_to_right(Align::Center),
                |ui| {
                    ui.set_min_width(FORM_LABEL_WIDTH);
                    ui.label("Profile");
                },
            );
            let current = self
                .form
                .profile
                .clone()
                .unwrap_or_else(|| ConnectionProfile::DEVELOPMENT.to_string());
            let current = current.as_str();
            let name = profiles
                .iter()
                .find(|p| p.id == current)
                .map_or(current, |p| p.name.as_str());
            // In a narrow window the button goes under the list.
            let layout = Layout::left_to_right(Align::Center).with_main_wrap(true);
            ui.with_layout(layout, |ui| {
                ComboBox::from_id_salt("connection_profile")
                    .selected_text(name)
                    .width((ui.available_width() - 8.0).min(320.0))
                    .show_ui(ui, |ui| {
                        for p in profiles {
                            if ui.selectable_label(p.id == current, &p.name).clicked() {
                                self.form.profile =
                                    (p.id != ConnectionProfile::DEVELOPMENT).then(|| p.id.clone());
                            }
                        }
                    });
                if ui.button("Manage profiles…").clicked() {
                    self.manage_profiles = true;
                }
            });
        });
    }

    /// The agent exposure control: human-only, and never applied by the agent write path.
    fn agent_access_row(ui: &mut egui::Ui, access: &mut AgentAccess) {
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = Spacing::M;
            ui.allocate_ui_with_layout(
                vec2(FORM_LABEL_WIDTH, ui.spacing().interact_size.y),
                Layout::left_to_right(Align::Center),
                |ui| {
                    ui.set_min_width(FORM_LABEL_WIDTH);
                    ui.label("Agent access");
                },
            );
            for (value, label, tip) in [
                (
                    AgentAccess::None,
                    "None",
                    "Agents cannot see this connection",
                ),
                (
                    AgentAccess::Read,
                    "Read",
                    "Agents may browse and run reads only",
                ),
                (
                    AgentAccess::Write,
                    "Write",
                    "Agents may write; the profile's confirmations still apply",
                ),
            ] {
                if ui
                    .selectable_label(*access == value, label)
                    .on_hover_text(tip)
                    .clicked()
                {
                    *access = value;
                }
            }
        });
        ui.horizontal(|ui| {
            ui.add_space(FORM_LABEL_WIDTH + ui.spacing().item_spacing.x);
            ui.vertical(|ui| {
                theme::hint(
                    ui,
                    "Agents act with your rights. None is the default; Write still follows the profile's read-only and confirmation rules.",
                );
            });
        });
    }

    /// Keeps name, group, color, profile, "Save password" and the fields both drivers have;
    /// the others start from the new driver's defaults.
    fn switch_driver(&mut self, from: Option<&DriverManifest>, manifest: &DriverManifest) {
        let untouched = self.editing.is_none() && !self.form.is_changed();
        let mut form = FormState::new(manifest);
        // Before anything typed counts as a change: the new driver's defaults do not.
        form.mark_clean();
        if let Some(from) = from {
            form.carry_from(&self.form, from, manifest);
        }
        form.name = std::mem::take(&mut self.form.name);
        form.group = std::mem::take(&mut self.form.group);
        form.color = self.form.color;
        form.profile = self.form.profile.take();
        form.save_secrets = self.form.save_secrets;
        form.agent_access = self.form.agent_access;
        if untouched {
            form.mark_clean();
        }
        self.form = form;
        self.driver = manifest.id.clone();
        self.pick = None;
    }

    fn test(&mut self, engine: &Engine, manifest: &DriverManifest) {
        self.finish(engine);
        let id = format!("test:{}", uuid::Uuid::new_v4());
        let (cfg, secrets) = self.form.to_config(id.clone(), manifest);
        engine.connect(cfg, secrets, ConnectionProfile::development());
        self.test_id = Some(id);
        self.tested = Some((manifest.id.clone(), self.form.clone()));
    }

    /// Sends the save to the store thread; the app ends it when the store answers
    /// ([`SqlrApp::connection_save_ended`]).
    fn save(&mut self, manifest: &DriverManifest) -> DialogEvent {
        let id = self
            .editing
            .clone()
            .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
        let (cfg, mut secrets) = self.form.to_config(id, manifest);
        // A stored secret the user emptied must be deleted, not kept. Secrets that were never
        // read (keychain error, or not read yet) are left untouched, unless the connection
        // keeps none from now on.
        for field in manifest.fields.iter().filter(|f| f.secret) {
            if !cfg.save_secrets || self.stored_secrets.contains(&field.key) {
                secrets.0.entry(field.key.clone()).or_default();
            }
        }
        self.saving = true;
        self.saving_id = Some(cfg.id.clone());
        self.outbox.push(StoreOp::Save {
            cfg,
            secrets,
            editing: self.editing.is_some(),
        });
        DialogEvent::None
    }
}

#[derive(Debug, PartialEq)]
pub enum Confirm {
    Pending,
    Yes,
    No,
}

/// What a deletion confirmation says.
#[derive(Clone, Copy)]
pub struct DeleteAsk<'a> {
    /// Names the action and its object: "Delete connection".
    pub title: &'a str,
    /// The red button: "Delete", "Remove", "Clear history".
    pub action: &'a str,
    pub prompt: &'a str,
    /// A muted line on what else goes away.
    pub detail: Option<&'a str>,
}

/// Asks before deleting something: the shared confirmation, Cancel focused.
pub fn confirm_delete(ctx: &egui::Context, ask: DeleteAsk<'_>) -> Confirm {
    let spec = crate::confirm::ConfirmSpec::new(
        Id::new("confirm_delete"),
        icons::DELETE,
        ask.title,
        ask.action,
    )
    .width(480.0);
    let answer = crate::confirm::confirm_modal(
        ctx,
        spec,
        |ui| {
            ui.label(ask.prompt);
            if let Some(detail) = ask.detail {
                ui.add_space(Spacing::XS);
                ui.label(egui::RichText::new(detail).color(theme::palette(ui.ctx()).text_muted));
            }
        },
        |_| {},
    );
    match answer {
        None => Confirm::Pending,
        Some(true) => Confirm::Yes,
        Some(false) => Confirm::No,
    }
}

impl SqlrApp {
    pub(crate) fn dialogs(&mut self, ctx: &egui::Context) {
        if let Some(dialog) = &mut self.conn_dialog {
            let event = dialog.show(ctx, &self.engine, &self.connections, &self.profiles);
            for op in dialog.take_ops() {
                self.store.send(op);
            }
            let catalog = std::mem::take(&mut dialog.open_catalog);
            let install = dialog.install.take();
            if std::mem::take(&mut dialog.manage_profiles) {
                self.open_profiles();
            }
            if catalog {
                self.databases_dialog = Some(crate::databases_dialog::DatabasesDialog::catalog());
            }
            match event {
                DialogEvent::None => {}
                DialogEvent::Closed => self.conn_dialog = None,
            }
            if let Some(known) = install {
                self.open_known_connection(known);
            }
        }
        self.profiles_ui(ctx);
        self.secret_prompt_ui(ctx);
        self.host_key_ui(ctx);
        // The agent lists are built only while Settings → Agents shows them.
        let agents_shown = self
            .prefs
            .as_ref()
            .is_some_and(crate::prefs::PrefsWindow::agents_section_shown);
        let agent_rows = if agents_shown {
            self.agent_access_rows()
        } else {
            Vec::new()
        };
        let agents_view = self.prefs.is_some().then(|| self.agents_view());
        let mut access_changes = Vec::new();
        let mut agent_requests = Vec::new();
        if let Some(window) = &mut self.prefs {
            if let Some(view) = agents_view {
                window.agents = view;
            }
            let scopes = Scopes::new(&self.profiles, &self.connections);
            window.mcp = crate::agents::McpPrefs {
                status: self.mcp.status.clone(),
                url: self.mcp.url(),
                sessions: self.mcp.sessions(),
                error: self.mcp.last_error.clone(),
                token_present: self.mcp.token().is_some() || self.mcp.rotating(),
                rotating: self.mcp.rotating(),
            };
            let keep = window.show(
                ctx,
                &mut self.layered,
                &scopes,
                &agent_rows,
                &self.config_dir,
                &mut self.keymap,
            );
            access_changes = std::mem::take(&mut window.access_changes);
            agent_requests = std::mem::take(&mut window.agent_requests);
            let open_drivers = std::mem::take(&mut window.open_drivers);
            let open_databases = std::mem::take(&mut window.open_databases);
            let open_folder = std::mem::take(&mut window.open_settings_folder);
            let copy_mcp = std::mem::take(&mut window.copy_mcp_config);
            let rotate = std::mem::take(&mut window.rotate_token);
            if std::mem::take(&mut window.retry_mcp) {
                self.mcp.retry();
            }
            let open_terminal = std::mem::take(&mut window.open_terminal);
            let check_updates = std::mem::take(&mut window.check_updates);
            if open_drivers {
                self.drivers_ui.open_requested = true;
            }
            if open_databases {
                self.databases_dialog = Some(crate::databases_dialog::DatabasesDialog::matrix());
            }
            if open_folder {
                self.open_folder(&self.config_dir.clone());
            }
            if copy_mcp && let Some(config) = self.mcp.client_config() {
                ctx.copy_text(config);
                self.notify_as(
                    ToastKind::Success,
                    "MCP client configuration copied (it contains the token)",
                );
            }
            if rotate {
                // The outcome arrives in a later frame (`agents_tick`).
                let repaint: std::sync::Arc<dyn Fn() + Send + Sync> = {
                    let ctx = ctx.clone();
                    std::sync::Arc::new(move || ctx.request_repaint())
                };
                if let Err(error) = self.mcp.rotate(repaint) {
                    self.notify(format!("Could not rotate the token: {error}"));
                }
            }
            if open_terminal {
                self.terminal.open();
            }
            if check_updates {
                self.check_updates_now(ctx);
            }
            // Edits (and a Cancel) show at once: everything follows the live settings.
            self.settings = sqlr_store::Settings::resolve(&self.layered, None);
            self.apply_engine_settings();
            if !keep {
                self.prefs = None;
            }
        }
        for (id, access) in access_changes {
            self.set_agent_access(&id, access);
        }
        self.agent_requests(agent_requests, ctx);
        if let Some(target) = self.clear_history_pending.clone() {
            let (prompt, detail) = match &target {
                Some(id) => {
                    let name = self
                        .connection(id)
                        .map_or_else(|| id.clone(), |c| c.name.clone());
                    (
                        format!("Clear the query history of \"{name}\"?"),
                        Some("Its stored history entries are deleted; snippets are kept."),
                    )
                }
                None => (
                    "Clear the query history of every connection?".into(),
                    Some("Every stored history entry is deleted; snippets are kept."),
                ),
            };
            let ask = DeleteAsk {
                title: "Clear query history",
                action: "Clear history",
                prompt: &prompt,
                detail,
            };
            match confirm_delete(ctx, ask) {
                Confirm::Pending => {}
                Confirm::Yes => {
                    self.engine.clear_history(target.as_deref());
                    self.clear_history_pending = None;
                }
                Confirm::No => self.clear_history_pending = None,
            }
        }
        if let Some(id) = self.delete_pending.clone() {
            let name = self
                .connection(&id)
                .map_or_else(|| id.clone(), |c| c.name.clone());
            let prompt = match self.pending_of_connection(&id) {
                Some(pending) => {
                    format!("Delete the connection \"{name}\" and discard {pending}?")
                }
                None => format!("Delete the connection \"{name}\"?"),
            };
            let ask = DeleteAsk {
                title: "Delete connection",
                action: "Delete",
                prompt: &prompt,
                detail: Some(
                    "Its saved passwords are deleted too. Its open queries keep their text.",
                ),
            };
            match confirm_delete(ctx, ask) {
                Confirm::Pending => {}
                Confirm::No => self.delete_pending = None,
                Confirm::Yes => {
                    self.delete_pending = None;
                    self.request_delete(&id);
                }
            }
        }
        if let Some(name) = self.folder_delete_pending.clone() {
            let prompt = format!("Delete the folder \"{name}\"?");
            let ask = DeleteAsk {
                title: "Delete folder",
                action: "Delete",
                prompt: &prompt,
                detail: Some(&folder_delete_detail(&name)),
            };
            match confirm_delete(ctx, ask) {
                Confirm::Pending => {}
                Confirm::No => self.folder_delete_pending = None,
                Confirm::Yes => {
                    self.folder_delete_pending = None;
                    self.delete_folder(&name);
                }
            }
        }
    }

    /// Remembers a run that waits for the connection's secrets.
    pub(crate) fn resume_after_secrets(
        &mut self,
        tab: u64,
        conn: &str,
        kind: crate::confirm::PendingKind,
    ) {
        match &mut self.secret_prompt {
            Some(prompt) if prompt.conn == conn => prompt.resume = Some((tab, kind)),
            _ => self.logins.run_waits_for_prompt(conn, (tab, kind)),
        }
    }

    /// The secrets prompt: "Connect" keeps them in memory and connects (then runs what was
    /// waiting); "Cancel" drops the connect.
    fn secret_prompt_ui(&mut self, ctx: &egui::Context) {
        let Some(prompt) = &mut self.secret_prompt else {
            return;
        };
        let title = format!("Connect to {}", prompt.name);
        let response = theme::Dialog::new("secret_prompt", icons::KEY, &title)
            .subtitle(match prompt.save {
                _ if prompt.tunnel => "The SSH tunnel could not log in",
                Some(_) if prompt.nothing_sent => "No password was sent yet",
                Some(_) => "The server refused the login",
                None => "Secrets stay in memory until sqlr quits",
            })
            .width(420.0)
            .show(ctx, |d| {
                d.body(|ui| {
                    if let Some(message) = &prompt.refused {
                        let palette = theme::palette(ui.ctx());
                        let color = if prompt.nothing_sent {
                            palette.text
                        } else {
                            palette.error
                        };
                        ui.add(
                            egui::Label::new(
                                RichText::new(sqlr_ui::sentence(message)).color(color),
                            )
                            .wrap(),
                        );
                        ui.add_space(Spacing::S);
                    }
                    let empty_is_saved = prompt.empty_is_saved();
                    for (key, label) in &prompt.fields {
                        let caption = ui.label(label);
                        let value = prompt.values.entry(key.clone()).or_default();
                        let field = text_edit_secret(
                            ui,
                            egui::TextEdit::singleline(value)
                                .password(true)
                                .hint_text(if empty_is_saved {
                                    "Leave empty to use the saved one"
                                } else {
                                    ""
                                })
                                .desired_width(f32::INFINITY),
                        )
                        .labelled_by(caption.id);
                        if !std::mem::replace(&mut prompt.focused, true) {
                            field.request_focus();
                        }
                    }
                    if let Some(save) = &mut prompt.save {
                        ui.add_space(Spacing::S);
                        ui.checkbox(save, "Save it once it works");
                    }
                });
                d.footer(|f| {
                    let connect = f.primary("Connect", None);
                    f.cancel();
                    connect
                })
            });
        let answer = if response.inner {
            Some(true)
        } else if response.closed {
            Some(false)
        } else {
            None
        };
        let Some(connect) = answer else {
            return;
        };
        let Some(mut prompt) = self.secret_prompt.take() else {
            return;
        };
        if !connect {
            return;
        }
        let secrets = prompt.entered();
        self.enter_secrets(&prompt.conn, secrets, prompt.save == Some(true));
        // A run refused with the old secrets starts again only if none of it ran.
        let resume = prompt
            .resume
            .filter(|(tab, _)| prompt.refused.is_none() || self.run_never_started(*tab));
        if self.connect(&prompt.conn)
            && let Some((tab, kind)) = resume
        {
            self.start_kind(tab, &prompt.conn, kind);
        }
    }

    pub(crate) fn open_new_connection(&mut self) {
        self.open_new_connection_in(None);
    }

    /// Opens the new-connection dialog, optionally with a folder prefilled.
    pub(crate) fn open_new_connection_in(&mut self, folder: Option<&str>) {
        let manifests = self.engine.manifests();
        // PostgreSQL first when present; otherwise the first driver by name.
        let preferred = manifests
            .iter()
            .find(|m| m.id == "postgres")
            .or(manifests.first());
        match preferred {
            Some(manifest) => {
                self.replace_conn_dialog(ConnDialog::create_in(manifest, folder));
            }
            None => self.notify("No database drivers are available"),
        }
    }

    pub(crate) fn open_edit_connection(&mut self, id: &str) {
        let Some(cfg) = self.connection(id).cloned() else {
            return;
        };
        let Some(manifest) = self.manifest(&cfg.driver) else {
            self.request_driver_install(&cfg.driver, None);
            return;
        };
        // A keychain error is shown inside the dialog, which then leaves the secrets alone.
        let dialog = ConnDialog::open_edit(&cfg, &manifest);
        self.replace_conn_dialog(dialog);
    }

    /// Saves a copy of `id` with its stored secrets, right after the original and in the same
    /// folder (on the store thread, which names it from the saved connections). The copy
    /// starts disconnected; a connection that keeps its secrets in memory only asks for them
    /// when it connects.
    pub(crate) fn duplicate_connection(&mut self, id: &str) {
        let Some(cfg) = self.connection(id).cloned() else {
            return;
        };
        let Some(manifest) = self.manifest(&cfg.driver) else {
            self.request_driver_install(&cfg.driver, None);
            return;
        };
        self.store.send(StoreOp::Duplicate { cfg, manifest });
    }

    /// The store saved (or failed to save) the copy `copy` of the connection `name`.
    pub(crate) fn connection_duplicated(
        &mut self,
        name: &str,
        copy: Result<String, StoreWorkerError>,
    ) {
        match copy {
            Ok(id) => {
                self.reveal_connection(&id);
            }
            Err(e) => self.notify(format!("Could not duplicate {name}: {e}")),
        }
    }

    fn replace_conn_dialog(&mut self, mut dialog: ConnDialog) {
        for op in dialog.take_ops() {
            self.store.send(op);
        }
        if let Some(mut old) = self.conn_dialog.replace(dialog) {
            old.finish(&self.engine);
        }
    }

    /// The store answered the connection dialog's save of `id` (`editing` a saved one).
    pub(crate) fn connection_save_ended(
        &mut self,
        id: &str,
        editing: bool,
        result: Result<(), StoreWorkerError>,
    ) {
        match result {
            Ok(()) => {
                let mut saved = None;
                let mut new_secrets = true;
                if let Some(mut dialog) = self.conn_dialog.take_if(|d| d.is_saving_id(id)) {
                    dialog.finish(&self.engine);
                    let connect = dialog.connect_after_save();
                    if !editing || connect.is_some() {
                        saved = Some(connect);
                    }
                    let typed = dialog.typed_secrets();
                    new_secrets = dialog.form.secrets_changed();
                    if editing && !dialog.form.save_secrets && !typed.0.is_empty() {
                        // For the reconnect, which would ask for them.
                        self.entered_secrets.insert(id.to_string(), typed);
                        self.entered_with_edit.insert(id.to_string());
                    }
                    // The drafts of other connections are not lost with the dialog.
                    if dialog.next_unsaved_draft() {
                        self.conn_dialog = Some(dialog);
                    }
                }
                if editing {
                    self.connection_saved(id, new_secrets);
                }
                if let Some(connect) = saved {
                    self.reveal_connection(id);
                    if let Some(secrets) = connect {
                        // Just typed, but not kept in the vault: not asked for again.
                        if let Some(secrets) = secrets {
                            self.entered_secrets.insert(id.to_string(), secrets);
                        }
                        self.tree.open_connection(id);
                        if editing {
                            // With the settings just saved, once the store listed them.
                            self.connect_on_listing.push(id.to_string());
                        } else if self.connect(id) {
                            self.engine.browse(id, NodePath::root());
                        }
                    }
                }
            }
            Err(e) => {
                // A demo setup waiting for this save gives up.
                if id == crate::demo::DEMO_ID {
                    self.demo = None;
                }
                // Only the dialog that saved this connection keeps its error; a reply about
                // another connection (an agent's save, say) must not touch its identity.
                let listed = self.connection(id).is_some();
                match &mut self.conn_dialog {
                    Some(dialog) if dialog.is_saving_id(id) => {
                        dialog.save_failed(id, &e, listed);
                    }
                    _ => self.notify(format!("Could not save the connection: {e}")),
                }
            }
        }
    }

    /// Selects a connection in the explorer and scrolls to it.
    pub(crate) fn reveal_connection(&mut self, id: &str) {
        let folder = self.connection(id).and_then(|c| c.group.clone());
        self.show_connections();
        self.tree.reveal(id, folder.as_deref(), NodePath::root());
    }

    /// The fields the secrets of a connection of `driver` are under. Without its driver, the
    /// ones the installed drivers use: they share them (`password`, the SSH ones).
    pub(crate) fn secret_fields(&self, driver: &str) -> Vec<String> {
        let manifests = match self.manifest(driver) {
            Some(manifest) => vec![manifest],
            None => self.engine.manifests(),
        };
        let fields = manifests.into_iter().flat_map(|m| m.fields);
        let keys: std::collections::BTreeSet<String> =
            fields.filter(|f| f.secret).map(|f| f.key).collect();
        keys.into_iter().collect()
    }

    pub(crate) fn delete_connection(&mut self, id: &str) {
        let Some(cfg) = self.connection(id).cloned() else {
            return;
        };
        let secret_fields = self.secret_fields(&cfg.driver);
        // The store thread deletes it and its secrets; the explorer drops it at once (a
        // failed delete lists it again).
        self.store.send(StoreOp::Delete { cfg, secret_fields });
        self.connections.retain(|c| c.id != id);
        self.logins.forget(id);
        self.engine.disconnect(id);
        self.engine.invalidate_catalog(id);
        if self.tree.selected.as_ref().is_some_and(|(c, _)| c == id) {
            self.tree.selected = None;
        }
    }
}

/// Where the content of the folder `path` goes when it is deleted.
fn folder_delete_detail(path: &str) -> String {
    let to = match path.rsplit_once('/') {
        Some((parent, _)) => format!("\"{parent}\""),
        None => "the top level".to_string(),
    };
    format!("Its connections and folders move to {to}; none is deleted.")
}

/// A free name for a duplicate: `"<name> copy"`, then `"<name> copy 2"`, and so on.
pub(crate) fn copy_name(name: &str, taken: &[&str]) -> String {
    let free = |candidate: &str| !taken.iter().any(|n| n.eq_ignore_ascii_case(candidate));
    let first = format!("{name} copy");
    if free(&first) {
        return first;
    }
    (2..)
        .map(|n| format!("{name} copy {n}"))
        .find(|candidate| free(candidate))
        .expect("an unused name")
}

#[cfg(test)]
mod tests {
    use parking_lot::Mutex;
    use std::sync::Arc;

    use sqlr_core::Driver;
    use sqlr_engine::DriverRegistry;
    use sqlr_store::{ConnectionRepo, SecretStore, StoreError};
    use sqlr_testkit::{FakeDriver, FakeScript};

    use super::*;

    #[test]
    fn sqlite_setup_starts_with_the_file_and_hides_password_controls() {
        use egui_kittest::kittest::Queryable;
        let driver = sqlr_driver_sqlite::SqliteDriver::new();
        let dialog = ConnDialog::create(driver.manifest());
        let mut drivers = DriverRegistry::default();
        drivers.register(driver);
        let engine = Engine::new(drivers, Arc::new(|| {}));
        let mut h = egui_kittest::Harness::builder()
            .with_size((1200.0, 900.0))
            .build_ui_state(
                |ui, dialog: &mut ConnDialog| {
                    dialog.show(ui.ctx(), &engine, &[], &[]);
                },
                dialog,
            );
        h.run_steps(3);
        assert!(
            h.query_by_label("Save password securely on this device")
                .is_none()
        );
        let file = h
            .get_all_by_label_contains("Database file")
            .next()
            .unwrap()
            .rect();
        assert!(file.top() < h.get_by_label("Name").rect().top());
    }

    /// A server that wants no password (a local MySQL): an empty field must not send the
    /// refused one again.
    #[test]
    fn an_empty_password_replaces_the_refused_one_unless_the_field_says_otherwise() {
        let prompt = |keys: &[&str], save| SecretPrompt {
            conn: "c".into(),
            name: "c".into(),
            fields: keys
                .iter()
                .map(|k| (k.to_string(), k.to_string()))
                .collect(),
            values: keys
                .iter()
                .map(|k| (k.to_string(), String::new()))
                .collect(),
            resume: None,
            refused: Some("Access denied".into()),
            nothing_sent: false,
            tunnel: false,
            save,
            focused: true,
        };
        let entered = |mut p: SecretPrompt| p.entered().0;
        let one = entered(prompt(&["password"], Some(true)));
        assert_eq!(one.get("password").map(String::as_str), Some(""));
        // With several, "Leave empty to use the saved one".
        assert!(entered(prompt(&["password", "ssh_password"], Some(true))).is_empty());
    }

    /// Who types the passphrase of the SSH key must not find the field of the database
    /// password first.
    #[test]
    fn a_refused_login_asks_only_for_the_secrets_of_who_refused_it() {
        let manifest = sqlr_driver_postgres::PostgresDriver::new()
            .manifest()
            .clone();
        let mut manifests = sqlr_engine::DriverRegistry::default();
        manifests.register(sqlr_driver_postgres::PostgresDriver::new());
        let engine = Engine::new(manifests, std::sync::Arc::new(|| {}));
        let full = engine.manifests().remove(0);
        let mut form = FormState::new(&manifest);
        for (key, value) in [("ssh_enabled", "true"), ("ssh_auth", "key")] {
            form.values.insert(key.into(), value.into());
        }
        let (cfg, _) = form.to_config("c".into(), &full);
        let fields = |tunnel| {
            let p = SecretPrompt::refused(&cfg, &full, "no".into(), false, tunnel, None);
            p.fields.into_iter().map(|(k, _)| k).collect::<Vec<_>>()
        };
        assert_eq!(fields(true), ["ssh_key_passphrase"]);
        assert_eq!(fields(false), ["password"]);
    }

    #[test]
    fn a_pasted_url_switches_a_new_connection_to_its_driver() {
        let postgres = sqlr_driver_postgres::PostgresDriver::new();
        let mysql = sqlr_driver_mysql::MysqlDriver::new();
        let manifests = [postgres.manifest().clone(), mysql.manifest().clone()];
        let url = "mysql://bob:secret@db.example:3307/shop";

        let mut dialog = ConnDialog::create(&manifests[0]);
        dialog.form.name = "Shop".into();
        dialog.form.enter_url(url.into(), &manifests[0]);
        dialog.follow_url_scheme("mysql", &manifests[0], &manifests);
        assert_eq!(dialog.driver, "mysql");
        let (cfg, secrets) = dialog.form.to_config("c".into(), &manifests[1]);
        assert_eq!(cfg.name, "Shop");
        assert_eq!(cfg.values["host"], "db.example");
        assert_eq!(cfg.values["port"], "3307");
        assert_eq!(cfg.values["user"], "bob");
        assert_eq!(secrets.0["password"], "secret");
        assert!(!dialog.form.url.contains("secret"));

        // DuckDB is known, its driver is not here: the URL waits for it.
        let mut dialog = ConnDialog::create(&manifests[0]);
        dialog
            .form
            .enter_url("duckdb:/data/a.duckdb".into(), &manifests[0]);
        dialog.follow_url_scheme("duckdb", &manifests[0], &manifests);
        assert_eq!(dialog.form.missing_driver.as_deref(), Some("DuckDB"));
        let engine = Engine::new(sqlr_engine::DriverRegistry::default(), Arc::new(|| {}));
        let installed = DriverManifest {
            id: "duckdb".into(),
            url_schemes: vec!["duckdb".into()],
            ..sqlr_driver_sqlite::SqliteDriver::new().manifest().clone()
        };
        let known = sqlr_core::known_database("duckdb").unwrap();
        dialog.start_known(&engine, &installed, known);
        assert_eq!(dialog.driver, "duckdb");
        assert_eq!(dialog.form.values["path"], "/data/a.duckdb");

        // Any other JDBC URL is for the generic driver, installed or not.
        let foreign = "jdbc:derby:/data/x;user=me;password=hunter2";
        let mut dialog = ConnDialog::create(&manifests[0]);
        dialog.form.enter_url(foreign.into(), &manifests[0]);
        assert!(!dialog.form.url.contains("hunter2"), "{}", dialog.form.url);
        dialog.follow_url_scheme("jdbc", &manifests[0], &manifests);
        assert_eq!(dialog.form.missing_driver.as_deref(), Some("Generic JDBC"));
        let generic = DriverManifest {
            id: "jdbc".into(),
            url_schemes: Vec::new(),
            fields: vec![sqlr_core::FieldSpec {
                key: "jdbc_url".into(),
                ..manifests[0].fields[0].clone()
            }],
            ..manifests[0].clone()
        };
        let with_jdbc = [manifests[0].clone(), generic];
        dialog.form.enter_url(foreign.into(), &with_jdbc[0]);
        dialog.follow_url_scheme("jdbc", &with_jdbc[0], &with_jdbc);
        assert_eq!(dialog.driver, "jdbc");
        assert_eq!(dialog.form.values["jdbc_url"], "jdbc:derby:/data/x;user=me");

        // The password of a waiting URL is not left on screen.
        let mut dialog = ConnDialog::create(&manifests[0]);
        dialog
            .form
            .enter_url("mongodb://ada:hunter2@h/db".into(), &manifests[0]);
        dialog.follow_url_scheme("mongodb", &manifests[0], &manifests);
        assert_eq!(dialog.form.missing_driver.as_deref(), Some("MongoDB"));
        assert!(!dialog.form.url.contains("hunter2"), "{}", dialog.form.url);

        // A saved connection keeps its driver.
        let (cfg, _) = FormState::new(&manifests[0]).to_config("c".into(), &manifests[0]);
        let mut dialog = ConnDialog::edit(&cfg, &Secrets::default(), &manifests[0]);
        assert_eq!(
            dialog.form.url,
            "postgresql://postgres@localhost:5432/postgres"
        );
        assert!(!dialog.has_unsaved_edits());
        dialog.form.enter_url(url.into(), &manifests[0]);
        dialog.follow_url_scheme("mysql", &manifests[0], &manifests);
        assert_eq!(dialog.driver, "postgres");
        assert!(!dialog.form.url.contains("secret"));
        assert!(dialog.form.url_error.is_some());
    }

    #[test]
    fn another_driver_keeps_what_was_typed_but_not_the_old_defaults() {
        let postgres = sqlr_driver_postgres::PostgresDriver::new();
        let mysql = sqlr_driver_mysql::MysqlDriver::new();
        let (from, to) = (postgres.manifest(), mysql.manifest());
        let mut dialog = ConnDialog::create(from);
        dialog.switch_driver(Some(from), to);
        assert!(!dialog.has_unsaved_edits(), "only the driver was picked");
        assert_eq!(dialog.form.values["port"], "3306");

        let mut dialog = ConnDialog::create(from);
        dialog.form.values.insert("host".into(), "db".into());
        dialog.form.secrets.insert("password".into(), "pw".into());
        dialog.switch_driver(Some(from), to);
        assert_eq!(dialog.form.values["host"], "db");
        assert_eq!(dialog.form.values["port"], "3306");
        assert_eq!(dialog.form.secrets["password"], "pw");
        assert!(dialog.has_unsaved_edits());
    }

    #[test]
    fn duplicate_names_are_free_and_case_insensitive() {
        assert_eq!(copy_name("db", &["other"]), "db copy");
        assert_eq!(copy_name("db", &["db copy"]), "db copy 2");
        assert_eq!(copy_name("db", &["DB COPY", "db copy 2"]), "db copy 3");
    }

    /// A keychain whose reads fail; writes are recorded.
    #[derive(Clone, Default)]
    struct LockedKeychain {
        writes: Arc<Mutex<Vec<String>>>,
    }

    impl SecretStore for LockedKeychain {
        fn get(&self, _conn: &str, _field: &str) -> Result<Option<String>, StoreError> {
            Err(StoreError::Secret("keychain locked".into()))
        }
        fn set(&self, conn: &str, field: &str, _value: &str) -> Result<(), StoreError> {
            self.writes.lock().push(format!("set {conn}/{field}"));
            Ok(())
        }
        fn delete(&self, conn: &str, field: &str) -> Result<(), StoreError> {
            self.writes.lock().push(format!("delete {conn}/{field}"));
            Ok(())
        }
    }

    /// Runs the dialog's store requests on `repo` in place and hands it the answers.
    fn pump(dialog: &mut ConnDialog, repo: &sqlr_store::ConnectionRepo) {
        use crate::store_worker::{StoreReply, run};
        for op in dialog.take_ops() {
            match run(repo, op) {
                StoreReply::Secrets { id, result } => dialog.secrets_arrived(&id, result),
                StoreReply::Saved {
                    id, result: Err(e), ..
                } => dialog.save_failed(&id, &e, repo.list().unwrap().iter().any(|c| c.id == id)),
                StoreReply::Saved { result: Ok(()), .. } => dialog.saving = false,
                _ => {}
            }
        }
    }

    #[test]
    fn failed_secret_read_then_save_keeps_stored_secrets() {
        let dir = tempfile::tempdir().unwrap();
        let keychain = LockedKeychain::default();
        let repo = ConnectionRepo::open(dir.path(), Box::new(keychain.clone())).unwrap();
        let manifest = FakeDriver::new(FakeScript::default()).manifest().clone();
        let cfg = ConnectionConfig {
            id: "c1".into(),
            name: "old".into(),
            driver: manifest.id.clone(),
            group: None,
            color: None,
            values: [("host".to_string(), "h".to_string())].into(),
            profile: None,
            save_secrets: true,
            agent_access: Default::default(),
        };
        repo.save(&cfg, &Secrets::default()).unwrap();

        let mut dialog = ConnDialog::open_edit(&cfg, &manifest);
        assert!(dialog.error.is_none(), "nothing is read in place");
        pump(&mut dialog, &repo);
        assert!(dialog.error.as_deref().unwrap().contains("keychain locked"));
        dialog.form.name = "renamed".into();
        assert_eq!(dialog.save(&manifest), DialogEvent::None);
        assert!(dialog.saving);
        pump(&mut dialog, &repo);
        assert!(!dialog.saving);

        assert_eq!(repo.list().unwrap()[0].name, "renamed");
        assert!(
            keychain.writes.lock().is_empty(),
            "the stored password must be left alone: {:?}",
            keychain.writes.lock()
        );

        // Asked to keep none, the unread password goes too.
        let mut dialog = ConnDialog::open_edit(&cfg, &manifest);
        pump(&mut dialog, &repo);
        dialog.form.save_secrets = false;
        dialog.save(&manifest);
        pump(&mut dialog, &repo);
        assert!(
            keychain
                .writes
                .lock()
                .contains(&"delete c1/password".to_string())
        );
        let dialog = ConnDialog::open_edit(&repo.list().unwrap()[0], &manifest);
        assert!(dialog.outbox.is_empty(), "no secret to read");
    }

    #[test]
    fn a_save_reply_is_matched_to_the_connection_the_dialog_saved() {
        let manifest = FakeDriver::new(FakeScript::default()).manifest().clone();
        let cfg = ConnectionConfig {
            id: "c1".into(),
            name: "one".into(),
            driver: manifest.id.clone(),
            group: None,
            color: None,
            values: Default::default(),
            profile: None,
            save_secrets: true,
            agent_access: Default::default(),
        };
        let mut dialog = ConnDialog::open_edit(&cfg, &manifest);
        assert!(!dialog.is_saving_id("c1"));
        assert_eq!(dialog.save(&manifest), DialogEvent::None);
        assert!(dialog.is_saving_id("c1"));
        assert!(
            !dialog.is_saving_id("c2"),
            "another connection's reply must not be taken for this dialog's"
        );
    }

    #[test]
    fn switching_data_sources_keeps_unsaved_drafts() {
        let dir = tempfile::tempdir().unwrap();
        let repo = ConnectionRepo::open(
            dir.path(),
            Box::new(sqlr_store::MemorySecretStore::default()),
        )
        .unwrap();
        let manifest = FakeDriver::new(FakeScript::default()).manifest().clone();
        let engine = Engine::new(DriverRegistry::default(), Arc::new(|| {}));
        let cfg = ConnectionConfig {
            id: "c1".into(),
            name: "saved".into(),
            driver: manifest.id.clone(),
            group: None,
            color: None,
            values: Default::default(),
            profile: None,
            save_secrets: true,
            agent_access: Default::default(),
        };
        repo.save(&cfg, &Secrets::default()).unwrap();

        let mut dialog = ConnDialog::create(&manifest);
        dialog.form.name = "unsaved new".into();
        dialog.switch(&engine, Some((&cfg, &manifest)), Some(&manifest));
        assert_eq!(dialog.editing.as_deref(), Some("c1"));
        assert_eq!(dialog.form.name, "saved");
        dialog.form.name = "edited".into();

        dialog.switch(&engine, None, Some(&manifest));
        assert_eq!(dialog.editing, None);
        assert_eq!(dialog.form.name, "unsaved new");

        dialog.switch(&engine, Some((&cfg, &manifest)), Some(&manifest));
        assert_eq!(dialog.form.name, "edited");

        // The question names what would be lost, also when it is not the form on screen.
        assert_eq!(dialog.unsaved_names(), ["New connection", "edited"]);
    }

    /// The list marks a draft that is not saved, and offers the driver a connection lacks.
    #[test]
    fn the_list_marks_drafts_and_offers_a_missing_driver() {
        use egui_kittest::kittest::Queryable;
        let mut drivers = DriverRegistry::default();
        drivers.register(FakeDriver::new(FakeScript::default()));
        let engine = Engine::new(drivers, Arc::new(|| {}));
        let manifest = engine.manifests().remove(0);
        let saved = |id: &str, driver: &str| ConnectionConfig {
            id: id.into(),
            name: id.into(),
            driver: driver.into(),
            group: None,
            color: None,
            values: Default::default(),
            profile: None,
            save_secrets: false,
            agent_access: Default::default(),
        };
        let connections = [saved("shop", &manifest.id), saved("docs", "mongodb")];
        let mut h = egui_kittest::Harness::builder()
            .with_size((1100.0, 700.0))
            .build_ui_state(
                move |ui, dialog: &mut ConnDialog| {
                    dialog.show(ui.ctx(), &engine, &connections, &[]);
                },
                ConnDialog::create(&manifest),
            );
        h.run_steps(3);
        assert!(!h.state().is_edited(""));
        h.state_mut().form.name = "draft".into();
        h.get_by_label("shop").click();
        h.run_steps(3);
        assert_eq!(h.state().editing.as_deref(), Some("shop"));
        assert!(h.state().is_edited("") && !h.state().is_edited("shop"));
        h.get_by_label("docs").click();
        h.run_steps(3);
        assert_eq!(h.state().install, Some("mongodb"));
        assert_eq!(h.state().editing.as_deref(), Some("shop"));
    }

    #[test]
    fn deleting_a_folder_says_where_its_content_goes() {
        let detail = "Its connections and folders move to the top level; none is deleted.";
        assert_eq!(folder_delete_detail("Shop"), detail);
        let detail = "Its connections and folders move to \"Shop/EU\"; none is deleted.";
        assert_eq!(folder_delete_detail("Shop/EU/North"), detail);
    }

    #[test]
    fn an_unknown_url_scheme_is_said_to_be_unknown() {
        let manifest = FakeDriver::new(FakeScript::default()).manifest().clone();
        let mut dialog = ConnDialog::create(&manifest);
        dialog.form.enter_url("pippo://host/db".into(), &manifest);
        dialog.follow_url_scheme("pippo", &manifest, std::slice::from_ref(&manifest));
        assert_eq!(
            dialog.form.url_error.as_deref(),
            Some("No driver reads pippo:// URLs")
        );
    }

    #[test]
    fn file_dialog_starts_in_the_current_files_folder_without_touching_the_disk() {
        assert_eq!(
            start_dir("/no/such/dir/a.db"),
            Some(Path::new("/no/such/dir"))
        );
        assert_eq!(start_dir("a.db"), None);
        assert_eq!(start_dir(""), None);
    }

    #[test]
    fn file_dialog_only_for_file_fields() {
        let manifest = FakeDriver::new(FakeScript::default()).manifest().clone();
        assert!(PendingPick::open(&manifest, "host", "").is_none());
        assert!(PendingPick::open(&manifest, "missing", "").is_none());
    }

    #[test]
    fn emptied_stored_secret_is_deleted() {
        let dir = tempfile::tempdir().unwrap();
        let repo = ConnectionRepo::open(
            dir.path(),
            Box::new(sqlr_store::MemorySecretStore::default()),
        )
        .unwrap();
        let manifest = FakeDriver::new(FakeScript::default()).manifest().clone();
        let mut dialog = ConnDialog::create(&manifest);
        dialog.form.name = "db".into();
        dialog
            .form
            .secrets
            .insert("password".into(), "hunter2".into());
        dialog.save(&manifest);
        pump(&mut dialog, &repo);
        let cfg = repo.list().unwrap().remove(0);
        assert_eq!(
            repo.secrets_for(&cfg, &manifest).unwrap().0["password"],
            "hunter2"
        );

        let mut dialog = ConnDialog::open_edit(&cfg, &manifest);
        pump(&mut dialog, &repo);
        assert!(dialog.error.is_none());
        assert_eq!(dialog.form.secrets["password"], "hunter2");
        dialog.form.secrets.remove("password");
        dialog.save(&manifest);
        pump(&mut dialog, &repo);
        assert!(repo.secrets_for(&cfg, &manifest).unwrap().0.is_empty());
    }
}
