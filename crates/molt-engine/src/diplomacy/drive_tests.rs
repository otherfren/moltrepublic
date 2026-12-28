// SPDX-License-Identifier: GPL-3.0-or-later

//! Real engines make a DAO key over a relay.

use molt_core::diplomacy::{DiplomacyRefusal, KeyTrouble};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use molt_core::diplomacy::{key_of, DIPLOMACY_CAP, DIPLOMACY_FEATURE};
use molt_core::{Command, ProposalState, Surface};
use molt_daokey::{aggregate, commit, verify, Package};
use molt_net::dip_frames::DipFrame;
use molt_net::ext_frames::ExtFrame;
use rand_chacha::rand_core::SeedableRng;
use serde_json::{json, Value};

use super::keyrun::stage_of;
use crate::chain::membership_tests::heard;
use crate::chain::test_support::Builder;
use crate::ext_store::relay_tests::{common, on, trust, trusted};
use crate::ext_store::Fate;
use crate::wallet_run::tests::finalize;
use crate::{State, WalletHandle};

const SEATS: [&str; 3] = ["dip-ada", "dip-ben", "dip-cyd"];

fn find_store(root: &Path) -> Option<PathBuf> {
    let mut dirs = vec![root.to_path_buf()];
    while let Some(dir) = dirs.pop() {
        for e in std::fs::read_dir(dir).expect("dir").flatten().filter(|e| e.path().is_dir()) {
            if e.file_name().to_string_lossy().starts_with(".dao-key-") {
                return Some(e.path());
            }
            dirs.push(e.path());
        }
    }
    None
}

pub(super) fn store_dir(root: &Path) -> PathBuf {
    find_store(root).expect("a share store")
}

/// Three seats with their own disks, and frames carried by hand.
pub(super) struct Desk {
    pub(super) b: Builder,
    pub(super) seats: Vec<(State, tempfile::TempDir)>,
    pub(super) now: u64,
    names: Vec<&'static str>,
    m: u8,
    /// Seats that have not heard where the others stand.
    pub(super) unsure: Vec<usize>,
    /// Seats that are off.
    pub(super) away: Vec<usize>,
    /// Seats that hear what the others hold and get none of it.
    pub(super) lossy: Vec<usize>,
    /// Seats whose store frames no relay takes.
    pub(super) mute: Vec<usize>,
}

pub(super) const ABC: [&str; 3] = ["a", "b", "c"];

impl Drop for Desk {
    fn drop(&mut self) {
        // A queued save can race TempDir's recursive removal.
        for (st, _) in &mut self.seats {
            if let Some(active) = st.active.take() {
                active.handle.close(None);
            }
        }
    }
}

impl Desk {
    /// How often each seat has read its key store.
    pub(super) fn opened(&self) -> Vec<u32> {
        self.seats.iter().map(|(st, _)| st.dao.opened).collect()
    }

    pub(super) fn new(features: &[&str]) -> Self {
        Self::of(&ABC, 2, features)
    }

    pub(super) fn of(names: &[&'static str], m: u8, features: &[&str]) -> Self {
        let mut b = Builder::new_with_features(names, m, &["block-v2"], false);
        if !features.is_empty() {
            b.commit_org(1, "set_features", &features.join(" "), &names[..usize::from(m)]);
        }
        let seats = names
            .iter()
            .map(|s| {
                let (mut st, tmp, _) = crate::tests::stored_chain_signer(&b, s, names);
                st.replica.as_mut().expect("a genesis").rule_m = m;
                still(&mut st);
                (st, tmp)
            })
            .collect();
        let mut d = Self { b, seats, now: 1_800_000_000, names: names.to_vec(), m, unsure: Vec::new(), away: Vec::new(), lossy: Vec::new(), mute: Vec::new() };
        d.pass(1);
        d
    }

    pub(super) fn signers(&self) -> Vec<&'static str> {
        self.names[..usize::from(self.m)].to_vec()
    }

    pub(super) fn all(&mut self, f: impl Fn(&mut State)) {
        self.seats.iter_mut().for_each(|(st, _)| f(st));
    }

    pub(super) fn commit(&mut self, id: u64, payload: Value) {
        let change = molt_core::ChainChange::Applied { proposal_id: id, surface: Surface::Diplomacy, payload };
        let block = self.b.commit(change, &self.signers());
        self.all(|st| {
            st.receive_block(block.clone());
        });
    }

    pub(super) fn org(&mut self, id: u64, op: &str, value: &str) {
        let block = self.b.commit_org_block(id, op, value, &self.signers());
        self.all(|st| {
            st.receive_block(block.clone());
        });
    }

    /// Every seat beats once per `secs`, and all frames arrive.
    pub(super) fn pass(&mut self, secs: u64) {
        self.now += secs;
        for _ in 0..12 {
            self.beat();
        }
    }

