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
    assert!(st.inbound_held_has("bob", HIGH + 1), "held behind the reset window");
    assert!(silent(&st, "bob"), "the engine path stamped presence");
    // what `ingest_one` does for a decrypted frame: peer_seen, then deliver
    st.cmd_net_peer_seen("bob".to_string(), None).expect("seen");
    deliver(&mut st, chat("bob", HIGH + 2, HIGH + 1, "fresh"));
    assert!(st.inbound_held_has("bob", HIGH + 2));
    assert!(!silent(&st, "bob"), "a resynced sender whose frames decrypt reads silent");
    assert_eq!(bodies(&st, "fresh"), 0, "nothing applied while the history is owed");
    // the restore gate's frame stamp is reached only on accept
    assert!(
        st.recovery.frame_heard.get("bob").is_some_and(|t| *t < T + 600),
        "a held frame reached note_frame_heard"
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
    assert_eq!(bodies(&st, "fresh"), 0, "held");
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
            if !accepted(&st, "bob", s) && !st.inbound_held_has("bob", s) {
                deliver(&mut st, chat("bob", s, s - 1, "resent"));
            }
        }
    }
    assert_eq!(bodies(&st, "fresh"), 4, "the fresh frames applied");
    let empty_rounds = (RETAINED_FROM - 1) / molt_core::ACCEPT_WINDOW_BITS;
    assert!(rounds > empty_rounds, "rounds={rounds} empty_rounds={empty_rounds}");
    eprintln!("listing rounds until the fresh frames applied: {rounds}");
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
        body: WorkspaceEvent::ChainRequest { from_height: 1, known: known.to_vec() },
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
        assert!(walter.inbound_held_has("dora", base + 2), "{via}: the later frame is not held");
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

/// Field (2): no gate reads a frame's stamp. A backlog hours old, arriving
/// in seq order, is the newest seen at each step and takes live effects -
/// served, counted as the seat's head claim.
#[test]
fn an_hours_old_backlog_in_order_takes_live_effects() {
    let (mut walter, known) = walter_with_dora();
    walter.presence.clock_override = Some(T + 3 * 3_600);
    let mut old = request(HIGH + 1, HIGH, &known);
    old.ts = T;
    deliver(&mut walter, old);
    assert!(walter.chain.served_at.contains_key("dora"), "a three-hour-old request was not served");
    assert_eq!(walter.chain.peer_claim_seq.get("dora"), Some(&(HIGH + 1)), "not counted as the head claim");
}
