// SPDX-License-Identifier: GPL-3.0-or-later

//! Files at the client's door.

use molt_core::ext_store::{message_id, ExtFile, FileState, EXT_FILES_CAP, FILES_MAX};
use molt_storage::ext_blobs::BlobWriter;

use super::super::files::{bytes, file};
use super::*;
use crate::consulate::files::{Beside, Slot};
use crate::ext_store::files::{BlobAt, STAGED_SECS};

/// A file on its way in.
struct Coming {
    ticket: u64,
    to: BlobWriter,
    _alive: std::sync::Arc<()>,
}

fn ask_with(idem: &str, text: Option<&str>, files: Vec<ExtFile>) -> ExternalAsk {
    ExternalAsk::Submit { idempotency_key: x(idem), text: text.map(x), json: None, about: None, files }
}

fn file_ask(id: &str, of: Option<QueueKind>, sha256: &str) -> ExternalAsk {
    ExternalAsk::File { id: x(id), of, sha256: x(sha256) }
}

fn size(b: &[u8]) -> u64 {
    u64::try_from(b.len()).expect("fits")
}

impl World {
    /// Everybody serves and takes files, up to `most` bytes a request.
    fn at_the_door(most: u32) -> Self {
        let mut w = Self::with_files(&ABC);
        w.commit(json!({ "op": "settings", "rev": 1, "retention_secs": RETENTION,
            "limits": { "open": 50, "bytes": most, "per_min": 50, "per_hour": 100, "polls_per_min": 500 } }));
        w.heads(&ABC);
        w
    }

    fn own_key(&self) -> ConsulateKey {
        ConsulateKey::parse(&self.key.to_text()).expect("a key")
    }

    pub(in crate::ext_store::tests) fn call_beside(&mut self, key: &ConsulateKey, name: &str, ask: ExternalAsk, slot: &Slot) -> Door {
        self.st(name).beside = Some(slot.clone());
        let answer = self.call_as(key, name, ask);
        self.st(name).beside = None;
        answer
    }

    fn begin(&mut self, key: &ConsulateKey, name: &str, size: u64) -> Result<Coming, ExternalError> {
        let slot = Slot::default();
        let answer = self.call_beside(key, name, ExternalAsk::FileBegin { size }, &slot)?;
        let (ExternalAnswer::Room { ticket }, Some(Beside::Room(blobs, alive))) = (answer, slot.take()) else { panic!("no room") };
        Ok(Coming { ticket, to: blobs.stage(size).expect("stage"), _alive: alive })
    }

    fn end(&mut self, key: &ConsulateKey, name: &str, mut c: Coming, b: &[u8]) -> Door {
        c.to.push(b).expect("push");
        let slot = Slot::default();
        slot.put(Beside::Whole(c.to.finish().expect("whole")));
        let answer = self.call_beside(key, name, ExternalAsk::FileEnd { ticket: c.ticket }, &slot)?;
        let ExternalAnswer::Room { ticket } = answer else { return Ok(answer) };
        let Some(Beside::Place(blob, scope)) = slot.take() else { panic!("no place") };
        blob.keep(&scope).expect("kept");
        self.call_as(key, name, ExternalAsk::FileKept { ticket })
    }

    pub(in crate::ext_store::tests) fn bring_as(&mut self, key: &ConsulateKey, name: &str, b: &[u8]) -> Door {
        let c = self.begin(key, name, size(b))?;
        self.end(key, name, c, b)
    }

    fn bring(&mut self, name: &str, b: &[u8]) -> Door {
        let key = self.own_key();
        self.bring_as(&key, name, b)
    }

    pub(in crate::ext_store::tests) fn fetch_as(&mut self, key: &ConsulateKey, name: &str, ask: ExternalAsk) -> Result<(ExtFile, Vec<u8>), ExternalError> {
        let slot = Slot::default();
        let ExternalAnswer::File(f) = self.call_beside(key, name, ask, &slot)? else { panic!("no file") };
        let Some(Beside::Bytes(at)) = slot.take() else { panic!("no bytes") };
        let mut from = at.open().expect("open");
        let mut all = Vec::new();
        std::io::Read::read_to_end(&mut from, &mut all).expect("read");
        Ok((f, all))
    }

