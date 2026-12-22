// SPDX-License-Identifier: GPL-3.0-or-later

//! A block marks a fork, is kept as a candidate or holds a cut back only
//! with m valid signatures (`docs_archive/chain/persistent_chain.md` §7.2).

use super::test_support::*;
use molt_core::chain::BLOCK_V2_FEATURE;
use molt_core::{ChainChange, Surface, WorkspaceEvent};
use serde_json::json;

const SEATS: [&str; 3] = ["a", "b", "c"];

fn note(id: u64) -> ChainChange {
    ChainChange::Applied { proposal_id: id, surface: Surface::Memory, payload: json!({ "op": "add_note", "id": id }) }
}

fn grown(features: &[&str]) -> Builder {
    let mut b = Builder::new_with_features(&SEATS, 2, features, false);
    for id in 1..=3 {
        b.commit_applied(id, &["a", "b"]);
    }
    b
}

fn quiet(st: &crate::State) -> bool {
    let c = &st.chain;
    !st.fork_open() && c.diverged.is_empty() && c.pending_blocks.is_empty() && c.catchup_from.is_none()
        && !c.peer_heights.contains_key("c") && !st.chain_unsettled()
}

/// Below the tip, at it, at head+1 on a foreign `prev`, and past a gap: a
/// block without m valid signatures opens no fork and holds nothing back.
#[test]
fn a_block_below_the_threshold_marks_nothing() {
    for features in [&[][..], &[BLOCK_V2_FEATURE][..]] {
        let b = grown(features);
        for height in [1, 2, 3, 4, 5, 40] {
            for signers in [&[][..], &["c"][..]] {
                let mut bs = genesis_seat("b", &b, b.blocks.clone());
                let mut block = b.seal_on(height, &"ab".repeat(32), note(999), signers);
                block.sigs.push(molt_core::RosterAttestation { member: "a".into(), sig: "00".repeat(64) });
                wire(&mut bs, "c", 10, WorkspaceEvent::Committed(block));
                assert!(quiet(&bs), "height {height}, signers {signers:?}");
                assert_eq!(bs.chain.head.as_ref().expect("head").height, 3);
                assert!(!bs.effects_fork_open(&[]), "effects do not wait");
                if height <= 4 {
                    continue;
                }
                assert_eq!(bs.chain_sync().refused.last().map(|r| r.rule.clone()).as_deref(), Some("threshold"));
            }
        }
    }
}

/// With m signatures the same block is evidence, wherever it lands.
#[test]
fn a_block_with_the_threshold_still_marks_a_fork() {
    for features in [&[][..], &[BLOCK_V2_FEATURE][..]] {
        let b = grown(features);
        for height in [2, 4] {
            let mut bs = genesis_seat("b", &b, b.blocks.clone());
            wire(&mut bs, "c", 10, WorkspaceEvent::Committed(b.seal_on(height, &"ab".repeat(32), note(999), &["a", "c"])));
            assert!(bs.chain_unsettled() && bs.chain.diverged.contains_key("c"), "height {height}");
        }
    }
}

/// The other branch may have switched the signed layout on by itself: its
/// blocks are judged under either.
#[test]
fn a_branch_that_enabled_block_v2_is_still_evidence() {
    let base = grown(&[]);
    let mut theirs = base.clone();
    let enable = json!({ "op": "set_features", "value": format!("{BLOCK_V2_FEATURE} memory") });
    theirs.commit(ChainChange::Applied { proposal_id: 50, surface: Surface::Organization, payload: enable }, &["a", "c"]);
    let bound = theirs.commit(note(51), &["a", "c"]);
    let mut ours = base.clone();
    ours.commit_applied(60, &["a", "b"]);
    let mut bs = genesis_seat("b", &ours, ours.blocks.clone());
    wire(&mut bs, "c", 10, WorkspaceEvent::Committed(bound));
    assert!(bs.chain.diverged.contains_key("c") && bs.fork_open());
}

/// Catch-up in any order still converges.
#[test]
fn a_suffix_out_of_order_still_applies() {
    let b = grown(&[BLOCK_V2_FEATURE]);
    let mut bs = genesis_seat("b", &b, b.blocks[..1].to_vec());
    for (seq, h) in [(10, 3), (11, 2), (12, 1)] {
        wire(&mut bs, "c", seq, WorkspaceEvent::Committed(b.blocks[h].clone()));
    }
    assert_eq!(bs.chain.blocks, b.blocks);
    assert!(!bs.chain_unsettled() && bs.chain.pending_blocks.is_empty());
}

