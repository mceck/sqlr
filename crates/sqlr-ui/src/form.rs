//! Manifest-driven connection form.

use std::collections::BTreeMap;
use std::fmt;

use egui::{Color32, Sense, TextEdit, vec2};
use sqlr_core::{
    ConnectionConfig, DriverManifest, FieldSpec, FieldType, Secrets, UrlError,
    parse_connection_url, redact_url, split_url_secrets,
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
    /// The URL box; a URL holding a password is replaced by its redacted form.
    pub url: String,
    pub url_error: Option<String>,
    /// The password of the entered URL went to the Password field.
    url_password_moved: bool,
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
            url: String::new(),
            url_error: None,
            url_password_moved: false,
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
            let value = self.field_value(field).trim();
            if value.is_empty() {
                // The engine opens no tunnel without them.
                let ssh =
                    matches!(field.key.as_str(), "ssh_host" | "ssh_user") && is_shown(self, field);
                if field.required || ssh {
                    errors.push(format!("{} is required", field.label));
                }
            } else {
                match &field.ty {
                    FieldType::Port if !is_port_valid(value) => {
                        errors.push(format!("{} must be 1–65535", field.label));
                    }
                    FieldType::Number if value.parse::<u64>().is_err() => {
                        errors.push(format!("{} must be a whole number", field.label));
                    }
                    FieldType::Choice(options) if !options.iter().any(|(v, _)| v == value) => {
                        errors.push(format!("{} has an unknown value", field.label));
                    }
                    _ => {}
                }
            }
        }
        // Last: filling the fields above usually names the connection too.
        if self.name.trim().is_empty() && self.suggested_name(manifest).is_none() {
            errors.push("Name is required".to_string());
        }
        let properties = self
            .values
            .iter()
            .filter(|(k, v)| k.starts_with("property.") && !v.is_empty())
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        if let Err(error) = sqlr_core::validate_driver_properties(&manifest.fields, &properties) {
            errors.push(error.to_string());
        }
        errors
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

    /// The name a connection without one is saved under: `database@host`, or the file's
    /// name for a file database.
    pub fn suggested_name(&self, manifest: &DriverManifest) -> Option<String> {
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
            return std::path::Path::new(path)
                .file_stem()
                .map(|s| s.to_string_lossy().into_owned());
        }
        match (value("database"), value("host")) {
            (Some(database), Some(host)) => Some(format!("{database}@{host}")),
            (None, Some(host)) => Some(host.to_string()),
            _ => None,
        }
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

    /// The URL behind the last [`FormAction::OtherDriver`].
    pub fn take_other_url(&mut self) -> Option<String> {
        self.other_url.take()
    }

    /// Enters `url` as if it had been pasted into the URL box.
    pub fn enter_url(&mut self, url: String, manifest: &DriverManifest) {
        self.url = url;
        self.apply_url(manifest, true);
    }

    /// Fills the fields from `self.url`, or sets `url_error`. `pasted`: the URL came whole,
    /// so a password-like parameter is complete too. Returns the scheme of a URL that
    /// belongs to another driver.
    fn apply_url(&mut self, manifest: &DriverManifest, pasted: bool) -> Option<String> {
        self.url_error = None;
        self.url_password_moved = false;
        self.other_url = None;
        let mut text = self.url.trim().to_string();
        if text.is_empty() {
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
            self.url = redact_url(&text);
            self.url_error = Some(format!(
                "This connection takes {} URLs",
                schemes.join(" or ")
            ));
            self.other_url = Some(text);
            return Some(scheme);
        }
        // A password typed as a parameter is not complete at its first character.
        if (pasted || !text.contains('?'))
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
            Ok(url) => url.apply(manifest, &mut self.values),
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
    field: &FieldSpec,
    focus: bool,
) -> FormAction {
    let caption = if field.required || matches!(field.key.as_str(), "ssh_host" | "ssh_user") {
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
    let focused = |response: egui::Response| {
        if focus {
            response.request_focus();
        }
        response
    };
    match &field.ty {
        FieldType::Bool => {
            let mut checked = value == "true";
            let before = checked;
            let label = form_row(ui, &caption, |ui| {
                let check = ui.add(egui::Checkbox::without_text(&mut checked));
                let on = checked;
                check.widget_info(|| {
                    egui::WidgetInfo::selected(egui::WidgetType::Checkbox, true, on, &caption)
                });
                Some(check)
            });
            // The caption is far from the box: a click on it counts too.
            if label.interact(Sense::click()).clicked() {
                checked = !checked;
            }
            if checked != before {
                *value = checked.to_string();
            }
        }
        FieldType::Port | FieldType::Number => {
            form_row(ui, &caption, |ui| {
                let response = focused(crate::text_menu::text_edit(
                    ui,
                    TextEdit::singleline(value).desired_width(96.0),
                ));
                if response.changed() {
                    value.retain(|c| c.is_ascii_digit());
                    if field.ty == FieldType::Port {
                        value.truncate(5);
                    }
                }
                Some(response)
            });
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
                    let width = field_width(ui);
                    let path = focused(crate::text_menu::text_edit(
                        ui,
                        TextEdit::singleline(value).desired_width(width - 88.0),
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
        }
        FieldType::Choice(options) => {
            form_row(ui, &caption, |ui| {
                let selected = options
                    .iter()
                    .find(|(v, _)| v == value)
                    .map_or(value.as_str(), |(_, l)| l.as_str())
                    .to_string();
                let combo = egui::ComboBox::from_id_salt(("connection_form_choice", &field.key))
                    .selected_text(selected)
                    .width(field_width(ui) - 8.0)
                    .show_ui(ui, |ui| {
                        for (v, l) in options {
                            ui.selectable_value(value, v.clone(), l);
                        }
                    });
                Some(combo.response)
            });
        }
        FieldType::Text => {
            form_row(ui, &caption, |ui| {
                let edit = TextEdit::singleline(value).desired_width(field_width(ui));
                Some(if field.secret && !show_secrets {
                    focused(crate::text_menu::text_edit_secret(ui, edit.password(true)))
                } else {
                    focused(crate::text_menu::text_edit(ui, edit))
                })
            });
        }
    }
    action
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
                format!("{s}://user@host:port/database")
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
    let note = |ui: &mut egui::Ui, add: &mut dyn FnMut(&mut egui::Ui)| {
        ui.horizontal(|ui| {
            ui.add_space(FORM_LABEL_WIDTH + Spacing::M);
            add(ui);
        });
    };
    if let Some(error) = &state.url_error {
        note(ui, &mut |ui| {
            ui.colored_label(theme::palette(ui.ctx()).error, error);
        });
    } else if state.url_password_moved {
        note(ui, &mut |ui| {
            theme::hint(ui, "The password moved to the Password field");
        });
    }
    action
}

fn color_picker(ui: &mut egui::Ui, color: &mut Option<[u8; 3]>) {
    ui.horizontal(|ui| {
        if ui
            .selectable_label(color.is_none(), "None")
            .on_hover_text("No color")
            .clicked()
        {
            *color = None;
        }
        for (name, preset) in COLOR_PRESETS {
            let (rect, response) = ui.allocate_exact_size(vec2(18.0, 18.0), Sense::click());
            let fill = Color32::from_rgb(preset[0], preset[1], preset[2]);
            ui.painter().circle_filled(rect.center(), 7.0, fill);
            if *color == Some(preset) {
                ui.painter().circle_stroke(
                    rect.center(),
                    9.0,
                    egui::Stroke::new(1.5, ui.visuals().strong_text_color()),
                );
            }
            let selected = *color == Some(preset);
            response.widget_info(|| {
                egui::WidgetInfo::selected(egui::WidgetType::RadioButton, true, selected, name)
            });
            if response.on_hover_text(name).clicked() {
                *color = Some(preset);
            }
        }
    });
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
    ui.vertical(|ui| {
        ui.spacing_mut().item_spacing.y = Spacing::M;
        for field in manifest.fields.iter().filter(|f| f.group == tab) {
            if !is_shown(state, field) {
                continue;
            }
            let a = field_edit(ui, state, field, focus.is_some_and(|f| f.key == field.key));
            if a != FormAction::None {
                action = a;
            }
        }
    });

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
        for key in extras {
            ui.horizontal(|ui| {
                ui.label(key.trim_start_matches("property."));
                if let Some(value) = state.values.get_mut(&key) {
                    crate::text_edit(ui, TextEdit::singleline(value));
                }
                if ui.small_button("Remove").clicked() {
                    state.values.remove(&key);
                }
            });
        }
        ui.horizontal(|ui| {
            crate::text_edit(
                ui,
                TextEdit::singleline(&mut state.property_key).hint_text("Property key"),
            );
            crate::text_edit(
                ui,
                TextEdit::singleline(&mut state.property_value).hint_text("Property value"),
            );
            if ui
                .add_enabled(
                    !state.property_key.trim().is_empty(),
                    egui::Button::new("Add property"),
                )
                .clicked()
            {
                state.values.insert(
                    format!("property.{}", state.property_key.trim()),
                    std::mem::take(&mut state.property_value),
                );
                state.property_key.clear();
            }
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

    // Missing required fields are marked with "*" and named beside Save; only values that
    // are wrong as typed are listed here, so a fresh form does not open on a wall of red.
    let errors: Vec<String> = state
        .validate(manifest)
        .into_iter()
        .filter(|e| !e.ends_with(" is required"))
        .collect();
    if !errors.is_empty() {
        ui.add_space(Spacing::M);
        let error = theme::palette(ui.ctx()).error;
        for message in &errors {
            ui.horizontal(|ui| {
                ui.add_space(FORM_LABEL_WIDTH + Spacing::M);
                ui.colored_label(error, message);
            });
        }
    }
    action
}

/// "Testing…", the server version or the failure of the last connection test.
pub fn connection_form_status(ui: &mut egui::Ui, test: Option<&TestStatus>) {
    let palette = theme::palette(ui.ctx());
    match test {
        Some(TestStatus::Running) => {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label("Testing…");
            });
        }
        Some(TestStatus::Ok(version)) => {
            ui.colored_label(palette.success, format!("Connected: {version}"));
        }
        Some(TestStatus::Failed(message)) => {
            ui.colored_label(palette.error, message);
        }
        None => {}
    }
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
