// SPDX-License-Identifier: GPL-3.0-or-later

//! The delivery beat: due ACK deadlines.

use super::test_support::*;

/// §4.3: the ACK flush takes only DUE deadlines (future ones stay armed),
/// and a (re)established leg arms an immediate ack only when there is a
/// window to report.
#[test]
fn the_ack_flush_takes_only_due_deadlines_and_link_up_arms_one() {
    let mut st = presence_fixture();
    let win = {
        let mut w = molt_core::AcceptedWindow::default();
        assert!(w.accept(3));
        w
    };
    st.delivery.accepted.insert("bob".to_string(), win);
    st.delivery.ack_due.insert("bob".to_string(), T);
    st.delivery.ack_due.insert("cid".to_string(), T + 100);
    st.flush_due_acks(T + 1);
    assert!(
        !st.delivery.ack_due.contains_key("bob"),
        "the due deadline is consumed (no mesh here: dropped - resends re-arm)"
    );
    assert!(st.delivery.ack_due.contains_key("cid"), "a future deadline stays armed");

    // link-up arms an immediate ack — but only with a window to report
    st.delivery.ack_due.clear();
    st.cmd_net_link_up("cid".to_string(), None).expect("ack");
    assert!(st.delivery.ack_due.is_empty(), "no window for cid - nothing to report");
    st.cmd_net_link_up("bob".to_string(), None).expect("ack");
    assert_eq!(st.delivery.ack_due.get("bob"), Some(&T), "bob's window arms a due-now ack");
}

// ---- G7 inbound gap: hold by need, close actively, never deafen --------

#[derive(Clone, Default)]
struct AskSink;
impl molt_net::EngineSink for AskSink {
    async fn deliver(&self, _from: &molt_core::MemberId, _env: molt_core::EventEnvelope) -> Result<(), molt_net::NetError> {
        Ok(())
    }
    async fn peer_seen(&self, _m: &molt_core::MemberId) {}
    async fn send_failed(&self, _m: &molt_core::MemberId, _r: &str) {}
}

/// Attach a group runtime on a dead relay (bound, then dropped - never a
/// service port): its tasks never deliver, only the control queue takes the
/// asks. Needs a tokio runtime.
pub(super) fn attach_dead_group(st: &mut crate::State, replaying: bool) {
    let dead = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
    let url = format!("ws://127.0.0.1:{}", dead.local_addr().expect("addr").port());
    drop(dead);
    attach_group(st, &url, replaying);
}

/// [`attach_dead_group`] with a group state of the test's own.
pub(super) fn attach_dead_group_of(
    st: &mut crate::State,
    mls: molt_net::MlsMember,
) -> std::sync::Arc<std::sync::Mutex<molt_net::MlsMember>> {
    attach_dead_group(st, false);
    let mls = std::sync::Arc::new(std::sync::Mutex::new(mls));
    if let Some(g) = st.group_net.as_mut() {
        g.mls = mls.clone();
    }
    mls
}

/// The same on a relay of the test's own.
pub(crate) fn attach_group(st: &mut crate::State, url: &str, replaying: bool) {
    let (health_tx, health_rx) = tokio::sync::watch::channel(molt_net::group_runtime::GroupHealth {
        subscribed: true,
        replaying,
        ..molt_net::group_runtime::GroupHealth::default()
    });
    let mls = std::sync::Arc::new(std::sync::Mutex::new({
        let mut m = molt_net::MlsMember::new(&molt_storage::SigningKey::from_bytes(&[9u8; 32]), "ada").expect("mls");
        m.create_group().expect("group");
        m
    }));
    let channel = molt_net::ritual_net::GroupChannel::new(molt_net::dial::Dialer::direct(), vec![url.to_string()], [7u8; 32]);
    let (wake, wake_rx) = tokio::sync::watch::channel(0u64);
    let handle = molt_net::group_runtime::spawn_group(
        channel.clone(),
        molt_net::supervisor::MlsChannel::from_shared(mls.clone()),
        molt_net::group_runtime::GroupNetConfig::fast("ada".to_string(), vec!["bob".to_string()]),
        molt_net::supervisor::MemLog::new(),
        molt_net::supervisor::MemStateStore::new(),
        AskSink,
        wake_rx,
        health_tx,
    );
    let trickle = molt_net::trickle::spawn_trickle(
        channel,
        molt_net::supervisor::MemStateStore::new(),
        handle.outbox_busy(),
        molt_net::trickle::TrickleConfig::new(3600, 1),
    );
    st.group_net = Some(crate::GroupNet {
        handle,
        mls,
        _wakeup: std::sync::Arc::new(wake),
        health: health_rx,
        trickle,
        lockout: crate::net::LockOut::default(),
        unreadable: crate::net::UnreadableEpisode::default(),
    });
}


fn chat_env(seq: u64, prev: u64, body: &str) -> molt_core::EventEnvelope {
    let n = usize::try_from(seq).expect("small");
    molt_core::EventEnvelope {
        seq,
        ts: T,
        by: "bob".to_string(),
        body: molt_core::WorkspaceEvent::Chat(molt_core::ChatMessage::text(id(n), "bob", body, T)),
        prev_seq: prev,
    }
}

fn request_env(seq: u64, prev: u64) -> molt_core::EventEnvelope {
    molt_core::EventEnvelope {
        seq,
        ts: T,
        by: "bob".to_string(),
        body: molt_core::WorkspaceEvent::chain_request(1, Vec::new()),
        prev_seq: prev,
    }
}

fn land(st: &mut crate::State, env: molt_core::EventEnvelope) {
    st.cmd_net_delivered("bob".to_string(), env, None).expect("a wire delivery never errors");
}

fn bodies(st: &crate::State) -> Vec<String> {
    st.chat.iter().map(|m| m.body.clone()).collect()
}

fn at(st: &mut crate::State, secs: u64) {
    st.presence.clock_override = Some(T + secs);
}

// A legacy toggle still needs the old wait and release rules.
fn toggle(seq: u64) -> molt_core::EventEnvelope {
    bob_env(seq, seq - 1, molt_core::WorkspaceEvent::ChatReacted {
        index: 0, id: Some(id(1)), by: "bob".into(), emoji: "👍".into(), op: None,
    })
}

#[test]
fn a_gap_distinguishes_applied_from_accepted() {
    let mut st = presence_fixture();
    land(&mut st, chat_env(1, 0, "base"));
    land(&mut st, request_env(5, 4));
    assert!(
        st.delivery.accepted["bob"].is_accepted(5),
        "an order-free frame is accepted behind a gap"
    );
    land(&mut st, chat_env(6, 5, "after"));
    assert_eq!(bodies(&st), ["base", "after"]);
    assert!(!accepted(&st, 6));
    land(&mut st, chat_env(4, 1, "before"));
    assert_eq!(bodies(&st), ["base", "after", "before"]);
    assert!(accepted(&st, 6));
}

/// The sender says the missing seq is not owed: the held stream is
/// released at once. One it re-published must land within the skew grace.
#[test]
fn a_gap_the_sender_disowns_releases_at_once() {
    let mut st = presence_fixture();
    land(&mut st, chat_env(1, 0, "base"));
    land(&mut st, toggle(3));
    assert!(st.chat[0].reactions.is_empty());
    st.cmd_net_gap_answered("bob".to_string(), "cid".to_string(), Vec::new(), vec![2]);
    assert!(st.chat[0].reactions.is_empty(), "an answer to another asker is not ours");
    st.cmd_net_gap_answered("bob".to_string(), "ada".to_string(), Vec::new(), vec![2]);
    assert!(st.chat[0].reactions.contains_key("👍"));
    assert!(st.inbound_held_view().iter().all(|h| h.held == 0), "nothing is held any more");

    land(&mut st, toggle(5));
    at(&mut st, 3);
    st.cmd_net_gap_answered("bob".to_string(), "ada".to_string(), vec![4], Vec::new());
    st.cmd_net_delivery_tick().expect("tick");
    assert!(st.chat[0].reactions.contains_key("👍"), "a resent seq gets its grace");
    at(&mut st, 3 + crate::net::GAP_PASS_GRACE_SECS);
    st.cmd_net_delivery_tick().expect("tick");
    assert!(st.chat[0].reactions.is_empty(), "resent yet absent: settled");
}

/// A peer that cannot answer (an older build): the hold ends after a short
/// bound, never after 900 s; the predecessor arriving later still lands
/// once, and a settled gap never holds new traffic again.
#[test]
fn an_unanswered_gap_falls_back_far_below_the_old_valve() {
    let mut st = presence_fixture();
    land(&mut st, chat_env(1, 0, "base"));
    land(&mut st, toggle(3));
    at(&mut st, 30);
    st.cmd_net_delivery_tick().expect("tick");
    assert!(st.chat[0].reactions.is_empty(), "inside the bound it stays held");
    let view = st.inbound_held_view();
    assert_eq!(
        (view.len(), view[0].missing_seq, view[0].held),
        (1, 2, 1),
        "the hold is visible"
    );
    at(&mut st, crate::net::GAP_FALLBACK_SECS + 1);
    st.cmd_net_delivery_tick().expect("tick");
    assert!(st.chat[0].reactions.contains_key("👍"), "released at the fallback bound");
    const { assert!(crate::net::GAP_FALLBACK_SECS * 10 < 900, "far below the old valve") };
    land(&mut st, chat_env(2, 1, "late"));
    assert_eq!(bodies(&st), ["base", "late"], "the late one lands once");
    land(&mut st, chat_env(2, 1, "late"));
    land(&mut st, chat_env(4, 3, "next"));
    assert_eq!(bodies(&st), ["base", "late", "next"], "no new hold");
}

