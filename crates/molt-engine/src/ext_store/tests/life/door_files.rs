// SPDX-License-Identifier: GPL-3.0-or-later

//! Files at the client's door.

use molt_core::ext_store::{message_id, ExtFile, EXT_FILES_CAP, FILES_MAX};
use molt_storage::ext_blobs::BlobWriter;

use super::super::files::{bytes, file};
use super::*;
use crate::consulate::files::{Beside, Slot};
use crate::ext_store::files::STAGED_SECS;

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

    fn call_beside(&mut self, key: &ConsulateKey, name: &str, ask: ExternalAsk, slot: &Slot) -> Door {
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
        self.call_beside(key, name, ExternalAsk::FileEnd { ticket: c.ticket }, &slot)
    }

    fn bring_as(&mut self, key: &ConsulateKey, name: &str, b: &[u8]) -> Door {
        let c = self.begin(key, name, size(b))?;
        self.end(key, name, c, b)
    }

    fn bring(&mut self, name: &str, b: &[u8]) -> Door {
        let key = self.own_key();
        self.bring_as(&key, name, b)
    }

    fn fetch_as(&mut self, key: &ConsulateKey, name: &str, ask: ExternalAsk) -> Result<(ExtFile, Vec<u8>), ExternalError> {
        let slot = Slot::default();
        let ExternalAnswer::File(f) = self.call_beside(key, name, ask, &slot)? else { panic!("no file") };
        let Some(Beside::Bytes(mut from)) = slot.take() else { panic!("no bytes") };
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
    }
    let renamed = ask_with("one", None, vec![file("1.bin", &one), file("two.bin", &two)]);
    assert_eq!(code(w.call("a", renamed)), Code::Conflict, "the names are part of it");
    let files = &w.open("b").shelf.root(&hash_of(&s.id)).and_then(|e| e.records().next().map(|h| h.rec.clone()));
    let Some(ExtRecord::Request(r)) = files else { panic!("held") };
    assert_eq!(r.files.len(), 2);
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
