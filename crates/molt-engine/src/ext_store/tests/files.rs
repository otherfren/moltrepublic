// SPDX-License-Identifier: GPL-3.0-or-later

//! Records with files: held only once every file is whole here.

use std::io::Read;

use molt_core::ext_store::{Book, ExtFile, FileState, FileView, EXT_FILES_CAP};
use molt_core::{Command, Reply};

use super::*;
use crate::ext_store::files::{FileBook, STAGED_SECS};

pub(super) fn bytes(n: usize, seed: u8) -> Vec<u8> {
    (0..n).map(|i| u8::try_from((i / 251 + i) % 256).expect("a byte") ^ seed).collect()
}

pub(super) fn file(name: &str, b: &[u8]) -> ExtFile {
    let size = u64::try_from(b.len()).expect("fits");
    ExtFile { name: ExtText(name.into()), mime: ExtText("text/plain".into()), size, sha256: molt_core::ext_store::sha256_hex(b) }
}

fn sum(files: &[ExtFile]) -> u64 {
    files.iter().map(|f| f.size).sum()
}

impl World {
    pub(super) fn with_files(names: &[&str]) -> Self {
        let mut w = Self::new(names);
        for n in names {
            w.declare(n, &[EXT_FILES_CAP]);
        }
        w
    }

    /// Everybody hears what the build of `name` reads.
    pub(super) fn declare(&mut self, name: &str, caps: &[&str]) {
        let rt = self._rt.handle().clone();
        let _guard = rt.enter();
        self.next += 1;
        let (at, caps): (_, Vec<String>) = (T0 + self.next, caps.iter().map(|c| (*c).to_string()).collect());
        for s in self.seats.iter_mut().filter(|s| s.name != name) {
            s.st.cmd_net_mirror_decl(&name.to_string(), true, 0, at, caps.clone(), 0, "").expect("heard");
        }
    }

    pub(super) fn files(&mut self, name: &str) -> &mut FileBook {
        self.open(name).files.as_mut().expect("its files")
    }

    /// A file comes in at `name`, as a door would bring it.
    pub(super) fn upload(&mut self, name: &str, ours: bool, b: &[u8]) -> Result<(), NotPut> {
        let key = self.key.id().to_string();
        let size = u64::try_from(b.len()).expect("fits");
        let (ticket, blobs) = self.st(name).ext_file_begin::<Consulate>(&key, ours, size)?;
        let mut w = blobs.stage(size).expect("stage");
        w.push(b).expect("push");
        let blob = w.finish().expect("whole");
        self.st(name).ext_file_staged::<Consulate>(ticket, Some(blob)).map(drop)
    }

    pub(super) fn request_with(&self, idem: &str, files: Vec<ExtFile>) -> Request {
        let mut r = self.request(idem, "hello");
        r.files = files;
        let digest = content_digest(r.text.as_ref(), None, &r.files);
        r.id = request_id(&self.rid(), &r.key, idem, None, &r.salt, &digest);
        r.key_sig = self.key.sign_request(&self.rid(), &r.id);
        r
    }

    pub(super) fn put_in(&mut self, via: &str, r: Request) -> Result<String, Why> {
        let rt = self._rt.handle().clone();
        let _guard = rt.enter();
        let (id, epoch) = (r.id.clone(), self.st(via).consulate_mode().rev);
        let intake = self.intake(&id, via, self.now, epoch);
        self.st(via).ext_put_local(vec![ExtRecord::Request(r), intake]).map(|()| id)
    }

    /// A request with these files, taken in at `via`.
    pub(super) fn submit_files(&mut self, via: &str, idem: &str, files: &[(&str, &[u8])]) -> String {
        for (_, b) in files {
            self.upload(via, false, b).expect("room");
        }
        let r = self.request_with(idem, files.iter().map(|(n, b)| file(n, b)).collect());
        self.put_in(via, r).expect("taken in")
    }

    /// `name` gets every file it waits for out of `from` these.
    pub(super) fn hand(&mut self, name: &str, from: &[&[u8]]) {
        let now = self.st(name).ext_clock();
        for want in self.files(name).wanted() {
            let Some(b) = from.iter().find(|b| file("", b).sha256 == want.id.sha256) else { continue };
            let book = self.files(name);
            let mut part = book.blobs.resume(&want.name, &want.id.sha256, want.id.size).expect("begin");
            for (i, piece) in b.chunks(molt_storage::ext_blobs::BLOB_PIECE).enumerate() {
                part.put(u32::try_from(i).expect("fits"), piece).expect("put");
            }
            part.finish().expect("whole");
            let roots = book.landed(&want.id, 1, true, now);
            self.open(name).touched.extend(roots);
        }
    }

