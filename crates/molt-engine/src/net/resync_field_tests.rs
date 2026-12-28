// SPDX-License-Identifier: GPL-3.0-or-later

//! An operator resync of a long-running, compacted sender, and what its
//! frames do on the resyncing seat (`delivery_guarantee.md` §10, §11).

use super::test_support::{presence_fixture, T};
use crate::chain::test_support::{chain_peer_3, Builder};
use molt_core::{EventEnvelope, HeightHash, MessageId, RestoreProof, WorkspaceEvent};

const SEATS: [&str; 3] = ["petra", "walter", "dora"];
/// A long-running sender's log position.
const HIGH: u64 = 300_000;
/// Its log is compacted below this seq.
const RETAINED_FROM: u64 = 299_500;

fn chat(from: &str, seq: u64, prev: u64, body: &str) -> EventEnvelope {
    let mut id = [0u8; 16];
    id[..8].copy_from_slice(&seq.to_le_bytes());
    EventEnvelope {
        prev_seq: prev,
        seq,
        ts: T + 600,
        by: from.to_string(),
        body: WorkspaceEvent::Chat(molt_core::ChatMessage::text(MessageId(id), from, body, T)),
    }
}

fn deliver(st: &mut crate::State, env: EventEnvelope) {
    let from = env.by.clone();
    st.cmd_net_delivered(from, env, None).expect("a wire delivery acks");
}

fn bodies(st: &crate::State, body: &str) -> usize {
    st.chat.iter().filter(|m| m.body == body).count()
}

fn accepted(st: &crate::State, from: &str, seq: u64) -> bool {
    st.delivery.accepted.get(from).is_some_and(|w| w.is_accepted(seq))
}

/// ada holding bob's window up to [`HIGH`] (accepted live, chained), then
/// resyncing bob.
fn resynced_bob() -> crate::State {
    let mut st = presence_fixture();
    deliver(&mut st, chat("bob", HIGH - 1, 0, "before"));
    deliver(&mut st, chat("bob", HIGH, HIGH - 1, "before"));
    assert!(accepted(&st, "bob", HIGH));
    st.cmd_resync_seat("bob".to_string(), false).expect("resync");
    let w = st.delivery.accepted.get("bob").cloned().unwrap_or_default();
    assert_eq!((w.proof, w.high), (RestoreProof::Operator, 0));
    st
}

fn silent(st: &crate::State, member: &str) -> bool {
    st.chain_lag().silent.iter().any(|s| s.member == member)
}

/// "Heard" (last_seen, `chain_lag.silent`) is fed by the runtime's
/// `peer_seen`, which fires for every decrypted frame before the engine
/// sees it; a held frame neither hears nor silences. A seat that stays
/// silent after a resync therefore decrypted nothing from the sender.
#[test]
fn a_resynced_seat_is_still_heard() {
    let mut st = resynced_bob();
    st.presence.clock_override = Some(T + 600);
    // the engine path alone never stamps presence, held or not
    deliver(&mut st, chat("bob", HIGH + 1, HIGH, "fresh"));
    assert!(!accepted(&st, "bob", HIGH + 1), "owed behind the reset window");
    assert!(silent(&st, "bob"), "the engine path stamped presence");
    // what `ingest_one` does for a decrypted frame: peer_seen, then deliver
    st.cmd_net_peer_seen("bob".to_string(), None).expect("seen");
    deliver(&mut st, chat("bob", HIGH + 2, HIGH + 1, "fresh"));
    assert!(!accepted(&st, "bob", HIGH + 2));
    assert!(!silent(&st, "bob"), "a resynced sender whose frames decrypt reads silent");
    assert_eq!(bodies(&st, "fresh"), 2, "both visible while the history is owed");
    // Early application also records the authenticated frame stamp.
    assert!(
        st.recovery.frame_heard.get("bob").is_some_and(|t| *t == T + 600),
        "the early frame was not heard"
    );
}

