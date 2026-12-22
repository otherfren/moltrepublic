// SPDX-License-Identifier: GPL-3.0-or-later

//! Part B of the round-3 fix plan: restart durability of the proposal
//! store (who proposed, who voted, whether a dead patch stays dead), and
//! the withdraw contract.

use super::support::*;
use crate::chain::test_support::{wire, Builder};
use crate::*;
use molt_core::{ProposalId, ProposalState, Surface, VoteState, WorkspaceEvent};
use serde_json::json;

/// A peer's real signature for a surface proposal at `height`, as the
/// wire carries it (the change a card resolves to is the gated
/// `Applied` transition).
fn peer_sig(
    b: &Builder,
    member: &str,
    id: u64,
    surface: Surface,
    payload: serde_json::Value,
    height: u64,
) -> String {
    let change = molt_core::ChainChange::Applied {
        proposal_id: id,
        surface,
        payload,
    };
    molt_storage::identity_sign(
        b.key(member),
        &molt_core::chain::approval_bytes(&b.republic_id, height, &change),
    )
}

fn card(st: &State, id: u64) -> molt_core::ProposalView {
    let p = st.proposals.get(&id).expect("the card survives the reopen");
    st.view(id, p)
}

fn vote_of(v: &molt_core::ProposalView, member: &str) -> VoteState {
    v.votes
        .iter()
        .find(|x| x.member == member)
        .map(|x| x.vote)
        .expect("a roster row per member")
}

/// R12/R17: a reopen must keep WHO proposed and WHAT was voted.
///
/// Both halves were lost for the same reason - the wire arm mutated RAM
/// and wrote nothing: a foreign card came back only through the WP2
/// re-serve (an envelope re-authored under THIS node, so every peer's
/// proposal read `by: <me>, mine: true`), and the collected signatures
/// live in the ephemeral `pending_sigs`, so every vote read `open` and
/// the proposer's own signature stopped counting toward m.
#[test]
fn a_reopen_keeps_the_proposer_and_every_vote() {
    reopen_keeps_the_proposer_and_every_vote(false);
}

/// …and the same from a SNAPSHOT, which is what every clean close writes
/// (field report v0.0.11: own votes lost at each moltd restart). The
/// snapshot covers the `Approved` frames, so the tail replay never sees
/// them - the dump has to carry the collected signatures itself.
#[test]
fn a_reopen_from_a_snapshot_keeps_every_vote() {
    reopen_keeps_the_proposer_and_every_vote(true);
}

fn reopen_keeps_the_proposer_and_every_vote(with_snapshot: bool) {
    let b = Builder::new(&["petra", "walter", "dora"], 2);
    let (mut walter, _tmp, dir) = stored_chain_signer(&b, "walter", &["petra", "walter", "dora"]);

    // a FOREIGN card (8 is in petra's id stripe), plus the proposer's own
    // signature for it
    wire(
        &mut walter,
        "petra",
        1,
        WorkspaceEvent::Proposed {
            id: ProposalId(8),
            surface: Surface::Organization,
            payload: json!({ "op": "set_name", "value": "Petra's" }),
        },
    );
    let sig = peer_sig(
        &b,
        "petra",
        8,
        Surface::Organization,
        json!({ "op": "set_name", "value": "Petra's" }),
        1,
    );
    wire(
        &mut walter,
        "petra",
        2,
        WorkspaceEvent::Approved {
            id: ProposalId(8),
            by: "petra".to_string(),
            height: 1,
            sig,
        },
    );
    // …and an OWN card this seat co-signed on the spot
    let own = match walter
        .cmd_propose(Surface::Organization, json!({ "op": "set_name", "value": "Walter's" }))
        .expect("propose")
    {
        Reply::Proposed { id, .. } => id.0,
        other => panic!("unexpected: {other:?}"),
    };
    // the catch-up re-serve: it re-authors BOTH cards under this node
    walter.serve_open_governance("dora");

    let live_foreign = card(&walter, 8);
    assert_eq!(live_foreign.approvals, 1, "the live card counts petra's signature");

    let back = reopen_chain_signer(walter, &dir, &b, "walter", with_snapshot);

    let foreign = card(&back, 8);
    assert_eq!(foreign.by, "petra", "the foreign card keeps its proposer");
    assert!(!foreign.mine, "…and is not read as our own");
    assert_eq!(foreign.state, ProposalState::Proposed, "still open");
    assert_eq!(foreign.approvals, 1, "petra's collected signature survives");
    assert_eq!(vote_of(&foreign, "petra"), VoteState::Approved);
    assert_eq!(vote_of(&foreign, "walter"), VoteState::Open);

    let mine = card(&back, own);
    assert_eq!(mine.by, "walter", "the own card keeps its proposer");
    assert!(mine.mine);
    assert_eq!(
        mine.approvals, 1,
        "the proposer's own signature keeps counting toward m"
    );
    assert_eq!(vote_of(&mine, "walter"), VoteState::Approved);
    assert!(mine.approved_by_me, "…and reads as this seat's own stance");
}

