// SPDX-License-Identifier: GPL-3.0-or-later

use molt_core::chain::{BLOCK_V2_FEATURE, CONSULATE_FEATURE};
use molt_core::consulate::{Effect, KeysView};
use molt_core::{ChainBlock, ChainChange, Command, ProposalId, WorkspaceEvent};
use molt_storage::consulate_key::{check_key, KeyMatch};
use serde_json::json;

use super::*;
use crate::chain::test_support::*;

const SEATS: [&str; 3] = ["a", "b", "c"];
const DAY: u64 = 86_400;

/// Seat `a` with its disk, 2-of-3, the Consulate enabled at 1.
struct Seat {
    st: crate::State,
    b: Builder,
    seq: u64,
    dir: std::path::PathBuf,
    tmp: tempfile::TempDir,
    rt: tokio::runtime::Runtime,
}

fn enabled() -> Builder {
    let mut b = Builder::new_with_features(&SEATS, 2, &[BLOCK_V2_FEATURE], false);
    b.commit_org(1, "set_features", CONSULATE_FEATURE, &["a", "b"]);
    b
}

fn on(b: Builder) -> Seat {
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("runtime");
    let guard = rt.enter();
    let (st, tmp, dir) = crate::tests::stored_chain_signer(&b, "a", &SEATS);
    drop(guard);
    Seat { st, b, seq: 100, dir, tmp, rt }
}

fn id_of(reply: Reply) -> u64 {
    match reply {
        Reply::Proposed { id, .. } => id.0,
        other => panic!("no card: {other:?}"),
    }
}

impl Seat {
    fn new() -> Seat {
        on(enabled())
    }

    fn run(&mut self, cmd: Command) -> Result<Reply, MoltError> {
        let _guard = self.rt.enter();
        self.st.handle(cmd)
    }

    fn refusal(&mut self, cmd: Command) -> String {
        self.run(cmd).expect_err("refused").to_string()
    }

    fn propose(&mut self, cmd: Command) -> u64 {
        id_of(self.run(cmd).expect("put up"))
    }

    /// What `from` sent, through the command the transport uses.
    fn hears(&mut self, from: &str, body: WorkspaceEvent) {
        self.seq += 1;
        let envelope =
            molt_core::EventEnvelope { prev_seq: 0, seq: self.seq, ts: 1_751_000_000 + self.seq, by: from.into(), body };
        self.run(Command::NetDelivered { from: from.into(), envelope, generation: None }).expect("taken");
    }

    fn card_of(&self, id: u64) -> Value {
        self.st.proposals[&id].payload.clone()
    }

    fn receives(&mut self, block: ChainBlock) {
        self.hears("b", WorkspaceEvent::Committed(block));
    }

    #[track_caller]
    fn passes(&mut self, id: u64) {
        let block = self.b.commit(change(id, self.card_of(id)), &["a", "b"]);
        self.receives(block);
        assert_eq!(self.st.proposals[&id].state, ProposalState::Applied);
    }

    fn create(&mut self) -> (u64, String) {
        let id = self.propose(Command::ConsulateKeyCreate { desc: "one".into(), limits: KeyLimits::default() });
        (id, self.card_of(id)["key"].as_str().expect("a key id").to_string())
    }

    fn renew(&mut self, key: &str, overlap_secs: u32) -> u64 {
        self.propose(Command::ConsulateKeyRenew { key: key.into(), overlap_secs: Some(overlap_secs) })
    }

    fn reveal(&mut self, key: &str) -> Result<String, String> {
        match self.run(Command::ConsulateKeyReveal { key: key.into() }) {
            Ok(Reply::ConsulateKey { key: of, secret }) => {
                assert_eq!(of, key);
                Ok(secret.0.clone())
            }
            Ok(other) => panic!("no secret: {other:?}"),
            Err(e) => Err(e.to_string()),
        }
    }

    /// A key in use and its secret.
    #[track_caller]
    fn key(&mut self) -> (String, String) {
        let (id, key) = self.create();
        self.passes(id);
        let secret = self.reveal(&key).expect("shown");
        (key, secret)
    }

    fn check(&self, secret: &str, now: u64) -> Option<KeyMatch> {
        check_key(secret, |id| self.st.consulate_accepts(id, now)).map(|(_, m)| m)
    }

    fn accepts(&self, secret: &str) -> bool {
        self.check(secret, molt_storage::now_secs()).is_some()
    }