    fn stored(&mut self, name: &str, id: &str, by: &str) -> Option<bool> {
        self.mark(name, id, by).map(|m| m.stored)
    }

    pub(super) fn views(&mut self, name: &str, id: &str) -> Vec<FileView> {
        match self.st(name).handle(Command::ConsulateRead { id: id.to_string() }).expect("read") {
            Reply::ConsulateItem(v) => v.row.external.expect("a request").files,
            other => panic!("{other:?}"),
        }
    }

    fn blobs(&mut self, name: &str) -> usize {
        self.files(name).blobs.list().expect("list").len()
    }
}

/// How long a file still takes is said only while pieces come, and one waits
/// for those before it.
#[test]
fn the_time_left_counts_the_files_before_it() {
    let mut w = World::with_files(&["a", "b"]);
    let (x, y, z) = (bytes(100_000, 1), bytes(50_000, 2), bytes(10, 3));
    let id = w.submit_files("a", "one", &[("x", &x), ("y", &y), ("z", &z)]);
    w.run(4);
    let left = |w: &mut World| w.views("b", &id).iter().map(|f| f.secs_left).collect::<Vec<_>>();
    assert_eq!(left(&mut w), [None; 3], "no piece came yet");
    w.hand("b", &[&x]);
    w.run(1);
    let secs = |n: &[u8]| u64::from(molt_net::file_plane::Manifest::piece_count_for(u64::try_from(n.len()).expect("fits"))) * 15;
    assert_eq!(left(&mut w), [None, Some(secs(&y)), Some(secs(&y) + secs(&z))]);
    w.skip(700);
    assert_eq!(left(&mut w), [None; 3], "it stands still");
    w.hand("b", &[&y, &z]);
    w.run(1);
    assert_eq!(left(&mut w), [None; 3], "all are here");
}

/// The record goes ahead; a seat says it holds the request only once both files
/// are whole on its disk, and says so again after a restart.
#[test]
fn a_request_is_replicated_once_its_files_are() {
    let mut w = World::with_files(&["a", "b", "c"]);
    let (x, y) = (bytes(100_000, 1), bytes(10, 2));
    let id = w.submit_files("a", "one", &[("x.txt", &x), ("y.txt", &y)]);
    w.run(4);
    assert_eq!((w.stored("a", &id, "a"), w.stored("a", &id, "b")), (Some(true), Some(false)));
    let states = |w: &mut World, n: &str| w.views(n, &id).iter().map(|f| f.state).collect::<Vec<_>>();
    assert_eq!(states(&mut w, "a"), [FileState::Here; 2]);
    assert_eq!(states(&mut w, "b"), [FileState::UnderWay; 2]);
    w.hand("b", &[&x]);
    w.run(4);
    assert_eq!(states(&mut w, "b"), [FileState::Here, FileState::UnderWay]);
    assert_eq!(w.stored("a", &id, "b"), Some(false), "one is missing");
    w.restart("b");
    w.run(4);
    assert_eq!(states(&mut w, "b"), [FileState::Here, FileState::UnderWay], "found on the disk");
    w.hand("b", &[&y]);
    w.run(4);
    assert_eq!((w.stored("a", &id, "b"), w.stored("a", &id, "c")), (Some(true), Some(false)));
    w.restart("b");
    w.run(4);
    assert_eq!(w.stored("a", &id, "b"), Some(true));
    let o = w.open("b");
    let (root, rec) = (hash_of(&id), o.shelf.root(&hash_of(&id)).and_then(|e| e.records().next()).expect("held").hash);
    let (st, sha) = (&w.seats[1].st, file("", &x).sha256);
    let o = st.ext.open.as_ref().expect("open");
    let mut back = Vec::new();
    st.ext_file_at(o, &root, &rec, &sha).expect("whole").open().expect("opens").read_to_end(&mut back).expect("read");
    assert_eq!(back, x);
}

