// SPDX-License-Identifier: GPL-3.0-or-later

//! Files as members and their agents meet them: names go with the text, the
//! content is checked on its own, and what is voted on names what is held.

use molt_core::check::{CheckItem, CheckResult, CheckState, CHECKED_FILE_MAX};
use molt_core::ext_store::{ExtFile, FileView};
use molt_core::{ChannelRef, Command, MoltError, ProposalId, Reply};

use super::check::{body, chat, thread, MARK, OTHERS, STRANGERS};
use super::files::{bytes, file};
use crate::ext_store::member_files::plain_file;
use super::*;
use crate::Caller;

const ABC: [&str; 3] = ["a", "b", "c"];
const BOTH_WAYS: &str = "check: file not passed: the checker's OK or check_release";

impl World {
    fn checking(seats: &[&str]) -> Self {
        let mut w = Self::with_files(seats);
        w.arm("a", &["external"]);
        w.st("a").session.settings.consulate_check = true;
        w.set_up("a");
        w
    }

    /// The request's files as `caller` sees them at `a`.
    fn seen(&mut self, caller: Caller, id: &str) -> Vec<FileView> {
        let row = self.rows("a", caller, id).into_iter().find(|r| r.id == id);
        row.and_then(|r| r.external).expect("a request").files
    }

    fn check_file(&mut self, id: &str) -> Option<CheckState> {
        self.seen(Caller::Seat, id)[0].check
    }

    fn judge(&mut self, word: CheckResult) -> CheckItem {
        let item = self.next("a").expect("one waits");
        self.submit_word("a", &item, word).expect("taken");
        item
    }

    fn save(&mut self, caller: Caller, id: &str, version: Option<&str>, sha256: &str, dest: &std::path::Path) -> Result<Vec<u8>, MoltError> {
        self.save_of(Book::Consulate, caller, (id, version, sha256), dest)
    }

    pub(super) fn save_of(&mut self, store: Book, caller: Caller, (id, version, sha256): (&str, Option<&str>, &str), dest: &std::path::Path) -> Result<Vec<u8>, MoltError> {
        let cmd = Command::ExternalFileSave {
            store,
            id: id.into(),
            version: version.map(Into::into),
            sha256: sha256.into(),
            dest: Some(dest.to_string_lossy().into_owned()),
        };
        let saved = self.ask_of(caller, cmd).map(|r| {
            let Reply::ExternalFileSaved { path, bytes } = r else { panic!("not saved") };
            let got = std::fs::read(path).expect("written");
            assert_eq!(u64::try_from(got.len()).expect("fits"), bytes);
            got
        });
        // looking at it follows the same rules
        let look = Command::ReadExternalFile { store, id: id.into(), version: version.map(Into::into), sha256: sha256.into(), cap: u64::MAX };
        match (self.ask_of(caller, look), &saved) {
            (Ok(Reply::UploadBytes { bytes }), Ok(saved)) => assert_eq!(bytes, *saved),
            (Err(look), Err(saved)) => assert_eq!(look.to_string(), saved.to_string()),
            (look, saved) => panic!("{look:?}, saving: {saved:?}"),
        }
        saved
    }

    /// The answer to `cmd` at `a`, also where it comes later.
    fn ask_of(&mut self, caller: Caller, cmd: Command) -> Result<Reply, MoltError> {
        let (tx, mut rx) = tokio::sync::oneshot::channel();
        let st = self.st("a");
        (st.deferred_reply, st.caller) = (Some(tx), caller);
        let r = st.handle(cmd);
        st.caller = Caller::Internal;
        if st.deferred_reply.take().is_some() { r } else { rx.try_recv().expect("an answer") }
    }
}

