// SPDX-License-Identifier: GPL-3.0-or-later

//! The check's own file: when a word counts, what outlives the seat, and
//! that the store knows nothing of it.

use molt_core::check::{CheckItem, CheckResult, CheckState};
use molt_core::{ChannelRef, ChatMessage, Command, MessageId, MoltError};
use tokio::sync::oneshot;

use super::check::{body, chat, thread, MARK, OTHERS};
use super::*;
use crate::Caller;

const ABC: [&str; 3] = ["a", "b", "c"];
const DAY: u64 = 86_400;

impl World {
    fn handle(&mut self, name: &str) -> molt_storage::StorageHandle {
        self.st(name).active.as_ref().expect("active").handle.clone()
    }

    /// Gives a command and does not wait for its answer.
    fn give(&mut self, name: &str, caller: Caller, cmd: Command) -> oneshot::Receiver<Result<Reply, MoltError>> {
        let (tx, rx) = oneshot::channel();
        let st = self.st(name);
        st.deferred_reply = Some(tx);
        st.caller = caller;
        let r = st.dispatch(cmd);
        st.caller = Caller::Internal;
        if let Some(tx) = st.deferred_reply.take() {
            tx.send(r).expect("nobody waits");
        }
        rx
    }

    fn word(i: &CheckItem, result: CheckResult) -> Command {
        Command::CheckSubmit { store: i.store, id: i.id.clone(), digest: i.digest.clone(), result }
    }

    pub(super) fn one(&mut self) -> (String, CheckItem) {
        self.set_up("a");
        let id = self.marked("a", 1);
        self.run(3);
        let item = self.next("a").expect("one");
        (id, item)
    }

    /// Seat `a` knows of no vote on a client.
    fn without_key_vote(&mut self) {
        let st = self.st("a");
        st.chain.consulate.group.retain(|(_, p)| p["op"] != "key_set");
        st.proposals.retain(|_, p| p.payload["op"] != "key_set");
    }

    fn woken(&mut self) {
        self.arm("a", &["external"]);
        self.st("a").session.settings.consulate_check = true;
    }
}

/// Nothing may be deleted that the disk does not know of: what quotes it could
/// not be told afterwards.
#[test]
fn a_deletion_waits_until_its_note_is_written() {
    let mut w = World::new(&ABC);
    w.set_up("a");
    // the checks file alone cannot be written
    let file = w.seats[w.at("a")].dir.join("consulate").join("checks.state");
    let _ = std::fs::remove_file(&file);
    std::fs::create_dir_all(file.join("in-the-way")).expect("dir");
    let id = w.marked("a", 1);
    let cancel = w.cancel(&id, "a");
    w.st("a").ext_put_local(vec![cancel]).expect("kept");
    w.run(6);
    w.skip(super::RETENTION + 10);
    for _ in 0..3 {
        w.check_beat("a");
        w.run(1);
    }
    assert!(w.life("b", &id).is_none() && w.life("a", &id).is_some(), "it waits here alone");
    std::fs::remove_dir_all(&file).expect("free");
    for _ in 0..3 {
        w.check_beat("a");
        w.run(1);
    }
    assert!(w.life("a", &id).is_none());
}

/// A file that cannot be read, or that a backup does not bring, says nothing
/// of what went: every vote on a client there was may quote it.
#[test]
fn a_damaged_or_missing_file_opens_no_discussion() {
    let shown = |w: &mut World, text: &str| OTHERS.map(|c| body(w.st("a").ask(c, chat(None))).contains(text));
    let (all, none) = (OTHERS.map(|_| true), OTHERS.map(|_| false));
    for missing in [false, true] {
        let mut w = World::new(&ABC);
        w.set_up("a");
        w.marked("a", 1);
        w.run(3);
        w.card("a", 70, &json!({ "op": "key_revoke", "key": w.key.id() }));
        w.say(1, ChannelRef::Patch { id: molt_core::ProposalId(70) }, MARK);
        let read = if missing { Ok(None) } else { Err(molt_storage::StorageError::Corrupt("checks file".to_string())) };
        w.st("a").check_adopt(read);
        let item = w.next("a").expect("the text");
        w.submit_word("a", &item, CheckResult::Ok).expect("taken");
        assert_eq!(shown(&mut w, MARK), none, "missing: {missing}");
        w.check_beat("a");
        assert_eq!(shown(&mut w, MARK), none, "missing: {missing}");
        w.reopen("a");
        w.check_beat("a");
        assert_eq!(shown(&mut w, MARK), none, "missing: {missing}");
        w.card("a", 71, &json!({ "op": "key_revoke", "key": w.key.id() }));
        w.say(2, ChannelRef::Patch { id: molt_core::ProposalId(71) }, "said-later");
        assert_eq!(shown(&mut w, "said-later"), all, "missing: {missing}");
    }
}