/// The listing a v0.1.6 sender answers for `(after, upto]`
/// (`group_runtime.rs` gap task): its own seqs still in its log, at most
/// one page; a compacted range lists empty.
fn listing(after: u64, cursor: u64) -> (u64, Vec<u64>) {
    let upto = (after + molt_net::gap::GAP_RANGE_MAX).min(cursor);
    let mut own: Vec<u64> = (after + 1..=upto).filter(|s| *s >= RETAINED_FROM).collect();
    if own.len() > molt_net::gap::GAP_LIST_MAX {
        own.truncate(molt_net::gap::GAP_LIST_MAX);
        return (*own.last().expect("a full page"), own);
    }
    (upto, own)
}

/// With an answering, compacted sender the wait ends without `give_up`,
/// but only after one listing round per [`molt_core::ACCEPT_WINDOW_BITS`]
/// seqs of the sender's log: the receiver asks `(frontier, frontier +
/// 1024]` and an empty page raises the frontier by exactly that much.
#[test]
fn a_resync_of_a_seat_with_a_compacted_history_ends_without_give_up() {
    let mut st = resynced_bob();
    let fresh_top = HIGH + 4;
    for seq in HIGH + 1..=fresh_top {
        deliver(&mut st, chat("bob", seq, seq - 1, "fresh"));
    }
    assert_eq!(bodies(&st, "fresh"), 4, "shown before the first listing");
    let frontier = |st: &crate::State| {
        st.inbound_held_view().into_iter().find(|r| r.member == "bob").map(|r| r.frontier)
    };
    let mut rounds = 0u64;
    while let Some(after) = frontier(&st) {
        rounds += 1;
        assert!(rounds < 2_000, "the frontier stopped at {after}");
        let (through, own) = listing(after, fresh_top);
        st.cmd_net_gap_listed(&"bob".to_string(), &"ada".to_string(), after, through, own.clone());
        // the named asks answered: every listed seq not here is resent
        for s in own {
            if !super::delivery::early::here(&st.delivery.accepted["bob"], s) && !st.inbound_held_has("bob", s) {
                deliver(&mut st, chat("bob", s, s - 1, "resent"));
            }
        }
    }
    assert_eq!(bodies(&st, "fresh"), 4, "the fresh frames applied");
    let empty_rounds = (RETAINED_FROM - 1) / molt_core::ACCEPT_WINDOW_BITS;
    assert!(rounds > empty_rounds, "rounds={rounds} empty_rounds={empty_rounds}");
    eprintln!("listing rounds until the fresh frames joined: {rounds}");
    // through: an ordinary window again. A gap a quarter of an hour later
    // is no resync - it names no remedy and a default call finds none
    // "running" (review 2026-12-04: the stale mark let a skip drop a seq
    // that was seconds away).
    st.presence.clock_override = Some(T + 700);
    st.inbound_gap_tick(T + 700);
    assert_eq!(st.delivery.accepted["bob"].proof, RestoreProof::Current);
    let late = T + 700 + 2 * super::delivery::REMEDY_AFTER_SECS;
    st.presence.clock_override = Some(late);
    st.inbound_gap_tick(late);
    deliver(&mut st, chat("bob", fresh_top + 2, fresh_top + 1, "overtook"));
    st.inbound_gap_tick(late + 1);
    let row = st.inbound_held_view().into_iter().find(|r| r.member == "bob").expect("the gap shows");
    assert!(!row.from_start && row.remedy.is_empty(), "{row:?}");
    assert!(!st.resync_running("bob"));
}

/// A reset window that holds nothing names no remedy however long its
/// sender stays quiet; one that holds frames behind a frontier that stood
/// still for [`super::delivery::REMEDY_AFTER_SECS`] does.
#[test]
fn only_a_stalled_hold_with_frames_names_the_remedy() {
    let mut st = resynced_bob();
    let wait = super::delivery::REMEDY_AFTER_SECS;
    let remedy = |st: &crate::State| st.inbound_held_view().into_iter().find(|r| r.member == "bob").map(|r| r.remedy);
    st.presence.clock_override = Some(T + 2 * wait);
    st.inbound_gap_tick(T + 2 * wait);
    assert_eq!(remedy(&st), Some(String::new()), "nothing held, nothing to end");
    deliver(&mut st, chat("bob", HIGH + 1, HIGH, "fresh"));
    st.inbound_gap_tick(T + 2 * wait + 1);
    assert_eq!(remedy(&st), Some(String::new()), "the clock starts with the first held frame");
    st.presence.clock_override = Some(T + 3 * wait + 1);
    st.inbound_gap_tick(T + 3 * wait + 1);
    assert_eq!(remedy(&st), Some("resync_seat".to_string()));
}

