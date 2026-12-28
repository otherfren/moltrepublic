// SPDX-License-Identifier: GPL-3.0-or-later

//! Tests for [`super::checkpoint`]: the self-proposing cut,
//! verify-before-sign, the local drop and the re-anchor on a served blob.

use super::test_support::*;
use super::*;
use super::checkpoint::AUTO_CHECKPOINT_MIN_LEN;
use molt_core::{ChainChange, MembershipOp, Surface};
use molt_storage::identity_sign;
use serde_json::json;

/// **Known-debt refinement (2026-08-16 list): only a buffered block
/// ADJACENT to head pins the auto-checkpoint.** The buffer accepts
/// claims up to head+4096, so an insider posting one plausible
/// near-future height used to freeze compaction until a drain or
/// re-serve cleared it. A gap block cannot apply next — only head+1
/// says the head is about to move and the cut would be stale.
#[test]
fn a_far_future_buffered_block_does_not_pin_the_auto_checkpoint() {
    let mut b = Builder::new(&["petra", "walter"], 2);
    for i in 1..=32 {
        b.commit_applied(i, &["petra", "walter"]);
    }
    let head_h = b.blocks.last().expect("blocks").height;
    let mut dummy = b.blocks[1].clone();

    // a far-future claim in the buffer must NOT hold the compaction
    let mut peer = chain_peer("petra", &b, b.blocks.clone());
    dummy.height = head_h + 2;
    peer.chain.pending_blocks.insert(head_h + 2, dummy.clone());
    peer.maybe_auto_checkpoint();
    assert!(
        peer.chain.proposal_changes
            .values()
            .any(|c| matches!(c, ChainChange::Checkpoint { .. })),
        "a gap block cannot apply next - the cut must still be proposed"
    );

    // …but a block adjacent to head still pins it: the head is about
    // to move and the cut would be stale on arrival
    let mut peer = chain_peer("petra", &b, b.blocks.clone());
    dummy.height = head_h + 1;
    peer.chain.pending_blocks.insert(head_h + 1, dummy);
    peer.maybe_auto_checkpoint();
    assert!(
        !peer
            .chain.proposal_changes
            .values()
            .any(|c| matches!(c, ChainChange::Checkpoint { .. })),
        "an adjacent buffered block keeps pinning the auto-checkpoint"
    );
}

/// L3: ONE cut per head is registered and co-signed — the identical
/// (upto, state_hash) under fresh ids minted one registry entry plus
/// one signed Approved per frame (a 1:1 outbound amplifier).
#[test]
fn only_one_cut_per_head_registers() {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");
    let _guard = rt.enter();
    let b = Builder::new(&["petra", "walter"], 2);
    let mut walter = chain_signer("walter", &b, b.blocks.clone());
    let ours = checkpoint_state_hash(
        &walter.own_checkpoint_state(0, false).expect("own projection"),
    );
    for id in 50..60u64 {
        walter.receive_checkpoint_proposal(id, 0, &ours, false);
    }
    let cuts = walter
        .chain.proposal_changes
        .values()
        .filter(|c| matches!(c, ChainChange::Checkpoint { .. }))
        .count();
    assert_eq!(cuts, 1, "the first id IS the cut for this head");
}

/// WP4b stage 2, full holders: a committed checkpoint block verifies
/// only when its `state_hash` matches THIS chain's own recomputed
/// projection — a forged or drifted summary is hard-rejected with the
/// whole chain (all-or-nothing, like every other violation).
#[test]
fn a_checkpoint_block_verifies_against_the_own_projection() {
    let mut b = Builder::new(&["petra", "walter", "dora"], 2);
    b.commit_applied(1, &["petra", "walter"]);
    b.commit_applied(2, &["walter", "dora"]);
    let state = checkpoint_state(&b.blocks, 2).expect("state@2");
    let good = b.seal(
        3,
        ChainChange::Checkpoint {
            upto: 2,
            state_hash: checkpoint_state_hash(&state),
        },
        &["petra", "walter"],
    );
    let mut chain = b.blocks.clone();
    chain.push(good.clone());
    let head = verify_chain(&chain).expect("a truthful checkpoint verifies");
    assert_eq!(head.height, 3);
    // a forged state hash is rejected with the whole chain
    let forged = b.seal(
        3,
        ChainChange::Checkpoint {
            upto: 2,
            state_hash: molt_storage::content_hash(b"not the projection"),
        },
        &["petra", "walter"],
    );
    let mut bad = b.blocks.clone();
    bad.push(forged);
    assert!(verify_chain(&bad).is_err(), "a forged checkpoint kills the chain");
    // upto must precede the block height
    let self_ref = b.seal(
        3,
        ChainChange::Checkpoint {
            upto: 3,
            state_hash: checkpoint_state_hash(&state),
        },
        &["petra", "walter"],
    );
    let mut bad = b.blocks.clone();
    bad.push(self_ref);
    assert!(verify_chain(&bad).is_err(), "upto >= height is structural nonsense");
}

/// WP4b stage 2, suffix holders: a chain that BEGINS with a checkpoint
/// verifies from the blob as trust anchor — blob hash, founding
/// recomputation (forgery check without the genesis), current-roster
/// threshold on the anchor block, double-apply seeded across the cut.
#[test]
fn a_suffix_chain_bootstraps_from_a_checkpoint() {
    let mut b = Builder::new(&["petra", "walter", "dora"], 2);
    b.commit_applied(1, &["petra", "walter"]);
    b.commit_applied(2, &["walter", "dora"]);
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
    // one more applied block on top — the suffix a dropped-history
    // holder keeps
    b.commit_applied(7, &["petra", "dora"]);
    let suffix: Vec<ChainBlock> = b.blocks[3..].to_vec();
    assert_eq!(suffix.len(), 2, "anchor + one applied block");

    let head = verify_suffix_chain(&blob, &suffix, &b.republic_id, None)
        .expect("the suffix verifies from the checkpoint anchor");
    assert_eq!(head.height, 4);
    assert_eq!(head.identities.len(), 3, "roster comes from the blob");

    // a doctored blob (foreign roster key) fails the hash check
    let mut forged = blob.clone();
    forged.roster[0].identity_pk = "00".repeat(32);
    assert!(
        verify_suffix_chain(&forged, &suffix, &b.republic_id, None).is_err(),
        "a doctored roster no longer hashes to the signed state"
    );
    // …and its nostr_pk twin: under checkpoint-v2 the third anchor is
    // inside the hashed bytes, so a swapped roster transport anchor is
    // caught exactly like a swapped identity key (under v1 it was NOT
    // hashed — a served blob's roster anchor was silently mutable)
    let mut forged_npk = blob.clone();
    forged_npk.roster[0].nostr_pk = "ee".repeat(32);
    assert!(
        verify_suffix_chain(&forged_npk, &suffix, &b.republic_id, None).is_err(),
        "a doctored roster nostr anchor no longer hashes to the signed state"
    );
    // a wholly self-consistent forged blob still fails the founding
    // recomputation against the expected republic id
    let mut alien = blob.clone();
    alien.founding_name = "Fake Club".to_string();
    let alien_anchor_hash = checkpoint_state_hash(&alien);
    let mut alien_suffix = suffix.clone();
    if let ChainChange::Checkpoint { state_hash, .. } = &mut alien_suffix[0].change {
        *state_hash = alien_anchor_hash;
    }
    assert!(
        verify_suffix_chain(&alien, &alien_suffix, &b.republic_id, None).is_err(),
        "a forged founding does not recompute to the real republic id"
    );
    // double-apply across the cut: proposal 1 was consumed below upto
    let mut replay = b.clone();
    replay.commit_applied(1, &["petra", "walter"]);
    let replay_suffix: Vec<ChainBlock> = replay.blocks[3..].to_vec();
    assert!(
        verify_suffix_chain(&blob, &replay_suffix, &b.republic_id, None).is_err(),
        "an id consumed below the cut cannot re-apply in the suffix"
    );
    // below-threshold anchor signatures are refused
    let weak_anchor = b.seal(
        3,
        ChainChange::Checkpoint {
            upto: 2,
            state_hash: checkpoint_state_hash(&blob),
        },
        &["petra"],
    );
    assert!(
        verify_suffix_chain(&blob, &[weak_anchor], &b.republic_id, None).is_err(),
        "one signature is not a threshold"
    );
}

/// WP4b stage 3: the propose flow end to end at the state level.
/// Petra proposes the cut (self-cosign = 1 of 2); Walter receives the
/// gossip, RECOMPUTES the hash from his own chain, auto-co-signs on
/// the match, and the checkpoint block seals at 2-of-2 — on both
/// nodes, byte-identically. A mismatched hash is never signed; a
/// stale cut dies on re-base instead of sealing an invalid block.
#[test]
fn a_checkpoint_proposal_seals_via_verify_before_sign() {
    let mut b = Builder::new(&["petra", "walter"], 2);
    b.commit_applied(1, &["petra", "walter"]);
    let mut petra = chain_signer("petra", &b, b.blocks.clone());
    let mut walter = chain_signer("walter", &b, b.blocks.clone());

    let id = match petra.cmd_propose_checkpoint().expect("propose") {
        molt_core::Reply::Proposed { id, .. } => id.0,
        other => panic!("unexpected: {other:?}"),
    };
    assert_eq!(
        petra.chain.pending_sigs.get(&id).map(|p| p.sigs.len()),
        Some(1),
        "the proposer co-signed its own cut"
    );
    let (upto, state_hash) = match petra.chain.proposal_changes.get(&id) {
        Some(ChainChange::Checkpoint { upto, state_hash }) => {
            (*upto, state_hash.clone())
        }
        other => panic!("unexpected change: {other:?}"),
    };
    assert_eq!(upto, 1, "the cut is the current head (B-F1)");

    // a WRONG hash is refused: nothing registered, nothing signed
    walter.receive_checkpoint_proposal(id, upto, "00", false);
    assert!(!walter.chain.proposal_changes.contains_key(&id));
    assert!(!walter.chain.pending_sigs.contains_key(&id));

    // the truthful gossip: walter recomputes, matches, auto-co-signs
    walter.receive_checkpoint_proposal(id, upto, &state_hash, false);
    let petra_sig = petra
        .chain.pending_sigs
        .get(&id)
        .expect("petra's set")
        .sigs
        .first()
        .expect("petra signed")
        .sig
        .clone();
    walter.receive_approval(id, "petra", 2, &petra_sig);
    assert_eq!(
        walter.chain.head.as_ref().expect("head").height,
        2,
        "the checkpoint sealed at 2-of-2 on walter"
    );
    assert!(matches!(
        walter.chain.blocks.last().expect("block").change,
        ChainChange::Checkpoint { .. }
    ));
    // petra converges from walter's signature the same way
    let walter_sig = walter
        .chain.blocks
        .last()
        .expect("block")
        .sigs
        .iter()
        .find(|a| a.member == "walter")
        .expect("walter signed")
        .sig
        .clone();
    petra.receive_approval(id, "walter", 2, &walter_sig);
    assert_eq!(petra.chain.head.as_ref().expect("head").height, 2);
    assert_eq!(
        block_hash(&b.republic_id, petra.chain.blocks.last().expect("b")),
        block_hash(&b.republic_id, walter.chain.blocks.last().expect("b")),
        "both nodes sealed the byte-identical checkpoint block"
    );
    // the sealed proposal's bookkeeping is gone on both
    assert!(!petra.chain.proposal_changes.contains_key(&id));
    assert!(!walter.chain.proposal_changes.contains_key(&id));
}