    pub(super) fn beat(&mut self) {
        let (now, names) = (self.now, self.names.clone());
        let (unsure, away, lossy, mute) = (self.unsure.clone(), self.away.clone(), self.lossy.clone(), self.mute.clone());
        let on = |i: &usize| !away.contains(i);
        for (i, (st, _)) in self.seats.iter_mut().enumerate().filter(|(i, _)| on(i)) {
            let me = st.member();
            for (_, other) in names.iter().enumerate().filter(|(k, s)| **s != me && on(k)) {
                heard(st, other, now, now);
                if !unsure.contains(&i) {
                    st.chain.head_reports += 1;
                    st.chain.peer_head_n.insert((*other).to_string(), st.chain.head_reports);
                }
            }
            // the note a deletion waits for
            st.check_settle(true);
            st.finish_book_writes();
            st.dip.ext.fate = mute.contains(&i).then_some(|_| Fate::Refused);
            st.dip_tick(now);
            st.dao_tick();
            st.ext_send(now);
        }
        for (from, name) in names.iter().enumerate().filter(|(i, _)| on(i)) {
            let frames = self.seats[from].0.dao.sent.replace(Vec::new()).unwrap_or_default();
            for frame in frames {
                for to in (0..self.seats.len()).filter(|to| *to != from && on(to)) {
                    self.seats[to].0.cmd_net_dip_frame(name, &frame, now).expect("ack");
                }
            }
            let frames = self.seats[from].0.dip.ext.sent.replace(Vec::new()).unwrap_or_default();
            for frame in frames {
                for to in (0..self.seats.len()).filter(|to| *to != from && on(to)) {
                    if lossy.contains(&to) && !matches!(ExtFrame::from_frame(&frame), Ok(ExtFrame::Summary { .. })) {
                        continue;
                    }
                    self.seats[to].0.cmd_net_ext_frame(name, &frame).expect("ack");
                }
            }
        }
    }

    pub(super) fn reopen(&mut self) {
        (0..self.seats.len()).for_each(|i| self.reopen_seat(i));
    }

    pub(super) fn reopen_seat(&mut self, i: usize) {
        let st = &mut self.seats[i].0;
        (st.dao, st.dip) = Default::default();
        still(st);
    }

    /// Seat `i` restored on another device: the chain, and an empty store of
    /// each kind.
    pub(super) fn new_device(&mut self, i: usize) {
        let relays = self.seats[i].0.chain.member_relays.clone();
        let (mut st, tmp, _) = crate::tests::stored_chain_signer(&self.b, self.names[i], &self.names);
        st.replica.as_mut().expect("a genesis").rule_m = self.m;
        st.chain.member_relays = relays;
        still(&mut st);
        finalize(&mut st);
        self.seats[i] = (st, tmp);
    }

    pub(super) fn held(&self) -> Vec<usize> {
        self.seats.iter().map(|(st, _)| st.dao_shares().len()).collect()
    }

    pub(super) fn slots(&self) -> Vec<Vec<(u32, bool)>> {
        let of = |st: &State| st.active.as_ref().expect("open").handle.load_dao_keys_blocking().expect("store").slots;
        self.seats.iter().map(|(st, _)| of(st).iter().map(|s| (s.generation, s.is_final)).collect()).collect()
    }

    pub(super) fn waiting(&self) -> Vec<String> {
        let e = self.seats[0].0.effects_waiting();
        e.into_iter().filter(|e| e.effect == molt_core::GatedEffect::DaoKey).map(|e| e.id).collect()
    }

    /// The record the first seat put up.
    pub(super) fn record(&self) -> (u64, Value) {
        let (id, p) = self.seats[0].0.proposals.iter().find(|(_, p)| p.payload["op"] == "key_set").expect("put up");
        (*id, p.payload.clone())
    }
}

/// Frames and mail stay in the seat until a test takes them.
pub(super) fn still(st: &mut State) {
    // `check_tests` is about it
    st.session.settings.consulate_check = false;
    st.dao.sent = Some(Vec::new());
    st.dip.ext.sent = Some(Vec::new());
    st.dip.post.out = Some(Vec::new());
}

pub(super) fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread().enable_all().build().expect("runtime")
}

/// Only final blocks move a key: the vote opens the run, the record leaves the
/// share alone, and giving the key up erases it.
#[test]
fn a_key_follows_final_blocks_only() {
    let rt = runtime();
    let _guard = rt.enter();
    let mut d = Desk::new(&[DIPLOMACY_FEATURE]);
    d.all(|st| {
        let a = st.active.as_ref().expect("open");
        let id = a.id.clone();
        st.session.workspaces = vec![molt_core::WorkspaceInfo { id, ..molt_core::WorkspaceInfo::demo_set().remove(0) }];
    });
    // what the Open list says of a workspace, also once it is closed
    let listed = |d: &Desk| {
        let of = |st: &State| (st.session.workspaces[0].dao_key, st.active.as_ref().expect("open").prefs.dao_key);
        d.seats.iter().map(|(st, _)| of(st)).collect::<Vec<_>>()
    };
    d.commit(2, json!({ "op": "key_init", "gen": 1, "reason": "first" }));
    d.pass(400);
    assert!(d.seats.iter().all(|(st, _)| st.dao_shape() == (0, 0)), "not final, no run");
    d.all(finalize);
    d.pass(1);
    assert!(d.seats.iter().all(|(st, _)| st.dao_shape() == (1, 0)));
    d.pass(400);
    assert_eq!(listed(&d), [(false, false); 3], "no key yet");
    let (id, record) = d.record();
    d.commit(id, record);
    d.pass(1);
    assert_eq!(listed(&d), [(true, true); 3]);
    assert_eq!((d.held(), d.waiting()), (vec![0; 3], vec![id.to_string()]), "applied, not final");
    d.all(finalize);
    d.pass(1);
    assert_eq!((d.held(), d.waiting()), (vec![1; 3], vec![]));
    assert_eq!(d.slots(), vec![vec![(1, true)]; 3]);

    // final no more while a fork is open: the key this seat holds stays, over
    // a restart too
    d.all(|st| st.chain.peer_on_branch.clear());
    d.pass(1);
    assert_eq!(d.held(), [1; 3]);
    d.reopen();
    d.pass(1);
    d.pass(400);
    assert!(d.seats.iter().all(|(st, _)| !st.is_final(st.chain.blocks.last().expect("tip").height)));
    assert_eq!(d.held(), [1; 3]);
    assert!(d.seats.iter().all(|(st, _)| st.dao_shape() == (0, 0)), "and no second run for it");

    let next = d.b.blocks.last().expect("tip").height + 100;
    d.commit(next, json!({ "op": "key_init", "gen": 2, "reason": "compromise" }));
    d.pass(1);
    assert_eq!((d.held(), d.waiting()), (vec![1; 3], vec![next.to_string()]), "not yet");
    d.all(finalize);
    d.pass(1);
    assert_eq!(d.held(), [0; 3]);
    assert!(d.slots().iter().flatten().all(|(gen, fin)| (*gen, *fin) == (2, false)), "the old share is erased");
    assert!(d.waiting().is_empty());
}

