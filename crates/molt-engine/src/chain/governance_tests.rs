// SPDX-License-Identifier: GPL-3.0-or-later

//! Tests for [`super::governance`]: approvals, declines, withdraws,
//! sealing, the re-base and the open-governance re-serve.

use super::test_support::*;
use super::*;
use super::governance::{OPEN_CARDS_PER_PROPOSER_MAX, SEAL_PACE_SECS};
use molt_core::{ChainChange, MembershipOp, Reply, Surface};
use molt_storage::identity_sign;
use serde_json::json;

/// Attach real (temp-dir) storage to a test peer; `dead_writer` closes
/// the writer first, so every blocking persist honestly reports `false`.
fn attach_storage(peer: &mut crate::State, dead_writer: bool) -> tempfile::TempDir {
    let tmp = tempfile::tempdir().expect("tmp");
    let seed =
        molt_storage::seed_entropy(&molt_storage::generate_seed_phrase().expect("phrase"))
            .expect("entropy");
    let genesis = molt_core::EventEnvelope {
        prev_seq: 0,
        seq: 1,
        ts: 10,
        by: "walter".to_string(),
        body: molt_core::WorkspaceEvent::Founded {
            name: "Chess Club".to_string(),
            rule_m: 2,
            rule_n: 2,
            member: "walter".to_string(),
            roster: vec!["petra".to_string(), "walter".to_string()],
            identities: Vec::new(),
            attestations: Vec::new(),
            republic_id: String::new(),
            agenda: String::new(),
            relays: Vec::new(),
            features: None,
        },
    };
    let ws = molt_storage::create_workspace(tmp.path(), &seed, &genesis).expect("create");
    let dir = ws.dir().to_path_buf();
    peer.next_seq = ws.next_seq;
    let handle = molt_storage::start_writer(ws);
    if dead_writer {
        handle.clone().close(None);
    }
    peer.active = Some(crate::ActiveStorage {
        id: "w-h3".to_string(),
        dir,
        prefs: molt_core::WorkspacePrefs::default(),
        handle,
    });
    tmp
}

/// **H3 second half (total_review.md): the governance broadcast waits
/// for the durable persist.** A threshold-sealed block whose write did
/// NOT reach the disk is still appended and projected locally — the
/// signatures are real — but it is NOT broadcast: no `Committed`
/// envelope, no decision summary. The peers seal the byte-identical
/// block from the approval gossip themselves; this node must not
/// spread history it does not durably hold. A durable seal broadcasts
/// exactly as before.
#[test]
fn a_block_that_missed_the_disk_is_not_broadcast() {
    let mut b = Builder::new(&["petra", "walter"], 2);
    let genesis = b.blocks.clone();
    b.commit_applied(1, &["petra", "walter"]);
    let block = b.blocks[1].clone();

    // (1) the writer is gone — sealed, appended, NOT broadcast
    let mut peer = chain_peer("walter", &b, genesis.clone());
    let _tmp = attach_storage(&mut peer, true);
    let seq_before = peer.next_seq;
    let chat_before = peer.chat.len();
    peer.adopt_committed_block(block.clone(), 1);
    assert_eq!(peer.chain.blocks.len(), 2, "the sealed block is appended locally");
    assert_eq!(
        peer.next_seq, seq_before,
        "no envelope may be minted for a block the disk never took"
    );
    assert_eq!(peer.chat.len(), chat_before, "no decision summary either");

    // (2) the writer lives — durable, broadcast as before
    let mut peer = chain_peer("petra", &b, genesis);
    let _tmp = attach_storage(&mut peer, false);
    let seq_before = peer.next_seq;
    peer.adopt_committed_block(block, 1);
    assert_eq!(peer.chain.blocks.len(), 2);
    assert!(
        peer.next_seq > seq_before,
        "a durable seal broadcasts its Committed envelope"
    );
    peer.active.take().expect("active").handle.close(None);
}

/// WP3, the wire side of the decodability gate: a peer's `set_image`
/// gossip with undecodable bytes is dropped with a warning, never
/// recorded as a pending proposal (convergence before enforcement —
/// the same posture as the byte-cap guard it extends).
#[test]
fn an_undecodable_peer_set_image_is_dropped_not_recorded() {
    use base64::Engine as _;
    let b = Builder::new(&["petra", "walter"], 2);
    let mut peer = chain_peer("walter", &b, b.blocks.clone());
    let deliver = |peer: &mut crate::State, id: u64, b64: String| {
        let env = molt_core::EventEnvelope { prev_seq: 0,
            seq: 90 + id,
            ts: 1_751_000_000,
            by: "petra".to_string(),
            body: WorkspaceEvent::Proposed {
                id: ProposalId(id),
                surface: Surface::Organization,
                payload: json!({ "op": "set_image", "value": "x.png", "bytes_b64": b64 }),
            },
        };
        peer.cmd_net_delivered("petra".to_string(), env, None)
            .expect("a wire drop acks, never errors");
    };
    // garbage within the byte cap: dropped, not recorded
    let garbage = base64::engine::general_purpose::STANDARD.encode(b"not an image");
    deliver(&mut peer, 9, garbage);
    assert!(
        !peer.proposals.contains_key(&9),
        "undecodable peer bytes must never become a pending proposal"
    );
    // a real 2x2 png is recorded
    let png = "iVBORw0KGgoAAAANSUhEUgAAAAIAAAACCAIAAAD91JpzAAAAFklEQVR4nGM8ISfHwMDAxMDAwMDAAAANBAEIfXHKZgAAAABJRU5ErkJggg==";
    deliver(&mut peer, 10, png.to_string());
    assert!(
        peer.proposals.contains_key(&10),
        "a decodable peer set_image is recorded as pending"
    );
}

/// A proposal dropped at ingest tells the receiver, not only the log.
#[test]
fn a_dropped_peer_proposal_leaves_a_notice() {
    use base64::Engine as _;
    let b = Builder::new(&["petra", "walter"], 2);
    let mut peer = chain_peer("walter", &b, b.blocks.clone());
    let mut deliver = |id: u64, b64: String| {
        let env = molt_core::EventEnvelope {
            prev_seq: 0,
            seq: 90 + id,
            ts: 1_751_000_000,
            by: "petra".to_string(),
            body: WorkspaceEvent::Proposed {
                id: ProposalId(id),
                surface: Surface::Organization,
                payload: json!({ "op": "set_image", "value": "x.png", "bytes_b64": b64 }),
            },
        };
        peer.cmd_net_delivered("petra".to_string(), env, None)
            .expect("a wire drop acks, never errors");
        std::mem::take(&mut peer.session.notice)
    };
    let garbage = base64::engine::general_purpose::STANDARD.encode(b"not an image");
    assert_eq!(deliver(9, garbage), "proposal-dropped:petra:image");
    let huge = base64::engine::general_purpose::STANDARD.encode(vec![0u8; 256 * 1024]);
    assert_eq!(deliver(10, huge), "proposal-dropped:petra:too-large");
}

/// **Self-edit, on the wire** (`member_profiles_plan.md` §2): a member
/// profile belongs to its member, and the link identity is the only
/// proof of authorship — so a profile proposal claiming ANOTHER seat is
/// dropped, never recorded. Node-independent like the drops beside it,
/// so every honest holder drops the same frame. The picture ops carry
/// the decodable+square verdict onto the wire too.
#[test]
fn a_profile_proposal_claiming_another_member_is_dropped() {
    use base64::Engine as _;
    let b = Builder::new(&["petra", "walter"], 2);
    let mut peer = chain_peer("walter", &b, b.blocks.clone());
    let deliver = |peer: &mut crate::State, id: u64, from: &str, payload: serde_json::Value| {
        let env = molt_core::EventEnvelope {
            prev_seq: 0,
            seq: 300 + id,
            ts: 1_751_000_000,
            by: from.to_string(),
            body: WorkspaceEvent::Proposed {
                id: ProposalId(id),
                surface: Surface::Organization,
                payload,
            },
        };
        peer.cmd_net_delivered(from.to_string(), env, None)
            .expect("a wire drop acks, never errors");
    };
    // A profile op arriving under ANOTHER member's link is the normal
    // WP2 shape, not a forgery: `serve_open_governance` re-serves every
    // open card under the SERVING peer's identity (make_env(me, body)),
    // so a catching-up holder meets walter's edit with from = petra.
    // Dropping on `payload.member != from` blinded exactly that holder -
    // it could never see, let alone vote on, another seat's profile
    // proposal. Authorship is unauthenticated by design here
    // (`ProposalRecord.by` is a DISPLAY hint); the self-edit rule is
    // enforced where it IS decidable, at the propose gate.
    deliver(&mut peer, 20, "petra", json!({ "op": "set_member_desc", "member": "walter", "value": "hi" }));
    assert!(
        peer.proposals.contains_key(&20),
        "a re-served profile card must reach a catching-up holder"
    );
    // petra editing her own: recorded
    deliver(&mut peer, 21, "petra", json!({ "op": "set_member_desc", "member": "petra", "value": "hi" }));
    assert!(peer.proposals.contains_key(&21), "a member's own profile edit is recorded");
    // what IS node-independently decidable: the seat must exist. A
    // profile op for a stranger could never fold onto anything
    deliver(&mut peer, 26, "petra", json!({ "op": "set_member_desc", "member": "ghost", "value": "hi" }));
    assert!(
        !peer.proposals.contains_key(&26),
        "a profile op for a seat that is not in the roster is dropped"
    );
    deliver(&mut peer, 27, "petra", json!({ "op": "set_member_desc", "value": "hi" }));
    assert!(
        !peer.proposals.contains_key(&27),
        "a profile op naming no seat is dropped"
    );
    // the picture ops carry the square rule onto the wire
    let square = base64::engine::general_purpose::STANDARD
        .encode(crate::tests::tiny_bmp_header(2, 2));
    let wide = base64::engine::general_purpose::STANDARD
        .encode(crate::tests::tiny_bmp_header(4, 2));
    deliver(&mut peer, 22, "petra", json!({ "op": "set_member_image", "member": "petra", "value": "f.bmp", "bytes_b64": wide }));
    assert!(!peer.proposals.contains_key(&22), "a non-square peer avatar is dropped");
    deliver(&mut peer, 23, "petra", json!({ "op": "set_member_image", "member": "petra", "value": "f.bmp", "bytes_b64": square }));
    assert!(peer.proposals.contains_key(&23), "a square, decodable peer avatar is recorded");
    // the length cap is a contract, not a local preference: a description
    // the propose gate refuses must not walk in through the wire door
    let long = "x".repeat(crate::proposals::DESC_MAX + 1);
    deliver(&mut peer, 24, "petra", json!({ "op": "set_member_desc", "member": "petra", "value": long }));
    assert!(
        !peer.proposals.contains_key(&24),
        "an over-long description is dropped at the wire too"
    );
    let edge = "x".repeat(crate::proposals::DESC_MAX);
    deliver(&mut peer, 25, "petra", json!({ "op": "set_member_desc", "member": "petra", "value": edge }));
    assert!(peer.proposals.contains_key(&25), "a description at the limit is recorded");
}

/// **The proposer pulls a proposal back** (the ProposalCard's "pull
/// back"): terminal like a rejection, but no vote is forged — the
/// verdict is `withdrawn`, never "declined by".
#[test]
fn a_withdraw_turns_the_card_terminal_without_forging_a_vote() {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");
    let _guard = rt.enter();
    let b = Builder::new(&["petra", "walter", "dora"], 2);
    let mut peer = chain_peer_3("walter", &b);
    // a real seat holds its key: proposing co-signs (refused without one)
    peer.identity_sk = Some(b.key("walter").clone());
    let id = match peer
        .cmd_propose(
            Surface::Organization,
            json!({ "op": "set_name", "value": "Mine" }),
        )
        .expect("propose")
    {
        molt_core::Reply::Proposed { id, .. } => id,
        other => panic!("unexpected reply {other:?}"),
    };
    peer.cmd_withdraw(id, None).expect("withdraw");
    let p = peer.proposals.get(&id.0).expect("card");
    assert_eq!(p.state, ProposalState::Rejected);
    assert!(p.withdrawn, "the verdict is its own, not a decline");
    assert!(p.decliners.is_empty(), "no vote forged");
    assert_eq!(p.declined_by, "", "no decliner named");
    assert!(
        !peer.chain.pending_sigs.contains_key(&id.0),
        "collected signatures are cleared"
    );
    // terminal: a second withdraw refuses
    assert!(peer.cmd_withdraw(id, None).is_err());
}

/// Only the proposer withdraws: the local command refuses a foreign
/// card, and the wire arm counts a withdraw only when the link
/// identity IS the recorded proposer (no signature — same posture as
/// declines, plus the proposer check).
#[test]
fn only_the_proposer_may_withdraw() {
    let b = Builder::new(&["petra", "walter", "dora"], 2);
    let mut peer = chain_peer_3("walter", &b);
    wire(
        &mut peer,
        "petra",
        1,
        WorkspaceEvent::Proposed {
            id: ProposalId(8),
            surface: Surface::Organization,
            payload: json!({ "op": "set_name", "value": "Petras" }),
        },
    );
    // walter is not the proposer — the command refuses
    assert!(matches!(
        peer.cmd_withdraw(ProposalId(8), None),
        Err(molt_core::MoltError::NotTheProposer(_))
    ));
    // forgery: dora's link carries petra's withdraw — dropped
    wire(
        &mut peer,
        "dora",
        1,
        WorkspaceEvent::Withdrawn { id: ProposalId(8), by: "petra".to_string() },
    );
    assert_eq!(
        peer.proposals.get(&8).expect("card").state,
        ProposalState::Proposed
    );
    // dora withdrawing petra's card as herself — not the proposer, dropped
    wire(
        &mut peer,
        "dora",
        2,
        WorkspaceEvent::Withdrawn { id: ProposalId(8), by: "dora".to_string() },
    );
    assert_eq!(
        peer.proposals.get(&8).expect("card").state,
        ProposalState::Proposed
    );
    // the real proposer pulls it back
    wire(
        &mut peer,
        "petra",
        2,
        WorkspaceEvent::Withdrawn { id: ProposalId(8), by: "petra".to_string() },
    );
    let p = peer.proposals.get(&8).expect("card");
    assert_eq!(p.state, ProposalState::Rejected);
    assert!(p.withdrawn);
}

/// The withdraw right is the id's minting seat, never whoever delivered
/// the card first: a re-serve (or an insider's copy) that lands first must
/// neither let its sender retract the card nor lock the proposer out.
#[test]
fn a_card_delivered_by_another_member_stays_the_proposers_to_withdraw() {
    let b = Builder::new(&["petra", "walter", "dora"], 2);
    let mut peer = chain_peer_3("walter", &b);
    // sorted [dora, petra, walter]: petra mints ids = 2 mod 3
    let card = WorkspaceEvent::Proposed {
        id: ProposalId(8),
        surface: Surface::Organization,
        payload: json!({ "op": "set_name", "value": "Petras" }),
    };
    wire(&mut peer, "dora", 1, card.clone());
    wire(
        &mut peer,
        "dora",
        2,
        WorkspaceEvent::Withdrawn { id: ProposalId(8), by: "dora".to_string() },
    );
    assert_eq!(
        peer.proposals.get(&8).expect("card").state,
        ProposalState::Proposed,
        "the first deliverer cannot retract another seat's card"
    );
    wire(&mut peer, "petra", 1, card);
    wire(
        &mut peer,
        "petra",
        2,
        WorkspaceEvent::Withdrawn { id: ProposalId(8), by: "petra".to_string() },
    );
    let p = peer.proposals.get(&8).expect("card");
    assert_eq!(p.state, ProposalState::Rejected);
    assert!(p.withdrawn, "the minting seat retracts it");
}

/// A withdraw ahead of its proposal parks (G7 orders per sender only)
/// and lands the moment the card arrives — the verdict must never be
/// lost to arrival order, exactly like a parked decline.
#[test]
fn a_withdraw_ahead_of_its_proposal_parks_and_registers() {
    let b = Builder::new(&["petra", "walter", "dora"], 2);
    let mut peer = chain_peer_3("walter", &b);
    wire(
        &mut peer,
        "petra",
        1,
        WorkspaceEvent::Withdrawn { id: ProposalId(8), by: "petra".to_string() },
    );
    wire(
        &mut peer,
        "petra",
        2,
        WorkspaceEvent::Proposed {
            id: ProposalId(8),
            surface: Surface::Organization,
            payload: json!({ "op": "set_name", "value": "Gone" }),
        },
    );
    let p = peer.proposals.get(&8).expect("card");
    assert_eq!(p.state, ProposalState::Rejected);
    assert!(p.withdrawn, "the parked withdraw registered on arrival");
}

/// The own withdraw re-serves with the open governance — a peer that
/// was closed while the card died must still learn the verdict.
#[test]
fn open_governance_reserves_the_own_withdraw() {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");
    let _guard = rt.enter();
    let b = Builder::new(&["petra", "walter", "dora"], 2);
    let mut peer = chain_peer_3("walter", &b);
    // a real seat holds its key: proposing co-signs (refused without one)
    peer.identity_sk = Some(b.key("walter").clone());
    let id = match peer
        .cmd_propose(
            Surface::Organization,
            json!({ "op": "set_name", "value": "Short-lived" }),
        )
        .expect("propose")
    {
        molt_core::Reply::Proposed { id, .. } => id,
        other => panic!("unexpected reply {other:?}"),
    };
    peer.cmd_withdraw(id, None).expect("withdraw");
    // keep the card inside the display retention (fixture ts is historic)
    peer.proposals.get_mut(&id.0).expect("card").declined_at = crate::now_secs();
    let events = peer.open_governance_events();
    assert!(
        events.iter().any(|e| matches!(
            e,
            WorkspaceEvent::Withdrawn { id: wid, by } if *wid == id && by == "walter"
        )),
        "the own withdraw re-serves"
    );
}

/// Live incident 2026-08-09 (defect 6): a decline is a VOTE — it must
/// converge like an approval. Two wire declines in a 2-of-3 kill the
/// proposal on every node; before the receive arm existed they were
/// acked and DROPPED, so a majority-declined vote stayed pending forever
/// on every node but the decliner's own.
#[test]
fn wire_declines_converge_and_reject_at_the_veto_threshold() {
    let b = Builder::new(&["petra", "walter", "dora"], 2);
    let mut peer = chain_peer_3("walter", &b);
    wire(
        &mut peer,
        "petra",
        1,
        WorkspaceEvent::Proposed {
            id: ProposalId(9),
            surface: Surface::Organization,
            payload: json!({ "op": "set_name", "value": "New Name" }),
        },
    );
    wire(
        &mut peer,
        "dora",
        1,
        WorkspaceEvent::Declined { id: ProposalId(9), by: "dora".to_string(), hash: String::new() },
    );
    let p = peer.proposals.get(&9).expect("registered");
    assert_eq!(p.decliners, vec!["dora".to_string()], "the wire decline counts");
    assert_eq!(p.state, ProposalState::Proposed, "one decline in 2-of-3 leaves room");
    // forgery: the body claims dora again, but the link says petra — dropped,
    // a peer can only ever decline as itself
    wire(
        &mut peer,
        "petra",
        2,
        WorkspaceEvent::Declined { id: ProposalId(9), by: "dora".to_string(), hash: String::new() },
    );
    let p = peer.proposals.get(&9).expect("still there");
    assert_eq!(p.decliners.len(), 1, "a decline must carry its link identity");
    // a duplicate of dora's decline (resend) stays ONE voice
    wire(
        &mut peer,
        "dora",
        2,
        WorkspaceEvent::Declined { id: ProposalId(9), by: "dora".to_string(), hash: String::new() },
    );
    assert_eq!(peer.proposals.get(&9).expect("still there").decliners.len(), 1);
    // petra's real decline tips it: 2 > n − m = 1 → Rejected
    wire(
        &mut peer,
        "petra",
        3,
        WorkspaceEvent::Declined { id: ProposalId(9), by: "petra".to_string(), hash: String::new() },
    );
    let p = peer.proposals.get(&9).expect("still there");
    assert_eq!(p.state, ProposalState::Rejected, "a majority decline is terminal");
    assert_eq!(p.declined_by, "petra", "the tipping decliner is named");
    assert!(p.declined_at > 0, "the decline timestamp is the envelope's");
}

/// D7: a decline the FULL park would shed must stay UNACKED — the
/// accept point ran before the park admission, so a shed voice was
/// ACKed and the at-least-once guarantee was already spent on it: the
/// sender trims it and the voice is gone for good. Left unacked, the
/// resend machinery re-earns it once the park has room (or the
/// proposal lands). The implausible-id garbage case deliberately stays
/// accept-and-drop — a u64::MAX decline must not ride resend forever.
#[test]
fn a_shed_decline_stays_unacked_for_the_resend() {
    let b = Builder::new(&["petra", "walter", "dora"], 2);
    let mut walter = chain_signer("walter", &b, b.blocks.clone());
    let base = walter.next_id;
    let per_member = u64::try_from(crate::proposals::PARKED_DECLINES_PER_MEMBER_MAX)
        .expect("cap fits");
    // fill petra's whole per-member allowance with plausible unknown ids
    for i in 0..per_member {
        wire(
            &mut walter,
            "petra",
            i + 1,
            WorkspaceEvent::Declined { id: ProposalId(base + i), by: "petra".to_string(), hash: String::new() },
        );
    }
    let accepted = |st: &crate::State, seq: u64| {
        st.delivery.accepted.get("petra").is_some_and(|w| w.is_accepted(seq))
    };
    assert!(accepted(&walter, per_member), "parked voices are accepted and acked");
    // the voice the park sheds must NOT be marked accepted
    wire(
        &mut walter,
        "petra",
        per_member + 1,
        WorkspaceEvent::Declined {
            id: ProposalId(base + per_member),
            by: "petra".to_string(),
            hash: String::new(),
        },
    );
    assert!(
        !accepted(&walter, per_member + 1),
        "a shed voice stays unacked so the resend re-earns it"
    );
    // …while garbage far past the mint window stays accept-and-drop
    wire(
        &mut walter,
        "petra",
        per_member + 2,
        WorkspaceEvent::Declined { id: ProposalId(u64::MAX), by: "petra".to_string(), hash: String::new() },
    );
    assert!(
        accepted(&walter, per_member + 2),
        "implausible-id garbage is accepted and dropped, never resent"
    );
}

