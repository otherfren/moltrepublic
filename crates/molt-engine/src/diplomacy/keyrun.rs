// SPDX-License-Identifier: GPL-3.0-or-later

//! One seat's side of making a DAO key (`molt_daokey::dkg`), without I/O: it
//! takes frames, stored steps and the time, and gives back what to send, store
//! and put up. All n seats take part, over days, never needing to meet.
//!
//! **Which run:** of all runs known and not closed, the one with the lowest
//! starter, then the lowest nonce. A seat drops its run for a better one, seed
//! included, unless it has attested: then it keeps the share beside it until a
//! key of the generation is final. A run that cannot finish is closed; every
//! seat repeats what is closed, so all meet in the next one.
//!
//! **Which nonce:** it hashes the challenges of seats that lost their store. Such
//! a seat joins only a run that holds the challenge it drew since: that run
//! cannot be one it was in before.
//!
//! **What was said:** every seat repeats what it has of each other one. A seat
//! that is told of a step its disk does not know gives the run up.

use std::collections::{BTreeMap, BTreeSet};

use molt_core::diplomacy::DaoKeySet;
use molt_core::{put_bytes, put_count, MemberId, Surface};
use molt_daokey::dkg::{Dealing, Fixed, Held, Round1, Round2, Run, Stage, Unstored, VerifySeat};
use molt_daokey::rand_core::SeedableRng;
use molt_daokey::{DaoKeyError, KeyShare};
use molt_net::dip_frames::{DipFrame, KeyBeat, KeyStart, Seen, SeenRow, CLOSED_MAX, ROUND1_MAX};
use molt_storage::{dao_step_digest, DaoKeys, DaoSlot, DaoStage, DAO_SLOTS_MAX};
use sha2::{Digest, Sha256};
use zeroize::Zeroizing;

pub(crate) use molt_net::dip_frames::Hash;

/// Own frames and beats go out again this often.
const REPEAT_SECS: u64 = 3_600;
/// And at most this often when a peer shows that it lacks them.
const ANSWER_SECS: u64 = 30;
/// So many more beats in [`REPEAT_SECS`] for a seat that says its first round
/// again, as one does that was away.
const AGAIN_MAX: u8 = 4;
/// A seat read back at its first step gives the peers that are there this long
/// to tell it of a later one.
const REOPEN_SECS: u64 = 300;
/// The last of it in one piece: relays first hand over what came during a cut.
const AFTER_CUT_SECS: u64 = 60;
/// How often a better start may displace a run that still runs, or once per
/// seat: each may have started its own.
const FOLLOW_MAX: u16 = 6;
/// Runs of one generation a seat joins freely; then one per [`REPEAT_SECS`], and
/// none past the end, since the store never forgets one and refuses at 1024.
const RUNS_FREE: usize = 32;
const RUNS_MAX: usize = 512;
/// Position k waits k-1 of these before it starts a run or puts up a record.
const STEP_SECS: u64 = 60;
/// Runs known at once.
const STARTS_MAX: usize = 64;
/// Runs one seat may tell of until one closes.
const TOLD_MAX: u8 = 8;
/// Attested runs of one vote kept beside each other.
const KEPT_MAX: usize = 4;

const NONCE_TAG: &[u8] = b"molt-dao-dkg-nonce-v1";
const SEEN_TAG: &[u8] = b"molt-dao-dkg-seen-v1";
const SLOT_TAG: &[u8] = b"molt-dao-slot-v1";

/// The final `key_init` whose generation has no key yet.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Vote {
    pub(crate) init: u64,
    pub(crate) gen: u32,
}

/// The final keys of the chain, by the hash of their run.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct Past {
    /// The newest and its generation.
    pub(crate) current: Option<(u32, Hash)>,
    /// The one before, while it still has a handover to sign.
    pub(crate) handover: Option<Hash>,
}

/// The time on a relay.
#[derive(Clone, Copy, Default)]
pub(crate) struct Heard {
    /// Since when one is connected.
    pub(crate) since: Option<u64>,
    /// Seconds with one in all, cuts left out.
    pub(crate) secs: u64,
}

impl Heard {
    /// Seconds until the peers had their time to tell what the disk may have
    /// forgotten, counted from `at` of [`Heard::secs`].
    fn left(self, at: u64, now: u64) -> Option<u64> {
        let all = at.saturating_add(REOPEN_SECS).saturating_sub(self.secs);
        self.since.map(|s| all.max(s.saturating_add(AFTER_CUT_SECS).saturating_sub(now)))
    }
}

/// What the machine needs from the seat.
pub(crate) struct Env<'a> {
    pub(crate) now: u64,
    pub(crate) heard: Heard,
    /// `State::diplomacy_run`; `None` also while the chain cannot name it yet.
    pub(crate) run: &'a dyn Fn(Vote, Hash) -> Option<Run>,
    /// With this seat's roster key.
    pub(crate) sign: &'a dyn Fn(&[u8]) -> [u8; 64],
    pub(crate) verify: VerifySeat<'a>,
    /// From the operating system; `None` when it fails.
    pub(crate) random: &'a dyn Fn() -> Option<Zeroizing<Hash>>,
    /// A record of the run with this nonce is put up or on the chain.
    pub(crate) carded: &'a dyn Fn(&Hash) -> bool,
}

/// What to do next, in this order. A store that is busy is asked again with the
/// same call, and nothing behind it goes first.
pub(crate) enum Out {
    Send(DipFrame),
    /// `put_dao_step`, then [`KeyRuns::stored`].
    Store { op: u64, run: Hash, gen: u32, over: Option<Hash>, stage: DaoStage, bytes: Zeroizing<Vec<u8>> },
    /// `finish_dao_key`, then [`KeyRuns::stored`].
    Finish { op: u64, run: Hash, over: Option<Hash>, bytes: Zeroizing<Vec<u8>> },
    /// `end_dao_run`.
    End { run: Hash, given_up: bool },
    /// Put this record up, once `diplomacy_refusal` has nothing against it.
    Propose(DaoKeySet),
    /// This seat's share of a final key, and the stage it was stored at.
    Key { gen: u32, run: Hash, stage: DaoStage, share: Box<KeyShare> },
    Note(Note),
}

/// For this seat's log and pane; never sent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Note {
    pub(crate) run: Hash,
    pub(crate) why: Why,
    /// The seats at fault, as far as this seat can tell.
    pub(crate) seats: Vec<u16>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Why {
    TwoRound1,
    BadRound1,
    BadDeal,
    OtherTranscript,
    Void,
    Forgotten,
    Random,
    Unreadable,
    TooLarge,
    NewVote,
    NoShare,
    TooManyStarts,
    TooManyRuns,
    Unconfirmed,
    NoRoom,
    Used,
    Carded,
}

/// How far the key of a vote is, by seats.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Progress {
    pub(crate) gen: u32,
    pub(crate) joined: Vec<u16>,
    pub(crate) attested: Vec<u16>,
    pub(crate) failed: Option<Dead>,
    pub(crate) stuck: bool,
}

impl std::fmt::Display for Why {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::TwoRound1 => "two different first rounds",
            Self::BadRound1 => "bad first round",
            Self::BadDeal => "bad key share",
            Self::OtherTranscript => "seats disagree on the first round",
            Self::Void => "run void",
            Self::Forgotten => "peers know a step this seat does not",
            Self::Random => "no random numbers",
            Self::Unreadable => "stored step unreadable",
            Self::TooLarge => "too many seats for a key",
            Self::NewVote => "new vote needed",
            Self::NoShare => "no share of this key",
            Self::TooManyStarts => "too many new starts",
            Self::TooManyRuns => "too many runs of this key",
            Self::Unconfirmed => "store restored, open runs given up",
            Self::NoRoom => "too many shares held for a new run",
            Self::Used => "a key of this generation was final here",
            Self::Carded => "a finished key is up for a vote",
        })
    }
}

