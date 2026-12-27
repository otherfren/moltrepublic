// SPDX-License-Identifier: GPL-3.0-or-later

//! The files of a customer's messages and of the replies to them.

use molt_core::consulate::client::{ExternalAnswer, ExternalAsk, ExternalCode as Code, ExternalError};
use molt_core::consulate::door::{BridgeAsk, EventResult as E};
use molt_core::ext_store::{ExtFile, EXT_FILES_CAP};

use super::super::files::{bytes, file};
use super::bridge::Bridge;
use super::*;
use crate::consulate::files::{Beside, Slot};

impl Town {
    fn with_files() -> (Self, Bridge, ConsulateKey) {
        Self::filed(Self::served())
    }

    pub(super) fn filed((mut t, b): (Self, Bridge)) -> (Self, Bridge, ConsulateKey) {
        for n in ABC {
            t.w.declare(n, &[EXT_FILES_CAP]);
        }
        let key = ConsulateKey::parse(&t.w.key.to_text()).expect("a key");
        (t, b, key)
    }

    pub(super) fn bring(&mut self, key: &ConsulateKey, name: &str, b: &[u8]) -> Result<ExternalAnswer, ExternalError> {
        self.meet();
        self.w.bring_as(key, name, b)
    }

    /// `name` gets every file it waits for.
    fn hand(&mut self, name: &str, b: &[u8]) {
        let now = self.w.st(name).ext_clock();
        let o = self.open(name);
        let book = o.files.as_mut().expect("its files");
        for want in book.wanted() {
            assert_eq!(want.id.sha256, file("", b).sha256);
            let mut part = book.blobs.resume(&want.name, &want.id.sha256, want.id.size).expect("begin");
            part.put(0, b).expect("put");
            part.finish().expect("whole");
            let roots = book.landed(&want.id, 1, true, now);
            o.touched.extend(roots);
        }
    }

    fn whole(&mut self, name: &str, id: &str) -> bool {
        let o = self.open(name);
        let e = o.shelf.root(&hash_of(id)).expect("held");
        let whole = e.records().all(|h| o.is_whole(e, &h.rec));
        whole
    }

    /// The files on its disk.
    fn on_disk(&mut self, name: &str) -> usize {
        self.open(name).files.as_ref().expect("its files").blobs.list().expect("a look").len()
    }

    fn lose(&mut self, name: &str) {
        let blobs = self.open(name).files.as_ref().expect("its files").blobs.clone();
        blobs.sweep(&Default::default()).expect("gone");
    }

    /// Room for a member's file at every seat.
    pub(super) fn staged(&mut self, b: &[u8]) {
        let size = u64::try_from(b.len()).expect("fits");
        for n in ABC {
            let (ticket, blobs) = self.w.st(n).ext_file_begin::<Bots>(BOT, true, size).expect("room");
            let mut w = blobs.stage(size).expect("stage");
            w.push(b).expect("push");
            let blob = w.finish().expect("whole");
            self.w.st(n).ext_file_staged::<Bots>(ticket, Some(blob)).expect("kept");
        }
    }
}

pub(super) fn with(b: &Bridge, m: u32, files: Vec<ExtFile>) -> Event {
    Event { files, ..b.event(1, 1, m, "see") }
}

/// An event waits at the door for its file, the later ones behind it; once
/// taken in it is one at every seat, and no seat answers it before it has the
/// file.
#[test]
fn an_event_needs_its_file_first() {
    let (mut t, b, key) = Town::with_files();
    let rt = t.w._rt.handle().clone();
    let _on = rt.enter();
    let data = bytes(1_000, 1);
    let e = with(&b, 1, vec![file("x.txt", &data)]);
    let both = || vec![e.clone(), b.event(1, 1, 2, "later")];
    assert_eq!(b.events(t.st("a"), both()), Ok(vec![E::FileMissing, E::AfterEarlier]));
    t.bring(&key, "a", &data).expect("a bridge brings it");
    assert_eq!(b.events(t.st("a"), both()), Ok(vec![E::Stored, E::Stored]));
    t.run(5);
    assert_eq!(b.events(t.st("b"), vec![e.clone()]), Ok(vec![E::Duplicate]), "it needs no file for that");

    assert!(t.whole("a", &e.id()) && !t.whole("b", &e.id()));
    let on = [(e.id(), None)];
    let until = t.w.now + DAY;
    t.w.st("a").bots_answer(&person(1), &on, (Some("yes".into()), vec![]), until).expect("put up");
    t.run(5);
    let vote = t.w.st("a").proposals.values().find(|p| p.payload["op"] == "reply").expect("a card").payload.clone();
    assert!(t.w.st("a").ext_sign_blocker(&vote).is_none());
    assert!(matches!(t.w.st("b").ext_sign_blocker(&vote), Some(Why::ContentAwaited)));
    t.hand("b", &data);
    t.run(2);
    assert!(t.whole("b", &e.id()));
    assert!(t.w.st("b").ext_sign_blocker(&vote).is_none());
}