/// D4: a park drain speaks with EVERY drained voice — one
/// `Event::Declined` per registered member (never one event naming
/// `decliners.last()`), and a drain that tips emits the voices AND the
/// `Rejected`. An event-stream consumer must not undercount votes.
#[test]
fn a_park_drain_emits_one_declined_event_per_voice() {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");
    let _guard = rt.enter();
    // veto_room = 4 - 2 = 2: two parked voices stay a Voice drain
    let b = Builder::new(&["petra", "walter", "dora", "erika"], 2);
    let mut walter = chain_signer("walter", &b, b.blocks.clone());
    wire(
        &mut walter,
        "dora",
        1,
        WorkspaceEvent::Declined { id: ProposalId(4), by: "dora".to_string(), hash: String::new() },
    );
    wire(
        &mut walter,
        "erika",
        1,
        WorkspaceEvent::Declined { id: ProposalId(4), by: "erika".to_string(), hash: String::new() },
    );
    let mut ev = walter.subscribe_events();
    wire(
        &mut walter,
        "petra",
        1,
        WorkspaceEvent::Proposed {
            id: ProposalId(4),
            surface: Surface::Organization,
            payload: json!({ "op": "set_name", "value": "Late" }),
        },
    );
    let mut declined: Vec<String> = Vec::new();
    let mut rejected = 0;
    while let Ok(e) = ev.try_recv() {
        match e {
            crate::Event::Declined { id, by } if id.0 == 4 => declined.push(by),
            crate::Event::Rejected { id } if id.0 == 4 => rejected += 1,
            _ => {}
        }
    }
    declined.sort_unstable();
    assert_eq!(
        declined,
        vec!["dora".to_string(), "erika".to_string()],
        "one event per drained voice"
    );
    assert_eq!(rejected, 0, "two voices in veto room 2 do not tip");

    // …and a drain that TIPS still speaks every voice, then the verdict
    let mut peer = chain_signer("walter", &b, b.blocks.clone());
    for (i, who) in ["dora", "erika", "petra"].iter().enumerate() {
        wire(
            &mut peer,
            who,
            u64::try_from(i).expect("i") + 1,
            WorkspaceEvent::Declined {
                id: ProposalId(4),
                by: (*who).to_string(),
                hash: String::new(),
            },
        );
    }
    let mut ev = peer.subscribe_events();
    wire(
        &mut peer,
        "petra",
        2,
        WorkspaceEvent::Proposed {
            id: ProposalId(4),
            surface: Surface::Organization,
            payload: json!({ "op": "set_name", "value": "Late" }),
        },
    );
    let (mut declined, mut rejected) = (0, 0);
    while let Ok(e) = ev.try_recv() {
        match e {
            crate::Event::Declined { id, .. } if id.0 == 4 => declined += 1,
            crate::Event::Rejected { id } if id.0 == 4 => rejected += 1,
            _ => {}
        }
    }
    assert_eq!((declined, rejected), (3, 1), "3 voices + the verdict");
}

/// D5: the decision line of a DECLINED vote is minted under a
/// DETERMINISTIC message id — whoever tips posts it, concurrent
/// posters collapse via the ordinary duplicate-id drop, and a wire tip
/// posts too (it used to stay silent, so a vote tipped by a received
/// decline had no decision line anywhere).
#[test]
fn a_wire_tipped_decline_posts_its_summary_exactly_once() {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");
    let _guard = rt.enter();
    // veto_room = 3 - 2 = 1: the SECOND decline tips
    let b = Builder::new(&["petra", "walter", "dora"], 2);
    let mut walter = chain_signer("walter", &b, b.blocks.clone());
    wire(
        &mut walter,
        "petra",
        1,
        WorkspaceEvent::Proposed {
            id: ProposalId(4),
            surface: Surface::Organization,
            payload: json!({ "op": "set_name", "value": "X" }),
        },
    );
    let summaries = |st: &crate::State| {
        st.chat_visible()
            .filter(|m| {
                m.kind == molt_core::ChatKind::System
                    && matches!(&m.channel, molt_core::ChannelRef::Patch { id } if id.0 == 4)
            })
            .count()
    };
    walter.cmd_decline(ProposalId(4), None).expect("own voice, no tip");
    assert_eq!(summaries(&walter), 0, "one voice does not decide");
    wire(
        &mut walter,
        "dora",
        1,
        WorkspaceEvent::Declined { id: ProposalId(4), by: "dora".to_string(), hash: String::new() },
    );
    assert_eq!(
        summaries(&walter),
        1,
        "the wire tip posts the decision line"
    );
    // the OTHER tipper's copy arrives under the SAME deterministic id —
    // the ordinary duplicate-id drop collapses it
    let sid = crate::chat::decision_summary_id(&b.republic_id, 4, true);
    let copy = molt_core::ChatMessage::text(sid, "dora".to_string(), "⚖ #4 ⊘ …".to_string(), crate::now_secs())
        .with_channel(molt_core::ChannelRef::Patch { id: ProposalId(4) })
        .with_kind(molt_core::ChatKind::System);
    wire(&mut walter, "dora", 2, WorkspaceEvent::Chat(copy));
    assert_eq!(summaries(&walter), 1, "concurrent posters collapse to one line");
}

/// D1: a decline binds the payload the decliner SAW, not a bare id —
/// two proposers minting the same id in one gossip round-trip must
/// not let a voice register against a proposal the decliner never
/// judged. An empty hash (older sender) keeps id-only semantics, and
/// the park stores the hash so a drained voice is checked too.
#[test]
fn a_decline_carrying_a_foreign_payload_hash_does_not_register() {
    let b = Builder::new(&["petra", "walter", "dora"], 2);
    let mut walter = chain_signer("walter", &b, b.blocks.clone());
    wire(
        &mut walter,
        "petra",
        1,
        WorkspaceEvent::Proposed {
            id: ProposalId(4),
            surface: Surface::Organization,
            payload: json!({ "op": "set_name", "value": "X" }),
        },
    );
    let h = |v: &serde_json::Value| crate::State::decline_payload_hash(v);
    wire(
        &mut walter,
        "dora",
        1,
        WorkspaceEvent::Declined {
            id: ProposalId(4),
            by: "dora".to_string(),
            hash: h(&json!({ "op": "set_name", "value": "Y" })),
        },
    );
    let p = walter.proposals.get(&4).expect("card");
    assert!(p.decliners.is_empty(), "a mismatching hash must not register");
    wire(
        &mut walter,
        "dora",
        2,
        WorkspaceEvent::Declined {
            id: ProposalId(4),
            by: "dora".to_string(),
            hash: h(&json!({ "op": "set_name", "value": "X" })),
        },
    );
    assert_eq!(
        walter.proposals.get(&4).expect("card").decliners,
        vec!["dora".to_string()],
        "the matching hash registers"
    );
    wire(
        &mut walter,
        "petra",
        2,
        WorkspaceEvent::Declined {
            id: ProposalId(4),
            by: "petra".to_string(),
            hash: String::new(),
        },
    );
    assert_eq!(
        walter.proposals.get(&4).expect("card").decliners.len(),
        2,
        "an empty hash (older sender) keeps id-only semantics"
    );
    // the PARK stores the hash: a parked mismatch never registers either
    wire(
        &mut walter,
        "dora",
        3,
        WorkspaceEvent::Declined {
            id: ProposalId(9),
            by: "dora".to_string(),
            hash: h(&json!({ "op": "set_name", "value": "Z" })),
        },
    );
    wire(
        &mut walter,
        "petra",
        3,
        WorkspaceEvent::Proposed {
            id: ProposalId(9),
            surface: Surface::Organization,
            payload: json!({ "op": "set_name", "value": "W" }),
        },
    );
    assert!(
        walter.proposals.get(&9).expect("card").decliners.is_empty(),
        "a drained parked voice is hash-checked too"
    );
}

/// A decline can outrun its proposal on the wire (G7 orders per sender
/// only) and it replays from the own log before a re-served proposal
/// returns: either way it PARKS and registers the moment the proposal
/// is known — a vote must never be lost to arrival order.
#[test]
fn a_decline_ahead_of_its_proposal_parks_and_registers() {
    let b = Builder::new(&["petra", "walter", "dora"], 2);
    let mut peer = chain_peer_3("walter", &b);
    wire(
        &mut peer,
        "dora",
        1,
        WorkspaceEvent::Declined { id: ProposalId(4), by: "dora".to_string(), hash: String::new() },
    );
    wire(
        &mut peer,
        "petra",
        1,
        WorkspaceEvent::Declined { id: ProposalId(4), by: "petra".to_string(), hash: String::new() },
    );
    assert!(peer.proposals.is_empty(), "no card yet - the declines wait");
    wire(
        &mut peer,
        "petra",
        2,
        WorkspaceEvent::Proposed {
            id: ProposalId(4),
            surface: Surface::Organization,
            payload: json!({ "op": "set_name", "value": "Late" }),
        },
    );
    let p = peer.proposals.get(&4).expect("registered");
    assert_eq!(p.decliners.len(), 2, "both parked declines registered");
    assert_eq!(p.state, ProposalState::Rejected, "and they tip it immediately");
}

/// WP2 re-serve carries the OWN decline: a vote against survives RAM
/// loss like a collected signature does, so a rejoiner (or a node whose
/// pre-fix engine dropped the gossip) can still converge. Foreign
/// declines are NOT re-attested — only the link identity vouches a
/// decline — and a REJECTED card still serves the own voice.
#[test]
fn open_governance_reserves_the_own_decline() {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");
    let _guard = rt.enter();
    let b = Builder::new(&["petra", "walter", "dora"], 2);
    let mut peer = chain_peer_3("walter", &b);
    // an open card walter declined (1 ≤ veto room → still Proposed)
    wire(
        &mut peer,
        "petra",
        1,
        WorkspaceEvent::Proposed {
            id: ProposalId(7),
            surface: Surface::Organization,
            payload: json!({ "op": "set_name", "value": "Open" }),
        },
    );
    peer.cmd_decline(ProposalId(7), None).expect("decline");
    // a card that went Rejected (petra's wire decline tips it)
    wire(
        &mut peer,
        "petra",
        2,
        WorkspaceEvent::Proposed {
            id: ProposalId(8),
            surface: Surface::Organization,
            payload: json!({ "op": "set_name", "value": "Dead" }),
        },
    );
    peer.cmd_decline(ProposalId(8), None).expect("decline");
    wire(
        &mut peer,
        "petra",
        3,
        WorkspaceEvent::Declined { id: ProposalId(8), by: "petra".to_string(), hash: String::new() },
    );
    assert_eq!(
        peer.proposals.get(&8).expect("card").state,
        ProposalState::Rejected
    );
    // the fixture's wire ts is historic — stamp the decline fresh, or
    // the retention gate below would age the card out immediately
    peer.proposals.get_mut(&8).expect("card").declined_at = crate::now_secs();
    // a parked own decline (own-log replay raced a re-served proposal)
    peer.register_decline(11, "walter", 1_751_000_000, 0, "");
    let events = peer.open_governance_events();
    let own_declines: Vec<u64> = events
        .iter()
        .filter_map(|e| match e {
            WorkspaceEvent::Declined { id, by, .. } if by == "walter" => Some(id.0),
            _ => None,
        })
        .collect();
    assert!(own_declines.contains(&7), "the open card's own decline re-serves");
    assert!(own_declines.contains(&8), "the rejected card's own decline re-serves");
    assert!(own_declines.contains(&11), "the parked own decline re-serves");
    assert!(
        !events.iter().any(
            |e| matches!(e, WorkspaceEvent::Declined { by, .. } if by == "petra")
        ),
        "a foreign decline is never re-attested"
    );
    // a rejected card past the display retention has no convergence
    // audience — its voice leaves the batch (review 2026-08-09,
    // finding 12), so the re-serve stays bounded
    peer.proposals.get_mut(&8).expect("card").declined_at = 1;
    let aged: Vec<u64> = peer
        .open_governance_events()
        .iter()
        .filter_map(|e| match e {
            WorkspaceEvent::Declined { id, by, .. } if by == "walter" => Some(id.0),
            _ => None,
        })
        .collect();
    assert!(!aged.contains(&8), "an aged-out rejected voice stops re-serving");
    assert!(aged.contains(&7), "the open card's voice stays");
}

/// Answering a ChainRequest re-records the served Proposed envelopes
/// through the applier — that must not clobber the live card: an
/// unconditional insert wiped every collected foreign decline on the
/// SERVING node (review 2026-08-09, finding 1).
#[test]
fn serving_open_governance_keeps_the_own_cards_decliners() {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");
    let _guard = rt.enter();
    let b = Builder::new(&["petra", "walter", "dora"], 2);
    let mut peer = chain_peer_3("walter", &b);
    wire(
        &mut peer,
        "petra",
        1,
        WorkspaceEvent::Proposed {
            id: ProposalId(9),
            surface: Surface::Organization,
            payload: json!({ "op": "set_name", "value": "Kept" }),
        },
    );
    wire(
        &mut peer,
        "dora",
        1,
        WorkspaceEvent::Declined { id: ProposalId(9), by: "dora".to_string(), hash: String::new() },
    );
    peer.serve_open_governance("dora");
    assert_eq!(
        peer.proposals.get(&9).expect("card").decliners,
        vec!["dora".to_string()],
        "serving must not wipe the collected voices"
    );
}

/// A decline referencing an id far past the mint counter is garbage —
/// parking it would poison `next_id` (one u64::MAX frame froze every
/// later local mint; review 2026-08-09, finding 2).
#[test]
fn a_decline_for_an_implausible_id_is_dropped() {
    let b = Builder::new(&["petra", "walter", "dora"], 2);
    let mut peer = chain_peer_3("walter", &b);
    let before = peer.next_id;
    wire(
        &mut peer,
        "petra",
        1,
        WorkspaceEvent::Declined { id: ProposalId(u64::MAX), by: "petra".to_string(), hash: String::new() },
    );
    assert!(peer.chain.pending_declines.is_empty(), "garbage never parks");
    assert_eq!(peer.next_id, before, "and never moves the mint counter");
}

/// Decline-after-approve stays ALLOWED — it is how a proposer
/// withdraws (the auto-cosign would otherwise lock every proposal
/// open); the summary test pins the terminal effect. The view still
/// reports the own stance so frontends can gray per what the engine
/// actually refuses (approve-after-decline, re-decline).
#[test]
fn a_decline_after_the_own_approval_still_works() {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");
    let _guard = rt.enter();
    let b = Builder::new(&["petra", "walter", "dora"], 2);
    let mut peer = chain_peer_3("walter", &b);
    peer.identity_sk = b
        .keys
        .iter()
        .find(|(m, _)| m == "walter")
        .map(|(_, sk)| sk.clone());
    wire(
        &mut peer,
        "petra",
        1,
        WorkspaceEvent::Proposed {
            id: ProposalId(9),
            surface: Surface::Organization,
            payload: json!({ "op": "set_name", "value": "Erst ja" }),
        },
    );
    peer.cmd_approve(ProposalId(9), None).expect("approve signs");
    let p = peer.proposals.get(&9).cloned().expect("card");
    assert!(peer.view(9, &p).approved_by_me, "the signature is collected");
    peer.cmd_decline(ProposalId(9), None).expect("the withdrawal path stays open");
    let p = peer.proposals.get(&9).cloned().expect("card");
    let v = peer.view(9, &p);
    assert!(v.declined_by_me, "the stance the frontend grays on");
    // D2 (last vote counts): the decline RETRACTED the collected
    // signature — one member holds one stance, never both
    assert!(
        !peer
            .chain.pending_sigs
            .get(&9)
            .is_some_and(|s| s.sigs.iter().any(|a| a.member == "walter")),
        "the own signature is retracted by the decline"
    );
    assert!(!v.approved_by_me, "…and the view says so");
}

/// L3 headline: `receive_checkpoint_proposal` ran `id + 1` BEFORE any
/// guard — with overflow-checks + panic=abort in release, one hostile
/// frame from any roster peer ABORTED the process. And every wire
/// receive fn bumped the mint counter before its guards, so an
/// in-window absurd id poisoned every later local mint.
#[test]
fn implausible_wire_ids_neither_abort_nor_poison_the_mint() {
    let b = Builder::new(&["petra", "walter"], 2);
    let mut walter = chain_signer("walter", &b, b.blocks.clone());
    let before = walter.next_id;
    // the former one-frame remote abort
    walter.receive_checkpoint_proposal(u64::MAX, 0, "00", false);
    assert_eq!(walter.next_id, before, "no mint poison from the cut");
    // the surface twin
    assert!(!walter.receive_proposed(
        u64::MAX,
        Surface::Memory,
        json!({ "op": "add_note" }),
        "petra"
    ));
    assert_eq!(walter.next_id, before, "no mint poison from a proposal");
    // …and the membership twin
    walter.receive_membership_proposal(
        u64::MAX,
        MembershipOp::Restored,
        "petra",
        &b.pk("petra"),
        None,
        Vec::new(),
        None,
    );
    assert_eq!(walter.next_id, before, "no mint poison from membership");
}

/// L3: signatures collect only for ROSTER members — dedup is by the
/// free-form member string, so distinct fake names grew one Vec
/// without bound (~96 KiB of wire per entry).
#[test]
fn approvals_from_non_members_never_enter_the_pending_set() {
    let b = Builder::new(&["petra", "walter"], 2);
    let mut walter = chain_signer("walter", &b, b.blocks.clone());
    wire(
        &mut walter,
        "petra",
        1,
        WorkspaceEvent::Proposed {
            id: ProposalId(1),
            surface: Surface::Memory,
            payload: json!({ "op": "add_note", "id": 1 }),
        },
    );
    for i in 0..100u64 {
        walter.receive_approval(1, &format!("ghost{i}"), 1, "ff");
    }
    assert!(
        walter.chain.pending_sigs.get(&1).map_or(0, |p| p.sigs.len()) <= 2,
        "ghost names must not grow the set"
    );
}

/// L3: a flooding proposer crowds only ITSELF — the newest own card is
/// refused at the cap, another member's card still lands.
#[test]
fn a_wire_proposal_flood_is_bounded_per_proposer() {
    let b = Builder::new(&["petra", "walter"], 2);
    let mut walter = chain_signer("walter", &b, b.blocks.clone());
    for i in 0..200u64 {
        walter.receive_proposed(
            100 + i,
            Surface::Memory,
            json!({ "op": "add_note", "i": i }),
            "petra",
        );
    }
    let open_petra = walter
        .proposals
        .values()
        .filter(|p| p.state == ProposalState::Proposed && p.by == "petra")
        .count();
    assert_eq!(open_petra, OPEN_CARDS_PER_PROPOSER_MAX, "the cap holds");
    assert!(
        walter.receive_proposed(
            900,
            Surface::Memory,
            json!({ "op": "add_note" }),
            "walter"
        ),
        "another member's honest card still lands"
    );
}

/// L2: the DISPLAYED approval count and pills read only signatures
/// that VERIFY — a peer gossiping junk must not inflate progress or
/// paint a forged stance onto a named seat. Sealing was always safe
/// (`try_commit` filters); this pins the display.
#[test]
fn an_unverifiable_approval_is_not_displayed_as_consent() {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");
    let _guard = rt.enter();
    let b = Builder::new(&["petra", "walter"], 2);
    let mut walter = chain_signer("walter", &b, b.blocks.clone());
    let payload = json!({ "op": "add_note", "id": 1 });
    wire(
        &mut walter,
        "petra",
        1,
        WorkspaceEvent::Proposed {
            id: ProposalId(1),
            surface: Surface::Memory,
            payload: payload.clone(),
        },
    );
    // junk: parses as no valid signature over the approval bytes
    walter.receive_approval(1, "petra", 1, "deadbeef");
    assert_eq!(walter.chain_approval_count(1), 0, "junk shows no progress");
    let p = walter.proposals.get(&1).cloned().expect("card");
    let v = walter.view(1, &p);
    assert_eq!(v.approvals, 0);
    let petra_row = v
        .votes
        .iter()
        .find(|mv| mv.member == "petra")
        .map(|mv| mv.vote)
        .expect("row");
    assert_eq!(petra_row, molt_core::VoteState::Open, "no forged pill");
    // …the genuine signature counts, and the vote still seals (liveness)
    let change = ChainChange::Applied {
        proposal_id: 1,
        surface: Surface::Memory,
        payload: payload.clone(),
    };
    let bytes = approval_bytes(&b.republic_id, 1, &change);
    walter.receive_approval(1, "petra", 1, &identity_sign(b.key("petra"), &bytes));
    assert_eq!(walter.chain_approval_count(1), 1, "the genuine one displays");
    walter.chain_sign_and_gossip_approval(1);
    assert_eq!(
        walter.chain.head.as_ref().expect("head").height,
        1,
        "verification costs no liveness - the block seals"
    );
}

/// **A forged approval under THIS node's name is never re-signed.**
///
/// Review 2026-08-25 (CRITICAL): "this node approved X" was inferred
/// from the wire-collected set, which any member fills with junk under
/// any roster name. At the next re-base the node then signed X with its
/// REAL key — a threshold bypass by one insider, no human decision.
/// The decision register is local: only `cmd_approve`'s own signing
/// path writes it.
#[test]
fn a_forged_own_approval_is_not_re_signed_at_the_rebase() {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");
    let _guard = rt.enter();
    let mut b = Builder::new(&["petra", "walter", "dora"], 2);
    let mut walter = chain_signer("walter", &b, b.blocks.clone());
    let hostile = json!({ "op": "add_note", "id": 1 });
    wire(
        &mut walter,
        "petra",
        1,
        WorkspaceEvent::Proposed {
            id: ProposalId(1),
            surface: Surface::Memory,
            payload: hostile.clone(),
        },
    );
    // petra gossips a junk approval UNDER WALTER'S NAME
    walter.receive_approval(1, "walter", 1, "deadbeef");
    // an unrelated block seals at height 1 (petra + dora) — the re-base
    // sweeps every pending set at the old height
    wire(
        &mut walter,
        "petra",
        2,
        WorkspaceEvent::Proposed {
            id: ProposalId(2),
            surface: Surface::Memory,
            payload: json!({ "op": "add_note", "id": 2 }),
        },
    );
    b.commit_applied(2, &["petra", "dora"]);
    walter.receive_block(b.blocks[1].clone());
    assert_eq!(walter.chain.head.as_ref().expect("head").height, 1);
    let mine = walter
        .chain.pending_sigs
        .get(&1)
        .is_some_and(|p| p.sigs.iter().any(|a| a.member == "walter"));
    assert!(!mine, "walter never decided on #1 - the re-base must not sign it");
    assert_eq!(walter.chain_approval_count(1), 0, "no forged progress");
}

