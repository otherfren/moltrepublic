// SPDX-License-Identifier: GPL-3.0-or-later

//! Tests for [`super::sync`]: catch-up buffering and drain, the served
//! suffix, the anchor bootstrap and the tie-break.

use super::test_support::*;
use super::*;
use molt_core::{ChainChange, Surface};
use serde_json::json;

/// How many open-governance envelopes `st` has authored: the re-serve of
/// open cards and tombstones is what floods a level republic (gap 26).
fn governance_serves(st: &crate::State) -> usize {
    st.chain
        .lock
        .outbox
        .iter()
        .filter(|e| {
            matches!(
                e.body,
                WorkspaceEvent::Proposed { .. }
                    | WorkspaceEvent::Withdrawn { .. }
                    | WorkspaceEvent::Declined { .. }
            )
        })
        .count()
}

/// Gap 26: the CHAIN serve keeps its debounce and its beyond-head refusal;
/// the OPEN GOVERNANCE serve answers a peer's first request (since this
/// seat's start or the peer's return), then only a peer below our head
/// whose claim moved. A level heal retry from the forked branch gets the
/// chain serve but no second governance broadcast.
#[test]
fn open_governance_serves_a_first_request_then_only_a_peer_behind() {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");
    let _guard = rt.enter();
    let (win, lose) = forked_pair();
    let mut walter = chain_signer("walter", &win, win.blocks.clone());
    walter.presence.clock_override = Some(1_000);
    propose(&mut walter, Surface::Memory, json!({ "op": "add_note", "id": 41 }));
    let g0 = governance_serves(&walter);
    assert!(g0 > 0, "the own open card crossed the wire once");

    // petra heals at THIS head height on the forked branch: its retry names
    // the fork point, so the chain is served from there; the first request
    // also carries the open governance, its repeats do not
    let forked = chain_peer("petra", &lose, lose.blocks.clone());
    let retry = |st: &mut crate::State, seq: u64| {
        wire(st, "petra", seq, WorkspaceEvent::chain_request(1, forked.dense_known_heads()));
    };
    retry(&mut walter, 1);
    assert!(walter.next_seq > 2, "the chain suffix went out");
    let g1 = governance_serves(&walter);
    assert!(g1 > g0, "the first request since this seat's start is served");
    walter.presence.clock_override = Some(1_000 + crate::net::CHAIN_SERVE_DEBOUNCE_SECS + 1);
    let before = walter.next_seq;
    retry(&mut walter, 2);
    assert!(walter.next_seq > before, "the chain is served again past the debounce");
    assert_eq!(governance_serves(&walter), g1, "a level retry, whatever its branch, gets no governance");

    // a peer genuinely behind on our branch is served again
    let behind = chain_peer("petra", &win, win.blocks[..1].to_vec());
    walter.presence.clock_override = Some(1_000 + 2 * (crate::net::CHAIN_SERVE_DEBOUNCE_SECS + 1));
    wire(
        &mut walter,
        "petra",
        3,
        WorkspaceEvent::chain_request(1, behind.known_heads()),
    );
    assert!(governance_serves(&walter) > g1, "a peer behind gets every open card");

    // nothing above the head is served at all
    let g2 = governance_serves(&walter);
    wire(&mut walter, "petra", 4, WorkspaceEvent::chain_request(99, vec![]));
    assert_eq!(governance_serves(&walter), g2, "nothing above the head is served");
    // and the debounce still bounds a repeat
    wire(
        &mut walter,
        "petra",
        5,
        WorkspaceEvent::chain_request(1, behind.known_heads()),
    );
    assert_eq!(governance_serves(&walter), g2, "a repeat inside the debounce serves nothing");
}

/// C6: a headless node adopts only ITS republic's genesis — a valid
/// genesis is trivially forgeable.
#[test]
fn a_headless_node_refuses_another_republics_genesis() {
    let b = Builder::new(&["petra", "walter"], 2);
    let other = Builder::new(&["mallory", "walter"], 2);
    let mut walter = chain_peer("walter", &b, b.blocks.clone());
    walter.chain.blocks.clear();
    walter.chain.head = None;
    walter.chain.walk = None;
    walter.receive_block(other.blocks[0].clone());
    assert!(walter.chain.head.is_none(), "a foreign genesis is not adopted");
    walter.receive_block(b.blocks[0].clone());
    assert!(walter.chain.head.is_some(), "the own genesis is");
}

/// KEYSTONE for `tie_break` (previously untested): two members seal
/// competing blocks at the same height; the lower hash wins the tip.
/// A record MATERIALIZED from the displaced block must VANISH with it
/// (review 2026-08-16: flipping it to Proposed minted a permanent,
/// unowned open card — unwithdrawable, re-gossiped forever, and it
/// blocked auto-checkpoints on that holder).
#[test]
fn tie_break_drops_a_materialized_card_with_its_displaced_block() {
    let b = Builder::new(&["petra", "walter"], 2);
    let genesis = b.blocks.clone();
    let block_a = b.seal(
        1,
        ChainChange::Applied {
            proposal_id: 7,
            surface: Surface::Memory,
            payload: json!({ "op": "add_note", "title": "a" }),
        },
        &["petra", "walter"],
    );
    let block_b = b.seal(
        1,
        ChainChange::Applied {
            proposal_id: 9,
            surface: Surface::Memory,
            payload: json!({ "op": "add_note", "title": "b" }),
        },
        &["petra", "walter"],
    );
    let rid = b.republic_id.clone();
    let hash = |blk: &ChainBlock| molt_storage::content_hash(&block_link_bytes(&rid, blk));
    let (winner, loser) = if hash(&block_a) < hash(&block_b) {
        (block_a, block_b)
    } else {
        (block_b, block_a)
    };
    let (loser_id, winner_id) = match (&loser.change, &winner.change) {
        (
            ChainChange::Applied { proposal_id: l, .. },
            ChainChange::Applied { proposal_id: w, .. },
        ) => (*l, *w),
        _ => unreachable!("both are Applied"),
    };

    // the peer adopts the LOSER first (its card is materialized from
    // the block — this holder never saw the gossip), then the winner
    // arrives and takes the tip
    let mut peer = crate::tests::plain_state();
    peer.replica = Some(crate::ReplicaState {
        name: "Chess Club".to_string(),
        member: "walter".to_string(),
        roster: vec!["petra".to_string(), "walter".to_string()],
        rule_m: 2,
        identities: Vec::new(),
        agenda: String::new(),
        features: None,
        republic_id: rid.clone(),
        founded_ts: 0,
    });
    peer.adopt_chain(genesis);
    peer.receive_block(loser);
    assert_eq!(
        peer.proposals.get(&loser_id).map(|p| p.state),
        Some(ProposalState::Applied),
        "the loser's card is materialized while its block stands"
    );

    peer.receive_block(winner);
    assert_eq!(peer.chain.blocks.len(), 2);
    let tip = peer.chain.blocks.last().expect("tip");
    assert!(
        matches!(&tip.change, ChainChange::Applied { proposal_id, .. } if *proposal_id == winner_id),
        "the lower hash holds the tip"
    );
    assert!(
        !peer.proposals.contains_key(&loser_id),
        "the materialized card vanished with its displaced block - no phantom open card"
    );
    assert_eq!(
        peer.proposals.get(&winner_id).map(|p| p.state),
        Some(ProposalState::Applied),
        "the winner's card stands, chain-proven"
    );
}

#[test]
fn a_peer_adopts_a_broadcast_block_and_converges() {
    let b = Builder::new(&["petra", "walter"], 2);
    let genesis = b.blocks.clone();
    // a block committed elsewhere: an Applied change signed by both members
    let change = ChainChange::Applied {
        proposal_id: 1,
        surface: Surface::Memory,
        payload: json!({ "op": "add_note", "title": "minutes" }),
    };
    let block = b.seal(1, change, &["petra", "walter"]);

    // walter holds only the genesis, then the block arrives over the mesh
    let mut peer = crate::tests::plain_state();
    peer.replica = Some(crate::ReplicaState {
        name: "Chess Club".to_string(),
        member: "walter".to_string(),
        roster: vec!["petra".to_string(), "walter".to_string()],
        rule_m: 2,
        identities: Vec::new(), // adopt_chain fills these from the verified head
        agenda: "play chess".to_string(),
        features: None,
        republic_id: b.republic_id.clone(),
        founded_ts: 0,
    });
    peer.adopt_chain(genesis);
    assert!(peer.is_chain_governed());
    assert_eq!(peer.chain.head.as_ref().expect("head").height, 0);

    peer.receive_block(block);
    assert_eq!(peer.chain.blocks.len(), 2, "the peer adopted the broadcast block");
    assert_eq!(peer.chain.head.as_ref().expect("head").height, 1);
    let applied = peer
        .chain.applied
        .get(&Surface::Memory)
        .expect("memory projection");
    assert_eq!(applied.len(), 1);
    assert_eq!(applied[0].0, Some(1), "the projection keeps the proposal id");
    assert_eq!(applied[0].1["title"], json!("minutes"));

    // an invalid block (tampered payload, sigs no longer match) is rejected
    let mut forged = b.seal(
        2,
        ChainChange::Applied {
            proposal_id: 2,
            surface: Surface::Memory,
            payload: json!({ "op": "add_note", "title": "real" }),
        },
        &["petra", "walter"],
    );
    forged.prev = peer.chain.head.as_ref().expect("head").hash.clone();
    if let ChainChange::Applied { payload, .. } = &mut forged.change {
        *payload = json!({ "op": "add_note", "title": "forged" });
    }
    peer.receive_block(forged);
    assert_eq!(peer.chain.blocks.len(), 2, "a tampered block is hard-rejected");
}

/// A block arriving ahead of our head is buffered, then applied once the
/// gap fills — catch-up converges regardless of arrival order.
#[test]
fn out_of_order_blocks_buffer_and_converge() {
    let mut b = Builder::new(&["petra", "walter"], 2);
    let genesis = b.blocks.clone();
    b.commit_applied(1, &["petra", "walter"]);
    b.commit_applied(2, &["petra", "walter"]);
    let block1 = b.blocks[1].clone();
    let block2 = b.blocks[2].clone();

    let mut peer = chain_peer("walter", &b, genesis);
    // the height-2 block arrives first — a gap, so it is buffered
    peer.receive_block(block2);
    assert_eq!(
        peer.chain.head.as_ref().expect("head").height,
        0,
        "a gap block is buffered, not applied"
    );
    assert_eq!(peer.chain.pending_blocks.len(), 1);
    // the height-1 block fills the gap; the buffered height-2 drains behind it
    peer.receive_block(block1);
    assert_eq!(peer.chain.head.as_ref().expect("head").height, 2);
    assert!(peer.chain.pending_blocks.is_empty(), "the buffer drained");
}

/// One survivor holding the full chain re-serves a lagging member the whole
/// missing suffix — the resilience property (any survivor suffices), and the
/// suffix applies even delivered out of order.
#[test]
fn a_survivor_serves_a_lagging_member_the_full_suffix() {
    let mut b = Builder::new(&["petra", "walter"], 2);
    let genesis = b.blocks.clone();
    b.commit_applied(1, &["petra", "walter"]);
    b.commit_applied(2, &["petra", "walter"]);
    let full = b.blocks.clone();

    let mut peer = chain_peer("walter", &b, genesis);
    assert_eq!(peer.chain.head.as_ref().expect("head").height, 0);

    // the survivor serves every block from the peer's head+1 (=1) onward,
    // straight out of its own chain — exactly what serve_chain_from does
    let served: Vec<ChainBlock> = full.iter().filter(|bl| bl.height >= 1).cloned().collect();
    assert_eq!(served.len(), 2, "survivor serves b1 + b2 from its chain");
    for bl in served.into_iter().rev() {
        peer.receive_block(bl); // delivered newest-first to exercise buffering
    }
    assert_eq!(
        peer.chain.head.as_ref().expect("head").height,
        2,
        "the lagging member caught up to the survivor"
    );
    assert!(peer.chain.pending_blocks.is_empty());
}