/// WP4b stage 4: sealing a checkpoint DROPS the summarized history
/// locally (B-F2), the blob becomes the trust anchor, pre-cut applied
/// entries stay readable, and the pruned holder keeps verifying and
/// extending its suffix chain — including a reopen-style re-adopt.
#[test]
fn a_sealed_checkpoint_drops_history_and_the_holder_keeps_governing() {
    let mut b = Builder::new(&["petra", "walter"], 2);
    b.commit_applied(1, &["petra", "walter"]);
    let mut walter = chain_signer("walter", &b, b.blocks.clone());
    // the propose flow seals the cut at 2-of-2 (stage-3 mechanics)
    let hash = checkpoint_state_hash(&checkpoint_state(&b.blocks, 1).expect("state"));
    walter.receive_checkpoint_proposal(40, 1, &hash, false);
    let change = ChainChange::Checkpoint { upto: 1, state_hash: hash };
    let bytes = approval_bytes(&b.republic_id, 2, &change);
    let petra_sig = identity_sign(b.key("petra"), &bytes);
    walter.receive_approval(40, "petra", 2, &petra_sig);
    // sealed AND pruned: only the anchor remains, the blob anchors
    assert_eq!(walter.chain.head.as_ref().expect("head").height, 2);
    assert_eq!(walter.chain.blocks.len(), 1, "history below the cut is dropped");
    assert!(matches!(
        walter.chain.blocks.first().expect("anchor").change,
        ChainChange::Checkpoint { .. }
    ));
    let blob = walter.chain.checkpoint_blob.clone().expect("blob anchors the holder");
    assert_eq!(blob.upto, 1);
    // pre-cut applied entries survive in the read projection
    let mem = walter.chain.applied.get(&Surface::Memory).expect("projection");
    assert_eq!(mem.len(), 1, "the pre-cut applied entry stays readable");
    // the pruned holder keeps governing: a fresh applied change seals
    // on top of the suffix (verify runs the suffix rules)
    let payload = json!({"op": "add_note", "title": "post-cut"});
    walter.receive_proposed(41, Surface::Memory, payload.clone(), "peer");
    let post = ChainChange::Applied {
        proposal_id: 41,
        surface: Surface::Memory,
        payload,
    };
    let bytes = approval_bytes(&b.republic_id, 3, &post);
    let petra_sig = identity_sign(b.key("petra"), &bytes);
    walter.receive_approval(41, "petra", 3, &petra_sig);
    walter.chain_sign_and_gossip_approval(41);
    assert_eq!(
        walter.chain.head.as_ref().expect("head").height,
        3,
        "the pruned holder extends its suffix"
    );
    assert_eq!(
        walter.chain.applied.get(&Surface::Memory).map(|v| v.len()),
        Some(2),
        "pre- and post-cut entries read together"
    );
    // reopen-style: a fresh holder re-anchors on blob + suffix
    let mut reopened = chain_peer("walter", &b, b.blocks.clone());
    reopened.chain.checkpoint_blob = Some(blob);
    reopened.adopt_chain(walter.chain.blocks.clone());
    assert_eq!(
        reopened.chain.head.as_ref().expect("head").height,
        3,
        "a pruned chain re-adopts from the persisted blob"
    );
    assert_eq!(
        reopened.chain.applied.get(&Surface::Memory).map(|v| v.len()),
        Some(2)
    );
    // …and the Accepted cards match an unpruned holder's (review
    // 2026-08-16): the pre-cut card materializes from the blob's
    // summarized payloads — voter pills open, the sigs went with the
    // cut — the post-cut card from its live block, voters proven
    let snap = reopened.snapshot(Surface::Memory, None, None);
    let card = |pid: u64| {
        snap.accepted
            .iter()
            .find(|c| c.id.0 == pid)
            .unwrap_or_else(|| panic!("card {pid}"))
    };
    assert_eq!(card(1).approvals, 0, "pre-cut: only chain-provable votes show");
    assert!(
        card(41)
            .votes
            .iter()
            .any(|v| v.vote == molt_core::VoteState::Approved),
        "post-cut: the live block's signers show"
    );
}

/// Drive one gated proposal through `s` to a sealed block: peer
/// approval first, then the local co-sign seals at 2-of-2.
fn seal_one(s: &mut crate::State, b: &Builder, peer: &str, id: u64) {
    let target = s.chain.head.as_ref().expect("head").height + 1;
    let payload = json!({"op": "add_note", "id": id});
    s.receive_proposed(id, Surface::Memory, payload.clone(), "peer");
    let change = ChainChange::Applied {
        proposal_id: id,
        surface: Surface::Memory,
        payload,
    };
    let bytes = approval_bytes(&b.republic_id, target, &change);
    let sig = identity_sign(b.key(peer), &bytes);
    s.receive_approval(id, peer, target, &sig);
    s.chain_sign_and_gossip_approval(id);
    assert_eq!(
        s.chain.head.as_ref().expect("head").height,
        target,
        "the driven proposal seals"
    );
}

/// The pending checkpoint cut registered in `s`, if any.
fn pending_cut(s: &crate::State) -> Option<u64> {
    s.chain.proposal_changes.values().find_map(|c| match c {
        ChainChange::Checkpoint { upto, .. } => Some(*upto),
        _ => None,
    })
}

/// WP4b automation: once the chain reaches the trigger length, the
/// alphabetically LOWEST-named roster member auto-proposes the
/// compaction cut right after a block commit (every co-signer is at
/// the same head then) — and co-signs it like a manual propose. A
/// non-lowest member never auto-proposes: one deterministic
/// proposer, no node-local id collisions.
#[test]
fn the_lowest_member_auto_proposes_a_checkpoint_at_the_trigger_length() {
    let b = grown_chain(AUTO_CHECKPOINT_MIN_LEN - 2);
    let mut petra = chain_signer("petra", &b, b.blocks.clone());
    // one below the trigger: a commit runs the hook, but no cut yet —
    // pins the length lower bound THROUGH the hook, not just at init
    seal_one(&mut petra, &b, "walter", 90);
    assert_eq!(pending_cut(&petra), None, "below the trigger: no cut");
    seal_one(&mut petra, &b, "walter", 300);
    let head = petra.chain.head.as_ref().expect("head").height;
    assert_eq!(
        pending_cut(&petra),
        Some(head),
        "the lowest member proposes the cut at the fresh head"
    );

    let mut walter = chain_signer("walter", &b, b.blocks.clone());
    seal_one(&mut walter, &b, "petra", 90);
    seal_one(&mut walter, &b, "petra", 300);
    assert_eq!(
        pending_cut(&walter),
        None,
        "a non-lowest member never auto-proposes"
    );
}

/// The trigger is bound to SEALING at the live head: a passively
/// applied block (catch-up serve, another sealer's broadcast) never
/// auto-proposes — a catching-up node would cut at a stale
/// intermediate head, and a lockstep-catching-up quorum could even
/// co-sign that cut and fork a holder after it dropped history.
#[test]
fn a_passively_applied_block_never_auto_proposes() {
    let mut b = grown_chain(AUTO_CHECKPOINT_MIN_LEN - 1);
    let mut petra = chain_signer("petra", &b, b.blocks.clone());
    // the trigger length arrives via the PASSIVE path — no cut
    b.commit_applied(400, &["petra", "walter"]);
    petra.receive_block(b.blocks.last().expect("built block").clone());
    assert_eq!(petra.chain.blocks.len(), AUTO_CHECKPOINT_MIN_LEN, "passively at length");
    assert_eq!(
        pending_cut(&petra),
        None,
        "a passively applied block never triggers the cut"
    );
    // the next SELF-sealed block fires it
    seal_one(&mut petra, &b, "walter", 90);
    let head = petra.chain.head.as_ref().expect("head").height;
    assert_eq!(
        pending_cut(&petra),
        Some(head),
        "the node's own seal at the live head triggers the cut"
    );
}

/// The automation never cuts while a vote is open: an interfering
/// seal would only stale the cut. The trigger re-fires on the commit
/// that resolves the last open vote.
#[test]
fn no_auto_checkpoint_while_a_vote_is_open() {
    let b = grown_chain(AUTO_CHECKPOINT_MIN_LEN - 1);
    let mut petra = chain_signer("petra", &b, b.blocks.clone());
    // a second, still-open vote holds the cut back
    petra.receive_proposed(91, Surface::Memory, json!({"op": "add_note", "id": 91}), "peer");
    seal_one(&mut petra, &b, "walter", 90);
    assert_eq!(
        pending_cut(&petra),
        None,
        "no cut while another vote is open"
    );
    // resolving the open vote triggers the cut on ITS commit
    let target = petra.chain.head.as_ref().expect("head").height + 1;
    let change = ChainChange::Applied {
        proposal_id: 91,
        surface: Surface::Memory,
        payload: json!({"op": "add_note", "id": 91}),
    };
    let bytes = approval_bytes(&b.republic_id, target, &change);
    let sig = identity_sign(b.key("walter"), &bytes);
    petra.receive_approval(91, "walter", target, &sig);
    petra.chain_sign_and_gossip_approval(91);
    assert_eq!(
        pending_cut(&petra),
        Some(target),
        "the commit that clears the last open vote fires the cut"
    );
}

/// A staled cut needs no timer: the very block that staled it re-runs
/// the trigger and re-proposes at the new head.
#[test]
fn a_staled_auto_cut_re_proposes_on_the_next_commit() {
    let b = grown_chain(AUTO_CHECKPOINT_MIN_LEN - 1);
    let mut petra = chain_signer("petra", &b, b.blocks.clone());
    seal_one(&mut petra, &b, "walter", 90);
    let first_cut = pending_cut(&petra).expect("auto cut pending");
    // an interfering surface vote seals first — the cut goes stale
    // (id 300: well clear of the auto-cut's freshly minted next_id)
    seal_one(&mut petra, &b, "walter", 300);
    let head = petra.chain.head.as_ref().expect("head").height;
    assert_eq!(
        pending_cut(&petra),
        Some(head),
        "the staled cut is re-proposed at the new head"
    );
    assert!(first_cut < head, "the old cut was swept, not resurrected");
}

