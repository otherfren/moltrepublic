// SPDX-License-Identifier: GPL-3.0-or-later

//! What a seat on a new device says of the partners before it knows what the
//! others know.

use molt_core::diplomacy::{ContactState, ContactView, StateCheck};
use molt_core::Reply;
use serde_json::json;

use super::contact_tests::{connect, connected, Dao};
use super::drive_tests::runtime;
use super::message_tests::{say, talk};
use super::rekey_tests::{renew, verify};

pub(super) fn contact_at(d: &Dao, seat: usize) -> ContactView {
    match d.d.seats[seat].0.cmd_diplomacy_contacts().expect("view") {
        Reply::DiplomacyContacts(mut v) => v.contacts.remove(0),
        other => panic!("{other:?}"),
    }
}

/// Each view of seat 2 for `secs`, one per ten seconds.
fn watch(d: &mut Dao, secs: u64) -> Vec<(ContactState, StateCheck)> {
    (0..secs / 10)
        .map(|_| {
            d.pass(10);
            let c = contact_at(d, 2);
            (c.state, c.checked)
        })
        .collect()
}

fn ends_nothing(seen: &[(ContactState, StateCheck)]) {
    assert!(!seen.contains(&(ContactState::Relink, StateCheck::Done)), "{seen:?}");
}

/// `seat` reads `state`, compared, within ten minutes: a list that just came
/// has it comparing again for a moment.
fn settles(d: &mut Dao, seat: usize, state: ContactState) {
    let done = (0..60).any(|_| {
        d.pass(10);
        said_of(d, seat) == (state, StateCheck::Done)
    });
    assert!(done, "{seat}: {:?}", said_of(d, seat));
}

fn said_of(d: &Dao, seat: usize) -> (ContactState, StateCheck) {
    let c = contact_at(d, seat);
    (c.state, c.checked)
}

/// The share of the key before went with the old device, not by a branch
/// choice: the other seats still tell the partner of the new key. This one
/// cannot know that they do. The store is as v0.2.0 wrote it: nothing in it
/// tells a share that was never here from one that was dropped.
#[test]
fn a_restored_seat_does_not_take_its_own_loss_for_everybodys() {
    let rt = runtime();
    let _guard = rt.enter();
    for restored_first in [true, false] {
        let (mut a, mut b) = connected();
        talk(&mut a, &mut b, 2);
        if restored_first {
            a.d.new_device(2);
            a.pass(600);
            assert_eq!(contact_at(&a, 2).state, ContactState::Active);
            renew(&mut a, 2);
            let k = a.d.seats[2].0.active.as_ref().expect("open").handle.load_dao_keys_blocking().expect("store");
            assert_eq!((k.slots.len(), k.floor, k.silent, k.lost_to, k.lost), (1, 2, 0, 0, false), "as v0.2.0 left it");
        } else {
            renew(&mut a, 2);
            a.d.new_device(2);
        }
        let mut seen = watch(&mut a, 300);
        a.d.reopen();
        seen.extend(watch(&mut a, 1_000));
        ends_nothing(&seen);
        assert!(contact_at(&a, 2).knows_old_key && contact_at(&a, 0).knows_old_key);
        assert_eq!(said_of(&a, 2), (ContactState::Active, StateCheck::Unknown), "{restored_first}: {seen:?}");
        assert_eq!(said_of(&a, 0), (ContactState::Active, StateCheck::Done));

        talk(&mut a, &mut b, 2);
        verify(&mut b);
        talk(&mut a, &mut b, 6);
        assert!(!contact_at(&a, 2).knows_old_key);
        assert_eq!(said_of(&a, 2), (ContactState::Active, StateCheck::Done));
    }
}

