//! ER diagrams (spec §8.6): the model of tables and foreign keys, a deterministic layered
//! layout, and the SVG export. Diagrams are views of a schema, never editors of it.

use std::collections::{BTreeMap, BTreeSet};

use crate::compare::SchemaSnapshot;
use crate::schema::{ConstraintDef, ObjectDef};
use crate::table::TableRef;

/// A column of a diagram table.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ErColumn {
    /// Column name.
    pub name: String,
    /// The type name as the driver reports it.
    pub type_name: String,
    /// Whether the column is part of the primary key.
    pub pk: bool,
    /// Whether the column is part of a foreign key.
    pub fk: bool,
    /// Whether the column accepts NULL.
    pub nullable: bool,
}

/// A table box of the diagram.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ErTable {
    /// The table the box stands for.
    pub table: TableRef,
    /// Its columns, in ordinal order.
    pub columns: Vec<ErColumn>,
}

/// A foreign key: `from` references `to` (indexes into [`ErModel::tables`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ErEdge {
    /// Index of the referencing table.
    pub from: usize,
    /// Index of the referenced table.
    pub to: usize,
    /// `(column of from, column of to)`.
    pub columns: Vec<(String, String)>,
    /// The referencing columns are unique: at most one row per target row.
    pub unique: bool,
    /// Whether a referencing column accepts NULL, so the reference is optional.
    pub nullable: bool,
}

/// The tables and foreign keys of a diagram.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ErModel {
    /// The tables, in name order.
    pub tables: Vec<ErTable>,
    /// The foreign keys between them.
    pub edges: Vec<ErEdge>,
}

impl ErModel {
    /// The tables of `snapshot` (only `only`, by name, when given) and the foreign keys
    /// between them, in name order.
    pub fn from_snapshot(snapshot: &SchemaSnapshot, only: Option<&[String]>) -> Self {
        let mut tables: Vec<&crate::schema::TableDef> = snapshot
            .objects
            .iter()
            .filter_map(|o| match o {
                ObjectDef::Table(t) => Some(t),
                _ => None,
            })
            .filter(|t| only.is_none_or(|names| names.contains(&t.table.name)))
            .collect();
        tables.sort_by(|a, b| a.table.name.cmp(&b.table.name));
        let schema_of = |t: &TableRef| t.schema.clone().unwrap_or_else(|| snapshot.schema.clone());
        let index: BTreeMap<(String, &str), usize> = tables
            .iter()
            .enumerate()
            .map(|(i, t)| ((schema_of(&t.table), t.table.name.as_str()), i))
            .collect();
        let mut model = ErModel::default();
        for t in &tables {
            let pk: BTreeSet<&str> = t
                .primary_key()
                .map(|c| c.iter().map(String::as_str).collect())
                .unwrap_or_default();
            let fk: BTreeSet<&str> = t
                .constraints
                .iter()
                .filter_map(|c| match c {
                    ConstraintDef::ForeignKey { columns, .. } => Some(columns),
                    _ => None,
                })
                .flatten()
                .map(String::as_str)
                .collect();
            model.tables.push(ErTable {
                table: t.table.clone(),
                columns: t
                    .columns
                    .iter()
                    .map(|c| ErColumn {
                        name: c.name.clone(),
                        type_name: c.type_name.clone(),
                        pk: pk.contains(c.name.as_str()),
                        fk: fk.contains(c.name.as_str()),
                        nullable: c.nullable,
                    })
                    .collect(),
            });
        }
        for (from, t) in tables.iter().enumerate() {
            for c in &t.constraints {
                let ConstraintDef::ForeignKey {
                    columns,
                    target,
                    target_columns,
                    ..
                } = c
                else {
                    continue;
                };
                let target_schema = target
                    .schema
                    .clone()
                    .unwrap_or_else(|| snapshot.schema.clone());
                let Some(&to) = index.get(&(target_schema, target.name.as_str())) else {
                    continue;
                };
                let unique = t.constraints.iter().any(|u| match u {
                    ConstraintDef::PrimaryKey { columns: k, .. }
                    | ConstraintDef::Unique { columns: k, .. } => k == columns,
                    _ => false,
                });
                model.edges.push(ErEdge {
                    from,
                    to,
                    columns: columns
                        .iter()
                        .cloned()
                        .zip(
                            target_columns
                                .iter()
                                .cloned()
                                .chain(std::iter::repeat(String::new())),
                        )
                        .collect(),
                    unique,
                    nullable: columns
                        .iter()
                        .any(|n| t.column(n).is_some_and(|c| c.nullable)),
                });
            }
        }
        model
    }
}

