// SPDX-License-Identifier: GPL-3.0-or-later

//! The sender keepalive: an own ackable envelope before
//! `KEEPALIVE_SPAN` log positions pass without one.

use crate::chain::test_support::{chain_peer_3, Builder};
use crate::chain::KEEPALIVE_SPAN;
use molt_core::{ChatMessage, EventEnvelope, MessageId, WorkspaceEvent};

fn keepalive_body() -> WorkspaceEvent {
    WorkspaceEvent::ChainRequest { from_height: u64::MAX, known: Vec::new() }
}


fn rt() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread().enable_all().build().expect("runtime")
}

fn chat(st: &mut crate::State, by: &str, n: u64) -> EventEnvelope {
    let mut id = [0u8; 16];
    id[..8].copy_from_slice(&n.to_le_bytes());
    id[8] = u8::try_from(by.len()).expect("short");
    st.make_env(by.to_string(), WorkspaceEvent::Chat(ChatMessage::text(MessageId(id), by, "x", 1_751_000_000)))
}

/// One foreign log position (a peer's frame this node keeps in its log).
fn foreign(st: &mut crate::State, by: &str) {
    let env = st.make_env(by.to_string(), WorkspaceEvent::ChainRequest { from_height: 0, known: Vec::new() });
    st.record(env);
}

fn keepalives(st: &mut crate::State) -> Vec<EventEnvelope> {
    std::mem::take(&mut st.chain.lock.outbox)
        .into_iter()
        .filter(|e| matches!(e.body, WorkspaceEvent::ChainRequest { .. }))
        .collect()
}

fn walter() -> crate::State {
    let b = Builder::new(&["petra", "walter", "dora"], 2);
    let mut st = chain_peer_3("walter", &b);
    let own = chat(&mut st, "walter", 1);
    st.record(own);
    st.chain.lock.outbox.clear();
    st
}

/// Foreign positions pass and the seat sends nothing: a keepalive goes
/// out every `KEEPALIVE_SPAN` positions, never later.
#[test]
fn a_keepalive_goes_out_before_the_window_fills() {
    let rt = rt();
    let _guard = rt.enter();
    let mut st = walter();
    let first = st.delivery.last_own_ackable;
    for _ in 0..3_000 {
        foreign(&mut st, "petra");
        assert!(st.next_seq - st.delivery.last_own_ackable <= KEEPALIVE_SPAN);
    }
    let sent = keepalives(&mut st);
    assert_eq!(sent.len(), 3_000 / usize::try_from(KEEPALIVE_SPAN - 1).expect("small"));
    let mut prev = first;
    for k in &sent {
        assert_eq!(k.by, "walter");
        assert_eq!(k.prev_seq, prev, "chained to the previous own envelope");
        assert!(k.seq - prev <= KEEPALIVE_SPAN, "gap {}", k.seq - prev);
        assert_eq!(k.body, keepalive_body(), "the inert request");
        prev = k.seq;
    }
}

/// A log that does not move sends nothing, nor one that moved less than
/// the span; an own envelope restarts the count.
#[test]
fn a_quiet_log_sends_no_keepalive() {
    let rt = rt();
    let _guard = rt.enter();
    let mut st = walter();
    assert!(keepalives(&mut st).is_empty());
    for _ in 0..KEEPALIVE_SPAN - 2 {
        foreign(&mut st, "petra");
    }
    let own = chat(&mut st, "walter", 2);
    st.record(own);
    for _ in 0..KEEPALIVE_SPAN - 2 {
        foreign(&mut st, "petra");
    }
    assert!(keepalives(&mut st).is_empty(), "the own chat restarted the count");
}

/// A stopped seat sends nothing; once it speaks again the next position
/// sends the keepalive.
#[test]
fn a_stopped_seat_sends_no_keepalive() {
    let rt = rt();
    let _guard = rt.enter();
    let mut st = walter();
    st.delivery.evicted = true;
    for _ in 0..2_000 {
        foreign(&mut st, "petra");
    }
    assert!(keepalives(&mut st).is_empty());
    st.delivery.evicted = false;
    foreign(&mut st, "petra");
    assert_eq!(keepalives(&mut st).len(), 1);
}

