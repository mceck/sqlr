//! Where a tab sits and what it is called: renaming it, giving it a group or a window of its
//! own.
use std::collections::HashMap;

use egui_dock::{DockState, Node, NodeIndex, Split, TabPath, Tree};

use crate::app::SqlrApp;
use crate::tabs::QueryTab;
use sqlr_ui::theme::{self, icons};

/// The longest name a tab takes: more would fill the strip.
const MAX_NAME: usize = 80;

/// The groups of the main window as written with the open tabs. A tab is its index in the
/// saved list, and its key once restored.
#[derive(Clone, Debug, PartialEq, Hash, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum SavedLayout {
    Group {
        tabs: Vec<usize>,
        /// The tab in front.
        active: Option<usize>,
    },
    Split {
        /// The second part is below the first, not beside it.
        down: bool,
        /// What the first part takes, in hundredths.
        percent: u8,
        first: Box<SavedLayout>,
        second: Box<SavedLayout>,
    },
}

impl SavedLayout {
    /// The arrangement of the main window, with the tabs `index` knows.
    pub(crate) fn of(
        dock: &DockState<QueryTab>,
        index: &dyn Fn(&QueryTab) -> Option<usize>,
    ) -> Option<Self> {
        let tree = dock.main_surface();
        (!tree.is_empty())
            .then(|| Self::of_node(tree, NodeIndex::root(), index))
            .flatten()
    }

    fn of_node(
        tree: &Tree<QueryTab>,
        at: NodeIndex,
        index: &dyn Fn(&QueryTab) -> Option<usize>,
    ) -> Option<Self> {
        let (down, split) = match &tree[at] {
            Node::Empty => return None,
            Node::Leaf(leaf) => {
                let tabs: Vec<usize> = leaf.tabs.iter().filter_map(index).collect();
                let active = leaf.tabs.get(leaf.active.0).and_then(index);
                return (!tabs.is_empty()).then_some(Self::Group { tabs, active });
            }
            Node::Vertical(split) => (true, split),
            Node::Horizontal(split) => (false, split),
        };
        Self::split(
            down,
            (split.fraction * 100.0).round().clamp(5.0, 95.0) as u8,
            Self::of_node(tree, at.left(), index),
            Self::of_node(tree, at.right(), index),
        )
    }

    /// Two parts side by side, or the one there is.
    fn split(down: bool, percent: u8, first: Option<Self>, second: Option<Self>) -> Option<Self> {
        match (first, second) {
            (Some(first), Some(second)) => Some(Self::Split {
                down,
                percent,
                first: Box::new(first),
                second: Box::new(second),
            }),
            (one, other) => one.or(other),
        }
    }

    /// The same arrangement of the tabs that came back, each by its key.
    pub(crate) fn with_keys(self, keys: &[Option<u64>]) -> Option<Self> {
        let key = |i: usize| keys.get(i).copied().flatten().map(|k| k as usize);
        match self {
            Self::Group { tabs, active } => {
                let tabs: Vec<usize> = tabs.into_iter().filter_map(key).collect();
                let active = active.and_then(key);
                (!tabs.is_empty()).then_some(Self::Group { tabs, active })
            }
            Self::Split {
                down,
                percent,
                first,
                second,
            } => Self::split(
                down,
                percent.clamp(5, 95),
                first.with_keys(keys),
                second.with_keys(keys),
            ),
        }
    }

    /// Arranges the tabs of `dock`, which sit in one group, by key. A tab this arrangement
    /// does not name (it was in a window of its own) goes to the first group.
    pub(crate) fn apply(&self, dock: &mut DockState<QueryTab>) {
        let old = std::mem::replace(dock, DockState::new(Vec::new()));
        let mut order = Vec::new();
        let mut tabs = HashMap::new();
        for tab in into_tabs(old) {
            order.push(tab.key);
            tabs.insert(tab.key, tab);
        }
        let mut named = Vec::new();
        self.keys(&mut named);
        let mut first = self.first_group(&mut tabs);
        for key in order.iter().filter(|k| !named.contains(k)) {
            first.extend(tabs.remove(key));
        }
        *dock = DockState::new(first);
        self.place(dock.main_surface_mut(), NodeIndex::root(), &mut tabs);
    }

