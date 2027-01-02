// SPDX-License-Identifier: GPL-3.0-or-later

//! A member's stance re-delivered after a reset or rewind never overrides
//! a newer stance of the same member.

use super::test_support::{chain_peer, Builder};
use molt_core::{ProposalId, ProposalState, Surface, WorkspaceEvent};
use serde_json::json;

const T: u64 = 1_751_000_000;

/// Walter in a 2-of-3 (veto room 1) holding petra's open card 7.
fn seat() -> crate::State {
    let b = Builder::new(&["petra", "walter", "dora"], 2);
    let mut walter = chain_peer("walter", &b, b.blocks.clone());
    walter.identity_sk = Some(b.key("walter").clone());
    walter.receive_proposed(7, Surface::Memory, json!({ "op": "add_note", "id": 7 }), "petra");
    walter
}

fn from(st: &mut crate::State, who: &str, seq: u64, ts: u64, body: WorkspaceEvent) {
    let env = molt_core::EventEnvelope { prev_seq: 0, seq, ts, by: who.to_string(), body };
    st.cmd_net_delivered(who.to_string(), env, None).expect("a wire delivery acks");
}

fn decline(by: &str) -> WorkspaceEvent {
    WorkspaceEvent::Declined { id: ProposalId(7), by: by.to_string(), hash: String::new() }
}

fn approve(by: &str) -> WorkspaceEvent {
    WorkspaceEvent::Approved { id: ProposalId(7), by: by.to_string(), height: 1, sig: String::new() }
}

fn card(st: &crate::State) -> &molt_core::ProposalRecord {
    st.proposals.get(&7).expect("card 7")
}

/// Dora declined, then approved; petra declines. Dora's old decline,
/// delivered again, must not join petra's into a rejection.
#[test]
fn a_re_delivered_old_decline_does_not_reject_an_open_card() {
    let mut walter = seat();
    from(&mut walter, "dora", 10, T + 10, decline("dora"));
    from(&mut walter, "dora", 11, T + 11, approve("dora"));
    from(&mut walter, "petra", 20, T + 20, decline("petra"));
    assert_eq!(card(&walter).state, ProposalState::Proposed);
    walter.reset_peer_accept_window(&"dora".to_string());
    from(&mut walter, "dora", 10, T + 10, decline("dora"));
    assert_eq!(card(&walter).state, ProposalState::Proposed, "a stale decline rejected the card");
    assert_eq!(card(&walter).decliners, vec!["petra".to_string()]);
}

/// A re-delivered old approval does not clear a newer decline.
#[test]
fn a_re_delivered_old_approval_keeps_a_newer_decline() {
    let mut walter = seat();
    from(&mut walter, "dora", 11, T + 11, approve("dora"));
    from(&mut walter, "dora", 12, T + 12, decline("dora"));
    assert_eq!(card(&walter).decliners, vec!["dora".to_string()]);
    walter.reset_peer_accept_window(&"dora".to_string());
    from(&mut walter, "dora", 11, T + 11, approve("dora"));
    assert_eq!(card(&walter).decliners, vec!["dora".to_string()], "a stale approval cleared the decline");
}

/// The newest stance still wins when it is the one arriving.
#[test]
fn a_newer_stance_still_overrides() {
    let mut walter = seat();
    from(&mut walter, "dora", 12, T + 12, decline("dora"));
    from(&mut walter, "dora", 13, T + 13, approve("dora"));
    assert!(card(&walter).decliners.is_empty());
}

/// A re-delivered withdrawal leaves the withdrawn card as it is.
#[test]
fn a_re_delivered_withdrawal_changes_nothing() {
    let mut walter = seat();
    let withdraw = || WorkspaceEvent::Withdrawn { id: ProposalId(7), by: "petra".to_string() };
    from(&mut walter, "petra", 30, T + 30, withdraw());
    let after = card(&walter).clone();
    walter.reset_peer_accept_window(&"petra".to_string());
    from(&mut walter, "petra", 30, T + 30, withdraw());
    assert_eq!(*card(&walter), after);
}

/// The card records the newest stance per member as (stamp, wire seq).
#[test]
fn the_newest_stance_is_recorded_on_the_card() {
    let mut walter = seat();
    from(&mut walter, "dora", 10, T + 10, decline("dora"));
    from(&mut walter, "dora", 11, T + 11, approve("dora"));
    assert_eq!(card(&walter).stances.get("dora"), Some(&(T + 11, 11)));
}

/// (F5) Two stances of dora in one second - decline (seq 10), approve
/// (seq 11) - and petra's decline, met in three delivery orders with dora's
/// window re-filled after a reset: one card state everywhere, and the
/// replay of the kept events rebuilds it.
#[test]
fn stances_of_one_second_converge_in_every_order() {
    let d10 = || ("dora", 10, decline("dora"));
    let d11 = || ("dora", 11, approve("dora"));
    let p20 = || ("petra", 20, decline("petra"));
    let orders: [Vec<(&str, u64, WorkspaceEvent)>; 3] = [
        vec![d10(), d11(), p20(), ("reset", 0, decline("dora")), d10()],
        vec![d11(), d10(), p20(), ("reset", 0, decline("dora")), d11(), d10()],
        vec![d10(), d11(), ("reset", 0, decline("dora")), d10(), d11(), p20()],
    ];
    let mut cards = Vec::new();
    for order in orders {
        let mut walter = seat();
        for (who, seq, body) in order {
            if who == "reset" {
                walter.reset_peer_accept_window(&"dora".to_string());
                continue;
            }
            let ts = if who == "dora" { T + 11 } else { T + 20 };
            from(&mut walter, who, seq, ts, body);
        }
        let c = card(&walter);
        assert_eq!((c.state, c.decliners.clone()), (ProposalState::Proposed, vec!["petra".to_string()]));
        cards.push((c.state, c.decliners.clone(), c.stances.clone()));
    }
    assert!(cards.windows(2).all(|w| w[0] == w[1]), "{cards:?}");
    // the replay of the kept events (stamp, and the wire seq in prev_seq)
    let mut replayed = seat();
    for (who, seq, ts, body) in [("dora", 10, T + 11, decline("dora")), ("dora", 11, T + 11, approve("dora")), ("petra", 20, T + 20, decline("petra"))] {
        let env = replayed.make_env_at(who.to_string(), ts, body);
        let env = molt_core::EventEnvelope { prev_seq: seq, ..env };
        replayed.apply(&env);
    }
    let c = card(&replayed);
    assert_eq!((c.state, c.decliners.clone(), c.stances.clone()), cards[0].clone());
}

/// [`seat`] before the card: walter knows nothing of 7 yet.
fn early() -> crate::State {
    let b = Builder::new(&["petra", "walter", "dora"], 2);
    let mut walter = chain_peer("walter", &b, b.blocks.clone());
    walter.identity_sk = Some(b.key("walter").clone());
    walter.presence.clock_override = Some(T);
    walter
}

