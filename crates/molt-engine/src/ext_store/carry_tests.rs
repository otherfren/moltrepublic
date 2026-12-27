// SPDX-License-Identifier: GPL-3.0-or-later

//! Files on their way: whose turn it is, who answers, and what a fetch makes
//! of wrong, missing and earlier pieces, over a local relay.

use molt_core::ext_store::{sha256_hex, ExtFile, ExtText};
use molt_core::{EventEnvelope, WorkspaceEvent};
use molt_net::file_plane::{manifest_of_reader, outer_key, publish_series_v2, PIECE_PAYLOAD_LEN};

use super::super::files::FileBook;
use super::super::relay_tests::common;
use super::*;

const KEY: [u8; 32] = [7; 32];

fn bytes(n: usize, seed: u8) -> Vec<u8> {
    (0..n).map(|i| u8::try_from((i / 251 + i) % 256).expect("a byte") ^ seed).collect()
}

fn want(b: &[u8], name: &str) -> Wanted {
    let size = u64::try_from(b.len()).expect("fits");
    let f = ExtFile { name: ExtText(name.into()), mime: ExtText(String::new()), size, sha256: sha256_hex(b) };
    Wanted { id: FileId::new("k", false, &f), key: KEY, name: String::new(), from: 0 }
}

/// Two at once, the oldest first; a file nobody delivers makes way for the
/// next and comes again after it.
#[test]
fn a_file_that_never_comes_does_not_hold_up_the_others() {
    let all: Vec<Wanted> = (1..=4u8).map(|i| want(&[i], "")).collect();
    let mut c = Carry::default();
    let start = |c: &mut Carry, clock: u64| {
        let next = c.turn(&all, &Way::default(), clock);
        let at: Vec<usize> = next.iter().map(|w| all.iter().position(|x| x == w).expect("known")).collect();
        for w in &next {
            c.started(w, Way::default(), None, Shared::default(), clock);
        }
        at
    };
    assert_eq!(start(&mut c, 0), [0, 1]);
    assert_eq!(start(&mut c, 1), [0usize; 0]);
    // the second gets on, the first does not
    look(&c.running[&all[1].id].seen, |s| s.here.insert(0));
    assert_eq!(c.news(STALL_SECS - 1), [(all[1].id.clone(), 1, None)]);
    assert_eq!(start(&mut c, STALL_SECS), [2]);
    look(&c.running[&all[1].id].seen, |s| s.end = Some(End::Failed));
    assert_eq!(c.news(STALL_SECS + 1), [(all[1].id.clone(), 1, Some(End::Failed))]);
    assert_eq!(start(&mut c, STALL_SECS + 1), [3], "one never tried first");
    assert_eq!(start(&mut c, 3 * STALL_SECS), [0, 1], "then those tried longest ago");
    assert!(c.turn(&[], &Way::default(), 3 * STALL_SECS).is_empty());
    assert!(c.running.is_empty(), "nobody wants them");
}

/// Many files of one key leave the others their turn.
#[test]
fn one_keys_files_do_not_hold_up_anothers() {
    let of = |group: &str, i: u8| {
        let w = want(&[i], "");
        Wanted { id: FileId { group: group.into(), ..w.id }, ..w }
    };
    let mut all: Vec<Wanted> = (1..=20).map(|i| of("a", i)).collect();
    all.extend([of("b", 21), of("c", 22), of("c", 23)]);
    let mut c = Carry::default();
    let mut got = Vec::new();
    // each comes in at once
    for clock in 0..5 {
        let next = c.turn(&all, &Way::default(), clock);
        for w in &next {
            got.push(w.id.group.clone());
            c.started(w, Way::default(), None, Shared::default(), clock);
        }
        all.retain(|w| !next.contains(w));
        c.turn(&[], &Way::default(), clock);
    }
    assert_eq!(got, ["a", "b", "c", "a", "c", "a", "a", "a", "a", "a"]);
    // one that holds both places gives the next free one to another
    let mut c = Carry::default();
    let mut all = vec![of("a", 1), of("a", 2), of("a", 3)];
    for w in c.turn(&all, &Way::default(), 0) {
        c.started(&w, Way::default(), None, Shared::default(), 0);
    }
    all.push(of("b", 4));
    all.remove(0);
    let next: Vec<_> = c.turn(&all, &Way::default(), 1).into_iter().map(|w| w.id.group).collect();
    assert_eq!(next, ["b"]);
}

