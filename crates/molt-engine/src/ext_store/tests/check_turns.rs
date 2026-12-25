// SPDX-License-Identifier: GPL-3.0-or-later

//! What a late word, a finished wake, a failed write and a test may not do.

use molt_core::check::{CheckItem, CheckResult, CheckState};
use molt_core::{ChannelRef, Command, ProposalId};

use super::check::{body, chat, MARK};
use super::*;
use crate::check::runner::TRIES;
use crate::Caller;

const ABC: [&str; 3] = ["a", "b", "c"];

impl World {
    /// The text goes out in a run and stays out.
    fn out(&mut self) -> CheckItem {
        self.st("a").session.settings.consulate_check_command = "sleep 0.3".to_string();
        self.check_beat("a");
        self.next("a").expect("one")
    }

    fn run_ends(&mut self) {
        self.st("a").check.runner.await_idle();
        self.check_beat("a");
        self.now += 120;
        self.check_beat("a");
        self.now += 3_600;
        self.run(1);
    }

    fn test(&mut self) {
        self.st("a").ask(Caller::Seat, Command::TestCheck { command: None }).expect("taken");
    }

    /// The end of the last test.
    fn tested(&mut self) -> String {
        self.st("a").session.check_test.clone()
    }
}

#[test]
fn a_stopped_text_takes_no_late_word() {
    let mut w = World::new(&ABC);
    w.set_up("a");
    let id = w.marked("a", 1);
    w.run(3);
    let mut item = None;
    for _ in 0..TRIES {
        item = Some(w.out());
        w.run_ends();
    }
    let item = item.expect("one");
    let refused = body(w.submit_word("a", &item, CheckResult::Ok));
    assert_eq!(molt_core::check::refusal_code(&refused), Some("not_waiting"), "{refused}");
    assert_eq!(w.state_of("a", &id), CheckState::Failed);
    // a member asks again
    w.again("a", Caller::Window, &id).expect("asked");
    w.submit_word("a", &item, CheckResult::Ok).expect("it waits for a word again");
}

#[test]
fn the_last_try_counts_while_it_lasts() {
    let mut w = World::new(&ABC);
    w.set_up("a");
    let id = w.marked("a", 1);
    w.run(3);
    for _ in 1..TRIES {
        w.out();
        w.run_ends();
    }
    let item = w.out();
    w.submit_word("a", &item, CheckResult::Ok).expect("in time");
    assert_eq!(w.state_of("a", &id), CheckState::Ok);
    w.st("a").check.runner.await_idle();
}

/// Told while the check was off: its word later is no news.
#[test]
fn a_word_does_not_wake_for_what_the_agent_was_told_of() {
    let mut w = World::new(&ABC);
    w.arm("a", &["external"]);
    w.marked("a", 1);
    w.run(3);
    assert_eq!(w.wakes("a"), ["external"]);
    w.st("a").session.settings.consulate_check = true;
    w.set_up("a");
    w.check_beat("a");
    let item = w.next("a").expect("one");
    w.submit_word("a", &item, CheckResult::Ok).expect("taken");
    w.check_beat("a");
    assert!(w.wakes("a").is_empty());
}

/// How a wake ended is looked at before the next begins.
#[test]
fn a_wake_waits_for_the_end_of_the_last_one() {
    let mut w = World::new(&ABC);
    w.arm("a", &["external", "poked"]);
    w.st("a").wake.no_spawn = true;
    w.marked("a", 1);
    w.run(3);
    crate::wake::await_idle(w.st("a"));
    let st = w.st("a");
    st.wake.log.clear();
    st.wake_trigger("poked", "b");
    assert!(st.wake.log.is_empty(), "{:?}", st.wake.log);
    st.wake.no_spawn = false;
    st.wake_tick();
    assert_eq!(st.wake.log, ["poked"], "the failed one rests");
    w.now += 3_600;
    w.run(1);
    assert_eq!(w.wakes("a").last().map(String::as_str), Some("external"), "and is tried again");
}

#[test]
fn what_is_out_does_not_cost_a_client_its_turn() {
    let mut w = World::new(&ABC);
    w.set_up("a");
    let first: Vec<String> = (1..=4).map(|n| w.marked("a", n)).collect();
    w.run(3);
    for _ in 0..2 {
        w.next("a").expect("one of the first client");
    }
    w.next_client();
    for n in 11..=13 {
        w.marked("a", n);
    }
    w.run(3);
    let mut order = Vec::new();
    while let Some(item) = w.next("a") {
        order.push(first.contains(&item.id));
        if !first.contains(&item.id) {
            w.submit_word("a", &item, CheckResult::Ok).expect("taken");
        }
    }
    assert_eq!(order, [false, true, false, true, false]);
}