/// Box positions (top-left) and sizes, in the diagram's own units.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ErLayout {
    /// Top-left corner of each table box, indexed like [`ErModel::tables`].
    pub positions: Vec<(f32, f32)>,
    /// Width and height of each table box, indexed like [`ErModel::tables`].
    pub sizes: Vec<(f32, f32)>,
}

impl ErLayout {
    /// Moves down each box that covers one above it. Saved positions need it: the tables may
    /// have grown since, or were placed while their columns were hidden.
    pub fn separate(&mut self) {
        let mut order: Vec<usize> = (0..self.positions.len().min(self.sizes.len())).collect();
        order.sort_by(|&a, &b| {
            let ((ax, ay), (bx, by)) = (self.positions[a], self.positions[b]);
            ay.total_cmp(&by).then(ax.total_cmp(&bx))
        });
        for (k, &i) in order.iter().enumerate() {
            // Each move goes past one of the boxes placed so far, so this ends.
            while let Some(&under) = order[..k].iter().find(|&&j| self.overlap(i, j)) {
                self.positions[i].1 = self.positions[under].1 + self.sizes[under].1 + ROW_GAP;
            }
        }
    }

    fn overlap(&self, i: usize, j: usize) -> bool {
        let ((ax, ay), (aw, ah)) = (self.positions[i], self.sizes[i]);
        let ((bx, by), (bw, bh)) = (self.positions[j], self.sizes[j]);
        ax < bx + bw && bx < ax + aw && ay < by + bh && by < ay + ah
    }
}

const LAYER_GAP: f32 = 80.0;
const ROW_GAP: f32 = 30.0;
/// Between two tables without a foreign key, side by side.
const LONE_GAP: f32 = 32.0;
/// Width over height the rows of tables without a foreign key aim at.
const LONE_ASPECT: f32 = 1.6;
const BARYCENTER_PASSES: usize = 4;