/// New files of a key take their place in the line; one that failed before is
/// not put behind each of them.
#[test]
fn new_files_do_not_hold_up_one_that_failed() {
    let first = want(&[0], "");
    let mut c = Carry::default();
    let mut tried = 0;
    for i in 1..=40u8 {
        let clock = u64::from(i) * RETRY_SECS;
        let all = [first.clone(), want(&[i], ""), want(&[i + 100], ""), want(&[i, i], "")];
        for w in c.turn(&all, &Way::default(), clock) {
            tried += usize::from(w == first);
            c.started(&w, Way::default(), None, Shared::default(), clock);
            look(&c.running[&w.id].seen, |s| s.end = Some(if w == first { End::Failed } else { End::Whole }));
        }
        c.news(clock);
    }
    assert!(tried >= 10, "{tried} of 40");
}

/// What a fetch found on the disk is known after it ended.
#[test]
fn the_pieces_of_an_ended_fetch_stay_known() {
    let w = want(&[1], "");
    let mut c = Carry::default();
    let all = [w.clone()];
    for end in [Some(End::Failed), None] {
        c.turn(&all, &Way::default(), 0);
        c.started(&w, Way::default(), None, Shared::default(), 0);
        assert_eq!(c.here(&w.id).is_some_and(|h| h.contains(&3)), end.is_none(), "from the one before");
        look(&c.running[&w.id].seen, |s| (s.here, s.looked, s.end) = ([3, 4].into(), true, end));
        c.news(1);
        if end.is_none() {
            c.leave(&w.id);
        }
        assert_eq!(c.here(&w.id), Some([3, 4].into()));
    }
}

/// The last look at the disk is what counts, whichever way the pieces came.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_removed_file_takes_the_knowledge_of_its_pieces_along() {
    use base64::Engine as _;
    let mut s = seat();
    let b = bytes(3 * PIECE_PAYLOAD_LEN, 1);
    let (w, root) = (s.wants(&b), [1; 32]);
    s.book.__ahead(root, &w);
    let sealed = |i: u32, from: &[u8]| {
        let text = molt_net::file_plane::seal_piece(&ext_file_key(&w.key, &hash_of(&w.id.sha256)), i, 3, piece(from, usize::try_from(i).expect("fits"))).expect("sealed");
        base64::engine::general_purpose::STANDARD.decode(text).expect("base64")
    };
    let other = bytes(3 * PIECE_PAYLOAD_LEN, 2);
    assert!(s.book.mailed(&root, 0, vec![sealed(0, &b), sealed(1, &other)], 0));
    s.book.mail_news(1);
    assert_eq!(s.book.mail_lacks(&root, 501), Some((vec![(0, 2, 3)], 2)));
    // five minutes later the other seats are asked, and the fetch finds a wrong piece
    s.book.mail_news(400);
    let (_relay, url) = common::relay().await;
    let chan = channel(&url);
    publish(&chan, &w, &b).await;
    let (ask, _asks) = mpsc::channel(64);
    let seen = Shared::default();
    s.book.carry.started(&w, Way::default(), None, seen.clone(), 400);
    assert_eq!(s.book.mail_lacks(&root, 501), Some((vec![(0, 2, 3)], 2)), "it has not looked yet");
    tokio::time::timeout(WAIT, s.asks(&w, &chan, ask, seen.clone())).await.expect("in time").expect_err("another content");
    look(&seen, |s| s.end = Some(End::Failed));
    let news = s.book.carry.news(401);
    assert_eq!(news, [(w.id.clone(), 0, Some(End::Failed))]);
    assert_eq!(s.book.mail_lacks(&root, 501), Some((vec![(0, 0, 3)], 0)), "nothing is here any more");

    // the mailbox brings another content
    s.book.carry.knows(&w.id, BTreeSet::from([0, 1]));
    assert!(s.book.mailed(&root, 0, (0..3).map(|i| sealed(i, &other)).collect(), 500));
    s.book.mail_news(501);
    assert_eq!(s.book.__held(&w.id), Some(0), "none of it is here");
    assert_eq!(s.book.mail_lacks(&root, 501), Some((vec![(0, 0, 3)], 0)));
}

