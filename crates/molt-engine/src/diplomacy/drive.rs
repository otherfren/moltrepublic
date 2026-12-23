// SPDX-License-Identifier: GPL-3.0-or-later

//! The engine's side of the DAO key: it opens the share store, tells the key
//! runs what is final on the chain, carries out what they ask for in order, and
//! keeps this seat's shares.

use std::collections::{BTreeMap, VecDeque};

use molt_core::diplomacy::{is_compromised, key_init_of, key_of, DaoKeySet, DiplomacyOp};
use molt_core::{MemberId, MemberIdentity, MoltError, ProposalState, Reply, Surface};
use molt_daokey::KeyShare;
use molt_net::dip_frames::DipFrame;
use molt_storage::{identity_sign, identity_verify, DaoKeyLoss, StorageError, StorageHandle};
use zeroize::Zeroizing;

use super::keyrun::{record_fits, runs_to_keep, Env, Hash, KeyRuns, Out, Past, Vote};
use super::sign::Pins;
use crate::chain::finality::AppliedAt;
use crate::State;

/// After a disk that did not answer.
const RETRY_SECS: u64 = 60;
/// Frames waiting for the group; every one is said again later.
const TX_MAX: usize = 64;
const FRAMES_PER_BEAT: usize = 8;
/// Slots of the control queue left to everybody else.
const QUEUE_RESERVE: usize = 24;
/// Frames of one seat looked at per minute.
const FRAMES_PER_MIN: u32 = 240;

/// The time that passed by the wall clock. One that is set back stands still
/// for a beat: no wait starts over and no nonce lives longer.
#[derive(Default)]
struct Clock {
    wall: u64,
    run: u64,
}

impl Clock {
    fn at(&mut self, wall: u64) -> u64 {
        self.run = if self.run == 0 { wall } else { self.run.saturating_add(wall.saturating_sub(self.wall)) };
        self.wall = wall;
        self.run
    }
}

/// The DAO key's place in the engine.
#[derive(Default)]
pub(crate) struct DaoRt {
    open: Option<Box<Open>>,
    retry_at: u64,
    clock: Clock,
    /// Since when a relay is connected.
    heard: Option<u64>,
    /// Without a transport: what would have gone out.
    #[cfg(test)]
    pub(super) sent: Option<Vec<Vec<u8>>>,
    /// This clock runs ahead by so much.
    #[cfg(test)]
    pub(super) ahead: u64,
}

/// What of the chain the runs have been told.
#[derive(Default)]
struct Told {
    current: Option<(u32, Hash)>,
    /// `None`: nothing yet.
    vote: Option<Option<Vote>>,
}

/// What the chain says, as far as it is final.
struct Facts {
    past: Past,
    /// Every final key, the oldest first.
    keys: Vec<(u32, Hash)>,
    /// `None`: undecided, the vote told before goes on.
    vote: Option<Option<Vote>>,
    /// Every key below this generation was given up.
    dropped: Option<u32>,
}

struct Open {
    table: Vec<MemberIdentity>,
    runs: KeyRuns,
    /// Read once signing is driven.
    #[expect(dead_code, reason = "nothing signs yet")]
    pins: Pins,
    told: Told,
    /// The final shares on the disk, by generation.
    shares: BTreeMap<u32, (Hash, Box<KeyShare>)>,
    /// Those on the disk, readable or not.
    finals: BTreeMap<u32, Hash>,
    todo: VecDeque<Out>,
    tx: VecDeque<DipFrame>,
    /// Frames seen of each seat in this minute.
    seen: (u64, BTreeMap<u16, u32>),
    /// The store has to be read again.
    stale: bool,
}

impl Open {
    fn queue(&mut self, frame: DipFrame) {
        // the newer beat says it all
        let same = |f: &DipFrame| match (f, &frame) {
            (DipFrame::Beat(a), DipFrame::Beat(b)) => a.seen.as_ref().map(|s| s.run) == b.seen.as_ref().map(|s| s.run),
            _ => *f == frame,
        };
        self.tx.retain(|f| !same(f));
        self.tx.push_back(frame);
        if self.tx.len() > TX_MAX {
            self.tx.pop_front();
        }
    }