/// The same durability for a DECLINE: a foreign voice against a card is
/// a vote like any other and must not evaporate with the RAM that held
/// it (Left's node read every vote `open` while the patch channels
/// carried "declined by Mr. Right").
#[test]
fn a_reopen_keeps_a_foreign_decline() {
    let b = Builder::new(&["petra", "walter", "dora"], 2);
    let (mut walter, _tmp, dir) = stored_chain_signer(&b, "walter", &["petra", "walter", "dora"]);

    wire(
        &mut walter,
        "petra",
        1,
        WorkspaceEvent::Proposed {
            id: ProposalId(7),
            surface: Surface::Organization,
            payload: json!({ "op": "set_name", "value": "Petra's" }),
        },
    );
    wire(
        &mut walter,
        "dora",
        1,
        WorkspaceEvent::Declined {
            id: ProposalId(7),
            by: "dora".to_string(),
            hash: String::new(),
        },
    );
    let back = reopen_chain_signer(walter, &dir, &b, "walter", false);
    let v = card(&back, 7);
    assert_eq!(vote_of(&v, "dora"), VoteState::Declined, "the voice survives");
    assert_eq!(v.state, ProposalState::Proposed, "one voice in veto room 1 does not tip");
}

/// B2 (R2): a pure `create` patch onto a path the base ALREADY carries
/// can never apply - the supersede walk must retire it, at reload and at
/// receive alike. Four of round 2's proposals stayed `proposed` for a
/// day because nothing re-checked a card whose paths no later patch
/// touched.
#[test]
fn a_create_onto_an_occupied_path_is_superseded() {
    let mut b = Builder::new(&["petra", "walter", "dora"], 2);
    b.commit_wiki(3, "a.md", "hello", &["petra", "walter"]);
    let (mut walter, _tmp, dir) = stored_chain_signer(&b, "walter", &["petra", "walter", "dora"]);

    let create = "diff --git a/a.md b/a.md\nnew file mode 100644\n--- /dev/null\n+++ b/a.md\n@@ -0,0 +1,1 @@\n+mine\n";
    wire(
        &mut walter,
        "petra",
        1,
        WorkspaceEvent::Proposed {
            id: ProposalId(7),
            surface: Surface::Memory,
            payload: json!({ "op": "wiki_patch", "value": create }),
        },
    );
    let live = card(&walter, 7);
    assert!(live.superseded, "at RECEIVE: the path is already in the base");
    assert_eq!(live.state, ProposalState::Rejected);

    let back = reopen_chain_signer(walter, &dir, &b, "walter", false);
    let after = card(&back, 7);
    assert!(after.superseded, "…and it stays dead across the reopen");
    assert_eq!(after.state, ProposalState::Rejected);
}

