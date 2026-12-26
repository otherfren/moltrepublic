// SPDX-License-Identifier: GPL-3.0-or-later

//! What an agent is shown of a customer's words before and after the check.

use molt_core::check::{CheckItem, CheckResult, CheckState};
use molt_core::consulate::desk::CustomerView;
use molt_core::wake::WakeAction;
use molt_core::{ChannelRef, Command, ProposalId, Reply as Told};

use super::bridge::Bridge;
use super::*;
use crate::check::runner::DAILY_MAX;
use crate::check::Caller;
use crate::ext_store::tests::check::body;

const MARK: &str = "zebra-marker";

impl Town {
    /// a has a checker and its agent is woken.
    pub(super) fn checked() -> (Self, Bridge) {
        let (mut t, b) = Town::served();
        t.w.arm("a", &["external"]);
        t.w.set_up("a");
        t.w.st("a").session.settings.consulate_check = true;
        t.live(2);
        assert!(t.judge(CheckResult::Ok).is_empty() && t.w.wakes("a").is_empty());
        (t, b)
    }

    /// The checker says `word` to all that waits at a.
    pub(super) fn judge(&mut self, word: CheckResult) -> Vec<CheckItem> {
        let mut all = Vec::new();
        while let Some(i) = self.w.next("a") {
            self.w.submit_word("a", &i, word).expect("taken");
            all.push(i);
        }
        self.live(1);
        all
    }

    pub(super) fn calls_itself(&mut self, b: &Bridge, name: &str) {
        let (at_ms, customer) = (self.w.now * 1_000, person(1));
        let c = Contact { bot: BOT.into(), customer, context: x("1"), at_ms, reachable: true, name: x(name), username: Some(x("handle")), home: None };
        b.contact(self.st("a"), c).expect("kept");
        self.live(1);
    }

    pub(super) fn wrote(&mut self, b: &Bridge, m: u32, text: &str) -> String {
        let e = b.event(1, 1, m, text);
        let id = e.id();
        b.events(self.st("a"), vec![e]).expect("told");
        self.live(2);
        id
    }

    pub(super) fn seen(&mut self, by: Caller) -> CustomerView {
        let ask = Command::ConsulateCustomer { customer: person(1) };
        let Ok(Told::ConsulateCustomer(v)) = self.w.st("a").ask(by, ask) else { panic!("a customer") };
        *v
    }

    /// What the agent of a reads of customer 1, as text.
    fn read(&mut self) -> String {
        let ask = Command::ConsulateCustomer { customer: person(1) };
        body(self.w.st("a").ask(Caller::Seat, ask))
    }

    fn listed(&mut self) -> Vec<String> {
        let all = self.w.st("a").read_actions();
        let messages = all.into_iter().filter_map(|a| if let WakeAction::Request { request, customer: Some(_), .. } = a { Some(request) } else { None });
        messages.collect()
    }
}

/// A message is listed, wakes and is read once it passed; the checker gets the
/// text and nothing of who wrote it.
#[test]
fn a_message_reaches_an_agent_once_it_passed() {
    let (mut t, b) = Town::checked();
    let id = t.wrote(&b, 1, MARK);
    assert!(t.listed().is_empty() && t.w.wakes("a").is_empty() && !t.read().contains(MARK));
    let row = t.seen(Caller::Seat).events.remove(0).contents.remove(0);
    assert_eq!((row.checked.check, row.checked.withheld), (Some(CheckState::Waiting), true));
    assert!(!t.seen(Caller::Window).events[0].contents[0].checked.withheld, "the window reads it");
    let got = t.judge(CheckResult::Ok);
    assert_eq!(got.len(), 1);
    assert_eq!((got[0].store, &got[0].id, got[0].text.as_ref().map(|t| t.0.as_str())), (Book::Bots, &row.digest, Some(MARK)));
    assert!(got[0].json.is_none());
    assert_eq!((t.listed(), t.w.wakes("a")), (vec![id], vec!["external".to_string()]));
    assert!(t.read().contains(MARK));
}

