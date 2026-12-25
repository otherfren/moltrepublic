// SPDX-License-Identifier: GPL-3.0-or-later

//! A file shared about a withheld request is withheld with it: its row, its
//! bytes, the votes on it and every line that names it.

use molt_core::check::{CheckItem, CheckResult};
use molt_core::{ChannelRef, ChatMessage, Command, EventEnvelope, FileMeta, MessageId, ProposalFilter, ProposalId, Reply};

use super::check::{body, thread, OTHERS};
use super::*;
use crate::Caller;

const ABC: [&str; 3] = ["a", "b", "c"];
const NAME: &str = "zebra-marker.pdf";

fn sum(n: u8) -> String {
    format!("{n:02x}").repeat(32)
}

fn kept(id: &MessageId, n: u8, name: &str, shared_ts: u64) -> Value {
    json!({
        "op": "persist", "id": id.to_string(), "by": "b", "name": name, "kind": "PDF", "size": 3,
        "checksum": sum(n), "shared_ts": shared_ts, "key_b64": "", "pieces": 0, "root": "",
    })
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
        self.persist_at(id, n, name, crate::now_secs());
    }

    fn persist_at(&mut self, id: &MessageId, n: u8, name: &str, shared_ts: u64) {
        self.next += 1;
        let payload = kept(id, n, name, shared_ts);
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
    // whatever its sharer's clock said
    w.persist_at(&MessageId([8; 16]), 8, "old-marker.pdf", 1_000);
    assert!(!w.reads(Caller::Seat).contains("old-marker"));
    w.st("a").session.settings.consulate_check = false;
    assert!(w.reads(Caller::Seat).contains(NAME));
}

/// Kept before the first API key: no client can be quoted in it.
#[test]
fn a_file_kept_before_the_first_key_is_shown() {
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("runtime");
    let _guard = rt.enter();
    let mut b = Builder::new_with_features(&ABC, 2, &[BLOCK_V2_FEATURE], false);
    let (mut st, _tmp, _dir) = crate::tests::stored_chain_signer(&b, "a", &ABC);
    let keep = |id: u64, n: u8, name: &str| ChainChange::Applied { proposal_id: id, surface: Surface::Files, payload: kept(&MessageId([n; 16]), n, name, 1_000) };
    let key = ConsulateKey::draw().expect("random");
    for change in [
        keep(1, 1, "early.pdf"),
        ChainChange::Applied { proposal_id: 2, surface: Surface::Organization, payload: json!({ "op": "set_features", "value": CONSULATE_FEATURE }) },
        keep(3, 2, "between.pdf"),
        applied(4, key_set(&key)),
        keep(5, 3, "late.pdf"),
    ] {
        st.receive_block(b.commit(change, &ABC[..2]));
    }
    for caller in OTHERS {
        let got = body(st.ask(caller, Command::ReadUploads));
        assert!(got.contains("early.pdf") && got.contains("between.pdf") && !got.contains("late.pdf"), "{caller:?} {got}");
    }
    assert!(body(st.ask(Caller::Window, Command::ReadUploads)).contains("late.pdf"));
}

/// An update finds many old files whose origin nobody noted.
#[test]
fn a_reply_folds_the_files_once_however_many_there_are() {
    let mut w = World::new(&ABC);
    let folds = |w: &mut World| {
        let before = crate::files_state::FOLDS.with(std::cell::Cell::get);
        w.reads(Caller::Seat);
        crate::files_state::FOLDS.with(std::cell::Cell::get) - before
    };
    w.persist(&MessageId([1; 16]), 1, NAME);
    let one = folds(&mut w);
    for n in 2..30 {
        w.persist(&MessageId([n; 16]), n, NAME);
    }
    assert_eq!(folds(&mut w), one);
}

