// SPDX-License-Identifier: GPL-3.0-or-later

//! A file shared about a withheld request is withheld with it: its row, its
//! bytes, the votes on it and every line that names it.

use molt_core::check::{CheckItem, CheckResult};
use molt_core::{ChannelRef, ChatMessage, Command, EventEnvelope, FileMeta, MessageId, ProposalFilter, Reply};

use super::check::{body, thread, OTHERS};
use super::*;
use crate::Caller;

const ABC: [&str; 3] = ["a", "b", "c"];
const NAME: &str = "zebra-marker.pdf";

fn sum(n: u8) -> String {
    format!("{n:02x}").repeat(32)
}

impl World {
    /// A file of seat `b` in `channel`, as it lands at `a`.
    fn file(&mut self, n: u8, channel: ChannelRef, name: &str) -> MessageId {
        let (id, ts) = (MessageId([n; 16]), crate::now_secs());
        let mut msg = ChatMessage::text(id, "b", "", ts).with_channel(channel);
        msg.file = Some(FileMeta {
            name: name.to_string(),
            size: 3,
            kind: "PDF".to_string(),
            modified: 100,
            available: true,
            checksum: sum(n),
            key_b64: String::new(),
            pieces: 0,
            root: String::new(),
        });
        self.st("a").apply(&EventEnvelope { prev_seq: 0, seq: 500 + u64::from(n), ts, by: "b".to_string(), body: WorkspaceEvent::Chat(msg) });
        id
    }

    /// The republic keeps it.
    fn persist(&mut self, id: &MessageId, n: u8, name: &str) {
        self.next += 1;
        let payload = json!({
            "op": "persist", "id": id.to_string(), "by": "b", "name": name, "kind": "PDF", "size": 3,
            "checksum": sum(n), "shared_ts": crate::now_secs(), "key_b64": "", "pieces": 0, "root": "",
        });
        let block = self.b.commit(ChainChange::Applied { proposal_id: self.next, surface: Surface::Files, payload }, &ABC[..2]);
        for s in &mut self.seats {
            s.st.receive_block(block.clone());
        }
    }

    fn one_file(&mut self) -> (CheckItem, MessageId) {
        self.set_up("a");
        let id = self.marked("a", 1);
        self.run(3);
        let share = self.file(1, thread(&id), NAME);
        (self.next("a").expect("one"), share)
    }

    fn reads(&mut self, caller: Caller) -> String {
        let all = |surface| Command::ReadState { surface, channel: None, view: None };
        let mut got = String::new();
        for cmd in [
            Command::ReadUploads,
            Command::ReadSession,
            Command::ReadChain,
            Command::ReadMembers,
            Command::ReadMirror,
            all(Surface::Chat),
            all(Surface::Files),
            Command::ListProposals { filter: ProposalFilter::All, limit: 100, cursor: None, with_texts: true, surface: None },
        ] {
            got.push_str(&body(Ok(self.st("a").ask(caller, cmd).expect("a read"))));
        }
        got
    }
}

#[test]
fn a_file_goes_with_the_request_it_was_shared_about() {
    let mut w = World::new(&ABC);
    let (item, share) = w.one_file();
    let free = w.file(2, ChannelRef::Group, "free.pdf");
    let resolve = |n: u8| Command::ResolveUpload { checksum: sum(n) };
    let fetch = |id: MessageId| Command::DownloadFile { id, dest: None };
    assert!(w.reads(Caller::Window).contains(NAME));
    assert!(body(w.st("a").ask(Caller::Window, resolve(1))).contains(NAME));
    for caller in OTHERS {
        let got = w.reads(caller);
        assert!(!got.contains(NAME) && !got.contains(&sum(1)) && got.contains("free.pdf"), "{caller:?} {got}");
        // as if there were none
        let (known, unknown) = (body(w.st("a").ask(caller, resolve(1))), body(w.st("a").ask(caller, resolve(9))));
        assert_eq!(known.replace(&sum(1), ""), unknown.replace(&sum(9), ""), "{caller:?}");
        let none = MessageId([9; 16]);
        let (known, unknown) = (body(w.st("a").ask(caller, fetch(share))), body(w.st("a").ask(caller, fetch(none))));
        assert_eq!(known.replace(&share.to_string(), ""), unknown.replace(&none.to_string(), ""), "{caller:?}");
        assert!(body(w.st("a").ask(caller, resolve(2))).contains("free.pdf"));
    }
    // what the seat keeps for others does not depend on who asks
    assert_eq!(w.st("a").uploads_view().len(), 2);
    assert!(w.st("a").share_identity(&free).is_ok());
    w.submit_word("a", &item, CheckResult::Ok).expect("taken");
    for caller in OTHERS {
        assert!(w.reads(caller).contains(NAME), "{caller:?}");
        assert!(body(w.st("a").ask(caller, resolve(1))).contains(NAME), "{caller:?}");
    }
}