    fn fetch(&mut self, name: &str, ask: ExternalAsk) -> Result<(ExtFile, Vec<u8>), ExternalError> {
        let key = self.own_key();
        self.fetch_as(&key, name, ask)
    }

    /// An answer of `a` with one file, on every seat.
    fn draft_with(&mut self, id: &str, n: usize, name: &str, b: &[u8]) -> String {
        for seat in ABC {
            self.upload(seat, true, b).expect("room");
        }
        let mut c = self.content(id, "a", n, "yes");
        c.files = vec![file(name, b)];
        c.version = molt_core::ext_store::version_id(&self.rid(), id, Role::Answer, &c.salt, &content_digest(c.text.as_ref(), None, &c.files));
        c.sig = self.sign("a", &c.signed_bytes(&self.rid()));
        let version = c.version.clone();
        let rt = self._rt.handle().clone();
        let _guard = rt.enter();
        self.st("a").ext_put_local(vec![ExtRecord::Content(c)]).expect("put up");
        self.run(4);
        version
    }

    fn foreign(&mut self) -> ConsulateKey {
        let other = ConsulateKey::draw().expect("random");
        self.commit(key_set(&other));
        self.heads(&ABC);
        other
    }
}

/// Room, bytes, and a request that names them. The same request again needs
/// no file, not even at a seat that lacks them.
#[test]
fn a_request_names_what_was_brought_before() {
    let mut w = World::at_the_door(300_000);
    let (one, two) = (bytes(100_000, 1), bytes(9, 2));
    let told = w.bring("a", &one).expect("taken").body();
    assert_eq!(told, json!({ "sha256": file("", &one).sha256, "size": 100_000 }));
    w.bring("a", &two).expect("taken");
    let ask = ask_with("one", None, vec![file("one.bin", &one), file("two.bin", &two)]);
    let (s, created) = w.request_call("a", ask.clone());
    assert!(created, "files alone are a request");
    w.run(6);
    w.skip(STAGED_SECS);
    w.heads(&ABC);
    for name in ["a", "b"] {
        let (again, created) = w.request_call(name, ask.clone());
        assert_eq!((again.id.as_str(), created), (s.id.as_str(), false), "{name}");
        assert_eq!(again.intake, Some(IntakeState::Stored), "{name}: one seat has the files");
        assert_eq!(w.request_call(name, ExternalAsk::Status { id: x(&s.id) }).0.intake, Some(IntakeState::Stored), "{name}");
    }
    let renamed = ask_with("one", None, vec![file("1.bin", &one), file("two.bin", &two)]);
    assert_eq!(code(w.call("a", renamed)), Code::Conflict, "the names are part of it");
    let files = &w.open("b").shelf.root(&hash_of(&s.id)).and_then(|e| e.records().next().map(|h| h.rec.clone()));
    let Some(ExtRecord::Request(r)) = files else { panic!("held") };
    assert_eq!(r.files.len(), 2);
    w.hand("b", &[&one]);
    w.run(6);
    assert_eq!(w.request_call("b", ask.clone()).0.intake, Some(IntakeState::Stored), "half of them");
    w.hand("b", &[&two]);
    w.run(6);
    for name in ABC {
        assert_eq!(w.request_call(name, ask.clone()).0.intake, Some(IntakeState::Replicated), "{name}: two have them");
    }
}

