//! The key-value widgets: key browser, value view and console.

use std::sync::Arc;

use egui::accesskit::Role;
use egui::{Event, Key, Modifiers, vec2};
use egui_kittest::Harness;
use egui_kittest::kittest::{NodeT, Queryable};
use sqlr_core::{KeyInfo, KeyType, KvEdit, KvPage, RespValue};
use sqlr_ui::theme::{self, Palette};
use sqlr_ui::{
    ConsoleState, KeyBrowserAction, KeyBrowserState, KeyList, KvViewAction, KvViewState, console,
    key_browser, key_value_view,
};

fn theme_apply(ctx: &egui::Context) {
    theme::apply(ctx, &Palette::dark(), 13.0);
}

// ----- key browser -----

struct Browser {
    state: KeyBrowserState,
    keys: Vec<KeyInfo>,
    more: bool,
    loading: bool,
    read_only: Option<&'static str>,
    actions: Vec<KeyBrowserAction>,
}

fn key(name: &str, ty: KeyType) -> KeyInfo {
    KeyInfo::new(name, ty)
}

fn browser(keys: Vec<KeyInfo>, more: bool) -> Harness<'static, Browser> {
    let app = Browser {
        state: KeyBrowserState::default(),
        keys,
        more,
        loading: false,
        read_only: None,
        actions: Vec::new(),
    };
    let mut h = Harness::builder()
        .with_size(vec2(420.0, 520.0))
        .with_step_dt(0.01)
        .build_ui_state(
            |ui, app: &mut Browser| {
                theme_apply(ui.ctx());
                let list = KeyList {
                    keys: &app.keys,
                    more: app.more,
                    loading: app.loading,
                    read_only: app.read_only,
                };
                if let Some(a) = key_browser(ui, &mut app.state, list, ":") {
                    app.actions.push(a);
                }
            },
            app,
        );
    h.run_steps(2);
    h
}

fn sample() -> Vec<KeyInfo> {
    vec![
        key("user:1", KeyType::Hash),
        key("user:2", KeyType::Hash),
        key("order:7", KeyType::List),
        key("plain", KeyType::String),
    ]
}

#[test]
fn key_browser_opens_a_key_from_the_empty_part_of_its_row() {
    let mut h = browser(sample(), false);
    let y = h.get_by_label("plain").rect().center().y;
    h.event(Event::PointerMoved(egui::pos2(350.0, y)));
    for pressed in [true, false] {
        h.event(Event::PointerButton {
            pos: egui::pos2(350.0, y),
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: Modifiers::NONE,
        });
        h.run_steps(2);
    }
    assert_eq!(
        h.state().actions,
        vec![KeyBrowserAction::Open(b"plain".to_vec())]
    );
}

#[test]
fn key_browser_groups_by_separator() {
    let mut h = browser(sample(), false);
    // Groups first, then the keys without a separator; leaves stay hidden until expanded.
    h.get_by_label("Expand user");
    h.get_by_label("Expand order");
    h.get_by_label("plain");
    assert!(h.query_by_label("1").is_none());
    h.get_by_label("Expand user").click();
    h.run_steps(2);
    h.get_by_label("Collapse user");
    h.get_by_label("1");
    h.get_by_label("2");
    assert!(h.query_by_label("7").is_none(), "order stays collapsed");

    h.get_by_label("1").click();
    h.run_steps(2);
    assert_eq!(
        h.state().actions,
        vec![KeyBrowserAction::Open(b"user:1".to_vec())]
    );
    h.get_by_label("plain").click();
    h.run_steps(2);
    assert_eq!(
        h.state().actions.last(),
        Some(&KeyBrowserAction::Open(b"plain".to_vec()))
    );
    // A group can be collapsed again.
    h.get_by_label("Collapse user").click();
    h.run_steps(2);
    assert!(h.query_by_label("2").is_none());
}

