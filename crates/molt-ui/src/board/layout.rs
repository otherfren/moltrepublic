// SPDX-License-Identifier: GPL-3.0-or-later
//! The board graph's layout (`docs_archive/robo_scrum/robo_scrum_concept.md` §7): rows
//! from dependencies, each node under its predecessors in priority order
//! (gaps allowed), a join only where it lowers the contacts of the edges
//! it replaces, and pixel geometry. Pure.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

/// The predecessor lines a join box shows; past it the last reads "...".
pub(crate) const JOIN_LINES: usize = 4;

/// What the search for joins may cost, in compared pairs of edges: past it
/// the rest stays direct, so no card's graph holds up the window.
const JOIN_WORK: usize = 100_000_000;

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
    /// One line of a join box.
    pub join_line: f32,
    /// An edge's stroke width.
    pub line: f32,
}

/// A join box's height: its heading and one line per predecessor, capped.
pub(crate) fn join_height(m: &Metrics, preds: usize) -> f32 {
    m.join_line * (preds.min(JOIN_LINES) as f32 + 1.5)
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
    /// One straight segment, three for a bend or five around an obstacle.
    pub segments: Vec<Rect>,
    /// The target's top centre.
    pub head: (f32, f32),
}

impl EdgeGeom {
    /// Start, first horizontal lane, vertical channel and final horizontal lane.
    pub fn path(&self) -> (f32, f32, f32, f32, f32) {
        let start = self.segments[0];
        let x = start.x + start.w / 2.0;
        let lane = self.segments.get(1).map_or(start.y, |s| s.y + s.h / 2.0);
        if let [_, _, channel, last, _] = self.segments.as_slice() {
            (x, start.y, lane, channel.x + channel.w / 2.0, last.y + last.h / 2.0)
        } else {
            (x, start.y, lane, x, lane)
        }
    }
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

/// An edge piece on the abstract grid: x a column; y 4 per row, a row's
/// cards at [4r, 4r + 2], the lane above row r at 4r - 1.
#[derive(Clone, Copy, Debug)]
enum Seg {
    V { x: usize, y0: usize, y1: usize },
    H { y: usize, x0: usize, x1: usize },
}

/// Down, across, down from (row, col) `s` to `t`, as drawn.
fn segments((sr, sc): (usize, usize), (tr, tc): (usize, usize)) -> Vec<Seg> {
    let (top, lane, bottom) = (4 * sr + 2, (4 * tr).saturating_sub(1), 4 * tr);
    if sc == tc {
        return vec![Seg::V { x: sc, y0: top, y1: bottom }];
    }
    vec![
        Seg::V { x: sc, y0: top, y1: lane },
        Seg::H { y: lane, x0: sc.min(tc), x1: sc.max(tc) },
        Seg::V { x: tc, y0: lane, y1: bottom },
    ]
}

/// Any contact, ends included: a corner on a line reads as a crossing too;
/// a collinear overlap is one contact.
fn touch(a: Seg, b: Seg) -> bool {
    let overlap = |a0: usize, a1: usize, b0: usize, b1: usize| a0 <= b1 && b0 <= a1;
    match (a, b) {
        (Seg::V { x, y0, y1 }, Seg::V { x: x2, y0: z0, y1: z1 }) => x == x2 && overlap(y0, y1, z0, z1),
        (Seg::H { y, x0, x1 }, Seg::H { y: y2, x0: w0, x1: w1 }) => y == y2 && overlap(x0, x1, w0, w1),
        (Seg::V { x, y0, y1 }, Seg::H { y, x0, x1 }) | (Seg::H { y, x0, x1 }, Seg::V { x, y0, y1 }) => {
            x0 <= x && x <= x1 && y0 <= y && y <= y1
        }
    }
}

/// The groups: every set of two or more predecessors, numbered in priority
/// order of its best dependent, with its dependents in priority order.
struct Groups<'a> {
    sets: Vec<&'a [usize]>,
    deps: Vec<Vec<usize>>,
    of: Vec<Option<usize>>,
}

/// Segment spans (from, to, edge) by column or lane.
type Buckets = HashMap<usize, Vec<(usize, usize, usize)>>;

/// One try: where every task and every shown join sits, and the edges.
struct Plan {
    task_at: Vec<(usize, usize)>,
    join_at: Vec<Option<(usize, usize)>>,
    /// (row, a task after the joins, priority, task index or group), sorted.
    items: Vec<(usize, bool, usize, usize)>,
    /// Every (row, column) a node takes.
    occupied: HashSet<(usize, usize)>,
    /// (from, to): a task index, or the task count + a group.
    edges: Vec<(usize, usize)>,
    segs: Vec<Vec<Seg>>,
}

