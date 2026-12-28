// SPDX-License-Identifier: GPL-3.0-or-later

//! The engine's side of the DAO key: it opens the share store, tells the key
//! runs what is final on the chain, carries out what they ask for in order, and
//! keeps this seat's shares. The signer runs beside them: it signs what
//! `contact.rs` says is due.

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use molt_core::diplomacy::{
    is_compromised, key_init_of, key_of, signing_keys, DaoKeySet, DiplomacyOp, DiplomacyRefusal, KeyRunFailure, KeyRunFault, KeyRunView, KeyShares, KeyTrouble, Said, StateCheck, Statement as DaoStatement, WaitReason, WaitView,
};
use molt_core::ext_store::{DipRecord, DipStatement, Receipt, Side};
use molt_core::{MemberId, MemberIdentity, MoltError, ProposalState, Reply, Surface};
use molt_daokey::KeyShare;
use molt_net::dip_frames::DipFrame;
use molt_storage::{identity_sign, identity_verify, DaoKeyLoss, DaoPin, DaoStage, StorageError, StorageHandle};
use zeroize::Zeroizing;

use super::keyrun::{record_fits, runs_to_keep, vote_of, Env, Hash, Heard, KeyRuns, Out, Past, Vote, Why};
use super::book::Diplomacy;
use super::contact::refused;
use super::sign::{Pins, SignEnv, SignOut, Signer, Statement, JOBS_MAX};
use super::waits::wait;
use crate::chain::RemovedKey;
use crate::chain::finality::AppliedAt;
use crate::State;

/// How long a seat can hold this one up by claiming a longer chain, unless m do.
const CLAIM_SECS: u64 = 600;
/// After a start, or after so long without a relay, this seat says nothing
/// before it has heard where the others stand, or for [`LEVEL_SECS`] with one.
const AWAY_SECS: u64 = 300;
const LEVEL_SECS: u64 = 600;
/// That time adds up over every loss, but the last of it, since a loss that
/// long, covers one head beacon of each seat: its period, the seat's offset of
/// up to a minute, and a minute on its way.
const ROUND_SECS: u64 = crate::chain::CHAIN_BEACON_SECS + 120;
/// After a disk that did not answer.
const RETRY_SECS: u64 = 60;
/// So long in all a seat waits for its relays' stored messages.
const READ_SECS: u64 = 900;
/// Frames waiting for the group; every one is said again later.
const TX_MAX: usize = 64;
const FRAMES_PER_BEAT: usize = 8;
/// Slots of the control queue left to everybody else, eight of them to the
/// two books.
const QUEUE_RESERVE: usize = 32;
/// Frames of one seat looked at per minute.
const FRAMES_PER_MIN: u32 = 240;

/// The DAO key's place in the engine.
#[derive(Default)]
pub(crate) struct DaoRt {
    open: Option<Box<Open>>,
    retry_at: u64,
    /// The last try to read the key store failed.
    unread: bool,
    heard: Heard,
    /// The last beat with a relay.
    heard_at: u64,
    /// Since when one is connected, read through or not.
    up_since: Option<u64>,
    interruptions: u64,
    // Each group runtime has its own wakeup, even when it keeps the same MLS group.
    listener: std::sync::Weak<tokio::sync::watch::Sender<u64>>,
    /// Seconds spent reading stored messages, not in `heard` yet.
    reading: u64,
    /// This reading took [`READ_SECS`]: it counts like any other time.
    endless: bool,
    /// This chain's height, and when each peer first claimed more than that.
    claimed: (u64, BTreeMap<String, u64>),
    level: Level,
    /// The DAO's final key and its generation, also where this seat holds no
    /// share of it.
    key: Option<(u32, String)>,
    /// Generations whose share the chain took from every seat, as this one saw
    /// since it started: their key was given up, or is not on the chain.
    dropped: BTreeSet<u32>,
    /// The key since which this seat sees no need for the one before, and the
    /// newest list of each peer then.
    unneeded: Option<(u32, BTreeMap<String, u64>)>,
    /// The waits as last told to the window, in minutes.
    waits: Vec<(WaitReason, Vec<String>, Option<u64>)>,
    /// The same of how far the contacts were compared.
    checked: StateCheck,
    /// Without a transport: what would have gone out.
    #[cfg(test)]
    pub(super) sent: Option<Vec<Vec<u8>>>,
    /// This clock runs ahead by so much.
    #[cfg(test)]
    pub(super) ahead: u64,
    /// Without a relay, whatever the test carries.
    #[cfg(test)]
    pub(super) deaf: bool,
    /// How often the store was read.
    #[cfg(test)]
    pub(super) opened: u32,
}

impl DaoRt {
    pub(super) fn key(&self) -> Option<(u32, &str)> {
        self.key.as_ref().map(|(gen, key)| (*gen, key.as_str()))
    }

    /// The newest generation this seat holds a share of, 0 for none.
    pub(super) fn held_gen(&self) -> u32 {
        let usable = |o: &Open| o.shares.iter().rfind(|(_, s)| s.usable()).map(|(gen, _)| *gen);
        self.open.as_deref().and_then(usable).unwrap_or(0)
    }

    /// After a branch choice: this key of ours can tell nobody of a new one, as
    /// its shares went by a block that is no more. Only where this seat saw that:
    /// a share it lacks says nothing of the others.
    pub(super) fn cut_off(&self, known: u32) -> bool {
        let Some((o, (gen, _))) = self.open.as_deref().zip(self.key.as_ref()) else { return false };
        let lacks = known > o.lost_up_to && !o.finals.contains_key(&known);
        lacks && if known < *gen { self.dropped.contains(&known) } else { o.displaced }
    }

