//! Manifest-driven connection form.

use std::collections::BTreeMap;
use std::fmt;

use egui::{Color32, Sense, TextEdit, vec2};
use sqlr_core::{
    ConnectionConfig, DriverManifest, FieldSpec, FieldType, Secrets, UrlError, from_jdbc_url,
    parse_connection_url, redact_url, split_url_secrets, take_jdbc_login,
};

use crate::theme::{self, Spacing};

const COLOR_PRESETS: [(&str, [u8; 3]); 6] = [
    ("Red", [0xd9, 0x4f, 0x4f]),
    ("Orange", [0xe0, 0x93, 0x3a]),
    ("Yellow", [0xd8, 0xc2, 0x4a]),
    ("Green", [0x5a, 0xb0, 0x5a]),
    ("Blue", [0x4a, 0x8f, 0xd8]),
    ("Purple", [0x9a, 0x6a, 0xd8]),
];
/// The label column of the form, so every field starts at the same x.
pub const FORM_LABEL_WIDTH: f32 = 132.0;

/// The width a full-width field takes in its row: everything left after the label column.
fn field_width(ui: &egui::Ui) -> f32 {
    (ui.available_width() - Spacing::XS).max(160.0)
}

/// The width of a combo box that ends where the text fields do.
pub fn combo_width(ui: &egui::Ui) -> f32 {
    field_width(ui)
}

/// The room to leave in a row for the button `label` after a field.
fn button_room(ui: &egui::Ui, label: &str) -> f32 {
    let font = egui::TextStyle::Button.resolve(ui.style());
    let text = ui
        .painter()
        .layout_no_wrap(label.into(), font, Color32::PLACEHOLDER);
    text.size().x + 2.0 * ui.spacing().button_padding.x + ui.spacing().item_spacing.x
}

#[derive(Clone, Debug, PartialEq)]
pub enum TestStatus {
    Running,
    Ok(String),
    Failed(String),
}

#[derive(Clone, Debug, PartialEq)]
pub enum FormAction {
    None,
    Test,
    Save,
    Cancel,
    /// "Browse…" on the `File` field `key`: the app shows a file dialog and fills it in.
    PickFile {
        key: String,
    },
    /// The URL box holds a URL of another driver, by its scheme. The caller may switch the
    /// form to it and hand the URL over ([`FormState::take_other_url`]).
    OtherDriver {
        scheme: String,
    },
    /// The link beside a URL whose driver is not installed ([`FormState::missing_driver`]).
    InstallDriver,
}

/// What the user can lose by closing the form. No `Debug`: it holds secrets.
#[derive(Clone, PartialEq)]
struct FormContent {
    name: String,
    group: String,
    color: Option<[u8; 3]>,
    values: BTreeMap<String, String>,
    secrets: BTreeMap<String, String>,
    profile: Option<String>,
    save_secrets: bool,
    agent_access: sqlr_core::AgentAccess,
}

/// Editable connection fields. Secret fields live in `secrets`, everything else in `values`.
#[derive(Clone)]
pub struct FormState {
    pub name: String,
    pub group: String,
    pub color: Option<[u8; 3]>,
    pub values: BTreeMap<String, String>,
    pub secrets: BTreeMap<String, String>,
    pub show_secrets: bool,
    /// The connection profile's id; `None` is the development profile.
    pub profile: Option<String>,
    /// Secrets go to the encrypted vault; when off they are asked for on connect.
    pub save_secrets: bool,
    /// Agent exposure. Human-only; the connection dialog is the only place that sets it.
    pub agent_access: sqlr_core::AgentAccess,
    /// The names of the other connections, which a proposed name keeps clear of.
    pub taken_names: Vec<String>,
    /// The URL box; a URL holding a password is replaced by its redacted form.
    pub url: String,
    pub url_error: Option<String>,
    /// The password of the entered URL went to the Password field.
    url_password_moved: bool,
    /// What no field took of the entered URL.
    url_unused: Vec<String>,
    /// The fields that have their value from an option of the URL in the box: the next URL
    /// without that option gives them their default back.
    url_options: Vec<String>,
    /// The database of a URL whose driver is not installed: the URL box offers to.
    pub missing_driver: Option<String>,
    /// A URL of another driver, as entered, for the caller to switch to.
    other_url: Option<String>,
    /// The next frame focuses the URL box, or the first empty field without one.
    pub focus_first: bool,
    /// What the form held when it was opened or loaded.
    clean: Option<Box<FormContent>>,
    /// The field group shown when the manifest has several.
    pub tab: String,
    property_key: String,
    property_value: String,
}

/// `Debug` prints secret keys only, never their values.
impl fmt::Debug for FormState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FormState")
            .field("name", &self.name)
            .field("group", &self.group)
            .field("color", &self.color)
            .field("values", &self.values)
            .field("secrets", &self.secrets.keys().collect::<Vec<_>>())
            .field("show_secrets", &self.show_secrets)
            .field("profile", &self.profile)
            .field("save_secrets", &self.save_secrets)
            .field("url", &redact_url(&self.url))
            .field("tab", &self.tab)
            .finish()
    }
}

fn default_for(field: &FieldSpec) -> String {
    if field.group == "Properties" && field.default.is_none() {
        return String::new();
    }
    match (&field.default, &field.ty) {
        (Some(d), _) => d.clone(),
        (None, FieldType::Bool) => "false".into(),
        (None, FieldType::Choice(options)) => {
            options.first().map(|(v, _)| v.clone()).unwrap_or_default()
        }
        (None, _) => String::new(),
    }
}

