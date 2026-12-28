// SPDX-License-Identifier: GPL-3.0-or-later

//! Wire ingest: the id-addressed verbs on the wire, the read-receipt park
//! cap, the sharer-only `FileServed` rule and the P6 parking buffer.

use super::test_support::*;
use crate::chat::{ParkedRefs, PendingRef, PARKED_TARGET_CAP};
use molt_core::{ChatMessage, EventEnvelope, MessageId, WorkspaceEvent};

/// A wire reaction whose known target is already a tombstone is skipped
/// ENTIRELY — no event recorded (the log gets no dead entry), nothing
/// parked, no reaction on the tombstone. The commuting twin of the
/// applier-side guard: react/delete converge independent of order.
#[test]
fn a_wire_reaction_on_a_tombstone_records_no_event() {
    let mut st = crate::tests::plain_state();
    let id = MessageId([0x2au8; 16]);
    st.apply(&EventEnvelope { prev_seq: 0,
        seq: 1,
        ts: 101,
        by: "peer-1".to_string(),
        body: WorkspaceEvent::Chat(ChatMessage::text(id, "peer-1", "soon gone", 101)),
    });
    st.apply(&EventEnvelope { prev_seq: 0,
        seq: 2,
        ts: 102,
        by: "peer-1".to_string(),
        body: WorkspaceEvent::ChatDeleted {
            index: 0,
            id: Some(id),
            by: "peer-1".to_string(),
        },
    });
    let seq_before = st.next_seq;
    st.wire_react(
        id,
        "peer-2".to_string(),
        "🔥".to_string(),
        Some(molt_core::ReactOp::Add),
        3,
    );
    assert_eq!(st.next_seq, seq_before, "no event was recorded");
    assert!(st.chat[0].reactions.is_empty(), "no reaction on the tombstone");
    assert!(!st.parked.holds(&id), "a KNOWN tombstoned target parks nothing");
}

/// A DECIDED vote's discussion takes writes from both sides: the local
/// post-mortem (2026-09-06, G2/G6 — a review of a decided change is not
/// dead chat) and a peer's message that was in flight while the vote
/// decided land in the same log.
#[test]
fn a_decided_discussion_takes_writes_from_both_sides() {
    // a runtime context: the delivery path may publish to a transport
    // feed / bump watch channels (spawned tasks)
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");
    let _guard = rt.enter();
    let mut st = crate::tests::plain_state();
    // a proposal that is proposed, then declined — replayed as events,
    // exactly like the log rebuild does it
    st.apply(&EventEnvelope { prev_seq: 0,
        seq: 1,
        ts: 100,
        by: "me".to_string(),
        body: WorkspaceEvent::Proposed {
            id: molt_core::ProposalId(1),
            surface: molt_core::Surface::Memory,
            payload: serde_json::json!({ "op": "add_note", "title": "t" }),
        },
    });
    st.apply(&EventEnvelope { prev_seq: 0,
        seq: 2,
        ts: 101,
        by: "peer-2".to_string(),
        body: WorkspaceEvent::Declined {
            id: molt_core::ProposalId(1),
            by: "peer-2".to_string(),
            hash: String::new(),
        },
    });
    // the decided vote's own discussion takes a local post-mortem…
    st.cmd_chat(
        "why it was declined".to_string(),
        None,
        molt_core::ChannelRef::Patch {
            id: molt_core::ProposalId(1),
        },
    )
    .expect("a decided discussion stays writable");
    // …and so does a peer's message that raced the decision
    let msg = ChatMessage::text(id(7), "peer-1", "was in flight", 102).with_channel(
        molt_core::ChannelRef::Patch {
            id: molt_core::ProposalId(1),
        },
    );
    st.cmd_net_delivered(
        "peer-1".to_string(),
        EventEnvelope { prev_seq: 0,
            seq: 1,
            ts: 102,
            by: "peer-1".to_string(),
            body: WorkspaceEvent::Chat(msg),
        },
        None,
    )
    .expect("a wire delivery never errors");
    assert_eq!(st.chat.len(), 2, "the wire message landed");
    assert_eq!(st.chat[1].body, "was in flight");
}