/// A disk that failed once costs the seat a minute, not its share: a step, the
/// share of the final key, and the end of one that was given up.
#[test]
fn a_failed_write_is_made_up_for() {
    use std::os::unix::fs::PermissionsExt;
    let rt = runtime();
    let _guard = rt.enter();
    let mut d = Desk::new(&[DIPLOMACY_FEATURE]);
    let mode = |d: &Desk, mode| {
        let dir = store_dir(d.seats[2].1.path());
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(mode)).expect("mode");
    };
    d.pass(400);
    d.commit(2, json!({ "op": "key_init", "gen": 1, "reason": "first" }));
    d.all(finalize);
    while d.slots()[2].is_empty() {
        d.beat();
    }
    mode(&d, 0o500);
    d.pass(1);
    d.pass(400);
    assert!(d.seats[0].0.proposals.values().all(|p| p.payload["op"] != "key_set"), "one seat is missing");
    mode(&d, 0o700);
    d.pass(61);
    d.pass(400);
    d.pass(400);
    let (id, record) = d.record();

    mode(&d, 0o500);
    d.commit(id, record);
    d.all(finalize);
    d.pass(1);
    assert_eq!(d.held(), [1, 1, 0]);
    mode(&d, 0o700);
    d.pass(1);
    d.pass(61);
    assert_eq!(d.held(), [1; 3]);

    mode(&d, 0o500);
    let next = d.b.blocks.last().expect("tip").height + 100;
    d.commit(next, json!({ "op": "key_init", "gen": 2, "reason": "compromise" }));
    d.all(finalize);
    d.pass(1);
    assert!(d.slots()[2].contains(&(1, true)));
    mode(&d, 0o700);
    d.pass(61);
    assert!(d.slots().iter().flatten().all(|(gen, _)| *gen == 2), "erased after all");
}

/// The key after a stolen one takes that out of the group. Before the blocks
/// are final the share stays, and the seat still signs nothing with it.
#[test]
fn a_stolen_key_stays_unusable_behind_its_successor() {
    let rt = runtime();
    let _guard = rt.enter();
    let mut d = Desk::new(&[DIPLOMACY_FEATURE]);
    d.commit(2, json!({ "op": "key_init", "gen": 1, "reason": "first" }));
    d.all(finalize);
    d.pass(400);
    d.pass(400);
    let (id, record) = d.record();
    d.commit(id, record);
    d.all(finalize);
    d.pass(1);
    assert_eq!(d.held(), [1; 3]);

    let opened = d.opened();
    let vote = d.b.blocks.last().expect("tip").height + 100;
    d.commit(vote, json!({ "op": "key_init", "gen": 2, "reason": "compromise" }));
    let next = crate::chain::diplomacy_tests::record_at(&d.b, 2, vote, 2, [7; 32], &|m| m);
    d.commit(vote + 1, next);
    for restart in [false, true] {
        if restart {
            d.reopen();
        }
        d.pass(1);
        d.pass(90);
        d.pass(1);
        let once = if restart { vec![1; 3] } else { opened.clone() };
        assert_eq!(d.opened(), once, "the key is not displaced: no seat reads its store anew");
        assert_eq!(d.slots(), vec![vec![(1, true)]; 3], "neither block is final");
        assert_eq!((d.held(), d.waiting()), (vec![0; 3], vec![(vote + 1).to_string()]));
        assert!(d.seats.iter().all(|(st, _)| st.dao.key().is_none() && st.dip_mute()));
    }
    d.all(finalize);
    d.pass(1);
    assert_eq!(d.slots(), vec![vec![]; 3]);
    assert!(d.seats.iter().all(|(st, _)| st.dao.key().map(|(gen, _)| gen) == Some(2)));
}

/// A run of a vote that a restart no longer finds ends, seed and all.
#[test]
fn a_run_without_its_vote_ends_after_a_restart() {
    let rt = runtime();
    let _guard = rt.enter();
    let mut d = Desk::new(&[DIPLOMACY_FEATURE]);
    d.commit(2, json!({ "op": "key_init", "gen": 1, "reason": "first" }));
    d.all(finalize);
    d.beat();
    assert_eq!(d.slots()[0], [(1, false)]);
    d.all(|st| st.chain.diplomacy.group.retain(|(_, p)| p["op"] != "key_init"));
    d.reopen();
    d.pass(1);
    assert_eq!(d.slots(), vec![vec![]; 3]);
}

/// A clock that is set back, and a chain that is behind its peers'.
#[test]
fn a_run_waits_for_the_chain_and_not_for_the_clock() {
    let rt = runtime();
    let _guard = rt.enter();
    let mut d = Desk::new(&[DIPLOMACY_FEATURE]);
    d.pass(400);
    d.commit(2, json!({ "op": "key_init", "gen": 1, "reason": "first" }));
    d.all(finalize);
    let head = d.b.blocks.last().expect("tip").height;
    d.seats[2].0.chain.peer_heights.insert("a".into(), head + 3);
    d.pass(1);
    assert_eq!(d.seats.iter().map(|(st, _)| st.dao_shape().0).collect::<Vec<_>>(), [1, 1, 0]);
    d.seats[2].0.chain.peer_heights.insert("a".into(), head);
    // every clock is set back a day, and the running one goes on
    let running = d.now;
    d.now -= 86_400;
    d.all(|st| st.ext.mono = Some(running + 1));
    d.pass(1);
    // it hears of the run in seconds, not after that day
    d.all(|st| st.ext.mono = Some(running + 41));
    d.pass(40);
    assert_eq!(d.seats[2].0.dao_shape().0, 1);
    d.all(|st| st.ext.mono = Some(running + 441));
    d.pass(400);
    d.record();
}