/// The writer took the count and could not write it.
#[test]
fn no_text_goes_out_while_the_count_cannot_be_written() {
    let mut w = World::new(&ABC);
    w.set_up("a");
    for n in 1..=3 {
        w.marked("a", n);
    }
    w.run(3);
    w.no_writes("a", true);
    assert!(w.next("a").is_some(), "nobody waits for the disk");
    let written = |w: &mut World| w.st("a").active.as_ref().map(|a| a.handle.__board_wakes_on_disk().is_ok());
    written(&mut w);
    assert_eq!((w.next("a"), w.checks("a")), (None, 0));
    assert_eq!(w.st("a").session.check_status, "count_unsaved");
    w.no_writes("a", false);
    w.check_beat("a");
    written(&mut w);
    w.check_beat("a");
    assert_ne!(w.st("a").session.check_status, "count_unsaved");
    assert!(w.next("a").is_some());
}

/// The switch and the limits let no client in.
#[test]
fn a_consulate_without_a_key_hides_no_old_discussion() {
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("runtime");
    let _guard = rt.enter();
    let mut b = Builder::new_with_features(&ABC, 2, &[BLOCK_V2_FEATURE], false);
    let (mut st, _tmp, _dir) = crate::tests::stored_chain_signer(&b, "a", &ABC);
    b.commit_org(1, "set_features", CONSULATE_FEATURE, &ABC[..2]);
    st.receive_block(b.blocks.last().expect("a block").clone());
    st.receive_block(b.commit(applied(2, json!({ "op": "mode", "rev": 1, "value": "paused", "off_rev": 0 })), &ABC[..2]));
    assert_eq!(st.chain.consulate.group.len(), 1);
    let id = molt_core::MessageId([1; 16]);
    let msg = molt_core::ChatMessage::text(id, "b", MARK, crate::now_secs()).with_channel(ChannelRef::Patch { id: ProposalId(50) });
    wire(&mut st, "b", 3_001, WorkspaceEvent::Chat(msg));
    let shown = |st: &mut State| {
        st.check_tick();
        body(st.ask(Caller::Seat, chat(None))).contains(MARK)
    };
    assert!(!shown(&mut st), "its card may come yet");
    st.retired.insert(50);
    assert!(shown(&mut st));
    (st.chain.catchup_from, st.chain.catchup_since) = (Some(1_000), st.presence_now());
    assert!(!shown(&mut st), "a key may be in what is still to come");
    st.chain.catchup_from = None;
    let key = ConsulateKey::draw().expect("random");
    st.receive_block(b.commit(applied(3, key_set(&key)), &ABC[..2]));
    assert!(!shown(&mut st));
    // revoked is not never
    st.receive_block(b.commit(applied(4, json!({ "op": "key_revoke", "key": key.id() })), &ABC[..2]));
    assert!(!shown(&mut st));
}

#[test]
fn a_test_waits_for_the_texts_and_a_minute() {
    let mut w = World::new(&ABC);
    w.set_up("a");
    w.marked("a", 1);
    w.run(3);
    w.test();
    w.check_beat("a");
    assert_eq!((w.st("a").check.runner.runs, w.tested().as_str()), (1, "waiting"), "the text first");
    assert_eq!(w.checks("a"), 1);
    assert_eq!(w.tested(), "exit 0");
    w.test();
    assert_eq!((w.checks("a"), w.tested().as_str()), (0, "waiting"));
    w.now += 59;
    // the text's own pause
    w.st("a").session.settings.consulate_check = false;
    assert_eq!(w.checks("a"), 0);
    w.now += 1;
    assert_eq!((w.checks("a"), w.tested().as_str()), (1, "exit 0"));
}

/// A checker beside the run took it just before the run ended.
#[test]
fn a_text_that_is_out_fails_by_its_own_time_alone() {
    let mut w = World::new(&ABC);
    w.set_up("a");
    let id = w.marked("a", 1);
    w.run(3);
    let item = w.out();
    w.st("a").check.runner.await_idle();
    w.check_beat("a");
    assert_eq!(w.state_of("a", &id), CheckState::Waiting);
    assert_eq!(w.checks("a"), 0, "it is still out");
    w.now += 119;
    w.check_beat("a");
    assert_eq!(w.state_of("a", &id), CheckState::Waiting);
    w.submit_word("a", &item, CheckResult::Ok).expect("in time");
    assert_eq!(w.state_of("a", &id), CheckState::Ok);
}