/// The discussion is here and its card is not yet.
#[test]
fn a_missing_file_opens_no_discussion_ahead_of_its_card() {
    let mut w = World::new(&ABC);
    w.set_up("a");
    w.marked("a", 1);
    w.run(3);
    w.without_key_vote();
    w.say(1, ChannelRef::Patch { id: molt_core::ProposalId(70) }, MARK);
    w.st("a").check_adopt(Ok(None));
    let item = w.next("a").expect("the text");
    w.submit_word("a", &item, CheckResult::Ok).expect("taken");
    w.card("a", 70, &json!({ "op": "key_revoke", "key": w.key.id() }));
    for _ in 0..2 {
        assert_eq!(OTHERS.map(|c| body(w.st("a").ask(c, chat(None))).contains(MARK)), OTHERS.map(|_| false));
        w.check_beat("a");
    }
}

/// Nothing was said of a client: there is nothing to lose.
#[test]
fn a_missing_file_changes_nothing_where_nobody_was_voted_on() {
    let mut w = World::new(&ABC);
    w.set_up("a");
    w.without_key_vote();
    w.card("a", 60, &mode(9, "off", 1));
    w.say(1, ChannelRef::Patch { id: molt_core::ProposalId(60) }, "of-the-switch");
    w.say(2, ChannelRef::Group, "to-all");
    w.st("a").check_adopt(Ok(None));
    assert!(!w.st("a").check.file.kept.lost_any);
    w.card("a", 70, &json!({ "op": "key_revoke", "key": w.key.id() }));
    w.say(3, ChannelRef::Patch { id: molt_core::ProposalId(70) }, "of-the-client");
    for caller in OTHERS {
        let got = body(w.st("a").ask(caller, chat(None)));
        assert!(["of-the-switch", "to-all", "of-the-client"].iter().all(|t| got.contains(t)), "{got}");
    }
}

/// A republic without Consulate and Diplomacy, whatever is said there.
#[test]
fn a_missing_file_is_none_where_no_text_ever_came() {
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("runtime");
    let _guard = rt.enter();
    let b = Builder::new_with_features(&ABC, 2, &[BLOCK_V2_FEATURE], false);
    let (mut st, _tmp, _dir) = crate::tests::stored_chain_signer(&b, "a", &ABC);
    let said = ChatMessage::text(MessageId([1; 16]), "b", "text", 1).with_channel(ChannelRef::Patch { id: molt_core::ProposalId(50) });
    wire(&mut st, "b", 3_001, WorkspaceEvent::Chat(said));
    st.check_adopt(Ok(None));
    assert!(!st.check.file.kept.lost_any);
}

/// The new file is in place: a restart will read it, so it is no refusal.
#[test]
fn a_word_whose_file_did_not_sync_counts_as_a_restart_will_see_it() {
    let mut w = World::new(&ABC);
    let (id, item) = w.one();
    w.st("a").check_flush();
    w.handle("a").__fail_next_sync();
    w.submit_word("a", &item, CheckResult::Ok).expect("it stands");
    assert_eq!(w.state_of("a", &id), CheckState::Ok);
    w.reopen("a");
    assert_eq!(w.state_of("a", &id), CheckState::Ok);
}

#[test]
fn a_word_counts_for_nobody_before_it_is_written_and_holds_nothing_up() {
    let mut w = World::new(&ABC);
    w.woken();
    let (id, item) = w.one();
    w.st("a").check_flush();
    let held = w.handle("a").__hold_writer();
    let mut answer = w.give("a", Caller::Checker, World::word(&item, CheckResult::Ok));
    // the actor goes on
    assert!(answer.try_recv().is_err(), "not on the disk, not acknowledged");
    w.check_beat("a");
    let row = w.rows("a", Caller::Seat, "").remove(0);
    assert_eq!((row.check, row.withheld), (Some(CheckState::Waiting), true));
    assert!(w.wakes("a").is_empty());
    for (caller, cmd) in [
        (Caller::Checker, World::word(&item, CheckResult::Rejected)),
        (Caller::Checker, World::word(&item, CheckResult::Ok)),
    ] {
        let got = w.give("a", caller, cmd).try_recv().expect("at once");
        assert!(body(got).contains("being saved"), "one at a time");
    }
    assert_eq!(w.next("a"), None, "nor does it go out again");
    drop(held);
    w.st("a").check_settle(true);
    assert!(answer.try_recv().expect("an answer").is_ok());
    assert_eq!(w.state_of("a", &id), CheckState::Ok);
    assert_eq!(w.wakes("a"), ["external"]);
}