#[test]
fn names_go_with_their_text() {
    let mut w = World::checking(&ABC);
    for (n, word, passes) in [(1, CheckResult::Ok, true), (2, CheckResult::Rejected, false)] {
        let id = w.submit_files("a", &format!("n{n}"), &[("../..\\\u{202e}up.sh", &bytes(9, n))]);
        w.run(3);
        let names = |w: &mut World, c| w.seen(c, &id)[0].name.as_ref().map(|t| t.0.clone());
        for caller in OTHERS {
            assert_eq!(names(&mut w, caller), None, "{caller:?}");
        }
        assert_eq!(names(&mut w, Caller::Window).as_deref(), Some("up.sh"));
        let item = w.judge(word);
        assert_eq!(item.text.expect("a text").0, "hello\n\nfiles:\nup.sh (text/plain)");
        for caller in OTHERS {
            assert_eq!(names(&mut w, caller).is_some(), passes, "{caller:?}");
        }
        while w.next("a").is_some() {}
    }
}

/// The record's word comes first, then the file's own, and only both open it.
#[test]
fn a_file_opens_after_its_text_and_itself() {
    let mut w = World::checking(&ABC);
    let (tmp, b) = (tempfile::tempdir().expect("tmp"), b"zebra-marker, a file".to_vec());
    let id = w.submit_files("a", "one", &[("n.txt", &b)]);
    w.run(3);
    let (sha, at) = (file("", &b).sha256, tmp.path().join("out"));
    assert_eq!(w.check_file(&id), Some(CheckState::Waiting));
    assert_eq!(w.save(Caller::Seat, &id, None, &sha, &at).expect_err("unchecked").to_string(), BOTH_WAYS);
    assert_eq!(w.judge(CheckResult::Ok).id, id);
    assert_eq!(w.wakes("a"), ["external"]);
    assert_eq!(w.save(Caller::Seat, &id, None, &sha, &at).expect_err("its text alone").to_string(), BOTH_WAYS);
    assert!(!at.exists());
    let item = w.judge(CheckResult::Ok);
    assert_eq!((item.text.expect("its content").0.as_bytes(), item.json, item.idempotency_key), (b.as_slice(), None, None));
    let v = w.seen(Caller::Seat, &id).remove(0);
    assert_eq!((v.check, v.check_id), (Some(CheckState::Ok), Some(item.id)));
    assert_eq!(w.wakes("a"), ["external"], "there is more to read");
    for caller in OTHERS {
        assert_eq!(w.save(caller, &id, None, &sha, &at).expect("open"), b, "{caller:?}");
    }
    for (id, version, sha) in [(&id, Some("ab"), &sha), (&id, None, &"0".repeat(64)), (&"0".repeat(64), None, &sha)] {
        assert!(w.save(Caller::Seat, id, version, sha, &at).is_err());
    }
    assert_eq!(w.next("a"), None);
}

/// A member sees what its agents do not.
#[test]
fn the_window_saves_what_waits() {
    let mut w = World::checking(&ABC);
    let tmp = tempfile::tempdir().expect("tmp");
    let id = w.submit_files("a", "one", &[("../n.txt", b"x")]);
    w.run(3);
    let sha = file("", b"x").sha256;
    assert_eq!(w.save(Caller::Window, &id, None, &sha, tmp.path()).expect("the member's"), b"x");
    assert_eq!(w.save(Caller::Window, &id, None, &sha, tmp.path()).expect("again"), b"x");
    let mut names: Vec<String> = tmp.path().read_dir().expect("dir").map(|e| e.expect("entry").file_name().to_string_lossy().into_owned()).collect();
    names.sort();
    assert_eq!(names, ["n (1).txt", "n.txt"], "in the folder, nothing replaced and nothing left over");
}

/// The window looks at a file under the rules of saving it, up to its cap.
#[test]
fn a_preview_is_bounded_and_open_to_nobody_else() {
    let mut w = World::checking(&ABC);
    let b = b"zebra-marker, a file".to_vec();
    let id = w.submit_files("a", "one", &[("n.txt", &b)]);
    w.run(3);
    let sha = w.seen(Caller::Window, &id)[0].sha256.clone();
    let look = |w: &mut World, caller, sha: &str, cap| {
        let cmd = Command::ReadExternalFile { store: Book::Consulate, id: id.clone(), version: None, sha256: sha.into(), cap };
        match w.ask_of(caller, cmd) {
            Ok(Reply::UploadBytes { bytes }) => Some(bytes),
            Ok(other) => panic!("{other:?}"),
            Err(_) => None,
        }
    };
    let size = u64::try_from(b.len()).expect("fits");
    assert_eq!(look(&mut w, Caller::Window, &sha, size), Some(b));
    assert_eq!(look(&mut w, Caller::Window, &sha, size - 1), None, "over the cap");
    assert_eq!(look(&mut w, Caller::Window, &"0".repeat(64), size), None, "no such file");
    // neither before the text passed, nor by the text alone
    for _ in 0..2 {
        for caller in OTHERS {
            assert_eq!(look(&mut w, caller, &sha, size), None, "{caller:?}");
        }
        w.judge(CheckResult::Ok);
    }
    for caller in OTHERS {
        assert!(look(&mut w, caller, &sha, size).is_some(), "{caller:?}");
    }
}