/// Field groups in manifest order.
fn groups(manifest: &DriverManifest) -> Vec<&str> {
    let mut groups: Vec<&str> = Vec::new();
    for field in &manifest.fields {
        if !groups.contains(&field.group.as_str()) {
            groups.push(&field.group);
        }
    }
    groups
}

fn is_port_valid(value: &str) -> bool {
    value.parse::<u16>().is_ok_and(|p| p >= 1)
}

/// `database@host` of a JDBC URL that has the usual form, whatever its database.
fn jdbc_target(url: &str) -> Option<String> {
    let (_, address) = url.trim().split_once("://")?;
    let address = address.split([';', '?']).next()?;
    let (server, path) = address.split_once('/').unwrap_or((address, ""));
    let server = server.rsplit('@').next()?;
    let host = server.split(':').next().filter(|h| !h.is_empty())?;
    let database = path.split([':', '/']).next().filter(|d| !d.is_empty());
    Some(match database {
        Some(database) => format!("{database}@{host}"),
        None => host.to_string(),
    })
}

/// The field of the generic JDBC driver that holds a whole URL.
const JDBC_URL: &str = "jdbc_url";

impl FormState {
    pub fn new(manifest: &DriverManifest) -> Self {
        let mut state = Self {
            name: String::new(),
            group: String::new(),
            color: None,
            values: BTreeMap::new(),
            secrets: BTreeMap::new(),
            show_secrets: false,
            profile: None,
            save_secrets: true,
            agent_access: sqlr_core::AgentAccess::None,
            taken_names: Vec::new(),
            url: String::new(),
            url_error: None,
            url_password_moved: false,
            url_unused: Vec::new(),
            url_options: Vec::new(),
            missing_driver: None,
            other_url: None,
            focus_first: false,
            clean: None,
            tab: String::new(),
            property_key: String::new(),
            property_value: String::new(),
        };
        for field in &manifest.fields {
            let default = default_for(field);
            if field.secret {
                if !default.is_empty() {
                    state.secrets.insert(field.key.clone(), default);
                }
            } else {
                state.values.insert(field.key.clone(), default);
            }
        }
        state
    }

    /// Fills the fields a known database presets (`(key, value)`, keys of `manifest`'s
    /// non-secret fields; others are ignored).
    pub fn apply_preset(&mut self, manifest: &DriverManifest, preset: &[(&str, &str)]) {
        for (key, value) in preset {
            if manifest.fields.iter().any(|f| !f.secret && f.key == *key) {
                self.values.insert(key.to_string(), value.to_string());
            }
        }
    }

    pub fn from_config(
        cfg: &ConnectionConfig,
        secrets: &Secrets,
        manifest: &DriverManifest,
    ) -> Self {
        let mut state = Self::new(manifest);
        state.name = cfg.name.clone();
        state.group = cfg.group.clone().unwrap_or_default();
        state.color = cfg.color;
        state.profile = cfg.profile.clone();
        state.save_secrets = cfg.save_secrets;
        state.agent_access = cfg.agent_access;
        state.secrets.clear();
        for field in &manifest.fields {
            if field.secret {
                if let Some(v) = secrets.0.get(&field.key) {
                    state.secrets.insert(field.key.clone(), v.clone());
                }
            } else if let Some(v) = cfg.value(manifest, &field.key) {
                state.values.insert(field.key.clone(), v.to_string());
            }
        }
        if manifest
            .fields
            .iter()
            .any(|f| f.group == "Properties" && f.free_form)
        {
            state.values.extend(
                cfg.values
                    .iter()
                    .filter(|(k, _)| k.starts_with("property."))
                    .map(|(k, v)| (k.clone(), v.clone())),
            );
        }
        state
    }

    fn field_value(&self, field: &FieldSpec) -> &str {
        let map = if field.secret {
            &self.secrets
        } else {
            &self.values
        };
        map.get(&field.key).map_or("", String::as_str)
    }

    pub fn validate(&self, manifest: &DriverManifest) -> Vec<String> {
        let mut errors = Vec::new();
        for field in &manifest.fields {
            if self.field_value(field).trim().is_empty() {
                // The engine opens no tunnel without them.
                if field.required || (needed_by_ssh(field) && is_shown(self, field)) {
                    errors.push(format!("{} is required", field.label));
                }
            } else {
                errors.extend(self.wrong_value(field));
            }
        }
        // Last: filling the fields above usually names the connection too.
        if self.name.trim().is_empty() && self.suggested_name(manifest).is_none() {
            errors.push("Name is required".to_string());
        }
        errors.extend(self.wrong_properties(manifest));
        errors
    }

    /// Why what was typed in `field` cannot be used.
    fn wrong_value(&self, field: &FieldSpec) -> Option<String> {
        let value = self.field_value(field).trim();
        if value.is_empty() {
            return None;
        }
        match &field.ty {
            FieldType::Port if !is_port_valid(value) => {
                Some(format!("{} must be 1–65535", field.label))
            }
            FieldType::Number if value.parse::<u64>().is_err() => {
                Some(format!("{} must be a whole number", field.label))
            }
            FieldType::Choice(options) if !options.iter().any(|(v, _)| v == value) => {
                Some(format!("{} has an unknown value", field.label))
            }
            _ => None,
        }
    }

    fn wrong_properties(&self, manifest: &DriverManifest) -> Option<String> {
        let properties = self
            .values
            .iter()
            .filter(|(k, v)| k.starts_with("property.") && !v.is_empty())
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        sqlr_core::validate_driver_properties(&manifest.fields, &properties)
            .err()
            .map(|e| e.to_string())
    }