/// **A retracted approval is not re-signed at the re-base.** D2: a
/// decline retracts this member's signature; the decision register
/// must forget it too, or the next block puts the signature straight
/// back while the member is listed as a decliner.
#[test]
fn a_declined_own_approval_is_not_re_signed_at_the_rebase() {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");
    let _guard = rt.enter();
    let mut b = Builder::new(&["petra", "walter", "dora", "eve", "finn"], 3);
    let mut walter = chain_signer("walter", &b, b.blocks.clone());
    wire(
        &mut walter,
        "petra",
        1,
        WorkspaceEvent::Proposed {
            id: ProposalId(1),
            surface: Surface::Memory,
            payload: json!({ "op": "add_note", "id": 1 }),
        },
    );
    walter.cmd_approve(ProposalId(1), None).expect("walter approves");
    assert!(walter.chain.own_approvals.contains_key(&1));
    walter.cmd_decline(ProposalId(1), None).expect("…then retracts");
    assert!(!walter.chain.own_approvals.contains_key(&1), "the register forgets");
    wire(
        &mut walter,
        "petra",
        2,
        WorkspaceEvent::Proposed {
            id: ProposalId(2),
            surface: Surface::Memory,
            payload: json!({ "op": "add_note", "id": 2 }),
        },
    );
    b.commit_applied(2, &["petra", "dora", "eve"]);
    walter.receive_block(b.blocks[1].clone());
    let mine = walter
        .chain.pending_sigs
        .get(&1)
        .is_some_and(|p| p.sigs.iter().any(|a| a.member == "walter"));
    assert!(!mine, "a retracted approval must not come back at the re-base");
    assert_eq!(walter.chain_approval_count(1), 0);
}

/// The decision register is ephemeral; an own `Approved` replayed from
/// the log (a restart) rebuilds it, an own `Declined` clears it.
#[test]
fn the_own_log_rebuilds_the_decision_register() {
    let b = Builder::new(&["petra", "walter", "dora"], 2);
    let mut walter = chain_peer("walter", &b, b.blocks.clone());
    walter.apply(&molt_core::EventEnvelope {
        prev_seq: 0,
        seq: 1,
        ts: 1,
        by: "petra".to_string(),
        body: WorkspaceEvent::Proposed {
            id: ProposalId(1),
            surface: Surface::Memory,
            payload: json!({ "op": "add_note", "id": 1 }),
        },
    });
    walter.apply(&molt_core::EventEnvelope {
        prev_seq: 0,
        seq: 2,
        ts: 2,
        by: "walter".to_string(),
        body: WorkspaceEvent::Approved {
            id: ProposalId(1),
            by: "walter".to_string(),
            height: 1,
            sig: "irrelevant-for-the-register".to_string(),
        },
    });
    assert!(walter.chain.own_approvals.contains_key(&1), "an own Approved rebuilds it");
    walter.apply(&molt_core::EventEnvelope {
        prev_seq: 0,
        seq: 3,
        ts: 3,
        by: "walter".to_string(),
        body: WorkspaceEvent::Declined {
            id: ProposalId(1),
            by: "walter".to_string(),
            hash: String::new(),
        },
    });
    assert!(!walter.chain.own_approvals.contains_key(&1), "an own Declined clears it");
}

/// **Junk never evicts a verified signature.** "Latest wins" let one
/// insider replace every member's genuine approval with garbage at the
/// same height — a vote that never reaches m anywhere (review
/// 2026-08-25, HIGH).
#[test]
fn junk_does_not_evict_a_verified_signature() {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");
    let _guard = rt.enter();
    let b = Builder::new(&["petra", "walter", "dora"], 2);
    let mut walter = chain_signer("walter", &b, b.blocks.clone());
    let payload = json!({ "op": "add_note", "id": 1 });
    wire(
        &mut walter,
        "petra",
        1,
        WorkspaceEvent::Proposed {
            id: ProposalId(1),
            surface: Surface::Memory,
            payload: payload.clone(),
        },
    );
    let change = ChainChange::Applied {
        proposal_id: 1,
        surface: Surface::Memory,
        payload,
    };
    let bytes = approval_bytes(&b.republic_id, 1, &change);
    let genuine = identity_sign(b.key("petra"), &bytes);
    walter.receive_approval(1, "petra", 1, &genuine);
    assert_eq!(walter.chain_approval_count(1), 1);
    // dora (or anyone) gossips junk under petra's name at the same height
    walter.receive_approval(1, "petra", 1, "deadbeef");
    assert_eq!(walter.chain_approval_count(1), 1, "the genuine one stands");
    let kept = walter
        .chain.pending_sigs
        .get(&1)
        .and_then(|p| p.sigs.iter().find(|a| a.member == "petra"))
        .map(|a| a.sig.clone());
    assert_eq!(kept.as_deref(), Some(genuine.as_str()));
}

/// L2 liveness twin: an approval that OUTRAN its card is collected but
/// not displayed, and becomes displayable the moment the card lands —
/// the naive drop-on-unverifiable fix would wedge gossip ordering.
#[test]
fn an_approval_that_outran_its_card_counts_once_the_card_lands() {
    let b = Builder::new(&["petra", "walter", "dora"], 2);
    let mut walter = chain_signer("walter", &b, b.blocks.clone());
    let payload = json!({ "op": "set_name", "value": "Early" });
    let change = ChainChange::Applied {
        proposal_id: 1,
        surface: Surface::Organization,
        payload: payload.clone(),
    };
    let bytes = approval_bytes(&b.republic_id, 1, &change);
    walter.receive_approval(1, "petra", 1, &identity_sign(b.key("petra"), &bytes));
    assert_eq!(
        walter.chain_approval_count(1),
        0,
        "not verifiable yet - the card has not landed"
    );
    wire(
        &mut walter,
        "petra",
        1,
        WorkspaceEvent::Proposed {
            id: ProposalId(1),
            surface: Surface::Organization,
            payload,
        },
    );
    assert_eq!(
        walter.chain_approval_count(1),
        1,
        "the card landed - the collected signature displays"
    );
}

/// D2: `try_commit` excludes CURRENT decliners — a stale re-served
/// signature of a member whose standing decline this node holds must
/// not count toward m, or a majority-declined proposal seals on
/// whichever node collected the leftovers.
#[test]
fn a_current_decliners_stale_signature_does_not_seal() {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");
    let _guard = rt.enter();
    let b = Builder::new(&["petra", "walter", "dora"], 2);
    let mut walter = chain_signer("walter", &b, b.blocks.clone());
    let payload = json!({ "op": "set_name", "value": "Contested" });
    wire(
        &mut walter,
        "petra",
        1,
        WorkspaceEvent::Proposed {
            id: ProposalId(1),
            surface: Surface::Organization,
            payload: payload.clone(),
        },
    );
    // dora's decline stands…
    wire(
        &mut walter,
        "dora",
        1,
        WorkspaceEvent::Declined { id: ProposalId(1), by: "dora".to_string(), hash: String::new() },
    );
    // …then her STALE signature arrives (re-served by a peer that
    // missed the decline) and collects
    let change = ChainChange::Applied {
        proposal_id: 1,
        surface: Surface::Organization,
        payload: payload.clone(),
    };
    let bytes = approval_bytes(&b.republic_id, 1, &change);
    let dora_sig = identity_sign(b.key("dora"), &bytes);
    walter.receive_approval(1, "dora", 1, &dora_sig);
    // walter co-signs: 2 collected — but dora is a CURRENT decliner
    walter.chain_sign_and_gossip_approval(1);
    assert_eq!(
        walter.chain.head.as_ref().expect("head").height,
        0,
        "no block seals while a counted signer's decline stands"
    );
    assert!(
        matches!(walter.proposals.get(&1), Some(p) if p.state == ProposalState::Proposed),
        "the card stays open"
    );
}

/// D2 (last vote counts, decided 2026-08-16): approving over the own
/// standing decline RETRACTS the decline — the newest stance wins,
/// mirroring the decline's signature retraction. One member, one
/// stance, changeable until the vote seals.
#[test]
fn an_approve_retracts_the_standing_own_decline() {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");
    let _guard = rt.enter();
    let b = Builder::new(&["petra", "walter", "dora"], 2);
    let mut peer = chain_peer_3("walter", &b);
    wire(
        &mut peer,
        "petra",
        1,
        WorkspaceEvent::Proposed {
            id: ProposalId(9),
            surface: Surface::Organization,
            payload: json!({ "op": "set_name", "value": "Beides?" }),
        },
    );
    peer.identity_sk = b
        .keys
        .iter()
        .find(|(m, _)| m == "walter")
        .map(|(_, sk)| sk.clone());
    peer.cmd_decline(ProposalId(9), None).expect("decline");
    peer.cmd_approve(ProposalId(9), None).expect("the newest stance wins");
    let p = peer.proposals.get(&9).cloned().expect("card");
    let v = peer.view(9, &p);
    assert!(!v.declined_by_me, "the decline is retracted");
    assert!(v.approved_by_me, "…and the approval stands");
    assert!(
        !p.decliners.iter().any(|d| d == "walter"),
        "the decliner list no longer names the member"
    );
}

/// An APPLIED card keeps naming its voters: the sealed block carries
/// the signatures (the ephemeral collection is cleared at commit), so
/// the view reads them from the chain — live incident 2026-08-09,
/// defect 7: the applied history showed "0 approvals, every pill open".
#[test]
fn an_over_subscribed_voter_still_reads_approved_on_the_applied_card() {
    // D6: try_commit seals only the m lowest-named signatures (chain
    // truth), but a voter whose signature fell off the block must not
    // read Open on a vote they cast — the collected set survives as
    // record-side DISPLAY data at the seal.
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");
    let _guard = rt.enter();
    let mut b = Builder::new(&["petra", "walter", "dora"], 2);
    let mut peer = chain_signer("walter", &b, b.blocks.clone());
    wire(
        &mut peer,
        "petra",
        1,
        WorkspaceEvent::Proposed {
            id: ProposalId(1),
            surface: Surface::Memory,
            payload: json!({ "op": "add_note", "id": 1 }),
        },
    );
    peer.cmd_approve(ProposalId(1), None).expect("walter signs - 1 of 2 locally");
    // the block seals from the other side, signed by petra and dora
    b.commit_applied(1, &["petra", "dora"]);
    peer.receive_block(b.blocks[1].clone());
    let p = peer.proposals.get(&1).cloned().expect("card");
    assert_eq!(p.state, ProposalState::Applied);
    let v = peer.view(1, &p);
    assert_eq!(v.approvals, 2, "the chain-proven count stays the block's");
    assert!(v.approved_by_me, "walter cast a vote and must see it");
    let walter_row = v
        .votes
        .iter()
        .find(|mv| mv.member == "walter")
        .map(|mv| mv.vote)
        .expect("roster row");
    assert_eq!(
        walter_row,
        molt_core::VoteState::Approved,
        "the over-subscribed voter's pill"
    );
    // a post-seal approval must feed the display, never resurrect the
    // ephemeral collection on a terminal card
    wire(
        &mut peer,
        "dora",
        1,
        WorkspaceEvent::Approved {
            id: ProposalId(1),
            by: "dora".to_string(),
            height: 1,
            sig: "ff".to_string(),
        },
    );
    assert!(
        !peer.chain.pending_sigs.contains_key(&1),
        "a terminal card collects no pending signatures"
    );
}

#[test]
fn an_applied_card_reports_the_block_signers() {
    let mut b = Builder::new(&["petra", "walter", "dora"], 2);
    let mut peer = chain_peer_3("walter", &b);
    // the card arrives as gossip; the sealed block (signed by petra and
    // dora) commits it — walter himself never collected a signature
    wire(
        &mut peer,
        "petra",
        1,
        WorkspaceEvent::Proposed {
            id: ProposalId(1),
            surface: Surface::Memory,
            payload: json!({ "op": "add_note", "id": 1 }),
        },
    );
    b.commit_applied(1, &["petra", "dora"]);
    peer.receive_block(b.blocks[1].clone());
    let p = peer.proposals.get(&1).cloned().expect("card");
    assert_eq!(p.state, ProposalState::Applied);
    let v = peer.view(1, &p);
    assert_eq!(v.approvals, 2, "the block's signature count");
    let vote_of = |m: &str| {
        v.votes
            .iter()
            .find(|mv| mv.member == m)
            .map(|mv| mv.vote)
            .expect("roster row")
    };
    assert_eq!(vote_of("petra"), molt_core::VoteState::Approved);
    assert_eq!(vote_of("dora"), molt_core::VoteState::Approved);
    assert_eq!(vote_of("walter"), molt_core::VoteState::Open);
    assert!(!v.approved_by_me, "walter did not sign");
    // the read contract serves the applied proposals too (the Accepted
    // table renders from the snapshot, co-equal for every frontend)
    let snap = peer.snapshot(Surface::Memory, None, None);
    assert_eq!(snap.accepted.len(), 1, "the applied card is in the snapshot");
    assert_eq!(snap.accepted[0].id, ProposalId(1));
    assert_eq!(snap.accepted[0].approvals, 2, "with its block-sourced voters");
}

/// **G17 (2026-09-06): a terminal card keeps the votes it had.** The
/// collected signatures are ephemeral bookkeeping — dropped at the
/// decision, swept at the next re-base — and the vote table was rebuilt
/// from them, so every negatively decided card read `open` for everyone,
/// the proposer included. A post-mortem could no longer see who voted
/// how. Each terminal transition stashes the voter set now (D6), and the
/// table reads from the stash once the card is terminal.
#[test]
fn a_withdrawn_card_keeps_the_votes_it_had() {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");
    let _guard = rt.enter();
    let b = Builder::new(&["petra", "walter", "dora"], 2);
    let mut walter = chain_peer_3("walter", &b);
    walter.identity_sk = Some(b.key("walter").clone());
    let id = match walter
        .cmd_propose(Surface::Memory, json!({ "op": "add_note", "title": "mine" }))
        .expect("propose")
    {
        Reply::Proposed { id, .. } => id,
        other => panic!("unexpected reply {other:?}"),
    };
    walter.cmd_withdraw(id, None).expect("withdraw");
    let p = walter.proposals.get(&id.0).cloned().expect("card");
    assert_eq!(p.state, ProposalState::Rejected);
    let v = walter.view(id.0, &p);
    let vote_of = |m: &str| {
        v.votes
            .iter()
            .find(|mv| mv.member == m)
            .map(|mv| mv.vote)
            .expect("roster row")
    };
    assert_eq!(
        vote_of("walter"),
        molt_core::VoteState::Approved,
        "the proposer's own vote survives the pull-back"
    );
    assert_eq!(vote_of("petra"), molt_core::VoteState::Open);
    assert!(v.approved_by_me, "the withdrawing proposer had voted");
    assert_eq!(v.approvals, 1, "the count freezes with the table");
}

/// The rejected twin of the withdraw case, and the one the field
/// measured (G17): the re-base at the NEXT block sweeps the stale
/// signatures, so even a card whose collection survived its own decision
/// read `open` moments later.
#[test]
fn a_rejected_card_keeps_the_votes_it_had() {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");
    let _guard = rt.enter();
    let mut b = Builder::new(&["petra", "walter", "dora"], 2);
    let mut walter = chain_peer_3("walter", &b);
    walter.identity_sk = Some(b.key("walter").clone());
    let id = match walter
        .cmd_propose(Surface::Organization, json!({ "op": "set_name", "value": "Mine" }))
        .expect("propose")
    {
        Reply::Proposed { id, .. } => id,
        other => panic!("unexpected reply {other:?}"),
    };
    // 2 > n − m = 1: two declines are terminal
    for (seq, who) in [(1, "petra"), (1, "dora")] {
        wire(
            &mut walter,
            who,
            seq,
            WorkspaceEvent::Declined {
                id,
                by: who.to_string(),
                hash: String::new(),
            },
        );
    }
    assert_eq!(
        walter.proposals.get(&id.0).map(|p| p.state),
        Some(ProposalState::Rejected)
    );
    // …and the next block re-bases every collected signature away
    b.commit_applied(77, &["petra", "dora"]);
    walter.receive_block(b.blocks[1].clone());

    let p = walter.proposals.get(&id.0).cloned().expect("card");
    let v = walter.view(id.0, &p);
    let vote_of = |m: &str| {
        v.votes
            .iter()
            .find(|mv| mv.member == m)
            .map(|mv| mv.vote)
            .expect("roster row")
    };
    assert_eq!(
        vote_of("walter"),
        molt_core::VoteState::Approved,
        "the proposer's own vote survives the rejection"
    );
    assert_eq!(vote_of("petra"), molt_core::VoteState::Declined);
    assert_eq!(vote_of("dora"), molt_core::VoteState::Declined);
    assert_eq!(v.approvals, 1, "the count freezes with the table");
}

/// The third negative end state: a pending wiki patch the moved base
/// retired. Its voters are display data like every other terminal
/// card's.
#[test]
fn a_superseded_card_keeps_the_votes_it_had() {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");
    let _guard = rt.enter();
    let mut b = Builder::new(&["petra", "walter"], 2);
    b.commit_wiki(1, "a.md", "A", &["petra", "walter"]);
    let mut walter = chain_signer("walter", &b, b.blocks.clone());
    let edit_aa = "diff --git a/a.md b/a.md\n--- a/a.md\n+++ b/a.md\n@@ -1,1 +1,1 @@\n-A\n+AA\n";
    walter.receive_proposed(
        11,
        Surface::Memory,
        json!({ "op": "wiki_patch", "summary": "~1", "value": edit_aa }),
        "petra",
    );
    walter.cmd_approve(ProposalId(11), None).expect("walter signs - 1 of 2");
    // the base moves under the pending patch: the same line, another value
    let edit_ab = "diff --git a/a.md b/a.md\n--- a/a.md\n+++ b/a.md\n@@ -1,1 +1,1 @@\n-A\n+B\n";
    let height = u64::try_from(b.blocks.len()).expect("small chain");
    let block = b.seal(
        height,
        ChainChange::Applied {
            proposal_id: 12,
            surface: Surface::Memory,
            payload: json!({ "op": "wiki_patch", "summary": "~1", "value": edit_ab }),
        },
        &["petra", "walter"],
    );
    b.push(block.clone());
    walter.receive_block(block);

    let p = walter.proposals.get(&11).cloned().expect("card");
    assert!(p.superseded, "the stale patch retired");
    let v = walter.view(11, &p);
    assert_eq!(
        v.votes
            .iter()
            .find(|mv| mv.member == "walter")
            .map(|mv| mv.vote)
            .expect("roster row"),
        molt_core::VoteState::Approved,
        "the vote stood when the base moved"
    );
    assert!(v.approved_by_me);
}

/// **The `seen` trap.** Once a checkpoint drops the history below the cut,
/// the double-apply guard can no longer be read off `self.chain.blocks`: the
/// blocks carrying those proposal ids are gone. It has to come from the
/// blob's `consumed_ids` — which is exactly what a walk state carried
/// across the prune, or rebuilt from the surviving blocks, gets wrong.
///
/// `verify_suffix_chain` seeds it correctly today
/// (`a_suffix_chain_bootstraps_from_a_checkpoint`), and this is the
/// ENGINE-level twin: the guard must survive the prune on a live holder,
/// which is the property an incremental verifier has to preserve.
#[test]
fn an_id_consumed_below_the_cut_cannot_replay_on_a_pruned_holder() {
    let mut b = Builder::new(&["petra", "walter"], 2);
    b.commit_applied(1, &["petra", "walter"]);
    b.commit_applied(2, &["petra", "walter"]);
    let pre_cut = b.blocks.clone();
    let blob = checkpoint_state(&b.blocks, 2).expect("state@2");
    let anchor = b.seal(
        3,
        ChainChange::Checkpoint {
            upto: 2,
            state_hash: checkpoint_state_hash(&blob),
        },
        &["petra", "walter"],
    );
    b.push(anchor.clone());

    let mut peer = chain_peer("walter", &b, pre_cut);
    peer.receive_block(anchor);
    assert!(peer.chain.checkpoint_blob.is_some(), "the cut sealed and anchored");
    assert_eq!(peer.chain.blocks.len(), 1, "history below the cut is dropped");
    assert_eq!(peer.chain.head.as_ref().expect("head").height, 3);

    // proposal 1 was consumed at height 1 — a block this holder no longer
    // has. Re-offering it must still be refused.
    b.commit_applied(1, &["petra", "walter"]);
    let replay = b.blocks.last().expect("the replay block").clone();
    assert_eq!(replay.height, 4, "the replay sits on top of the anchor");
    peer.receive_block(replay);
    assert_eq!(
        peer.chain.head.as_ref().expect("head").height,
        3,
        "an id consumed below the cut cannot re-apply after the prune"
    );
    assert_eq!(peer.chain.blocks.len(), 1, "the refused block is not retained");

    // …while a FRESH id on the same suffix still extends it, so the test
    // cannot pass by the holder having stopped accepting anything
    b.blocks.pop();
    b.head_hash = block_hash(&b.republic_id, &peer.chain.blocks[0]);
    b.commit_applied(9, &["petra", "walter"]);
    peer.receive_block(b.blocks.last().expect("fresh block").clone());
    assert_eq!(
        peer.chain.head.as_ref().expect("head").height,
        4,
        "a fresh id extends the pruned holder"
    );
}

/// A **refused** block must leave the walk byte-identical, because the
/// walk is now cached across calls.
///
/// The order inside `verify_next` is what makes this sharp: the
/// double-apply guard is consulted BEFORE the signatures are checked. An
/// implementation that recorded the id while checking would let one
/// unsigned block burn a proposal id forever — this holder would then
/// refuse a block every other node accepts, which is a fork produced by
/// bookkeeping alone.
#[test]
fn a_refused_block_does_not_poison_the_walk() {
    let mut b = Builder::new(&["petra", "walter"], 2);
    let genesis = b.blocks.clone();
    let mut peer = chain_peer("walter", &b, genesis);

    // a well-formed block for proposal 7, signed by ONE of two — refused
    // at the threshold, but only after the guard has seen the id
    let change = ChainChange::Applied {
        proposal_id: 7,
        surface: Surface::Memory,
        payload: json!({ "op": "add_note", "id": 7 }),
    };
    peer.receive_block(b.seal(1, change, &["petra"]));
    assert_eq!(
        peer.chain.head.as_ref().expect("head").height,
        0,
        "a below-threshold block is refused"
    );

    // …and the legitimate block for the SAME proposal still lands
    b.commit_applied(7, &["petra", "walter"]);
    peer.receive_block(b.blocks[1].clone());
    assert_eq!(
        peer.chain.head.as_ref().expect("head").height,
        1,
        "a refused block must not burn its proposal id"
    );
}