/// A layered layout (Sugiyama style), deterministic: the same model gives the same boxes.
/// Referenced tables sit in earlier layers than their referrers (cycles are broken by
/// reversing the edge from the later table name); within a layer, four barycenter passes
/// order the boxes by their neighbours; boxes are sized by `measure`.
pub fn layout(model: &ErModel, measure: &dyn Fn(&ErTable) -> (f32, f32)) -> ErLayout {
    let n = model.tables.len();
    let sizes: Vec<(f32, f32)> = model.tables.iter().map(measure).collect();
    if n == 0 {
        return ErLayout::default();
    }
    // Directed edges parent → child over distinct pairs, self references left out.
    let name = |i: usize| model.tables[i].table.name.as_str();
    let mut pairs: BTreeSet<(usize, usize)> = BTreeSet::new();
    for e in &model.edges {
        if e.from != e.to {
            pairs.insert((e.to, e.from));
        }
    }
    // Break cycles: a DFS in name order; an edge back to a node on the stack is reversed.
    let mut order: Vec<usize> = (0..n).collect();
    order.sort_by(|&a, &b| name(a).cmp(name(b)));
    let mut out: Vec<Vec<usize>> = vec![Vec::new(); n];
    for &(p, c) in &pairs {
        out[p].push(c);
    }
    for list in &mut out {
        list.sort_by(|&a, &b| name(a).cmp(name(b)));
    }
    let mut state = vec![0u8; n]; // 0 new, 1 on the stack, 2 done
    let mut dag: BTreeSet<(usize, usize)> = BTreeSet::new();
    fn visit(v: usize, out: &[Vec<usize>], state: &mut [u8], dag: &mut BTreeSet<(usize, usize)>) {
        state[v] = 1;
        for &w in &out[v] {
            match state[w] {
                1 => {
                    // A back edge closes a cycle: keep it the other way round.
                    dag.insert((w, v));
                }
                0 => {
                    dag.insert((v, w));
                    visit(w, out, state, dag);
                }
                _ => {
                    dag.insert((v, w));
                }
            }
        }
        state[v] = 2;
    }
    for &v in &order {
        if state[v] == 0 {
            visit(v, &out, &mut state, &mut dag);
        }
    }
    // Reversing can still leave two-node cycles in `dag` (both directions): drop the one
    // from the later name.
    let both: Vec<(usize, usize)> = dag
        .iter()
        .copied()
        .filter(|&(a, b)| dag.contains(&(b, a)) && name(a) > name(b))
        .collect();
    for e in both {
        dag.remove(&e);
    }
    // Longest-path layers, in a topological sweep.
    let mut incoming = vec![0usize; n];
    let mut children: Vec<Vec<usize>> = vec![Vec::new(); n];
    for &(p, c) in &dag {
        incoming[c] += 1;
        children[p].push(c);
    }
    let mut layer = vec![0usize; n];
    let mut ready: Vec<usize> = order
        .iter()
        .copied()
        .filter(|&v| incoming[v] == 0)
        .collect();
    let mut placed = 0;
    while let Some(v) = ready.pop() {
        placed += 1;
        for &c in &children[v] {
            layer[c] = layer[c].max(layer[v] + 1);
            incoming[c] -= 1;
            if incoming[c] == 0 {
                ready.push(c);
            }
        }
    }
    debug_assert_eq!(placed, n, "the graph is acyclic by construction");
    let depth = layer.iter().copied().max().unwrap_or(0) + 1;
    let mut columns: Vec<Vec<usize>> = vec![Vec::new(); depth];
    let linked: BTreeSet<usize> = pairs.iter().flat_map(|&(a, b)| [a, b]).collect();
    let (joined, alone): (Vec<usize>, Vec<usize>) = order.iter().partition(|v| linked.contains(v));
    for v in joined {
        columns[layer[v]].push(v);
    }
    // Barycenter ordering over the original (undirected) neighbours.
    let mut neighbours: Vec<Vec<usize>> = vec![Vec::new(); n];
    for &(a, b) in &pairs {
        neighbours[a].push(b);
        neighbours[b].push(a);
    }
    let mut rank = vec![0f32; n];
    let set_ranks = |columns: &[Vec<usize>], rank: &mut [f32]| {
        for col in columns {
            for (i, &v) in col.iter().enumerate() {
                rank[v] = i as f32;
            }
        }
    };
    set_ranks(&columns, &mut rank);
    for pass in 0..BARYCENTER_PASSES {
        let layers: Vec<usize> = if pass % 2 == 0 {
            (1..depth).collect()
        } else {
            (0..depth.saturating_sub(1)).rev().collect()
        };
        for l in layers {
            let reference = if pass % 2 == 0 { l - 1 } else { l + 1 };
            let mut keyed: Vec<(f32, usize)> = columns[l]
                .iter()
                .map(|&v| {
                    let linked: Vec<f32> = neighbours[v]
                        .iter()
                        .filter(|&&w| layer[w] == reference)
                        .map(|&w| rank[w])
                        .collect();
                    let key = if linked.is_empty() {
                        rank[v]
                    } else {
                        linked.iter().sum::<f32>() / linked.len() as f32
                    };
                    (key, v)
                })
                .collect();
            keyed.sort_by(|a, b| a.0.total_cmp(&b.0).then_with(|| name(a.1).cmp(name(b.1))));
            columns[l] = keyed.into_iter().map(|(_, v)| v).collect();
            set_ranks(&columns, &mut rank);
        }
    }
    // Coordinates: layers left to right, boxes stacked top to bottom.
    let mut positions = vec![(0f32, 0f32); n];
    let mut x = 0f32;
    let mut top = 0f32;
    for col in columns.iter().filter(|col| !col.is_empty()) {
        let width = col.iter().map(|&v| sizes[v].0).fold(0f32, f32::max);
        let mut y = 0f32;
        for &v in col {
            positions[v] = (x, y);
            y += sizes[v].1 + ROW_GAP;
        }
        x += width + LAYER_GAP;
        top = top.max(y);
    }
    // The tables without a foreign key: rows below, in name order. In one column they
    // would make the diagram so tall that nothing in it can be read.
    let area: f32 = alone
        .iter()
        .map(|&v| (sizes[v].0 + LONE_GAP) * (sizes[v].1 + ROW_GAP))
        .sum();
    let row_width = (area * LONE_ASPECT).sqrt().max(x - LAYER_GAP);
    let (mut x, mut row_height) = (0f32, 0f32);
    for &v in &alone {
        if x > 0.0 && x + sizes[v].0 > row_width {
            top += row_height + ROW_GAP;
            (x, row_height) = (0.0, 0.0);
        }
        positions[v] = (x, top);
        x += sizes[v].0 + LONE_GAP;
        row_height = row_height.max(sizes[v].1);
    }
    ErLayout { positions, sizes }
}