/// The run nonce a start stands for.
pub(crate) fn run_nonce(vote: Vote, start: &KeyStart) -> Hash {
    let mut pre = Vec::new();
    put_bytes(&mut pre, NONCE_TAG);
    pre.extend_from_slice(&vote.init.to_le_bytes());
    pre.extend_from_slice(&vote.gen.to_le_bytes());
    pre.extend_from_slice(&start.starter.to_le_bytes());
    put_bytes(&mut pre, &start.salt);
    put_count(&mut pre, start.fresh.len());
    for (seat, challenge) in &start.fresh {
        pre.extend_from_slice(&seat.to_le_bytes());
        put_bytes(&mut pre, challenge);
    }
    Sha256::digest(&pre).into()
}

/// Whether a block can carry the record of a `t`-of-`roster` key.
pub(crate) fn record_fits(t: u16, roster: &[MemberId], strict_order: bool) -> bool {
    let k = DaoKeySet {
        gen: u32::MAX,
        init: u64::MAX,
        run: "f".repeat(64),
        transcript: "f".repeat(64),
        dao: vec!["f".repeat(64); usize::from(t)],
        attest: vec!["f".repeat(128); roster.len()],
    };
    serde_json::to_value(molt_core::diplomacy::DiplomacyOp::KeySet(k))
        .is_ok_and(|p| crate::proposals::payload_fits_mode(Surface::Diplomacy, &p, roster, strict_order))
}

/// The runs that survive a rolled-back store: their transcript is fixed, so
/// they cannot deal under a second one.
pub(crate) fn runs_to_keep(keys: &DaoKeys) -> Vec<Hash> {
    let share = |s: &DaoSlot| Slot::decode(&s.bytes).is_some_and(|slot| Stage::stored_share(&slot.step).is_ok());
    let past = |s: &&DaoSlot| {
        s.is_final || matches!(stage_of(&s.bytes), Some(Stage::Fixed(_) | Stage::Held(_))) || share(s)
    };
    keys.slots.iter().filter(past).map(|s| s.run).collect()
}

/// The vote a stored step was made for.
pub(super) fn vote_of(slot: &[u8]) -> Option<Vote> {
    Slot::decode(slot).map(|s| s.vote)
}

/// The step in a slot of this machine.
pub(crate) fn stage_of(slot: &[u8]) -> Option<Stage> {
    Stage::decode(&Slot::decode(slot)?.step).ok()
}

/// `L(tag) le64(init) le32(gen) L(start) L(step) le32(k) k*(le16(seat) L(frame))`:
/// a step and the frames it has collected for the next.
struct Slot {
    vote: Vote,
    start: KeyStart,
    step: Zeroizing<Vec<u8>>,
    inbox: BTreeMap<u16, Vec<u8>>,
}

fn take<const N: usize>(r: &mut &[u8]) -> Option<[u8; N]> {
    let (head, rest) = r.split_first_chunk::<N>()?;
    *r = rest;
    Some(*head)
}

fn take_bytes<'a>(r: &mut &'a [u8]) -> Option<&'a [u8]> {
    let len = usize::try_from(u32::from_le_bytes(take(r)?)).ok()?;
    let (head, rest) = r.split_at_checked(len)?;
    *r = rest;
    Some(head)
}

impl Slot {
    fn encode(vote: Vote, start: &KeyStart, step: &[u8], inbox: &BTreeMap<u16, Vec<u8>>) -> Zeroizing<Vec<u8>> {
        let start = start.encode().unwrap_or_default();
        let frames: usize = inbox.values().map(|f| f.len() + 6).sum();
        // full size at once: growing would leave copies of the seed
        let mut out = Zeroizing::new(Vec::with_capacity(SLOT_TAG.len() + start.len() + step.len() + frames + 64));
        put_bytes(&mut out, SLOT_TAG);
        out.extend_from_slice(&vote.init.to_le_bytes());
        out.extend_from_slice(&vote.gen.to_le_bytes());
        put_bytes(&mut out, &start);
        put_bytes(&mut out, step);
        put_count(&mut out, inbox.len());
        for (seat, frame) in inbox {
            out.extend_from_slice(&seat.to_le_bytes());
            put_bytes(&mut out, frame);
        }
        out
    }

    fn decode(mut bytes: &[u8]) -> Option<Self> {
        let r = &mut bytes;
        if take_bytes(r)? != SLOT_TAG {
            return None;
        }
        let vote = Vote { init: u64::from_le_bytes(take(r)?), gen: u32::from_le_bytes(take(r)?) };
        let start = KeyStart::decode(take_bytes(r)?)?;
        let step = Zeroizing::new(take_bytes(r)?.to_vec());
        let mut inbox = BTreeMap::new();
        for _ in 0..u32::from_le_bytes(take(r)?) {
            inbox.insert(u16::from_le_bytes(take(r)?), take_bytes(r)?.to_vec());
        }
        r.is_empty().then_some(Self { vote, start, step, inbox })
    }
}

/// The same step under another vote.
#[cfg(test)]
pub(super) fn of_vote(slot: &[u8], init: u64) -> Zeroizing<Vec<u8>> {
    let s = Slot::decode(slot).expect("a slot");
    Slot::encode(Vote { init, ..s.vote }, &s.start, &s.step, &s.inbox)
}

/// The same step as a build would store it that computes other frames.
#[cfg(test)]
pub(super) fn other_seed(slot: &[u8]) -> Zeroizing<Vec<u8>> {
    let mut s = Slot::decode(slot).expect("a slot");
    let at = s.step.len() - 36 - 1;
    s.step[at] ^= 1;
    Slot::encode(s.vote, &s.start, &s.step, &s.inbox)
}

/// Where this seat stands in a run.
enum Step {
    /// The next step is being written.
    Writing,
    Dealing(Dealing),
    Fixed(Fixed),
    Held(Held),
    /// A write failed, so the disk may hold either step: read it again first.
    Resting,
}

/// What is being written.
enum Write {
    Dealing(Unstored<Dealing>),
    Fixed(Unstored<Fixed>),
    Held(Unstored<Held>),
    Frames,
    Key(Unstored<KeyShare>),
}

/// One run this seat is in.
struct Part {
    vote: Vote,
    start: KeyStart,
    nonce: Hash,
    run: Run,
    hash: Hash,
    step: Step,
    write: Option<(u64, Write)>,
    /// The slot as last written: its digest and stage. What the next write
    /// replaces.
    on_disk: Option<Hash>,
    stage: DaoStage,
    /// The stored step's bytes, to store its frames beside.
    bytes: Zeroizing<Vec<u8>>,
    /// The frames collected at this step, as they came.
    inbox: BTreeMap<u16, Vec<u8>>,
    unsaved: bool,
    round1: BTreeMap<u16, Round1>,
    round2: BTreeMap<u16, Round2>,
    attests: BTreeMap<u16, [u8; 64]>,
    /// Frames for a later step, one per seat.
    early_round1: BTreeMap<u16, Round1>,
    early_round2: BTreeMap<u16, Vec<u8>>,
    early_attests: BTreeMap<u16, Vec<u8>>,
    /// Read back at the first step, at so many [`Heard::secs`]: the peers may
    /// know of a later one.
    reopened: Option<u64>,
    told: BTreeSet<u16>,
    sent_at: Option<u64>,
    owes: bool,
    complete_at: Option<u64>,
    proposed_at: Option<u64>,
    is_final: bool,
    /// The share was written once, whatever a later write did.
    kept: bool,
    /// A fault of this attested run is in the log already.
    noted: bool,
}