    fn view(&mut self) -> KeysView {
        match self.run(Command::ConsulateKeys).expect("read") {
            Reply::ConsulateKeys(v) => *v,
            other => panic!("no keys: {other:?}"),
        }
    }

    /// The public keys sealed in the file.
    fn on_disk(&self) -> Vec<String> {
        let read = self.st.active.as_ref().expect("active").handle.load_ext_keys_blocking(Book::Consulate).expect("read");
        read.map(|b| serde_json::from_slice::<KeysFile>(&b).expect("json").sealed.iter().map(|s| s.pk.clone()).collect())
            .unwrap_or_default()
    }

    fn sealed(&self) -> usize {
        assert_eq!(self.on_disk().len(), self.st.consulate_keys.file.sealed.len(), "memory and disk agree");
        self.on_disk().len()
    }

    fn reopened(self, with_snapshot: bool) -> Seat {
        let guard = self.rt.enter();
        let st = crate::tests::reopen_chain_signer(self.st, &self.dir, &self.b, "a", with_snapshot);
        drop(guard);
        Seat { st, b: self.b, seq: self.seq + 1_000, dir: self.dir, tmp: self.tmp, rt: self.rt }
    }
}

fn change(id: u64, payload: Value) -> ChainChange {
    ChainChange::Applied { proposal_id: id, surface: Surface::Consulate, payload }
}

const NO_SECRET: &str = "consulate: no secret here - renew the key";
const OPEN: &str = "consulate: vote still open";

// --- shown once --------------------------------------------------------------

/// Not before the vote, once after it, never again; the card carries only
/// the public key.
#[test]
fn the_secret_is_shown_once() {
    let mut s = Seat::new();
    let (id, key) = s.create();
    assert_eq!(s.sealed(), 1, "on disk with the card");
    assert_eq!(s.reveal(&key), Err(OPEN.into()));
    s.passes(id);
    assert!(s.view().keys[0].to_reveal);
    let secret = s.reveal(&key).expect("shown");
    let read = ConsulateKey::parse(&secret).expect("a key");
    assert_eq!((read.id(), read.pk()), (key.as_str(), s.card_of(id)["pk"].as_str().expect("pk").to_string()));
    assert_eq!(s.sealed(), 0, "erased before the answer");
    assert!(!s.view().keys[0].to_reveal);
    assert_eq!(s.reveal(&key), Err(NO_SECRET.into()));
    assert!(s.accepts(&secret));
    assert_eq!(s.reopened(true).reveal(&key), Err(NO_SECRET.into()));
}

/// A restart between proposing and showing keeps it, with or without the
/// snapshot a clean close writes.
#[test]
fn a_restart_before_the_reveal_keeps_it() {
    for clean in [true, false] {
        let mut s = Seat::new();
        let (id, key) = s.create();
        let mut s = s.reopened(clean);
        assert_eq!(s.reveal(&key), Err(OPEN.into()), "clean={clean}");
        s.passes(id);
        let mut s = s.reopened(clean);
        assert!(s.reveal(&key).is_ok(), "clean={clean}");
    }
}

/// A crash right after the reveal does not bring it back.
#[test]
fn a_crash_after_the_reveal_shows_nothing_more() {
    let mut s = Seat::new();
    let (key, secret) = s.key();
    let mut s = s.reopened(false);
    assert_eq!(s.reveal(&key), Err(NO_SECRET.into()));
    assert!(s.accepts(&secret), "the key itself works");
}

/// Two operators ask at once: one gets it.
#[test]
fn two_reveals_at_once_show_it_to_one() {
    let mut s = Seat::new();
    let (id, key) = s.create();
    s.passes(id);
    let Seat { mut st, rt, .. } = s;
    let shown = rt.block_on(async {
        let (tx, mut rx) = tokio::sync::mpsc::channel::<crate::Envelope>(4);
        tokio::spawn(async move {
            while let Some(env) = rx.recv().await {
                let _ = env.reply.send(st.handle(env.cmd));
            }
        });
        let ask = |tx: tokio::sync::mpsc::Sender<crate::Envelope>, key: String| async move {
            let (reply, answer) = tokio::sync::oneshot::channel();
            tx.send(crate::Envelope::internal(Command::ConsulateKeyReveal { key }, reply)).await.expect("sent");
            answer.await.expect("answered").is_ok()
        };
        let (x, y) = tokio::join!(ask(tx.clone(), key.clone()), ask(tx, key));
        [x, y]
    });
    assert_eq!(shown.iter().filter(|s| **s).count(), 1);
}

