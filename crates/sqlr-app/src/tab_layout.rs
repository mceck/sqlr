//! Where a tab sits and what it is called: renaming it, giving it a group or a window of its
//! own.
use egui_dock::{Node, Split, TabPath};

use crate::app::SqlrApp;
use sqlr_ui::theme::{self, icons};

/// The longest name a tab takes: more would fill the strip.
const MAX_NAME: usize = 80;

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
                        field.request_focus();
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
        // Over the group it leaves, a little inside so it reads as a window of its own.
        let rect = leaf.rect.translate(egui::vec2(24.0, 24.0));
        self.dock.detach_tab(path, rect);
        self.focus_tab(key);
    }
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
        h.key_press_modifiers(egui::Modifiers::COMMAND, egui::Key::A);
        h.run_steps(1);
        h.event(egui::Event::Text("Totals".into()));
        h.run_steps(2);
        h.key_press(egui::Key::Enter);
        h.run_steps(3);
        assert!(h.query_by_label("Rename tab").is_none());
        assert_eq!(h.state_mut().tab(key).unwrap().title, "Totals");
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
}