/// B2 (R2), the half a reopen actually hits: on a FOLDED holder the
/// base is adopted AFTER the log tail and the chain, and the supersede
/// walk must do nothing while it is missing (K6 §4.9.6) — so every walk
/// of the reopen was a no-op and a patch the base had long invalidated
/// sat open forever. Four of round 2's proposals did exactly that.
#[test]
fn a_pending_patch_is_re_checked_when_the_folded_base_arrives() {
    let mut b = Builder::new(&["petra", "walter"], 2);
    b.commit_wiki(1, "a.md", "A", &["petra", "walter"]);
    let mut walter = crate::chain::test_support::chain_signer("walter", &b, b.blocks.clone());
    // fold the base into one commitment (the cut)
    let hash = crate::chain::checkpoint_state_hash(
        &walter.own_checkpoint_state(1, true).expect("folded projection"),
    );
    walter.receive_checkpoint_proposal(40, 1, &hash, true);
    let change = molt_core::ChainChange::CheckpointFolded { upto: 1, state_hash: hash };
    let sig = molt_storage::identity_sign(
        b.key("petra"),
        &molt_core::chain::approval_bytes(&b.republic_id, 2, &change),
    );
    walter.receive_approval(40, "petra", 2, &sig);
    let held = walter.chain.wiki_base.clone().expect("the cut kept the tree");

    // the reopen shape: the base is not fetched yet
    walter.chain.wiki_base = None;
    walter.bump_applied_epoch();
    let create = "diff --git a/a.md b/a.md\nnew file mode 100644\n--- /dev/null\n+++ b/a.md\n@@ -0,0 +1,1 @@\n+mine\n";
    walter.receive_proposed(
        11,
        Surface::Memory,
        json!({ "op": "wiki_patch", "value": create }),
        "petra",
    );
    walter.supersede_stale_wiki(None);
    assert_eq!(
        walter.proposals.get(&11).map(|p| p.state),
        Some(ProposalState::Proposed),
        "a base this node does not hold retires nothing"
    );

    walter.adopt_wiki_base(Some(molt_core::wiki_fold::wiki_base_canonical_bytes(&held)));
    let p = walter.proposals.get(&11).expect("card 11");
    assert!(p.superseded, "the arriving base retires the patch it invalidates");
    assert_eq!(p.state, ProposalState::Rejected);
}

/// B3 (R7): `withdraw` takes a `note` — posted into the patch channel
/// BEFORE the retraction, like approve/decline — and answers the record
/// instead of a bare ack (which left the caller guessing which card it
/// hit and in what state).
#[test]
fn withdraw_posts_its_note_first_and_answers_the_record() {
    let b = Builder::new(&["petra", "walter", "dora"], 2);
    let (mut walter, _tmp, _dir) = stored_chain_signer(&b, "walter", &["petra", "walter", "dora"]);
    let id = match walter
        .cmd_propose(Surface::Organization, json!({ "op": "set_name", "value": "Walter's" }))
        .expect("propose")
    {
        Reply::Proposed { id, .. } => id,
        other => panic!("unexpected: {other:?}"),
    };

    let reply = walter
        .cmd_withdraw(id, Some("  the base moved  ".to_string()))
        .expect("withdraw");
    match reply {
        Reply::Vote { id: got, state, threshold, channel, .. } => {
            assert_eq!(got, id, "the reply names the card it hit");
            assert_eq!(state, ProposalState::Rejected, "…and its terminal state");
            assert_eq!(threshold, 2);
            assert_eq!(channel, molt_core::ChannelRef::Patch { id });
        }
        other => panic!("withdraw must answer the record, got {other:?}"),
    }

    let lines: Vec<(String, molt_core::ChatKind)> = walter
        .chat_visible()
        .filter(|m| matches!(&m.channel, molt_core::ChannelRef::Patch { id: p } if *p == id))
        .map(|m| (m.body.clone(), m.kind))
        .collect();
    assert_eq!(lines[0].0, "the base moved", "the reason lands first, trimmed");
    assert_eq!(lines[0].1, molt_core::ChatKind::User);
    assert!(lines[1].0.starts_with('⚖'), "…then the decision line");
}

/// C1 (D10): the decision line's id is minted DETERMINISTICALLY by every
/// seat that tips, so the other tipper's copy is a cross-author duplicate
/// by design — the ingest guard recomputes the id for the proposal the
/// message names and keeps that out of the audit trail. A foreign id in
/// the same channel stays a finding.
#[test]
fn the_ingest_recognizes_the_deterministic_decision_line() {
    let b = Builder::new(&["petra", "walter", "dora"], 2);
    let (walter, _tmp, _dir) = stored_chain_signer(&b, "walter", &["petra", "walter", "dora"]);
    let patch = molt_core::ChannelRef::Patch { id: ProposalId(4) };
    let line = |id: molt_core::MessageId, channel: molt_core::ChannelRef| {
        molt_core::ChatMessage::text(id, "dora".to_string(), "⚖ #4 ✓ …".to_string(), 10)
            .with_channel(channel)
            .with_kind(molt_core::ChatKind::System)
    };

    for declined in [true, false] {
        let sid = crate::chat::decision_summary_id(&b.republic_id, 4, declined);
        assert!(
            walter.is_decision_summary(&line(sid, patch.clone())),
            "both outcomes of the deterministic id are recognized"
        );
    }
    let foreign = crate::chat::decision_summary_id(&b.republic_id, 5, false);
    assert!(
        !walter.is_decision_summary(&line(foreign, patch.clone())),
        "an id belonging to ANOTHER proposal stays a collision"
    );
    let sid = crate::chat::decision_summary_id(&b.republic_id, 4, false);
    assert!(
        !walter.is_decision_summary(&line(sid, molt_core::ChannelRef::Group)),
        "…and so does the same id outside its patch channel"
    );
}