/// What cannot be erased is not shown; what cannot be sealed gets no card.
#[test]
fn nothing_is_shown_or_put_up_without_the_disk() {
    let mut s = Seat::new();
    let (id, key) = s.create();
    s.passes(id);
    let file = s.dir.join("consulate/keys.state");
    let aside = s.dir.join("aside");
    std::fs::rename(&file, &aside).expect("aside");
    std::fs::create_dir_all(file.join("x")).expect("in the way");
    assert_eq!(s.reveal(&key), Err("consulate: keys file unavailable".into()));
    let cards = s.st.proposals.len();
    let refused = s.refusal(Command::ConsulateKeyCreate { desc: "two".into(), limits: KeyLimits::default() });
    assert_eq!((refused.as_str(), s.st.proposals.len()), ("consulate: keys file unavailable", cards));
    std::fs::remove_dir_all(&file).expect("away");
    std::fs::rename(&aside, &file).expect("back");
    assert!(s.reveal(&key).is_ok());
    assert_eq!(s.sealed(), 0);
}

// --- erased ------------------------------------------------------------------

/// Declined, withdrawn, superseded or void: the secret goes with the command
/// that ended the card.
#[test]
fn a_rejected_card_erases_it() {
    let mut s = Seat::new();
    let (id, key) = s.create();
    let hash = crate::State::decline_payload_hash(&s.card_of(id));
    s.hears("b", WorkspaceEvent::Declined { id: ProposalId(id), by: "b".into(), hash: hash.clone() });
    assert_eq!(s.sealed(), 1, "one voice decides nothing");
    s.hears("c", WorkspaceEvent::Declined { id: ProposalId(id), by: "c".into(), hash });
    assert_eq!(s.st.proposals[&id].state, ProposalState::Rejected);
    assert_eq!((s.sealed(), s.reveal(&key)), (0, Err(NO_SECRET.into())));

    let (id, _) = s.create();
    s.run(Command::Withdraw { proposal: ProposalId(id), note: None }).expect("withdrawn");
    assert_eq!(s.sealed(), 0, "withdrawn");
    assert!(!s.dir.join("consulate/keys.state").exists());

    // another renewal passed first
    let (key, secret) = s.key();
    let mine = s.renew(&key, 0);
    let mut theirs = s.card_of(mine);
    theirs["pk"] = json!("ab".repeat(32));
    assert_eq!(s.sealed(), 1);
    let block = s.b.commit(change(900, theirs), &["b", "c"]);
    s.receives(block);
    assert_eq!(s.sealed(), 0, "superseded");
    assert!(!s.accepts(&secret));

    // sealed just after an `off`
    let (late, _) = s.create();
    let block = s.b.commit(change(5_000, json!({ "op": "mode", "rev": 1, "value": "off", "off_rev": 1 })), &["b", "c"]);
    s.receives(block);
    assert_eq!(s.sealed(), 1, "switched on again it can pass");
    s.passes(late);
    assert!(matches!(s.st.consulate_effect(late), Some(Effect::Void(VoidReason::Off))));
    assert_eq!(s.sealed(), 0, "void");
}

/// An erasure the disk refused is made up for, also after a restart.
#[test]
fn a_failed_erasure_is_tried_again() {
    for restart in [false, true] {
        let mut s = Seat::new();
        let (id, _) = s.create();
        let file = s.dir.join("consulate/keys.state");
        let aside = s.dir.join("aside");
        std::fs::rename(&file, &aside).expect("aside");
        std::fs::create_dir_all(file.join("x")).expect("in the way");
        s.run(Command::Withdraw { proposal: ProposalId(id), note: None }).expect("withdrawn");
        std::fs::remove_dir_all(&file).expect("away");
        std::fs::rename(&aside, &file).expect("back");
        assert_eq!((s.on_disk().len(), s.st.consulate_keys.file.sealed.len()), (1, 0));
        assert!(s.st.consulate_keys.retry_at.is_some_and(|at| at > 1));
        if restart {
            s = s.reopened(true);
        } else {
            s.st.consulate_keys.retry_at = Some(1);
        }
        s.run(Command::Status).expect("any command");
        assert_eq!(s.sealed(), 0, "restart={restart}");
    }
}