/// Split a bootstrap offer back into the shape `verify_served` takes.
fn split_bootstrap(
    events: &[WorkspaceEvent],
) -> (Option<molt_core::CheckpointState>, Vec<ChainBlock>) {
    let mut blob = None;
    let mut blocks = Vec::new();
    for ev in events {
        match ev {
            WorkspaceEvent::CheckpointServed { blob: b } => blob = Some(b.clone()),
            WorkspaceEvent::Committed(bl) => blocks.push(bl.clone()),
            other => panic!("a bootstrap offer carries nothing else: {other:?}"),
        }
    }
    (blob, blocks)
}

/// **The anchor is the smallest prefix that verifies standalone.**
///
/// A rejoiner cannot be handed the whole chain — one `set_image` block
/// exceeds the gift-wrap cap — and cannot be handed a bare head, because
/// `verify_chain` is all-or-nothing from the anchor and a headless node
/// drops every block served to it. So it is handed the ANCHOR, and asks
/// for the rest over the ordinary catch-up once it has a workspace.
///
/// The COUNT is asserted, not merely the verification: an implementation
/// that served the whole chain would verify perfectly well and quietly
/// reintroduce the size cliff this exists to avoid.
#[test]
fn the_served_anchor_is_the_smallest_prefix_that_verifies() {
    let mut b = Builder::new(&["petra", "walter"], 2);
    b.commit_applied(1, &["petra", "walter"]);
    b.commit_applied(2, &["petra", "walter"]);

    // a FULL holder offers the genesis, alone
    let full = chain_peer("walter", &b, b.blocks.clone());
    let offer = full.anchor_bootstrap();
    let (blob, blocks) = split_bootstrap(&offer);
    assert!(blob.is_none(), "a full holder has no blob to offer");
    assert_eq!(blocks.len(), 1, "the genesis and nothing else - not the chain");
    assert_eq!(blocks[0].height, 0);
    let (head, sealed) = verify_served(blob.as_ref(), &blocks, Some(&b.republic_id))
        .expect("the genesis verifies standalone");
    assert_eq!(head.height, 0, "a length-1 chain is a valid chain");
    assert_eq!(sealed.republic_id, b.republic_id);

    // …and a PRUNED holder offers its blob plus its anchor block, because
    // by then no node anywhere still holds a genesis
    let blob_at_2 = checkpoint_state(&b.blocks, 2).expect("state@2");
    let anchor = b.seal(
        3,
        ChainChange::Checkpoint {
            upto: 2,
            state_hash: checkpoint_state_hash(&blob_at_2),
        },
        &["petra", "walter"],
    );
    b.push(anchor.clone());
    let mut pruned = chain_peer("walter", &b, b.blocks[..3].to_vec());
    pruned.receive_block(anchor);
    assert!(pruned.chain.checkpoint_blob.is_some(), "the holder pruned");

    let offer = pruned.anchor_bootstrap();
    let (blob, blocks) = split_bootstrap(&offer);
    assert!(blob.is_some(), "a pruned holder's blob IS its trust root");
    assert_eq!(blocks.len(), 1, "the anchor block alone, not the suffix");
    assert_eq!(blocks[0].height, 3);
    let (head, _) = verify_served(blob.as_ref(), &blocks, Some(&b.republic_id))
        .expect("blob + anchor verify standalone under the suffix rules");
    assert_eq!(head.height, 3, "the rejoiner starts at the cut, not at zero");

    // …and broadcasting it must not disturb the SERVER: a 445 reaches
    // every member, so the offer travels back through this node's own
    // apply path (and through every survivor's) as a duplicate
    let before = (pruned.chain.blocks.clone(), pruned.chain.head.clone());
    pruned.serve_chain_anchor();
    assert_eq!(pruned.chain.blocks, before.0, "serving must not move the server's chain");
    assert_eq!(
        pruned.chain.head.as_ref().map(|h| h.height),
        before.1.as_ref().map(|h| h.height),
        "nor its head"
    );
}

/// L3: the future-block buffer holds only heights the drain could ever
/// reach and stays size-capped — an unverified far-future block was
/// buffered forever (and one such block froze auto-compaction).
#[test]
fn a_far_future_block_is_refused_not_buffered() {
    let b = Builder::new(&["petra", "walter"], 2);
    let mut walter = chain_signer("walter", &b, b.blocks.clone());
    let junk = |height: u64| ChainBlock {
        height,
        prev: "00".to_string(),
        change: ChainChange::Applied {
            proposal_id: height,
            surface: Surface::Memory,
            payload: json!({ "op": "add_note" }),
        },
        sigs: Vec::new(),
    };
    walter.receive_block(junk(u64::MAX / 2));
    assert!(
        walter.chain.pending_blocks.is_empty(),
        "a block far past the head never buffers"
    );
    walter.receive_block(junk(3));
    assert!(walter.chain.pending_blocks.is_empty(), "nor does a near one below the threshold");
    walter.receive_block(b.seal(3, junk(3).change, &["petra", "walter"]));
    assert_eq!(walter.chain.pending_blocks.len(), 1, "a near gap buffers for the drain");
}

/// **The catch-up is linear.** Draining a buffered suffix used to verify
/// the whole chain from the anchor for every block, and TWICE per block
/// (a probe clone, then the append) — `2nN + m·N(N+1)` signature checks,
/// all inside one uninterruptible actor turn. A node catching up then
/// looked exactly like a dead one to its peers, which is what the
/// delivery guarantee escalates on.
///
/// Counted, not timed: the assertion is the point of the whole change.
#[test]
fn catching_up_verifies_each_block_once() {
    const N: usize = 40;
    let b = grown_chain(N + 1);
    let mut peer = chain_peer("walter", &b, b.blocks[..1].to_vec());

    // reverse order, so every block buffers and the whole suffix drains
    // in ONE turn — the shape a real catch-up has
    VERIFY_STEPS.with(|c| c.set(0));
    CHAIN_PERSISTS.with(|c| c.set(0));
    for block in b.blocks[1..].iter().rev() {
        peer.receive_block(block.clone());
    }
    let steps = VERIFY_STEPS.with(std::cell::Cell::get);
    let writes = CHAIN_PERSISTS.with(std::cell::Cell::get);

    assert_eq!(
        peer.chain.head.as_ref().expect("head").height,
        u64::try_from(N).expect("small chain"),
        "the whole suffix drained"
    );
    assert_eq!(
        steps, N,
        "each block is verified exactly once - a re-walk per block would \
         cost {} here, and 7M at N=1000",
        N * (N + 1)
    );
    assert_eq!(
        writes, 1,
        "the drained batch is written ONCE - the write blocks on the \
         storage writer's ack, so {N} of them would sit inside one turn"
    );
}

/// Batching the write must not turn "once per block" into "never".
///
/// Every path that accepts a block ends in exactly one
/// `persist_chain_now`; this is the guard for a future third caller that
/// forgets, which would leave accepted blocks unwritten and silently
/// re-fetched on every restart.
#[test]
fn an_accepted_block_is_written_once_and_a_refused_one_not_at_all() {
    let mut b = Builder::new(&["petra", "walter"], 2);
    let genesis = b.blocks.clone();
    b.commit_applied(1, &["petra", "walter"]);
    let mut peer = chain_peer("walter", &b, genesis);

    CHAIN_PERSISTS.with(|c| c.set(0));
    peer.receive_block(b.blocks[1].clone());
    assert_eq!(peer.chain.head.as_ref().expect("head").height, 1);
    assert_eq!(
        CHAIN_PERSISTS.with(std::cell::Cell::get),
        1,
        "an accepted block is written"
    );

    let refused = b.seal(
        2,
        ChainChange::Applied {
            proposal_id: 2,
            surface: Surface::Memory,
            payload: json!({ "op": "add_note", "id": 2 }),
        },
        &["petra"],
    );
    CHAIN_PERSISTS.with(|c| c.set(0));
    peer.receive_block(refused);
    assert_eq!(peer.chain.head.as_ref().expect("head").height, 1);
    assert_eq!(
        CHAIN_PERSISTS.with(std::cell::Cell::get),
        0,
        "a refused block writes nothing"
    );
}

/// A rejoiner that lost everything (no chain, no head) bootstraps from the
/// genesis a survivor serves and then catches up the whole chain — even when
/// later blocks arrive before the genesis (they buffer until it lands). The
/// state-recovery core of Phase 4.
#[test]
fn a_headless_rejoiner_bootstraps_from_a_served_genesis() {
    let mut b = Builder::new(&["petra", "walter"], 2);
    let genesis_block = b.blocks[0].clone();
    b.commit_applied(1, &["petra", "walter"]);
    b.commit_applied(2, &["petra", "walter"]);
    let block1 = b.blocks[1].clone();
    let block2 = b.blocks[2].clone();

    let mut rejoiner = crate::tests::plain_state();
    assert!(!rejoiner.is_chain_governed());

    // a block arrives before the genesis — buffered, still headless
    rejoiner.receive_block(block2);
    assert!(!rejoiner.is_chain_governed());
    assert_eq!(rejoiner.chain.pending_blocks.len(), 1);

    // the survivor serves the genesis — adopt it as the root
    rejoiner.receive_block(genesis_block);
    assert!(rejoiner.is_chain_governed(), "adopted the served genesis");
    assert_eq!(rejoiner.chain.head.as_ref().expect("head").height, 0);

    // the middle block fills the gap; the buffered tail drains behind it
    rejoiner.receive_block(block1);
    assert_eq!(
        rejoiner.chain.head.as_ref().expect("head").height,
        2,
        "the rejoiner caught up the full chain from genesis"
    );
    assert!(rejoiner.chain.pending_blocks.is_empty());
}

/// **§4.9.8: a blob that does not fit a frame is not served.** An
/// over-budget `WorkspaceEvent` is a permanent publish stall - the holder
/// would write nothing more, across restarts - so the honest answer to a
/// peer's request is silence, not a self-inflicted outbox freeze.
#[test]
fn an_oversized_checkpoint_blob_is_served_in_parts() {
    let mut b = Builder::new(&["petra", "walter"], 2);
    b.commit_applied(1, &["petra", "walter"]);
    let blob = checkpoint_state(&b.blocks, 1).expect("state@1");
    let whole = crate::State::served_blob_events(&blob);
    assert!(
        matches!(whole.as_slice(), [WorkspaceEvent::CheckpointServed { .. }]),
        "an ordinary blob is served whole"
    );

    // a blob whose applied history alone outgrows one frame
    let mut fat = blob.clone();
    fat.applied = vec![(
        Surface::Memory,
        (0..2_000u64)
            .map(|i| (i, serde_json::json!({ "op": "add_note", "text": "x".repeat(200) })))
            .collect(),
    )];
    let parts = crate::State::served_blob_events(&fat);
    assert!(parts.len() > 1, "served in parts, not refused");
    let cap = crate::State::served_blob_cap();
    let mut asm = super::blob_parts::BlobAssembly::default();
    let mut got = None;
    // any order reassembles; every part stays within one frame
    for ev in parts.iter().rev() {
        let len = serde_json::to_vec(ev).expect("json").len();
        assert!(len <= cap && len <= super::blob_parts::MAX_SERVED_EVENT, "{len}");
        let WorkspaceEvent::CheckpointServedPart { blob_hash, index, total, data } = ev else {
            panic!("only parts: {ev:?}");
        };
        got = asm.accept("petra", blob_hash, *index, *total, data).or(got);
    }
    assert_eq!(got, Some(fat), "the parts rebuild the blob");
}

