//! The breadcrumb above a query editor: `connection › database › tab`, with the run
//! shortcut on the right.

use sqlr_core::{NodeKind, NodePath};
use sqlr_engine::{Engine, LoadState, TxPhase};
use sqlr_ui::theme::{self, icons};
use sqlr_ui::{Crumb, breadcrumb_with_response};

use crate::app::SqlrApp;
use crate::tabs::{QueryTab, TabCommand};

/// The breadcrumb's segments for `tab`: its connection (`name`), the database it runs on
/// when known, and its title.
pub(crate) fn crumbs(tab: &QueryTab, name: Option<&str>, database: Option<String>) -> Vec<Crumb> {
    let mut crumbs = vec![Crumb {
        label: name.unwrap_or("No connection").to_string(),
        icon: Some(icons::CONNECTION),
    }];
    if let Some(db) = database {
        crumbs.push(Crumb {
            label: db,
            icon: Some(icons::DATABASE),
        });
    }
    crumbs.push(Crumb {
        label: tab.title.clone(),
        icon: None,
    });
    crumbs
}

/// With more databases than this, their list has a filter.
const FILTERED_FROM: usize = 10;

/// The filter above the databases, empty and with the keyboard each time the list opens.
/// Returns its text in lower case, and whether Enter asks for the first match.
fn database_filter(ui: &mut egui::Ui) -> (String, bool) {
    let id = ui.id().with("database_filter");
    let frame = ui.ctx().cumulative_frame_nr();
    let (seen, mut text): (u64, String) = ui.data(|d| d.get_temp(id)).unwrap_or((0, String::new()));
    let opened = seen + 1 < frame;
    if opened {
        text.clear();
    }
    let field = sqlr_ui::text_edit(
        ui,
        egui::TextEdit::singleline(&mut text)
            .hint_text("Filter databases…")
            .desired_width(200.0),
    );
    if opened {
        field.request_focus();
    }
    let enter = field.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
    ui.data_mut(|d| d.insert_temp(id, (frame, text.clone())));
    ui.add_space(theme::Spacing::XS);
    (text.trim().to_lowercase(), enter)
}

/// Draws the breadcrumb, including the query database selector.
pub(crate) fn tab_breadcrumb(
    ui: &mut egui::Ui,
    engine: &Engine,
    tab: &QueryTab,
    name: Option<&str>,
) -> Option<TabCommand> {
    let conn = tab.conn.as_deref();
    let database = tab
        .database
        .clone()
        .or_else(|| conn.and_then(|c| engine.session_database(c)));
    // The commit mode has its own control in the toolbar; the strip keeps the run key.
    let right = sqlr_ui::keymap::shortcut(ui.ctx(), sqlr_core::ActionId::RunStatement)
        .map(|run| format!("{run} to run"))
        .unwrap_or_default();
    let has_database = database.is_some();
    let crumbs = crumbs(tab, name, database.clone());
    let mut action = None;
    let clicked = breadcrumb_with_response(ui, &crumbs, &right, |_, i, response| {
        let Some(conn) = conn.filter(|_| has_database && i == 1) else {
            return;
        };
        egui::Popup::menu(response)
            .style(sqlr_ui::theme::menu_style(&response.ctx))
            // A click in the filter is not a choice.
            .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
            .show(|ui| {
                engine.browse(conn, NodePath::root());
                let blocked = tab.is_running(engine)
                    || engine
                        .transaction(&engine.session(conn, Some(tab.key)))
                        .is_some_and(|tx| tx.phase != TxPhase::Idle);
                if blocked {
                    ui.label("Finish the query or transaction before changing database.");
                }
                match engine.children(conn, &NodePath::root()) {
                    Some(LoadState::Ready(nodes)) => {
                        let mut databases: Vec<_> = nodes
                            .iter()
                            .filter(|n| matches!(n.kind, NodeKind::Database | NodeKind::Schema))
                            .filter_map(|n| engine.database_for_path(conn, &n.path))
                            .collect();
                        // The connection's own has no name among the paths: without it a
                        // tab could not go back.
                        databases.extend(engine.session_database(conn));
                        databases.extend(database.clone());
                        databases.sort();
                        databases.dedup();
                        // The one in use first: it is the one looked for among many.
                        databases.sort_by_key(|db| database.as_ref() != Some(db));
                        let (filter, first) = if databases.len() > FILTERED_FROM && !blocked {
                            database_filter(ui)
                        } else {
                            (String::new(), false)
                        };
                        databases.retain(|db| db.to_lowercase().contains(&filter));
                        if databases.is_empty() {
                            theme::hint(ui, "No matches");
                        }
                        let mut chosen = databases.first().filter(|_| first).cloned();
                        egui::ScrollArea::vertical()
                            .max_height(300.0)
                            .show(ui, |ui| {
                                for db in databases {
                                    let current = database.as_deref() == Some(db.as_str());
                                    if sqlr_ui::theme::menu::MenuItem::new(&db)
                                        .checked(current)
                                        .enabled(!blocked)
                                        .ui(ui)
                                        .clicked()
                                    {
                                        chosen = Some(db);
                                    }
                                }
                            });
                        if let Some(database) = chosen {
                            action = Some(TabCommand::ChangeDatabase {
                                tab: tab.key,
                                database,
                            });
                            ui.close();
                        }
                    }
                    Some(LoadState::Failed(error)) => {
                        ui.label(&error.message);
                    }
                    _ => {
                        ui.spinner();
                        ui.label("Loading databases…");
                    }
                }
            });
    });
    if clicked == Some(0) {
        action = Some(TabCommand::RevealConnection(tab.key));
    }
    action
}

impl SqlrApp {
    /// The connection or database segment of tab `key`'s breadcrumb was clicked: the
    /// explorer shows and selects the tab's connection; without one, the toolbar's list of
    /// connections opens.
    pub(crate) fn reveal_tab_connection(&mut self, key: u64) {
        let Some(conn) = self.tab(key).and_then(|t| t.conn.clone()) else {
            self.choose_connection = true;
            return;
        };
        self.show_connections();
        self.tree.selected = Some((conn, sqlr_core::NodePath::root()));
        self.tree.selected_folder = None;
    }
}
