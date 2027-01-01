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

const M: Metrics = Metrics { card_w: 100.0, card_h: 40.0, gap_x: 20.0, gap_y: 30.0, join_line: 16.0, line: 2.0 };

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
fn board_layout_two_adjacent_predecessors_of_one_task_go_direct() {
    let l = layout(&[t("a", &[]), t("b", &[]), t("c", &["a", "b"])], 8);
    assert!(l.joins.is_empty(), "nothing crosses: no join");
    assert_eq!(at(&l, "c"), (1, 0));
    assert_eq!(edges(&l), [(task("a"), task("c"), None), (task("b"), task("c"), None)]);
    assert!(l.nodes.iter().all(|n| n.chips.is_empty()), "no join, no chip");
}

#[test]
fn board_layout_two_predecessors_of_two_tasks_cross_and_join() {
    let l = layout(&[t("a", &[]), t("b", &[]), t("p", &["a", "b"]), t("q", &["a", "b"])], 8);
    assert_eq!(l.joins.len(), 1, "a -> q and b -> p cross");
    assert_eq!(node(&l, &NodeId::Join(0)).row, 1);
    assert_eq!([at(&l, "p"), at(&l, "q")], [(2, 0), (2, 1)]);
}

#[test]
fn board_layout_a_join_that_keeps_the_crossing_is_not_shown() {
    // f stands between a and b; b -> d crosses f -> g whether d waits
    // direct or below a join, so it stays direct
    let tasks = [t("a", &[]), t("f", &[]), t("b", &[]), t("d", &["a", "b"]), t("g", &["f"])];
    assert!(probe(&tasks).direct_total > 0, "it does cross");
    assert!(layout(&tasks, 8).joins.is_empty());
}

#[test]
fn board_layout_a_card_in_the_way_stays_direct_when_a_join_would_pass_it_too() {
    // a -> d runs down through x; so would a -> the join
    let l = layout(&[t("a", &[]), t("b", &[]), t("x", &["a"]), t("y", &["b"]), t("d", &["a", "y"])], 8);
    assert_eq!(at(&l, "x"), (1, 0));
    assert!(l.joins.is_empty());
    assert_eq!(at(&l, "d"), (2, 0));
}

#[test]
fn board_layout_interleaved_sets_never_end_with_more_contacts_than_all_direct() {
    let tasks = [t("a", &[]), t("b", &[]), t("c", &[]), t("d", &[]), t("x", &["a", "c"]), t("y", &["b", "d"])];
    let l = layout(&tasks, 8);
    assert_eq!(l, layout(&tasks, 8), "a pure function of tasks and order");
    let p = probe(&tasks);
    assert!(p.total <= p.direct_total, "{} > {}", p.total, p.direct_total);
}

/// Small graphs, each task waiting for a few earlier ones.
fn generated(seed: u64) -> Vec<TaskIn> {
    let mut x = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
    let mut next = move |m: u64| {
        x = x.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
        (x >> 33) % m
    };
    let n = 3 + next(7) as usize;
    (0..n)
        .map(|i| {
            let waits: Vec<String> = (0..i).filter(|_| next(3) == 0).map(|p| format!("t{p}")).collect();
            TaskIn { id: format!("t{i}"), waits_for: waits, conditional: false, closed: false }
        })
        .collect()
}

#[test]
fn board_layout_joins_never_raise_the_board_s_contacts() {
    let mut joins = 0;
    for seed in 0..400 {
        let tasks = generated(seed);
        let p = probe(&tasks);
        assert!(p.total <= p.direct_total, "seed {seed}: {} > {}", p.total, p.direct_total);
        for (direct, with) in &p.joined {
            assert!(with < direct, "seed {seed}: a one-at-a-time join kept {with} >= {direct}");
        }
        joins += layout(&tasks, 8).joins.len();
    }
    assert!(joins > 0, "the generator makes joins at all");
}