/// **A hostile stamp on a wire chat never panics a read.** `ts` is the
/// peer's claim; `uploads_view` added the retention to it, and with
/// release overflow checks on, `u64::MAX` took the whole actor down —
/// persisted, so every reopen died on the Uploads tab (review
/// 2026-08-25). The wire clamps the stamp to a plausible window and
/// the read saturates.
#[test]
fn a_wire_chat_with_a_hostile_stamp_never_panics_the_uploads_view() {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");
    let _guard = rt.enter();
    let mut st = crate::tests::plain_state();
    let mut msg = ChatMessage::text(id(8), "peer-1", "share", u64::MAX);
    msg.file = Some(molt_core::FileMeta {
        name: "a.bin".to_string(),
        size: 1,
        kind: "bin".to_string(),
        modified: u64::MAX,
        available: true,
        checksum: String::new(),
        key_b64: String::new(),
        pieces: 0,
        root: String::new(),
    });
    st.cmd_net_delivered(
        "peer-1".to_string(),
        EventEnvelope { prev_seq: 0,
            seq: 1,
            ts: u64::MAX,
            by: "peer-1".to_string(),
            body: WorkspaceEvent::Chat(msg),
        },
        None,
    )
    .expect("a wire delivery never errors");
    assert_eq!(st.chat.len(), 1);
    assert!(
        st.chat[0].ts <= crate::now_secs().saturating_add(900),
        "the stamp is clamped to the FileServed plausibility window"
    );
    let uploads = st.uploads_view();
    assert_eq!(uploads.len(), 1, "the share is listed, the read did not panic");
}

/// A wire chat is a FRESH message: the log original carries no
/// reactions, receipts or tombstone — those travel as their own
/// link-authenticated events. Carrying them inside the body attributed
/// forged stances to OTHER members (review 2026-08-25).
#[test]
fn a_wire_chat_carries_no_foreign_reactions_receipts_or_tombstone() {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");
    let _guard = rt.enter();
    let mut st = crate::tests::plain_state();
    let mut msg = ChatMessage::text(id(9), "peer-1", "forged", 0);
    msg.reactions
        .insert("👍".to_string(), vec!["peer-2".to_string()]);
    msg.read_by.insert("peer-2".to_string());
    msg.deleted_by = Some("peer-2".to_string());
    st.cmd_net_delivered(
        "peer-1".to_string(),
        EventEnvelope { prev_seq: 0,
            seq: 1,
            ts: 0,
            by: "peer-1".to_string(),
            body: WorkspaceEvent::Chat(msg),
        },
        None,
    )
    .expect("a wire delivery never errors");
    let m = &st.chat[0];
    assert!(m.reactions.is_empty(), "no forged reactions");
    assert!(m.read_by.is_empty(), "no forged receipts");
    assert_eq!(m.deleted_by, None, "no forged tombstone");
    assert_ne!(m.ts, 0, "an unknown age is the arrival time, not 'forever'");
}

/// A thread verb from the wire counts only on a SYSTEM line in a TOPIC:
/// on speech or in the general chat it is stripped, and the message lands
/// as what it is - a peer cannot close the general chat or dress speech up
/// as a close (`docs_archive/chat/chat_threads_lifecycle.md` §4).
#[test]
fn a_wire_thread_verb_counts_only_on_a_system_line_in_a_topic() {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");
    let _guard = rt.enter();
    let mut st = crate::tests::plain_state();
    let topic = molt_core::ChannelRef::Topic { name: "a".into() };
    let speech = ChatMessage::text(id(1), "peer-1", "x", 0)
        .with_channel(topic.clone())
        .with_thread_op(molt_core::ThreadOp::Close);
    let in_group = ChatMessage::text(id(2), "peer-1", "x", 0)
        .with_kind(molt_core::ChatKind::System)
        .with_thread_op(molt_core::ThreadOp::Close);
    let genuine = ChatMessage::text(id(3), "peer-1", "closed the thread", 0)
        .with_channel(topic)
        .with_kind(molt_core::ChatKind::System)
        .with_thread_op(molt_core::ThreadOp::Close);
    for (seq, msg) in [(1, speech), (2, in_group), (3, genuine)] {
        st.cmd_net_delivered(
            "peer-1".to_string(),
            EventEnvelope { prev_seq: 0,
                seq,
                ts: 0,
                by: "peer-1".to_string(),
                body: WorkspaceEvent::Chat(msg),
            },
            None,
        )
        .expect("a wire delivery never errors");
    }
    assert_eq!(st.chat.len(), 3, "every message lands");
    assert_eq!(st.chat[0].thread_op, None, "speech carries no verb");
    assert_eq!(st.chat[1].thread_op, None, "the general chat carries no verb");
    assert_eq!(st.chat[2].thread_op, Some(molt_core::ThreadOp::Close));
}

