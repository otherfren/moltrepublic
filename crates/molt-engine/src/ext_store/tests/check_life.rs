// SPDX-License-Identifier: GPL-3.0-or-later

//! The check over time: restarts, closed requests, runs and wakes.

use molt_core::check::{CheckResult, CheckState};
use molt_core::{ChannelRef, ChatMessage, Command, MessageId, ProposalId};

use super::check::{body, chat, receipted, MARK, OTHERS};
use super::*;
use crate::check::runner::DAILY_MAX;
use crate::Caller;

const ABC: [&str; 3] = ["a", "b", "c"];

impl World {
    /// Closed and opened again at once: only what is on the disk is left.
    pub(super) fn reopen(&mut self, name: &str) {
        let i = self.at(name);
        let ws = {
            let st = &mut self.seats[i].st;
            st.ext.open = None;
            st.check.reset_workspace();
            st.wake.reset_workspace();
            let handle = &st.active.as_ref().expect("active").handle;
            handle.__board_wakes_on_disk().expect("readable")
        };
        self.seats[i].st.wake.adopt_fired(ws);
        self.run(3);
    }

    fn no_writes(&self, name: &str, on: bool) {
        use std::os::unix::fs::PermissionsExt;
        let dir = self.seats[self.at(name)].dir.join("tmp");
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(if on { 0o500 } else { 0o700 })).expect("mode");
    }

    fn command(&mut self, name: &str, cmd: &str) {
        self.st(name).session.settings.consulate_check_command = cmd.to_string();
    }

    fn check_beat(&mut self, name: &str) {
        let now = self.now;
        let st = self.st(name);
        st.presence.clock_override = Some(now);
        st.check_tick();
    }
}

fn say(st: &mut State, n: u8, card: u64) -> MessageId {
    let id = MessageId([n; 16]);
    let msg = ChatMessage::text(id, "b", MARK, crate::now_secs()).with_channel(ChannelRef::Patch { id: ProposalId(card) });
    wire(st, "b", 3_000 + u64::from(n), WorkspaceEvent::Chat(msg));
    id
}

/// A seat behind the vote that opened the Consulate sees what is said on a
/// request's card before the card and before the vote.
#[test]
fn a_discussion_ahead_of_its_card_is_withheld_whatever_the_charter_says() {
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("runtime");
    let _guard = rt.enter();
    let mut b = Builder::new_with_features(&ABC, 2, &[BLOCK_V2_FEATURE], false);
    let (mut st, _tmp, _dir) = crate::tests::stored_chain_signer(&b, "a", &ABC);
    let (late, plain) = (say(&mut st, 1, 50), say(&mut st, 2, 51));
    for caller in OTHERS {
        let got = body(st.ask(caller, chat(None)));
        assert!(!got.contains(MARK) && got.contains("\"withheld\":true"), "{caller:?} {got}");
        st.ask(caller, Command::MarkRead { ids: vec![late, plain] }).expect("acks");
    }
    assert!(!receipted(&st, late) && !receipted(&st, plain));
    // its card makes it an ordinary one
    let name = json!({ "op": "set_name", "value": "x" });
    wire(&mut st, "b", 3_100, WorkspaceEvent::Proposed { id: ProposalId(51), surface: Surface::Organization, payload: name });
    let shown = |st: &mut State| body(st.ask(Caller::Seat, chat(None))).matches(MARK).count();
    assert_eq!(shown(&mut st), 1);
    // so does its end where no client was ever let in
    st.retired.insert(50);
    assert_eq!(shown(&mut st), 2);
    (st.chain.catchup_from, st.chain.catchup_since) = (Some(1_000), st.presence_now());
    assert_eq!(shown(&mut st), 1, "not while it is behind");
    st.chain.catchup_from = None;
    st.retired.clear();
    let key = ConsulateKey::draw().expect("random");
    b.commit_org(1, "set_features", CONSULATE_FEATURE, &ABC[..2]);
    st.receive_block(b.blocks.last().expect("a block").clone());
    st.receive_block(b.commit(applied(2, key_set(&key)), &ABC[..2]));
    let discard = json!({ "op": "discard", "request": "f".repeat(64), "key": key.id() });
    wire(&mut st, "b", 3_101, WorkspaceEvent::Proposed { id: ProposalId(50), surface: Surface::Consulate, payload: discard });
    assert!(st.proposals.contains_key(&50));
    assert_eq!(shown(&mut st), 1, "the request is not here");
    assert_eq!(body(st.ask(Caller::Window, chat(None))).matches(MARK).count(), 2);
    st.session.settings.consulate_check = false;
    assert_eq!(shown(&mut st), 2);
}