    /// Whether `other` connects with the same values, whatever its name, folder and color.
    pub fn connects_like(&self, other: &Self) -> bool {
        fn filled(map: &BTreeMap<String, String>) -> Vec<(&String, &String)> {
            map.iter().filter(|(_, v)| !v.is_empty()).collect()
        }
        filled(&self.values) == filled(&other.values)
            && filled(&self.secrets) == filled(&other.secrets)
    }

    /// Secret fields go to `Secrets` only, so they can never reach `connections.toml`.
    pub fn to_config(&self, id: String, manifest: &DriverManifest) -> (ConnectionConfig, Secrets) {
        let mut values = BTreeMap::new();
        let mut secrets = BTreeMap::new();
        for field in &manifest.fields {
            let value = self.field_value(field).trim().to_string();
            if field.secret {
                if !value.is_empty() {
                    secrets.insert(field.key.clone(), self.field_value(field).to_string());
                }
            } else if field.group != "Properties" || !value.is_empty() {
                values.insert(field.key.clone(), value);
            }
        }
        if manifest
            .fields
            .iter()
            .any(|f| f.group == "Properties" && f.free_form)
        {
            values.extend(
                self.values
                    .iter()
                    .filter(|(k, v)| k.starts_with("property.") && !v.is_empty())
                    .map(|(k, v)| (k.clone(), v.clone())),
            );
        }
        // Its password was typed inside the URL.
        let whole = if manifest.url_schemes.iter().any(|s| s == "h2") {
            "path"
        } else {
            JDBC_URL
        };
        if let Some(login) = values.get(whole).and_then(|url| take_jdbc_login(url)) {
            values.insert(whole.into(), login.url);
            if let Some(user) = login.user {
                values.insert("user".into(), user);
            }
            if let Some(password) = login.password {
                secrets.entry("password".into()).or_insert(password);
            }
        }
        let group = self.group.trim();
        let config = ConnectionConfig {
            id,
            name: match self.name.trim() {
                "" => self.suggested_name(manifest).unwrap_or_default(),
                name => name.to_string(),
            },
            driver: manifest.id.clone(),
            group: (!group.is_empty()).then(|| group.to_string()),
            color: self.color,
            values,
            profile: self.profile.clone(),
            save_secrets: self.save_secrets,
            agent_access: self.agent_access,
        };
        (config, Secrets(secrets))
    }

    /// The name a connection without one is saved under: `database@host` (Oracle:
    /// `service@host`), or the file's name for a file database; with the driver's name when
    /// another connection has it already.
    pub fn suggested_name(&self, manifest: &DriverManifest) -> Option<String> {
        let name = self.target_name(manifest)?;
        let taken = |name: &String| self.taken_names.contains(name);
        if !taken(&name) {
            return Some(name);
        }
        let driver = &manifest.name;
        std::iter::once(format!("{name} ({driver})"))
            .chain((2..).map(|n| format!("{name} ({driver} {n})")))
            .find(|name| !taken(name))
    }

    /// What the connection leads to, in a few words.
    fn target_name(&self, manifest: &DriverManifest) -> Option<String> {
        if let Some(url) = self.values.get(JDBC_URL)
            && manifest.fields.iter().any(|f| f.key == JDBC_URL)
        {
            return jdbc_target(url);
        }
        let value = |key: &str| {
            manifest
                .fields
                .iter()
                .any(|f| f.key == key && !f.secret)
                .then(|| self.values.get(key).map_or("", |v| v.trim()))
                .filter(|v| !v.is_empty())
        };
        // With a host, `path` is some other file (a key, a certificate).
        if value("host").is_none()
            && let Some(path) = value("path")
        {
            if path == ":memory:" {
                return Some(format!("{} in memory", manifest.name));
            }
            // H2: `mem:shop;MODE=MySQL`, `/data/shop.mv.db`, or a file without its extension.
            if manifest.url_schemes.iter().any(|s| s == "h2") {
                let path = path.split(';').next().unwrap_or(path);
                if let Some(name) = path.strip_prefix("mem:") {
                    return Some(format!("{name} in memory"));
                }
                let path = path.strip_suffix(".mv.db").unwrap_or(path);
                return std::path::Path::new(path)
                    .file_name()
                    .map(|s| s.to_string_lossy().into_owned());
            }
            return std::path::Path::new(path)
                .file_stem()
                .map(|s| s.to_string_lossy().into_owned());
        }
        match (value("database").or(value("service")), value("host")) {
            // A database that has only a number (Redis) is named as the explorer names it.
            (Some(n), Some(host)) if n.bytes().all(|b| b.is_ascii_digit()) => {
                Some(format!("db{n}@{host}"))
            }
            (Some(database), Some(host)) => Some(format!("{database}@{host}")),
            (None, Some(host)) => Some(host.to_string()),
            _ => None,
        }
    }

    /// The non-secret values, without the empty entries drawing a field adds.
    fn filled_values(&self) -> BTreeMap<String, String> {
        let filled = self.values.iter().filter(|(_, v)| !v.is_empty());
        filled.map(|(k, v)| (k.clone(), v.clone())).collect()
    }