/// Lost on one seat after the key was final: it says so and holds no share.
#[test]
fn a_damaged_store_is_a_loss_and_not_a_stop() {
    let rt = runtime();
    let _guard = rt.enter();
    let mut d = Desk::new(&[DIPLOMACY_FEATURE]);
    d.commit(2, json!({ "op": "key_init", "gen": 1, "reason": "first" }));
    d.all(finalize);
    d.pass(400);
    d.pass(400);
    let (id, record) = d.record();
    d.commit(id, record);
    d.all(finalize);
    d.pass(1);
    std::fs::write(store_dir(d.seats[2].1.path()).join("shares.state"), b"junk").expect("damage");
    d.reopen();
    d.pass(1);
    assert_eq!(d.held(), [1, 1, 0]);
    let keys = d.seats[2].0.active.as_ref().expect("open").handle.load_dao_keys_blocking().expect("store");
    assert_eq!((keys.loss, keys.lost, keys.silent), (None, true, 1));
}

/// The workspace came back without the store's mark: opening settles that, and
/// the final share goes on.
#[test]
fn an_unconfirmed_store_is_settled_when_it_is_opened() {
    let rt = runtime();
    let _guard = rt.enter();
    let mut d = Desk::new(&[DIPLOMACY_FEATURE]);
    d.commit(2, json!({ "op": "key_init", "gen": 1, "reason": "first" }));
    d.all(finalize);
    d.pass(400);
    d.pass(400);
    let (id, record) = d.record();
    d.commit(id, record);
    d.all(finalize);
    d.pass(1);
    let store = |d: &Desk| d.seats[2].0.active.as_ref().expect("open").handle.clone();
    let mark = store_dir(d.seats[2].1.path()).parent().expect("root").to_path_buf();
    let marks: Vec<_> = std::fs::read_dir(mark).expect("root").flatten().map(|e| e.path().join("dao_key_mark.state")).filter(|p| p.exists()).collect();
    assert_eq!(marks.len(), 1);
    std::fs::remove_file(&marks[0]).expect("restore");
    assert!(!store(&d).load_dao_keys_blocking().expect("store").confirmed);
    d.reopen();
    d.pass(1);
    assert_eq!(d.held(), [1, 1, 1]);
    let keys = store(&d).load_dao_keys_blocking().expect("store");
    assert_eq!((keys.loss, keys.lost, keys.confirmed, keys.silent), (None, true, true, 1));
}

/// The share on the disk came from another transcript than the final record.
#[test]
fn a_share_of_another_transcript_does_not_sign() {
    let rt = runtime();
    let _guard = rt.enter();
    let mut d = Desk::new(&[DIPLOMACY_FEATURE]);
    d.commit(2, json!({ "op": "key_init", "gen": 1, "reason": "first" }));
    d.all(finalize);
    d.pass(400);
    d.pass(400);
    let (id, record) = d.record();
    d.commit(id, record);
    d.all(finalize);
    d.pass(1);
    assert_eq!(d.held(), [1; 3]);
    let group = &mut d.seats[2].0.chain.diplomacy.group;
    group.iter_mut().rfind(|(_, p)| p["op"] == "key_set").expect("a key").1["transcript"] = json!("0".repeat(64));
    d.reopen();
    d.pass(1);
    assert_eq!(d.held(), [1, 1, 0]);
    let gens: Vec<_> = d.seats.iter().map(|(st, _)| st.dao.held_gen()).collect();
    assert_eq!(gens, [1, 1, 0]);
    assert_eq!(d.slots()[2], [(1, true)], "it stays on the disk");
}

/// The key needs every seat: members see who is missing.
#[test]
fn members_see_how_far_the_key_is() {
    let rt = runtime();
    let _guard = rt.enter();
    let mut d = Desk::new(&[DIPLOMACY_FEATURE]);
    let run = |d: &Desk, i: usize| match d.seats[i].0.cmd_diplomacy_contacts().expect("view") {
        molt_core::Reply::DiplomacyContacts(v) => v.key_run,
        other => panic!("{other:?}"),
    };
    assert_eq!(run(&d, 0), None, "no vote");
    // past the time in which the others tell what a store may have forgotten
    d.pass(400);
    d.commit(2, json!({ "op": "key_init", "gen": 1, "reason": "first" }));
    d.all(finalize);
    let away = (d.seats.pop().expect("c"), d.names.pop().expect("c"));
    d.pass(60);
    d.pass(60);
    let r = run(&d, 0).expect("an open vote");
    assert_eq!((r.gen, r.joined, r.attested), (1, vec!["a".to_string(), "b".to_string()], vec![]));
    assert_eq!((r.failed, r.stuck), (None, false));
    d.seats.push(away.0);
    d.names.push(away.1);
    for _ in 0..4 {
        d.pass(400);
    }
    for i in 0..3 {
        let r = run(&d, i).expect("not final yet");
        assert_eq!((r.joined, r.attested), (ABC.map(String::from).to_vec(), ABC.map(String::from).to_vec()), "seat {i}");
    }
    let (id, record) = d.record();
    d.commit(id, record);
    d.all(finalize);
    d.pass(1);
    assert_eq!(run(&d, 0), None);
}

