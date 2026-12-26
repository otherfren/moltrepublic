// SPDX-License-Identifier: GPL-3.0-or-later

//! Files as members and their agents meet them: names go with the text, the
//! content is checked on its own, and what is voted on names what is held.

use molt_core::check::{CheckItem, CheckResult, CheckState, CHECKED_FILE_MAX};
use molt_core::ext_store::{ExtFile, FileView};
use molt_core::{Command, MoltError, Reply};

use super::check::{body, OTHERS, STRANGERS};
use super::files::{bytes, file};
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
        self.rows("a", caller, id).remove(0).external.expect("a request").files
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
        let cmd = Command::ExternalFileSave {
            store: Book::Consulate,
            id: id.into(),
            version: version.map(Into::into),
            sha256: sha256.into(),
            dest: Some(dest.to_string_lossy().into_owned()),
        };
        let (tx, mut rx) = tokio::sync::oneshot::channel();
        let st = self.st("a");
        st.deferred_reply = Some(tx);
        st.caller = caller;
        let r = st.handle(cmd);
        st.caller = Caller::Internal;
        let r = if st.deferred_reply.take().is_some() { r } else { rx.try_recv().expect("an answer") };
        let Reply::ExternalFileSaved { path, bytes } = r? else { panic!("not saved") };
        let got = std::fs::read(path).expect("written");
        assert_eq!(u64::try_from(got.len()).expect("fits"), bytes);
        Ok(got)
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

#[test]
fn a_file_of_a_rejected_text_is_not_handed_out() {
    let mut w = World::checking(&ABC);
    let tmp = tempfile::tempdir().expect("tmp");
    let id = w.submit_files("a", "one", &[("n.pdf", b"x")]);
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
    let cases: [(&str, &[u8]); 3] = [("application/pdf", b"a"), ("text/plain", &large), ("text/plain", &[0xff, 0xfe, 0x00])];
    for (n, (mime, b)) in cases.into_iter().enumerate() {
        w.upload("a", false, b).expect("room");
        let mut f = file("n", b);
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
    for (path, why) in [(at("none"), "not readable"), (at("."), "no plain file"), (at("empty"), "empty"), ("../x".into(), "absolute path")] {
        let got = add(Book::Consulate, &key, path.clone());
        assert!(got.contains(why), "{path} {got}");
    }
    assert!(add(Book::Consulate, "00000000000000ab", at("one.pdf")).starts_with("consulate: "));
    w.declare("b", &[]);
    let old = w.st("a").ask(Caller::Seat, Command::ExternalFileAdd { store: Book::Consulate, to: key, path: at("one.pdf"), name: None, mime: None });
    assert_eq!(old.expect_err("an older build").to_string(), "consulate: no files yet - older build: b");
}
