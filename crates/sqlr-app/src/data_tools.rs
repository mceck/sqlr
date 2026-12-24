//! The data tools of the explorer's context menus as commands: in the Tools menu and ⌘⇧P they
//! act on what is selected in the explorer.

use sqlr_core::{Node, NodeKind, NodePath, is_database_node};
use sqlr_engine::{LoadState, SessionStatus};
use sqlr_ui::TreeAction;
use sqlr_ui::theme::icons;

use crate::app::SqlrApp;
use crate::tree_snapshot::{connection_database, database_tools};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DataTool {
    Import,
    Generate,
    ErDiagram,
    Dump,
    Restore,
}

impl DataTool {
    pub(crate) const ALL: [DataTool; 5] = [
        Self::Import,
        Self::Generate,
        Self::ErDiagram,
        Self::Dump,
        Self::Restore,
    ];

    /// The same words as in the explorer's menus.
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Import => "Import data…",
            Self::Generate => "Generate data…",
            Self::ErDiagram => "ER diagram",
            Self::Dump => "Dump database…",
            Self::Restore => "Restore database…",
        }
    }

    pub(crate) fn icon(self) -> &'static str {
        match self {
            Self::Import | Self::Restore => icons::IMPORT,
            Self::Generate => icons::ROWS,
            Self::ErDiagram => icons::SCHEMA,
            Self::Dump => icons::EXPORT,
        }
    }
}

impl SqlrApp {
    /// What `tool` would do on the explorer's selection, with the name of its target; or
    /// what to select first. `tab_conn`: the connection of the tab in front.
    pub(crate) fn data_tool(
        &self,
        tool: DataTool,
        tab_conn: Option<&str>,
    ) -> Result<(String, TreeAction), &'static str> {
        let on_table = matches!(tool, DataTool::Import | DataTool::Generate);
        let select = if on_table {
            "Select a table in the explorer first"
        } else {
            "Select a database or schema in the explorer first"
        };
        // With nothing selected, a tool for a whole database means the tab in front's.
        let of_tab = tab_conn
            .filter(|_| !on_table)
            .map(|conn| (conn.to_string(), NodePath::root()));
        let (conn, path) = &self.tree.selected.clone().or(of_tab).ok_or(select)?;
        let cfg = self.connection(conn).ok_or(select)?;
        if !matches!(
            self.engine.session_status(conn),
            Some(SessionStatus::Connected(_))
        ) {
            return Err("Connect to the selected connection first");
        }
        let conn = conn.clone();
        if on_table && !self.engine.loads_rows(&cfg.driver) {
            return Err("sqlr cannot load rows into this database yet");
        }
        if on_table {
            let node = self
                .explorer_node(&conn, path)
                .filter(|n| n.kind == NodeKind::Table && !self.is_key_value(&conn))
                .ok_or(select)?;
            if tool == DataTool::Generate && !database_tools(&self.engine, &cfg.driver).schema {
                return Err("Not available for this database");
            }
            let name = node.name.clone();
            let action = match tool {
                DataTool::Import => TreeAction::ImportData { conn, node },
                _ => TreeAction::GenerateData { conn, node },
            };
            return Ok((name, action));
        }
        let tools = database_tools(&self.engine, &cfg.driver);
        let supported = match tool {
            DataTool::ErDiagram => tools.schema,
            DataTool::Restore => tools.restore,
            _ => tools.dump,
        };
        if !supported {
            return Err("Not available for this database");
        }
        // What the selection is in, or the connection's own database.
        let wanted = |n: &Node| match tool {
            DataTool::ErDiagram => matches!(n.kind, NodeKind::Schema | NodeKind::Database),
            _ => is_database_node(&cfg.driver, n),
        };
        let own = connection_database(&self.engine, cfg);
        let node = (1..=path.segments().len())
            .rev()
            .filter_map(|n| self.explorer_node(&conn, &NodePath(path.segments()[..n].to_vec())))
            .find(|n| wanted(n))
            .or_else(|| {
                let own = NodePath(vec![own.clone()?]);
                self.explorer_node(&conn, &own).filter(|n| wanted(n))
            })
            // The only one there is needs no choice.
            .or_else(|| match self.engine.children(&conn, &NodePath::root()) {
                Some(LoadState::Ready(nodes)) => {
                    let mut all = nodes.into_iter().filter(|n| wanted(n));
                    all.next().filter(|_| all.next().is_none())
                }
                _ => None,
            });
        if tool == DataTool::ErDiagram {
            let node = node.ok_or(select)?;
            return Ok((node.name.clone(), TreeAction::ErDiagram { conn, node }));
        }
        let database = node.map(|n| n.name).or(own).ok_or(select)?;
        let name = database.clone();
        let action = match tool {
            DataTool::Dump => TreeAction::DumpDatabase { conn, database },
            _ => TreeAction::RestoreDatabase { conn, database },
        };
        Ok((name, action))
    }

    /// [`Self::data_tool`] with the tab in front.
    pub(crate) fn data_tool_now(
        &mut self,
        tool: DataTool,
    ) -> Result<(String, TreeAction), &'static str> {
        let conn = self.active_tab().and_then(|t| t.conn.clone());
        self.data_tool(tool, conn.as_deref())
    }

    /// A loaded explorer node by its path.
    pub(crate) fn explorer_node(&self, conn: &str, path: &NodePath) -> Option<Node> {
        let parent = NodePath(path.segments()[..path.segments().len().checked_sub(1)?].to_vec());
        match self.engine.children(conn, &parent) {
            Some(LoadState::Ready(nodes)) => nodes.into_iter().find(|n| n.path == *path),
            _ => None,
        }
    }
}