/// Two keys later the partner's first confirm alone reads as if it knew no key
/// that speaks: until the rest is here nobody may be told so.
#[test]
fn a_half_filled_store_does_not_say_relink_for_sure() {
    let rt = runtime();
    let _guard = rt.enter();
    let (mut a, mut b) = connected();
    talk(&mut a, &mut b, 2);
    for gen in [2, 3] {
        renew(&mut a, gen);
        talk(&mut a, &mut b, 2);
        verify(&mut b);
        talk(&mut a, &mut b, 6);
    }
    a.d.new_device(2);
    assert_ne!(contact_at(&a, 2).checked, StateCheck::Done, "nobody was heard yet");
    let seen = watch(&mut a, 7_000);
    ends_nothing(&seen);
    assert_eq!(seen.last(), Some(&(ContactState::Active, StateCheck::Done)), "{seen:?}");
}

/// The window reads the contacts again when they were compared.
#[test]
fn a_finished_comparison_is_told() {
    let rt = runtime();
    let _guard = rt.enter();
    let (mut a, mut b) = connected();
    talk(&mut a, &mut b, 2);
    a.d.reopen_seat(2);
    let (mut last, mut changes) = (contact_at(&a, 2).checked, 0);
    for _ in 0..100 {
        let mut rx = a.d.seats[2].0.subscribe_events();
        a.pass(10);
        let told = std::iter::from_fn(|| rx.try_recv().ok()).any(|e| matches!(e, molt_core::Event::SessionChanged { .. }));
        let now = contact_at(&a, 2).checked;
        assert!(told || now == last, "{last:?} to {now:?} in silence");
        changes += usize::from(now != last);
        last = now;
    }
    assert!(changes > 0 && last == StateCheck::Done);
}

/// One that was away has a full store of long ago.
#[test]
fn a_seat_that_was_away_compares_again() {
    let rt = runtime();
    let _guard = rt.enter();
    let (mut a, mut b) = connected();
    talk(&mut a, &mut b, 2);
    a.pass(1_000);
    assert_eq!(contact_at(&a, 2).checked, StateCheck::Done);
    a.d.reopen_seat(2);
    a.d.away = vec![0, 1];
    let seen = watch(&mut a, 1_000);
    assert!(seen.iter().all(|(_, c)| *c == StateCheck::Running), "alone: {seen:?}");
    a.d.away.clear();
    assert_eq!(watch(&mut a, 1_000).last().map(|s| s.1), Some(StateCheck::Done));
}

/// A connection that is over for good is still said to be.
#[test]
fn a_lost_connection_is_said_once_it_was_compared() {
    let rt = runtime();
    let _guard = rt.enter();
    let (mut a, _b) = connected();
    a.pass(300);
    // the partner is off and misses two keys
    renew(&mut a, 2);
    renew(&mut a, 3);
    a.pass(1_000);
    let of = |a: &Dao, i| (contact_at(a, i).state, contact_at(a, i).checked);
    assert_eq!(of(&a, 0), (ContactState::Relink, StateCheck::Done));
    a.d.new_device(2);
    // the partner's only word went to a key that nothing here proves
    assert_eq!(watch(&mut a, 7_000).last(), Some(&(ContactState::WaitingPartner, StateCheck::Unknown)));
}

/// Three requests in vain are not the end: the record is asked for again.
#[test]
fn a_record_still_asked_for_leaves_the_comparison_open() {
    let rt = runtime();
    let _guard = rt.enter();
    let (mut a, mut b) = connected();
    talk(&mut a, &mut b, 2);
    a.pass(1_000);
    say(&mut b, "Hello");
    a.d.lossy = vec![2];
    talk(&mut a, &mut b, 2);
    let seen: Vec<_> = watch(&mut a, 1_500).into_iter().map(|s| s.1).skip_while(|c| *c == StateCheck::Done).collect();
    assert!(!seen.is_empty() && seen.iter().all(|c| *c == StateCheck::Running), "{seen:?}");
    assert_eq!(watch(&mut a, 7_000).last().map(|s| s.1), Some(StateCheck::Done), "it ends");
}