/// Nothing passes between the word and the end of the seat but its answer.
#[test]
fn every_word_is_on_the_disk_before_it_is_acknowledged() {
    let mut w = World::new(&ABC);
    w.set_up("a");
    for (n, word, then) in [(1, CheckResult::Ok, CheckState::Ok), (2, CheckResult::Rejected, CheckState::Rejected)] {
        let id = w.marked("a", n);
        w.run(3);
        let item = w.next("a").expect("one");
        w.submit_word("a", &item, word).expect("taken");
        w.reopen("a");
        assert_eq!(w.state_of("a", &id), then);
    }
    let id = w.rows("a", Caller::Window, "").into_iter().find(|r| r.check == Some(CheckState::Rejected)).expect("one").id;
    w.release("a", Caller::Window, &id).expect("released");
    w.reopen("a");
    assert_eq!(w.state_of("a", &id), CheckState::Released);
}

#[test]
fn a_word_that_cannot_be_kept_is_refused_and_opens_nothing() {
    let mut w = World::new(&ABC);
    w.arm("a", &["external"]);
    w.st("a").session.settings.consulate_check = true;
    w.set_up("a");
    let id = w.marked("a", 1);
    w.run(3);
    let item = w.next("a").expect("one");
    w.no_writes("a", true);
    assert!(w.submit_word("a", &item, CheckResult::Ok).is_err());
    assert_eq!(w.state_of("a", &id), CheckState::Waiting);
    assert!(w.wakes("a").is_empty());
    w.no_writes("a", false);
    w.run(2);
    w.submit_word("a", &item, CheckResult::Ok).expect("taken");
    assert_eq!(w.state_of("a", &id), CheckState::Ok);
    assert_eq!(w.wakes("a"), ["external"]);
}

#[test]
fn a_late_word_counts_only_while_the_request_waits_for_one() {
    let mut w = World::new(&ABC);
    w.set_up("a");
    let (closed, open) = (w.marked("a", 1), w.marked("a", 2));
    w.run(3);
    let (x, y) = (w.next("a").expect("one"), w.next("a").expect("two"));
    let (x, y) = if x.id == closed { (x, y) } else { (y, x) };
    let payload = discard(&w, &closed);
    w.commit(payload);
    // no beat between the block and the word
    assert!(w.submit_word("a", &x, CheckResult::Ok).is_err());
    w.run(3);
    assert!(w.submit_word("a", &x, CheckResult::Ok).is_err());
    assert_eq!(w.state_of("a", &closed), CheckState::NotChecked);

    w.st("a").session.settings.consulate_check = false;
    assert!(w.submit_word("a", &y, CheckResult::Ok).is_err(), "switched off");
    w.st("a").session.settings.consulate_check = true;
    w.open("a").shelf.meta.synced = false;
    assert!(w.submit_word("a", &y, CheckResult::Ok).is_err(), "not caught up");
    w.open("a").shelf.meta.synced = true;
    assert_eq!(w.state_of("a", &open), CheckState::Waiting);
    w.submit_word("a", &y, CheckResult::Rejected).expect("taken");
    let payload = discard(&w, &open);
    w.commit(payload);
    w.run(3);
    w.release("a", Caller::Window, &open).expect("a member may read up on a closed one");
}

/// Whether process `pid` still runs.
fn runs(pid: &str) -> bool {
    let stat = std::fs::read_to_string(format!("/proc/{}/stat", pid.trim())).unwrap_or_default();
    !stat.is_empty() && !stat.contains(") Z ")
}