/// `give_up` with nothing held and nothing accepted (the field shape): the
/// next frame is the baseline, applied and owed an ack; its successor
/// chains on.
#[test]
fn after_give_up_the_next_frame_is_the_baseline_and_is_acked() {
    let mut st = resynced_bob();
    assert!(st.inbound_held_view().iter().any(|r| r.member == "bob" && r.from_start && r.held == 0));
    st.cmd_resync_seat("bob".to_string(), true).expect("give up");
    assert!(st.inbound_held_view().iter().all(|r| r.member != "bob"));
    st.delivery.ack_due.clear();
    deliver(&mut st, chat("bob", HIGH + 1, HIGH, "fresh"));
    assert_eq!(bodies(&st, "fresh"), 1, "the baseline applied");
    assert!(accepted(&st, "bob", HIGH + 1));
    assert!(st.delivery.ack_due.contains_key("bob"), "no ack owed");
    deliver(&mut st, chat("bob", HIGH + 2, HIGH + 1, "fresh"));
    assert_eq!(bodies(&st, "fresh"), 2, "the successor chained on");
    assert!(st.inbound_held_view().iter().all(|r| r.member != "bob"));
}

fn request(seq: u64, prev: u64, known: &[HeightHash]) -> EventEnvelope {
    EventEnvelope {
        prev_seq: prev,
        seq,
        ts: T + 600,
        by: "dora".to_string(),
        body: WorkspaceEvent::chain_request(1, known.to_vec()),
    }
}

/// walter on a two-block chain, holding dora's window up to [`HIGH`] and
/// her earlier request and claim gates; the genesis as dora knows it.
fn walter_with_dora() -> (crate::State, Vec<HeightHash>) {
    let mut b = Builder::new(&SEATS, 2);
    let mut walter = chain_peer_3("walter", &b);
    walter.presence.clock_override = Some(T + 600);
    let genesis = walter.chain.head.clone().expect("the genesis");
    b.commit_applied(1, &["petra", "walter"]);
    walter.adopt_chain(b.blocks.clone());
    assert_eq!(walter.chain.head.as_ref().map(|h| h.height), Some(1));
    deliver(&mut walter, chat("dora", HIGH - 1, 0, "before"));
    deliver(&mut walter, chat("dora", HIGH, HIGH - 1, "before"));
    walter.chain.request_seq.insert("dora".to_string(), HIGH - 50);
    walter.chain.peer_claim_seq.insert("dora".to_string(), HIGH - 50);
    (walter, vec![HeightHash { height: genesis.height, hash: genesis.hash }])
}

#[test]
fn after_give_up_a_fresh_chain_request_is_served() {
    let (mut walter, known) = walter_with_dora();
    walter.cmd_resync_seat("dora".to_string(), false).expect("resync");
    walter.cmd_resync_seat("dora".to_string(), true).expect("give up");
    deliver(&mut walter, request(HIGH + 1, HIGH, &known));
    assert_eq!(walter.chain.request_seq.get("dora"), Some(&(HIGH + 1)), "taken as stale");
    assert_eq!(walter.chain.peer_claim_seq.get("dora"), Some(&(HIGH + 1)), "no head claim");
    assert!(walter.chain.served_at.contains_key("dora"), "not served");
}