/// An older sender's resend round passing over the gap without the gap
/// proves it unfillable: released a few seconds later, not at the bound.
#[test]
fn a_resend_round_passing_the_gap_settles_it() {
    let mut st = presence_fixture();
    land(&mut st, chat_env(1, 0, "base"));
    land(&mut st, request_env(3, 2));
    land(&mut st, chat_env(4, 3, "held"));
    assert_eq!(bodies(&st), ["base", "held"]);
    assert!(!accepted(&st, 4));
    at(&mut st, 20);
    land(&mut st, request_env(3, 2)); // the round resends 3, not 2
    at(&mut st, 20 + crate::net::GAP_PASS_GRACE_SECS);
    st.cmd_net_delivery_tick().expect("tick");
    assert!(accepted(&st, 4));
    assert_eq!(bodies(&st), ["base", "held"]);
}

/// Envelope `seq` of the G1 replay: every third one chat, the rest
/// order-free; the newest (`top`) order-free.
fn replay_env(seq: u64) -> molt_core::EventEnvelope {
    if seq % 3 == 1 {
        let body = if seq == 1 { "base".into() } else { format!("m{seq}") };
        let mut env = chat_env(seq, seq - 1, &body);
        if let molt_core::WorkspaceEvent::Chat(m) = &mut env.body {
            m.ts = T - 50_000 + seq;
        }
        env
    } else {
        request_env(seq, seq - 1)
    }
}

pub(super) fn assert_public_replay(st: &mut crate::State, expected: Vec<(molt_core::MessageId, String)>) {
    // Shift the simulated clock into retention without changing stamp order.
    let now = crate::now_secs();
    for m in &mut st.chat {
        m.ts = now - (T - m.ts);
    }
    let snap = st.snapshot(molt_core::Surface::Chat, None, None);
    let rows: Vec<molt_core::ChatMessage> = snap.applied.into_iter()
        .map(|v| serde_json::from_value(v).expect("chat row")).collect();
    assert!(rows.windows(2).all(|pair| pair[0].ts <= pair[1].ts), "public stamp order");
    let got: Vec<_> = rows.into_iter().map(|m| (m.id, m.body)).collect();
    assert_eq!(got, expected, "every chat exactly once in stamp order");
}

fn assert_replay(st: &mut crate::State, top: u64) {
    let want = (1..=top).filter(|s| s % 3 == 1)
        .map(|s| (id(usize::try_from(s).expect("small")), if s == 1 { "base".into() } else { format!("m{s}") }))
        .collect();
    assert_public_replay(st, want);
}

fn accepted(st: &crate::State, seq: u64) -> bool {
    st.delivery.accepted["bob"].is_accepted(seq)
}

/// G1: a newest-first replay over far more than the accept window, with an
/// order-free head. Nothing may be accepted beyond the window above the
/// last gap-free point, so no older seq ever ages out unseen: everything
/// lands exactly once with no resend at all.
#[test]
fn a_newest_first_replay_past_the_window_loses_nothing() {
    let mut st = presence_fixture();
    land(&mut st, replay_env(1));
    let top = 3000;
    for seq in (2..=top).rev() {
        land(&mut st, replay_env(seq));
        let high = st.delivery.accepted["bob"].high;
        assert!(seq == 2 || high <= 1 + molt_core::ACCEPT_WINDOW_BITS, "seq {seq}: high {high}");
    }
    assert_replay(&mut st, top);
    assert!((1..=top).all(|s| accepted(&st, s)), "every seq accepted");
    assert!(st.inbound_held_view().is_empty());
}

/// G1 with a real hole and a sender that never answers a gap want (an
/// older build): the window keeps reporting the hole unseen - so the
/// sender's ack floor stays below it and its resend rounds reach back to
/// it - and nothing above the window over the hole is accepted. Its next
/// round passing over the hole proves it unfillable; then everything held
/// joins the window.
#[test]
fn an_older_senders_hole_is_never_acked_and_closes_on_its_round() {
    let mut st = presence_fixture();
    land(&mut st, replay_env(1));
    let top = 3000;
    for seq in (2..=top).rev().filter(|s| *s != 5) {
        land(&mut st, replay_env(seq));
    }
    let w = st.delivery.accepted["bob"].clone();
    assert!(!w.is_accepted(5), "the hole reads unseen: the sender's floor stops below it");
    assert!(w.is_accepted(4));
    assert!(w.high <= 4 + molt_core::ACCEPT_WINDOW_BITS, "nothing far above the hole: high {}", w.high);
    assert!(!accepted(&st, top), "the head waits, unaccepted");
    // the sender's round re-offers from its floor, which the hole pinned
    at(&mut st, 30);
    for seq in 6..=20 {
        land(&mut st, replay_env(seq));
    }
    at(&mut st, 30 + crate::net::GAP_PASS_GRACE_SECS);
    st.cmd_net_delivery_tick().expect("tick");
    assert_replay(&mut st, top);
    assert!((6..=top).all(|s| accepted(&st, s)));
}

/// G1 with a sender that answers: the hole is listed, asked for and resent;
/// the frontier then walks up page by page.
#[test]
fn a_listed_hole_is_resent_and_the_frontier_walks_up() {
    let mut st = presence_fixture();
    land(&mut st, replay_env(1));
    let top = 3000;
    for seq in (2..=top).rev().filter(|s| *s != 5) {
        land(&mut st, replay_env(seq));
    }
    let own: Vec<u64> = (2..=1 + molt_core::ACCEPT_WINDOW_BITS).collect();
    st.cmd_net_gap_listed(&"bob".to_string(), &"ada".to_string(), 1, 1 + molt_core::ACCEPT_WINDOW_BITS, own);
    assert!(!accepted(&st, top));
    land(&mut st, replay_env(5)); // the targeted resend
    assert_replay(&mut st, top);
    assert!((1..=top).all(|s| accepted(&st, s)));
}

/// The byte bound: what it sheds stays owed (never accepted), is listed
/// and resent, and lands exactly once.
#[test]
fn a_shed_envelope_stays_owed_and_is_recovered() {
    let mut st = presence_fixture();
    st.delivery.hold_bytes_cap = Some(20_000);
    land(&mut st, replay_env(1));
    let top = 1600;
    for seq in (3..=top).rev() {
        land(&mut st, replay_env(seq));
    }
    let shed: Vec<u64> = (3..=top).filter(|s| !super::delivery::early::here(&st.delivery.accepted["bob"], *s) && !st.inbound_held_has("bob", *s)).collect();
    assert!(!shed.is_empty(), "the bound shed something");
    assert!(shed.iter().all(|s| !accepted(&st, *s)), "shed is never accepted");
    land(&mut st, replay_env(2));
    for seq in shed {
        land(&mut st, replay_env(seq)); // the sender's resend
    }
    assert_replay(&mut st, top);
    assert!((1..=top).all(|s| accepted(&st, s)));
}

/// A restart in the middle of the catch-up: the held envelopes are gone
/// (their frames are spent), the frontier comes back with the window, the
/// listing names what is still owed, and the resends close it.
#[test]
fn a_restart_mid_catch_up_loses_nothing_owed() {
    let mut st = presence_fixture();
    land(&mut st, replay_env(1));
    let top = 2000;
    for seq in (1500..=top).rev() {
        land(&mut st, replay_env(seq));
    }
    for seq in (2..=10).rev() {
        land(&mut st, replay_env(seq));
    }
    let saved = st.delivery.accepted.clone();
    st.delivery = Default::default();
    st.resume_windows(saved);
    let owed: Vec<u64> = (2..=top).filter(|s| !st.delivery.accepted["bob"].is_accepted(*s)).collect();
    assert!(owed.contains(&top), "the spent head stays owed");
    let f = st.delivery.accepted["bob"].frontier;
    assert!(f >= 10, "the frontier came back: {f}");
    // the sender's listings and resends, bottom up
    for seq in owed {
        land(&mut st, replay_env(seq));
    }
    assert!((1..=top).all(|s| accepted(&st, s)));
    assert_replay(&mut st, top);
}