/// The writer took it and failed later.
#[test]
fn a_write_that_fails_after_it_was_accepted_is_a_refusal() {
    let mut w = World::new(&ABC);
    w.woken();
    let (id, item) = w.one();
    w.st("a").check_flush();
    let held = w.handle("a").__hold_writer();
    let mut answer = w.give("a", Caller::Checker, World::word(&item, CheckResult::Ok));
    w.no_writes("a", true);
    drop(held);
    w.st("a").check_settle(true);
    assert!(body(answer.try_recv().expect("an answer")).contains("not saved"));
    assert_eq!(w.state_of("a", &id), CheckState::Waiting);
    w.no_writes("a", false);
    w.reopen("a");
    assert_eq!(w.state_of("a", &id), CheckState::Waiting);
    assert!(w.wakes("a").is_empty());
}

#[test]
fn a_word_on_its_way_outlives_an_immediate_close() {
    let mut w = World::new(&ABC);
    w.woken();
    let (id, item) = w.one();
    let held = w.handle("a").__hold_writer();
    let mut answer = w.give("a", Caller::Checker, World::word(&item, CheckResult::Ok));
    assert!(answer.try_recv().is_err());
    drop(held);
    w.st("a").check_flush();
    assert!(answer.try_recv().expect("answered by the close").is_ok());
    assert!(w.st("a").wake.log.is_empty(), "nobody is woken for a workspace that closes");
    w.reopen("a");
    assert_eq!(w.state_of("a", &id), CheckState::Ok);
    w.check_beat("a");
    assert_eq!(w.wakes("a"), ["external"], "but afterwards");
}

/// Its process never began: the wake is still owed.
#[test]
fn a_wake_that_never_began_is_tried_again() {
    let mut w = World::new(&ABC);
    w.woken();
    w.st("a").session.settings.wake_external_daily_max = 100;
    let (_, item) = w.one();
    w.st("a").wake.no_spawn = true;
    w.submit_word("a", &item, CheckResult::Ok).expect("taken");
    assert_eq!(w.wakes("a"), ["external"]);
    w.check_beat("a");
    assert!(w.wakes("a").is_empty(), "not at once");
    w.st("a").check_flush();
    w.reopen("a");
    w.st("a").wake.no_spawn = false;
    w.now += DAY;
    w.run(1);
    w.check_beat("a");
    assert_eq!(w.wakes("a"), ["external"]);
    w.now += DAY;
    w.run(1);
    w.check_beat("a");
    assert!(w.wakes("a").is_empty(), "that one did");
}

/// Nor does the wake for a request get lost where no check keeps note of it.
#[test]
fn a_wake_that_never_began_is_tried_again_without_the_check() {
    let mut w = World::new(&ABC);
    w.arm("a", &["external"]);
    w.st("a").wake.no_spawn = true;
    w.marked("a", 1);
    w.run(3);
    assert_eq!(w.wakes("a"), ["external"]);
    w.st("a").wake.no_spawn = false;
    w.now += 3_600;
    w.run(1);
    assert_eq!(w.wakes("a"), ["external"]);
    w.now += 3_600;
    w.run(1);
    assert!(w.wakes("a").is_empty(), "that one began");
}

/// The command went while the wake was waiting and came back later.
#[test]
fn a_wake_owed_waits_for_a_command() {
    let mut w = World::new(&ABC);
    w.woken();
    let (_, item) = w.one();
    w.st("a").wake.set_running(true);
    w.submit_word("a", &item, CheckResult::Ok).expect("taken");
    let cmd = std::mem::take(&mut w.st("a").session.settings.poke_wake_command);
    w.st("a").wake.set_running(false);
    w.check_beat("a");
    assert!(w.wakes("a").is_empty());
    w.st("a").session.settings.poke_wake_command = cmd;
    w.check_beat("a");
    assert_eq!(w.wakes("a"), ["external"]);
}