/// One seat on another build, or one never heard: nothing is taken in, and the
/// refusal names them. What was taken in before goes on.
#[test]
fn no_file_is_taken_in_before_every_seat_reads_them() {
    let mut w = World::new(&["a", "b", "c"]);
    assert_eq!(w.upload("a", false, b"x"), Err(NotPut::FilesUnready));
    assert_eq!(w.st("a").ext_files_unready().as_deref(), Some("b, c"));
    w.declare("b", &[EXT_FILES_CAP]);
    w.declare("c", &["another"]);
    assert_eq!(w.st("a").ext_files_unready().as_deref(), Some("c"));
    w.declare("c", &[EXT_FILES_CAP]);
    w.upload("a", false, b"x").expect("taken");
    w.upload("a", false, b"z").expect("taken");
    let id = { let r = w.request_with("one", vec![file("x", b"x")]); w.put_in("a", r).expect("taken in") };
    w.declare("c", &[]);
    let r = w.request_with("two", vec![file("z", b"z")]);
    assert_eq!(w.put_in("a", r), Err(Why::FilesUnready("c".to_string())));
    let plain = w.request_with("three", vec![]);
    w.put_in("a", plain).expect("without files as ever");
    w.run(4);
    assert!(w.open("b").shelf.root(&hash_of(&id)).is_some(), "it still travels");
    w.hand("b", &[b"x"]);
    w.run(4);
    assert_eq!(w.stored("a", &id, "b"), Some(true));
    assert!(w.st("a").restore_needs_files() && w.st("b").restore_needs_files());
}

/// What a record names has to be here, under the same key and by the same way:
/// a client learns nothing of the members' files.
#[test]
fn a_record_names_only_what_came_in_for_it() {
    let mut w = World::with_files(&["a", "b", "c"]);
    let r = |w: &World| w.request_with("one", vec![file("x", b"draft")]);
    let ask = r(&w);
    assert_eq!(w.put_in("a", ask), Err(Why::FileMissing));
    w.upload("a", true, b"draft").expect("a member's");
    let ask = r(&w);
    assert_eq!(w.put_in("a", ask), Err(Why::FileMissing));
    let mut other = r(&w);
    w.upload("a", false, b"draft").expect("the client's");
    other.files[0].size += 1;
    let other = w.request_with("one", other.files);
    assert_eq!(w.put_in("a", other), Err(Why::FileMissing), "another size is another file");
    let ask = r(&w);
    let id = w.put_in("a", ask).expect("taken in");
    w.run(4);
    assert!(w.open("b").shelf.root(&hash_of(&id)).is_some());
}

/// The answer's files count for the vote and the release, not for what the
/// request itself is.
#[test]
fn a_vote_and_a_release_wait_for_the_files() {
    let mut w = World::with_files(&["a", "b", "c"]);
    let (q, a) = (bytes(50, 3), bytes(60, 4));
    let id = w.submit_files("a", "one", &[("q", &q)]);
    w.upload("a", true, &a).expect("room");
    let mut c = w.content(&id, "a", 7, "yes");
    c.files = vec![file("a", &a)];
    c.version = version_id(&w.rid(), &id, Role::Answer, &c.salt, &content_digest(c.text.as_ref(), None, &c.files));
    c.sig = w.sign("a", &c.signed_bytes(&w.rid()));
    let version = c.version.clone();
    let rt = w._rt.handle().clone();
    let _guard = rt.enter();
    w.st("a").ext_put_local(vec![ExtRecord::Content(c)]).expect("put up");
    w.run(4);
    let vote = answer(&w, &id, &version);
    assert_eq!(w.st("a").ext_sign_blocker(&vote), None);
    assert_eq!(w.st("b").ext_sign_blocker(&vote), Some(Why::FilesAwaited));
    let no = discard(&w, &id);
    assert_eq!(w.st("b").ext_sign_blocker(&no), None, "a refusal needs none");
    w.hand("b", &[&a]);
    w.run(2);
    assert_eq!(w.st("b").ext_sign_blocker(&vote), Some(Why::FilesAwaited), "the question is not whole");
    w.hand("b", &[&q]);
    w.run(2);
    assert_eq!(w.st("b").ext_sign_blocker(&vote), None);
    // c has the request only
    w.hand("c", &[&q]);
    w.run(2);
    assert_eq!(w.stored("a", &id, "c"), Some(true), "a draft's files are no part of it");
    w.commit(vote);
    w.finalize();
    w.run(3);
    assert!(w.life("b", &id).expect("held").let_out);
    assert!(!w.life("c", &id).expect("held").let_out, "it does not leave without its file");
    w.hand("c", &[&a]);
    w.run(3);
    assert!(w.life("c", &id).expect("held").let_out);
}