/// The seat goes on beating without a relay.
#[test]
fn an_outage_voids_the_comparison() {
    let rt = runtime();
    let _guard = rt.enter();
    let (mut a, mut b) = connected();
    talk(&mut a, &mut b, 2);
    a.pass(1_000);
    assert_eq!(contact_at(&a, 2).checked, StateCheck::Done);
    a.d.seats[2].0.dao.deaf = true;
    let seen = watch(&mut a, 600);
    assert_eq!((seen[20].1, seen[35].1, seen[59].1), (StateCheck::Done, StateCheck::Running, StateCheck::Running));
    a.d.seats[2].0.dao.deaf = false;
    a.d.lossy = vec![];
    a.pass(1);
    assert_eq!(contact_at(&a, 2).checked, StateCheck::Running, "what it heard before is void");
    assert_eq!(watch(&mut a, 1_000).last().map(|s| s.1), Some(StateCheck::Done));
}

/// One seat claims a longer chain and is gone.
#[test]
fn a_lone_claim_holds_the_comparison_up_for_a_while() {
    let rt = runtime();
    let _guard = rt.enter();
    let (mut a, mut b) = connected();
    talk(&mut a, &mut b, 2);
    a.pass(1_000);
    let head = a.d.b.blocks.last().expect("tip").height;
    a.d.seats[2].0.chain.peer_heights.extend([("b".to_string(), head + 3)]);
    let seen = watch(&mut a, 700);
    assert_eq!((seen[5].1, seen[69].1), (StateCheck::Running, StateCheck::Done));
}

#[test]
fn an_unread_key_store_compares_nothing() {
    let rt = runtime();
    let _guard = rt.enter();
    let (mut a, mut b) = connected();
    talk(&mut a, &mut b, 2);
    a.pass(1_000);
    assert_eq!(contact_at(&a, 1).checked, StateCheck::Done);
    a.d.seats[1].0.dao_jam();
    assert_eq!(contact_at(&a, 1).checked, StateCheck::Running, "a step waits");
    a.pass(20);
    assert_eq!(contact_at(&a, 1).checked, StateCheck::Done);
    a.d.seats[1].0.dao_shut();
    a.pass(20);
    assert_eq!(contact_at(&a, 1).checked, StateCheck::Running, "nothing was read");
}

/// Only a connection from before the keys this seat knows may have been
/// answered without it, whatever was changed of it since.
#[test]
fn a_new_contact_of_a_restored_seat_is_certain() {
    let rt = runtime();
    let _guard = rt.enter();
    let (mut a, _b) = connected();
    let ask = |a: &mut Dao, n: u8, rev: u32| {
        let hex = |k: u8| format!("{k:02x}{n:062x}");
        let name = format!("P{rev}");
        a.decide(json!({ "op": "contact", "peer": format!("{n:016x}"), "rev": rev, "pk": hex(1), "name": name, "nonce": hex(2), "relays": ["ws://relay.example"] }));
        a.pass(60);
    };
    ask(&mut a, 1, 1);
    renew(&mut a, 2);
    renew(&mut a, 3);
    a.d.new_device(2);
    a.pass(600);
    ask(&mut a, 2, 1);
    a.pass(7_000);
    let of = |a: &Dao, i: usize, n: u8| match a.d.seats[i].0.cmd_diplomacy_contacts().expect("view") {
        Reply::DiplomacyContacts(v) => v.contacts.iter().find(|c| c.peer == format!("{n:016x}")).map(|c| (c.state, c.checked)),
        other => panic!("{other:?}"),
    };
    let waits = |checked| Some((ContactState::WaitingPartner, checked));
    for edited in [false, true] {
        if edited {
            ask(&mut a, 1, 2);
            ask(&mut a, 2, 2);
            a.pass(1_000);
        }
        assert_eq!(of(&a, 2, 1), waits(StateCheck::Unknown), "{edited}");
        assert_eq!(of(&a, 2, 2), waits(StateCheck::Done), "{edited}");
        assert_eq!([of(&a, 0, 1), of(&a, 0, 2)], [waits(StateCheck::Done); 2], "{edited}: it was here all along");
    }
}

