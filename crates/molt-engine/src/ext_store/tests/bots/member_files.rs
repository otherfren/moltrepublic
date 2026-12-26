// SPDX-License-Identifier: GPL-3.0-or-later

//! The files of customers and of the replies to them, as members and their
//! agents meet them.

use molt_core::check::{CheckResult, CheckState};
use molt_core::consulate::desk::Answers;
use molt_core::ext_store::bots::{DeliveryState, PartResult};
use molt_core::ext_store::{Book, ExtFile};
use molt_core::{ChannelRef, Command, MoltError, ProposalId};

use super::super::files::{bytes, file};
use super::bridge::Bridge;
use super::desk::no;
use super::files::with;
use super::*;
use crate::check::Caller;

const SHUT: &str = "check: file not passed: the checker's OK or check_release";

impl Town {
    fn save(&mut self, caller: Caller, id: &str, sha256: &str) -> Result<Vec<u8>, MoltError> {
        let tmp = tempfile::tempdir().expect("tmp");
        self.w.save_of(Book::Bots, caller, (id, None, sha256), &tmp.path().join("out"))
    }

    /// A message of customer 1 with `f`, which holds `data`.
    fn sends(&mut self, b: &Bridge, key: &ConsulateKey, m: u32, f: &ExtFile, data: &[u8]) -> String {
        let rt = self.w._rt.handle().clone();
        let _on = rt.enter();
        self.bring(key, "a", data).expect("brought");
        let e = with(b, m, vec![f.clone()]);
        let id = e.id();
        assert_eq!(b.events(self.st("a"), vec![e]), Ok(vec![molt_core::consulate::door::EventResult::Stored]));
        self.live(2);
        id
    }

    fn judge_one(&mut self, word: CheckResult) {
        let item = self.w.next("a").expect("one waits");
        self.w.submit_word("a", &item, word).expect("taken");
        self.live(1);
    }

    fn file_check(&mut self, caller: Caller) -> Option<(Option<String>, Option<CheckState>)> {
        let v = self.seen(caller);
        let f = v.events[0].contents[0].external.as_ref()?.files.first()?.clone();
        Some((f.name.map(|n| n.0), f.check))
    }
}

/// The names go to the checker with the text, the file after it; both have to
/// pass, and the agent is woken for each.
#[test]
fn a_customers_file_opens_after_its_text_and_itself() {
    let (mut t, b, key) = Town::filed(Town::checked());
    let data = b"zebra-marker, a file".to_vec();
    let f = file("n.txt", &data);
    let id = t.sends(&b, &key, 1, &f, &data);
    assert_eq!((t.file_check(Caller::Seat), t.w.wakes("a").len()), (None, 0));
    assert_eq!(t.file_check(Caller::Window), Some((Some("n.txt".into()), Some(CheckState::Waiting))));
    assert_eq!(t.save(Caller::Seat, &id, &f.sha256).expect_err("unchecked").to_string(), SHUT);
    assert_eq!(t.save(Caller::Window, &id, &f.sha256).expect("the member's"), data);

    let item = t.w.next("a").expect("the message");
    assert_eq!(item.text.as_ref().expect("a text").0, "see\n\nfiles:\nn.txt (text/plain)");
    t.w.submit_word("a", &item, CheckResult::Ok).expect("taken");
    t.live(1);
    assert_eq!(t.file_check(Caller::Seat), Some((Some("n.txt".into()), Some(CheckState::Waiting))));
    assert_eq!(t.save(Caller::Seat, &id, &f.sha256).expect_err("its text alone").to_string(), SHUT);
    let woken = t.w.wakes("a").len();
    assert_eq!(woken, 1);

    let item = t.w.next("a").expect("the file");
    assert_eq!((item.store, item.text.as_ref().expect("its content").0.as_bytes()), (Book::Bots, data.as_slice()));
    t.w.submit_word("a", &item, CheckResult::Ok).expect("taken");
    t.live(1);
    assert_eq!(t.save(Caller::Seat, &id, &f.sha256).expect("open"), data);
    assert_eq!(t.w.wakes("a").len(), 1, "there is more to read");
    assert!(t.save(Caller::Seat, &id, &"0".repeat(64)).is_err() && t.save(Caller::Seat, &"0".repeat(64), &f.sha256).is_err());
    t.w.reopen("a");
    t.live(65);
    assert!(t.w.next("a").is_none(), "its word is kept");
}