/// The capabilities, an upload and an event go by one number: the size of the
/// bot's key. Only a customer's own limit comes before it.
#[test]
fn one_size_holds_at_all_three_doors() {
    let (mut t, b, key) = Town::with_files();
    let rt = t.w._rt.handle().clone();
    let _on = rt.enter();
    let general = molt_core::consulate::settings_of(&t.w.st("a").chain.consulate.group).limits.bytes;
    // the event's text is 3 bytes; a file not brought yet passed the size
    let event = |t: &mut Town, size: u32| {
        let f = ExtFile { size: size.into(), ..file("x", b"never brought") };
        b.events(t.st("a"), vec![with(&b, 1, vec![f])]).expect("told")[0]
    };
    let agree = |t: &mut Town, max: u32| {
        t.meet();
        let Ok(ExternalAnswer::Capabilities(c)) = super::calls::call(t, &key, ExternalAsk::Capabilities) else { panic!("capabilities") };
        assert_eq!(c.files.expect("files").max_bytes, u64::from(max));
        let data = bytes(usize::try_from(max).expect("fits") + 1, 7);
        t.bring(&key, "a", &data[1..]).expect("an upload");
        assert_eq!(t.bring(&key, "a", &data).expect_err("one more").code, Code::TooLarge);
        assert_eq!((event(t, max - 3), event(t, max - 2)), (E::FileMissing, E::TooLarge), "{max}");
    };
    agree(&mut t, general);
    let set = molt_core::consulate::key_of(&t.w.st("a").chain.consulate.group, key.id()).expect("the bot's key");
    let limits = molt_core::consulate::KeyLimits { bytes: Some(200_000), ..set.limits };
    t.w.commit(val(ConsulateOp::KeySet(molt_core::consulate::KeySet { rev: set.rev + 1, limits, ..set })));
    t.w.finalize();
    t.run(5);
    agree(&mut t, 200_000);

    let data = bytes(90_000, 1);
    t.bring(&key, "a", &data).expect("brought");
    let send = |t: &mut Town, e: Event| b.events(t.st("a"), vec![e]);
    assert_eq!(send(&mut t, with(&b, 2, vec![file("x", &data)])), Ok(vec![E::Stored]));
    assert!(send(&mut t, b.event(1, 1, 3, &"x".repeat(65_537))).is_err(), "a text has its own bound");
    let c = t.set(1);
    let limits = CustomerLimits { bytes: Some(50_000), ..c.limits };
    t.w.commit(val(ConsulateOp::CustomerSet(CustomerSet { rev: c.rev + 1, limits, ..c })));
    assert_eq!(send(&mut t, with(&b, 4, vec![file("x", &data)])), Ok(vec![E::TooLarge]), "their own is lower");
}

/// A file counts for the bridge that brought it, and with the text for the
/// size of the message.
#[test]
fn a_file_counts_for_its_bridge() {
    let (mut t, b, key) = Town::with_files();
    let rt = t.w._rt.handle().clone();
    let _on = rt.enter();
    let data = bytes(1_000, 1);
    let other = ConsulateKey::draw().expect("random");
    t.w.commit(key_set(&other));
    t.w.finalize();
    t.run(5);
    t.bring(&other, "a", &data).expect("a client's");
    let e = with(&b, 1, vec![file("x", &data)]);
    assert_eq!(b.events(t.st("a"), vec![e.clone()]), Ok(vec![E::FileMissing]), "it learns nothing of a client's file");
    let limit = u64::from(molt_core::consulate::settings_of(&t.w.st("a").chain.consulate.group).limits.bytes);
    let large = ExtFile { size: limit, ..file("x", &data) };
    assert_eq!(b.events(t.st("a"), vec![with(&b, 1, vec![large])]), Ok(vec![E::TooLarge]));
    t.bring(&key, "a", &data).expect("the bridge's");
    t.w.declare("c", &[]);
    assert_eq!(t.bring(&key, "a", b"more").expect_err("c could not read it").code, Code::FilesUnavailable);
    assert_eq!(b.events(t.st("a"), vec![e.clone()]), Ok(vec![E::FileMissing]));
    t.w.declare("c", &[EXT_FILES_CAP]);
    assert_eq!(b.events(t.st("a"), vec![e]), Ok(vec![E::Stored]));
}