    /// This seat lacks its share of an older key and does not know why.
    pub(super) fn unknown_of(&self, known: u32) -> bool {
        let Some((o, (gen, _))) = self.open.as_deref().zip(self.key.as_ref()) else { return true };
        known < *gen && !o.finals.contains_key(&known) && !self.cut_off(known)
    }

    /// The store is read, follows the chain, and no step waits for it.
    pub(super) fn level(&self) -> bool {
        let gen = self.key.as_ref().map(|(gen, _)| *gen);
        self.open.as_deref().is_some_and(|o| !o.stale && o.todo.is_empty() && o.told.current.map(|(gen, _)| gen) == gen)
    }
}

/// Whether this seat knows since its start, or since it was away, where the
/// others stand.
#[derive(Default)]
struct Level {
    /// A relay was connected then, by the clock on the wall: another one stands
    /// still while the machine sleeps.
    hears_at: Option<u64>,
    /// What had been heard of the others' heads before.
    heads: u64,
    /// How long a relay was connected in all, how long since the last loss of
    /// more than [`AWAY_SECS`], and the last beat if one was.
    secs: u64,
    unbroken: u64,
    beat: Option<u64>,
    known: bool,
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

/// This seat's share of a final key.
struct Share {
    run: Hash,
    stage: DaoStage,
    key: Box<KeyShare>,
    /// Whether the final record names its transcript; `None` until the chain
    /// has that record.
    fits: Option<bool>,
}

impl Share {
    fn usable(&self) -> bool {
        self.fits == Some(true)
    }
}

struct Open {
    table: Vec<MemberIdentity>,
    runs: KeyRuns,
    pins: Pins,
    signer: Signer,
    /// What the signer was asked for.
    wanted: BTreeSet<(Statement, u32)>,
    signing: VecDeque<SignOut>,
    told: Told,
    /// The final shares on the disk, by generation.
    shares: BTreeMap<u32, Share>,
    /// Those on the disk, readable or not.
    finals: BTreeMap<u32, Hash>,
    todo: VecDeque<Out>,
    tx: VecDeque<DipFrame>,
    /// Frames seen of each seat in this minute.
    seen: (u64, BTreeMap<u16, u32>),
    /// The store was lost once, with the shares up to this generation.
    lost_up_to: u32,
    /// The members chose a branch without a key this store has seen.
    displaced: bool,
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

pub(super) fn key_set_of(group: &[(u64, serde_json::Value)], gen: u32) -> Option<DaoKeySet> {
    group.iter().filter(|(_, p)| is_key_set(p)).find_map(|(_, p)| match serde_json::from_value(p.clone()) {
        Ok(DiplomacyOp::KeySet(k)) if k.gen == gen => Some(k),
        _ => None,
    })
}

/// What ended a run, for the members; `None` for a note that ends none.
fn fault(why: Why) -> Option<KeyRunFault> {
    Some(match why {
        Why::TwoRound1 => KeyRunFault::TwoFirstSteps,
        Why::BadRound1 => KeyRunFault::BadFirstStep,
        Why::BadDeal => KeyRunFault::BadShare,
        Why::OtherTranscript => KeyRunFault::Disagree,
        Why::Void => KeyRunFault::Void,
        Why::Forgotten => KeyRunFault::Forgotten,
        Why::Random => KeyRunFault::NoRandom,
        Why::TooLarge => KeyRunFault::TooLarge,
        Why::NewVote | Why::TooManyRuns => KeyRunFault::TooManyRuns,
        Why::NoRoom => KeyRunFault::NoRoom,
        Why::Used => KeyRunFault::Displaced,
        Why::Unreadable | Why::NoShare | Why::TooManyStarts | Why::Unconfirmed | Why::Carded => return None,
    })
}

fn is_key_set(p: &serde_json::Value) -> bool {
    p.get("op").and_then(serde_json::Value::as_str) == Some("key_set")
}

pub(super) fn random() -> Option<Zeroizing<Hash>> {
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
/// the runs still hear of it. `newest` is the newest final generation.
fn load(handle: &StorageHandle, newest: u32) -> Result<molt_storage::DaoKeys, StorageError> {
    let keys = handle.load_dao_keys_blocking()?;
    let Some(loss) = keys.loss else {
        if keys.confirmed {
            return Ok(keys);
        }
        handle.settle_dao_recovery_blocking(newest)?;
        return Ok(molt_storage::DaoKeys { confirmed: false, slots: keys.slots, ..handle.load_dao_keys_blocking()? });
    };
    let keep = if loss == DaoKeyLoss::RolledBack { runs_to_keep(&keys) } else { Vec::new() };
    tracing::error!(?loss, kept = keep.len(), "dao_key_store=lost");
    handle.accept_dao_key_loss_blocking(keep, newest)?;
    handle.load_dao_keys_blocking()
}

impl State {
    fn dao_run_of(&self, k: &DaoKeySet) -> Option<Hash> {
        let nonce = hex::decode(&k.run).ok()?.try_into().ok()?;
        Some(self.diplomacy_run(k.init, k.gen, nonce)?.hash())
    }

    pub(super) fn dao_settled(&self, id: u64) -> bool {
        match self.applied_at(id) {
            AppliedAt::Held(h) => self.is_final(h),
            AppliedAt::BelowAnchor => true,
            AppliedAt::Absent => false,
        }
    }

    /// `held`: a key whose share this seat finished was final here, whatever an
    /// open fork says now. `unneeded`: the final key that no partner still has to
    /// be told of, [`Self::dao_unneeded`].
    fn dao_facts(&self, held: &dyn Fn(u32, &Hash) -> bool, unneeded: Option<u32>) -> Facts {
        let group = &self.chain.diplomacy.group;
        let init = key_init_of(group);
        let given_up = is_compromised(group);
        let mut keys = Vec::new();
        let still: Vec<_> = self.dao_removed().map(|r| (r, self.dao_entry_run(&r.entry.1))).collect();
        for (id, p) in group.iter().filter(|(_, p)| is_key_set(p)).chain(still.iter().map(|(r, _)| &r.entry)) {
            let Ok(DiplomacyOp::KeySet(k)) = serde_json::from_value(p.clone()) else { continue };
            let Some(run) = self.dao_run_of(&k) else { continue };
            keys.push((k.gen, run, held(k.gen, &run) || self.dao_settled(*id)));
        }
        keys.sort_by_key(|(gen, ..)| std::cmp::Reverse(*gen));
        let newest = keys.first().map_or(0, |(gen, ..)| *gen);
        let settled: Vec<_> = keys.iter().rev().filter(|(.., fin)| *fin).map(|(gen, run, _)| (*gen, *run)).collect();
        let current = settled.last().copied();
        // one key back: it signs the handover, or its removal is not final
        let owed = |run: &Hash| still.iter().any(|(_, r)| *r == Some(*run)) || current.map_or(true, |(gen, _)| unneeded != Some(gen));
        let handover = settled.iter().rev().nth(1).map(|(_, run)| *run).filter(owed);
        let vote = match init.as_ref().filter(|(_, i)| i.gen > newest) {
            // the key before it comes first
            _ if newest > current.map_or(0, |(gen, _)| gen) => None,
            Some((id, i)) if self.dao_settled(*id) => Some(Some(Vote { init: *id, gen: i.gen })),
            Some(_) => None,
            None => Some(None),
        };
        let dropped = match &vote {
            Some(Some(v)) if given_up => Some(v.gen),
            // the next key is here, and only the vote before it is final
            _ => {
                let lost = still.iter().filter(|(r, _)| r.given_up.is_some_and(|vote| self.dao_settled(vote)));
                lost.filter_map(|(_, run)| keys.iter().find(|(_, k, _)| Some(*k) == *run)).map(|(gen, ..)| gen.saturating_add(1)).max()
            }
        };
        Facts { past: Past { current, handover }, keys: settled, vote, dropped }
    }

    /// The keys whose removal is not final: their shares stay, and sign
    /// nothing.
    fn dao_removed(&self) -> impl Iterator<Item = &RemovedKey> {
        self.chain.diplomacy.removed.iter().filter(|r| !self.dao_settled(r.by))
    }

    /// The chain names `key` as this DAO's, or may again.
    pub(super) fn dao_is_ours(&self, key: &str) -> bool {
        let named = |r: &RemovedKey| serde_json::from_value(r.entry.1.clone()).is_ok_and(|op| matches!(op, DiplomacyOp::KeySet(k) if k.key() == key));
        self.dip_group().own_keys.contains(key) || self.dao_removed().any(named)
    }

    fn dao_names(&self, run: &Hash) -> bool {
        self.chain.diplomacy.group.iter().any(|(_, p)| self.dao_entry_run(p).as_ref() == Some(run))
    }

    fn dao_entry_run(&self, p: &serde_json::Value) -> Option<Hash> {
        match serde_json::from_value(p.clone()) {
            Ok(DiplomacyOp::KeySet(k)) => self.dao_run_of(&k),
            _ => None,
        }
    }

    /// The DAO's key was given up, and no final block names another.
    pub(super) fn dao_given_up(&self) -> bool {
        is_compromised(&self.chain.diplomacy.group) || self.dao_removed().any(|r| r.given_up.is_some())
    }

    /// It was, and no branch choice takes that back.
    pub(super) fn dao_given_up_for_good(&self) -> bool {
        let group = &self.chain.diplomacy.group;
        is_compromised(group) && key_init_of(group).is_some_and(|(id, _)| self.dao_settled(id))
    }

    /// The block an irreversible step of the DAO key waits for: its record's,
    /// or that of the vote that gives a key up.
    pub(crate) fn dao_key_waiting(&self) -> Option<(u64, u64)> {
        let group = &self.chain.diplomacy.group;
        let told = &self.dao.open.as_ref()?.told;
        let id = if is_compromised(group) {
            key_init_of(group).filter(|(id, _)| told.vote.flatten().map(|v| v.init) != Some(*id))?.0
        } else {
            let gen = key_of(group)?.gen;
            let record = group.iter().rfind(|(_, p)| is_key_set(p)).filter(|_| told.current.map_or(true, |(g, _)| g < gen));
            record.map(|(id, _)| *id).or_else(|| self.dao_removed().next().map(|r| r.by))?
        };
        match self.applied_at(id) {
            AppliedAt::Held(h) if !self.is_final(h) => Some((id, h)),
            _ => None,
        }
    }

    /// This chain may lack a block. A claim is no proof: m seats cannot all lie,
    /// and for fewer this seat waits only so long at each height of its own.
    /// Each has its own time, or a false claim made early would use up that of
    /// a true one.
    pub(super) fn dao_behind(&self) -> bool {
        let m = self.replica.as_ref().map_or(1, |r| usize::from(r.rule_m));
        let head = self.chain.head.as_ref().map_or(0, |h| h.height);
        let (at, claims) = &self.dao.claimed;
        let since = |seat: &String| claims.get(seat).filter(|_| *at == head);
        let counts = |seat| since(seat).map_or(true, |since| self.dao_running() < since.saturating_add(CLAIM_SECS));
        self.peers_ahead().count() >= m || self.peers_ahead().any(counts)
    }

    /// A relay was there within [`AWAY_SECS`].
    pub(super) fn dao_in_touch(&self) -> bool {
        self.dao.level.hears_at.is_some_and(|at| self.presence_now() <= at.saturating_add(AWAY_SECS))
    }

    /// No signature stands on a chain that may change.
    pub(super) fn dao_chain_waits(&self) -> bool {
        !self.dao.level.known || self.dao_behind() || self.heal_open()
    }

    /// Why [`Self::dao_chain_waits`].
    pub(super) fn dao_chain_wait(&self) -> Option<WaitView> {
        let level = &self.dao.level;
        if !level.known {
            if !self.dao_hears() {
                return Some(wait(WaitReason::Relay, Vec::new(), None));
            }
            let me = self.member();
            let (online, off): (Vec<_>, Vec<_>) = self.roster().into_iter().filter(|m| *m != me).partition(|m| self.member_online(m));
            let few = online.len() < self.threshold().min(online.len() + off.len());
            let silent = online.into_iter().filter(|m| !self.dao_told_head(m));
            let seats = silent.chain(off.into_iter().filter(|_| few)).collect();
            let left = LEVEL_SECS.saturating_sub(level.secs).max(ROUND_SECS.saturating_sub(level.unbroken));
            return Some(wait(WaitReason::Heads, seats, Some(left)));
        }
        if self.dao_behind() {
            return Some(wait(WaitReason::Behind, self.peers_ahead().cloned().collect(), None));
        }
        self.heal_open().then(|| wait(WaitReason::Fork, self.chain.diverged.keys().cloned().collect(), None))
    }

    /// The vote whose key is not on the chain yet.
    pub(super) fn dao_open_vote(&self) -> Option<u64> {
        let group = &self.chain.diplomacy.group;
        let gen = key_of(group).map_or(0, |k| k.gen);
        key_init_of(group).filter(|(_, i)| i.gen > gen).map(|(id, _)| id)
    }

    /// What the run of `vote` waits for.
    pub(super) fn dao_run_wait(&self, vote: u64) -> Option<WaitView> {
        let o = self.dao.open.as_ref()?;
        if o.told.vote.flatten().map(|v| v.init) != Some(vote) {
            return self.dao_behind().then(|| wait(WaitReason::Behind, self.peers_ahead().cloned().collect(), None));
        }
        let (seats, start) = o.runs.waits(self.dao_running(), self.dao.heard)?;
        if !self.dao_hears() {
            return Some(wait(WaitReason::Relay, Vec::new(), None));
        }
        let names = seats.iter().filter_map(|s| o.table.get(usize::from(*s).checked_sub(1)?)).map(|r| r.member.clone()).collect();
        Some(match start {
            Some(secs) => wait(WaitReason::KeyStart, names, secs),
            None => wait(WaitReason::KeySeats, names, None),
        })
    }

    /// The window reads again when a wait or the comparison changes; of a wait's
    /// time only the minutes.
    fn dao_tell_waits(&mut self) {
        let waits = self.dip_waits().into_iter().map(|w| (w.why, w.seats, w.secs.map(|s| s.div_ceil(60)))).collect();
        let checked = self.dip_checked();
        if self.dao.waits != waits || self.dao.checked != checked {
            (self.dao.waits, self.dao.checked) = (waits, checked);
            self.emit_session(crate::SessionScope::Full);
        }
    }

    /// This seat has heard since its start where `member`'s chain stands.
    fn dao_told_head(&self, member: &str) -> bool {
        self.chain.peer_head_n.get(member).is_some_and(|n| *n > self.dao.level.heads)
    }

    fn dao_level(&mut self, now: u64) {
        let (wall, hears, reports) = (self.presence_now(), self.dao_hears(), self.chain.head_reports);
        let level = &mut self.dao.level;
        if hears {
            if level.hears_at.map_or(true, |at| wall > at.saturating_add(AWAY_SECS)) {
                // at the start all that was heard since the workspace opened counts
                let heads = level.hears_at.map_or(0, |_| reports);
                let away = level.hears_at.is_some();
                *level = Level { heads, secs: level.secs, ..Level::default() };
                if let Some(o) = self.dip.ext.open.as_mut().filter(|_| away) {
                    o.forget_heard();
                }
            }
            let more = level.beat.map_or(0, |at| now.saturating_sub(at));
            level.secs = level.secs.saturating_add(more);
            level.unbroken = level.unbroken.saturating_add(more);
            level.hears_at = Some(wall);
        }
        level.beat = hears.then_some(now);
        if level.known {
            return;
        }
        let me = self.member();
        let others: Vec<String> = self.dip_online().into_iter().filter(|m| *m != me).collect();
        // m of them cannot all lie or be behind
        let enough = others.len() >= self.threshold().min(self.roster().len().saturating_sub(1));
        let waited = self.dao.level.secs >= LEVEL_SECS && self.dao.level.unbroken >= ROUND_SECS;
        self.dao.level.known = enough && others.iter().all(|m| self.dao_told_head(m)) || waited;
    }

    /// The chain's newest generation, if the store has seen a newer key final:
    /// the members chose a branch without that.
    fn dao_displaced(&self, used: u32) -> Option<u32> {
        let newest = key_of(&self.chain.diplomacy.group).map_or(0, |k| k.gen);
        (used > newest).then_some(newest)
    }

    /// What keeps this seat out of the next key until its member acts.
    pub(super) fn dao_key_trouble(&self) -> Option<KeyTrouble> {
        let o = self.dao.open.as_ref()?;
        if !self.chain_behind() && self.dao_displaced(o.runs.used()).is_some() {
            return Some(KeyTrouble::Displaced);
        }
        o.runs.is_full().then_some(KeyTrouble::NoRoom)
    }

    /// Who can sign with the current key.
    pub(super) fn dao_key_shares(&self) -> Option<KeyShares> {
        let (gen, _) = self.dao.key()?;
        let needed = key_set_of(&self.chain.diplomacy.group, gen)?.dao.len();
        let said = super::book::held_last(self.dip.ext.open.as_ref()?);
        let (me, own) = (self.member(), self.dao.held_gen() >= gen);
        let others = self.roster().into_iter().filter(|m| *m != me && said.get(m.as_str()).is_some_and(|g| *g >= gen));
        Some(KeyShares { own, known: others.count() + usize::from(own), needed })
    }

    /// How far the open vote's key is.
    pub(super) fn dao_key_run(&self) -> Option<KeyRunView> {
        let o = self.dao.open.as_ref()?;
        let p = o.runs.progress()?;
        let names = |seats: &[u16]| {
            let row = |s: &u16| o.table.get(usize::from(*s).checked_sub(1)?);
            seats.iter().filter_map(row).map(|r| r.member.to_string()).collect()
        };
        let failed = p.failed.and_then(|(why, seats)| Some(KeyRunFailure { why: fault(why)?, seats: names(&seats) }));
        let of = |v: &serde_json::Value| v.get("op").and_then(serde_json::Value::as_str) == Some("key_set") && v.get("gen") == Some(&p.gen.into());
        let open = self.proposals.iter().filter(|(_, v)| v.surface == Surface::Diplomacy && v.state == ProposalState::Proposed && of(&v.payload));
        let vote = open.map(|(id, _)| *id).min();
        Some(KeyRunView { gen: p.gen, joined: names(&p.joined), attested: names(&p.attested), vote, failed, stuck: p.stuck })
    }

    /// [`molt_core::Command::DiplomacyKeyRestart`]. A share goes only where no
    /// later block can make its key final: another vote is, or the members
    /// chose a branch without it.
    pub(crate) fn cmd_diplomacy_key_restart(&mut self, confirm: bool) -> Result<Reply, MoltError> {
        self.dip_require()?;
        let behind = || refused(DiplomacyRefusal::StoreBehind);
        if self.chain_behind() || self.effects_fork_open(&self.fire_wait()) {
            return Err(behind());
        }
        let handle = self.active.as_ref().map(|a| a.handle.clone()).ok_or_else(behind)?;
        let keys = handle.load_dao_keys_blocking().map_err(|e| MoltError::Engine(e.to_string()))?;
        let vote = self.dao_facts(&|_, _| false, None).vote.flatten();
        let old = |s: &&molt_storage::DaoSlot| {
            !s.is_final && vote.zip(vote_of(&s.bytes)).is_some_and(|(now, then)| now.init != then.init)
        };
        let over: Vec<Hash> = keys.slots.iter().filter(old).map(|s| s.run).collect();
        let newest = self.dao_displaced(keys.floor);
        if over.is_empty() && newest.is_none() {
            return Err(refused(DiplomacyRefusal::NoChange));
        }
        if !confirm {
            return Err(refused(DiplomacyRefusal::ConfirmRestart));
        }
        let ended = over.len();
        handle.restart_dao_keys_blocking(over, newest).map_err(|e| MoltError::Engine(e.to_string()))?;
        tracing::warn!(ended, displaced = newest.is_some(), "dao_key=restarted");
        // read again from the disk on the next beat
        (self.dao.open, self.dao.retry_at) = (None, 0);
        Ok(Reply::Ack)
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

    /// The DAO's key is known, or the next beats read it.
    pub(super) fn dao_key_may_come(&self) -> bool {
        self.dao.key.is_some() || self.dao.open.is_none() && !self.dao.unread && self.identity_sk.is_some()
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
        let newest = self.dao_facts(&|_, _| false, None).past.current.map_or(0, |(gen, _)| gen);
        let keys = match load(&active.handle, newest) {
            Ok(keys) => keys,
            Err(e) => {
                tracing::warn!(error = %e, "dao_key_store=unavailable");
                self.dao.unread = true;
                self.dao.retry_at = now.saturating_add(RETRY_SECS);
                return;
            }
        };
        self.dao.unread = false;
        let held: BTreeMap<u32, Hash> = keys.slots.iter().filter(|s| s.is_final).map(|s| (s.generation, s.run)).collect();
        let facts = self.dao_facts(&|gen, run| held.get(&gen) == Some(run), None);
        let m = self.replica.as_ref().map_or(0, |r| r.rule_m);
        let seats: Vec<MemberId> = table.iter().map(|r| r.member.clone()).collect();
        let mut runs = KeyRuns::new(me, n);
        let t = molt_core::diplomacy::threshold(m);
        let few = u8::try_from(n).is_ok_and(|n| super::key_fits(t, n));
        runs.set_fits(few && record_fits(t, &seats, self.lock_enabled()));
        let pins = Pins::new(&keys);
        // a loss alone sets both alike
        let (lost_up_to, displaced) = (keys.silent, keys.lost_to > keys.silent && keys.lost_to > newest);
        let Some(todo) = self.dao_env(&table, now, |env| runs.open(keys, facts.past, env)) else { return };
        #[cfg(test)]
        {
            self.dao.opened += 1;
        }
        self.dao.open = Some(Box::new(Open {
            table,
            runs,
            pins,
            signer: Signer::new(me, n),
            wanted: BTreeSet::new(),
            signing: VecDeque::new(),
            told: Told { current: facts.past.current, vote: None },
            shares: BTreeMap::new(),
            finals: held,
            todo: todo.into(),
            tx: VecDeque::new(),
            seen: (0, BTreeMap::new()),
            lost_up_to,
            displaced,
            stale: false,
        }));
    }

    /// Runs `f` on the open part with the state beside it.
    fn with_dao(&mut self, f: impl FnOnce(&mut Self, &mut Open)) {
        let Some(mut o) = self.dao.open.take() else { return };
        f(self, &mut o);
        if o.stale {
            self.dao.retry_at = self.dao_running().saturating_add(RETRY_SECS);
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

    /// No wait starts over and no nonce lives longer when the clock is set.
    fn dao_running(&self) -> u64 {
        #[cfg(test)]
        return self.dip_running() + self.dao.ahead;
        #[cfg(not(test))]
        self.dip_running()
    }

    /// Count the time on a relay. Stored messages still coming in do not
    /// count, but a relay that never ends them holds nothing up for good.
    fn dao_listen(&mut self, now: u64) {
        let (hears, cuts) = self.dao_reception();
        let reads = self.dao_reads_stored();
        let d = &mut self.dao;
        let listener = self.group_net.as_ref().map(|g| std::sync::Arc::downgrade(&g._wakeup)).unwrap_or_default();
        if !listener.ptr_eq(&d.listener) || d.interruptions != cuts {
            d.listener = listener;
            d.interruptions = cuts;
            (d.up_since, d.heard.since, d.endless) = (None, None, false);
        }
        d.endless &= hears && reads;
        if !hears {
            (d.up_since, d.heard.since) = (None, None);
            return;
        }
        let step = d.up_since.map_or(0, |_| now.saturating_sub(d.heard_at));
        let up = *d.up_since.get_or_insert(now);
        d.heard_at = now;
        if reads && !d.endless {
            d.reading += step;
            d.endless = d.reading >= READ_SECS;
            d.heard.since = d.endless.then_some(up);
            if d.endless {
                d.heard.secs += std::mem::take(&mut d.reading);
            }
            return;
        }
        if d.heard.since.is_some() {
            d.heard.secs += step;
        }
        d.heard.since.get_or_insert(now);
    }

    /// The DAO key's beat.
    pub(crate) fn dao_tick(&mut self) {
        let now = self.dao_running();
        self.dao_listen(now);
        self.dao_level(now);
        let head = self.chain.head.as_ref().map_or(0, |h| h.height);
        let ahead: Vec<String> = self.peers_ahead().cloned().collect();
        if self.dao.claimed.0 != head {
            self.dao.claimed = (head, BTreeMap::new());
        }
        for seat in ahead {
            self.dao.claimed.1.entry(seat).or_insert(now);
        }
        self.dao_list();
        if !self.diplomacy_enabled() {
            // a displaced enabling vote; the file stays for its return
            (self.dao.open, self.dao.key) = (None, None);
            self.dao.waits.clear();
            self.dao.checked = StateCheck::Unknown;
            return;
        }
        self.dao_open(now);
        let unneeded = self.dao_unneeded();
        self.with_dao(|st, o| {
            st.dao_follow(o, now, unneeded);
            if !o.stale {
                st.dao_match(o);
                st.dao_step(o, now, |runs, env| runs.tick(env));
                st.dao_sign_tick(o, now);
                st.dao_send(o);
            }
        });
        self.dao_tell_waits();
    }

    /// The Open list says whether a share goes with the workspace.
    fn dao_list(&mut self) {
        let has = self.diplomacy_enabled() && !signing_keys(&self.chain.diplomacy.group).is_empty();
        let Some(a) = self.active.as_mut().filter(|_| self.chain.head.is_some()) else { return };
        if a.prefs.dao_key != has {
            a.prefs.dao_key = has;
            a.handle.set_prefs(a.prefs.clone());
        }
        let id = &a.id;
        if let Some(w) = self.session.workspaces.iter_mut().find(|w| w.id == *id && w.dao_key != has) {
            w.dao_key = has;
            self.emit_session(crate::SessionScope::Full);
        }
    }

    /// The current key, once the one before it has no partner left to tell. A
    /// share is gone for good, so this seat's own view is not enough: enough
    /// others must have listed what they hold since it came to that view.
    fn dao_unneeded(&mut self) -> Option<u32> {
        self.dip_note_key();
        let gen = self.dao.key().map(|(gen, _)| gen)?;
        if self.dip_owes_handover(gen) {
            self.dao.unneeded = None;
            return None;
        }
        let o = self.dip.ext.open.as_ref()?;
        if self.dao.unneeded.as_ref().map(|(g, _)| *g) != Some(gen) {
            self.dao.unneeded = Some((gen, o.sync.tops()));
        }
        let (_, since) = self.dao.unneeded.as_ref()?;
        (self.dip_checked() == StateCheck::Done && self.ext_compared_since(o, since) == Some(true)).then_some(gen)
    }

    /// Tells the runs what became final since.
    fn dao_follow(&mut self, o: &mut Open, now: u64, unneeded: Option<u32>) {
        let facts = self.dao_facts(&|gen, run| {
            o.told.current == Some((gen, *run)) || o.shares.get(&gen).is_some_and(|s| s.run == *run)
        }, unneeded);
        let current = facts.past.current;
        let stands = |(gen, run): (u32, Hash)| current.is_some_and(|(g, r)| g > gen || (g, r) == (gen, run));
        if !o.told.current.map_or(true, stands) {
            // a human chose another branch
            tracing::warn!("dao_key=displaced");
            o.stale = true;
            self.dao.key = None;
            return;
        }
        if self.dao.key().map(|(gen, _)| gen) != current.map(|(gen, _)| gen) || self.dao_removed().next().is_some() {
            self.dao.key = current.and_then(|(gen, _)| {
                let set = key_set_of(&self.chain.diplomacy.group, gen)?;
                Some((gen, set.key().to_string()))
            });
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
        let behind = self.dao_behind();
        if let Some(vote) = facts.vote.filter(|v| !behind && Some(*v) != o.told.vote) {
            o.told.vote = Some(vote);
            self.dao_step(o, now, |runs, env| runs.vote(vote, env));
        }
        let kept: Vec<Hash> = self.dao_removed().filter_map(|r| self.dao_entry_run(&r.entry.1)).chain(facts.past.handover).collect();
        let over = |gen: u32, run: &Hash| {
            facts.dropped.is_some_and(|d| gen < d) || current.is_some_and(|(g, r)| gen <= g && *run != r) && !kept.contains(run)
        };
        let gone: Vec<(u32, Hash)> = o.finals.iter().filter(|(gen, run)| over(**gen, run)).map(|(g, r)| (*g, *r)).collect();
        for (gen, run) in gone {
            o.finals.remove(&gen);
            // else this seat alone found that no partner needs it
            if facts.dropped.is_some_and(|d| gen < d) || !self.dao_names(&run) {
                self.dao.dropped.insert(gen);
            }
            o.shares.remove(&gen);
            o.runs.ended(&run);
            o.signer.set_key(gen, None);
            tracing::info!(gen, "dao_key_share=dropped");
            o.todo.push_back(Out::End { run, given_up: true });
        }
    }

    /// A share signs once the final record names the transcript it was stored
    /// under.
    fn dao_match(&self, o: &mut Open) {
        for run in self.dao_removed().filter_map(|r| self.dao_entry_run(&r.entry.1)) {
            if let Some((gen, share)) = o.shares.iter_mut().find(|(_, s)| s.run == run && s.usable()) {
                share.fits = None;
                o.signer.set_key(*gen, None);
            }
        }
        for (gen, share) in o.shares.iter_mut().filter(|(_, s)| s.fits.is_none()) {
            let record = key_set_of(&self.chain.diplomacy.group, *gen);
            // an open fork may show another key here
            let Some(record) = record.filter(|r| self.dao_run_of(r) == Some(share.run)) else { continue };
            let same = matches!(share.stage, DaoStage::Held(t) if hex::encode(t) == record.transcript);
            share.fits = Some(same);
            if same {
                o.signer.set_key(*gen, KeyShare::decode(&share.key.encode()).ok());
            } else {
                tracing::error!(gen, "dao_key_share=other_transcript");
            }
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
                    let more = self.dao_env(&o.table, now, |env| o.runs.stored(op, env));
                    o.todo.extend(more.into_iter().flatten());
                }
                Out::End { .. } => {
                    if let Some(oldest) = o.finals.keys().next() {
                        o.pins.keep_from(*oldest);
                    }
                }
                Out::Send(frame) => o.queue(frame),
                Out::Propose(record) => self.dao_propose(record),
                Out::Key { gen, run, stage, share: key } => {
                    tracing::info!(gen, "dao_key_share=held");
                    if let Some(old) = o.finals.insert(gen, run).filter(|old| *old != run) {
                        o.todo.push_back(Out::End { run: old, given_up: true });
                    }
                    o.shares.insert(gen, Share { run, stage, key, fits: None });
                    self.dao_match(o);
                }
                Out::Note(note) => {
                    let name = |s: &u16| Some(o.table.get(usize::from(*s).checked_sub(1)?)?.member.as_str());
                    let seats: Vec<&str> = note.seats.iter().filter_map(name).collect();
                    tracing::warn!(run = %hex::encode(&note.run[..4]), why = %note.why, seats = %seats.join(","), "dao_key_run");
                }
            }
        }
    }

    /// The signer takes a step, and what it asks for is carried out.
    fn dao_sign_step(&mut self, o: &mut Open, now: u64, f: impl FnOnce(&mut Signer, &SignEnv<'_>) -> Vec<SignOut>) {
        let outs = self.dao_sign_env(o, now, f);
        o.signing.extend(outs);
        self.dao_sign_carry(o, now);
    }

    fn dao_sign_env<T>(&self, o: &mut Open, now: u64, f: impl FnOnce(&mut Signer, &SignEnv<'_>) -> T) -> T {
        let (table, pins) = (&o.table, &o.pins);
        let waits = self.dao_chain_waits();
        let store = self.dip.ext.open.as_ref();
        let held = store.map(|s| super::book::held_last(s)).unwrap_or_default();
        let holds = |member: &str, gen: u32| held.get(member).is_some_and(|h| *h >= gen);
        let present = |gen: u32| {
            let here = table.iter().zip(1_u16..).filter(|(r, _)| self.member_online(&r.member) && holds(&r.member, gen));
            here.map(|(_, seat)| seat).collect()
        };
        let wall = self.presence_now();
        let silence = |seat: u16| {
            let row = usize::from(seat).checked_sub(1).and_then(|i| table.get(i));
            row.map_or(u64::MAX, |r| wall.saturating_sub(self.member_last_seen(&r.member)))
        };
        let able = |seat: u16| usize::from(seat).checked_sub(1).and_then(|i| table.get(i)).is_some_and(|r| self.dip_able(&r.member));
        f(&mut o.signer, &SignEnv {
            now,
            statement: &|s| self.dip_truth(s, self.presence_now()).filter(|_| !waits),
            pinned: &|s, newest| pins.look(s, newest),
            present: &present,
            silence: &silence,
            able: &able,
            random: &random,
        })
    }

    /// Asks the signer for what is due, and drops what no longer is.
    fn dao_sign_tick(&mut self, o: &mut Open, now: u64) {
        if self.dip_mute() {
            o.signer.drop_sessions();
        }
        let due: BTreeSet<_> = self.dip_wants(self.presence_now()).into_iter().collect();
        for (s, gen) in o.wanted.difference(&due) {
            o.signer.done(*s, *gen);
        }
        o.wanted.retain(|w| due.contains(w));
        let room = JOBS_MAX.saturating_sub(o.wanted.len());
        let new: Vec<_> = due.difference(&o.wanted).take(room).copied().collect();
        for (s, gen) in new {
            o.wanted.insert((s, gen));
            self.dao_sign_step(o, now, |signer, env| signer.want(s, gen, env));
        }
        self.dao_sign_step(o, now, |signer, env| signer.tick(env));
    }

    /// In order, as [`Self::dao_carry`].
    fn dao_sign_carry(&mut self, o: &mut Open, now: u64) {
        while let Some(out) = o.signing.pop_front() {
            match out {
                SignOut::Send(frame) => o.queue(frame),
                SignOut::Pin { op, statement, newest, digest } => {
                    let Some(handle) = self.active.as_ref().map(|a| a.handle.clone()) else { return };
                    let pin = DaoPin { reference: statement.reference, generation: newest, digest };
                    match handle.pin_dao_statement_blocking(pin) {
                        Ok(()) => {
                            o.pins.add(&statement, newest, digest);
                            let more = self.dao_sign_env(o, now, |signer, env| signer.pinned(op, true, env));
                            o.signing.extend(more);
                        }
                        Err(StorageError::Busy(_)) => {
                            o.signing.push_front(SignOut::Pin { op, statement, newest, digest });
                            return;
                        }
                        Err(e) => {
                            tracing::error!(error = %e, "dao_statement=not_pinned");
                            o.stale = true;
                            return;
                        }
                    }
                }
                SignOut::Signed { statement, gen, message, signature } => {
                    // whatever is not stored is due again on the next beat
                    o.wanted.remove(&(statement, gen));
                    self.dao_signed(gen, &message, hex::encode(signature.as_bytes()));
                }
                SignOut::Late { seat } => {
                    let name = usize::from(seat).checked_sub(1).and_then(|i| o.table.get(i)).map_or("", |r| r.member.as_str());
                    tracing::info!(seat = %name, "dao_signing=late");
                }
                SignOut::Fault { seat, why } => {
                    let name = usize::from(seat).checked_sub(1).and_then(|i| o.table.get(i)).map_or("", |r| r.member.as_str());
                    tracing::warn!(seat = %name, %why, "dao_signing=seat_left_out");
                }
            }
        }
    }

    fn dao_signed(&mut self, gen: u32, message: &[u8], sig: String) {
        let Some(key) = self.dip_signing_keys().into_iter().find(|(g, _)| *g == gen).map(|(_, k)| k) else { return };
        let Ok(said) = DaoStatement::from_bytes(message) else { return };
        let record = match said.said() {
            Said::Receipt { digest } => DipRecord::Receipt(Receipt { digest: digest.clone(), side: Side::Ours, sig }),
            _ => DipRecord::Statement(DipStatement { stmt: hex::encode(message), key, sig }),
        };
        match self.ext_put::<Diplomacy>(vec![record]) {
            Ok(()) => tracing::info!(gen, "dao_statement=signed"),
            Err(e) => tracing::warn!(gen, error = %e, "dao_statement=not_stored"),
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

    pub(super) fn dao_hears(&self) -> bool {
        self.dao_reception().0
    }

    fn dao_reception(&self) -> (bool, u64) {
        #[cfg(test)]
        if self.dao.sent.is_some() {
            return (!self.dao.deaf, 0);
        }
        let Some(g) = &self.group_net else { return (false, 0) };
        let h = g.health.borrow();
        let (up, cuts) = g.handle.reception();
        (h.subscribed && h.deaf.is_none() && (up || cuts == 0), cuts)
    }

    /// Stored messages are still coming in: what the peers told is not read.
    fn dao_reads_stored(&self) -> bool {
        self.group_net.as_ref().is_some_and(|g| {
            let h = g.health.borrow();
            h.catching_up || h.replaying
        })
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

    /// A frame of the DAO key landed. The sender is the MLS sender, `at` when it
    /// says it sent it.
    pub(crate) fn cmd_net_dip_frame(&mut self, from: &str, body: &[u8], at: u64) -> Result<Reply, MoltError> {
        if !self.diplomacy_enabled() || from == self.member() {
            return Ok(Reply::Ack);
        }
        let now = self.dao_running();
        self.with_dao(|st, o| {
            let seat = o.table.iter().position(|r| r.member == from).and_then(|i| u16::try_from(i + 1).ok());
            let Some(seat) = seat.filter(|s| o.admits(*s, now)) else { return };
            match DipFrame::from_frame(body) {
                Ok(frame @ (DipFrame::Ask(_) | DipFrame::Commit(_) | DipFrame::Package(_) | DipFrame::Share(_))) => {
                    st.dao_sign_step(o, now, |signer, env| signer.frame(seat, frame, at, env));
                }
                Ok(frame) => st.dao_step(o, now, |runs, env| runs.frame(seat, frame, env)),
                Err(e) => tracing::debug!(%from, error = %e, "dao_key_frame=dropped"),
            }
        });
        Ok(Reply::Ack)
    }
}

#[cfg(test)]
impl State {
    /// The store is not to be had, as after a write that failed.
    pub(super) fn dao_shut(&mut self) {
        (self.dao.open, self.dao.retry_at) = (None, u64::MAX);
    }

    /// A step waits for a busy store.
    pub(super) fn dao_jam(&mut self) {
        self.dao.open.as_mut().expect("open").todo.push_back(Out::End { run: [9; 32], given_up: true });
    }

    pub(super) fn dao_is_open(&self) -> bool {
        self.dao.open.is_some()
    }

    pub(super) fn dao_heard(&self) -> Option<u64> {
        self.dao.heard.since
    }

    /// The `n`th of the frames of `len` bytes this seat says for a test.
    pub(super) fn dao_say(&mut self, n: u8, len: usize) {
        let o = self.dao.open.as_mut().expect("open");
        o.queue(DipFrame::Round1([n; 32], vec![0; len]));
    }

    /// Runs this seat is in, and steps that wait for the store.
    pub(super) fn dao_shape(&self) -> (usize, usize) {
        self.dao.open.as_ref().map_or((0, 0), |o| (usize::from(o.runs.current().is_some()), o.todo.len()))
    }

    pub(super) fn dao_shares(&self) -> Vec<KeyShare> {
        let copy = |k: &KeyShare| KeyShare::decode(&k.encode()).expect("a share");
        self.dao.open.iter().flat_map(|o| o.shares.values().filter(|s| s.usable()).map(|s| copy(&s.key))).collect()
    }
}