#[test]
fn key_browser_pattern_load_more_and_refresh() {
    let mut h = browser(sample(), true);
    h.get_by_role_and_label(Role::TextInput, "Key pattern")
        .focus();
    h.run_steps(2);
    h.get_by_role_and_label(Role::TextInput, "Key pattern")
        .type_text("user:*");
    h.run_steps(2);
    h.key_press(Key::Enter);
    h.run_steps(2);
    assert_eq!(
        h.state().actions,
        vec![KeyBrowserAction::SetPattern("user:*".into())]
    );
    h.get_by_label("Load more").click();
    h.run_steps(2);
    h.get_by_label("Refresh").click();
    h.run_steps(2);
    h.get_by_label("New key").click();
    h.run_steps(2);
    assert_eq!(
        h.state().actions[1..],
        [
            KeyBrowserAction::LoadMore,
            KeyBrowserAction::Refresh,
            KeyBrowserAction::NewKey
        ]
    );
}

#[test]
fn key_browser_moves_with_the_arrow_keys() {
    let mut h = browser(sample(), false);
    h.get_by_label("Expand order").click();
    h.run_steps(2);
    // From the group into its key, which opens as a click does.
    h.key_press(Key::ArrowDown);
    h.run_steps(2);
    assert_eq!(
        h.state().actions,
        vec![KeyBrowserAction::Open(b"order:7".to_vec())]
    );
    // Left goes to the group, left again closes it, right opens it.
    h.key_press(Key::ArrowLeft);
    h.run_steps(2);
    h.key_press(Key::ArrowLeft);
    h.run_steps(2);
    h.get_by_label("Expand order");
    h.key_press(Key::ArrowRight);
    h.run_steps(2);
    h.get_by_label("Collapse order");
    h.key_press(Key::End);
    h.run_steps(2);
    assert_eq!(
        h.state().actions.last(),
        Some(&KeyBrowserAction::Open(b"plain".to_vec()))
    );
    // Delete asks.
    h.key_press(Key::Delete);
    h.run_steps(2);
    h.get_by_label("Delete this key?");
}

#[test]
fn key_browser_says_why_it_is_empty() {
    let mut h = browser(Vec::new(), false);
    h.get_by_label("This database has no keys.");
    h.state_mut().state.pattern = "zz*".into();
    h.run_steps(2);
    h.get_by_label("No key matches the filter.");
    // Plain text is a prefix: it says so, and how to look inside the names.
    h.state_mut().state.pattern = "zz".into();
    h.run_steps(2);
    h.get_by_label("No key starts with \"zz\". *zz* looks for it anywhere in the name.");
    h.state_mut().more = true;
    h.run_steps(2);
    h.get_by_label("No key found so far. Load more goes on searching.");
    h.state_mut().loading = true;
    h.run_steps(2);
    h.get_by_label("Searching…");
    assert!(h.query_by_label("Load more").is_none());
}

#[test]
fn key_browser_read_only_neither_creates_nor_deletes() {
    let mut h = browser(sample(), false);
    h.state_mut().read_only = Some("The session is read-only");
    h.get_by_label("plain").click();
    h.run_steps(2);
    assert!(h.query_by_label("Delete 1 key").is_none());
    h.get_by_label("New key").click();
    h.key_press(Key::Delete);
    h.run_steps(2);
    assert_eq!(
        h.state().actions,
        vec![KeyBrowserAction::Open(b"plain".to_vec())]
    );
    assert!(h.query_by_label("Delete this key?").is_none());
}

/// The value view shows a key opened elsewhere (the explorer, a new key): the browser no
/// longer offers to delete the one clicked before.
#[test]
fn key_browser_selects_the_key_shown_and_no_other() {
    let mut h = browser(sample(), false);
    h.get_by_label("plain").click();
    h.run_steps(2);
    h.state_mut().state.show(b"user:1");
    h.run_steps(2);
    assert_eq!(
        h.state().state.selected.iter().collect::<Vec<_>>(),
        [b"user:1"]
    );
}

#[test]
fn key_browser_without_more_has_no_load_more() {
    let h = browser(sample(), false);
    assert!(h.query_by_label("Load more").is_none());
}

#[test]
fn key_browser_multi_select_delete_asks_first() {
    let mut h = browser(sample(), false);
    h.get_by_label("Expand user").click();
    h.run_steps(2);
    h.get_by_label("1").click();
    h.run_steps(2);
    h.get_by_label("2").click_modifiers(Modifiers::COMMAND);
    h.run_steps(2);
    h.state_mut().actions.clear();
    h.get_by_label("Delete 2 keys").click();
    h.run_steps(2);
    // Nothing is deleted until the confirmation says so.
    assert!(h.state().actions.is_empty());
    h.get_by_label("Cancel").click();
    h.run_steps(2);
    assert!(h.state().actions.is_empty());
    h.get_by_label("Delete 2 keys").click();
    h.run_steps(2);
    h.get_by_label("Delete").click();
    h.run_steps(2);
    assert_eq!(
        h.state().actions,
        vec![KeyBrowserAction::Delete(vec![
            b"user:1".to_vec(),
            b"user:2".to_vec()
        ])]
    );
}