/// The line of a foreign key between two boxes.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ErRoute {
    /// From the referencing box to the referenced one: out, up or down, and in.
    pub points: [(f32, f32); 4],
    /// Which way the line leaves the referencing box: 1 to the right, -1 to the left.
    pub from_side: f32,
    /// Which way the referenced box faces the line, like `from_side`.
    pub to_side: f32,
}

/// Routes a foreign key between the boxes `a` (referencing) and `b` (referenced), each
/// `(x, y, width, height)`, joining them at the heights `ya` and `yb`: normally those of
/// the two columns. The vertical part runs in the free space beside the box on the right,
/// so it does not pass behind a table that sits between the two.
pub fn route(a: (f32, f32, f32, f32), b: (f32, f32, f32, f32), ya: f32, yb: f32) -> ErRoute {
    let (a_right, b_right) = (a.0 + a.2, b.0 + b.2);
    let (x1, x2, mid, from_side, to_side) = if a_right <= b.0 {
        let gap = ((b.0 - a_right) / 2.0).min(LAYER_GAP / 2.0);
        (a_right, b.0, b.0 - gap, 1.0, -1.0)
    } else if b_right <= a.0 {
        let gap = ((a.0 - b_right) / 2.0).min(LAYER_GAP / 2.0);
        (a.0, b_right, a.0 - gap, -1.0, 1.0)
    } else {
        // One above the other: the line goes around their right side.
        let mid = a_right.max(b_right) + LAYER_GAP / 4.0;
        (a_right, b_right, mid, 1.0, 1.0)
    };
    ErRoute {
        points: [(x1, ya), (mid, ya), (mid, yb), (x2, yb)],
        from_side,
        to_side,
    }
}

/// Colors of the SVG export, as `#rrggbb`.
#[derive(Clone, Debug)]
pub struct ErColors {
    /// Canvas fill.
    pub background: String,
    /// Table box body fill.
    pub box_fill: String,
    /// Table header fill.
    pub header_fill: String,
    /// Box and header outline.
    pub border: String,
    /// Main text.
    pub text: String,
    /// Secondary text, such as column types.
    pub muted: String,
    /// Foreign key lines.
    pub edge: String,
}

impl Default for ErColors {
    fn default() -> Self {
        Self {
            background: "#ffffff".into(),
            box_fill: "#f6f7f9".into(),
            header_fill: "#dde3ee".into(),
            border: "#8a94a6".into(),
            text: "#1d2330".into(),
            muted: "#667085".into(),
            edge: "#3b6fd4".into(),
        }
    }
}