    /// What the form holds, without the empty entries drawing a field adds.
    fn content(&self) -> FormContent {
        let filled = |map: &BTreeMap<String, String>| {
            map.iter()
                .filter(|(_, v)| !v.is_empty())
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect()
        };
        FormContent {
            name: self.name.clone(),
            group: self.group.clone(),
            color: self.color,
            values: filled(&self.values),
            secrets: filled(&self.secrets),
            profile: self.profile.clone(),
            save_secrets: self.save_secrets,
            agent_access: self.agent_access,
        }
    }

    /// Takes what the form holds now as its saved state.
    pub fn mark_clean(&mut self) {
        self.clean = Some(Box::new(self.content()));
    }

    /// The form differs from its last [`FormState::mark_clean`].
    pub fn is_changed(&self) -> bool {
        self.clean.as_ref().is_some_and(|c| **c != self.content())
    }

    /// A password or another secret differs from its last [`FormState::mark_clean`].
    pub fn secrets_changed(&self) -> bool {
        let now = self.content().secrets;
        self.clean.as_ref().is_some_and(|c| c.secrets != now)
    }

    /// The stored value of a secret field was read: it fills the field unless the user typed
    /// in it already.
    pub fn stored_secret(&mut self, key: String, value: String) {
        if let Some(clean) = &mut self.clean {
            clean.secrets.insert(key.clone(), value.clone());
        }
        let entry = self.secrets.entry(key).or_default();
        if entry.is_empty() {
            *entry = value;
        }
    }

    /// Takes over what `old`, the form of another driver, holds: the fields both drivers
    /// have, unless `old` left them at its own default.
    pub fn carry_from(&mut self, old: &FormState, from: &DriverManifest, to: &DriverManifest) {
        for field in &to.fields {
            let Some(before) = from
                .fields
                .iter()
                .find(|f| f.key == field.key && f.ty == field.ty && f.secret == field.secret)
            else {
                continue;
            };
            let value = old.field_value(before);
            if !value.is_empty() && value != default_for(before) {
                let map = if field.secret {
                    &mut self.secrets
                } else {
                    &mut self.values
                };
                map.insert(field.key.clone(), value.to_string());
            }
        }
    }

    /// Fills the field `key` from outside the form (a file dialog).
    pub fn set_value(&mut self, key: &str, value: String, manifest: &DriverManifest) {
        self.values.insert(key.to_string(), value);
        if !self.url.is_empty() {
            self.rebuild_url(manifest);
        }
    }

    /// The URL box says what the fields say.
    fn rebuild_url(&mut self, manifest: &DriverManifest) {
        let (cfg, _) = self.to_config(String::new(), manifest);
        self.show_url(&cfg, manifest);
        self.url_error = None;
        self.url_password_moved = false;
        self.url_unused.clear();
        self.missing_driver = None;
    }

    /// Puts the URL of `cfg` in the box.
    pub fn show_url(&mut self, cfg: &ConnectionConfig, manifest: &DriverManifest) {
        self.url = sqlr_core::connection_url(cfg, manifest).unwrap_or_default();
        self.url_options = parse_connection_url(&self.url)
            .map_or_else(|_| Vec::new(), |u| u.option_fields(manifest));
    }

    /// The URL behind the last [`FormAction::OtherDriver`].
    pub fn take_other_url(&mut self) -> Option<String> {
        self.other_url.take()
    }

    /// Enters `url` as if it had been pasted into the URL box.
    pub fn enter_url(&mut self, url: String, manifest: &DriverManifest) {
        // The generic JDBC form has no URL box: the whole URL is one of its values.
        if manifest.fields.iter().any(|f| f.key == JDBC_URL) {
            self.url.clear();
            let url = match take_jdbc_login(url.trim()) {
                Some(login) => {
                    if let Some(user) = login.user {
                        self.values.insert("user".into(), user);
                    }
                    if let Some(password) = login.password {
                        self.secrets.insert("password".into(), password);
                    }
                    login.url
                }
                None => url.trim().to_string(),
            };
            self.values.insert(JDBC_URL.into(), url);
            return;
        }
        self.url = url;
        self.apply_url(manifest, true);
    }