    fn keys(&self, keys: &mut Vec<u64>) {
        match self {
            Self::Group { tabs, .. } => keys.extend(tabs.iter().map(|t| *t as u64)),
            Self::Split { first, second, .. } => {
                first.keys(keys);
                second.keys(keys);
            }
        }
    }

    /// Takes the tabs of the top left group out of `tabs`.
    fn first_group(&self, tabs: &mut HashMap<u64, QueryTab>) -> Vec<QueryTab> {
        match self {
            Self::Group { tabs: keys, .. } => keys
                .iter()
                .filter_map(|k| tabs.remove(&(*k as u64)))
                .collect(),
            Self::Split { first, .. } => first.first_group(tabs),
        }
    }

    /// Splits the group at `at`, which already holds this layout's first one.
    fn place(&self, tree: &mut Tree<QueryTab>, at: NodeIndex, tabs: &mut HashMap<u64, QueryTab>) {
        match self {
            Self::Group { active, .. } => {
                if let Some(leaf) = tree[at].get_leaf_mut()
                    && let Some(i) = leaf
                        .tabs
                        .iter()
                        .position(|t| Some(t.key as usize) == *active)
                {
                    leaf.active = egui_dock::TabIndex(i);
                }
            }
            Self::Split {
                down,
                percent,
                first,
                second,
            } => {
                let side = if *down { Split::Below } else { Split::Right };
                let group = Node::leaf_with(second.first_group(tabs));
                let [a, b] = tree.split(at, side, f32::from(*percent) / 100.0, group);
                first.place(tree, a, tabs);
                second.place(tree, b, tabs);
            }
        }
    }
}

/// Every tab of `dock`, out of its groups.
fn into_tabs(mut dock: DockState<QueryTab>) -> Vec<QueryTab> {
    let mut tabs = Vec::new();
    for (_, leaf) in dock.iter_leaves_mut() {
        tabs.append(&mut leaf.tabs);
    }
    tabs
}

/// The "Rename tab" dialog: the name typed so far.
pub(crate) struct TabRename {
    key: u64,
    name: String,
    /// The field took the keyboard when the dialog opened.
    focused: bool,
}

impl SqlrApp {
    fn tab_path(&self, key: u64) -> Option<TabPath> {
        self.dock.find_tab_from(|t| t.key == key)
    }

    pub(crate) fn start_tab_rename(&mut self, key: u64) {
        self.tab_rename = self.tab(key).map(|tab| TabRename {
            key,
            name: tab.title.clone(),
            focused: false,
        });
    }

    /// The "Rename tab" dialog, while it is open.
    pub(crate) fn tab_rename_ui(&mut self, ctx: &egui::Context) {
        let Some(mut rename) = self.tab_rename.take() else {
            return;
        };
        let response = theme::Dialog::new("rename_tab", icons::EDIT, "Rename tab")
            .width(400.0)
            .show(ctx, |d| {
                d.body(|ui| {
                    let label = ui.label("Name");
                    let field = sqlr_ui::text_edit(
                        ui,
                        egui::TextEdit::singleline(&mut rename.name)
                            .char_limit(MAX_NAME)
                            .desired_width(f32::INFINITY),
                    )
                    .labelled_by(label.id);
                    if !std::mem::replace(&mut rename.focused, true) {
                        sqlr_ui::focus_and_select(&field, &rename.name);
                    }
                });
                d.footer(|f| {
                    let blocked = rename
                        .name
                        .trim()
                        .is_empty()
                        .then_some("Give the tab a name");
                    let done = f.primary("Rename", blocked);
                    f.cancel();
                    done
                })
            });
        if response.inner {
            if let Some(tab) = self.tab(rename.key) {
                tab.title = rename.name.trim().to_string();
            }
        } else if !response.closed {
            self.tab_rename = Some(rename);
        }
    }