/// A seat without a head cannot judge a block; it does so once it has one.
#[test]
fn a_headless_buffer_is_judged_at_the_genesis() {
    let b = grown(&[]);
    let mut bs = genesis_seat("b", &b, b.blocks[..1].to_vec());
    bs.chain.blocks.clear();
    bs.chain.head = None;
    bs.chain.walk = None;
    bs.receive_block_from("c", b.seal_on(9, &"ab".repeat(32), note(999), &["c"]));
    bs.receive_block_from("c", b.blocks[3].clone());
    assert_eq!(bs.chain.pending_blocks.len(), 2, "buffered unjudged");
    bs.receive_block_from("c", b.blocks[0].clone());
    assert_eq!(bs.chain.pending_blocks.keys().copied().collect::<Vec<_>>(), [3], "only the signed one stays");
    bs.receive_block_from("c", b.blocks[1].clone());
    bs.receive_block_from("c", b.blocks[2].clone());
    assert_eq!(bs.chain.blocks, b.blocks);
}

/// An unsigned block at a signed candidate's height does not close the fork.
#[test]
fn an_unsigned_block_hides_no_open_fork() {
    let b = grown(&[]);
    let mut bs = genesis_seat("b", &b, b.blocks.clone());
    wire(&mut bs, "c", 10, WorkspaceEvent::Committed(b.seal_on(4, &"ab".repeat(32), note(999), &["a", "c"])));
    assert!(bs.fork_open());
    wire(&mut bs, "c", 11, WorkspaceEvent::Committed(b.seal_on(4, &"cd".repeat(32), note(998), &["c"])));
    assert!(bs.fork_open());
}

/// Unsigned blocks between the deliveries of a winning branch displace none
/// of its signed ones: the heal completes.
#[test]
fn an_unsigned_block_replaces_no_signed_candidate() {
    let tip = |b: &Builder| super::block_hash(&b.republic_id, b.blocks.last().expect("block"));
    let base = Builder::new_with_features(&SEATS, 2, &[], false);
    let mut ours = base.clone();
    ours.commit_applied(500, &["a", "b"]);
    let mut theirs = (600..1000)
        .map(|id| {
            let mut b = base.clone();
            b.commit_applied(id, &["a", "c"]);
            b
        })
        .find(|b| tip(b) < tip(&ours))
        .expect("a lower rival");
    ours.commit_applied(501, &["a", "b"]);
    ours.commit_applied(502, &["a", "b"]);
    theirs.commit_applied(2, &["a", "c"]);
    theirs.commit_applied(3, &["a", "c"]);
    let mut bs = genesis_seat("b", &ours, ours.blocks.clone());
    for (seq, h) in [(10, 3u64), (20, 2)] {
        let at = usize::try_from(h).expect("small");
        wire(&mut bs, "c", seq, WorkspaceEvent::Committed(theirs.blocks[at].clone()));
        wire(&mut bs, "c", seq + 1, WorkspaceEvent::Committed(base.seal_on(h, &"cd".repeat(32), note(998), &["c"])));
        assert_eq!(bs.chain.fork_candidates.get(&h), Some(&theirs.blocks[at]), "height {h}");
    }
    wire(&mut bs, "c", 30, WorkspaceEvent::Committed(theirs.blocks[1].clone()));
    assert_eq!(bs.chain.blocks, theirs.blocks, "healed onto the winning branch");
}

/// A full buffer sheds unsigned blocks before signed ones.
#[test]
fn a_full_buffer_sheds_the_unsigned_first() {
    let b = grown(&[]);
    let mut bs = genesis_seat("b", &b, b.blocks.clone());
    bs.chain.candidate_cap = Some(2);
    let foreign = |h, signers: &[&str]| WorkspaceEvent::Committed(b.seal_on(h, &"ab".repeat(32), note(900 + h), signers));
    for (seq, h, signers) in [(10, 4, &["a", "c"][..]), (11, 2, &["c"][..]), (12, 1, &["c"][..]), (13, 3, &["a", "c"][..])] {
        wire(&mut bs, "c", seq, foreign(h, signers));
        assert!(bs.chain.fork_candidates.contains_key(&4), "after height {h}");
    }
    assert_eq!(bs.chain.fork_candidates.keys().copied().collect::<Vec<_>>(), [3, 4]);
}