/// What the own log of a stored seat holds after `act`, replayed.
fn killed_after(act: impl Fn(&mut crate::State)) -> crate::State {
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("runtime");
    let _guard = rt.enter();
    let seats = ["petra", "walter", "dora"];
    let (mut walter, _tmp, _dir) = crate::tests::support::stored_chain_signer(&Builder::new(&seats, 2), "walter", &seats);
    walter.presence.clock_override = Some(T);
    act(&mut walter);
    let handle = walter.active.as_ref().expect("stored").handle.clone();
    assert!(handle.flush_blocking());
    let log = rt.block_on(handle.read_log_from(1)).expect("read");
    let mut again = early();
    let of_the_card = |e: &&molt_core::EventEnvelope| {
        matches!(
            e.body,
            WorkspaceEvent::Proposed { .. }
                | WorkspaceEvent::Approved { .. }
                | WorkspaceEvent::Declined { .. }
                | WorkspaceEvent::Withdrawn { .. }
        )
    };
    log.iter().filter(of_the_card).for_each(|env| again.apply(env));
    again
}

/// Dora's genuine signature on card 7 at `height`.
fn signed(height: u64) -> WorkspaceEvent {
    let b = Builder::new(&["petra", "walter", "dora"], 2);
    let change = molt_core::ChainChange::Applied {
        proposal_id: 7,
        surface: Surface::Memory,
        payload: json!({ "op": "add_note", "id": 7 }),
    };
    let sig = molt_storage::identity_sign(b.key("dora"), &molt_core::approval_bytes(&b.republic_id, height, &change));
    WorkspaceEvent::Approved { id: ProposalId(7), by: "dora".to_string(), height, sig }
}

fn the_card_lands(st: &mut crate::State) {
    let body = WorkspaceEvent::Proposed {
        id: ProposalId(7),
        surface: Surface::Memory,
        payload: json!({ "op": "add_note", "id": 7 }),
    };
    from(st, "petra", 20, T + 20, body);
}

/// A clean close and reopen: the snapshot's bytes and nothing else.
fn reopened(st: &crate::State) -> crate::State {
    let bytes = serde_json::to_vec(&st.dump()).expect("json");
    let mut again = early();
    again.restore_dump(serde_json::from_slice(&bytes).expect("a snapshot"));
    again
}

/// Both of dora's stances before the card, in both arrival orders, with a
/// restart after either: the newer one stands.
#[test]
fn the_newest_stance_wins_before_the_card_is_known() {
    let first_decline = [(10, decline("dora")), (11, approve("dora"))];
    let first_approve = [(10, approve("dora")), (11, decline("dora"))];
    for (stances, declined) in [(first_decline, false), (first_approve, true)] {
        for newest_first in [false, true] {
            for restart_after in 0..=2 {
                let mut walter = early();
                let mut frames = stances.to_vec();
                if newest_first {
                    frames.reverse();
                }
                for (n, (seq, body)) in frames.into_iter().enumerate() {
                    from(&mut walter, "dora", seq, T + seq, body);
                    if n + 1 == restart_after {
                        walter = reopened(&walter);
                    }
                }
                the_card_lands(&mut walter);
                let case = format!("declined={declined} newest_first={newest_first} restart_after={restart_after}");
                assert_eq!(card(&walter).decliners, if declined { vec!["dora"] } else { vec![] }, "{case}");
                assert_eq!(card(&walter).stances.get("dora"), Some(&(T + 11, 11)), "{case}");
                // and the older one again, now that the card is here
                walter.reset_peer_accept_window(&"dora".to_string());
                let (seq, older) = stances[0].clone();
                from(&mut walter, "dora", seq, T + seq, older);
                assert_eq!(card(&walter).decliners.is_empty(), !declined, "{case}: re-delivered");
            }
        }
    }
}

/// A newer approval's signature survives the older decline and counts.
#[test]
fn an_older_decline_drops_no_newer_signature() {
    let b = Builder::new(&["petra", "walter", "dora"], 2);
    let mut walter = chain_peer("walter", &b, b.blocks.clone());
    let change = molt_core::ChainChange::Applied {
        proposal_id: 7,
        surface: Surface::Memory,
        payload: json!({ "op": "add_note", "id": 7 }),
    };
    let sig = molt_storage::identity_sign(b.key("dora"), &molt_core::approval_bytes(&b.republic_id, 1, &change));
    let signed = WorkspaceEvent::Approved { id: ProposalId(7), by: "dora".to_string(), height: 1, sig };
    from(&mut walter, "dora", 11, T + 11, signed);
    from(&mut walter, "dora", 10, T + 10, decline("dora"));
    the_card_lands(&mut walter);
    assert_eq!(walter.chain_approval_count(7), 1);
}

/// A hard kill: the own log alone brings the newer stance back, also of an
/// approval whose signature waits for a later height.
#[test]
fn the_stance_replays_from_the_own_log() {
    let mut again = killed_after(|st| from(st, "dora", 10, T + 10, decline("dora")));
    from(&mut again, "dora", 9, T + 9, approve("dora"));
    the_card_lands(&mut again);
    assert_eq!(card(&again).decliners, ["dora"]);

    let ahead = WorkspaceEvent::Approved { id: ProposalId(7), by: "dora".to_string(), height: 3, sig: "00".repeat(64) };
    let mut again = killed_after(|st| {
        from(st, "dora", 10, T + 10, decline("dora"));
        from(st, "dora", 11, T + 11, ahead.clone());
    });
    the_card_lands(&mut again);
    assert!(card(&again).decliners.is_empty(), "the replaced decline is back");
}

/// Declines whose card never comes do not fill the park for good. What
/// counts is how long they waited here: a voter's old stamps free nothing,
/// neither its own places nor another's.
#[test]
fn a_full_park_gives_up_what_waited_long() {
    let mut walter = early();
    let cap = u64::try_from(crate::proposals::PARKED_DECLINES_PER_MEMBER_MAX).expect("small");
    let _ = walter.register_decline(99, "petra", 1, 1, "");
    for id in 100..100 + cap {
        let _ = walter.register_decline(id, "dora", 1, id, "");
    }
    assert!(walter.decline_would_shed(7, "dora"), "old stamps made room");
    from(&mut walter, "dora", 900, T + 900, decline("dora"));
    assert!(!walter.delivery.accepted.get("dora").is_some_and(|w| w.is_accepted(900)), "shed and acked");
    assert_eq!(u64::try_from(walter.chain.pending_declines.len()), Ok(cap + 1), "nothing was pushed out");

    let mut later = reopened(&walter);
    assert!(later.decline_would_shed(7, "dora"), "a restart made room");
    later.presence.clock_override = Some(T + crate::proposals::PARKED_DECLINE_MAX_SECS + 1);
    assert!(!later.decline_would_shed(7, "dora"), "full for good");
    from(&mut later, "dora", 901, T + 901, decline("dora"));
    the_card_lands(&mut later);
    assert_eq!(card(&later).decliners, ["dora"]);
}