/// One key brings for all its bots, whichever machines run them: one upload
/// serves each machine that names the file, and lies on the disk once.
#[test]
fn a_file_goes_to_whichever_machine_names_it() {
    let (mut t, b, key) = Town::with_files();
    let rt = t.w._rt.handle().clone();
    let _on = rt.enter();
    let second = derive_identity_key(&[2; 32], "machine");
    // its id sorts first or last: the order in the group is none to go by
    for (bot, account) in [("00000000000000a0", "1002"), ("00000000000000c0", "1003")] {
        let bot = BotSet { bot: bot.into(), rev: 1, account: account.into(), machine: Some(Machine { key: b.key.clone(), pk: second.1.clone() }), ..t.bot() };
        t.w.commit(val(ConsulateOp::BotSet(bot)));
    }
    let moved = BotSet { rev: t.bot().rev + 1, name: "last".into(), ..t.bot() };
    t.w.commit(val(ConsulateOp::BotSet(moved)));
    t.w.finalize();
    t.run(5);
    let data = bytes(1_000, 1);
    t.bring(&key, "a", &data).expect("brought");
    let one = with(&b, 1, vec![file("x", &data)]);
    assert_eq!(b.events(t.st("a"), vec![one.clone()]), Ok(vec![E::Stored]));
    assert!(t.whole("a", &one.id()));

    // the bot goes to the other machine, which brings under its own key
    let bot = t.bot();
    let other = Machine { key: t.another_key(), pk: second.1.clone() };
    let moved = BotSet { rev: bot.rev + 1, past: bot.past_with(Some(&other)), machine: Some(other), ..bot };
    t.w.commit(val(ConsulateOp::BotSet(moved)));
    t.w.finalize();
    t.run(5);
    let other = Bridge { machine: second.clone(), ..Bridge::of(&t) };
    let two = with(&b, 2, vec![file("y", &data)]);
    assert_eq!(other.events(t.st("a"), vec![two.clone()]), Ok(vec![E::FileMissing]));
    let own = ConsulateKey::parse(&t.w.key.to_text()).expect("a key");
    t.bring(&own, "a", &data).expect("brought");
    assert_eq!(other.events(t.st("a"), vec![two.clone()]), Ok(vec![E::Stored]));
    assert!(t.whole("a", &two.id()) && t.whole("a", &one.id()));
    assert_eq!(t.on_disk("a"), 1);
    // each machine pays for its own, and nobody else is left
    t.skip(4_000);
    assert!(t.whole("a", &two.id()) && t.whole("a", &one.id()));
    let book = t.open("a").files.as_ref().expect("its files");
    assert_eq!([&key.id().to_string(), &own.id().to_string(), &b.machine.1, &second.1].map(|g| book.taken_by(g).1 > 0), [false, false, true, true]);
    t.w.restart("a");
    t.run(3);
    assert!(t.whole("a", &two.id()) && t.whole("a", &one.id()), "found again by both");

    // lost, it is missing for both, and is fetched once
    t.lose("a");
    t.skip(70);
    t.skip(70);
    assert!(!t.whole("a", &two.id()) && !t.whole("a", &one.id()));
    assert_eq!(t.open("a").files.as_ref().expect("its files").wanted().len(), 1);
    t.hand("a", &data);
    assert!(t.whole("a", &two.id()) && t.whole("a", &one.id()));
}

/// A machine that has the file already takes the key's claim off it too.
#[test]
fn a_file_brought_again_does_not_stay_with_the_key() {
    let (mut t, b, key) = Town::with_files();
    let rt = t.w._rt.handle().clone();
    let _on = rt.enter();
    let data = bytes(1_000, 1);
    for m in [1, 2] {
        t.bring(&key, "a", &data).expect("brought");
        let e = with(&b, m, vec![file("x", &data)]);
        assert_eq!(b.events(t.st("a"), vec![e.clone()]), Ok(vec![E::Stored]));
        t.run(2);
        let book = t.open("a").files.as_ref().expect("its files");
        assert_eq!((book.taken_by(key.id()).1, book.taken_by(&b.machine.1).1 > 0), (0, true), "message {m}");
        assert!(t.whole("a", &e.id()));
    }
    assert_eq!(t.on_disk("a"), 1);
}