fn eventually(what: &str, mut ok: impl FnMut() -> bool) {
    let until = Instant::now() + Duration::from_secs(10);
    while !ok() {
        assert!(Instant::now() < until, "{what}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn nothing_a_run_started_outlives_it() {
    let mut w = World::new(&ABC);
    w.set_up("a");
    w.marked("a", 1);
    w.run(3);
    let tmp = tempfile::tempdir().expect("tmp");
    let file = tmp.path().join("pid");
    let pid = || std::fs::read_to_string(&file).unwrap_or_default();
    // it ends by itself and leaves one behind
    w.command("a", &format!("sleep 60 & echo $! > {}", file.display()));
    w.check_beat("a");
    w.st("a").check.runner.await_idle();
    assert!(!pid().is_empty() && !runs(&pid()), "left behind");
    w.check_beat("a");
    // its workspace is left
    std::fs::remove_file(&file).expect("gone");
    w.command("a", &format!("sleep 60 & echo $! > {}; wait", file.display()));
    w.now += 10_000;
    w.check_beat("a");
    eventually("it began", || pid().ends_with('\n'));
    assert!(runs(&pid()));
    w.st("a").check.reset_workspace();
    eventually("it ends", || !runs(&pid()));
    w.st("a").check.runner.await_idle();
}

/// The old run asks on after the switch: it gets nothing of what waits now.
#[test]
fn a_run_of_the_workspace_before_gets_no_text() {
    let mut w = World::new(&ABC);
    w.set_up("a");
    let id = w.marked("a", 1);
    w.run(3);
    w.command("a", "sleep 60");
    w.check_beat("a");
    w.st("a").check.reset_workspace();
    w.st("a").check.runner.await_idle();
    // as long as its process is there
    w.st("a").check.runner.set_running(true);
    assert_eq!(w.next("a"), None);
    w.st("a").check.runner.set_running(false);
    assert_eq!(w.next("a").map(|i| i.id), Some(id));
}

/// Nor does a session that showed its key before the switch.
#[test]
fn the_checkers_key_counts_for_the_workspace_it_was_shown_in() {
    let mut w = World::new(&ABC);
    w.set_up("a");
    w.st("a").session.settings.mcp_read_token = "r".repeat(32);
    let by = |st: &State, key: &str| crate::Admission::new(&key.repeat(32), st.net_scope);
    let st = w.st("a");
    let (check, seat, read) = (by(st, "k"), by(st, "s"), by(st, "r"));
    let all = [(Caller::Checker, &check), (Caller::Seat, &seat), (Caller::Read, &read)];
    for (caller, by) in all {
        assert!(st.still_admits(caller, Some(by)), "{caller:?}");
    }
    assert!(!st.still_admits(Caller::Seat, Some(&check)) && !st.still_admits(Caller::Checker, Some(&seat)));
    st.net_scope += 1;
    assert_eq!(all.map(|(caller, by)| st.still_admits(caller, Some(by))), [false, true, true]);
    st.session.settings.mcp_token.clear();
    assert!(!st.still_admits(Caller::Seat, Some(&crate::Admission::new("", 0))), "no key is no key");
}

/// It bounds what the model reads, so a text counts and a run does not.
#[test]
fn the_daily_cap_counts_texts_handed_out_and_is_on_the_disk_first() {
    let mut w = World::new(&ABC);
    w.set_up("a");
    for n in 1..=3 {
        w.marked("a", n);
    }
    w.run(3);
    w.now = (w.now / 86_400 + 1) * 86_400;
    w.run(3);
    assert_eq!(w.checks("a"), 1);
    assert!(w.st("a").wake.check_budget == Default::default(), "a run that took none costs none");
    w.now += 10_000;
    w.run(1);
    assert!(w.next("a").is_some());
    for _ in 2..DAILY_MAX {
        let now = w.now;
        let st = w.st("a");
        st.wake.check_budget = st.wake.check_budget.spend(now);
    }
    assert!(w.next("a").is_some(), "the last of the day");
    assert!(w.next("a").is_none());
    w.reopen("a");
    assert!(w.next("a").is_none(), "over a restart too");
    assert_eq!(w.checks("a"), 0);
    w.now += 86_400;
    w.run(1);
    assert!(w.next("a").is_some(), "a new day");
}

#[test]
fn a_text_whose_count_cannot_be_saved_stays_here() {
    let mut w = World::new(&ABC);
    w.set_up("a");
    let id = w.marked("a", 1);
    w.run(3);
    // nobody to write it
    let active = w.st("a").active.take();
    let now = w.now;
    assert!(!w.st("a").check_spend(now) && w.next("a").is_none());
    assert!(w.st("a").wake.check_budget == Default::default());
    w.st("a").active = active;
    assert_eq!(w.next("a").map(|i| i.id), Some(id));
}

/// A whole index of this build, as v0.2.0 would write it back: without what
/// it does not know, each root at the reserve this build gave it or at its
/// own, smaller one.
#[test]
fn an_index_v0_2_0_wrote_back_opens_with_every_request() {
    let mut w = World::new(&ABC);
    w.set_up("a");
    let ids = [w.marked("a", 1), w.marked("a", 2)];
    w.run(3);
    let item = w.next("a").expect("one");
    w.submit_word("a", &item, CheckResult::Ok).expect("taken");
    let handle = |w: &mut World| w.st("a").active.as_ref().expect("active").handle.clone();
    let loaded = handle(&mut w).load_ext_blocking(BOOK).expect("readable");
    let mut index = loaded.index.expect("an index");
    if let Ok(to) = std::env::var("MOLT_INDEX_OUT") {
        std::fs::write(to, &index.body).expect("written for the old reader");
    }
    let mut saved: Value = serde_json::from_slice(&index.body).expect("json");
    let roots = saved["roots"].as_array_mut().expect("roots");
    assert_eq!(roots.iter().filter(|r| !r["life"]["check"].is_null()).count(), 1);
    for r in roots.iter_mut() {
        r["life"].as_object_mut().expect("a life").remove("check");
        r["reserve"] = (r["reserve"].as_u64().expect("a reserve") - 139).into();
    }
    index.body = serde_json::to_vec(&saved).expect("json");
    w.st("a").ext.open = None;
    let change = ExtChange { put: vec![], index, drop: vec![] };
    handle(&mut w).apply_ext_blocking(BOOK, change).expect("written");
    w.run(3);
    for id in &ids {
        assert_eq!(w.state_of("a", id), CheckState::Waiting);
    }
    w.pass_secs(130);
    let item = w.next("a").expect("asked again");
    w.submit_word("a", &item, CheckResult::Rejected).expect("taken");
    w.reopen("a");
    assert_eq!(w.state_of("a", &item.id), CheckState::Rejected);
}

/// Fresh traffic does not bring a failing text back before its time.
#[test]
fn a_failed_text_rests_for_the_checker_too() {
    let mut w = World::new(&ABC);
    w.set_up("a");
    let one = w.marked("a", 1);
    w.run(3);
    assert_eq!(w.checks("a"), 1);
    assert_eq!(w.state_of("a", &one), CheckState::Failed);
    w.now += 60;
    assert_eq!(w.checks("a"), 1);
    // its pause is 120 s now
    w.st("a").check.runner.retry_now();
    let two = w.marked("a", 2);
    w.run(3);
    let item = w.next("a").expect("the new one");
    assert_eq!(item.id, two);
    w.submit_word("a", &item, CheckResult::Ok).expect("taken");
    assert_eq!(w.next("a"), None);
    w.now += 120;
    w.run(1);
    assert_eq!(w.next("a").map(|i| i.id), Some(one));
}

/// A checker without a door is not set up, and costs nothing.
#[test]
fn no_seat_key_no_endpoint_no_run() {
    let mut w = World::new(&ABC);
    w.set_up("a");
    w.st("a").session.settings.mcp_token.clear();
    let id = w.marked("a", 1);
    w.run(3);
    assert_eq!(w.checks("a"), 0);
    assert_eq!(w.state_of("a", &id), CheckState::NotSetUp);
}

/// A message that follows up an unchecked request is no vote yet.
#[test]
fn a_vote_on_a_message_waits_for_the_request_it_is_about() {
    let mut w = World::new(&ABC);
    w.arm("a", &["vote_pending"]);
    w.st("a").session.settings.consulate_check = true;
    w.set_up("a");
    let id = w.marked("a", 1);
    w.run(3);
    let (about, free) = (w.write_about("b", 1, Some(&id)), w.write("b", 2));
    let vote = |w: &World, id: &str| json!({ "op": "message", "id": id, "key": w.key.id() });
    // the card comes before the message itself
    let card = vote(&w, &about);
    w.propose("b", &card);
    assert!(w.wakes("a").is_empty() && w.st("a").read_actions().is_empty());
    w.run(3);
    w.check_beat("a");
    assert!(w.wakes("a").is_empty() && w.st("a").read_actions().is_empty(), "its request waits");
    let card = vote(&w, &free);
    w.propose("b", &card);
    assert_eq!(w.wakes("a"), ["vote_pending"], "one about nothing is an ordinary vote");
    assert_eq!(w.st("a").read_actions().len(), 1);
    let item = w.next("a").expect("one");
    w.submit_word("a", &item, CheckResult::Ok).expect("taken");
    w.check_beat("a");
    assert_eq!(w.wakes("a"), ["vote_pending"]);
    assert_eq!(w.st("a").read_actions().len(), 2);
    w.check_beat("a");
    assert!(w.wakes("a").is_empty(), "once");
}

/// OK came while another wake ran, and the seat ended before the next.
#[test]
fn a_wake_owed_for_a_passed_text_outlives_the_seat() {
    let mut w = World::new(&ABC);
    w.arm("a", &["external"]);
    w.st("a").session.settings.consulate_check = true;
    w.set_up("a");
    w.marked("a", 1);
    w.run(3);
    let item = w.next("a").expect("one");
    w.st("a").wake.set_running(true);
    w.submit_word("a", &item, CheckResult::Ok).expect("taken");
    w.st("a").wake.set_running(false);
    w.reopen("a");
    w.check_beat("a");
    assert_eq!(w.wakes("a"), ["external"]);
    w.run(3);
    w.reopen("a");
    w.check_beat("a");
    assert!(w.wakes("a").is_empty(), "told once");
}