/// A record goes and takes its files along; one another record names stays.
#[test]
fn files_go_with_their_record() {
    let mut w = World::with_files(&["a", "b", "c"]);
    let (x, y) = (bytes(20, 1), bytes(30, 2));
    let one = w.submit_files("a", "one", &[("x", &x), ("y", &y)]);
    let two = w.submit_files("a", "two", &[("x", &x)]);
    w.run(4);
    w.hand("b", &[&x, &y]);
    assert_eq!((w.blobs("a"), w.blobs("b")), (2, 2), "one file, two records");
    let no = discard(&w, &one);
    w.commit(no);
    w.finalize();
    w.run(3);
    w.skip(RETENTION + 60);
    for n in ["a", "b"] {
        assert!(w.open(n).shelf.root(&hash_of(&one)).is_none());
        assert!(w.open(n).shelf.root(&hash_of(&two)).is_some());
        assert_eq!(w.blobs(n), 1);
        assert_eq!(w.files(n).taken_by("").0, 4_096);
    }
}

/// An upload nobody names goes after an hour; what a crash left goes too.
#[test]
fn what_no_record_names_does_not_stay() {
    let mut w = World::with_files(&["a", "b", "c"]);
    w.upload("a", false, b"x").expect("room");
    let key = w.key.id().to_string();
    w.st("a").ext_file_begin::<Consulate>(&key, false, 100).expect("room");
    assert_eq!(w.files("a").taken_by(&key), (8_192, 8_192));
    w.skip(STAGED_SECS - 60);
    assert_eq!(w.blobs("a"), 1);
    w.skip(120);
    assert_eq!((w.blobs("a"), w.files("a").taken_by(&key)), (0, (0, 0)));
    w.upload("a", false, b"x").expect("room");
    w.restart("a");
    w.run(3);
    assert_eq!(w.blobs("a"), 0, "the client brings it again");
}

/// One key gets a quarter, and full is refused at the door; nothing older goes.
#[test]
fn a_full_shelf_refuses_and_evicts_nothing() {
    let mut w = World::with_files(&["a", "b", "c"]);
    w.st("a").session.settings.external_files_bytes = 400_000;
    let x = bytes(50_000, 1);
    let id = w.submit_files("a", "one", &[("x", &x)]);
    // a tenth stays free here for what the others take in
    assert_eq!(w.upload("a", false, &bytes(40_001, 2)), Err(NotPut::Full("files")));
    w.upload("a", false, &bytes(40_000, 2)).expect("the rest of the quarter");
    w.upload("a", true, &bytes(80_000, 3)).expect("what members attach has its own");
    assert_eq!(w.upload("a", true, &bytes(20_001, 4)), Err(NotPut::Full("files")));
    w.skip(120);
    assert_eq!(w.views("a", &id)[0].state, FileState::Here);
    w.st("a").session.settings.external_files_bytes = 100;
    w.skip(120);
    assert_eq!(w.views("a", &id)[0].state, FileState::Here, "less room takes nothing away");
}

/// Without room a peer's record is kept, its files are not fetched, and this
/// seat does not say it holds it; room that comes free is used.
#[test]
fn a_seat_without_room_says_so() {
    let mut w = World::with_files(&["a", "b", "c"]);
    w.st("b").session.settings.external_files_bytes = 40_000;
    let (x, y, z) = (bytes(6_000, 1), bytes(3_000, 2), bytes(2_000, 3));
    let one = w.submit_files("a", "one", &[("x", &x)]);
    w.run(4);
    let two = w.submit_files("a", "two", &[("y", &y), ("z", &z)]);
    w.run(4);
    w.hand("b", &[&x, &y, &z]);
    w.run(4);
    assert_eq!(w.stored("a", &one, "b"), Some(true));
    assert_eq!(w.stored("a", &two, "b"), Some(false));
    assert_eq!(w.views("b", &two).iter().map(|f| f.state).collect::<Vec<_>>(), [FileState::NoRoom; 2], "all or none");
    assert_eq!(w.blobs("b"), 1);
    w.st("b").session.settings.external_files_bytes = 80_000;
    w.run(2);
    assert_eq!(w.views("b", &two)[0].state, FileState::UnderWay);
    w.hand("b", &[&y, &z]);
    w.run(4);
    assert_eq!(w.stored("a", &two, "b"), Some(true));
}