#[test]
fn key_browser_shift_click_selects_a_range() {
    let keys = ["a", "b", "c", "d"]
        .map(|n| key(n, KeyType::String))
        .to_vec();
    let mut h = browser(keys, false);
    h.get_by_label("a").click();
    h.run_steps(2);
    h.get_by_label("c").click_modifiers(Modifiers::SHIFT);
    h.run_steps(2);
    h.get_by_label("Delete 3 keys");
}

#[test]
fn binary_key_names_show_escaped() {
    let keys = vec![KeyInfo::new(b"bin:\xff\x00".to_vec(), KeyType::String)];
    let mut h = browser(keys, false);
    h.get_by_label("Expand bin").click();
    h.run_steps(2);
    h.get_by_label("\\xff\\x00");
}

// ----- value view -----

struct View {
    state: KvViewState,
    key: KeyInfo,
    page: Option<KvPage>,
    read_only: Option<&'static str>,
    actions: Vec<KvViewAction>,
}

fn view(key: KeyInfo, page: Option<KvPage>) -> Harness<'static, View> {
    let app = View {
        state: KvViewState::default(),
        key,
        page,
        read_only: None,
        actions: Vec::new(),
    };
    let mut h = Harness::builder()
        .with_size(vec2(640.0, 520.0))
        .with_step_dt(0.01)
        .build_ui_state(
            |ui, app: &mut View| {
                theme_apply(ui.ctx());
                let page = app.page.as_ref();
                if let Some(a) = key_value_view(ui, &mut app.state, &app.key, page, app.read_only) {
                    app.actions.push(a);
                }
            },
            app,
        );
    h.run_steps(2);
    h
}

fn hash_view() -> Harness<'static, View> {
    view(
        key("h", KeyType::Hash),
        Some(KvPage::Hash {
            fields: vec![
                (b"a".to_vec(), b"1".to_vec()),
                (b"b".to_vec(), b"2".to_vec()),
            ],
            cursor: 0,
        }),
    )
}

#[test]
fn value_view_hash_edit_emits_action() {
    let mut h = hash_view();
    h.get_by_label("a");
    h.get_by_label("1");
    h.get_by_label("Edit a").click();
    h.run_steps(2);
    h.key_press_modifiers(Modifiers::COMMAND, Key::A);
    h.event(Event::Text("22".into()));
    h.run_steps(2);
    h.get_by_label("Save").click();
    h.run_steps(2);
    assert_eq!(
        h.state().actions,
        vec![KvViewAction::Edit(KvEdit::HashSet(
            b"a".to_vec(),
            b"22".to_vec()
        ))]
    );
}

fn edit_a(h: &mut Harness<'static, View>, text: &str) {
    h.get_by_label("Edit a").click();
    h.run_steps(2);
    h.key_press_modifiers(Modifiers::COMMAND, Key::A);
    h.event(Event::Text(text.into()));
    h.run_steps(2);
}

fn fields(pairs: &[(&str, &str)]) -> KvPage {
    KvPage::Hash {
        fields: pairs
            .iter()
            .map(|(f, v)| (f.as_bytes().to_vec(), v.as_bytes().to_vec()))
            .collect(),
        cursor: 0,
    }
}

#[test]
fn value_view_keeps_the_editor_until_the_value_is_saved() {
    let mut h = hash_view();
    edit_a(&mut h, "22");
    assert!(h.state().state.has_unsaved_edit());
    h.get_by_label("Save").click();
    h.run_steps(2);
    // Not saved yet (or refused by the server): what was typed is still there.
    h.get_by_label("Save");
    assert!(h.state().state.has_unsaved_edit());
    h.state_mut().page = Some(fields(&[("a", "22"), ("b", "2")]));
    h.run_steps(2);
    assert!(h.query_by_label("Save").is_none());
    assert!(!h.state().state.has_unsaved_edit());
    // An unchanged value is not written.
    h.get_by_label("Edit a").click();
    h.run_steps(2);
    assert!(!h.state().state.has_unsaved_edit());
    h.get_by_label("Save").click();
    h.run_steps(2);
    assert_eq!(h.state().actions.len(), 1);
    assert!(h.query_by_label("Save").is_none());
}