/// WP4b stage 4b: a holder that is BEHIND a served cut re-anchors on
/// blob + anchor + suffix (hard-verified), and a forged blob is
/// dropped at the cheap rid check.
#[test]
fn a_lagging_holder_re_anchors_on_a_served_blob() {
    let mut b = Builder::new(&["petra", "walter"], 2);
    b.commit_applied(1, &["petra", "walter"]);
    let blob = checkpoint_state(&b.blocks, 1).expect("state@1");
    let anchor = b.seal(
        2,
        ChainChange::Checkpoint {
            upto: 1,
            state_hash: checkpoint_state_hash(&blob),
        },
        &["petra", "walter"],
    );
    b.push(anchor.clone());
    b.commit_applied(7, &["petra", "walter"]);
    let suffix_tail = b.blocks.last().expect("tail").clone();

    // the laggard holds only the genesis
    let mut lag = chain_peer("walter", &b, b.blocks[..1].to_vec());
    assert_eq!(lag.chain.head.as_ref().expect("head").height, 0);
    // a forged blob (wrong founding) dies at the rid check
    let mut forged = blob.clone();
    forged.founding_name = "Fake".to_string();
    lag.receive_checkpoint_blob("petra", forged);
    assert!(lag.chain.served_blobs.is_empty());
    // the served pieces arrive in any order: blob, tail, anchor
    lag.receive_checkpoint_blob("petra", blob.clone());
    lag.receive_block(suffix_tail);
    assert_eq!(lag.chain.head.as_ref().expect("head").height, 0, "waits for the anchor");
    lag.receive_block(anchor);
    assert_eq!(
        lag.chain.head.as_ref().expect("head").height,
        3,
        "re-anchored on blob + anchor + suffix"
    );
    assert!(lag.chain.checkpoint_blob.is_some());
    assert_eq!(
        lag.chain.applied.get(&Surface::Memory).map(|v| v.len()),
        Some(2),
        "pre-cut and post-cut entries both readable"
    );
}

/// A delete vote that arrives inside a served suffix (the re-anchor path
/// applies blocks wholesale) stops the serving at once and makes the
/// sharer forget its path once final - the block-by-block hook's one
/// Files duty.
#[test]
fn a_re_anchor_applies_a_delete_block_to_the_sharers_share_path() {
    let mut b = Builder::new(&["petra", "walter"], 2);
    b.commit_applied(1, &["petra", "walter"]);
    let blob = checkpoint_state(&b.blocks, 1).expect("state@1");
    let anchor = b.seal(
        2,
        ChainChange::Checkpoint {
            upto: 1,
            state_hash: checkpoint_state_hash(&blob),
        },
        &["petra", "walter"],
    );
    b.push(anchor.clone());
    let id = molt_core::MessageId([7u8; 16]);
    let delete = b.seal(
        3,
        ChainChange::Applied {
            proposal_id: 9,
            surface: Surface::Files,
            payload: json!({ "op": "delete", "id": id.to_string(), "by": "walter", "name": "a.txt", "size": 1 }),
        },
        &["petra", "walter"],
    );
    b.push(delete.clone());

    let mut lag = chain_peer("walter", &b, b.blocks[..1].to_vec());
    lag.files.share_paths.insert(id, std::path::PathBuf::from("/tmp/a.txt"));
    lag.receive_checkpoint_blob("petra", blob);
    lag.receive_block(delete.clone());
    lag.receive_block(anchor);
    assert_eq!(lag.chain.head.as_ref().expect("head").height, 3, "re-anchored");
    assert!(lag.share_expired(&id), "the deleted share is not served any more");
    assert!(lag.files.share_paths.contains_key(&id), "effect gate E-F: forgotten once final");
    let known = vec![molt_core::HeightHash { height: 3, hash: block_hash(&b.republic_id, &delete) }];
    wire(&mut lag, "petra", 1, molt_core::WorkspaceEvent::chain_request(4, known));
    lag.settle_gone_shares();
    assert!(!lag.files.share_paths.contains_key(&id), "final: the path is forgotten");
}

/// Review pins: an id collision must never turn the auto-cosign into
/// an unattended approval of a DIFFERENT change, and the gossip frame
/// crosses the wire.
#[test]
fn a_checkpoint_proposal_never_signs_a_colliding_id() {
    let mut b = Builder::new(&["petra", "walter"], 2);
    b.commit_applied(1, &["petra", "walter"]);
    let mut walter = chain_signer("walter", &b, b.blocks.clone());
    let hash = checkpoint_state_hash(&checkpoint_state(&b.blocks, 1).expect("state"));
    // id already names a pending MEMBERSHIP change → refused, unsigned
    walter.receive_membership_proposal(5, MembershipOp::Restored, "petra", &b.pk("petra"), None, Vec::new(), None);
    walter.receive_checkpoint_proposal(5, 1, &hash, false);
    assert!(
        !walter.chain.pending_sigs.contains_key(&5),
        "an occupied id must never be auto-signed"
    );
    assert!(matches!(
        walter.chain.proposal_changes.get(&5),
        Some(ChainChange::Membership { .. })
    ));
    // id already names a SURFACE proposal → refused too
    walter.receive_proposed(6, Surface::Memory, json!({"op": "add_note"}), "peer");
    walter.receive_checkpoint_proposal(6, 1, &hash, false);
    assert!(!walter.chain.pending_sigs.contains_key(&6));
    // a replayed valid frame does not amplify into more signatures
    walter.receive_checkpoint_proposal(9, 1, &hash, false);
    let sigs = walter.chain.pending_sigs.get(&9).map(|p| p.sigs.len());
    walter.receive_checkpoint_proposal(9, 1, &hash, false);
    assert_eq!(walter.chain.pending_sigs.get(&9).map(|p| p.sigs.len()), sigs);
    // the gossip frame is wire-scoped
    assert!(crate::net::crosses_wire(&WorkspaceEvent::CheckpointProposed {
        id: ProposalId(1),
        upto: 1,
        state_hash: hash,
        folded: false,
    }));
}

/// A checkpoint cut pinned at the old head dies when another block
/// commits first — dropped on re-base (re-cut needed), never re-signed
/// into an invalid block.
#[test]
fn a_stale_checkpoint_proposal_dies_on_rebase() {
    let mut b = Builder::new(&["petra", "walter"], 2);
    b.commit_applied(1, &["petra", "walter"]);
    let mut petra = chain_signer("petra", &b, b.blocks.clone());
    let id = match petra.cmd_propose_checkpoint().expect("propose") {
        molt_core::Reply::Proposed { id, .. } => id.0,
        other => panic!("unexpected: {other:?}"),
    };
    // another applied block races the checkpoint to height 2
    b.commit_applied(7, &["petra", "walter"]);
    petra.receive_block(b.blocks.last().expect("block").clone());
    assert_eq!(petra.chain.head.as_ref().expect("head").height, 2);
    assert!(
        !petra.chain.proposal_changes.contains_key(&id)
            && !petra.chain.pending_sigs.contains_key(&id),
        "the stale cut is dropped, not re-signed"
    );
}

/// shared_memory_real.md WP-B keystone: memory's applied entries are
/// ACCUMULATING at a checkpoint cut (`applied_lww_slot` = None), so
/// the fold over the summarized state is byte-identical to the fold
/// over the full chain — a cut can never fork the wiki.
#[test]
fn a_checkpoint_cut_keeps_the_wiki_fold_identical() {
    const ADD_A: &str = "diff --git a/a.md b/a.md\nnew file mode 100644\n--- /dev/null\n+++ b/a.md\n@@ -0,0 +1,2 @@\n+hello\n+world\n";
    const EDIT_A: &str = "diff --git a/a.md b/a.md\n--- a/a.md\n+++ b/a.md\n@@ -1,2 +1,2 @@\n-hello\n+hallo\n world\n";
    let pool = vec!["wss://relay.one".to_string()];
    let mut b = Builder::new_on_relays(&["petra", "walter"], 2, pool);
    for (h, id, patch) in [(1u64, 10u64, ADD_A), (2, 11, EDIT_A)] {
        let block = b.seal(
            h,
            ChainChange::Applied {
                proposal_id: id,
                surface: Surface::Memory,
                payload: serde_json::json!({ "op": "wiki_patch", "value": patch }),
            },
            &["petra", "walter"],
        );
        b.push(block);
    }
    let full = chain_signer("walter", &b, b.blocks.clone());
    let full_tree = full.wiki_tree().expect("a tree");
    assert_eq!(
        full_tree.get("a.md").map(String::as_str),
        Some("hallo\nworld\n")
    );
    let state = checkpoint_state(&b.blocks, 2).expect("summary");
    let mem: Vec<serde_json::Value> = state
        .applied
        .iter()
        .find(|(s, _)| *s == Surface::Memory)
        .map(|(_, entries)| entries.iter().map(|(_, p)| p.clone()).collect())
        .expect("memory summary");
    assert_eq!(
        molt_core::wiki_fold::wiki_fold(&mem),
        full_tree,
        "a cut keeps the fold byte-identical"
    );
}

/// Two racing enables both survive a compaction cut: `set_features`
/// entries ACCUMULATE in the checkpoint summary (deliberately no
/// `applied_lww_slot` — an LWW summary would keep only the later value
/// and silently lose the other vote's addition across the cut).
#[test]
fn racing_feature_enables_both_survive_a_checkpoint_cut() {
    let pool = vec!["wss://relay.one".to_string()];
    let mut b = Builder::new_on_relays(&["petra", "walter"], 2, pool);
    // two independently-proposed enables, each a superset of the
    // baseline but not of each other (the race)
    for (h, value) in [(1, "memory quests"), (2, "memory vault")] {
        let block = b.seal(
            h,
            ChainChange::Applied {
                proposal_id: h,
                surface: Surface::Organization,
                payload: serde_json::json!({ "op": "set_features", "value": value }),
            },
            &["petra", "walter"],
        );
        b.push(block);
    }
    let state = checkpoint_state(&b.blocks, 2).expect("summary");
    let org = state
        .applied
        .iter()
        .find(|(s, _)| *s == Surface::Organization)
        .map(|(_, entries)| entries)
        .expect("organization summary");
    let kept: Vec<&str> = org
        .iter()
        .filter_map(|(_, p)| p.get("value").and_then(serde_json::Value::as_str))
        .collect();
    assert_eq!(
        kept,
        vec!["memory quests", "memory vault"],
        "both racing enables survive the summary"
    );
    // …and the union over the summarized entries is the full set
    let walter = chain_signer("walter", &b, b.blocks.clone());
    assert_eq!(
        walter.effective_features(),
        vec!["memory".to_string(), "quests".to_string(), "vault".to_string()],
    );
}

