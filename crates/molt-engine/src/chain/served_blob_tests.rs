// SPDX-License-Identifier: GPL-3.0-or-later

//! Served checkpoint blobs are kept per sender: what one seat serves never
//! stands in the way of another's.

use molt_core::{ChainBlock, CheckpointState, Surface, WorkspaceEvent};

use super::test_support::*;
use super::{checkpoint_state, checkpoint_state_hash, ChainChange};

struct Served {
    b: Builder,
    blob: CheckpointState,
    anchor: ChainBlock,
    tail: ChainBlock,
}

/// A chain cut at 1, anchored at 2, with one block after it; block 1 holds
/// `bytes` of text.
fn served(bytes: usize) -> Served {
    let signers = ["petra", "walter"];
    let mut b = Builder::new(&["petra", "walter", "dora"], 2);
    let payload = serde_json::json!({ "op": "add_note", "text": "y".repeat(bytes) });
    let first = b.seal(1, ChainChange::Applied { proposal_id: 1, surface: Surface::Memory, payload }, &signers);
    b.push(first);
    let blob = checkpoint_state(&b.blocks, 1).expect("state@1");
    let anchor = b.seal(2, ChainChange::Checkpoint { upto: 1, state_hash: checkpoint_state_hash(&blob) }, &signers);
    b.push(anchor.clone());
    b.commit_applied(7, &signers);
    let tail = b.blocks[3].clone();
    Served { b, blob, anchor, tail }
}

/// dora, holding only the genesis.
fn lagging(s: &Served) -> crate::State {
    genesis_seat("dora", &s.b, s.b.blocks[..1].to_vec())
}

fn height(st: &crate::State) -> u64 {
    st.chain.head.as_ref().expect("head").height
}

fn whole(blob: &CheckpointState) -> WorkspaceEvent {
    WorkspaceEvent::CheckpointServed { blob: blob.clone() }
}

/// A blob nothing on the chain bears out leaves the next seat's in place,
/// whichever `upto` it names and whichever came first.
#[test]
fn a_served_blob_that_fits_no_anchor_does_not_displace_another() {
    let s = served(1);
    let mut far = s.blob.clone();
    far.upto = 1_000_000;
    let mut other = s.blob.clone();
    other.applied.clear();
    let mut last = s.blob.clone();
    last.upto = u64::MAX;
    for odd in [far, other, last] {
        for odd_first in [true, false] {
            let mut st = lagging(&s);
            let mut order = vec![("walter", whole(&odd)), ("petra", whole(&s.blob))];
            if !odd_first {
                order.reverse();
            }
            for (from, ev) in order {
                wire(&mut st, from, 1, ev);
            }
            st.receive_block(s.tail.clone());
            st.receive_block(s.anchor.clone());
            assert_eq!(height(&st), 3, "upto={} odd_first={odd_first}", odd.upto);
        }
    }
}

/// Parts are assembled per sender: a differing part under the same hash,
/// or many blobs begun, touch only their own sender's.
#[test]
fn blob_parts_of_two_senders_do_not_mix() {
    let s = served(200_000);
    let parts = crate::State::served_blob_events(&s.blob);
    assert!(parts.len() > 2, "served in parts");
    let mut st = lagging(&s);
    let WorkspaceEvent::CheckpointServedPart { blob_hash, total, .. } = &parts[0] else { panic!("a part") };
    let part = |hash: &str| WorkspaceEvent::CheckpointServedPart {
        blob_hash: hash.to_string(),
        index: 0,
        total: *total,
        data: "AAAA".to_string(),
    };
    wire(&mut st, "petra", 1, parts[0].clone());
    wire(&mut st, "walter", 1, part(blob_hash));
    for n in 0..8u64 {
        wire(&mut st, "walter", n + 2, part(&format!("{n:064x}")));
    }
    for (seq, ev) in (2u64..).zip(&parts[1..]) {
        wire(&mut st, "petra", seq, ev.clone());
    }
    st.receive_block(s.tail.clone());
    st.receive_block(s.anchor.clone());
    assert_eq!(height(&st), 3, "petra's parts rebuilt her blob");
}

/// One blob per roster member, its newest; equal ones are held once, and a
/// closed workspace leaves none behind.
#[test]
fn served_blobs_are_bounded_by_the_roster() {
    let s = served(1);
    let mut st = lagging(&s);
    for upto in 5..25 {
        let mut next = s.blob.clone();
        next.upto = upto;
        wire(&mut st, "walter", upto, whole(&next));
    }
    assert_eq!(st.chain.served_blobs.len(), 1);
    assert_eq!(st.chain.served_blobs.get("walter").map(|b| b.upto), Some(24));
    let mut stranger = lagging(&s);
    stranger.receive_checkpoint_blob("nobody", s.blob.clone());
    assert!(stranger.chain.served_blobs.is_empty(), "only a roster member's");
    let mut st = lagging(&s);
    st.receive_checkpoint_blob("walter", s.blob.clone());
    st.receive_checkpoint_blob("petra", s.blob.clone());
    let held: Vec<_> = st.chain.served_blobs.values().collect();
    assert!(held.len() == 2 && std::sync::Arc::ptr_eq(held[0], held[1]), "the same bytes once");
    st.reset_workspace_state();
    assert!(st.chain.served_blobs.is_empty());
}
