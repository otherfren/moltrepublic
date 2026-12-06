// SPDX-License-Identifier: GPL-3.0-or-later
use std::collections::BTreeSet;

use super::*;

fn t(id: &str, waits: &[&str]) -> TaskIn {
    TaskIn { id: id.into(), waits_for: waits.iter().map(|w| String::from(*w)).collect(), conditional: false, closed: false }
}

fn task(id: &str) -> NodeId {
    NodeId::Task(id.into())
}

fn node<'a>(l: &'a Layout, id: &NodeId) -> &'a Node {
    l.nodes.iter().find(|n| &n.id == id).expect("the node is laid out")
}

fn at(l: &Layout, id: &str) -> (usize, usize) {
    let n = node(l, &task(id));
    (n.row, n.col)
}

fn edges(l: &Layout) -> Vec<(NodeId, NodeId, Option<usize>)> {
    l.edges.iter().map(|e| (e.from.clone(), e.to.clone(), e.colour.map(|c| c.index))).collect()
}

fn set(ids: &[&str]) -> BTreeSet<String> {
    ids.iter().map(|s| String::from(*s)).collect()
}

const M: Metrics = Metrics { card_w: 100.0, card_h: 40.0, gap_x: 20.0, gap_y: 30.0, join: 16.0, line: 2.0 };

#[test]
fn board_layout_roots_share_row_zero_in_priority_order() {
    let l = layout(&[t("b", &[]), t("a", &[]), t("c", &[])], 8);
    assert_eq!([at(&l, "b"), at(&l, "a"), at(&l, "c")], [(0, 0), (0, 1), (0, 2)]);
    assert!(l.edges.is_empty());
    assert!(!l.cyclic);
    assert_eq!(l.order, ["b", "a", "c"]);
}

#[test]
fn board_layout_chain_steps_one_row_each() {
    let l = layout(&[t("c", &["b"]), t("b", &["a"]), t("a", &[])], 8);
    assert_eq!([at(&l, "a"), at(&l, "b"), at(&l, "c")], [(0, 0), (1, 0), (2, 0)]);
    assert_eq!(edges(&l), [(task("a"), task("b"), None), (task("b"), task("c"), None)]);
    assert!(l.joins.is_empty());
}

#[test]
fn board_layout_fan_out_orders_the_row_by_priority() {
    let l = layout(&[t("x", &["r"]), t("r", &[]), t("y", &["r"]), t("w", &["r"])], 8);
    assert_eq!([at(&l, "x"), at(&l, "y"), at(&l, "w")], [(1, 0), (1, 1), (1, 2)]);
    assert_eq!(l.edges.len(), 3);
    assert!(l.edges.iter().all(|e| e.colour.is_none()));
}

#[test]
fn board_layout_unknown_predecessors_are_ignored() {
    let l = layout(&[t("a", &["gone"]), t("b", &["a", "gone", "b"])], 8);
    assert_eq!([at(&l, "a"), at(&l, "b")], [(0, 0), (1, 0)]);
    assert!(l.joins.is_empty());
}

#[test]
fn board_layout_diamond_makes_a_join() {
    let l = layout(&[t("top", &[]), t("l", &["top"]), t("r", &["top"]), t("bottom", &["r", "l"])], 8);
    assert_eq!(l.joins.len(), 1);
    let j = NodeId::Join(0);
    let jn = node(&l, &j);
    assert_eq!((jn.row, jn.col), (2, 0));
    assert_eq!(at(&l, "bottom"), (3, 0));
    assert_eq!(l.joins[0].preds, ["l", "r"]);
    assert_eq!(l.joins[0].dependents, ["bottom"]);
    assert_eq!(jn.colour, Some(Colour { index: 0, wrapped: 0 }));
    let e = edges(&l);
    assert!(e.contains(&(task("l"), j.clone(), Some(0))));
    assert!(e.contains(&(task("r"), j.clone(), Some(0))));
    assert!(e.contains(&(j, task("bottom"), Some(0))));
    assert!(!e.iter().any(|(f, to, _)| *to == task("bottom") && *f != NodeId::Join(0)));
    assert_eq!(node(&l, &task("l")).chips, [Colour { index: 0, wrapped: 0 }]);
    assert!(node(&l, &task("top")).chips.is_empty());
    assert!(node(&l, &task("bottom")).chips.is_empty());
}