/// A held `ChainRequest` is judged against what was applied, not against
/// a later frame held with it. Both release paths: `give_up`, a listing.
#[test]
fn a_held_chain_request_released_with_a_later_frame_is_still_served() {
    let mut outcomes = Vec::new();
    for via in ["give_up", "listing"] {
        let (mut walter, known) = walter_with_dora();
        let base = if via == "give_up" {
            walter.cmd_resync_seat("dora".to_string(), false).expect("resync");
            HIGH
        } else {
            HIGH + molt_core::ACCEPT_WINDOW_BITS + 10
        };
        deliver(&mut walter, request(base + 1, base, &known));
        deliver(&mut walter, chat("dora", base + 2, base + 1, "later"));
        assert!(walter.inbound_held_has("dora", base + 1), "{via}: the request is not held");
        assert_eq!(bodies(&walter, "later"), 1, "{via}: the later chat shows early");
        assert!(!accepted(&walter, "dora", base + 2));
        assert_eq!(walter.seen_high("dora"), base + 2, "{via}: holding raised seen_high");
        if via == "give_up" {
            walter.cmd_resync_seat("dora".to_string(), true).expect("give up");
        } else {
            // nothing of dora's own up to the cap; her request's prev resent
            let cap = HIGH + molt_core::ACCEPT_WINDOW_BITS;
            walter.cmd_net_gap_listed(&"dora".to_string(), &"walter".to_string(), HIGH, cap, Vec::new());
            deliver(&mut walter, chat("dora", base, HIGH, "resent"));
        }
        assert!(accepted(&walter, "dora", base + 1), "{via}: the request was not released");
        assert_eq!(bodies(&walter, "later"), 1, "{via}: the later frame was not released");
        let taken = walter.chain.request_seq.get("dora") == Some(&(base + 1));
        outcomes.push((via, taken, walter.chain.served_at.contains_key("dora")));
    }
    assert!(outcomes.iter().all(|(_, taken, served)| *taken && *served), "(via, taken, served): {outcomes:?}");
}

/// The control of the test above: the same held request with no later
/// frame held behind it is served on release.
#[test]
fn a_held_chain_request_released_alone_is_served() {
    let (mut walter, known) = walter_with_dora();
    walter.cmd_resync_seat("dora".to_string(), false).expect("resync");
    deliver(&mut walter, request(HIGH + 1, HIGH, &known));
    assert!(walter.inbound_held_has("dora", HIGH + 1));
    walter.cmd_resync_seat("dora".to_string(), true).expect("give up");
    assert_eq!(walter.chain.request_seq.get("dora"), Some(&(HIGH + 1)));
    assert!(walter.chain.served_at.contains_key("dora"));
}

/// D2 residual (Q1): no gate reads a frame's stamp, so a backlog hours
/// old arriving in seq order with nothing newer of the sender known still
/// takes live effects - served, counted as the seat's head claim.
#[test]
fn an_in_order_backlog_with_nothing_newer_still_counts() {
    let (mut walter, known) = walter_with_dora();
    walter.presence.clock_override = Some(T + 3 * 3_600);
    let mut old = request(HIGH + 1, HIGH, &known);
    old.ts = T;
    deliver(&mut walter, old);
    assert!(walter.chain.served_at.contains_key("dora"), "a three-hour-old request was not served");
    assert_eq!(walter.chain.peer_claim_seq.get("dora"), Some(&(HIGH + 1)), "not counted as the head claim");
}

/// A seq of dora's held above the cap (its prev unaccepted): fresh-first
/// put it ahead of her walk.
const AHEAD: u64 = HIGH + molt_core::ACCEPT_WINDOW_BITS + 10;

fn hold_ahead(walter: &mut crate::State, body: WorkspaceEvent) {
    deliver(walter, EventEnvelope { prev_seq: AHEAD - 1, seq: AHEAD, ts: T + 600, by: "dora".to_string(), body });
    assert!(walter.inbound_held_has("dora", AHEAD), "not held above the cap");
}