/// The live twin of the guard: two seats tip the same vote, so the
/// second copy arrives under a foreign author with an id this node
/// already holds — dropped, but silently (57 WARNs per node in 40
/// minutes came from exactly this).
#[test]
fn a_second_tippers_decision_line_is_not_an_audit_finding() {
    let b = Builder::new(&["petra", "walter", "dora"], 2);
    let (mut walter, _tmp, _dir) = stored_chain_signer(&b, "walter", &["petra", "walter", "dora"]);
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
    // veto room is 3 - 2 = 1: the SECOND voice tips, and this node posts
    // the line because the tip reached it
    walter.cmd_decline(ProposalId(4), None).expect("own voice, no tip");
    wire(
        &mut walter,
        "dora",
        1,
        WorkspaceEvent::Declined {
            id: ProposalId(4),
            by: "dora".to_string(),
            hash: String::new(),
        },
    );
    let sid = crate::chat::decision_summary_id(&b.republic_id, 4, true);
    let author = walter
        .chat_visible()
        .find(|m| m.id == sid)
        .map(|m| m.from.clone())
        .expect("this node posted the decision line");
    assert_eq!(author, "walter");

    // dora tipped too and posts the byte-identical id under her name
    let copy = molt_core::ChatMessage::text(sid, "dora".to_string(), "⚖ #4 ⊘ …".to_string(), 20)
        .with_channel(molt_core::ChannelRef::Patch { id: ProposalId(4) })
        .with_kind(molt_core::ChatKind::System);
    assert!(
        walter.is_decision_summary(&copy),
        "the guard recognizes the other tipper's copy"
    );
    wire(&mut walter, "dora", 2, WorkspaceEvent::Chat(copy));
    assert_eq!(
        walter.chat_visible().filter(|m| m.id == sid).count(),
        1,
        "…and still collapses it to one line"
    );
}

/// The apply stamp is ADDITIVE: an undecided (or pre-field) record
/// serializes exactly as it did before the field existed, so an old dump
/// and a new one stay byte-identical. An applied record carries it.
#[test]
fn a_zero_apply_stamp_never_reaches_the_dump() {
    let mut st = plain_state();
    let e = |seq: u64, body: WorkspaceEvent| molt_core::EventEnvelope {
        prev_seq: 0,
        seq,
        ts: 100 + seq,
        by: "petra".to_string(),
        body,
    };
    for id in [4u64, 5] {
        st.apply(&e(
            id,
            WorkspaceEvent::Proposed {
                id: ProposalId(id),
                surface: Surface::Memory,
                payload: json!({ "op": "add_note", "title": "minutes" }),
            },
        ));
    }
    st.apply(&e(6, WorkspaceEvent::Applied { id: ProposalId(5) }));
    let wire = serde_json::to_value(st.snapshot_now().state).expect("dump serializes");
    let rec = |id: &str| wire["proposals"][id].clone();
    assert!(
        rec("4").get("applied_at").is_none(),
        "an open record must serialize as before the field: {}",
        rec("4")
    );
    assert_eq!(
        rec("5")["applied_at"],
        106,
        "the applied one carries its stamp"
    );
}