    /// Fills the fields from `self.url`, or sets `url_error`. `pasted`: the URL came whole,
    /// so a password-like parameter is complete too. Returns the scheme of a URL that
    /// belongs to another driver.
    fn apply_url(&mut self, manifest: &DriverManifest, pasted: bool) -> Option<String> {
        self.url_error = None;
        self.url_password_moved = false;
        self.url_unused.clear();
        self.missing_driver = None;
        self.other_url = None;
        let mut text = self.url.trim().to_string();
        if text.is_empty() {
            return None;
        }
        let entered = text.clone();
        // Only whole: while one is typed its password would not be complete.
        if pasted
            && !manifest.url_schemes.iter().any(|s| s == "jdbc")
            && let Some(url) = from_jdbc_url(&text)
        {
            text = url;
            self.url.clone_from(&text);
        }
        // `db.example:5432/shop`: what comes before the colon is the host.
        if let Some((_, rest)) = text.split_once(':')
            && rest.starts_with(|c: char| c.is_ascii_digit())
            && let Some(kind) = manifest.url_schemes.first()
        {
            self.url = redact_url(&text);
            self.url_error = Some(format!(
                "Start the URL with its kind: {kind}://{}",
                self.url
            ));
            return None;
        }
        let scheme = text.split_once(':').map(|(s, _)| s.to_ascii_lowercase());
        if let Some(scheme) = scheme.filter(|s| {
            !s.is_empty()
                && s.chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
                && !manifest.url_schemes.contains(s)
        }) {
            let schemes: Vec<String> = manifest
                .url_schemes
                .iter()
                .map(|s| format!("{s}://"))
                .collect();
            self.url = match take_jdbc_login(&text) {
                Some(login) if ["jdbc", "h2"].contains(&scheme.as_str()) => login.url,
                None if scheme == "h2" => text.clone(),
                _ => redact_url(&text),
            };
            // The addresses behind `+srv` are looked up in the DNS, which the driver does not.
            let plain = scheme.strip_suffix("+srv");
            self.url_error = Some(
                match plain.filter(|s| manifest.url_schemes.iter().any(|m| m == s)) {
                    Some(plain) => format!(
                        "sqlr cannot look up {scheme}:// addresses: enter the {plain}:// URL of one server"
                    ),
                    None => format!("This connection takes {} URLs", schemes.join(" or ")),
                },
            );
            // A driver not found by this scheme may be found by the JDBC URL.
            self.other_url = Some(entered);
            return Some(scheme);
        }
        // A password typed as a parameter is not complete at its first character.
        if (pasted || !(text.contains('?') || text.starts_with("h2:")))
            && let Some((url, secrets)) = split_url_secrets(&text, manifest)
        {
            self.secrets.extend(secrets.0);
            self.url_password_moved = true;
            self.url.clone_from(&url);
            text = url;
        }
        match parse_connection_url(&text) {
            Err(e) => {
                // Never keep a typed password around.
                self.url = redact_url(&text);
                self.url_error = Some(if self.url == text {
                    e.to_string()
                } else {
                    UrlError::PasswordRefused.to_string()
                });
            }
            Ok(url) => {
                // What the URL before this one asked for, and nothing on screen tells any more.
                let options = url.option_fields(manifest);
                for key in std::mem::replace(&mut self.url_options, options) {
                    let field = manifest.fields.iter().find(|f| f.key == key);
                    let default = field.and_then(|f| f.default.clone());
                    self.values.insert(key, default.unwrap_or_default());
                }
                self.url_unused = url.apply(manifest, &mut self.values);
            }
        }
        None
    }
}

/// A row of the form: a fixed-width caption on the left, the field on the right, as in the
/// Connection dialog. The caption names the control `add` returns, and is returned.
pub fn form_row(
    ui: &mut egui::Ui,
    caption: &str,
    add: impl FnOnce(&mut egui::Ui) -> Option<egui::Response>,
) -> egui::Response {
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = Spacing::M;
        let label = ui
            .allocate_ui_with_layout(
                vec2(FORM_LABEL_WIDTH, ui.spacing().interact_size.y),
                egui::Layout::left_to_right(egui::Align::Center),
                |ui| {
                    ui.set_width(FORM_LABEL_WIDTH);
                    ui.add(egui::Label::new(caption).truncate())
                },
            )
            .inner;
        if let Some(control) = add(ui)
            && !caption.is_empty()
        {
            control.labelled_by(label.id);
        }
        label
    })
    .inner
}

/// The SSH fields a tunnel cannot do without, when they are shown.
fn needed_by_ssh(field: &FieldSpec) -> bool {
    matches!(field.key.as_str(), "ssh_host" | "ssh_user" | "ssh_key_path")
}

/// Whether `field` has a say with what the form holds now: the SSH fields follow the
/// tunnel's switch and its authentication.
fn is_shown(state: &FormState, field: &FieldSpec) -> bool {
    let value = |key: &str| state.values.get(key).map_or("", |v| v.trim());
    match field.key.as_str() {
        "ssh_enabled" => true,
        key if key.starts_with("ssh_") && value("ssh_enabled") != "true" => false,
        "ssh_password" => !matches!(value("ssh_auth"), "key" | "agent"),
        "ssh_key_path" | "ssh_key_passphrase" => value("ssh_auth") == "key",
        "ssh_jump_port" | "ssh_jump_user" => !value("ssh_jump_host").is_empty(),
        _ => true,
    }
}