fn esc(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

/// The diagram as SVG: boxes with their columns (primary and foreign keys marked), elbow
/// edges with a crow's foot at the many side.
pub fn to_svg(model: &ErModel, layout: &ErLayout, colors: &ErColors) -> String {
    const HEADER: f32 = 26.0;
    const LINE: f32 = 18.0;
    let pad = 20.0;
    let (mut w, mut h) = (0f32, 0f32);
    for (p, s) in layout.positions.iter().zip(&layout.sizes) {
        w = w.max(p.0 + s.0);
        h = h.max(p.1 + s.1);
    }
    let mut svg = format!(
        "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"{}\" height=\"{}\" viewBox=\"{} {} {} {}\" \
         font-family=\"monospace\" font-size=\"12\">\n<rect x=\"{}\" y=\"{}\" width=\"{}\" height=\"{}\" fill=\"{}\"/>\n",
        w + 2.0 * pad,
        h + 2.0 * pad,
        -pad,
        -pad,
        w + 2.0 * pad,
        h + 2.0 * pad,
        -pad,
        -pad,
        w + 2.0 * pad,
        h + 2.0 * pad,
        colors.background
    );
    for e in &model.edges {
        let (Some(a), Some(b)) = (layout.positions.get(e.from), layout.positions.get(e.to)) else {
            continue;
        };
        let (sa, sb) = (layout.sizes[e.from], layout.sizes[e.to]);
        if e.from == e.to {
            // A self reference loops out of the right edge.
            let x1 = a.0 + sa.0;
            let y1 = a.1 + HEADER / 2.0;
            svg.push_str(&format!(
                "<path d=\"M {x1} {y1} h 20 v 24 h -20\" fill=\"none\" stroke=\"{}\"/>\n",
                colors.edge
            ));
            continue;
        }
        // The line joins the two columns.
        let row = |table: usize, column: Option<&String>, top: f32, height: f32| {
            let at = column.and_then(|c| {
                let columns = &model.tables.get(table)?.columns;
                columns.iter().position(|k| k.name == *c)
            });
            at.map_or(top + height / 2.0, |k| {
                top + (HEADER + LINE * (k as f32 + 0.5)).min(height)
            })
        };
        let ends = e.columns.first();
        let route = route(
            (a.0, a.1, sa.0, sa.1),
            (b.0, b.1, sb.0, sb.1),
            row(e.from, ends.map(|c| &c.0), a.1, sa.1),
            row(e.to, ends.map(|c| &c.1), b.1, sb.1),
        );
        let [(x1, y1), (mid, _), (_, y2), (x2, _)] = route.points;
        svg.push_str(&format!(
            "<path d=\"M {x1} {y1} H {mid} V {y2} H {x2}\" fill=\"none\" stroke=\"{}\"/>\n",
            colors.edge
        ));
        // The crow's foot sits at the referencing table unless the key is unique.
        if !e.unique {
            let dir = route.from_side;
            svg.push_str(&format!(
                "<path d=\"M {} {y1} L {x1} {} M {} {y1} L {x1} {}\" stroke=\"{}\"/>\n",
                x1 + dir * 10.0,
                y1 - 6.0,
                x1 + dir * 10.0,
                y1 + 6.0,
                colors.edge
            ));
        }
    }
    for (i, t) in model.tables.iter().enumerate() {
        let (x, y) = layout.positions[i];
        let (bw, bh) = layout.sizes[i];
        svg.push_str(&format!(
            "<rect x=\"{x}\" y=\"{y}\" width=\"{bw}\" height=\"{bh}\" fill=\"{}\" stroke=\"{}\"/>\n\
             <rect x=\"{x}\" y=\"{y}\" width=\"{bw}\" height=\"{HEADER}\" fill=\"{}\" stroke=\"{}\"/>\n\
             <text x=\"{}\" y=\"{}\" fill=\"{}\" font-weight=\"bold\">{}</text>\n",
            colors.box_fill, colors.border, colors.header_fill, colors.border,
            x + 8.0, y + 17.0, colors.text, esc(&t.table.name)
        ));
        for (k, c) in t.columns.iter().enumerate() {
            let cy = y + HEADER + LINE * (k as f32 + 1.0) - 5.0;
            let mark = match (c.pk, c.fk) {
                (true, true) => "PK FK",
                (true, false) => "PK",
                (false, true) => "FK",
                _ => "",
            };
            svg.push_str(&format!(
                "<text x=\"{}\" y=\"{cy}\" fill=\"{}\">{}</text>\
                 <text x=\"{}\" y=\"{cy}\" fill=\"{}\">{}</text>\
                 <text x=\"{}\" y=\"{cy}\" fill=\"{}\" text-anchor=\"end\">{}</text>\n",
                x + 8.0,
                colors.muted,
                mark,
                x + 52.0,
                colors.text,
                esc(&c.name),
                x + bw - 8.0,
                colors.muted,
                esc(&c.type_name)
            ));
        }
    }
    svg.push_str("</svg>\n");
    svg
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn boxes_that_cover_each_other_are_separated() {
        let mut layout = ErLayout {
            positions: vec![(0.0, 40.0), (0.0, 0.0), (200.0, 0.0), (0.0, 60.0)],
            sizes: vec![(100.0, 50.0), (100.0, 90.0), (100.0, 90.0), (100.0, 50.0)],
        };
        layout.separate();
        let first = 90.0 + ROW_GAP;
        let expected = [
            (0.0, first),
            (0.0, 0.0),
            (200.0, 0.0),
            (0.0, first + 50.0 + ROW_GAP),
        ];
        assert_eq!(layout.positions, expected);
        layout.separate();
        assert_eq!(layout.positions, expected);
    }

    fn table(name: &str, columns: usize) -> ErTable {
        ErTable {
            table: TableRef {
                database: None,
                schema: Some("s".into()),
                name: name.into(),
            },
            columns: (0..columns)
                .map(|i| ErColumn {
                    name: format!("c{i}"),
                    type_name: "int".into(),
                    pk: i == 0,
                    fk: false,
                    nullable: false,
                })
                .collect(),
        }
    }

    fn edge(from: usize, to: usize) -> ErEdge {
        ErEdge {
            from,
            to,
            columns: vec![("c1".into(), "c0".into())],
            unique: false,
            nullable: false,
        }
    }

    #[test]
    fn foreign_keys_match_the_target_schema() {
        use crate::schema::{ColumnDef, FkAction, TableDef};
        let mut orders = TableDef::new(TableRef {
            database: None,
            schema: Some("s".into()),
            name: "orders".into(),
        });
        orders.columns.push(ColumnDef {
            name: "customer".into(),
            type_name: "integer".into(),
            nullable: true,
            ..Default::default()
        });
        orders.constraints.push(ConstraintDef::ForeignKey {
            name: Some("fk".into()),
            columns: vec!["customer".into()],
            target: TableRef {
                database: None,
                schema: Some("other".into()),
                name: "customers".into(),
            },
            target_columns: vec!["id".into()],
            on_update: FkAction::NoAction,
            on_delete: FkAction::NoAction,
            deferrable: false,
            initially_deferred: false,
        });
        let customers = TableDef::new(TableRef {
            database: None,
            schema: Some("s".into()),
            name: "customers".into(),
        });
        let snapshot = SchemaSnapshot {
            engine: "test".into(),
            schema: "s".into(),
            objects: vec![ObjectDef::Table(orders), ObjectDef::Table(customers)],
            dependencies: Vec::new(),
        };
        assert!(
            ErModel::from_snapshot(&snapshot, None).edges.is_empty(),
            "a foreign key into another schema is not an edge"
        );
    }

    fn measure(t: &ErTable) -> (f32, f32) {
        (
            120.0 + t.table.name.len() as f32,
            26.0 + 18.0 * t.columns.len() as f32,
        )
    }

    fn overlaps(l: &ErLayout) -> Option<(usize, usize)> {
        for i in 0..l.positions.len() {
            for j in i + 1..l.positions.len() {
                let (a, b) = (l.positions[i], l.positions[j]);
                let (sa, sb) = (l.sizes[i], l.sizes[j]);
                if a.0 < b.0 + sb.0 && b.0 < a.0 + sa.0 && a.1 < b.1 + sb.1 && b.1 < a.1 + sa.1 {
                    return Some((i, j));
                }
            }
        }
        None
    }

    #[test]
    fn layout_deterministic_and_non_overlapping() {
        // A pseudo-random graph of 200 tables and 300 foreign keys, cycles included.
        let mut seed = 0x2545_F491_4F6C_DD1Du64;
        let mut next = move |m: usize| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed % m as u64) as usize
        };
        let model = ErModel {
            tables: (0..200)
                .map(|i| table(&format!("t{i:03}"), 2 + i % 9))
                .collect(),
            edges: (0..300).map(|_| edge(next(200), next(200))).collect(),
        };
        let one = layout(&model, &measure);
        let two = layout(&model, &measure);
        assert_eq!(one, two, "the same model gives the same layout");
        assert_eq!(overlaps(&one), None);
        assert_eq!(one.positions.len(), 200);
    }

    #[test]
    fn tables_without_foreign_keys_fill_rows_below_the_others() {
        // Two linked tables and thirty on their own, as many small schemas have.
        let tables: Vec<ErTable> = (0..32).map(|i| table(&format!("t{i:02}"), 4)).collect();
        let model = ErModel {
            tables,
            edges: vec![edge(1, 0), edge(5, 5)],
        };
        let l = layout(&model, &measure);
        assert_eq!(overlaps(&l), None);
        let (w, h) = (0..32).fold((0f32, 0f32), |(w, h), i| {
            let ((x, y), (bw, bh)) = (l.positions[i], l.sizes[i]);
            (w.max(x + bw), h.max(y + bh))
        });
        assert!((0.8..3.0).contains(&(w / h)), "{w} x {h}");
        // The linked ones come first, above every other.
        let bottom = l.positions[0].1 + l.sizes[0].1;
        assert!((2..32).all(|i| l.positions[i].1 > bottom));
        // Rows read in name order.
        assert!(l.positions[3].0 > l.positions[2].0);
        assert_eq!(l.positions[3].1, l.positions[2].1);
    }

    #[test]
    fn er_cycles_and_self_loops() {
        // Names: a ⇄ b (a cycle), c → c (a self reference), z → y → x (a chain).
        let model = ErModel {
            tables: ["a", "b", "c", "x", "y", "z"].map(|n| table(n, 3)).to_vec(),
            edges: vec![edge(0, 1), edge(1, 0), edge(2, 2), edge(5, 4), edge(4, 3)],
        };
        let l = layout(&model, &measure);
        assert_eq!(overlaps(&l), None);
        // Referenced tables come first: x, then y, then z, left to right.
        assert!(l.positions[3].0 < l.positions[4].0);
        assert!(l.positions[4].0 < l.positions[5].0);
        // The cycle still separates its two tables.
        assert_ne!(l.positions[0].0, l.positions[1].0);
        // The self reference is drawn as a loop.
        let svg = to_svg(&model, &l, &ErColors::default());
        assert!(svg.contains("h 20 v 24 h -20"), "{svg}");
    }

    #[test]
    fn a_line_joins_the_columns_and_passes_beside_the_table_between() {
        // c references a (column c1 → c0), b sits between them.
        let model = ErModel {
            tables: ["a", "b", "c"].map(|n| table(n, 3)).to_vec(),
            edges: vec![edge(2, 0), edge(2, 1), edge(1, 0)],
        };
        let l = layout(&model, &measure);
        let rect = |i: usize| {
            (
                l.positions[i].0,
                l.positions[i].1,
                l.sizes[i].0,
                l.sizes[i].1,
            )
        };
        let r = route(rect(2), rect(0), 50.0, 30.0);
        let mid = r.points[1].0;
        let b = rect(1);
        assert!(mid > b.0 + b.2 && mid < rect(2).0, "{r:?} against {b:?}");
        assert_eq!((r.points[0].1, r.points[3].1), (50.0, 30.0));
        // Boxes one above the other: the line goes around, not through them.
        let r = route(
            (0.0, 0.0, 100.0, 50.0),
            (0.0, 90.0, 140.0, 50.0),
            20.0,
            100.0,
        );
        assert!(r.points[1].0 > 140.0, "{r:?}");
        assert_eq!((r.from_side, r.to_side), (1.0, 1.0));
        // In the picture, the line starts at the row of c1 and ends at the row of c0.
        let svg = to_svg(&model, &l, &ErColors::default());
        let start = l.positions[2].1 + 26.0 + 18.0 * 1.5;
        let end = l.positions[0].1 + 26.0 + 18.0 * 0.5;
        assert!(
            svg.contains(&format!("{} {start} H ", l.positions[2].0))
                && svg.contains(&format!("V {end} H")),
            "{svg}"
        );
    }

    #[test]
    fn svg_escapes_names() {
        let model = ErModel {
            tables: vec![table("a<b>&\"c", 2)],
            edges: Vec::new(),
        };
        let l = layout(&model, &measure);
        let svg = to_svg(&model, &l, &ErColors::default());
        assert!(svg.starts_with("<svg "));
        assert!(svg.contains("a&lt;b&gt;&amp;&quot;c"), "{svg}");
        assert!(!svg.contains("a<b>"));
        assert!(svg.trim_end().ends_with("</svg>"));
    }
}