/// What the key has here whole it need not bring again, whoever's record brought
/// it; of another key's file it learns nothing.
#[test]
fn a_file_the_key_has_here_goes_with_a_new_request() {
    let mut w = World::at_the_door(300_000);
    let b = bytes(50_000, 1);
    w.bring("a", &b).expect("taken");
    w.request_call("a", ask_with("one", None, vec![file("x", &b)]));
    w.run(6);
    let next = |idem: &str| ask_with(idem, None, vec![file("y", &b)]);
    assert_eq!(code(w.call("b", next("two"))), Code::FileMissing, "not here yet");
    w.hand("b", &[&b]);
    w.run(2);
    assert!(w.request_call("b", next("two")).1);
    w.restart("b");
    w.run(5);
    w.heads(&ABC);
    assert!(w.request_call("b", next("three")).1, "after a restart");
    let other = w.foreign();
    let theirs = w.call_as(&other, "b", next("one")).expect_err("not its own");
    let nobodys = w.call_as(&other, "b", ask_with("one", None, vec![file("y", &bytes(50_000, 7))])).expect_err("unknown");
    assert_eq!((theirs.code, &theirs), (Code::FileMissing, &nobodys));
}

/// Each upload that was answered has its hour, whatever else names the file,
/// and costs its room once.
#[test]
fn an_upload_keeps_its_file_for_the_hour() {
    let mut w = World::at_the_door(300_000);
    let key = w.own_key();
    let b = bytes(50_000, 1);
    w.bring("a", &b).expect("taken");
    let ask = |idem: &str| ask_with(idem, None, vec![file("x", &b)]);
    let id = w.request_call("a", ask("one")).0.id;
    w.run(6);
    w.commit(json!({ "op": "discard", "request": id, "key": key.id() }));
    w.heads(&ABC);
    w.run(2);
    w.skip(RETENTION - 600);
    w.heads(&ABC);
    for name in ["a", "b"] {
        // whole here already, and at the other seat still on its way
        w.bring(name, &b).expect("again");
        assert_eq!(w.files(name).taken_by(key.id()).1, 50_000, "{name}");
    }
    w.pass(1_200);
    assert!(w.life("a", &id).is_none() && w.life("b", &id).is_none(), "the record went");
    w.heads(&ABC);
    for (name, idem) in [("a", "two"), ("b", "three")] {
        assert!(w.request_call(name, ask(idem)).1, "{name}");
    }
    let c = bytes(60_000, 2);
    w.bring("a", &c).expect("taken");
    w.bring("a", &c).expect("again");
    assert_eq!(w.files("a").taken_by(key.id()).1, 110_000);
    w.pass(STAGED_SECS + 120);
    assert_eq!(w.files("a").taken_by(key.id()).1, 50_000);
}

/// The file takes its place, and is opened, by whoever moves its bytes: a slow
/// disk does not hold up the engine.
#[test]
fn a_call_with_a_file_leaves_the_disk_alone() {
    let mut w = World::at_the_door(300_000);
    let key = w.own_key();
    let b = bytes(50_000, 1);
    let whole = |w: &mut World| w.files("a").blobs.list().expect("list").values().filter(|f| f.whole).count();
    let end = |w: &mut World| {
        let mut c = w.begin(&key, "a", size(&b)).expect("room");
        c.to.push(&b).expect("push");
        let slot = Slot::default();
        slot.put(Beside::Whole(c.to.finish().expect("whole")));
        let answer = w.call_beside(&key, "a", ExternalAsk::FileEnd { ticket: c.ticket }, &slot).expect("a place");
        let (ExternalAnswer::Room { ticket }, Some(Beside::Place(blob, scope))) = (answer, slot.take()) else { panic!("no place") };
        (ticket, blob, scope, c._alive)
    };
    let (ticket, blob, scope, alive) = end(&mut w);
    assert_eq!(whole(&mut w), 0, "not yet");
    blob.keep(&scope).expect("kept");
    // no look takes it for one nobody wants
    w.pass(300);
    assert_eq!(whole(&mut w), 1);
    w.heads(&ABC);
    assert_eq!(code(w.call("a", ask_with("one", None, vec![file("x", &b)]))), Code::FileMissing, "it was not answered");
    w.call("a", ExternalAsk::FileKept { ticket }).expect("taken");
    drop(alive);
    w.run(2);
    assert_eq!((whole(&mut w), w.files("a").taken_by(key.id()).1), (1, 50_000));
    w.pass(STAGED_SECS + 120);
    assert_eq!(whole(&mut w), 0);
    w.heads(&ABC);
    // the key goes while the file takes its place
    let (ticket, blob, scope, alive) = end(&mut w);
    blob.keep(&scope).expect("kept");
    w.commit(json!({ "op": "key_revoke", "key": key.id() }));
    assert_eq!(code(w.call("a", ExternalAsk::FileKept { ticket })), Code::InvalidKey);
    drop(alive);
    w.run(1);
    assert_eq!((whole(&mut w), w.files("a").taken_by(key.id()).1), (0, 0));
}