/// S3: parts of two blobs interleave without resetting each other; a
/// part set whose bytes do not match the hash yields nothing.
#[test]
fn blob_parts_check_their_hash() {
    let mut b = Builder::new(&["petra", "walter"], 2);
    b.commit_applied(1, &["petra", "walter"]);
    let mut fat = checkpoint_state(&b.blocks, 1).expect("state@1");
    fat.applied = vec![(
        Surface::Memory,
        (0..2_000u64).map(|i| (i, serde_json::json!({ "text": "y".repeat(200) }))).collect(),
    )];
    let parts: Vec<(String, u32, u32, String)> = crate::State::served_blob_events(&fat)
        .into_iter()
        .map(|ev| match ev {
            WorkspaceEvent::CheckpointServedPart { blob_hash, index, total, data } => (blob_hash, index, total, data),
            other => panic!("only parts: {other:?}"),
        })
        .collect();
    // two blobs interleaved: each completes on its own
    let mut asm = super::blob_parts::BlobAssembly::default();
    for (h, i, t, d) in &parts[1..] {
        assert!(asm.accept("petra", &format!("{h}0"), *i, *t, d).is_none());
        assert!(asm.accept("petra", h, *i, *t, d).is_none());
    }
    let (h, i, t, d) = &parts[0];
    assert!(asm.accept("petra", h, *i, *t, d).is_some(), "an interleaved blob still completes");
    let mut asm = super::blob_parts::BlobAssembly::default();
    let wrong = format!("{:0>64}", "1");
    for (_, i, t, d) in &parts {
        assert!(asm.accept("petra", &wrong, *i, *t, d).is_none(), "bytes that miss the hash are refused");
    }
}

/// A2.1 (mcp_agent_friction_fixes.md): a block from another branch - one
/// whose `prev` is not our block below it, or a contender below the tip -
/// flags its SENDER as diverged since the lowest height the two chains can
/// still share, on every surface (chain state, read_chain, status, the
/// session notice). A block from that peer that extends our chain clears
/// the flag again.
#[test]
fn a_block_from_another_branch_flags_its_sender() {
    let base = Builder::new(&["petra", "walter"], 2);
    let mut a = base.clone();
    a.commit_applied(1, &["petra", "walter"]);
    a.commit_applied(2, &["petra", "walter"]);
    let mut b = base.clone();
    b.commit_applied(9, &["petra", "walter"]);
    b.commit_applied(10, &["petra", "walter"]);
    let mut walter = chain_peer("walter", &a, a.blocks.clone());

    // b's block at OUR tip height links to b's height 1, not ours
    walter.receive_block_from("petra", b.blocks[2].clone());
    let since = |st: &crate::State| st.chain.diverged.get("petra").map(|d| d.since_height);
    assert_eq!(since(&walter), Some(1), "the branches part at height 1");
    assert_eq!(walter.chain.blocks.len(), 3, "nothing foreign was adopted");
    let molt_core::Reply::Chain { diverged, .. } = walter.cmd_read_chain().expect("read") else {
        panic!("read_chain answers Reply::Chain");
    };
    assert_eq!((diverged[0].peer.as_str(), diverged[0].since_height), ("petra", 1));
    assert_eq!(walter.status().chain_diverged.len(), 1);
    assert_eq!(walter.session.notice, "chain-diverged:petra:1");

    // b's height-1 block, below our tip: the same signal, the height stays
    walter.receive_block_from("petra", b.blocks[1].clone());
    assert_eq!(since(&walter), Some(1));
    assert_eq!(walter.chain.blocks.len(), 3);

    // a block that EXTENDS our chain from petra clears the flag
    a.commit_applied(3, &["petra", "walter"]);
    walter.receive_block_from("petra", a.blocks[3].clone());
    assert_eq!(walter.chain.blocks.len(), 4);
    assert!(walter.chain.diverged.is_empty(), "petra is back on our branch");
    assert!(walter.status().chain_diverged.is_empty());
}

/// The ordinary race - two seals at the tip on the SAME prev - is what the
/// tie-break resolves; it never reads as divergence.
#[test]
fn a_tip_tie_on_a_shared_prev_is_not_divergence() {
    let base = Builder::new(&["petra", "walter"], 2);
    let mut a = base.clone();
    a.commit_applied(1, &["petra", "walter"]);
    let mut b = base.clone();
    b.commit_applied(9, &["petra", "walter"]);
    let mut walter = chain_peer("walter", &a, a.blocks.clone());
    walter.receive_block_from("petra", b.blocks[1].clone());
    assert!(walter.chain.diverged.is_empty());
    assert_eq!(walter.chain.blocks.len(), 2, "one of the two tip blocks stands");
}

/// A2.3 (`docs_archive/chain/chain_reorg.md` R1-R4): two branches fork at height 1
/// and both grow to 3. The holder of the LARGER-hash branch receives the
/// other branch block by block, in any order, and re-bases onto it: the
/// smaller hash at the first divergent height wins, displaced proposals
/// return to the vote, the flag clears. The holder of the smaller branch
/// keeps its chain when the larger one arrives.
#[test]
fn a_deeper_fork_reorgs_onto_the_smaller_branch() {
    let base = Builder::new(&["petra", "walter"], 2);
    let mut a = base.clone();
    for id in [1, 2, 3] {
        a.commit_applied(id, &["petra", "walter"]);
    }
    let mut b = base.clone();
    for id in [11, 12, 13] {
        b.commit_applied(id, &["petra", "walter"]);
    }
    let rid = &base.republic_id;
    // which branch wins at the fork height 1 (R1)
    let (win, lose) = if block_hash(rid, &a.blocks[1]) < block_hash(rid, &b.blocks[1]) {
        (a, b)
    } else {
        (b, a)
    };
    let applied_ids = |st: &crate::State| -> Vec<u64> {
        st.chain
            .blocks
            .iter()
            .filter_map(|blk| match &blk.change {
                ChainChange::Applied { proposal_id, .. } => Some(*proposal_id),
                _ => None,
            })
            .collect()
    };

    // the loser holds its own branch (3 blocks + genesis); the winner's
    // blocks arrive newest first - the order a live broadcast produces
    let mut loser = chain_peer("walter", &lose, lose.blocks.clone());
    let lost_ids = applied_ids(&loser);
    // two of the displaced cards had a deliberation here, one is a record
    // materialized from the block alone (`by` empty)
    for id in &lost_ids[..2] {
        loser.proposals.get_mut(id).expect("card").by = "walter".to_string();
    }
    for blk in [&win.blocks[3], &win.blocks[2], &win.blocks[1]] {
        loser.receive_block_from("petra", blk.clone());
    }
    assert_eq!(loser.chain.blocks, win.blocks, "re-based onto the smaller branch");
    assert_eq!(applied_ids(&loser), applied_ids(&chain_peer("walter", &win, win.blocks.clone())));
    for id in &lost_ids[..2] {
        assert_eq!(
            loser.proposals.get(id).map(|p| p.state),
            Some(ProposalState::Proposed),
            "displaced proposal {id} returns to the vote"
        );
    }
    assert!(!loser.proposals.contains_key(&lost_ids[2]), "a materialized record has no vote to return to");
    assert!(loser.chain.diverged.is_empty(), "the peer is on our branch now");
    assert!(loser.chain.fork_candidates.is_empty());

    // the winner sees the loser's branch and does not move
    let mut winner = chain_peer("petra", &win, win.blocks.clone());
    for blk in [&lose.blocks[1], &lose.blocks[2], &lose.blocks[3]] {
        winner.receive_block_from("walter", blk.clone());
    }
    assert_eq!(winner.chain.blocks, win.blocks, "the smaller branch stands");
}

/// R2: a pruned holder cannot verify below its anchor, so a fork below the
/// cut is left alone - flagged, never adopted.
#[test]
fn a_reorg_never_crosses_the_cut() {
    let base = Builder::new(&["petra", "walter"], 2);
    let mut b = base.clone();
    b.commit_applied(1, &["petra", "walter"]);
    b.commit_applied(2, &["petra", "walter"]);
    let blob_at_2 = checkpoint_state(&b.blocks, 2).expect("state@2");
    let anchor = b.seal(
        3,
        ChainChange::Checkpoint { upto: 2, state_hash: checkpoint_state_hash(&blob_at_2) },
        &["petra", "walter"],
    );
    b.push(anchor.clone());
    let mut pruned = chain_peer("walter", &b, b.blocks[..3].to_vec());
    pruned.receive_block(anchor);
    assert!(pruned.chain.checkpoint_blob.is_some(), "the holder pruned");
    let before = pruned.chain.blocks.clone();

    // another branch that forked at height 2, below the cut
    let mut c = base.clone();
    c.commit_applied(1, &["petra", "walter"]);
    c.commit_applied(22, &["petra", "walter"]);
    c.commit_applied(23, &["petra", "walter"]);
    c.commit_applied(24, &["petra", "walter"]);
    for blk in [&c.blocks[4], &c.blocks[3], &c.blocks[2]] {
        pruned.receive_block_from("petra", blk.clone());
    }
    assert_eq!(pruned.chain.blocks, before, "nothing below the cut is re-based");
    assert!(pruned.chain.checkpoint_blob.is_some());
}

/// R3: a run ends before a block below the threshold, as if that block had
/// not arrived; the signed one at its height continues it.
#[test]
fn a_run_ends_before_a_block_below_the_threshold() {
    let base = Builder::new(&["petra", "walter"], 2);
    let rid = &base.republic_id;
    let mut a = base.clone();
    for id in [1, 2, 3] {
        a.commit_applied(id, &["petra", "walter"]);
    }
    // a branch whose block 1 wins the fork by hash - found by trying ids
    let mut w = None;
    for id in [11u64, 21, 31, 41, 51, 61, 71, 81] {
        let mut cand = base.clone();
        cand.commit_applied(id, &["petra", "walter"]);
        if block_hash(rid, &cand.blocks[1]) < block_hash(rid, &a.blocks[1]) {
            w = Some(cand);
            break;
        }
    }
    let mut w = w.expect("one of eight ids hashes below the other branch");
    // …with a forged block 2 (one signature, m = 2) that block 3 links to
    let forged = w.seal(
        2,
        ChainChange::Applied {
            proposal_id: 12,
            surface: Surface::Memory,
            payload: json!({ "op": "add_note", "id": 12 }),
        },
        &["petra"],
    );
    let mut signed = w.clone();
    signed.commit_applied(12, &["petra", "walter"]);
    signed.commit_applied(13, &["petra", "walter"]);
    w.push(forged);
    w.commit_applied(13, &["petra", "walter"]);
    let mut alone = chain_peer("walter", &a, a.blocks.clone());
    alone.receive_block_from("petra", w.blocks[1].clone());
    let mut loser = chain_peer("walter", &a, a.blocks.clone());
    for blk in [&w.blocks[3], &w.blocks[2], &w.blocks[1]] {
        loser.receive_block_from("petra", blk.clone());
    }
    assert_eq!(loser.chain.blocks, w.blocks[..2], "the run ends before the forged block");
    assert_eq!(loser.chain.blocks, alone.chain.blocks, "as if only block 1 had arrived");
    assert!(loser.chain.fork_candidates.is_empty());
    for blk in &signed.blocks[2..] {
        loser.receive_block_from("petra", blk.clone());
    }
    assert_eq!(loser.chain.blocks, signed.blocks, "the signed block continues the run");
    // the signed one before the fork block: the whole run at once
    let mut waits = chain_peer("walter", &a, a.blocks.clone());
    for blk in [&w.blocks[2], &signed.blocks[3], &signed.blocks[2], &w.blocks[2], &w.blocks[1]] {
        waits.receive_block_from("petra", blk.clone());
    }
    assert_eq!(waits.chain.blocks, signed.blocks);
}

fn compare(st: &mut State, samples: Vec<molt_core::HeightHash>) -> Result<serde_json::Value, molt_core::MoltError> {
    let seq = st.next_seq;
    let reply = st.handle(molt_core::Command::ChainCompare { samples });
    assert_eq!(st.next_seq, seq, "comparison sends nothing");
    reply.map(|r| serde_json::to_value(r).expect("comparison reply"))
}

#[test]
fn chain_compare_names_the_fork_height() {
    let mut ours = Builder::new(&["a", "b"], 2);
    ours.commit_applied(1, &["a", "b"]);
    let mut theirs = ours.clone();
    for id in [2, 3, 4] {
        ours.commit_applied(id, &["a", "b"]);
        theirs.commit_applied(id + 10, &["a", "b"]);
    }
    let mut a = genesis_seat("a", &ours, ours.blocks.clone());
    let b = genesis_seat("b", &theirs, theirs.blocks.clone());
    let mut samples = b.dense_known_heads();
    let reply = compare(&mut a, samples.clone()).expect("head first");
    assert_eq!(reply, json!({ "reply": "chain_compared", "first_differs": 2, "held_from": 0, "held_to": 4 }));
    samples.retain(|s| s.height != 2);
    samples.reverse();
    assert_eq!(compare(&mut a, samples).expect("sparse")["first_differs"], 3);
}