/// A field with its caption on the left; a checkbox keeps the caption in the label column so
/// the column stays aligned.
fn field_edit(
    ui: &mut egui::Ui,
    state: &mut FormState,
    driver: &str,
    field: &FieldSpec,
    focus: bool,
) -> FormAction {
    let caption = if field.required || needed_by_ssh(field) {
        format!("{} *", field.label)
    } else {
        field.label.clone()
    };
    let show_secrets = state.show_secrets;
    let map = if field.secret {
        &mut state.secrets
    } else {
        &mut state.values
    };
    let value = map.entry(field.key.clone()).or_default();
    let mut action = FormAction::None;
    // A session property without a value: the settings or the driver decide.
    let optional = field.group == "Properties" && field.default.is_none();
    let focused = |response: egui::Response| {
        if focus {
            response.request_focus();
        }
        response
    };
    let mut label = None;
    match &field.ty {
        FieldType::Bool if optional => {
            let options = [("true", "On"), ("false", "Off")];
            label = Some(form_row(ui, &caption, |ui| {
                Some(choice(ui, value, &field.key, &options, true))
            }));
        }
        FieldType::Bool => {
            let mut checked = value == "true";
            let before = checked;
            let label = form_row(ui, &caption, |ui| {
                // As wide as its box, which would otherwise be centred past the fields' edge.
                ui.spacing_mut().interact_size.y = ui.spacing().icon_width;
                let check = ui.add(egui::Checkbox::without_text(&mut checked));
                let on = checked;
                check.widget_info(|| {
                    egui::WidgetInfo::selected(egui::WidgetType::Checkbox, true, on, &caption)
                });
                Some(check)
            });
            // The caption is far from the box: a click on it counts too. It takes no focus,
            // which the label under it would give up again, and Tab would start over.
            let click = ui.interact(label.rect, label.id.with("caption"), Sense::CLICK);
            if click.clicked() {
                checked = !checked;
            }
            if checked != before {
                *value = checked.to_string();
            }
        }
        FieldType::Port | FieldType::Number => {
            label = Some(form_row(ui, &caption, |ui| {
                let response = focused(crate::text_menu::text_edit(
                    ui,
                    TextEdit::singleline(value)
                        .hint_text(if optional { "Default" } else { "" })
                        .desired_width(96.0),
                ));
                if response.changed() {
                    value.retain(|c| c.is_ascii_digit());
                    if field.ty == FieldType::Port {
                        value.truncate(5);
                    }
                }
                Some(response)
            }));
        }
        FieldType::Password => {
            form_row(ui, &caption, |ui| {
                let width = field_width(ui);
                Some(focused(crate::text_menu::text_edit_secret(
                    ui,
                    TextEdit::singleline(value)
                        .password(!show_secrets)
                        .desired_width(width),
                )))
            });
        }
        FieldType::File { .. } => {
            form_row(ui, &caption, |ui| {
                ui.horizontal(|ui| {
                    let width = field_width(ui) - button_room(ui, "Browse…");
                    let path = focused(crate::text_menu::text_edit(
                        ui,
                        TextEdit::singleline(value).desired_width(width),
                    ));
                    if ui.button("Browse…").clicked() {
                        action = FormAction::PickFile {
                            key: field.key.clone(),
                        };
                    }
                    Some(path)
                })
                .inner
            });
            if value == ":memory:" {
                field_note(ui, |ui| {
                    theme::hint(ui, "Kept in memory: it is empty at every connection.");
                });
            }
        }
        FieldType::Choice(options) => {
            let options: Vec<_> = options
                .iter()
                .map(|(v, l)| (v.as_str(), l.as_str()))
                .collect();
            label = Some(form_row(ui, &caption, |ui| {
                Some(choice(ui, value, &field.key, &options, optional))
            }));
        }
        FieldType::Text => {
            label = Some(form_row(ui, &caption, |ui| {
                let hint = match field.key.as_str() {
                    "ssh_jump_host" => "Optional",
                    "ssh_jump_user" => "Same as SSH user",
                    _ if optional => "Default",
                    _ => "",
                };
                let edit = TextEdit::singleline(value)
                    .hint_text(hint)
                    .desired_width(field_width(ui));
                Some(if field.secret && !show_secrets {
                    focused(crate::text_menu::text_edit_secret(ui, edit.password(true)))
                } else {
                    focused(crate::text_menu::text_edit(ui, edit))
                })
            }));
        }
    }
    // The caption of a property is its name on the server; the settings say what it does.
    if let Some(label) = label
        && let Some(property) = field.key.strip_prefix("property.")
        && let Some(setting) = sqlr_core::setting_def(&format!("drivers.{driver}.{property}"))
    {
        label.on_hover_text(setting.description);
    }
    action
}

/// A combo box over `(value, label)` options; an `optional` one starts with "Default", which
/// stores nothing.
fn choice(
    ui: &mut egui::Ui,
    value: &mut String,
    key: &str,
    options: &[(&str, &str)],
    optional: bool,
) -> egui::Response {
    let none = optional.then_some(("", "Default"));
    let options = || none.iter().chain(options);
    let selected = options()
        .find(|(v, _)| v == value)
        .map_or(value.as_str(), |(_, l)| *l)
        .to_string();
    egui::ComboBox::from_id_salt(("connection_form_choice", key))
        .selected_text(selected)
        .width(combo_width(ui))
        .show_ui(ui, |ui| {
            for (v, l) in options() {
                ui.selectable_value(value, v.to_string(), *l);
            }
        })
        .response
}

/// A line under a field, in its column; it wraps there.
fn field_note(ui: &mut egui::Ui, add: impl FnOnce(&mut egui::Ui)) {
    ui.horizontal(|ui| {
        ui.add_space(FORM_LABEL_WIDTH + Spacing::M);
        ui.vertical(|ui| ui.horizontal_wrapped(add));
    });
}

/// The URL box: pasting or typing a URL fills the fields it names.
fn url_box(ui: &mut egui::Ui, state: &mut FormState, manifest: &DriverManifest) -> FormAction {
    let mut action = FormAction::None;
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = Spacing::M;
        let label = ui
            .allocate_ui_with_layout(
                vec2(FORM_LABEL_WIDTH, ui.spacing().interact_size.y),
                egui::Layout::left_to_right(egui::Align::Center),
                |ui| {
                    ui.set_min_width(FORM_LABEL_WIDTH);
                    ui.label("URL")
                },
            )
            .inner;
        let hint = manifest.url_schemes.first().map_or_else(String::new, |s| {
            if manifest.default_port.is_some() {
                let service = manifest.fields.iter().any(|f| f.key == "service");
                let name = if service { "service" } else { "database" };
                format!("{s}://user@host:port/{name}")
            } else {
                format!("{s}:/path/to/file")
            }
        });
        let width = field_width(ui);
        let response = crate::text_menu::text_edit(
            ui,
            // The same box in every driver's form: typing goes on after the form switched.
            TextEdit::singleline(&mut state.url)
                .id(egui::Id::new("connection_url"))
                .hint_text(hint)
                .desired_width(width),
        )
        .labelled_by(label.id);
        if std::mem::take(&mut state.focus_first) {
            response.request_focus();
        }
        if response.changed() {
            let pasted = ui.input(|i| i.events.iter().any(|e| matches!(e, egui::Event::Paste(_))));
            if let Some(scheme) = state.apply_url(manifest, pasted) {
                action = FormAction::OtherDriver { scheme };
            }
        }
    });
    if let Some(name) = &state.missing_driver {
        field_note(ui, |ui| {
            let error = theme::palette(ui.ctx()).error;
            ui.colored_label(error, format!("The {name} driver is not installed."));
            if ui.link("Install it…").clicked() {
                action = FormAction::InstallDriver;
            }
        });
    } else if let Some(error) = &state.url_error {
        field_note(ui, |ui| {
            ui.colored_label(theme::palette(ui.ctx()).error, error);
        });
    } else {
        if state.url_password_moved {
            field_note(ui, |ui| {
                theme::hint(ui, "The password moved to the Password field");
            });
        }
        if !state.url_unused.is_empty() {
            let text = format!("Not used by this driver: {}", state.url_unused.join(", "));
            field_note(ui, |ui| {
                theme::hint(ui, &text);
            });
        }
    }
    action
}