/// What was refused stays shut until a member lets it through, and wakes
/// nobody.
#[test]
fn a_refused_message_waits_for_a_release() {
    let (mut t, b) = Town::checked();
    let id = t.wrote(&b, 1, MARK);
    let item = t.judge(CheckResult::Rejected).remove(0);
    assert!(t.listed().is_empty() && t.w.wakes("a").is_empty() && !t.read().contains(MARK));
    assert_eq!(t.seen(Caller::Seat).events[0].contents[0].checked.check, Some(CheckState::Rejected));
    let release = Command::CheckRelease { store: Book::Bots, id: item.id, beside: None };
    t.w.st("a").ask(Caller::Seat, release).expect("let through");
    t.live(1);
    assert_eq!(t.listed(), [id]);
    assert!(t.read().contains(MARK));
}

/// A second content under the same id takes a word of its own, and until then
/// the message waits as a whole.
#[test]
fn another_content_is_checked_for_itself() {
    let (mut t, b) = Town::checked();
    let id = t.wrote(&b, 1, "hello");
    t.judge(CheckResult::Ok);
    assert_eq!(t.wrote(&b, 1, MARK), id);
    assert!(t.listed().is_empty() && !t.read().contains(MARK));
    let v = t.seen(Caller::Seat);
    let shut: Vec<bool> = v.events[0].contents.iter().map(|c| c.checked.withheld).collect();
    assert_eq!(shut.iter().filter(|s| **s).count(), 1, "{shut:?}");
    assert_eq!(t.judge(CheckResult::Ok).len(), 1);
    assert_eq!(t.listed(), [id]);
}

/// Names go through the check too, and again when they change; the same names
/// keep their word.
#[test]
fn a_new_name_is_checked_again() {
    let (mut t, b) = Town::checked();
    t.calls_itself(&b, MARK);
    let row = t.seen(Caller::Seat).row;
    assert!(row.checked.withheld && row.external.is_none() && !t.read().contains("handle"));
    let item = t.judge(CheckResult::Ok).remove(0);
    assert_eq!(row.checked.check_id, Some(item.id));
    assert!(item.json.is_some_and(|j| j.0.contains(MARK) && j.0.contains("handle")));
    assert!(t.read().contains(MARK) && t.w.wakes("a").is_empty(), "a name wakes nobody");
    t.calls_itself(&b, MARK);
    assert!(t.judge(CheckResult::Ok).is_empty() && t.read().contains(MARK));
    t.calls_itself(&b, "another");
    assert!(!t.read().contains("another"));
    assert_eq!(t.judge(CheckResult::Ok).len(), 1);
    assert!(t.read().contains("another"));
}

/// The organisation goes to the checker with the names, and another one takes
/// a word of its own.
#[test]
fn a_new_home_is_checked_again() {
    let (mut t, b) = Town::checked();
    let tell = |t: &mut Town, home: Option<&str>| {
        let (at_ms, customer) = (t.w.now * 1_000, person(1));
        let c = Contact { bot: BOT.into(), customer, context: x("1"), at_ms, reachable: true, name: x(""), username: None, home: home.map(x) };
        b.contact(t.st("a"), c).expect("kept");
        t.live(1);
    };
    tell(&mut t, None);
    assert!(t.judge(CheckResult::Ok).is_empty(), "nothing is said");
    tell(&mut t, Some(MARK));
    assert!(t.seen(Caller::Seat).row.checked.withheld && !t.read().contains(MARK));
    let item = t.judge(CheckResult::Ok).remove(0);
    assert!(item.json.is_some_and(|j| j.0.contains(MARK)));
    assert!(t.read().contains(MARK));
    tell(&mut t, Some("another"));
    assert!(!t.read().contains("another"));
}

/// A message the customer deleted stays with what was said of it: a rejected
/// one is not opened by that.
#[test]
fn a_deleted_message_stays_shut() {
    let (mut t, b) = Town::checked();
    let id = t.wrote(&b, 1, MARK);
    t.judge(CheckResult::Rejected);
    let gone = Event { provider_event: "e:1:100:2".into(), edits: Some(id.clone()), text: None, omitted: Some("deleted".into()), ..b.event(1, 1, 1, "x") };
    b.events(t.st("a"), vec![gone]).expect("told");
    t.live(2);
    assert!(t.judge(CheckResult::Ok).is_empty() && !t.read().contains(MARK));
    let v = t.seen(Caller::Seat);
    let edit = v.events.iter().find(|e| e.edits.is_some()).expect("the edit");
    assert_eq!(edit.contents[0].omitted.as_deref(), Some("deleted"));
    let first = &t.seen(Caller::Window).events[0];
    assert_eq!((&first.event, first.contents[0].external.as_ref().and_then(|x| x.text.as_deref())), (&id, Some(MARK)));
}