/// Extending incrementally must equal verifying from the anchor — at
/// EVERY prefix, not just the end. The cached walk is only sound while
/// that holds, and it is the property a second implementation would
/// silently drift from.
#[test]
fn incremental_extension_equals_full_verification_at_every_prefix() {
    let b = grown_chain(12);
    let mut peer = chain_peer("walter", &b, b.blocks[..1].to_vec());
    for (i, block) in b.blocks[1..].iter().enumerate() {
        peer.receive_block(block.clone());
        let full = verify_chain(&b.blocks[..=i + 1]).expect("the prefix verifies in full");
        let cached = peer.chain.head.as_ref().expect("head");
        assert_eq!(cached.height, full.height);
        assert_eq!(cached.hash, full.hash, "prefix {} diverged", i + 1);
        assert_eq!(cached.identities, full.identities);
        assert!(
            peer.chain.walk
                .as_ref()
                .expect("the walk is kept")
                .describes(&peer.chain.blocks, peer.chain.checkpoint_blob.as_ref()),
            "the cached walk must describe the chain it was built on"
        );
    }
}

/// WP2 pin: the catch-up re-gossip relies on the receive side being
/// idempotent — a duplicated `Proposed` stays ONE pending entry, a
/// duplicated `Approved` stays ONE signature per member, and neither
/// resurrects a proposal whose block already committed.
#[test]
fn regossiped_proposals_and_approvals_are_idempotent() {
    let b = Builder::new(&["petra", "walter", "dora"], 2);
    let mut walter = chain_signer("walter", &b, b.blocks.clone());
    let payload = json!({ "op": "add_note", "title": "minutes" });

    // a re-gossiped Proposed lands once
    walter.receive_proposed(1, Surface::Memory, payload.clone(), "peer");
    walter.receive_proposed(1, Surface::Memory, payload.clone(), "peer");
    let pending: Vec<_> = walter
        .proposals
        .iter()
        .filter(|(_, p)| p.state == ProposalState::Proposed)
        .collect();
    assert_eq!(pending.len(), 1, "one entry, not two");

    // a re-gossiped Approved lands as ONE signature for that member
    let change = ChainChange::Applied {
        proposal_id: 1,
        surface: Surface::Memory,
        payload: payload.clone(),
    };
    let bytes = approval_bytes(&b.republic_id, 1, &change);
    let petra_sig = identity_sign(b.key("petra"), &bytes);
    walter.receive_approval(1, "petra", 1, &petra_sig);
    walter.receive_approval(1, "petra", 1, &petra_sig);
    let sigs = &walter.chain.pending_sigs.get(&1).expect("pending set").sigs;
    assert_eq!(sigs.len(), 1, "one signature per member: {sigs:?}");

    // walter co-signs — the block seals at 2-of-3
    walter.chain_sign_and_gossip_approval(1);
    assert_eq!(walter.chain.head.as_ref().expect("head").height, 1);
    assert!(
        matches!(walter.proposals.get(&1), Some(p) if p.state == ProposalState::Applied),
        "the proposal committed"
    );

    // LATE re-gossip (another answering peer) must not resurrect it
    walter.receive_proposed(1, Surface::Memory, payload, "peer");
    walter.receive_approval(1, "petra", 1, &petra_sig);
    assert!(
        matches!(walter.proposals.get(&1), Some(p) if p.state == ProposalState::Applied),
        "a committed proposal stays committed"
    );
    assert_eq!(
        walter.chain.head.as_ref().expect("head").height,
        1,
        "no second block for the same proposal"
    );
}

/// WP2: whoever answers a `ChainRequest` also re-serves the OPEN
/// governance state — per open proposal a regular `Proposed` plus the
/// already-collected `Approved` signatures (verbatim, position-bound —
/// nothing is re-signed). A reopened member replays those through its
/// normal receive arms and can then co-sign; the block seals at m.
#[test]
fn a_catchup_answer_reserves_open_governance() {
    let b = Builder::new(&["petra", "walter"], 2);
    let mut petra = chain_signer("petra", &b, b.blocks.clone());
    let payload = json!({ "op": "add_note", "title": "minutes" });
    petra
        .cmd_propose(Surface::Memory, payload.clone())
        .expect("petra proposes");

    // what petra's catch-up answer re-gossips: the open proposal and
    // her own collected co-signature
    let bodies = petra.open_governance_events();
    let (mut saw_proposed, mut relayed_sig) = (false, None);
    for body in &bodies {
        match body {
            WorkspaceEvent::Proposed { id, surface, payload: p } => {
                assert_eq!((id.0, *surface), (1, Surface::Memory));
                assert_eq!(p, &payload, "the payload rides unchanged");
                saw_proposed = true;
            }
            WorkspaceEvent::Approved { id, by, height, sig } => {
                assert_eq!((id.0, by.as_str(), *height), (1, "petra", 1));
                relayed_sig = Some(sig.clone());
            }
            other => panic!("unexpected re-gossip event: {other:?}"),
        }
    }
    assert!(saw_proposed, "the open proposal is re-served");
    let relayed_sig = relayed_sig.expect("petra's collected signature is re-served");

    // walter — the reopened member: RAM lost the gossip, the chain has
    // only the genesis. The re-gossip restores proposal + count, then
    // his own co-signature seals the block (2-of-2).
    let mut walter = chain_signer("walter", &b, b.blocks.clone());
    walter.receive_proposed(1, Surface::Memory, payload, "peer");
    walter.receive_approval(1, "petra", 1, &relayed_sig);
    assert_eq!(
        walter.chain.pending_sigs.get(&1).map(|s| s.sigs.len()),
        Some(1),
        "the reopened member sees the collected approval count"
    );
    walter.chain_sign_and_gossip_approval(1);
    assert_eq!(
        walter.chain.head.as_ref().expect("head").height,
        1,
        "the recovered proposal is fully approvable - the block seals"
    );
}

/// A DECIDED vote appends its summary to its discussion (story
/// 2026-08-09): the SEALER posts one System message into the patch
/// channel — so "Discussion" on an accepted vote says what exactly was
/// decided, and the notice replicates like any chat message instead of
/// being minted once per node.
#[test]
fn a_sealed_vote_appends_its_summary_to_the_discussion() {
    let pool = vec!["wss://relay.one".to_string()];
    let b = Builder::new_on_relays(&["petra", "walter"], 2, pool);
    let mut walter = chain_signer("walter", &b, b.blocks.clone());
    let mut petra = chain_signer("petra", &b, b.blocks.clone());
    walter
        .cmd_propose(
            Surface::Organization,
            serde_json::json!({
                "op": "set_relays",
                "value": "wss://relay.one wss://relay.three.example",
            }),
        )
        .expect("proposes");
    let (id, surface, payload) = {
        let (id, rec) = walter.proposals.iter().next().expect("open proposal");
        (*id, rec.surface, rec.payload.clone())
    };
    petra.receive_proposed(id, surface, payload, "peer");
    let walter_sig = walter
        .chain.pending_sigs
        .get(&id)
        .expect("walter's pending set")
        .sigs
        .iter()
        .find(|a| a.member == "walter")
        .expect("walter signed")
        .sig
        .clone();
    petra.receive_approval(id, "walter", 1, &walter_sig);
    petra.chain_sign_and_gossip_approval(id);
    assert_eq!(petra.chain.head.as_ref().expect("head").height, 1, "sealed at m");
    // the SEALER's log carries the summary, in the vote's own channel
    let sum = petra
        .chat_visible()
        .find(|m| {
            m.kind == molt_core::ChatKind::System
                && matches!(&m.channel, molt_core::ChannelRef::Patch { id: p } if p.0 == id)
        })
        .expect("the sealed vote posts its summary into the discussion")
        .clone();
    assert!(
        sum.body.contains('✓') && sum.body.contains("relay.three.example"),
        "the summary names the outcome and the decided content: {}",
        sum.body
    );
    // …and the proposer does NOT mint its own copy (it receives the
    // sealer's message over the wire like any chat)
    assert!(
        walter.chat_visible().all(|m| m.kind != molt_core::ChatKind::System),
        "only the sealer appends"
    );
}

/// **A2 (2026-09-06): the tipping seat's reason rides with its vote.** At
/// m of n the second signature seals in the same command, so a note
/// posted after the vote would have raced the decision (G2). `approve
/// {note}` posts it FIRST: the reason stands above the decision marker.
#[test]
fn a_tipping_approval_posts_its_note_before_the_decision() {
    let b = Builder::new(&["petra", "walter"], 2);
    let mut walter = chain_signer("walter", &b, b.blocks.clone());
    let mut petra = chain_signer("petra", &b, b.blocks.clone());
    walter
        .cmd_propose(Surface::Memory, json!({ "op": "add_note", "title": "minutes" }))
        .expect("proposes");
    let (id, surface, payload) = {
        let (id, rec) = walter.proposals.iter().next().expect("open proposal");
        (*id, rec.surface, rec.payload.clone())
    };
    petra.receive_proposed(id, surface, payload, "walter");
    let walter_sig = walter
        .chain.pending_sigs
        .get(&id)
        .expect("walter's pending set")
        .sigs
        .iter()
        .find(|a| a.member == "walter")
        .expect("walter signed")
        .sig
        .clone();
    petra.receive_approval(id, "walter", 1, &walter_sig);
    // petra's approval is the tipping one — it seals inside this command
    petra
        .cmd_approve(ProposalId(id), Some("  read the sources - correct  ".to_string()))
        .expect("approves");
    assert_eq!(petra.chain.head.as_ref().expect("head").height, 1, "sealed at m");
    let lines: Vec<(molt_core::ChatKind, String)> = petra
        .chat_visible()
        .filter(|m| matches!(&m.channel, molt_core::ChannelRef::Patch { id: p } if p.0 == id))
        .map(|m| (m.kind, m.body.clone()))
        .collect();
    assert_eq!(lines.len(), 2, "the note and the decision summary: {lines:?}");
    assert_eq!(
        lines[0],
        (molt_core::ChatKind::User, "read the sources - correct".to_string()),
        "the reason is the seat's own message, trimmed, and it comes first"
    );
    assert_eq!(lines[1].0, molt_core::ChatKind::System);
    assert!(lines[1].1.contains('\u{2713}'), "the decision marker follows: {lines:?}");
}

/// The negative outcome gets the same treatment: the decline that makes
/// approval unreachable posts the summary, naming the decliner.
#[test]
fn a_terminal_decline_appends_its_summary_to_the_discussion() {
    let pool = vec!["wss://relay.one".to_string()];
    let b = Builder::new_on_relays(&["petra", "walter"], 2, pool);
    let mut walter = chain_signer("walter", &b, b.blocks.clone());
    let id = match walter
        .cmd_propose(
            Surface::Organization,
            serde_json::json!({ "op": "set_name", "value": "NewName" }),
        )
        .expect("proposes")
    {
        Reply::Proposed { id, .. } => id,
        other => panic!("unexpected reply {other:?}"),
    };
    // n = 2, m = 2: one decline makes the threshold unreachable
    walter.cmd_decline(id, None).expect("declines");
    let sum = walter
        .chat_visible()
        .find(|m| {
            m.kind == molt_core::ChatKind::System
                && matches!(&m.channel, molt_core::ChannelRef::Patch { id: p } if *p == id)
        })
        .expect("the terminal decline posts its summary")
        .clone();
    assert!(
        sum.body.contains('⊘')
            && sum.body.contains("walter")
            && sum.body.contains("NewName"),
        "the summary names the outcome, the decliner and the content: {}",
        sum.body
    );
}

/// A1 (mcp_agent_friction_fixes.md): the id space is interleaved by roster
/// position - seat k of n mints only ids ≡ k+1 (mod n) - so seats minting
/// inside one propagation window can never collide, and a foreign id only
/// ever moves the mint counter UP.
#[test]
fn seats_mint_disjoint_proposal_ids() {
    let b = Builder::new(&["petra", "walter", "dora"], 2);
    let seat = |name: &str| {
        let mut s = chain_peer_3(name, &b);
        s.identity_sk = Some(b.key(name).clone());
        s
    };
    let (mut dora, mut petra, mut walter) = (seat("dora"), seat("petra"), seat("walter"));
    let mint = |st: &mut crate::State, title: &str| match st
        .cmd_propose(Surface::Memory, json!({ "op": "add_note", "title": title }))
        .expect("proposes")
    {
        Reply::Proposed { id, .. } => id.0,
        other => panic!("unexpected reply {other:?}"),
    };
    // sorted roster: dora, petra, walter - two rounds without any gossip
    assert_eq!((mint(&mut dora, "d1"), mint(&mut petra, "p1"), mint(&mut walter, "w1")), (1, 2, 3));
    assert_eq!((mint(&mut dora, "d2"), mint(&mut petra, "p2"), mint(&mut walter, "w2")), (4, 5, 6));
    // the gossip lands late: walter learns of 1, 2, 4 and 5 after minting 6
    for (seq, (from, id, title)) in [("dora", 1, "d1"), ("petra", 2, "p1"), ("dora", 4, "d2"), ("petra", 5, "p2")]
        .into_iter()
        .enumerate()
    {
        wire(
            &mut walter,
            from,
            u64::try_from(seq + 1).expect("small"),
            WorkspaceEvent::Proposed {
                id: ProposalId(id),
                surface: Surface::Memory,
                payload: json!({ "op": "add_note", "title": title }),
            },
        );
    }
    assert_eq!(walter.proposals.len(), 6, "six distinct cards, nothing absorbed");
    assert_eq!(mint(&mut walter, "w3"), 9, "the next mint stays in walter's class, above everything seen");
}

/// A1 guard: a foreign `Proposed` whose id this node already holds with
/// ANOTHER payload is a collision - refused and remembered, never absorbed
/// as a duplicate. The same payload under another name is the WP2 re-serve
/// and stays a silent dedup.
#[test]
fn a_taken_id_with_another_payload_is_a_refused_collision() {
    let b = Builder::new(&["petra", "walter"], 2);
    let mut walter = chain_peer("walter", &b, b.blocks.clone());
    let a = json!({ "op": "add_note", "title": "a" });
    assert!(walter.receive_proposed(7, Surface::Memory, a.clone(), "petra"));
    assert!(!walter.receive_proposed(7, Surface::Memory, a.clone(), "walter"), "re-serve dedups");
    assert!(walter.chain.id_collisions.is_empty(), "a dedup is not a collision");
    assert!(!walter.receive_proposed(7, Surface::Memory, json!({ "op": "add_note", "title": "b" }), "dora"));
    assert_eq!(walter.proposals[&7].payload, a, "the first card stands");
    assert_eq!(walter.chain.id_collisions.get(&7).map(String::as_str), Some("dora"));
}

/// A1 guard: a sealed block names an id, and the id names THIS node's own
/// open card with a different payload (the pre-A1 collision). The block is
/// chain truth and applies; the local card is not that decision and stays
/// open instead of reading as a false success.
#[test]
fn a_block_for_a_colliding_id_leaves_the_local_card_open() {
    let mut b = Builder::new(&["petra", "walter"], 2);
    let mut walter = chain_signer("walter", &b, b.blocks.clone());
    let id = match walter
        .cmd_propose(Surface::Memory, json!({ "op": "add_note", "title": "mine" }))
        .expect("proposes")
    {
        Reply::Proposed { id, .. } => id.0,
        other => panic!("unexpected reply {other:?}"),
    };
    b.commit_applied(id, &["petra", "walter"]);
    walter.adopt_committed_block(b.blocks[1].clone(), 1);
    assert_eq!(walter.chain.blocks.len(), 2, "the block is chain truth");
    let card = &walter.proposals[&id];
    assert_eq!(card.state, ProposalState::Proposed, "the own card is not that decision");
    assert_eq!(card.payload["title"], "mine");
}

/// Petra's real position-bound signature on `id` at `height`, over the wire.
fn petra_signs(walter: &mut crate::State, b: &Builder, seq: u64, id: u64, height: u64) {
    let change = walter.proposal_change(id).expect("a registered change");
    let sig = identity_sign(b.key("petra"), &approval_bytes(&b.republic_id, height, &change));
    wire(
        walter,
        "petra",
        seq,
        WorkspaceEvent::Approved { id: ProposalId(id), by: "petra".to_string(), height, sig },
    );
}

/// A2.2 (mcp_agent_friction_fixes.md): over a real transport a LOCAL seal
/// waits one propagation round after the head last moved, so a contender
/// for the fresh block can still win the tip tie-break before anything is
/// built on it. The held seal lands on the delivery tick once the round
/// has passed; without a transport there is no round to wait for.
#[test]
fn a_local_seal_waits_one_round_after_the_head_moved() {
    let b = Builder::new(&["petra", "walter"], 2);
    let mut walter = chain_signer("walter", &b, b.blocks.clone());
    let propose = |st: &mut crate::State, title: &str| match st
        .cmd_propose(Surface::Memory, json!({ "op": "add_note", "title": title }))
        .expect("proposes")
    {
        Reply::Proposed { id, .. } => id.0,
        other => panic!("unexpected reply {other:?}"),
    };
    // no transport: two seals back to back, nothing held
    let (one, two) = (propose(&mut walter, "one"), propose(&mut walter, "two"));
    petra_signs(&mut walter, &b, 1, one, 1);
    petra_signs(&mut walter, &b, 2, two, 2);
    assert_eq!(walter.chain.blocks.len(), 3, "loopback seals instantly");

    // a Nostr transport: the head just moved, the next seal is held
    walter.nostr = Some(crate::NostrTransport {
        sk: zeroize::Zeroizing::new(vec![7u8; 32]),
        relays: vec!["ws://relay.example".to_string()],
        rotation_seed: [0u8; 32],
    });
    walter.presence.clock_override = Some(1_000);
    walter.chain.head_moved_at = 1_000;
    let three = propose(&mut walter, "three");
    petra_signs(&mut walter, &b, 3, three, 3);
    assert_eq!(walter.chain.blocks.len(), 3, "held for one round");
    assert!(walter.chain.seal_held.contains(&three));
    walter.cmd_net_delivery_tick().expect("tick");
    assert_eq!(walter.chain.blocks.len(), 3, "still inside the round");
    walter.presence.clock_override = Some(1_000 + SEAL_PACE_SECS);
    walter.cmd_net_delivery_tick().expect("tick");
    assert_eq!(walter.chain.blocks.len(), 4, "the round passed, the seal lands");
    assert!(walter.chain.seal_held.is_empty());
}

/// C1/C2 (G14, G12): while the pacing round holds a ready seal the card
/// carries `sealing` and the vote reply names the seconds left; both
/// replies carry this node's head, because `approvals` counts only the
/// signatures held HERE and the chain moves first.
#[test]
fn a_held_seal_shows_on_the_card_and_the_vote_reply() {
    let b = Builder::new(&["petra", "walter"], 2);
    let mut walter = chain_signer("walter", &b, b.blocks.clone());
    walter.nostr = Some(crate::NostrTransport {
        sk: zeroize::Zeroizing::new(vec![7u8; 32]),
        relays: vec!["ws://relay.example".to_string()],
        rotation_seed: [0u8; 32],
    });
    walter.presence.clock_override = Some(1_000);
    walter.chain.head_moved_at = 1_000;
    // petra proposes and signs; walter's approval is the tipping one
    let id = 4u64;
    wire(
        &mut walter,
        "petra",
        1,
        WorkspaceEvent::Proposed {
            id: ProposalId(id),
            surface: Surface::Memory,
            payload: json!({ "op": "add_note", "title": "one" }),
        },
    );
    petra_signs(&mut walter, &b, 2, id, 1);
    assert!(walter.chain.seal_held.is_empty(), "one signature seals nothing");

    let reply = walter.cmd_approve(ProposalId(id), None).expect("approves");
    let Reply::Vote { state, approvals, threshold, held_for_secs, head, .. } = reply else {
        panic!("unexpected reply {reply:?}");
    };
    assert_eq!((approvals, threshold), (2, 2), "the threshold is reached here");
    assert_eq!(state, ProposalState::Proposed, "the seal has not landed");
    assert_eq!(held_for_secs, Some(SEAL_PACE_SECS), "it waits out its round");
    assert_eq!(head, 0, "the chain is still at the genesis");
    assert!(walter.view(id, &walter.proposals[&id]).sealing, "the card says sealing");

    walter.presence.clock_override = Some(1_000 + SEAL_PACE_SECS);
    walter.cmd_net_delivery_tick().expect("tick");
    assert_eq!(walter.chain.blocks.len(), 2, "the round passed, the seal lands");
    assert!(!walter.view(id, &walter.proposals[&id]).sealing, "nothing is held any more");
    let late = walter.cmd_approve(ProposalId(id), None).expect("a late approval is no error");
    let Reply::Vote { held_for_secs, head, .. } = late else {
        panic!("unexpected reply {late:?}");
    };
    assert_eq!(held_for_secs, None);
    assert_eq!(head, 1, "the head moved, which is where a voter sees it first");
}

/// Field run v0.1.6: the proposer's co-signature rides its own `Approved`
/// frame after the card. A vote cast between the two counts what is held
/// here - its own signature - and says `proposed`; once the frame lands
/// the card reads 2 of 2 and sealing.
#[test]
fn a_vote_before_the_proposers_signature_counts_what_is_held() {
    let b = Builder::new(&["petra", "walter"], 2);
    let mut walter = chain_signer("walter", &b, b.blocks.clone());
    walter.nostr = Some(crate::NostrTransport {
        sk: zeroize::Zeroizing::new(vec![7u8; 32]),
        relays: vec!["ws://relay.example".to_string()],
        rotation_seed: [0u8; 32],
    });
    walter.presence.clock_override = Some(1_000);
    walter.chain.head_moved_at = 1_000;
    let id = 4u64;
    let payload = json!({ "op": "add_note", "title": "one" });
    wire(&mut walter, "petra", 1, WorkspaceEvent::Proposed { id: ProposalId(id), surface: Surface::Memory, payload });
    let reply = walter.cmd_approve(ProposalId(id), None).expect("approves");
    let Reply::Vote { state, approvals, held_for_secs, .. } = reply else {
        panic!("unexpected reply {reply:?}");
    };
    assert_eq!((approvals, state, held_for_secs), (1, ProposalState::Proposed, None), "the own signature counts");
    petra_signs(&mut walter, &b, 2, id, 1);
    let card = walter.view(id, &walter.proposals[&id]);
    assert_eq!((card.approvals, card.sealing), (2, true));
}