/// The partner's answer is still to come from the others: this seat keeps its
/// share of the old key, which signs what tells the partner of the new one.
#[test]
fn a_share_stays_while_contacts_are_compared() {
    let rt = runtime();
    let _guard = rt.enter();
    let (mut a, mut b) = (Dao::new("Ada"), Dao::new("Ben"));
    a.pass(1_000);
    a.d.lossy = vec![2];
    connect(&mut a, &mut b);
    talk(&mut a, &mut b, 2);
    assert_eq!((contact_at(&a, 0).state, said_of(&a, 2)), (ContactState::Active, (ContactState::WaitingPartner, StateCheck::Done)), "no list since");
    renew(&mut a, 2);
    assert_eq!(a.d.slots(), vec![vec![(1, true), (2, true)]; 3]);
    a.d.lossy.clear();
    assert_eq!(watch(&mut a, 2_000).last(), Some(&(ContactState::Active, StateCheck::Done)));
    assert_eq!(a.d.slots(), vec![vec![(1, true), (2, true)]; 3], "the partner still needs it");
}

/// Nobody needs the old key, but no seat hears the lists of enough others: its
/// share holds nothing up, goes once they compared, and with the chain at once.
#[test]
fn an_unneeded_share_goes_once_compared() {
    let rt = runtime();
    let _guard = rt.enter();
    let mut a = Dao::new("Ada");
    a.d.mute = vec![0, 1, 2];
    a.d.reopen();
    renew(&mut a, 2);
    let held = |a: &Dao, gens: &[u32]| a.d.slots().iter().all(|s| s.iter().map(|(gen, _)| *gen).eq(gens.iter().copied()));
    assert!(held(&a, &[1, 2]), "{:?}", a.d.slots());
    assert_eq!((a.d.held(), a.d.waiting()), (vec![2; 3], vec![]));
    a.d.reopen();
    a.pass(60);
    assert!(held(&a, &[1, 2]), "over a restart too: {:?}", a.d.slots());
    renew(&mut a, 3);
    assert!(held(&a, &[2, 3]), "the chain names the first no more: {:?}", a.d.slots());
    // no link of it works any more
    a.d.now += 31 * 86_400;
    a.pass(1_000);
    assert!(held(&a, &[2, 3]), "nothing was compared: {:?}", a.d.slots());
    a.d.mute.clear();
    a.pass(1_000);
    // the new key got its first card only now
    let o = a.d.seats[0].0.dip.ext.open.as_ref().expect("open");
    let key = a.d.seats[0].0.dao.key().expect("a key").1.to_string();
    let since = crate::State::dip_key_since(o, &key).expect("a card");
    assert!(since.saturating_add(2_000) > a.d.now && held(&a, &[2, 3]), "{:?}", a.d.slots());
    a.d.now += 31 * 86_400;
    a.pass(1_000);
    assert!(held(&a, &[3]), "{:?}", a.d.slots());
    assert!(a.d.seats.iter().all(|(st, _)| st.dao.key().map(|(gen, _)| gen) == Some(3)));
}

/// Asked for in vain, the partner's answer proves nothing either: a seat that
/// knows of the contact keeps its share, and tells the partner like the others.
#[test]
fn a_share_outlives_an_answer_asked_for_in_vain() {
    let rt = runtime();
    let _guard = rt.enter();
    let (mut a, mut b) = (Dao::new("Ada"), Dao::new("Ben"));
    a.pass(1_000);
    a.d.lossy = vec![2];
    connect(&mut a, &mut b);
    talk(&mut a, &mut b, 6);
    assert_eq!((contact_at(&a, 0).state, contact_at(&a, 2).state), (ContactState::Active, ContactState::WaitingPartner));
    let seen = watch(&mut a, 8_000);
    assert_eq!(seen.last().map(|s| s.0), Some(ContactState::WaitingPartner));
    settles(&mut a, 2, ContactState::WaitingPartner);
    renew(&mut a, 2);
    a.pass(8_000);
    assert_eq!(a.d.slots(), vec![vec![(1, true), (2, true)]; 3]);
    a.d.lossy.clear();
    let seen = watch(&mut a, 7_000);
    ends_nothing(&seen);
    settles(&mut a, 2, ContactState::Active);
    settles(&mut a, 0, ContactState::Active);
}