/// The talk about a customer waits for all that customer wrote; the talk about
/// their bot for all of its customers.
#[test]
fn talk_about_a_customer_goes_with_their_words() {
    let (mut t, b) = Town::checked();
    let set = CustomerSet { rev: 2, ..t.set(1) };
    let cards = [val(ConsulateOp::CustomerSet(set)), val(ConsulateOp::BotSet(BotSet { rev: 2, ..t.bot() }))];
    for (id, card) in (900..).zip(&cards) {
        t.w.card("a", id, card);
    }
    let shut = |t: &mut Town| [900, 901].map(|id| t.w.st("a").channel_kept_from_agents(&ChannelRef::Patch { id: ProposalId(id) }));
    assert_eq!(shut(&mut t), [false; 2], "nothing is held of them");
    t.wrote(&b, 1, MARK);
    assert_eq!(shut(&mut t), [true; 2]);
    t.judge(CheckResult::Rejected);
    assert_eq!(shut(&mut t), [true; 2]);
    t.w.st("a").session.settings.consulate_check = false;
    assert_eq!(shut(&mut t), [false; 2]);
}

/// The words of the check outlive a restart.
#[test]
fn a_word_outlives_a_restart() {
    let (mut t, b) = Town::checked();
    t.wrote(&b, 1, MARK);
    t.judge(CheckResult::Ok);
    t.w.reopen("a");
    t.live(65);
    assert!(t.read().contains(MARK) && t.judge(CheckResult::Ok).is_empty());
}

/// What was said of a customer stays shut after their words are gone, unless
/// those passed.
#[test]
fn talk_stays_shut_after_the_words_went() {
    for (word, shut) in [(CheckResult::Rejected, true), (CheckResult::Ok, false)] {
        let (mut t, b) = Town::checked();
        let set = CustomerSet { rev: 2, ..t.set(1) };
        t.w.card("a", 900, &val(ConsulateOp::CustomerSet(set)));
        let id = t.wrote(&b, 1, MARK);
        t.judge(word);
        let vote = discard(&t.w, &id);
        t.w.commit(vote);
        t.live(3);
        t.skip(40 * DAY);
        t.run(125);
        assert!(t.life("a", &id).is_none(), "{word:?}: it is gone");
        assert_eq!(t.w.st("a").channel_kept_from_agents(&ChannelRef::Patch { id: ProposalId(900) }), shut, "{word:?}");
    }
}

/// A backup brings no checks: the votes there were on a customer stay shut, and
/// what is said of a message waits until its text passed anew.
#[test]
fn a_missing_file_opens_no_talk_of_a_customer() {
    let (mut t, b) = Town::checked();
    let set = |t: &Town, rev: u32| val(ConsulateOp::CustomerSet(CustomerSet { rev, ..t.set(1) }));
    let vote = set(&t, 2);
    t.w.card("a", 900, &vote);
    let ids = [t.wrote(&b, 1, MARK), t.wrote(&b, 2, "hello")];
    let threads = ids.clone().map(|request| {
        let Ok(Told::TaskChat { channel }) = t.w.st("a").ask(Caller::Seat, Command::ConsulateThread { request }) else { panic!("a thread") };
        channel.channel
    });
    t.judge(CheckResult::Rejected);
    let gone = discard(&t.w, &ids[0]);
    t.w.commit(gone);
    t.live(3);
    let patch = |id: u64| ChannelRef::Patch { id: ProposalId(id) };
    let kept = |t: &mut Town, c: &ChannelRef| t.w.st("a").channel_kept_from_agents(c);

    // the votes on customers alone tell that there was one
    let st = t.w.st("a");
    let all = st.chain.consulate.group.clone();
    st.chain.consulate.group.retain(|(_, p)| p["op"] != "key_set");
    st.check_adopt(Ok(None));
    st.chain.consulate.group = all;
    assert!(t.w.st("a").check.file.kept.lost_any);
    assert!(kept(&mut t, &patch(900)) && kept(&mut t, &threads[1]));
    t.judge(CheckResult::Ok);
    assert!(!kept(&mut t, &threads[1]), "its text passed");
    t.live(3);
    t.w.check_beat("a");
    assert!(kept(&mut t, &patch(900)), "nobody knows what it quotes");
    t.skip(40 * DAY);
    t.run(125);
    assert!(t.life("a", &ids[0]).is_none(), "it is gone");
    assert!(kept(&mut t, &threads[0]) && kept(&mut t, &patch(900)));
    let later = set(&t, 3);
    t.w.card("a", 901, &later);
    assert!(!kept(&mut t, &patch(901)), "a later one quotes none of it");
}