#[test]
fn a_count_that_does_not_read_is_not_none() {
    let mut w = World::new(&ABC);
    let (id, _) = w.one();
    let i = w.at("a");
    w.handle("a").__board_wakes_on_disk().expect("written");
    std::fs::write(w.seats[i].dir.join("board_wakes.json"), b"damaged").expect("damaged");
    w.reopen("a");
    assert_eq!((w.next("a"), w.checks("a")), (None, 0));
    assert_eq!(w.st("a").session.check_status, "count_unreadable");
    // written again since, and still the same day
    w.st("a").save_fired();
    w.reopen("a");
    assert_eq!(w.next("a"), None);
    w.now += DAY;
    w.run(1);
    assert_eq!(w.next("a").map(|i| i.id), Some(id));
}

/// Only what the switch really opened, and each once.
#[test]
fn the_switch_wakes_for_what_it_opens_and_not_twice() {
    let mut w = World::new(&ABC);
    w.woken();
    let (_, item) = w.one();
    w.submit_word("a", &item, CheckResult::Ok).expect("taken");
    assert_eq!(w.wakes("a"), ["external"]);
    let switch = |w: &mut World, on: bool| {
        w.now += 10_000;
        w.run(1);
        w.st("a").session.settings.consulate_check = on;
        w.check_beat("a");
        w.wakes("a")
    };
    assert!(switch(&mut w, false).is_empty(), "it was readable before");
    assert!(switch(&mut w, true).is_empty());
    w.marked("a", 2);
    w.run(3);
    // the store is not ready at the switch
    w.now += 10_000;
    w.run(1);
    w.open("a").shelf.meta.synced = false;
    w.st("a").session.settings.consulate_check = false;
    w.check_beat("a");
    assert!(w.wakes("a").is_empty());
    w.open("a").shelf.meta.synced = true;
    w.check_beat("a");
    assert_eq!(w.wakes("a"), ["external"]);
    for on in [true, false, true, false] {
        assert!(switch(&mut w, on).is_empty(), "told already");
    }
}

/// Whoever took it, a text is out once.
#[test]
fn a_text_another_checker_has_is_not_given_to_the_run() {
    let mut w = World::new(&ABC);
    let (id, _) = w.one();
    assert_eq!(w.checks("a"), 0, "nothing for a run to do");
    w.st("a").session.settings.consulate_check_command = "sleep 0.3".to_string();
    let two = w.marked("a", 2);
    w.run(3);
    w.check_beat("a");
    assert_eq!(w.st("a").check.runner.runs, 1);
    assert_eq!(w.next("a").map(|i| i.id), Some(two));
    assert_eq!(w.next("a"), None);
    w.st("a").check.runner.await_idle();
    // the other never answered: that is a failure of its own
    w.now += 200;
    w.run(1);
    w.check_beat("a");
    assert_eq!(w.state_of("a", &id), CheckState::Failed);
}

#[test]
fn a_failed_text_stays_releasable_when_closed_and_over_a_restart() {
    let mut w = World::new(&ABC);
    w.set_up("a");
    // the checker takes one and is silent; the next time it does not even ask
    for (n, asks) in [(1, true), (2, false)] {
        let id = w.marked("a", n);
        w.run(3);
        w.now += 4_000;
        w.run(1);
        if asks {
            assert_eq!(w.wordless("a").as_ref(), Some(&id));
        } else {
            w.st("a").session.settings.consulate_check_command = "true".to_string();
            assert_eq!(w.checks("a"), 1);
        }
        assert_eq!(w.state_of("a", &id), CheckState::Failed);
        let payload = discard(&w, &id);
        w.commit(payload);
        w.run(3);
        w.reopen("a");
        assert_eq!(w.state_of("a", &id), CheckState::Failed);
        w.release("a", Caller::Window, &id).expect("a member may");
        assert_eq!(w.state_of("a", &id), CheckState::Released);
    }
}

/// An agent that skips over it would never see it as unread.
#[test]
fn the_read_cursor_does_not_pass_a_withheld_discussion() {
    let mut w = World::new(&ABC);
    let (id, item) = w.one();
    let said = w.say(1, thread(&id), MARK);
    let mark = |up_to: String| Command::MarkChannelRead { read_mark: None, channel: thread(&id), up_to };
    for caller in OTHERS {
        for up_to in [String::new(), said.to_string()] {
            assert!(body(w.st("a").ask(caller, mark(up_to))).contains("withheld"), "{caller:?}");
        }
    }
    w.submit_word("a", &item, CheckResult::Ok).expect("taken");
    let unread = || Command::ReadState { surface: Surface::Chat, channel: None, view: Some("unread".to_string()) };
    let got = w.st("a").ask(Caller::Seat, unread()).expect("a read");
    assert!(body(Ok(got)).contains(MARK), "still unread");
    w.st("a").ask(Caller::Seat, mark(String::new())).expect("now it may");
    let got = w.st("a").ask(Caller::Seat, unread()).expect("a read");
    assert!(!body(Ok(got)).contains(MARK));
}