/// **A cut must not carry every superseded avatar forever**
/// (`member_profiles_plan.md` §3): the profile ops hold per-member LWW
/// slots, so the summary keeps the LATEST picture and description per
/// seat — one seat's edit never drops another's — and the fold over the
/// summarized entries equals the fold over the full chain.
#[test]
fn a_checkpoint_cut_keeps_only_the_latest_avatar_per_member() {
    let pool = vec!["wss://relay.one".to_string()];
    let mut b = Builder::new_on_relays(&["petra", "walter"], 2, pool);
    let entries = [
        ("set_member_image", "petra", "old.png", "b2xk"),
        ("set_member_desc", "petra", "typo", ""),
        ("set_member_image", "walter", "walter.png", "d2FsdGVy"),
        ("set_member_image", "petra", "new.png", "bmV3"),
        ("set_member_desc", "petra", "keeps the bees", ""),
    ];
    for (h, (op, member, value, bytes)) in entries.iter().enumerate() {
        let height = u64::try_from(h + 1).expect("small height");
        let mut payload = serde_json::json!({ "op": op, "member": member, "value": value });
        if !bytes.is_empty() {
            payload["bytes_b64"] = serde_json::Value::String((*bytes).to_string());
        }
        let block = b.seal(
            height,
            ChainChange::Applied {
                proposal_id: height,
                surface: Surface::Organization,
                payload,
            },
            &["petra", "walter"],
        );
        b.push(block);
    }
    let state = checkpoint_state(&b.blocks, 5).expect("summary");
    let org: Vec<(Option<u64>, serde_json::Value)> = state
        .applied
        .iter()
        .find(|(s, _)| *s == Surface::Organization)
        .map(|(_, e)| e.iter().map(|(id, p)| (Some(*id), p.clone())).collect())
        .expect("organization summary");
    let kept: Vec<&str> = org
        .iter()
        .filter_map(|(_, p)| p.get("value").and_then(serde_json::Value::as_str))
        .collect();
    assert_eq!(
        kept,
        vec!["walter.png", "new.png", "keeps the bees"],
        "the cut must keep exactly the latest entry per member and field"
    );

    // the post-cut fold is the live fold
    let full = chain_signer("walter", &b, b.blocks.clone());
    let live: Vec<(String, String, String)> = full
        .member_profiles()
        .iter()
        .map(|(m, p)| ((*m).to_string(), p.image.clone(), p.desc.to_string()))
        .collect();
    let mut cut = chain_signer("walter", &b, vec![b.blocks[0].clone()]);
    cut.chain.applied.insert(Surface::Organization, org);
    let after: Vec<(String, String, String)> = cut
        .member_profiles()
        .iter()
        .map(|(m, p)| ((*m).to_string(), p.image.clone(), p.desc.to_string()))
        .collect();
    assert_eq!(after, live, "a cut must not change what the profiles fold to");
    assert_eq!(
        live,
        vec![
            ("petra".to_string(), "new.png".to_string(), "keeps the bees".to_string()),
            ("walter".to_string(), "walter.png".to_string(), String::new()),
        ]
    );
}

/// A checkpoint seal writes the chain ONCE — on the sealer (the block
/// plus the cut it triggers reach the disk in one write, and the
/// broadcast gate reads that write) and on a passive receiver (one write
/// per accepted batch, the cut included). Review C10: the Checkpoint arm
/// of `after_block_applied` used to add a write of its own on top of the
/// caller's.
#[test]
fn a_checkpoint_seal_writes_the_chain_once() {
    let mut b = Builder::new(&["petra", "walter"], 2);
    b.commit_applied(1, &["petra", "walter"]);
    let mut walter = chain_signer("walter", &b, b.blocks.clone());
    let hash = checkpoint_state_hash(&checkpoint_state(&b.blocks, 1).expect("state"));
    walter.receive_checkpoint_proposal(40, 1, &hash, false);
    let change = ChainChange::Checkpoint {
        upto: 1,
        state_hash: hash,
    };
    let bytes = approval_bytes(&b.republic_id, 2, &change);
    let petra_sig = identity_sign(b.key("petra"), &bytes);
    CHAIN_PERSISTS.with(|c| c.set(0));
    walter.receive_approval(40, "petra", 2, &petra_sig);
    assert_eq!(walter.chain.head.as_ref().expect("head").height, 2, "sealed");
    assert_eq!(walter.chain.blocks.len(), 1, "and cut");
    assert_eq!(
        CHAIN_PERSISTS.with(std::cell::Cell::get),
        1,
        "the sealer writes the cut chain once"
    );

    // a passive holder applies the broadcast block: one write for the batch
    let sealed = walter.chain.blocks.first().expect("anchor").clone();
    let mut petra = chain_peer("petra", &b, b.blocks.clone());
    CHAIN_PERSISTS.with(|c| c.set(0));
    petra.receive_block(sealed);
    assert_eq!(petra.chain.head.as_ref().expect("head").height, 2, "applied");
    assert_eq!(petra.chain.blocks.len(), 1, "and cut");
    assert_eq!(
        CHAIN_PERSISTS.with(std::cell::Cell::get),
        1,
        "a passive receiver writes the cut chain once"
    );
}

/// **K6 keystone: one state, four readings.** A folded cut is hashed by the
/// proposer, re-hashed by every signer before it signs, re-hashed by every
/// walk that ever verifies the block, and finally persisted as the blob. If
/// those readings drift apart the republic simply cannot cut, and nothing
/// says why - so they are pinned against each other here.
#[test]
fn a_folded_cut_hashes_the_same_at_every_site() {
    let mut b = Builder::new(&["petra", "walter"], 2);
    b.commit_wiki(1, "a.md", "A", &["petra", "walter"]);
    b.commit_wiki(2, "notes/b.md", "B", &["petra", "walter"]);

    // site 1: the proposer's own projection
    let walter = chain_signer("walter", &b, b.blocks.clone());
    let state = walter
        .own_checkpoint_state(2, true)
        .expect("the folded projection");
    let hash = checkpoint_state_hash(&state);
    let (_, memory) = state
        .applied
        .iter()
        .find(|(s, _)| *s == Surface::Memory)
        .expect("the memory group");
    assert_eq!(memory.len(), 1, "two patches folded into one commitment");
    assert_eq!(
        memory[0].1.get("op").and_then(serde_json::Value::as_str),
        Some("wiki_base")
    );
    assert_eq!(
        state.consumed_ids,
        vec![1, 2],
        "the folded-away patches stay consumed - no proposal is re-appliable"
    );

    // site 2: the walk that verifies the sealed block
    let anchor = b.seal(
        3,
        ChainChange::CheckpointFolded {
            upto: 2,
            state_hash: hash.clone(),
        },
        &["petra", "walter"],
    );
    let mut chain = b.blocks.clone();
    chain.push(anchor.clone());
    assert_eq!(
        verify_chain(&chain).expect("the walk recomputes the same fold").height,
        3
    );
    let forged = b.seal(
        3,
        ChainChange::CheckpointFolded {
            upto: 2,
            state_hash: molt_storage::content_hash(b"not the projection"),
        },
        &["petra", "walter"],
    );
    let mut bad = b.blocks.clone();
    bad.push(forged);
    assert!(verify_chain(&bad).is_err(), "a forged fold kills the chain");

    // site 3: the seal path, which persists the blob and prunes
    let mut walter = chain_signer("walter", &b, b.blocks.clone());
    walter.receive_checkpoint_proposal(40, 2, &hash, true);
    let change = ChainChange::CheckpointFolded {
        upto: 2,
        state_hash: hash.clone(),
    };
    let bytes = approval_bytes(&b.republic_id, 3, &change);
    let petra_sig = identity_sign(b.key("petra"), &bytes);
    walter.receive_approval(40, "petra", 3, &petra_sig);
    assert_eq!(walter.chain.head.as_ref().expect("head").height, 3);
    assert!(matches!(
        walter.chain.blocks.first().expect("anchor").change,
        ChainChange::CheckpointFolded { .. }
    ));
    let blob = walter.chain.checkpoint_blob.clone().expect("the blob anchors");
    assert_eq!(
        checkpoint_state_hash(&blob),
        hash,
        "the persisted blob IS the state that was signed"
    );

    // site 4: the pruned holder walks its own suffix from that anchor -
    // the folded variant must anchor a suffix, or every upgraded node
    // loses the workspace at the first cut
    let payload = json!({"op": "add_note", "title": "post-cut"});
    walter.receive_proposed(41, Surface::Memory, payload.clone(), "peer");
    let post = ChainChange::Applied {
        proposal_id: 41,
        surface: Surface::Memory,
        payload,
    };
    let bytes = approval_bytes(&b.republic_id, 4, &post);
    let petra_sig = identity_sign(b.key("petra"), &bytes);
    walter.receive_approval(41, "petra", 4, &petra_sig);
    walter.chain_sign_and_gossip_approval(41);
    assert_eq!(
        walter.chain.head.as_ref().expect("head").height,
        4,
        "the pruned holder extends its suffix over a folded anchor"
    );
}

/// Once folded, always folded: a legacy cut after a folded one would make
/// the state a node believes depend on whether it happened to prune.
#[test]
fn a_legacy_cut_after_a_folded_one_is_refused() {
    let mut b = Builder::new(&["petra", "walter"], 2);
    b.commit_wiki(1, "a.md", "A", &["petra", "walter"]);
    let walter = chain_signer("walter", &b, b.blocks.clone());
    let folded_hash = checkpoint_state_hash(
        &walter.own_checkpoint_state(1, true).expect("folded projection"),
    );
    let anchor = b.seal(
        2,
        ChainChange::CheckpointFolded {
            upto: 1,
            state_hash: folded_hash,
        },
        &["petra", "walter"],
    );
    b.push(anchor);
    b.commit_applied(9, &["petra", "walter"]);

    let plain = chain_signer("walter", &b, b.blocks.clone());
    let legacy_hash = checkpoint_state_hash(
        &plain.own_checkpoint_state(3, false).expect("legacy projection"),
    );
    let legacy = b.seal(
        4,
        ChainChange::Checkpoint {
            upto: 3,
            state_hash: legacy_hash,
        },
        &["petra", "walter"],
    );
    let mut chain = b.blocks.clone();
    chain.push(legacy);
    let err = verify_chain(&chain).expect_err("a legacy cut after a folded one");
    assert!(err.contains("after a folded cut"), "{err}");
}