#[test]
fn chain_compare_of_an_own_prefix_names_none() {
    let mut ours = Builder::new_with_features(&["a", "b", "c"], 2, &["block-v2"], false);
    let mut theirs = ours.clone();
    ours.commit_applied(1, &["a", "b"]);
    ours.commit_applied(2, &["a", "b"]);
    theirs.commit_applied(1, &["b", "c"]);
    let mut a = genesis_seat("a", &ours, ours.blocks.clone());
    let b = genesis_seat("b", &theirs, theirs.blocks.clone());
    let mut seat = molt_core::SeatSync { member: "b".into(), ..Default::default() };
    b.fill_seat_reports(std::slice::from_mut(&mut seat));
    let mut samples = b.known_heads();
    samples.push(molt_core::HeightHash {
        height: seat.head_height.expect("reported height"),
        hash: seat.head_hash.expect("reported prefix"),
    });
    let reply = compare(&mut a, samples).expect("same v2 decision with other signers");
    assert_eq!(reply, json!({ "reply": "chain_compared", "first_differs": null, "held_from": 0, "held_to": 2 }));
    let mut wrong = theirs.head_hash;
    wrong.replace_range(12.., &"0".repeat(52));
    let full = molt_core::HeightHash { height: 1, hash: wrong };
    assert_eq!(compare(&mut a, vec![full]).expect("full id")["first_differs"], 1);
}

#[test]
fn chain_compare_outside_the_held_range_is_no_difference() {
    use super::rank_tests::{next_cut, pruned_and_extended, ranked};
    let b = ranked();
    let cut = next_cut(&b);
    let (mut a, _) = pruned_and_extended("a", &b, &cut);
    let sample = |height| molt_core::HeightHash { height, hash: "0".repeat(12) };
    let mut samples = vec![sample(3), sample(6), sample(u64::MAX)];
    let reply = compare(&mut a, samples.clone()).expect("outside");
    assert_eq!(reply, json!({ "reply": "chain_compared", "first_differs": null, "held_from": 4, "held_to": 5 }));
    samples.push(sample(4));
    assert_eq!(compare(&mut a, samples).expect("at the cut")["first_differs"], 4);
}

#[test]
fn chain_compare_checks_every_sample_before_comparing() {
    let b = Builder::new(&["a", "b"], 2);
    let mut a = genesis_seat("a", &b, b.blocks.clone());
    let sample = molt_core::HeightHash { height: 0, hash: "0".repeat(64) };
    assert!(compare(&mut a, vec![sample.clone(); 64]).is_ok());
    assert!(compare(&mut a, vec![sample.clone(); 65]).is_err());
    assert!(compare(&mut a, vec![]).is_err());
    for hash in ["a".repeat(11), "a".repeat(13), "a".repeat(65), "g".repeat(12), "é".repeat(32)] {
        let bad = molt_core::HeightHash { height: 9, hash };
        assert!(compare(&mut a, vec![sample.clone(), bad]).is_err());
    }
    assert!(compare(&mut crate::tests::plain_state(), vec![sample]).is_err(), "no held range");
}

/// R5: a fork-aware request names what the requester holds; the server
/// serves from one above the highest sample it shares, not from the
/// requester's estimate - and a plain request still serves from
/// `from_height`.
#[test]
fn a_chain_request_names_the_fork_point() {
    let base = Builder::new(&["petra", "walter"], 2);
    let rid = base.republic_id.clone();
    let mut a = base.clone();
    for id in [1, 2, 3, 4] {
        a.commit_applied(id, &["petra", "walter"]);
    }
    let mut b = base.clone();
    b.commit_applied(1, &["petra", "walter"]);
    b.commit_applied(2, &["petra", "walter"]);
    b.commit_applied(33, &["petra", "walter"]);
    b.commit_applied(34, &["petra", "walter"]);
    let server = chain_peer("walter", &a, a.blocks.clone());
    let requester = chain_peer("petra", &b, b.blocks.clone());
    let known = requester.known_heads();
    assert_eq!(
        known.iter().map(|k| k.height).collect::<Vec<_>>(),
        vec![4, 3, 2, 0],
        "head, then back geometrically"
    );
    assert_eq!(known[2].hash, block_hash(&rid, &a.blocks[2]), "the shared prefix matches");
    assert_eq!(server.serve_from_for(5, &known), 3, "serve from the block above the last shared one");
    assert_eq!(server.serve_from_for(5, &[]), 5, "a plain request keeps its estimate");
}

/// A5 KEYSTONE (round 3, D9/R3): a seat the republic ran on without reads
/// its DISTANCE, not a divergence - the peers' blocks arrive and are
/// refused, and `peers_ahead` says how far behind this node is.
#[test]
fn a_seat_the_republic_ran_past_reads_the_distance() {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");
    let _guard = rt.enter();
    let mut b = Builder::new(&["petra", "walter", "dora"], 2);
    b.commit_applied(1, &["petra", "dora"]);
    // this seat stops here; the others run on
    let mut walter = chain_peer("walter", &b, b.blocks.clone());
    let head_here = walter.chain.head.as_ref().expect("a head").height;
    b.commit_applied(2, &["petra", "dora"]);
    b.commit_applied(3, &["petra", "dora"]);
    assert_eq!(walter.chain_lag().peers_ahead, 0, "nothing heard yet, nothing claimed");
    for block in &b.blocks[2..] {
        wire(&mut walter, "petra", 10 + block.height, WorkspaceEvent::Committed(block.clone()));
    }
    let lag = walter.chain_lag();
    assert_eq!(
        walter.chain.head.as_ref().expect("a head").height - head_here,
        2,
        "these blocks fit - the seat catches up and the lag is the point of the FIELD, not the test transport"
    );
    assert_eq!(lag.peers_ahead, 0, "having applied them, it is level again");

    // now a block it CANNOT apply (a gap): the claim still counts
    b.commit_applied(4, &["petra", "dora"]);
    b.commit_applied(5, &["petra", "dora"]);
    let far = b.blocks.last().expect("a block").clone();
    wire(&mut walter, "petra", 40, WorkspaceEvent::Committed(far));
    assert!(
        walter.chain_lag().peers_ahead >= 2,
        "a peer two blocks up is two blocks ahead: {:?}",
        walter.chain_lag()
    );
    assert!(
        walter.chain.diverged.is_empty(),
        "distance is not contradiction - `diverged` must stay empty"
    );
}

/// The status table: this seat's own head, the highest height a peer
/// claimed, nothing for a peer that never claimed one, and the last
/// height each seat signed.
#[test]
fn the_status_table_reads_each_seats_height() {
    let mut b = Builder::new(&["petra", "walter", "dora"], 2);
    b.commit_applied(1, &["petra", "dora"]);
    let mut walter = chain_peer("walter", &b, b.blocks.clone());
    let head = walter.chain.head.as_ref().expect("a head").height;
    walter.note_peer_height("petra", head + 2);
    let status = walter.status();
    let seat = |m: &str| status.seats.iter().find(|s| s.member == m).expect("a row").clone();
    assert_eq!(seat("walter").height, Some(head), "the own head");
    assert_eq!(seat("petra").height, Some(head + 2), "the claim");
    assert_eq!(seat("dora").height, None, "never claimed: unknown, not 0");
    assert_eq!(seat("dora").signed, Some(1), "dora signed block 1");
    assert_eq!(seat("walter").signed, Some(0), "walter signed only the genesis");
}

/// A seat never seen here, in a republic whose founding date this node
/// does not know (a recovery from an older coordinator): silent, with an
/// age of 0 = unknown - never "since the epoch".
#[test]
fn a_never_seen_seat_of_unknown_founding_reads_silent_with_no_age() {
    let mut b = Builder::new(&["petra", "walter", "dora"], 2);
    b.commit_applied(1, &["petra", "dora"]);
    let walter = chain_peer("walter", &b, b.blocks.clone());
    assert_eq!(walter.replica.as_ref().map(|r| r.founded_ts), Some(0), "the fixture knows no founding");
    let lag = walter.chain_lag();
    let petra = lag.silent.iter().find(|s| s.member == "petra").expect("never seen = silent");
    assert_eq!(petra.secs, 0, "unknown age reads 0, not the seconds since 1970");
    assert!(lag.silent.iter().all(|s| s.member != "walter"), "never the own seat");
}

/// A6 KEYSTONE: while the peers are ahead, this seat's vote would be
/// signed at a height the republic has left - so the vote is REFUSED here
/// instead of answering like a success (round 3: eleven approvals into a
/// void).
#[test]
fn a_vote_is_refused_while_the_peers_are_ahead() {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");
    let _guard = rt.enter();
    let b = Builder::new(&["petra", "walter", "dora"], 2);
    let mut walter = chain_peer("walter", &b, b.blocks.clone());
    // a real seat holds its key: a keyless vote is refused for that reason
    walter.identity_sk = Some(b.key("walter").clone());
    walter.receive_proposed(7, Surface::Memory, json!({ "op": "add_note", "id": 7 }), "petra");
    assert!(
        walter.cmd_approve(molt_core::ProposalId(7), None).is_ok(),
        "level with the republic, the vote counts"
    );
    walter.note_peer_height("petra", 3);
    let (res, logs) = crate::wake::tests::capture(|| walter.cmd_decline(molt_core::ProposalId(7), None));
    let err = res.expect_err("a lagging vote is refused");
    assert!(logs.contains("vote=refused_lagging") && logs.contains("peers_ahead="), "the error log keeps it: {logs}");
    assert!(
        matches!(&err, molt_core::MoltError::ChainLagging { peers_ahead, peer } if *peers_ahead >= 2 && peer == "petra"),
        "the refusal names the distance: {err:?}"
    );
}

/// A5: a seat that stopped co-signing shows up as SILENT (stale signer),
/// which is a different fact from a fork - and a seat that merely lost the
/// race to one seal is NOT silent: an m-of-n block keeps the signatures it
/// held, the late ones never land, so a signature this node verified
/// counts, sealed or not.
#[test]
fn a_seat_that_stopped_signing_is_reported_stale() {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");
    let _guard = rt.enter();
    let mut b = Builder::new(&["petra", "walter", "dora"], 2);
    b.commit_applied(1, &["petra", "dora"]);
    let one = chain_peer("walter", &b, b.blocks.clone());
    assert!(
        one.stale_signers().is_empty(),
        "one missed block is a lost race, not silence: {:?}",
        one.stale_signers()
    );
    b.commit_applied(2, &["petra", "dora"]);
    let mut walter = chain_signer("walter", &b, b.blocks.clone());
    let stale = walter.stale_signers();
    assert!(
        stale.iter().any(|s| s.member == "walter" && s.last_signed_height == 0),
        "walter signed only the genesis: {stale:?}"
    );
    assert!(
        !stale.iter().any(|s| s.member == "petra"),
        "petra signed the head, she is not stale: {stale:?}"
    );
    walter.receive_proposed(7, Surface::Memory, json!({ "op": "add_note", "id": 7 }), "petra");
    walter
        .cmd_approve(molt_core::ProposalId(7), None)
        .expect("level with the republic, the vote counts");
    assert!(
        !walter.stale_signers().iter().any(|s| s.member == "walter"),
        "a verified signature counts before it seals: {:?}",
        walter.stale_signers()
    );
}

fn changes(st: &crate::State) -> Vec<ChainChange> {
    st.chain.blocks.iter().map(|b| b.change.clone()).collect()
}