/// A sender that answers gap wants re-publishes for other askers too: its
/// duplicates say nothing about our gap.
#[test]
fn an_answering_senders_duplicates_are_no_evidence() {
    let mut st = presence_fixture();
    land(&mut st, chat_env(1, 0, "base"));
    land(&mut st, request_env(3, 2));
    land(&mut st, chat_env(4, 3, "held"));
    st.cmd_net_gap_answered("bob".to_string(), "ada".to_string(), Vec::new(), Vec::new());
    land(&mut st, request_env(3, 2)); // a resend for another asker
    at(&mut st, 20);
    st.cmd_net_delivery_tick().expect("tick");
    assert_eq!(bodies(&st), ["base", "held"]);
    assert!(!accepted(&st, 4), "still waiting for the asked seq");
}

/// Gap 30: a sender that answered once, then leaves our listing asks
/// unanswered, is again judged by its rounds (§10(c)) - a tail held at the
/// cap behind a predecessor no round re-offers heals on the next round. The
/// flag ages at exactly the third unanswered listing ask.
#[tokio::test]
async fn a_sender_whose_hold_has_answered_still_self_heals_a_cap_held_tail() {
    let mut st = presence_fixture();
    land(&mut st, chat_env(1, 0, "base"));
    land(&mut st, chat_env(2, 1, "second"));
    st.cmd_net_gap_answered("bob".to_string(), "ada".to_string(), Vec::new(), Vec::new());
    attach_dead_group(&mut st, false);
    at(&mut st, 100);
    let tail = 2 + molt_core::ACCEPT_WINDOW_BITS + 500;
    land(&mut st, request_env(tail, tail - 1)); // its prev was acked before a restart
    assert!(st.inbound_held_has("bob", tail), "held at the cap");
    for secs in [102, 112] {
        at(&mut st, secs);
        st.cmd_net_delivery_tick().expect("tick");
    }
    land(&mut st, request_env(tail, tail - 1));
    at(&mut st, 112 + crate::net::GAP_PASS_GRACE_SECS + 1);
    st.cmd_net_delivery_tick().expect("tick");
    assert!(!accepted(&st, tail), "two unanswered listing asks are no evidence yet");
    at(&mut st, 122);
    st.cmd_net_delivery_tick().expect("tick");
    land(&mut st, request_env(tail, tail - 1)); // the round re-offers the tail
    at(&mut st, 122 + crate::net::GAP_PASS_GRACE_SECS);
    st.cmd_net_delivery_tick().expect("tick");
    assert!(accepted(&st, tail), "the round healed the tail: frontier {}", st.delivery.accepted["bob"].frontier);
}

/// The sender's refusal window bounds the aging: three unanswered listing
/// asks within 60 s of its last answer prove nothing yet.
#[tokio::test]
async fn an_answer_does_not_age_inside_the_senders_refusal_window() {
    let mut st = presence_fixture();
    land(&mut st, chat_env(1, 0, "base"));
    land(&mut st, chat_env(2, 1, "second"));
    let tail = 2 + molt_core::ACCEPT_WINDOW_BITS + 500;
    land(&mut st, request_env(tail, tail - 1));
    st.cmd_net_gap_answered("bob".to_string(), "ada".to_string(), Vec::new(), Vec::new());
    attach_dead_group(&mut st, false);
    for secs in [2, 12, 22] {
        at(&mut st, secs);
        st.cmd_net_delivery_tick().expect("tick");
    }
    land(&mut st, request_env(tail, tail - 1));
    at(&mut st, 22 + crate::net::GAP_PASS_GRACE_SECS + 1);
    st.cmd_net_delivery_tick().expect("tick");
    assert!(!accepted(&st, tail), "inside the refusal window");
    for secs in [32, 42, 52, 62] {
        at(&mut st, secs);
        st.cmd_net_delivery_tick().expect("tick");
    }
    land(&mut st, request_env(tail, tail - 1));
    at(&mut st, 62 + crate::net::GAP_PASS_GRACE_SECS);
    st.cmd_net_delivery_tick().expect("tick");
    assert!(accepted(&st, tail), "past it the round heals");
}

/// Named asks never age the flag: a seq the sender re-published to us is
/// refused to us for 60 s and the sender then answers nothing. A repeat
/// meanwhile (a resend for another asker) must not give the listed seq up;
/// the late original closes the gap in order.
#[tokio::test]
async fn a_refused_named_ask_does_not_age_the_flag() {
    let mut st = presence_fixture();
    land(&mut st, chat_env(1, 0, "base"));
    land(&mut st, request_env(3, 2));
    land(&mut st, chat_env(4, 3, "held"));
    st.cmd_net_gap_listed(&"bob".to_string(), &"ada".to_string(), 1, 4, vec![2, 3, 4]);
    attach_dead_group(&mut st, false);
    for secs in [1, 3] {
        at(&mut st, secs);
        st.cmd_net_delivery_tick().expect("tick");
    }
    st.cmd_net_gap_answered("bob".to_string(), "ada".to_string(), vec![2], Vec::new()); // the resend is lost
    for secs in [8, 13, 23, 33] {
        at(&mut st, secs);
        st.cmd_net_delivery_tick().expect("tick");
    }
    land(&mut st, request_env(3, 2)); // a resend for another asker
    at(&mut st, 33 + crate::net::GAP_PASS_GRACE_SECS + 1);
    st.cmd_net_delivery_tick().expect("tick");
    assert_eq!(st.delivery.accepted["bob"].frontier, 1, "2 stays owed");
    land(&mut st, chat_env(2, 1, "late"));
    assert_eq!(st.delivery.accepted["bob"].frontier, 4);
    assert_eq!(bodies(&st), ["base", "held", "late"], "arrival order");
}

/// The count is per hold episode: two unanswered listing asks in a gap that
/// then fills by itself leave nothing for the next episode's first ask.
#[tokio::test]
async fn unanswered_asks_do_not_carry_into_the_next_episode() {
    let mut st = presence_fixture();
    land(&mut st, chat_env(1, 0, "base"));
    land(&mut st, chat_env(2, 1, "two"));
    st.cmd_net_gap_answered("bob".to_string(), "ada".to_string(), Vec::new(), Vec::new());
    attach_dead_group(&mut st, false);
    at(&mut st, 100);
    land(&mut st, chat_env(4, 3, "four"));
    for secs in [102, 112] {
        at(&mut st, secs);
        st.cmd_net_delivery_tick().expect("tick");
    }
    land(&mut st, chat_env(3, 2, "three"));
    at(&mut st, 116);
    st.cmd_net_delivery_tick().expect("tick");
    at(&mut st, 200);
    land(&mut st, chat_env(6, 5, "six"));
    at(&mut st, 202);
    st.cmd_net_delivery_tick().expect("tick");
    land(&mut st, chat_env(6, 5, "six")); // a resend for another asker
    at(&mut st, 202 + crate::net::GAP_PASS_GRACE_SECS + 1);
    st.cmd_net_delivery_tick().expect("tick");
    assert_eq!(st.delivery.accepted["bob"].frontier, 4, "5 stays owed");
}

/// The safety the flag keeps: while the sender answers our asks - even
/// only every second one - it is filling the gap, and a repeat (a resend
/// for another asker) never moves the frontier over the owed seq.
#[tokio::test]
async fn an_answering_sender_in_progress_never_lets_a_repeat_jump_the_frontier() {
    let mut st = presence_fixture();
    land(&mut st, chat_env(1, 0, "base"));
    land(&mut st, request_env(3, 2));
    land(&mut st, chat_env(4, 3, "held"));
    st.cmd_net_gap_answered("bob".to_string(), "ada".to_string(), Vec::new(), Vec::new());
    attach_dead_group(&mut st, false);
    for secs in [2, 12, 22] {
        at(&mut st, secs);
        st.cmd_net_delivery_tick().expect("tick");
        if secs == 12 {
            st.cmd_net_gap_answered("bob".to_string(), "ada".to_string(), Vec::new(), Vec::new());
        }
    }
    land(&mut st, request_env(3, 2)); // a resend for another asker
    at(&mut st, 22 + crate::net::GAP_PASS_GRACE_SECS);
    st.cmd_net_delivery_tick().expect("tick");
    assert_eq!(st.delivery.accepted["bob"].frontier, 1, "2 stays owed");
    assert!(!accepted(&st, 2));
    land(&mut st, chat_env(2, 1, "late"));
    assert_eq!(st.delivery.accepted["bob"].frontier, 4, "the real 2 closes it");
}

/// More than the hold's cap behind one gap: nothing is shed - the overflow
/// is delivered (out of order) instead of being dropped onto a resend that
/// may never come.
#[test]
fn a_flood_behind_a_gap_loses_nothing() {
    let mut st = presence_fixture();
    land(&mut st, chat_env(1, 0, "base"));
    for seq in 3..=702 {
        land(&mut st, chat_env(seq, seq - 1, &format!("m{seq}")));
    }
    land(&mut st, chat_env(2, 1, "m2"));
    assert_eq!(st.chat.len(), 702, "every message landed exactly once");
    for seq in 2..=702 {
        assert!(st.delivery.accepted["bob"].is_accepted(seq), "seq {seq} accepted");
    }
}

