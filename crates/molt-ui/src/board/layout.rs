// SPDX-License-Identifier: GPL-3.0-or-later
//! The board graph's layout (`docs_archive/robo_scrum/board_graph.md` §5): rows from
//! dependencies, columns from priority, derived joins, and pixel geometry.
//! Pure; no crossing reduction - priority fixes the order inside a row.

use std::collections::{BTreeMap, BTreeSet, HashMap};

/// One task of the board, in priority order.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct TaskIn {
    pub id: String,
    pub waits_for: Vec<String>,
    /// A time conditional.
    pub conditional: bool,
    pub closed: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) enum NodeId {
    Task(String),
    /// Index into `Layout::joins`, numbered by row, then column.
    Join(usize),
}

/// A palette slot; `wrapped` counts how often the palette ran out before it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Colour {
    pub index: usize,
    pub wrapped: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Node {
    pub id: NodeId,
    pub row: usize,
    pub col: usize,
    pub conditional: bool,
    pub closed: bool,
    /// A join's colour.
    pub colour: Option<Colour>,
    /// A task's chips: the colours of the joins it feeds.
    pub chips: Vec<Colour>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Join {
    /// In priority order.
    pub preds: Vec<String>,
    pub dependents: Vec<String>,
    pub colour: Colour,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Edge {
    pub from: NodeId,
    pub to: NodeId,
    pub colour: Option<Colour>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Layout {
    /// By row, then column.
    pub nodes: Vec<Node>,
    pub joins: Vec<Join>,
    pub edges: Vec<Edge>,
    /// The task ids in priority order.
    pub order: Vec<String>,
    /// The input had a cycle; edges were dropped to break it.
    pub cyclic: bool,
}

/// Logical pixels.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Metrics {
    pub card_w: f32,
    pub card_h: f32,
    pub gap_x: f32,
    pub gap_y: f32,
    /// A join's side.
    pub join: f32,
    /// An edge's stroke width.
    pub line: f32,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct Rect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Placed {
    pub id: NodeId,
    pub rect: Rect,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct EdgeGeom {
    pub from: NodeId,
    pub to: NodeId,
    pub colour: Option<Colour>,
    /// Down, across, down; one segment when straight.
    pub segments: Vec<Rect>,
    /// The target's top centre.
    pub head: (f32, f32),
}

#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Geometry {
    pub nodes: Vec<Placed>,
    pub edges: Vec<EdgeGeom>,
    pub width: f32,
    pub height: f32,
    pub order: Vec<String>,
}

/// What connect mode offers from one task.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct ConnectTargets {
    /// Tasks it may newly wait for without closing a cycle.
    pub add: BTreeSet<String>,
    /// Its current predecessors.
    pub lift: BTreeSet<String>,
}

/// Lays one board out; `palette` is the number of join colours.
pub(crate) fn layout(tasks: &[TaskIn], palette: usize) -> Layout {
    let palette = palette.max(1);
    let (kept, index) = dedup(tasks);
    let n = kept.len();
    let raw: Vec<Vec<usize>> = kept
        .iter()
        .map(|t| {
            let mut p: Vec<usize> = t.waits_for.iter().filter_map(|w| index.get(w.as_str()).copied()).collect();
            p.sort_unstable();
            p.dedup();
            p
        })
        .collect();
    let (preds, topo, cyclic) = acyclic(&raw);

    let mut row = vec![0usize; n];
    let mut groups: BTreeMap<&[usize], usize> = BTreeMap::new();
    let mut group_row: Vec<usize> = Vec::new();
    let mut group_deps: Vec<Vec<usize>> = Vec::new();
    let mut group_of: Vec<Option<usize>> = vec![None; n];
    for &i in &topo {
        row[i] = match preds[i].as_slice() {
            [] => 0,
            [p] => row[*p] + 1,
            ps => {
                let g = *groups.entry(ps).or_insert_with(|| {
                    group_row.push(ps.iter().map(|p| row[*p]).max().unwrap_or(0) + 1);
                    group_deps.push(Vec::new());
                    group_row.len() - 1
                });
                group_deps[g].push(i);
                group_of[i] = Some(g);
                group_row[g] + 1
            }
        };
    }

    // (row, task after join, priority, task index or group)
    let mut items: Vec<(usize, bool, usize, usize)> = (0..n).map(|i| (row[i], true, i, i)).collect();
    for (g, deps) in group_deps.iter_mut().enumerate() {
        deps.sort_unstable();
        items.push((group_row[g], false, deps.first().copied().unwrap_or(0), g));
    }
    items.sort_unstable();

    let mut join_no = vec![0usize; group_deps.len()];
    let mut by_join: Vec<usize> = Vec::with_capacity(group_deps.len());
    for &(_, is_task, _, item) in &items {
        if !is_task {
            join_no[item] = by_join.len();
            by_join.push(item);
        }
    }
    let mut group_preds: Vec<&[usize]> = vec![&[]; group_deps.len()];
    for (ps, &g) in &groups {
        group_preds[g] = ps;
    }
    let colour = |k: usize| Colour { index: k % palette, wrapped: k / palette };
    let mut chips: Vec<Vec<Colour>> = vec![Vec::new(); n];
    let mut joins = Vec::with_capacity(by_join.len());
    for (k, &g) in by_join.iter().enumerate() {
        for &p in group_preds[g] {
            chips[p].push(colour(k));
        }
        joins.push(Join {
            preds: group_preds[g].iter().map(|&p| kept[p].id.clone()).collect(),
            dependents: group_deps[g].iter().map(|&d| kept[d].id.clone()).collect(),
            colour: colour(k),
        });
    }

    let tid = |i: usize| NodeId::Task(kept[i].id.clone());
    let mut nodes = Vec::with_capacity(items.len());
    let mut edges = Vec::new();
    let (mut col, mut last_row) = (0, None);
    for &(r, is_task, _, item) in &items {
        if last_row != Some(r) {
            last_row = Some(r);
            col = 0;
        }
        if is_task {
            match (group_of[item], preds[item].as_slice()) {
                (Some(g), _) => {
                    let k = join_no[g];
                    edges.push(Edge { from: NodeId::Join(k), to: tid(item), colour: Some(colour(k)) });
                }
                (None, [p]) => edges.push(Edge { from: tid(*p), to: tid(item), colour: None }),
                _ => {}
            }
            nodes.push(Node {
                id: tid(item),
                row: r,
                col,
                conditional: kept[item].conditional,
                closed: kept[item].closed,
                colour: None,
                chips: std::mem::take(&mut chips[item]),
            });
        } else {
            let k = join_no[item];
            let c = colour(k);
            edges.extend(group_preds[item].iter().map(|&p| Edge { from: tid(p), to: NodeId::Join(k), colour: Some(c) }));
            nodes.push(Node {
                id: NodeId::Join(k),
                row: r,
                col,
                conditional: false,
                closed: false,
                colour: Some(c),
                chips: Vec::new(),
            });
        }
        col += 1;
    }

    Layout { nodes, joins, edges, order: kept.iter().map(|t| t.id.clone()).collect(), cyclic }
}

/// The first task per id, and id -> position.
fn dedup(tasks: &[TaskIn]) -> (Vec<&TaskIn>, HashMap<&str, usize>) {
    let mut index = HashMap::with_capacity(tasks.len());
    let mut kept = Vec::with_capacity(tasks.len());
    for t in tasks {
        if !index.contains_key(t.id.as_str()) {
            index.insert(t.id.as_str(), kept.len());
            kept.push(t);
        }
    }
    (kept, index)
}

/// Kahn's order; when stuck, the best-priority waiting task drops its
/// unfinished predecessors. What is finished when stuck does not depend on
/// the visiting order, so the break is deterministic.
fn acyclic(preds: &[Vec<usize>]) -> (Vec<Vec<usize>>, Vec<usize>, bool) {
    let n = preds.len();
    let mut succ = vec![Vec::new(); n];
    for (i, ps) in preds.iter().enumerate() {
        for &p in ps {
            succ[p].push(i);
        }
    }
    let mut missing: Vec<usize> = preds.iter().map(Vec::len).collect();
    let mut ready: Vec<usize> = (0..n).filter(|&i| missing[i] == 0).collect();
    let mut done = vec![false; n];
    let mut out = preds.to_vec();
    let mut topo = Vec::with_capacity(n);
    let (mut cyclic, mut forced) = (false, 0);
    while topo.len() < n {
        let i = match ready.pop() {
            Some(i) => i,
            None => {
                while done[forced] {
                    forced += 1;
                }
                cyclic = true;
                out[forced].retain(|&p| done[p]);
                forced
            }
        };
        if done[i] {
            continue;
        }
        done[i] = true;
        topo.push(i);
        for &s in &succ[i] {
            missing[s] -= 1;
            if missing[s] == 0 && !done[s] {
                ready.push(s);
            }
        }
    }
    (out, topo, cyclic)
}

/// Pixel geometry: rows of card height, each packed from the left.
pub(crate) fn geometry(layout: &Layout, m: &Metrics) -> Geometry {
    let row_y = |r: usize| r as f32 * (m.card_h + m.gap_y);
    let mut nodes = Vec::with_capacity(layout.nodes.len());
    let mut at: HashMap<&NodeId, (Rect, usize)> = HashMap::with_capacity(layout.nodes.len());
    let (mut x, mut last_row, mut width, mut rows) = (0.0f32, None, 0.0f32, 0usize);
    for n in &layout.nodes {
        if last_row != Some(n.row) {
            last_row = Some(n.row);
            x = 0.0;
        }
        let rect = match n.id {
            NodeId::Task(_) => Rect { x, y: row_y(n.row), w: m.card_w, h: m.card_h },
            NodeId::Join(_) => Rect { x, y: row_y(n.row) + (m.card_h - m.join) / 2.0, w: m.join, h: m.join },
        };
        x += rect.w + m.gap_x;
        width = width.max(rect.x + rect.w);
        rows = rows.max(n.row + 1);
        at.insert(&n.id, (rect, n.row));
        nodes.push(Placed { id: n.id.clone(), rect });
    }
    let height = if rows == 0 { 0.0 } else { rows as f32 * m.card_h + (rows - 1) as f32 * m.gap_y };

    let edges = layout
        .edges
        .iter()
        .filter_map(|e| {
            let (s, _) = at.get(&e.from)?;
            let (t, t_row) = at.get(&e.to)?;
            let (segments, head) = route(*s, *t, row_y(*t_row) - m.gap_y / 2.0, m.line);
            Some(EdgeGeom { from: e.from.clone(), to: e.to.clone(), colour: e.colour, segments, head })
        })
        .collect();
    Geometry { nodes, edges, width, height, order: layout.order.clone() }
}

/// Down from `s`'s bottom centre to `lane`, across, down to `t`'s top centre.
fn route(s: Rect, t: Rect, lane: f32, line: f32) -> (Vec<Rect>, (f32, f32)) {
    let half = line / 2.0;
    let (sx, sy) = (s.x + s.w / 2.0, s.y + s.h);
    let (tx, ty) = (t.x + t.w / 2.0, t.y);
    if (sx - tx).abs() < f32::EPSILON {
        return (vec![Rect { x: sx - half, y: sy, w: line, h: (ty - sy).max(0.0) }], (tx, ty));
    }
    let lane = lane.max(sy).min(ty.max(sy));
    let segments = vec![
        Rect { x: sx - half, y: sy, w: line, h: (lane - sy + half).max(0.0) },
        Rect { x: sx.min(tx) - half, y: lane - half, w: (sx - tx).abs() + line, h: line },
        Rect { x: tx - half, y: lane - half, w: line, h: (ty - lane + half).max(0.0) },
    ];
    (segments, (tx, ty))
}

/// Connect mode's offer for `from`.
pub(crate) fn connect_targets(tasks: &[TaskIn], from: &str) -> ConnectTargets {
    let (kept, index) = dedup(tasks);
    let Some(&start) = index.get(from) else { return ConnectTargets::default() };
    let mut succ = vec![Vec::new(); kept.len()];
    for (i, t) in kept.iter().enumerate() {
        for w in &t.waits_for {
            if let Some(&p) = index.get(w.as_str()) {
                succ[p].push(i);
            }
        }
    }
    let mut blocked = vec![false; kept.len()];
    blocked[start] = true;
    let mut stack = vec![start];
    while let Some(i) = stack.pop() {
        for &s in &succ[i] {
            if !blocked[s] {
                blocked[s] = true;
                stack.push(s);
            }
        }
    }
    let lift: BTreeSet<String> =
        kept[start].waits_for.iter().filter(|w| w.as_str() != from && index.contains_key(w.as_str())).cloned().collect();
    let add = kept
        .iter()
        .enumerate()
        .filter(|(i, t)| !blocked[*i] && !lift.contains(&t.id))
        .map(|(_, t)| t.id.clone())
        .collect();
    ConnectTargets { add, lift }
}

/// The `task_place` a drop at (x, y) means: `Some(before)`, `before` None
/// for last; None when the order would not change or no card is within
/// `reach`.
pub(crate) fn drop_place(g: &Geometry, dragged: &str, x: f32, y: f32, reach: f32) -> Option<Option<String>> {
    let d = g.order.iter().position(|id| id == dragged)?;
    let mut best: Option<(f32, &str, Rect)> = None;
    for p in &g.nodes {
        let NodeId::Task(id) = &p.id else { continue };
        let r = p.rect;
        let dx = (r.x - x).max(x - (r.x + r.w)).max(0.0);
        let dy = (r.y - y).max(y - (r.y + r.h)).max(0.0);
        let dist = dx * dx + dy * dy;
        if best.map_or(true, |(b, _, _)| dist < b) {
            best = Some((dist, id, r));
        }
    }
    let (dist, target, r) = best?;
    if dist > reach * reach {
        return None;
    }
    let before = if x < r.x + r.w / 2.0 {
        Some(target)
    } else {
        let t = g.order.iter().position(|id| id == target)?;
        g.order[t + 1..].iter().map(String::as_str).find(|id| *id != dragged)
    };
    if before == Some(dragged) || before == g.order.get(d + 1).map(String::as_str) {
        return None;
    }
    Some(before.map(String::from))
}

#[cfg(test)]
mod tests;
