//! The explorer's object menu entries: what a node offers, decided by the driver's
//! `ObjectEditing` and the object the node stands for (spec §5.3: only what works shows).

use sqlr_core::{Node, NodeKind, ObjectEditing, ObjectKind, SqlTemplate};
use sqlr_engine::{Engine, LoadState};
use sqlr_ui::{NodeMenu, templates_for};

/// Kinds "New ▸" creates under `node`, among those the driver creates. `beside` are the
/// folders next to it: a "functions" folder holds the procedures too when they have none.
pub(crate) fn new_kinds(node: &Node, editing: &ObjectEditing, beside: &[Node]) -> Vec<ObjectKind> {
    use ObjectKind::*;
    let wanted: Vec<ObjectKind> = match node.kind {
        NodeKind::Schema => vec![Table, View, MaterializedView, Sequence, Function, Procedure],
        NodeKind::Database => vec![Schema],
        NodeKind::Table => vec![Index, Trigger],
        NodeKind::Folder => match node.name.as_str() {
            "tables" => vec![Table],
            "views" => vec![View],
            "materialized views" => vec![MaterializedView],
            "sequences" => vec![Sequence],
            "functions" if beside.iter().any(|n| n.name == "procedures") => vec![Function],
            "functions" => vec![Function, Procedure],
            "procedures" => vec![Procedure],
            "indexes" => vec![Index],
            "triggers" => vec![Trigger],
            _ => Vec::new(),
        },
        _ => Vec::new(),
    };
    wanted
        .into_iter()
        .filter(|k| editing.create.contains(k))
        .collect()
}

fn folders_beside(engine: &Engine, conn: &str, node: &Node) -> Vec<Node> {
    let mut parent = node.path.clone();
    parent.0.pop();
    match engine.children(conn, &parent) {
        Some(LoadState::Ready(nodes)) => nodes,
        _ => Vec::new(),
    }
}

/// Whether `conn`'s explorer session is read-only: its menus offer no DDL (as the
/// administration actions, [`crate::admin::actions_blocked`]).
pub(crate) fn read_only(engine: &Engine, conn: &str) -> bool {
    engine
        .transaction(&sqlr_engine::SessionKey::meta(conn))
        .is_some_and(|t| t.read_only)
}

/// Kinds "New ▸" creates at the connection's root.
pub(crate) fn conn_new(editing: &ObjectEditing) -> Vec<ObjectKind> {
    [ObjectKind::Database, ObjectKind::Schema]
        .into_iter()
        .filter(|k| editing.create.contains(k))
        .collect()
}

/// The object entries of `node`'s context menu on `conn`.
pub(crate) fn node_menu(
    engine: &Engine,
    editing: Option<&ObjectEditing>,
    conn: &str,
    node: &Node,
) -> NodeMenu {
    let Some(editing) = editing else {
        // Document databases offer index administration only.
        return crate::nosql::index_admin::node_menu(engine, conn, node);
    };
    let writable = !read_only(engine, conn);
    let new = if writable {
        let beside = if node.kind == NodeKind::Folder && node.name == "functions" {
            folders_beside(engine, conn, node)
        } else {
            Vec::new()
        };
        new_kinds(node, editing, &beside)
    } else {
        Vec::new()
    };
    let Some(object) = engine.object_ref(conn, node) else {
        return NodeMenu {
            new,
            ..Default::default()
        };
    };
    let kind = object.kind;
    // An event is read as its DDL only: there is no definition to write a template from.
    let generate = if matches!(kind, ObjectKind::Role | ObjectKind::Event) {
        Vec::new()
    } else {
        templates_for(kind)
            .into_iter()
            .filter(|t| match t {
                SqlTemplate::Drop => editing.drop.contains(&kind),
                // The arguments of a routine come with its definition.
                SqlTemplate::Select | SqlTemplate::Call
                    if matches!(kind, ObjectKind::Function | ObjectKind::Procedure) =>
                {
                    editing.create.contains(&kind)
                }
                _ => true,
            })
            .collect()
    };
    NodeMenu {
        // Without a form to edit it, the object is read as its DDL.
        open: kind != ObjectKind::Role
            && (editing.create.contains(&kind) || editing.alter.contains(&kind)),
        new,
        drop: writable && editing.drop.contains(&kind),
        rename: writable && editing.renames(&object),
        truncate: writable && kind == ObjectKind::Table,
        refresh_view: writable
            && kind == ObjectKind::MaterializedView
            && editing.create.contains(&kind),
        generate,
        ..Default::default()
    }
}

#[cfg(test)]
mod tests {
    use sqlr_core::{NodePath, ObjectKind};

    use super::*;

    #[test]
    fn a_primary_key_the_server_names_is_not_renamed() {
        let mut editing = ObjectEditing {
            rename: vec![ObjectKind::Index],
            ..Default::default()
        };
        let index = |name: &str| {
            let table = sqlr_core::TableRef {
                database: None,
                schema: Some("s".into()),
                name: "t".into(),
            };
            sqlr_core::ObjectRef::child(ObjectKind::Index, &table, name)
        };
        assert!(editing.renames(&index("PRIMARY")));
        editing.forms.primary_key_name = false;
        assert!(!editing.renames(&index("PRIMARY")));
        assert!(editing.renames(&index("by_name")));
    }

    fn folder(name: &str) -> Node {
        Node {
            path: NodePath::root().child("s").child(name),
            name: name.into(),
            kind: NodeKind::Folder,
            has_children: true,
            detail: None,
        }
    }

    #[test]
    fn a_functions_folder_makes_procedures_only_where_they_have_no_folder() {
        let editing = ObjectEditing {
            create: vec![ObjectKind::Function, ObjectKind::Procedure],
            ..Default::default()
        };
        let functions = folder("functions");
        assert_eq!(
            new_kinds(&functions, &editing, &[folder("tables"), functions.clone()]),
            [ObjectKind::Function, ObjectKind::Procedure]
        );
        assert_eq!(
            new_kinds(
                &functions,
                &editing,
                &[functions.clone(), folder("procedures")]
            ),
            [ObjectKind::Function]
        );
    }
}