/// G5: a want is answered only for this node's own stream and only from a
/// roster member.
#[test]
fn a_gap_want_is_ours_only_from_the_roster_for_our_stream() {
    let st = presence_fixture();
    let s = |x: &str| x.to_string();
    assert!(st.gap_want_is_ours(&s("bob"), &s("ada")));
    assert!(!st.gap_want_is_ours(&s("mallory"), &s("ada")), "not on the roster");
    assert!(!st.gap_want_is_ours(&s("bob"), &s("cid")), "a third member's stream");
    assert!(!st.gap_want_is_ours(&s("ada"), &s("ada")), "our own want echoed");
}

/// G1 evidence: a seq accepted in an earlier session arriving again (a
/// stored frame re-read after a restart from a ratchet persisted late) is
/// no resend round - the frontier stays below the hole.
#[test]
fn a_frame_re_read_after_a_restart_is_no_round() {
    let mut st = presence_fixture();
    land(&mut st, chat_env(1, 0, "base"));
    for seq in 2..=4 {
        land(&mut st, request_env(seq, seq - 1));
    }
    land(&mut st, request_env(6, 5));
    let saved = st.delivery.accepted.clone();
    assert_eq!(saved["bob"].frontier, 4);
    let mut st = presence_fixture();
    st.delivery.accepted = saved;
    land(&mut st, request_env(6, 5)); // re-read after the restart, not re-sent
    at(&mut st, 60);
    st.cmd_net_delivery_tick().expect("tick");
    assert!(!accepted(&st, 5));
    assert_eq!(st.delivery.accepted["bob"].frontier, 4, "the frontier stays below the hole");
    land(&mut st, request_env(5, 4));
    assert_eq!(st.delivery.accepted["bob"].frontier, 6, "the real 5 closes it");
}

/// G1 evidence: a round seen only from its middle (cut short) proves
/// nothing above its lowest re-offer - only the hole below it is given up.
#[test]
fn a_cut_round_passes_only_what_lies_below_it() {
    let mut st = presence_fixture();
    land(&mut st, chat_env(1, 0, "base"));
    land(&mut st, request_env(3, 2));
    land(&mut st, request_env(4, 3));
    land(&mut st, request_env(6, 5));
    at(&mut st, 10);
    land(&mut st, request_env(4, 3)); // the round re-offers 4, then stops
    at(&mut st, 10 + crate::net::GAP_PASS_GRACE_SECS);
    st.cmd_net_delivery_tick().expect("tick");
    assert_eq!(st.delivery.accepted["bob"].frontier, 4, "2 given up, 5 still owed");
    assert!(!accepted(&st, 5));
    land(&mut st, request_env(5, 4));
    assert_eq!(st.delivery.accepted["bob"].frontier, 6);
}

/// B7 behind an inbound gap: an intent is a stance (an `Approved` without
/// a signature) and waits like one; the five lock frames carry their
/// ballot and are idempotent in any order, so none of them waits.
#[test]
fn intents_wait_behind_a_gap_and_lock_frames_never_do() {
    use molt_core::{ProposalId, WorkspaceEvent};
    use super::delivery::order_sensitive;
    let intent = WorkspaceEvent::Approved { id: ProposalId(1), by: "a".into(), height: 1, sig: String::new() };
    assert!(order_sensitive(&intent));
    let base = "ab".to_string();
    let lock = [
        WorkspaceEvent::LockPrepare { height: 1, base: base.clone(), round: 1 },
        WorkspaceEvent::LockPromise { height: 1, base: base.clone(), round: 1, leader: "a".into(), accepted: None },
        WorkspaceEvent::LockAccept {
            height: 1,
            base: base.clone(),
            round: 1,
            digest: "d".into(),
            need: 2,
            id: ProposalId(1),
            change: None,
            forced: false,
            evidence: Vec::new(),
        },
        WorkspaceEvent::LockAccepted {
            height: 1,
            base: base.clone(),
            round: 1,
            leader: "a".into(),
            digest: "d".into(),
            sig: "s".into(),
        },
        WorkspaceEvent::LockNack { height: 1, base, round: 1, leader: "a".into(), promised: None, head: 0 },
    ];
    assert!(lock.iter().all(|f| !order_sensitive(f)));
}

fn bob_env(seq: u64, prev: u64, body: molt_core::WorkspaceEvent) -> molt_core::EventEnvelope {
    molt_core::EventEnvelope { seq, ts: T, by: "bob".to_string(), body, prev_seq: prev }
}

/// B7 behind a real gap (the frontier, 2026-11-22): a lock frame behind a
/// missing seq is accepted at once; an intent (an unsigned `Approved`)
/// waits like any stance until the hole closes. Far ahead of the frontier
/// (more than the accept window) a lock frame is buffered like every
/// envelope and applied bottom-up - stale by then and ignored, never
/// reordered into a decision.
#[test]
fn behind_a_gap_a_lock_frame_passes_and_an_intent_waits() {
    use molt_core::{ProposalId, WorkspaceEvent};
    let mut st = presence_fixture();
    land(&mut st, chat_env(1, 0, "base"));
    land(&mut st, bob_env(3, 2, WorkspaceEvent::LockPrepare { height: 1, base: "ab".into(), round: 1 }));
    assert!(accepted(&st, 3), "a lock frame does not wait for seq 2");
    let intent = WorkspaceEvent::Approved { id: ProposalId(1), by: "bob".into(), height: 1, sig: String::new() };
    land(&mut st, bob_env(4, 3, intent));
    assert!(!accepted(&st, 4), "the intent waits behind the hole");
    land(&mut st, chat_env(2, 1, "the hole"));
    assert!(accepted(&st, 4), "the hole closed, the intent applied");
    let far = 3 + 2000;
    land(&mut st, bob_env(far, far - 1, WorkspaceEvent::LockPrepare { height: 9, base: "ab".into(), round: 1 }));
    assert!(!accepted(&st, far), "far ahead of the frontier even a lock frame is buffered");
}

/// D-F3: a lock frame is unowed, so it shares its `prev_seq` with the
/// next owed envelope. Arriving after that envelope above a gap, it must
/// not take the envelope's link: the frontier reaches the owed envelope
/// once the hole closes.
#[test]
fn an_unowed_lock_frame_never_takes_an_owed_link() {
    use molt_core::WorkspaceEvent;
    let mut st = presence_fixture();
    land(&mut st, chat_env(1, 0, "base"));
    // seq 2 is missing; the owed seq 4 and the unowed seq 3 both name it
    land(&mut st, bob_env(4, 2, WorkspaceEvent::Withdrawn { id: molt_core::ProposalId(7), by: "bob".into() }));
    assert!(accepted(&st, 4), "an owed, order-free envelope is accepted above the gap");
    land(&mut st, bob_env(3, 2, WorkspaceEvent::LockPrepare { height: 1, base: "ab".into(), round: 1 }));
    land(&mut st, chat_env(2, 1, "the hole"));
    let frontier = st.delivery.accepted["bob"].frontier;
    assert!(frontier >= 4, "the frontier passes the owed envelope: {frontier}");
}

/// The spent resend budget has its own field: it names the owed seats in
/// the health and the status, keeps its start when the seats change,
/// leaves a real publish failure alone, clears on an empty report and
/// never counts toward the locked-out verdict.
#[test]
fn a_held_resend_is_its_own_note_and_never_a_lockout() {
    let mut st = presence_fixture();
    at(&mut st, 0);
    let healthy = molt_net::group_runtime::GroupHealth { subscribed: true, ..Default::default() };
    st.delivery.send_stuck.insert("ada".to_string(), "no relay accepted the frame".to_string());
    st.cmd_net_resend_held(vec!["bob".to_string()], None).expect("ack");
    st.apply_group_health(healthy.clone());
    match &st.session.net_health {
        molt_core::NetHealth::Degraded { reason } => {
            assert!(reason.contains("resend budget spent, owed: bob"), "{reason}");
            assert!(reason.contains("no relay accepted"), "the publish failure stays: {reason}");
        }
        other => panic!("{other:?}"),
    }
    let status = st.status();
    assert_eq!((status.resend_held, status.resend_held_since), (vec!["bob".to_string()], T));
    at(&mut st, 50);
    st.cmd_net_resend_held(vec!["bob".to_string(), "cid".to_string()], None).expect("ack");
    assert_eq!(st.delivery.resend_held, Some((vec!["bob".to_string(), "cid".to_string()], T)), "the start stays");
    st.delivery.send_stuck.clear();
    st.apply_group_health(molt_net::group_runtime::GroupHealth { live_opaque: 9, ..healthy.clone() });
    assert!(!st.delivery.locked_out_noted, "a spent budget is no lockout");
    st.cmd_net_resend_held(Vec::new(), None).expect("ack");
    st.apply_group_health(healthy);
    assert_eq!(st.session.net_health, molt_core::NetHealth::Ok);
    assert!(st.status().resend_held.is_empty());
}