/// What is kept for unknown cards is bounded per member and by the id
/// window, and only for seats; a card that came takes its marks along.
#[test]
fn stances_for_unknown_cards_are_bounded() {
    let mut walter = early();
    let cap = crate::proposals::PARKED_DECLINES_PER_MEMBER_MAX;
    let at = |id: u64| WorkspaceEvent::Approved { id: ProposalId(id), by: "dora".to_string(), height: 1, sig: String::new() };
    for (seq, id) in (1..).zip(7..).take(cap + 10) {
        from(&mut walter, "dora", seq, T + seq, at(id));
    }
    from(&mut walter, "dora", 900, T + 900, at(u64::MAX));
    assert_eq!(walter.chain.early_approvals.values().map(std::collections::BTreeMap::len).sum::<usize>(), cap);
    the_card_lands(&mut walter);
    assert_eq!(walter.chain.early_approvals.values().map(std::collections::BTreeMap::len).sum::<usize>(), cap - 1);
    assert_eq!(card(&walter).stances.get("dora"), Some(&(T + 1, 1)));
}

/// A snapshot of an older build names no parked stances and opens.
#[test]
fn a_snapshot_without_parked_stances_opens() {
    let mut walter = early();
    let bare = serde_json::to_value(walter.dump()).expect("json");
    assert!(bare.get("parked_stances").is_none(), "absent while nothing is parked");
    from(&mut walter, "dora", 10, T + 10, decline("dora"));
    assert!(serde_json::to_value(walter.dump()).expect("json").get("parked_stances").is_some());
    let mut again = early();
    again.restore_dump(serde_json::from_value(bare).expect("an older snapshot"));
    the_card_lands(&mut again);
    assert!(card(&again).decliners.is_empty());
}

/// A decline served again moves its stamp, over a hard kill too: an
/// approval between the two stays the older one.
#[test]
fn a_decline_served_again_keeps_its_newer_stamp() {
    for card_first in [false, true] {
        let mut again = killed_after(|st| {
            if card_first {
                the_card_lands(st);
            }
            from(st, "dora", 10, T + 10, decline("dora"));
            from(st, "dora", 30, T + 30, decline("dora"));
        });
        from(&mut again, "dora", 25, T + 25, approve("dora"));
        if !card_first {
            the_card_lands(&mut again);
        }
        assert_eq!(card(&again).decliners, ["dora"], "card_first={card_first}");
    }
}

/// An approval that waits for its height is a stance over a hard kill too.
#[test]
fn an_approval_waiting_for_its_height_keeps_its_stamp() {
    for card_first in [false, true] {
        let mut again = killed_after(|st| {
            if card_first {
                the_card_lands(st);
            }
            from(st, "dora", 30, T + 30, signed(2));
        });
        from(&mut again, "dora", 25, T + 25, decline("dora"));
        if !card_first {
            the_card_lands(&mut again);
        }
        assert!(card(&again).decliners.is_empty(), "card_first={card_first}");
    }
}

/// A refused vote that replaced nothing is no stance and leaves no trace.
#[test]
fn a_refused_vote_takes_no_mark() {
    for card_first in [false, true] {
        let mut walter = early();
        if card_first {
            the_card_lands(&mut walter);
        }
        from(&mut walter, "dora", 30, T + 30, signed(9));
        from(&mut walter, "dora", 25, T + 25, decline("dora"));
        if !card_first {
            the_card_lands(&mut walter);
        }
        assert_eq!(card(&walter).decliners, ["dora"], "card_first={card_first}");
    }
}

/// The decline that tips a card is the same one after a clean restart.
#[test]
fn a_snapshot_keeps_the_order_of_the_declines() {
    for restart in [false, true] {
        let mut walter = early();
        from(&mut walter, "petra", 5, T + 5, decline("petra"));
        from(&mut walter, "dora", 6, T + 6, decline("dora"));
        if restart {
            walter = reopened(&walter);
        }
        the_card_lands(&mut walter);
        let c = card(&walter);
        assert_eq!((c.declined_by.as_str(), c.declined_at), ("dora", T + 6), "restart={restart}");
    }
}

/// A card withdrawn and declined before it came is withdrawn, live and
/// replayed.
#[test]
fn a_withdrawal_goes_before_the_declines_in_a_replay_too() {
    // 8 is an id petra mints
    let early_ones = |st: &mut crate::State| {
        let declined = |by: &str| WorkspaceEvent::Declined { id: ProposalId(8), by: by.to_string(), hash: String::new() };
        from(st, "petra", 5, T + 5, WorkspaceEvent::Withdrawn { id: ProposalId(8), by: "petra".to_string() });
        from(st, "petra", 6, T + 6, declined("petra"));
        from(st, "dora", 10, T + 10, declined("dora"));
        let payload = json!({ "op": "add_note", "id": 8 });
        from(st, "petra", 20, T + 20, WorkspaceEvent::Proposed { id: ProposalId(8), surface: Surface::Memory, payload });
    };
    let withdrawn = |st: &crate::State| st.proposals.get(&8).expect("card 8").withdrawn;
    let mut live = early();
    early_ones(&mut live);
    assert!(withdrawn(&live), "live");
    assert!(withdrawn(&killed_after(early_ones)), "replayed");
}

/// A signature somebody else serves again is no new stance of its signer.
#[test]
fn a_relayed_approval_keeps_the_signers_newer_decline() {
    let act = |st: &mut crate::State| {
        the_card_lands(st);
        from(st, "dora", 30, T + 30, decline("dora"));
        from(st, "petra", 40, T + 40, signed(1));
    };
    let mut live = early();
    act(&mut live);
    assert_eq!(card(&live).decliners, ["dora"], "live");
    assert_eq!(card(&killed_after(act)).decliners, ["dora"], "replayed");
}

/// The own log of an older build: a member's kept approval clears its
/// decline in log order, whatever the stamps say.
#[test]
fn an_older_log_replays_in_its_own_order() {
    for (declined_at, approved_at) in [(T + 1, T + 2), (T + 1, T + 1), (T + 2, T + 1)] {
        let mut walter = seat();
        for (ts, body) in [(declined_at, decline("dora")), (approved_at, approve("dora"))] {
            let env = walter.make_env_at("dora".to_string(), ts, body);
            walter.apply(&molt_core::EventEnvelope { prev_seq: 0, ..env });
        }
        assert!(card(&walter).decliners.is_empty(), "{declined_at} {approved_at}");
    }
}