pub(super) fn seen_hash(frame: &[u8]) -> [u8; 16] {
    let mut pre = Vec::new();
    put_bytes(&mut pre, SEEN_TAG);
    put_bytes(&mut pre, frame);
    let mut out = [0; 16];
    out.copy_from_slice(&Sha256::digest(&pre)[..16]);
    out
}

fn half(hash: &Hash) -> [u8; 16] {
    let mut out = [0; 16];
    out.copy_from_slice(&hash[..16]);
    out
}

fn listened(at: u64, env: &Env<'_>) -> bool {
    env.heard.left(at, env.now) == Some(0)
}

#[derive(Default)]
struct Answered {
    /// The hour began then, with a beat.
    at: Option<u64>,
    again: u8,
    /// Its first round may be a repeat after a restart.
    repeated: bool,
    /// It showed no transcript last.
    first_step: bool,
}

impl Answered {
    /// Whether to tell it now what this seat knows of it. Its beat and its
    /// frame come in any order.
    fn due(&mut self, now: u64) -> bool {
        if !self.first_step {
            self.repeated = false;
            return false;
        }
        if self.at.map_or(true, |at| now >= at.saturating_add(REPEAT_SECS)) {
            (self.at, self.again) = (Some(now), 0);
        } else if self.repeated && self.again < AGAIN_MAX {
            self.again += 1;
        } else {
            return false;
        }
        self.repeated = false;
        true
    }
}

/// Why a run is over.
type Dead = (Why, Vec<u16>);

impl Part {
    fn new(vote: Vote, start: KeyStart, nonce: Hash, run: Run) -> Self {
        Self {
            vote,
            start,
            nonce,
            hash: run.hash(),
            run,
            step: Step::Writing,
            write: None,
            on_disk: None,
            stage: DaoStage::Dealing,
            bytes: Zeroizing::default(),
            inbox: BTreeMap::new(),
            unsaved: false,
            round1: BTreeMap::new(),
            round2: BTreeMap::new(),
            attests: BTreeMap::new(),
            early_round1: BTreeMap::new(),
            early_round2: BTreeMap::new(),
            early_attests: BTreeMap::new(),
            reopened: None,
            told: BTreeSet::new(),
            sent_at: None,
            owes: false,
            complete_at: None,
            proposed_at: None,
            is_final: false,
            kept: false,
            noted: false,
        }
    }

    /// The share is on disk, or on its way there.
    fn attested(&self) -> bool {
        self.kept || matches!(self.step, Step::Held(_)) || matches!(self.write, Some((_, Write::Held(_) | Write::Key(_))))
    }

    fn others(&self) -> usize {
        usize::from(self.run.n()).saturating_sub(1)
    }

    fn round1s(&self) -> &BTreeMap<u16, Round1> {
        match &self.step {
            Step::Fixed(f) => f.round1s(),
            Step::Held(h) => h.round1s(),
            _ => &self.round1,
        }
    }

    fn own(&self) -> SeenRow {
        match &self.step {
            Step::Dealing(d) => SeenRow { round1: seen_hash(&d.round1()), ..SeenRow::default() },
            Step::Fixed(f) => {
                SeenRow { round1: seen_hash(&f.round1()), transcript: half(f.transcript()), attested: false }
            }
            Step::Held(h) => SeenRow { round1: seen_hash(&h.round1()), transcript: half(h.transcript()), attested: true },
            Step::Writing | Step::Resting => SeenRow::default(),
        }
    }

    fn seen(&self, me: u16) -> Seen {
        let own = self.own();
        let held = matches!(self.step, Step::Held(_));
        let row = |s: u16| {
            if s == me {
                return own;
            }
            SeenRow {
                round1: self.round1s().get(&s).map_or([0; 16], |f| seen_hash(&f.encode())),
                transcript: if held || self.round2.contains_key(&s) { own.transcript } else { [0; 16] },
                attested: self.attests.contains_key(&s),
            }
        };
        Seen { run: self.hash, rows: (1..=self.run.n()).map(row).collect() }
    }

    fn on_round1(&mut self, from: u16, bytes: &[u8], env: &Env<'_>) -> Option<Dead> {
        if matches!(self.step, Step::Resting) || bytes.len() > ROUND1_MAX {
            return None;
        }
        if let Some(old) = self.round1s().get(&from).or_else(|| self.early_round1.get(&from)) {
            if old.encode() == bytes || Round1::check(&self.run, from, bytes, env.verify).is_err() {
                return None;
            }
            return Some((Why::TwoRound1, vec![from]));
        }
        // Check now so a second frame cannot replace the first during the write.
        let check = || Round1::check(&self.run, from, bytes, env.verify).ok();
        if matches!(self.write, Some((_, Write::Dealing(_)))) {
            self.early_round1.insert(from, check()?);
        } else if matches!(self.step, Step::Dealing(_)) {
            self.round1.insert(from, check()?);
            self.keep(from, bytes);
        }
        None
    }

    fn keep(&mut self, from: u16, bytes: &[u8]) {
        self.inbox.insert(from, bytes.to_vec());
        self.unsaved = true;
    }

    fn on_round2(&mut self, from: u16, bytes: &[u8]) -> Option<Dead> {
        let fixed = match &self.step {
            Step::Fixed(f) if !self.round2.contains_key(&from) => f,
            Step::Writing | Step::Dealing(_) => {
                self.early_round2.insert(from, bytes.to_vec());
                return None;
            }
            _ => return None,
        };
        match fixed.check_round2(from, bytes) {
            Ok(frame) => {
                self.round2.insert(from, frame);
                self.keep(from, bytes);
                None
            }
            Err(DaoKeyError::OtherTranscript) => Some((Why::OtherTranscript, Vec::new())),
            Err(DaoKeyError::BadDeals(who)) => Some((Why::BadDeal, who)),
            Err(_) => None,
        }
    }

    fn on_attest(&mut self, from: u16, bytes: &[u8], env: &Env<'_>) {
        match &self.step {
            Step::Held(h) if !self.attests.contains_key(&from) => {
                if let Ok(sig) = h.check_attestation(from, bytes, env.verify) {
                    self.attests.insert(from, sig);
                    self.keep(from, bytes);
                }
            }
            Step::Held(_) | Step::Resting => {}
            _ => {
                self.early_attests.insert(from, bytes.to_vec());
            }
        }
    }

    /// What `from` has of this seat fits what this seat knows to have sent.
    fn on_row(&mut self, from: u16, row: SeenRow) -> Option<Dead> {
        if matches!(self.step, Step::Writing | Step::Resting) {
            return None;
        }
        self.told.insert(from);
        let own = self.own();
        let nothing = [0; 16];
        let differs = row.round1 != nothing && row.round1 != own.round1
            || row.transcript != nothing && row.transcript != own.transcript
            // over a fixed transcript the step comes out the same again
            || row.attested && own.transcript == nothing;
        if differs {
            return Some((Why::Forgotten, Vec::new()));
        }
        self.owes |= row != own;
        None
    }