/// What is said about keeping or deleting the file goes with it.
#[test]
fn the_discussion_of_a_vote_on_a_withheld_file_is_withheld() {
    let mut w = World::new(&ABC);
    let (item, share) = w.one_file();
    let free = w.file(2, ChannelRef::Group, "free.pdf");
    let mut said = Vec::new();
    for (n, (op, id)) in (10u8..).zip([("persist", share), ("delete", share), ("persist", free)]) {
        let card = 80 + u64::from(n);
        let payload = json!({ "op": op, "id": id.to_string() });
        w.st("a").proposals.insert(card, ProposalRecord::new(Surface::Files, payload, "b".into()));
        said.push(w.say(n, ChannelRef::Patch { id: ProposalId(card) }, &format!("words {n}")));
    }
    let chat = |w: &mut World, caller| body(w.st("a").ask(caller, super::check::chat(None)));
    for caller in OTHERS {
        let got = chat(&mut w, caller);
        assert!(!got.contains("words 10") && !got.contains("words 11") && got.contains("words 12"), "{caller:?} {got}");
    }
    assert!(chat(&mut w, Caller::Window).contains("words 10"));
    w.submit_word("a", &item, CheckResult::Ok).expect("taken");
    assert!(chat(&mut w, Caller::Seat).contains("words 10"));
}

/// Votes on files shared in each other's discussions, as only a peer that
/// makes up ids can have them.
#[test]
fn a_ring_of_votes_and_files_is_withheld() {
    let mut w = World::new(&ABC);
    for (n, card) in [(1u8, 91u64), (2, 90)] {
        let payload = json!({ "op": "persist", "id": MessageId([n; 16]).to_string() });
        w.st("a").proposals.insert(if card == 91 { 90 } else { 91 }, ProposalRecord::new(Surface::Files, payload, "b".into()));
        w.file(n, ChannelRef::Patch { id: ProposalId(card) }, NAME);
    }
    w.now += 61;
    w.check_beat("a");
    assert!(!w.reads(Caller::Seat).contains(NAME));
    assert!(w.reads(Caller::Window).contains(NAME));
}

/// Nor does a page or its check tell a withheld file from one nobody has.
#[test]
fn the_wiki_knows_a_withheld_file_as_little_as_an_invented_one() {
    let mut w = World::new(&ABC);
    let (item, _) = w.one_file();
    let dry = |w: &mut World, caller, n: u8| {
        let content = format!("# a\n\n[it](upload:{})\n", sum(n));
        let edits = vec![molt_core::WikiEdit::Create { path: "a/b.md".to_string(), content }];
        let cmd = Command::WikiEdit { edits, dry_run: true, allow_warnings: Default::default(), supersedes: None, repair_links: false };
        body(w.st("a").ask(caller, cmd)).replace(&sum(n), "")
    };
    assert_ne!(dry(&mut w, Caller::Window, 1), dry(&mut w, Caller::Window, 9));
    for caller in OTHERS {
        assert_eq!(dry(&mut w, caller, 1), dry(&mut w, caller, 9), "{caller:?}");
        assert!(dry(&mut w, caller, 1).contains("unresolved"));
    }
    w.submit_word("a", &item, CheckResult::Ok).expect("taken");
    assert_ne!(dry(&mut w, Caller::Seat, 1), dry(&mut w, Caller::Seat, 9));
}

/// The name of a file that could not be shared, and whatever the window's
/// toast names, go to nobody else, and to nobody once the workspace is left.
#[test]
fn a_notice_and_a_toast_name_no_file_to_an_agent() {
    let mut w = World::new(&ABC);
    let failed = |channel| Command::NetFileShareFailed { name: "other-marker.pdf".to_string(), reason: "no such file".to_string(), channel, generation: None };
    let notice = |w: &mut World, caller| body(w.st("a").ask(caller, Command::ReadSession));
    let toast = |w: &mut World, caller| {
        let Ok(Reply::UiState { snapshot: Some(s) }) = w.st("a").ask(caller, Command::ReadUiState) else { panic!("a window") };
        s.toast
    };
    w.st("a").ask(Caller::Internal, failed(ChannelRef::Group)).expect("noted");
    // the window gives a second file of that name another one
    w.st("a").ui_state = Some(molt_core::UiSnapshot { toast: "saved zebra-marker (1).pdf".to_string(), ..Default::default() });
    assert!(notice(&mut w, Caller::Window).contains("other-marker") && toast(&mut w, Caller::Window).contains("(1)"));
    for caller in OTHERS {
        let got = notice(&mut w, caller);
        assert!(!got.contains("other-marker") && got.contains("share-failed"), "{caller:?}");
        assert_eq!(toast(&mut w, caller), "", "{caller:?}");
    }
    let fixed = molt_core::UiSnapshot { toast: "Copied".to_string(), toast_plain: true, ..Default::default() };
    let named = w.st("a").ui_state.replace(fixed);
    assert_eq!(toast(&mut w, Caller::Seat), "Copied");
    w.st("a").ui_state = named;
    w.st("a").reset_workspace_state();
    for caller in [Caller::Window, Caller::Seat] {
        assert!(!notice(&mut w, caller).contains("share-failed"));
        assert_eq!(toast(&mut w, caller), "");
    }
}