fn restart(st: &mut State, confirm: bool) -> Result<(), DiplomacyRefusal> {
    match st.cmd_diplomacy_key_restart(confirm) {
        Ok(_) => Ok(()),
        Err(molt_core::MoltError::Diplomacy(r)) => Err(r),
        Err(e) => panic!("{e}"),
    }
}

/// Shares of votes that are over take all the room: only its member ends
/// them, and only those.
#[test]
fn a_seat_full_of_old_shares_starts_over() {
    let rt = runtime();
    let _guard = rt.enter();
    let mut d = Desk::new(&[DIPLOMACY_FEATURE]);
    d.commit(2, json!({ "op": "key_init", "gen": 1, "reason": "first" }));
    d.all(finalize);
    d.pass(400);
    d.pass(400);
    d.record();
    assert_eq!(restart(&mut d.seats[2].0, true), Err(DiplomacyRefusal::NoChange), "this vote can still make its key");
    let handle = d.seats[2].0.active.as_ref().expect("open").handle.clone();
    let slot = handle.load_dao_keys_blocking().expect("store").slots.remove(0);
    for i in 0..7 {
        let bytes = super::keyrun::of_vote(&slot.bytes, 900 + u64::from(i));
        handle.put_dao_step_blocking([i; 32], 1, None, molt_storage::DaoStage::Dealing, bytes).expect("room");
    }
    d.reopen();
    d.pass(1);
    let next = d.b.blocks.last().expect("tip").height + 100;
    d.commit(next, json!({ "op": "key_init", "gen": 1, "reason": "first" }));
    d.all(finalize);
    let cards = |d: &Desk| d.seats[0].0.proposals.values().filter(|p| p.payload["op"] == "key_set" && p.payload["init"] == json!(next)).count();
    for _ in 0..4 {
        d.pass(400);
    }
    let st = &mut d.seats[2].0;
    assert_eq!(st.dao_key_trouble(), Some(KeyTrouble::NoRoom));
    assert_eq!(restart(st, false), Err(DiplomacyRefusal::ConfirmRestart));
    assert_eq!((d.slots()[2].len(), cards(&d)), (8, 0), "never by itself");
    restart(&mut d.seats[2].0, true).expect("room");
    assert!(d.slots()[2].is_empty());
    for _ in 0..4 {
        d.pass(400);
    }
    assert!(cards(&d) > 0, "it takes part again");
    assert_eq!(d.seats[2].0.dao_key_trouble(), None);
}

/// The members chose a branch without the key: its share is of no use, and
/// its generation is free again once each member says so.
#[test]
fn a_displaced_key_makes_way_for_a_new_vote() {
    let rt = runtime();
    let _guard = rt.enter();
    let mut d = Desk::new(&[DIPLOMACY_FEATURE]);
    d.commit(2, json!({ "op": "key_init", "gen": 1, "reason": "first" }));
    d.all(finalize);
    d.pass(400);
    d.pass(400);
    let (id, record) = d.record();
    d.commit(id, record);
    d.all(finalize);
    d.pass(1);
    assert_eq!((d.held(), d.seats[0].0.dao_key_trouble()), (vec![1; 3], None));
    assert_eq!(restart(&mut d.seats[0].0, true), Err(DiplomacyRefusal::NoChange));
    // one has lost its share; its store still knows that the key was final
    std::fs::write(store_dir(d.seats[2].1.path()).join("shares.state"), b"junk").expect("damage");
    d.seats[2].0.dao = Default::default();
    still(&mut d.seats[2].0);
    d.pass(1);
    assert_eq!(d.held(), [1, 1, 0]);
    d.all(|st| st.chain.diplomacy.group.retain(|(_, p)| p["op"] == "key_init"));
    d.pass(1);
    d.pass(61);
    for _ in 0..200 {
        d.pass(3);
        assert!(d.seats.iter().all(|(st, _)| st.dao_is_open()), "the store is asked for what it refuses");
    }
    d.all(|st| st.chain.diplomacy.group.clear());
    for (st, _) in &mut d.seats {
        assert_eq!(st.dao_key_trouble(), Some(KeyTrouble::Displaced));
        restart(st, true).expect("given up");
    }
    assert_eq!(d.slots(), vec![vec![]; 3]);
    d.all(|st| st.proposals.clear());
    let next = d.b.blocks.last().expect("tip").height + 100;
    d.all(|st| st.chain.diplomacy.group.push((next, json!({ "op": "key_init", "gen": 1, "reason": "first" }))));
    d.all(|st| st.chain.blocks.iter_mut().for_each(|b| {
        if let molt_core::ChainChange::Applied { proposal_id, .. } = &mut b.change {
            *proposal_id = if *proposal_id == 2 { next } else { *proposal_id };
        }
    }));
    for _ in 0..4 {
        d.pass(400);
    }
    let made = d.seats[0].0.proposals.values().filter(|p| p.payload["op"] == "key_set").count();
    assert!(made > 0, "a new key under the same number");
}

/// The chosen branch has another key of the same generation.
#[test]
fn another_key_of_the_same_generation_takes_its_place() {
    let rt = runtime();
    let _guard = rt.enter();
    let mut d = Desk::new(&[DIPLOMACY_FEATURE]);
    d.commit(2, json!({ "op": "key_init", "gen": 1, "reason": "first" }));
    d.all(finalize);
    d.pass(400);
    d.pass(400);
    let (id, record) = d.record();
    d.commit(id, record);
    d.all(finalize);
    d.pass(1);
    assert_eq!(d.held(), [1; 3]);
    d.all(|st| {
        let set = &mut st.chain.diplomacy.group.iter_mut().rfind(|(_, p)| p["op"] == "key_set").expect("a key").1;
        set["run"] = json!("ab".repeat(32));
        set["dao"][0] = json!(format!("58{}", "66".repeat(31)));
    });
    d.pass(1);
    d.pass(61);
    let st = &d.seats[0].0;
    let chain = key_of(&st.chain.diplomacy.group).expect("a key");
    assert_eq!((st.dao.key(), st.dao.held_gen()), (Some((1, chain.key())), 0));
    assert_eq!(d.slots(), vec![vec![]; 3], "the displaced share is of no use");
}