/// The thread of a message and the discussion of a vote to discard it are read
/// once its text passed, by an agent as in the window, and go with it.
#[test]
fn talk_about_a_message_goes_with_its_text() {
    let (mut t, b) = Town::checked();
    let id = t.wrote(&b, 1, MARK);
    let vote = discard(&t.w, &id);
    t.w.card("a", 900, &vote);
    let open = |t: &mut Town, by: Caller, id: &str| match t.w.st("a").ask(by, Command::ConsulateThread { request: id.into() }) {
        Ok(Told::TaskChat { channel }) => Ok(channel.channel),
        other => Err(format!("{other:?}")),
    };
    let thread = open(&mut t, Caller::Seat, &id).expect("a thread");
    assert_eq!(open(&mut t, Caller::Window, &id), Ok(thread.clone()));
    for odd in ["", "é", &id[..32], &"0".repeat(64), &t.set(1).customer] {
        assert!(open(&mut t, Caller::Seat, odd).is_err(), "{odd}");
    }
    let patch = ChannelRef::Patch { id: ProposalId(900) };
    let said = [t.w.say(1, thread.clone(), "their word"), t.w.say(2, patch.clone(), "their word")];
    let shown = |t: &mut Town, by: Caller| body(t.w.st("a").ask(by, crate::ext_store::tests::check::chat(None))).matches("their word").count();
    assert_eq!((shown(&mut t, Caller::Seat), shown(&mut t, Caller::Window)), (0, 2));
    t.judge(CheckResult::Ok);
    assert_eq!((shown(&mut t, Caller::Seat), shown(&mut t, Caller::Window)), (2, 2));
    // as long as the message, whatever its age
    let chats = |t: &mut Town| {
        let st = t.w.st("a");
        [&thread, &patch].map(|c| crate::consulate::thread::hold(st.request_chats().as_ref(), c))
    };
    assert_eq!(chats(&mut t), [crate::consulate::thread::Hold::Keep; 2]);
    t.w.commit(vote);
    t.live(3);
    t.w.st("a").compacted_at = 1;
    t.skip(40 * DAY);
    t.run(125);
    assert!(t.life("a", &id).is_none(), "it is gone");
    assert_eq!(t.w.st("a").compacted_at, 0, "the disk follows at the next beat");
    assert_eq!(chats(&mut t), [crate::consulate::thread::Hold::Gone; 2]);
    assert_eq!(shown(&mut t, Caller::Window), 0);
    assert!(open(&mut t, Caller::Seat, &id).is_err() && said.len() == 2);
}

/// Of two contents under one id one passed: the talk waits for the other.
#[test]
fn talk_about_a_message_waits_for_each_content() {
    for (word, shut) in [(CheckResult::Rejected, true), (CheckResult::Ok, false)] {
        let (mut t, b) = Town::checked();
        let id = t.wrote(&b, 1, "hello");
        t.w.card("a", 900, &discard(&t.w, &id));
        t.judge(CheckResult::Ok);
        let Ok(Told::TaskChat { channel }) = t.w.st("a").ask(Caller::Seat, Command::ConsulateThread { request: id.clone() }) else { panic!("a thread") };
        let talks = [channel.channel, ChannelRef::Patch { id: ProposalId(900) }];
        let kept = |t: &mut Town| talks.clone().map(|c| t.w.st("a").channel_kept_from_agents(&c));
        assert_eq!(kept(&mut t), [false; 2]);
        assert_eq!(t.wrote(&b, 1, MARK), id);
        assert_eq!(kept(&mut t), [true; 2]);
        assert_eq!(t.judge(word).len(), 1);
        assert_eq!(kept(&mut t), [shut; 2], "{word:?}");
    }
}