/// A member's places are counted per card, also on a card another member
/// already declined.
#[test]
fn a_place_somebody_else_opened_is_no_free_one() {
    let mut walter = early();
    let cap = u64::try_from(crate::proposals::PARKED_DECLINES_PER_MEMBER_MAX).expect("small");
    for id in 100..100 + cap {
        let _ = walter.register_decline(id, "dora", T, id, "");
    }
    let _ = walter.register_decline(7, "petra", T, 1, "");
    assert!(walter.decline_would_shed(7, "dora"), "let in");
    assert!(!walter.decline_would_shed(7, "petra"), "its own place");
    assert!(!walter.decline_would_shed(100, "dora"), "its own place");
    let _ = walter.register_decline(7, "dora", T, 900, "");
    assert_eq!(walter.chain.pending_declines.get(&7).map(Vec::len), Some(1), "one over the limit");
}

/// An older build logged a drained decline without its seq, behind an
/// approval of the same second: the decline stands, as the log has it.
#[test]
fn an_older_logs_decline_without_a_seq_stands_in_log_order() {
    let mut walter = early();
    let keep = |st: &mut crate::State, by: &str, ts: u64, prev_seq: u64, body: WorkspaceEvent| {
        let env = st.make_env_at(by.to_string(), ts, body);
        st.apply(&molt_core::EventEnvelope { prev_seq, ..env });
    };
    keep(&mut walter, "dora", T, 10, signed(1));
    let payload = json!({ "op": "add_note", "id": 7 });
    keep(&mut walter, "petra", T, 20, WorkspaceEvent::Proposed { id: ProposalId(7), surface: Surface::Memory, payload });
    keep(&mut walter, "dora", T, 0, decline("dora"));
    assert_eq!(card(&walter).decliners, ["dora"]);
}

/// A seat that declined does not hand out its old signature, handed back
/// to it by somebody else, as its own word.
#[test]
fn a_declining_seat_serves_no_signature_of_its_own() {
    let b = Builder::new(&["petra", "walter", "dora"], 2);
    let mut walter = early();
    the_card_lands(&mut walter);
    walter.register_decline(7, "walter", T + 30, 0, "");
    let change = walter.proposal_change(7).expect("the change");
    let sig = molt_storage::identity_sign(b.key("walter"), &molt_core::approval_bytes(&b.republic_id, 1, &change));
    let handed_back = WorkspaceEvent::Approved { id: ProposalId(7), by: "walter".to_string(), height: 1, sig };
    from(&mut walter, "petra", 40, T + 40, handed_back);
    let served = walter.open_governance_events();
    let approves = |e: &WorkspaceEvent| matches!(e, WorkspaceEvent::Approved { by, .. } if by == "walter");
    assert!(!served.iter().any(approves), "its own word for a card it declined");
    assert!(served.iter().any(|e| matches!(e, WorkspaceEvent::Declined { .. })));
}

/// A signature passed on again and again is logged once.
#[test]
fn a_signature_passed_on_again_is_not_logged_again() {
    let mut walter = early();
    the_card_lands(&mut walter);
    from(&mut walter, "petra", 40, T + 40, signed(1));
    let logged = walter.next_seq;
    from(&mut walter, "petra", 41, T + 41, signed(1));
    assert_eq!(walter.next_seq, logged);
}

/// A decline of another payload under this id is no stance on this card.
#[test]
fn a_decline_of_another_payload_moves_no_mark() {
    let mut walter = early();
    the_card_lands(&mut walter);
    let other = WorkspaceEvent::Declined { id: ProposalId(7), by: "dora".to_string(), hash: "00".repeat(32) };
    from(&mut walter, "dora", 30, T + 30, other);
    from(&mut walter, "dora", 25, T + 25, decline("dora"));
    assert_eq!(card(&walter).decliners, ["dora"]);
}

#[test]
fn waiting_signatures_reopen_and_count_only_at_their_height() {
    let seats = ["petra", "walter", "dora"];
    for height in [2, 4] {
        let mut b = Builder::new(&seats, 2);
        let (mut st, _tmp, dir) = crate::tests::support::stored_chain_signer(&b, "walter", &seats);
        the_card_lands(&mut st);
        st.chain.peer_heights.insert("dora".into(), height - 1);
        from(&mut st, "dora", 10, T, signed(height));
        let mut back = crate::tests::support::reopen_chain_signer(st, &dir, &b, "walter", true);
        back.cmd_net_delivery_tick().expect("before the first peer report");
        for id in 1..height {
            assert_eq!(back.chain_approval_count(7), 0);
            b.commit_applied(id, &["petra", "dora"]);
            back.receive_block_from("petra", b.blocks.last().expect("new block").clone());
        }
        assert_eq!(back.chain_approval_count(7), 1, "height {height}");
    }
}

#[test]
fn waiting_signatures_are_checked_again_on_restore() {
    let mut st = early();
    assert!(serde_json::to_value(st.dump()).expect("json").get("waiting_votes").is_none());
    the_card_lands(&mut st);
    from(&mut st, "dora", 10, T, signed(2));
    let mut json = serde_json::to_value(st.dump()).expect("json");
    let votes = json["waiting_votes"].as_array_mut().expect("the waiting signature");
    assert_eq!(votes.len(), 1);
    votes[0]["sig"] = json!("00".repeat(64));
    let mut back = early();
    back.restore_dump(serde_json::from_value(json).expect("snapshot"));
    back.reverify_all_pending();
    assert!(back.chain.parked_approvals.is_empty());
    assert_eq!(back.chain_approval_count(7), 0);
}

#[test]
fn waiting_signatures_share_the_senders_allowance_even_on_replacement() {
    let mut st = early();
    st.chain.peer_heights.insert("petra".into(), 5);
    let sig = "00".repeat(64);
    for id in 10..74 {
        assert!(!st.receive_approval_via("dora", id, "petra", 2, &sig));
    }
    assert!(st.receive_approval_via("dora", 80, "petra", 4, &sig));
    assert!(!st.receive_approval_via("petra", 81, "dora", 2, &sig));
    assert!(st.receive_approval_via("dora", 81, "dora", 2, &sig));
    assert_eq!(st.chain.parked_approvals[&(81, "dora".into())].via, "petra");
}

#[test]
fn waiting_approval_marks_share_space_and_age_with_declines() {
    let mut st = early();
    for id in 10..74 {
        assert!(st.newer_approval(id, "dora", 1, id));
    }
    assert!(st.decline_would_shed(7, "dora"));
    assert!(!st.decline_would_shed(7, "petra"));
    assert!(!st.decline_would_shed(10, "dora"));
    let mut back = reopened(&st);
    assert!(back.decline_would_shed(7, "dora"));
    back.presence.clock_override = Some(T + crate::proposals::PARKED_DECLINE_MAX_SECS + 1);
    from(&mut back, "dora", 90, T, decline("dora"));
    assert!(back.chain.early_approvals.is_empty());
    assert!(back.stands_declined(7, "dora"));
}

