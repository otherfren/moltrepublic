// SPDX-License-Identifier: GPL-3.0-or-later

//! The check among several clients: whose text goes out next, and when a text
//! is given up.

use molt_core::check::{CheckResult, CheckState};
use molt_core::Command;

use super::check::{body, MARK, STRANGERS};
use super::*;
use crate::check::runner::{DAILY_MAX, TRIES};
use crate::Caller;

/// What one of two kinds of client may have.
const BUDGET_SHARE: u64 = DAILY_MAX / 2;

const ABC: [&str; 3] = ["a", "b", "c"];
const DAY: u64 = 86_400;

impl World {
    /// Another client's key; requests are made under it from now on.
    pub(super) fn next_client(&mut self) -> ConsulateKey {
        let key = ConsulateKey::draw().expect("random");
        self.commit(key_set(&key));
        self.run(3);
        std::mem::replace(&mut self.key, key)
    }

    pub(super) fn again(&mut self, name: &str, caller: Caller, id: &str) -> Result<Reply, molt_core::MoltError> {
        self.st(name).ask(caller, Command::CheckAgain { store: Book::Consulate, id: id.to_string(), beside: None })
    }

    /// The text goes out in a run of its own and gets no word.
    pub(super) fn wordless(&mut self, name: &str) -> Option<String> {
        self.st(name).session.settings.consulate_check_command = "sleep 0.1".to_string();
        let now = self.now;
        self.st(name).presence.clock_override = Some(now);
        self.st(name).check_tick();
        let id = self.next(name).map(|i| i.id);
        self.st(name).check.runner.await_idle();
        self.st(name).check_tick();
        self.now += 120;
        self.check_beat(name);
        self.st(name).check.runner.await_idle();
        id
    }
}

#[test]
fn the_clients_take_turns_however_many_texts_one_sends() {
    let mut w = World::new(&ABC);
    w.set_up("a");
    let many: Vec<String> = (1..=4).map(|n| w.marked("a", n)).collect();
    w.now += 5;
    w.next_client();
    let few: Vec<String> = (11..=12).map(|n| w.marked("a", n)).collect();
    w.run(3);
    let order: Vec<bool> = std::iter::from_fn(|| w.next("a")).map(|i| few.contains(&i.id)).collect();
    assert_eq!(order.len(), many.len() + few.len());
    assert_eq!(order.iter().take(4).filter(|f| **f).count(), 2, "{order:?}");
}

/// Also when each word comes before the next text is asked for.
#[test]
fn the_clients_take_turns_when_every_text_is_judged_at_once() {
    let mut w = World::new(&ABC);
    w.set_up("a");
    let first: Vec<String> = (1..=3).map(|n| w.marked("a", n)).collect();
    w.next_client();
    for n in 11..=13 {
        w.marked("a", n);
    }
    w.run(3);
    let mut order = Vec::new();
    while let Some(item) = w.next("a") {
        order.push(first.contains(&item.id));
        w.submit_word("a", &item, CheckResult::Ok).expect("taken");
    }
    assert!(order.len() == 6 && order.windows(2).all(|p| p[0] != p[1]), "{order:?}");
}

/// Its turn comes before the rest of what the other has waiting.
#[test]
fn a_late_client_is_next() {
    let mut w = World::new(&ABC);
    w.set_up("a");
    for n in 1..=4 {
        w.marked("a", n);
    }
    w.run(3);
    w.next("a").expect("one of the first client");
    w.next_client();
    let late = w.marked("a", 11);
    w.run(3);
    assert_eq!(w.next("a").map(|i| i.id), Some(late));
}