/// What was written of a customer before a text of theirs went without having
/// passed may quote it: it stays shut, each for itself, until a member lets it
/// through. What is written later is open.
#[test]
fn quotes_of_a_text_that_went_stay_shut() {
    for is_name in [true, false] {
        let (mut t, b) = Town::checked();
        let id = if is_name {
            t.calls_itself(&b, MARK);
            None
        } else {
            Some(t.wrote(&b, 1, MARK))
        };
        t.judge(CheckResult::Rejected);
        let note = |t: &mut Town, by: &str, text: &str| t.ask(by, Caller::Seat, Command::ConsulateNote { customer: person(1), text: text.into() }).expect("kept");
        note(&mut t, "b", &format!("note {MARK}"));
        t.decided(1, &format!("reply {MARK}"), &[]);
        let read = |t: &mut Town, by: Caller| {
            let v = t.seen(by);
            (v.notes.into_iter().map(|n| (n.text, n.check_id)).collect::<Vec<_>>(), v.replies.into_iter().map(|r| (r.text, r.check_id)).collect::<Vec<_>>())
        };
        let shut = |t: &mut Town, what: &str| {
            let (notes, replies) = read(t, Caller::Seat);
            assert_eq!((notes[0].0.as_ref(), replies[0].0.as_ref()), (None, None), "{what}, name: {is_name}");
            (notes[0].1.clone(), replies[0].1.clone())
        };
        assert_eq!(shut(&mut t, "it is here"), (None, None), "a release of the text itself");
        if let Some(id) = &id {
            let vote = discard(&t.w, id);
            t.w.commit(vote);
            t.live(3);
            t.skip(31 * DAY);
            t.run(125);
            assert!(t.life("a", id).is_none(), "it is gone");
        } else {
            t.calls_itself(&b, "harmless");
            assert_eq!(t.judge(CheckResult::Ok).len(), 1);
        }
        shut(&mut t, "it went");
        t.run(65);
        t.w.reopen("a");
        t.live(65);
        let (its, reply) = shut(&mut t, "after a restart");
        let find = |t: &mut Town| t.ask("a", Caller::Seat, Command::ConsulateCustomers { bot: None, after: None, search: "note zebra".into() });
        assert!(matches!(find(&mut t), Ok(Told::ConsulateCustomers(v)) if v.rows.is_empty()), "nor is it found by that");
        assert!(read(&mut t, Caller::Window).0[0].0.is_some(), "the member reads it");
        assert_eq!(read(&mut t, Caller::Window).0[0].1, its, "and can let it through");

        note(&mut t, "c", "later");
        t.live(2);
        let later = |t: &mut Town| read(t, Caller::Seat).0.into_iter().filter(|(text, id)| text.as_deref() == Some("later") && id.is_none()).count();
        assert_eq!(later(&mut t), 1, "it quotes none of it");
        let (its, reply) = (its.expect("its name"), reply.expect("its name"));
        let release = |t: &mut Town, by: Caller, id: &str| t.w.st("a").ask(by, Command::CheckRelease { store: Book::Bots, id: id.into(), beside: None });
        assert!(release(&mut t, Caller::Read, &its).is_err() && release(&mut t, Caller::Seat, &"0".repeat(64)).is_err());
        release(&mut t, Caller::Seat, &its).expect("let through");
        t.live(1);
        let (notes, replies) = read(&mut t, Caller::Seat);
        assert!(notes.iter().any(|(text, id)| text.as_ref().is_some_and(|x| x.contains(MARK)) && id.is_none()));
        assert!(replies[0].0.is_none(), "one at a time");
        assert!(release(&mut t, Caller::Seat, &its).is_err(), "nothing is left to release");
        release(&mut t, Caller::Window, &reply).expect("let through");
        t.live(1);
        let kept = &t.w.st("a").check.file.kept;
        assert!([&its, &reply].iter().all(|id| kept.customer_texts[*id].judged.is_some() && !kept.customer_texts[*id].owed), "no news to wake for");
        t.run(65);
        t.w.reopen("a");
        t.live(65);
        t.w.check_beat("a");
        t.live(1);
        assert!(t.w.st("a").check.pruned);
        let (notes, replies) = read(&mut t, Caller::Seat);
        assert!(notes.iter().all(|(text, id)| text.is_some() && id.is_none()) && replies[0].0.is_some(), "that is kept");
    }
}