/// A block a PEER sealed is never held - it extends the chain at once, and
/// a seal this node was holding for the same proposal is simply done.
#[test]
fn a_foreign_block_is_not_paced_and_settles_the_held_seal() {
    let mut b = Builder::new(&["petra", "walter"], 2);
    let mut walter = chain_signer("walter", &b, b.blocks.clone());
    walter.nostr = Some(crate::NostrTransport {
        sk: zeroize::Zeroizing::new(vec![7u8; 32]),
        relays: vec!["ws://relay.example".to_string()],
        rotation_seed: [0u8; 32],
    });
    walter.presence.clock_override = Some(1_000);
    walter.chain.head_moved_at = 1_000;
    let id = match walter
        .cmd_propose(Surface::Memory, json!({ "op": "add_note", "title": "one" }))
        .expect("proposes")
    {
        Reply::Proposed { id, .. } => id.0,
        other => panic!("unexpected reply {other:?}"),
    };
    petra_signs(&mut walter, &b, 1, id, 1);
    assert_eq!(walter.chain.blocks.len(), 1, "held");
    // petra sealed it herself and broadcast the block
    let change = walter.proposal_change(id).expect("change");
    let block = b.seal(1, change, &["petra", "walter"]);
    b.push(block.clone());
    walter.receive_block_from("petra", block);
    assert_eq!(walter.chain.blocks.len(), 2, "a foreign block applies at once");
    walter.presence.clock_override = Some(1_000 + SEAL_PACE_SECS);
    walter.cmd_net_delivery_tick().expect("tick");
    assert_eq!(walter.chain.blocks.len(), 2, "nothing sealed twice");
    assert!(walter.chain.seal_held.is_empty(), "the hold is settled, not leaked");
}

/// **B4 (`mcp_agent_friction_2026-09-06.md` G13): a `content` edit over a
/// page ANOTHER seat last wrote is a rewrite, and the tool says so before
/// the vote is minted.** The applied projection carries the proposal id
/// per path, the card its proposer - the two facts the reviewer had to
/// reconstruct from the diff.
#[test]
fn a_rewrite_of_a_foreign_page_warns() {
    let mut b = Builder::new(&["petra", "walter"], 2);
    b.commit_wiki(7, "organisationen/xsf.md", "# XSF", &["petra", "walter"]);
    let ChainChange::Applied { payload, .. } = b.blocks[1].change.clone() else {
        panic!("block 1 is the wiki commit");
    };
    let mut walter = chain_signer("walter", &b, vec![b.blocks[0].clone()]);
    // petra's card as gossip: a block alone materializes an UNATTRIBUTED
    // record, and an unattributed page is nobody's to warn about
    assert!(walter.receive_proposed(7, Surface::Memory, payload, "petra"));
    walter.adopt_chain(b.blocks.clone());

    let rewrite = vec![molt_core::WikiEdit::Content {
        path: "organisationen/xsf.md".to_string(),
        content: "# XSF, rewritten\n".to_string(),
    }];
    let err = walter
        .cmd_wiki_edit(rewrite.clone(), false, &molt_core::AllowWarnings::NONE, None, true)
        .expect_err("a foreign rewrite warns");
    assert!(
        err.to_string().contains("rewrites a page last written by petra (#7)"),
        "names the seat and the card: {err}"
    );
    walter
        .cmd_wiki_edit(rewrite, false, &molt_core::AllowWarnings::All(true), None, true)
        .expect("allow_warnings proposes anyway");

    // a page that does not exist yet is a create, and creates never warn
    let fresh = vec![molt_core::WikiEdit::Content {
        path: "notizen/walter.md".to_string(),
        content: "# Walter\n".to_string(),
    }];
    walter
        .cmd_wiki_edit(fresh, false, &molt_core::AllowWarnings::NONE, None, true)
        .expect("a free path is a create");
}

/// A walter holding a wiki with `ontology.yaml` declaring one type.
fn schema_signer() -> crate::State {
    let mut b = Builder::new(&["petra", "walter"], 2);
    b.commit_wiki(7, "ontology.yaml", "version: 1\nrequired: [summary]\ntypes: {person: {}}", &["petra", "walter"]);
    b.commit_wiki(8, "a.md", "---\ntype: person\nsummary: x\n---", &["petra", "walter"]);
    let mut walter = chain_signer("walter", &b, vec![b.blocks[0].clone()]);
    walter.adopt_chain(b.blocks.clone());
    walter
}

/// A `wiki_edit` reads the schema once, over the held graph, and the
/// fault rides the reply.
#[test]
fn a_wiki_edit_checks_the_schema_once() {
    let mut walter = schema_signer();
    walter.build_wiki_indexes_now();
    assert!(walter.wiki_graph.is_some());
    crate::proposals::SCHEMA_CHECKS.with(|n| n.set(0));
    let robot = vec![molt_core::WikiEdit::Create {
        path: "r.md".to_string(),
        content: "---\ntype: robot\nsummary: x\n---\n[[knows::a.md]]\n".to_string(),
    }];
    let Reply::Proposed { warnings, .. } =
        walter.cmd_wiki_edit(robot, false, &molt_core::AllowWarnings::NONE, None, true).expect("never refused")
    else {
        panic!("not proposed");
    };
    assert_eq!(crate::proposals::SCHEMA_CHECKS.with(std::cell::Cell::get), 1);
    assert_eq!(
        warnings.iter().filter(|w| w.starts_with("schema: ")).collect::<Vec<_>>(),
        vec!["schema: r.md: undeclared_type type robot", "schema: r.md: undeclared_predicate predicate knows"]
    );
}

/// `wiki_health` while the index builds: the schema's state, error and
/// notes are read off the base, the kinds wait for the graph.
#[test]
fn the_schema_state_reads_while_the_index_builds() {
    let mut walter = schema_signer();
    walter.wiki_graph = None;
    walter.wiki_index_building = Some(walter.applied_epoch);
    let Reply::WikiHealth { schema, index_building, .. } = walter.cmd_wiki_health(10).expect("health") else {
        panic!("not health");
    };
    assert!(index_building);
    assert_eq!((schema.state.as_str(), schema.error.as_str(), schema.violations_total), ("ok", "", 0));
    assert!(schema.kinds.is_empty(), "{schema:?}");

    walter.wiki_index_building = None;
    walter.build_wiki_indexes_now();
    let Reply::WikiHealth { schema, index_building, .. } = walter.cmd_wiki_health(10).expect("health") else {
        panic!("not health");
    };
    assert!(!index_building);
    assert_eq!(schema.kinds.len(), 6);
    assert_eq!(schema.violations_total, 0, "{schema:?}");
}

/// **The accepted card names WHEN it was decided.** The chain carries no
/// time, so the stamp is the applying block's `Committed` envelope: on
/// the SEALER that envelope is recorded *after* `after_block_applied`
/// (the MLS ordering rule), so only the backfill in the `Committed` arm
/// can stamp it; a RECEIVER takes the sender's ts, so both nodes name
/// the same moment for the same height.
#[test]
fn an_applied_card_carries_the_blocks_stamp() {
    let mut b = Builder::new(&["petra", "walter"], 2);
    let genesis = b.blocks.clone();
    b.commit_applied(1, &["petra", "walter"]);
    let block = b.blocks[1].clone();

    let mut sealer = chain_peer("walter", &b, genesis.clone());
    let _tmp = attach_storage(&mut sealer, false);
    sealer.adopt_committed_block(block.clone(), 1);
    let p = sealer.proposals.get(&1).cloned().expect("card");
    assert_eq!(p.state, ProposalState::Applied);
    let at = sealer.view(1, &p).applied_at;
    assert!(at > 0, "the sealer stamps the block it just sealed");
    assert_eq!(
        Some(at),
        sealer.chain.block_ts.get(&1).copied(),
        "…with the block's own display stamp"
    );
    sealer.active.take().expect("active").handle.close(None);

    let mut peer = chain_peer("petra", &b, genesis);
    wire(&mut peer, "walter", 1, WorkspaceEvent::Committed(block));
    let p = peer.proposals.get(&1).cloned().expect("card");
    assert_eq!(p.state, ProposalState::Applied);
    assert_eq!(
        peer.view(1, &p).applied_at,
        1_751_000_001,
        "a receiver takes the sender's stamp"
    );
}

/// The "decided when" stamp survives a restart. The chain is unstamped,
/// so the sealer's own `Committed` envelope is the only durable
/// evidence - a log-only reopen (the hard-kill shape) must rebuild the
/// very stamp the live state showed, or the Accepted table forgets when
/// half its rows were decided.
#[test]
fn a_reopen_keeps_the_apply_stamp() {
    let mut b = Builder::new(&["petra", "walter", "dora"], 2);
    let (mut walter, _tmp, dir) =
        crate::tests::stored_chain_signer(&b, "walter", &["petra", "walter", "dora"]);
    b.commit_applied(7, &["walter", "dora"]);
    walter.adopt_committed_block(b.blocks[1].clone(), 7);
    let stamp = |st: &crate::State| {
        let p = st.proposals.get(&7).cloned().expect("the applied card");
        st.view(7, &p).applied_at
    };
    let live = stamp(&walter);
    assert!(live > 0, "the sealer stamps the block it just sealed");

    let back = crate::tests::reopen_chain_signer(walter, &dir, &b, "walter", false);
    assert_eq!(
        stamp(&back),
        live,
        "the log-only reopen rebuilds the same stamp"
    );
}

/// A reopen replays the log tail BEFORE the chain is adopted. The supersede
/// walk must not judge those cards against the empty legacy tree, and a
/// sealed block outranks whatever verdict a walk once wrote: a ratified
/// edit reads applied and clean, an open edit is still on the table - and
/// still seals.
#[test]
fn a_reopen_keeps_applied_edits_clean_and_open_edits_open() {
    let rt = crate::tests::support::rt();
    let _guard = rt.enter();
    let mut b = Builder::new(&["petra", "walter", "dora"], 2);
    let (mut walter, _tmp, dir) =
        crate::tests::stored_chain_signer(&b, "walter", &["petra", "walter", "dora"]);
    let patch = |value: String| json!({ "op": "wiki_patch", "summary": "~1", "value": value });
    let p1 = propose(&mut walter, Surface::Memory, patch(wiki_add("a.md", "one")));
    let block = b.commit_card(&walter, p1, &["petra", "dora"]);
    walter.receive_block(block);
    let p2 = propose(&mut walter, Surface::Memory, patch(wiki_edit_line("a.md", "one", "two")));
    let block = b.commit_card(&walter, p2, &["petra", "dora"]);
    walter.receive_block(block);
    let p3 = propose(&mut walter, Surface::Memory, patch(wiki_edit_line("a.md", "two", "three")));
    let clean = |st: &crate::State, id: u64, state: ProposalState, what: &str| {
        let p = st.proposals.get(&id).expect("card");
        assert_eq!(p.state, state, "{what}: state");
        assert!(!p.superseded, "{what}: no verdict");
        assert_eq!(p.superseded_kind, None, "{what}: no kind");
    };
    clean(&walter, p1, ProposalState::Applied, "live add");
    clean(&walter, p2, ProposalState::Applied, "live edit");
    clean(&walter, p3, ProposalState::Proposed, "live open edit");

    let mut back = crate::tests::reopen_chain_signer(walter, &dir, &b, "walter", false);
    clean(&back, p1, ProposalState::Applied, "reopened add");
    clean(&back, p2, ProposalState::Applied, "reopened edit");
    clean(&back, p3, ProposalState::Proposed, "reopened open edit");

    // the open edit is still a vote: petra's signature seals it
    petra_signs(&mut back, &b, 1, p3, 3);
    assert_eq!(back.chain.blocks.len(), 4, "the reopened seat sealed the open edit");
    clean(&back, p3, ProposalState::Applied, "sealed after the reopen");
}

/// A store written by a build that let the verdict survive the apply:
/// loading it clears the verdict on every applied card.
#[test]
fn a_stored_verdict_on_an_applied_card_is_healed_on_load() {
    let mut b = Builder::new(&["petra", "walter"], 2);
    b.commit_wiki(1, "a.md", "A", &["petra", "walter"]);
    let mut walter = chain_signer("walter", &b, b.blocks.clone());
    {
        let p = walter.proposals.get_mut(&1).expect("the applied card");
        assert_eq!(p.state, ProposalState::Applied);
        p.superseded = true;
        p.superseded_kind = Some(molt_core::SupersededKind::Conflict);
    }
    let dump = walter.snapshot_now().state;
    let mut back = crate::tests::plain_state();
    back.restore_dump(dump);
    let p = back.proposals.get(&1).expect("the applied card");
    assert_eq!(p.state, ProposalState::Applied);
    assert!(!p.superseded, "an applied card carries no verdict");
    assert_eq!(p.superseded_kind, None);
}

/// Audit (chain, low): a cut's base entry is the engine's own record. A
/// card wearing its op would, once applied, name a base nobody holds and
/// freeze the wiki and every later cut for good.
#[test]
fn a_base_commitment_op_is_never_a_proposal() {
    let b = Builder::new(&["petra", "walter"], 2);
    let mut walter = chain_signer("walter", &b, b.blocks.clone());
    for (surface, op) in [(Surface::Memory, "wiki_base"), (Surface::Vault, "vault_base")] {
        let payload = json!({ "op": op, "hash": "00", "size": 1 });
        assert!(walter.cmd_propose(surface, payload.clone()).is_err(), "{op} is refused locally");
        assert!(!walter.receive_proposed(700, surface, payload, "petra"), "{op} is refused on the wire");
    }
    assert!(walter.wiki_base_committed().is_none());
}

/// **A vote this seat cannot sign fails loudly** (field report v0.0.11,
/// point 2): a chain seat that opened without its signing key (a
/// knowledge-only restore, a `transport.state` that lost `identity_sk`)
/// answered `approve` like a counted vote while nothing was signed or
/// sent - every other seat kept reading the member as open, proposal
/// after proposal, and the voter never heard. The refusal comes BEFORE the
/// vote's note is posted: a reason without a vote would read as one.
#[test]
fn a_vote_without_a_signing_key_is_refused_not_swallowed() {
    let b = Builder::new(&["petra", "walter", "dora"], 2);
    let (mut walter, _tmp, _dir) =
        crate::tests::stored_chain_signer(&b, "walter", &["petra", "walter", "dora"]);
    let id = match walter
        .cmd_propose(Surface::Organization, serde_json::json!({ "op": "set_name", "value": "X" }))
        .expect("propose")
    {
        molt_core::Reply::Proposed { id, .. } => id,
        other => panic!("unexpected: {other:?}"),
    };
    walter.identity_sk = None;
    let chat_before = walter.chat.len();
    let refused = walter.cmd_approve(id, Some("looks good".into()));
    assert!(
        matches!(refused, Err(molt_core::MoltError::CannotSign(_))),
        "a vote that cannot be signed must not read as cast: {refused:?}"
    );
    assert_eq!(walter.chat.len(), chat_before, "no orphaned reason in the discussion");

    // …and a proposal whose proposer would co-sign it: put up WITHOUT the
    // proposer's signature it read as theirs while counting as nobody's
    let cards_before = walter.proposals.len();
    let refused = walter
        .cmd_propose(Surface::Organization, serde_json::json!({ "op": "set_name", "value": "Y" }));
    assert!(matches!(refused, Err(molt_core::MoltError::CannotSign(_))), "{refused:?}");
    assert_eq!(walter.proposals.len(), cards_before, "nothing was put up");
}

/// S5/B6: the sealing line is the roster by name without silent seats;
/// the first seals at once, the k-th asks after k grace periods.
#[test]
fn one_sealer_at_a_time() {
    use super::governance::{sealer_wait, SealerWait, FALLBACK_ASK_SECS, SEALER_GRACE_SECS};
    let b = Builder::new(&ALL3, 2);
    let mut petra = seat3("petra", &b);
    assert_eq!(petra.sealing_line(1), vec!["dora", "petra", "walter"]);
    hear(&mut petra, T, &["walter"]);
    assert_eq!(petra.turn_holder(1).as_deref(), Some("petra"), "a silent seat leaves the line");
    let mut dora = seat3("dora", &b);
    hear(&mut dora, T, &[]);
    assert_eq!(dora.turn_holder(1).as_deref(), Some("dora"), "this seat is never silent to itself");

    assert_eq!(sealer_wait(0, 0, SEALER_GRACE_SECS), SealerWait::Seal);
    assert_eq!(sealer_wait(1, SEALER_GRACE_SECS - 1, SEALER_GRACE_SECS), SealerWait::Wait);
    assert_eq!(sealer_wait(1, SEALER_GRACE_SECS, SEALER_GRACE_SECS), SealerWait::Ask);
    // D1: a fallback never seals on the clock
    assert_eq!(sealer_wait(1, SEALER_GRACE_SECS + FALLBACK_ASK_SECS, SEALER_GRACE_SECS), SealerWait::Ask);
    assert_eq!(sealer_wait(2, SEALER_GRACE_SECS + FALLBACK_ASK_SECS, SEALER_GRACE_SECS), SealerWait::Wait);
}

const T: u64 = 1_751_000_000;

/// B6: `st` heard exactly `seats` at `now` - the presence view the
/// sealing line is built from.
fn hear(st: &mut crate::State, now: u64, seats: &[&str]) {
    st.presence.clock_override = Some(now);
    st.session.active_workspace = "w-b6".to_string();
    let roster = st.roster();
    let members = molt_core::roster_members(&roster, now, |m| {
        if seats.contains(&m) {
            now
        } else {
            molt_core::MemberInfo::NEVER
        }
    });
    st.session.workspaces.retain(|w| w.id != "w-b6");
    st.session.workspaces.push(molt_core::WorkspaceInfo {
        id: "w-b6".to_string(),
        name: "Chess Club".to_string(),
        detail: "2-of-3".to_string(),
        synced: false,
        state: 0,
        last_sync_min: 0,
        sync_queue: 0,
        s3: false,
        size_kib: 0,
        last_backup_min: molt_core::WorkspaceInfo::NEVER,
        backup_checked_min: molt_core::WorkspaceInfo::NEVER,
        backup_copies: 0,
        backup_error: String::new(),
        has_seed: false,
        dao_key: false,
        net: "nostr".to_string(),
        encrypted: false,
        members,
        agenda: String::new(),
        restored: false,
    });
}

const ALL3: [&str; 3] = ["petra", "walter", "dora"];

/// A 2-of-3 signing seat on a Nostr transport that heard every seat at `T`,
/// its head old enough that the pacing round is over.
fn seat3(member: &str, b: &Builder) -> crate::State {
    let mut st = chain_peer_3(member, b);
    st.identity_sk = Some(b.key(member).clone());
    st.nostr = Some(crate::NostrTransport {
        sk: zeroize::Zeroizing::new(vec![7u8; 32]),
        relays: vec!["ws://relay.example".to_string()],
        rotation_seed: [0u8; 32],
    });
    hear(&mut st, T, &ALL3);
    st.chain.head_moved_at = T - 100;
    st
}

/// `who` signs `id` at `height`: over the wire, or this node's own vote.
fn sign_as(st: &mut crate::State, b: &Builder, who: &str, seq: u64, id: u64, height: u64) {
    if who == st.member() {
        st.chain_sign_and_gossip_approval(id);
        return;
    }
    let change = st.proposal_change(id).expect("a registered change");
    let sig = identity_sign(b.key(who), &approval_bytes(&b.republic_id, height, &change));
    wire(st, who, seq, WorkspaceEvent::Approved { id: ProposalId(id), by: who.to_string(), height, sig });
}

fn note(st: &mut crate::State, from: &str, seq: u64, id: u64, title: &str) {
    wire(
        st,
        from,
        seq,
        WorkspaceEvent::Proposed {
            id: ProposalId(id),
            surface: Surface::Memory,
            payload: json!({ "op": "add_note", "title": title }),
        },
    );
}

fn applied_at(st: &crate::State, height: u64) -> Option<u64> {
    st.chain.blocks.iter().find(|b| b.height == height).and_then(|b| match &b.change {
        ChainChange::Applied { proposal_id, .. } => Some(*proposal_id),
        _ => None,
    })
}

/// B6 (D1): two proposals at one height with different signer sets - P
/// signed by petra+walter, Q by walter+dora. The line is per HEIGHT, so
/// every node names the same turn-holder (dora, first by name), and it
/// seals the SMALLER id although it never signed it. Before, each
/// proposal had its own line: petra sealed P, dora Q - a fork.
#[test]
fn one_turn_holder_per_height_seals_the_smallest_id() {
    let b = Builder::new(&ALL3, 2);
    let (p, q) = (5u64, 9u64);
    for me in ALL3 {
        let mut st = seat3(me, &b);
        st.chain.head_moved_at = T;
        let proposer = if me == "walter" { "petra" } else { "walter" };
        note(&mut st, proposer, 1, p, "p");
        note(&mut st, proposer, 2, q, "q");
        let mut seq = 10;
        for (id, who) in [(q, "walter"), (q, "dora"), (p, "petra"), (p, "walter")] {
            seq += 1;
            sign_as(&mut st, &b, who, seq, id, 1);
        }
        assert_eq!(st.chain.blocks.len(), 1, "{me}: held inside the pacing round");
        assert_eq!(st.turn_holder(1).as_deref(), Some("dora"), "{me}: one turn-holder");
        hear(&mut st, T + SEAL_PACE_SECS, &ALL3);
        st.drain_held_seals();
        if me == "dora" {
            assert_eq!(applied_at(&st, 1), Some(p), "the turn-holder seals the smallest id");
        } else {
            assert_eq!(st.chain.blocks.len(), 1, "{me}: not its turn");
        }
    }
}

/// B6 (D2): the sealer records its own `Committed` BEFORE the approvals it
/// re-signs for the next height - a peer judging those approvals must
/// already hold the block, or it drops them as a future height.
#[test]
fn the_own_block_goes_out_before_the_re_signed_approvals() {
    let b = Builder::new(&["petra", "walter"], 2);
    let mut walter = chain_signer("walter", &b, b.blocks.clone());
    let one = propose(&mut walter, Surface::Memory, json!({ "op": "add_note", "title": "one" }));
    let _two = propose(&mut walter, Surface::Memory, json!({ "op": "add_note", "title": "two" }));
    super::RECORDED_CHAIN.with(|r| r.borrow_mut().clear());
    petra_signs(&mut walter, &b, 1, one, 1);
    assert_eq!(walter.chain.blocks.len(), 2, "walter sealed");
    let log = super::RECORDED_CHAIN.with(|r| r.borrow().clone());
    let at = |e: (&str, u64)| log.iter().position(|x| *x == e).unwrap_or_else(|| panic!("{e:?} in {log:?}"));
    assert!(at(("committed", 1)) < at(("approved", 2)), "{log:?}");
}