/// Another way made the file whole while the fetch read a wrong piece: only what
/// the fetch wrote goes.
#[tokio::test]
async fn a_fetch_of_another_content_leaves_the_whole_file() {
    let s = seat();
    let (b, other) = (bytes(3 * PIECE_PAYLOAD_LEN, 1), bytes(3 * PIECE_PAYLOAD_LEN, 2));
    let w = s.wants(&b);
    s.part(&w).put(0, piece(&other, 0)).expect("put");
    s.whole(&w, &b);
    let (_relay, url) = common::relay().await;
    let chan = channel(&url);
    publish(&chan, &w, &b).await;
    tokio::time::timeout(WAIT, s.fetches(&w, &chan)).await.expect("in time").expect_err("another content");
    assert_eq!(s.reads(&w), Some(b));
}

/// Who begins the file anew as soon as the fetch lets go of it keeps what it
/// writes.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_fetch_that_ends_takes_nothing_of_the_next_one() {
    let s = seat();
    let (b, other) = (bytes(3 * PIECE_PAYLOAD_LEN, 1), bytes(3 * PIECE_PAYLOAD_LEN, 2));
    let w = s.wants(&b);
    let (_relay, url) = common::relay().await;
    let chan = channel(&url);
    publish(&chan, &w, &b).await;
    for _ in 0..5 {
        s.part(&w).put(0, piece(&other, 0)).expect("put");
        let seen = Shared::default();
        let (blobs, next, all, fetching) = (s.book.blobs.clone(), w.clone(), b.clone(), seen.clone());
        let after = std::thread::spawn(move || {
            while !look(&fetching, |s| s.looked) {
                std::thread::yield_now();
            }
            let mut part = loop {
                match blobs.resume(&next.name, &next.id.sha256, next.id.size) {
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => std::hint::spin_loop(),
                    done => break done.expect("the disk"),
                }
            };
            std::thread::sleep(Duration::from_millis(100));
            for (i, p) in (0..).zip(all.chunks(PIECE_PAYLOAD_LEN)) {
                part.put(i, p).expect("put");
            }
            part.finish()
        });
        let (ask, _asks) = mpsc::channel(64);
        tokio::time::timeout(WAIT, s.asks(&w, &chan, ask, seen)).await.expect("in time").expect_err("another content");
        after.join().expect("no panic").expect("its own pieces");
        s.book.blobs.remove(&w.name).expect("removed");
    }
}

