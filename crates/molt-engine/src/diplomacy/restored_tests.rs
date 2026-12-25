// SPDX-License-Identifier: GPL-3.0-or-later

//! What a seat on a new device says of the partners before it knows what the
//! others know.

use molt_core::diplomacy::{ContactState, ContactView, StateCheck};
use molt_core::Reply;

use super::contact_tests::{connected, Dao};
use super::drive_tests::runtime;
use super::message_tests::talk;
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

/// The share of the key before went with the old device, not by a branch
/// choice: the other seats still tell the partner of the new key.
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
        } else {
            renew(&mut a, 2);
            a.d.new_device(2);
        }
        let mut seen = watch(&mut a, 300);
        a.d.reopen();
        seen.extend(watch(&mut a, 300));
        ends_nothing(&seen);
        let of = |i: usize| (contact_at(&a, i).state, contact_at(&a, i).knows_old_key);
        assert_eq!((of(2), of(0)), ((ContactState::Active, true), (ContactState::Active, true)), "{restored_first}: {seen:?}");

        talk(&mut a, &mut b, 2);
        verify(&mut b);
        talk(&mut a, &mut b, 6);
        assert_eq!((contact_at(&a, 2).state, contact_at(&a, 2).knows_old_key), (ContactState::Active, false));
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
    let seen = watch(&mut a, 900);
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
    assert_eq!(watch(&mut a, 1_000).last(), Some(&(ContactState::WaitingPartner, StateCheck::Unknown)));
}