#[test]
fn board_layout_tasks_with_the_same_predecessor_set_share_a_join() {
    let l = layout(&[t("a", &[]), t("b", &[]), t("p", &["a", "b"]), t("q", &["b", "a"])], 8);
    assert_eq!(l.joins.len(), 1);
    assert_eq!(l.joins[0].dependents, ["p", "q"]);
    assert_eq!([at(&l, "p"), at(&l, "q")], [(2, 0), (2, 1)]);
    let into_join = l.edges.iter().filter(|e| e.to == NodeId::Join(0)).count();
    assert_eq!(into_join, 2);
}

#[test]
fn board_layout_two_joins_get_colours_by_row_then_col_and_chips() {
    // join {a,b} feeds "late" (priority 5), join {b,c} feeds "early" (priority 3):
    // same row, so "early"'s join comes first and takes colour 0.
    let l = layout(
        &[t("a", &[]), t("b", &[]), t("c", &[]), t("early", &["b", "c"]), t("x", &[]), t("late", &["a", "b"])],
        8,
    );
    assert_eq!(l.joins.len(), 2);
    assert_eq!(l.joins[0].dependents, ["early"]);
    assert_eq!(l.joins[1].dependents, ["late"]);
    assert_eq!([node(&l, &NodeId::Join(0)).col, node(&l, &NodeId::Join(1)).col], [0, 1]);
    assert_eq!([at(&l, "early"), at(&l, "late")], [(2, 0), (2, 1)]);
    let idx = |id: &str| node(&l, &task(id)).chips.iter().map(|c| c.index).collect::<Vec<_>>();
    assert_eq!(idx("a"), [1]);
    assert_eq!(idx("b"), [0, 1]);
    assert_eq!(idx("c"), [0]);
    assert!(idx("x").is_empty());
}

#[test]
fn board_layout_joins_lead_their_row() {
    // row 1 holds the single-predecessor task "s" and the join of "j".
    let l = layout(&[t("a", &[]), t("b", &[]), t("s", &["a"]), t("j", &["a", "b"])], 8);
    assert_eq!(node(&l, &NodeId::Join(0)).row, 1);
    assert_eq!(node(&l, &NodeId::Join(0)).col, 0);
    assert_eq!(at(&l, "s"), (1, 1));
    assert_eq!(at(&l, "j"), (2, 0));
}

#[test]
fn board_layout_a_time_conditional_and_a_task_make_a_join_below_both() {
    let mut tasks = vec![t("when", &[]), t("work", &[]), t("then", &["when", "work"])];
    tasks[0].conditional = true;
    let l = layout(&tasks, 8);
    assert_eq!(l.joins.len(), 1);
    assert_eq!(node(&l, &NodeId::Join(0)).row, 1);
    assert_eq!(at(&l, "then"), (2, 0));
    assert!(node(&l, &task("when")).conditional);
    assert_eq!(node(&l, &task("when")).chips.len(), 1);
}

#[test]
fn board_layout_join_sits_below_its_lowest_predecessor() {
    // "c" waits for "a" and for "b", which itself waits for "a".
    let l = layout(&[t("a", &[]), t("b", &["a"]), t("c", &["a", "b"])], 8);
    assert_eq!(at(&l, "b"), (1, 0));
    assert_eq!(node(&l, &NodeId::Join(0)).row, 2);
    assert_eq!(at(&l, "c"), (3, 0));
    assert_eq!(l.joins[0].preds, ["a", "b"]);
}

#[test]
fn board_layout_closed_tasks_keep_their_place() {
    let mut tasks = vec![t("a", &[]), t("b", &["a"])];
    tasks[0].closed = true;
    let l = layout(&tasks, 8);
    assert_eq!([at(&l, "a"), at(&l, "b")], [(0, 0), (1, 0)]);
    assert!(node(&l, &task("a")).closed);
}

#[test]
fn board_layout_colours_wrap_with_a_round_counter() {
    let mut tasks = vec![t("r0", &[]), t("r1", &[])];
    let mut deps = Vec::new();
    for i in 0..5 {
        let p = format!("p{i}");
        tasks.push(t(&p, &[]));
        deps.push((format!("d{i}"), p));
    }
    for (d, p) in &deps {
        tasks.push(t(d, &["r0", p]));
    }
    let l = layout(&tasks, 2);
    let cs: Vec<Colour> = (0..5).map(|k| node(&l, &NodeId::Join(k)).colour.expect("a join has a colour")).collect();
    assert_eq!(cs.iter().map(|c| (c.index, c.wrapped)).collect::<Vec<_>>(), [(0, 0), (1, 0), (0, 1), (1, 1), (0, 2)]);
    assert_eq!(l.joins[2].colour, Colour { index: 0, wrapped: 1 });
    assert_eq!(node(&l, &task("r0")).chips.len(), 5);
}