/// Gap 22: frames a restored device dates before its join keep the health
/// ok and show in the status as their own count.
#[test]
fn frames_before_this_device_keep_health_ok_and_show_in_status() {
    let mut st = presence_fixture();
    let healthy = molt_net::group_runtime::GroupHealth { subscribed: true, ..Default::default() };
    st.apply_group_health(molt_net::group_runtime::GroupHealth { opaque_frames: 9, before_join: 9, ..healthy.clone() });
    assert_eq!(st.session.net_health, molt_core::NetHealth::Ok);
    assert_eq!(st.status().before_this_device, 9);
    st.apply_group_health(molt_net::group_runtime::GroupHealth { opaque_frames: 10, live_opaque: 1, before_join: 9, ..healthy });
    assert!(matches!(&st.session.net_health, molt_core::NetHealth::Degraded { reason } if reason == "1 new messages unreadable"));
}

/// A listing wider than the asked range is refused, and a stale page
/// never replaces the newer one already held.
#[test]
fn a_lying_or_stale_listing_changes_nothing() {
    let mut st = presence_fixture();
    land(&mut st, chat_env(1, 0, "base"));
    land(&mut st, replay_env(3));
    let (bob, ada) = ("bob".to_string(), "ada".to_string());
    st.cmd_net_gap_listed(&bob, &ada, 1, 2 + molt_core::ACCEPT_WINDOW_BITS, vec![2, 3]);
    assert_eq!(st.listing_through_for_test("bob"), None, "a range wider than a window is refused");
    st.cmd_net_gap_listed(&bob, &ada, 1, 400, vec![2, 3, 400]);
    st.cmd_net_gap_listed(&bob, &ada, 1, 200, vec![2, 3]);
    assert_eq!(st.listing_through_for_test("bob"), Some(400), "the stale page did not replace the newer one");
}

/// With the probe off (v0.1.3), a listed hole settles at the 60 s order
/// bound exactly as in v0.1.2; with it on, a listed hole holds - but a
/// parked (declined) one never holds its sender's stream.
#[test]
fn the_switch_off_keeps_v0_1_2_gap_timing_and_a_parked_seq_never_holds() {
    let listed_hole = |force: bool, park: bool| {
        let mut st = presence_fixture();
        st.drop_seam.force_probe.store(force, std::sync::atomic::Ordering::SeqCst);
        land(&mut st, chat_env(1, 0, "base"));
        land(&mut st, toggle(3));
        let (bob, ada) = ("bob".to_string(), "ada".to_string());
        st.cmd_net_gap_listed(&bob, &ada, 1, 3, vec![2, 3]);
        if park {
            st.park_for_test("bob", 2);
        }
        at(&mut st, crate::net::GAP_FALLBACK_SECS - 1);
        st.cmd_net_delivery_tick().expect("tick");
        assert!(st.chat[0].reactions.is_empty(), "held before the bound");
        at(&mut st, crate::net::GAP_FALLBACK_SECS);
        st.cmd_net_delivery_tick().expect("tick");
        st.chat[0].reactions.contains_key("👍")
    };
    assert!(listed_hole(false, false), "off: settled at the bound");
    assert!(!listed_hole(true, false), "on: a listed hole holds");
    assert!(listed_hole(true, true), "a parked seq does not hold");
}

/// A hole settled at the order bound before a listing named it (a live
/// frame above the first page) is owed again once a page lists it: with
/// the probe on it is asked for, else the probe stays behind forever on a
/// seq nobody asks. Off, v0.1.2 timing: the settled hole stays settled.
#[test]
fn a_hole_settled_before_its_page_is_owed_again_when_listed() {
    let owed_after_listing = |force: bool| {
        let mut st = presence_fixture();
        st.drop_seam.force_probe.store(force, std::sync::atomic::Ordering::SeqCst);
        land(&mut st, chat_env(1, 0, "base"));
        land(&mut st, chat_env(3, 2, "live"));
        at(&mut st, crate::net::GAP_FALLBACK_SECS);
        st.cmd_net_delivery_tick().expect("tick");
        assert_eq!(bodies(&st), ["base", "live"], "unlisted, the hole settles at the bound");
        let (bob, ada) = ("bob".to_string(), "ada".to_string());
        st.cmd_net_gap_listed(&bob, &ada, 1, 3, vec![2, 3]);
        st.inbound_held_view().iter().map(|h| h.missing).sum::<u32>()
    };
    assert_eq!(owed_after_listing(true), 1, "on: the listed hole is owed and asked again");
    assert_eq!(owed_after_listing(false), 0, "off: v0.1.2 keeps it settled");
}

/// H1, the asker's side against an older sender: a `gone` for a seq
/// outside `(frontier, cap]` is no answer - the seq stays owed.
#[test]
fn a_gone_outside_the_asked_window_is_ignored() {
    let mut st = presence_fixture();
    land(&mut st, chat_env(1, 0, "base"));
    land(&mut st, chat_env(3, 2, "held"));
    let far = 2 + molt_core::ACCEPT_WINDOW_BITS + 500;
    land(&mut st, chat_env(far + 1, far, "far"));
    let missing = |st: &crate::State| st.inbound_held_view().iter().map(|h| h.missing).sum::<u32>();
    assert_eq!(missing(&st), 2, "2 and the far prev");
    st.cmd_net_gap_answered("bob".to_string(), "ada".to_string(), Vec::new(), vec![2, far]);
    assert_eq!(bodies(&st), ["base", "held", "far"]);
    assert!(!accepted(&st, far + 1));
    assert_eq!(missing(&st), 1, "the far one stays owed");
}

/// The 2026-11-27 flood deadlock (gap 25): ~1,700 entries of the sender's
/// log sit between two envelopes owed to this seat - entries that never
/// cross the wire (re-recorded peer traffic). The next owed one arrives
/// ~1,700 positions above the accept cap, but its `prev_seq` IS an accepted
/// seq. The prev chain proves nothing owed hides between prev and seq, so
/// the envelope is accepted, the frontier moves to it, nothing between is
/// marked missing, the ack sheet's high rises and the sender's acknowledged
/// floor follows - no re-offer round (the keystone over the loopback hub
/// pins that last part end to end).
#[test]
fn an_envelope_chained_to_an_accepted_prev_passes_the_cap() {
    let mut st = presence_fixture();
    land(&mut st, chat_env(1, 0, "base"));
    land(&mut st, chat_env(2, 1, "second"));
    let far = 2 + 1700;
    land(&mut st, chat_env(far, 2, "after the flood"));
    let w = st.delivery.accepted["bob"].clone();
    assert!(w.is_accepted(far), "accepted although above frontier + window");
    assert_eq!(w.high, far, "the ack sheet's high rises");
    assert_eq!(w.frontier, far, "the frontier moved to it");
    assert!(st.inbound_held_view().is_empty(), "nothing held, nothing missing");
    // the sheet's high is what the sender's floor reads (§4.4): that it
    // follows past the flood's unowed span is the keystone's assertion
    // (`an_envelope_chained_to_an_accepted_prev_crosses_a_log_flood_
    // without_a_re_offer`)
}

/// The protection stays pinned: without an accepted prev (`prev_seq == 0`,
/// or a prev the window never took) an envelope above the cap is held as
/// before, and a duplicate or already-held one is refused without a second
/// delivery. Everything else about the hold is untouched - the byte shed
/// (`a_shed_envelope_stays_owed_and_is_recovered`) and the session ring
/// (`SESSION_MAX`) among it.
#[test]
fn a_far_envelope_without_an_accepted_prev_stays_held() {
    let mut st = presence_fixture();
    land(&mut st, chat_env(1, 0, "base"));
    land(&mut st, chat_env(2, 1, "second"));
    let far = 2 + molt_core::ACCEPT_WINDOW_BITS + 500;
    land(&mut st, chat_env(far, 0, "no chain"));
    assert!(!accepted(&st, far), "prev_seq 0 is never proof");
    assert!(st.inbound_held_has("bob", far));
    land(&mut st, request_env(far + 1, 500));
    assert!(!accepted(&st, far + 1), "an unaccepted prev is no proof");
    assert!(st.inbound_held_has("bob", far + 1));
    land(&mut st, chat_env(far, 0, "no chain"));
    assert_eq!(bodies(&st), ["base", "second"], "the duplicate is refused again");
}