/// The last step failed at the disk: what is there is for the next one to find
/// out.
#[tokio::test]
async fn a_file_the_disk_failed_on_at_the_end_is_not_known() {
    use base64::Engine as _;
    let mut s = seat();
    let b = bytes(2 * PIECE_PAYLOAD_LEN, 1);
    let (w, root) = (s.wants(&b), [1; 32]);
    s.book.__ahead(root, &w);
    let sealed = |i: u32| {
        let text = molt_net::file_plane::seal_piece(&ext_file_key(&w.key, &hash_of(&w.id.sha256)), i, 2, piece(&b, usize::try_from(i).expect("fits"))).expect("sealed");
        base64::engine::general_purpose::STANDARD.decode(text).expect("base64")
    };
    s.part(&w).put(0, piece(&b, 0)).expect("put");
    s.book.carry.knows(&w.id, BTreeSet::from([0]));
    // nothing can take the name of the whole file
    let block = s.path(&w, "whole");
    std::fs::create_dir(&block).expect("a folder");
    std::fs::write(block.join("x"), b"x").expect("in it");
    assert!(s.book.mailed(&root, 0, vec![sealed(1)], 0));
    s.book.mail_news(1);
    assert_eq!((s.book.here(&w.id), s.book.__held(&w.id)), (None, Some(2)), "over the mailbox");

    s.book.carry.knows(&w.id, BTreeSet::from([0, 1]));
    let seen = Shared::default();
    s.book.carry.started(&w, Way::default(), None, seen.clone(), 2);
    let (ask, _asks) = mpsc::channel(64);
    s.asks(&w, &channel("ws://127.0.0.1:9"), ask, seen.clone()).await.expect_err("the disk");
    look(&seen, |s| s.end = Some(End::Failed));
    assert_eq!(s.book.carry.news(3), [(w.id.clone(), 2, Some(End::Failed))]);
    assert_eq!(s.book.carry.here(&w.id), None, "over the relays");
    std::fs::remove_dir_all(&block).expect("gone");
    s.fetches(&w, &channel("ws://127.0.0.1:9")).await.expect("all of it was there");
    assert_eq!(s.reads(&w), Some(b));
}

/// All pieces were here and are not the file: none is, afterwards.
#[tokio::test]
async fn a_file_that_fails_at_the_end_is_not_here() {
    let s = seat();
    let (b, other) = (bytes(PIECE_PAYLOAD_LEN + 5, 1), bytes(PIECE_PAYLOAD_LEN + 5, 2));
    let w = s.wants(&b);
    let mut part = s.part(&w);
    part.put(0, piece(&other, 0)).expect("put");
    part.put(1, piece(&other, 1)).expect("put");
    drop(part);
    let (ask, _asks) = mpsc::channel(64);
    let seen = Shared::default();
    s.asks(&w, &channel("ws://127.0.0.1:9"), ask, seen.clone()).await.expect_err("another content");
    assert_eq!(look(&seen, |s| (s.looked, s.here.len())), (true, 0));
}

/// A fetch that stands still ends though no other file waits, and so does one
/// whose series nobody sends any more or whose relays are others now: each
/// begins anew.
#[test]
fn a_fetch_holds_on_to_nothing_that_is_gone() {
    let one = want(&[1], "");
    let other = Wanted { key: [8; 32], ..one.clone() };
    let way = |r: &str| Way { relays: vec![r.into()], ..Way::default() };
    let mut c = Carry::default();
    let start = |c: &mut Carry, w: &Wanted, r: &str, clock: u64| {
        let next = c.turn(std::slice::from_ref(w), &way(r), clock);
        for w in &next {
            c.started(w, way(r), None, Shared::default(), clock);
        }
        next.len()
    };
    assert_eq!(start(&mut c, &one, "x", 0), 1);
    assert_eq!(start(&mut c, &one, "x", STALL_SECS - 1), 0);
    assert_eq!(start(&mut c, &one, "x", STALL_SECS), 1, "it stood still");
    assert_eq!(start(&mut c, &other, "x", STALL_SECS + 1), 1, "the record that named it first is gone");
    assert_eq!(c.running[&one.id].series, other.series());
    assert_eq!(start(&mut c, &other, "y", STALL_SECS + 2), 1, "another relay");
    assert_eq!(start(&mut c, &other, "y", STALL_SECS + 3), 0);
}

/// The first of those who are there answers; one that misses the file itself
/// costs one more question.
#[test]
fn the_seats_answer_in_turn() {
    let line = ["a", "b", "c", "d"].map(String::from);
    let id = MessageId([1; 16]);
    let mut c = Carry::default();
    assert!(c.answers("b", "a", &line, id, 0), "the asker does not count");
    assert!(!c.answers("b", "a", &line, id, 1), "it is on its way");
    let mut c = Carry::default();
    assert!(!c.answers("c", "a", &line, id, 0));
    assert!(c.answers("c", "a", &line, id, 90), "b does not have it");
    let mut c = Carry::default();
    assert!(!c.answers("c", "a", &line, id, 0));
    assert!(!c.answers("c", "a", &line, id, WANT_EPISODE_SECS), "another day");
    assert!(!c.answers("x", "a", &line, id, WANT_EPISODE_SECS));
}