/// Audit (chain, high): the link hash covers the attestation list, which
/// the verifier only filters, so one seat could re-send an old block with a
/// junk attestation, grind its hash below ours and roll back every block
/// above it. A same-decision variant may win the slot, never the history.
#[test]
fn a_junk_attestation_variant_never_rolls_back_the_chain() {
    let mut b = Builder::new(&["petra", "walter", "dora"], 2);
    for id in [1, 2, 3] {
        b.commit_applied(id, &["petra", "walter"]);
    }
    let rid = b.republic_id.clone();
    let mut walter = chain_peer_3("walter", &b);
    let before = changes(&walter);
    let honest = b.blocks[1].clone();
    let variant = (0u32..64)
        .map(|i| {
            let mut v = honest.clone();
            v.sigs.push(molt_core::RosterAttestation { member: "zz".to_string(), sig: format!("{i:064x}") });
            v
        })
        .find(|v| block_hash(&rid, v) < block_hash(&rid, &honest))
        .expect("a lower-hash variant within 64 tries");
    walter.receive_block_from("dora", variant);
    assert_eq!(changes(&walter), before, "no decision is rolled back");
    assert_eq!(walter.chain.head.as_ref().map(|h| h.height), Some(3));
    for id in [1u64, 2, 3] {
        assert_eq!(walter.proposals.get(&id).map(|p| p.state), Some(ProposalState::Applied), "card {id}");
    }
}

/// The same attack by a seat that may sign the block: a re-picked valid
/// signer set is a variant of the same decision. The lower hash wins the
/// slot (convergence), the blocks above are re-linked, nothing is dropped,
/// and the original holder converges on the same chain.
#[test]
fn a_signer_set_variant_relinks_instead_of_rolling_back() {
    // a chain whose block 1 has a lower-hash signer-set variant
    let (b, variant) = (1u64..40)
        .find_map(|k| {
            let mut b = Builder::new(&["petra", "walter", "dora"], 2);
            for id in [k * 10, k * 10 + 1, k * 10 + 2] {
                b.commit_applied(id, &["petra", "walter"]);
            }
            let honest = b.blocks[1].clone();
            [&["petra", "dora"][..], &["walter", "dora"], &["dora", "petra", "walter"]]
                .iter()
                .map(|s| ChainBlock { prev: honest.prev.clone(), ..b.seal(1, honest.change.clone(), s) })
                .find(|v| block_hash(&b.republic_id, v) < block_hash(&b.republic_id, &honest))
                .map(|v| (b, v))
        })
        .expect("a chain with a lower signer-set variant");
    let ids: Vec<u64> = b.blocks[1..]
        .iter()
        .filter_map(|blk| match &blk.change {
            ChainChange::Applied { proposal_id, .. } => Some(*proposal_id),
            _ => None,
        })
        .collect();
    let mut walter = chain_peer_3("walter", &b);
    let before = changes(&walter);
    walter.receive_block_from("dora", variant.clone());
    assert_eq!(changes(&walter), before, "no decision is rolled back");
    assert_eq!(walter.chain.blocks[1], variant, "the lower variant holds the slot");
    let relinked = walter.chain.blocks.clone();
    assert!(walter.walk_own(&relinked).is_ok(), "the re-linked chain verifies");
    for id in ids {
        assert_eq!(walter.proposals.get(&id).map(|p| p.state), Some(ProposalState::Applied), "card {id}");
    }
    // the old links arriving afterwards change nothing
    for blk in b.blocks[1..].iter().rev() {
        walter.receive_block_from("petra", blk.clone());
    }
    assert_eq!(walter.chain.blocks, relinked, "the lower variant stands");

    // a holder of the original chain that hears the re-linked one converges
    let mut petra = chain_peer_3("petra", &b);
    for blk in relinked[1..].iter().rev() {
        petra.receive_block_from("walter", blk.clone());
    }
    assert_eq!(petra.chain.blocks, relinked, "both holders converge");
}

/// Q3 over a catch-up: the pool edits of one batch adopt against the pool
/// the batch ends on, so a relay a later edit dropped again never lands.
#[test]
fn a_catch_up_adopts_only_the_relays_its_last_pool_keeps() {
    let one = "wss://relay.one".to_string();
    let onion = |c: char| format!("ws://{}.onion", c.to_string().repeat(56));
    let (kept, dropped) = (onion('a'), onion('b'));
    let mut b = Builder::new_on_relays(&["petra", "walter"], 2, vec![one.clone()]);
    let mut walter = chain_peer("walter", &b, b.blocks.clone());
    let edit = |proposal_id: u64, value: String| ChainChange::Applied {
        proposal_id,
        surface: Surface::Organization,
        payload: serde_json::json!({ "op": "set_relays", "value": value }),
    };
    b.commit(edit(1, format!("{one} {dropped}")), &["petra", "walter"]);
    b.commit(edit(2, format!("{one} {kept}")), &["petra", "walter"]);

    walter.receive_block_from("petra", b.blocks[2].clone());
    walter.receive_block_from("petra", b.blocks[1].clone());
    assert_eq!(walter.chain.blocks.len(), 3);
    let pool: Vec<(String, bool)> =
        walter.session.settings.relays.iter().map(|r| (r.url.clone(), r.confirmed)).collect();
    assert_eq!(pool, vec![(kept, true)]);
}

/// A peer dropped this seat's vote: the toast goes, so the error log keeps it.
#[test]
fn a_refused_vote_lands_in_the_log() {
    let b = Builder::new(&["petra", "walter", "dora"], 2);
    let mut walter = chain_peer("walter", &b, b.blocks.clone());
    let (_, logs) = crate::wake::tests::capture(|| walter.cmd_net_vote_refused(molt_core::ProposalId(7), "petra", 303));
    assert!(logs.contains("WARN"), "{logs}");
    for field in ["vote=refused", "proposal=7", "peer=petra", "peer_head=303", "head=0"] {
        assert!(logs.contains(field), "{field}: {logs}");
    }
}

/// S1 (`chain_divergence_plan.md`): `read_chain` names each block's link
/// hash and its `prev`, so two seats compare chains by hash. The same
/// decision under another attestation list is another block.
#[test]
fn read_chain_carries_hash_and_prev() {
    let base = Builder::new(&["petra", "walter", "dora"], 2);
    let mut a = base.clone();
    a.commit_applied(1, &["petra", "walter"]);
    a.commit_applied(2, &["petra", "walter"]);
    let mut v = base.clone();
    v.commit_applied(1, &["dora", "petra"]);
    let rows = |st: &crate::State| {
        let molt_core::Reply::Chain { blocks, .. } = st.cmd_read_chain().expect("read") else {
            panic!("read_chain answers Reply::Chain");
        };
        blocks
    };
    let walter = rows(&chain_peer("walter", &a, a.blocks.clone()));
    let petra = rows(&chain_peer("petra", &a, a.blocks.clone()));
    assert_eq!(walter.len(), 3);
    for (w, p) in walter.iter().zip(&petra) {
        assert!(!w.hash.is_empty());
        assert_eq!(w.hash, p.hash, "one chain, one hash per height");
    }
    // newest first: each block's prev is the hash of the row below
    assert_eq!(walter[0].prev, walter[1].hash);
    assert_eq!(walter[1].prev, walter[2].hash);
    let variant = rows(&chain_peer("walter", &v, v.blocks.clone()));
    assert_eq!(variant[0].proposal_id, walter[1].proposal_id);
    assert_ne!(
        variant[0].hash, walter[1].hash,
        "another attestation list, another block"
    );
}

/// S1: every fork decision lands in `status.chain_sync`, and so do the
/// unlinked fork candidates and the open catch-up request.
#[test]
fn fork_decisions_and_candidates_show_in_status() {
    let base = Builder::new(&["petra", "walter"], 2);
    let mut a = base.clone();
    for id in [1, 2, 3] {
        a.commit_applied(id, &["petra", "walter"]);
    }
    let mut b = base.clone();
    for id in [11, 12, 13] {
        b.commit_applied(id, &["petra", "walter"]);
    }
    let rid = &base.republic_id;
    let (win, lose) = if block_hash(rid, &a.blocks[1]) < block_hash(rid, &b.blocks[1]) {
        (a, b)
    } else {
        (b, a)
    };
    let mut loser = chain_peer("walter", &lose, lose.blocks.clone());
    loser.presence.clock_override = Some(5_000);
    loser.receive_block_from("petra", win.blocks[3].clone());
    let sync = loser.status().chain_sync;
    assert_eq!(
        (sync.fork_candidates, sync.fork_lowest, sync.fork_highest),
        (1, 3, 3)
    );
    assert_eq!(
        (sync.catchup_from, sync.catchup_since),
        (2, 5_000),
        "asks for the run below"
    );
    assert_eq!(sync.fork_decisions, 0, "nothing links yet, nothing decided");
    for blk in [&win.blocks[2], &win.blocks[1]] {
        loser.receive_block_from("petra", blk.clone());
    }
    let sync = loser.status().chain_sync;
    let fork = sync.last_fork.expect("a fork decision");
    assert_eq!(
        (fork.peer.as_str(), fork.height, fork.outcome.as_str()),
        ("petra", 1, "rebased")
    );
    assert_eq!(fork.theirs, block_hash(rid, &win.blocks[1])[..12]);
    assert_eq!(sync.head_hash, block_hash(rid, &win.blocks[3]));
    assert_eq!(sync.fork_candidates, 0);

    let mut winner = chain_peer("petra", &win, win.blocks.clone());
    for blk in [&lose.blocks[1], &lose.blocks[2], &lose.blocks[3]] {
        winner.receive_block_from("walter", blk.clone());
    }
    let fork = winner
        .status()
        .chain_sync
        .last_fork
        .expect("a fork decision");
    assert_eq!((fork.height, fork.outcome.as_str()), (1, "kept"));
}

/// Two branches forked at height 1; returns (winner's blocks, loser's).
fn forked_pair() -> (Builder, Builder) {
    let base = Builder::new(&["petra", "walter"], 2);
    let mut a = base.clone();
    for id in [1, 2, 3] {
        a.commit_applied(id, &["petra", "walter"]);
    }
    let mut b = base.clone();
    for id in [11, 12, 13] {
        b.commit_applied(id, &["petra", "walter"]);
    }
    let rid = &base.republic_id;
    if block_hash(rid, &a.blocks[1]) < block_hash(rid, &b.blocks[1]) {
        (a, b)
    } else {
        (b, a)
    }
}

/// S4 (B1): a catch-up whose request or answer was lost is asked again
/// after the retry delay, with dense samples, backing off - no restart.
#[test]
fn a_lost_catch_up_is_retried_with_backoff() {
    let (win, lose) = forked_pair();
    let mut loser = chain_peer("walter", &lose, lose.blocks.clone());
    loser.presence.clock_override = Some(1_000);
    loser.chain_heal_tick(); // arms the beacon
    loser.receive_block_from("petra", win.blocks[3].clone());
    assert_eq!(loser.chain.catchup_from, Some(2));
    let sent = loser.next_seq;
    // the first ask is lost; a repeat for the same height stays deduped...
    loser.receive_block_from("petra", win.blocks[3].clone());
    assert_eq!(loser.next_seq, sent);
    // ...until the retry delay passes
    loser.presence.clock_override = Some(1_030);
    loser.chain_heal_tick();
    assert_eq!(loser.next_seq, sent, "no retry inside the delay");
    loser.presence.clock_override = Some(1_061);
    loser.chain_heal_tick();
    assert!(loser.next_seq > sent, "the retry goes out");
    let retried = loser.next_seq;
    loser.presence.clock_override = Some(1_062 + 60);
    loser.chain_heal_tick();
    assert_eq!(loser.next_seq, retried, "the next retry backs off");
    loser.presence.clock_override = Some(1_062 + 121);
    loser.chain_heal_tick();
    assert!(loser.next_seq > retried);
}

/// S4 (B3): the fork's winner hands its branch to the loser instead of
/// waiting to be asked.
#[test]
fn the_fork_winner_serves_its_branch() {
    let (win, lose) = forked_pair();
    let mut winner = chain_peer("petra", &win, win.blocks.clone());
    winner.presence.clock_override = Some(1_000);
    let before = winner.next_seq;
    for blk in [&lose.blocks[1], &lose.blocks[2], &lose.blocks[3]] {
        winner.receive_block_from("walter", blk.clone());
    }
    assert_eq!(winner.chain.blocks, win.blocks, "the winner keeps its branch");
    assert!(winner.next_seq >= before + 3, "its three blocks from the fork went out");
}