/// A file the checker rejected closes what may quote it, until a member lets
/// it through.
#[test]
fn a_rejected_file_closes_what_may_quote_it() {
    let (mut t, b, key) = Town::filed(Town::checked());
    let data = b"zebra-marker".to_vec();
    let f = file("n.txt", &data);
    let id = t.sends(&b, &key, 1, &f, &data);
    t.w.card("a", 900, &discard(&t.w, &id));
    t.w.card("a", 901, &val(ConsulateOp::CustomerSet(CustomerSet { rev: 2, ..t.set(1) })));
    let kept = |t: &mut Town| [900, 901].map(|n| t.w.st("a").channel_kept_from_agents(&ChannelRef::Patch { id: ProposalId(n) }));
    assert_eq!(kept(&mut t), [true; 2]);
    let item = t.w.next("a").expect("the message");
    t.w.submit_word("a", &item, CheckResult::Ok).expect("taken");
    t.live(1);
    assert_eq!(kept(&mut t), [false; 2]);
    let item = t.w.next("a").expect("the file");
    t.w.submit_word("a", &item, CheckResult::Rejected).expect("taken");
    t.live(1);
    assert_eq!(kept(&mut t), [true; 2]);
    assert_eq!(t.file_check(Caller::Seat), Some((Some("n.txt".into()), Some(CheckState::Rejected))), "the message itself passed");
    assert_eq!(t.save(Caller::Seat, &id, &f.sha256).expect_err("rejected").to_string(), SHUT);
    let release = Command::CheckRelease { store: Book::Bots, id: item.id, beside: None };
    t.w.st("a").ask(Caller::Seat, release).expect("let through");
    t.live(1);
    assert_eq!(kept(&mut t), [false; 2]);
    assert_eq!(t.save(Caller::Seat, &id, &f.sha256).expect("open"), data);
}

/// One no checker can read waits for a member.
#[test]
fn a_file_nobody_can_check_is_released() {
    let (mut t, b, key) = Town::filed(Town::checked());
    let data = bytes(1_000, 1);
    let f = ExtFile { mime: x("application/pdf"), ..file("n.pdf", &data) };
    let id = t.sends(&b, &key, 1, &f, &data);
    t.judge(CheckResult::Ok);
    assert_eq!(t.file_check(Caller::Seat), Some((Some("n.pdf".into()), Some(CheckState::NotCheckable))));
    assert!(t.save(Caller::Seat, &id, &f.sha256).is_err());
    let name = molt_core::check::file_text_id(Book::Bots, &f.sha256);
    t.w.st("a").ask(Caller::Seat, Command::CheckRelease { store: Book::Bots, id: name, beside: None }).expect("let through");
    t.live(1);
    assert_eq!(t.save(Caller::Seat, &id, &f.sha256).expect("open"), data);
}

/// A reply takes a member's files along, with or without a text; the bridge
/// gets them once it is decided.
#[test]
fn a_reply_brings_files() {
    for text in [Some("see".to_string()), None] {
        let (mut t, mut b, _) = Town::filed(Town::served());
        let rt = t.w._rt.handle().clone();
        let _on = rt.enter();
        let data = bytes(1_000, 1);
        let f = file("n.pdf", &data);
        let parts = if text.is_some() { 2 } else { 1 };
        let ask = Command::ConsulateReply { customer: person(1), closes: Vec::<Answers>::new(), text: text.clone(), files: vec![f.clone()], valid_secs: None };
        assert!(matches!(no(&t.ask("a", Caller::Seat, ask.clone())), Why::FileMissing), "it was not taken in");
        t.staged(&data);
        t.voted(ask);
        let r = t.customer(Caller::Seat, 1).replies.remove(0);
        assert_eq!((r.text, r.files.len(), r.files[0].check), (text, 1, None));
        assert_eq!(t.save(Caller::Seat, &r.reply, &f.sha256).expect("ours"), data);
        t.gate();
        let (key, id) = (b.key.clone(), r.reply.clone());
        let (named, at) = t.st("a").bridge_file(&key, &id, &f.sha256, false).expect("handed out");
        let mut got = Vec::new();
        std::io::Read::read_to_end(&mut at.open().expect("open"), &mut got).expect("read");
        assert_eq!((named.name.0.as_str(), got), ("n.pdf", data));
        b.deliver(&mut t, "a", &id, parts).expect("sent");
        assert_eq!(b.sent.len(), parts);
    }
}

/// A file the messenger does not take is refused as its part, and the members
/// read why.
#[test]
fn a_file_that_was_not_sent_says_why() {
    let (mut t, b, _) = Town::filed(Town::served());
    let rt = t.w._rt.handle().clone();
    let _on = rt.enter();
    let data = bytes(1_000, 1);
    let f = file("n.pdf", &data);
    t.staged(&data);
    t.voted(Command::ConsulateReply { customer: person(1), closes: Vec::<Answers>::new(), text: Some("see".into()), files: vec![f], valid_secs: None });
    t.w.st("a").session.settings.consulate_check = false;
    let id = t.customer(Caller::Window, 1).replies.remove(0).reply;
    t.gate();
    let why = || x("files not supported");
    for step in [begun(2), accepted(0), Step::Refused { part: 1, reason: why() }, Step::Done] {
        b.report(t.st("a"), &id, step).expect("told");
        t.live(2);
    }
    for by in [Caller::Window, Caller::Seat] {
        let r = t.customer(by, 1).replies.remove(0);
        assert_eq!((r.state, r.parts, r.files.len()), (DeliveryState::Done, Some(2), 1));
        assert_eq!(r.results[&1], PartResult::Refused { reason: why() });
    }
}