    /// Moves a tab to a new group beside its own. The last tab of a group stays.
    pub(crate) fn split_tab(&mut self, key: u64, side: Split) {
        let Some(path) = self.tab_path(key) else {
            return;
        };
        if self.dock.leaf(path.node_path()).map_or(0, |l| l.tabs.len()) < 2 {
            return;
        }
        if let Some(tab) = self.dock.remove_tab(path) {
            let group = Node::leaf_with(vec![tab]);
            self.dock.split(path.node_path(), side, 0.5, group);
            self.focus_tab(key);
        }
    }

    pub(crate) fn detach_tab(&mut self, key: u64) {
        let Some(path) = self.tab_path(key) else {
            return;
        };
        let Ok(leaf) = self.dock.leaf(path.node_path()) else {
            return;
        };
        // Over the group it leaves, a little inside so it reads as a window of its own, and
        // clear of the tab bars of the windows already there.
        let windows = self.dock.iter_surfaces().filter(|s| !s.is_empty()).count();
        let step = 24.0 * (1 + windows.saturating_sub(1) % 5) as f32;
        let rect = leaf.rect.translate(egui::vec2(step, step));
        self.dock.detach_tab(path, rect);
        self.focus_tab(key);
    }

    /// Moves a tab of a window of its own back to the main window: the end of its focused
    /// group, or of the first one.
    pub(crate) fn attach_tab(&mut self, key: u64) {
        let Some(path) = self.tab_path(key).filter(|p| !p.surface.is_main()) else {
            return;
        };
        let main = self.dock.main_surface();
        let surface = egui_dock::SurfaceIndex::main();
        let group = main
            .focused_leaf()
            .filter(|n| n.0 < main.len() && main[*n].is_leaf())
            .or_else(|| (0..main.len()).map(NodeIndex).find(|n| main[*n].is_leaf()));
        match group {
            Some(node) => {
                let node = egui_dock::NodePath { surface, node };
                self.dock
                    .move_tab(path, (node, egui_dock::TabInsert::Append));
            }
            None => self.dock.move_tab(path, surface),
        }
        self.focus_tab(key);
    }

    /// Moves every tab of a window of its own back, in their order.
    pub(crate) fn attach_all_tabs(&mut self) {
        let front = self.active_key();
        let keys: Vec<u64> = self.dock.iter_all_tabs().map(|(_, t)| t.key).collect();
        for key in keys {
            self.attach_tab(key);
        }
        if let Some(key) = front {
            self.focus_tab(key);
        }
    }

    /// The surface of each tab, to tell which one a drop moved.
    pub(crate) fn tab_surfaces(&self) -> Vec<(u64, egui_dock::SurfaceIndex)> {
        let tabs = self.dock.iter_all_tabs();
        tabs.map(|(path, t)| (t.key, path.surface)).collect()
    }

    /// Focuses the tab that was dropped out of the window `before` shows it in: the dock
    /// leaves the focus on the tab that was behind it.
    pub(crate) fn focus_dropped_tab(&mut self, before: &[(u64, egui_dock::SurfaceIndex)]) {
        let now = self.tab_surfaces();
        let moved = now.iter().find(|(key, surface)| {
            !surface.is_main() && before.iter().any(|(k, s)| k == key && s.is_main())
        });
        if let Some((key, _)) = moved {
            self.focus_tab(*key);
        }
    }
}