    /// Takes the next step if everything for it is here.
    fn advance(&mut self, env: &Env<'_>, op: &mut u64, out: &mut Vec<Out>) -> Option<Dead> {
        if self.write.is_some() {
            return None;
        }
        let others = self.others();
        let heard = self.told.len() >= others;
        let settled = heard || self.reopened.map_or(true, |at| listened(at, env));
        let write = match std::mem::replace(&mut self.step, Step::Writing) {
            Step::Held(h) if self.is_final => {
                self.finish(h.finish(), op, out);
                return None;
            }
            Step::Dealing(d) if self.round1.len() == others && settled => match d.fix(&self.round1) {
                Ok(next) => {
                    self.bytes = Zeroizing::new(next.bytes().to_vec());
                    Write::Fixed(next)
                }
                Err(refused) => {
                    self.step = Step::Dealing(refused.state);
                    return Some(match refused.error {
                        DaoKeyError::BadRound1(seat) => (Why::BadRound1, vec![seat]),
                        _ => (Why::Void, Vec::new()),
                    });
                }
            },
            Step::Fixed(f) if self.round2.len() == others => match f.hold(&self.round2) {
                Ok(next) => {
                    self.bytes = Zeroizing::new(next.bytes().to_vec());
                    Write::Held(next)
                }
                Err(refused) => {
                    self.step = Step::Fixed(refused.state);
                    return Some(match refused.error {
                        DaoKeyError::BadDeals(who) => (Why::BadDeal, who),
                        _ => (Why::Void, Vec::new()),
                    });
                }
            },
            step => {
                self.step = step;
                if !std::mem::take(&mut self.unsaved) {
                    return None;
                }
                self.save(Write::Frames, op, out);
                return None;
            }
        };
        self.inbox.clear();
        self.unsaved = false;
        self.save(write, op, out);
        None
    }

    fn finish(&mut self, key: Unstored<KeyShare>, op: &mut u64, out: &mut Vec<Out>) {
        *op += 1;
        let bytes = Zeroizing::new(key.bytes().to_vec());
        out.push(Out::Finish { op: *op, run: self.hash, over: self.on_disk, bytes });
        self.write = Some((*op, Write::Key(key)));
    }

    fn save(&mut self, write: Write, op: &mut u64, out: &mut Vec<Out>) {
        *op += 1;
        self.kept |= matches!(write, Write::Held(_));
        match &write {
            Write::Fixed(next) => self.stage = DaoStage::Fixed(*next.transcript()),
            Write::Held(next) => self.stage = DaoStage::Held(*next.transcript()),
            _ => {}
        }
        let bytes = Slot::encode(self.vote, &self.start, &self.bytes, &self.inbox);
        let over = self.on_disk.replace(dao_step_digest(&bytes));
        out.push(Out::Store { op: *op, run: self.hash, gen: self.vote.gen, over, stage: self.stage, bytes });
        self.write = Some((*op, write));
    }

    fn frames(&self, env: &Env<'_>) -> Vec<DipFrame> {
        let (round1, round2) = match &self.step {
            Step::Dealing(d) => (d.round1(), None),
            Step::Fixed(f) => (f.round1(), f.round2().ok()),
            Step::Held(h) => (h.round1(), h.round2().ok()),
            Step::Writing | Step::Resting => return Vec::new(),
        };
        let mut out = vec![DipFrame::Round1(self.hash, round1)];
        out.extend(round2.map(|seals| DipFrame::Round2(self.hash, seals)));
        if let Step::Held(h) = &self.step {
            out.push(DipFrame::Attest(self.hash, h.attest(env.sign)));
        }
        out
    }

    fn record(&self, me: u16, env: &Env<'_>) -> Option<DaoKeySet> {
        let Step::Held(h) = &self.step else { return None };
        let message = molt_daokey::dkg::attestation_message(h.run(), h.transcript(), h.commitment());
        let own = (env.sign)(&message);
        let attest = (1..=self.run.n())
            .map(|s| if s == me { Some(hex::encode(own)) } else { self.attests.get(&s).map(hex::encode) })
            .collect::<Option<_>>()?;
        Some(DaoKeySet {
            gen: self.vote.gen,
            init: self.vote.init,
            run: hex::encode(self.nonce),
            transcript: hex::encode(h.transcript()),
            dao: h.commitment().iter().map(hex::encode).collect(),
            attest,
        })
    }
}

struct Known {
    start: KeyStart,
    run: Hash,
}

/// All of this seat's key runs.
pub(crate) struct KeyRuns {
    me: u16,
    n: u16,
    fits: bool,
    vote: Option<Vote>,
    /// It was told of a vote, or that there is none.
    voted: bool,
    /// Since when a new start is wanted.
    since: u64,
    /// The store was lost and no key is final since.
    challenge: Option<Hash>,
    /// Only a final key above this generation ends the loss in the store.
    lost_to: u32,
    /// The store starts no run at or below this generation.
    used: u32,
    /// The open vote is for one of those; said once.
    blocked: bool,
    fresh: BTreeMap<u16, Hash>,
    /// By rank: starter, then nonce.
    starts: BTreeMap<(u16, Hash), Known>,
    told_by: BTreeMap<u16, u8>,
    closed: BTreeSet<Hash>,
    /// Runs this seat has left for good, with their generation.
    left: BTreeMap<Hash, u32>,
    current: Option<Hash>,
    parts: Vec<Part>,
    /// Stored steps this build cannot read, or this chain cannot name yet.
    unread: Vec<DaoSlot>,
    /// Final shares on the disk.
    finals: BTreeSet<Hash>,
    /// A step of these at which this seat dealt may not be the last one it took.
    unconfirmed: bool,
    share_gone: bool,
    /// Runs this seat started since it is up.
    mine: BTreeSet<Hash>,
    /// Who has told what it has of a run, so an old frame of ours would be known.
    rows: BTreeSet<(Hash, u16)>,
    booted: u64,
    /// The newest generation with a final key.
    floor: Option<u32>,
    joined_at: u64,
    followed: u16,
    /// The store has no place for one more run; said once.
    full: bool,
    /// The vote carried its last run.
    worn: bool,
    /// What ended the last run of this vote.
    failed: Option<Dead>,
    op: u64,
    beat_at: Option<u64>,
    owes_beat: bool,
    beat_now: bool,
    /// The beats a seat at its first step got for its own.
    answered: BTreeMap<u16, Answered>,
    out: Vec<Out>,
}

impl KeyRuns {
    /// For seat `me` of `n`, by founding position from 1.
    pub(crate) fn new(me: u16, n: u16) -> Self {
        Self {
            me,
            n,
            fits: true,
            vote: None,
            voted: false,
            since: 0,
            challenge: None,
            lost_to: 0,
            used: 0,
            blocked: false,
            fresh: BTreeMap::new(),
            starts: BTreeMap::new(),
            told_by: BTreeMap::new(),
            closed: BTreeSet::new(),
            left: BTreeMap::new(),
            current: None,
            parts: Vec::new(),
            unread: Vec::new(),
            finals: BTreeSet::new(),
            unconfirmed: false,
            share_gone: false,
            mine: BTreeSet::new(),
            rows: BTreeSet::new(),
            booted: 0,
            floor: None,
            joined_at: 0,
            followed: 0,
            full: false,
            worn: false,
            failed: None,
            op: 0,
            beat_at: None,
            owes_beat: false,
            beat_now: false,
            answered: BTreeMap::new(),
            out: Vec::new(),
        }
    }

    /// [`record_fits`] for this republic; without it no run starts.
    pub(crate) fn set_fits(&mut self, fits: bool) {
        self.fits = fits;
    }

    /// The store has no place for one more run.
    pub(crate) fn is_full(&self) -> bool {
        self.full
    }

    /// The newest generation that was final in the store.
    pub(crate) fn used(&self) -> u32 {
        self.used
    }

    /// The run this seat is in.
    #[cfg(test)]
    pub(crate) fn current(&self) -> Option<Hash> {
        self.current
    }

    /// Its start.
    #[cfg(test)]
    pub(crate) fn start(&self) -> Option<KeyStart> {
        self.part(self.current?).map(|p| p.start.clone())
    }