/// A piece on the disk is not asked for while the manifest is missing.
#[test]
fn a_seat_asks_for_what_it_misses() {
    let here = BTreeSet::from([0, 1, 4]);
    assert_eq!(to_ask(vec![(0, 7)], &here, 6), [(2, 3), (5, 7)]);
    assert_eq!(to_ask(vec![(1, 1)], &here, 6), [(1, 1)], "the manifest disowns it");
    assert_eq!(to_ask(vec![(1, 1), (7, 7)], &here, 6), [(1, 1), (7, 7)], "asked for beside another top record");
}

struct Seat {
    _dir: tempfile::TempDir,
    _ws: molt_storage::StorageHandle,
    book: FileBook,
}

fn seat() -> Seat {
    let dir = tempfile::tempdir().expect("tmp");
    let founded = EventEnvelope {
        prev_seq: 0,
        seq: 1,
        ts: 42,
        by: "a".into(),
        body: WorkspaceEvent::Founded {
            name: "Club".into(),
            rule_m: 1,
            rule_n: 1,
            member: "a".into(),
            roster: vec!["a".into()],
            identities: vec![],
            attestations: vec![],
            republic_id: String::new(),
            agenda: String::new(),
            relays: vec![],
            features: None,
        },
    };
    let phrase = molt_storage::generate_seed_phrase().expect("random");
    let entropy = molt_storage::seed_entropy(&phrase).expect("entropy");
    let ws = molt_storage::start_writer(molt_storage::create_workspace(&dir.path().join("w"), &entropy, &founded).expect("create"));
    let book = FileBook::new(ws.ext_blobs(Book::Consulate));
    Seat { _dir: dir, _ws: ws, book }
}

impl Seat {
    fn wants(&self, b: &[u8]) -> Wanted {
        let w = want(b, "");
        Wanted { name: w.id.name(&self.book.blobs), ..w }
    }

    fn part(&self, w: &Wanted) -> BlobPart {
        self.book.blobs.resume(&w.name, &w.id.sha256, w.id.size).expect("begin")
    }

    /// Where its unfinished (`part`) or `whole` file lies.
    fn path(&self, w: &Wanted, kind: &str) -> std::path::PathBuf {
        let mut dirs = vec![self._dir.path().to_path_buf()];
        while let Some(d) = dirs.pop() {
            for e in std::fs::read_dir(&d).expect("read").flatten().map(|e| e.path()) {
                if e.file_name() == Some(std::ffi::OsStr::new(&format!("{}.part", w.name))) {
                    return e.with_extension(kind);
                }
                if e.is_dir() {
                    dirs.push(e);
                }
            }
        }
        panic!("begun before")
    }

    /// The file came in another way.
    fn whole(&self, w: &Wanted, b: &[u8]) {
        let mut to = self.book.blobs.stage(w.id.size).expect("stage");
        to.push(b).expect("push");
        to.finish().expect("whole").keep(&FileId::scope(&w.id.group, w.id.ours)).expect("kept");
    }

    /// Fetches `w` until it ends.
    async fn fetches(&self, w: &Wanted, chan: &GroupChannel) -> Result<(), String> {
        let (ask, _asks) = mpsc::channel(64);
        self.asks(w, chan, ask, Shared::default()).await
    }

    /// The next fetch of a file whose earlier ones learned `tops`.
    async fn goes_on(&self, w: &Wanted, chan: &GroupChannel, tops: &TopTurns) -> Result<(), String> {
        let (ask, _asks) = mpsc::channel(64);
        fetch(self.job(w, chan, ask, tops.clone()), Shared::default()).await
    }