#[test]
fn a_topic_that_looks_like_a_request_is_ordinary_where_none_ever_came() {
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("runtime");
    let _guard = rt.enter();
    let mut b = Builder::new_with_features(&ABC, 2, &[BLOCK_V2_FEATURE], false);
    let (mut st, _tmp, _dir) = crate::tests::stored_chain_signer(&b, "a", &ABC);
    let msg = molt_core::ChatMessage::text(molt_core::MessageId([1; 16]), "b", MARK, crate::now_secs())
        .with_channel(ChannelRef::Topic { name: format!("request:{}", "f".repeat(32)) });
    wire(&mut st, "b", 3_001, WorkspaceEvent::Chat(msg));
    let seen = |st: &mut State| {
        let got = st.ask(Caller::Seat, chat(None)).expect("a read");
        body(Ok(got)).contains(MARK)
    };
    assert!(seen(&mut st));
    // behind the others the vote may still come
    (st.chain.catchup_from, st.chain.catchup_since) = (Some(1_000), st.presence_now());
    assert!(!seen(&mut st));
    st.chain.catchup_from = None;
    assert!(seen(&mut st));
    b.commit_org(1, "set_features", CONSULATE_FEATURE, &ABC[..2]);
    st.receive_block(b.blocks.last().expect("a block").clone());
    assert!(!seen(&mut st), "now it is a request's");
}

/// A change of branch takes the vote back, not that there was a key.
#[test]
fn a_retired_card_stays_unknown_once_there_was_a_key() {
    let mut w = World::new(&ABC);
    w.check_beat("a");
    let st = w.st("a");
    assert!(st.check.file.kept.keyed);
    st.retired.insert(50);
    st.chain.consulate.group.clear();
    assert!(st.withholds_channel(&ChannelRef::Patch { id: molt_core::ProposalId(50) }));
}

/// Admission and its count are v0.2.0's: the check costs the store nothing.
#[test]
fn the_index_takes_what_v0_2_0_took() {
    const { assert!(<Life as super::super::shelf::RootLife>::LONGEST == 457) };
    let mut w = World::new(&ABC);
    let life = serde_json::to_value(Life::default()).expect("json");
    let mut names: Vec<&str> = life.as_object().expect("a life").keys().map(String::as_str).collect();
    names.sort_unstable();
    assert_eq!(names, ["acked", "caught", "closed", "decided", "late", "let_out", "missed", "released", "revised", "since", "version", "waited"]);
    let (_, item) = w.one();
    w.run(6);
    let before = (w.open("a").shelf.meters(), w.open("b").shelf.meters());
    assert_eq!(before.0, before.1);
    w.submit_word("a", &item, CheckResult::Rejected).expect("taken");
    w.release("a", Caller::Window, &item.id).expect("released");
    w.run(3);
    assert_eq!((w.open("a").shelf.meters(), w.open("b").shelf.meters()), before);
    let index = w.handle("a").load_ext_blocking(BOOK).expect("readable").index.expect("an index");
    assert!(!String::from_utf8_lossy(&index.body).contains(&item.digest));
}