/// Until the room is shared out nobody is told there is none.
#[test]
fn a_file_just_heard_of_is_under_way() {
    let mut w = World::with_files(&["a", "b", "c"]);
    let x = bytes(6_000, 1);
    let id = w.submit_files("a", "one", &[("x", &x)]);
    let mut seen = Vec::new();
    for _ in 0..6 {
        w.beat_with(|_, _, _| true);
        if let Ok(Reply::ConsulateItem(v)) = w.st("b").handle(Command::ConsulateRead { id: id.clone() }) {
            seen.extend(v.row.external.expect("a request").files.iter().map(|f| f.state));
        }
    }
    assert!(!seen.is_empty() && !seen.contains(&FileState::NoRoom), "{seen:?}");
}

/// A file that goes bad on the disk is missed, and the seat takes its word back.
#[test]
fn a_lost_file_is_missed() {
    let mut w = World::with_files(&["a", "b", "c"]);
    let x = bytes(70, 1);
    let id = w.submit_files("a", "one", &[("x", &x)]);
    w.run(4);
    w.hand("b", &[&x]);
    w.run(4);
    assert_eq!(w.stored("a", &id, "b"), Some(true));
    let book = w.files("b");
    let name = book.blobs.list().expect("list").into_keys().next().expect("one");
    book.blobs.remove(&name).expect("remove");
    w.skip(61);
    assert_eq!(w.stored("a", &id, "b"), Some(false));
    assert_eq!(w.files("b").wanted().len(), 1, "to be fetched again");
}

/// Names from outside are cleaned, and only the window reads them while the
/// check is on; the size and the hash are always there.
#[test]
fn a_name_from_outside_is_text_from_outside() {
    let mut w = World::with_files(&["a", "b", "c"]);
    let id = w.submit_files("a", "one", &[("../..\\\u{202e}up.sh", b"x")]);
    let name = |v: &[FileView]| v[0].name.as_ref().map(|n| n.0.clone());
    w.st("a").session.settings.consulate_check = false;
    assert_eq!(name(&w.views("a", &id)).as_deref(), Some("up.sh"));
    w.st("a").session.settings.consulate_check = true;
    for caller in [crate::Caller::Seat, crate::Caller::Internal] {
        w.st("a").caller = caller;
        let v = w.views("a", &id);
        assert_eq!((name(&v), v[0].mime.is_none(), v[0].size), (None, true, 1));
    }
    w.st("a").caller = crate::Caller::Window;
    assert_eq!(name(&w.views("a", &id)).as_deref(), Some("up.sh"));
}

/// The disk fills up while a file comes in: nothing of it stays, and the seat
/// takes the next one.
#[test]
fn a_disk_that_fills_up_ends_the_upload_only() {
    let mut w = World::with_files(&["a", "b", "c"]);
    let key = w.key.id().to_string();
    let b = bytes(200_000, 1);
    let (ticket, blobs) = w.st("a").ext_file_begin::<Consulate>(&key, false, sum(&[file("", &b)])).expect("room");
    let mut out = blobs.stage(200_000).expect("stage");
    blobs.__room(Some(60_000));
    assert!(out.push(&b).is_err());
    drop(out);
    assert_eq!(w.st("a").ext_file_staged::<Consulate>(ticket, None).err(), Some(NotPut::Refused("no file")));
    blobs.__room(None);
    drop(blobs);
    w.run(1);
    assert_eq!((w.blobs("a"), w.files("a").taken_by(&key).0), (0, 0));
    w.submit_files("a", "one", &[("x", &b)]);
    assert_eq!(BOOK, Book::Consulate);
}