#[test]
fn waiting_approval_over_the_bound_does_not_count_without_a_mark() {
    let mut st = early();
    for id in 10..74 {
        st.register_decline(id, "dora", T, id, "");
    }
    from(&mut st, "dora", 90, T, signed(1));
    the_card_lands(&mut st);
    assert_eq!(st.chain_approval_count(7), 0);
}

#[test]
fn waiting_declines_bound_variants_before_acceptance_and_on_restore() {
    let mut st = early();
    let mut marks = Vec::new();
    for seq in 1..=5 {
        let hash = crate::State::decline_payload_hash(&json!(seq));
        marks.push(molt_core::ParkedStance {
            id: 7,
            member: "dora".into(),
            ts: T + seq,
            seq,
            since: T,
            declined: Some(hash.clone()),
        });
        from(
            &mut st,
            "dora",
            seq,
            T + seq,
            WorkspaceEvent::Declined {
                id: ProposalId(7),
                by: "dora".into(),
                hash,
            },
        );
    }
    assert_eq!(st.chain.pending_declines[&7].len(), 4);
    assert!(!st.delivery.accepted["dora"].is_accepted(5));
    let mut back = early();
    back.restore_parked_stances(marks);
    assert_eq!(back.chain.pending_declines[&7].len(), 4);
    st.retired.insert(7);
    from(
        &mut st,
        "dora",
        5,
        T + 5,
        WorkspaceEvent::Declined {
            id: ProposalId(7),
            by: "dora".into(),
            hash: crate::State::decline_payload_hash(&json!(5)),
        },
    );
    assert!(st.delivery.accepted["dora"].is_accepted(5));
}

#[test]
fn waiting_declines_do_not_replace_another_payload() {
    for reverse in [false, true] {
        let act = |st: &mut crate::State| {
            from(st, "dora", 10, T + 10, signed(1));
            let mut votes = [(11, json!({"op":"add_note","id":7})), (12, json!("other"))];
            if reverse {
                votes.reverse();
            }
            for (seq, payload) in votes {
                from(
                    st,
                    "dora",
                    seq,
                    T + seq,
                    WorkspaceEvent::Declined {
                        id: ProposalId(7),
                        by: "dora".into(),
                        hash: crate::State::decline_payload_hash(&payload),
                    },
                );
            }
        };
        let mut live = early();
        act(&mut live);
        for mut st in [reopened(&live), live, killed_after(act)] {
            the_card_lands(&mut st);
            assert_eq!(card(&st).stances.get("dora"), Some(&(T + 11, 11)));
            assert_eq!(card(&st).decliners, ["dora"]);
            assert_eq!(st.chain_approval_count(7), 0);
        }
    }
}

#[test]
fn waiting_approval_survives_a_decline_of_another_payload_in_either_order() {
    let wrong = WorkspaceEvent::Declined {
        id: ProposalId(7), by: "dora".into(), hash: crate::State::decline_payload_hash(&json!("other")),
    };
    for reverse in [false, true] {
        let act = |st: &mut crate::State| {
            let mut votes = [(10, signed(1)), (12, wrong.clone())];
            if reverse {
                votes.reverse();
            }
            for (seq, body) in votes {
                from(st, "dora", seq, T + seq, body);
            }
        };
        let mut live = early();
        act(&mut live);
        for mut st in [reopened(&live), live, killed_after(act)] {
            the_card_lands(&mut st);
            assert_eq!(card(&st).stances.get("dora"), Some(&(T + 10, 10)));
            st.reset_peer_accept_window(&"dora".into());
            from(&mut st, "dora", 9, T + 9, decline("dora"));
            assert!(card(&st).decliners.is_empty());
            assert_eq!(st.chain_approval_count(7), 1);
        }
    }
}

#[test]
fn waiting_decline_keeps_its_local_receipt_time_in_the_log() {
    let seats = ["petra", "walter", "dora"];
    let b = Builder::new(&seats, 2);
    let (mut st, _tmp, dir) = crate::tests::support::stored_chain_signer(&b, "walter", &seats);
    st.presence.clock_override = Some(T);
    from(&mut st, "dora", 10, 1, decline("dora"));
    let back = crate::tests::support::reopen_chain_signer(st, &dir, &b, "walter", false);
    assert_eq!(back.chain.pending_declines[&7][0].since, T);
}

#[test]
fn waiting_declines_do_not_change_a_wiki_conflict_on_replay() {
    let seats = ["petra", "walter", "dora"];
    let b = Builder::new(&seats, 2);
    let (mut st, _tmp, dir) = crate::tests::support::stored_chain_signer(&b, "walter", &seats);
    from(&mut st, "dora", 10, T, decline("dora"));
    from(&mut st, "petra", 11, T, decline("petra"));
    let edit = super::test_support::wiki_edit_line("a.md", "one", "two");
    let payload = json!({"op":"wiki_patch", "summary":"edit", "value":edit});
    let body = WorkspaceEvent::Proposed { id: ProposalId(7), surface: Surface::Memory, payload };
    from(&mut st, "petra", 12, T, body);
    assert!(card(&st).superseded);
    let back = crate::tests::support::reopen_chain_signer(st, &dir, &b, "walter", false);
    assert!(card(&back).superseded);
    assert_eq!((card(&back).declined_at, card(&back).declined_by.as_str()), (0, ""));
}

#[test]
fn waiting_approval_without_room_stays_owed() {
    let mut st = early();
    for id in 10..74 {
        st.newer_approval(id, "dora", T, id);
    }
    from(&mut st, "dora", 90, T, signed(1));
    let accepted = |st: &crate::State| st.delivery.accepted.get("dora").is_some_and(|w| w.is_accepted(90));
    assert!(!accepted(&st));
    the_card_lands(&mut st);
    from(&mut st, "dora", 90, T, signed(1));
    assert!(accepted(&st));
    assert_eq!(st.chain_approval_count(7), 1);
}

#[test]
fn waiting_marks_share_one_global_id_limit() {
    let mut st = early();
    let mut id = 1;
    for n in 0..16 {
        let member = format!("seat{n}");
        st.replica.as_mut().expect("replica").roster.push(member.clone());
        for _ in 0..64 {
            assert!(st.newer_approval(id, &member, T, id));
            id += 1;
        }
    }
    assert!(st.decline_would_shed(id, "dora"));
    assert!(!st.decline_would_shed(1, "dora"));
}