/// A holder that does not hold the folded base cannot re-verify a folded
/// cut in its suffix - and says exactly that, instead of calling the cut
/// forged or, worse, accepting it.
#[test]
fn a_folded_cut_without_its_base_is_refused_by_name() {
    let mut b = Builder::new(&["petra", "walter"], 2);
    b.commit_wiki(1, "a.md", "A", &["petra", "walter"]);
    let walter = chain_signer("walter", &b, b.blocks.clone());
    let first = checkpoint_state_hash(
        &walter.own_checkpoint_state(1, true).expect("folded projection"),
    );
    let anchor = b.seal(
        2,
        ChainChange::CheckpointFolded {
            upto: 1,
            state_hash: first,
        },
        &["petra", "walter"],
    );
    b.push(anchor.clone());
    b.commit_wiki(3, "c.md", "C", &["petra", "walter"]);

    // the blob a pruned holder anchors on, and a SECOND folded cut above it
    let blob = walter
        .own_checkpoint_state(1, true)
        .expect("folded projection");
    let with_base = molt_core::wiki_fold::wiki_fold(&[json!({
        "op": "wiki_patch",
        "value": "diff --git a/a.md b/a.md\nnew file mode 100644\n--- /dev/null\n+++ b/a.md\n@@ -0,0 +1,1 @@\n+A\n",
    })]);
    let mut suffix = vec![anchor];
    suffix.push(b.blocks[3].clone());
    let mut folded_state = fold_state(blob.clone(), &suffix, 3).expect("fold the suffix");
    let second = super::wiki_base::fold_cut(&mut folded_state, CutKind { wiki: true, vault: false }, Held::wiki(Some(&with_base)))
        .expect("the holder that has the base can fold");
    let cut = b.seal(
        4,
        ChainChange::CheckpointFolded {
            upto: 3,
            state_hash: second.hash,
        },
        &["petra", "walter"],
    );
    suffix.push(cut);

    // with the base: verifies. Without it: refused, by name.
    assert!(verify_suffix_chain(&blob, &suffix, &b.republic_id, Some(&with_base)).is_ok());
    let err = verify_suffix_chain(&blob, &suffix, &b.republic_id, None)
        .expect_err("no base, no verdict");
    assert!(err.contains("shared memory base"), "{err}");
}

/// **K6 keystone: the cut must not eat the wiki.** A folded cut drops the
/// patches that produced the tree, so the tree itself has to survive the
/// prune - and where it does not, every read says so instead of reporting
/// an empty knowledge base.
#[test]
fn a_folded_cut_keeps_the_wiki_readable_and_says_so_when_it_cannot() {
    let mut b = Builder::new(&["petra", "walter"], 2);
    b.commit_wiki(1, "a.md", "A", &["petra", "walter"]);
    b.commit_wiki(2, "notes/b.md", "B", &["petra", "walter"]);
    let mut walter = chain_signer("walter", &b, b.blocks.clone());
    assert_eq!(walter.wiki_tree().expect("a tree").len(), 2);

    let hash = checkpoint_state_hash(
        &walter.own_checkpoint_state(2, true).expect("folded projection"),
    );
    walter.receive_checkpoint_proposal(40, 2, &hash, true);
    let change = ChainChange::CheckpointFolded {
        upto: 2,
        state_hash: hash,
    };
    let bytes = approval_bytes(&b.republic_id, 3, &change);
    let petra_sig = identity_sign(b.key("petra"), &bytes);
    walter.receive_approval(40, "petra", 3, &petra_sig);
    assert_eq!(walter.chain.blocks.len(), 1, "history below the cut is dropped");

    // the patches are gone, the documents are not
    let tree = walter.wiki_tree().expect("the folded base survives the cut");
    assert_eq!(tree.get("a.md").map(String::as_str), Some("A\n"));
    assert_eq!(tree.get("notes/b.md").map(String::as_str), Some("B\n"));

    // …and without the base every read refuses BY NAME, rather than
    // answering an empty wiki
    let held = walter.chain.wiki_base.take().expect("the cut kept the tree");
    let err = walter.wiki_tree().expect_err("no base, no tree");
    assert!(
        matches!(err, molt_core::MoltError::WikiBasePending { .. }),
        "{err}"
    );
    let snap = walter.snapshot(Surface::Memory, None, None);
    assert_eq!(snap.wiki_docs, 0);
    assert_eq!(
        snap.wiki_base_pending.map(|p| p.size),
        Some(
            u64::try_from(molt_core::wiki_fold::wiki_base_canonical_bytes(&held).len())
                .expect("size")
        ),
        "the surface shows what is missing, not an empty wiki"
    );

    // the bytes come back: matching ones are adopted, anything else is not
    walter.adopt_wiki_base(Some(molt_core::wiki_fold::wiki_base_canonical_bytes(&held)));
    assert_eq!(walter.wiki_tree().expect("adopted").len(), 2);
    walter.adopt_wiki_base(Some(b"not a base".to_vec()));
    assert!(walter.wiki_tree().is_err(), "garbage is not the base");
    let mut other = held.clone();
    other.insert("c.md".to_string(), "C\n".to_string());
    walter.adopt_wiki_base(Some(molt_core::wiki_fold::wiki_base_canonical_bytes(&other)));
    assert!(
        walter.wiki_tree().is_err(),
        "a well-formed tree that is not the committed one is refused too"
    );
}

/// **The single most important line of K6 (§4.9.6).** While the folded base
/// is missing, the supersede walk must do NOTHING. Run against a base this
/// node does not hold, every pending patch fails to apply and would be
/// retired as superseded - terminal, unattributed, and unrecoverable.
#[test]
fn the_supersede_walk_is_a_no_op_while_the_base_is_missing() {
    let edit_a = "diff --git a/a.md b/a.md\n--- a/a.md\n+++ b/a.md\n@@ -1,1 +1,1 @@\n-A\n+AA\n";
    let mut b = Builder::new(&["petra", "walter"], 2);
    b.commit_wiki(1, "a.md", "A", &["petra", "walter"]);
    let mut walter = chain_signer("walter", &b, b.blocks.clone());
    let hash = checkpoint_state_hash(
        &walter.own_checkpoint_state(1, true).expect("folded projection"),
    );
    walter.receive_checkpoint_proposal(40, 1, &hash, true);
    let change = ChainChange::CheckpointFolded {
        upto: 1,
        state_hash: hash,
    };
    let bytes = approval_bytes(&b.republic_id, 2, &change);
    let petra_sig = identity_sign(b.key("petra"), &bytes);
    walter.receive_approval(40, "petra", 2, &petra_sig);

    // a pending edit of a document only the FOLDED base carries
    walter.receive_proposed(
        11,
        Surface::Memory,
        json!({"op": "wiki_patch", "summary": "x", "value": edit_a}),
        "petra",
    );
    assert_eq!(
        walter.proposals.get(&11).map(|p| p.state),
        Some(ProposalState::Proposed)
    );

    // the base goes missing (a rejoiner has not fetched it yet)
    walter.chain.wiki_base = None;
    walter.bump_applied_epoch();
    walter.supersede_stale_wiki(None);
    let p11 = walter.proposals.get(&11).cloned().expect("card 11");
    assert_eq!(
        p11.state,
        ProposalState::Proposed,
        "a pending patch must survive a base this node simply does not hold"
    );
    assert!(!p11.superseded);
}

/// A4 KEYSTONE (round 3, R1/R20): the cut's wave. A cut moves the base
/// under every open wiki patch - and kills none of them, because the tree
/// is the same tree. They read `rebase` and stay votable; only a patch a
/// COMMITTED change made inapplicable reads `conflict`.
#[test]
fn a_cut_re_bases_an_open_patch_and_a_conflict_kills_one() {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");
    let _guard = rt.enter();
    let mut b = Builder::new(&["petra", "walter"], 2);
    b.commit_wiki(1, "a.md", "A", &["petra", "walter"]);
    let mut walter = chain_signer("walter", &b, b.blocks.clone());

    // an open patch on a document the cut folds away, and one on a fresh path
    let edit_a = "diff --git a/a.md b/a.md\n--- a/a.md\n+++ b/a.md\n@@ -1,1 +1,1 @@\n-A\n+A edited\n";
    let add_b = "diff --git a/b.md b/b.md\nnew file mode 100644\n--- /dev/null\n+++ b/b.md\n@@ -0,0 +1,1 @@\n+B\n";
    for (id, patch) in [(11u64, edit_a), (13, add_b)] {
        walter.receive_proposed(
            id,
            Surface::Memory,
            json!({"op": "wiki_patch", "summary": "x", "value": patch}),
            "petra",
        );
    }

    // the cut seals (n-of-n)
    let hash = walter.own_cut_hash(1, walter.cut_kind(true)).expect("folded projection");
    walter.receive_checkpoint_proposal(40, 1, &hash, true);
    let change = ChainChange::CheckpointFolded {
        upto: 1,
        state_hash: hash,
    };
    let bytes = approval_bytes(&b.republic_id, 2, &change);
    let petra_sig = identity_sign(b.key("petra"), &bytes);
    walter.receive_approval(40, "petra", 2, &petra_sig);
    assert!(
        walter.chain.checkpoint_blob.is_some(),
        "the cut sealed at n-of-n"
    );

    for id in [11u64, 13] {
        let p = walter.proposals.get(&id).cloned().expect("the card");
        assert_eq!(p.state, ProposalState::Proposed, "#{id} is still votable");
        assert!(!p.superseded, "#{id} is not dead");
        assert_eq!(
            p.superseded_kind,
            Some(molt_core::SupersededKind::Rebase),
            "#{id} reads the base move as a re-base"
        );
    }

    // …and now a committed change that really does kill one: a.md is deleted
    let del_a = "diff --git a/a.md b/a.md\ndeleted file mode 100644\n--- a/a.md\n+++ /dev/null\n@@ -1,1 +0,0 @@\n-A\n";
    let height = walter.chain.head.as_ref().expect("a head").height + 1;
    let kill = ChainChange::Applied {
        proposal_id: 21,
        surface: Surface::Memory,
        payload: json!({ "op": "wiki_patch", "value": del_a }),
    };
    let bytes = approval_bytes(&b.republic_id, height, &kill);
    let block = ChainBlock {
        height,
        prev: walter.chain.head.as_ref().expect("a head").hash.clone(),
        change: kill,
        sigs: ["petra", "walter"]
            .iter()
            .map(|m| RosterAttestation {
                member: (*m).to_string(),
                sig: identity_sign(b.key(m), &bytes),
            })
            .collect(),
    };
    walter.receive_block(block);
    let dead = walter.proposals.get(&11).cloned().expect("card 11");
    assert_eq!(dead.state, ProposalState::Rejected, "the edit cannot apply any more");
    assert!(dead.superseded);
    assert_eq!(
        dead.superseded_kind,
        Some(molt_core::SupersededKind::Conflict),
        "a real conflict says conflict, not rebase"
    );
    let alive = walter.proposals.get(&13).cloned().expect("card 13");
    assert_eq!(alive.state, ProposalState::Proposed, "b.md was never touched");
}

/// Wallet plan §15: after a cut the founding rule comes from the anchor;
/// the first retained block is no genesis any more.
#[test]
fn the_wallet_rule_survives_a_cut() {
    let mut b = Builder::new(&["petra", "walter"], 2);
    b.commit_applied(1, &["petra", "walter"]);
    let mut walter = chain_signer("walter", &b, b.blocks.clone());
    let genesis_rule = walter.wallet_rule().expect("genesis rule");
    let hash = checkpoint_state_hash(&checkpoint_state(&b.blocks, 1).expect("state"));
    walter.receive_checkpoint_proposal(40, 1, &hash, false);
    let change = ChainChange::Checkpoint { upto: 1, state_hash: hash };
    let bytes = approval_bytes(&b.republic_id, 2, &change);
    walter.receive_approval(40, "petra", 2, &identity_sign(b.key("petra"), &bytes));
    assert!(matches!(walter.chain.blocks.first().expect("anchor").change, ChainChange::Checkpoint { .. }));
    assert_eq!(walter.wallet_rule(), Some(genesis_rule));
    assert_eq!(walter.wallet_view().phase, molt_core::wallet::WalletPhase::Bounds, "2-of-2 is outside W1");
}