/// Once records with files are here, a device that cannot read them takes no
/// seat.
#[test]
fn a_restore_onto_a_build_without_files_is_not_welcomed() {
    use molt_core::chain::{BLOCK_V2_CAP, CONSULATE_CAP};
    for (live, capable) in [(false, false), (true, false), (true, true)] {
        let mut w = World::with_files(&["petra", "walter", "dora"]);
        if live {
            w.submit_files("petra", "one", &[("x", b"x")]);
        }
        let (_, change) = crate::chain::membership_tests::dora_card_frame(&w.b, 8);
        let mut caps = vec![BLOCK_V2_CAP.to_string(), CONSULATE_CAP.to_string()];
        caps.extend(capable.then(|| EXT_FILES_CAP.to_string()));
        let block = w.b.commit(change.clone(), &["petra", "walter"]);
        let rt = w._rt.handle().clone();
        let _guard = rt.enter();
        let coord = w.st("petra");
        let run = crate::chain::PendingRecovery {
            key_package: "beef".to_string(),
            reply: String::new(),
            card: change,
            ticket: "t".to_string(),
            sealed: None,
            held_since: None,
            started: 0,
        };
        coord.recovery.pending.insert("dora".to_string(), run);
        coord.recovery.rejoiner_caps.push_back((molt_net::invite::recover_attempt_id("beef"), caps));
        coord.receive_block(block);
        let refused = coord.session.notice == "restore-unwelcomed:dora";
        assert_eq!(refused, live && !capable, "{live} {capable} {}", coord.session.notice);
    }
}

impl World {
    /// Where `name` keeps its only whole file.
    fn whole_path(&self, name: &str) -> std::path::PathBuf {
        let dir = self.seats[self.at(name)].dir.join("consulate/files");
        let mut found = std::fs::read_dir(dir).expect("dir").flatten().map(|f| f.path()).filter(|p| p.extension().is_some_and(|e| e == "whole"));
        let one = found.next().expect("a file");
        assert!(found.next().is_none(), "only one");
        one
    }

    /// The files `name` is to publish, by series.
    fn jobs(&self, name: &str) -> Vec<(String, bool)> {
        use molt_net::supervisor::StateStore;
        let store = self.seats[self.at(name)].st.file_store().expect("a store");
        let state = self._rt.block_on(async {
            // what the actor handed over goes in first
            for _ in 0..20 {
                tokio::task::yield_now().await;
            }
            store.update(|_| false).await;
            store.load().await
        });
        let ours = state.file_jobs.publish.into_iter().filter(|j| j.ext.is_some());
        ours.map(|j| (j.series, j.ranges.len() > 1)).collect()
    }
}

/// A file cut short or changed on the disk counts as missing, whether it
/// happened while the seat ran or before it started, and comes again.
#[test]
fn a_damaged_file_is_missed() {
    use std::os::unix::fs::FileExt;
    for (cut, away) in [(true, false), (true, true), (false, true)] {
        let mut w = World::with_files(&["a", "b", "c"]);
        let x = bytes(100_000, 1);
        let id = w.submit_files("a", "one", &[("x", &x)]);
        w.run(4);
        w.hand("b", &[&x]);
        w.run(4);
        assert_eq!(w.stored("a", &id, "b"), Some(true));
        let f = std::fs::OpenOptions::new().write(true).open(w.whole_path("b")).expect("open");
        if cut {
            f.set_len(90_000).expect("cut");
        } else {
            f.write_all_at(b"xx", 60_000).expect("write");
        }
        if away {
            w.restart("b");
        }
        w.skip(61);
        assert_eq!(w.stored("a", &id, "b"), Some(false), "{cut} {away}");
        assert_eq!(w.files("b").wanted().len(), 1);
        w.hand("b", &[&x]);
        w.run(4);
        assert_eq!(w.stored("a", &id, "b"), Some(true), "{cut} {away}");
    }
}

/// A file goes out once, however many requests name it, and no longer than its
/// request is there.
#[test]
fn a_file_is_published_once() {
    // the job goes with the request, or at the next start if that was lost
    for lost in [false, true] {
        let mut w = World::with_files(&["a", "b", "c"]);
        let (x, y) = (bytes(20, 1), bytes(30, 2));
        let one = w.submit_files("a", "one", &[("x", &x), ("y", &y)]);
        let first = w.jobs("a");
        assert_eq!(first.iter().map(|(_, whole)| *whole).collect::<Vec<_>>(), [true, true], "both, whole");
        w.submit_files("a", "two", &[("x", &x)]);
        assert_eq!(w.jobs("a"), first, "x is on its way already");
        w.run(4);
        let no = discard(&w, &one);
        w.commit(no);
        w.finalize();
        w.run(3);
        let rt = w._rt.handle().clone();
        let guard = (!lost).then(|| rt.enter());
        w.skip(RETENTION + 60);
        drop(guard);
        assert!(w.open("a").shelf.root(&hash_of(&one)).is_none());
        if lost {
            assert_eq!(w.jobs("a"), first);
            w.restart("a");
            let _guard = rt.enter();
            w.run(2);
        }
        assert_eq!(w.jobs("a"), [], "its series is nobody's now");
    }
}