/// Nor does a run that asks for nothing speak for a text somebody else has.
#[test]
fn a_silent_run_says_nothing_about_what_is_out() {
    let mut w = World::new(&ABC);
    w.set_up("a");
    w.marked("a", 1);
    w.run(3);
    let item = w.next("a").expect("one");
    let two = w.marked("a", 2);
    w.run(3);
    assert_eq!(w.checks("a"), 1);
    assert_eq!((w.state_of("a", &item.id), w.state_of("a", &two)), (CheckState::Waiting, CheckState::Failed));
}

/// Overdue is overdue, also between two beats.
#[test]
fn a_word_after_the_last_tries_time_is_refused_without_a_beat() {
    let mut w = World::new(&ABC);
    w.set_up("a");
    w.marked("a", 1);
    w.run(3);
    for _ in 1..TRIES {
        w.out();
        w.run_ends();
    }
    let item = w.out();
    w.st("a").check.runner.await_idle();
    let late = w.now + 120;
    w.st("a").presence.clock_override = Some(late);
    let refused = body(w.submit_word("a", &item, CheckResult::Ok));
    assert_eq!(molt_core::check::refusal_code(&refused), Some("not_waiting"), "{refused}");
}

/// No word could be taken, so none is asked for.
#[test]
fn nothing_goes_out_while_the_store_cannot_be_written() {
    let mut w = World::new(&ABC);
    w.set_up("a");
    w.marked("a", 1);
    w.marked("a", 2);
    w.run(3);
    let item = w.next("a").expect("one");
    w.open("a").write_failed = true;
    assert_eq!((w.next("a"), w.checks("a")), (None, 0));
    let refused = body(w.submit_word("a", &item, CheckResult::Ok));
    assert!(refused.contains("not saved, try again") && molt_core::check::refusal_code(&refused).is_none(), "{refused}");
    // nor does its time count against the text
    w.now += 200;
    w.check_beat("a");
    w.open("a").write_failed = false;
    assert_eq!(w.state_of("a", &item.id), CheckState::Waiting);
    assert!(w.next("a").is_some());
    w.open("a").shelf.meta.synced = false;
    let refused = body(w.submit_word("a", &item, CheckResult::Ok));
    assert!(refused.contains("not saved, try again"), "{refused}");
    w.open("a").shelf.meta.synced = true;
    w.submit_word("a", &item, CheckResult::Ok).expect("taken");
}

/// The time of a failed store is nobody's, also when it is over sooner.
#[test]
fn an_outage_within_the_time_costs_no_try() {
    let mut w = World::new(&ABC);
    w.set_up("a");
    let id = w.marked("a", 1);
    w.run(3);
    let at = |w: &mut World, secs: u64| {
        w.now += secs;
        w.check_beat("a");
    };
    let item = w.next("a").expect("one");
    at(&mut w, 60);
    w.open("a").write_failed = true;
    assert!(w.submit_word("a", &item, CheckResult::Ok).is_err());
    at(&mut w, 59);
    w.open("a").write_failed = false;
    at(&mut w, 1);
    assert_eq!(w.state_of("a", &id), CheckState::Waiting);
    assert_eq!(w.next("a"), None, "the checker still has it");
    at(&mut w, 117);
    assert_eq!(w.state_of("a", &id), CheckState::Waiting);
    // from then on it counts again
    at(&mut w, 2);
    assert_eq!(w.state_of("a", &id), CheckState::Failed);
    w.submit_word("a", &item, CheckResult::Ok).expect("late, and not its last try");
}

/// Once the checker judges again, no text waits out its long rest.
#[test]
fn a_verdict_shortens_the_rest_of_what_failed_before() {
    let mut w = World::new(&ABC);
    w.set_up("a");
    let old = w.marked("a", 1);
    w.run(3);
    w.out();
    w.run_ends();
    w.out();
    w.st("a").check.runner.await_idle();
    w.check_beat("a");
    w.now += 120;
    w.check_beat("a");
    // it rests an hour from here
    let word = |w: &mut World, n: u32, result| {
        let id = w.marked("a", n);
        w.now += 100;
        w.run(1);
        let item = w.next("a").expect("the new one");
        assert_eq!(item.id, id);
        w.submit_word("a", &item, result).expect("taken");
    };
    word(&mut w, 2, CheckResult::Rejected);
    word(&mut w, 3, CheckResult::Ok);
    word(&mut w, 4, CheckResult::Ok);
    w.now += 90;
    w.run(1);
    assert_eq!(w.next("a"), None);
    w.now += 15;
    w.run(1);
    assert_eq!(w.next("a").map(|i| i.id).as_ref(), Some(&old), "300 s after the first verdict");
    w.now += 120;
    w.check_beat("a");
    assert!(w.st("a").check_stopped(&hash_of(&old)), "its tries still count");
}