fn color_picker(ui: &mut egui::Ui, color: &mut Option<[u8; 3]>) {
    ui.horizontal_wrapped(|ui| {
        if ui
            .selectable_label(color.is_none(), "None")
            .on_hover_text("No color")
            .clicked()
        {
            *color = None;
        }
        for (name, preset) in COLOR_PRESETS {
            if color_dot(ui, name, preset, *color == Some(preset)).clicked() {
                *color = Some(preset);
            }
        }
    });
}

/// A color to choose with one click, with a ring around the chosen one.
pub(crate) fn color_dot(
    ui: &mut egui::Ui,
    name: &str,
    rgb: [u8; 3],
    selected: bool,
) -> egui::Response {
    let (rect, response) = ui.allocate_exact_size(vec2(18.0, 18.0), Sense::click());
    let fill = Color32::from_rgb(rgb[0], rgb[1], rgb[2]);
    ui.painter().circle_filled(rect.center(), 7.0, fill);
    if selected || response.has_focus() {
        let ring = if selected {
            ui.visuals().strong_text_color()
        } else {
            crate::theme::palette(ui.ctx()).focus
        };
        ui.painter()
            .circle_stroke(rect.center(), 9.0, egui::Stroke::new(1.5, ring));
    }
    response.widget_info(|| {
        egui::WidgetInfo::selected(egui::WidgetType::RadioButton, true, selected, name)
    });
    response.on_hover_text(name)
}

/// Name, group and color, the three fields every driver has.
pub fn connection_identity(ui: &mut egui::Ui, state: &mut FormState, manifest: &DriverManifest) {
    let hint = state
        .suggested_name(manifest)
        .unwrap_or_else(|| "e.g. Development database".to_string());
    ui.vertical(|ui| {
        ui.spacing_mut().item_spacing.y = Spacing::M;
        form_row(ui, "Name", |ui| {
            Some(crate::text_menu::text_edit(
                ui,
                TextEdit::singleline(&mut state.name)
                    .hint_text(hint)
                    .desired_width(field_width(ui)),
            ))
        });
        form_row(ui, "Folder", |ui| {
            Some(crate::text_menu::text_edit(
                ui,
                TextEdit::singleline(&mut state.group)
                    .hint_text("Optional")
                    .desired_width(field_width(ui)),
            ))
        });
        form_row(ui, "Color", |ui| {
            color_picker(ui, &mut state.color);
            None
        });
    });
}