/// The vote is there, the file it is about is not named.
#[test]
fn a_vote_on_a_withheld_file_does_not_name_it() {
    let mut w = World::new(&ABC);
    let (item, share) = w.one_file();
    let payload = json!({ "op": "persist", "id": share.to_string() });
    let got = w.st("a").ask(Caller::Window, Command::Propose { surface: Surface::Files, payload }).expect("a vote");
    let Reply::Proposed { id: proposal, .. } = got else { panic!("{got:?}") };
    let read = || Command::ReadProposal { id: proposal.0 };
    assert!(body(w.st("a").ask(Caller::Window, read())).contains(NAME));
    for caller in OTHERS {
        let got = body(w.st("a").ask(caller, read()));
        assert!(got.contains(&share.to_string()) && got.contains("persist") && !got.contains(NAME), "{caller:?} {got}");
        assert!(!w.reads(caller).contains(NAME), "{caller:?}");
    }
    w.submit_word("a", &item, CheckResult::Ok).expect("taken");
    assert!(body(w.st("a").ask(Caller::Seat, read())).contains(NAME));
}

/// A persisted file outlives its message; where it came from is kept.
#[test]
fn a_persisted_file_is_judged_by_where_it_was_shared() {
    let mut w = World::new(&ABC);
    let (item, share) = w.one_file();
    let free = w.file(2, ChannelRef::Group, "free.pdf");
    w.persist(&share, 1, NAME);
    w.persist(&free, 2, "free.pdf");
    let gone = |w: &mut World| {
        let st = w.st("a");
        st.chat.clear();
        st.chat_pos.clear();
    };
    w.now += 61;
    w.check_beat("a");
    w.st("a").check_flush();
    gone(&mut w);
    w.reopen("a");
    for caller in OTHERS {
        let got = w.reads(caller);
        assert!(!got.contains(NAME) && got.contains("free.pdf"), "{caller:?} {got}");
    }
    assert!(w.reads(Caller::Window).contains(NAME));
    let item = w.next("a").unwrap_or(item);
    w.submit_word("a", &item, CheckResult::Ok).expect("taken");
    assert!(w.reads(Caller::Seat).contains(NAME));
    // the request itself goes; what passed stays readable
    w.now += 61;
    w.check_beat("a");
    for name in ABC {
        w.lose_store(name);
    }
    w.run(1);
    w.open("a").shelf.meta.synced = true;
    assert!(w.life("a", &item.id).is_none());
    assert!(w.reads(Caller::Seat).contains(NAME));
}

/// A file nobody here saw being shared.
#[test]
fn a_persisted_file_of_unknown_origin_is_withheld_where_clients_were_let_in() {
    let mut w = World::new(&ABC);
    let id = MessageId([7; 16]);
    w.persist(&id, 7, NAME);
    assert!(w.reads(Caller::Window).contains(NAME));
    assert!(!w.reads(Caller::Seat).contains(NAME));
    w.st("a").session.settings.consulate_check = false;
    assert!(w.reads(Caller::Seat).contains(NAME));
}

/// The name of a file that could not be shared.
#[test]
fn a_failed_share_is_not_named() {
    let mut w = World::new(&ABC);
    let (item, _) = w.one_file();
    let failed = Command::NetFileShareFailed {
        name: "other-marker.pdf".to_string(),
        reason: "no such file".to_string(),
        channel: thread(&item.id),
        generation: None,
    };
    w.st("a").ask(Caller::Internal, failed).expect("noted");
    let notice = |w: &mut World, caller| body(w.st("a").ask(caller, Command::ReadSession));
    assert!(notice(&mut w, Caller::Window).contains("other-marker"));
    for caller in OTHERS {
        let got = notice(&mut w, caller);
        assert!(!got.contains("other-marker") && got.contains("share-failed"), "{caller:?}");
    }
    w.st("a").ui_state = Some(molt_core::UiSnapshot { toast: format!("saved {NAME}"), ..Default::default() });
    assert_eq!(w.st("a").ui_state_shown().expect("a window").toast, "");
    w.submit_word("a", &item, CheckResult::Ok).expect("taken");
    assert!(notice(&mut w, Caller::Seat).contains("other-marker"));
    assert!(w.st("a").ui_state_shown().expect("a window").toast.contains(NAME));
}