/// D2 task 1: a request of dora's older than a held chain frame of hers is
/// history - not served, no head claim, no request round.
#[test]
fn a_request_older_than_a_held_chain_frame_takes_no_live_effects() {
    let (mut walter, known) = walter_with_dora();
    hold_ahead(&mut walter, WorkspaceEvent::chain_request(1, known.clone()));
    deliver(&mut walter, request(HIGH + 1, HIGH, &known));
    assert!(accepted(&walter, "dora", HIGH + 1), "the older request was not applied");
    assert!(!walter.chain.served_at.contains_key("dora"), "served");
    assert_eq!(walter.chain.peer_claim_seq.get("dora"), Some(&(HIGH - 50)), "counted as a head claim");
    assert_eq!(walter.chain.request_seq.get("dora"), Some(&(HIGH - 50)), "taken as the newest request");
}

fn block_frame(block: &molt_core::ChainBlock) -> EventEnvelope {
    EventEnvelope { prev_seq: HIGH, seq: HIGH + 1, ts: T + 600, by: "dora".to_string(), body: WorkspaceEvent::Committed(block.clone()) }
}

/// D2 task 2: a block in a frame older than a held chain frame of its
/// sender is still ingested - one of another branch is stashed as a fork
/// candidate, one extending this chain is applied - but it no longer
/// clears its sender's divergence mark. The control: nothing newer known.
/// (Its marking stays with the F1 rule, `heal_diag_tests` pins it.)
#[test]
fn a_superseded_block_clears_no_divergence_but_competes() {
    let mut b = Builder::new(&SEATS, 2);
    let note = crate::chain::test_support::applied(9, serde_json::json!({ "op": "add_note", "id": 9 }));
    let foreign = b.seal_on(2, &"cd".repeat(32), note, &["petra", "dora"]);
    b.commit_applied(1, &["petra", "walter"]);
    b.commit_applied(2, &["petra", "dora"]);
    let next = b.blocks.last().expect("block 2").clone();
    let mut seen = Vec::new();
    for superseded in [false, true] {
        let seated = || {
            let (mut walter, known) = walter_with_dora();
            if superseded {
                hold_ahead(&mut walter, WorkspaceEvent::chain_request(1, known));
            }
            walter
        };
        let mut other = seated();
        deliver(&mut other, block_frame(&foreign));
        assert!(other.chain.fork_candidates.contains_key(&2), "superseded={superseded}: not stashed");
        let mut walter = seated();
        walter.chain.diverged.insert(
            "dora".to_string(),
            molt_core::ChainDivergence { peer: "dora".to_string(), since_height: 0, seen_ts: T },
        );
        deliver(&mut walter, block_frame(&next));
        assert_eq!(walter.chain.head.as_ref().map(|h| h.height), Some(2), "superseded={superseded}: not applied");
        seen.push((superseded, walter.chain.diverged.contains_key("dora")));
    }
    assert_eq!(seen, vec![(false, false), (true, true)], "(superseded, still diverged)");
}

/// D2 task 3: a superseded request sets no seat head and counts no heal
/// round.
#[test]
fn a_superseded_request_sets_no_seat_head_and_counts_no_heal_round() {
    let (mut walter, known) = walter_with_dora();
    hold_ahead(&mut walter, WorkspaceEvent::chain_request(1, known.clone()));
    deliver(&mut walter, request(HIGH + 1, HIGH, &known));
    let mut seats = walter.seat_syncs(&std::collections::HashSet::new());
    walter.fill_seat_reports(&mut seats);
    let dora = seats.iter().find(|s| s.member == "dora").expect("dora");
    assert_eq!(dora.head_height, None, "a superseded head reached the seat row");
    assert!(walter.chain.heal_loops.iter().all(|l| l.peer != "dora"), "a heal round counted");
    assert!(!walter.chain.peer_head_at.contains_key("dora"), "a fresh report");
}

/// D2 task 4: the keepalive is no chain frame - one with a higher seq
/// does not make a real request history.
#[test]
fn a_keepalive_is_no_chain_frame() {
    let (mut walter, known) = walter_with_dora();
    let keepalive = WorkspaceEvent::chain_request(u64::MAX, Vec::new());
    deliver(&mut walter, EventEnvelope { prev_seq: 0, seq: HIGH + 2, ts: T + 600, by: "dora".to_string(), body: keepalive });
    assert!(accepted(&walter, "dora", HIGH + 2), "the keepalive was not applied");
    deliver(&mut walter, request(HIGH + 1, HIGH, &known));
    assert_eq!(walter.chain.request_seq.get("dora"), Some(&(HIGH + 1)), "taken as stale");
    assert!(walter.chain.served_at.contains_key("dora"), "not served");
}

