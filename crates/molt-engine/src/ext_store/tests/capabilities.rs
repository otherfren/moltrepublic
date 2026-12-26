// SPDX-License-Identifier: GPL-3.0-or-later

//! What a client is told of this node's check, against what an agent of the
//! node really gets.

use molt_core::check::CheckResult;
use molt_core::consulate::client::{ExternalAsk, ExternalCode as Code};
use molt_core::Command;

use super::check::{body, chat, thread, MARK, OTHERS};
use super::messages::send;
use super::*;
use crate::Caller;

const ABC: [&str; 3] = ["a", "b", "c"];

/// The body both projects agreed on.
fn example(name: &str) -> Value {
    let all: Value = serde_json::from_str(include_str!("../../../../molt-core/tests/capabilities.json")).expect("json");
    let one = all["examples"].as_array().expect("examples").iter().find(|e| e["name"] == name).expect("an example");
    one["body"].clone()
}

impl World {
    /// The report but for `files`, which two of the shared examples have.
    fn report(&mut self) -> Value {
        let mut body = self.call("a", ExternalAsk::Capabilities).expect("a report").body();
        assert!(body.as_object_mut().expect("an object").remove("files").is_some());
        body
    }

    fn last_run(&mut self) -> Value {
        self.report()["text_precheck"]["last_observed_run"].clone()
    }

    fn set(&mut self, edit: impl FnOnce(&mut molt_core::SessionSettings)) {
        edit(&mut self.st("a").session.settings);
        self.st("a").note_check_settings();
    }

    /// One run of `cmd`, which asks for a text if `asks`.
    fn one_run(&mut self, cmd: &str, asks: bool) -> Option<molt_core::check::CheckItem> {
        self.set(|s| s.consulate_check_command = cmd.to_string());
        self.check_beat("a");
        let item = if asks { self.next("a") } else { None };
        self.st("a").check.runner.await_idle();
        item
    }
}

/// The report and the read gate cannot come apart: while it says `withheld`,
/// no caller but the window sees a text that did not pass, by any read.
#[test]
fn the_report_says_what_an_agent_gets() {
    let mut w = World::serving(&ABC);
    let id = w.marked("a", 1);
    w.run(3);
    w.say(1, thread(&id), MARK);
    let reads = [
        Command::ConsulateRead { id: id.clone() },
        Command::ConsulateList { query: molt_core::consulate::view::ListQuery::default() },
        chat(None),
        chat(Some(thread(&id))),
    ];
    for on in [true, false, true] {
        for set_up in [false, true] {
            w.set_up("a");
            w.set(|s| {
                s.consulate_check = on;
                if !set_up {
                    s.consulate_check_command.clear();
                }
            });
            let told = w.report()["text_precheck"].clone();
            assert_eq!((&told["withholding_enforced"], &told["configured"]), (&json!(on), &json!(set_up)));
            for (cmd, caller) in reads.iter().flat_map(|c| OTHERS.map(|o| (c, o))) {
                let shown = body(w.st("a").ask(caller, cmd.clone())).contains(MARK);
                assert_eq!(told["withholding_enforced"], json!(!shown), "{caller:?} {cmd:?}");
            }
        }
    }
    // one text that passed opens no other
    let item = w.next("a").expect("the text");
    w.submit_word("a", &item, CheckResult::Ok).expect("taken");
    let two = w.marked("a", 2);
    w.run(1);
    assert_eq!(w.report()["text_precheck"]["withholding_enforced"], true);
    assert!(!body(w.st("a").ask(Caller::Seat, Command::ConsulateRead { id: two })).contains(MARK));
}

#[test]
fn each_state_is_the_example_both_projects_test() {
    let mut w = World::serving(&ABC);
    assert_eq!(w.report(), example("checker missing"));
    w.set_up("a");
    assert_eq!(w.report(), example("no run seen yet"));
    let _ = w.marked("a", 1);
    w.run(1);
    w.one_run("exit 3", false);
    w.check_beat("a");
    assert_eq!(w.report(), example("model unavailable"));
    let item = w.one_run("sleep 0.1", true).expect("the text");
    w.submit_word("a", &item, CheckResult::Rejected).expect("taken");
    assert_eq!(w.report(), example("protection active"));
    w.commit(mode(1, "paused", 0));
    w.heads(&ABC);
    assert_eq!(w.report(), example("paused"));
    w.set(|s| s.consulate_check = false);
    w.commit(mode(2, "on", 0));
    w.heads(&ABC);
    assert_eq!(w.report(), example("check switched off"));
    w.set(|s| (s.consulate_check, s.consulate_check_command) = (true, String::new()));
    let _ = w.marked("a", 3);
    w.run(1);
    let item = w.next("a").expect("a text");
    w.submit_word("a", &item, CheckResult::Ok).expect("taken");
    assert_eq!(w.report(), example("a checker that connects by itself"));
    w.commit(mode(3, "off", 3));
    assert_eq!(super::life::code(w.call("a", ExternalAsk::Capabilities)), Code::NotSynced);
    w.heads(&ABC);
    let off = w.call("a", ExternalAsk::Capabilities).expect_err("switched off");
    assert_eq!(serde_json::to_value(off).expect("json"), example("switched off by the DAO"));
}