#[test]
fn a_file_of_a_rejected_text_is_not_handed_out() {
    let mut w = World::checking(&ABC);
    let tmp = tempfile::tempdir().expect("tmp");
    let id = w.submit_files("a", "one", &[("n.txt", b"x")]);
    w.run(3);
    w.judge(CheckResult::Rejected);
    assert_eq!(w.next("a"), None);
    let sha = file("", b"x").sha256;
    assert!(w.save(Caller::Seat, &id, None, &sha, &tmp.path().join("out")).is_err());
    w.release("a", Caller::Seat, &id).expect("released");
    assert_eq!(w.next("a").and_then(|i| i.text).expect("now").0, "x");
}

/// Other kinds, large files, and what is no text after all: a release by the
/// window or the seat key, for these bytes.
#[test]
fn what_the_checker_cannot_read_a_member_releases() {
    let mut w = World::checking(&ABC);
    let tmp = tempfile::tempdir().expect("tmp");
    let large = vec![b'a'; usize::try_from(CHECKED_FILE_MAX).expect("fits") + 1];
    let cases: [(&str, &str, &[u8]); 6] = [
        ("n", "application/pdf", b"a"),
        ("n", "text/plain", &large),
        ("n", "text/plain", &[0xff, 0xfe, 0x00]),
        // whatever its sender calls it
        ("n.PDF", "text/plain", b"b"),
        ("n.txt", "text/plain", b"\n%PDF-1.4 one"),
        ("n.txt", "text/plain", b"PK\x03\x04 one"),
    ];
    for (n, (name, mime, b)) in cases.into_iter().enumerate() {
        w.upload("a", false, b).expect("room");
        let mut f = file(name, b);
        f.mime = ExtText(mime.into());
        let r = w.request_with(&format!("n{n}"), vec![f]);
        let id = w.put_in("a", r).expect("taken in");
        w.run(3);
        w.judge(CheckResult::Ok);
        assert_eq!(w.next("a"), None);
        let v = w.seen(Caller::Seat, &id).remove(0);
        assert_eq!(v.check, Some(CheckState::NotCheckable), "{n}");
        let (name, sha, at) = (v.check_id.expect("its name"), v.sha256, tmp.path().join("out"));
        for caller in STRANGERS {
            assert!(w.release("a", caller, &name).is_err(), "{caller:?}");
        }
        assert_eq!(w.save(Caller::Seat, &id, None, &sha, &at).expect_err("closed").to_string(), BOTH_WAYS);
        let by = if n == 0 { Caller::Window } else { Caller::Seat };
        w.release("a", by, &name).expect("released");
        assert_eq!(w.check_file(&id), Some(CheckState::Released));
        assert_eq!(w.save(Caller::Seat, &id, None, &sha, &at).expect("open"), b);
        w.reopen("a");
        w.run(3);
        assert_eq!(w.check_file(&id), Some(CheckState::Released), "it is kept");
    }
}

#[test]
fn a_rejected_file_is_released_or_checked_again() {
    let mut w = World::checking(&ABC);
    let id = w.submit_files("a", "one", &[("n.txt", b"x")]);
    w.run(3);
    w.judge(CheckResult::Ok);
    let name = w.judge(CheckResult::Rejected).id;
    assert_eq!(w.check_file(&id), Some(CheckState::Rejected));
    w.st("a").ask(Caller::Seat, Command::CheckAgain { store: Book::Consulate, id: name.clone(), beside: None }).expect("again");
    assert_eq!(w.judge(CheckResult::Rejected).id, name);
    w.release("a", Caller::Seat, &name).expect("released");
    assert_eq!(w.check_file(&id), Some(CheckState::Released));
}