    fn admits(&mut self, seat: u16, now: u64) -> bool {
        if self.seen.0 != now / 60 {
            self.seen = (now / 60, BTreeMap::new());
        }
        let n = self.seen.1.entry(seat).or_default();
        *n = n.saturating_add(1);
        *n <= FRAMES_PER_MIN
    }
}

fn is_key_set(p: &serde_json::Value) -> bool {
    p.get("op").and_then(serde_json::Value::as_str) == Some("key_set")
}

fn random() -> Option<Zeroizing<Hash>> {
    let mut out = Zeroizing::new([0; 32]);
    match getrandom::getrandom(out.as_mut()) {
        Ok(()) => Some(out),
        Err(e) => {
            tracing::error!(error = %e, "dao_key_rng=unavailable");
            None
        }
    }
}

/// The store, a loss accepted: only runs whose transcript was fixed survive an
/// older copy, and none a file that is gone. An unconfirmed one is settled, and
/// the runs still hear of it.
fn load(handle: &StorageHandle) -> Result<molt_storage::DaoKeys, StorageError> {
    let keys = handle.load_dao_keys_blocking()?;
    let Some(loss) = keys.loss else {
        if !keys.confirmed {
            handle.settle_dao_recovery_blocking()?;
        }
        return Ok(keys);
    };
    let keep = if loss == DaoKeyLoss::RolledBack { runs_to_keep(&keys) } else { Vec::new() };
    tracing::error!(?loss, kept = keep.len(), "dao_key_store=lost");
    handle.accept_dao_key_loss_blocking(keep)?;
    handle.load_dao_keys_blocking()
}

impl State {
    fn dao_run_of(&self, k: &DaoKeySet) -> Option<Hash> {
        let nonce = hex::decode(&k.run).ok()?.try_into().ok()?;
        Some(self.diplomacy_run(k.init, k.gen, nonce)?.hash())
    }

    fn dao_settled(&self, id: u64) -> bool {
        match self.applied_at(id) {
            AppliedAt::Held(h) => self.is_final(h),
            AppliedAt::BelowAnchor => true,
            AppliedAt::Absent => false,
        }
    }

    /// `held`: a key whose share this seat finished was final here, whatever an
    /// open fork says now.
    fn dao_facts(&self, held: &dyn Fn(u32, &Hash) -> bool) -> Facts {
        let group = &self.chain.diplomacy.group;
        let init = key_init_of(group);
        let given_up = is_compromised(group);
        let mut keys = Vec::new();
        for (id, p) in group.iter().filter(|(_, p)| is_key_set(p)) {
            let Ok(DiplomacyOp::KeySet(k)) = serde_json::from_value(p.clone()) else { continue };
            let Some(run) = self.dao_run_of(&k) else { continue };
            keys.push((k.gen, run, held(k.gen, &run) || self.dao_settled(*id)));
        }
        keys.sort_by_key(|(gen, ..)| std::cmp::Reverse(*gen));
        let newest = keys.first().map_or(0, |(gen, ..)| *gen);
        let settled: Vec<_> = keys.iter().rev().filter(|(.., fin)| *fin).map(|(gen, run, _)| (*gen, *run)).collect();
        let current = settled.last().copied();
        // one key back: it signs the handover
        let handover = settled.iter().rev().nth(1).map(|(_, run)| *run);
        let vote = match init.as_ref().filter(|(_, i)| i.gen > newest) {
            // the key before it comes first
            _ if newest > current.map_or(0, |(gen, _)| gen) => None,
            Some((id, i)) if self.dao_settled(*id) => Some(Some(Vote { init: *id, gen: i.gen })),
            Some(_) => None,
            None => Some(None),
        };
        let dropped = match &vote {
            Some(Some(v)) if given_up => Some(v.gen),
            _ => None,
        };
        Facts { past: Past { current, handover }, keys: settled, vote, dropped }
    }