/// B6 (`docs_archive/chain/rejoin_divergence_build_plan.md`): a cut drops the
/// history a fork is healed with, so none is proposed, auto-proposed or
/// co-signed while a peer is diverged or fork candidates are held.
#[test]
fn no_cut_while_a_peer_is_diverged() {
    let mut b = grown_chain(AUTO_CHECKPOINT_MIN_LEN - 1);
    let base = b.clone();
    b.commit_applied(500, &["petra", "walter"]);
    // another branch one block longer, parting at the same height
    let mut other = base.clone();
    other.commit_applied(600, &["petra", "walter"]);
    other.commit_applied(601, &["petra", "walter"]);
    let fork = other.blocks.last().expect("block").clone();

    let mut petra = chain_signer("petra", &b, b.blocks.clone());
    let upto = petra.chain.head.as_ref().expect("head").height;
    let hash = petra.own_cut_hash(upto, petra.cut_kind(false)).expect("hash");
    petra.receive_block_from("walter", fork.clone());
    assert!(!petra.chain.diverged.is_empty(), "walter reads as diverged");
    assert!(petra.cmd_propose_checkpoint().is_err(), "no manual cut");
    // only the divergence holds the automation back
    petra.chain.catchup_from = None;
    seal_one(&mut petra, &b, "walter", 700);
    assert_eq!(pending_cut(&petra), None, "no auto cut either");

    let mut walter = chain_signer("walter", &b, b.blocks.clone());
    walter.receive_block_from("petra", fork);
    assert!(!walter.chain.fork_candidates.is_empty());
    walter.receive_checkpoint_proposal(9, upto, &hash, false);
    assert!(!walter.own_signature_stands(9), "no co-sign while forked");

    walter.chain.fork_candidates.clear();
    // Healing also retires the higher claim on the abandoned branch.
    walter.clear_divergence("petra");
    walter.receive_checkpoint_proposal(9, upto, &hash, false);
    assert!(walter.own_signature_stands(9), "co-signed once healed");
}

/// A cut proposed while this seat's folded base is missing is refused,
/// and signed once the base arrives - without the proposer offering it again.
#[test]
fn a_cut_refused_while_the_base_is_pending_is_signed_once_it_arrives() {
    let mut b = Builder::new(&["petra", "walter"], 2);
    b.commit_wiki(1, "a.md", "A", &["petra", "walter"]);
    b.commit_wiki(2, "notes/b.md", "B", &["petra", "walter"]);
    let mut walter = chain_signer("walter", &b, b.blocks.clone());
    let hash = checkpoint_state_hash(&walter.own_checkpoint_state(2, true).expect("folded"));
    walter.receive_checkpoint_proposal(40, 2, &hash, true);
    let change = ChainChange::CheckpointFolded { upto: 2, state_hash: hash };
    let petra_sig = identity_sign(b.key("petra"), &approval_bytes(&b.republic_id, 3, &change));
    walter.receive_approval(40, "petra", 3, &petra_sig);
    let held = walter.chain.wiki_base.take().expect("the cut kept the tree");
    b.push(walter.chain.blocks[0].clone());
    // the next cut, proposed while walter's base is missing
    b.commit_wiki(3, "c.md", "C", &["petra", "walter"]);
    walter.receive_block(b.blocks.last().cloned().expect("block"));
    let head = walter.chain.head.as_ref().expect("head").height;
    // the honest hash of the next cut, as a seat holding the base computes it
    let next_hash = {
        walter.chain.wiki_base = Some(held.clone());
        let h = checkpoint_state_hash(&walter.own_checkpoint_state(head, true).expect("folded"));
        walter.chain.wiki_base = None;
        h
    };
    walter.receive_checkpoint_proposal_from("petra", 41, head, &next_hash, true);
    assert!(!walter.chain.proposal_changes.contains_key(&41), "refused while pending, not even registered");
    assert!(walter.chain.cut_waiting.contains_key("petra"), "it waits for the base");
    walter.adopt_wiki_base(Some(molt_core::wiki_fold::wiki_base_canonical_bytes(&held)));
    assert!(walter.chain.wiki_base.is_some(), "the base arrived");
    assert!(walter.own_signature_stands(41), "the arrived base lets the seat sign the open cut");
}

/// Walter after one folded cut with its wiki base taken away, and the
/// honest hash of the next cut at its head.
fn walter_missing_the_base() -> (Builder, crate::State, WikiTree, u64, String) {
    let mut b = Builder::new(&["petra", "walter"], 2);
    b.commit_wiki(1, "a.md", "A", &["petra", "walter"]);
    b.commit_wiki(2, "notes/b.md", "B", &["petra", "walter"]);
    let mut walter = chain_signer("walter", &b, b.blocks.clone());
    let hash = checkpoint_state_hash(&walter.own_checkpoint_state(2, true).expect("folded"));
    walter.receive_checkpoint_proposal(40, 2, &hash, true);
    let change = ChainChange::CheckpointFolded { upto: 2, state_hash: hash };
    let petra_sig = identity_sign(b.key("petra"), &approval_bytes(&b.republic_id, 3, &change));
    walter.receive_approval(40, "petra", 3, &petra_sig);
    let held = walter.chain.wiki_base.take().expect("the cut kept the tree");
    b.push(walter.chain.blocks[0].clone());
    b.commit_wiki(3, "c.md", "C", &["petra", "walter"]);
    walter.receive_block(b.blocks.last().cloned().expect("block"));
    let head = walter.chain.head.as_ref().expect("head").height;
    walter.chain.wiki_base = Some(held.clone());
    let next_hash = checkpoint_state_hash(&walter.own_checkpoint_state(head, true).expect("folded"));
    walter.chain.wiki_base = None;
    (b, walter, held, head, next_hash)
}

/// The refusal frame goes out once per cut and reason, not per re-serve.
#[test]
fn a_waiting_cut_is_refused_once_per_cut() {
    let (_, mut walter, _, head, next_hash) = walter_missing_the_base();
    let before = walter.next_seq;
    walter.receive_checkpoint_proposal_from("petra", 41, head, &next_hash, true);
    assert_eq!(walter.next_seq, before + 1, "one refusal");
    walter.receive_checkpoint_proposal_from("petra", 41, head, &next_hash, true);
    walter.receive_checkpoint_proposal_from("petra", 41, head, &next_hash, true);
    assert_eq!(walter.next_seq, before + 1, "a re-serve sends nothing new");
}

/// A head that moved while the base loaded stales the waiting cut: it is
/// dropped, not signed, and nothing new is proposed in its place.
#[test]
fn a_waiting_cut_whose_head_moved_is_dropped() {
    let (mut b, mut walter, held, head, next_hash) = walter_missing_the_base();
    walter.receive_checkpoint_proposal_from("petra", 41, head, &next_hash, true);
    assert!(walter.chain.cut_waiting.contains_key("petra"));
    b.commit_applied(60, &["petra", "walter"]);
    walter.receive_block(b.blocks.last().cloned().expect("block"));
    assert_eq!(walter.chain.head.as_ref().expect("head").height, head + 1, "the head moved");
    walter.adopt_wiki_base(Some(molt_core::wiki_fold::wiki_base_canonical_bytes(&held)));
    assert!(walter.chain.wiki_base.is_some(), "the base arrived");
    assert!(!walter.own_signature_stands(41), "a stale cut is not signed");
    assert!(walter.chain.cut_waiting.is_empty(), "and no longer waits");
    assert_eq!(pending_cut(&walter), None, "nothing proposed in its place");
}

/// A base arriving judges the cuts that waited for it; it never proposes
/// one itself, even on the seat that auto-proposes.
#[test]
fn an_arriving_base_proposes_no_cut() {
    let mut b = Builder::new(&["petra", "walter"], 2);
    for i in 1..=u64::try_from(AUTO_CHECKPOINT_MIN_LEN).expect("small") {
        b.commit_applied(i, &["petra", "walter"]);
    }
    let mut petra = chain_signer("petra", &b, b.blocks.clone());
    assert!(petra.chain.blocks.len() >= AUTO_CHECKPOINT_MIN_LEN);
    petra.rejudge_waiting_cuts();
    assert_eq!(pending_cut(&petra), None);
}

/// A peer's reason is one of a fixed few words; anything else reads `unknown`.
#[test]
fn a_peer_refusal_reason_is_bounded() {
    let b = Builder::new(&["petra", "walter", "dora"], 2);
    let mut petra = chain_signer("petra", &b, b.blocks.clone());
    let Ok(molt_core::Reply::Proposed { id, .. }) = petra.cmd_propose_checkpoint() else {
        panic!("proposed");
    };
    for (seq, (sent, reads)) in (5..).zip([("base loading", "base loading"), ("base\nloading", "unknown"), ("anything", "unknown"), ("base loading\u{7}", "unknown")]) {
        wire(&mut petra, "walter", seq, WorkspaceEvent::VoteRefused { id, voter: "walter".to_string(), height: 1, head: 0, reason: sent.to_string() });
        let rows = petra.chain_sync().cut_wait;
        let row = rows.iter().find(|r| r.seat == "walter").expect("walter waits");
        assert_eq!(row.reason, reads, "{sent:?}");
        assert!(!row.reason.chars().any(char::is_control));
    }
}

/// A workspace change forgets the waiting cuts and the refusals heard.
#[test]
fn a_workspace_reset_forgets_the_cut_waits() {
    let (_, mut walter, _, head, next_hash) = walter_missing_the_base();
    walter.receive_checkpoint_proposal_from("petra", 41, head, &next_hash, true);
    walter.chain.cut_refusals.insert((41, "petra".to_string()), "base loading".to_string());
    walter.files.base_fetch_logged = Some("vault".to_string());
    walter.reset_workspace_state();
    assert!(walter.chain.cut_waiting.is_empty());
    assert!(walter.chain.cut_refusals.is_empty());
    assert!(walter.chain.cut_refused_sent.is_empty());
    assert!(walter.chain.sealed_restores.is_empty());
    assert_eq!(walter.files.base_fetch_logged, None);
}