    fn job(&self, w: &Wanted, chan: &GroupChannel, ask: mpsc::Sender<Envelope>, tops: TopTurns) -> Job {
        let from = crate::now_secs().saturating_sub(60);
        Job { channel: chan.clone(), blobs: self.book.blobs.clone(), want: w.clone(), from, scope: 1, ask, tops }
    }

    async fn asks(&self, w: &Wanted, chan: &GroupChannel, ask: mpsc::Sender<Envelope>, seen: Shared) -> Result<(), String> {
        fetch(self.job(w, chan, ask, TopTurns::default()), seen).await
    }

    fn reads(&self, w: &Wanted) -> Option<Vec<u8>> {
        let mut out = Vec::new();
        let mut r = self.book.blobs.read(&w.name, &w.id.sha256, w.id.size).ok()?;
        std::io::Read::read_to_end(&mut r, &mut out).ok()?;
        Some(out)
    }
}

fn channel(url: &str) -> GroupChannel {
    let dialer = molt_net::dial::Dialer::resolve("none", "local", 0).expect("direct");
    GroupChannel::new(dialer, vec![url.to_string()], [5; 32])
}

fn piece(b: &[u8], i: usize) -> &[u8] {
    b.chunks(PIECE_PAYLOAD_LEN).nth(i).expect("a piece")
}

/// Publishes `b` as the series of `w`.
async fn publish(chan: &GroupChannel, w: &Wanted, b: &[u8]) {
    let dir = tempfile::tempdir().expect("tmp");
    let path = dir.path().join("f");
    std::fs::write(&path, b).expect("write");
    let (manifest, _) = manifest_of_reader(b).expect("manifest");
    let key = ext_file_key(&w.key, &hash_of(&w.id.sha256));
    publish_series_v2(chan, &key, &path, &manifest, None).await.expect("publish");
}

const WAIT: Duration = Duration::from_secs(60);

/// Two seats with different pieces, one of them wrong: both end with the file.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_fetch_goes_on_from_what_is_there() {
    let (_relay, url) = common::relay().await;
    let chan = channel(&url);
    let b = bytes(3 * PIECE_PAYLOAD_LEN + 5, 1);
    let (x, y) = (seat(), seat());
    let (wx, wy) = (x.wants(&b), y.wants(&b));
    x.part(&wx).put(0, piece(&b, 0)).expect("put");
    let mut half = y.part(&wy);
    half.put(2, piece(&b, 2)).expect("put");
    half.put(1, piece(&b, 0)).expect("another piece in its place");
    drop(half);
    publish(&chan, &wx, &b).await;
    tokio::time::timeout(WAIT, x.fetches(&wx, &chan)).await.expect("in time").expect("whole");
    assert_eq!(x.reads(&wx).as_deref(), Some(b.as_slice()));
    let first = tokio::time::timeout(WAIT, y.fetches(&wy, &chan)).await.expect("in time");
    assert!(first.is_err() && y.reads(&wy).is_none(), "never whole with a wrong piece");
    tokio::time::timeout(WAIT, y.fetches(&wy, &chan)).await.expect("in time").expect("whole");
    assert_eq!(y.reads(&wy).as_deref(), Some(b.as_slice()));
}

/// Everything was here when the seat stopped: nothing is fetched again.
#[tokio::test]
async fn a_file_all_here_needs_no_relay() {
    let s = seat();
    let b = bytes(PIECE_PAYLOAD_LEN + 5, 1);
    let w = s.wants(&b);
    let mut part = s.part(&w);
    part.put(0, piece(&b, 0)).expect("put");
    part.put(1, piece(&b, 1)).expect("put");
    drop(part);
    s.fetches(&w, &channel("ws://127.0.0.1:9")).await.expect("whole");
    assert_eq!(s.reads(&w), Some(b));
}