/// The decision line's id is predictable, so a member can mint it ahead
/// of the vote. A copy that does not match this seat's own decision never
/// takes the id: the seat's genuine line lands under it once decided.
#[test]
fn a_forged_decision_line_never_takes_the_deterministic_id() {
    let b = Builder::new(&["petra", "walter", "dora"], 2);
    let (mut walter, _tmp, _dir) = stored_chain_signer(&b, "walter", &["petra", "walter", "dora"]);
    let payload = json!({ "op": "set_name", "value": "X" });
    wire(
        &mut walter,
        "petra",
        1,
        WorkspaceEvent::Proposed { id: ProposalId(4), surface: Surface::Organization, payload: payload.clone() },
    );
    let sid = crate::chat::decision_summary_id(&b.republic_id, 4, true);
    let forged = molt_core::ChatMessage::text(sid, "dora".to_string(), "⚖ #4 ⊘ fake".to_string(), crate::now_secs())
        .with_channel(molt_core::ChannelRef::Patch { id: ProposalId(4) })
        .with_kind(molt_core::ChatKind::System);
    wire(&mut walter, "dora", 1, WorkspaceEvent::Chat(forged));
    assert!(
        walter.chat_visible().all(|m| m.id != sid),
        "an undecided vote shows no decision line"
    );

    walter.cmd_decline(ProposalId(4), None).expect("own voice");
    wire(
        &mut walter,
        "petra",
        2,
        WorkspaceEvent::Declined { id: ProposalId(4), by: "petra".to_string(), hash: String::new() },
    );
    walter.cmd_net_delivery_tick().expect("tick");
    let lines: Vec<(String, String)> = walter
        .chat_visible()
        .filter(|m| m.id == sid)
        .map(|m| (m.from.clone(), m.body.clone()))
        .collect();
    assert_eq!(lines.len(), 1);
    assert_eq!(lines[0].0, "walter", "the seat's own line holds the id");
    assert_eq!(lines[0].1, crate::State::decision_summary(4, &payload, Some("petra")));
}

/// Gap 29: a well-formed decision line whose outcome contradicts this
/// seat's (applied there, rejected here) comes from another branch, not a
/// forger; it is dropped all the same, a malformed one stays `forged`.
#[test]
fn a_decision_line_with_the_other_outcome_is_from_another_branch() {
    let b = Builder::new(&["petra", "walter", "dora"], 2);
    let (mut walter, _tmp, _dir) = stored_chain_signer(&b, "walter", &["petra", "walter", "dora"]);
    let payload = json!({ "op": "set_name", "value": "X" });
    wire(
        &mut walter,
        "petra",
        1,
        WorkspaceEvent::Proposed { id: ProposalId(4), surface: Surface::Organization, payload: payload.clone() },
    );
    walter.proposals.get_mut(&4).expect("card").state = ProposalState::Rejected;
    let sid = crate::chat::decision_summary_id(&b.republic_id, 4, false);
    let line = |body: String| {
        molt_core::ChatMessage::text(sid, "petra".to_string(), body, crate::now_secs())
            .with_channel(molt_core::ChannelRef::Patch { id: ProposalId(4) })
            .with_kind(molt_core::ChatKind::System)
    };
    let applied = crate::State::decision_summary(4, &payload, None);
    let (_, logs) = crate::wake::tests::capture(|| wire(&mut walter, "petra", 2, WorkspaceEvent::Chat(line(applied))));
    assert!(logs.contains("from another branch") && !logs.contains("forged"), "{logs}");
    let (_, logs) = crate::wake::tests::capture(|| wire(&mut walter, "petra", 3, WorkspaceEvent::Chat(line("⚖ #4 ✓ fake".to_string()))));
    assert!(logs.contains("forged"), "{logs}");
    assert!(walter.chat_visible().all(|m| m.id != sid));
}

/// A decision id is only ever the decision line of its own patch channel:
/// anywhere else, or as a user message, it is a squat and is dropped.
#[test]
fn a_decision_id_outside_its_line_is_dropped() {
    let b = Builder::new(&["petra", "walter", "dora"], 2);
    let (mut walter, _tmp, _dir) = stored_chain_signer(&b, "walter", &["petra", "walter", "dora"]);
    // proposal 7 is not even known yet: the id is minted ahead
    let ahead = crate::chat::decision_summary_id(&b.republic_id, 7, false);
    let in_group = molt_core::ChatMessage::text(ahead, "dora".to_string(), "hi".to_string(), crate::now_secs());
    wire(&mut walter, "dora", 1, WorkspaceEvent::Chat(in_group));
    let sid = crate::chat::decision_summary_id(&b.republic_id, 4, false);
    let as_user = molt_core::ChatMessage::text(sid, "dora".to_string(), "⚖ #4 ✓ x".to_string(), crate::now_secs())
        .with_channel(molt_core::ChannelRef::Patch { id: ProposalId(4) });
    wire(&mut walter, "dora", 2, WorkspaceEvent::Chat(as_user));
    assert!(walter.chat_visible().all(|m| m.id != ahead && m.id != sid));
}

