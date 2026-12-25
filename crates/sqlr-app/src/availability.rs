//! What a menu command could act on right now. One rule for the menus, the palette and the
//! shortcuts: a command with nothing to act on says why instead of doing nothing.
use sqlr_core::ActionId;
use sqlr_engine::{QueryStatus, TxPhase};

use crate::{
    app::{SqlrApp, tab_mut},
    palette::AppCommand,
};

/// The state the menu commands depend on, read once for a whole menu.
#[derive(Clone, Copy, Debug, Default, Hash)]
pub(crate) struct Availability {
    tab: bool,
    /// The active tab has a text that runs: a SQL or a document editor.
    pub(crate) editor: bool,
    sql: bool,
    running: bool,
    result: bool,
    /// A cell of the shown Result is selected.
    cell: bool,
    transaction: bool,
    /// The active tab or the explorer names a connection.
    connection: bool,
    closed: bool,
    saved: bool,
    /// Something is selected in the explorer.
    node: bool,
}

const NO_TAB: &str = "No tab is open";
const NO_EDITOR: &str = "Open a query tab first";
const NOT_SQL: &str = "This tab does not run SQL";
pub(crate) const NO_TRANSACTION: &str = "No transaction is open";
const NO_CONNECTIONS: &str = "Add a connection first";

impl Availability {
    /// Why `command` has nothing to do now, or `None` when it can run.
    pub(crate) fn blocked(&self, command: &AppCommand) -> Option<&'static str> {
        use AppCommand as C;
        let unless = |ok: bool, why: &'static str| (!ok).then_some(why);
        match command {
            C::CloseTab | C::Refresh => unless(self.tab, NO_TAB),
            C::NewTabOnConnection => unless(self.connection, "Select a connection first"),
            C::Run | C::RunScript => unless(self.editor, NO_EDITOR),
            C::Explain | C::ExplainAnalyze | C::Key(ActionId::FormatSql) => {
                unless(self.sql, if self.tab { NOT_SQL } else { NO_EDITOR })
            }
            C::Stop => unless(self.running, "Nothing is running"),
            C::Commit | C::Rollback => unless(self.transaction, NO_TRANSACTION),
            C::ExportResult => unless(self.result, "Run a query first"),
            C::SortByColumn => unless(self.cell, "Select a cell of a result first"),
            C::ExportConnections | C::TransferData | C::CompareSchemas => {
                unless(self.saved, NO_CONNECTIONS)
            }
            C::ReopenClosedTab => unless(self.closed, "No tab was closed"),
            C::Key(ActionId::ToggleComment | ActionId::DuplicateLine) => {
                unless(self.editor, NO_EDITOR)
            }
            C::Key(ActionId::Find | ActionId::Replace) => unless(self.tab, NO_EDITOR),
            C::Key(ActionId::RenameSelection) => {
                unless(self.tab || self.node, "Select an object first")
            }
            C::Key(ActionId::DeleteRows) => unless(self.result, "Select rows of a table first"),
            _ => None,
        }
    }
}

impl SqlrApp {
    pub(crate) fn availability(&mut self) -> Availability {
        let transaction = self
            .active_session()
            .and_then(|(_, tx)| tx)
            .is_some_and(|tx| tx.phase != TxPhase::Idle);
        let node = self.tree.selected.is_some();
        let closed = !self.closed_tabs.is_empty();
        let saved = !self.connections.is_empty();
        let base = Availability {
            connection: node,
            closed,
            saved,
            node,
            ..Default::default()
        };
        let key = self.active_key();
        let engine = &self.engine;
        let Some(tab) = key.and_then(|key| tab_mut(&mut self.dock, key)) else {
            return base;
        };
        let sql = tab.is_sql_editor();
        Availability {
            tab: true,
            editor: sql || tab.doc.is_some(),
            sql,
            running: tab.is_running(engine),
            // A failed statement and one that returned no rows have nothing to export.
            result: tab
                .shown_query(engine)
                .and_then(|q| engine.result(q))
                .is_some_and(|r| {
                    let r = r.read();
                    let empty = r.rows.row_count() == 0;
                    r.affected.is_none()
                        && !matches!(r.status, QueryStatus::Failed(_))
                        && !(empty && r.status == QueryStatus::Cancelled)
                }),
            cell: tab
                .shown_query(engine)
                .and_then(|q| tab.grids.get(&q))
                .is_some_and(sqlr_ui::GridState::has_selection),
            transaction,
            connection: node || tab.conn.is_some(),
            ..base
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::palette::tests::bare_app;

    #[test]
    fn a_command_with_nothing_to_act_on_says_why() {
        let (mut app, _dir) = bare_app();
        let now = app.availability();
        assert_eq!(now.blocked(&AppCommand::Commit), Some(NO_TRANSACTION));
        assert_eq!(now.blocked(&AppCommand::Run), Some(NO_EDITOR));
        assert_eq!(now.blocked(&AppCommand::CloseTab), Some(NO_TAB));
        assert_eq!(
            now.blocked(&AppCommand::CompareSchemas),
            Some(NO_CONNECTIONS)
        );
        assert_eq!(now.blocked(&AppCommand::NewTab), None);
        // The clipboard works in every text field, a dialog's too.
        assert_eq!(now.blocked(&AppCommand::Paste), None);

        app.new_tab(None, None, "select 1");
        let now = app.availability();
        assert_eq!(now.blocked(&AppCommand::Run), None);
        assert_eq!(now.blocked(&AppCommand::CloseTab), None);
        assert_eq!(now.blocked(&AppCommand::Stop), Some("Nothing is running"));

        // A document or a key-value tab.
        let now = Availability {
            tab: true,
            editor: true,
            ..Default::default()
        };
        for command in [
            AppCommand::Explain,
            AppCommand::ExplainAnalyze,
            AppCommand::Key(ActionId::FormatSql),
        ] {
            assert_eq!(now.blocked(&command), Some(NOT_SQL), "{command:?}");
        }
        assert_eq!(now.blocked(&AppCommand::Commit), Some(NO_TRANSACTION));
        assert_eq!(now.blocked(&AppCommand::Key(ActionId::ToggleComment)), None);
    }
}