/// What the main window shows while every tab is in a window of its own; `true` when they
/// should come back.
pub(crate) fn all_detached_ui(ui: &mut egui::Ui) -> bool {
    let rect = ui.available_rect_before_wrap();
    let ui = &mut ui.new_child(egui::UiBuilder::new().max_rect(rect));
    ui.painter()
        .rect_filled(rect, 0.0, theme::palette(ui.ctx()).bg_editor);
    // At the bottom: the windows open over the top of the area they left.
    ui.add_space((rect.height() - 130.0).max(0.0));
    sqlr_ui::empty_state(
        ui,
        "Every tab is in a window of its own",
        "Drop one here to bring it back.",
        Some("Bring all back"),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::palette::tests::bare_app;
    use egui_kittest::kittest::Queryable;

    #[test]
    fn a_tab_is_renamed_from_the_keyboard() {
        let (mut app, _dir) = bare_app();
        app.new_tab(None, None, "select 1");
        let key = app.active_key().unwrap();
        app.start_tab_rename(key);
        let mut h = egui_kittest::Harness::builder()
            .with_size((900.0, 600.0))
            .build_ui_state(|ui, app: &mut SqlrApp| app.ui(ui), app);
        h.run_steps(3);
        // The old name is selected: typing replaces it.
        h.event(egui::Event::Text("Totals".into()));
        h.run_steps(2);
        h.key_press(egui::Key::Enter);
        h.run_steps(3);
        assert!(h.query_by_label("Rename tab").is_none());
        assert_eq!(h.state_mut().tab(key).unwrap().title, "Totals");
    }

    /// The keys of each group and the tab in front, in the order they are drawn.
    fn groups(app: &SqlrApp) -> Vec<(Vec<u64>, u64)> {
        app.dock
            .iter_leaves()
            .map(|(_, l)| {
                (
                    l.tabs.iter().map(|t| t.key).collect(),
                    l.tabs[l.active.0].key,
                )
            })
            .collect()
    }

    #[test]
    fn an_arrangement_is_written_and_comes_back() {
        let (mut app, _dir) = bare_app();
        for i in 0..5 {
            app.new_tab(None, None, &format!("select {i}"));
        }
        let keys: Vec<u64> = app.dock.iter_all_tabs().map(|(_, t)| t.key).collect();
        app.split_tab(keys[4], Split::Right);
        app.focus_tab(keys[3]);
        app.split_tab(keys[3], Split::Below);
        app.focus_tab(keys[0]);
        let before = groups(&app);
        assert_eq!(before.len(), 3);

        let at = |tab: &QueryTab| keys.iter().position(|k| *k == tab.key);
        let saved = SavedLayout::of(&app.dock, &at).unwrap();
        let text = serde_json::to_string(&saved).unwrap();
        let read: SavedLayout = serde_json::from_str(&text).unwrap();
        assert_eq!(read, saved);

        // One group, as the tabs are restored.
        let all = old_tabs(&mut app);
        app.dock = DockState::new(all);
        let known: Vec<Option<u64>> = keys.iter().copied().map(Some).collect();
        read.clone().with_keys(&known).unwrap().apply(&mut app.dock);
        assert_eq!(groups(&app), before);

        // A tab that did not come back takes its empty group with it.
        let all = old_tabs(&mut app).into_iter().filter(|t| t.key != keys[4]);
        app.dock = DockState::new(all.collect());
        let mut known = known;
        known[4] = None;
        read.with_keys(&known).unwrap().apply(&mut app.dock);
        assert_eq!(groups(&app).len(), 2);
    }

    fn old_tabs(app: &mut SqlrApp) -> Vec<QueryTab> {
        let dock = std::mem::replace(&mut app.dock, DockState::new(Vec::new()));
        into_tabs(dock)
    }

    #[test]
    fn a_tab_is_split_beside_its_group_and_keeps_the_focus() {
        let (mut app, _dir) = bare_app();
        app.new_tab(None, None, "select 1");
        let first = app.active_key().unwrap();
        app.split_tab(first, Split::Right);
        assert_eq!(app.dock.iter_leaves().count(), 1, "nothing to split from");
        app.new_tab(None, None, "select 2");
        let second = app.active_key().unwrap();
        app.split_tab(second, Split::Right);
        assert_eq!(app.dock.iter_leaves().count(), 2);
        assert_eq!(app.active_key(), Some(second));
        app.detach_tab(second);
        assert_eq!(app.dock.iter_leaves().count(), 2);
        assert_eq!(app.active_key(), Some(second));
    }

    #[test]
    fn with_every_tab_in_its_own_window_the_main_one_brings_them_back() {
        let (mut app, _dir) = bare_app();
        app.new_tab(Some("One".into()), None, "select 1");
        let one = app.active_key().unwrap();
        app.new_tab(Some("Two".into()), None, "select 2");
        let two = app.active_key().unwrap();
        let mut h = egui_kittest::Harness::builder()
            .with_size((1200.0, 800.0))
            .build_ui_state(|ui, app: &mut SqlrApp| app.ui(ui), app);
        h.run_steps(3);
        h.state_mut().detach_tab(one);
        h.run_steps(3);
        assert!(h.query_by_label("Bring all back").is_none());
        h.state_mut().detach_tab(two);
        h.run_steps(5);
        let at = |h: &egui_kittest::Harness<'_, SqlrApp>, tab: &str| {
            h.get_by_label(&format!("Tab: {tab}")).rect().min
        };
        assert!(
            at(&h, "Two").y >= at(&h, "One").y + 20.0,
            "the second window leaves the first one's tab in sight"
        );
        h.get_by_label("Every tab is in a window of its own");
        h.get_by_label("Bring all back").click();
        h.run_steps(5);
        assert!(h.state().tab_surfaces().iter().all(|(_, s)| s.is_main()));
        assert!(h.query_by_label("Bring all back").is_none());
    }

    #[test]
    fn a_tab_in_its_own_window_goes_back() {
        let (mut app, _dir) = bare_app();
        app.new_tab(None, None, "select 1");
        app.new_tab(None, None, "select 2");
        let tab = app.active_key().unwrap();
        let before = groups(&app);
        app.detach_tab(tab);
        assert_eq!(app.dock.iter_leaves().count(), 2);
        app.attach_tab(tab);
        assert_eq!(groups(&app), before);
        assert_eq!(app.active_key(), Some(tab));

        // Also when it was the only tab: the main window is empty then.
        for key in before.iter().flat_map(|(keys, _)| keys) {
            app.detach_tab(*key);
        }
        app.attach_tab(tab);
        assert_eq!(app.active_key(), Some(tab));
        let path = app.tab_path(tab).unwrap();
        assert!(path.surface.is_main());
    }

    #[test]
    fn a_tab_dropped_out_of_the_window_keeps_the_focus() {
        let (mut app, _dir) = bare_app();
        app.new_tab(None, None, "select 1");
        app.new_tab(None, None, "select 2");
        let tab = app.active_key().unwrap();
        let title = app.tab(tab).unwrap().title.clone();
        let mut h = egui_kittest::Harness::builder()
            .with_size((1200.0, 800.0))
            .build_ui_state(|ui, app: &mut SqlrApp| app.ui(ui), app);
        h.run_steps(3);
        let from = h.get_by_label(&format!("Tab: {title}")).rect().center();
        let to = egui::pos2(1000.0, 600.0);
        h.event(egui::Event::PointerMoved(from));
        h.step();
        h.drag_at(from);
        h.step();
        for i in 1..=12 {
            h.event(egui::Event::PointerMoved(from.lerp(to, i as f32 / 12.0)));
            h.step();
        }
        h.drop_at(to);
        h.run_steps(4);
        let path = h.state_mut().tab_path(tab).unwrap();
        assert!(!path.surface.is_main(), "it has a window of its own");
        assert_eq!(h.state_mut().active_key(), Some(tab));
    }
}