#[test]
fn board_layout_a_palette_of_zero_still_colours() {
    let l = layout(&[t("a", &[]), t("b", &[]), t("c", &["a", "b"])], 0);
    assert_eq!(l.joins[0].colour, Colour { index: 0, wrapped: 0 });
}

#[test]
fn board_layout_cycle_is_broken_and_flagged() {
    let l = layout(&[t("a", &["c"]), t("b", &["a"]), t("c", &["b"]), t("d", &[])], 8);
    assert!(l.cyclic);
    assert_eq!(l.nodes.len(), 4);
    // the best-priority task of the cycle loses its back edge and roots the rest
    assert_eq!([at(&l, "a"), at(&l, "b"), at(&l, "c")], [(0, 0), (1, 0), (2, 0)]);
    assert_eq!(at(&l, "d"), (0, 1));
    assert_eq!(l.edges.len(), 2);
    let again = layout(&[t("a", &["c"]), t("b", &["a"]), t("c", &["b"]), t("d", &[])], 8);
    assert_eq!(again, l);
}

#[test]
fn board_layout_self_and_two_cycles_terminate() {
    let l = layout(&[t("a", &["b"]), t("b", &["a"]), t("c", &["a", "b"])], 8);
    assert!(l.cyclic);
    assert_eq!(l.nodes.iter().filter(|n| matches!(n.id, NodeId::Task(_))).count(), 3);
    assert!(l.edges.iter().all(|e| node(&l, &e.from).row < node(&l, &e.to).row));
}

#[test]
fn board_layout_duplicate_ids_keep_the_first() {
    let l = layout(&[t("a", &[]), t("a", &["b"]), t("b", &[])], 8);
    assert_eq!(l.order, ["a", "b"]);
    assert_eq!(at(&l, "a"), (0, 0));
}

#[test]
fn board_layout_300_tasks_finish_fast() {
    let tasks: Vec<TaskIn> = (0..300)
        .map(|i: usize| {
            let w: Vec<String> = match i % 4 {
                0 => vec![],
                1 => vec![format!("t{}", i - 1)],
                2 => vec![format!("t{}", i - 1), format!("t{}", i - 2)],
                _ => vec![format!("t{}", i / 2), format!("t{}", i - 3), format!("t{}", i - 1)],
            };
            TaskIn { id: format!("t{i}"), waits_for: w, conditional: false, closed: false }
        })
        .collect();
    let started = std::time::Instant::now();
    let l = layout(&tasks, 8);
    let g = geometry(&l, &M);
    let _ = connect_targets(&tasks, "t150");
    let _ = drop_place(&g, "t3", 10.0, 10.0, M.gap_x);
    assert!(started.elapsed() < std::time::Duration::from_millis(500), "took {:?}", started.elapsed());
    assert!(!l.cyclic);
    assert_eq!(l.nodes.iter().filter(|n| matches!(n.id, NodeId::Task(_))).count(), 300);
    assert!(l.edges.iter().all(|e| node(&l, &e.from).row < node(&l, &e.to).row));
}

#[test]
fn board_layout_columns_are_dense_per_row() {
    let l = layout(&[t("a", &[]), t("b", &[]), t("c", &["a"]), t("d", &["a", "b"]), t("e", &["b"])], 8);
    let mut rows: std::collections::BTreeMap<usize, Vec<usize>> = Default::default();
    for n in &l.nodes {
        rows.entry(n.row).or_default().push(n.col);
    }
    for cols in rows.values() {
        assert_eq!(*cols, (0..cols.len()).collect::<Vec<_>>());
    }
}

// --- geometry