impl Plan {
    fn new(preds: &[Vec<usize>], topo: &[usize], gr: &Groups, joined: &[bool]) -> Plan {
        let n = preds.len();
        let mut row = vec![0usize; n];
        let mut join_row: Vec<Option<usize>> = vec![None; gr.sets.len()];
        for &i in topo {
            let below = preds[i].iter().map(|p| row[*p] + 1).max().unwrap_or(0);
            row[i] = match gr.of[i] {
                Some(g) if joined[g] => *join_row[g].get_or_insert(below) + 1,
                _ => below,
            };
        }
        let mut items: Vec<(usize, bool, usize, usize)> = (0..n).map(|i| (row[i], true, i, i)).collect();
        for (g, r) in join_row.iter().enumerate() {
            if let Some(r) = r {
                items.push((*r, false, gr.deps[g].first().copied().unwrap_or(0), g));
            }
        }
        items.sort_unstable();
        let (mut task_at, mut join_at) = (vec![(0, 0); n], vec![None; gr.sets.len()]);
        let centre = |cols: &mut dyn Iterator<Item = usize>| {
            let (lo, hi) = cols.fold((usize::MAX, 0), |(lo, hi), c| (lo.min(c), hi.max(c)));
            if lo > hi { 0 } else { (lo + hi) / 2 }
        };
        let mut placed = Vec::with_capacity(items.len());
        for row in items.chunk_by(|a, b| a.0 == b.0) {
            let ideal = |&(_, is_task, _, k): &(usize, bool, usize, usize)| {
                if !is_task {
                    return centre(&mut gr.sets[k].iter().map(|&p| task_at[p].1));
                }
                match gr.of[k] {
                    Some(g) if joined[g] => {
                        let jc = join_at[g].map_or(0, |(_, c)| c);
                        let j = gr.deps[g].iter().position(|&d| d == k).unwrap_or(0);
                        (jc + j).saturating_sub((gr.deps[g].len() - 1) / 2)
                    }
                    _ => centre(&mut preds[k].iter().map(|&p| task_at[p].1)),
                }
            };
            // tasks in priority order; a join before the first task whose
            // slot is not left of its own
            let mut joins: Vec<(usize, (usize, bool, usize, usize))> =
                row.iter().filter(|it| !it.1).map(|it| (ideal(it), *it)).collect();
            joins.sort_unstable();
            let mut joins = joins.into_iter().peekable();
            let mut order: Vec<(usize, (usize, bool, usize, usize))> = Vec::with_capacity(row.len());
            for it in row.iter().filter(|it| it.1) {
                let want = ideal(it);
                while let Some(j) = joins.next_if(|j| j.0 <= want) {
                    order.push(j);
                }
                order.push((want, *it));
            }
            order.extend(joins);
            // a run wanting one slot is centred on it
            let mut next = 0usize;
            for run in order.chunk_by(|a, b| a.0 == b.0) {
                let start = next.max(run[0].0.saturating_sub(run.len() / 2));
                for (i, &(_, it)) in run.iter().enumerate() {
                    let c = start + i;
                    if it.1 {
                        task_at[it.3] = (it.0, c);
                    } else {
                        join_at[it.3] = Some((it.0, c));
                    }
                    placed.push(it);
                }
                next = start + run.len();
            }
        }
        let items = placed;
        let occupied = task_at.iter().copied().chain(join_at.iter().flatten().copied()).collect();
        let mut edges = Vec::new();
        for (g, set) in gr.sets.iter().enumerate() {
            if joined[g] {
                edges.extend(set.iter().map(|&p| (p, n + g)));
            }
        }
        for (i, ps) in preds.iter().enumerate() {
            match gr.of[i] {
                Some(g) if joined[g] => edges.push((n + g, i)),
                _ => edges.extend(ps.iter().map(|&p| (p, i))),
            }
        }
        let mut plan = Plan { task_at, join_at, items, occupied, edges, segs: Vec::new() };
        plan.segs = plan.edges.iter().map(|&(f, t)| segments(plan.at(f), plan.at(t))).collect();
        plan
    }

