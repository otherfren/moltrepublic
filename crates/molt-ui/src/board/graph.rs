// SPDX-License-Identifier: GPL-3.0-or-later
//! The selected board as the window draws it (`docs_archive/robo_scrum/board_graph.md`
//! §4-6): the layout of the board after the draft, as card, join, chip
//! and edge rows in canvas coordinates, and what a card's menu offers.

use std::collections::BTreeSet;

use molt_core::board_fold::{TaskStatus, Verdict};
use molt_core::board_marks::Mark;
use molt_core::board_view::{TaskEntry, TaskKindView};
use slint::SharedString;

use super::draft::{shown_at, Frame, MARK_ADDED, MARK_REMOVED};
use super::layout::{connect_targets, drop_place, geometry, layout, Colour, Geometry, Metrics, NodeId, TaskIn, JOIN_LINES};
use super::{board_title, BoardUi};
use crate::i18n::Lexicon;
use crate::{BoardCard, BoardChip, BoardEdge, BoardHalo, BoardJoin, BoardLine, BoardPick};

/// The join colours (`Board.join-ink` in theme.slint).
const PALETTE: usize = 4;

/// The canvas margin around the graph.
pub(crate) const PAD: f32 = 16.0;

fn metrics(scale: f32) -> Metrics {
    Metrics { card_w: 184.0 * scale, card_h: 64.0 * scale, gap_x: 28.0 * scale, gap_y: 44.0 * scale, join_line: 17.0 * scale, line: 2.0 }
}

/// One render's graph.
#[derive(Clone, Debug, Default)]
pub(crate) struct Graph {
    pub(crate) cards: Vec<BoardCard>,
    /// Indices into cards in the voted order, independent of graph placement.
    pub(crate) priority: Vec<i32>,
    pub(crate) joins: Vec<BoardJoin>,
    pub(crate) chips: Vec<BoardChip>,
    pub(crate) edges: Vec<BoardEdge>,
    pub(crate) halos: Vec<BoardHalo>,
    /// Per shown join, the tasks it waits for.
    pub(crate) join_preds: Vec<Vec<String>>,
    pub(crate) width: f32,
    pub(crate) height: f32,
    geometry: Geometry,
    removed: BTreeSet<String>,
}

/// What a card's menu offers.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Menu {
    pub(crate) markable: bool,
    pub(crate) my_mark: i32,
    pub(crate) edit: bool,
    pub(crate) done: bool,
    pub(crate) discard: bool,
    pub(crate) remove: bool,
    pub(crate) chat: bool,
    pub(crate) moves: Vec<BoardPick>,
}

fn mark_glyph(m: Mark) -> &'static str {
    match m {
        Mark::Working => "▶️",
        Mark::Done => "✅",
        Mark::Problem => "⚠️",
        Mark::None => "",
    }
}

/// 0 none, 1 working, 2 done, 3 problem.
fn mark_index(m: Mark) -> i32 {
    match m {
        Mark::None => 0,
        Mark::Working => 1,
        Mark::Done => 2,
        Mark::Problem => 3,
    }
}

fn seats_with(t: &TaskEntry, mark: Mark) -> i32 {
    i32::try_from(t.marks.iter().filter(|m| m.mark == mark).count()).unwrap_or(i32::MAX)
}

fn problem(t: &TaskEntry) -> bool {
    t.marks.iter().any(|m| m.mark == Mark::Problem)
}

/// The card's tone (`BoardCard.tone`), glyph and status word.
fn status(t: &TaskEntry, l: &Lexicon) -> (i32, &'static str, &'static str) {
    match (t.verdict, problem(t), t.status) {
        (Some(Verdict::Done), ..) => (2, "✅", l.bd_done),
        (Some(Verdict::Discarded), ..) => (4, "✖️", l.bd_discarded),
        (None, true, _) => (3, "⚠️", l.bd_problem),
        // a time conditional waits for its time and a vote
        _ if matches!(t.kind, TaskKindView::Time { .. }) => (0, "⏰", l.bd_waiting),
        (None, false, TaskStatus::InProgress) => (1, "▶️", l.bd_in_progress),
        _ => (0, "⏳", l.bd_waiting),
    }
}

fn ink(c: Option<Colour>) -> i32 {
    c.map_or(-1, |c| i32::try_from(c.index).unwrap_or(0))
}

