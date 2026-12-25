//! Central keyboard dispatch. Editor actions are resolved by the focused editor.
use crate::{app::SqlrApp, palette::AppCommand};
use sqlr_core::{ActionId, Keymap, Scope};

pub fn dispatch_actions(
    ctx: &egui::Context,
    map: &Keymap,
    enabled: impl Fn(ActionId) -> bool,
) -> Vec<ActionId> {
    let mac = ctx.os() == egui::os::OperatingSystem::Mac;
    let mut bindings: Vec<_> = map
        .bindings()
        .iter()
        .filter(|(a, _)| a.scope() == Scope::Global && enabled(*a))
        .collect();
    bindings.sort_by_key(|(_, c)| std::cmp::Reverse(u8::from(c.mods.shift) + u8::from(c.mods.alt)));
    let resolved = sqlr_ui::keymap::UiKeymap::new(map.clone(), mac);
    ctx.input_mut(|i| {
        let mut actions = Vec::new();
        for (action, _) in bindings {
            if !actions.contains(action) && resolved.consume(i, *action) {
                actions.push(*action);
            }
        }
        actions
    })
}
/// Whether `action` waits while a modal dialog is open. Every global chord waits: a chord
/// pressed under a prompt never reaches the tab behind it, so it cannot close the tab,
/// switch connection or replace the action the prompt is resolving.
pub(crate) fn waits_for_modals(_action: ActionId) -> bool {
    true
}

impl SqlrApp {
    pub(crate) fn dispatch_action(&mut self, action: ActionId, ctx: &egui::Context) {
        use ActionId as A;
        let command = match action {
            A::Copy => AppCommand::Copy,
            A::Cut => AppCommand::Cut,
            A::Paste => AppCommand::Paste,
            A::RunStatement => AppCommand::Run,
            A::RunScript => AppCommand::RunScript,
            A::ShowOperations => AppCommand::ShowOperations,
            A::Stop => AppCommand::Stop,
            A::DriverManager => AppCommand::DriverManager,
            A::Quit => AppCommand::Quit,
            A::About => AppCommand::About,
            A::ToggleSoftWrap => AppCommand::ToggleSoftWrap,
            A::Profiles => AppCommand::Profiles,
            A::Shortcuts => AppCommand::Shortcuts,
            A::NextTab | A::PreviousTab => {
                let keys: Vec<_> = self.dock.iter_all_tabs().map(|(_, t)| t.key).collect();
                if let Some(active) = self.active_key()
                    && let Some(index) = keys.iter().position(|k| *k == active)
                {
                    let next = if action == A::NextTab {
                        (index + 1) % keys.len()
                    } else {
                        (index + keys.len() - 1) % keys.len()
                    };
                    self.go_to(keys[next]);
                }
                return;
            }
            A::NextPane | A::PreviousPane => {
                self.go_to_pane(action == A::NextPane, ctx);
                return;
            }
            A::NewTab => AppCommand::NewTab,
            A::CloseTab => AppCommand::CloseTab,
            A::Settings => AppCommand::Settings,
            A::Commit => AppCommand::Commit,
            A::Rollback => AppCommand::Rollback,
            A::Explain => AppCommand::Explain,
            A::ExplainAnalyze => AppCommand::ExplainAnalyze,
            A::ToggleExplorer => AppCommand::ToggleExplorer,
            A::ToggleHistory => AppCommand::ToggleHistory,
            A::ToggleValuePanel => AppCommand::ToggleValuePanel,
            A::ToggleTerminal => AppCommand::ToggleTerminal,
            A::NewConnection => AppCommand::NewConnection,
            A::TransferData => AppCommand::TransferData,
            A::CompareSchemas => AppCommand::CompareSchemas,
            A::ExportResult => AppCommand::ExportResult,
            A::SaveSnippet => AppCommand::SaveSnippet,
            A::NewTabOnConnection => {
                self.new_editor_tab();
                return;
            }
            A::OpenObject => {
                self.open_palette(sqlr_ui::PaletteMode::Objects);
                return;
            }
            A::Commands => {
                self.open_palette(sqlr_ui::PaletteMode::Commands);
                return;
            }
            A::Apply => AppCommand::Apply,
            A::Discard => AppCommand::Discard,
            A::Refresh => AppCommand::Refresh,
            A::ReopenClosedTab => AppCommand::ReopenClosedTab,
            A::GoToTab1
            | A::GoToTab2
            | A::GoToTab3
            | A::GoToTab4
            | A::GoToTab5
            | A::GoToTab6
            | A::GoToTab7
            | A::GoToTab8 => {
                let tabs = [
                    A::GoToTab1,
                    A::GoToTab2,
                    A::GoToTab3,
                    A::GoToTab4,
                    A::GoToTab5,
                    A::GoToTab6,
                    A::GoToTab7,
                    A::GoToTab8,
                ];
                self.go_to_tab(tabs.iter().position(|a| *a == action));
                return;
            }
            A::GoToLastTab => {
                self.go_to_tab(None);
                return;
            }
            _ => return,
        };
        self.run_command(command, ctx);
    }
}