#[test]
fn waiting_signature_cannot_return_after_a_matching_decline() {
    let mut st = early();
    from(&mut st, "dora", 10, T, signed(2));
    from(&mut st, "dora", 11, T, decline("dora"));
    the_card_lands(&mut st);
    let mut b = Builder::new(&["petra", "walter", "dora"], 2);
    b.commit_applied(1, &["petra", "dora"]);
    st.receive_block_from("petra", b.blocks[1].clone());
    assert_eq!(st.chain_approval_count(7), 0);
}

#[test]
fn waiting_signatures_replay_from_the_log_before_the_next_snapshot() {
    let seats = ["petra", "walter", "dora"];
    for via in ["dora", "petra"] {
        let mut b = Builder::new(&seats, 2);
        let (mut st, _tmp, dir) = crate::tests::support::stored_chain_signer(&b, "walter", &seats);
        st.presence.clock_override = Some(T);
        from(&mut st, via, 10, T, signed(2));
        let mut back = crate::tests::support::reopen_chain_signer(st, &dir, &b, "walter", false);
        let saved = back.chain.parked_approvals.get(&(7, "dora".into())).expect("still waiting");
        assert_eq!(saved.via, via);
        the_card_lands(&mut back);
        b.commit_applied(1, &["petra", "dora"]);
        back.receive_block_from("petra", b.blocks[1].clone());
        assert_eq!(back.chain_approval_count(7), 1);
    }
}

mod review {
    use super::*;
    use crate::tests::support::{reopen_chain_signer, stored_chain_signer};

    const SEATS: [&str; 3] = ["a", "b", "c"];

    fn proposal(id: u64) -> WorkspaceEvent {
        WorkspaceEvent::Proposed {
            id: ProposalId(id), surface: Surface::Memory, payload: json!({"op":"add_note","id":id}),
        }
    }

    fn vote(b: &Builder, by: &str, id: u64, height: u64) -> WorkspaceEvent {
        let change = molt_core::ChainChange::Applied {
            proposal_id: id, surface: Surface::Memory, payload: json!({"op":"add_note","id":id}),
        };
        let sig = molt_storage::identity_sign(b.key(by), &molt_core::approval_bytes(&b.republic_id, height, &change));
        WorkspaceEvent::Approved { id: ProposalId(id), by: by.into(), height, sig }
    }

    fn fill(st: &mut crate::State, height: u64) {
        for id in 100..164 {
            let body = WorkspaceEvent::Approved { id: ProposalId(id), by: "c".into(), height, sig: "00".repeat(64) };
            from(st, "b", id, T, body);
        }
        assert_eq!(st.waiting_votes().len(), 64);
    }

    fn linked(st: &mut crate::State, seq: u64, prev_seq: u64, body: WorkspaceEvent) {
        let env = molt_core::EventEnvelope { prev_seq, seq, ts: T, by: "b".into(), body };
        st.cmd_net_delivered("b".into(), env, None).expect("delivery");
    }

    fn chat() -> WorkspaceEvent {
        WorkspaceEvent::Chat(molt_core::ChatMessage::text(crate::chat::mint_message_id().expect("id"), "b", "next", T))
    }

    #[test]
    fn surplus_relays_let_the_only_servers_chat_and_blocks_through() {
        let mut b = Builder::new(&SEATS, 2);
        let mut st = chain_peer("a", &b, b.blocks.clone());
        fill(&mut st, 2);
        for seq in 164..168 {
            linked(&mut st, seq, seq - 1, vote(&b, "c", seq, 2));
        }
        linked(&mut st, 168, 167, chat());
        assert!(st.chat.iter().any(|m| m.body == "next"));
        assert_eq!(st.waiting_votes().len(), 64);
        b.commit_applied(1, &["b", "c"]);
        linked(&mut st, 1200, 168, WorkspaceEvent::Committed(b.blocks[1].clone()));
        assert_eq!(st.chain.blocks, b.blocks);
    }

    fn check_retry(mut st: crate::State, mut b: Builder, surplus: WorkspaceEvent) {
        linked(&mut st, 164, 163, surplus.clone());
        assert!(!st.delivery.accepted["b"].is_accepted(164));
        linked(&mut st, 165, 164, chat());
        b.commit_applied(1, &["b", "c"]);
        let seq = 166 + molt_core::ACCEPT_WINDOW_BITS;
        linked(&mut st, seq, 165, WorkspaceEvent::Committed(b.blocks[1].clone()));
        assert!(st.inbound_held_has("b", seq));
        linked(&mut st, 164, 163, surplus);
        assert!(st.chat.iter().any(|m| m.body == "next"));
        assert_eq!(st.chain.blocks, b.blocks);
        assert_eq!(st.delivery.accepted["b"].frontier, seq);
    }

    #[test]
    fn full_signature_park_yields_on_retry_when_a_block_is_held() {
        let b = Builder::new(&SEATS, 2);
        let mut st = chain_peer("a", &b, b.blocks.clone());
        from(&mut st, "b", 99, T, proposal(9));
        fill(&mut st, 2);
        let surplus = vote(&b, "b", 9, 2);
        check_retry(st, b, surplus);
    }

    fn full_stance_park(b: &Builder) -> crate::State {
        let mut st = chain_peer("a", b, b.blocks.clone());
        for id in 100..164 {
            linked(&mut st, id, id - 1, WorkspaceEvent::Declined {
                id: ProposalId(id), by: "b".into(), hash: String::new(),
            });
        }
        st
    }

    #[test]
    fn full_stance_park_yields_on_approval_retry_when_a_block_is_held() {
        let b = Builder::new(&SEATS, 2);
        let surplus = vote(&b, "b", 9, 1);
        check_retry(full_stance_park(&b), b, surplus);
    }

    #[test]
    fn full_stance_park_yields_on_decline_retry_when_a_block_is_held() {
        let b = Builder::new(&SEATS, 2);
        let surplus = WorkspaceEvent::Declined { id: ProposalId(9), by: "b".into(), hash: String::new() };
        check_retry(full_stance_park(&b), b, surplus);
    }

    #[test]
    fn a_card_sealed_in_the_tail_frees_its_waiting_place() {
        let mut b = Builder::new(&SEATS, 2);
        let (mut st, _tmp, dir) = stored_chain_signer(&b, "a", &SEATS);
        st.chain.peer_heights.insert("b".into(), 4);
        fill(&mut st, 5);
        st.snapshot_to_disk();
        b.commit_applied(100, &["b", "c"]);
        st.receive_block_from("c", b.blocks[1].clone());
        from(&mut st, "b", 200, T, vote(&b, "b", 9, 3));
        assert!(st.waiting_signature(9, "b", "b", 3).is_some());
        let back = reopen_chain_signer(st, &dir, &b, "a", false);
        assert!(back.waiting_signature(9, "b", "b", 3).is_some());
    }