    /// Contacts of the edges at `own`: cards passed on the way down, and
    /// segment contacts with every edge sharing neither end (an own pair
    /// counted once).
    fn contacts(&self, own: &[usize]) -> usize {
        let mut mine = vec![false; self.edges.len()];
        for &i in own {
            mine[i] = true;
        }
        let mut c = 0;
        for &i in own {
            let (f, t) = self.edges[i];
            c += self.passed(i);
            for (j, &(f2, t2)) in self.edges.iter().enumerate() {
                if f2 == f || t2 == t || (j < i && mine[j]) {
                    continue;
                }
                c += self.segs[i].iter().map(|a| self.segs[j].iter().filter(|b| touch(*a, **b)).count()).sum::<usize>();
            }
        }
        c
    }

    /// The cards edge `i` runs through on its way down.
    fn passed(&self, i: usize) -> usize {
        let (s, e) = (self.at(self.edges[i].0), self.at(self.edges[i].1));
        (s.0 + 1..e.0).filter(|&r| self.occupied.contains(&(r, s.1))).count()
    }

    /// The edges that belong to group `g`: direct, or into and out of its join.
    fn own(&self, gr: &Groups, g: usize) -> Vec<usize> {
        let n = self.task_at.len();
        let mine = |&(f, t): &(usize, usize)| {
            f == n + g || t == n + g || (gr.sets[g].contains(&f) && gr.deps[g].contains(&t))
        };
        self.edges.iter().enumerate().filter(|(_, e)| mine(e)).map(|(i, _)| i).collect()
    }

    /// Contacts among group `g`'s own direct edges.
    fn tangled(&self, gr: &Groups, g: usize) -> bool {
        let own = self.own(gr, g);
        own.iter().enumerate().any(|(k, &i)| {
            own[k + 1..].iter().any(|&j| {
                let ((f, t), (f2, t2)) = (self.edges[i], self.edges[j]);
                f != f2 && t != t2 && self.segs[i].iter().any(|a| self.segs[j].iter().any(|b| touch(*a, *b)))
            })
        })
    }

    /// Every contact on the board, as `contacts` over all edges counts
    /// them; segments bucketed by column and lane.
    fn total(&self) -> usize {
        let foreign = |i: usize, j: usize| {
            let ((f, t), (f2, t2)) = (self.edges[i], self.edges[j]);
            f != f2 && t != t2
        };
        let (mut vs, mut hs): (Buckets, Buckets) = (HashMap::new(), HashMap::new());
        let mut c = 0;
        for (i, segs) in self.segs.iter().enumerate() {
            c += self.passed(i);
            for s in segs {
                match *s {
                    Seg::V { x, y0, y1 } => vs.entry(x).or_default().push((y0, y1, i)),
                    Seg::H { y, x0, x1 } => hs.entry(y).or_default().push((x0, x1, i)),
                }
            }
        }
        let overlapping = |list: &[(usize, usize, usize)]| {
            let mut n = 0;
            for (k, &(a0, a1, i)) in list.iter().enumerate() {
                n += list[k + 1..].iter().filter(|&&(b0, b1, j)| a0 <= b1 && b0 <= a1 && foreign(i, j)).count();
            }
            n
        };
        c += vs.values().map(|l| overlapping(l)).sum::<usize>();
        c += hs.values().map(|l| overlapping(l)).sum::<usize>();
        for (&y, list) in &hs {
            for &(x0, x1, i) in list {
                for x in x0..=x1 {
                    let Some(col) = vs.get(&x) else { continue };
                    c += col.iter().filter(|&&(y0, y1, j)| y0 <= y && y <= y1 && foreign(i, j)).count();
                }
            }
        }
        c
    }

    /// `total` the slow way, for the test that pins them equal.
    #[cfg(test)]
    fn total_naive(&self) -> usize {
        let all: Vec<usize> = (0..self.edges.len()).collect();
        self.contacts(&all)
    }

    fn at(&self, key: usize) -> (usize, usize) {
        match self.task_at.get(key) {
            Some(a) => *a,
            None => self.join_at.get(key - self.task_at.len()).copied().flatten().unwrap_or_default(),
        }
    }

}