/// Another seat's card with the same public key keeps no secret alive.
#[test]
fn a_copied_card_does_not_keep_the_secret() {
    let mut s = Seat::new();
    s.create();
    let (id, _) = s.create();
    // a copy below its own card and one above it
    for (by, copy) in [("b", id - 2), ("c", id - 1), ("b", id + 1)] {
        assert_eq!(s.st.minting_seat(copy).as_deref(), Some(by));
        let payload = s.card_of(id);
        s.hears(by, WorkspaceEvent::Proposed { id: ProposalId(copy), surface: Surface::Consulate, payload });
        assert_eq!(s.st.proposals[&copy].by, by);
    }
    s.run(Command::Withdraw { proposal: ProposalId(id), note: None }).expect("withdrawn");
    assert_eq!(s.sealed(), 1, "the other key's");
}

/// A card lost in a crash can come back from a peer for a day.
#[test]
fn a_secret_without_its_card_waits_a_day() {
    let mut s = Seat::new();
    let (id, _) = s.create();
    s.st.proposals.remove(&id);
    s.run(Command::Status).expect("any command");
    assert_eq!(s.sealed(), 1);
    s.st.consulate_keys.file.sealed[0].at -= DAY;
    s.run(Command::Status).expect("any command");
    assert_eq!(s.sealed(), 0);
}

// --- the overlap ---------------------------------------------------------------

/// The old secret works for the overlap from the local apply time; an edit
/// or a restart does not stretch it.
#[test]
fn the_old_secret_works_for_the_overlap() {
    let mut s = Seat::new();
    let (key, old) = s.key();
    let id = s.renew(&key, 3_600);
    assert_eq!(s.check(&old, molt_storage::now_secs()), Some(KeyMatch::Current), "until it applies");
    let before = molt_storage::now_secs();
    s.passes(id);
    let new = s.reveal(&key).expect("shown");
    let until = s.view().keys[0].overlap_until.expect("running");
    assert!((before + 3_600..=molt_storage::now_secs() + 3_600).contains(&until));

    let edit = s.propose(Command::ConsulateKeyEdit { key: key.clone(), desc: Some("two".into()), limits: None });
    s.passes(edit);
    let mut s = s.reopened(false);
    assert_eq!(s.view().keys[0].overlap_until, Some(until));
    assert_eq!([until - 1, until].map(|t| s.check(&old, t)), [Some(KeyMatch::Previous), None]);
    for back in [1, 3_601] {
        assert_eq!(s.check(&old, until - back), None, "a clock set back does not reopen it");
    }
    s.run(Command::Status).expect("any command");
    let mut s = s.reopened(false);
    assert_eq!(s.check(&old, until - 1), None, "nor after a restart");
    assert_eq!(s.check(&new, until), Some(KeyMatch::Current));

    // the one before the last is out at once
    let again = s.renew(&key, 3_600);
    s.passes(again);
    let now = molt_storage::now_secs();
    assert_eq!([&old, &new].map(|k| s.check(k, now)), [None, Some(KeyMatch::Previous)]);
}

/// A seat that did not see the renewal apply treats the overlap as over,
/// and a later edit does not start it.
#[test]
fn a_seat_without_the_apply_time_has_no_overlap() {
    let mut s = Seat::new();
    let (key, old) = s.key();
    let id = s.renew(&key, 3_600);
    s.passes(id);
    s.reveal(&key).expect("shown");
    let mut s = on(s.b.clone());
    assert!(!s.accepts(&old));
    let edit = s.propose(Command::ConsulateKeyEdit { key, desc: Some("two".into()), limits: None });
    s.passes(edit);
    assert!(!s.accepts(&old));
}

// --- the revoke ------------------------------------------------------------------