/// A reload while an element is edited may bring its field in another row: the edit goes to
/// the field, not to the row.
#[test]
fn value_view_edit_follows_its_field_through_a_reload() {
    let mut h = hash_view();
    edit_a(&mut h, "22");
    h.state_mut().page = Some(fields(&[("0", "x"), ("b", "2"), ("a", "1")]));
    h.run_steps(2);
    h.get_by_label("Save").click();
    h.run_steps(2);
    assert_eq!(
        h.state().actions,
        vec![KvViewAction::Edit(KvEdit::HashSet(
            b"a".to_vec(),
            b"22".to_vec()
        ))]
    );
    // The field is gone: the edit does not land on another one.
    let mut h = hash_view();
    edit_a(&mut h, "22");
    h.state_mut().page = Some(fields(&[("b", "2")]));
    h.run_steps(2);
    assert!(h.query_by_label("Save").is_none());
    h.get_by_label_contains("your edit was dropped");
}

#[test]
fn value_view_read_only_changes_nothing_and_says_so() {
    let mut h = hash_view();
    h.state_mut().read_only = Some("The session is read-only");
    h.run_steps(2);
    h.get_by_label("The session is read-only");
    for label in [
        "Edit a",
        "Remove a",
        "Add",
        "Rename",
        "Delete key",
        "Set TTL",
    ] {
        assert!(h.query_by_label(label).is_none(), "{label}");
    }
}

#[test]
fn value_view_a_wrong_score_keeps_what_was_typed() {
    let mut h = view(
        key("z", KeyType::ZSet),
        Some(KvPage::ZSet {
            members: vec![(b"m".to_vec(), 1.5)],
            start: 0,
            total: 1,
        }),
    );
    for (label, text) in [("New member", "n"), ("New score", "high")] {
        h.get_by_role_and_label(Role::TextInput, label).focus();
        h.run_steps(2);
        h.get_by_role_and_label(Role::TextInput, label)
            .type_text(text);
        h.run_steps(2);
    }
    // Enter in the last field adds, as the button does.
    h.key_press(Key::Enter);
    h.run_steps(2);
    h.get_by_label("The score must be a number");
    assert!(h.state().actions.is_empty());
    let member = h.get_by_role_and_label(Role::TextInput, "New member");
    let member = member.accesskit_node();
    assert_eq!(member.value().as_deref(), Some("n"));
}

/// The field opens with the name as it is, ready to be typed over.
#[test]
fn value_view_rename_starts_with_the_plain_name() {
    let mut h = view(key("user:1", KeyType::Hash), None);
    h.get_by_label("Rename").click();
    h.run_steps(2);
    let name = h.get_by_role_and_label(Role::TextInput, "New name");
    let name = name.accesskit_node();
    assert_eq!(name.value().as_deref(), Some("user:1"));
    assert!(name.is_focused());
    let mut h = view(key("two words", KeyType::Hash), None);
    h.get_by_label("Rename").click();
    h.run_steps(2);
    let name = h.get_by_role_and_label(Role::TextInput, "New name");
    let name = name.accesskit_node();
    assert_eq!(name.value().as_deref(), Some("\"two words\""));
}

#[test]
fn value_view_hash_delete_field_and_add_field() {
    let mut h = hash_view();
    h.get_by_label("Remove b").click();
    h.run_steps(2);
    assert_eq!(
        h.state().actions,
        vec![KvViewAction::Edit(KvEdit::HashDel(b"b".to_vec()))]
    );
    h.state_mut().actions.clear();
    h.get_by_role_and_label(Role::TextInput, "New field")
        .focus();
    h.run_steps(2);
    h.get_by_role_and_label(Role::TextInput, "New field")
        .type_text("c");
    h.get_by_role_and_label(Role::TextInput, "New value")
        .focus();
    h.run_steps(2);
    h.get_by_role_and_label(Role::TextInput, "New value")
        .type_text("3");
    h.run_steps(2);
    h.get_by_label("Add").click();
    h.run_steps(2);
    assert_eq!(
        h.state().actions,
        vec![KvViewAction::Edit(KvEdit::HashSet(
            b"c".to_vec(),
            b"3".to_vec()
        ))]
    );
}