/// Visibility (the 2026-11-27 deadlock ran silent for 4 hours behind one
/// INFO line): a hold stuck for minutes repeats a WARN at a bounded rate -
/// first at 120 s, then every 600 s - naming held, frontier and how long.
#[test]
fn a_long_hold_warns_again_at_a_bounded_rate() {
    #[derive(Clone, Default)]
    struct Captured(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);
    impl std::io::Write for Captured {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            if let Ok(mut b) = self.0.lock() {
                b.extend_from_slice(buf);
            }
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let captured = Captured::default();
    let sink = captured.clone();
    let subscriber = tracing_subscriber::fmt().with_ansi(false).with_writer(move || sink.clone()).finish();
    crate::tests::with_log(subscriber, || {
        let mut st = presence_fixture();
        land(&mut st, chat_env(1, 0, "base"));
        land(&mut st, chat_env(2, 1, "second"));
        land(&mut st, request_env(2000, 1999));
        for secs in [119, 120, 121, 719, 720] {
            at(&mut st, secs);
            st.cmd_net_delivery_tick().expect("tick");
        }
    });
    let logs = String::from_utf8(captured.0.lock().expect("lock").clone()).expect("utf8");
    let warns: Vec<&str> = logs.lines().filter(|l| l.contains("inbound_held_stuck")).collect();
    assert_eq!(warns.len(), 2, "{logs}");
    assert!(
        warns[0].contains("held=1") && warns[0].contains("frontier=2") && warns[0].contains("since_s=120"),
        "{}",
        warns[0]
    );
    assert!(warns[1].contains("since_s=720"), "{}", warns[1]);
}

/// A runtime rebuild drops a spent-budget note: the new outbox reports
/// afresh.
#[test]
fn a_rebuild_drops_the_held_resend_note() {
    let mut st = presence_fixture();
    st.cmd_net_resend_held(vec!["bob".to_string()], None).expect("ack");
    assert!(st.delivery.resend_held.is_some());
    st.rebuild_group_net_for_test();
    assert!(st.delivery.resend_held.is_none());
}

/// A rebuilt runtime carries a fresh group whose move count restarts: the
/// old persist mark must not make it look already persisted.
#[test]
fn a_runtime_rebuild_forgets_the_persist_mark() {
    let mut st = presence_fixture();
    st.delivery.mls_persisted_moves = Some(0);
    let mls = std::sync::Arc::new(std::sync::Mutex::new(
        molt_net::MlsMember::new(&molt_storage::SigningKey::from_bytes(&[9u8; 32]), "ada").expect("mls"),
    ));
    let hub = molt_net::LoopbackHub::new(molt_net::ChaosPolicy::default());
    let _ = st.build_real_net_shared(hub.transport(), &[], mls);
    assert_eq!(st.delivery.mls_persisted_moves, None);
}

/// Item (i): an order-free envelope inside the cap above a hole, and
/// order-free envelopes chained on it beyond the cap, must not lift the
/// window's `high` more than a window above the hole: the hole would then
/// read as accepted, the sheet would claim it, and its late copy would be
/// dropped as a duplicate.
#[test]
fn an_order_free_chain_never_lifts_the_window_over_a_hole() {
    let mut st = presence_fixture();
    land(&mut st, chat_env(1, 0, "base"));
    land(&mut st, chat_env(2, 1, "second"));
    // 3 never arrives yet
    land(&mut st, request_env(4, 3));
    land(&mut st, request_env(1_004, 4));
    land(&mut st, request_env(2_004, 1_004));
    land(&mut st, request_env(3_004, 2_004));
    let w = st.delivery.accepted["bob"].clone();
    assert!(w.high <= w.frontier + molt_core::ACCEPT_WINDOW_BITS, "high {} frontier {}", w.high, w.frontier);
    assert!(!w.for_sheet().is_accepted(3), "the sheet claims the hole");
    land(&mut st, chat_env(3, 2, "late"));
    assert_eq!(bodies(&st), ["base", "second", "late"], "the late copy was dropped");
    assert!([4, 1_004, 2_004, 3_004].iter().all(|s| accepted(&st, *s)), "the chain lands once the hole closes");
    assert!(st.inbound_held_view().is_empty());
}

/// Item (i): whatever the arrival order, duplicates and late holes
/// included, `high` never stands more than a window above the frontier,
/// and every chat lands exactly once in the end.
#[test]
fn the_window_never_rises_a_window_above_the_frontier_in_any_arrival_order() {
    let mut rng = 0x9e37_79b9_7f4a_7c15u64;
    let mut next = move || {
        rng ^= rng << 13;
        rng ^= rng >> 7;
        rng ^= rng << 17;
        rng
    };
    for run in 0..40 {
        let mut st = presence_fixture();
        land(&mut st, chat_env(1, 0, "base"));
        // a sender stream: own seqs at random spacing, a third order-free
        let mut own = vec![(1u64, 0u64)];
        let mut seq = 1u64;
        while own.len() < 60 {
            seq += 1 + next() % 300;
            own.push((seq, own.last().map_or(0, |o| o.0)));
        }
        let env = |&(s, p): &(u64, u64)| if s % 3 == 0 { request_env(s, p) } else { chat_env(s, p, &format!("c{s}")) };
        // near the sender's order (a live stream), locally shuffled
        let mut order: Vec<usize> = (1..own.len()).collect();
        for i in 1..order.len() {
            if next() % 3 == 0 {
                order.swap(i - 1, i);
            }
        }
        // a few arrive twice, a few only at the very end
        let late: Vec<usize> = order.iter().copied().filter(|i| i % 7 == 3).collect();
        for &i in order.iter().filter(|i| *i % 7 != 3) {
            land(&mut st, env(&own[i]));
            if next() % 5 == 0 {
                land(&mut st, env(&own[i]));
            }
            let w = &st.delivery.accepted["bob"];
            assert!(w.high <= w.frontier.max(1) + molt_core::ACCEPT_WINDOW_BITS, "run {run}: high {} frontier {}", w.high, w.frontier);
            for &(s, _) in &own {
                if late.iter().any(|l| own[*l].0 == s) {
                    assert!(!w.for_sheet().is_accepted(s), "run {run}: the sheet claims {s}, never delivered");
                }
            }
        }
        for &i in &late {
            land(&mut st, env(&own[i]));
        }
        let want: Vec<String> = std::iter::once("base".to_string())
            .chain(own[1..].iter().filter(|(s, _)| s % 3 != 0).map(|(s, _)| format!("c{s}")))
            .collect();
        let mut have = bodies(&st);
        have.sort();
        let mut want_sorted = want;
        want_sorted.sort();
        assert_eq!(have, want_sorted, "run {run}");
    }
}

/// Item (i): envelopes waiting behind a hole above the cap stay inside the
/// hold's byte bound; what the bound sheds stays owed and lands when sent
/// again.
#[test]
fn a_chain_waiting_behind_a_hole_stays_inside_the_hold_bound() {
    let mut st = presence_fixture();
    st.delivery.hold_bytes_cap = Some(20_000);
    land(&mut st, chat_env(1, 0, "base"));
    land(&mut st, request_env(3, 2));
    let mut prev = 3;
    let mut chain = Vec::new();
    for k in 1..=300u64 {
        let s = 3 + k * 50;
        land(&mut st, request_env(s, prev));
        chain.push((s, prev));
        prev = s;
        let held = st.inbound_held_bytes("bob");
        assert!(held <= 20_000, "the hold grew to {held}");
    }
    let w = st.delivery.accepted["bob"].clone();
    assert!(w.high <= w.frontier + molt_core::ACCEPT_WINDOW_BITS);
    land(&mut st, chat_env(2, 1, "hole"));
    for &(s, p) in &chain {
        if !accepted(&st, s) {
            land(&mut st, request_env(s, p)); // the sender's resend
        }
    }
    assert!(chain.iter().all(|(s, _)| accepted(&st, *s)));
    assert_eq!(bodies(&st), ["base", "hole"]);
}

/// Item (i): an envelope with no `prev_seq` (a sender's first after its
/// reopen) inside the cap above a hole proves nothing about the hole: the
/// frontier must not jump to it, or the hole is never asked again and the
/// chain on it lifts `high` a window above the hole (measured: a reopened
/// sender's catch-up request, 14 chats lost).
#[test]
fn an_envelope_without_a_prev_never_lifts_the_frontier_over_a_hole() {
    let mut st = presence_fixture();
    land(&mut st, chat_env(1, 0, "base"));
    land(&mut st, chat_env(2, 1, "second"));
    // 3 never arrives yet; the sender reopened and recorded 500 with no prev
    land(&mut st, request_env(500, 0));
    land(&mut st, request_env(1_600, 500));
    land(&mut st, chat_env(1_601, 1_600, "after"));
    let w = st.delivery.accepted["bob"].clone();
    assert!(w.frontier < 3, "the frontier passed the hole: {}", w.frontier);
    assert!(w.high <= w.frontier.max(2) + molt_core::ACCEPT_WINDOW_BITS, "high {}", w.high);
    assert!(!w.for_sheet().is_accepted(3), "the sheet claims the hole");
    land(&mut st, chat_env(3, 2, "late"));
    assert_eq!(bodies(&st), ["base", "second", "after", "late"], "the late copy was dropped");
}

/// Round 4, item 1: a window an older build stored after falling into the
/// trap (`high` more than a window above its frontier) must not take the
/// node down after the upgrade: an accept below that `high` is no new lift,
/// warned once per sender.
#[test]
fn a_stored_window_already_over_the_cap_is_warned_not_fatal() {
    let mut st = presence_fixture();
    land(&mut st, chat_env(1, 0, "base"));
    let mut w = molt_core::AcceptedWindow { frontier: 1_000, ..Default::default() };
    assert!(w.accept(3_000));
    st.delivery.accepted.insert("bob".to_string(), w);
    st.delivery.inbound.clear();
    // 1_500 reads aged out (accepted), 2_000 lies inside the bits and the cap
    land(&mut st, request_env(2_000, 1_500));
    land(&mut st, request_env(2_010, 2_000));
    assert!(accepted(&st, 2_000));
    assert!(st.window_over_cap_warned("bob"));
}

/// Round 4, item 3: a restore's re-key ends the old incarnation's stream.
/// What it left held behind a hole that will never fill is authenticated
/// and owed nothing more: it is applied in seq order before the window is
/// reset, not thrown away.
#[test]
fn a_restore_applies_what_the_old_incarnation_left_held() {
    let mut st = presence_fixture();
    land(&mut st, chat_env(1, 0, "base"));
    land(&mut st, chat_env(2, 1, "second"));
    // 3 never comes: the old device is gone
    land(&mut st, chat_env(1_500, 0, "held one"));
    land(&mut st, chat_env(1_501, 0, "held two"));
    land(&mut st, request_env(2_000, 1_999));
    assert!(st.inbound_held_has("bob", 1_500) && st.inbound_held_has("bob", 2_000));
    st.reset_after_rekey("bob");
    assert_eq!(bodies(&st), ["base", "second", "held one", "held two"]);
    assert!(st.inbound_held_view().iter().all(|h| h.held == 0), "{:?}", st.inbound_held_view());
    assert_eq!(st.delivery.accepted["bob"].high, 0, "the new incarnation starts empty");
}

/// A frame at a position no log reaches - or at 0, before any - is refused
/// whole: the window, the hold and the next frame are untouched.
#[test]
fn a_frame_at_an_impossible_position_is_refused() {
    let mut st = presence_fixture();
    let (bob, ada) = ("bob".to_string(), "ada".to_string());
    land(&mut st, chat_env(1, 0, "base"));
    for (seq, prev) in [(u64::MAX, 1), (u64::MAX - 10, 1), (1 << 41, 1), (3, u64::MAX), (0, 0)] {
        land(&mut st, chat_env(seq, prev, "no"));
    }
    st.cmd_net_gap_listed(&bob, &ada, u64::MAX - 10, u64::MAX, vec![u64::MAX]);
    at(&mut st, 5);
    st.cmd_net_delivery_tick().expect("tick");
    assert!(st.inbound_held_view().is_empty(), "{:?}", st.inbound_held_view());
    assert_eq!(st.delivery.accepted["bob"].high, 1);
    land(&mut st, chat_env(2, 1, "next"));
    assert_eq!(bodies(&st), ["base", "next"]);
}

/// A chain position no log reaches supersedes nothing.
#[test]
fn an_impossible_chain_position_is_ignored() {
    let mut st = presence_fixture();
    st.cmd_net_peer_chain_seq("bob".to_string(), u64::MAX, None).expect("ack");
    assert!(st.current_chain_frame("bob", 1));
    st.cmd_net_peer_chain_seq("bob".to_string(), 7, None).expect("ack");
    assert!(!st.current_chain_frame("bob", 6), "an honest one still counts");
}

/// A repeat of a held frame beside a frame at position 0: the beat works on
/// both without underflow.
#[test]
fn a_position_zero_frame_leaves_the_gap_beat_running() {
    let mut st = presence_fixture();
    land(&mut st, chat_env(1, 0, "base"));
    land(&mut st, chat_env(5, 4, "held"));
    land(&mut st, chat_env(5, 4, "held"));
    land(&mut st, chat_env(0, 0, "zero"));
    at(&mut st, 6);
    st.cmd_net_delivery_tick().expect("tick");
}

/// A window an older build stored at the top position opens, is shown and
/// can be resynced.
#[test]
fn a_stored_window_at_the_top_position_can_be_resynced() {
    let mut st = presence_fixture();
    let top = molt_core::AcceptedWindow {
        high: u64::MAX,
        frontier: u64::MAX,
        proof: molt_core::RestoreProof::Current,
        ..Default::default()
    };
    st.delivery.accepted.insert("bob".to_string(), top);
    land(&mut st, chat_env(2, 1, "dup"));
    st.cmd_net_delivery_tick().expect("tick");
    let _ = st.inbound_held_view();
    // a log field is only computed while someone listens
    let logged = logged_during(|| {
        st.cmd_resync_seat("bob".to_string(), true).expect("resync");
    });
    assert!(logged.contains("inbound_gap_lost"), "{logged}");
    land(&mut st, chat_env(3, 2, "fresh"));
    assert_eq!(bodies(&st), ["fresh"], "the stream runs again");
}

/// A long stream, a jump over never-sent positions after a restart and a
/// gap in it are delivered as ever.
#[test]
fn a_long_stream_with_a_jump_and_a_gap_is_delivered() {
    let mut st = presence_fixture();
    let far = 1u64 << 39;
    land(&mut st, chat_env(far, far - 1, "base"));
    land(&mut st, chat_env(far + 1, far, "next"));
    // linked to an accepted predecessor: everything between is unowed
    let jump = far + 50_000_000;
    land(&mut st, chat_env(jump, far + 1, "jump"));
    land(&mut st, chat_env(jump + 3, jump + 2, "behind"));
    assert_eq!(bodies(&st), ["base", "next", "jump", "behind"], "shown across the gap");
    land(&mut st, chat_env(jump + 2, jump, "late"));
    assert_eq!(bodies(&st), ["base", "next", "jump", "behind", "late"]);
    assert!(st.inbound_held_view().is_empty(), "{:?}", st.inbound_held_view());
}

#[test]
fn early_ranges_merge_through_accepted_links_and_join_after_compaction() {
    let mut st = presence_fixture();
    land(&mut st, chat_env(1, 0, "base"));
    land(&mut st, chat_env(5000, 6, "last"));
    land(&mut st, chat_env(6, 5, "middle"));
    land(&mut st, chat_env(3, 2, "first"));
    land(&mut st, request_env(5, 3));
    land(&mut st, chat_env(6, 5, "repeat"));
    let w = &st.delivery.accepted["bob"];
    assert_eq!(w.early, [(2, 3, 5000)]);
    assert_eq!(bodies(&st), ["base", "last", "middle", "first"]);
    assert!(!w.for_sheet().is_accepted(2) && !accepted(&st, 3) && accepted(&st, 5));
    st.cmd_net_gap_listed(&"bob".into(), &"ada".into(), 1, 6, vec![3, 5, 6]);
    assert_eq!(st.delivery.accepted["bob"].frontier, 5000);
    assert!(st.delivery.accepted["bob"].early.is_empty());
    assert!(st.inbound_held_view().is_empty());
}

#[test]
fn early_range_limit_allows_extensions_and_retries_the_next_range() {
    let mut st = presence_fixture();
    st.drop_seam.set_early_limit(Some(64));
    land(&mut st, chat_env(1, 0, "base"));
    for seq in (3..=131).step_by(2) {
        land(&mut st, chat_env(seq, seq - 1, "odd"));
    }
    assert_eq!(st.delivery.accepted["bob"].early.len(), 64);
    assert!(st.inbound_held_has("bob", 131) && !accepted(&st, 131));
    assert_eq!(st.chat.len(), 65);
    land(&mut st, chat_env(2, 1, "fills"));
    st.inbound_gap_tick(T + 1);
    assert!(accepted(&st, 3) && !accepted(&st, 131));
    assert_eq!(st.chat.len(), 67);
    land(&mut st, chat_env(132, 131, "extends"));
    land(&mut st, chat_env(130, 129, "bridges"));
    assert_eq!(st.delivery.accepted["bob"].early.last(), Some(&(128, 129, 132)));
    assert_eq!(st.chat.len(), 69);
}

#[test]
fn early_admission_refuses_bad_links_and_pending_decision_lines() {
    let mut st = presence_fixture();
    land(&mut st, chat_env(1, 0, "base"));
    land(&mut st, chat_env(6, 3, "valid"));
    land(&mut st, chat_env(8, 5, "overlap"));
    land(&mut st, chat_env(9, 9, "cycle"));
    let mut pending = molt_core::ChatMessage::text(crate::chat::decision_summary_id("", 7, false), "bob", "pending", T);
    pending.channel = molt_core::ChannelRef::Patch { id: molt_core::ProposalId(7) };
    pending.kind = molt_core::ChatKind::System;
    land(&mut st, bob_env(10, 9, molt_core::WorkspaceEvent::Chat(pending)));
    assert_eq!(st.delivery.accepted["bob"].early, [(3, 6, 6)]);
    assert!([8, 9, 10].into_iter().all(|s| st.inbound_held_has("bob", s)));
}

#[test]
fn early_receipts_park_but_a_delete_waits_for_its_message() {
    use molt_core::WorkspaceEvent;
    let mut st = presence_fixture();
    land(&mut st, chat_env(1, 0, "base"));
    land(&mut st, bob_env(5, 4, WorkspaceEvent::ChatDeleted { index: 0, id: Some(id(3)), by: "bob".into() }));
    land(&mut st, bob_env(6, 5, WorkspaceEvent::ChatRead { ids: vec![id(99)], by: "bob".into() }));
    assert!(st.parked.holds(&id(99)) && !st.parked.holds(&id(3)));
    assert!(st.inbound_held_has("bob", 5));
    land(&mut st, chat_env(3, 2, "target"));
    st.inbound_gap_tick(T + 1);
    assert_eq!(st.chat[1].deleted_by.as_deref(), Some("bob"));
    assert!(!accepted(&st, 5) && !accepted(&st, 6));
}

fn reaction(seq: u64, target: usize, emoji: &str, op: molt_core::ReactOp) -> molt_core::EventEnvelope {
    bob_env(seq, seq - 1, molt_core::WorkspaceEvent::ChatReacted {
        index: 0, id: Some(id(target)), by: "bob".into(), emoji: emoji.into(), op: Some(op),
    })
}

#[test]
fn early_reactions_ignore_older_ops_on_both_paths_across_restart() {
    use molt_core::ReactOp::{Add, Remove};
    for restart in [false, true] {
        let mut st = presence_fixture();
        land(&mut st, chat_env(1, 0, "target"));
        land(&mut st, reaction(5, 1, "👍", Remove));
        land(&mut st, reaction(4, 1, "👍", Add));
        assert_eq!(st.delivery.accepted["bob"].early_reactions, [(id(1), 5)]);
        assert!(st.chat[0].reactions.is_empty());
        land(&mut st, reaction(6, 1, "⭐", Add));
        assert_eq!(st.delivery.accepted["bob"].early_reactions, [(id(1), 6)]);
        assert_eq!(st.chat[0].reactions["⭐"], ["bob"]);
        if restart {
            let bytes = serde_json::to_vec(&st.delivery.accepted).expect("save");
            st.delivery = Default::default();
            st.resume_windows(serde_json::from_slice(&bytes).expect("restart"));
        }
        land(&mut st, reaction(2, 1, "👍", Add));
        assert_eq!(st.chat[0].reactions["⭐"], ["bob"]);
        land(&mut st, toggle(3));
        assert_eq!(st.chat[0].reactions["⭐"], ["bob"]);
        assert!(st.delivery.accepted["bob"].early_reactions.is_empty());
        assert_eq!(st.delivery.accepted["bob"].frontier, 6);
    }
}

#[test]
fn early_removal_after_a_missing_emoji_switch_leaves_no_reaction() {
    use molt_core::ReactOp::{Add, Remove};
    let mut st = presence_fixture();
    land(&mut st, chat_env(1, 0, "target"));
    land(&mut st, reaction(2, 1, "⭐", Add));
    land(&mut st, reaction(4, 1, "👍", Remove));
    assert!(st.chat[0].reactions.is_empty());
    land(&mut st, reaction(3, 1, "👍", Add));
    assert!(st.chat[0].reactions.is_empty());
}

#[test]
fn early_reactions_wait_for_the_target_and_bound_distinct_marks() {
    use molt_core::ReactOp::{Add, Remove};
    let mut st = presence_fixture();
    land(&mut st, chat_env(1, 0, "base"));
    land(&mut st, reaction(260, 257, "👍", Add));
    assert!(st.inbound_held_has("bob", 260) && !st.parked.holds(&id(257)));
    for s in 2..=257 {
        land(&mut st, chat_env(s, s - 1, "target"));
    }
    st.inbound_gap_tick(T + 1);
    assert_eq!(st.chat[256].reactions["👍"], ["bob"]);
    for i in 1..=256 {
        land(&mut st, reaction(260 + i, usize::try_from(i).expect("small"), "👍", Add));
    }
    assert_eq!(st.delivery.accepted["bob"].early_reactions.len(), 256);
    assert!(st.inbound_held_has("bob", 516));
    land(&mut st, reaction(517, 1, "👍", Remove));
    assert!(st.chat[0].reactions.is_empty());
    assert!(!accepted(&st, 516));
    land(&mut st, chat_env(258, 257, "first gap"));
    land(&mut st, chat_env(259, 258, "second gap"));
    assert_eq!(st.chat[255].reactions["👍"], ["bob"]);
    assert_eq!(st.delivery.accepted["bob"].frontier, 517);
    assert!(st.delivery.accepted["bob"].early_reactions.is_empty());
}

#[test]
fn an_early_reaction_does_not_let_a_late_op_undo_a_newer_regular_one() {
    use molt_core::ReactOp::Add;
    let mut st = presence_fixture();
    land(&mut st, chat_env(1, 0, "target"));
    land(&mut st, reaction(3, 1, "👍", Add));
    land(&mut st, request_env(5, 4));
    st.inbound_gap_tick(T + crate::net::GAP_FALLBACK_SECS);
    land(&mut st, reaction(6, 1, "⭐", Add));
    assert!(accepted(&st, 6));
    land(&mut st, reaction(4, 1, "👍", Add));
    assert!(st.chat[0].reactions.contains_key("⭐"));
    land(&mut st, chat_env(2, 1, "gap"));
    assert!(st.delivery.accepted["bob"].early_reactions.is_empty());
}

#[test]
fn an_older_reaction_that_joins_a_range_still_sees_the_newer_mark() {
    use molt_core::ReactOp::Add;
    let mut st = presence_fixture();
    land(&mut st, chat_env(1, 0, "target"));
    land(&mut st, reaction(3000, 1, "⭐", Add));
    st.cmd_net_gap_listed(&"bob".into(), &"ada".into(), 1, 2, vec![]);
    let mut older = reaction(2999, 1, "👍", Add);
    older.prev_seq = 2;
    land(&mut st, older);
    assert!(st.chat[0].reactions.contains_key("⭐"));
    assert_eq!(st.delivery.accepted["bob"].frontier, 3000);
    assert!(st.delivery.accepted["bob"].early_reactions.is_empty());
}

#[test]
fn a_passed_old_round_joins_the_first_early_chat() {
    let mut st = presence_fixture();
    land(&mut st, chat_env(1, 0, "base"));
    land(&mut st, chat_env(3, 2, "early"));
    at(&mut st, 20);
    land(&mut st, chat_env(3, 2, "repeat"));
    at(&mut st, 20 + crate::net::GAP_PASS_GRACE_SECS);
    st.cmd_net_delivery_tick().expect("tick");
    assert!(accepted(&st, 3) && st.inbound_held_view().is_empty());
    assert_eq!(bodies(&st), ["base", "early"]);
}

#[test]
fn timed_out_reactions_keep_sender_order_with_and_without_a_target() {
    use molt_core::ReactOp::{Add, Remove};
    let mut wrong = Vec::new();
    for target_known in [false, true] {
        let mut st = presence_fixture();
        st.drop_seam.set_early_limit(Some(0));
        land(&mut st, chat_env(1, 0, "base"));
        let target = if target_known { 1 } else { 4 };
        land(&mut st, reaction(3, target, "👍", Remove));
        st.inbound_gap_tick(T + crate::net::GAP_FALLBACK_SECS);
        assert!(accepted(&st, 3));
        land(&mut st, reaction(2, target, "👍", Add));
        if !target_known {
            land(&mut st, chat_env(4, 3, "target"));
        }
        if !st.chat.last().expect("target").reactions.is_empty() {
            wrong.push(target_known);
        }
    }
    assert!(wrong.is_empty(), "wrong reaction, target known = {wrong:?}");
}

#[test]
fn the_release_bound_holds_the_257th_range() {
    let mut st = presence_fixture();
    land(&mut st, chat_env(1, 0, "base"));
    for seq in (3..=515).step_by(2) {
        land(&mut st, chat_env(seq, seq - 1, "odd"));
    }
    assert_eq!(st.delivery.accepted["bob"].early.len(), 256);
    assert!(st.inbound_held_has("bob", 515) && !accepted(&st, 515));
}

#[test]
#[should_panic(expected = "every chat exactly once")]
fn the_replay_check_rejects_a_duplicate_id_even_with_both_bodies() {
    let mut st = presence_fixture();
    land(&mut st, replay_env(1));
    land(&mut st, replay_env(4));
    st.chat[1].id = st.chat[0].id;
    assert_replay(&mut st, 4);
}

#[test]
fn a_timed_out_remove_clears_the_emoji_before_a_missing_switch() {
    use molt_core::ReactOp::{Add, Remove};
    let mut st = presence_fixture();
    st.drop_seam.set_early_limit(Some(0));
    land(&mut st, chat_env(1, 0, "target"));
    land(&mut st, reaction(2, 1, "⭐", Add));
    land(&mut st, reaction(4, 1, "👍", Remove));
    st.inbound_gap_tick(T + crate::net::GAP_FALLBACK_SECS);
    land(&mut st, reaction(3, 1, "👍", Add));
    assert!(st.chat[0].reactions.is_empty());
}