#[test]
fn board_layout_geometry_places_cards_and_joins() {
    let l = layout(&[t("a", &[]), t("b", &[]), t("s", &["a"]), t("j", &["a", "b"])], 8);
    let g = geometry(&l, &M);
    let r = |id: NodeId| g.nodes.iter().find(|p| p.id == id).expect("placed").rect;
    assert_eq!(r(task("a")), Rect { x: 0.0, y: 0.0, w: 100.0, h: 40.0 });
    assert_eq!(r(task("b")), Rect { x: 120.0, y: 0.0, w: 100.0, h: 40.0 });
    // row 1: the join first (centred vertically in the row), then "s"
    assert_eq!(r(NodeId::Join(0)), Rect { x: 0.0, y: 70.0 + 12.0, w: 16.0, h: 16.0 });
    assert_eq!(r(task("s")), Rect { x: 36.0, y: 70.0, w: 100.0, h: 40.0 });
    assert_eq!(r(task("j")), Rect { x: 0.0, y: 140.0, w: 100.0, h: 40.0 });
    assert_eq!((g.width, g.height), (220.0, 180.0));
}

#[test]
fn board_layout_geometry_of_nothing_is_empty() {
    let g = geometry(&layout(&[], 8), &M);
    assert!(g.nodes.is_empty() && g.edges.is_empty());
    assert_eq!((g.width, g.height), (0.0, 0.0));
}

#[test]
fn board_layout_edge_runs_down_across_down() {
    let l = layout(&[t("a", &[]), t("b", &[]), t("c", &["b"])], 8);
    let g = geometry(&l, &M);
    let e = g.edges.iter().find(|e| e.to == task("c")).expect("the edge");
    // from b's bottom centre (170, 40) to c's top centre (50, 70); lane at 55
    assert_eq!(e.segments.len(), 3);
    assert_eq!(e.segments[0], Rect { x: 169.0, y: 40.0, w: 2.0, h: 16.0 });
    assert_eq!(e.segments[1], Rect { x: 49.0, y: 54.0, w: 122.0, h: 2.0 });
    assert_eq!(e.segments[2], Rect { x: 49.0, y: 54.0, w: 2.0, h: 16.0 });
    assert_eq!(e.head, (50.0, 70.0));
}

#[test]
fn board_layout_straight_edge_is_one_segment() {
    let l = layout(&[t("a", &[]), t("b", &["a"])], 8);
    let g = geometry(&l, &M);
    assert_eq!(g.edges[0].segments, [Rect { x: 49.0, y: 40.0, w: 2.0, h: 30.0 }]);
    assert_eq!(g.edges[0].head, (50.0, 70.0));
}

#[test]
fn board_layout_edges_never_have_negative_size_and_keep_colour() {
    let tasks: Vec<TaskIn> = (0..40)
        .map(|i: usize| {
            let w = if i < 5 { vec![] } else { vec![format!("t{}", i % 5), format!("t{}", (i * 7 + 3) % i)] };
            TaskIn { id: format!("t{i}"), waits_for: w, conditional: false, closed: false }
        })
        .collect();
    let l = layout(&tasks, 3);
    let g = geometry(&l, &M);
    assert_eq!(g.edges.len(), l.edges.len());
    for (e, le) in g.edges.iter().zip(&l.edges) {
        assert_eq!(e.colour, le.colour);
        assert!(!e.segments.is_empty() && e.segments.len() <= 3);
        assert!(e.segments.iter().all(|s| s.w >= 0.0 && s.h >= 0.0));
    }
}

// --- connect

#[test]
fn board_layout_connect_targets_exclude_self_and_dependents() {
    // c waits for b waits for a; d is free; e waits for c
    let tasks = [t("a", &[]), t("b", &["a"]), t("c", &["b"]), t("d", &[]), t("e", &["c"])];
    let c = connect_targets(&tasks, "b");
    assert_eq!(c.add, set(&["d"]));
    assert_eq!(c.lift, set(&["a"]));
    let c = connect_targets(&tasks, "a");
    assert_eq!(c.add, set(&["d"]));
    assert!(c.lift.is_empty());
    let c = connect_targets(&tasks, "e");
    assert_eq!(c.add, set(&["a", "b", "d"]));
    assert_eq!(c.lift, set(&["c"]));
}

#[test]
fn board_layout_connect_targets_of_an_unknown_task_are_empty() {
    let c = connect_targets(&[t("a", &[])], "zz");
    assert!(c.add.is_empty() && c.lift.is_empty());
}

#[test]
fn board_layout_connect_targets_terminate_on_a_cycle() {
    let c = connect_targets(&[t("a", &["b"]), t("b", &["a"]), t("c", &[])], "a");
    assert_eq!(c.add, set(&["c"]));
    assert_eq!(c.lift, set(&["b"]));
}