/// What a bridge brings to a seat that waits for the same bytes ends the wait.
#[test]
fn a_file_brought_is_here_for_every_record() {
    let (mut t, b, key) = Town::with_files();
    let rt = t.w._rt.handle().clone();
    let _on = rt.enter();
    let data = bytes(1_000, 1);
    t.bring(&key, "a", &data).expect("brought");
    let e = with(&b, 1, vec![file("x", &data)]);
    assert_eq!(b.events(t.st("a"), vec![e.clone()]), Ok(vec![E::Stored]));
    t.run(5);
    assert!(!t.whole("b", &e.id()));
    t.bring(&key, "b", &data).expect("brought there too");
    t.run(2);
    assert!(t.whole("b", &e.id()));
    assert!(t.open("b").files.as_ref().expect("its files").wanted().is_empty());
}

/// A reply no seat could sign is not kept: neither one refused before it is
/// written nor one its own store refuses.
#[test]
fn a_refused_reply_leaves_no_draft() {
    let (mut t, b, key) = Town::with_files();
    let rt = t.w._rt.handle().clone();
    let _on = rt.enter();
    let data = bytes(1_000, 1);
    t.bring(&key, "a", &data).expect("brought");
    let e = with(&b, 1, vec![file("x", &data)]);
    assert_eq!(b.events(t.st("a"), vec![e.clone()]), Ok(vec![E::Stored]));
    t.run(5);
    let before = t.open("b").shelf.roots().count();
    let now = t.w.now;
    let gone = person(99);
    for (customer, closes, until) in [(person(1), vec![(e.id(), None)], now + DAY), (person(1), vec![], now), (person(1), vec![], now + 40 * DAY), (gone, vec![], now + DAY)] {
        assert!(t.w.st("b").bots_answer(&customer, &closes, (Some("yes".into()), vec![]), until).is_err(), "{until}");
        assert_eq!(t.open("b").shelf.roots().count(), before, "{until}");
    }
    t.run(5);
    assert_eq!(t.open("a").shelf.roots().count(), before, "nobody else heard of it");
}

/// The files of a reply go out while its text does.
#[test]
fn a_replys_file_goes_out_with_it() {
    let (mut t, b, key) = Town::with_files();
    let rt = t.w._rt.handle().clone();
    let _on = rt.enter();
    let data = bytes(1_000, 1);
    let mut r = t.draft("a", 1, "here");
    r.files = vec![file("a/b.txt", &data)];
    r.version = r.derived_version(&t.w.rid());
    r.sig = t.w.sign("a", &r.signed_bytes(&t.w.rid()));
    let vote = t.reply(&r, &[], t.w.now + 5 * DAY);
    assert_eq!(t.put("a", vec![BotRecord::Reply(r.clone())]), Err(NotPut::FileMissing));
    t.staged(&data);
    t.put("a", vec![BotRecord::Reply(r.clone())]).expect("put up");
    t.w.commit(val(ConsulateOp::Reply(vote)));
    t.live(5);
    let sha = r.files[0].sha256.clone();
    let ask = |sha: &str| ExternalAsk::Bridge(BridgeAsk::File { action: r.version.clone(), sha256: sha.into() });
    let refused = |t: &mut Town, sha: &str| {
        t.meet();
        match t.w.call_beside(&key, "a", ask(sha), &Slot::default()) {
            Ok(ExternalAnswer::Bridge(told)) => told.status,
            other => panic!("{other:?}"),
        }
    };
    assert_eq!(refused(&mut t, &sha), 404, "not before its block counts");
    t.gate();
    assert_eq!(b.action(t.st("a"), &r.version).expect("an action").files, r.files);
    t.meet();
    let (f, got) = t.w.fetch_as(&key, "a", ask(&sha)).expect("the bytes");
    assert_eq!((f.name.0.as_str(), got), ("b.txt", data));
    assert_eq!(refused(&mut t, &"ab".repeat(32)), 404);

    // one under way goes on while the seats hear of the beginning, no longer
    let goes_on = |t: &mut Town| {
        t.meet();
        let slot = Slot::default();
        slot.put(Beside::Again);
        matches!(t.w.call_beside(&key, "a", ask(&sha), &slot), Ok(ExternalAnswer::File(_)))
    };
    t.up("a");
    b.report(t.st("a"), &r.version, begun(2)).expect("begun");
    assert_eq!((refused(&mut t, &sha), goes_on(&mut t)), (409, true));
    t.up("ab");
    t.change(1, CustomerState::Blocked);
    t.up("a");
    assert_eq!((refused(&mut t, &sha), goes_on(&mut t)), (409, false));
}