    /// The seats this seat's part waits for. `Some` beside them: it only asks
    /// them what they know, for at most so long, if a relay is there.
    pub(crate) fn waits(&self, now: u64, heard: Heard) -> Option<(Vec<u16>, Option<Option<u64>>)> {
        let left = |at: u64| heard.left(at, now);
        let silent = |told: &dyn Fn(u16) -> bool| (1..=self.n).filter(|s| *s != self.me && !told(*s)).collect::<Vec<_>>();
        let (seats, start) = match self.current.and_then(|c| self.part(c)) {
            Some(p) => match (self.missing(), p.reopened.filter(|_| matches!(p.step, Step::Dealing(_)))) {
                (seats, None) => (seats, None),
                (seats, Some(_)) if !seats.is_empty() => (seats, None),
                (_, Some(at)) => (silent(&|s| p.told.contains(&s)), Some(left(at))),
            },
            None => {
                let (_, best) = self.starts.first_key_value()?;
                // as in `choose`
                if self.worn || self.full || self.blocked || self.challenge.is_some() || self.mine.contains(&best.run) {
                    return None;
                }
                (silent(&|s| self.rows.contains(&(best.run, s))), Some(left(self.booted)))
            }
        };
        (!seats.is_empty() && start != Some(Some(0))).then_some((seats, start))
    }

    /// The seats a step of the current run still waits for.
    pub(crate) fn missing(&self) -> Vec<u16> {
        let Some(p) = self.current.and_then(|c| self.part(c)) else { return Vec::new() };
        let here = |s: &u16| match &p.step {
            Step::Dealing(_) => p.round1.contains_key(s),
            Step::Fixed(_) => p.round2.contains_key(s),
            Step::Held(_) => p.attests.contains_key(s),
            Step::Writing | Step::Resting => true,
        };
        (1..=self.n).filter(|s| *s != self.me && !here(s)).collect()
    }

    /// How far the open vote's key is.
    pub(crate) fn progress(&self) -> Option<Progress> {
        let vote = self.vote?;
        let alive = |p: &&Part| p.vote == vote && !p.is_final && !self.closed.contains(&p.hash);
        // an attested run can still end in a key after this seat left it
        let left = || self.parts.iter().filter(alive).max_by_key(|p| p.attests.len());
        let part = self.current.and_then(|c| self.part(c)).or_else(left);
        let seats = |here: &dyn Fn(&Part, u16) -> bool| part.map_or(Vec::new(), |p| (1..=self.n).filter(|s| here(p, *s)).collect());
        Some(Progress {
            gen: vote.gen,
            joined: seats(&|p, s| if s == self.me { !matches!(p.step, Step::Resting) } else { p.round1s().contains_key(&s) }),
            attested: seats(&|p, s| if s == self.me { p.attested() } else { p.attests.contains_key(&s) }),
            failed: self.failed.clone(),
            stuck: part.is_none() && (!self.fits || self.worn || self.blocked || self.full),
        })
    }

    /// Entries that foreign frames can add.
    #[cfg(test)]
    pub(crate) fn buffered(&self) -> usize {
        let of = |p: &Part| p.inbox.len() + p.early_round1.len() + p.early_round2.len() + p.early_attests.len();
        self.starts.len() + self.closed.len() + self.parts.iter().map(of).sum::<usize>()
    }

    fn part(&self, run: Hash) -> Option<&Part> {
        self.parts.iter().find(|p| p.hash == run)
    }

    fn note(&mut self, run: Hash, why: Why, seats: Vec<u16>) {
        let ends = !matches!(why, Why::Unreadable | Why::NoShare | Why::TooManyStarts | Why::Unconfirmed | Why::Carded);
        // what used up the runs says more than that they are
        if ends && (self.failed.is_none() || !matches!(why, Why::NewVote | Why::TooManyRuns)) {
            self.failed = Some((why, seats.clone()));
        }
        self.out.push(Out::Note(Note { run, why, seats }));
    }

    /// The store as loaded, a loss accepted before. Ends what the chain has
    /// left behind.
    pub(crate) fn open(&mut self, keys: DaoKeys, past: Past, env: &Env<'_>) -> Vec<Out> {
        (self.booted, self.joined_at) = (env.heard.secs, env.now);
        self.floor = past.current.map(|(gen, _)| gen);
        self.left = keys.ended.iter().copied().collect();
        (self.lost_to, self.used) = (keys.lost_to, keys.floor);
        // every seat attests a key before it is final
        let missing = past.current.filter(|(_, run)| !self.left.contains_key(run));
        for slot in keys.slots {
            self.load(slot, past, env);
        }
        let missing = missing.filter(|(_, run)| {
            self.part(*run).is_none() && !self.finals.contains(run) && !self.is_unread(run)
        });
        if let Some((_, run)) = missing {
            if !self.left.contains_key(&run) {
                self.note(run, Why::NoShare, Vec::new());
            }
        }
        (self.unconfirmed, self.share_gone) = (!keys.confirmed, missing.is_some());
        self.drop_doubted();
        if keys.lost || missing.is_some() || !keys.confirmed {
            self.challenge = (env.random)().map(|c| *c);
            if self.challenge.is_none() {
                self.fits = false;
                self.note([0; 32], Why::Random, Vec::new());
            }
        }
        std::mem::take(&mut self.out)
    }

    /// What this seat dealt in these runs is unknown.
    fn drop_doubted(&mut self) {
        let (me, unconfirmed, share_gone) = (self.me, self.unconfirmed, self.share_gone);
        let doubted = |p: &Part| {
            let early = matches!(p.step, Step::Dealing(_)) && p.reopened.is_some();
            early && (unconfirmed || share_gone && !p.start.fresh.contains_key(&me))
        };
        if unconfirmed && self.parts.iter().any(doubted) {
            self.note([0; 32], Why::Unconfirmed, Vec::new());
        }
        self.drop_parts(|p| !doubted(p));
    }

    fn is_unread(&self, run: &Hash) -> bool {
        self.unread.iter().any(|s| s.run == *run)
    }

    /// The chain moved on: it may name a run now that it could not before.
    fn read_again(&mut self, env: &Env<'_>) {
        for slot in std::mem::take(&mut self.unread) {
            match self.read(&slot, env) {
                Some(part) => self.parts.push(part),
                None => self.unread.push(slot),
            }
        }
        self.drop_doubted();
    }

    fn load(&mut self, slot: DaoSlot, past: Past, env: &Env<'_>) {
        let run = slot.run;
        let is_current = past.current.is_some_and(|(_, r)| r == run);
        let needed = is_current || past.handover == Some(run);
        if !needed && past.current.is_some_and(|(gen, _)| slot.generation <= gen) {
            // the chain is past this key, which the store cannot know
            self.out.push(Out::End { run, given_up: true });
            self.left.insert(run, slot.generation);
            return;
        }
        if slot.is_final {
            self.finals.insert(run);
            match KeyShare::decode(&slot.bytes) {
                Ok(share) if share.seat() == self.me => {
                    self.out.push(Out::Key { gen: slot.generation, run, stage: slot.stage, share: Box::new(share) });
                }
                _ => self.note(run, Why::Unreadable, Vec::new()),
            }
            return;
        }
        match self.read(&slot, env) {
            // the others have erased what it would still take
            Some(p) if needed && !p.attested() => {
                self.note(run, Why::NoShare, Vec::new());
                self.out.push(Out::End { run, given_up: false });
                self.left.insert(run, slot.generation);
            }
            Some(mut part) => {
                if needed {
                    part.is_final = true;
                    part.advance(env, &mut self.op, &mut self.out);
                }
                self.parts.push(part);
            }
            None if needed && self.finish_unread(&slot, env) => {}
            None => {
                self.note(run, Why::Unreadable, Vec::new());
                self.unread.push(slot);
            }
        }
    }