#[test]
fn value_view_ttl_persist_rename_and_delete() {
    let info = KeyInfo {
        ttl_ms: Some(90_000),
        ..key("k", KeyType::String)
    };
    let mut h = view(
        info,
        Some(KvPage::String {
            bytes: b"hello".to_vec(),
            total_len: 5,
        }),
    );
    h.get_by_label("Persist").click();
    h.run_steps(2);
    h.get_by_role_and_label(Role::TextInput, "TTL").focus();
    h.run_steps(2);
    h.key_press_modifiers(Modifiers::COMMAND, Key::A);
    h.event(Event::Text("5m".into()));
    h.run_steps(2);
    h.get_by_label("Set TTL").click();
    h.run_steps(2);
    h.get_by_label("Rename").click();
    h.run_steps(2);
    // The field starts with the current name.
    h.get_by_role_and_label(Role::TextInput, "New name").focus();
    h.run_steps(2);
    h.key_press_modifiers(Modifiers::COMMAND, Key::A);
    h.event(Event::Text("k2".into()));
    h.run_steps(2);
    h.get_by_label("Rename to").click();
    h.run_steps(2);
    h.get_by_label("Delete key").click();
    h.run_steps(2);
    // The confirmation comes first.
    assert_eq!(h.state().actions.len(), 3);
    h.get_by_label("Delete").click();
    h.run_steps(2);
    h.get_by_label("Refresh").click();
    h.run_steps(2);
    assert_eq!(
        h.state().actions,
        vec![
            KvViewAction::Edit(KvEdit::Expire(None)),
            KvViewAction::Edit(KvEdit::Expire(Some(300_000))),
            KvViewAction::Edit(KvEdit::Rename(b"k2".to_vec())),
            KvViewAction::Edit(KvEdit::Delete),
            KvViewAction::Refresh,
        ]
    );
}

#[test]
fn value_view_string_edit_saves_text() {
    let mut h = view(
        key("k", KeyType::String),
        Some(KvPage::String {
            bytes: b"hello".to_vec(),
            total_len: 5,
        }),
    );
    h.get_by_role_and_label(Role::TextInput, "String value")
        .focus();
    h.run_steps(2);
    h.key_press_modifiers(Modifiers::COMMAND, Key::A);
    h.event(Event::Text("bye".into()));
    h.run_steps(2);
    h.get_by_label("Save").click();
    h.run_steps(2);
    assert_eq!(
        h.state().actions,
        vec![KvViewAction::Edit(KvEdit::SetString(b"bye".to_vec()))]
    );
}

#[test]
fn value_view_truncated_strings_load_more_and_are_not_editable() {
    let mut h = view(
        key("big", KeyType::String),
        Some(KvPage::String {
            bytes: vec![b'x'; 1000],
            total_len: 5_000_000,
        }),
    );
    // Saving a preview would cut the value: no editor, no Save.
    assert!(h.query_by_label("Save").is_none());
    assert!(
        h.query_by_role_and_label(Role::TextInput, "String value")
            .is_none()
    );
    h.get_by_label("Load more").click();
    h.run_steps(2);
    assert_eq!(h.state().actions, vec![KvViewAction::LoadMore]);
}

#[test]
fn value_view_binary_strings_show_hex() {
    let h = view(
        key("bin", KeyType::String),
        Some(KvPage::String {
            bytes: vec![0xff, 0x00, 0x41],
            total_len: 3,
        }),
    );
    h.get_by_label_contains("ff 00 41");
}

#[test]
fn value_view_collections_list_their_elements() {
    let h = view(
        key("l", KeyType::List),
        Some(KvPage::List {
            items: vec![b"x".to_vec(), b"y".to_vec()],
            start: 0,
            total: 2,
        }),
    );
    h.get_by_label("x");
    h.get_by_label("y");
    let h = view(
        key("z", KeyType::ZSet),
        Some(KvPage::ZSet {
            members: vec![(b"m".to_vec(), 1.5)],
            start: 0,
            total: 1,
        }),
    );
    h.get_by_label("m");
    h.get_by_label("1.5");
    let h = view(
        key("s", KeyType::Stream),
        Some(KvPage::Stream {
            entries: vec![("1-0".into(), vec![(b"k".to_vec(), b"v".to_vec())])],
            next: None,
            total: 1,
        }),
    );
    h.get_by_label("1-0");
    h.get_by_label("k=v");
}