/// B6 (D3): an approval for head+2 comes from a seat one block ahead - it
/// is parked and counts once the head moves; head+3 is refused as before.
#[test]
fn an_approval_one_block_ahead_is_parked_until_the_head_moves() {
    let mut b = Builder::new(&["petra", "walter"], 2);
    let mut walter = chain_signer("walter", &b, b.blocks.clone());
    note(&mut walter, "petra", 1, 4, "four");
    b.commit_applied(3, &["petra", "walter"]);
    let change = walter.proposal_change(4).expect("change");
    let sig_at = |h: u64| identity_sign(b.key("petra"), &approval_bytes(&b.republic_id, h, &change));
    assert!(!walter.receive_approval(4, "petra", 2, &sig_at(2)), "head+2 is parked, not refused");
    assert!(walter.receive_approval(4, "petra", 3, &sig_at(3)), "head+3 is refused");
    assert_eq!(walter.chain_approval_count(4), 0, "nothing counts yet");
    walter.receive_block_from("petra", b.blocks[1].clone());
    assert_eq!(walter.chain.blocks.len(), 2);
    assert_eq!(walter.chain_approval_count(4), 1, "the parked vote counts at the new head");
}

/// B6: the turn-holder holds nothing sealable while the next seat does -
/// the height does not stall: rank 1 asks after one grace and seals once
/// dora answers that she holds nothing (D1).
#[test]
fn a_turn_holder_without_a_sealable_proposal_does_not_stall_the_height() {
    use super::governance::SEALER_GRACE_SECS;
    let b = Builder::new(&ALL3, 2);
    let mut petra = seat3("petra", &b);
    petra.note_seat_build(&"dora".to_string(), "0.1.7");
    note(&mut petra, "walter", 1, 5, "five");
    sign_as(&mut petra, &b, "petra", 0, 5, 1);
    sign_as(&mut petra, &b, "walter", 2, 5, 1);
    assert_eq!(petra.chain.blocks.len(), 1, "dora's turn first");
    let mut dora = seat3("dora", &b);
    note(&mut dora, "walter", 1, 5, "five");
    at3(&mut petra, SEALER_GRACE_SECS - 1);
    assert_eq!(petra.chain.blocks.len(), 1, "inside dora's grace");
    at3(&mut petra, SEALER_GRACE_SECS);
    let ask = petra.chain.lock.outbox.iter().rev().find(|e| !turn_asks_in(e).is_empty()).cloned().expect("petra asks");
    assert_eq!(petra.chain.blocks.len(), 1);
    dora.cmd_net_delivered("petra".to_string(), ask, None).expect("delivered");
    assert_eq!(turn_answers(&dora).len(), 1, "one turn answer");
    assert!(!turn_answers(&dora)[0].3, "dora holds nothing sealable");
    // her frames in order: the answer rides behind the cards she re-served
    for env in std::mem::take(&mut dora.chain.lock.outbox) {
        petra.cmd_net_delivered("dora".to_string(), env, None).expect("delivered");
    }
    at3(&mut petra, SEALER_GRACE_SECS + 1);
    assert_eq!(applied_at(&petra, 1), Some(5), "the fallback seals");
}

/// D1: the turn asks one frame carries.
fn turn_asks_in(e: &molt_core::EventEnvelope) -> Vec<u64> {
    match e.body {
        WorkspaceEvent::ChainRequest { turn: Some(molt_core::TurnFrame::Ask { .. }), .. } => vec![e.seq],
        _ => Vec::new(),
    }
}

/// D1: petra's own frames carrying a turn ask, by seq.
fn turn_asks(st: &crate::State) -> Vec<u64> {
    st.chain
        .lock
        .outbox
        .iter()
        .filter(|e| matches!(e.body, WorkspaceEvent::ChainRequest { turn: Some(molt_core::TurnFrame::Ask { .. }), .. }))
        .map(|e| e.seq)
        .collect()
}

/// D1: petra (rank 1) holds proposal 5, sealable at 1, signed by her and
/// walter; dora is first in line.
fn petra_holds_a_sealable_card(b: &Builder) -> crate::State {
    let mut petra = seat3("petra", b);
    note(&mut petra, "walter", 1, 5, "five");
    sign_as(&mut petra, b, "petra", 0, 5, 1);
    sign_as(&mut petra, b, "walter", 2, 5, 1);
    assert_eq!(petra.chain.blocks.len(), 1, "dora's turn first");
    petra
}

/// `st` at `T + secs`, every seat heard, its held seals re-judged.
fn at3(st: &mut crate::State, secs: u64) {
    hear(st, T + secs, &ALL3);
    st.drain_held_seals();
}

/// D1: no answer from the seat ahead, no seal - however long the wait.
#[test]
fn a_fallback_never_seals_on_the_clock_alone() {
    use super::governance::{FALLBACK_ASK_SECS, SEALER_GRACE_SECS};
    let b = Builder::new(&ALL3, 2);
    let mut petra = petra_holds_a_sealable_card(&b);
    at3(&mut petra, SEALER_GRACE_SECS);
    assert_eq!(turn_asks(&petra).len(), 1, "petra asked");
    for round in 1..=10 {
        at3(&mut petra, SEALER_GRACE_SECS + round * FALLBACK_ASK_SECS);
    }
    assert_eq!(petra.chain.blocks.len(), 1, "still the genesis: nobody answered");
}

/// D1: `from`'s head statement at its `wire_seq`, samples `known`, as the
/// answer to `asker`'s ask `ask` at `height`.
fn turn_answer(known: Vec<molt_core::HeightHash>, asker: &str, ask: u64, height: u64, sealing: bool) -> WorkspaceEvent {
    let top = known.first().map_or(0, |k| k.height);
    WorkspaceEvent::ChainRequest {
        from_height: top + 2,
        known,
        turn: Some(molt_core::TurnFrame::Answer { asker: asker.to_string(), seq: ask, height, sealing }),
        held_final: None,
        final_by_link: false,
    }
}

/// D1: petra asked at her turn; the seq of that ask.
fn petra_asked(petra: &mut crate::State) -> u64 {
    at3(petra, super::governance::SEALER_GRACE_SECS);
    let asks = turn_asks(petra);
    assert_eq!(asks.len(), 1, "one turn ask");
    asks[0]
}

#[test]
fn a_fallback_seals_once_the_seat_ahead_answers_it_holds_nothing() {
    let b = Builder::new(&ALL3, 2);
    let mut petra = petra_holds_a_sealable_card(&b);
    petra.note_seat_build(&"dora".to_string(), "0.1.7");
    let ask = petra_asked(&mut petra);
    assert_eq!(petra.chain_sync().seal_waits_on, vec!["dora".to_string()]);
    let known = petra.known_heads();
    wire(&mut petra, "dora", 3, turn_answer(known, "petra", ask, 1, false));
    at3(&mut petra, super::governance::SEALER_GRACE_SECS + 1);
    assert_eq!(applied_at(&petra, 1), Some(5), "the fallback seals");
}

#[test]
fn an_answer_to_another_ask_does_not_count() {
    let b = Builder::new(&ALL3, 2);
    let mut petra = petra_holds_a_sealable_card(&b);
    // an older build's report alone would clear it
    petra.note_seat_build(&"dora".to_string(), "0.1.7");
    let ask = petra_asked(&mut petra);
    let known = petra.known_heads();
    wire(&mut petra, "dora", 3, turn_answer(known.clone(), "walter", ask, 1, false));
    wire(&mut petra, "dora", 4, turn_answer(known.clone(), "petra", ask + 1, 1, false));
    wire(&mut petra, "dora", 5, turn_answer(known, "petra", ask, 2, false));
    at3(&mut petra, super::governance::SEALER_GRACE_SECS + 1);
    assert_eq!(petra.chain.blocks.len(), 1, "no answer to petra's ask");
    assert_eq!(petra.chain_sync().seal_waits_on, vec!["dora".to_string()]);
}

/// D1: dora holds a sealable card herself; petra waits for her block,
/// then holds it - no second block at 1.
#[test]
fn a_seat_ahead_that_is_sealing_holds_the_fallback() {
    let mut b = Builder::new(&ALL3, 2);
    let mut petra = petra_holds_a_sealable_card(&b);
    let ask = petra_asked(&mut petra);
    let known = petra.known_heads();
    wire(&mut petra, "dora", 3, turn_answer(known, "petra", ask, 1, true));
    for round in 1..=10 {
        at3(&mut petra, super::governance::SEALER_GRACE_SECS + round * 30);
    }
    assert_eq!(petra.chain.blocks.len(), 1, "dora is about to seal");
    assert_eq!(petra.chain_sync().seal_waits_on, vec!["dora".to_string()]);
    let x = b.commit(applied(9, json!({ "op": "add_note", "title": "nine" })), &["dora", "walter"]);
    wire(&mut petra, "dora", 4, WorkspaceEvent::Committed(x.clone()));
    at3(&mut petra, super::governance::SEALER_GRACE_SECS + 400);
    assert_eq!(petra.chain.blocks.len(), 2);
    assert_eq!(petra.chain.blocks[1], x, "petra holds dora's block");
    assert_eq!(petra.chain.fork_decisions, 0);
}

/// D1: walter (rank 2) waits while petra (rank 1) answers that she is
/// sealing, though dora answered clear.
#[test]
fn rank_two_waits_for_a_sealing_rank_one() {
    use super::governance::SEALER_GRACE_SECS;
    let b = Builder::new(&ALL3, 2);
    let mut walter = seat3("walter", &b);
    for seat in ["dora", "petra"] {
        walter.note_seat_build(&seat.to_string(), "0.1.7");
    }
    note(&mut walter, "petra", 1, 5, "five");
    sign_as(&mut walter, &b, "walter", 0, 5, 1);
    sign_as(&mut walter, &b, "petra", 2, 5, 1);
    at3(&mut walter, 2 * SEALER_GRACE_SECS);
    let asks = turn_asks(&walter);
    assert_eq!(asks.len(), 1, "walter asked at his turn");
    let known = walter.known_heads();
    wire(&mut walter, "dora", 3, turn_answer(known.clone(), "walter", asks[0], 1, false));
    wire(&mut walter, "petra", 4, turn_answer(known.clone(), "walter", asks[0], 1, true));
    at3(&mut walter, 2 * SEALER_GRACE_SECS + 30);
    assert_eq!(walter.chain.blocks.len(), 1, "petra seals first");
    assert_eq!(walter.chain_sync().seal_waits_on, vec!["petra".to_string()]);
    // her newer answer: she no longer holds it sealable
    wire(&mut walter, "petra", 5, turn_answer(known, "walter", asks[0], 1, false));
    at3(&mut walter, 2 * SEALER_GRACE_SECS + 60);
    assert_eq!(applied_at(&walter, 1), Some(5), "the line ahead is clear");
}

/// D1: dora answers with her block at 1 in her samples: petra seals
/// nothing, asks for that block and holds it once it arrives.
#[test]
fn an_answer_naming_a_block_at_the_target_holds_and_fetches_it() {
    let mut b = Builder::new(&ALL3, 2);
    let mut petra = petra_holds_a_sealable_card(&b);
    petra.note_seat_build(&"dora".to_string(), "0.1.7");
    let ask = petra_asked(&mut petra);
    let x = b.commit(applied(9, json!({ "op": "add_note", "title": "nine" })), &["dora", "walter"]);
    let mut known = petra.known_heads();
    known.insert(0, molt_core::HeightHash { height: 1, hash: super::block_hash(&b.republic_id, &x) });
    petra.chain.lock.outbox.clear();
    wire(&mut petra, "dora", 3, turn_answer(known, "petra", ask, 1, false));
    at3(&mut petra, super::governance::SEALER_GRACE_SECS + 1);
    assert_eq!(petra.chain.blocks.len(), 1, "no own block at 1");
    assert!(petra.chain_behind(), "dora's answer shows her ahead");
    assert!(
        petra.chain.lock.outbox.iter().any(|e| matches!(e.body, WorkspaceEvent::ChainRequest { from_height: 1, turn: None, .. })),
        "petra asks for the block: {:?}",
        petra.chain.lock.outbox.iter().map(|e| &e.body).collect::<Vec<_>>()
    );
    wire(&mut petra, "dora", 4, WorkspaceEvent::Committed(x.clone()));
    at3(&mut petra, super::governance::SEALER_GRACE_SECS + 400);
    assert_eq!(petra.chain.blocks.len(), 2);
    assert_eq!(petra.chain.blocks[1], x, "petra holds dora's block");
}

/// D1: an older seat ahead answers the open form with a plain report; one
/// counted before the ask does not clear it, one after does.
#[test]
fn an_older_seat_ahead_is_cleared_by_a_report_after_the_ask() {
    let b = Builder::new(&ALL3, 2);
    let mut petra = petra_holds_a_sealable_card(&b);
    petra.note_seat_build(&"dora".to_string(), "0.1.6");
    let known = petra.known_heads();
    wire(&mut petra, "dora", 3, WorkspaceEvent::chain_request(2, known.clone()));
    let _ = petra_asked(&mut petra);
    at3(&mut petra, super::governance::SEALER_GRACE_SECS + 1);
    assert_eq!(petra.chain.blocks.len(), 1, "a report before the ask does not clear");
    wire(&mut petra, "dora", 4, WorkspaceEvent::chain_request(2, known));
    at3(&mut petra, super::governance::SEALER_GRACE_SECS + 2);
    assert_eq!(applied_at(&petra, 1), Some(5), "a report after the ask clears");
}

#[test]
fn an_unknown_build_counts_as_older() {
    let b = Builder::new(&ALL3, 2);
    let mut petra = petra_holds_a_sealable_card(&b);
    let _ = petra_asked(&mut petra);
    let known = petra.known_heads();
    wire(&mut petra, "dora", 3, WorkspaceEvent::chain_request(2, known));
    at3(&mut petra, super::governance::SEALER_GRACE_SECS + 1);
    assert_eq!(applied_at(&petra, 1), Some(5));
}

/// D1: the presence door - a seat ahead gone silent left the line.
#[test]
fn a_silent_seat_ahead_leaves_the_wait() {
    use super::sync::SILENT_AFTER_SECS;
    let b = Builder::new(&ALL3, 2);
    let mut petra = petra_holds_a_sealable_card(&b);
    petra.note_seat_build(&"dora".to_string(), "0.1.7");
    let _ = petra_asked(&mut petra);
    let later = super::governance::SEALER_GRACE_SECS + SILENT_AFTER_SECS;
    hear(&mut petra, T + later, &["petra", "walter"]);
    last_heard(&mut petra, "dora", T + super::governance::SEALER_GRACE_SECS);
    petra.drain_held_seals();
    assert_eq!(applied_at(&petra, 1), Some(5), "first in line now");
}

#[test]
fn a_diverged_seat_ahead_leaves_the_wait() {
    let b = Builder::new(&ALL3, 2);
    let mut petra = petra_holds_a_sealable_card(&b);
    petra.note_seat_build(&"dora".to_string(), "0.1.7");
    let _ = petra_asked(&mut petra);
    diverge(&mut petra, "dora");
    at3(&mut petra, super::governance::SEALER_GRACE_SECS + 1);
    assert_eq!(applied_at(&petra, 1), Some(5), "a seat on another branch cannot seal on ours");
}

/// D1: a new device of dora loses her answer and gets one new ask; its
/// answer clears the wait.
#[test]
fn a_new_incarnation_ahead_gets_a_new_ask() {
    let b = Builder::new(&ALL3, 2);
    let mut petra = petra_holds_a_sealable_card(&b);
    petra.note_seat_build(&"dora".to_string(), "0.1.7");
    let ask = petra_asked(&mut petra);
    let known = petra.known_heads();
    wire(&mut petra, "dora", 3, turn_answer(known.clone(), "petra", ask, 1, true));
    petra.reset_peer_accept_window(&"dora".to_string());
    at3(&mut petra, super::governance::SEALER_GRACE_SECS + 1);
    at3(&mut petra, super::governance::SEALER_GRACE_SECS + 2);
    let asks = turn_asks(&petra);
    assert_eq!(asks.len(), 2, "one new ask");
    assert_eq!(petra.chain.blocks.len(), 1);
    wire(&mut petra, "dora", 1, turn_answer(known, "petra", asks[1], 1, false));
    at3(&mut petra, super::governance::SEALER_GRACE_SECS + 3);
    assert_eq!(applied_at(&petra, 1), Some(5));
}

/// D1: the turn answers `st` recorded, as (asker, ask seq, height, sealing).
fn turn_answers(st: &crate::State) -> Vec<(String, u64, u64, bool)> {
    st.chain
        .lock
        .outbox
        .iter()
        .filter_map(|e| match &e.body {
            WorkspaceEvent::ChainRequest { turn: Some(molt_core::TurnFrame::Answer { asker, seq, height, sealing }), .. } => {
                Some((asker.clone(), *seq, *height, *sealing))
            }
            _ => None,
        })
        .collect()
}

fn turn_ask(known: Vec<molt_core::HeightHash>, height: u64) -> WorkspaceEvent {
    let top = known.first().map_or(0, |k| k.height);
    WorkspaceEvent::ChainRequest { from_height: top, known, turn: Some(molt_core::TurnFrame::Ask { height }), held_final: None, final_by_link: false }
}

/// D1: a newer beacon of petra arrived first; her ask is still answered,
/// once, naming her frame.
#[test]
fn a_turn_ask_is_answered_once_even_when_stale() {
    let b = Builder::new(&ALL3, 2);
    let mut dora = seat3("dora", &b);
    let known = dora.known_heads();
    wire(&mut dora, "petra", 10, WorkspaceEvent::chain_request(1, known.clone()));
    dora.chain.lock.outbox.clear();
    wire(&mut dora, "petra", 5, turn_ask(known.clone(), 1));
    wire(&mut dora, "petra", 5, turn_ask(known, 1));
    assert_eq!(turn_answers(&dora), vec![("petra".to_string(), 5, 1, false)]);
    let answer = dora.chain.lock.outbox.iter().find(|e| matches!(e.body, WorkspaceEvent::ChainRequest { turn: Some(_), .. }));
    assert!(
        answer.is_some_and(|e| matches!(&e.body, WorkspaceEvent::ChainRequest { from_height: 2, known, .. } if known.first().is_some_and(|k| k.height == 0))),
        "a head statement: {answer:?}"
    );
    assert_eq!(
        dora.chain.lock.outbox.iter().filter(|e| matches!(e.body, WorkspaceEvent::ChainRequest { .. })).count(),
        1,
        "the answer is the only head report"
    );
}

/// D1: dora holds proposal 5 sealable at 1 inside her pacing round.
#[test]
fn the_answer_says_sealing_when_a_card_is_sealable_at_the_height() {
    let b = Builder::new(&ALL3, 2);
    let mut dora = seat3("dora", &b);
    dora.chain.head_moved_at = T;
    note(&mut dora, "walter", 1, 5, "five");
    sign_as(&mut dora, &b, "dora", 0, 5, 1);
    sign_as(&mut dora, &b, "walter", 2, 5, 1);
    assert_eq!(dora.chain.blocks.len(), 1, "held inside the pacing round");
    let known = dora.known_heads();
    wire(&mut dora, "petra", 3, turn_ask(known.clone(), 1));
    wire(&mut dora, "petra", 4, turn_ask(known, 2));
    assert_eq!(
        turn_answers(&dora),
        vec![("petra".to_string(), 3, 1, true), ("petra".to_string(), 4, 2, false)],
        "sealing only at the height its card is sealable at"
    );
}

#[test]
fn a_plain_head_report_from_a_new_build_does_not_count() {
    let b = Builder::new(&ALL3, 2);
    let mut petra = petra_holds_a_sealable_card(&b);
    petra.note_seat_build(&"dora".to_string(), "0.1.7");
    let _ = petra_asked(&mut petra);
    let known = petra.known_heads();
    wire(&mut petra, "dora", 3, WorkspaceEvent::chain_request(2, known));
    at3(&mut petra, super::governance::SEALER_GRACE_SECS + 1);
    assert_eq!(petra.chain.blocks.len(), 1, "a new build answers the ask itself");
}

fn restored(b: &mut Builder, member: &str, signers: &[&str]) {
    let change = ChainChange::Membership {
        op: MembershipOp::Restored,
        member: member.to_string(),
        identity_pk: b.pk(member),
        nostr_pk: None,
        relays: Vec::new(),
        consent: None,
    };
    b.commit(change, signers);
}

/// [`seat3`] for any genesis roster of `b`.
fn seat_of(member: &str, b: &Builder) -> crate::State {
    let mut st = genesis_seat(member, b, b.blocks.clone());
    st.identity_sk = Some(b.key(member).clone());
    st.nostr = Some(crate::NostrTransport {
        sk: zeroize::Zeroizing::new(vec![7u8; 32]),
        relays: vec!["ws://relay.example".to_string()],
        rotation_seed: [0u8; 32],
    });
    let roster = st.roster();
    let all: Vec<&str> = roster.iter().map(String::as_str).collect();
    hear(&mut st, T, &all);
    st.chain.head_moved_at = T - 100;
    st
}

/// Gap 17: the head restored dora; her fresh device holds none of the
/// open cards, so the next seat in line seals at once instead of waiting
/// out her grace.
#[test]
fn the_seat_the_head_restored_leaves_the_next_sealing_line() {
    let mut b = Builder::new(&ALL3, 2);
    restored(&mut b, "dora", &["petra", "walter"]);
    let mut petra = seat3("petra", &b);
    assert_eq!(petra.turn_holder(2).as_deref(), Some("petra"));
    note(&mut petra, "walter", 1, 5, "five");
    sign_as(&mut petra, &b, "petra", 0, 5, 2);
    sign_as(&mut petra, &b, "walter", 2, 5, 2);
    assert_eq!(applied_at(&petra, 2), Some(5), "sealed without dora's grace");
}