    /// The key is final, so its share is all that counts.
    fn finish_unread(&mut self, slot: &DaoSlot, env: &Env<'_>) -> bool {
        let share = || {
            let Slot { vote, start, step, .. } = Slot::decode(&slot.bytes)?;
            let nonce = run_nonce(vote, &start);
            let run = (env.run)(vote, nonce)?;
            let (stored, seat, key) = Stage::stored_share(&step).ok()?;
            let fits = stored == run && seat == self.me && run.hash() == slot.run && vote.gen == slot.generation;
            fits.then(|| (Part::new(vote, start, nonce, run), key))
        };
        let Some((mut part, key)) = share() else { return false };
        part.is_final = true;
        (part.on_disk, part.stage) = (Some(dao_step_digest(&slot.bytes)), slot.stage);
        part.finish(key, &mut self.op, &mut self.out);
        self.parts.push(part);
        true
    }

    fn read(&self, slot: &DaoSlot, env: &Env<'_>) -> Option<Part> {
        let Slot { vote, start, step, inbox } = Slot::decode(&slot.bytes)?;
        let nonce = run_nonce(vote, &start);
        let run = (env.run)(vote, nonce)?;
        let stage = Stage::decode(&step).ok()?;
        let (stored, seat) = match &stage {
            Stage::Dealing(d) => (d.run(), d.seat()),
            Stage::Fixed(f) => (f.run(), f.seat()),
            Stage::Held(h) => (h.run(), h.seat()),
        };
        if *stored != run || seat != self.me || run.hash() != slot.run || vote.gen != slot.generation {
            return None;
        }
        let mut part = Part::new(vote, start, nonce, run);
        (part.on_disk, part.stage) = (Some(dao_step_digest(&slot.bytes)), slot.stage);
        part.bytes = step;
        part.owes = true;
        part.step = match stage {
            Stage::Dealing(d) => {
                part.reopened = Some(env.heard.secs);
                Step::Dealing(d)
            }
            Stage::Fixed(f) => Step::Fixed(f),
            Stage::Held(h) => {
                part.kept = true;
                Step::Held(h)
            }
        };
        for (from, bytes) in inbox.into_iter().filter(|(s, _)| *s != self.me && (1..=self.n).contains(s)) {
            match part.step {
                Step::Dealing(_) => drop(part.on_round1(from, &bytes, env)),
                Step::Fixed(_) => drop(part.on_round2(from, &bytes)),
                _ => part.on_attest(from, &bytes, env),
            }
        }
        part.unsaved = false;
        Some(part)
    }

    /// The open vote, or `None` when there is none.
    pub(crate) fn vote(&mut self, vote: Option<Vote>, env: &Env<'_>) -> Vec<Out> {
        let vote = vote.filter(|v| Some(v.gen) > self.floor);
        // a run read from the disk ends also when no vote is left
        if vote == self.vote && std::mem::replace(&mut self.voted, true) {
            return Vec::new();
        }
        self.voted = true;
        self.vote = vote;
        self.since = env.now;
        self.current = None;
        self.worn = false;
        self.failed = None;
        self.starts.clear();
        self.told_by.clear();
        self.closed.clear();
        self.answered.clear();
        self.fresh.clear();
        self.rows.clear();
        self.followed = 0;
        (self.full, self.blocked) = (false, false);
        self.beat_now = vote.is_some();
        if vote.is_some() && !self.fits {
            self.note([0; 32], Why::TooLarge, Vec::new());
        }
        self.read_again(env);
        // the chain may be behind the share store: only a final key ends a share
        self.drop_parts(|p| p.is_final || Some(p.vote) == vote || p.attested());
        for p in &self.parts {
            if !p.is_final && Some(p.vote) == vote {
                self.starts.insert((p.start.starter, p.nonce), Known { start: p.start.clone(), run: p.hash });
            }
        }
        self.go(env);
        let current = self.current;
        self.drop_parts(|p| p.is_final || p.attested() || Some(p.hash) == current);
        self.flush(env)
    }

    fn drop_parts(&mut self, stays: impl Fn(&Part) -> bool) {
        for p in self.parts.iter().filter(|p| !stays(p)) {
            self.out.push(Out::End { run: p.hash, given_up: false });
            self.left.insert(p.hash, p.vote.gen);
        }
        self.parts.retain(|p| stays(p));
    }

    /// The key of `gen` is final; `run` made it.
    pub(crate) fn key_final(&mut self, gen: u32, run: Hash, env: &Env<'_>) -> Vec<Out> {
        self.floor = self.floor.max(Some(gen));
        if self.vote.is_some_and(|v| v.gen <= gen) {
            self.vote = None;
            self.current = None;
            self.starts.clear();
        }
        self.full = false;
        self.read_again(env);
        // the share of the key before may still be on its way to the disk
        self.drop_parts(|p| p.vote.gen > gen || p.is_final || p.hash == run && p.attested());
        let (own, rest): (Vec<_>, Vec<_>) = std::mem::take(&mut self.unread).into_iter().partition(|s| s.run == run);
        for slot in own {
            if !self.finish_unread(&slot, env) {
                self.note(run, Why::Unreadable, Vec::new());
                self.unread.push(slot);
            }
        }
        for slot in rest {
            if slot.generation > gen {
                self.unread.push(slot);
            } else {
                self.out.push(Out::End { run: slot.run, given_up: false });
                self.left.insert(slot.run, slot.generation);
            }
        }
        let held = self.finals.contains(&run) || self.is_unread(&run);
        match self.parts.iter_mut().find(|p| p.hash == run) {
            Some(p) => {
                p.is_final = true;
                if matches!(p.write, Some((_, Write::Frames))) {
                    p.write = None;
                }
                p.advance(env, &mut self.op, &mut self.out);
            }
            None if held => {}
            None => self.note(run, Why::NoShare, Vec::new()),
        }
        self.flush(env)
    }

    /// The share of an old key went from the disk.
    pub(crate) fn ended(&mut self, run: &Hash) {
        self.finals.remove(run);
    }

    /// The write `op` is durable. After one that failed the disk may hold either
    /// step: the runs are opened anew from it.
    pub(crate) fn stored(&mut self, op: u64, env: &Env<'_>) -> Vec<Out> {
        let Some(at) = self.parts.iter().position(|p| p.write.as_ref().is_some_and(|(o, _)| *o == op)) else {
            return Vec::new();
        };
        let part = &mut self.parts[at];
        let Some((_, write)) = part.write.take() else { return Vec::new() };
        let run = part.hash;
        let mut dead = None;
        let moved = !matches!(write, Write::Frames);
        match write {
            Write::Frames => {}
            Write::Key(key) => {
                let part = self.parts.remove(at);
                let gen = part.vote.gen;
                if gen > self.lost_to {
                    self.challenge = None;
                }
                self.used = self.used.max(gen);
                self.finals.insert(run);
                self.out.push(Out::Key { gen, run, stage: part.stage, share: Box::new(key.stored()) });
                return self.flush(env);
            }
            Write::Dealing(next) => {
                part.step = Step::Dealing(next.stored());
                for (from, frame) in std::mem::take(&mut part.early_round1) {
                    part.keep(from, &frame.encode());
                    part.round1.insert(from, frame);
                    // This beat can reach a restarting peer before it knows the vote.
                    self.answered.entry(from).or_default().repeated = true;
                }
            }
            Write::Fixed(next) => {
                part.step = Step::Fixed(next.stored());
                for (from, bytes) in std::mem::take(&mut part.early_round2) {
                    dead = dead.or(part.on_round2(from, &bytes));
                }
            }
            Write::Held(next) => {
                part.step = Step::Held(next.stored());
                for (from, bytes) in std::mem::take(&mut part.early_attests) {
                    part.on_attest(from, &bytes, env);
                }
            }
        }
        if moved {
            part.sent_at = None;
            self.beat_now = true;
        }
        self.bury(run, dead, env);
        self.go(env);
        self.flush(env)
    }