    #[test]
    fn discarded_catch_up_votes_leave_room_for_later_votes_on_reopen() {
        let b = Builder::new(&SEATS, 2);
        let (mut st, _tmp, dir) = stored_chain_signer(&b, "a", &SEATS);
        st.chain.peer_heights.insert("b".into(), 4);
        fill(&mut st, 5);
        st.snapshot_to_disk();
        st.chain.peer_heights.clear();
        st.judge_parked_approvals();
        assert!(st.waiting_votes().is_empty());
        from(&mut st, "b", 200, T, vote(&b, "b", 9, 2));
        assert!(st.waiting_signature(9, "b", "b", 2).is_some());
        let back = reopen_chain_signer(st, &dir, &b, "a", false);
        assert!(back.waiting_signature(9, "b", "b", 2).is_some());
        assert!(back.waiting_votes().len() <= 64);
    }

    #[test]
    fn a_later_vote_waits_for_a_tip_swap_to_reopen_its_card() {
        let b = Builder::new(&SEATS, 2);
        let branch = |id| {
            let mut fork = b.clone();
            fork.commit_applied(id, &["b", "c"]);
            (id, fork)
        };
        let mut forks = [branch(9), branch(10)];
        forks.sort_by(|a, b| a.1.head_hash.cmp(&b.1.head_hash));
        let [(_, winner), (id, loser)] = forks;
        for via in ["b", "c"] {
            let mut st = chain_peer("a", &b, b.blocks.clone());
            from(&mut st, "c", 1, T, proposal(id));
            st.receive_block_from("c", loser.blocks[1].clone());
            assert_eq!(st.proposals[&id].state, ProposalState::Applied);
            from(&mut st, via, 2, T, vote(&b, "b", id, 3));
            assert_eq!(st.chain_approval_count(id), 0);
            st.receive_block_from("c", winner.blocks[1].clone());
            assert_eq!(st.proposals[&id].state, ProposalState::Proposed);
            let mut next = winner.clone();
            next.commit_applied(11, &["b", "c"]);
            st.receive_block_from("c", next.blocks[2].clone());
            assert_eq!(st.chain_approval_count(id), 1, "{via}");
        }
    }

    #[test]
    fn a_vote_received_after_apply_survives_the_log_tail() {
        let mut b = Builder::new(&SEATS, 2);
        let (mut st, _tmp, dir) = stored_chain_signer(&b, "a", &SEATS);
        from(&mut st, "c", 1, T, proposal(9));
        b.commit_applied(9, &["b", "c"]);
        st.receive_block_from("c", b.blocks[1].clone());
        from(&mut st, "b", 2, T, vote(&b, "b", 9, 3));
        assert!(st.waiting_signature(9, "b", "b", 3).is_some());
        let back = reopen_chain_signer(st, &dir, &b, "a", false);
        assert!(back.waiting_signature(9, "b", "b", 3).is_some());
        assert_eq!(back.chain_approval_count(9), 0);
    }

    #[test]
    fn a_due_relay_cannot_undo_a_later_correction_in_the_tail() {
        let mut b = Builder::new(&SEATS, 2);
        let (mut st, _tmp, dir) = stored_chain_signer(&b, "a", &SEATS);
        let bad = WorkspaceEvent::Approved { id: ProposalId(9), by: "b".into(), height: 2, sig: "00".repeat(64) };
        from(&mut st, "c", 1, T, bad);
        st.snapshot_to_disk();
        b.commit_applied(1, &["b", "c"]);
        st.receive_block_from("c", b.blocks[1].clone());
        from(&mut st, "c", 2, T, vote(&b, "b", 9, 2));
        let mut back = reopen_chain_signer(st, &dir, &b, "a", false);
        from(&mut back, "c", 3, T, proposal(9));
        assert_eq!(back.chain_approval_count(9), 1);
    }

    #[test]
    fn a_later_relay_can_correct_an_uncheckable_relay_before_the_card() {
        let seats = ["a", "b", "c", "d"];
        let b = Builder::new(&seats, 2);
        for snapshot in [false, true] {
            let (mut st, _tmp, dir) = stored_chain_signer(&b, "a", &seats);
            let bad = WorkspaceEvent::Approved { id: ProposalId(9), by: "b".into(), height: 1, sig: "00".repeat(64) };
            from(&mut st, "c", 1, T, bad);
            let mut back = reopen_chain_signer(st, &dir, &b, "a", snapshot);
            from(&mut back, "d", 2, T, vote(&b, "b", 9, 1));
            from(&mut back, "c", 3, T, proposal(9));
            assert_eq!(back.chain_approval_count(9), 1, "snapshot {snapshot}");
        }
    }

    #[test]
    fn full_height_park_leaves_the_next_signature_owed() {
        let mut b = Builder::new(&SEATS, 2);
        let mut st = chain_peer("a", &b, b.blocks.clone());
        from(&mut st, "c", 1, T, proposal(9));
        st.chain.peer_heights.insert("b".into(), 2);
        fill(&mut st, 2);
        from(&mut st, "b", 200, T, vote(&b, "b", 9, 3));
        assert!(!st.delivery.accepted["b"].is_accepted(200));
        b.commit_applied(1, &["b", "c"]);
        st.receive_block_from("b", b.blocks[1].clone());
        from(&mut st, "b", 200, T, vote(&b, "b", 9, 3));
        assert!(st.delivery.accepted["b"].is_accepted(200));
        assert!(st.waiting_signature(9, "b", "b", 3).is_some());
    }

    #[test]
    fn a_relay_cannot_replace_the_direct_vote_before_the_card() {
        let b = Builder::new(&SEATS, 2);
        let mut st = chain_peer("a", &b, b.blocks.clone());
        from(&mut st, "b", 1, T, vote(&b, "b", 9, 1));
        let bad = WorkspaceEvent::Approved { id: ProposalId(9), by: "b".into(), height: 1, sig: "00".repeat(64) };
        from(&mut st, "c", 2, T, bad);
        from(&mut st, "c", 3, T, proposal(9));
        assert_eq!(st.chain_approval_count(9), 1);
    }

    #[test]
    fn a_due_relay_keeps_the_direct_vote_from_the_tail() {
        let mut b = Builder::new(&SEATS, 2);
        let (mut st, _tmp, dir) = stored_chain_signer(&b, "a", &SEATS);
        let bad = WorkspaceEvent::Approved { id: ProposalId(9), by: "b".into(), height: 2, sig: "00".repeat(64) };
        from(&mut st, "c", 1, T, bad);
        st.snapshot_to_disk();
        b.commit_applied(1, &["b", "c"]);
        st.receive_block_from("c", b.blocks[1].clone());
        from(&mut st, "b", 2, T, vote(&b, "b", 9, 2));
        let mut back = reopen_chain_signer(st, &dir, &b, "a", false);
        from(&mut back, "c", 3, T, proposal(9));
        assert_eq!(back.chain_approval_count(9), 1);
    }