/// What members wrote about the request `id` whose text passed: a draft of
/// its answer with a vote, their thread, that vote's discussion, one on its
/// client, and a message that follows it up.
fn quoted(w: &mut World, id: &str) -> (String, u64) {
    let c = w.content(id, "a", 1, &format!("draft {MARK}"));
    let version = c.version.clone();
    w.st("a").ext_put_local(vec![ExtRecord::Content(c)]).expect("kept");
    let about = w.write_about("a", 1, Some(id));
    w.run(3);
    let vote = w.propose("b", &json!({ "op": "answer", "request": id, "key": w.key.id(), "version": version }));
    w.card("a", 9_000, &json!({ "op": "key_revoke", "key": w.key.id() }));
    w.say(1, thread(id), &format!("thread {MARK}"));
    w.say(2, ChannelRef::Patch { id: ProposalId(vote) }, &format!("note {MARK}"));
    w.say(3, ChannelRef::Patch { id: ProposalId(9_000) }, &format!("client {MARK}"));
    (about, vote)
}

/// What `caller` reads of it: thread, note, client, draft, message.
fn quotes(w: &mut World, caller: Caller, id: &str, about: &str) -> [bool; 5] {
    let said = body(w.st("a").ask(caller, chat(None)));
    let has = |what: &str| said.contains(&format!("{what} {MARK}"));
    let read = body(w.st("a").ask(caller, Command::ConsulateRead { id: id.to_string() }));
    assert!(read.contains("\"text\":\"hello\""), "its own words passed: {read}");
    [has("thread"), has("note"), has("client"), read.contains(MARK), w.rows("a", caller, about).remove(0).preview.is_some()]
}

/// A member's words may quote it. A file that waits or that nobody can check
/// closes nothing; one asked for again stays rejected until it passes.
#[test]
fn a_rejected_file_closes_what_members_wrote_about_its_request() {
    let mut w = World::checking(&ABC);
    for b in [b"x".as_slice(), b"y"] {
        w.upload("a", false, b).expect("room");
    }
    let mut pdf = file("n.pdf", b"y");
    pdf.mime = ExtText("application/pdf".into());
    let r = w.request_with("one", vec![file("n.txt", b"x"), pdf]);
    let id = w.put_in("a", r).expect("taken in");
    w.run(3);
    w.judge(CheckResult::Ok);
    let (about, vote) = quoted(&mut w, &id);
    let all = |w: &mut World| OTHERS.map(|c| quotes(w, c, &id, &about));
    let (open, shut) = ([[true; 5]; 4], [[false; 5]; 4]);
    assert_eq!(all(&mut w), open, "one waits, one cannot be checked");
    let votes = |w: &mut World| w.st("a").external_vote_waits(vote);
    assert!(votes(&mut w));
    let name = w.judge(CheckResult::Rejected).id;
    assert_eq!(all(&mut w), shut);
    assert_eq!(quotes(&mut w, Caller::Window, &id, &about), [true; 5]);
    assert!(!votes(&mut w), "an agent could not read what it votes on");
    let Ok(Reply::ConsulateItem(v)) = w.st("a").ask(Caller::Seat, Command::ConsulateRead { id: id.clone() }) else { panic!("an item") };
    assert_eq!((v.row.withheld, v.versions[0].withheld), (false, true));
    w.st("a").ask(Caller::Seat, Command::CheckAgain { store: Book::Consulate, id: name.clone(), beside: None }).expect("again");
    assert_eq!((w.check_file(&id), all(&mut w)), (Some(CheckState::Waiting), shut));
    let left = |w: &mut World| {
        let v = w.st("a").ask(Caller::Seat, Command::ConsulateRead { id: id.clone() });
        body(v).contains(MARK)
    };
    w.reopen("a");
    w.run(3);
    assert!(!left(&mut w), "a restart opens nothing");
    assert_eq!(w.judge(CheckResult::Rejected).id, name);
    w.release("a", Caller::Seat, &name).expect("released");
    assert!(left(&mut w));
}