#[cfg(test)]
thread_local! {
    /// Layouts computed on this thread (cost tests).
    pub(crate) static LAYOUTS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    /// Pairs compared for joins on this thread.
    pub(crate) static COMPARED: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// A decision record: a group joined, its own contacts direct and joined.
#[cfg(test)]
pub(crate) struct Probe {
    pub direct_total: usize,
    pub total: usize,
    pub joined: Vec<(usize, usize)>,
    /// Groups whose direct edges touch anything.
    pub contacted: usize,
}

#[cfg(test)]
pub(crate) fn probe(tasks: &[TaskIn]) -> Probe {
    let (kept, index) = dedup(tasks);
    let (preds, topo, _) = prepare(&kept, &index);
    let gr = groups(&preds);
    let all_direct = Plan::new(&preds, &topo, &gr, &vec![false; gr.sets.len()]);
    let (_, plan, joined) = decide(&preds, &topo, &gr);
    let contacted = (0..gr.sets.len()).filter(|&g| all_direct.contacts(&all_direct.own(&gr, g)) > 0).count();
    Probe { direct_total: all_direct.total(), total: plan.total(), joined, contacted }
}

/// Predecessors by index, cycle-broken, and a topological order.
fn prepare(kept: &[&TaskIn], index: &HashMap<&str, usize>) -> (Vec<Vec<usize>>, Vec<usize>, bool) {
    let raw: Vec<Vec<usize>> = kept
        .iter()
        .map(|t| {
            let mut p: Vec<usize> = t.waits_for.iter().filter_map(|w| index.get(w.as_str()).copied()).collect();
            p.sort_unstable();
            p.dedup();
            p
        })
        .collect();
    acyclic(&raw)
}

fn groups(preds: &[Vec<usize>]) -> Groups<'_> {
    let mut gr = Groups { sets: Vec::new(), deps: Vec::new(), of: vec![None; preds.len()] };
    let mut by_set: BTreeMap<&[usize], usize> = BTreeMap::new();
    for (i, ps) in preds.iter().enumerate() {
        if ps.len() < 2 {
            continue;
        }
        let g = *by_set.entry(ps.as_slice()).or_insert_with(|| {
            gr.sets.push(ps.as_slice());
            gr.deps.push(Vec::new());
            gr.sets.len() - 1
        });
        gr.deps[g].push(i);
        gr.of[i] = Some(g);
    }
    gr
}

/// Which groups take a join, the plan they make, and per join taken one
/// at a time its own contacts direct and joined.
fn decide(preds: &[Vec<usize>], topo: &[usize], gr: &Groups) -> (Vec<bool>, Plan, Vec<(usize, usize)>) {
    let direct = Plan::new(preds, topo, gr, &vec![false; gr.sets.len()]);
    let mut work = JOIN_WORK;
    // reading the direct plan compares every pair once
    if direct.edges.len().saturating_mul(direct.edges.len()) > work {
        return (vec![false; gr.sets.len()], direct, Vec::new());
    }
    let tangled: Vec<usize> = (0..gr.sets.len()).filter(|&g| direct.tangled(gr, g)).collect();
    let mut joined = vec![false; gr.sets.len()];
    for &g in &tangled {
        joined[g] = true;
    }
    let mut record = Vec::new();
    let direct_total = direct.total();
    let all = (!tangled.is_empty()).then(|| Plan::new(preds, topo, gr, &joined));
    let all_total = all.as_ref().map(Plan::total);
    let mut plan = match (all, all_total) {
        (Some(all), Some(t)) if t < direct_total => (all, t),
        _ => {
            joined.fill(false);
            let mut plan = (direct, direct_total);
            one_by_one(preds, topo, gr, &tangled, &mut joined, &mut plan, &mut record, &mut work);
            plan
        }
    };
    let rest: Vec<usize> = (0..gr.sets.len()).filter(|g| !tangled.contains(g)).collect();
    one_by_one(preds, topo, gr, &rest, &mut joined, &mut plan, &mut record, &mut work);
    (joined, plan.0, record)
}

/// Joins each of `groups` in turn where that strictly lowers its own
/// contacts and does not raise the board's; passes until none changes.
#[allow(clippy::too_many_arguments)] // one search's state
fn one_by_one(
    preds: &[Vec<usize>],
    topo: &[usize],
    gr: &Groups,
    groups: &[usize],
    joined: &mut [bool],
    plan: &mut (Plan, usize),
    record: &mut Vec<(usize, usize)>,
    work: &mut usize,
) {
    loop {
        let mut again = false;
        for &g in groups {
            if joined[g] {
                continue;
            }
            let direct = plan.0.contacts(&plan.0.own(gr, g));
            if direct == 0 {
                continue;
            }
            let edges = plan.0.edges.len();
            let Some(left) = work.checked_sub(edges.saturating_mul(edges)) else { return };
            *work = left;
            #[cfg(test)]
            COMPARED.with(|c| c.set(c.get() + edges * edges));
            joined[g] = true;
            let trial = Plan::new(preds, topo, gr, joined);
            let with = trial.contacts(&trial.own(gr, g));
            let total = if with < direct { Some(trial.total()) } else { None };
            match total {
                Some(t) if t <= plan.1 => {
                    *plan = (trial, t);
                    record.push((direct, with));
                    again = true;
                }
                _ => joined[g] = false,
            }
        }
        if !again {
            return;
        }
    }
}