    /// A frame of seat `from`, its MLS sender.
    pub(crate) fn frame(&mut self, from: u16, frame: DipFrame, env: &Env<'_>) -> Vec<Out> {
        if from == self.me || !(1..=self.n).contains(&from) {
            return Vec::new();
        }
        let (run, dead) = match frame {
            DipFrame::Beat(beat) => {
                self.on_beat(from, beat, env);
                ([0; 32], None)
            }
            DipFrame::Round1(run, bytes) => {
                if self.at(run).is_some_and(|p| p.round1s().get(&from).is_some_and(|old| old.encode() == bytes)) {
                    let a = self.answered.entry(from).or_default();
                    a.repeated = true;
                    self.owes_beat |= a.due(env.now);
                }
                (run, self.at(run).and_then(|p| p.on_round1(from, &bytes, env)))
            }
            DipFrame::Round2(run, seals) => {
                let own = seals.get(&self.me);
                (run, own.and_then(|b| self.at(run).and_then(|p| p.on_round2(from, b))))
            }
            DipFrame::Attest(run, bytes) => {
                if let Some(p) = self.at(run) {
                    p.on_attest(from, &bytes, env);
                }
                (run, None)
            }
            DipFrame::Ask(_) | DipFrame::Commit(_) | DipFrame::Package(_) | DipFrame::Share(_) => return Vec::new(),
        };
        self.bury(run, dead, env);
        self.go(env);
        self.flush(env)
    }

    fn at(&mut self, run: Hash) -> Option<&mut Part> {
        self.parts.iter_mut().find(|p| p.hash == run)
    }

    fn on_beat(&mut self, from: u16, beat: KeyBeat, env: &Env<'_>) {
        let Some(vote) = self.vote.filter(|v| (v.init, v.gen) == (beat.init, beat.gen)) else { return };
        if let Some(c) = beat.challenge {
            self.fresh.insert(from, c);
        }
        for run in &beat.closed {
            self.close(*run, env);
        }
        let rank = beat.start.as_ref().map(|s| (s.starter, run_nonce(vote, s)));
        if let Some(start) = beat.start {
            self.learn(from, vote, start, env);
        }
        if let Some(seen) = beat.seen.filter(|s| s.rows.len() == usize::from(self.n)) {
            let of = |s: u16| seen.rows.get(usize::from(s) - 1).copied().unwrap_or_default();
            let mine = of(self.me);
            let known = self.starts.values().any(|k| k.run == seen.run);
            if known {
                self.rows.insert((seen.run, from));
            }
            match self.at(seen.run) {
                Some(p) => {
                    let dead = p.on_row(from, mine);
                    self.bury(seen.run, dead, env);
                    // it may have forgotten a step: tell it
                    let a = self.answered.entry(from).or_default();
                    a.first_step = of(from).transcript == [0; 16];
                    self.owes_beat |= a.due(env.now);
                }
                // this seat dealt in it once
                None if known && mine != SeenRow::default() => {
                    self.left.insert(seen.run, vote.gen);
                }
                None => {}
            }
        }
        let own = self.part_rank();
        let behind = own.is_some_and(|own| rank.map_or(true, |r| own < r));
        let unaware = self.closed.len() < CLOSED_MAX && !self.closed.is_subset(&beat.closed);
        self.owes_beat |= behind || unaware;
    }

    fn part_rank(&self) -> Option<(u16, Hash)> {
        self.part(self.current?).map(|p| (p.start.starter, p.nonce))
    }

    fn learn(&mut self, from: u16, vote: Vote, start: KeyStart, env: &Env<'_>) {
        let seat = |s: &u16| (1..=self.n).contains(s);
        let rank = (start.starter, run_nonce(vote, &start));
        if self.worn || !seat(&start.starter) || !start.fresh.keys().all(seat) || self.starts.contains_key(&rank) {
            return;
        }
        let told = self.told_by.entry(from).or_default();
        if *told >= TOLD_MAX {
            return;
        }
        let Some(run) = (env.run)(vote, rank.1).map(|r| r.hash()) else { return };
        if self.closed.contains(&run) {
            return;
        }
        *told += 1;
        self.starts.insert(rank, Known { start, run });
        if self.starts.len() > STARTS_MAX {
            self.starts.pop_last();
        }
    }

    /// The run is over: attested, this seat still keeps its share.
    fn bury(&mut self, run: Hash, dead: Option<Dead>, env: &Env<'_>) {
        let Some((why, seats)) = dead else { return };
        match self.at(run).filter(|p| p.attested()) {
            Some(p) => {
                if !std::mem::replace(&mut p.noted, true) {
                    self.note(run, why, seats);
                }
            }
            None => {
                self.note(run, why, seats);
                self.close(run, env);
            }
        }
    }

    fn close(&mut self, run: Hash, env: &Env<'_>) {
        if self.worn || self.closed.contains(&run) {
            return;
        }
        if self.closed.len() >= CLOSED_MAX {
            self.wear_out();
            return;
        }
        self.closed.insert(run);
        self.starts.retain(|_, k| k.run != run);
        // closed runs are bounded, so these are too
        self.told_by.clear();
        self.followed = 0;
        self.since = env.now;
        self.beat_now = true;
        if self.current == Some(run) {
            self.leave();
        }
    }

    fn wear_out(&mut self) {
        self.worn = true;
        self.starts.clear();
        self.leave();
        self.note([0; 32], Why::NewVote, Vec::new());
    }

    fn leave(&mut self) {
        if let Some(run) = self.current.take() {
            self.drop_parts(|p| p.hash != run || p.attested());
        }
    }

    /// A member wants a new run. Not while the key of a finished one can still
    /// be voted for.
    #[cfg_attr(not(test), expect(dead_code, reason = "for the pane"))]
    pub(crate) fn start_over(&mut self, env: &Env<'_>) -> Vec<Out> {
        let done = |p: &&Part| Some(p.vote) == self.vote && p.attests.len() == p.others() && (env.carded)(&p.nonce);
        if let Some(run) = self.parts.iter().find(done).map(|p| p.hash) {
            self.note(run, Why::Carded, Vec::new());
            return self.flush(env);
        }
        if let Some(run) = self.current {
            self.close(run, env);
        }
        if let Some(vote) = self.vote.filter(|_| self.fits && !self.worn) {
            self.start_new(vote, env);
        }
        self.go(env);
        self.flush(env)
    }

    fn start_new(&mut self, vote: Vote, env: &Env<'_>) -> bool {
        let Some(salt) = (env.random)() else {
            self.note([0; 32], Why::Random, Vec::new());
            // not again on every tick
            self.since = env.now;
            return false;
        };
        let mut fresh = self.fresh.clone();
        fresh.extend(self.challenge.map(|c| (self.me, c)));
        let start = KeyStart { starter: self.me, salt: *salt, fresh };
        let nonce = run_nonce(vote, &start);
        let Some(run) = (env.run)(vote, nonce).map(|r| r.hash()) else { return false };
        self.starts.insert((self.me, nonce), Known { start, run });
        self.mine.insert(run);
        true
    }