/// The seat that approved stops at the approval, one that did not at the
/// block; a restart keeps it, a rejected card lifts it.
#[test]
fn an_approver_of_a_revoke_stops_at_once() {
    let mut s = Seat::new();
    let (key, secret) = s.key();
    let revoke = json!({ "op": "key_revoke", "key": key });
    let card = |id: u64| WorkspaceEvent::Proposed { id: ProposalId(id), surface: Surface::Consulate, payload: revoke.clone() };
    s.hears("b", card(50));
    assert!(s.accepts(&secret), "another seat's card alone stops nothing");
    s.run(Command::Approve { proposal: ProposalId(50), note: None }).expect("approved");
    assert_eq!(s.st.proposals[&50].state, ProposalState::Proposed);
    assert!(!s.accepts(&secret) && s.view().keys[0].stopped);

    for clean in [true, false] {
        s = s.reopened(clean);
        assert!(!s.accepts(&secret), "clean={clean}");
    }
    let hash = crate::State::decline_payload_hash(&revoke);
    for by in ["b", "c"] {
        s.hears(by, WorkspaceEvent::Declined { id: ProposalId(50), by: by.into(), hash: hash.clone() });
    }
    assert_eq!(s.st.proposals[&50].state, ProposalState::Rejected);
    assert!(s.accepts(&secret), "the DAO kept the key");

    // the proposer approves with its own card
    let own = s.propose(Command::ConsulateKeyRevoke { key: key.clone() });
    assert!(!s.accepts(&secret));
    s.run(Command::Decline { proposal: ProposalId(own), note: None }).expect("declined");
    assert!(s.accepts(&secret), "the vote was taken back");
    let block = s.b.commit(change(own, revoke), &["b", "c"]);
    s.receives(block);
    assert!(!s.accepts(&secret), "no finality");
    let v = s.view();
    assert_eq!((v.keys.len(), v.revoked), (0, vec![key.clone()]));
    for cmd in [
        Command::ConsulateKeyRenew { key: key.clone(), overlap_secs: None },
        Command::ConsulateKeyRevoke { key: key.clone() },
        Command::ConsulateKeyEdit { key, desc: Some("x".into()), limits: None },
    ] {
        assert_eq!(s.refusal(cmd), "consulate: key revoked");
    }
}

/// Revoking an unshown key erases its secret.
#[test]
fn a_revoke_erases_an_unshown_secret() {
    let mut s = Seat::new();
    let (id, key) = s.create();
    s.passes(id);
    let own = s.propose(Command::ConsulateKeyRevoke { key: key.clone() });
    s.passes(own);
    assert_eq!((s.sealed(), s.reveal(&key)), (0, Err(NO_SECRET.into())));
}

// --- forks -----------------------------------------------------------------------

/// A block of another change that wins `block`'s height.
fn rival(b: &Builder, block: &ChainBlock) -> ChainBlock {
    let id = |x: &ChainBlock| {
        let mut b = b.clone();
        b.push(x.clone());
        b.head_hash
    };
    let note = |i: u64| ChainChange::Applied { proposal_id: i, surface: Surface::Memory, payload: json!({ "op": "add_note", "id": i }) };
    (800..1_200).map(|i| b.seal(block.height, note(i), &["b", "c"])).find(|r| id(r) < id(block)).expect("a lower rival")
}

/// The key's own block is displaced, before or after it was shown: it stops,
/// the secret is neither lost nor shown twice, and both return with the card.
#[test]
fn a_displaced_key_returns_with_its_card() {
    for shown_first in [false, true] {
        let mut s = Seat::new();
        let (id, key) = s.create();
        let block = s.b.seal(2, change(id, s.card_of(id)), &["a", "b"]);
        let wins = rival(&s.b, &block);
        s.receives(block);
        let early = shown_first.then(|| s.reveal(&key).expect("shown"));
        s.receives(wins.clone());
        s.b.push(wins);
        assert_eq!(s.st.proposals[&id].state, ProposalState::Proposed, "displaced");
        assert!(s.view().keys.is_empty());
        if let Some(k) = &early {
            assert!(!s.accepts(k));
        }
        assert_eq!(s.reveal(&key), Err(if shown_first { NO_SECRET } else { OPEN }.into()));
        s.passes(id);
        let secret = early.unwrap_or_else(|| s.reveal(&key).expect("shown"));
        assert!(s.accepts(&secret));
        assert_eq!(s.reveal(&key), Err(NO_SECRET.into()));
    }
}

/// The vote that enabled the Consulate is displaced under an open card.
#[test]
fn a_displaced_enabling_vote_keeps_the_secret() {
    let off = Builder::new_with_features(&SEATS, 2, &[BLOCK_V2_FEATURE], false);
    let vote = enabled().blocks[1].clone();
    let mut s = on(off);
    s.receives(vote.clone());
    let (id, key) = s.create();
    let wins = rival(&s.b, &vote);
    s.receives(wins.clone());
    s.b.push(wins);
    assert!(!s.st.consulate_enabled(), "displaced");
    assert_eq!(s.sealed(), 1);
    assert_eq!(s.reveal(&key), Err("consulate: not enabled".into()));
    assert_eq!(s.refusal(Command::ConsulateKeys), "consulate: not enabled");
    let again = s.b.commit(vote.change, &["b", "c"]);
    s.receives(again);
    s.passes(id);
    assert!(s.reveal(&key).is_ok());
}