/// `early` seals on both branches, `kept` on the chosen one alone; the other
/// had the first API key.
fn chosen_seat() -> (Builder, State, (tempfile::TempDir, std::path::PathBuf)) {
    seat_after(true)
}

/// `choice`: the chain says that there was another branch.
fn seat_after(choice: bool) -> (Builder, State, (tempfile::TempDir, std::path::PathBuf)) {
    crate::chain::branch::ARMED_HERE.with(|a| a.set(true));
    let keep = |id: u64, n: u8, name: &str| ChainChange::Applied { proposal_id: id, surface: Surface::Files, payload: kept(&MessageId([n; 16]), n, name, 1_000) };
    let mut x = Builder::new_with_features(&ABC, 2, &[BLOCK_V2_FEATURE], false);
    let (mut st, tmp, dir) = crate::tests::stored_chain_signer(&x, "a", &ABC);
    st.receive_block(x.commit(keep(1, 1, "early.pdf"), &ABC[..2]));
    let base_hash = x.head_hash.clone();
    let mut y = x.clone();
    y.commit(applied(300, key_set(&ConsulateKey::draw().expect("random"))), &ABC[1..]);
    st.receive_block(x.commit(keep(2, 2, "above.pdf"), &ABC[..2]));
    let chosen_root = x.head_hash.clone();
    st.receive_block(x.commit(keep(3, 3, "tip.pdf"), &ABC[..2]));
    let run = molt_core::chain::DroppedRun { from_height: 2, first_hash: y.head_hash.clone(), head_height: 2, head_hash: y.head_hash.clone() };
    let chosen = ChainChange::BranchChosen { base_height: 1, base_hash, tip_height: 3, tip_hash: x.head_hash.clone(), chosen_root, dropped: vec![run] };
    if choice {
        st.receive_block(x.commit(chosen, &ABC[..2]));
    }
    let on = json!({ "op": "set_features", "value": CONSULATE_FEATURE });
    st.receive_block(x.commit(ChainChange::Applied { proposal_id: 4, surface: Surface::Organization, payload: on }, &ABC[..2]));
    assert_eq!(st.chain.blocks.len(), if choice { 6 } else { 5 }, "all of it is held");
    (x, st, (tmp, dir))
}

/// What was kept above the fork may quote a client of the dropped branch.
#[test]
fn a_file_kept_above_a_fork_is_not_early() {
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("runtime");
    let _guard = rt.enter();
    let (mut x, mut st, _tmp) = chosen_seat();
    let key = ConsulateKey::draw().expect("random");
    for with_key in [false, true] {
        if with_key {
            st.receive_block(x.commit(applied(5, key_set(&key)), &ABC[..2]));
        }
        for caller in OTHERS {
            let got = body(st.ask(caller, Command::ReadUploads));
            assert!(got.contains("early.pdf") && !got.contains("above.pdf") && !got.contains("tip.pdf"), "{caller:?} {got}");
        }
    }
    assert!(body(st.ask(Caller::Window, Command::ReadUploads)).contains("above.pdf"));
}

/// A cut takes the choice from the chain; a seat that saw a key the chain
/// does not have knows better.
#[test]
fn a_key_of_a_dropped_branch_is_remembered() {
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("runtime");
    let _guard = rt.enter();
    let (_, mut st, _tmp) = chosen_seat();
    st.chain.blocks.retain(|b| !matches!(b.change, ChainChange::BranchChosen { .. }));
    assert!(body(st.ask(Caller::Seat, Command::ReadUploads)).contains("above.pdf"));
    st.check.file.edit(|k| k.keyed = true);
    assert!(!body(st.ask(Caller::Seat, Command::ReadUploads)).contains(".pdf"));
}