/// Another key's, a member's, another size, an hour later, after a restart:
/// each reads the same, and nothing is kept of the request.
#[test]
fn a_request_with_a_file_that_is_not_here_is_refused() {
    let mut w = World::at_the_door(300_000);
    let b = bytes(50, 1);
    let ask = |b: &[u8]| ask_with("one", Some("t"), vec![file("x", b)]);
    let refused = |w: &mut World, why: &str| {
        let e = w.call("a", ask(&b)).expect_err(why);
        assert_eq!((e.code, e.message.as_str()), (Code::FileMissing, "file not uploaded"), "{why}");
    };
    refused(&mut w, "never came");
    w.upload("a", true, &b).expect("a member's");
    refused(&mut w, "a member's");
    let other = w.foreign();
    w.bring_as(&other, "a", &b).expect("taken");
    refused(&mut w, "another key's");
    w.bring("a", &b).expect("taken");
    let mut wrong = file("x", &b);
    wrong.size += 1;
    assert_eq!(code(w.call("a", ask_with("one", None, vec![wrong]))), Code::FileMissing, "another size");
    w.skip(STAGED_SECS + 60);
    w.heads(&ABC);
    refused(&mut w, "an hour later");
    w.bring("a", &b).expect("taken");
    w.restart("a");
    w.run(5);
    w.heads(&ABC);
    refused(&mut w, "after a restart");
    assert_eq!(w.open("a").shelf.roots().count(), 0);
    w.bring("a", &b).expect("taken");
    assert!(w.request_call("a", ask(&b)).1);
}

/// The key's size holds for one file, and for text, JSON and files together;
/// text and JSON keep their own bound.
#[test]
fn the_size_of_a_key_counts_its_files() {
    let mut w = World::serving(&ABC);
    for n in ABC {
        w.declare(n, &[EXT_FILES_CAP]);
    }
    let key = w.own_key();
    assert_eq!(w.begin(&key, "a", 65_537).err().map(|e| e.code), Some(Code::TooLarge), "nobody voted for more");
    drop(w.begin(&key, "a", 65_536).expect("room"));

    let mut w = World::at_the_door(100_000);
    assert_eq!(w.begin(&key, "a", 1).err().map(|e| e.code), Some(Code::InvalidKey), "of another republic");
    let key = w.own_key();
    let e = w.begin(&key, "a", 0).err().expect("empty");
    assert_eq!((e.code, e.message.as_str()), (Code::BadRequest, "file: empty"));
    let (big, small) = (bytes(99_990, 1), bytes(1, 2));
    w.bring("a", &big).expect("taken");
    w.bring("a", &small).expect("taken");
    let long = "t".repeat(11);
    assert_eq!(code(w.call("a", ask_with("one", Some(&long), vec![file("x", &big)]))), Code::TooLarge);
    assert!(w.request_call("a", ask_with("one", Some(&long[1..]), vec![file("x", &big)])).1);
    let text = "t".repeat(65_537);
    assert_eq!(code(w.call("a", ask_with("two", Some(&text), vec![file("x", &small)]))), Code::TooLarge);
    let many = vec![file("x", &small); FILES_MAX + 1];
    assert_eq!(w.call("a", ask_with("two", None, many)).expect_err("nine").message, "files: at most 8");
    let mut huge = file("x", &small);
    huge.size = u64::MAX;
    assert_eq!(code(w.call("a", ask_with("two", None, vec![huge.clone(), huge]))), Code::TooLarge);
}