#[test]
fn value_view_module_types_say_use_the_console() {
    let h = view(key("j", KeyType::Json), None);
    h.get_by_label_contains("console");
}

#[test]
fn value_view_list_load_more() {
    let mut h = view(
        key("l", KeyType::List),
        Some(KvPage::List {
            items: vec![b"x".to_vec()],
            start: 0,
            total: 400,
        }),
    );
    h.get_by_label("Load more").click();
    h.run_steps(2);
    assert_eq!(h.state().actions, vec![KvViewAction::LoadMore]);
}

// ----- console -----

struct Console {
    state: ConsoleState,
    output: Vec<Arc<(String, RespValue)>>,
    lines: Vec<String>,
}

fn console_harness(
    history: &[&str],
    output: Vec<(String, RespValue)>,
) -> Harness<'static, Console> {
    let mut state = ConsoleState::default();
    state.history = Arc::new(history.iter().map(|h| h.to_string()).collect());
    let app = Console {
        state,
        output: output.into_iter().map(Arc::new).collect(),
        lines: Vec::new(),
    };
    let mut h = Harness::builder()
        .with_size(vec2(600.0, 400.0))
        .with_step_dt(0.01)
        .build_ui_state(
            |ui, app: &mut Console| {
                theme_apply(ui.ctx());
                if let Some(line) = console(ui, &mut app.state, &app.output) {
                    app.lines.push(line);
                }
            },
            app,
        );
    h.run_steps(3);
    h
}

#[test]
fn console_input_stays_at_the_bottom_when_output_changes() {
    let mut h = console_harness(&[], Vec::new());
    let empty = h
        .get_by_role_and_label(Role::TextInput, "Console input")
        .rect();
    assert!(
        empty.top() > 300.0,
        "the empty console keeps its input at the bottom: {empty:?}"
    );
    assert!(
        empty.bottom() < 380.0,
        "the input leaves room below it: {empty:?}"
    );
    h.state_mut()
        .output
        .push(Arc::new(("PING".into(), RespValue::Simple("PONG".into()))));
    h.run_steps(3);
    let populated = h
        .get_by_role_and_label(Role::TextInput, "Console input")
        .rect();
    assert_eq!(empty, populated, "output must not move the command input");
    h.state_mut()
        .output
        .extend((0..200).map(|i| Arc::new((format!("GET key:{i}"), RespValue::Nil))));
    h.run_steps(3);
    assert_eq!(
        empty,
        h.get_by_role_and_label(Role::TextInput, "Console input")
            .rect()
    );
    h.state_mut().output.clear();
    h.run_steps(3);
    assert_eq!(
        empty,
        h.get_by_role_and_label(Role::TextInput, "Console input")
            .rect()
    );
}

#[test]
fn console_run_button_submits_the_input_and_restores_focus() {
    let mut h = console_harness(&[], Vec::new());
    h.get_by_role_and_label(Role::TextInput, "Console input")
        .type_text("PING");
    h.run_steps(2);
    h.get_by_label("Run command").click();
    h.run_steps(2);
    assert_eq!(h.state().lines, ["PING"]);
    assert!(h.state().state.input.is_empty());
    h.get_by_role_and_label(Role::TextInput, "Console input")
        .type_text("DBSIZE");
    h.run_steps(2);
    h.key_press(Key::Enter);
    h.run_steps(2);
    assert_eq!(h.state().lines, ["PING", "DBSIZE"]);
}

#[test]
fn console_history_navigation() {
    let mut h = console_harness(&["GET a", "SET b 1"], Vec::new());
    h.key_press(Key::ArrowUp);
    h.run_steps(2);
    assert_eq!(h.state().state.input, "SET b 1");
    h.key_press(Key::ArrowUp);
    h.run_steps(2);
    assert_eq!(h.state().state.input, "GET a");
    h.key_press(Key::ArrowUp);
    h.run_steps(2);
    assert_eq!(h.state().state.input, "GET a", "stops at the oldest");
    h.key_press(Key::ArrowDown);
    h.run_steps(2);
    assert_eq!(h.state().state.input, "SET b 1");
    h.key_press(Key::ArrowDown);
    h.run_steps(2);
    assert_eq!(h.state().state.input, "", "back to what was being typed");
}