/// E6: one `ChatRead` of random ids parks a bounded number of
/// targets — never the whole P6 buffer.
#[test]
fn a_read_receipt_frame_parks_a_bounded_number_of_targets() {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");
    let _guard = rt.enter();
    let mut st = crate::tests::plain_state();
    let ids: Vec<MessageId> = (100..160).map(id).collect();
    st.cmd_net_delivered(
        "peer-1".to_string(),
        EventEnvelope { prev_seq: 0,
            seq: 1,
            ts: 100,
            by: "peer-1".to_string(),
            body: WorkspaceEvent::ChatRead { ids: ids.clone(), by: "peer-1".to_string() },
        },
        None,
    )
    .expect("a wire delivery never errors");
    let parked = ids.iter().filter(|i| st.parked.holds(i)).count();
    assert_eq!(parked, super::PARKED_READS_PER_FRAME, "the per-frame cap holds");
}

/// RELAY file plane trust gates (review 2026-08-10): a `FileServed`
/// counts only from the SHARER's own mouth, only with a plausible
/// stamp, and an old redelivery never regresses a newer one — one
/// crafted frame from any member must not poison the group's stamp
/// cache (a future stamp names an h-window that holds nothing, so a
/// poisoned cache bricks the share's downloads for good).
#[test]
fn a_file_served_counts_only_from_the_sharer() {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");
    let _guard = rt.enter();
    let mut st = crate::tests::plain_state();
    st.nostr = Some(crate::NostrTransport {
        sk: zeroize::Zeroizing::new(vec![7u8; 32]),
        relays: vec!["ws://relay.example".to_string()],
        rotation_seed: [0u8; 32],
    });
    // peer-1's share message lands over the wire
    let sid = id(9);
    let mut msg = ChatMessage::text(sid, "peer-1", "der bericht", 100);
    msg.file = Some(molt_core::FileMeta {
        name: "bericht.bin".to_string(),
        size: 4,
        kind: "File".to_string(),
        modified: 100,
        available: true,
        checksum: "aa".repeat(32),
        key_b64: String::new(),
        pieces: 0,
        root: String::new(),
    });
    st.cmd_net_delivered(
        "peer-1".to_string(),
        EventEnvelope {
            prev_seq: 0,
            seq: 1,
            ts: 100,
            by: "peer-1".to_string(),
            body: WorkspaceEvent::Chat(msg),
        },
        None,
    )
    .expect("share lands");
    let served = |from: &str, seq: u64, at: u64| EventEnvelope {
        prev_seq: 0,
        seq,
        ts: 100 + seq,
        by: from.to_string(),
        body: WorkspaceEvent::FileServed { id: sid, at },
    };
    // another member announcing the sharer's series: dropped
    st.cmd_net_delivered("peer-2".to_string(), served("peer-2", 1, 1_000), None)
        .expect("ack");
    assert!(st.files.series.is_empty(), "a non-sharer's announcement must not count");
    // the sharer with an absurd future stamp: dropped
    let future = crate::now_secs() + 1_000_000;
    st.cmd_net_delivered("peer-1".to_string(), served("peer-1", 2, future), None)
        .expect("ack");
    assert!(st.files.series.is_empty(), "a far-future stamp must not count");
    // the sharer's plausible stamp lands…
    st.cmd_net_delivered("peer-1".to_string(), served("peer-1", 3, 5_000), None)
        .expect("ack");
    assert_eq!(st.files.series.get(&sid), Some(&5_000));
    // …and an older redelivery does not regress it
    st.cmd_net_delivered("peer-1".to_string(), served("peer-1", 4, 4_000), None)
        .expect("ack");
    assert_eq!(st.files.series.get(&sid), Some(&5_000), "at-least-once must not rewind");
}

fn react(by: &str) -> PendingRef {
    PendingRef::React {
        seq: 1,
        by: by.to_string(),
        emoji: "🎉".to_string(),
        op: Some(molt_core::ReactOp::Add),
    }
}

/// Cap overflow evicts the OLDEST parked target (FIFO), and a drained
/// target frees its slot so the next new target evicts nothing.
#[test]
fn park_eviction_is_fifo_and_a_drain_frees_the_slot() {
    let mut p = ParkedRefs::new();
    for n in 0..PARKED_TARGET_CAP {
        p.park(id(n), react("ada"));
    }
    assert_eq!(p.targets(), PARKED_TARGET_CAP);
    assert!(p.holds(&id(0)));

    // one over the cap: the oldest target (0) goes, the newest stays
    p.park(id(PARKED_TARGET_CAP), react("ben"));
    assert_eq!(p.targets(), PARKED_TARGET_CAP);
    assert!(!p.holds(&id(0)), "the OLDEST target is evicted first");
    assert!(p.holds(&id(1)));
    assert!(p.holds(&id(PARKED_TARGET_CAP)));

    // draining a target frees its slot: the next new target fits
    // without evicting anything
    assert_eq!(p.drain(&id(5)), vec![react("ada")]);
    assert!(!p.holds(&id(5)), "drained refs are gone");
    assert!(p.drain(&id(5)).is_empty(), "a second drain finds nothing");
    p.park(id(PARKED_TARGET_CAP + 1), react("chi"));
    assert_eq!(p.targets(), PARKED_TARGET_CAP);
    assert!(p.holds(&id(1)), "no eviction after a drain freed a slot");

    // several refs under one target keep their arrival order
    let mut q = ParkedRefs::new();
    q.park(id(7), react("ada"));
    q.park(id(7), PendingRef::Delete { by: "ben".to_string(), seq: 2 });
    assert_eq!(
        q.drain(&id(7)),
        vec![react("ada"), PendingRef::Delete { by: "ben".to_string(), seq: 2 }]
    );
}