/// Blocks of two tasks waiting for the same two, `k` side by side.
fn blocks(k: usize) -> Vec<TaskIn> {
    let mut tasks = Vec::new();
    for i in 0..k {
        tasks.push(t(&format!("a{i}"), &[]));
        tasks.push(t(&format!("b{i}"), &[]));
    }
    for i in 0..k {
        let (a, b) = (format!("a{i}"), format!("b{i}"));
        tasks.push(t(&format!("p{i}"), &[&a, &b]));
        tasks.push(t(&format!("q{i}"), &[&a, &b]));
    }
    tasks
}

#[test]
fn board_layout_blocks_side_by_side_all_join() {
    let p = probe(&blocks(5));
    assert_eq!((p.direct_total, p.total), (35, 0));
    assert_eq!(layout(&blocks(5), 8).joins.len(), 5);
    assert_eq!(layout(&blocks(1), 8).joins.len(), 1, "one block alone");
}

#[test]
fn board_layout_diamond_goes_direct() {
    let l = layout(&[t("top", &[]), t("l", &["top"]), t("r", &["top"]), t("bottom", &["r", "l"])], 8);
    assert!(l.joins.is_empty());
    assert_eq!(at(&l, "bottom"), (2, 0));
    assert_eq!(edges(&l).iter().filter(|(_, to, _)| *to == task("bottom")).count(), 2);
}

#[test]
fn board_layout_a_shown_join_carries_colour_edges_and_chips() {
    // p and q both wait for a and b: their direct edges would cross
    let l = layout(&[t("a", &[]), t("b", &[]), t("p", &["b", "a"]), t("q", &["a", "b"])], 8);
    let j = NodeId::Join(0);
    let jn = node(&l, &j);
    assert_eq!((jn.row, jn.col), (1, 0));
    assert_eq!(l.joins[0].preds, ["a", "b"]);
    assert_eq!(l.joins[0].dependents, ["p", "q"]);
    assert_eq!(jn.colour, Some(Colour { index: 0, wrapped: 0 }));
    let e = edges(&l);
    assert!(e.contains(&(task("a"), j.clone(), Some(0))));
    assert!(e.contains(&(task("b"), j.clone(), Some(0))));
    assert!(e.contains(&(j.clone(), task("p"), Some(0))));
    assert!(!e.iter().any(|(f, to, _)| *to == task("p") && *f != j));
    assert_eq!(node(&l, &task("a")).chips, [Colour { index: 0, wrapped: 0 }]);
    assert!(node(&l, &task("p")).chips.is_empty());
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
    // join {a,b} feeds "late" and "late2", join {b,c} feeds "early" and
    // "early2": same row, joins ordered by their slot, so {a,b} under a
    // and b comes first and takes colour 0.
    let l = layout(
        &[
            t("a", &[]),
            t("b", &[]),
            t("c", &[]),
            t("early", &["b", "c"]),
            t("early2", &["b", "c"]),
            t("x", &[]),
            t("late", &["a", "b"]),
            t("late2", &["a", "b"]),
        ],
        8,
    );
    assert_eq!(l.joins.len(), 2);
    assert_eq!(l.joins[0].dependents, ["late", "late2"]);
    assert_eq!(l.joins[1].dependents, ["early", "early2"]);
    assert_eq!([node(&l, &NodeId::Join(0)).col, node(&l, &NodeId::Join(1)).col], [0, 1]);
    let idx = |id: &str| node(&l, &task(id)).chips.iter().map(|c| c.index).collect::<Vec<_>>();
    assert_eq!(idx("a"), [0]);
    assert_eq!(idx("b"), [0, 1]);
    assert_eq!(idx("c"), [1]);
    assert!(idx("x").is_empty());
}