/// Four at once per key; one that broke off gives its place and room back.
#[test]
fn uploads_that_break_off_leave_nothing() {
    let mut w = World::at_the_door(300_000);
    let key = w.own_key();
    let mut coming: Vec<Coming> = (0..4).map(|_| w.begin(&key, "a", 1_000).expect("room")).collect();
    assert_eq!(w.begin(&key, "a", 1_000).err().map(|e| e.code), Some(Code::Busy));
    let other = w.foreign();
    drop(w.begin(&other, "a", 1_000).expect("its own four"));
    coming[0].to.push(&[1; 999]).expect("push");
    drop(coming.pop());
    let last = w.begin(&key, "a", 1_000).expect("the place is free");
    drop((coming, last));
    w.run(1);
    assert_eq!(w.files("a").taken_by(key.id()), (0, 0));
    assert_eq!(w.files("a").blobs.list().expect("list").len(), 0);
}

#[test]
fn a_full_shelf_and_an_older_seat_are_told_apart() {
    let mut w = World::at_the_door(300_000);
    let key = w.own_key();
    w.st("a").session.settings.external_files_bytes = 400_000;
    w.bring("a", &bytes(80_000, 1)).expect("room");
    w.request_call("a", ask_with("zero", None, vec![file("x", &bytes(80_000, 1))]));
    w.run(1);
    let e = w.begin(&key, "a", 10_001).err().expect("full");
    assert_eq!((e.code, e.code.http(), e.retry_after_seconds), (Code::NoRoom, 507, Some(3_600)));
    w.bring("a", &bytes(10_000, 2)).expect("the rest");
    w.declare("c", &[]);
    let taken = |w: &mut World| w.call("a", ExternalAsk::Capabilities).expect("a report").body()["files"].clone();
    assert_eq!(taken(&mut w), json!({ "accepted": false, "max_bytes": 300_000, "max_files": 8 }));
    for e in [
        w.begin(&key, "a", 1).err().expect("refused"),
        w.call("a", ask_with("one", None, vec![file("x", &bytes(10_000, 2))])).expect_err("refused"),
    ] {
        assert_eq!((e.code, e.message.as_str()), (Code::FilesUnavailable, "files are not taken yet"), "names nobody");
    }
    assert!(w.request_call("a", submission("two", "t")).1, "without files as ever");
    w.declare("c", &[EXT_FILES_CAP]);
    assert_eq!(taken(&mut w)["accepted"], true);
}

/// What no request names has little room: a quarter of it for all keys, an
/// eighth of its own quarter for one, and always one file.
#[test]
fn what_no_request_names_has_little_room() {
    let mut w = World::at_the_door(300_000);
    w.st("a").session.settings.external_files_bytes = 3_200_000;
    let key = w.own_key();
    w.bring("a", &bytes(200_000, 1)).expect("the first");
    let code_of = |r: Result<Coming, ExternalError>| r.err().map(|e| e.code);
    assert_eq!(w.bring("a", &bytes(1, 9)).expect_err("over the key's eighth").code, Code::NoRoom);
    w.request_call("a", ask_with("one", None, vec![file("x", &bytes(200_000, 1))]));
    w.run(1);
    w.bring("a", &bytes(60_000, 2)).expect("the first is named");
    w.bring("a", &bytes(40_000, 3)).expect("an eighth");
    assert_eq!(w.bring("a", &bytes(1, 9)).expect_err("a new one").code, Code::NoRoom);
    w.bring("a", &bytes(40_000, 3)).expect("one that is here");
    // which one it is shows at its end, so only one of them at a time
    let one = w.begin(&key, "a", 60_000).expect("it may be here");
    assert_eq!(code_of(w.begin(&key, "a", 1)), Some(Code::NoRoom));
    w.end(&key, "a", one, &bytes(60_000, 2)).expect("it is");
    let mut coming = Vec::new();
    for n in 0..7 {
        let other = w.foreign();
        coming.push(w.begin(&other, "a", 100_000).unwrap_or_else(|e| panic!("{n}: {e:?}")));
    }
    let last = w.foreign();
    assert_eq!(w.bring_as(&last, "a", &bytes(1, 9)).expect_err("over the quarter of all").code, Code::NoRoom);
    w.upload("a", true, &bytes(300_000, 4)).expect("members are not in it");
}