fn join_index(id: &NodeId) -> Option<i32> {
    match id {
        NodeId::Join(k) => Some(i32::try_from(*k).unwrap_or(i32::MAX)),
        NodeId::Task(_) => None,
    }
}

/// A join box's lines: the titles, or as many as fit and "...".
fn join_lines(titles: Vec<String>) -> Vec<slint::SharedString> {
    let cut = titles.len() > JOIN_LINES;
    let mut out: Vec<slint::SharedString> = titles.into_iter().take(if cut { JOIN_LINES - 1 } else { JOIN_LINES }).map(Into::into).collect();
    if cut {
        out.push("...".into());
    }
    out
}

fn round(c: Colour) -> String {
    if c.wrapped == 0 {
        String::new()
    } else {
        (c.wrapped + 1).to_string()
    }
}

impl BoardUi {
    /// The selected board's tasks in priority order, what the draft
    /// removes at its former place.
    fn ordered<'f>(&self, f: &'f Frame) -> Vec<&'f TaskEntry> {
        let on = |t: &&TaskEntry| t.board == self.selected;
        let removed = |t: &TaskEntry| f.marks.get(&t.id) == Some(&MARK_REMOVED);
        let mut out: Vec<&TaskEntry> = f.shown.tasks.iter().filter(on).filter(|t| !removed(t)).collect();
        out.sort_by_key(|t| t.rank);
        let mut ghosts: Vec<&TaskEntry> = f.shown.tasks.iter().filter(on).filter(|t| removed(t)).collect();
        ghosts.sort_by_key(|t| t.rank);
        for g in ghosts {
            let at = usize::try_from(g.rank.saturating_sub(1)).unwrap_or(usize::MAX).min(out.len());
            out.insert(at, g);
        }
        out
    }

    /// The selected board's graph after the draft.
    pub(crate) fn graph_in(&self, f: &Frame, l: &Lexicon) -> Graph {
        let tasks = self.ordered(f);
        let input: Vec<TaskIn> = tasks
            .iter()
            .map(|t| TaskIn {
                id: t.id.clone(),
                waits_for: if f.marks.get(&t.id) == Some(&MARK_REMOVED) { t.waits_for.clone() } else { self.waits_now(f, &t.id) },
                conditional: matches!(t.kind, TaskKindView::Time { .. }),
                closed: t.verdict.is_some(),
            })
            .collect();
        let lay = self.laid_out(input.clone());
        let m = metrics(self.scale);
        let geo = geometry(&lay, &m);
        let removed: BTreeSet<String> =
            tasks.iter().filter(|t| f.marks.get(&t.id) == Some(&MARK_REMOVED)).map(|t| t.id.clone()).collect();
        let connect = self.connect.as_ref().filter(|c| tasks.iter().any(|t| &t.id == *c)).map(|from| {
            let live: Vec<TaskIn> = input.iter().filter(|t| !removed.contains(&t.id)).cloned().collect();
            (from.clone(), connect_targets(&live, from))
        });
        let mut g = Graph { width: geo.width + 2.0 * PAD, height: geo.height + 2.0 * PAD, ..Graph::default() };
        let mut priority = vec![None; tasks.len()];
        let chip = 14.0 * self.scale;
        for (node, placed) in lay.nodes.iter().zip(&geo.nodes) {
            let r = placed.rect;
            let (x, y) = (r.x + PAD, r.y + PAD);
            match &placed.id {
                NodeId::Join(k) => {
                    let join = &lay.joins[*k];
                    let c = join.colour;
                    let title = |id: &String| tasks.iter().find(|t| &t.id == id).map(|t| t.title.clone()).unwrap_or_default();
                    let lines = join_lines(join.preds.iter().map(title).collect());
                    g.joins.push(BoardJoin {
                        k: i32::try_from(*k).unwrap_or(i32::MAX),
                        x,
                        y,
                        w: r.w,
                        h: r.h,
                        line: m.join_line,
                        ink: ink(Some(c)),
                        n: round(c).into(),
                        lines: slint::ModelRc::new(slint::VecModel::from(lines)),
                    });
                }
                NodeId::Task(id) => {
                    let Some((pos, t)) = tasks.iter().enumerate().find(|(_, t)| &t.id == id) else { continue };
                    priority[pos] = i32::try_from(g.cards.len()).ok();
                    let mark = f.marks.get(id).copied().unwrap_or(0);
                    let (tone, glyph, word) = status(t, l);
                    let target = match &connect {
                        None => 0,
                        Some((from, _)) if from == id => 4,
                        Some((_, o)) if o.lift.contains(id) => 2,
                        Some((_, o)) if o.add.contains(id) => 1,
                        Some(_) => 3,
                    };
                    let at = match &t.kind {
                        TaskKindView::Time { at } => shown_at(at),
                        TaskKindView::Work { .. } => String::new(),
                    };
                    g.cards.push(BoardCard {
                        id: id.as_str().into(),
                        title: t.title.as_str().into(),
                        x,
                        y,
                        w: r.w,
                        h: r.h,
                        time: !at.is_empty(),
                        at: at.into(),
                        rank: if t.rank == u32::MAX { String::new() } else { t.rank.to_string() }.into(),
                        tone,
                        glyph: glyph.into(),
                        status: word.into(),
                        human: t.human(),
                        working: seats_with(t, Mark::Working),
                        done: seats_with(t, Mark::Done),
                        problems: seats_with(t, Mark::Problem),
                        marks_label: t
                            .marks
                            .iter()
                            .map(|m| format!("{} {}", mark_glyph(m.mark), m.seat))
                            .collect::<Vec<_>>()
                            .join("  ")
                            .into(),
                        closed: t.verdict.is_some() || mark == MARK_REMOVED,
                        dim: !self.kept(f, t),
                        mark,
                        target,
                        drag: connect.is_none() && Self::offered(f, id, "place"),
                        link: Self::offered(f, id, "set"),
                        via: -1,
                    });
                    // as many as fit right of the outgoing edge; the last counts the rest
                    let fit = (((r.w / 2.0 - 16.0 * self.scale) / (chip + 3.0)).floor() as usize).max(1);
                    let shown = if node.chips.len() > fit { fit - 1 } else { node.chips.len() };
                    let at = |i: usize| x + r.w / 2.0 + 10.0 * self.scale + i as f32 * (chip + 3.0);
                    for (i, c) in node.chips.iter().take(shown).enumerate() {
                        g.chips.push(BoardChip { x: at(i), y: y + r.h - chip / 2.0, size: chip, ink: ink(Some(*c)), n: round(*c).into() });
                    }
                    if shown < node.chips.len() {
                        let rest = node.chips.len() - shown;
                        g.chips.push(BoardChip { x: at(shown), y: y + r.h - chip / 2.0, size: chip, ink: -1, n: format!("+{rest}").into() });
                    }
                }
            }
        }
        // (waited-for card, waiting card, ink) of every drawn dependency
        let mut waits: Vec<(String, String, i32)> = Vec::new();
        for e in &geo.edges {
            let Some(first) = e.segments.first() else { continue };
            let (x0, y0) = (first.x + m.line / 2.0, first.y);
            let mid = e.segments.get(1).map_or(y0, |s| s.y + m.line / 2.0);
            let join = join_index(&e.from).or_else(|| join_index(&e.to)).unwrap_or(-1);
            let to = match &e.to {
                NodeId::Task(t) => t.as_str().into(),
                NodeId::Join(_) => SharedString::new(),
            };
            g.edges.push(BoardEdge { x0: x0 + PAD, y0: y0 + PAD, mid_y: mid + PAD, x1: e.head.0 + PAD, y1: e.head.1 + PAD, ink: ink(e.colour), join, to });
            if let (NodeId::Task(a), NodeId::Task(b)) = (&e.from, &e.to) {
                waits.push((a.clone(), b.clone(), -1));
            }
        }
        g.join_preds = lay.joins.iter().map(|j| j.preds.clone()).collect();
        for (k, j) in lay.joins.iter().enumerate() {
            for p in &j.preds {
                let Some(c) = g.cards.iter().find(|c| c.id.as_str() == p.as_str()) else { continue };
                g.halos.push(BoardHalo {
                    join: i32::try_from(k).unwrap_or(i32::MAX),
                    card: SharedString::new(),
                    ink: ink(Some(j.colour)),
                    x: c.x,
                    y: c.y,
                    w: c.w,
                    h: c.h,
                    time: c.time,
                });
            }
        }
        for (k, j) in lay.joins.iter().enumerate() {
            let k = i32::try_from(k).unwrap_or(i32::MAX);
            for d in &j.dependents {
                if let Some(c) = g.cards.iter_mut().find(|c| c.id.as_str() == d.as_str()) {
                    c.via = k;
                }
                waits.extend(j.preds.iter().map(|p| (p.clone(), d.clone(), ink(Some(j.colour)))));
            }
        }
        for (pred, card, ink) in waits {
            let Some(c) = g.cards.iter().find(|c| c.id.as_str() == pred.as_str()) else { continue };
            g.halos.push(BoardHalo { join: -1, card: card.as_str().into(), ink, x: c.x, y: c.y, w: c.w, h: c.h, time: c.time });
        }
        g.priority = priority.into_iter().flatten().collect();
        g.geometry = geo;
        g.removed = removed;
        g
    }

    /// The layout of `input`, computed once per distinct input.
    fn laid_out(&self, input: Vec<TaskIn>) -> super::layout::Layout {
        let mut memo = self.layout_memo.borrow_mut();
        if let Some((was, palette, lay)) = memo.as_ref() {
            if *was == input && *palette == PALETTE {
                return lay.clone();
            }
        }
        let lay = layout(&input, PALETTE);
        *memo = Some((input, PALETTE, lay.clone()));
        lay
    }

    /// Join `k`'s full list as the latest render drew it: title and status.
    pub(crate) fn join_rows(&self, k: usize, l: &Lexicon) -> Vec<BoardLine> {
        let Some(preds) = self.graph.as_ref().and_then(|g| g.join_preds.get(k)) else { return Vec::new() };
        let f = self.frame();
        preds
            .iter()
            .filter_map(|id| f.shown.tasks.iter().find(|t| &t.id == id))
            .map(|t| {
                let (tone, _, word) = status(t, l);
                BoardLine { title: t.title.as_str().into(), status: word.into(), tone }
            })
            .collect()
    }

    /// A card dropped at canvas point (x, y): its new place, staged.
    pub(crate) fn drop_at(&mut self, task: &str, x: f32, y: f32) -> bool {
        let f = self.frame();
        if !Self::offered(&f, task, "place") {
            return false;
        }
        let Some(g) = self.graph.as_ref() else { return false };
        let Some(mut before) = drop_place(&g.geometry, task, x - PAD, y - PAD, metrics(self.scale).gap_x) else { return false };
        // a removed task is no place to land before: the next one is
        while let Some(b) = before.as_ref().filter(|b| g.removed.contains(*b)) {
            let at = g.geometry.order.iter().position(|id| id == b).unwrap_or(usize::MAX - 1);
            before = g.geometry.order.iter().skip(at + 1).find(|id| *id != task && !g.removed.contains(*id)).cloned();
        }
        let next = {
            let order: Vec<&String> = g.geometry.order.iter().filter(|id| !g.removed.contains(*id)).collect();
            order.iter().position(|id| *id == task).and_then(|i| order.get(i + 1).map(|s| (*s).clone()))
        };
        if before == next {
            return false;
        }
        self.stage_place(task, before.as_deref());
        true
    }

    /// What task `id`'s menu offers.
    pub(crate) fn menu_in(&self, f: &Frame, id: &str) -> Menu {
        let Some(t) = f.shown.tasks.iter().find(|t| t.id == id) else { return Menu::default() };
        let mark = f.marks.get(id).copied().unwrap_or(0);
        // a mark goes to the committed task: the engine judges that one
        let committed = self.view.tasks.iter().find(|c| c.id == id);
        let has = |act: &str| Self::offered(f, id, act);
        let moves = if mark == MARK_REMOVED {
            Vec::new()
        } else {
            f.offers
                .moves
                .get(id)
                .into_iter()
                .flatten()
                .map(|b| BoardPick {
                    id: b.as_str().into(),
                    label: f.shown.boards.iter().find(|x| &x.id == b).map(board_title).unwrap_or_default().into(),
                    on: false,
                })
                .collect()
        };
        Menu {
            markable: committed.is_some_and(|c| c.markable) && self.viewing.is_none() && !matches!(mark, MARK_ADDED | MARK_REMOVED),
            my_mark: t.marks.iter().find(|m| m.seat == self.me).map_or(0, |m| mark_index(m.mark)),
            edit: has("set"),
            done: has("done"),
            discard: has("discarded"),
            remove: has("remove"),
            chat: committed.is_some_and(|c| c.verdict.is_none() || c.chat.is_some()),
            moves,
        }
    }
}