    /// Goes to the best run and as far in each as it can.
    fn go(&mut self, env: &Env<'_>) {
        // each round but the last closes a run, and those are bounded
        loop {
            self.choose(env);
            let mut dead = Vec::new();
            for p in &mut self.parts {
                if let Some(d) = p.advance(env, &mut self.op, &mut self.out) {
                    dead.push((p.hash, d));
                }
            }
            if dead.is_empty() {
                return;
            }
            for (run, d) in dead {
                self.note(run, d.0, d.1);
                self.close(run, env);
                // worn out, nothing else ends it
                self.drop_parts(|p| p.hash != run || p.attested());
            }
        }
    }

    /// The chain has lost a key this store saw final.
    fn is_blocked(&mut self, vote: Vote) -> bool {
        let blocked = vote.gen <= self.used;
        if blocked && !std::mem::replace(&mut self.blocked, true) {
            self.note([0; 32], Why::Used, Vec::new());
        }
        blocked
    }

    fn choose(&mut self, env: &Env<'_>) {
        let Some(vote) = self.vote.filter(|_| self.fits) else { return };
        while !self.worn {
            let Some((rank, best)) = self.starts.first_key_value() else {
                if self.is_blocked(vote) {
                    return;
                }
                let wait = u64::from(self.me.saturating_sub(1)) * STEP_SECS;
                if env.now < self.since.saturating_add(wait) || !self.start_new(vote, env) {
                    return;
                }
                continue;
            };
            let (nonce, run, start) = (rank.1, best.run, best.start.clone());
            if self.current == Some(run) {
                return;
            }
            if self.part(run).is_some() {
                self.leave();
                self.current = Some(run);
                return;
            }
            if self.is_blocked(vote) {
                return;
            }
            let most = FOLLOW_MAX.max(self.n);
            if self.current.is_some() && self.followed >= most {
                if self.followed == most {
                    self.followed += 1;
                    self.note(run, Why::TooManyStarts, Vec::new());
                }
                return;
            }
            let known_new = self.challenge.map_or(true, |c| start.fresh.get(&self.me) == Some(&c));
            let unread = self.is_unread(&run);
            if unread && (env.carded)(&nonce) {
                // it no longer needs this seat
                return;
            }
            if unread || self.left.contains_key(&run) || !known_new {
                self.close(run, env);
                continue;
            }
            if self.parts.iter().filter(|p| p.attested() && !p.is_final && p.vote == vote).count() >= KEPT_MAX {
                self.wear_out();
                return;
            }
            // the disk may have forgotten a first round the others still have
            let told = self.rows.range((run, 0)..=(run, u16::MAX)).count() >= usize::from(self.n).saturating_sub(1);
            let listened = told || listened(self.booted, env);
            if !listened && self.challenge.is_none() && !self.mine.contains(&run) {
                return;
            }
            let spent = self.left.values().filter(|gen| **gen == vote.gen).count();
            if spent >= RUNS_MAX {
                self.worn = true;
                self.note(run, Why::TooManyRuns, Vec::new());
                return;
            }
            if spent >= RUNS_FREE && env.now < self.joined_at.saturating_add(REPEAT_SECS) {
                return;
            }
            // no share is ended to make room
            let stay = self.parts.iter().filter(|p| Some(p.hash) != self.current || p.attested()).count();
            if stay + self.unread.len() + self.finals.len() >= DAO_SLOTS_MAX {
                if !std::mem::replace(&mut self.full, true) {
                    self.note(run, Why::NoRoom, Vec::new());
                }
                return;
            }
            self.followed += u16::from(self.current.is_some());
            self.leave();
            self.join(vote, start, nonce, env);
            return;
        }
    }

    fn join(&mut self, vote: Vote, start: KeyStart, nonce: Hash, env: &Env<'_>) {
        let Some(run) = (env.run)(vote, nonce) else { return };
        let Some(seed) = (env.random)() else {
            self.note(run.hash(), Why::Random, Vec::new());
            self.fits = false;
            return;
        };
        let mut rng = rand_chacha::ChaCha20Rng::from_seed(*seed);
        let mut part = Part::new(vote, start, nonce, run.clone());
        match Dealing::start(run, self.me, &mut rng, env.sign) {
            Ok(first) => {
                part.bytes = Zeroizing::new(first.bytes().to_vec());
                part.save(Write::Dealing(first), &mut self.op, &mut self.out);
            }
            Err(_) => {
                part.step = Step::Resting;
                self.out.push(Out::Note(Note { run: part.hash, why: Why::Void, seats: Vec::new() }));
            }
        }
        (self.current, self.joined_at) = (Some(part.hash), env.now);
        self.beat_now = true;
        self.parts.push(part);
    }

    /// Time passes.
    pub(crate) fn tick(&mut self, env: &Env<'_>) -> Vec<Out> {
        self.go(env);
        self.flush(env)
    }

    #[cfg(test)]
    pub(super) fn tick_beat(&mut self, env: &Env<'_>) -> DipFrame {
        self.beats(true, env);
        let beat = self.out.drain(..).find_map(|o| if let Out::Send(f @ DipFrame::Beat(_)) = o { Some(f) } else { None });
        beat.expect("an open vote")
    }

    /// Everything owed that is due.
    fn flush(&mut self, env: &Env<'_>) -> Vec<Out> {
        let now = env.now;
        let due = |at: Option<u64>, owes: bool| {
            let wait = if owes { ANSWER_SECS } else { REPEAT_SECS };
            at.map_or(true, |at| now >= at.saturating_add(wait))
        };
        let vote = self.vote;
        for p in self.parts.iter_mut().filter(|p| vote.map_or(true, |v| v == p.vote)) {
            if !matches!(p.step, Step::Writing | Step::Resting) && due(p.sent_at, p.owes) {
                self.out.extend(p.frames(env).into_iter().map(Out::Send));
                (p.sent_at, p.owes) = (Some(now), false);
            }
        }
        self.beats(due(self.beat_at, self.owes_beat), env);
        self.propose(env);
        std::mem::take(&mut self.out)
    }

    fn beats(&mut self, due: bool, env: &Env<'_>) {
        let Some(vote) = self.vote.filter(|_| self.fits && (due || self.beat_now)) else { return };
        let beat = |start, seen| {
            Out::Send(DipFrame::Beat(KeyBeat {
                init: vote.init,
                gen: vote.gen,
                challenge: self.challenge,
                closed: self.closed.clone(),
                start,
                seen,
            }))
        };
        let current = self.current.and_then(|c| self.part(c));
        let mut out = vec![beat(current.map(|p| p.start.clone()), current.map(|p| p.seen(self.me)))];
        let aside = self.parts.iter().filter(|p| Some(p.hash) != self.current && !p.is_final && p.vote == vote);
        out.extend(aside.filter(|_| due).map(|p| beat(current.map(|c| c.start.clone()), Some(p.seen(self.me)))));
        self.out.extend(out);
        (self.beat_at, self.owes_beat, self.beat_now) = (Some(env.now), false, false);
    }

    fn propose(&mut self, env: &Env<'_>) {
        let wait = u64::from(self.me.saturating_sub(1)) * STEP_SECS;
        let (closed, vote) = (&self.closed, self.vote);
        let open = |p: &Part| !p.is_final && Some(p.vote) == vote;
        let ready = |p: &&mut Part| open(p) && p.attests.len() == p.others() && !closed.contains(&p.hash);
        for p in self.parts.iter_mut().filter(ready) {
            let since = *p.complete_at.get_or_insert(env.now);
            let again = p.proposed_at.map_or(true, |at| env.now >= at.saturating_add(REPEAT_SECS));
            if env.now >= since.saturating_add(wait) && again && !(env.carded)(&p.nonce) {
                if let Some(record) = p.record(self.me, env) {
                    p.proposed_at = Some(env.now);
                    self.out.push(Out::Propose(record));
                }
            }
        }
    }
}