#[test]
fn board_layout_joins_lead_their_row() {
    // s waits for b; j for a and b: a -> j would cross b -> s
    let l = layout(&[t("a", &[]), t("b", &[]), t("s", &["b"]), t("j", &["a", "b"])], 8);
    assert_eq!(node(&l, &NodeId::Join(0)).row, 1);
    assert_eq!(node(&l, &NodeId::Join(0)).col, 0);
    assert_eq!(at(&l, "s"), (1, 1));
    assert_eq!(at(&l, "j"), (2, 0));
}

#[test]
fn board_layout_a_time_conditional_and_a_task_go_direct_side_by_side() {
    let mut tasks = vec![t("when", &[]), t("work", &[]), t("then", &["when", "work"])];
    tasks[0].conditional = true;
    let l = layout(&tasks, 8);
    assert!(l.joins.is_empty());
    assert_eq!(at(&l, "then"), (1, 0));
    assert!(node(&l, &task("when")).conditional);
}

#[test]
fn board_layout_join_sits_below_its_lowest_predecessor() {
    // "c" and "e" wait for "a" and for "b", which itself waits for "a".
    let l = layout(&[t("a", &[]), t("b", &["a"]), t("c", &["a", "b"]), t("e", &["a", "b"])], 8);
    assert_eq!(at(&l, "b"), (1, 0));
    assert_eq!(node(&l, &NodeId::Join(0)).row, 2);
    assert_eq!([at(&l, "c"), at(&l, "e")], [(3, 0), (3, 1)]);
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
    // five chains of 2 -> 2 blocks, each block below the last: each crosses
    let mut tasks = vec![t("r0", &[]), t("p0", &[])];
    for i in 0..5 {
        let (a, b) = if i == 0 { ("r0".to_string(), "p0".to_string()) } else { (format!("d{}", i - 1), format!("e{}", i - 1)) };
        tasks.push(t(&format!("d{i}"), &[&a, &b]));
        tasks.push(t(&format!("e{i}"), &[&a, &b]));
    }
    let l = layout(&tasks, 2);
    assert_eq!(l.joins.len(), 5);
    let cs: Vec<Colour> = (0..5).map(|k| node(&l, &NodeId::Join(k)).colour.expect("a join has a colour")).collect();
    assert_eq!(cs.iter().map(|c| (c.index, c.wrapped)).collect::<Vec<_>>(), [(0, 0), (1, 0), (0, 1), (1, 1), (0, 2)]);
    assert_eq!(l.joins[2].colour, Colour { index: 0, wrapped: 1 });
    assert_eq!(node(&l, &task("r0")).chips.len(), 1);
}