/// A renewal applied again after a fork does not start its overlap again.
#[test]
fn a_fork_does_not_restart_the_overlap() {
    let mut s = Seat::new();
    let (key, old) = s.key();
    let id = s.renew(&key, 3_600);
    let block = s.b.seal(3, change(id, s.card_of(id)), &["a", "b"]);
    let wins = rival(&s.b, &block);
    s.receives(block);
    let started = s.st.consulate_keys.file.renewed.values_mut().next().expect("marked");
    *started -= 3_000;
    let started = *started;
    s.receives(wins.clone());
    s.b.push(wins);
    assert_eq!(s.check(&old, molt_storage::now_secs()), Some(KeyMatch::Current), "the renewal is undone");
    s.passes(id);
    assert_eq!(s.check(&old, started + 3_599), Some(KeyMatch::Previous));
    assert_eq!(s.check(&old, started + 3_600), None);
}

#[derive(Clone, Default)]
struct Log(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);

impl std::io::Write for Log {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().expect("lock").extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

// --- what leaves -------------------------------------------------------------------

/// Neither log line, error, `Debug`, snapshot, dump, read nor file on disk
/// carries a secret at any step.
#[test]
fn the_secret_leaves_only_in_its_answer() {
    let buf = Log::default();
    let sink = buf.clone();
    let sub =
        tracing_subscriber::fmt().with_max_level(tracing::Level::TRACE).with_writer(move || sink.clone()).with_ansi(false).finish();
    let (secrets, mut seen) = crate::tests::with_log(sub, || {
        let mut s = Seat::new();
        let mut seen = String::new();
        let mut secrets = Vec::new();
        let look = |s: &mut Seat, seen: &mut String| {
            seen.push_str(&serde_json::to_string(&s.st.snapshot_now()).expect("json"));
            seen.push_str(&serde_json::to_string(&s.st.every_proposal().expect("cards")).expect("json"));
            // all a support dump holds, and the keys
            for cmd in [
                Command::Status,
                Command::ReadChain,
                Command::ReadMembers,
                Command::BranchStatus,
                Command::ReadSession,
                Command::ConsulateKeys,
            ] {
                let reply = s.run(cmd).expect("read");
                seen.push_str(&serde_json::to_string(&reply).expect("json"));
                seen.push_str(&format!("{reply:?}"));
            }
        };
        let (id, key) = s.create();
        secrets.push(s.st.consulate_keys.file.sealed[0].secret.0.clone());
        look(&mut s, &mut seen);
        s.passes(id);
        look(&mut s, &mut seen);
        let mut s = s.reopened(true);
        look(&mut s, &mut seen);
        let reply = s.run(Command::ConsulateKeyReveal { key: key.clone() }).expect("shown");
        seen.push_str(&format!("{reply:?}"));
        let renewal = s.renew(&key, 60);
        secrets.push(s.st.consulate_keys.file.sealed[0].secret.0.clone());
        // the whole key where the id belongs
        for whole in &secrets.clone() {
            for cmd in [
                Command::ConsulateKeyReveal { key: whole.clone() },
                Command::ConsulateKeyRevoke { key: whole.clone() },
                Command::ConsulateKeyRenew { key: whole.clone(), overlap_secs: None },
                Command::ConsulateKeyCreate { desc: format!("for {whole}"), limits: KeyLimits::default() },
                Command::ConsulateKeyEdit { key: key.clone(), desc: Some(whole.clone()), limits: None },
            ] {
                seen.push_str(&s.refusal(cmd));
            }
        }
        s.run(Command::Withdraw { proposal: ProposalId(renewal), note: None }).expect("withdrawn");
        look(&mut s, &mut seen);
        let mut dirs = vec![s.tmp.path().to_path_buf()];
        while let Some(d) = dirs.pop() {
            for e in std::fs::read_dir(d).expect("dir").map(|e| e.expect("entry").path()) {
                if e.is_dir() {
                    dirs.push(e);
                } else {
                    seen.push_str(&String::from_utf8_lossy(&std::fs::read(e).expect("file")));
                }
            }
        }
        tracing::trace!("the capture works");
        (secrets, seen)
    });
    let log = String::from_utf8_lossy(&buf.0.lock().expect("lock")).into_owned();
    assert!(log.contains("the capture works"));
    seen.push_str(&log);
    assert_eq!(secrets.len(), 2);
    for s in secrets {
        let raw = &s[21..];
        assert!(!seen.contains(raw), "a secret left");
    }
}

/// A damaged file costs the unshown secrets, never the seat.
#[test]
fn a_damaged_keys_file_is_given_up() {
    let mut s = Seat::new();
    let (id, key) = s.create();
    s.passes(id);
    let file = s.dir.join("consulate/keys.state");
    let mut bytes = std::fs::read(&file).expect("file");
    *bytes.last_mut().expect("bytes") ^= 1;
    std::fs::write(&file, bytes).expect("damaged");
    let mut s = s.reopened(true);
    assert_eq!(s.reveal(&key), Err(NO_SECRET.into()));
    let id = s.renew(&key, 0);
    s.passes(id);
    assert!(s.reveal(&key).is_ok());
}

/// One that did not read is not written over.
#[test]
fn an_unread_keys_file_is_kept() {
    let mut s = Seat::new();
    let (id, key) = s.create();
    s.passes(id);
    s.st.consulate_keys_load(Err(StorageError::Io(std::io::Error::other("busy"))));
    assert!(s.reveal(&key).is_ok(), "read again when needed");
}

// --- the votes ----------------------------------------------------------------------

/// Settings and the switch are ordinary cards that change nothing until
/// they pass.
#[test]
fn settings_and_the_switch_are_votes() {
    let mut s = Seat::new();
    let limits = Limits { open: 7, ..Limits::default() };
    let id = s.propose(Command::ConsulateSettings { limits: Some(limits), retention_secs: None });
    assert_eq!(s.view().settings, Settings::default(), "a card is no setting");
    s.passes(id);
    assert_eq!(s.view().settings, Settings { rev: 1, limits, ..Settings::default() });
    let id = s.propose(Command::ConsulateSettings { limits: None, retention_secs: Some(7_200) });
    s.passes(id);
    assert_eq!(s.view().settings, Settings { rev: 2, limits, retention_secs: 7_200 });
    let same = Command::ConsulateSettings { limits: Some(limits), retention_secs: None };
    assert_eq!(s.refusal(same), "consulate: nothing to change");
    let short = Command::ConsulateSettings { limits: None, retention_secs: Some(1) };
    assert_eq!(s.refusal(short), "consulate: retention_secs: 3600 to 7776000");

    assert_eq!(s.refusal(Command::ConsulateMode { value: ModeValue::On }), "consulate: nothing to change");
    for (value, want) in [
        (ModeValue::Paused, Mode { rev: 1, value: ModeValue::Paused, off_rev: 0 }),
        (ModeValue::Off, Mode { rev: 2, value: ModeValue::Off, off_rev: 2 }),
        (ModeValue::On, Mode { rev: 3, value: ModeValue::On, off_rev: 2 }),
        (ModeValue::Off, Mode { rev: 4, value: ModeValue::Off, off_rev: 4 }),
    ] {
        let id = s.propose(Command::ConsulateMode { value });
        s.passes(id);
        assert_eq!(s.view().mode, want);
    }
    let refused = s.refusal(Command::ConsulateSettings { limits: None, retention_secs: Some(3_600) });
    assert_eq!(refused, "consulate: not enabled", "off leaves the switch and a revoke");
}

/// A limit counts the files; no secret is drawn for one that cannot be.
#[test]
fn a_limit_leaves_room_for_files() {
    const MAX: u32 = molt_core::consulate::BYTES_MAX;
    let over = "consulate: bytes: 1024 to 50000000";
    let mut s = Seat::new();
    let (key, _) = s.key();
    let own = KeyLimits { bytes: Some(MAX + 1), ..KeyLimits::default() };
    let all = Limits { bytes: MAX + 1, ..Limits::default() };
    for cmd in [
        Command::ConsulateKeyCreate { desc: String::new(), limits: own },
        Command::ConsulateKeyEdit { key: key.clone(), desc: None, limits: Some(own) },
        Command::ConsulateSettings { limits: Some(all), retention_secs: None },
    ] {
        assert_eq!(s.refusal(cmd), over);
    }
    assert_eq!(s.sealed(), 0, "no secret for a refused card");
    assert_eq!(s.view().settings.limits.bytes, molt_core::ext_store::CONTENT_MAX, "the default");
    let (own, all) = (KeyLimits { bytes: Some(MAX), ..own }, Limits { bytes: MAX, ..all });
    let mut record = s.st.consulate_key(&key).expect("held");
    (record.rev, record.limits) = (2, own);
    let settings = Settings { rev: 1, limits: all, ..Settings::default() };
    for (id, op) in [(900, ConsulateOp::KeySet(record)), (901, ConsulateOp::Settings(settings))] {
        let block = s.b.commit(change(id, payload(&op).expect("json")), &["a", "b"]);
        s.receives(block);
    }
    let v = s.view();
    assert_eq!((v.settings.rev, v.settings.limits.bytes), (1, MAX));
    assert_eq!((v.keys[0].rev, v.keys[0].limits.bytes, v.keys[0].effective.bytes), (2, Some(MAX), MAX));
}

/// While off a revoke passes, a new key does not, and none is drawn for it.
#[test]
fn while_off_a_key_can_only_be_revoked() {
    let mut s = Seat::new();
    let (key, secret) = s.key();
    let id = s.propose(Command::ConsulateMode { value: ModeValue::Off });
    s.passes(id);
    for cmd in [
        Command::ConsulateKeyCreate { desc: String::new(), limits: KeyLimits::default() },
        Command::ConsulateKeyRenew { key: key.clone(), overlap_secs: None },
        Command::ConsulateKeyEdit { key: key.clone(), desc: Some("x".into()), limits: None },
    ] {
        assert_eq!(s.refusal(cmd), "consulate: not enabled");
    }
    assert_eq!(s.sealed(), 0);
    let id = s.propose(Command::ConsulateKeyRevoke { key });
    assert!(!s.accepts(&secret));
    s.passes(id);
}

/// An edit keeps the secret and the fields it does not name.
#[test]
fn an_edit_changes_what_it_names() {
    let mut s = Seat::new();
    let (key, secret) = s.key();
    let own = KeyLimits { open: Some(2), ..KeyLimits::default() };
    let id = s.propose(Command::ConsulateKeyEdit { key: key.clone(), desc: None, limits: Some(own) });
    s.passes(id);
    let v = s.view().keys.remove(0);
    assert_eq!((v.desc.as_str(), v.rev, v.gen, v.limits, v.effective.open), ("one", 2, 1, own, 2));
    assert!(s.accepts(&secret));
    let same = Command::ConsulateKeyEdit { key: key.clone(), desc: Some(" one ".into()), limits: None };
    assert_eq!(s.refusal(same), "consulate: nothing to change");
    let unknown = Command::ConsulateKeyEdit { key: "0".repeat(16), desc: Some("x".into()), limits: None };
    assert_eq!(s.refusal(unknown), "consulate: unknown key");
    // drafted before a renewal, sealed after it
    let late = s.propose(Command::ConsulateKeyEdit { key: key.clone(), desc: Some("late".into()), limits: None });
    let renewal = s.renew(&key, 0);
    s.passes(renewal);
    s.passes(late);
    let v = s.view().keys.remove(0);
    assert_eq!((v.desc.as_str(), v.gen), ("one", 2), "the renewal stands");
}

/// A seat put out of the group opens no card; what it holds it can read.
#[test]
fn an_evicted_seat_puts_up_nothing() {
    let mut s = Seat::new();
    let (id, key) = s.create();
    s.passes(id);
    s.st.delivery.evicted = true;
    for cmd in [
        Command::ConsulateKeyCreate { desc: String::new(), limits: KeyLimits::default() },
        Command::ConsulateKeyRenew { key: key.clone(), overlap_secs: None },
        Command::ConsulateKeyRevoke { key: key.clone() },
        Command::ConsulateKeyEdit { key: key.clone(), desc: Some("x".into()), limits: None },
        Command::ConsulateSettings { limits: None, retention_secs: Some(3_600) },
        Command::ConsulateMode { value: ModeValue::Off },
    ] {
        assert!(matches!(s.run(cmd), Err(MoltError::SeatEvicted)));
    }
    assert!(s.reveal(&key).is_ok());
}

#[test]
fn refused_renewal_keeps_its_apply_time_through_close() {
    let mut s = Seat::new();
    let (key, _) = s.key();
    let id = s.renew(&key, 3600);
    let path = s.dir.join("consulate/keys.state");
    std::fs::rename(&path, s.dir.join("aside")).expect("aside");
    std::fs::create_dir(&path).expect("block");
    let before = molt_storage::now_secs();
    s.passes(id);
    std::fs::remove_dir(&path).expect("recover");
    std::fs::rename(s.dir.join("aside"), &path).expect("back");
    let after = molt_storage::now_secs();
    let _guard = s.rt.enter();
    s.st.close_active_storage();
    let ws = molt_storage::open_workspace(&s.dir).expect("open").0;
    let bytes = ws.read_ext_keys(Book::Consulate).expect("read").expect("present");
    let file: KeysFile = serde_json::from_slice(&bytes).expect("json");
    let at = file.renewed.values().next().expect("renewal");
    assert!((before..=after).contains(at));
}