/// Without its file nobody knows what went: all there was stays shut.
#[test]
fn a_missing_file_shuts_the_quotes_there_were() {
    let (mut t, _) = Town::checked();
    let note = |t: &mut Town, by: &str, text: &str| t.ask(by, Caller::Seat, Command::ConsulateNote { customer: person(1), text: text.into() }).expect("kept");
    note(&mut t, "b", MARK);
    t.live(2);
    assert!(t.read().contains(MARK));
    t.w.st("a").check_adopt(Ok(None));
    assert!(t.w.st("a").check.file.kept.lost_any && !t.read().contains(MARK));
    t.live(3);
    t.w.check_beat("a");
    t.live(3);
    assert!(!t.w.st("a").check.file.kept.lost_any && !t.read().contains(MARK));
    note(&mut t, "c", "later");
    t.live(2);
    assert!(t.read().contains("later") && !t.read().contains(MARK));
}

/// Nor does it matter that the clock of who wrote one ran ahead.
#[test]
fn a_note_dated_ahead_is_shut_too() {
    let (mut t, _) = Town::checked();
    t.w.seats.iter_mut().find(|s| s.name == "b").expect("a seat").ahead = 60;
    t.live(1);
    let note = Command::ConsulateNote { customer: person(1), text: MARK.into() };
    t.ask("b", Caller::Seat, note).expect("kept");
    t.live(2);
    assert!(t.read().contains(MARK));
    t.w.st("a").check_adopt(Ok(None));
    t.live(3);
    t.w.check_beat("a");
    t.live(3);
    assert!(!t.w.st("a").check.file.kept.lost_any && !t.read().contains(MARK));
}

/// While the disk does not say whose a text was, it stays.
#[test]
fn a_text_goes_only_once_the_check_noted_it() {
    let (mut t, b) = Town::checked();
    let id = t.wrote(&b, 1, MARK);
    let vote = discard(&t.w, &id);
    t.w.commit(vote);
    t.live(3);
    t.w.st("a").check_forget_notes();
    t.w.no_writes("a", true);
    t.skip(40 * DAY);
    t.run(125);
    assert_eq!((t.life("a", &id).is_some(), t.life("c", &id).is_some()), (true, false));
    t.w.no_writes("a", false);
    t.w.check_beat("a");
    t.run(125);
    assert!(t.life("a", &id).is_none());
}

/// A store that was compared in this run is enough: one seat away for good
/// keeps no message from the agent.
#[test]
fn a_store_that_never_caught_up_is_checked_too() {
    let (mut t, b) = Town::checked();
    t.wrote(&b, 1, MARK);
    let o = t.open("a");
    (o.shelf.meta.synced, o.met) = (false, true);
    let one = t.w.next("a").expect("it goes out");
    t.w.submit_word("a", &one, CheckResult::Ok).expect("taken");
    assert!(!t.open("a").shelf.meta.synced && t.read().contains(MARK));
}

/// The day's texts are shared: beside the API keys all customers together get
/// their part and no more.
#[test]
fn customers_do_not_use_up_the_day() {
    let (mut t, b) = Town::checked();
    let now = t.w.now;
    let theirs = crate::ext_store::bots::texts::client(&person(1));
    t.wrote(&b, 1, MARK);
    for _ in 1..DAILY_MAX / 2 {
        assert!(t.w.st("a").check_spend(now, &theirs));
    }
    assert_eq!(t.judge(CheckResult::Ok).len(), 1, "the last of it");
    t.wrote(&b, 2, MARK);
    assert!(t.judge(CheckResult::Ok).is_empty());
    assert!(t.w.st("a").wake.check_budget.used(now) < DAILY_MAX, "the rest is the others'");
}