#[test]
fn console_history_keeps_the_draft() {
    let mut h = console_harness(&["GET a"], Vec::new());
    h.get_by_role_and_label(Role::TextInput, "Console input")
        .type_text("DEL");
    h.run_steps(2);
    // DEL opens the completion popup, where the arrows move the selection: close it first.
    h.key_press(Key::Escape);
    h.run_steps(2);
    h.key_press(Key::ArrowUp);
    h.run_steps(2);
    assert_eq!(h.state().state.input, "GET a");
    h.key_press(Key::ArrowDown);
    h.run_steps(2);
    assert_eq!(h.state().state.input, "DEL");
}

#[test]
fn escape_leaves_the_keyboard_to_the_console() {
    let mut h = console_harness(&[], Vec::new());
    let input = |h: &Harness<'static, Console>| {
        h.get_by_role_and_label(Role::TextInput, "Console input")
            .is_focused()
    };
    h.get_by_role_and_label(Role::TextInput, "Console input")
        .type_text("zz");
    h.run_steps(2);
    for _ in 0..2 {
        h.key_press(Key::Escape);
        h.run_steps(2);
        assert!(input(&h));
    }
}

#[test]
fn console_enter_returns_the_line_and_clears_the_input() {
    let mut h = console_harness(&[], Vec::new());
    h.get_by_role_and_label(Role::TextInput, "Console input")
        .type_text("PING");
    h.run_steps(2);
    h.key_press(Key::Enter);
    h.run_steps(2);
    assert_eq!(h.state().lines, vec!["PING".to_string()]);
    assert_eq!(h.state().state.input, "");
    // An empty line returns nothing.
    h.key_press(Key::Enter);
    h.run_steps(2);
    assert_eq!(h.state().lines.len(), 1);
}

#[test]
fn console_tab_completes_the_command() {
    let mut h = console_harness(&[], Vec::new());
    h.get_by_role_and_label(Role::TextInput, "Console input")
        .type_text("get");
    h.run_steps(2);
    h.key_press(Key::Tab);
    h.run_steps(2);
    assert_eq!(h.state().state.input, "GET ");
}

#[test]
fn console_arrows_move_the_completion_selection() {
    let mut h = console_harness(&[], Vec::new());
    h.get_by_role_and_label(Role::TextInput, "Console input")
        .type_text("get");
    h.run_steps(2);
    h.key_press(Key::ArrowDown);
    h.run_steps(2);
    h.key_press(Key::Tab);
    h.run_steps(2);
    assert_eq!(h.state().state.input, "GETBIT ");
}

#[test]
fn console_click_completes_the_command() {
    let mut h = console_harness(&[], Vec::new());
    h.get_by_role_and_label(Role::TextInput, "Console input")
        .type_text("get");
    h.run_steps(2);
    h.get_by_label_contains("GETBIT").click();
    h.run_steps(2);
    assert_eq!(h.state().state.input, "GETBIT ");
}

#[test]
fn console_enter_completes_a_partial_command_then_runs_it() {
    let mut h = console_harness(&[], Vec::new());
    h.get_by_role_and_label(Role::TextInput, "Console input")
        .type_text("pin");
    h.run_steps(2);
    h.key_press(Key::Enter);
    h.run_steps(2);
    assert_eq!(h.state().state.input, "PING ");
    assert!(h.state().lines.is_empty());
    h.key_press(Key::Enter);
    h.run_steps(2);
    assert_eq!(h.state().lines, vec!["PING".to_string()]);
}

#[test]
fn console_subcommands_complete_after_the_command() {
    let mut h = console_harness(&[], Vec::new());
    h.get_by_role_and_label(Role::TextInput, "Console input")
        .type_text("CONFIG g");
    h.run_steps(2);
    h.key_press(Key::Tab);
    h.run_steps(2);
    assert_eq!(h.state().state.input, "CONFIG GET ");
}

#[test]
fn console_ctrl_space_opens_subcommands_on_an_empty_prefix() {
    let mut h = console_harness(&[], Vec::new());
    h.get_by_role_and_label(Role::TextInput, "Console input")
        .type_text("CONFIG ");
    h.run_steps(2);
    h.key_press_modifiers(Modifiers::CTRL, Key::Space);
    h.run_steps(2);
    h.key_press(Key::Tab);
    h.run_steps(2);
    assert_eq!(h.state().state.input, "CONFIG GET ");
}