/// What the keyboard can be in, in the order Next pane goes through.
#[derive(Clone, Copy, PartialEq)]
enum Pane {
    Explorer,
    Editor,
    Result,
}

impl SqlrApp {
    /// Moves the keyboard to the next pane that is shown, or to the previous one. From
    /// anywhere else it goes to the first.
    fn go_to_pane(&mut self, forward: bool, ctx: &egui::Context) {
        let engine = self.engine.clone();
        let mut panes = Vec::new();
        if self.show_explorer {
            panes.push(Pane::Explorer);
        }
        let focused = ctx.memory(|m| m.focused());
        let mut current = (self.tree.has_keys() && focused.is_none()).then_some(Pane::Explorer);
        let tab = self.active_tab().filter(|t| t.is_sql_editor());
        if let Some(tab) = &tab {
            panes.push(Pane::Editor);
            let grid = tab
                .shown_query(&engine)
                .filter(|q| tab.grids.contains_key(q));
            if grid.is_some() {
                panes.push(Pane::Result);
            }
            if tab.editor.has_focus() {
                current = Some(Pane::Editor);
            } else if focused.is_some() && grid.is_some() {
                current = Some(Pane::Result);
            }
        }
        let Some(last) = panes.len().checked_sub(1) else {
            return;
        };
        let at = current.and_then(|current| panes.iter().position(|p| *p == current));
        let next = match (at, forward) {
            (None, true) => 0,
            (None, false) => last,
            (Some(at), true) => (at + 1) % panes.len(),
            (Some(at), false) => (at + last) % panes.len(),
        };
        if let Some(id) = focused {
            ctx.memory_mut(|m| m.surrender_focus(id));
        }
        match (panes[next], tab) {
            (Pane::Editor, Some(tab)) => tab.editor.request_focus(),
            (Pane::Result, Some(tab)) => {
                if let Some(grid) = tab.shown_query(&engine).and_then(|q| tab.grids.get_mut(&q)) {
                    grid.enter();
                }
            }
            _ => {
                self.tree.enter();
                return;
            }
        }
        self.tree.leave();
    }
}

impl AppCommand {
    pub(crate) fn action_id(&self) -> Option<ActionId> {
        use ActionId as A;
        Some(match self {
            Self::DriverManager => A::DriverManager,
            Self::Quit => A::Quit,
            Self::About => A::About,
            Self::ToggleSoftWrap => A::ToggleSoftWrap,
            Self::Profiles => A::Profiles,
            Self::Shortcuts => A::Shortcuts,
            Self::Copy => A::Copy,
            Self::Cut => A::Cut,
            Self::Paste => A::Paste,
            Self::NewTab => A::NewTab,
            Self::CloseTab => A::CloseTab,
            Self::Settings => A::Settings,
            Self::Run => A::RunStatement,
            Self::RunScript => A::RunScript,
            Self::Stop => A::Stop,
            Self::Commit => A::Commit,
            Self::Rollback => A::Rollback,
            Self::Explain => A::Explain,
            Self::ExplainAnalyze => A::ExplainAnalyze,
            Self::ToggleExplorer => A::ToggleExplorer,
            Self::ToggleHistory => A::ToggleHistory,
            Self::ToggleValuePanel => A::ToggleValuePanel,
            Self::ToggleTerminal => A::ToggleTerminal,
            Self::NewConnection => A::NewConnection,
            Self::TransferData => A::TransferData,
            Self::CompareSchemas => A::CompareSchemas,
            Self::ExportResult => A::ExportResult,
            Self::SortByColumn => A::SortByColumn,
            Self::SaveSnippet => A::SaveSnippet,
            Self::ShowOperations => A::ShowOperations,
            Self::Undo => A::Undo,
            Self::Redo => A::Redo,
            Self::SelectAll => A::SelectAll,
            Self::NewTabOnConnection => A::NewTabOnConnection,
            Self::OpenObject => A::OpenObject,
            Self::Commands => A::Commands,
            Self::Apply => A::Apply,
            Self::Discard => A::Discard,
            Self::Refresh => A::Refresh,
            Self::ReopenClosedTab => A::ReopenClosedTab,
            Self::Key(action) => *action,
            _ => return None,
        })
    }
}