#[test]
fn a_release_or_an_ok_of_the_file_opens_it_again() {
    for released in [true, false] {
        let mut w = World::checking(&ABC);
        let id = w.submit_files("a", "one", &[("n.txt", b"x")]);
        w.run(3);
        w.judge(CheckResult::Ok);
        let (about, vote) = quoted(&mut w, &id);
        let name = w.judge(CheckResult::Rejected).id;
        w.wakes("a");
        assert_eq!(quotes(&mut w, Caller::Seat, &id, &about), [false; 5]);
        if released {
            w.release("a", Caller::Seat, &name).expect("released");
        } else {
            w.st("a").ask(Caller::Window, Command::CheckAgain { store: Book::Consulate, id: name, beside: None }).expect("again");
            w.judge(CheckResult::Ok);
        }
        for caller in OTHERS {
            assert_eq!(quotes(&mut w, caller, &id, &about), [true; 5], "{caller:?} {released}");
        }
        assert!(w.st("a").external_vote_waits(vote));
        assert_eq!(w.wakes("a"), ["external"], "{released}");
    }
}

/// Deleted with its request, never let through: what was said of the client
/// may still quote it.
#[test]
fn a_rejected_file_that_went_stays_quoted() {
    let mut w = World::checking(&ABC);
    let id = w.submit_files("a", "one", &[("n.txt", b"x")]);
    w.run(3);
    w.judge(CheckResult::Ok);
    w.judge(CheckResult::Rejected);
    w.card("a", 9_000, &json!({ "op": "key_revoke", "key": w.key.id() }));
    w.say(3, ChannelRef::Patch { id: ProposalId(9_000) }, MARK);
    let shown = |w: &mut World| body(w.st("a").ask(Caller::Seat, chat(None))).contains(MARK);
    assert!(!shown(&mut w));
    let cancel = w.cancel(&id, "a");
    w.st("a").ext_put_local(vec![cancel]).expect("kept");
    w.run(6);
    w.skip(super::RETENTION + 10);
    w.run(6);
    assert!(w.life("a", &id).is_none(), "gone");
    assert!(!shown(&mut w));
    w.st("a").check_tick();
    assert!(!shown(&mut w));
}

/// A client's own file in an answer needs the word on that file too, and a
/// version that is withheld names no file.
#[test]
fn a_clients_file_in_an_answer_needs_its_own_word() {
    let mut w = World::checking(&ABC);
    let tmp = tempfile::tempdir().expect("tmp");
    let id = w.submit_files("a", "one", &[("n.txt", b"x")]);
    w.run(3);
    let rt = w._rt.handle().clone();
    let _guard = rt.enter();
    w.upload("a", true, b"x").expect("room");
    let answer = Command::ConsulateAnswer { request: id.clone(), role: Role::Answer, text: None, json: None, files: vec![file("n.txt", b"x")] };
    w.st("a").ask(Caller::Seat, answer).expect("put up");
    let read = |w: &mut World, by: Caller| match w.st("a").ask(by, Command::ConsulateRead { id: id.clone() }).expect("read") {
        Reply::ConsulateItem(mut v) => v.versions.remove(0),
        other => panic!("{other:?}"),
    };
    let sha = file("", b"x").sha256;
    let v = read(&mut w, Caller::Seat);
    assert!(v.withheld && v.files[0].sha256.is_empty() && w.seen(Caller::Seat, &id)[0].sha256.is_empty());
    assert_eq!(read(&mut w, Caller::Window).files[0].sha256, sha);
    w.judge(CheckResult::Ok);
    let v = read(&mut w, Caller::Seat);
    assert_eq!((v.withheld, &v.files[0].sha256, v.files[0].check), (false, &sha, Some(CheckState::Waiting)));
    let at = tmp.path().join("out");
    let save = |w: &mut World, by: Caller| w.save(by, &id, Some(&v.version), &sha, &at);
    assert_eq!(save(&mut w, Caller::Seat).expect_err("unchecked").to_string(), BOTH_WAYS);
    assert_eq!(save(&mut w, Caller::Window).expect("the member's"), b"x");
    w.judge(CheckResult::Ok);
    assert_eq!(save(&mut w, Caller::Seat).expect("open"), b"x");
}