/// The same traffic up to the last free byte, on a seat that checks and one
/// that does not.
#[test]
fn a_full_index_refuses_the_same_with_and_without_the_check() {
    let mut w = World::new(&ABC);
    w.set_up("a");
    w.st("c").session.settings.consulate_check = false;
    let seats = size::seats_of(3, "n");
    // up to the limit, and then a little less
    let mut most = u64::MAX;
    for name in ["b", "a", "c"] {
        let shelf = &mut w.open(name).shelf;
        let mut n = 0;
        for payer in ["c", "a", "b"] {
            while n < most {
                if let Err(what) = size::laden(shelf, n, payer, &seats, 1) {
                    assert_eq!(what, "index");
                    break;
                }
                n += 1;
            }
        }
        if name == "b" {
            most = n - 5;
        }
    }
    let (mut taken, mut refused, mut costs) = (0, 0, std::collections::BTreeSet::new());
    for n in 0..40 {
        let r = w.request(&format!("{n:03}"), "text");
        let id = r.id.clone();
        let records = [ExtRecord::Request(r), w.intake(&id, "b", w.now, 0)];
        let before = w.open("c").shelf.total().index;
        for name in ["a", "c"] {
            w.send("b", name, &records);
        }
        let held = [w.life("a", &id).is_some(), w.life("c", &id).is_some()];
        assert_eq!(held[0], held[1], "request {n}");
        if held[0] {
            taken += 1;
            costs.insert(w.open("c").shelf.total().index - before);
            let judged = crate::check::kept::Judged { digest: "f".repeat(64), word: crate::check::kept::Word::Rejected, at: w.now };
            let text = crate::check::kept::Text { judged: Some(judged), tried: 3, failed: true, owed: true, told: true, unseen: false, refused: false, no_text: false };
            w.st("a").check.file.kept.texts.insert(id, text);
        } else {
            refused += 1;
        }
        assert_eq!(w.open("a").shelf.total(), w.open("c").shelf.total());
    }
    assert!(taken > 0 && refused > 0, "{taken} taken, {refused} refused");
    assert_eq!(costs.len(), 1, "{costs:?}");
}

/// The shell began, the command did not.
#[test]
fn a_command_that_is_not_there_told_nobody() {
    let mut w = World::new(&ABC);
    w.woken();
    w.st("a").session.settings.wake_external_daily_max = 100;
    let (_, item) = w.one();
    w.st("a").session.settings.poke_wake_command = "/nonexistent/agent".to_string();
    w.submit_word("a", &item, CheckResult::Ok).expect("taken");
    assert_eq!(w.wakes("a"), ["external"]);
    assert_eq!(w.st("a").session.wake_last, "exit 127");
    w.reopen("a");
    w.st("a").session.settings.poke_wake_command = "false".to_string();
    w.now += DAY;
    w.run(1);
    w.check_beat("a");
    assert_eq!(w.wakes("a"), ["external"], "still owed");
    w.now += DAY;
    w.run(1);
    w.check_beat("a");
    assert!(w.wakes("a").is_empty(), "that one ran, however it ended");
}

/// The command was put right while the workspace was closed.
#[test]
fn another_checker_at_opening_starts_afresh() {
    let mut w = World::new(&ABC);
    w.set_up("a");
    let id = w.marked("a", 1);
    w.run(3);
    for _ in 0..crate::check::runner::TRIES {
        assert_eq!(w.wordless("a").as_ref(), Some(&id));
        w.now += 3_600;
        w.run(1);
    }
    w.check_beat("a");
    w.st("a").check_flush();
    w.reopen("a");
    assert_eq!(w.next("a"), None, "the same one");
    let file = w.handle("a").__ext_checks_on_disk(BOOK).expect("read").expect("a file");
    let file = String::from_utf8(file).expect("text");
    let s = &w.st("a").session.settings;
    assert!(file.contains("\"checker\":\""));
    let bare = molt_core::ext_store::sha256_hex(s.mcp_check_token.as_bytes());
    assert!(!file.contains(&s.mcp_check_token) && !file.contains(&s.consulate_check_command) && !file.contains(&bare));
    w.st("a").session.settings.mcp_check_token = "n".repeat(32);
    w.reopen("a");
    assert_eq!(w.next("a").map(|i| i.id), Some(id));
}

/// What is said of a request goes with it, from the disk too.
#[test]
fn a_word_goes_with_its_request() {
    let mut w = World::new(&ABC);
    let (id, item) = w.one();
    w.submit_word("a", &item, CheckResult::Ok).expect("taken");
    let known = |w: &mut World| {
        let file = w.handle("a").__ext_checks_on_disk(BOOK).expect("read").expect("a file");
        String::from_utf8(file).expect("text").contains(&id)
    };
    // nothing of the word itself is left to do
    w.check_beat("a");
    w.st("a").check_flush();
    assert!(known(&mut w));
    let payload = discard(&w, &id);
    w.commit(payload);
    w.run(3);
    w.finalize();
    w.pass_secs(400);
    w.skip(RETENTION + 10);
    w.run(10);
    w.check_beat("a");
    w.st("a").check_flush();
    assert!(!known(&mut w), "nothing else was changed");
    // one that went while the seat was away
    w.st("a").check.file.edit(|k| {
        k.texts.insert(id.clone(), crate::check::kept::Text::default());
    });
    w.st("a").check_flush();
    assert!(known(&mut w));
    w.reopen("a");
    w.check_beat("a");
    w.st("a").check_flush();
    assert!(!known(&mut w));
}