/// The end of an upload gives room back; who waits for it gets it then.
#[test]
fn room_an_upload_gives_back_is_used() {
    let mut w = World::at_the_door(300_000);
    w.st("a").session.settings.external_files_bytes = 400_000;
    let (key, b, more) = (w.own_key(), bytes(40_000, 1), bytes(30_000, 2));
    w.bring("a", &b).expect("taken");
    w.request_call("a", ask_with("one", None, vec![file("x", &b)]));
    w.run(3);
    let again = w.begin(&key, "a", 40_000).expect("room");
    let late = w.submit_files("b", "two", &[("y", &more)]);
    w.run(4);
    let state = |w: &mut World| w.views("a", &late)[0].state;
    assert_eq!(state(&mut w), FileState::NoRoom);
    w.end(&key, "a", again, &b).expect("here already");
    w.run(2);
    assert_eq!(state(&mut w), FileState::UnderWay);
}

/// With its key goes what a client left here unnamed.
#[test]
fn a_revoked_key_leaves_no_files() {
    let mut w = World::at_the_door(300_000);
    let (key, other) = (w.own_key(), w.foreign());
    let (named, not) = (bytes(50_000, 1), bytes(60_000, 2));
    for b in [&named, &not] {
        w.bring("a", b).expect("taken");
    }
    w.request_call("a", ask_with("one", None, vec![file("x", &named)]));
    w.bring_as(&other, "a", &not).expect("taken");
    let c = w.begin(&key, "a", 70_000).expect("room");
    w.commit(json!({ "op": "key_revoke", "key": key.id() }));
    drop(c);
    w.run(2);
    assert_eq!((w.files("a").taken_by(key.id()).1, w.files("a").taken_by(other.id()).1), (50_000, 60_000));
    assert_eq!(w.files("a").blobs.list().expect("list").len(), 2);
}

/// A client with four uploads open and its room used up is no reason to refuse
/// a member's file for it.
#[test]
fn a_client_does_not_keep_members_from_attaching() {
    let mut w = World::at_the_door(300_000);
    let key = w.own_key();
    let _coming: Vec<Coming> = (0..4).map(|_| w.begin(&key, "a", 1_000).expect("room")).collect();
    w.upload("a", true, b"x").expect("a place of its own");
    w.st("a").session.settings.external_files_bytes = 400_000;
    w.upload("a", true, &bytes(80_000, 1)).expect("room of its own");
}

/// While a file goes out the key and the answer are looked at again; that costs
/// the client no call.
#[test]
fn a_download_ends_with_what_allows_it() {
    let mut w = World::at_the_door(300_000);
    let (first, second) = (bytes(1_000, 1), bytes(1_000, 2));
    let id = w.request_call("a", submission("one", "t")).0.id;
    w.run(6);
    let v1 = w.draft_with(&id, 1, "a", &first);
    let v2 = w.draft_with(&id, 2, "b", &second);
    let without = w.b.clone();
    w.commit(answer(&w, &id, &v1));
    w.heads(&ABC);
    w.run(6);
    let key = w.own_key();
    let again = |w: &mut World| {
        let slot = Slot::default();
        slot.put(Beside::Again);
        w.call_beside(&key, "a", file_ask(&v1, None, &file("", &first).sha256), &slot).map(|_| assert!(slot.take().is_none(), "nothing to open"))
    };
    for _ in 0..600 {
        again(&mut w).expect("no call of the client's");
    }
    w.commit(json!({ "op": "key_revoke", "key": key.id() }));
    assert_eq!(code(again(&mut w).map(|()| ExternalAnswer::Room { ticket: 0 })), Code::InvalidKey);
    for name in ABC {
        w.st(name).adopt_chain(without.blocks.clone());
    }
    w.b = without;
    w.run(5);
    w.commit(answer(&w, &id, &v2));
    w.heads(&ABC);
    w.run(2);
    assert_eq!(code(again(&mut w).map(|()| ExternalAnswer::Room { ticket: 0 })), Code::NotFound, "displaced");
}