/// 5f (rejoin plan §C.4c): a cut and an ordinary card sealed at the SAME
/// height on different seats of a chain that ranks. Walter applies the cut
/// first and prunes to it; the card block has the lower identity. Every
/// seat ends on the cut.
#[test]
fn a_cut_and_a_card_at_one_height_end_on_one_chain() {
    use molt_core::chain::{BLOCK_V2_FEATURE, RANK_FEATURE};
    let all = ["petra", "walter", "dora"];
    let mut b = Builder::new_with_features(&all, 2, &[BLOCK_V2_FEATURE, RANK_FEATURE], false);
    b.commit_applied(1, &["petra", "walter"]);
    // an earlier cut below the contested height
    let first = checkpoint_state(&b.blocks, 1).expect("state");
    b.commit(ChainChange::Checkpoint { upto: 1, state_hash: checkpoint_state_hash(&first) }, &all);
    b.commit_applied(3, &["petra", "walter"]);
    let state = checkpoint_state(&b.blocks, 3).expect("state");
    let cut = b.seal(4, ChainChange::Checkpoint { upto: 3, state_hash: checkpoint_state_hash(&state) }, &all);
    let id = |c: &ChainBlock| block_id(&b.republic_id, c, b.v2_from);
    let card = (0..40u64)
        .map(|i| {
            let change = ChainChange::Applied { proposal_id: 50 + i, surface: Surface::Memory, payload: json!({ "op": "add_note", "id": i }) };
            b.seal(4, change, &["petra", "dora"])
        })
        .find(|c| id(c) < id(&cut))
        .expect("a lower card block");
    // walter: the cut first (prunes), then the lower card block
    let mut walter = chain_peer_3("walter", &b);
    wire(&mut walter, "petra", 10, WorkspaceEvent::Committed(cut.clone()));
    assert!(walter.chain.checkpoint_blob.is_some(), "walter pruned to the cut");
    wire(&mut walter, "dora", 11, WorkspaceEvent::Committed(card.clone()));
    // petra: the card first, then the cut
    let mut petra = chain_peer_3("petra", &b);
    wire(&mut petra, "dora", 10, WorkspaceEvent::Committed(card.clone()));
    wire(&mut petra, "walter", 11, WorkspaceEvent::Committed(cut.clone()));
    // the card branch grows by one block
    let mut on_card = b.clone();
    on_card.push(card.clone());
    let next = on_card.commit(
        ChainChange::Applied { proposal_id: 99, surface: Surface::Memory, payload: json!({ "op": "add_note", "id": 99 }) },
        &["petra", "dora"],
    );
    wire(&mut walter, "dora", 12, WorkspaceEvent::Committed(next.clone()));
    wire(&mut petra, "dora", 12, WorkspaceEvent::Committed(next.clone()));
    // dora: the card and the block above it, then the cut below her tip
    let mut dora = chain_peer_3("dora", &b);
    wire(&mut dora, "petra", 10, WorkspaceEvent::Committed(card));
    wire(&mut dora, "petra", 11, WorkspaceEvent::Committed(next));
    wire(&mut dora, "walter", 12, WorkspaceEvent::Committed(cut.clone()));
    let tip = |st: &crate::State| st.chain.head.as_ref().map(|h| (h.height, h.hash.clone())).expect("head");
    let want = (cut.height, id(&cut));
    assert_eq!(tip(&walter), want, "walter keeps the cut");
    assert_eq!(tip(&petra), want, "petra swaps onto it");
    assert_eq!(tip(&dora), want, "dora re-bases onto it");
    assert!(petra.chain.checkpoint_blob.is_some() && dora.chain.checkpoint_blob.is_some(), "both pruned to the cut");
}

/// Builder at height 2, a cut at 3 and a card at 3 whose identity is
/// lower (`card_lower`) or higher than the cut's.
fn cut_and_card(card_lower: bool) -> (Builder, ChainBlock, ChainBlock) {
    let mut b = Builder::new(&["petra", "walter", "dora"], 2);
    b.commit_applied(1, &["petra", "walter"]);
    b.commit_applied(2, &["petra", "walter"]);
    let state = checkpoint_state(&b.blocks, 2).expect("state");
    let cut = b.seal(3, ChainChange::Checkpoint { upto: 2, state_hash: checkpoint_state_hash(&state) }, &["petra", "walter", "dora"]);
    let card = (0..40u64)
        .map(|i| {
            let change = ChainChange::Applied { proposal_id: 50 + i, surface: Surface::Memory, payload: json!({ "op": "add_note", "id": i }) };
            b.seal(3, change, &["petra", "dora"])
        })
        .find(|c| (block_hash(&b.republic_id, c) < block_hash(&b.republic_id, &cut)) == card_lower)
        .expect("a card block on the wanted side");
    (b, cut, card)
}

fn tip_of(st: &crate::State) -> (u64, String) {
    st.chain.head.as_ref().map(|h| (h.height, h.hash.clone())).expect("head")
}

/// Mirrored: the cut has the lower identity. Both arrival orders end on
/// the cut, and the card returns to the vote where it had applied.
#[test]
fn a_lower_cut_wins_its_height_in_either_order() {
    let (b, cut, card) = cut_and_card(false);
    let mut walter = chain_peer_3("walter", &b);
    wire(&mut walter, "dora", 10, WorkspaceEvent::Committed(card.clone()));
    wire(&mut walter, "petra", 11, WorkspaceEvent::Committed(cut.clone()));
    let mut petra = chain_peer_3("petra", &b);
    wire(&mut petra, "walter", 10, WorkspaceEvent::Committed(cut.clone()));
    wire(&mut petra, "dora", 11, WorkspaceEvent::Committed(card));
    assert_eq!(tip_of(&walter), tip_of(&petra));
    assert!(walter.chain.checkpoint_blob.is_some() && petra.chain.checkpoint_blob.is_some(), "both pruned to the cut");
}

/// Today's behaviour: a seat that pruned to the cut cannot take the lower
/// card; the other two converge and it stays apart until it rejoins.
#[test]
fn a_seat_pruned_without_the_dropped_period_stays_apart() {
    let (b, cut, card) = cut_and_card(true);
    let mut old = chain_peer_3("walter", &b);
    wire(&mut old, "petra", 10, WorkspaceEvent::Committed(cut.clone()));
    let mut petra = chain_peer_3("petra", &b);
    wire(&mut petra, "dora", 10, WorkspaceEvent::Committed(card.clone()));
    wire(&mut petra, "walter", 11, WorkspaceEvent::Committed(cut));
    let mut dora = chain_peer_3("dora", &b);
    wire(&mut dora, "petra", 10, WorkspaceEvent::Committed(card.clone()));
    wire(&mut old, "dora", 11, WorkspaceEvent::Committed(card));
    assert_eq!(tip_of(&petra), tip_of(&dora), "the two that can decide agree");
    assert_ne!(tip_of(&old), tip_of(&petra), "the seat without the period stays on the cut");
}

/// The open cut names the seats it waits for and why: the own seat while
/// its base loads, a peer that said so, an unheard one as offline.
#[test]
fn an_open_cut_names_who_it_waits_for() {
    let b = Builder::new(&["petra", "walter", "dora"], 2);
    let mut petra = chain_signer("petra", &b, b.blocks.clone());
    let Ok(molt_core::Reply::Proposed { id, .. }) = petra.cmd_propose_checkpoint() else {
        panic!("proposed");
    };
    let rows = petra.chain_sync().cut_wait;
    let seats: Vec<&str> = rows.iter().map(|r| r.seat.as_str()).collect();
    assert_eq!(seats, ["walter", "dora"], "petra signed, the others not yet");
    assert!(rows.iter().all(|r| r.reason == "offline"), "{rows:?}");
    // walter says why
    wire(&mut petra, "walter", 5, WorkspaceEvent::VoteRefused {
        id,
        voter: "walter".to_string(),
        height: 1,
        head: 0,
        reason: "base loading".to_string(),
    });
    let rows = petra.chain_sync().cut_wait;
    assert!(rows.iter().any(|r| r.seat == "walter" && r.reason == "base loading"), "{rows:?}");
    // a refusal naming another seat than its sender is not a reason
    wire(&mut petra, "walter", 6, WorkspaceEvent::VoteRefused {
        id,
        voter: "dora".to_string(),
        height: 1,
        head: 0,
        reason: "base loading".to_string(),
    });
    assert!(petra.chain_sync().cut_wait.iter().any(|r| r.seat == "dora" && r.reason == "offline"));
}

/// `s` stands at its head for `quiet` seconds, at `now`, and every other
/// seat reported that head.
fn quiet_for(s: &mut crate::State, now: u64, quiet: u64) {
    s.presence.clock_override = Some(now);
    s.chain.head_moved_at = now - quiet;
    let head = s.chain.blocks.last().expect("a head").clone();
    let id = s.block_id_of(&head);
    let me = s.member();
    for seat in s.roster().into_iter().filter(|m| *m != me) {
        s.chain.peer_on_branch.insert(seat, (0, head.height, id.clone(), 0));
    }
}

/// 5e: a seat that has not reported this head could not sign the cut.
#[test]
fn no_tick_cut_while_a_seat_is_not_at_this_head() {
    let now = 1_800_000_000;
    let b = grown_chain(AUTO_CHECKPOINT_MIN_LEN);
    let mut petra = chain_signer("petra", &b, b.blocks.clone());
    quiet_for(&mut petra, now, 3600);
    petra.chain.peer_on_branch.clear();
    petra.auto_checkpoint_tick();
    assert_eq!(pending_cut(&petra), None, "walter's head is unknown here");
    quiet_for(&mut petra, now, 3600);
    petra.auto_checkpoint_tick();
    assert!(pending_cut(&petra).is_some(), "walter reported it");
}

/// A 3-of-3 cut seat `me` at a short chain, and the honest cut hash.
fn cut_seat(me: &str) -> (Builder, crate::State, u64, String) {
    let mut b = Builder::new(&["petra", "walter", "dora"], 2);
    b.commit_applied(1, &["petra", "walter"]);
    let st = genesis_seat(me, &b, b.blocks.clone());
    let head = st.chain.head.as_ref().expect("head").height;
    let hash = checkpoint_state_hash(&st.own_checkpoint_state(head, false).expect("own projection"));
    (b, st, head, hash)
}

/// The cut id `s` has registered, if any.
fn cut_id(s: &crate::State) -> Option<u64> {
    s.chain.proposal_changes.iter().find(|(_, c)| matches!(c, ChainChange::Checkpoint { .. })).map(|(id, _)| *id)
}

/// 5e: three proposers at one head; every arrival order ends on the
/// lowest id, signed.
#[test]
fn three_cuts_at_one_head_converge_on_the_lowest_id() {
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("runtime");
    let _guard = rt.enter();
    let orders: [[(&str, u64); 3]; 2] = [
        [("dora", 60), ("walter", 41), ("petra", 30)],
        [("petra", 30), ("dora", 60), ("walter", 41)],
    ];
    for order in orders {
        let (_, mut walter, head, hash) = cut_seat("walter");
        for (from, id) in order {
            walter.receive_checkpoint_proposal_from(from, id, head, &hash, false);
        }
        assert_eq!(cut_id(&walter), Some(30), "{order:?}");
        assert!(walter.own_signature_stands(30), "{order:?}");
    }
}