/// A cut takes the choice too, and the chosen chain gets a key of its own.
#[test]
fn a_later_key_does_not_make_a_file_above_a_fork_early() {
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("runtime");
    let _guard = rt.enter();
    // whether the seat's beat came between the choice and the cut, and
    // whether it saw the choice or just the other branch's key
    for (beat, choice) in [(true, true), (false, true), (true, false)] {
        let (mut x, mut st, _tmp) = seat_after(choice);
        let look = |st: &mut State| {
            st.check.shares_at = 0;
            st.check_tick();
            let got = body(st.ask(Caller::Seat, Command::ReadUploads));
            assert!(!got.contains("above.pdf") && !got.contains("tip.pdf"), "{beat} {choice} {got}");
        };
        if !choice {
            st.check.file.edit(|k| k.keyed = true);
        }
        if beat {
            look(&mut st);
        }
        let upto = if choice { 5 } else { 4 };
        let state = crate::chain::checkpoint_state(&x.blocks, upto).expect("a state");
        let cut = ChainChange::Checkpoint { upto, state_hash: crate::chain::checkpoint_state_hash(&state) };
        st.receive_block(x.commit(cut, &ABC[..2]));
        assert_eq!(st.chain.blocks.len(), 1, "the choice is gone");
        look(&mut st);
        let key = ConsulateKey::draw().expect("random");
        st.receive_block(x.commit(applied(5, key_set(&key)), &ABC[..2]));
        assert_eq!(st.chain.blocks.len(), 2);
        look(&mut st);
        st.check_flush();
        let file = st.active.as_ref().expect("active").handle.__ext_checks_on_disk(BOOK);
        st.check.reset_workspace();
        st.check_adopt(file);
        look(&mut st);
        assert!(body(st.ask(Caller::Window, Command::ReadUploads)).contains("above.pdf"));
    }
}

/// A cut may take the only trace of a fork: its note is on the disk before.
#[test]
fn the_fork_is_on_the_disk_before_the_choice_is_dropped() {
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("runtime");
    let _guard = rt.enter();
    for writable in [true, false] {
        let (mut x, mut st, (_tmp, dir)) = chosen_seat();
        // the choice and the cut without a beat between them
        let held = st.chain.blocks.len();
        if !writable {
            let _ = std::fs::remove_dir_all(dir.join("consulate"));
            std::fs::write(dir.join("consulate"), b"in the way").expect("blocked");
        }
        let state = crate::chain::checkpoint_state(&x.blocks, 5).expect("a state");
        let cut = ChainChange::Checkpoint { upto: 5, state_hash: crate::chain::checkpoint_state_hash(&state) };
        st.receive_block(x.commit(cut, &ABC[..2]));
        if !writable {
            assert_eq!(st.chain.blocks.len(), held + 1, "the choice stays");
            continue;
        }
        assert_eq!(st.chain.blocks.len(), 1);
        // the program dies here
        let file = st.active.as_ref().expect("active").handle.__ext_checks_on_disk(BOOK);
        st.check.reset_workspace();
        st.check_adopt(file);
        st.receive_block(x.commit(applied(5, key_set(&ConsulateKey::draw().expect("random"))), &ABC[..2]));
        st.check_tick();
        let got = body(st.ask(Caller::Seat, Command::ReadUploads));
        assert!(!got.contains("above.pdf") && !got.contains("tip.pdf"), "{got}");
    }
}

/// Without a choice the blocks tell nothing the cut does not carry.
#[test]
fn a_checks_file_that_cannot_be_written_stops_no_other_cut() {
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("runtime");
    let _guard = rt.enter();
    let (mut x, mut st, (_tmp, dir)) = seat_after(false);
    let _ = std::fs::remove_dir_all(dir.join("consulate"));
    std::fs::write(dir.join("consulate"), b"in the way").expect("blocked");
    st.check.file.edit(|k| k.opened = !k.opened);
    let upto = x.blocks.last().expect("a tip").height;
    let state = crate::chain::checkpoint_state(&x.blocks, upto).expect("a state");
    let cut = ChainChange::Checkpoint { upto, state_hash: crate::chain::checkpoint_state_hash(&state) };
    st.receive_block(x.commit(cut, &ABC[..2]));
    assert_eq!(st.chain.blocks.len(), 1);
}