/// Gap 17: a card opened before dora's restore and sealing one block later
/// - dora's device still holds none of it.
#[test]
fn a_restored_seat_stays_out_of_the_line_until_it_signs_a_block() {
    let mut b = Builder::new(&ALL3, 2);
    restored(&mut b, "dora", &["petra", "walter"]);
    b.commit_applied(4, &["petra", "walter"]);
    let mut petra = seat3("petra", &b);
    assert_eq!(petra.sealing_line(3), vec!["petra", "walter", "dora"]);
    note(&mut petra, "walter", 1, 5, "five");
    sign_as(&mut petra, &b, "petra", 0, 5, 3);
    sign_as(&mut petra, &b, "walter", 2, 5, 3);
    assert_eq!(applied_at(&petra, 3), Some(5), "sealed without dora's grace");
}

/// Its signature on a block above its restore is shared evidence the
/// device is in: back in the line.
#[test]
fn a_restored_seat_that_signed_a_block_is_back_in_the_line() {
    let mut b = Builder::new(&ALL3, 2);
    restored(&mut b, "dora", &["petra", "walter"]);
    b.commit_applied(4, &["dora", "petra"]);
    let petra = seat3("petra", &b);
    assert_eq!(petra.sealing_line(3), vec!["dora", "petra", "walter"]);
}

/// Gap 17, three restores at once: dora at 1, erin at 2; at 3 neither
/// heads the line for a card both missed.
#[test]
fn two_fresh_restores_both_stay_out_of_the_line() {
    let seats = ["dora", "erin", "petra", "walter", "zoe"];
    let mut b = Builder::new(&seats, 3);
    restored(&mut b, "dora", &["petra", "walter", "zoe"]);
    restored(&mut b, "erin", &["petra", "walter", "zoe"]);
    let mut petra = seat_of("petra", &b);
    assert_eq!(petra.sealing_line(3), vec!["petra", "walter", "zoe", "dora", "erin"]);
    note(&mut petra, "walter", 1, 5, "five");
    sign_as(&mut petra, &b, "petra", 0, 5, 3);
    sign_as(&mut petra, &b, "walter", 2, 5, 3);
    sign_as(&mut petra, &b, "zoe", 3, 5, 3);
    assert_eq!(applied_at(&petra, 3), Some(5), "sealed without a fallback grace");
}

/// Every reader of the line agrees, the fresh device's own included: it
/// serves and re-pushes nothing as first in line, and leads no ballot.
#[test]
fn every_reader_of_the_line_leaves_the_fresh_restore_out() {
    let mut b = Builder::new(&ALL3, 2);
    restored(&mut b, "dora", &["petra", "walter"]);
    let petra = seat3("petra", &b);
    let dora = seat3("dora", &b);
    for st in [&petra, &dora] {
        assert_eq!(st.turn_holder(2).as_deref(), Some("petra"));
        assert_eq!(st.lock_line(2), vec!["petra", "walter", "dora"]);
    }
    assert!(petra.first_in_line());
    assert!(!dora.first_in_line());
}

/// The fresh device alone: its line is never empty, so it holds the duties
/// of the first seat.
#[test]
fn a_fresh_restore_heard_alone_still_heads_its_line() {
    let mut b = Builder::new(&ALL3, 2);
    restored(&mut b, "dora", &["petra", "walter"]);
    let mut dora = seat3("dora", &b);
    hear(&mut dora, T + 1000, &[]);
    assert_eq!(dora.sealing_line(2), vec!["dora"]);
    assert_eq!(dora.turn_holder(2).as_deref(), Some("dora"));
    assert!(dora.first_in_line());
}

/// 5e's cut tick ranks by the line: a fresh restore ranks last, so it is
/// no second rank-0 proposer.
#[test]
fn a_fresh_restore_ranks_last_for_the_cut_tick() {
    use super::checkpoint::AUTO_CHECKPOINT_MIN_LEN;
    let mut b = Builder::new(&ALL3, 2);
    restored(&mut b, "dora", &["petra", "walter"]);
    for id in 0..AUTO_CHECKPOINT_MIN_LEN {
        b.commit_applied(u64::try_from(id + 100).expect("small id"), &["petra", "walter"]);
    }
    let cut = |member: &str| {
        let mut st = seat_of(member, &b);
        let now = T + 10;
        hear(&mut st, now, &ALL3);
        st.chain.head_moved_at = now - SEAL_PACE_SECS - 1;
        let head = st.chain.blocks.last().expect("head").clone();
        let id = st.block_id_of(&head);
        for seat in ALL3.iter().filter(|m| **m != member) {
            st.chain.peer_on_branch.insert((*seat).to_string(), (0, head.height, id.clone(), 0));
        }
        st.auto_checkpoint_tick();
        st.chain.proposal_changes.values().any(|c| matches!(c, ChainChange::Checkpoint { .. }))
    };
    assert!(cut("petra"), "rank 0 proposes");
    assert!(!cut("dora"), "the fresh restore waits its rank");
}

/// Since block-v2 a block's identity leaves out its signers, so two seats
/// can hold one block with different signer lists and readmit a restored
/// seat at different times. A cut carries every signature on every copy.
#[test]
fn copies_of_one_block_may_readmit_apart_and_a_cut_readmits_alike() {
    use molt_core::chain::BLOCK_V2_FEATURE;
    let mut b = Builder::new_with_features(&ALL3, 2, &[BLOCK_V2_FEATURE], false);
    restored(&mut b, "dora", &["petra", "walter"]);
    let (mut one, mut two) = (b.clone(), b.clone());
    one.commit_applied(4, &["petra", "walter"]);
    two.commit_applied(4, &["dora", "petra"]);
    let (petra, walter) = (seat_of("petra", &one), seat_of("walter", &two));
    let (a, c) = (one.blocks.last().expect("a"), two.blocks.last().expect("c"));
    assert_eq!(petra.block_id_of(a), walter.block_id_of(c), "one block");
    assert_eq!(petra.sealing_line(3), vec!["petra", "walter", "dora"]);
    assert_eq!(walter.sealing_line(3), vec!["dora", "petra", "walter"]);

    for copy in [&mut one, &mut two] {
        let hash = checkpoint_state_hash(&checkpoint_state(&copy.blocks, 2).expect("state"));
        copy.commit(ChainChange::Checkpoint { upto: 2, state_hash: hash }, &ALL3);
    }
    let (petra, walter) = (seat_of("petra", &one), seat_of("walter", &two));
    assert_eq!(petra.sealing_line(4), vec!["dora", "petra", "walter"], "a full holder");
    assert_eq!(walter.sealing_line(4), petra.sealing_line(4));
}

/// The memo of the fresh seats follows the head at one asked height.
#[test]
fn the_fresh_memo_follows_a_new_head() {
    let mut b = Builder::new(&ALL3, 2);
    restored(&mut b, "dora", &["petra", "walter"]);
    let mut petra = seat3("petra", &b);
    assert_eq!(petra.sealing_line(3), vec!["petra", "walter", "dora"]);
    let next = b.commit(applied(4, json!({ "op": "add_note", "id": 4 })), &["dora", "walter"]);
    petra.receive_block_from("walter", next);
    assert_eq!(petra.chain.blocks.len(), 3);
    assert_eq!(petra.sealing_line(3), vec!["dora", "petra", "walter"]);
}

/// The same readmission on a seat whose chain starts at the cut's base.
#[test]
fn a_cut_readmits_on_a_seat_that_starts_from_its_base() {
    let mut b = Builder::new(&ALL3, 2);
    restored(&mut b, "dora", &["petra", "walter"]);
    // no transport: the cut seals on its signatures alone
    let mut walter = genesis_seat("walter", &b, b.blocks.clone());
    walter.identity_sk = Some(b.key("walter").clone());
    hear(&mut walter, T, &ALL3);
    assert_eq!(walter.sealing_line(2), vec!["petra", "walter", "dora"]);
    let hash = checkpoint_state_hash(&checkpoint_state(&b.blocks, 1).expect("state"));
    walter.receive_checkpoint_proposal(40, 1, &hash, false);
    let change = ChainChange::Checkpoint { upto: 1, state_hash: hash };
    for seat in ["petra", "dora"] {
        let sig = identity_sign(b.key(seat), &approval_bytes(&b.republic_id, 2, &change));
        walter.receive_approval(40, seat, 2, &sig);
    }
    assert_eq!(walter.chain.blocks.len(), 1, "only the cut's base is held");
    assert_eq!(walter.sealing_line(3), vec!["dora", "petra", "walter"]);
}

/// The corner: only the fresh device holds the signatures. It is last in
/// its own line, so it asks after its turn and the fallback seals.
#[test]
fn a_fresh_restore_holding_the_only_signatures_still_seals_by_fallback() {
    let mut b = Builder::new(&ALL3, 2);
    restored(&mut b, "dora", &["petra", "walter"]);
    let mut dora = seat3("dora", &b);
    note(&mut dora, "walter", 1, 5, "five");
    sign_as(&mut dora, &b, "dora", 0, 5, 2);
    sign_as(&mut dora, &b, "walter", 2, 5, 2);
    assert_eq!(dora.chain.blocks.len(), 2, "petra and walter first");
    let turn = 2 * SEALER_GRACE_SECS;
    let at = |st: &mut crate::State, secs: u64| {
        hear(st, T + secs, &ALL3);
        st.drain_held_seals();
    };
    at(&mut dora, turn - 1);
    assert_eq!(dora.chain.blocks.len(), 2, "inside the others' graces");
    at(&mut dora, turn);
    let asks = turn_asks(&dora);
    assert_eq!(asks.len(), 1, "dora asks the seats ahead");
    // D1: both seats ahead answer that they hold nothing sealable at 2
    let known = dora.known_heads();
    for (seq, seat) in [(3, "petra"), (4, "walter")] {
        dora.note_seat_build(&seat.to_string(), "0.1.7");
        at(&mut dora, turn + seq);
        assert_eq!(dora.chain.blocks.len(), 2, "{seat} not answered yet");
        wire(&mut dora, seat, seq, turn_answer(known.clone(), "dora", asks[0], 2, false));
    }
    at(&mut dora, turn + 5);
    assert_eq!(applied_at(&dora, 2), Some(5), "the fallback seals");
}

/// B5 (N6): a relay change is not signed while the chain is forked - not
/// even the proposer's own co-signature. The decision is held and signed
/// once the fork is decided, and the change seals on the one chain.
#[test]
fn a_relay_change_waits_for_a_healed_chain() {
    let base = Builder::new(&["petra", "walter"], 2);
    let mut a = base.clone();
    let mut c = base.clone();
    for id in [1, 2, 3] {
        a.commit_applied(id, &["petra", "walter"]);
        c.commit_applied(id + 10, &["petra", "walter"]);
    }
    let rid = &base.republic_id;
    let (win, lose) = if block_hash(rid, &a.blocks[1]) < block_hash(rid, &c.blocks[1]) { (a, c) } else { (c, a) };
    let mut walter = chain_signer("walter", &lose, lose.blocks.clone());
    walter.receive_block_from("petra", win.blocks[3].clone());
    assert!(!walter.chain.fork_candidates.is_empty(), "the fork is known");

    let relays = json!({ "op": "set_relays", "value": "wss://relay.one" });
    let id = propose(&mut walter, Surface::Organization, relays.clone());
    assert!(!walter.own_signature_stands(id), "no signature on a forked chain");
    assert_eq!(walter.sign_blocker(id).as_deref(), Some("relays wait: chain diverged"));

    walter.receive_block_from("petra", win.blocks[2].clone());
    walter.receive_block_from("petra", win.blocks[1].clone());
    assert_eq!(walter.chain.blocks, win.blocks, "the fork is decided");
    walter.cmd_net_delivery_tick().expect("tick");
    assert!(walter.own_signature_stands(id), "the held decision is signed now");

    // the reorg asked above the head: behind until that ask retires
    // (`chain_catchup=retired reason=nobody_holds`, pinned in sync_tests)
    assert_eq!(walter.chain.catchup_from, Some(4));
    walter.chain.catchup_from = None;
    petra_signs(&mut walter, &win, 1, id, 4);
    assert_eq!(walter.chain.blocks.len(), 5, "sealed on the one chain");
    assert!(matches!(&walter.chain.blocks[4].change, ChainChange::Applied { proposal_id, .. } if *proposal_id == id));
}

/// `st` last heard `seat` at `at` (the presence view `hear` built).
fn last_heard(st: &mut crate::State, seat: &str, at: u64) {
    let ws = st.session.workspaces.iter_mut().find(|w| w.id == "w-b6").expect("heard");
    ws.members.iter_mut().find(|m| m.name == seat).expect("a seat").last_seen = at;
}

fn diverge(st: &mut crate::State, seat: &str) {
    st.chain.diverged.insert(
        seat.to_string(),
        molt_core::ChainDivergence { peer: seat.to_string(), since_height: 0, seen_ts: 1 },
    );
}

/// A 2-of-3 signing seat without a Nostr transport (no pacing).
fn signer3(member: &str, b: &Builder) -> crate::State {
    let mut st = chain_peer_3(member, b);
    st.identity_sk = Some(b.key(member).clone());
    hear(&mut st, T, &ALL3);
    st
}

/// C1: a diverged seat gone silent for good (an old device switched off)
/// holds neither a relay change nor a cut - only it could clear its entry.
/// While it still talks, both wait.
#[test]
fn a_silent_diverged_seat_holds_no_relay_change_or_cut() {
    use super::sync::SILENT_AFTER_SECS;
    let b = Builder::new(&ALL3, 2);
    let mut walter = signer3("walter", &b);
    diverge(&mut walter, "dora");
    let id = propose(&mut walter, Surface::Organization, json!({ "op": "set_relays", "value": "wss://relay.one" }));
    assert_eq!(walter.sign_blocker(id).as_deref(), Some(super::governance::RELAYS_WAIT));
    assert!(!walter.own_signature_stands(id));
    assert!(walter.cmd_propose_checkpoint().is_err(), "a talking diverged seat holds the cut");

    hear(&mut walter, T + SILENT_AFTER_SECS, &["petra", "walter"]);
    last_heard(&mut walter, "dora", T);
    walter.cmd_net_delivery_tick().expect("tick");
    assert!(walter.own_signature_stands(id), "the held relay decision signs");
    sign_as(&mut walter, &b, "petra", 1, id, 1);
    assert_eq!(applied_at(&walter, 1), Some(id), "the relay change seals");
    walter.cmd_propose_checkpoint().expect("the cut proposes");
}

/// C2: a proposal sealable at T0 and then withdrawn leaves no "sealable
/// since" behind - a proposal sealable hours later starts its own wait,
/// or rank 1 seals at once beside the turn-holder.
#[test]
fn a_withdrawn_proposal_leaves_no_stale_wait() {
    let b = Builder::new(&ALL3, 2);
    let mut petra = seat3("petra", &b);
    let one = propose(&mut petra, Surface::Memory, json!({ "op": "add_note", "title": "one" }));
    sign_as(&mut petra, &b, "walter", 1, one, 1);
    assert_eq!(petra.chain.blocks.len(), 1, "dora's turn first");
    petra.cmd_withdraw(ProposalId(one), None).expect("withdraws");
    hear(&mut petra, T + 3_600, &ALL3);
    petra.drain_held_seals();
    let two = propose(&mut petra, Surface::Memory, json!({ "op": "add_note", "title": "two" }));
    sign_as(&mut petra, &b, "walter", 2, two, 1);
    assert_eq!(petra.chain.blocks.len(), 1, "the new proposal waits dora's grace");
}

/// C3: a seat on another branch cannot seal on ours - it leaves the
/// line, so the next seat seals at once instead of after a grace.
#[test]
fn a_diverged_seat_leaves_the_sealing_line() {
    let b = Builder::new(&ALL3, 2);
    let mut petra = seat3("petra", &b);
    diverge(&mut petra, "dora");
    assert_eq!(petra.turn_holder(1).as_deref(), Some("petra"));
    note(&mut petra, "walter", 1, 5, "five");
    sign_as(&mut petra, &b, "petra", 0, 5, 1);
    sign_as(&mut petra, &b, "walter", 2, 5, 1);
    assert_eq!(applied_at(&petra, 1), Some(5), "no grace for a seat that cannot seal here");
}

/// C4: an approval one block ahead, relayed under another seat's name
/// with a junk signature, never displaces the genuine parked one - with
/// the card known or not yet.
#[test]
fn junk_does_not_displace_a_parked_approval() {
    let junk = "00".repeat(64);
    for card_first in [true, false] {
        let mut b = Builder::new(&ALL3, 2);
        let mut walter = signer3("walter", &b);
        b.commit_applied(3, &["petra", "dora"]);
        let sig = petra_at_2(&b);
        let approve = |by: &str, sig: &str| WorkspaceEvent::Approved {
            id: ProposalId(4),
            by: by.to_string(),
            height: 2,
            sig: sig.to_string(),
        };
        if card_first {
            note(&mut walter, "petra", 1, 4, "four");
        }
        wire(&mut walter, "petra", 2, approve("petra", &sig));
        wire(&mut walter, "dora", 3, approve("petra", &junk));
        if !card_first {
            note(&mut walter, "petra", 1, 4, "four");
        }
        walter.receive_block_from("dora", b.blocks[1].clone());
        assert_eq!(walter.chain.blocks.len(), 2);
        assert_eq!(walter.chain_approval_count(4), 1, "card first {card_first}: petra's vote stands");
    }
}

/// C4: one seat flooding the park with relayed junk cannot crowd out
/// another seat's approval.
#[test]
fn a_flood_from_one_sender_does_not_fill_the_park() {
    let mut b = Builder::new(&ALL3, 2);
    let mut walter = signer3("walter", &b);
    b.commit_applied(3, &["petra", "dora"]);
    let junk = "00".repeat(64);
    for (seq, id) in (10..400u64).enumerate() {
        let seq = u64::try_from(seq).expect("small") + 10;
        let body = WorkspaceEvent::Approved { id: ProposalId(id), by: "petra".to_string(), height: 2, sig: junk.clone() };
        wire(&mut walter, "dora", seq, body);
    }
    let sig = petra_at_2(&b);
    wire(&mut walter, "petra", 2, WorkspaceEvent::Approved { id: ProposalId(4), by: "petra".to_string(), height: 2, sig });
    note(&mut walter, "petra", 1, 4, "four");
    walter.receive_block_from("petra", b.blocks[1].clone());
    assert_eq!(walter.chain_approval_count(4), 1, "petra's vote was parked");
}

/// Petra's signature on card 4 ("four") at height 2.
fn petra_at_2(b: &Builder) -> String {
    let mut scratch = signer3("dora", b);
    note(&mut scratch, "petra", 1, 4, "four");
    let change = scratch.proposal_change(4).expect("change");
    identity_sign(b.key("petra"), &approval_bytes(&b.republic_id, 2, &change))
}

/// C7: an approval parked one block ahead is released by a re-base onto
/// another branch and counts there - not cleared with the old branch's
/// signatures.
#[test]
fn a_reorg_keeps_the_approvals_it_releases_from_the_park() {
    let base = Builder::new(&["petra", "walter"], 2);
    let mut a = base.clone();
    let mut c = base.clone();
    for id in [1, 2, 3] {
        a.commit_applied(id, &["petra", "walter"]);
        c.commit_applied(id + 10, &["petra", "walter"]);
    }
    let rid = &base.republic_id;
    let (mut win, lose) = if block_hash(rid, &a.blocks[1]) < block_hash(rid, &c.blocks[1]) { (a, c) } else { (c, a) };
    win.commit_applied(4, &["petra", "walter"]);
    let mut walter = chain_signer("walter", &lose, lose.blocks.clone());
    note(&mut walter, "petra", 1, 30, "thirty");
    let change = walter.proposal_change(30).expect("change");
    let sig = identity_sign(win.key("petra"), &approval_bytes(rid, 5, &change));
    wire(&mut walter, "petra", 2, WorkspaceEvent::Approved { id: ProposalId(30), by: "petra".to_string(), height: 5, sig });
    assert_eq!(walter.chain_approval_count(30), 0, "parked at head+2");
    for h in [4, 3, 2, 1] {
        walter.receive_block_from("petra", win.blocks[h].clone());
    }
    assert_eq!(walter.chain.blocks, win.blocks, "re-based onto the other branch");
    assert_eq!(walter.chain_approval_count(30), 1, "the released vote counts");
}

/// C1: fork candidates need no peer to clear - they expire.
#[test]
fn fork_candidates_expire_without_their_sender() {
    let mut b = Builder::new(&ALL3, 2);
    let mut walter = signer3("walter", &b);
    b.commit_applied(4, &["petra", "dora"]);
    walter.chain.fork_candidates.insert(1, b.blocks[1].clone());
    walter.chain_heal_tick();
    assert!(walter.chain_unsettled());
    walter.presence.clock_override = Some(T + 1_200);
    walter.chain_heal_tick();
    assert!(!walter.chain_unsettled(), "expired after 1200 s");
}

#[tokio::test]
async fn meet_a_held_vote_needs_its_snapshot_even_on_retry() {
    check_held_vote(false).await;
}

#[tokio::test]
async fn meet_an_oversize_snapshot_cannot_confirm_a_held_vote() {
    check_held_vote(true).await;
}

async fn check_held_vote(too_large: bool) {
    let seats = ["a", "b", "c"];
    let b = Builder::new(&seats, 2);
    let (mut st, _tmp, dir) = crate::tests::stored_chain_signer(&b, "c", &seats);
    hear(&mut st, T, &seats);
    wire(&mut st, "a", 1, WorkspaceEvent::Proposed {
        id: ProposalId(4), surface: Surface::Organization,
        payload: json!({"op":"set_relays", "value":"wss://relay.invalid"}),
    });
    diverge(&mut st, "b");
    let handle = st.active.as_ref().expect("stored").handle.clone();
    let path = dir.join("snapshots");
    if !too_large {
        std::fs::rename(&path, dir.join("before")).expect("move aside");
        std::fs::write(&path, []).expect("block snapshots");
    }
    for attempt in 0..3 {
        if too_large {
            handle.__seam().snapshot_too_large.store(attempt < 2, std::sync::atomic::Ordering::SeqCst);
        } else if attempt == 2 {
            std::fs::remove_file(&path).expect("unblock");
            std::fs::rename(dir.join("before"), &path).expect("restore");
        }
        let vote = st.cmd_approve(ProposalId(4), None).expect("held");
        assert!(matches!(vote, Reply::Vote { held: Some(_), .. }));
        let (tx, rx) = tokio::sync::oneshot::channel();
        st.deferred_reply = Some(tx);
        let result = match st.sync_votes(Ok(vote)) {
            Some(r) => r,
            None => rx.await.expect("reply"),
        };
        assert!(handle.flush_blocking(), "log is healthy");
        if attempt < 2 {
            assert!(matches!(result, Err(molt_core::MoltError::Storage(_))), "{result:?}");
        } else {
            result.expect("saved");
        }
    }
    st.active.take().expect("active").handle.close(None);
    let (_, loaded) = molt_storage::open_workspace(&dir).expect("open");
    assert!(loaded.snapshot.expect("saved").state.own_approvals.contains(&4));
}