/// The genuine line may outrun the decision it reports (a catch-up block
/// still buffered): it is held, and lands once this seat agrees.
#[test]
fn a_genuine_decision_line_that_outruns_the_decision_lands_once_decided() {
    let b = Builder::new(&["petra", "walter", "dora"], 2);
    let (mut walter, _tmp, _dir) = stored_chain_signer(&b, "walter", &["petra", "walter", "dora"]);
    let payload = json!({ "op": "set_name", "value": "X" });
    wire(
        &mut walter,
        "petra",
        1,
        WorkspaceEvent::Proposed { id: ProposalId(4), surface: Surface::Organization, payload: payload.clone() },
    );
    let sid = crate::chat::decision_summary_id(&b.republic_id, 4, false);
    let body = crate::State::decision_summary(4, &payload, None);
    let line = molt_core::ChatMessage::text(sid, "petra".to_string(), body.clone(), crate::now_secs())
        .with_channel(molt_core::ChannelRef::Patch { id: ProposalId(4) })
        .with_kind(molt_core::ChatKind::System);
    wire(&mut walter, "petra", 2, WorkspaceEvent::Chat(line));
    assert!(walter.chat_visible().all(|m| m.id != sid), "held while undecided");

    walter.proposals.get_mut(&4).expect("card").state = ProposalState::Applied;
    walter.cmd_net_delivery_tick().expect("tick");
    let landed: Vec<(String, String)> = walter
        .chat_visible()
        .filter(|m| m.id == sid)
        .map(|m| (m.from.clone(), m.body.clone()))
        .collect();
    assert_eq!(landed, vec![("petra".to_string(), body)]);
}

/// B5: an own relay change proposed on a forked chain is a decision held
/// unsigned - no `Approved` is recorded until the heal, so a hard kill
/// must not forget it. After the restart it is signed once the chain is
/// settled.
#[test]
fn a_held_relay_approval_survives_a_restart() {
    let b = Builder::new(&["petra", "walter"], 2);
    let (mut walter, _tmp, dir) = stored_chain_signer(&b, "walter", &["petra", "walter"]);
    let mut other = b.clone();
    other.commit_applied(9, &["petra", "walter"]);
    walter.chain.fork_candidates.insert(1, other.blocks[1].clone());
    let id = match walter
        .cmd_propose(Surface::Organization, json!({ "op": "set_relays", "value": "wss://relay.one" }))
        .expect("propose")
    {
        Reply::Proposed { id, .. } => id.0,
        other => panic!("unexpected: {other:?}"),
    };
    assert!(!walter.own_signature_stands(id), "held on a forked chain");
    let mut back = reopen_chain_signer(walter, &dir, &b, "walter", false);
    assert!(back.chain.own_approvals.contains_key(&id), "the held decision survives");
    back.cmd_net_delivery_tick().expect("tick");
    assert!(back.own_signature_stands(id), "signed on the settled chain");
}

/// D1: a withdrawal that outran its card is parked - and the park
/// survives a reopen, so the card arriving afterwards is still withdrawn,
/// never a fresh vote.
#[test]
fn a_withdrawal_ahead_of_its_card_survives_a_reopen() {
    for with_snapshot in [false, true] {
        let b = Builder::new(&["petra", "walter", "dora"], 2);
        let (mut walter, _tmp, dir) = stored_chain_signer(&b, "walter", &["petra", "walter", "dora"]);
        // sorted [dora, petra, walter]: petra mints ids = 2 mod 3
        wire(&mut walter, "petra", 1, WorkspaceEvent::Withdrawn { id: ProposalId(8), by: "petra".to_string() });
        let mut back = reopen_chain_signer(walter, &dir, &b, "walter", with_snapshot);
        wire(
            &mut back,
            "petra",
            2,
            WorkspaceEvent::Proposed {
                id: ProposalId(8),
                surface: Surface::Organization,
                payload: json!({ "op": "set_name", "value": "Gone" }),
            },
        );
        let p = back.proposals.get(&8).expect("card");
        assert_eq!((p.state, p.withdrawn), (ProposalState::Rejected, true), "snapshot={with_snapshot}");
    }
}