/// A reply with a customer's own file: its bytes need the word on that file.
#[test]
fn a_customers_file_in_a_reply_needs_its_own_word() {
    let (mut t, b, key) = Town::filed(Town::checked());
    let rt = t.w._rt.handle().clone();
    let _on = rt.enter();
    let data = b"zebra-marker".to_vec();
    let f = file("n.txt", &data);
    t.sends(&b, &key, 1, &f, &data);
    t.judge_one(CheckResult::Ok);
    t.staged(&data);
    t.voted(Command::ConsulateReply { customer: person(1), closes: Vec::<Answers>::new(), text: Some("yours".into()), files: vec![f.clone()], valid_secs: None });
    let reply = |t: &mut Town| t.customer(Caller::Seat, 1).replies.remove(0);
    let r = reply(&mut t);
    assert_eq!((r.text.as_deref(), r.files[0].check), (Some("yours"), Some(CheckState::Waiting)));
    assert_eq!(t.save(Caller::Seat, &r.reply, &f.sha256).expect_err("unchecked").to_string(), SHUT);
    assert_eq!(t.save(Caller::Window, &r.reply, &f.sha256).expect("the member's"), data);
    t.judge_one(CheckResult::Ok);
    t.w.st("a").check.pruned = false;
    t.w.check_beat("a");
    assert_eq!(t.save(Caller::Seat, &r.reply, &f.sha256).expect("open"), data, "its word is kept");
    // the bytes passed, the words beside them did not
    let again = t.sends(&b, &key, 2, &f, &data);
    for id in [&again, &r.reply] {
        assert_eq!(t.save(Caller::Seat, id, &f.sha256).expect_err("its text waits").to_string(), SHUT);
    }
}

/// The customer's message goes and the member's reply with the same bytes
/// stays: they still need the word on that file.
#[test]
fn a_customers_file_in_a_reply_stays_shut_without_its_message() {
    for word in [None, Some(CheckResult::Rejected)] {
        let (mut t, b, key) = Town::filed(Town::checked());
        let rt = t.w._rt.handle().clone();
        let _on = rt.enter();
        let data = b"zebra-marker".to_vec();
        let f = file("n.txt", &data);
        let id = t.sends(&b, &key, 1, &f, &data);
        t.judge_one(CheckResult::Ok);
        if let Some(word) = &word {
            t.judge_one(*word);
        }
        let vote = discard(&t.w, &id);
        t.w.commit(vote);
        t.live(3);
        t.skip(DAY);
        t.staged(&data);
        t.voted(Command::ConsulateReply { customer: person(1), closes: Vec::<Answers>::new(), text: Some("yours".into()), files: vec![f.clone()], valid_secs: None });
        t.live(2);
        t.w.check_beat("a");
        for _ in 0..40 {
            if t.life("a", &id).is_some() {
                t.skip(DAY);
                t.run(65);
            }
        }
        assert!(t.life("a", &id).is_none(), "the message went");
        for _ in 0..2 {
            let r = t.customer(Caller::Window, 1).replies.remove(0);
            assert!(!r.files[0].check.expect("it is from outside").passes(), "{word:?}");
            assert_eq!(t.save(Caller::Seat, &r.reply, &f.sha256).expect_err("never passed").to_string(), SHUT, "{word:?}");
            assert_eq!(t.save(Caller::Window, &r.reply, &f.sha256).expect("the member's"), data);
            t.w.st("a").check.pruned = false;
            t.w.check_beat("a");
        }
    }
}

/// Without its file nobody knows which file the checker had rejected: what is
/// said of the message waits for the new word on it.
#[test]
fn a_missing_file_shuts_the_talk_on_a_file() {
    let (mut t, b, key) = Town::filed(Town::checked());
    let data = b"zebra-marker".to_vec();
    let id = t.sends(&b, &key, 1, &file("n.txt", &data), &data);
    t.judge(CheckResult::Ok);
    let shut = |t: &mut Town, id: &str| !t.w.st("a").quotes_passed(id);
    assert!(!shut(&mut t, &id));
    note_lost(&mut t);
    let ok = |t: &mut Town| {
        let i = t.w.next("a").expect("one waits");
        t.w.submit_word("a", &i, CheckResult::Ok).expect("taken");
        t.live(1);
    };
    ok(&mut t);
    assert!(shut(&mut t, &id), "its text alone passed");
    ok(&mut t);
    assert!(!shut(&mut t, &id));
    // a later one waits for its text, and for its file only once refused
    t.skip(60);
    let later = t.sends(&b, &key, 2, &file("m.txt", b"other"), b"other");
    ok(&mut t);
    assert!(!shut(&mut t, &later));
    // what has its word is in no doubt
    go_through(&mut t);
    assert!(!shut(&mut t, &id));
}