/// A6: a dropped vote is answered only to the seat that cast it, and at
/// most once per debounce - a forged `Approved` naming another seat, or a
/// stream of them, must not make every peer record and publish refusals.
#[test]
fn a_vote_refusal_answers_only_the_voter_and_only_once_per_debounce() {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");
    let _guard = rt.enter();
    let b = crate::chain::test_support::Builder::new(&["petra", "walter", "dora"], 2);
    let mut walter = crate::chain::test_support::chain_peer("walter", &b, b.blocks.clone());
    assert!(walter.is_chain_governed());
    let forged = |seq: u64, by: &str| EventEnvelope {
        prev_seq: seq.saturating_sub(1),
        seq,
        ts: 100,
        by: "dora".to_string(),
        body: WorkspaceEvent::Approved {
            id: molt_core::ProposalId(7),
            by: by.to_string(),
            height: u64::MAX,
            sig: "x".to_string(),
        },
    };
    let refusals = |st: &crate::State| st.next_seq;
    let before = refusals(&walter);
    walter.deliver_gated("dora".to_string(), forged(1, "petra")).expect("ack");
    assert_eq!(refusals(&walter), before, "a vote of petra relayed by dora earns petra no refusal");
    walter.deliver_gated("dora".to_string(), forged(2, "dora")).expect("ack");
    let once = refusals(&walter);
    assert_eq!(once, before + 1, "dora's own dropped vote is answered");
    walter.deliver_gated("dora".to_string(), forged(3, "dora")).expect("ack");
    assert_eq!(refusals(&walter), once, "a second one within the debounce is not");
}

/// D4: a seat still catching up (a freshly restored one) is the one
/// behind - a vote from ahead is not the voter's fault, so it earns no
/// refusal that would sit on the voter's screen.
#[test]
fn a_seat_catching_up_answers_no_vote_refusal() {
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("runtime");
    let _guard = rt.enter();
    let b = crate::chain::test_support::Builder::new(&["petra", "walter", "dora"], 2);
    let mut walter = crate::chain::test_support::chain_peer("walter", &b, b.blocks.clone());
    walter.chain.catchup_from = Some(1);
    let before = walter.next_seq;
    walter
        .deliver_gated(
            "petra".to_string(),
            EventEnvelope {
                prev_seq: 0,
                seq: 1,
                ts: 100,
                by: "petra".to_string(),
                body: WorkspaceEvent::Approved {
                    id: molt_core::ProposalId(7),
                    by: "petra".to_string(),
                    height: 9,
                    sig: "x".to_string(),
                },
            },
        )
        .expect("ack");
    assert_eq!(walter.next_seq, before, "no VoteRefused while catching up");
}

/// D4: the voter's `vote-refused` notice for a peer clears once that
/// peer's own vote counts here at the current height - it caught up.
#[test]
fn a_vote_refused_notice_clears_once_the_peer_votes_level() {
    let b = crate::chain::test_support::Builder::new(&["petra", "walter", "dora"], 2);
    let mut walter = crate::chain::test_support::chain_peer_3("walter", &b);
    let payload = serde_json::json!({ "op": "set_name", "value": "Petra's" });
    crate::chain::test_support::wire(
        &mut walter,
        "petra",
        1,
        WorkspaceEvent::Proposed { id: molt_core::ProposalId(8), surface: molt_core::Surface::Organization, payload: payload.clone() },
    );
    walter.session.notice = "vote-refused:5:petra:0".to_string();
    let change = molt_core::ChainChange::Applied { proposal_id: 8, surface: molt_core::Surface::Organization, payload };
    let sig = molt_storage::identity_sign(b.key("petra"), &molt_core::chain::approval_bytes(&b.republic_id, 1, &change));
    crate::chain::test_support::wire(
        &mut walter,
        "petra",
        2,
        WorkspaceEvent::Approved { id: molt_core::ProposalId(8), by: "petra".to_string(), height: 1, sig },
    );
    assert_eq!(walter.session.notice, "", "petra is level again");
}