/// D2 task 5: a new incarnation's frames are not judged by the old one's
/// held chain frame.
#[test]
fn a_restore_resets_the_chain_high() {
    let (mut walter, known) = walter_with_dora();
    hold_ahead(&mut walter, WorkspaceEvent::chain_request(1, known.clone()));
    walter.reset_after_rekey("dora");
    deliver(&mut walter, request(5, 0, &known));
    assert_eq!(walter.chain.request_seq.get("dora"), Some(&5), "the new device's request taken as stale");
    assert!(walter.chain.served_at.contains_key("dora"), "not served");
}

/// D2 Q1-B: dora's sheet named a newer chain frame of hers. Her backlog
/// below it states no head, but its request is still served: the sheet
/// outruns every frame, and a dropped request costs her a retry round.
#[test]
fn a_backlog_below_the_advertised_chain_seq_is_served_but_states_no_head() {
    let (mut walter, known) = walter_with_dora();
    walter.presence.clock_override = Some(T + 3 * 3_600);
    walter.cmd_net_peer_chain_seq("dora".to_string(), 0, None).expect("ack");
    assert!(!walter.delivery.chain_advertised.contains_key("dora"), "a zero was taken");
    walter.cmd_net_peer_chain_seq("dora".to_string(), HIGH + 3, None).expect("ack");
    for seq in HIGH + 1..=HIGH + 2 {
        let mut old = request(seq, seq - 1, &known);
        old.ts = T;
        deliver(&mut walter, old);
    }
    assert!(walter.chain.served_at.contains_key("dora"), "the backlog's request was not served");
    assert_eq!(walter.chain.peer_claim_seq.get("dora"), Some(&(HIGH - 50)), "the backlog claimed a head");
    deliver(&mut walter, request(HIGH + 3, HIGH + 2, &known));
    assert_eq!(walter.chain.peer_claim_seq.get("dora"), Some(&(HIGH + 3)), "the advertised frame states the head");
    walter.cmd_net_peer_chain_seq("zed".to_string(), 9, None).expect("ack");
    assert!(!walter.delivery.chain_advertised.contains_key("zed"), "a non-seat's sheet was taken");
}

#[test]
fn a_zero_prev_after_reset_cannot_join_over_the_missing_start() {
    let mut st = resynced_bob();
    deliver(&mut st, chat("bob", 501, 500, "first"));
    deliver(&mut st, chat("bob", 2000, 501, "far"));
    deliver(&mut st, chat("bob", 500, 0, "restart"));
    let w = &st.delivery.accepted["bob"];
    assert_eq!(w.frontier, 0);
    assert!(!w.for_sheet().is_accepted(100));
    deliver(&mut st, chat("bob", 100, 0, "old"));
    assert_eq!(bodies(&st, "old"), 1);
    st.cmd_net_gap_listed(&"bob".into(), &"ada".into(), 0, 501, vec![100, 500, 501]);
    assert!(accepted(&st, "bob", 2000));
}

#[test]
fn a_restart_keeps_chain_evidence_separate_from_a_later_chat() {
    let (mut st, known) = walter_with_dora();
    deliver(&mut st, chat("dora", HIGH + 2000, HIGH + 1, "early"));
    let windows = serde_json::to_vec(&st.delivery.accepted).expect("save");
    st.delivery = Default::default();
    st.resume_windows(serde_json::from_slice(&windows).expect("restart"));
    assert_eq!(st.seen_high("dora"), HIGH + 2000);
    deliver(&mut st, request(HIGH + 1, HIGH, &known));
    assert!(st.chain.served_at.contains_key("dora"));
    let windows = st.delivery.accepted.clone();
    st.delivery = Default::default();
    st.resume_windows(windows);
    assert_eq!(st.chain_high("dora"), HIGH + 1);
}