/// C5: an explicit approve of a relay change on a forked chain is held,
/// not refused; the held decision survives a hard restart and is signed
/// once the chain heals without a head move.
#[test]
fn an_approve_of_a_relay_change_is_held_through_a_restart() {
    let b = Builder::new(&ALL3, 2);
    let (mut walter, _tmp, dir) = crate::tests::stored_chain_signer(&b, "walter", &ALL3);
    hear(&mut walter, T, &ALL3);
    let relays = json!({ "op": "set_relays", "value": "wss://relay.one" });
    wire(&mut walter, "petra", 1, WorkspaceEvent::Proposed { id: ProposalId(4), surface: Surface::Organization, payload: relays });
    diverge(&mut walter, "dora");
    let reply = walter.cmd_approve(ProposalId(4), None).expect("held, not refused");
    let Reply::Vote { held, .. } = reply else {
        panic!("unexpected reply {reply:?}");
    };
    assert_eq!(held.as_deref(), Some("held - chain diverged"));
    assert!(!walter.own_signature_stands(4), "nothing signed on a forked chain");

    let mut back = crate::tests::reopen_chain_signer(walter, &dir, &b, "walter", false);
    assert!(back.chain.own_approvals.contains_key(&4), "the held decision survives the restart");
    hear(&mut back, T, &ALL3);
    diverge(&mut back, "dora");
    back.sign_held_approvals();
    assert!(!back.own_signature_stands(4), "still forked");
    back.clear_divergence("dora");
    assert!(back.own_signature_stands(4), "signed on the heal");
    assert_eq!(back.chain.blocks.len(), 1, "no head move");
}

/// Field run v0.1.6: a seat still catching up meets a valid approval for
/// a height its chain has not reached. It keeps it (no WARN) and counts it
/// once the chain gets there; a level seat still drops and warns.
#[test]
fn an_approval_ahead_of_a_catching_up_chain_waits_for_it() {
    let mut b = Builder::new(&["petra", "walter", "dora"], 2);
    for id in 1..=3 {
        b.commit_applied(id, &["petra", "dora"]);
    }
    let mut walter = chain_signer("walter", &b, b.blocks[..2].to_vec());
    walter.chain.catchup_from = Some(2);
    walter.chain.peer_heights.insert("petra".to_string(), 3);
    let id = 9u64;
    let payload = json!({ "op": "add_note", "title": "ahead" });
    wire(&mut walter, "petra", 1, WorkspaceEvent::Proposed { id: ProposalId(id), surface: Surface::Memory, payload });
    let (_, logs) = debug_capture(|| petra_signs(&mut walter, &b, 2, id, 4));
    assert!(!logs.contains("WARN"), "catching up, the approval is no fault: {logs}");
    assert_eq!(walter.chain_approval_count(id), 0, "not counted yet");
    for blk in [&b.blocks[2], &b.blocks[3]] {
        walter.receive_block_from("dora", blk.clone());
    }
    assert_eq!(walter.chain.head.as_ref().map(|h| h.height), Some(3));
    assert_eq!(walter.chain_approval_count(id), 1, "petra's vote counts at its height");

    let mut level = chain_signer("walter", &b, b.blocks[..2].to_vec());
    wire(&mut level, "petra", 1, WorkspaceEvent::Proposed { id: ProposalId(id), surface: Surface::Memory, payload: json!({ "op": "add_note", "title": "ahead" }) });
    let (_, logs) = debug_capture(|| petra_signs(&mut level, &b, 2, id, 4));
    assert!(logs.contains("WARN") && logs.contains("implausible future height"), "{logs}");
}

/// Review lane H #1a: a seat behind holds m signatures for its head+1 -
/// stale ones of a race lost elsewhere. It does not seal; caught up, the
/// stale set lies below its target and is dropped, so nothing stale seals.
#[test]
fn a_seat_behind_never_seals_and_seals_nothing_stale_once_level() {
    a_seat_behind_never_seals_body();
}

/// Review lane H round 3 #2: behind, the reply claims no sealing round,
/// and the own signature is handed once to the seats that can seal.
#[test]
fn a_seat_behind_says_no_sealing_and_hands_its_signature_on_once() {
    let b = Builder::new(&["petra", "walter", "dora"], 2);
    let mut walter = chain_signer("walter", &b, b.blocks.clone());
    walter.nostr = Some(crate::NostrTransport {
        sk: zeroize::Zeroizing::new(vec![7u8; 32]),
        relays: vec!["ws://relay.example".to_string()],
        rotation_seed: [0u8; 32],
    });
    walter.presence.clock_override = Some(1_000);
    walter.chain.head_moved_at = 900;
    walter.chain.catchup_since = 1_000;
    walter.chain.catchup_from = Some(1);
    let id = 9u64;
    let payload = json!({ "op": "add_note", "title": "behind" });
    wire(&mut walter, "petra", 1, WorkspaceEvent::Proposed { id: ProposalId(id), surface: Surface::Memory, payload });
    petra_signs(&mut walter, &b, 2, id, 1);
    crate::chain::RECORDED_CHAIN.with(|r| r.borrow_mut().clear());
    let reply = walter.cmd_approve(ProposalId(id), None).expect("approves");
    let Reply::Vote { approvals, held_for_secs, state, .. } = reply else {
        panic!("unexpected reply {reply:?}");
    };
    assert_eq!((approvals, state, held_for_secs), (2, ProposalState::Proposed, None), "no sealing round claimed");
    assert!(!walter.view(id, &walter.proposals[&id]).sealing);
    let sent = || crate::chain::RECORDED_CHAIN.with(|r| r.borrow().iter().filter(|e| e.0 == "approved").count());
    assert_eq!(sent(), 2, "the vote and one hand-over");
    walter.cmd_net_delivery_tick().expect("tick");
    assert_eq!(sent(), 2, "handed over once");
    assert_eq!(walter.chain.head.as_ref().map(|h| h.height), Some(0), "behind: no seal");
}

/// Review lane H round 3 #3: the open ask's bound. `walter` at head 1
/// asked from 2 at t = 1 000; dora is silent (never heard).
fn asking_walter() -> (crate::State, Builder) {
    let mut b = Builder::new(&["petra", "walter", "dora"], 2);
    b.commit_applied(1, &["petra", "walter"]);
    let mut walter = chain_signer("walter", &b, b.blocks.clone());
    walter.presence.clock_override = Some(1_000);
    walter.chain.catchup_since = 1_000;
    walter.chain.catchup_from = Some(2);
    (walter, b)
}

#[test]
fn an_unanswered_ask_holds_for_twenty_seconds_only() {
    let (mut walter, _) = asking_walter();
    assert!(walter.chain_behind());
    walter.presence.clock_override = Some(1_019);
    assert!(walter.chain_behind(), "within the bound");
    walter.presence.clock_override = Some(1_020);
    assert!(!walter.chain_behind(), "released after 20 s");
}

#[test]
fn an_ask_releases_once_every_heard_seat_showed_a_head_at_or_below_mine() {
    let (mut walter, b) = asking_walter();
    hear(&mut walter, 1_000, &["walter", "petra"]);
    let top = molt_core::HeightHash { height: 1, hash: block_hash(&b.republic_id, &b.blocks[1]) };
    walter.presence.clock_override = Some(1_002);
    wire(&mut walter, "petra", 5, WorkspaceEvent::chain_request(1, vec![top]));
    assert!(!walter.chain_behind(), "petra is level, dora silent: released early");
}

#[test]
fn a_peer_with_a_higher_head_holds_past_the_bound() {
    let (mut walter, _) = asking_walter();
    walter.chain.peer_heights.insert("petra".to_string(), 5);
    walter.presence.clock_override = Some(5_000);
    assert!(walter.chain_behind(), "a peer ahead holds");
}

fn a_seat_behind_never_seals_body() {
    let mut b = Builder::new(&["petra", "walter", "dora"], 2);
    b.commit_applied(1, &["petra", "dora"]);
    let mut walter = chain_signer("walter", &b, b.blocks.clone());
    walter.presence.clock_override = Some(1_000);
    walter.chain.catchup_since = 1_000;
    walter.chain.catchup_from = Some(2);
    let id = 9u64;
    let payload = json!({ "op": "add_note", "title": "lost" });
    wire(&mut walter, "petra", 1, WorkspaceEvent::Proposed { id: ProposalId(id), surface: Surface::Memory, payload });
    petra_signs(&mut walter, &b, 2, id, 2);
    walter.cmd_approve(ProposalId(id), None).expect("approves");
    assert_eq!(walter.chain_approval_count(id), 2, "m signatures held");
    assert_eq!(walter.chain.head.as_ref().map(|h| h.height), Some(1), "behind: no seal");
    walter.cmd_net_delivery_tick().expect("tick");
    assert_eq!(walter.chain.head.as_ref().map(|h| h.height), Some(1), "nor on the tick");

    b.commit_applied(2, &["petra", "dora"]);
    walter.receive_block_from("dora", b.blocks[2].clone());
    walter.chain.catchup_from = None;
    walter.cmd_net_delivery_tick().expect("tick");
    assert_eq!(walter.chain.head.as_ref().map(|h| h.height), Some(2), "only the block it caught up on");
    assert_eq!(walter.chain_approval_count(id), 1, "petra's stale signature is gone, the own one re-signed");
}

/// Review lane H #1b: a held future approval counts only once the seat is
/// level, not when its head reaches the height while still behind.
#[test]
fn a_held_future_approval_counts_only_once_level() {
    let mut b = Builder::new(&["petra", "walter", "dora"], 2);
    for id in 1..=3 {
        b.commit_applied(id, &["petra", "dora"]);
    }
    let mut walter = chain_signer("walter", &b, b.blocks[..2].to_vec());
    walter.presence.clock_override = Some(1_000);
    walter.chain.catchup_since = 1_000;
    walter.chain.catchup_from = Some(9);
    walter.chain.peer_heights.insert("petra".to_string(), 3);
    let id = 9u64;
    let payload = json!({ "op": "add_note", "title": "ahead" });
    wire(&mut walter, "petra", 1, WorkspaceEvent::Proposed { id: ProposalId(id), surface: Surface::Memory, payload });
    petra_signs(&mut walter, &b, 2, id, 4);
    for blk in [&b.blocks[2], &b.blocks[3]] {
        walter.receive_block_from("dora", blk.clone());
    }
    walter.chain.catchup_from = Some(9);
    walter.judge_parked_approvals();
    assert_eq!(walter.chain_approval_count(id), 0, "at its height but still behind: held");
    walter.chain.catchup_from = None;
    walter.chain.peer_heights.clear();
    walter.cmd_net_delivery_tick().expect("tick");
    assert_eq!(walter.chain_approval_count(id), 1, "level: it counts");
}

/// Review lane H #3: a copy relayed under petra's name never displaces
/// petra's own frame, and a height beyond every known head + 1 is dropped.
#[test]
fn a_relayed_future_approval_never_displaces_the_signers_own() {
    let mut b = Builder::new(&["petra", "walter", "dora"], 2);
    for id in 1..=3 {
        b.commit_applied(id, &["petra", "dora"]);
    }
    let mut walter = chain_signer("walter", &b, b.blocks[..2].to_vec());
    walter.chain.peer_heights.insert("petra".to_string(), 3);
    walter.chain.peer_heights.insert("dora".to_string(), 3);
    let id = 9u64;
    let payload = json!({ "op": "add_note", "title": "ahead" });
    wire(&mut walter, "petra", 1, WorkspaceEvent::Proposed { id: ProposalId(id), surface: Surface::Memory, payload });
    let relayed = |height: u64| WorkspaceEvent::Approved { id: ProposalId(id), by: "petra".to_string(), height, sig: "ab".repeat(64) };
    wire(&mut walter, "dora", 1, relayed(1_000_000_000_000));
    assert!(walter.chain.future_approvals.is_empty(), "beyond every known head + 1: dropped");

    petra_signs(&mut walter, &b, 2, id, 4);
    wire(&mut walter, "dora", 2, relayed(4));
    let held = walter.chain.future_approvals.get(&(id, "petra".to_string())).expect("held");
    assert_eq!(held.via, "petra", "the own frame stays");

    let mut walter2 = chain_signer("walter", &b, b.blocks[..2].to_vec());
    walter2.chain.peer_heights.insert("petra".to_string(), 3);
    let payload = json!({ "op": "add_note", "title": "ahead" });
    wire(&mut walter2, "petra", 1, WorkspaceEvent::Proposed { id: ProposalId(id), surface: Surface::Memory, payload });
    wire(&mut walter2, "dora", 1, relayed(4));
    petra_signs(&mut walter2, &b, 2, id, 4);
    let held = walter2.chain.future_approvals.get(&(id, "petra".to_string())).expect("held");
    assert_eq!(held.via, "petra", "the own frame displaces a relayed copy");
    for blk in [&b.blocks[2], &b.blocks[3]] {
        walter2.receive_block_from("dora", blk.clone());
    }
    walter2.chain.peer_heights.clear();
    walter2.cmd_net_delivery_tick().expect("tick");
    assert_eq!(walter2.chain_approval_count(id), 1, "petra's real vote counts");
}

/// A held approval the chain never reaches goes once the seat is level.
#[test]
fn a_held_future_approval_goes_once_level() {
    let mut b = Builder::new(&["petra", "walter", "dora"], 2);
    for id in 1..=2 {
        b.commit_applied(id, &["petra", "dora"]);
    }
    let mut walter = chain_signer("walter", &b, b.blocks[..2].to_vec());
    walter.chain.catchup_from = Some(2);
    walter.chain.peer_heights.insert("petra".to_string(), 8);
    let id = 9u64;
    let payload = json!({ "op": "add_note", "title": "ahead" });
    wire(&mut walter, "petra", 1, WorkspaceEvent::Proposed { id: ProposalId(id), surface: Surface::Memory, payload });
    petra_signs(&mut walter, &b, 2, id, 9);
    assert_eq!(walter.chain.future_approvals.len(), 1);
    walter.receive_block_from("dora", b.blocks[2].clone());
    walter.chain.catchup_from = None;
    walter.chain.peer_heights.clear();
    walter.judge_parked_approvals();
    assert!(walter.chain.future_approvals.is_empty());
}

/// The log capture of [`crate::wake::tests::capture`], at DEBUG - for the
/// lines the default (INFO) level must keep out.
fn debug_capture<T>(run: impl FnOnce() -> T) -> (T, String) {
    #[derive(Clone, Default)]
    struct Sink(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);
    impl std::io::Write for Sink {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0.lock().expect("lock").extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let sink = Sink::default();
    let writer = sink.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_ansi(false)
        .with_max_level(tracing::Level::DEBUG)
        .with_writer(move || writer.clone())
        .finish();
    let out = crate::tests::with_log(subscriber, run);
    let logs = String::from_utf8(sink.0.lock().expect("lock").clone()).expect("utf8");
    (out, logs)
}

/// Gap 26: the day log of a level republic stays quiet. A duplicate
/// proposal frame and an ignored or repeated-parked withdraw log at
/// DEBUG; only a first sight stays at INFO.
#[test]
fn duplicate_governance_frames_log_at_debug_only() {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");
    let _guard = rt.enter();
    let b = Builder::new(&ALL3, 2);
    let mut walter = chain_peer_3("walter", &b);
    let card = |v: &str| WorkspaceEvent::Proposed {
        id: ProposalId(8),
        surface: Surface::Organization,
        payload: json!({ "op": "set_name", "value": v }),
    };
    let (_, first) = crate::wake::tests::capture(|| wire(&mut walter, "petra", 1, card("One")));
    assert!(first.contains("proposal received"), "{first}");
    let (_, dup) = crate::wake::tests::capture(|| wire(&mut walter, "petra", 2, card("One")));
    assert!(!dup.contains("proposal received"), "a duplicate stays out of the info log: {dup}");
    let (_, dup_debug) = debug_capture(|| wire(&mut walter, "petra", 3, card("One")));
    assert!(dup_debug.contains("proposal received"), "{dup_debug}");

    let withdraw = |id: u64| WorkspaceEvent::Withdrawn {
        id: ProposalId(id),
        by: "petra".to_string(),
    };
    // a registered withdraw stays loud; its ignored duplicate does not
    let petra_card = |v: &str| WorkspaceEvent::Proposed {
        id: ProposalId(14),
        surface: Surface::Organization,
        payload: json!({ "op": "set_name", "value": v }),
    };
    wire(&mut walter, "petra", 4, petra_card("Fourteen"));
    let (_, w1) = crate::wake::tests::capture(|| wire(&mut walter, "petra", 5, withdraw(14)));
    assert!(w1.contains("withdraw_received") && w1.contains("Withdrawn"), "{w1}");
    let (_, w2) = crate::wake::tests::capture(|| wire(&mut walter, "petra", 6, withdraw(14)));
    assert!(!w2.contains("withdraw_received"), "an ignored duplicate leaves the info log: {w2}");
    let (_, w2d) = debug_capture(|| wire(&mut walter, "petra", 7, withdraw(14)));
    assert!(w2d.contains("withdraw_received"), "{w2d}");

    // a withdraw for an unknown card parks: first at INFO, the repeat at DEBUG
    let (_, p1) = crate::wake::tests::capture(|| wire(&mut walter, "petra", 8, withdraw(11)));
    assert!(p1.contains("withdraw_received") && p1.contains("Parked"), "{p1}");
    let (_, p2) = crate::wake::tests::capture(|| wire(&mut walter, "petra", 9, withdraw(11)));
    assert!(!p2.contains("withdraw_received"), "a repeated park goes quiet: {p2}");
}

/// Field 2026-12-04: an open vote of a seat whose frames this node holds
/// says so - its co-signature may wait in the hold.
#[test]
fn an_open_vote_of_a_held_seat_says_held() {
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("runtime");
    let _guard = rt.enter();
    let b = Builder::new(&["petra", "walter", "dora"], 2);
    let mut walter = chain_peer_3("walter", &b);
    wire(
        &mut walter,
        "petra",
        1,
        WorkspaceEvent::Proposed { id: ProposalId(1), surface: Surface::Memory, payload: json!({ "op": "add_note", "id": 1 }) },
    );
    let held = |w: &crate::State, m: &str| {
        let p = w.proposals.get(&1).cloned().expect("card");
        w.view(1, &p).votes.into_iter().find(|v| v.member == m).map(|v| (v.vote, v.held)).expect("row")
    };
    let open = molt_core::VoteState::Open;
    assert_eq!(held(&walter, "petra"), (open, false));
    let chat = |seq: u64, prev: u64| molt_core::EventEnvelope {
        prev_seq: prev,
        seq,
        ts: 1_751_000_000 + seq,
        by: "petra".to_string(),
        body: WorkspaceEvent::Chat(molt_core::ChatMessage::text(molt_core::MessageId([u8::try_from(seq).expect("small"); 16]), "petra", "x", 1_751_000_000)),
    };
    walter.cmd_net_delivered("petra".to_string(), chat(3, 2), None).expect("held");
    assert_eq!(held(&walter, "petra"), (open, true), "a frame of petra's waits");
    walter.cmd_resync_seat("dora".to_string(), false).expect("re-fetch");
    assert_eq!(held(&walter, "dora"), (open, true), "dora's history is owed");
    walter.cmd_net_delivered("petra".to_string(), chat(2, 1), None).expect("fills");
    assert_eq!(held(&walter, "petra"), (open, false), "nothing of petra's waits");
}

/// A card ready to seal at the height of the final block this seat lost
/// waits quietly, and seals once that block is given up.
#[test]
fn a_ready_card_waits_for_the_lost_final_block() {
    let b = Builder::new_with_features(&["petra", "walter", "dora"], 2, &["memory", molt_core::chain::FINAL_HOLD_FEATURE], false);
    let mut walter = genesis_seat("walter", &b, b.blocks.clone());
    walter.presence.clock_override = Some(1_000);
    *walter.final_reached.borrow_mut() = Some((1, "ff".repeat(32)));
    let id = propose(&mut walter, Surface::Memory, json!({ "op": "add_note", "title": "one" }));
    petra_signs(&mut walter, &b, 1, id, 1);
    for _ in 0..3 {
        walter.cmd_net_delivery_tick().expect("tick");
        assert_eq!(walter.chain.blocks.len(), 1);
        assert!(walter.chain.seal_held.contains(&id) && walter.chain.refusals.is_empty());
    }
    walter.presence.clock_override = Some(2_200);
    walter.chain_heal_tick();
    walter.chain.catchup_from = None;
    walter.cmd_net_delivery_tick().expect("tick");
    assert_eq!(walter.chain.blocks.len(), 2, "sealed");
    assert_eq!(walter.proposals[&id].state, ProposalState::Applied);
}

#[tokio::test(start_paused = true)]
async fn height_claim_clearance_cannot_clear_a_silent_first_sealer() {
    let b = Builder::new(&ALL3, 2);
    let mut st = petra_holds_a_sealable_card(&b);
    st.note_seat_build(&"dora".into(), "0.2.3");
    st.note_peer_height("walter", 1);
    st.chain_heal_tick();
    let ask = *turn_asks(&st).last().expect("ask for the head");
    let known = st.known_heads();
    wire(&mut st, "dora", 3, turn_answer(known, "petra", ask, 1, false));
    tokio::time::advance(std::time::Duration::from_secs(20)).await;
    at3(&mut st, 20);
    assert!(!st.chain_behind());
    tokio::time::advance(std::time::Duration::from_secs(10)).await;
    at3(&mut st, 30);
    st.chain_heal_tick();
    let refresh = *turn_asks(&st).last().expect("refresh");
    let known = st.known_heads();
    wire(&mut st, "dora", 4, turn_answer(known, "petra", refresh, 1, false));
    tokio::time::advance(std::time::Duration::from_secs(31)).await;
    at3(&mut st, 61);
    assert!(!st.chain_behind());
    assert_eq!(st.chain.blocks.len(), 1);
    assert_eq!(st.seal_waits_on(), ["dora"], "no answer to the fallback ask");
}