/// Another content under the file's key is never whole, whoever sent it; the
/// seat asks on, and the right one completes the file.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn only_the_named_content_makes_the_file() {
    let (_relay, url) = common::relay().await;
    let chan = channel(&url);
    let (b, other) = (bytes(PIECE_PAYLOAD_LEN + 5, 1), bytes(PIECE_PAYLOAD_LEN + 5, 2));
    let s = seat();
    let w = s.wants(&b);
    publish(&chan, &w, &other).await;
    let (ask, mut asks) = mpsc::channel(64);
    let run = s.asks(&w, &chan, ask, Shared::default());
    let right = async {
        let asked = asks.recv().await.expect("it asks");
        assert!(matches!(asked.cmd, Command::NetPieceWantSend { id, .. } if id == w.series()));
        assert!(s.reads(&w).is_none());
        publish(&chan, &w, &b).await;
        // the task holds the other end until it is done
        while asks.recv().await.is_some() {}
    };
    let (done, ()) = tokio::time::timeout(WAIT, async { tokio::join!(run, right) }).await.expect("in time");
    done.expect("whole");
    assert_eq!(s.reads(&w), Some(b));
}

/// A size that is not the file's: no series fits it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_wrong_size_never_completes() {
    let (_relay, url) = common::relay().await;
    let chan = channel(&url);
    let b = bytes(100, 1);
    let s = seat();
    let right = s.wants(&b);
    let mut wrong = right.clone();
    wrong.id.size = 101;
    wrong.name = wrong.id.name(&s.book.blobs);
    publish(&chan, &right, &b).await;
    let ended = tokio::time::timeout(Duration::from_secs(8), s.fetches(&wrong, &chan)).await;
    assert!(ended.is_err() && s.reads(&wrong).is_none());
}

/// The disk fills up half-way: the fetch ends, what is there stays, and the
/// next one goes on from it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_full_disk_ends_the_fetch_only() {
    let (_relay, url) = common::relay().await;
    let chan = channel(&url);
    let b = bytes(3 * PIECE_PAYLOAD_LEN, 1);
    let s = seat();
    let w = s.wants(&b);
    publish(&chan, &w, &b).await;
    s.book.blobs.__room(Some(100_000));
    let ended = tokio::time::timeout(WAIT, s.fetches(&w, &chan)).await.expect("in time");
    assert!(ended.is_err());
    let held = s.part(&w).held().expect("read");
    assert!(!held.is_empty() && held.len() < 3, "{held:?}");
    s.book.blobs.__room(None);
    tokio::time::timeout(WAIT, s.fetches(&w, &chan)).await.expect("in time").expect("whole");
    assert_eq!(s.reads(&w), Some(b));
}

/// Pieces out of another record's file do not open under this one's key.
#[test]
fn the_key_belongs_to_the_record() {
    let b = bytes(10, 1);
    let (one, two) = (want(&b, "x"), Wanted { key: [8; 32], ..want(&b, "x") });
    assert_ne!(one.series(), two.series());
    let sealed = |w: &Wanted| outer_key(&ext_file_key(&w.key, &hash_of(&w.id.sha256)));
    assert_ne!(sealed(&one), sealed(&two));
}

/// `VmHWM` or `VmRSS` of this process, in bytes.
fn memory(what: &str) -> u64 {
    let status = std::fs::read_to_string("/proc/self/status").expect("status");
    let line = status.lines().find(|l| l.starts_with(what)).expect("a line");
    let kb: u64 = line.split_whitespace().nth(1).expect("a number").parse().expect("a number");
    kb * 1_024
}