/// The files of a request its client took back go to nobody any more, unless
/// somebody asks; nobody fetches them.
#[test]
fn a_withdrawn_request_ends_its_way_to_the_others() {
    let mut w = World::with_files(&["a", "b", "c"]);
    let x = bytes(100_000, 1);
    let id = w.submit_files("a", "one", &[("x", &x)]);
    w.run(4);
    assert_eq!((w.jobs("a").len(), w.files("b").wanted().len()), (1, 1));
    let rt = w._rt.handle().clone();
    let _guard = rt.enter();
    let cancel = w.cancel(&id, "a");
    w.st("a").ext_put_local(vec![cancel]).expect("kept");
    w.run(6);
    assert!(w.life("a", &id).expect("held").closed.is_some());
    assert_eq!(w.jobs("a"), []);
    assert_eq!(w.files("b").wanted().len(), 0);
}

/// An upload that is over takes no more bytes, and its room is taken until its
/// writer let go.
#[test]
fn an_upload_that_is_over_ends_its_writer() {
    let mut w = World::with_files(&["a", "b", "c"]);
    let key = w.key.id().to_string();
    let (ticket, blobs) = w.st("a").ext_file_begin::<Consulate>(&key, false, 100_000).expect("room");
    let mut out = blobs.stage(100_000).expect("stage");
    drop(blobs);
    out.push(&bytes(50_000, 1)).expect("push");
    w.skip(STAGED_SECS + 60);
    assert_eq!(w.files("a").taken_by(&key).0, 100_000, "somebody still writes it");
    assert!(out.push(&bytes(1_000, 1)).is_err());
    assert!(w.st("a").ext_file_staged::<Consulate>(ticket, None).is_err());
    drop(out);
    w.skip(60);
    assert_eq!(w.files("a").taken_by(&key).0, 0);
}

/// The smallest file costs what it takes on the disk and in memory.
#[test]
fn a_small_file_pays_for_a_block() {
    let mut w = World::with_files(&["a", "b", "c"]);
    w.submit_files("a", "one", &[("x", b"x")]);
    assert_eq!(w.files("a").taken_by("").0, 4_096);
}

/// The end of a request says nothing about files that never came.
#[test]
fn a_closed_request_is_replicated_only_with_its_files() {
    let mut w = World::with_files(&["a", "b", "c"]);
    let id = w.submit_files("a", "one", &[("x", b"x")]);
    w.run(4);
    let no = discard(&w, &id);
    w.commit(no);
    w.finalize();
    w.run(4);
    assert!(w.life("b", &id).expect("held").closed.is_some());
    assert_eq!((w.stored("a", &id, "a"), w.stored("a", &id, "b")), (Some(true), Some(false)));
}

/// While a store is not open nobody knows whether records with files are here.
#[test]
fn a_store_that_is_not_open_may_hold_files() {
    let mut w = World::with_files(&["a", "b", "c"]);
    assert!(!w.st("a").restore_needs_files());
    w.st("a").ext.open = None;
    assert!(w.st("a").restore_needs_files());
}

/// What a look found before a file came in says nothing about it.
#[test]
fn a_file_that_comes_in_during_a_look_stays() {
    let mut w = World::with_files(&["a", "b", "c"]);
    let id = w.submit_files("a", "one", &[("x", b"x")]);
    w.run(4);
    let clock = w.st("b").ext_clock();
    w.files("b").look(clock);
    w.hand("b", &[b"x"]);
    w.run(4);
    assert_eq!(w.stored("a", &id, "b"), Some(true));
    assert_eq!(w.files("b").wanted().len(), 0);
}

/// Files go off the actor: one that is accepted under the same name before its
/// turn stays.
#[test]
fn a_file_wanted_again_is_not_removed() {
    let mut w = World::with_files(&["a", "b", "c"]);
    w.submit_files("a", "one", &[("x", b"x"), ("y", b"y")]);
    let blobs = w.files("a").blobs.clone();
    let names: Vec<String> = blobs.list().expect("list").into_keys().collect();
    let leaving = crate::ext_store::files::Leaving::default();
    leaving.names().extend(names.clone());
    leaving.stays(&names[1]);
    leaving.remove(&blobs);
    assert_eq!(blobs.list().expect("list").into_keys().collect::<Vec<_>>(), names[1..]);
}