    /// The block an irreversible step of the DAO key waits for: its record's,
    /// or that of the vote that gives the key up.
    pub(crate) fn dao_key_waiting(&self) -> Option<(u64, u64)> {
        let group = &self.chain.diplomacy.group;
        let told = &self.dao.open.as_ref()?.told;
        let id = if is_compromised(group) {
            key_init_of(group).filter(|(id, _)| told.vote.flatten().map(|v| v.init) != Some(*id))?.0
        } else {
            let gen = key_of(group)?.gen;
            group.iter().rfind(|(_, p)| is_key_set(p)).filter(|_| told.current.map_or(true, |(g, _)| g < gen))?.0
        };
        match self.applied_at(id) {
            AppliedAt::Held(h) if !self.is_final(h) => Some((id, h)),
            _ => None,
        }
    }

    /// Runs `f` on the runs with what they need of this seat.
    fn dao_env<T>(&self, table: &[MemberIdentity], now: u64, f: impl FnOnce(&Env<'_>) -> T) -> Option<T> {
        let sk = self.identity_sk.as_ref()?;
        let sign = |message: &[u8]| {
            let mut out = [0; 64];
            // a hex text of 64 bytes, always
            let _ = hex::decode_to_slice(identity_sign(sk, message), &mut out);
            out
        };
        let row = |seat: u16| usize::from(seat).checked_sub(1).and_then(|i| table.get(i));
        let verify = |seat: u16, message: &[u8], sig: &[u8; 64]| {
            row(seat).is_some_and(|r| identity_verify(&r.identity_pk, message, &hex::encode(sig)))
        };
        let carded = |nonce: &Hash| {
            let nonce = hex::encode(nonce);
            let is = |p: &serde_json::Value| p.get("run").and_then(serde_json::Value::as_str) == Some(nonce.as_str());
            self.chain.diplomacy.group.iter().any(|(_, p)| is(p))
                || self.proposals.values().any(|p| {
                    p.surface == Surface::Diplomacy && p.state == ProposalState::Proposed && is(&p.payload)
                })
        };
        Some(f(&Env {
            now,
            heard: self.dao.heard,
            run: &|v, nonce| self.diplomacy_run(v.init, v.gen, nonce),
            sign: &sign,
            verify: &verify,
            random: &random,
            carded: &carded,
        }))
    }

    fn dao_open(&mut self, now: u64) {
        if self.dao.open.is_some() || now < self.dao.retry_at || self.identity_sk.is_none() {
            return;
        }
        let Some(active) = self.active.as_ref() else { return };
        let table = self.vault_founding_table();
        let own = self.member();
        let Some(me) = table.iter().position(|r| r.member == own).and_then(|i| u16::try_from(i + 1).ok()) else { return };
        let Ok(n) = u16::try_from(table.len()) else { return };
        let keys = match load(&active.handle) {
            Ok(keys) => keys,
            Err(e) => {
                tracing::warn!(error = %e, "dao_key_store=unavailable");
                self.dao.retry_at = now.saturating_add(RETRY_SECS);
                return;
            }
        };
        let held: BTreeMap<u32, Hash> = keys.slots.iter().filter(|s| s.is_final).map(|s| (s.generation, s.run)).collect();
        let facts = self.dao_facts(&|gen, run| held.get(&gen) == Some(run));
        let m = self.replica.as_ref().map_or(0, |r| r.rule_m);
        let seats: Vec<MemberId> = table.iter().map(|r| r.member.clone()).collect();
        let mut runs = KeyRuns::new(me, n);
        let t = molt_core::diplomacy::threshold(m);
        let few = u8::try_from(n).is_ok_and(|n| super::key_fits(t, n));
        runs.set_fits(few && record_fits(t, &seats, self.lock_enabled()));
        let pins = Pins::new(&keys);
        let Some(todo) = self.dao_env(&table, now, |env| runs.open(keys, facts.past, env)) else { return };
        self.dao.open = Some(Box::new(Open {
            table,
            runs,
            pins,
            told: Told { current: facts.past.current, vote: None },
            shares: BTreeMap::new(),
            finals: held,
            todo: todo.into(),
            tx: VecDeque::new(),
            seen: (0, BTreeMap::new()),
            stale: false,
        }));
    }

    /// Runs `f` on the open part with the state beside it.
    fn with_dao(&mut self, f: impl FnOnce(&mut Self, &mut Open)) {
        let Some(mut o) = self.dao.open.take() else { return };
        f(self, &mut o);
        if o.stale {
            self.dao.retry_at = self.dao.clock.run.saturating_add(RETRY_SECS);
        } else {
            self.dao.open = Some(o);
        }
    }

    /// The runs take a step, and what they ask for is carried out.
    fn dao_step(&mut self, o: &mut Open, now: u64, f: impl FnOnce(&mut KeyRuns, &Env<'_>) -> Vec<Out>) {
        if let Some(outs) = self.dao_env(&o.table, now, |env| f(&mut o.runs, env)) {
            o.todo.extend(outs);
        }
        self.dao_carry(o, now);
    }

    /// The DAO key's beat.
    pub(crate) fn dao_tick(&mut self, now: u64) {
        #[cfg(test)]
        let now = now + self.dao.ahead;
        let now = self.dao.clock.at(now);
        if self.dao.heard.is_none() && self.dao_hears() {
            self.dao.heard = Some(now);
        }
        if !self.diplomacy_enabled() {
            // a displaced enabling vote; the file stays for its return
            self.dao.open = None;
            return;
        }
        self.dao_open(now);
        self.with_dao(|st, o| {
            st.dao_follow(o, now);
            if !o.stale {
                st.dao_step(o, now, |runs, env| runs.tick(env));
                st.dao_send(o);
            }
        });
    }

    /// Tells the runs what became final since.
    fn dao_follow(&mut self, o: &mut Open, now: u64) {
        let facts = self.dao_facts(&|gen, run| {
            o.told.current == Some((gen, *run)) || o.shares.get(&gen).is_some_and(|(r, _)| r == run)
        });
        let current = facts.past.current;
        if o.told.current.is_some() && current.map(|(gen, _)| gen) < o.told.current.map(|(gen, _)| gen) {
            // a human chose another branch
            tracing::warn!("dao_key=displaced");
            o.stale = true;
            return;
        }
        let since = o.told.current;
        let new = facts.keys.iter().filter(|k| Some(k.0) >= since.map(|(gen, _)| gen) && Some(**k) != since);
        for (gen, run) in new.copied() {
            o.told.current = Some((gen, run));
            self.dao_step(o, now, |runs, env| runs.key_final(gen, run, env));
            if o.stale {
                return;
            }
        }
        // a chain that is behind may show a vote that is long decided
        let behind = self.furthest_peer_ahead().is_some();
        if let Some(vote) = facts.vote.filter(|v| !behind && Some(*v) != o.told.vote) {
            o.told.vote = Some(vote);
            self.dao_step(o, now, |runs, env| runs.vote(vote, env));
        }
        let over = |gen: u32, run: &Hash| {
            facts.dropped.is_some_and(|d| gen < d)
                || current.is_some_and(|(g, r)| gen < g && *run != r) && facts.past.handover != Some(*run)
        };
        let gone: Vec<(u32, Hash)> = o.finals.iter().filter(|(gen, run)| over(**gen, run)).map(|(g, r)| (*g, *r)).collect();
        for (gen, run) in gone {
            o.finals.remove(&gen);
            o.shares.remove(&gen);
            o.runs.ended(&run);
            tracing::info!(gen, "dao_key_share=dropped");
            o.todo.push_back(Out::End { run, given_up: true });
        }
    }

    /// In order; a busy store stops here and is asked again on the next beat.
    /// After any other error the disk may hold either state: all is dropped,
    /// and what is owed follows anew from the disk and the chain.
    fn dao_carry(&mut self, o: &mut Open, now: u64) {
        while let Some(out) = o.todo.pop_front() {
            let Some(handle) = self.active.as_ref().map(|a| a.handle.clone()) else { return };
            let done = match &out {
                Out::Store { run, gen, over, stage, bytes, .. } => {
                    handle.put_dao_step_blocking(*run, *gen, *over, *stage, bytes.clone())
                }
                Out::Finish { run, over, bytes, .. } => handle.finish_dao_key_blocking(*run, *over, bytes.clone()),
                Out::End { run, given_up } => handle.end_dao_run_blocking(*run, *given_up),
                _ => Ok(()),
            };
            match done {
                Err(StorageError::Busy(_)) => {
                    o.todo.push_front(out);
                    return;
                }
                Err(e) => {
                    tracing::error!(error = %e, "dao_key=not_stored");
                    o.stale = true;
                    return;
                }
                Ok(()) => {}
            }
            match out {
                Out::Store { op, .. } | Out::Finish { op, .. } => {
                    let more = self.dao_env(&o.table, now, |env| o.runs.stored(op, true, env));
                    o.todo.extend(more.into_iter().flatten());
                }
                Out::End { .. } => {}
                Out::Send(frame) => o.queue(frame),
                Out::Propose(record) => self.dao_propose(record),
                Out::Key { gen, run, share } => {
                    tracing::info!(gen, "dao_key_share=held");
                    o.finals.insert(gen, run);
                    o.shares.insert(gen, (run, share));
                }
                Out::Note(note) => {
                    let name = |s: &u16| Some(o.table.get(usize::from(*s).checked_sub(1)?)?.member.as_str());
                    let seats: Vec<&str> = note.seats.iter().filter_map(name).collect();
                    tracing::warn!(run = %hex::encode(&note.run[..4]), why = %note.why, seats = %seats.join(","), "dao_key_run");
                }
            }
        }
    }

    fn dao_propose(&mut self, record: DaoKeySet) {
        let gen = record.gen;
        let done = serde_json::to_value(DiplomacyOp::KeySet(record))
            .map_err(|e| e.to_string())
            .and_then(|p| self.propose_payload(Surface::Diplomacy, p).map_err(|e| e.to_string()));
        if let Err(e) = done {
            tracing::warn!(gen, error = %e, "dao_key_record=not_put_up");
        }
    }

    fn dao_send(&mut self, o: &mut Open) {
        for _ in 0..FRAMES_PER_BEAT {
            if !self.dao_room() {
                return;
            }
            let Some(frame) = o.tx.pop_front() else { return };
            match frame.to_frame() {
                Ok(bytes) => self.dao_publish(bytes),
                Err(e) => tracing::error!(error = %e, "dao_key_frame=unsendable"),
            }
        }
    }

    fn dao_hears(&self) -> bool {
        #[cfg(test)]
        if self.dao.sent.is_some() {
            return true;
        }
        self.group_net.as_ref().is_some_and(|g| g.health.borrow().subscribed)
    }

    fn dao_room(&self) -> bool {
        #[cfg(test)]
        if self.dao.sent.is_some() {
            return true;
        }
        self.group_net.as_ref().is_some_and(|g| g.handle.control_room() > QUEUE_RESERVE)
    }

    fn dao_publish(&mut self, frame: Vec<u8>) {
        #[cfg(test)]
        if let Some(sent) = self.dao.sent.as_mut() {
            return sent.push(frame);
        }
        if let Some(net) = &self.group_net {
            net.handle.publish_control(frame);
        }
    }

    /// A frame of the DAO key landed. The sender is the MLS sender.
    pub(crate) fn cmd_net_dip_frame(&mut self, from: &str, body: &[u8]) -> Result<Reply, MoltError> {
        if !self.diplomacy_enabled() || from == self.member() {
            return Ok(Reply::Ack);
        }
        let now = self.presence_now();
        #[cfg(test)]
        let now = now + self.dao.ahead;
        let now = self.dao.clock.at(now);
        self.with_dao(|st, o| {
            let seat = o.table.iter().position(|r| r.member == from).and_then(|i| u16::try_from(i + 1).ok());
            let Some(seat) = seat.filter(|s| o.admits(*s, now)) else { return };
            match DipFrame::from_frame(body) {
                Ok(frame) => st.dao_step(o, now, |runs, env| runs.frame(seat, frame, env)),
                Err(e) => tracing::debug!(%from, error = %e, "dao_key_frame=dropped"),
            }
        });
        Ok(Reply::Ack)
    }
}

#[cfg(test)]
impl State {
    /// Runs this seat is in, and steps that wait for the store.
    pub(super) fn dao_shape(&self) -> (usize, usize) {
        self.dao.open.as_ref().map_or((0, 0), |o| (usize::from(o.runs.current().is_some()), o.todo.len()))
    }

    pub(super) fn dao_shares(&self) -> Vec<KeyShare> {
        let copy = |k: &KeyShare| KeyShare::decode(&k.encode()).expect("a share");
        self.dao.open.iter().flat_map(|o| o.shares.values().map(|(_, k)| copy(k))).collect()
    }
}
