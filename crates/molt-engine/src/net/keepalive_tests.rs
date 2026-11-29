// SPDX-License-Identifier: GPL-3.0-or-later

//! The sender keepalive: an own ackable envelope before
//! `KEEPALIVE_SPAN` log positions pass without one.

use crate::chain::test_support::{chain_peer_3, Builder};
use crate::chain::KEEPALIVE_SPAN;
use molt_core::{ChatMessage, EventEnvelope, MessageId, WorkspaceEvent};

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

/// Foreign positions pass and the seat sends nothing: a head statement
/// goes out every `KEEPALIVE_SPAN` positions, never later.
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
        assert!(
            matches!(&k.body, WorkspaceEvent::ChainRequest { from_height, known }
                if known.first().is_some_and(|t| *from_height == t.height + 2)),
            "a head statement: {:?}",
            k.body
        );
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