#[test]
fn files_read_as_in_the_examples() {
    use molt_core::ext_store::EXT_FILES_CAP;
    let mut w = World::serving(&ABC);
    let told = |w: &mut World| w.call("a", ExternalAsk::Capabilities).expect("a report").body();
    assert_eq!(told(&mut w), example("files not taken"));
    for n in ABC {
        w.declare(n, &[EXT_FILES_CAP]);
    }
    w.commit(json!({ "op": "settings", "rev": 1, "retention_secs": RETENTION,
        "limits": { "open": 50, "bytes": 5_000_000, "per_min": 50, "per_hour": 100, "polls_per_min": 500 } }));
    w.heads(&ABC);
    assert_eq!(told(&mut w), example("files taken"));
}

/// Each part that is missing reads as in the list: not set up.
#[test]
fn configured_is_what_the_list_calls_set_up() {
    let mut w = World::serving(&ABC);
    let id = w.marked("a", 1);
    w.run(1);
    type Edit = fn(&mut molt_core::SessionSettings);
    let gaps: [Edit; 4] = [
        |s| s.mcp_token.clear(),
        |s| s.mcp_check_token.clear(),
        |s| s.consulate_check_command = " ".into(),
        |s| s.mcp_check_token.clone_from(&s.mcp_token),
    ];
    for gap in gaps {
        w.set_up("a");
        assert_eq!(w.report()["text_precheck"]["configured"], true);
        assert_eq!(w.state_of("a", &id), molt_core::check::CheckState::Waiting);
        w.set(gap);
        assert_eq!(w.report()["text_precheck"]["configured"], false);
        assert_eq!(w.state_of("a", &id), molt_core::check::CheckState::NotSetUp);
    }
    w.set_up("a");
    w.st("a").mcp_ports.store(0, std::sync::atomic::Ordering::SeqCst);
    assert_eq!(w.report()["text_precheck"]["configured"], false);
}

#[test]
fn the_last_run_is_only_what_was_seen_of_this_checker() {
    let mut w = World::serving(&ABC);
    w.set_up("a");
    w.set(|_| {});
    let _ = w.marked("a", 1);
    w.run(1);
    // it took the text and gave no word
    w.one_run("sleep 0.1", true).expect("the text");
    assert_eq!(w.last_run(), "unknown", "it runs");
    w.check_beat("a");
    assert_eq!(w.last_run(), "unavailable");
    // another command is another checker
    w.set(|s| s.consulate_check_command = "sleep 0.2".into());
    assert_eq!(w.last_run(), "unknown");
    w.set(|s| s.consulate_check_command = "sleep 0.1".into());
    w.check_beat("a");
    let item = w.next("a").expect("the text");
    w.submit_word("a", &item, CheckResult::Ok).expect("taken");
    w.st("a").check.runner.await_idle();
    w.check_beat("a");
    assert_eq!(w.last_run(), "ok");
    // one that asks when nothing is due shows nothing of the model
    w.set(|s| s.consulate_check_command = "sleep 0.3".into());
    let gone = w.marked("a", 2);
    w.run(1);
    w.check_beat("a");
    let discard = json!({ "op": "discard", "request": gone, "key": w.key.id() });
    w.commit(discard);
    w.heads(&ABC);
    assert_eq!(w.next("a"), None);
    w.st("a").check.runner.await_idle();
    w.check_beat("a");
    assert_eq!(w.last_run(), "unknown");
    // it belongs to the DAO that was open
    let _ = w.marked("a", 3);
    w.run(1);
    w.set(|s| s.consulate_check_command = "sleep 0.1".into());
    let item = w.next("a").expect("the text");
    w.submit_word("a", &item, CheckResult::Ok).expect("taken");
    assert_eq!(w.last_run(), "ok");
    w.st("a").check.reset_workspace();
    assert_eq!(w.last_run(), "unknown");
}

/// A checker that connects by itself has no run whose end could be seen.
#[test]
fn a_checker_that_connects_by_itself_is_seen_by_its_words() {
    let mut w = World::serving(&ABC);
    w.set_up("a");
    let _ = (w.marked("a", 1), w.marked("a", 2));
    w.run(1);
    let one = w.next("a").expect("a text");
    w.submit_word("a", &one, CheckResult::Rejected).expect("taken");
    assert_eq!(w.last_run(), "ok");
    w.next("a").expect("the other");
    w.now += 130;
    w.check_beat("a");
    assert_eq!(w.last_run(), "unavailable");
}