#[test]
fn without_the_check_files_are_open() {
    let mut w = World::checking(&ABC);
    let tmp = tempfile::tempdir().expect("tmp");
    let id = w.submit_files("a", "one", &[("n.pdf", b"x")]);
    w.run(3);
    w.st("a").session.settings.consulate_check = false;
    let v = w.seen(Caller::Seat, &id).remove(0);
    assert_eq!((v.name.map(|n| n.0).as_deref(), v.check, v.check_id), (Some("n.pdf"), None, None));
    assert_eq!(w.save(Caller::Seat, &id, None, &v.sha256, &tmp.path().join("out")).expect("open"), b"x");
}

/// An answer and a message with files, without a word beside; the vote shows
/// each file as the version names it.
#[test]
fn a_draft_names_files_that_are_held() {
    let mut w = World::with_files(&ABC);
    w.st("a").session.settings.consulate_check = false;
    let tmp = tempfile::tempdir().expect("tmp");
    let id = w.submit("a", "one", "hello");
    w.run(4);
    let (b, key) = (bytes(100, 7), w.key.id().to_string());
    let f = file("n.pdf", &b);
    let rt = w._rt.handle().clone();
    let _guard = rt.enter();
    let answer = |files: Vec<ExtFile>| Command::ConsulateAnswer { request: id.clone(), role: Role::Answer, text: None, json: None, files };
    assert_eq!(w.st("a").ask(Caller::Seat, answer(vec![f.clone()])).expect_err("not here").to_string(), "consulate: file not uploaded");
    assert!(w.st("a").ask(Caller::Seat, answer(vec![])).is_err(), "nothing at all");
    w.upload("a", true, &b).expect("room");
    w.st("a").ask(Caller::Seat, answer(vec![f.clone()])).expect("put up");
    let read = |w: &mut World, id: &str| match w.st("a").ask(Caller::Seat, Command::ConsulateRead { id: id.to_string() }).expect("read") {
        Reply::ConsulateItem(v) => v,
        other => panic!("{other:?}"),
    };
    let shown = |v: &FileView| (v.name.clone(), v.mime.clone(), v.size, v.sha256.clone(), v.check);
    let want = (Some(f.name.clone()), Some(f.mime.clone()), f.size, f.sha256.clone(), None);
    let v = read(&mut w, &id).versions.remove(0);
    assert_eq!(shown(&v.files[0]), want);
    assert_eq!(w.save(Caller::Seat, &id, Some(&v.version), &f.sha256, &tmp.path().join("out")).expect("ours"), b);
    let send = Command::ConsulateSend { key, about: None, text: None, json: None, files: vec![f.clone()] };
    w.st("a").ask(Caller::Seat, send).expect("put up");
    let row = w.rows("a", Caller::Seat, "").into_iter().find(|r| r.id != id).expect("the message");
    assert_eq!(shown(&row.files[0]), want);
    assert_eq!(w.save(Caller::Seat, &row.id, None, &f.sha256, &tmp.path().join("out")).expect("ours"), b);
}

#[test]
fn only_a_plain_file_for_a_known_key_is_taken_in() {
    let mut w = World::with_files(&ABC);
    w.run(2);
    let tmp = tempfile::tempdir().expect("tmp");
    let at = |n: &str| tmp.path().join(n).to_string_lossy().into_owned();
    std::fs::write(at("empty"), b"").expect("write");
    std::fs::write(at("one.pdf"), b"x").expect("write");
    let key = w.key.id().to_string();
    let mut add = |store, to: &str, path: String| body(w.st("a").ask(Caller::Seat, Command::ExternalFileAdd { store, to: to.into(), path, name: None, mime: None }));
    for (path, why) in [(at("none"), "not readable"), (at("."), "no plain file"), (at("empty"), "empty")] {
        let got = plain_file(std::path::Path::new(&path)).expect_err(&path).to_string();
        assert!(got.contains(why), "{path} {got}");
    }
    let (mut opened, size) = plain_file(std::path::Path::new(&at("one.pdf"))).expect("plain");
    std::fs::write(at("two.pdf"), b"yy").expect("write");
    std::fs::rename(at("two.pdf"), at("one.pdf")).expect("replaced");
    let mut got = Vec::new();
    std::io::Read::read_to_end(&mut opened, &mut got).expect("read");
    assert_eq!((size, got.as_slice()), (1, b"x".as_slice()), "what was looked at is what is read");
    assert!(add(Book::Consulate, &key, "../x".into()).contains("absolute path"));
    assert!(add(Book::Consulate, "00000000000000ab", at("one.pdf")).starts_with("consulate: "));
    w.declare("b", &[]);
    let old = w.st("a").ask(Caller::Seat, Command::ExternalFileAdd { store: Book::Consulate, to: key, path: at("one.pdf"), name: None, mime: None });
    assert_eq!(old.expect_err("an older build").to_string(), "consulate: no files yet - older build: b");
}