    #[test]
    fn due_signatures_do_not_take_the_next_heights_places_in_replay() {
        let mut b = Builder::new(&SEATS, 2);
        let (mut st, _tmp, dir) = stored_chain_signer(&b, "a", &SEATS);
        from(&mut st, "c", 1, T, proposal(9));
        fill(&mut st, 2);
        st.snapshot_to_disk();
        b.commit_applied(1, &["b", "c"]);
        st.receive_block_from("b", b.blocks[1].clone());
        from(&mut st, "b", 200, T, vote(&b, "b", 9, 3));
        assert!(st.waiting_signature(9, "b", "b", 3).is_some());
        let back = reopen_chain_signer(st, &dir, &b, "a", false);
        assert!(back.waiting_signature(9, "b", "b", 3).is_some(), "lost in the tail");
    }

    #[test]
    fn the_first_beat_tries_a_restored_majority() {
        let mut b = Builder::new(&SEATS, 2);
        let (mut st, _tmp, dir) = stored_chain_signer(&b, "a", &SEATS);
        from(&mut st, "c", 1, T, proposal(9));
        for who in ["b", "c"] {
            from(&mut st, who, 2, T, vote(&b, who, 9, 2));
        }
        b.commit_applied(1, &["b", "c"]);
        let mut back = reopen_chain_signer(st, &dir, &b, "a", true);
        assert_eq!(back.chain_approval_count(9), 2);
        assert_eq!(back.chain.blocks.len(), 2, "opening must not seal");
        back.cmd_net_delivery_tick().expect("first beat");
        assert_eq!(back.chain.blocks.len(), 3);
    }

    #[test]
    fn withdrawal_frees_both_height_parks() {
        let b = Builder::new(&SEATS, 2);
        let mut st = chain_peer("a", &b, b.blocks.clone());
        from(&mut st, "c", 1, T, proposal(9));
        st.chain.peer_heights.insert("b".into(), 3);
        for height in [2, 4] {
            from(&mut st, "b", height, T, vote(&b, "b", 9, height));
        }
        assert_eq!(st.waiting_votes().len(), 2);
        from(&mut st, "c", 5, T, WorkspaceEvent::Withdrawn { id: ProposalId(9), by: "c".into() });
        assert!(st.proposals[&9].withdrawn);
        assert!(st.waiting_votes().is_empty());
    }

    #[test]
    fn relayed_signature_of_a_decliner_never_counts() {
        let mut b = Builder::new(&SEATS, 2);
        let mut st = chain_peer("a", &b, b.blocks.clone());
        from(&mut st, "c", 1, T, proposal(9));
        from(&mut st, "b", 2, T, WorkspaceEvent::Declined { id: ProposalId(9), by: "b".into(), hash: String::new() });
        from(&mut st, "c", 3, T, vote(&b, "b", 9, 2));
        b.commit_applied(1, &["b", "c"]);
        st.receive_block_from("c", b.blocks[1].clone());
        assert_eq!(st.chain_approval_count(9), 0);
    }

    #[test]
    fn corrected_clock_bounds_snapshot_and_tail_receipts() {
        let b = Builder::new(&SEATS, 2);
        let (mut st, _tmp, dir) = stored_chain_signer(&b, "a", &SEATS);
        st.presence.clock_override = Some(crate::now_secs() + 30 * 86_400);
        for seq in [1, 2] {
            from(&mut st, "b", seq, T, WorkspaceEvent::Declined { id: ProposalId(seq), by: "b".into(), hash: String::new() });
            from(&mut st, "c", seq, T, WorkspaceEvent::Approved { id: ProposalId(seq), by: "c".into(), height: 1, sig: String::new() });
            if seq == 1 {
                st.snapshot_to_disk();
            }
        }
        let back = reopen_chain_signer(st, &dir, &b, "a", false);
        let marks = back.parked_stances();
        assert_eq!(marks.len(), 4);
        assert!(marks.iter().all(|m| m.since <= back.presence_now()));
    }

    #[test]
    fn seeded_vote_orders_match_after_snapshot_and_log_restarts() {
        use rand_chacha::rand_core::{RngCore as _, SeedableRng as _};
        let view = |st: &crate::State| {
            let cards = [9, 12, 15].map(|id| {
                st.proposals.get(&id).map(|p| (p.state, p.withdrawn, p.decliners.clone(), p.stances.clone(), st.chain_approval_count(id)))
            });
            let waits: Vec<_> = st.waiting_votes().into_iter().map(|w| (w.vote, w.via)).collect();
            (cards, waits)
        };
        for seed in 0..6 {
            let mut rng = rand_chacha::ChaCha20Rng::from_seed([seed; 32]);
            let mut b = Builder::new(&SEATS, 2);
            let (mut st, _tmp, dir) = stored_chain_signer(&b, "a", &SEATS);
            for id in [9, 12, 15] {
                from(&mut st, "c", id, T, proposal(id));
            }
            let mut ops = [0, 0, 1, 1, 2, 3, 4, 5, 6, 6, 6, 7];
            for i in (1..ops.len()).rev() {
                ops.swap(i, usize::try_from(rng.next_u32()).expect("index") % (i + 1));
            }
            for (seq, op) in (20..).zip(ops.into_iter().chain([6])) {
                let id = 9 + 3 * (rng.next_u64() % 3);
                let height = st.chain.head.as_ref().expect("head").height + 2;
                match op {
                    0 | 1 => from(&mut st, "b", seq, T + seq, vote(&b, "b", id, height)),
                    2 => from(&mut st, "b", seq, T + seq, WorkspaceEvent::Declined { id: ProposalId(id), by: "b".into(), hash: String::new() }),
                    3 => from(&mut st, "c", seq, T + seq, WorkspaceEvent::Withdrawn { id: ProposalId(id), by: "c".into() }),
                    4 => {
                        b.commit_applied(1, &["b", "c"]);
                        st.receive_block_from("c", b.blocks[1].clone());
                    }
                    5 => {
                        for n in 100..165 {
                            let body = WorkspaceEvent::Approved { id: ProposalId(n), by: "b".into(), height, sig: "00".repeat(64) };
                            from(&mut st, "c", n, T, body);
                        }
                    }
                    6 => {
                        let live = view(&st);
                        st = reopen_chain_signer(st, &dir, &b, "a", rng.next_u32() % 2 == 0);
                        assert_eq!(view(&st), live, "seed {seed}, step {seq}");
                    }
                    _ => from(&mut st, "c", seq, T + seq, vote(&b, "b", id, height)),
                }
            }
        }
    }
}