#[test]
fn one_client_of_several_gets_a_share_of_the_day() {
    let mut w = World::new(&ABC);
    w.set_up("a");
    let first = w.key.id().to_string();
    let mine = [w.marked("a", 1), w.marked("a", 2)];
    w.run(3);
    w.now = (w.now / DAY + 1) * DAY;
    w.run(3);
    let now = w.now;
    for _ in 0..BUDGET_SHARE {
        assert!(w.st("a").check_spend(now, &first));
    }
    assert!(w.next("a").is_some(), "alone it may have all of it");
    w.next_client();
    assert_eq!(w.next("a"), None, "not beside another");
    assert_eq!(w.checks("a"), 0, "nor does a run begin for it");
    let other = w.marked("a", 11);
    w.run(3);
    assert_eq!(w.next("a").map(|i| i.id), Some(other));
    w.reopen("a");
    assert_ne!(w.next("a").map(|i| mine.contains(&i.id)), Some(true), "over a restart too");
    w.now += DAY;
    w.run(1);
    assert!(w.next("a").is_some(), "a new day");
    const { assert!(BUDGET_SHARE < DAILY_MAX) };
}

#[test]
fn a_text_that_failed_three_times_waits_for_a_member() {
    let mut w = World::new(&ABC);
    w.set_up("a");
    let id = w.marked("a", 1);
    w.run(3);
    for n in 1..=TRIES {
        assert_eq!(w.wordless("a").as_ref(), Some(&id), "try {n}");
        assert_eq!(w.state_of("a", &id), CheckState::Failed);
        assert_eq!(w.rows("a", Caller::Seat, &id).remove(0).check_stopped, n == TRIES);
        w.now += 3_600;
        w.run(1);
    }
    w.now += 100_000;
    w.run(1);
    assert_eq!((w.next("a"), w.checks("a")), (None, 0));
    w.reopen("a");
    assert_eq!((w.next("a"), w.state_of("a", &id)), (None, CheckState::Failed), "over a restart too");
    // the next one is not held up by it
    let two = w.marked("a", 2);
    w.run(3);
    let item = w.next("a").expect("at once");
    assert_eq!(item.id, two);
    w.submit_word("a", &item, CheckResult::Ok).expect("taken");
    for caller in STRANGERS {
        let got = body(w.again("a", caller, &id));
        assert!(got.contains("only the window or the seat key") && !got.contains(MARK), "{caller:?} {got}");
    }
    assert_eq!(w.next("a"), None);
    w.again("a", Caller::Window, &id).expect("asked");
    assert_eq!(w.state_of("a", &id), CheckState::Waiting);
    assert_eq!(w.next("a").map(|i| i.id), Some(id));
}

#[test]
fn a_member_may_have_a_rejected_text_checked_again() {
    let mut w = World::new(&ABC);
    w.set_up("a");
    let (id, ok) = (w.marked("a", 1), w.marked("a", 2));
    w.run(3);
    for _ in 0..2 {
        let item = w.next("a").expect("one");
        let word = if item.id == id { CheckResult::Rejected } else { CheckResult::Ok };
        w.submit_word("a", &item, word).expect("taken");
    }
    assert!(w.again("a", Caller::Window, &ok).is_err(), "it passed");
    w.again("a", Caller::Window, &id).expect("asked");
    w.reopen("a");
    assert_eq!(w.state_of("a", &id), CheckState::Waiting);
    let item = w.next("a").expect("again");
    assert_eq!(item.id, id);
    w.submit_word("a", &item, CheckResult::Rejected).expect("taken");
    let payload = discard(&w, &id);
    w.commit(payload);
    w.run(3);
    assert!(w.again("a", Caller::Window, &id).is_err(), "closed");
    assert_eq!(w.state_of("a", &id), CheckState::Rejected);
}

/// The checker was at fault, not the text.
#[test]
fn another_checker_gets_what_the_last_one_failed_on() {
    let mut w = World::new(&ABC);
    w.set_up("a");
    let id = w.marked("a", 1);
    w.run(3);
    for _ in 0..TRIES {
        w.wordless("a");
        w.now += 3_600;
        w.run(1);
    }
    assert_eq!(w.next("a"), None);
    w.st("a").note_check_settings();
    w.st("a").session.settings.consulate_check_command = "other".to_string();
    w.st("a").note_check_settings();
    assert_eq!(w.next("a").map(|i| i.id), Some(id));
}