/// What `seat` lists now.
fn list_of(d: &Dao, seat: usize) -> Vec<Vec<u8>> {
    let shelf = &d.d.seats[seat].0.dip.ext.open.as_ref().expect("open").shelf;
    molt_net::ext_frames::summary_frames(molt_core::ext_store::Book::Diplomacy, shelf.meta.gen, &shelf.rows()).expect("frames")
}

/// Ten seconds in which seat 2 hears of the others' chains and of nothing else.
fn still_heard(d: &mut Dao) {
    d.d.now += 10;
    let (now, st) = (d.d.now, &mut d.d.seats[2].0);
    for from in ["a", "b"] {
        crate::chain::membership_tests::heard(st, from, now, now);
        st.chain.head_reports += 1;
        st.chain.peer_head_n.insert(from.to_string(), st.chain.head_reports);
    }
    d.d.beat();
}

/// What the others said before the outage, once more.
#[test]
fn a_repeated_list_restores_no_certainty() {
    let rt = runtime();
    let _guard = rt.enter();
    for outage in [600, 5_000] {
        let (mut a, mut b) = connected();
        talk(&mut a, &mut b, 2);
        a.pass(1_000);
        assert_eq!(contact_at(&a, 2).checked, StateCheck::Done);
        let lists = [list_of(&a, 0), list_of(&a, 1)];
        a.d.away = vec![0, 1];
        a.d.seats[2].0.dao.deaf = true;
        watch(&mut a, outage);
        a.d.seats[2].0.dao.deaf = false;
        for _ in 0..20 {
            for (from, f) in ["a", "b"].iter().zip(&lists).flat_map(|(from, l)| l.iter().map(move |f| (from, f))) {
                a.d.seats[2].0.cmd_net_ext_frame(from, f).expect("ack");
            }
            still_heard(&mut a);
            assert_eq!(contact_at(&a, 2).checked, StateCheck::Running, "{outage}");
        }
        a.d.away.clear();
        assert_eq!(watch(&mut a, 1_000).last().map(|s| s.1), Some(StateCheck::Done));
    }
}

/// A synced store also waits for evidence, then fetches the missing record.
#[tokio::test(start_paused = true)]
async fn a_lone_claim_does_not_keep_a_record_away() {
    let (mut a, mut b) = connected();
    talk(&mut a, &mut b, 2);
    a.pass(1_000);
    let head = a.d.b.blocks.last().expect("tip").height;
    a.d.seats[2].0.note_peer_height("b", head + 3);
    say(&mut b, "Hello");
    a.d.lossy = vec![2];
    talk(&mut a, &mut b, 2);
    a.d.lossy.clear();
    let has = |a: &Dao| a.d.seats[2].0.dip.ext.open.as_ref().expect("open").shelf.index().all_messages().count();
    assert_eq!(has(&a), 0);
    tokio::time::advance(std::time::Duration::from_secs(20)).await;
    watch(&mut a, 1_000);
    assert_eq!(has(&a), 0, "time alone cannot release a fetch");
    let st = &mut a.d.seats[2].0;
    st.chain_heal_tick();
    let seq = st.chain.lock.outbox.iter().rev().find_map(|e| match e.body {
        molt_core::WorkspaceEvent::ChainRequest { turn: Some(molt_core::TurnFrame::Ask { .. }), .. } => Some(e.seq),
        _ => None,
    }).expect("request for the missing blocks");
    let reply = molt_core::WorkspaceEvent::ChainRequest {
        from_height: head + 2, known: st.known_heads(), held_final: None, final_by_link: false,
        turn: Some(molt_core::TurnFrame::Answer { asker: st.member(), seq, height: head + 1, sealing: false }),
    };
    crate::chain::test_support::wire(st, "a", 1, reply);
    assert!(!st.chain_behind());
    assert_eq!(st.chain_sync().ahead_peer, "b");
    let seen = watch(&mut a, 2_000);
    assert_eq!((has(&a), seen.last().map(|s| s.1)), (1, Some(StateCheck::Done)));
}

fn texts_at(d: &Dao, seat: usize) -> usize {
    d.d.seats[seat].0.dip.ext.open.as_ref().expect("open").shelf.index().all_messages().count()
}