/// The actor opens no path a member names: one on a dead mount would hold it.
#[test]
fn the_actor_does_not_look_at_the_path() {
    let mut w = World::with_files(&ABC);
    w.run(2);
    let (rt, key) = (w._rt.handle().clone(), w.key.id().to_string());
    let _guard = rt.enter();
    let add = Command::ExternalFileAdd { store: Book::Consulate, to: key, path: "/no/such/file".into(), name: None, mime: None };
    let got = body(w.st("a").ask(Caller::Seat, add));
    assert!(!got.contains("not readable"), "{got}");
}

/// Its request was withdrawn before the checker saw the file.
#[test]
fn a_file_whose_check_ended_is_released() {
    for set_up in [true, false] {
        let mut w = World::checking(&ABC);
        let tmp = tempfile::tempdir().expect("tmp");
        let id = w.submit_files("a", "one", &[("n.txt", b"x")]);
        w.run(3);
        w.judge(CheckResult::Ok);
        let v = w.seen(Caller::Seat, &id).remove(0);
        let name = v.check_id.expect("its name");
        assert!(w.release("a", Caller::Seat, &name).is_err(), "it waits");
        let cancel = w.cancel(&id, "a");
        w.st("a").ext_put_local(vec![cancel]).expect("kept");
        w.run(6);
        if !set_up {
            w.st("a").session.settings.consulate_check_command.clear();
        }
        assert_eq!((w.next("a"), w.check_file(&id)), (None, Some(CheckState::NotChecked)), "{set_up}");
        w.release("a", Caller::Seat, &name).expect("released");
        assert_eq!(w.check_file(&id), Some(CheckState::Released));
        assert_eq!(w.save(Caller::Seat, &id, None, &v.sha256, &tmp.path().join("out")).expect("open"), b"x");
    }
}

/// Files that are no text after all: each costs a turn of its own.
#[test]
fn a_turn_of_the_checker_reads_one_file() {
    let mut w = World::checking(&ABC);
    let id = w.submit_files("a", "one", &[("1", &[0xff, 1]), ("2", &[0xff, 2]), ("3", &[0xff, 3])]);
    w.run(3);
    w.judge(CheckResult::Ok);
    for n in 1..=3 {
        assert_eq!(w.next("a"), None);
        let looked = w.seen(Caller::Seat, &id).iter().filter(|f| f.check == Some(CheckState::NotCheckable)).count();
        assert_eq!(looked, n);
    }
}

/// The run that got none of them is followed by the next at once.
#[test]
fn a_file_put_off_waits_for_no_pause() {
    let mut w = World::checking(&ABC);
    w.st("a").session.settings.consulate_check_command = "sleep 0.3".to_string();
    let id = w.submit_files("a", "one", &[("1", &[0xff, 1]), ("2", &[0xff, 2])]);
    w.run(3);
    w.judge(CheckResult::Ok);
    let runs = w.st("a").check.runner.runs;
    for n in 1..=2 {
        w.st("a").check_tick();
        assert_eq!(w.st("a").check.runner.runs, runs + n, "a run at once");
        assert_eq!(w.next("a"), None);
        w.st("a").check.runner.await_idle();
    }
    assert!(w.seen(Caller::Seat, &id).iter().all(|f| f.check == Some(CheckState::NotCheckable)));
}