#[test]
fn board_layout_a_palette_of_zero_still_colours() {
    let l = layout(&[t("a", &[]), t("b", &[]), t("c", &["a", "b"]), t("d", &["a", "b"])], 0);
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
fn board_layout_row_zero_is_dense_and_every_row_keeps_its_order() {
    let l = layout(&[t("a", &[]), t("b", &[]), t("c", &["a"]), t("d", &["a", "b"]), t("e", &["b"]), t("f", &[])], 8);
    let mut rows: std::collections::BTreeMap<usize, Vec<usize>> = Default::default();
    for n in &l.nodes {
        rows.entry(n.row).or_default().push(n.col);
    }
    assert_eq!(rows[&0], [0, 1, 2]);
    for cols in rows.values() {
        assert!(cols.windows(2).all(|w| w[0] < w[1]), "{cols:?}");
    }
}

#[test]
fn board_layout_a_task_sits_under_its_predecessor() {
    let l = layout(&[t("a", &[]), t("b", &[]), t("c", &[]), t("d", &["c"])], 8);
    assert_eq!(at(&l, "d"), (1, 2), "under c, a gap before it");
}

#[test]
fn board_layout_a_task_sits_under_the_centre_of_its_predecessors() {
    let l = layout(&[t("a", &[]), t("x", &[]), t("y", &[]), t("b", &[]), t("d", &["a", "b"])], 8);
    assert!(l.joins.is_empty());
    assert_eq!(at(&l, "d"), (1, 1), "the centre of 0 and 3, rounded down");
}

#[test]
fn board_layout_a_crowd_is_centred_on_its_slot_in_order() {
    // all three want column 2; they keep priority order around it
    let l = layout(&[t("a", &[]), t("b", &[]), t("c", &[]), t("x", &["c"]), t("y", &["c"]), t("z", &["c"])], 8);
    assert_eq!([at(&l, "x"), at(&l, "y"), at(&l, "z")], [(1, 1), (1, 2), (1, 3)]);
}

#[test]
fn board_layout_a_deep_chain_of_pairs_does_not_drift_right() {
    let l = layout(
        &[t("a", &[]), t("b", &["a"]), t("c", &["a"]), t("d", &["c"]), t("e", &["c"]), t("f", &["e"]), t("g", &["e"])],
        8,
    );
    let used = l.nodes.iter().map(|n| n.col + 1).max().unwrap_or(0);
    assert_eq!(used, 2, "each pair centred under its parent");
}

#[test]
fn board_layout_a_join_takes_its_place_in_the_row_by_its_slot() {
    let tasks = [t("a", &[]), t("b", &[]), t("c", &[]), t("d", &[]), t("t", &["a"]), t("x", &["c", "d"]), t("y", &["c", "d"])];
    let l = layout(&tasks, 8);
    assert_eq!(l.joins.len(), 1);
    assert_eq!(at(&l, "t"), (1, 0), "under a, not pushed right of the join");
    assert_eq!(node(&l, &NodeId::Join(0)).col, 2);
    assert_eq!(probe(&tasks).total, 0);
}

#[test]
fn board_layout_a_join_s_dependents_spread_under_it() {
    let l = layout(&blocks(2), 8);
    assert_eq!(l.joins.len(), 2);
    let col = |k: usize| node(&l, &NodeId::Join(k)).col;
    assert_eq!([col(0), col(1)], [0, 2], "under their predecessors");
    assert_eq!([at(&l, "p0"), at(&l, "q0"), at(&l, "p1"), at(&l, "q1")], [(2, 0), (2, 1), (2, 2), (2, 3)]);
}

/// A board of `n` tasks: eight roots, then each waiting for one to three
/// earlier ones.
fn wide(n: usize) -> Vec<TaskIn> {
    let mut x: u64 = 0x9e37_79b9_7f4a_7c15;
    let mut next = move |m: u64| {
        x = x.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
        (x >> 33) % m
    };
    (0..n)
        .map(|i| {
            let k = if i < 8 { 0 } else { 1 + next(3) };
            let waits: Vec<String> = (0..k).map(|_| format!("t{}", next(i as u64))).collect();
            TaskIn { id: format!("t{i}"), waits_for: waits, conditional: false, closed: false }
        })
        .collect()
}

#[test]
fn board_layout_gaps_keep_the_canvas_within_twice_the_dense_width() {
    let l = layout(&wide(60), 8);
    let mut per_row: std::collections::BTreeMap<usize, usize> = Default::default();
    for n in &l.nodes {
        *per_row.entry(n.row).or_default() += 1;
    }
    let dense = per_row.values().copied().max().unwrap_or(0);
    let used = l.nodes.iter().map(|n| n.col + 1).max().unwrap_or(0);
    assert!(used <= 2 * dense, "{used} slots for {dense} dense");
}

#[test]
fn board_layout_geometry_follows_the_right_most_slot() {
    let g = geometry(&layout(&[t("a", &[]), t("b", &[]), t("c", &[]), t("d", &["c"])], 8), &M);
    let d = g.nodes.iter().find(|p| p.id == task("d")).expect("d").rect;
    assert_eq!((d.x, d.y), (240.0, 70.0), "column 2 of row 1");
    assert_eq!(g.width, 340.0);
}

#[test]
fn board_layout_a_drop_in_a_gap_goes_before_the_card_on_its_right() {
    // row 1 holds only d, in column 2 ([240, 340]); its left slots are empty
    let g = geometry(&layout(&[t("a", &[]), t("b", &[]), t("c", &[]), t("d", &["c"]), t("e", &[])], 8), &M);
    assert_eq!(drop_place(&g, "a", 225.0, 90.0, M.gap_x), Some(Some("d".into())), "the gap left of d");
    assert_eq!(drop_place(&g, "a", 50.0, 90.0, M.gap_x), None, "farther than reach from every card");
    // right of the row's last card: as on its right half, before what follows d
    assert_eq!(drop_place(&g, "a", 355.0, 90.0, M.gap_x), Some(Some("e".into())));
    assert_eq!(drop_place(&g, "a", 900.0, 90.0, M.gap_x), None, "far right");
}

// --- geometry

#[test]
fn board_layout_geometry_places_cards_and_joins() {
    let l = layout(&[t("a", &[]), t("b", &[]), t("s", &["b"]), t("j", &["a", "b"])], 8);
    let g = geometry(&l, &M);
    let r = |id: NodeId| g.nodes.iter().find(|p| p.id == id).expect("placed").rect;
    assert_eq!(r(task("a")), Rect { x: 0.0, y: 0.0, w: 100.0, h: 40.0 });
    assert_eq!(r(task("b")), Rect { x: 120.0, y: 0.0, w: 100.0, h: 40.0 });
    // row 1: the join box first, card wide, a heading and two lines tall
    assert_eq!(r(NodeId::Join(0)), Rect { x: 0.0, y: 70.0, w: 100.0, h: 56.0 });
    assert_eq!(r(task("s")), Rect { x: 120.0, y: 70.0, w: 100.0, h: 40.0 });
    // the row is as tall as the join
    assert_eq!(r(task("j")), Rect { x: 0.0, y: 70.0 + 56.0 + 30.0, w: 100.0, h: 40.0 });
    assert_eq!((g.width, g.height), (220.0, 196.0));
}

#[test]
fn board_layout_a_long_join_list_caps_its_height_and_rows_never_overlap() {
    let names = ["a", "b", "c", "d", "e", "f"];
    let mut tasks: Vec<TaskIn> = names.iter().map(|n| t(n, &[])).collect();
    tasks.push(t("x", &names));
    tasks.push(t("y", &names));
    let l = layout(&tasks, 8);
    let g = geometry(&l, &M);
    let join = g.nodes.iter().find(|p| p.id == NodeId::Join(0)).expect("a join").rect;
    assert_eq!(join.h, M.join_line * (JOIN_LINES as f32 + 1.5));
    for (i, a) in g.nodes.iter().enumerate() {
        for b in &g.nodes[i + 1..] {
            let (a, b) = (a.rect, b.rect);
            let apart = a.x + a.w <= b.x || b.x + b.w <= a.x || a.y + a.h <= b.y || b.y + b.h <= a.y;
            assert!(apart, "{a:?} overlaps {b:?}");
        }
    }
}

#[test]
fn board_layout_geometry_of_nothing_is_empty() {
    let g = geometry(&layout(&[], 8), &M);
    assert!(g.nodes.is_empty() && g.edges.is_empty());
    assert_eq!((g.width, g.height), (0.0, 0.0));
}

#[test]
fn board_layout_edge_runs_down_across_down() {
    // c sits under a, the centre of a and b
    let l = layout(&[t("a", &[]), t("b", &[]), t("c", &["a", "b"])], 8);
    let g = geometry(&l, &M);
    let e = g.edges.iter().find(|e| e.from == task("b") && e.to == task("c")).expect("the edge");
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
        assert!(!e.segments.is_empty() && e.segments.len() <= 5);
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
    // row 1: the join at x [0,100], then "s" at [120,220]
    let l = layout(&[t("a", &[]), t("b", &[]), t("s", &["b"]), t("j", &["a", "b"])], 8);
    let g = geometry(&l, &M);
    // a point in the gap after the join is nearest to s's left half - never the join
    assert_eq!(drop_place(&g, "j", 110.0, 90.0, M.gap_x), Some(Some("s".into())));
}

/// 300 tasks: 30 roots, then each waiting for two or three of the last
/// 40, so many groups touch other edges.
fn crowded() -> Vec<TaskIn> {
    let mut x: u64 = 0x2545_f491_4f6c_dd1d;
    let mut next = move |m: u64| {
        x = x.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
        (x >> 33) % m
    };
    (0..300usize)
        .map(|i| {
            let waits: Vec<String> = if i < 30 {
                Vec::new()
            } else {
                (0..2 + next(2)).map(|_| format!("t{}", i - 1 - next(40.min(i as u64)) as usize)).collect()
            };
            TaskIn { id: format!("t{i}"), waits_for: waits, conditional: false, closed: false }
        })
        .collect()
}

#[test]
fn board_layout_300_tasks_with_many_touching_groups_finish_in_time() {
    let tasks = crowded();
    assert!(probe(&tasks).contacted >= 50, "{} groups touch", probe(&tasks).contacted);
    // measured 1.8 s in the test profile (133 s before the bucketed total)
    let started = std::time::Instant::now();
    let l = layout(&tasks, 8);
    assert!(started.elapsed() < std::time::Duration::from_secs(10), "took {:?}", started.elapsed());
    assert!(!l.joins.is_empty());
}

#[test]
fn board_layout_the_bucketed_total_counts_as_the_pairwise_one() {
    for seed in 0..200 {
        let tasks = generated(seed);
        let (kept, index) = dedup(&tasks);
        let (preds, topo, _) = prepare(&kept, &index);
        let gr = groups(&preds);
        for joined in [vec![false; gr.sets.len()], vec![true; gr.sets.len()]] {
            let plan = Plan::new(&preds, &topo, &gr, &joined);
            assert_eq!(plan.total(), plan.total_naive(), "seed {seed}");
        }
    }
}

/// `n` tasks, the lower half waiting for `k` spread ones of the upper half.
fn dense(n: usize, k: usize) -> Vec<TaskIn> {
    let h = n / 2;
    (0..n)
        .map(|i| {
            let waits = if i < h { Vec::new() } else { (0..k).map(|j| format!("t{}", (i * 7 + j * (i % 5 + 3)) % h)).collect() };
            TaskIn { id: format!("t{i}"), waits_for: waits, conditional: false, closed: false }
        })
        .collect()
}

/// The join search has a budget; past it the edges stay direct, so no
/// board holds up the window.
#[test]
fn board_layout_a_very_dense_board_stops_looking_for_joins() {
    let tasks = dense(240, 60);
    COMPARED.with(|c| c.set(0));
    let l = layout(&tasks, 8);
    let compared = COMPARED.with(std::cell::Cell::get);
    assert!((1..=JOIN_WORK).contains(&compared), "{compared} pairs");
    assert_eq!(l.nodes.iter().filter(|n| matches!(n.id, NodeId::Task(_))).count(), 240, "every task is drawn");
    assert_eq!(layout(&blocks(40), 8).joins.len(), 40, "160 tasks, ordinary links: all joined");
}

#[test]
fn board_layout_workflow_edges_clear_every_intermediate_card() {
    for tasks in [
        vec![t("a", &[]), t("b", &["a"]), t("c", &["a", "b"])],
        vec![t("a", &[]), t("b", &["a"]), t("c", &["a"]), t("d", &["b"]), t("e", &["c", "d", "a"])],
    ].into_iter().chain((0..500).map(generated)) {
        let g = geometry(&layout(&tasks, 5), &M);
        for edge in &g.edges {
            for s in &edge.segments {
                for n in &g.nodes {
                    let r = n.rect;
                    assert!(
                        s.x + s.w <= r.x || r.x + r.w <= s.x || s.y + s.h <= r.y || r.y + r.h <= s.y,
                        "{edge:?} crosses {n:?}"
                    );
                }
            }
        }
    }
}