/// A word is one of the run its text went to, whatever runs meanwhile.
#[test]
fn a_test_is_not_met_by_a_word_on_a_real_text() {
    for (tried, then) in [("sleep 0.3", "unavailable"), ("sleep 0.4", "ok")] {
        let mut w = World::serving(&ABC);
        w.set_up("a");
        w.set(|_| {});
        let _ = w.marked("a", 1);
        w.run(1);
        let item = w.one_run("sleep 0.3", true).expect("the text");
        w.check_beat("a");
        assert_eq!(w.last_run(), "unavailable");
        w.now += 70;
        w.st("a").ask(Caller::Window, Command::TestCheck { command: Some(tried.into()) }).expect("asked");
        w.check_beat("a");
        assert!(w.st("a").check.runner.is_test());
        w.submit_word("a", &item, CheckResult::Ok).expect("taken");
        assert_eq!(w.last_run(), "ok");
        w.st("a").check.runner.await_idle();
        w.check_beat("a");
        assert_eq!(w.last_run(), then, "{tried}");
    }
}

/// One that is taken after its time counts, unless the checker was changed.
#[test]
fn a_late_word_is_seen() {
    for changed in [false, true] {
        let mut w = World::serving(&ABC);
        w.set_up("a");
        w.set(|_| {});
        let id = w.marked("a", 1);
        w.run(1);
        let item = w.next("a").expect("the text");
        w.now += 130;
        w.check_beat("a");
        assert_eq!(w.last_run(), "unavailable");
        if changed {
            w.set(|s| s.consulate_check_command = "sleep 0.1".into());
        }
        w.submit_word("a", &item, CheckResult::Ok).expect("taken");
        assert_eq!(w.state_of("a", &id), molt_core::check::CheckState::Ok);
        assert_eq!(w.last_run(), if changed { "unknown" } else { "ok" });
    }
}

/// A word counts for the opening and the run its text went to: one from an
/// opening before says nothing of either.
#[test]
fn a_word_of_another_opening_is_no_sign_of_this_checker() {
    let mut w = World::serving(&ABC);
    w.set_up("a");
    w.set(|_| {});
    let id = w.marked("a", 1);
    w.run(1);
    let old = w.next("a").expect("the text");
    w.st("a").check.reset_workspace();
    w.set_up("a");
    let new = w.next("a").expect("the text again");
    assert_ne!(old.digest, new.digest);
    assert!(w.submit_word("a", &old, CheckResult::Ok).is_err());
    assert_eq!(w.last_run(), "unknown");
    w.now += 130;
    w.check_beat("a");
    assert_eq!(w.last_run(), "unavailable");
    assert!(w.submit_word("a", &old, CheckResult::Ok).is_err());
    assert_eq!(w.last_run(), "unavailable");
    w.submit_word("a", &new, CheckResult::Ok).expect("late, and its own");
    assert_eq!((w.last_run(), w.state_of("a", &id)), (json!("ok"), molt_core::check::CheckState::Ok));
}

#[test]
fn a_test_counts_for_the_command_that_is_set() {
    let mut w = World::serving(&ABC);
    w.set_up("a");
    let test = |w: &mut World, command: Option<&str>, word: Option<CheckResult>| {
        w.now += 100;
        w.st("a").ask(Caller::Window, Command::TestCheck { command: command.map(str::to_string) }).expect("asked");
        w.check_beat("a");
        if let Some(word) = word {
            let sample = w.next("a").expect("the sample");
            w.submit_word("a", &sample, word).expect("taken");
        }
        w.st("a").check.runner.await_idle();
        w.check_beat("a");
        w.last_run()
    };
    w.set(|s| s.consulate_check_command = "sleep 0.1".into());
    assert_eq!(test(&mut w, Some("sleep 0.2"), Some(CheckResult::Ok)), "unknown", "another command");
    assert_eq!(test(&mut w, Some("exit 1"), None), "unknown");
    assert_eq!(test(&mut w, None, Some(CheckResult::Ok)), "ok");
    assert_eq!(test(&mut w, Some("exit 1"), None), "ok");
    assert_eq!(test(&mut w, None, None), "unavailable");
}

/// It counts as a poll, makes no request and takes nothing off the queue.
#[test]
fn a_report_is_a_poll_and_changes_nothing() {
    let mut w = World::serving(&ABC);
    w.take_in("a", "one");
    let note = w.write("a", 1);
    w.run(6);
    w.commit(send(&w, &note));
    w.heads(&ABC);
    w.run(1);
    let before = w.call("a", ExternalAsk::Queue).expect("a queue").body();
    assert!(before.to_string().contains(&note), "{before}");
    let rows = w.rows("a", Caller::Window, "").len();
    let mut left = 0;
    while w.call("a", ExternalAsk::Capabilities).is_ok() {
        left += 1;
    }
    assert_eq!(left, 59, "with the queue read before");
    for ask in [ExternalAsk::Capabilities, ExternalAsk::Queue] {
        assert_eq!(super::life::code(w.call("a", ask)), Code::RateLimited);
    }
    w.run(61);
    assert_eq!((w.call("a", ExternalAsk::Queue).expect("a queue").body(), w.rows("a", Caller::Window, "").len()), (before, rows));
}