/// The driver-specific part of the form: the group tabs, the URL box, the fields and their
/// validation errors. The caller draws the identity rows and the action buttons.
pub fn connection_form_body(
    ui: &mut egui::Ui,
    state: &mut FormState,
    manifest: &DriverManifest,
) -> FormAction {
    let mut action = FormAction::None;

    // Several field groups become tabs (Main, SSH, TLS, Advanced, …).
    let groups = groups(manifest);
    if !groups.iter().any(|g| *g == state.tab) {
        state.tab = groups.first().map(|g| g.to_string()).unwrap_or_default();
    }
    if groups.len() > 1 {
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = Spacing::S;
            for group in &groups {
                if theme::dialog_tab(ui, state.tab == *group, group).clicked() {
                    state.tab = group.to_string();
                }
            }
        });
        theme::hairline(ui);
    }
    ui.add_space(Spacing::M);
    if !manifest.url_schemes.is_empty() && groups.first().is_none_or(|g| *g == state.tab) {
        action = url_box(ui, state, manifest);
        ui.add_space(Spacing::M);
    }
    let tab = state.tab.clone();
    // Without a URL box to focus: the first field still to fill.
    let focus = std::mem::take(&mut state.focus_first)
        .then(|| {
            manifest.fields.iter().find(|f| {
                f.group == tab
                    && !matches!(f.ty, FieldType::Bool | FieldType::Choice(_))
                    && state.field_value(f).is_empty()
            })
        })
        .flatten();
    let before = (!state.url.is_empty()).then(|| state.filled_values());
    ui.vertical(|ui| {
        ui.spacing_mut().item_spacing.y = Spacing::M;
        for field in manifest.fields.iter().filter(|f| f.group == tab) {
            if !is_shown(state, field) {
                continue;
            }
            let a = field_edit(
                ui,
                state,
                &manifest.id,
                field,
                focus.is_some_and(|f| f.key == field.key),
            );
            if a != FormAction::None {
                action = a;
            }
            if let Some(error) = state.wrong_value(field) {
                form_error(ui, &error);
            }
        }
    });

    // The box never names another server than the fields.
    if before.is_some_and(|before| before != state.filled_values()) {
        state.rebuild_url(manifest);
    }

    if tab == "Properties"
        && manifest
            .fields
            .iter()
            .any(|f| f.group == "Properties" && f.free_form)
    {
        let extras: Vec<_> = state
            .values
            .keys()
            .filter(|k| k.starts_with("property.") && !manifest.fields.iter().any(|f| f.key == **k))
            .cloned()
            .collect();
        ui.spacing_mut().item_spacing.y = Spacing::M;
        for key in extras {
            let name = key.trim_start_matches("property.").to_string();
            form_row(ui, &name, |ui| {
                let width = field_width(ui) - button_room(ui, "Remove");
                let value = state.values.get_mut(&key)?;
                let field = crate::text_edit(ui, TextEdit::singleline(value).desired_width(width));
                let remove = ui.button("Remove");
                remove.widget_info(|| {
                    egui::WidgetInfo::labeled(
                        egui::WidgetType::Button,
                        true,
                        format!("Remove {name}"),
                    )
                });
                if remove.clicked() {
                    state.values.remove(&key);
                }
                Some(field)
            });
        }
        form_row(ui, "Other property", |ui| {
            let width = (field_width(ui) - 120.0 - Spacing::M) / 2.0;
            let key = crate::text_edit(
                ui,
                // Its own id: it keeps the focus when a new row above moves it down.
                TextEdit::singleline(&mut state.property_key)
                    .id(egui::Id::new("connection_property_key"))
                    .hint_text("Property key")
                    .desired_width(width),
            );
            let value = crate::text_edit(
                ui,
                TextEdit::singleline(&mut state.property_value)
                    .hint_text("Property value")
                    .desired_width(width),
            );
            let named = !state.property_key.trim().is_empty();
            let add = ui.add_enabled(named, egui::Button::new("Add property"));
            // Enter in either field adds it too, and the next one can be typed at once.
            let entered = (key.lost_focus() || value.lost_focus())
                && ui.input(|i| i.key_pressed(egui::Key::Enter));
            if named && (add.clicked() || entered) {
                state.values.insert(
                    format!("property.{}", state.property_key.trim()),
                    std::mem::take(&mut state.property_value),
                );
                state.property_key.clear();
                key.request_focus();
            }
            None
        });
    }

    let secret = |f: &FieldSpec| f.secret && f.group == tab && is_shown(state, f);
    if manifest.fields.iter().any(secret) {
        ui.add_space(Spacing::S);
        form_row(ui, "", |ui| {
            ui.checkbox(&mut state.show_secrets, "Show secrets");
            None
        });
    }

    // Missing required fields are marked with "*" and named beside Save; a value that is
    // wrong as typed says so under its field, so a fresh form does not open on a wall of red.
    if tab == "Properties"
        && let Some(error) = state.wrong_properties(manifest)
    {
        ui.add_space(Spacing::M);
        form_error(ui, &error);
    }
    action
}

/// A red line in the column of the fields.
fn form_error(ui: &mut egui::Ui, message: &str) {
    ui.horizontal(|ui| {
        ui.add_space(FORM_LABEL_WIDTH + Spacing::M);
        ui.colored_label(theme::palette(ui.ctx()).error, message);
    });
}

/// The result of a connection test in one line, for a footer: a failure is told in full
/// above it ([`theme::error_message`]). True when the user stops a running test.
pub fn connection_form_status(ui: &mut egui::Ui, test: Option<&TestStatus>) -> bool {
    let palette = theme::palette(ui.ctx());
    let mut stop = false;
    match test {
        Some(TestStatus::Running) => {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label("Testing…");
                stop = ui.button("Stop").clicked();
            });
        }
        Some(TestStatus::Ok(version)) => {
            let text = egui::RichText::new(format!("Connected: {version}")).color(palette.success);
            ui.add(egui::Label::new(text).truncate());
        }
        Some(TestStatus::Failed(_)) => {
            let text = egui::RichText::new("Could not connect").color(palette.error);
            ui.add(egui::Label::new(text).truncate());
        }
        None => {}
    }
    stop
}

pub fn connection_form(
    ui: &mut egui::Ui,
    state: &mut FormState,
    manifest: &DriverManifest,
    test: Option<&TestStatus>,
) -> FormAction {
    connection_identity(ui, state, manifest);
    ui.add_space(Spacing::M);
    let mut action = connection_form_body(ui, state, manifest);
    let errors = state.validate(manifest);
    ui.add_space(Spacing::S);
    connection_form_status(ui, test);
    if let Some(TestStatus::Failed(message)) = test {
        theme::error_message(ui, message, 4);
    }

    ui.add_space(Spacing::L);
    ui.horizontal(|ui| {
        if ui.button("Test").clicked() {
            action = FormAction::Test;
        }
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            let save = theme::primary_button_state(ui.ctx(), errors.is_empty(), "Save");
            if ui.add_enabled(errors.is_empty(), save).clicked() {
                action = FormAction::Save;
            }
            if ui.button("Cancel").clicked() {
                action = FormAction::Cancel;
            }
            // Why Save is disabled, beside it.
            if let Some(reason) = errors.first() {
                theme::hint(ui, reason);
            }
        });
    });
    action
}