#[test]
fn console_renders_replies_by_resp_type() {
    let output = vec![
        ("DBSIZE".to_string(), RespValue::Int(5)),
        ("GET missing".to_string(), RespValue::Nil),
        ("GET k".to_string(), RespValue::Bulk(b"v".to_vec())),
        (
            "BAD".to_string(),
            RespValue::Error("ERR unknown command".into()),
        ),
        ("SET k v".to_string(), RespValue::Simple("OK".into())),
        (
            "LRANGE l 0 -1".to_string(),
            RespValue::Array(vec![
                RespValue::Bulk(b"x".to_vec()),
                RespValue::Bulk(b"y".to_vec()),
            ]),
        ),
    ];
    let mut h = console_harness(&[], output);
    h.set_size(vec2(600.0, 600.0));
    h.run_steps(3);
    h.get_by_label("(integer) 5");
    h.get_by_label("(nil)");
    h.get_by_label("\"v\"");
    h.get_by_label("(error) ERR unknown command");
    h.get_by_label("OK");
    h.get_by_label("1) \"x\"");
    h.get_by_label("2) \"y\"");
    h.get_by_label_contains("DBSIZE");
}

#[test]
fn renaming_a_binary_key_keeps_its_bytes() {
    let info = key("placeholder", KeyType::String);
    let info = KeyInfo {
        name: b"a\xffb".to_vec(),
        ..info
    };
    let page = Some(KvPage::String {
        bytes: b"v".to_vec(),
        total_len: 1,
    });
    let mut h = view(info, page);
    h.get_by_label("Rename").click();
    h.run_steps(2);
    // Unchanged: the name is prefilled in its escaped form and no rename is emitted.
    h.get_by_label("Rename to").click();
    h.run_steps(2);
    assert!(h.state().actions.is_empty(), "{:?}", h.state().actions);
    // Changing the text after the binary part keeps the 0xff byte.
    h.get_by_label("Rename").click();
    h.run_steps(2);
    h.get_by_role_and_label(Role::TextInput, "New name").focus();
    h.run_steps(2);
    h.key_press_modifiers(Modifiers::COMMAND, Key::A);
    h.event(Event::Text("\"a\\xffc\"".into()));
    h.run_steps(2);
    h.get_by_label("Rename to").click();
    h.run_steps(2);
    assert_eq!(
        h.state().actions,
        vec![KvViewAction::Edit(KvEdit::Rename(b"a\xffc".to_vec()))]
    );
}

#[test]
fn list_remove_names_the_index_and_the_value() {
    let mut h = view(
        key("l", KeyType::List),
        Some(KvPage::List {
            items: vec![b"x".to_vec(), b"a".to_vec(), b"x".to_vec()],
            start: 0,
            total: 3,
        }),
    );
    h.get_by_label("Remove 2").click();
    h.run_steps(2);
    assert_eq!(
        h.state().actions,
        vec![KvViewAction::Edit(KvEdit::ListRem {
            index: 2,
            value: b"x".to_vec()
        })]
    );
}

#[test]
fn selection_follows_the_key_list() {
    let mut h = browser(sample(), false);
    h.get_by_label("plain").click();
    h.run_steps(2);
    h.get_by_label("Delete 1 key");
    // The key is gone from the list (deleted elsewhere): nothing is selected any more.
    h.state_mut().keys.retain(|k| k.name != b"plain");
    h.run_steps(3);
    assert!(h.state().state.selected.is_empty());
    assert!(h.query_by_label("Delete 1 key").is_none());
}

#[test]
fn a_new_pattern_clears_the_selection() {
    let mut h = browser(sample(), false);
    h.get_by_label("plain").click();
    h.run_steps(2);
    assert_eq!(h.state().state.selected.len(), 1);
    h.get_by_role_and_label(Role::TextInput, "Key pattern")
        .focus();
    h.run_steps(2);
    h.get_by_role_and_label(Role::TextInput, "Key pattern")
        .type_text("order:*");
    h.run_steps(2);
    h.key_press(Key::Enter);
    h.run_steps(2);
    assert!(h.state().state.selected.is_empty());
}