// --- drop

fn row_of_three() -> Geometry {
    // a b c in row 0; x spans [0,100] [120,220] [240,340]
    geometry(&layout(&[t("a", &[]), t("b", &[]), t("c", &[])], 8), &M)
}

#[test]
fn board_layout_drop_left_half_goes_before_that_card() {
    let g = row_of_three();
    assert_eq!(drop_place(&g, "c", 130.0, 20.0, M.gap_x), Some(Some("b".into())));
    assert_eq!(drop_place(&g, "c", 10.0, 20.0, M.gap_x), Some(Some("a".into())));
}

#[test]
fn board_layout_drop_right_half_goes_before_the_next_in_priority() {
    let g = row_of_three();
    assert_eq!(drop_place(&g, "a", 200.0, 20.0, M.gap_x), Some(Some("c".into())));
    // right of the last card: last
    assert_eq!(drop_place(&g, "a", 330.0, 20.0, M.gap_x), Some(None));
    // within one gap right of c: still last
    assert_eq!(drop_place(&g, "a", 355.0, 20.0, M.gap_x), Some(None));
}

#[test]
fn board_layout_drop_farther_than_a_gap_from_every_card_is_none() {
    let g = row_of_three();
    assert_eq!(drop_place(&g, "a", 900.0, 20.0, M.gap_x), None, "far right");
    assert_eq!(drop_place(&g, "c", 10.0, 200.0, M.gap_x), None, "far below");
    assert_eq!(drop_place(&g, "c", 10.0, 55.0, M.gap_x), Some(Some("a".into())), "within a gap below a");
}

#[test]
fn board_layout_drop_that_changes_nothing_is_none() {
    let g = row_of_three();
    assert_eq!(drop_place(&g, "b", 150.0, 20.0, M.gap_x), None, "on itself");
    assert_eq!(drop_place(&g, "b", 90.0, 20.0, M.gap_x), None, "right of a is b's place");
    assert_eq!(drop_place(&g, "b", 250.0, 20.0, M.gap_x), None, "left of c is b's place");
    assert_eq!(drop_place(&g, "c", 330.0, 20.0, M.gap_x), None, "the last stays last");
    assert_eq!(drop_place(&g, "a", 10.0, 20.0, M.gap_x), None);
}

#[test]
fn board_layout_drop_skips_the_dragged_card_as_successor() {
    // order a b c; drag b onto a's right half: b's own place
    let g = row_of_three();
    assert_eq!(drop_place(&g, "b", 99.0, 20.0, M.gap_x), None);
    // drag a onto b's right half: before c
    assert_eq!(drop_place(&g, "a", 219.0, 20.0, M.gap_x), Some(Some("c".into())));
}

#[test]
fn board_layout_drop_with_a_single_card() {
    let g = geometry(&layout(&[t("a", &[])], 8), &M);
    assert_eq!(drop_place(&g, "a", 10.0, 10.0, M.gap_x), None);
    assert_eq!(drop_place(&g, "a", 90.0, 10.0, M.gap_x), None);
    let g = geometry(&layout(&[], 8), &M);
    assert_eq!(drop_place(&g, "a", 10.0, 10.0, M.gap_x), None);
}

#[test]
fn board_layout_drop_uses_priority_order_not_the_row() {
    // order: a, s, b; s sits in row 1 below a. Right half of a -> before s.
    let g = geometry(&layout(&[t("a", &[]), t("s", &["a"]), t("b", &[])], 8), &M);
    assert_eq!(drop_place(&g, "b", 90.0, 20.0, M.gap_x), Some(Some("s".into())));
    // nearest card to a point in row 1 is s; left half -> before s
    assert_eq!(drop_place(&g, "b", 5.0, 75.0, M.gap_x), Some(Some("s".into())));
}

#[test]
fn board_layout_joins_are_never_drop_targets() {
    // row 1: join at x [0,16], then "s" at [36,136]
    let l = layout(&[t("a", &[]), t("b", &[]), t("s", &["a"]), t("j", &["a", "b"])], 8);
    let g = geometry(&l, &M);
    // a point right of the join is nearest to s (left half) - never the join
    assert_eq!(drop_place(&g, "j", 18.0, 90.0, M.gap_x), Some(Some("s".into())));
}