/// 5e: the signatures collected for the higher id count for the lower one
/// (the signed bytes carry no id).
#[test]
fn a_switch_keeps_the_collected_signatures() {
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("runtime");
    let _guard = rt.enter();
    let (b, mut walter, head, hash) = cut_seat("walter");
    let change = ChainChange::Checkpoint { upto: head, state_hash: hash.clone() };
    let sign = |seat: &str, st: &crate::State| identity_sign(b.key(seat), &st.signing_bytes_at(head + 1, &change));
    walter.receive_checkpoint_proposal_from("dora", 60, head, &hash, false);
    let petra = sign("petra", &walter);
    walter.receive_approval(60, "petra", head + 1, &petra);
    walter.receive_checkpoint_proposal_from("petra", 41, head, &hash, false);
    let moved = walter.chain.pending_sigs.get(&41).map(|p| p.verified.clone()).unwrap_or_default();
    assert!(moved.contains("petra") && moved.contains("walter"), "{moved:?}");
    let dora = sign("dora", &walter);
    walter.receive_approval(41, "dora", head + 1, &dora);
    assert_eq!(walter.chain.head.as_ref().expect("head").height, head + 1, "the cut sealed at n");
}

/// 5e: one proposer minting descending ids moves a seat once.
#[test]
fn one_proposer_moves_a_seat_once() {
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("runtime");
    let _guard = rt.enter();
    let (_, mut walter, head, hash) = cut_seat("walter");
    walter.receive_checkpoint_proposal_from("petra", 60, head, &hash, false);
    let before = walter.next_seq;
    for id in [50, 41, 30, 20] {
        walter.receive_checkpoint_proposal_from("dora", id, head, &hash, false);
    }
    assert_eq!(cut_id(&walter), Some(50), "dora moved walter once");
    assert_eq!(walter.next_seq, before + 1, "one extra signature");
    walter.receive_checkpoint_proposal_from("petra", 70, head, &hash, false);
    assert_eq!(cut_id(&walter), Some(50), "a higher id is ignored");
}

/// 5c: bogus cuts from one seat do not use up the refusal an honest
/// proposer's mismatch gets.
#[test]
fn a_differing_state_is_told_once_per_proposer() {
    let b = grown_chain(3);
    let mut walter = chain_signer("walter", &b, b.blocks.clone());
    let head = walter.chain.head.as_ref().expect("head").height;
    let wrong = molt_storage::content_hash(b"another state");
    let before = walter.next_seq;
    for id in 41..46 {
        walter.receive_checkpoint_proposal_from("petra", id, head, &wrong, false);
    }
    assert_eq!(walter.next_seq, before + 1, "one refusal for petra");
    walter.receive_checkpoint_proposal_from("dora", 50, head, &wrong, false);
    assert_eq!(walter.next_seq, before + 2, "dora is told too");
}

/// A seat ready to propose by tick: 32 blocks, quiet, every seat level.
fn tick_ready() -> crate::State {
    let b = grown_chain(AUTO_CHECKPOINT_MIN_LEN);
    let mut petra = chain_signer("petra", &b, b.blocks.clone());
    quiet_for(&mut petra, 1_800_000_000, 3600);
    petra
}

/// 5e: the tick's gates, each against a seat that would propose.
#[test]
fn the_tick_holds_for_a_stopped_seat_a_peer_ahead_and_a_tried_head() {
    let mut ready = tick_ready();
    ready.auto_checkpoint_tick();
    assert!(pending_cut(&ready).is_some(), "the control proposes");

    let mut stopped = tick_ready();
    stopped.delivery.evicted = true;
    stopped.auto_checkpoint_tick();
    assert_eq!(pending_cut(&stopped), None, "an evicted seat");

    let mut behind = tick_ready();
    let head = behind.chain.head.as_ref().expect("head").height;
    behind.chain.peer_heights.insert("walter".to_string(), head + 3);
    behind.auto_checkpoint_tick();
    assert_eq!(pending_cut(&behind), None, "a peer reports a higher head");

    let mut tried = tick_ready();
    tried.chain.cut_tried_at = Some(head);
    tried.auto_checkpoint_tick();
    assert_eq!(pending_cut(&tried), None, "this head was tried");
}

/// 5e: a manual cut beside an open identical one joins it.
#[test]
fn a_manual_cut_joins_the_open_one() {
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("runtime");
    let _guard = rt.enter();
    let b = grown_chain(3);
    let mut petra = chain_signer("petra", &b, b.blocks.clone());
    let head = petra.chain.head.as_ref().expect("head").height;
    let hash = checkpoint_state_hash(&petra.own_checkpoint_state(head, false).expect("own projection"));
    petra.receive_checkpoint_proposal(41, head, &hash, false);
    let Ok(molt_core::Reply::Proposed { id, .. }) = petra.cmd_propose_checkpoint() else {
        panic!("proposed");
    };
    assert_eq!(id.0, 41);
    assert_eq!(petra.chain.proposal_changes.len(), 1);
}

/// 5e: the lowest seat is heard but never proposes; the next seat in line
/// proposes once the chain is one step longer and the head stood still
/// for its turn.
#[test]
fn the_lowest_seat_silent_another_proposes_the_cut() {
    use super::checkpoint::CUT_RANK_STEP;
    let now = 1_800_000_000;
    let mut b = grown_chain(AUTO_CHECKPOINT_MIN_LEN + CUT_RANK_STEP - 1);
    let mut walter = chain_signer("walter", &b, b.blocks.clone());
    super::membership_tests::heard(&mut walter, "petra", now, now);
    let turn = walter.seal_pace_secs() + walter.lock_grace();
    quiet_for(&mut walter, now, 10 * turn);
    walter.auto_checkpoint_tick();
    assert_eq!(pending_cut(&walter), None, "rank 1 waits one step longer than the lowest seat");

    b.commit_applied(900, &["petra", "walter"]);
    walter.receive_block(b.blocks.last().cloned().expect("block"));
    assert_eq!(walter.chain.blocks.len(), AUTO_CHECKPOINT_MIN_LEN + CUT_RANK_STEP);
    walter.auto_checkpoint_tick();
    assert_eq!(pending_cut(&walter), None, "not while the head just moved");
    quiet_for(&mut walter, now, turn - 1);
    walter.auto_checkpoint_tick();
    assert_eq!(pending_cut(&walter), None, "rank 1 gives the lowest seat its round");
    quiet_for(&mut walter, now, turn);
    walter.auto_checkpoint_tick();
    let head = walter.chain.head.as_ref().expect("head").height;
    assert_eq!(pending_cut(&walter), Some(head), "the next seat proposes");
}

/// 5e: an unheard lower seat does not count; the seat is rank 0 then.
#[test]
fn a_seat_with_no_heard_seat_below_proposes_at_the_base_length() {
    let now = 1_800_000_000;
    let b = grown_chain(AUTO_CHECKPOINT_MIN_LEN);
    let mut walter = chain_signer("walter", &b, b.blocks.clone());
    super::membership_tests::heard(&mut walter, "petra", now - 3600, now);
    quiet_for(&mut walter, now, super::governance::SEAL_PACE_SECS);
    walter.auto_checkpoint_tick();
    assert!(pending_cut(&walter).is_some(), "petra is unheard: walter is first in line");
}

/// 5e: with the rank a cut passes an open card nobody signs at head+1, and
/// waits for one that collects signatures there; without it any open card
/// holds the cut back, as before.
#[test]
fn under_the_rank_a_cut_passes_an_idle_card_only() {
    use molt_core::chain::{BLOCK_V2_FEATURE, RANK_FEATURE};
    let now = 1_800_000_000;
    let quiet = 10 * super::governance::SEAL_PACE_SECS;

    let plain = grown_chain(AUTO_CHECKPOINT_MIN_LEN);
    let mut petra = chain_signer("petra", &plain, plain.blocks.clone());
    petra.receive_proposed(91, Surface::Memory, json!({"op": "add_note", "id": 91}), "peer");
    quiet_for(&mut petra, now, quiet);
    petra.auto_checkpoint_tick();
    assert_eq!(pending_cut(&petra), None, "no rank: an open card holds the cut");

    let mut b = Builder::new_with_features(&["petra", "walter"], 2, &[BLOCK_V2_FEATURE, RANK_FEATURE], false);
    for i in 1..u64::try_from(AUTO_CHECKPOINT_MIN_LEN).expect("small") {
        b.commit_applied(i, &["petra", "walter"]);
    }
    let card = |s: &mut crate::State| {
        s.receive_proposed(91, Surface::Memory, json!({"op": "add_note", "id": 91}), "peer");
        quiet_for(s, now, quiet);
    };
    let mut idle = genesis_seat("petra", &b, b.blocks.clone());
    card(&mut idle);
    idle.auto_checkpoint_tick();
    let head = idle.chain.head.as_ref().expect("head").height;
    assert_eq!(pending_cut(&idle), Some(head), "nobody signs the card at head+1");

    let mut busy = genesis_seat("petra", &b, b.blocks.clone());
    card(&mut busy);
    let change = ChainChange::Applied { proposal_id: 91, surface: Surface::Memory, payload: json!({"op": "add_note", "id": 91}) };
    let sig = identity_sign(b.key("walter"), &busy.signing_bytes_at(head + 1, &change));
    busy.receive_approval(91, "walter", head + 1, &sig);
    assert!(busy.chain.pending_sigs.get(&91).is_some_and(|p| p.height == head + 1), "walter's signature is held");
    busy.auto_checkpoint_tick();
    assert_eq!(pending_cut(&busy), None, "a card collecting signatures at head+1 seals first");
}

/// 5c: a seat whose state differs tells the proposer once, and the
/// proposer's open cut names it.
#[test]
fn a_cut_whose_state_differs_names_the_seat() {
    let b = grown_chain(3);
    let mut walter = chain_signer("walter", &b, b.blocks.clone());
    let head = walter.chain.head.as_ref().expect("head").height;
    let before = walter.next_seq;
    let wrong = molt_storage::content_hash(b"another state");
    walter.receive_checkpoint_proposal_from("petra", 41, head, &wrong, false);
    assert_eq!(walter.next_seq, before + 1, "one refusal");
    walter.receive_checkpoint_proposal_from("petra", 41, head, &wrong, false);
    assert_eq!(walter.next_seq, before + 1, "a re-serve sends nothing new");
    assert!(!walter.own_signature_stands(41));

    let mut petra = chain_signer("petra", &b, b.blocks.clone());
    let Ok(molt_core::Reply::Proposed { id, .. }) = petra.cmd_propose_checkpoint() else {
        panic!("proposed");
    };
    wire(&mut petra, "walter", 5, WorkspaceEvent::VoteRefused {
        id,
        voter: "walter".to_string(),
        height: head + 1,
        head,
        reason: "state differs".to_string(),
    });
    let rows = petra.chain_sync().cut_wait;
    assert!(rows.iter().any(|r| r.seat == "walter" && r.reason == "state differs"), "{rows:?}");
}