/// Four megabytes at most go out after that.
#[test]
fn a_download_is_cut_off() {
    let mut w = World::at_the_door(300_000);
    let b = bytes(9_000_000, 1);
    let (name, blobs) = {
        let blobs = w.files("a").blobs.clone();
        let mut to = blobs.stage(size(&b)).expect("stage");
        to.push(&b).expect("push");
        (to.finish().expect("whole").keep("x").expect("kept"), blobs)
    };
    let f = file("x", &b);
    let got = |allowed: usize| {
        let at = BlobAt::new(&blobs, &name, &f.sha256, f.size);
        let asked = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let f = f.clone();
        w._rt.block_on(async move {
            let still = move || {
                let n = asked.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                async move { n < allowed }
            };
            let mut from = crate::consulate::files::send(f, at, still).await.expect("begun");
            let mut n = 0;
            while let Some(piece) = from.pieces.recv().await {
                n += piece.len();
            }
            n
        })
    };
    assert_eq!(got(usize::MAX), 9_000_000);
    let one = got(0);
    assert!((3_900_000..=4_200_000).contains(&one), "{one}");
    assert_eq!(got(1), 2 * one);
}

/// The key is asked again once the bytes are here.
#[test]
fn a_key_revoked_meanwhile_stages_nothing() {
    let mut w = World::at_the_door(300_000);
    let (key, other) = (w.own_key(), w.foreign());
    let b = bytes(70_000, 1);
    let c = w.begin(&key, "a", size(&b)).expect("room");
    let theirs = w.begin(&other, "a", size(&b)).expect("room");
    // a ticket is its key's
    let (mine, stolen) = (theirs.ticket, Coming { ticket: c.ticket, ..theirs });
    assert_ne!(mine, stolen.ticket);
    assert_eq!(code(w.end(&other, "a", stolen, &b)), Code::NotFound);
    w.commit(json!({ "op": "key_revoke", "key": key.id() }));
    assert_eq!(code(w.end(&key, "a", c, &b)), Code::InvalidKey);
    w.run(1);
    assert_eq!((w.files("a").taken_by(key.id()).1, w.files("a").blobs.list().expect("list").len()), (0, 0));
}

#[test]
fn only_a_released_answer_gives_its_files() {
    let mut w = World::at_the_door(300_000);
    let (question, first, second) = (bytes(5, 9), bytes(100_000, 1), bytes(60, 2));
    w.bring("a", &question).expect("taken");
    let id = w.request_call("a", ask_with("one", None, vec![file("q", &question)])).0.id;
    let id = id.as_str();
    w.run(6);
    // the other seats get the question's file as from the wire
    for n in ["b", "c"] {
        w.upload(n, false, &question).expect("room");
    }
    let v1 = w.draft_with(id, 1, "../a\u{202e}b.pdf", &first);
    let v2 = w.draft_with(id, 2, "b.pdf", &second);
    let (s1, s2) = (file("", &first).sha256, file("", &second).sha256);
    assert_eq!(w.fetch("a", file_ask(&v1, None, &s1)).expect_err("a draft").code, Code::NotFound);
    let without = w.b.clone();
    w.commit(answer(&w, id, &v1));
    w.heads(&ABC);
    w.run(6);
    let told = w.result("a", id);
    assert_eq!((told.files.len(), told.files[0].name.0.as_str(), told.files[0].size), (1, "ab.pdf", 100_000));
    // nor is a file opened by the call that asks for it
    let on_disk = w.seats[w.at("a")].dir.join("consulate").join("files");
    std::fs::rename(&on_disk, on_disk.with_extension("gone")).expect("moved");
    let slot = Slot::default();
    let key = w.own_key();
    w.call_beside(&key, "a", file_ask(&v1, None, &s1), &slot).expect("released");
    let Some(Beside::Bytes(at)) = slot.take() else { panic!("no bytes") };
    assert!(at.open().is_err());
    std::fs::rename(on_disk.with_extension("gone"), &on_disk).expect("back");
    for of in [None, Some(QueueKind::Answer)] {
        let (f, got) = w.fetch("a", file_ask(&v1, of, &s1)).expect("released");
        assert_eq!((f, got == first), (told.files[0].clone(), true));
    }
    let other = w.foreign();
    let refused = [
        file_ask(&v1, Some(QueueKind::Message), &s1),
        file_ask(&v1, None, &s2),
        file_ask(&v1, None, "x"),
        file_ask(&v2, None, &s2),
        file_ask(id, None, &file("", &question).sha256),
        file_ask(id, None, &s1),
        file_ask("x", None, &s1),
    ];
    for ask in refused {
        assert_eq!(w.fetch("a", ask.clone()).expect_err("refused").code, Code::NotFound, "{ask:?}");
    }
    assert_eq!(w.fetch_as(&other, "a", file_ask(&v1, None, &s1)).expect_err("foreign").code, Code::NotFound);
    // displaced
    let key_block = w.b.blocks.last().cloned();
    assert!(key_block.is_some());
    for name in ABC {
        w.st(name).adopt_chain(without.blocks.clone());
    }
    w.b = without;
    w.run(5);
    w.heads(&ABC);
    assert_eq!(w.fetch("a", file_ask(&v1, None, &s1)).expect_err("displaced").code, Code::NotFound);
    w.commit(answer(&w, id, &v2));
    w.heads(&ABC);
    w.run(2);
    assert_eq!(w.fetch("a", file_ask(&v1, None, &s1)).expect_err("displaced").code, Code::NotFound);
    assert_eq!(w.fetch("a", file_ask(&v2, None, &s2)).expect("the new one").1, second);
}