/// A restart may bring back the chain before it.
#[test]
fn a_chain_that_is_not_saved_leaves_no_note() {
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("runtime");
    let _guard = rt.enter();
    let (mut x, mut st, _tmp) = seat_after(false);
    st.check_tick();
    st.chain.lock.fail_chain_writes = true;
    let before = st.check.file.kept.clone();
    let key = ConsulateKey::draw().expect("random");
    st.receive_block(x.commit(applied(5, key_set(&key)), &ABC[..2]));
    assert!(st.chain.unsaved);
    st.check_tick();
    let kept = &st.check.file.kept;
    assert_eq!((kept.keyed, &kept.first_key, kept.fork), (false, &None, before.fork));
    st.chain.lock.fail_chain_writes = false;
    assert!(st.persist_chain_now());
    st.check_tick();
    assert_eq!(st.check.file.kept.first_key.as_deref(), Some(key.id()));
}

/// The key the seat saw is gone and another one came with the same step.
#[test]
fn another_first_key_does_not_stand_for_the_one_seen() {
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("runtime");
    let _guard = rt.enter();
    let mut b = Builder::new_with_features(&ABC, 2, &[BLOCK_V2_FEATURE], false);
    let (mut st, _tmp, _dir) = crate::tests::stored_chain_signer(&b, "a", &ABC);
    let on = json!({ "op": "set_features", "value": CONSULATE_FEATURE });
    st.receive_block(b.commit(ChainChange::Applied { proposal_id: 1, surface: Surface::Organization, payload: on }, &ABC[..2]));
    let payload = kept(&MessageId([1; 16]), 1, NAME, 1_000);
    st.receive_block(b.commit(ChainChange::Applied { proposal_id: 2, surface: Surface::Files, payload }, &ABC[..2]));
    let mut other = b.clone();
    st.receive_block(b.commit(applied(3, key_set(&ConsulateKey::draw().expect("random"))), &ABC[..2]));
    st.check_tick();
    assert!(body(st.ask(Caller::Seat, Command::ReadUploads)).contains(NAME), "before the first key");
    st.check.file.edit(|k| k.shares.clear());
    other.commit(applied(3, key_set(&ConsulateKey::draw().expect("random"))), &ABC[1..]);
    st.adopt_chain(other.blocks.clone());
    assert!(!body(st.ask(Caller::Seat, Command::ReadUploads)).contains(NAME));
}

/// A change of branch can take a file and bring it back.
#[test]
fn the_note_of_a_file_outlives_its_place_in_the_chain() {
    let mut w = World::new(&ABC);
    let (item, share) = w.one_file();
    let free = w.file(2, ChannelRef::Group, "free.pdf");
    let id = share.to_string();
    w.persist(&share, 1, NAME);
    w.persist(&free, 2, "free.pdf");
    let beat = |w: &mut World| {
        w.now += 61;
        w.check_beat("a");
    };
    beat(&mut w);
    let noted = w.st("a").check.file.kept.shares.clone();
    assert_eq!(noted.len(), 2);
    let blocks = w.st("a").chain.blocks.len();
    let files = w.st("a").chain.applied.remove(&Surface::Files).expect("two files");
    let st = w.st("a");
    st.chat.clear();
    st.chat_pos.clear();
    assert!(st.files_state().is_empty() && st.chain.blocks.len() == blocks);
    beat(&mut w);
    assert_eq!(w.st("a").check.file.kept.shares, noted);
    // and it follows what is said of its request
    w.submit_word("a", &item, CheckResult::Ok).expect("taken");
    beat(&mut w);
    assert_ne!(w.st("a").check.file.kept.shares[&id], noted[&id]);
    // a file nobody keeps any more does not stay for ever
    let many = (0..2 * u128::try_from(crate::check::shares::GONE_NOTES).expect("small")).map(|n| (MessageId(n.to_be_bytes()).to_string(), Default::default()));
    w.st("a").check.file.edit(|k| k.shares.extend(many));
    w.st("a").chain.applied.insert(Surface::Files, files);
    beat(&mut w);
    let shares = &w.st("a").check.file.kept.shares;
    assert_eq!(shares.len(), crate::check::shares::GONE_NOTES + 2);
    assert!(shares.contains_key(&id));
}
