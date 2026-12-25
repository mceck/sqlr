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
    /// The driver of the tab's connection has no query plans.
    no_plans: bool,
    /// The driver of the tab's connection has no transactions.
    no_transactions: bool,
    /// The active tab or the explorer names a connection.
    connection: bool,
    closed: bool,
    saved: bool,
    /// A folder or an object is selected in the explorer.
    renamable: bool,
}

const NO_TAB: &str = "No tab is open";
const NO_EDITOR: &str = "Open a query tab first";
const NOT_SQL: &str = "This tab does not run SQL";
pub(crate) const NO_TRANSACTION: &str = "No transaction is open";
pub(crate) const NO_PLANS: &str = "This database does not provide query plans";
const HAS_NO_TRANSACTIONS: &str = "This database does not have transactions";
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
            C::Explain | C::ExplainAnalyze if self.sql => unless(!self.no_plans, NO_PLANS),
            C::Explain | C::ExplainAnalyze | C::Key(ActionId::FormatSql) => {
                unless(self.sql, if self.tab { NOT_SQL } else { NO_EDITOR })
            }
            C::Stop => unless(self.running, "Nothing is running"),
            C::Commit | C::Rollback if self.no_transactions => Some(HAS_NO_TRANSACTIONS),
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
                unless(self.renamable, "Select an object in the explorer first")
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
            renamable: node || self.tree.selected_folder.is_some(),
            ..Default::default()
        };
        let key = self.active_key();
        let driver = key
            .and_then(|key| self.tab(key)?.conn.clone())
            .and_then(|conn| self.connections.iter().find(|c| c.id == conn))
            .and_then(|c| self.manifest(&c.driver))
            .map(|m| m.capabilities);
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
            no_plans: driver.as_ref().is_some_and(|d| !d.explain),
            no_transactions: driver.as_ref().is_some_and(|d| !d.transactions),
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
        // It acts on the explorer, whatever tab is open.
        let rename = AppCommand::Key(ActionId::RenameSelection);
        assert!(now.blocked(&rename).is_some());
        app.tree.selected_folder = Some("prod".into());
        assert_eq!(app.availability().blocked(&rename), None);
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

    /// A database without plans or transactions will never have one: that is the reason, not
    /// "No transaction is open".
    #[test]
    fn a_command_the_database_does_not_have_says_so() {
        let now = Availability {
            tab: true,
            editor: true,
            sql: true,
            no_plans: true,
            no_transactions: true,
            ..Default::default()
        };
        for command in [AppCommand::Explain, AppCommand::ExplainAnalyze] {
            assert_eq!(now.blocked(&command), Some(NO_PLANS), "{command:?}");
        }
        for command in [AppCommand::Commit, AppCommand::Rollback] {
            assert_eq!(
                now.blocked(&command),
                Some(HAS_NO_TRANSACTIONS),
                "{command:?}"
            );
        }
        assert_eq!(now.blocked(&AppCommand::Key(ActionId::FormatSql)), None);
        let document = Availability { sql: false, ..now };
        assert_eq!(document.blocked(&AppCommand::Explain), Some(NOT_SQL));
    }

    /// The states come from the driver of the tab's connection.
    #[test]
    fn a_tab_on_a_driver_without_transactions_knows_it() {
        let (mut app, _dir) = bare_app();
        let drivers = app.engine.drivers();
        drivers.register_shared(sqlr_driver_elastic::ElasticDriver::new());
        drivers.register_shared(sqlr_driver_sqlite::SqliteDriver::new());
        for (id, driver) in [("m", "elasticsearch"), ("s", "sqlite")] {
            app.connections.push(sqlr_core::ConnectionConfig {
                id: id.into(),
                name: id.into(),
                driver: driver.into(),
                group: None,
                color: None,
                values: Default::default(),
                profile: None,
                save_secrets: false,
                agent_access: Default::default(),
            });
        }
        app.new_tab(None, Some("m".into()), "GET _search");
        let now = app.availability();
        assert_eq!(now.blocked(&AppCommand::Commit), Some(HAS_NO_TRANSACTIONS));
        assert!(now.blocked(&AppCommand::Explain).is_some());
        app.new_tab(None, Some("s".into()), "select 1");
        let now = app.availability();
        assert_eq!(now.blocked(&AppCommand::Commit), Some(NO_TRANSACTION));
        assert_eq!(now.blocked(&AppCommand::Explain), None);
    }
}