/// Worst case: every own envelope of a seat lands as a position in both
/// other logs. Keepalives stay a bounded share of the outside traffic and
/// stop with it - none triggers another in a loop.
#[test]
fn keepalives_among_three_seats_stay_bounded_and_stop() {
    let rt = rt();
    let _guard = rt.enter();
    let b = Builder::new(&["petra", "walter", "dora"], 2);
    let names = ["petra", "walter", "dora"];
    let mut seats: Vec<crate::State> = names.iter().map(|m| chain_peer_3(m, &b)).collect();
    for (i, st) in seats.iter_mut().enumerate() {
        let own = chat(st, names[i], 1);
        st.record(own);
        st.chain.lock.outbox.clear();
    }
    let mut total = 0usize;
    let propagate = |seats: &mut [crate::State]| -> usize {
        let mut sent = 0;
        for _ in 0..50 {
            let mut moved = false;
            for i in 0..seats.len() {
                let out = keepalives(&mut seats[i]);
                sent += out.len();
                assert!(sent < 100, "keepalives answer keepalives: {sent}");
                for env in out {
                    moved = true;
                    for (j, other) in seats.iter_mut().enumerate() {
                        if j != i {
                            let copy = other.make_env(env.by.clone(), env.body.clone());
                            other.record(copy);
                        }
                    }
                }
            }
            if !moved {
                return sent;
            }
        }
        panic!("the keepalives never settled");
    };
    let outside = 2_000u64;
    for _ in 0..outside {
        for st in &mut seats {
            foreign(st, "outsider");
        }
        total += propagate(&mut seats);
    }
    let n = u64::try_from(seats.len()).expect("small");
    let total = u64::try_from(total).expect("small");
    let bound = n * outside / (KEEPALIVE_SPAN - 1 - n) + n;
    assert!(total <= bound, "{total} keepalives for {outside} outside positions (bound {bound})");
    assert!(total >= n * (outside / KEEPALIVE_SPAN), "each seat kept its gap: {total}");
    for _ in 0..1_000 {
        assert_eq!(propagate(&mut seats), 0, "no outside traffic, no keepalive");
    }
}

/// The receiver rule of a build older than v0.1.4: an envelope above
/// `frontier + 1024` is held even when chained. With the keepalive the
/// sender's next chat after a long flood is accepted at once.
#[test]
fn an_older_receivers_cap_never_holds_the_next_envelope_after_a_flood() {
    let rt = rt();
    let _guard = rt.enter();
    let b = Builder::new(&["petra", "walter", "dora"], 2);
    let mut walter = chain_peer_3("walter", &b);
    let mut petra = chain_peer_3("petra", &b);
    petra.delivery.legacy_cap = true;
    let deliver = |petra: &mut crate::State, env: EventEnvelope| {
        petra.cmd_net_delivered("walter".to_string(), env, None).expect("delivered");
    };
    for n in 1..=2 {
        let env = chat(&mut walter, "walter", n);
        walter.record(env.clone());
        deliver(&mut petra, env);
    }
    walter.chain.lock.outbox.clear();
    for _ in 0..1_700 {
        foreign(&mut walter, "dora");
    }
    let last = chat(&mut walter, "walter", 3);
    walter.record(last.clone());
    for env in std::mem::take(&mut walter.chain.lock.outbox) {
        deliver(&mut petra, env);
    }
    let window = petra.delivery.accepted.get("walter").expect("a window");
    assert!(window.is_accepted(last.seq), "the chat after the flood was held");
}

/// The keepalive is accepted and acked like any envelope and does nothing
/// else: no serve from a peer ahead, none from a level peer, no head
/// claim for the sender - so a seat that is behind may send it too.
#[test]
fn a_keepalive_is_accepted_and_inert_at_a_peer_ahead_and_a_level_one() {
    let rt = rt();
    let _guard = rt.enter();
    let mut b = Builder::new(&["petra", "walter", "dora"], 2);
    let mut walter = chain_peer_3("walter", &b);
    let mut petra = chain_peer_3("petra", &b);
    for id in 0..3 {
        b.commit_applied(100 + id, &["petra", "dora"]);
    }
    let mut dora = chain_peer_3("dora", &b);
    let own = chat(&mut walter, "walter", 1);
    walter.record(own);
    walter.chain.lock.outbox.clear();
    for _ in 0..KEEPALIVE_SPAN {
        foreign(&mut walter, "petra");
    }
    let sent = keepalives(&mut walter);
    assert_eq!(sent.len(), 1);
    let k = sent[0].clone();
    for peer in [&mut dora, &mut petra] {
        let (seq, served) = (peer.next_seq, peer.chain.lock.outbox.len());
        peer.cmd_net_delivered("walter".to_string(), k.clone(), None).expect("delivered");
        let window = peer.delivery.accepted.get("walter").expect("a window");
        assert!(window.is_accepted(k.seq), "accepted, so acked");
        assert_eq!((peer.next_seq, peer.chain.lock.outbox.len()), (seq, served), "nothing recorded or served");
        assert!(!peer.chain.peer_heights.contains_key("walter"), "no head claim");
        assert!(!peer.chain.governance_claim.contains_key("walter"), "no governance serve");
        assert!(!peer.chain.request_seq.contains_key("walter"), "not a catch-up request");
    }
}

/// A keepalive that did not count as own ackable would be due again inside
/// its own record: the guard sends exactly one and does not recurse.
#[test]
fn a_keepalive_never_recurses_into_another() {
    let rt = rt();
    let _guard = rt.enter();
    let mut st = walter();
    st.delivery.keepalive_unowned = true;
    for _ in 1..KEEPALIVE_SPAN {
        foreign(&mut st, "petra");
    }
    assert_eq!(keepalives(&mut st).len(), 1);
}