/// What the peers tell while no relay is connected counts as not heard.
#[test]
fn a_gap_without_a_relay_starts_the_listening_anew() {
    let rt = runtime();
    let _guard = rt.enter();
    let mut d = Desk::new(&[DIPLOMACY_FEATURE]);
    let since = d.seats[0].0.dao_heard();
    assert!(since.is_some());
    for (deaf, beats) in [(true, 1), (false, 1), (true, 2), (false, 1)] {
        d.seats[0].0.dao.deaf = deaf;
        for _ in 0..beats {
            d.now += 1;
            d.beat();
        }
        let now = d.seats[0].0.dao_heard();
        assert_eq!((now == since, now.is_none()), (false, deaf), "at {}", d.now);
    }
}

/// Time counts while a relay is heard and its stored messages are read.
#[test]
fn a_deaf_or_reading_seat_does_not_listen() {
    let rt = runtime();
    let _guard = rt.enter();
    let mut d = Desk::new(&[DIPLOMACY_FEATURE]);
    let st = &mut d.seats[0].0;
    crate::net::delivery_tests::attach_group(st, "ws://127.0.0.1:9", false);
    st.dao.sent = None;
    let up = molt_net::group_runtime::GroupHealth { subscribed: true, ..Default::default() };
    for (health, hears) in [
        (up.clone(), true),
        (molt_net::group_runtime::GroupHealth { deaf: Some("gone".to_string()), ..up.clone() }, false),
        (molt_net::group_runtime::GroupHealth { catching_up: true, ..up.clone() }, false),
        (molt_net::group_runtime::GroupHealth { replaying: true, ..up.clone() }, false),
        (molt_net::group_runtime::GroupHealth::default(), false),
        (up.clone(), true),
    ] {
        st.group_net.as_mut().expect("group").health = tokio::sync::watch::channel(health.clone()).1;
        st.dao_tick();
        assert_eq!(st.dao_heard().is_some(), hears, "{health:?}");
    }
}

/// The first seat runs, the third stays away, and the second starts with no
/// part: nobody tells it all there is.
fn a_seat_that_listens() -> Desk {
    let mut d = Desk::new(&[DIPLOMACY_FEATURE]);
    d.pass(400);
    d.away = vec![1, 2];
    d.commit(2, json!({ "op": "key_init", "gen": 1, "reason": "first" }));
    d.all(finalize);
    d.pass(1);
    assert_eq!(d.seats.iter().map(|(st, _)| st.dao_shape().0).collect::<Vec<_>>(), [1, 0, 0]);
    d.away = vec![2];
    d.reopen_seat(1);
    d
}

/// Four minutes on a relay, one without, and again: the seat joins the run of
/// the others all the same.
#[test]
fn short_cuts_do_not_hold_a_run_up_for_good() {
    let rt = runtime();
    let _guard = rt.enter();
    for (cuts, minutes) in [(false, 4..7), (true, 5..8)] {
        let mut d = a_seat_that_listens();
        let joined = (0..60).find(|i| {
            d.seats[1].0.dao.deaf = cuts && i % 5 == 4;
            for _ in 0..6 {
                d.pass(10);
            }
            d.seats[1].0.dao_shape().0 == 1
        });
        assert!(joined.is_some_and(|i| minutes.contains(&i)), "cuts {cuts}: minute {joined:?}");
    }
}

/// A relay that never ends its stored messages holds a run up for a quarter
/// of an hour, not for ever, also over cuts.
#[test]
fn an_endless_replay_does_not_hold_a_run_up_for_good() {
    let rt = runtime();
    let _guard = rt.enter();
    for (cuts, minutes) in [(false, 14..17), (true, 17..21)] {
        let mut d = a_seat_that_listens();
        crate::net::delivery_tests::attach_group(&mut d.seats[1].0, "ws://127.0.0.1:9", true);
        let joined = (0..60).find(|i| {
            let st = &mut d.seats[1].0;
            st.dao.deaf = cuts && i % 5 == 4;
            let reads = molt_net::group_runtime::GroupHealth { subscribed: true, replaying: true, ..Default::default() };
            st.group_net.as_mut().expect("group").health = tokio::sync::watch::channel(reads).1;
            for _ in 0..6 {
                d.pass(10);
            }
            d.seats[1].0.dao_shape().0 == 1
        });
        assert!(joined.is_some_and(|i| minutes.contains(&i)), "cuts {cuts}: minute {joined:?}");
    }
}

/// What came during a cut is read before the seat goes on.
#[test]
fn a_seat_listens_for_a_minute_after_a_cut() {
    let rt = runtime();
    let _guard = rt.enter();
    let mut d = a_seat_that_listens();
    let mut on = |deaf: bool, tens: u32| {
        d.seats[1].0.dao.deaf = deaf;
        for _ in 0..tens {
            d.pass(10);
        }
        d.seats[1].0.dao_shape().0
    };
    // the time without a relay does not count, however long
    assert_eq!([on(false, 29), on(true, 60), on(false, 5), on(false, 4)], [0, 0, 0, 1]);
}