/// Compared, and then a message is stored at the others alone.
fn one_behind() -> (Dao, Dao) {
    let (mut a, mut b) = connected();
    talk(&mut a, &mut b, 2);
    a.pass(1_000);
    assert_eq!(contact_at(&a, 2).checked, StateCheck::Done);
    say(&mut b, "Hello");
    a.d.lossy = vec![2];
    talk(&mut a, &mut b, 2);
    assert_eq!((texts_at(&a, 0), texts_at(&a, 2)), (1, 0));
    (a, b)
}

/// The others are heard, but no relay takes what this seat asks.
#[test]
fn a_question_nobody_got_is_not_asked_in_vain() {
    let rt = runtime();
    let _guard = rt.enter();
    let (mut a, _b) = one_behind();
    a.d.lossy.clear();
    a.d.mute = vec![2];
    let seen = watch(&mut a, 8_000);
    assert!(seen.iter().all(|s| s.1 == StateCheck::Running), "{seen:?}");
    a.d.mute.clear();
    let seen = watch(&mut a, 8_000);
    assert_eq!((texts_at(&a, 2), seen.last().map(|s| s.1)), (1, Some(StateCheck::Done)));
}

/// What comes while the disk takes nothing was not received.
#[test]
fn a_store_that_cannot_write_has_compared_nothing() {
    let rt = runtime();
    let _guard = rt.enter();
    let (mut a, _b) = one_behind();
    super::message_tests::disk(&a, 2, false);
    // its next number finds no disk
    a.pass(1_000);
    a.d.lossy.clear();
    let seen = watch(&mut a, 8_000);
    super::message_tests::disk(&a, 2, true);
    assert_eq!(texts_at(&a, 2), 0, "turned away");
    assert!(seen.iter().all(|s| s.1 == StateCheck::Running), "{seen:?}");
    a.pass(10);
    let first = contact_at(&a, 2).checked;
    assert!(first != StateCheck::Done || texts_at(&a, 2) == 1, "{first:?}");
    let seen = watch(&mut a, 8_000);
    assert_eq!((texts_at(&a, 2), seen.last().map(|s| s.1)), (1, Some(StateCheck::Done)));
}

/// An hour without a list, and then one from before the last.
#[test]
fn an_older_list_replaces_no_comparison() {
    let rt = runtime();
    let _guard = rt.enter();
    let (mut a, mut b) = connected();
    talk(&mut a, &mut b, 2);
    let old = list_of(&a, 0);
    a.pass(2_000);
    a.d.away = vec![0, 1];
    for _ in 0..370 {
        still_heard(&mut a);
    }
    assert_eq!(contact_at(&a, 2).checked, StateCheck::Done);
    for f in &old {
        a.d.seats[2].0.cmd_net_ext_frame("a", f).expect("ack");
    }
    still_heard(&mut a);
    assert_eq!(contact_at(&a, 2).checked, StateCheck::Running);
    a.d.away.clear();
    assert_eq!(watch(&mut a, 1_000).last().map(|s| s.1), Some(StateCheck::Done));
}

/// Right after a start nothing is compared yet, and it will be; a store that
/// does not open promises nothing.
#[test]
fn a_store_that_opens_soon_is_no_uncertain_contact() {
    use std::os::unix::fs::PermissionsExt;
    let rt = runtime();
    let _guard = rt.enter();
    let (mut a, _b) = connected();
    a.pass(1_000);
    a.d.reopen_seat(2);
    assert_eq!(contact_at(&a, 2).checked, StateCheck::Running, "before the first beat");
    assert_eq!(watch(&mut a, 2_000).last().map(|s| s.1), Some(StateCheck::Done));

    let dir = super::contact_tests::find(a.d.seats[2].1.path(), "diplomacy");
    let mode = |mode| std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(mode)).expect("mode");
    mode(0o000);
    a.d.reopen_seat(2);
    a.pass(20);
    let shut = contact_at(&a, 2).checked;
    mode(0o700);
    assert_eq!(shut, StateCheck::Unknown);
    assert_eq!(watch(&mut a, 6_000).last().map(|s| s.1), Some(StateCheck::Done), "tried again");
}