/// Lays one board out; `palette` is the number of join colours. A group
/// takes a join only where that strictly lowers its own contacts (§7).
pub(crate) fn layout(tasks: &[TaskIn], palette: usize) -> Layout {
    #[cfg(test)]
    LAYOUTS.with(|c| c.set(c.get() + 1));
    let palette = palette.max(1);
    let (kept, index) = dedup(tasks);
    let n = kept.len();
    let (preds, topo, cyclic) = prepare(&kept, &index);
    let gr = groups(&preds);
    let (joined, plan, _) = decide(&preds, &topo, &gr);

    let mut join_no = vec![0usize; gr.sets.len()];
    let mut by_join: Vec<usize> = Vec::new();
    for &(_, is_task, _, item) in &plan.items {
        if !is_task {
            join_no[item] = by_join.len();
            by_join.push(item);
        }
    }
    let colour = |k: usize| Colour { index: k % palette, wrapped: k / palette };
    let mut chips: Vec<Vec<Colour>> = vec![Vec::new(); n];
    let mut joins = Vec::with_capacity(by_join.len());
    for (k, &g) in by_join.iter().enumerate() {
        for &p in gr.sets[g] {
            chips[p].push(colour(k));
        }
        joins.push(Join {
            preds: gr.sets[g].iter().map(|&p| kept[p].id.clone()).collect(),
            dependents: gr.deps[g].iter().map(|&d| kept[d].id.clone()).collect(),
            colour: colour(k),
        });
    }

    let tid = |i: usize| NodeId::Task(kept[i].id.clone());
    let mut nodes = Vec::with_capacity(plan.items.len());
    let mut edges = Vec::new();
    for &(r, is_task, _, item) in &plan.items {
        if is_task {
            match gr.of[item] {
                Some(g) if joined[g] => {
                    let k = join_no[g];
                    edges.push(Edge { from: NodeId::Join(k), to: tid(item), colour: Some(colour(k)) });
                }
                _ => edges.extend(preds[item].iter().map(|&p| Edge { from: tid(p), to: tid(item), colour: None })),
            }
            nodes.push(Node {
                id: tid(item),
                row: r,
                col: plan.task_at[item].1,
                conditional: kept[item].conditional,
                closed: kept[item].closed,
                colour: None,
                chips: std::mem::take(&mut chips[item]),
            });
        } else {
            let k = join_no[item];
            let c = colour(k);
            edges.extend(gr.sets[item].iter().map(|&p| Edge { from: tid(p), to: NodeId::Join(k), colour: Some(c) }));
            nodes.push(Node {
                id: NodeId::Join(k),
                row: r,
                col: plan.join_at[item].map_or(0, |a| a.1),
                conditional: false,
                closed: false,
                colour: Some(c),
                chips: Vec::new(),
            });
        }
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

/// Pixel geometry: each row as tall as its tallest node, one slot per column.
pub(crate) fn geometry(layout: &Layout, m: &Metrics) -> Geometry {
    geometry_with_heights(layout, m, |_| m.card_h)
}

/// Place the edges against the same card bounds the diagram draws.
pub(crate) fn geometry_with_heights(layout: &Layout, m: &Metrics, task_height: impl Fn(&str) -> f32) -> Geometry {
    let tall = |id: &NodeId| match id {
        NodeId::Task(key) => task_height(key),
        NodeId::Join(k) => join_height(m, layout.joins.get(*k).map_or(0, |j| j.preds.len())),
    };
    let rows = layout.nodes.iter().map(|n| n.row + 1).max().unwrap_or(0);
    let mut row_h = vec![m.card_h; rows];
    for n in &layout.nodes {
        row_h[n.row] = row_h[n.row].max(tall(&n.id));
    }
    let mut row_y = Vec::with_capacity(rows);
    let mut y = 0.0f32;
    for h in &row_h {
        row_y.push(y);
        y += h + m.gap_y;
    }
    let height = if rows == 0 { 0.0 } else { y - m.gap_y };
    let mut nodes = Vec::with_capacity(layout.nodes.len());
    let mut occupied = BTreeSet::new();
    let mut at: HashMap<&NodeId, (Rect, usize, usize)> = HashMap::with_capacity(layout.nodes.len());
    let mut width = 0.0f32;
    for n in &layout.nodes {
        let rect = Rect { x: n.col as f32 * (m.card_w + m.gap_x), y: row_y[n.row], w: m.card_w, h: tall(&n.id) };
        width = width.max(rect.x + rect.w);
        occupied.insert((n.col, n.row));
        at.insert(&n.id, (rect, n.row, n.col));
        nodes.push(Placed { id: n.id.clone(), rect });
    }

    let edges = layout
        .edges
        .iter()
        .filter_map(|e| {
            let &(s, sr, sc) = at.get(&e.from)?;
            let &(t, tr, tc) = at.get(&e.to)?;
            let lane = row_y[tr] - m.gap_y / 2.0;
            // A skipped row can contain a card or a join in the descent column.
            // Only bend around occupied slots. Both turns stay in row gaps.
            let (segments, head) = if tr > sr + 1 && occupied.range((sc, sr + 1)..(sc, tr)).next().is_some() {
                let left = tc < sc || (tc == sc && sc > 0 && s.x + s.w >= width);
                let channel = if left { s.x - m.gap_x / 2.0 } else { s.x + s.w + m.gap_x / 2.0 };
                let exit = row_y[sr + 1] - m.gap_y * 0.65;
                let entry = row_y[tr] - m.gap_y * 0.35;
                detour(s, t, exit, channel, entry, m.line)
            } else {
                route(s, t, lane, m.line)
            };
            for segment in &segments {
                width = width.max(segment.x + segment.w);
            }
            Some(EdgeGeom { from: e.from.clone(), to: e.to.clone(), colour: e.colour, segments, head })
        })
        .collect();
    Geometry { nodes, edges, width, height, order: layout.order.clone() }
}

fn detour(s: Rect, t: Rect, exit: f32, x: f32, entry: f32, line: f32) -> (Vec<Rect>, (f32, f32)) {
    let half = line / 2.0;
    let (sx, sy) = (s.x + s.w / 2.0, s.y + s.h);
    let (tx, ty) = (t.x + t.w / 2.0, t.y);
    let across = |a: f32, b: f32, y: f32| Rect { x: a.min(b) - half, y: y - half, w: (a - b).abs() + line, h: line };
    let segments = vec![
        Rect { x: sx - half, y: sy, w: line, h: exit - sy + half },
        across(sx, x, exit),
        Rect { x: x - half, y: exit - half, w: line, h: entry - exit + line },
        across(x, tx, entry),
        Rect { x: tx - half, y: entry - half, w: line, h: ty - entry + half },
    ];
    (segments, (tx, ty))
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
    let unchanged = |before: Option<&str>| before == Some(dragged) || before == g.order.get(d + 1).map(String::as_str);
    let in_row = g.nodes.iter().find(|p| p.rect.y <= y && y <= p.rect.y + p.rect.h).map(|p| p.rect.y);
    if let Some(row_y) = in_row {
        let mut cards: Vec<(&str, Rect)> = g
            .nodes
            .iter()
            .filter(|p| p.rect.y == row_y)
            .filter_map(|p| match &p.id {
                NodeId::Task(id) => Some((id.as_str(), p.rect)),
                NodeId::Join(_) => None,
            })
            .collect();
        cards.sort_by(|a, b| a.1.x.total_cmp(&b.1.x));
        let on = cards.iter().any(|(_, r)| x >= r.x && x <= r.x + r.w);
        let near = cards.iter().map(|(_, r)| (r.x - x).max(x - (r.x + r.w))).fold(f32::INFINITY, f32::min);
        // a gap: before the card on its right; right of the row's last
        // card it counts as that card's right half, below
        if let Some((before, _)) = cards.iter().find(|(_, r)| r.x > x).filter(|_| !on) {
            if near > reach || unchanged(Some(before)) {
                return None;
            }
            return Some(Some((*before).to_string()));
        }
    }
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
    if unchanged(before) {
        return None;
    }
    Some(before.map(String::from))
}

#[cfg(test)]
mod tests;