/// Nothing is signed beside a chain that others say is longer, or in an open
/// fork; one seat's word for it lasts ten minutes at most.
#[test]
fn one_liar_does_not_silence_a_seat() {
    let rt = runtime();
    let _guard = rt.enter();
    let mut d = Desk::new(&[DIPLOMACY_FEATURE]);
    let head = d.b.blocks.last().expect("tip").height;
    let claim = |d: &mut Desk, who: &str, h: u64| d.seats[0].0.chain.peer_heights.extend([(who.to_string(), h)]);
    let waits = |d: &Desk| d.seats[0].0.dao_chain_waits();
    assert!(!waits(&d));
    claim(&mut d, "b", head + 3);
    d.pass(1);
    assert!(waits(&d));
    d.pass(300);
    // taken back and said again: no new time
    claim(&mut d, "b", head);
    d.pass(1);
    assert!(!waits(&d));
    claim(&mut d, "b", head + 9);
    d.pass(1);
    assert!(waits(&d));
    d.pass(300);
    assert!(!waits(&d));
    claim(&mut d, "c", head + 1);
    d.pass(1);
    assert!(waits(&d), "one of the two is honest");
    d.pass(3_600);
    assert!(waits(&d));
    d.seats[0].0.chain.peer_heights.clear();
    assert!(!waits(&d));
    let c = molt_core::ChainDivergence { peer: "c".into(), since_height: head, seen_ts: 0 };
    d.seats[0].0.chain.diverged.insert("c".into(), c);
    assert!(waits(&d), "an open fork");
}

/// Off: no store, no answer, no error.
#[test]
fn frames_are_dropped_while_diplomacy_is_off() {
    let rt = runtime();
    let _guard = rt.enter();
    let mut d = Desk::new(&[]);
    let frame = DipFrame::Round1([1; 32], vec![1; 40]).to_frame().expect("fits");
    d.seats[0].0.cmd_net_dip_frame("b", &frame, 0).expect("ack");
    d.pass(400);
    assert!(d.seats.iter().all(|(st, _)| st.dao_shape() == (0, 0) && st.dao.sent == Some(Vec::new())));
    assert!(d.seats.iter().all(|(_, tmp)| find_store(tmp.path()).is_none()));
}

/// Three seats with Diplomacy on.
async fn found(root: &Path) -> Vec<WalletHandle> {
    let (relay, url) = common::relay().await;
    // it serves until the process ends
    std::mem::forget(relay);
    found_as(root, &url, &SEATS).await
}

pub(super) async fn found_as(root: &Path, url: &str, names: &[&'static str; 3]) -> Vec<WalletHandle> {
    let (seats, _) = common::found_seats_with(root, url, names, 2, &["memory", "block-v2"]).await;
    for s in *names {
        on(s, |st| st.chain.diplomacy_ready_override = Some(true)).await;
        trust(s, DIPLOMACY_CAP).await;
    }
    let features = on(names[0], |st| st.effective_features()).await;
    let value = [features, vec![DIPLOMACY_FEATURE.to_string()]].concat().join(" ");
    let payload = json!({ "op": "set_features", "value": value });
    // in one step with the vote, or a seat's own announcement comes between
    let put = move |st: &mut State| {
        trusted(st, DIPLOMACY_CAP);
        st.propose_payload(Surface::Organization, payload).map(drop)
    };
    on(names[0], put).await.expect("put up");
    common::eventually("the second voice", 60, || {
        on(names[1], |st| {
            trusted(st, DIPLOMACY_CAP);
            let card = st.proposals.iter().find(|(_, p)| p.payload["op"] == "set_features" && p.state == ProposalState::Proposed);
            let id = card.map(|(id, _)| molt_core::ProposalId(*id));
            id.is_some_and(|id| st.cmd_approve(id, None).is_ok())
        })
    })
    .await;
    common::eventually("diplomacy everywhere", 120, || async {
        let mut all = true;
        for s in *names {
            trust(s, DIPLOMACY_CAP).await;
            all &= on(s, |st| st.diplomacy_enabled()).await;
        }
        all
    })
    .await;
    seats
}

/// The vote, the runs, the record and its final block, with one seat closed in
/// its first step and one whose store is busy: each ends with its share, and
/// the seat closed holds nobody up.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_vote_gives_every_seat_its_share() {
    let tmp = tempfile::tempdir().expect("tmp");
    let seats = found(tmp.path()).await;
    let (a, b, c) = (&seats[0], &seats[1], &seats[2]);
    // up long enough to join a run it did not start
    for s in SEATS {
        on(s, |st| st.dao.ahead = 400).await;
    }
    // the second seat's store is held by somebody else, so no run gets past its first step
    on(SEATS[1], |st| st.active.as_ref().expect("open").handle.end_dao_run_blocking([9; 32], true)).await.expect("a store");
    let lock = std::fs::File::options().write(true).open(store_dir(&tmp.path().join(SEATS[1])).join("LOCK")).expect("lock file");
    let busy = |on: bool| {
        let op = if on { rustix::fs::FlockOperation::NonBlockingLockExclusive } else { rustix::fs::FlockOperation::Unlock };
        rustix::fs::flock(&lock, op).is_ok()
    };
    common::eventually("the lock is free", 10, || async { busy(true) }).await;
    let init = json!({ "op": "key_init", "gen": 1, "reason": "first" });
    on(SEATS[0], move |st| st.propose_payload(Surface::Diplomacy, init).map(drop)).await.expect("put up");
    common::approve_op(b, "key_init").await;
    common::eventually("the others deal, a step waits for the store", 120, || async {
        let dealt = on(SEATS[0], |st| st.dao_shape()).await == (1, 0) && on(SEATS[2], |st| st.dao_shape()).await == (1, 0);
        dealt && on(SEATS[1], |st| st.dao_shape().1).await > 0
    })
    .await;
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert!(on(SEATS[1], |st| st.dao_shape().1).await > 0, "asked again, not given up");
    let id = common::read_session(c).await.active_workspace.clone();
    c.execute(Command::CloseWorkspace).await.expect("close");
    c.execute(Command::OpenWorkspace { id }).await.expect("open");
    assert!(busy(false));

    common::eventually("the record", 200, || async {
        on(SEATS[1], |st| st.proposals.values().any(|p| p.payload["op"] == "key_set")).await
    })
    .await;
    assert!(on(SEATS[1], |st| st.dao_shares().is_empty()).await, "no share before the block is final");
    common::approve_op(b, "key_set").await;
    common::eventually("a share at every seat", 200, || async {
        let mut all = true;
        for s in SEATS {
            all &= on(s, |st| st.dao_shares().len() == 1).await;
        }
        all
    })
    .await;

    let key = on(SEATS[0], |st| key_of(&st.chain.diplomacy.group).expect("a key")).await;
    let mut shares = Vec::new();
    for s in SEATS {
        let share = on(s, |st| st.dao_shares().remove(0)).await;
        assert_eq!(hex::encode(share.group().key()), key.key());
        shares.push(share);
        let slots = on(s, |st| {
            let keys = st.active.as_ref().expect("open").handle.load_dao_keys_blocking().expect("store");
            assert_eq!((keys.loss, keys.lost), (None, false));
            keys.slots.iter().map(|s| (s.is_final, stage_of(&s.bytes).is_none())).collect::<Vec<_>>()
        })
        .await;
        assert_eq!(slots, [(true, true)], "{s}: the share alone, the seed is gone");
    }
    // any two of them sign
    for pair in [[0, 1], [0, 2], [1, 2]] {
        let mut rng = rand_chacha::ChaCha20Rng::from_entropy();
        let mut nonces = BTreeMap::new();
        let mut commits = BTreeMap::new();
        for i in pair {
            let (nonce, own) = commit(&shares[i], [3; 32], b"text", &mut rng).expect("commits");
            nonces.insert(i, nonce);
            commits.insert(shares[i].seat(), own);
        }
        let package = Package::new(&commits).expect("package");
        let signed = nonces.into_iter().map(|(i, n)| (shares[i].seat(), n.sign(&shares[i], b"text", &package).expect("share")));
        let signature = aggregate(shares[0].group(), b"text", &package, &signed.collect()).expect("signature");
        assert!(verify(shares[0].group().key(), b"text", &signature));
    }

    // a restart keeps it
    let id = common::read_session(a).await.active_workspace.clone();
    a.execute(Command::CloseWorkspace).await.expect("close");
    a.execute(Command::OpenWorkspace { id }).await.expect("open");
    common::eventually("the share again", 60, || async { on(SEATS[0], |st| st.dao_shares().len() == 1).await }).await;
    close_seats(&seats).await;
}