/// S4, issue #16: a divergence that does not heal in 15 minutes goes loud
/// once - a wake and a session notice, no chat line; healing resets it.
#[test]
fn an_unhealed_divergence_goes_loud_once() {
    let (win, lose) = forked_pair();
    let mut loser = chain_peer("walter", &lose, lose.blocks.clone());
    loser.session.settings.poke_wake_command = "true".to_string();
    loser.session.settings.wake_min_interval_secs = 0;
    loser.presence.clock_override = Some(1_000);
    loser.receive_block_from("petra", win.blocks[3].clone());
    loser.chain_heal_tick();
    loser.presence.clock_override = Some(1_000 + 899);
    loser.chain_heal_tick();
    assert!(loser.wake.log.is_empty());
    loser.presence.clock_override = Some(1_000 + 900);
    loser.chain_heal_tick();
    assert_eq!(loser.wake.log, [molt_core::wake::CHAIN_STUCK_REASON]);
    assert!(loser.session.notice.starts_with("chain-heal-stuck:petra:"));
    assert!(loser.chat.is_empty(), "no chat line: {:?}", loser.chat.first().map(|m| &m.body));
    loser.wake.set_running(false);
    loser.presence.clock_override = Some(1_000 + 2_000);
    loser.chain_heal_tick();
    assert_eq!(loser.wake.log.len(), 1, "once per episode");
    // the rest of the winner's branch arrives: healed, reset
    for blk in [&win.blocks[2], &win.blocks[1]] {
        loser.receive_block_from("petra", blk.clone());
    }
    loser.chain_heal_tick();
    assert_eq!(loser.chain.heal_since, 0);
    assert!(!loser.chain.heal_escalated);
}

/// S4: the head beacon goes out every few minutes even when all is well,
/// so a quiet republic still finds a fork.
#[test]
fn the_head_beacon_goes_out_periodically() {
    let b = forked_pair().0;
    let mut walter = chain_peer("walter", &b, b.blocks.clone());
    walter.presence.clock_override = Some(1_000);
    let before = walter.next_seq;
    walter.chain_heal_tick();
    assert_eq!(walter.next_seq, before, "the first tick only arms it");
    walter.presence.clock_override = Some(1_000 + 299);
    walter.chain_heal_tick();
    assert_eq!(walter.next_seq, before);
    walter.presence.clock_override = Some(1_000 + 360);
    walter.chain_heal_tick();
    assert_eq!(walter.next_seq, before + 1, "one beacon");
}

/// S4a, review R5: a seal-first restore THIS node coordinated gets the
/// anchor bootstrap again every ten minutes while the seat stays unheard -
/// at most [`super::sync::ANCHOR_REPUSH_MAX`] times. Each push is stored
/// on the relays, so a listening rejoiner can read any of them; the count
/// bounds this node's work, not the rejoiner's wait.
#[test]
fn an_unfinished_restore_gets_its_anchor_again_a_bounded_number_of_times() {
    let mut b = Builder::new(&["petra", "walter", "dora"], 2);
    let anchor = "ab".repeat(32);
    b.commit_restored("dora", &anchor, &["petra", "walter"]);
    let mut walter = chain_peer("walter", &b, b.blocks.clone());
    let height = walter.chain.blocks.last().expect("block").height;
    walter.chain.block_ts.insert(height, 500);
    walter.recovery.seal_first_seats.insert(("dora".to_string(), anchor.clone()));
    walter.presence.clock_override = Some(1_000);
    let before = walter.next_seq;
    walter.chain_heal_tick();
    let pushed = walter.next_seq;
    assert!(pushed > before, "the anchor went out");
    walter.presence.clock_override = Some(1_000 + 120);
    walter.chain_heal_tick();
    assert_eq!(walter.next_seq, pushed, "not again inside ten minutes");
    for i in 1..300u64 {
        walter.presence.clock_override = Some(1_000 + i * 600);
        walter.chain_heal_tick();
    }
    // every push counts; a spent count pushes no more
    let max = super::sync::ANCHOR_REPUSH_MAX;
    assert_eq!(walter.recovery.repushes.get(&("dora".to_string(), anchor)).map(|e| e.0), Some(max));
}

/// Review R5: a node that did not coordinate the restore pushes only one
/// sealed after it opened - an older one it cannot know anybody waits for.
#[test]
fn a_bystander_pushes_only_a_restore_sealed_after_its_open() {
    let mut b = Builder::new(&["petra", "walter", "dora"], 2);
    b.commit_restored("dora", &"ab".repeat(32), &["petra", "walter"]);
    let mut walter = chain_peer("walter", &b, b.blocks.clone());
    let height = walter.chain.blocks.last().expect("block").height;
    walter.recovery.opened_at = 900;
    walter.chain.block_ts.insert(height, 500);
    walter.presence.clock_override = Some(2_000);
    let before = walter.next_seq;
    walter.chain_heal_tick();
    assert_eq!(walter.next_seq, before, "sealed before this open: no push");
    walter.chain.block_ts.insert(height, 950);
    walter.presence.clock_override = Some(2_000 + 600);
    walter.chain_heal_tick();
    assert!(walter.next_seq > before, "sealed after this open: pushed");
}

/// Review R5: a new attempt for the seat supersedes the unfinished
/// restore - its rejoiner is gone, nothing is pushed for it.
#[test]
fn a_superseded_restore_gets_no_re_push() {
    let mut b = Builder::new(&["petra", "walter", "dora"], 2);
    let anchor = "ab".repeat(32);
    b.commit_restored("dora", &anchor, &["petra", "walter"]);
    let mut walter = chain_peer("walter", &b, b.blocks.clone());
    let height = walter.chain.blocks.last().expect("block").height;
    walter.chain.block_ts.insert(height, 500);
    walter.recovery.seal_first_seats.insert(("dora".to_string(), anchor));
    walter.recovery.pending.insert(
        "dora".to_string(),
        crate::chain::PendingRecovery {
            key_package: "beef".to_string(),
            reply: String::new(),
            card: ChainChange::Membership {
                op: molt_core::MembershipOp::Restored,
                member: "dora".to_string(),
                identity_pk: b.pk("dora"),
                nostr_pk: Some("cd".repeat(32)),
                relays: Vec::new(),
                consent: None,
            },
            ticket: String::new(),
            sealed: None,
            held_since: None,
            started: 0,
        },
    );
    walter.presence.clock_override = Some(1_000);
    let before = walter.next_seq;
    walter.chain_heal_tick();
    assert_eq!(walter.next_seq, before, "a new run for the seat is under way");
}

/// Review R5: the push count rides the engine snapshot, so a restart does
/// not start the count over.
#[test]
fn the_re_push_count_survives_a_restart() {
    let b = Builder::new(&["petra", "walter"], 2);
    let (mut walter, _tmp, dir) = crate::tests::stored_chain_signer(&b, "walter", &["petra", "walter"]);
    let seat = ("petra".to_string(), "ab".repeat(32));
    walter.recovery.seal_first_seats.insert(seat.clone());
    walter.recovery.repushes.insert(seat.clone(), (5, 0));
    walter.snapshot_to_disk();
    let back = crate::tests::reopen_chain_signer(walter, &dir, &b, "walter", true);
    assert_eq!(back.recovery.repushes.get(&seat).map(|e| e.0), Some(5));
    assert!(back.recovery.seal_first_seats.contains(&seat));
}

/// B4: an anchor-first rejoiner verified the anchor before the seal, so
/// nothing re-pushes it over the group.
#[test]
fn an_anchor_first_restore_gets_no_re_push() {
    let mut b = Builder::new(&["petra", "walter", "dora"], 2);
    b.commit_restored("dora", &"ab".repeat(32), &["petra", "walter"]);
    let mut walter = chain_peer("walter", &b, b.blocks.clone());
    let height = walter.chain.blocks.last().expect("block").height;
    walter.chain.block_ts.insert(height, 500);
    walter.recovery.anchor_first_seats.insert(("dora".to_string(), "ab".repeat(32)));
    walter.presence.clock_override = Some(1_000);
    let before = walter.next_seq;
    walter.chain_heal_tick();
    assert_eq!(walter.next_seq, before, "no anchor over the group");
}

/// Review A/H1: once the loser re-based, its next request names our head;
/// the winner leaves the diverged state instead of alarming later.
#[test]
fn the_winner_drops_the_divergence_once_the_loser_asks_from_its_head() {
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("runtime");
    let _guard = rt.enter();
    let (win, lose) = forked_pair();
    let mut winner = chain_peer("petra", &win, win.blocks.clone());
    winner.presence.clock_override = Some(1_000);
    for blk in [&lose.blocks[1], &lose.blocks[2], &lose.blocks[3]] {
        winner.receive_block_from("walter", blk.clone());
    }
    assert!(winner.chain.diverged.contains_key("walter"));
    let known = winner.known_heads();
    wire(&mut winner, "walter", 1, WorkspaceEvent::chain_request(4, known));
    assert!(winner.chain.diverged.is_empty(), "the loser stands on our head");
}

/// R2/R3 (`recovery_feedback_plan.md`): the session carries how far this
/// node trails, and a seat that trails by more than three blocks reads
/// `behind`; level seats read nothing.
#[test]
fn the_session_carries_catch_up_and_seat_sync() {
    let mut b = Builder::new(&["petra", "walter", "dora"], 2);
    for id in 1..=6 {
        b.commit_applied(id, &["petra", "walter"]);
    }
    let mut walter = chain_peer("walter", &b, b.blocks.clone());
    walter.presence.clock_override = Some(1_000);
    walter.note_peer_height("petra", 40);
    walter.note_peer_height("dora", 2);
    walter.chain_heal_tick();
    assert_eq!((walter.session.catchup.head, walter.session.catchup.target), (6, 40));
    assert_eq!(walter.seat_sync_label("dora", 6), "behind:2:6");
    assert_eq!(walter.seat_sync_label("petra", 6), "");
    assert_eq!(walter.seat_sync_label("walter", 6), "", "never for the own seat");
}

/// A6 claims: a seat at head 1 of a three-seat republic, holding its key.
fn a6_seat(b: &Builder) -> crate::State {
    let mut walter = chain_peer("walter", b, b.blocks.clone());
    walter.identity_sk = Some(b.key("walter").clone());
    walter
}

/// A fresh proposal from petra, approved by `walter`.
fn a6_vote(walter: &mut crate::State, id: u64) -> Result<molt_core::Reply, molt_core::MoltError> {
    walter.receive_proposed(id, Surface::Memory, json!({ "op": "add_note", "id": id }), "petra");
    walter.cmd_approve(molt_core::ProposalId(id), None)
}

/// A catch-up request (or beacon) naming `height` as the sender's head.
fn head_report(height: u64) -> WorkspaceEvent {
    let known = vec![molt_core::HeightHash { height, hash: "ee".repeat(32) }];
    WorkspaceEvent::chain_request(height + 1, known)
}

/// A6 + F-H3: a peer on another branch claims heights this node will never
/// reach - its claim does not refuse a vote here.
#[test]
fn a_diverged_peers_higher_claim_does_not_refuse_a_vote() {
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("runtime");
    let _guard = rt.enter();
    let mut b = Builder::new(&["petra", "walter", "dora"], 2);
    b.commit_applied(1, &["petra", "dora"]);
    let mut walter = a6_seat(&b);
    walter.chain.diverged.insert(
        "dora".to_string(),
        molt_core::ChainDivergence { peer: "dora".to_string(), since_height: 1, seen_ts: 0 },
    );
    wire(&mut walter, "dora", 10, head_report(9));
    assert_eq!(walter.chain_lag().peers_ahead, 0);
    assert!(a6_vote(&mut walter, 7).is_ok(), "a diverged claim refuses nothing");
}