/// The largest file from one seat's disk to the other's, at the sender's own
/// way and a pace turned up. Run it alone and against a relay of another
/// process (`cargo run -p molt-net --example dev_relay`, its address in
/// `MOLT_DEV_RELAY`): it prints and bounds the memory both seats took.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "minutes, and it measures the process"]
async fn the_largest_file_takes_little_memory() {
    use sha2::{Digest, Sha256};
    const SIZE: usize = 50_000_000;
    let local = common::relay().await;
    let outside = std::env::var("MOLT_DEV_RELAY").ok();
    let chan = channel(outside.as_deref().unwrap_or(&local.1));
    let count = SIZE.div_ceil(PIECE_PAYLOAD_LEN);
    let part = |i: usize| bytes(PIECE_PAYLOAD_LEN.min(SIZE - i * PIECE_PAYLOAD_LEN), u8::try_from(i % 256).expect("a byte"));
    let mut hash = Sha256::new();
    (0..count).for_each(|i| hash.update(part(i)));
    let f = ExtFile {
        name: ExtText("f".into()),
        mime: ExtText(String::new()),
        size: u64::try_from(SIZE).expect("fits"),
        sha256: hex::encode(hash.finalize()),
    };
    let id = FileId::new("k", false, &f);
    let (from, to) = (seat(), seat());
    let at = |s: &Seat| Wanted { id: id.clone(), key: KEY, name: id.name(&s.book.blobs), from: 0 };
    let (w, want) = (at(&from), at(&to));
    let mut out = from.part(&w);
    for i in 0..count {
        out.put(u32::try_from(i).expect("fits"), &part(i)).expect("put");
    }
    out.finish().expect("whole");

    let before = memory("VmRSS");
    std::fs::write("/proc/self/clear_refs", "5").expect("a new peak");
    let store = crate::net::FileStateStore::new(from._ws.clone());
    let layout = Manifest::layout_for(Manifest::piece_count_for(id.size)).expect("a layout");
    let job = w.job(Book::Consulate, molt_net::trickle::whole_series_ranges(layout));
    molt_net::supervisor::StateStore::update(&store, |s| molt_net::trickle::enqueue_publish(s, job)).await;
    let (_busy, idle) = tokio::sync::watch::channel(false);
    let pace = molt_net::trickle::TrickleConfig { interval: Duration::from_millis(1), ..molt_net::trickle::TrickleConfig::new(1, u64::MAX) };
    let began = Instant::now();
    let sender = molt_net::trickle::spawn_trickle(chan.clone(), store, idle, pace);
    tokio::time::timeout(Duration::from_secs(1_800), to.fetches(&want, &chan)).await.expect("in time").expect("whole");
    let peak = memory("VmHWM").saturating_sub(before);
    eprintln!("pieces={count} seconds={} peak_bytes={peak}", began.elapsed().as_secs());
    sender.shutdown().await;
    assert!(to.book.blobs.verify(&want.name, &id.sha256, id.size).expect("read"));
    if outside.is_some() {
        assert!(peak < 40 << 20, "{peak} bytes for both seats");
    }
}

/// One seat's top records and a wrong piece, all newer than the honest series:
/// a fetch that begins anew goes on with the ones it has not tried.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_file_comes_whatever_one_seat_sends() {
    use molt_net::file_plane::seal_piece;
    let (_relay, url) = common::relay().await;
    let chan = channel(&url);
    let b = bytes(PIECE_PAYLOAD_LEN + 5, 1);
    let s = seat();
    let w = s.wants(&b);
    let key = ext_file_key(&w.key, &hash_of(&w.id.sha256));
    let (manifest, _) = manifest_of_reader(b.as_slice()).expect("manifest");
    publish(&chan, &w, &b).await;
    let now = crate::now_secs();
    for n in 1..=4u8 {
        let mut top = manifest.top_bytes();
        top.truncate(top.len() - 32);
        top.extend([n; 32]);
        let top = seal_piece(&key, 3, 2, &top).expect("seal");
        chan.publish_file_content_at(&top, now + 10 + u64::from(n)).await.expect("top");
    }
    let wrong = seal_piece(&key, 0, 2, &bytes(PIECE_PAYLOAD_LEN, 2)).expect("seal");
    chan.publish_file_content_at(&wrong, now + 20).await.expect("piece");
    let (mut runs, tops) = (0, TopTurns::default());
    while runs < 12 && s.reads(&w).is_none() {
        runs += 1;
        let done = tokio::time::timeout(WAIT, s.goes_on(&w, &chan, &tops)).await.expect("in time");
        assert_eq!(done.is_ok(), s.reads(&w).is_some());
    }
    assert!(s.reads(&w) == Some(b), "after {runs} runs");
}