pub(super) async fn close_seats(seats: &[WalletHandle]) {
    for w in seats {
        w.execute(Command::CloseWorkspace).await.expect("close");
    }
}

#[path = "../../../molt-net/tests/common/mod.rs"]
mod relay_support;

#[tokio::test]
async fn relay_interruption_between_beats_restarts_the_last_minute() {
    let (_relay, url) = common::relay().await;
    let proxy = relay_support::proxy::Cuttable::run(url.trim_start_matches("ws://").trim_end_matches('/').into()).await;
    let mut d = Desk::new(&[]);
    let st = &mut d.seats[0].0;
    crate::net::delivery_tests::attach_group(st, &format!("ws://127.0.0.1:{}", proxy.port), false);
    st.dao.sent = None;
    let mut health = st.group_net.as_ref().expect("group").health.clone();
    let up = |h: &molt_net::group_runtime::GroupHealth| h.subscribed && h.deaf.is_none() && !h.replaying && !h.catching_up;
    tokio::time::timeout(Duration::from_secs(45), async {
        health.changed().await.expect("first subscription");
        health.wait_for(up).await.expect("caught up");
        st.dao_tick();
        let since = st.dao_heard().expect("listening");
        proxy.cut().await;
        health.wait_for(|h| h.deaf.is_some()).await.expect("lost the last relay");
        proxy.restore();
        health.wait_for(up).await.expect("back");
        st.dao.ahead += 60;
        st.dao_tick();
        assert!(st.dao_heard().is_some_and(|start| start > since), "missed the cut");
    }).await.expect("relay recovered");
}

#[test]
fn the_desk_closes_its_writers_before_removing_their_directories() {
    let d = Desk::new(&[]);
    let writer = d.seats[0].0.active.as_ref().expect("open").handle.clone();
    let root = d.seats[0].1.path().to_owned();
    drop(d);
    assert!(!writer.save_final_reached(1, "late".into()), "writer still takes saves");
    assert!(!root.exists());
}

#[test]
fn replacing_a_group_handle_between_beats_restarts_the_last_minute() {
    let rt = runtime();
    let _guard = rt.enter();
    let mut d = Desk::new(&[]);
    let st = &mut d.seats[0].0;
    st.dao.sent = None;
    let attach = |st: &mut State| crate::net::delivery_tests::attach_group(st, "ws://127.0.0.1:9", false);
    attach(st);
    st.dao_tick();
    let since = st.dao_heard().expect("listening");
    st.dao.ahead += 59;
    st.dao_tick();
    assert_eq!(st.dao_heard(), Some(since));
    attach(st);
    st.dao.ahead += 1;
    st.dao_tick();
    assert!(st.dao_heard().is_some_and(|start| start > since), "same counter on a new handle");
}