#[test]
fn a_message_gives_its_files_once_it_left() {
    let mut w = World::at_the_door(300_000);
    let b = bytes(50_000, 1);
    let sha = file("", &b).sha256;
    for seat in ABC {
        w.upload(seat, true, &b).expect("room");
    }
    let mut m = w.message("a", 1, None, 0);
    m.files = vec![file("news.txt", &b)];
    m.id = message_id(&w.rid(), &m.key, None, &m.salt, &content_digest(m.text.as_ref(), None, &m.files));
    m.sig = w.sign("a", &m.signed_bytes(&w.rid()));
    let id = m.id.clone();
    let rt = w._rt.handle().clone();
    let _guard = rt.enter();
    w.st("a").ext_put_local(vec![ExtRecord::Message(m)]).expect("written");
    w.run(6);
    assert_eq!(w.fetch("a", file_ask(&id, None, &sha)).expect_err("not sent").code, Code::NotFound);
    w.commit(send(&w, &id));
    w.heads(&ABC);
    w.run(2);
    let body = w.call("a", ExternalAsk::Message { id: x(&id) }).expect("sent").body();
    assert_eq!(body["files"], json!([{ "name": "news.txt", "mime": "text/plain", "size": 50_000, "sha256": sha }]));
    assert_eq!(w.fetch("b", file_ask(&id, Some(QueueKind::Message), &sha)).expect("sent").1, b);
    assert_eq!(w.fetch("b", file_ask(&id, Some(QueueKind::Answer), &sha)).expect_err("no answer").code, Code::NotFound);
}

/// Uploads and downloads leave the budget for polls alone and have their own.
#[test]
fn files_are_counted_on_their_own() {
    let mut w = World::at_the_door(300_000);
    let key = w.own_key();
    w.commit(json!({ "op": "settings", "rev": 2, "retention_secs": RETENTION,
        "limits": { "open": 50, "bytes": 1_024, "per_min": 5, "per_hour": 50, "polls_per_min": 10 } }));
    w.heads(&ABC);
    for n in 0..10 {
        let c = w.begin(&key, "a", 1).unwrap_or_else(|e| panic!("{n}: {e:?}"));
        drop(c);
    }
    assert_eq!(w.begin(&key, "a", 1).err().map(|e| e.code), Some(Code::RateLimited));
    assert_eq!(w.fetch("a", file_ask("x", None, "x")).expect_err("the same count").code, Code::RateLimited);
    w.call("a", ExternalAsk::Queue).expect("a poll");
}