/// A6: a peer that reported head+2 and then, after losing a tie-break,
/// its real head level with ours no longer refuses a vote - the claim is
/// its LATEST head, not its historical maximum.
#[test]
fn a_peer_that_reports_a_lower_head_no_longer_refuses_a_vote() {
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("runtime");
    let _guard = rt.enter();
    let mut b = Builder::new(&["petra", "walter", "dora"], 2);
    b.commit_applied(1, &["petra", "dora"]);
    let mut walter = a6_seat(&b);
    wire(&mut walter, "petra", 10, head_report(3));
    assert!(a6_vote(&mut walter, 7).is_err(), "two blocks behind: refused");
    let level = walter.known_heads();
    wire(&mut walter, "petra", 11, WorkspaceEvent::chain_request(2, level));
    assert_eq!(walter.chain_lag().peers_ahead, 0, "{:?}", walter.chain.peer_heights);
    assert!(a6_vote(&mut walter, 8).is_ok(), "level again: the vote counts");
}

/// A6: a frame older than the peer's newest head report - a delayed block
/// or an old beacon - cannot re-pin the seat.
#[test]
fn a_delayed_old_frame_does_not_re_pin_a_lowered_claim() {
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("runtime");
    let _guard = rt.enter();
    let mut b = Builder::new(&["petra", "walter", "dora"], 2);
    b.commit_applied(1, &["petra", "dora"]);
    let mut walter = a6_seat(&b);
    let level = walter.known_heads();
    wire(&mut walter, "petra", 20, WorkspaceEvent::chain_request(2, level));
    b.commit_applied(2, &["petra", "dora"]);
    b.commit_applied(3, &["petra", "dora"]);
    let old = b.blocks.last().expect("a block").clone();
    wire(&mut walter, "petra", 12, WorkspaceEvent::Committed(old));
    wire(&mut walter, "petra", 13, head_report(3));
    assert_eq!(walter.chain_lag().peers_ahead, 0, "{:?}", walter.chain.peer_heights);
    a6_vote(&mut walter, 7).expect_err("the signed block still proves a gap");
    assert_eq!(walter.chain.peer_heights.get("petra"), Some(&1));
}

/// A6 KEEPS ITS PURPOSE: a seat really behind a peer on its own lineage is
/// refused, the refusal and `chain_sync` name the peer, and once the
/// blocks arrive the vote counts.
#[test]
fn a_seat_really_behind_is_refused_until_it_caught_up() {
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("runtime");
    let _guard = rt.enter();
    let mut b = Builder::new(&["petra", "walter", "dora"], 2);
    b.commit_applied(1, &["petra", "dora"]);
    let mut walter = a6_seat(&b);
    b.commit_applied(2, &["petra", "dora"]);
    b.commit_applied(3, &["petra", "dora"]);
    let petra = chain_peer("petra", &b, b.blocks.clone());
    wire(&mut walter, "petra", 10, WorkspaceEvent::chain_request(4, petra.known_heads()));
    let err = a6_vote(&mut walter, 7).expect_err("behind: refused");
    assert_eq!(err.to_string(), "waiting for blocks from petra");
    let sync = walter.chain_sync();
    assert_eq!((sync.ahead_peer.as_str(), sync.ahead_height), ("petra", 3));
    for (seq, block) in (11..).zip(&b.blocks[2..]) {
        wire(&mut walter, "petra", seq, WorkspaceEvent::Committed(block.clone()));
    }
    assert_eq!(walter.chain.head.as_ref().expect("a head").height, 3);
    assert!(walter.cmd_approve(molt_core::ProposalId(7), None).is_ok(), "caught up: the vote counts");
    assert_eq!(walter.chain_sync().ahead_peer, "");
}

/// A6: a re-keyed seat is a new incarnation whose log seq restarts - the
/// old incarnation's claim and its seq mark must not outlive it.
#[test]
fn a_new_incarnation_starts_with_no_claim() {
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("runtime");
    let _guard = rt.enter();
    let mut b = Builder::new(&["petra", "walter", "dora"], 2);
    b.commit_applied(1, &["petra", "dora"]);
    let mut walter = a6_seat(&b);
    wire(&mut walter, "dora", 500, head_report(6));
    walter.reset_peer_accept_window(&"dora".to_string());
    let level = walter.known_heads();
    wire(&mut walter, "dora", 1, WorkspaceEvent::chain_request(2, level));
    assert!(a6_vote(&mut walter, 7).is_ok(), "the new incarnation is level");
}

/// A full-roster peer holding exactly `chain` (usually only the genesis):
/// [`super::test_support::chain_peer_3`] pins the full chain.
fn peer3(member: &str, b: &Builder, chain: Vec<ChainBlock>) -> crate::State {
    let mut peer = crate::tests::plain_state();
    peer.replica = Some(crate::ReplicaState {
        name: "Chess Club".to_string(),
        member: member.to_string(),
        roster: vec!["petra".to_string(), "walter".to_string(), "dora".to_string()],
        rule_m: 2,
        identities: Vec::new(),
        agenda: "play chess".to_string(),
        features: None,
        republic_id: b.republic_id.clone(),
        founded_ts: 0,
    });
    peer.adopt_chain(chain);
    peer
}

/// The tombstones this seat has re-served, as the test outbox counts them.
fn tombstones_served(st: &crate::State) -> usize {
    st.chain
        .lock
        .outbox
        .iter()
        .filter(|e| matches!(&e.body, WorkspaceEvent::Withdrawn { by, .. } if by == st.member().as_str()))
        .count()
}

/// Gap 26: a withdrawn card is re-served to one peer at most once per
/// incarnation. A peer that holds the tombstone is not sent it again; a
/// different peer still is; the peer's NEW incarnation (its seq space
/// reset) asks again and gets it - a rejoiner must not miss the verdict.
#[test]
fn a_tombstone_is_served_to_one_peer_once_per_incarnation() {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");
    let _guard = rt.enter();
    let mut b = Builder::new(&["petra", "walter", "dora"], 2);
    b.commit_applied(1, &["petra", "dora"]);
    let mut walter = chain_peer_3("walter", &b);
    walter.identity_sk = Some(b.key("walter").clone());
    walter.presence.clock_override = Some(1_000);
    let own = propose(&mut walter, Surface::Memory, json!({ "op": "add_note", "id": 41 }));
    walter
        .cmd_withdraw(molt_core::ProposalId(own), None)
        .expect("the proposer pulls its own card back");
    assert_eq!(tombstones_served(&walter), 1, "the withdraw itself crossed");
    walter.chain.lock.outbox.clear();

    let behind = peer3("dora", &b, b.blocks[..1].to_vec());
    let dora_known = behind.known_heads();
    let request = |known: Vec<molt_core::HeightHash>| WorkspaceEvent::chain_request(1, known);
    wire(&mut walter, "dora", 10, request(dora_known.clone()));
    assert_eq!(tombstones_served(&walter), 1, "the first serve carries the tombstone");
    walter.chain.lock.outbox.clear();
    walter.presence.clock_override = Some(1_000 + crate::net::CHAIN_SERVE_DEBOUNCE_SECS + 1);
    wire(&mut walter, "dora", 11, request(dora_known.clone()));
    assert_eq!(
        tombstones_served(&walter),
        0,
        "a peer that holds the tombstone is not sent it again this incarnation"
    );

    // a different peer is served
    wire(
        &mut walter,
        "petra",
        10,
        request(peer3("petra", &b, b.blocks[..1].to_vec()).known_heads()),
    );
    assert_eq!(tombstones_served(&walter), 1, "a fresh peer gets the verdict");

    // dora's new incarnation asks again - and gets it
    walter.chain.lock.outbox.clear();
    walter.reset_peer_accept_window(&"dora".to_string());
    wire(&mut walter, "dora", 1, request(dora_known));
    assert_eq!(tombstones_served(&walter), 1, "the peer's new incarnation is served again");
}

/// Three seats of one head height for one simulated hour: two on the
/// winning branch (their beacons go out every 300 s), one healing on the
/// forked branch (its retry every 60 s). Past each peer's first request
/// none of that may record an open governance serve envelope. Before the
/// fix every retry re-broadcast the cards and tombstones to the whole
/// group - the field's 92,538 ignored withdraw frames in two days.
#[test]
fn an_hour_between_level_heads_records_no_governance_serve() {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");
    let _guard = rt.enter();
    let base = Builder::new(&["petra", "walter", "dora"], 2);
    let mut a = base.clone();
    for id in [1, 2, 3] {
        a.commit_applied(id, &["petra", "walter"]);
    }
    let mut c = base.clone();
    for id in [11, 12, 13] {
        c.commit_applied(id, &["petra", "walter"]);
    }
    let rid = &base.republic_id;
    let (win, lose) = if block_hash(rid, &a.blocks[1]) < block_hash(rid, &c.blocks[1]) {
        (a, c)
    } else {
        (c, a)
    };
    let mut walter = chain_peer_3("walter", &win);
    walter.identity_sk = Some(win.key("walter").clone());
    walter.presence.clock_override = Some(1_000);
    // the flood's mass: an open card and a withdrawn one, both this seat's
    let own = propose(&mut walter, Surface::Memory, json!({ "op": "add_note", "id": 41 }));
    walter
        .cmd_withdraw(molt_core::ProposalId(own), None)
        .expect("the proposer pulls its own card back");
    walter.chain.lock.outbox.clear();

    let healing = chain_peer_3("petra", &lose);
    let forked_known = healing.dense_known_heads();
    let dora = chain_peer_3("dora", &win);
    let dora_known = dora.known_heads();

    let mut first = 0;
    for minute in 0..60i64 {
        if minute == 1 {
            first = governance_serves(&walter);
        }
        let now = 1_000 + 60 * minute;
        walter.presence.clock_override = Some(u64::try_from(now).expect("small"));
        // the healing seat's retry (its fork candidates keep it retrying):
        // a dense request down to the shared genesis, from the fork point
        wire(
            &mut walter,
            "petra",
            u64::try_from(100 + minute).expect("small"),
            WorkspaceEvent::chain_request(1, forked_known.clone()),
        );
        // the level seats' beacons, one every five minutes
        if minute % 5 == 0 {
            wire(
                &mut walter,
                "dora",
                u64::try_from(500 + minute).expect("small"),
                WorkspaceEvent::chain_request(4, dora_known.clone()),
            );
        }
    }
    let committed = walter
        .chain
        .lock
        .outbox
        .iter()
        .filter(|e| matches!(e.body, WorkspaceEvent::Committed(_)))
        .count();
    assert_eq!(
        governance_serves(&walter),
        first,
        "an hour of level heads serves no open governance past the first requests - {} envelopes, {} committed serves, request_seq={:?}",
        governance_serves(&walter),
        committed,
        walter.chain.request_seq
    );
}

/// Give `st` an active session entry with a pill per roster seat, so a
/// sighting (`cmd_net_peer_seen`) has a stamp to move.
fn with_pills(st: &mut crate::State) {
    let roster = st.roster();
    let now = st.presence_now();
    let id = "w-serve".to_string();
    st.session.active_workspace = id.clone();
    st.session.workspaces.push(molt_core::WorkspaceInfo {
        id,
        name: "Serve".to_string(),
        detail: "2-of-3".to_string(),
        synced: true,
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
        net: "none".to_string(),
        encrypted: false,
        restored: false,
        members: molt_core::roster_members(&roster, now, |_| molt_core::MemberInfo::NEVER),
        agenda: String::new(),
    });
}

/// Walter at head 2 of a 2-of-3 chain, holding petra's open card.
fn serving_walter() -> (Builder, crate::State) {
    let mut b = Builder::new(&["petra", "walter", "dora"], 2);
    b.commit_applied(1, &["petra", "dora"]);
    b.commit_applied(2, &["petra", "dora"]);
    let mut walter = chain_peer_3("walter", &b);
    walter.identity_sk = Some(b.key("walter").clone());
    walter.presence.clock_override = Some(1_000);
    with_pills(&mut walter);
    wire(
        &mut walter,
        "petra",
        1,
        WorkspaceEvent::Proposed {
            id: molt_core::ProposalId(8),
            surface: Surface::Organization,
            payload: json!({ "op": "set_name", "value": "One" }),
        },
    );
    walter.chain.lock.outbox.clear();
    (b, walter)
}

