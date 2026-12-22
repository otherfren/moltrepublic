// SPDX-License-Identifier: GPL-3.0-or-later

//! The final hold: when it is on, and what it keeps.

use super::rank_tests::{card_beside, id_of, next_cut, note, pruned_and_extended, ranked, recover_request, seat, SEATS};
use super::test_support::*;
use super::*;
use molt_core::chain::{BLOCK_V2_CAP, BLOCK_V2_FEATURE, FINAL_HOLD_CAP, FINAL_HOLD_FEATURE, RANK_CAP, RANK_FEATURE};
use molt_core::{ProposalId, Surface, WorkspaceEvent};
use serde_json::json;

/// 2-of-3 with `block-v2`, one card, then the vote for the hold at 2.
fn voted() -> Builder {
    let mut b = Builder::new_with_features(&SEATS, 2, &[BLOCK_V2_FEATURE], false);
    b.commit_applied(1, &["a", "b"]);
    b.commit_org(2, "set_features", FINAL_HOLD_FEATURE, &["a", "b"]);
    b
}

/// [`ranked`], founded with the hold too: a cut at 2, a card at 3.
fn ranked_hold() -> Builder {
    let mut b = Builder::new_with_features(&SEATS, 2, &[BLOCK_V2_FEATURE, RANK_FEATURE, FINAL_HOLD_FEATURE], false);
    b.commit_applied(1, &["a", "b"]);
    let cut = next_cut(&b);
    b.push(cut);
    b.commit_applied(3, &["a", "b"]);
    b
}

/// `from` shows it holds `b`'s tip.
fn shows(st: &mut crate::State, from: &str, seq: u64, b: &Builder) {
    wire(st, from, seq, WorkspaceEvent::Committed(b.blocks.last().expect("tip").clone()));
}

/// The enabling card is neither put up nor signed while one seat has not
/// announced the capability.
#[test]
fn the_hold_vote_waits_for_every_seat() {
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("runtime");
    let _guard = rt.enter();
    let b = Builder::new_with_features(&SEATS, 2, &[BLOCK_V2_FEATURE], false);
    let (mut a, _tmp, _dir) = crate::tests::stored_chain_signer(&b, "a", &SEATS);
    let older = vec![BLOCK_V2_CAP.to_string(), RANK_CAP.to_string()];
    let newer = [older.clone(), vec![FINAL_HOLD_CAP.to_string()]].concat();
    let mut announce = |st: &mut crate::State, seat: &str, caps: &[String]| {
        st.active.as_mut().expect("active").prefs.seat_caps.insert(seat.to_string(), caps.to_vec());
    };
    announce(&mut a, "b", &newer);
    let payload = json!({ "op": "set_features", "value": FINAL_HOLD_FEATURE });
    assert_eq!(a.hold_not_ready().as_deref(), Some("c has not announced"));
    announce(&mut a, "c", &older);
    assert_eq!(a.hold_not_ready().as_deref(), Some("c runs an older build"));
    assert!(a.cmd_propose(Surface::Organization, payload.clone()).is_err(), "not put up");
    wire(&mut a, "b", 10, WorkspaceEvent::Proposed { id: ProposalId(41), surface: Surface::Organization, payload: payload.clone() });
    assert_eq!(a.sign_blocker(41).as_deref(), Some("c runs an older build"), "not signed");
    announce(&mut a, "c", &newer);
    assert_eq!(a.sign_blocker(41), None, "every seat can follow");
    assert!(a.cmd_propose(Surface::Organization, payload).is_ok());
}

/// The vote switches the hold on only once every seat showed its block; a
/// founding with the key and a cut state that names it hold at once.
#[test]
fn the_hold_starts_once_its_block_is_final() {
    let b = voted();
    let mut a = seat("a", &b);
    assert_eq!((a.hold_from(), a.hold_on()), (Some(2), false));
    shows(&mut a, "b", 10, &b);
    assert!(!a.hold_on(), "c has not shown the block");
    shows(&mut a, "c", 10, &b);
    assert!(a.hold_on(), "every seat showed it");

    let founded = Builder::new_with_features(&SEATS, 2, &[BLOCK_V2_FEATURE, FINAL_HOLD_FEATURE], false);
    let a = seat("a", &founded);
    assert_eq!((a.hold_from(), a.hold_on()), (Some(0), true));

    let cut = next_cut(&b);
    let (a, _) = pruned_and_extended("a", &b, &cut);
    assert_eq!((a.hold_from(), a.hold_on()), (Some(cut.height), true));

    let a = seat("a", &ranked());
    assert_eq!((a.hold_from(), a.hold_on()), (None, false));
}

/// A device that would leave a final block does not rejoin a chain that
/// enabled the key, active or not.
#[test]
fn a_restore_without_the_hold_capability_is_refused() {
    let b = voted();
    let mut a = seat("a", &b);
    a.recovery.tickets.insert("t".to_string(), "c".to_string());
    let mut caps = vec![BLOCK_V2_CAP.to_string(), RANK_CAP.to_string()];
    recover_request(&mut a, &b, caps.clone());
    assert_eq!(a.session.notice, "recover-refused:c:c's device runs an older build");
    a.session.notice.clear();
    caps.push(FINAL_HOLD_CAP.to_string());
    recover_request(&mut a, &b, caps);
    assert!(!a.session.notice.starts_with("recover-refused"), "{}", a.session.notice);
}

/// A report raises the reached `F` when it arrives, not when somebody
/// reads it: the reporter's next frame may mark it diverged, and a
/// diverged seat shows nothing.
#[test]
fn a_report_alone_records_the_reached_f() {
    let mut b = ranked_hold();
    let first = b.seal(4, note(700), &["a", "b"]);
    let rival = card_beside(&b, &first, true, &["b", "c"]);
    let mut bs = seat("b", &b);
    b.push(first.clone());
    b.commit(note(701), &["a", "b"]);
    for (i, block) in b.blocks[4..].iter().enumerate() {
        let seq = 10 + u64::try_from(i).expect("small");
        wire(&mut bs, "a", seq, WorkspaceEvent::Committed(block.clone()));
        wire(&mut bs, "c", seq, WorkspaceEvent::Committed(block.clone()));
    }
    let top = b.blocks.last().expect("tip");
    // read raw: a read of F would raise it
    let reached = |st: &crate::State| st.final_reached.borrow().clone();
    assert_eq!(reached(&bs), Some((top.height, id_of(&b, top))));
    wire(&mut bs, "c", 20, WorkspaceEvent::Committed(rival));
    assert!(bs.chain.diverged.contains_key("c"));
    assert_eq!(reached(&bs), Some((top.height, id_of(&b, top))), "still names the block");
}