/// Before the files were gone through already; and one that turns out to be no
/// text was never rejected.
#[test]
fn a_file_in_doubt_shuts_the_talk_until_it_is_looked_at() {
    let (mut t, b, key) = Town::filed(Town::checked());
    let data = [0xff_u8, 0xfe, 0x00];
    let id = t.sends(&b, &key, 1, &file("n.txt", &data), &data);
    let shut = |t: &mut Town| !t.w.st("a").quotes_passed(&id);
    let text_passes = |t: &mut Town| {
        let i = t.w.next("a").expect("the message");
        t.w.submit_word("a", &i, CheckResult::Ok).expect("taken");
    };
    text_passes(&mut t);
    assert!(!shut(&mut t));
    t.w.st("a").check.file.edit(|k| k.lost_any = true);
    assert!(shut(&mut t), "nobody knows yet");
    note_lost(&mut t);
    text_passes(&mut t);
    assert!(shut(&mut t), "it may have been rejected");
    t.live(1);
    assert!(t.w.next("a").is_none(), "no checker reads it");
    assert!(!shut(&mut t));
}

/// No checker ever read it, so none rejected it.
#[test]
fn a_missing_file_leaves_the_talk_on_a_picture_open() {
    let (mut t, b, key) = Town::filed(Town::checked());
    let f = ExtFile { mime: x("image/png"), ..file("n.png", b"a picture") };
    let id = t.sends(&b, &key, 1, &f, b"a picture");
    t.w.st("a").check_settle(true);
    t.w.st("a").note_held(Book::Bots);
    let name = molt_core::check::file_text_id(Book::Bots, &f.sha256);
    assert!(!t.w.st("a").check.file.kept.customer_texts.contains_key(&name), "only what a member sends on is noted");
    note_lost(&mut t);
    assert!(!t.w.st("a").quotes_passed(&id), "its text waits");
    t.judge_one(CheckResult::Ok);
    assert!(t.w.st("a").quotes_passed(&id));
}

fn note_lost(t: &mut Town) {
    t.w.st("a").check_adopt(Ok(None));
    go_through(t);
}

fn go_through(t: &mut Town) {
    t.w.st("a").check.file.edit(|k| k.lost_any = true);
    t.live(3);
    t.w.check_beat("a");
    t.live(3);
    let st = t.w.st("a");
    assert!(!st.check.file.kept.lost_any);
    // what may have been rejected is found once
    st.check_settle(true);
    for book in [Book::Consulate, Book::Diplomacy, Book::Bots] {
        st.note_held(book);
        assert!(!st.check.file.is_busy(), "saved again");
    }
}

/// While the disk does not say whose a rejected file was, it stays.
#[test]
fn a_rejected_file_goes_only_once_the_check_noted_it() {
    let (mut t, b, key) = Town::filed(Town::checked());
    let data = b"zebra-marker".to_vec();
    let id = t.sends(&b, &key, 1, &file("n.txt", &data), &data);
    t.judge_one(CheckResult::Ok);
    t.judge_one(CheckResult::Rejected);
    let vote = discard(&t.w, &id);
    t.w.commit(vote);
    t.live(3);
    t.w.st("a").check_forget_notes();
    t.w.no_writes("a", true);
    t.skip(40 * DAY);
    t.run(125);
    assert!(t.life("a", &id).is_some());
    t.w.no_writes("a", false);
    t.w.check_beat("a");
    t.run(125);
    assert!(t.life("a", &id).is_none());
}

/// Only a customer who may be written to gets files.
#[test]
fn files_are_taken_for_a_customer_who_is_spoken_to() {
    let (mut t, _, _) = Town::filed(Town::served());
    assert_eq!(t.w.st("a").takes_replies(&person(1)).expect("theirs"), BOT);
    let why = |t: &mut Town, who: &str| t.w.st("a").takes_replies(who).expect_err("not theirs").to_string();
    assert!(why(&mut t, "00000000000000ff").contains("consulate"));
    t.change(1, CustomerState::Blocked);
    t.live(3);
    let blocked = why(&mut t, &person(1));
    t.change(1, CustomerState::Ended);
    t.live(3);
    assert!(why(&mut t, &person(1)) != blocked);
}