/// Review M1 of gap 26: a peer that STAYS behind (a lower fork, blocks it
/// cannot adopt) keeps asking with the same claim; the open governance goes
/// out once per claim, not once per retry. A moved claim is served again.
#[test]
fn a_peer_that_stays_behind_is_served_governance_once_per_claim() {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");
    let _guard = rt.enter();
    let (b, mut walter) = serving_walter();
    let stuck = peer3("dora", &b, b.blocks[..1].to_vec()).known_heads();
    for minute in 0..60u64 {
        walter.presence.clock_override = Some(1_000 + 60 * minute);
        wire(
            &mut walter,
            "dora",
            10 + minute,
            WorkspaceEvent::chain_request(1, stuck.clone()),
        );
    }
    assert_eq!(governance_serves(&walter), 1, "an hour of one claim: one governance serve");
    let moved = peer3("dora", &b, b.blocks[..2].to_vec()).known_heads();
    walter.presence.clock_override = Some(1_000 + 3_700);
    wire(&mut walter, "dora", 100, WorkspaceEvent::chain_request(2, moved));
    assert_eq!(governance_serves(&walter), 2, "a moved claim is served again");
}

/// Review M2 of gap 26: a LEVEL seat back from an absence - its relay
/// backlog gone, no sender owing it a resend - gets the open cards from
/// the first catch-up request it sends after its presence lapsed.
#[test]
fn a_level_returner_gets_its_open_cards_from_its_first_request() {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");
    let _guard = rt.enter();
    let (b, mut walter) = serving_walter();
    let head = b.blocks.last().expect("head").height;
    // dora was served once while behind: a serve record stands for it
    let behind = peer3("dora", &b, b.blocks[..1].to_vec()).known_heads();
    walter.cmd_net_peer_seen("dora".to_string(), None).expect("heard");
    wire(&mut walter, "dora", 10, WorkspaceEvent::chain_request(1, behind));
    assert_eq!(governance_serves(&walter), 1, "the behind request was served");
    walter.chain.lock.outbox.clear();

    // dora goes silent past the offline mark and comes back level
    let back = 1_000 + molt_core::MemberInfo::STALE_SECS + 600;
    walter.presence.clock_override = Some(back);
    walter.cmd_net_peer_seen("dora".to_string(), None).expect("heard again");
    let level = chain_peer_3("dora", &b).known_heads();
    wire(&mut walter, "dora", 11, WorkspaceEvent::chain_request(head + 1, level));
    assert_eq!(governance_serves(&walter), 1, "the returner's first request carries the open card");
}

/// Review M2 of gap 26: a level peer that stays heard is served at most
/// once in an hour of beacons (the first, from this seat's own start).
#[test]
fn a_level_peer_that_stays_heard_is_served_at_most_once() {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");
    let _guard = rt.enter();
    let (b, mut walter) = serving_walter();
    let head = b.blocks.last().expect("head").height;
    let level = chain_peer_3("dora", &b).known_heads();
    for k in 0..13u64 {
        walter.presence.clock_override = Some(1_000 + 300 * k);
        walter.cmd_net_peer_seen("dora".to_string(), None).expect("heard");
        wire(
            &mut walter,
            "dora",
            10 + k,
            WorkspaceEvent::chain_request(head + 1, level.clone()),
        );
    }
    assert_eq!(governance_serves(&walter), 1, "the first sighting is served once, the later beacons not");
}

/// Gap 28: a catch-up for a height nobody holds is retired once every
/// heard peer has reported its head below it since the ask; the status
/// names the height. No answer crosses the wire for `beyond_head`, so the
/// peers' own head reports are the evidence.
#[test]
fn a_catch_up_nobody_holds_is_retired_by_the_peers_head_reports() {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");
    let _guard = rt.enter();
    let (b, mut walter) = serving_walter();
    let head = b.blocks.last().expect("head").height;
    for p in ["petra", "dora"] {
        walter.cmd_net_peer_seen(p.to_string(), None).expect("heard");
    }
    walter.request_catchup(head + 1);
    let level = chain_peer_3("dora", &b).known_heads();
    walter.presence.clock_override = Some(1_100);
    walter.cmd_net_peer_seen("petra".to_string(), None).expect("heard");
    wire(&mut walter, "petra", 20, WorkspaceEvent::chain_request(head + 1, level.clone()));
    walter.chain_heal_tick();
    assert_eq!(walter.chain.catchup_from, Some(head + 1), "dora has not reported since the ask");

    walter.presence.clock_override = Some(1_200);
    walter.cmd_net_peer_seen("dora".to_string(), None).expect("heard");
    wire(&mut walter, "dora", 20, WorkspaceEvent::chain_request(head + 1, level));
    walter.chain_heal_tick();
    assert_eq!(walter.chain.catchup_from, None, "every heard peer reported a head below the ask");
    assert_eq!(walter.chain_sync().catchup_unheld, head + 1, "the status says nobody holds it");
}

/// Gap 28: a peer that reports holding the asked height keeps the
/// catch-up open.
#[test]
fn a_catch_up_a_peer_holds_stays_open() {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");
    let _guard = rt.enter();
    let (b, mut walter) = serving_walter();
    let head = b.blocks.last().expect("head").height;
    let mut ahead = b.clone();
    ahead.commit_applied(3, &["petra", "dora"]);
    for p in ["petra", "dora"] {
        walter.cmd_net_peer_seen(p.to_string(), None).expect("heard");
    }
    walter.request_catchup(head + 1);
    walter.presence.clock_override = Some(1_100);
    let level = chain_peer_3("dora", &b).known_heads();
    wire(&mut walter, "dora", 20, WorkspaceEvent::chain_request(head + 1, level));
    let holds = chain_peer_3("petra", &ahead).known_heads();
    wire(&mut walter, "petra", 20, WorkspaceEvent::chain_request(head + 2, holds));
    walter.chain_heal_tick();
    assert_eq!(walter.chain.catchup_from, Some(head + 1), "petra holds it");
    assert_eq!(walter.chain_sync().catchup_unheld, 0);
}

/// Review 2 M1 of gap 26: a first request from a peer AHEAD of this seat
/// gets no governance serve - this seat's open cards may be decided on the
/// chain it has not caught up to.
#[test]
fn a_first_request_from_a_peer_ahead_records_no_governance_serve() {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");
    let _guard = rt.enter();
    let (b, mut walter) = serving_walter();
    let head = b.blocks.last().expect("head").height;
    let mut ahead = b.clone();
    ahead.commit_applied(3, &["petra", "dora"]);
    walter.cmd_net_peer_seen("petra".to_string(), None).expect("heard");
    let known = chain_peer_3("petra", &ahead).known_heads();
    wire(&mut walter, "petra", 20, WorkspaceEvent::chain_request(head + 2, known));
    assert_eq!(governance_serves(&walter), 0, "a peer ahead is not served stale governance");
}

/// Review 2 M2 of gap 26: the serve is a group broadcast. Two peers heard
/// before it went out are both reached by it - one broadcast, not two; a
/// peer first heard after it is served on its own.
#[test]
fn peers_returning_within_the_debounce_cause_one_broadcast() {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");
    let _guard = rt.enter();
    let (b, mut walter) = serving_walter();
    let head = b.blocks.last().expect("head").height;
    let level = chain_peer_3("dora", &b).known_heads();
    let beacon = |known: Vec<molt_core::HeightHash>| WorkspaceEvent::chain_request(head + 1, known);
    for p in ["petra", "dora"] {
        walter.cmd_net_peer_seen(p.to_string(), None).expect("heard");
    }
    walter.presence.clock_override = Some(1_001);
    wire(&mut walter, "petra", 20, beacon(level.clone()));
    walter.presence.clock_override = Some(1_005);
    wire(&mut walter, "dora", 20, beacon(level.clone()));
    assert_eq!(governance_serves(&walter), 1, "both were listening: one broadcast");

    // a fresh seat state: dora is first heard AFTER petra's broadcast
    let (_, mut walter) = serving_walter();
    walter.cmd_net_peer_seen("petra".to_string(), None).expect("heard");
    walter.presence.clock_override = Some(1_001);
    wire(&mut walter, "petra", 20, beacon(level.clone()));
    walter.presence.clock_override = Some(1_005);
    walter.cmd_net_peer_seen("dora".to_string(), None).expect("heard");
    wire(&mut walter, "dora", 20, beacon(level));
    assert_eq!(governance_serves(&walter), 2, "a peer heard only after the broadcast is served");
}

/// Review 2 L1 of gap 28: a peer still claiming a height at or above the
/// ask keeps the catch-up open, even when it has not been heard lately.
#[test]
fn a_catch_up_stays_open_while_a_quiet_peer_claims_the_height() {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");
    let _guard = rt.enter();
    let (b, mut walter) = serving_walter();
    let head = b.blocks.last().expect("head").height;
    walter.note_peer_height("petra", head + 1);
    walter.cmd_net_peer_seen("dora".to_string(), None).expect("heard");
    walter.request_catchup(head + 1);
    walter.presence.clock_override = Some(1_100);
    walter.cmd_net_peer_seen("dora".to_string(), None).expect("heard");
    let level = chain_peer_3("dora", &b).known_heads();
    wire(&mut walter, "dora", 20, WorkspaceEvent::chain_request(head + 1, level));
    walter.chain_heal_tick();
    assert_eq!(walter.chain.catchup_from, Some(head + 1), "petra still claims it");
}

/// Review 2 L2 of gap 28: a replayed old frame (below the sender's newest
/// seen seq) is no fresh head report.
#[test]
fn a_replayed_vote_refusal_is_no_fresh_head_report() {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");
    let _guard = rt.enter();
    let (b, mut walter) = serving_walter();
    let head = b.blocks.last().expect("head").height;
    walter.delivery.chain_high.insert("petra".to_string(), 50);
    wire(
        &mut walter,
        "petra",
        10,
        WorkspaceEvent::VoteRefused {
            id: molt_core::ProposalId(8),
            voter: "walter".to_string(),
            height: head - 1,
            head: head - 1,
            reason: String::new(),
        },
    );
    assert!(!walter.chain.peer_head_at.contains_key("petra"), "an old frame stamps no report");
}

/// Review 2 L3 of gap 28: the heal retry opens a catch-up, and with it the
/// "nobody holds" mark of an older one is gone.
#[test]
fn a_heal_retry_clears_the_unheld_mark() {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");
    let _guard = rt.enter();
    let (b, mut walter) = serving_walter();
    let mut other = Builder::new(&["petra", "walter", "dora"], 2);
    other.commit_applied(9, &["petra", "dora"]);
    walter.chain.fork_candidates.insert(1, other.blocks[1].clone());
    walter.chain.catchup_unheld = 9;
    walter.chain_heal_tick();
    walter.presence.clock_override = Some(1_000 + 61);
    walter.chain_heal_tick();
    assert!(walter.chain.catchup_from.is_some_and(|f| f <= b.blocks.last().expect("head").height), "the retry opened a catch-up");
    assert_eq!(walter.chain.catchup_unheld, 0, "the old mark is gone");
}

/// Review 2 L4 of gap 28: a report that predates the ask does not count,
/// though it came in the same second; arrival order tells, not the clock.
#[test]
fn a_same_second_head_report_does_not_retire_the_catch_up() {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");
    let _guard = rt.enter();
    let (b, mut walter) = serving_walter();
    let head = b.blocks.last().expect("head").height;
    for p in ["petra", "dora"] {
        walter.cmd_net_peer_seen(p.to_string(), None).expect("heard");
    }
    let level = chain_peer_3("dora", &b).known_heads();
    wire(&mut walter, "petra", 20, WorkspaceEvent::chain_request(head + 1, level.clone()));
    wire(&mut walter, "dora", 20, WorkspaceEvent::chain_request(head + 1, level.clone()));
    walter.request_catchup(head + 1);
    walter.chain_heal_tick();
    assert_eq!(walter.chain.catchup_from, Some(head + 1), "reports before the ask do not count");
    wire(&mut walter, "petra", 21, WorkspaceEvent::chain_request(head + 1, level.clone()));
    wire(&mut walter, "dora", 21, WorkspaceEvent::chain_request(head + 1, level));
    walter.chain_heal_tick();
    assert_eq!(walter.chain.catchup_from, None, "reports after it do, in the same second");
}