impl AppCommand {
    /// The icon the command palette and menus show for the command.
    pub(crate) fn icon(&self) -> &'static str {
        use sqlr_ui::theme::icons as i;
        match self {
            Self::NewTab | Self::NewTabOnConnection => i::QUERY,
            Self::CloseTab => i::CLOSE,
            Self::NewConnection | Self::Connect(_) => i::CONNECTION,
            Self::Disconnect(_) => i::DISCONNECT,
            Self::ImportConnections => i::IMPORT,
            Self::ExportConnections | Self::ExportResult => i::EXPORT,
            Self::Settings => i::SETTINGS,
            Self::OpenDemo => i::DATABASE,
            Self::DriverManager => i::DRIVERS,
            Self::Quit => i::QUIT,
            Self::About => i::INFO,
            Self::Diagnostics | Self::ReportProblem => i::WARNING,
            Self::Run => i::RUN,
            Self::RunScript => i::RUN_SCRIPT,
            Self::Stop => i::STOP,
            Self::ToggleExplorer | Self::ToggleValuePanel => i::PANEL,
            Self::ToggleTerminal => i::TERMINAL,
            Self::ToggleHistory => i::HISTORY,
            Self::ToggleSoftWrap => i::SOFT_WRAP,
            Self::SaveSnippet => i::SNIPPET,
            Self::Commit => i::COMMIT,
            Self::Rollback => i::ROLLBACK,
            Self::Profiles => i::PROFILES,
            Self::NewObject(_, kind) => i::for_object(*kind),
            Self::EditSelected(..) => i::EDIT,
            Self::OpenAdmin(..) => i::SESSIONS,
            Self::TransferData => i::TRANSFER,
            Self::SortByColumn => i::COLUMN,
            Self::ShowOperations => i::TIMER,
            Self::CompareSchemas => i::COMPARE,
            Self::DataTool(tool) => tool.icon(),
            Self::Explain => i::PLAN,
            Self::ExplainAnalyze => i::TIMER,
            Self::Undo => i::UNDO,
            Self::Redo => i::REDO,
            Self::Cut => i::CUT,
            Self::Copy => i::COPY,
            Self::Paste => i::PASTE,
            Self::Delete => i::DELETE,
            Self::SelectAll => i::SELECT_ALL,
            Self::Shortcuts => i::KEYBOARD,
            Self::CheckUpdates => i::UPDATES,
            Self::NewIndex(..) => i::KEY,
            Self::OpenObject => i::GO_TO,
            Self::Commands => i::COMMAND,
            Self::Apply => i::SUCCESS,
            Self::Discard => i::CANCELLED,
            Self::Refresh => i::REFRESH,
            Self::ReopenClosedTab => i::UNDO,
            Self::Key(_) => i::COMMAND,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_global_chord_waits_under_a_modal() {
        for action in [
            ActionId::CloseTab,
            ActionId::Quit,
            ActionId::RunStatement,
            ActionId::NextTab,
            ActionId::SaveSnippet,
        ] {
            assert!(
                waits_for_modals(action),
                "{action:?} must not reach the tab behind a prompt"
            );
        }
    }
}
