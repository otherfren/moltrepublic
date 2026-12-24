// SPDX-License-Identifier: GPL-3.0-or-later

//! What an agent is shown of a client's text before and after the check.

use molt_core::check::CheckState;
use molt_core::consulate::view::{ItemRow, ListQuery};
use molt_core::{Command, Reply};

use super::*;
use crate::Caller;

const ABC: [&str; 3] = ["a", "b", "c"];
const MARK: &str = "zebra-marker";
/// Every caller that is not the window.
const OTHERS: [Caller; 4] = [Caller::Internal, Caller::Seat, Caller::Read, Caller::Checker];

impl State {
    /// `cmd` as `caller` gives it.
    pub(super) fn ask(&mut self, caller: Caller, cmd: Command) -> Result<Reply, molt_core::MoltError> {
        self.caller = caller;
        let r = self.dispatch(cmd);
        self.caller = Caller::Internal;
        r
    }
}

impl World {
    /// The marker in text, JSON and idempotency key.
    pub(super) fn marked(&mut self, via: &str, n: u32) -> String {
        let (rid, key) = (self.rid(), self.key.id().to_string());
        let idem = format!("{MARK}-{n}");
        let salt = self.key.request_salt(&rid, &idem);
        let text = Some(ExtText(format!("{MARK} text {n}")));
        let json = Some(ExtText(format!("{{\"a\":\"{MARK} json\"}}")));
        let id = request_id(&rid, &key, &idem, None, &salt, &content_digest(text.as_ref(), json.as_ref(), &[]));
        let key_sig = self.key.sign_request(&rid, &id);
        let r = Request { id: id.clone(), key, gen: 1, idem: ExtText(idem), about: None, salt, text, json, files: vec![], key_sig };
        let epoch = self.st(via).consulate_mode().rev;
        let intake = self.intake(&id, via, self.now, epoch);
        self.st(via).ext_put_local(vec![ExtRecord::Request(r), intake]).expect("taken in");
        id
    }

    pub(super) fn rows(&mut self, name: &str, caller: Caller, search: &str) -> Vec<ItemRow> {
        let query = ListQuery { search: search.to_string(), ..ListQuery::default() };
        match self.st(name).ask(caller, Command::ConsulateList { query }).expect("a list") {
            Reply::ConsulateList(v) => v.rows,
            other => panic!("{other:?}"),
        }
    }
}

/// The reply as an MCP client gets it.
pub(super) fn body(r: Result<Reply, molt_core::MoltError>) -> String {
    match r {
        Ok(r) => serde_json::to_string(&r).expect("json"),
        Err(e) => e.to_string(),
    }
}

#[test]
fn an_unchecked_text_is_shown_to_the_window_alone() {
    let mut w = World::new(&ABC);
    let id = w.marked("a", 1);
    w.run(3);
    let read = || Command::ConsulateRead { id: id.clone() };
    let list = || Command::ConsulateList { query: ListQuery::default() };
    // a list shows the start of one part
    for (cmd, hits) in [(read(), 3), (list(), 2)] {
        assert_eq!(body(w.st("a").ask(Caller::Window, cmd.clone())).matches(MARK).count(), hits);
        for caller in OTHERS {
            let got = body(w.st("a").ask(caller, cmd.clone()));
            assert!(got.contains(&id) && !got.contains(MARK), "{caller:?} {got}");
        }
    }
    let row = w.rows("a", Caller::Seat, "").remove(0);
    assert_eq!((row.check, row.withheld), (Some(CheckState::NotSetUp), true));
    let seen = w.rows("a", Caller::Window, "").remove(0);
    assert_eq!((seen.check, seen.withheld), (Some(CheckState::NotSetUp), false));
    w.st("a").session.settings.consulate_check = false;
    let row = w.rows("a", Caller::Seat, MARK).remove(0);
    assert_eq!((row.check, row.withheld), (None, false), "switched off");
}

#[test]
fn search_says_nothing_about_a_withheld_text() {
    let mut w = World::new(&ABC);
    let id = w.marked("a", 1);
    w.run(3);
    assert_eq!(w.rows("a", Caller::Window, MARK).len(), 1);
    for caller in OTHERS {
        assert!(w.rows("a", caller, MARK).is_empty(), "{caller:?}");
        assert_eq!(w.rows("a", caller, &id[..12]).len(), 1, "ids are found");
    }
}
