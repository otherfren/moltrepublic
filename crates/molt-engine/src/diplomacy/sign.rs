// SPDX-License-Identifier: GPL-3.0-or-later

//! One seat's side of signing with the DAO key, without I/O. A coordinator
//! asks, seats commit, it names t of them, they send their shares, and whoever
//! has them all has the signature.
//!
//! No seat signs what it is handed: an ask names a statement, the seat builds
//! that from its own chain and store, before it commits and again before its
//! share leaves. It signs one text per statement, ever: the digest is on its disk
//! before its share leaves, unless the reference itself fixes the text.
//!
//! A nonce lives here only, for one session and at most [`SESSION_SECS`].
//!
//! Every seat gets its turn to lead, in one order, who cannot sign now last. In a session it led itself a
//! seat sees who kept a share back, and asks those last: beside at most n-t such
//! seats, no more than n-t of its sessions in a row fail. Fault and line are each
//! seat's own view and never sent.

use std::collections::{BTreeMap, BTreeSet};

use molt_core::diplomacy::{self as dip, Said};
use molt_core::put_bytes;
use molt_daokey::rand_core::SeedableRng;
use molt_daokey::{aggregate, check_share, commit, digest, Commitment, KeyShare, OnceNonce, Package, SigShare, Signature};
use molt_net::dip_frames::{DipFrame, Hash, SignAsk, SignKind};
use molt_storage::{DaoKeys, DAO_PINS_MAX};
use sha2::{Digest, Sha256};
use zeroize::Zeroizing;

/// A session and its nonce. These three leave each frame up to 45 s under way.
const SESSION_SECS: u64 = 300;
/// A coordinator's turn in the first round; it doubles with each round.
const TURN_SECS: u64 = 150;
const TURN_DOUBLINGS: u32 = 5;
/// From the package to the last share, and from the ask to a package with
/// seats that kept a share back before while enough others may still come.
const SHARE_SECS: u64 = 120;
/// A seat at fault is left out this long.
const FAULT_SECS: u64 = 24 * 3_600;
/// A late seat is named in the log this often.
const LATE_NOTE_SECS: u64 = 3_600;
/// The bound on sessions, too: a seat takes places from no other.
const PER_COORDINATOR: usize = 2;
/// A coordinator gets a new session in place of one this old.
const REPLACE_SECS: u64 = 20;
/// An ask is this old before a seat that is heard gets it again.
const ASK_AGAIN_SECS: u64 = 20;
/// Statements worked on at once; the rest waits outside.
pub(crate) const JOBS_MAX: usize = 64;

const ORDER_TAG: &[u8] = b"molt-dao-sign-order-v1";

/// One statement of the DAO.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct Statement {
    pub(crate) kind: SignKind,
    pub(crate) reference: Hash,
}

/// What this seat ever signed under a reference.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Pinned {
    Nothing,
    To(Hash),
    /// Perhaps something, or no more can be stored.
    Unknown,
}

/// The store's pins, kept in memory beside it.
#[derive(Debug, Default)]
pub(crate) struct Pins {
    /// With the newest generation that can sign each.
    digests: BTreeMap<Hash, (Hash, u32)>,
    silent: u32,
}

impl Pins {
    pub(crate) fn new(keys: &DaoKeys) -> Self {
        Self { digests: keys.pins.iter().map(|p| (p.reference, (p.digest, p.generation))).collect(), silent: keys.silent }
    }

    /// `newest`: as [`SignOut::Pin`] has it.
    pub(crate) fn look(&self, statement: &Statement, newest: u32) -> Pinned {
        match self.digests.get(&statement.reference) {
            Some((digest, _)) => Pinned::To(*digest),
            // a full store takes no other
            None if newest <= self.silent || self.digests.len() >= DAO_PINS_MAX => Pinned::Unknown,
            None => Pinned::Nothing,
        }
    }

    /// The store has it.
    pub(crate) fn add(&mut self, statement: &Statement, newest: u32, digest: Hash) {
        let gen = &mut self.digests.entry(statement.reference).or_insert((digest, newest)).1;
        *gen = newest.max(*gen);
    }

    /// As the store does once `oldest` is the oldest share left.
    pub(crate) fn keep_from(&mut self, oldest: u32) {
        self.digests.retain(|_, (_, gen)| oldest <= *gen);
    }
}

/// What keeps a second text from being signed under a reference.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Guard {
    /// It hashes all of the text.
    Reference,
    /// The store, while a share of this generation or an older one is held.
    Pin(u32),
}

/// `None`: the text does not belong to the statement.
fn guard(statement: &Statement, gen: u32, message: &[u8]) -> Option<Guard> {
    let read = || {
        let said = dip::Statement::from_bytes(message).ok()?;
        (said.reference() == hex::encode(statement.reference)).then_some(said)
    };
    match statement.kind {
        SignKind::Card | SignKind::Message | SignKind::Limit => Some(Guard::Pin(gen)),
        // the old key and the new one both sign it
        SignKind::Rekey => match read()?.said() {
            Said::Rekey { gen, .. } => Some(Guard::Pin(*gen)),
            _ => None,
        },
        SignKind::Confirm | SignKind::Separate | SignKind::Receipt => read().map(|_| Guard::Reference),
    }
}

/// What the machine needs from the seat.
pub(crate) struct SignEnv<'a> {
    pub(crate) now: u64,
    /// The statement's bytes from this seat's chain and store, if it is due,
    /// allowed and held here.
    pub(crate) statement: &'a dyn Fn(&Statement) -> Option<Vec<u8>>,
    /// [`Pins::look`].
    pub(crate) pinned: &'a dyn Fn(&Statement, u32) -> Pinned,
    /// Seats heard lately that hold a share of this generation.
    pub(crate) present: &'a dyn Fn(u32) -> Vec<u16>,
    /// Seconds since a seat was heard.
    pub(crate) silence: &'a dyn Fn(u16) -> u64,
    /// Whether a seat can be expected to sign now.
    pub(crate) able: &'a dyn Fn(u16) -> bool,
    /// From the operating system; `None` when it fails.
    pub(crate) random: &'a dyn Fn() -> Option<Zeroizing<Hash>>,
}

/// What to do next, in this order; a busy store is asked again.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum SignOut {
    Send(DipFrame),
    /// `pin_dao_statement`, then [`Signer::pinned`]. `newest` is the newest
    /// generation that can sign the statement.
    Pin { op: u64, statement: Statement, newest: u32, digest: Hash },
    /// The DAO said it. Every seat with all shares gets here and publishes it.
    Signed { statement: Statement, gen: u32, message: Vec<u8>, signature: Signature },
    /// Left out for a day.
    Fault { seat: u16, why: SignFault },
    /// Its share did not come in a session this seat led; for the log.
    Late { seat: u16 },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SignFault {
    BadShare,
    TwoPackages,
    BadPackage,
}

impl std::fmt::Display for SignFault {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::BadShare => "bad signature share",
            Self::TwoPackages => "two packages in one session",
            Self::BadPackage => "package does not fit the session",
        })
    }
}

struct Truth {
    message: Vec<u8>,
    digest: Hash,
    /// The generation to store the digest under first.
    pin: Option<u32>,
    /// A share may leave.
    stands: bool,
}

struct Job {
    since: u64,
    /// The last turn this seat led.
    led: Option<u64>,
    /// The last session failed: again at once.
    again: bool,
}

struct Session {
    coordinator: u16,
    statement: Statement,
    gen: u32,
    digest: Hash,
    opened: u64,
    /// Seats that were heard after the ask and got it once more.
    again: BTreeSet<u16>,
    nonce: Option<OnceNonce>,
    own: Commitment,
    /// The newest of each seat, and when it was sent.
    commits: BTreeMap<u16, (Commitment, u64)>,
    package: Option<(Package, u64)>,
    /// Waits for this write before its share leaves.
    pin: Option<u64>,
    shares: BTreeMap<u16, SigShare>,
}

/// This seat's signing.
pub(crate) struct Signer {
    me: u16,
    n: u16,
    keys: BTreeMap<u32, KeyShare>,
    jobs: BTreeMap<(Statement, u32), Job>,
    sessions: BTreeMap<Hash, Session>,
    faults: BTreeMap<u16, u64>,
    /// Who kept a share back in a session this seat led, and when.
    late: BTreeMap<u16, u64>,
    late_noted: BTreeMap<u16, u64>,
    /// Digests on their way to the disk, or of a failed write.
    pinning: BTreeMap<Statement, Hash>,
    /// Asks for what this seat does not hold yet, and when each came.
    early: BTreeMap<Hash, (SignAsk, u64)>,
    op: u64,
    /// A session failed since the last look at who leads.
    failed: bool,
    out: Vec<SignOut>,
}

/// A session id names its coordinator, so nobody opens one in another's name.
fn session_id(mut random: Hash, coordinator: u16) -> Hash {
    random[30..].copy_from_slice(&coordinator.to_le_bytes());
    random
}

fn coordinator_of(session: &Hash) -> u16 {
    u16::from_le_bytes([session[30], session[31]])
}

pub(super) fn rank(statement: &Statement, seat: u16) -> Hash {
    let mut pre = Vec::new();
    put_bytes(&mut pre, ORDER_TAG);
    put_bytes(&mut pre, &statement.reference);
    pre.extend_from_slice(&seat.to_le_bytes());
    Sha256::digest(&pre).into()
}

/// The number of the turn `elapsed` seconds in, with `seats` turns a round.
fn turn(elapsed: u64, seats: u64) -> u64 {
    let (mut before, mut round) = (0_u64, 0_u32);
    loop {
        let len = TURN_SECS << round.min(TURN_DOUBLINGS);
        let lasts = len.saturating_mul(seats);
        let into = elapsed.saturating_sub(before);
        if round >= TURN_DOUBLINGS || into < lasts {
            return u64::from(round) * seats + into / len;
        }
        (before, round) = (before + lasts, round + 1);
    }
}

impl Signer {
    /// For seat `me` of `n`, by founding position from 1.
    pub(crate) fn new(me: u16, n: u16) -> Self {
        Self {
            me,
            n,
            keys: BTreeMap::new(),
            jobs: BTreeMap::new(),
            sessions: BTreeMap::new(),
            faults: BTreeMap::new(),
            late: BTreeMap::new(),
            late_noted: BTreeMap::new(),
            pinning: BTreeMap::new(),
            early: BTreeMap::new(),
            op: 0,
            failed: false,
            out: Vec::new(),
        }
    }

    /// This seat's share of a generation; `None` drops it and its sessions.
    pub(crate) fn set_key(&mut self, gen: u32, key: Option<KeyShare>) {
        self.sessions.retain(|_, s| s.gen != gen);
        match key.filter(|k| k.seat() == self.me) {
            Some(key) => drop(self.keys.insert(gen, key)),
            None => drop(self.keys.remove(&gen)),
        }
    }

    /// The mode changed, or the republic closes: every nonce goes.
    pub(crate) fn drop_sessions(&mut self) {
        self.sessions.clear();
        self.early.clear();
    }

    /// The DAO is to say this, with the key of `gen`. Over [`JOBS_MAX`] it is
    /// not taken; ask again once one is done.
    pub(crate) fn want(&mut self, statement: Statement, gen: u32, env: &SignEnv<'_>) -> Vec<SignOut> {
        if self.jobs.len() >= JOBS_MAX && !self.jobs.contains_key(&(statement, gen)) {
            return Vec::new();
        }
        self.jobs.entry((statement, gen)).or_insert(Job { since: env.now, led: None, again: false });
        self.tick(env)
    }

    /// It is said, or no longer to be said.
    pub(crate) fn done(&mut self, statement: Statement, gen: u32) {
        self.jobs.remove(&(statement, gen));
        self.sessions.retain(|_, s| (s.statement, s.gen) != (statement, gen));
    }

    /// Seats left out now.
    #[cfg_attr(not(test), expect(dead_code, reason = "for the pane"))]
    pub(crate) fn at_fault(&self, now: u64) -> Vec<u16> {
        self.faults.iter().filter(|(_, until)| now < **until).map(|(s, _)| *s).collect()
    }

    /// Open sessions.
    #[cfg(test)]
    pub(crate) fn open(&self) -> usize {
        self.sessions.len()
    }

    fn faulty(&self, seat: u16, now: u64) -> bool {
        self.faults.get(&seat).is_some_and(|until| now < *until)
    }

    fn lags(&mut self, seat: u16, now: u64) {
        self.late.insert(seat, now);
        if self.late_noted.get(&seat).map_or(true, |at| now >= at.saturating_add(LATE_NOTE_SECS)) {
            self.late_noted.insert(seat, now);
            self.out.push(SignOut::Late { seat });
        }
    }

    fn fault(&mut self, seat: u16, why: SignFault, now: u64) {
        if !self.faulty(seat, now) {
            self.faults.insert(seat, now.saturating_add(FAULT_SECS));
            self.out.push(SignOut::Fault { seat, why });
        }
    }

    /// The statement as this seat would sign it.
    fn truth(&self, statement: &Statement, gen: u32, env: &SignEnv<'_>) -> Option<Truth> {
        let message = (env.statement)(statement)?;
        let digest = digest(&message).ok()?;
        let (pin, stands) = match guard(statement, gen, &message)? {
            Guard::Reference => (None, true),
            Guard::Pin(newest) => match (env.pinned)(statement, newest) {
                Pinned::To(d) if d == digest => (None, true),
                Pinned::Nothing => (Some(newest), false),
                Pinned::To(_) | Pinned::Unknown => return None,
            },
        };
        let writing = self.pinning.get(statement).is_some_and(|d| *d != digest);
        (!writing).then_some(Truth { message, digest, pin, stands })
    }

    /// Opens a session and commits in it.
    fn enter(&mut self, ask: &SignAsk, env: &SignEnv<'_>) -> Option<()> {
        let coordinator = coordinator_of(&ask.session);
        let statement = Statement { kind: ask.kind, reference: ask.reference };
        let Truth { message, digest, .. } = self.truth(&statement, ask.gen, env)?;
        if digest != ask.digest || !self.keys.contains_key(&ask.gen) || self.sessions.contains_key(&ask.session) {
            return None;
        }
        self.make_room(coordinator, (statement, ask.gen), env.now)?;
        let key = self.keys.get(&ask.gen)?;
        let mut rng = rand_chacha::ChaCha20Rng::from_seed(*(env.random)()?);
        let (nonce, own) = commit(key, ask.session, &message, &mut rng).ok()?;
        let session = Session {
            coordinator,
            statement,
            gen: ask.gen,
            digest,
            opened: env.now,
            again: BTreeSet::new(),
            nonce: Some(nonce),
            commits: BTreeMap::from([(self.me, (own.clone(), 0))]),
            own,
            package: None,
            pin: None,
            shares: BTreeMap::new(),
        };
        self.sessions.insert(ask.session, session);
        Some(())
    }

    /// The coordinator may have given up an older session that still waits
    /// here. Not at once: each ask costs a commitment.
    fn make_room(&mut self, coordinator: u16, of: (Statement, u32), now: u64) -> Option<()> {
        let own = || self.sessions.iter().filter(|(_, s)| s.coordinator == coordinator);
        let full = own().count() >= PER_COORDINATOR;
        let same = own().find(|(_, s)| (s.statement, s.gen) == of);
        let Some((id, old)) = same.or_else(|| own().min_by_key(|(_, s)| s.opened).filter(|_| full)) else { return Some(()) };
        if now < old.opened.saturating_add(REPLACE_SECS) {
            return None;
        }
        let id = *id;
        self.sessions.remove(&id);
        Some(())
    }

    /// A frame of seat `from`, its MLS sender, sent `at` by that seat's clock.
    pub(crate) fn frame(&mut self, from: u16, frame: DipFrame, at: u64, env: &SignEnv<'_>) -> Vec<SignOut> {
        if from == self.me || !(1..=self.n).contains(&from) {
            return Vec::new();
        }
        self.expire(env);
        match frame {
            DipFrame::Ask(ask) => self.on_ask(from, &ask, env),
            DipFrame::Commit(bytes) => {
                if let Ok(c) = Commitment::decode(&bytes) {
                    let id = *c.session();
                    if let Some(s) = self.sessions.get_mut(&id).filter(|s| s.package.is_none() && s.digest == *c.digest()) {
                        // a seat that started anew has no nonce for the older one,
                        // and relays replay the newest first
                        if s.commits.get(&from).map_or(true, |(_, old)| *old <= at) {
                            s.commits.insert(from, (c, at));
                        }
                        self.pack(id, env);
                    }
                }
            }
            DipFrame::Package(bytes) => {
                if let Ok(p) = Package::decode(&bytes) {
                    if coordinator_of(p.session()) == from {
                        self.on_package(p, env);
                    }
                }
            }
            DipFrame::Share(bytes) => {
                if let Ok(share) = SigShare::decode(&bytes) {
                    let id = *share.session();
                    if let Some(s) = self.sessions.get_mut(&id) {
                        s.shares.entry(from).or_insert(share);
                        self.combine(id, env);
                    }
                }
            }
            _ => {}
        }
        if self.failed {
            self.lead(env);
        }
        std::mem::take(&mut self.out)
    }

    fn on_ask(&mut self, from: u16, ask: &SignAsk, env: &SignEnv<'_>) {
        if coordinator_of(&ask.session) != from || self.faulty(from, env.now) || self.sessions.contains_key(&ask.session) {
            return;
        }
        // only the newest of a statement counts
        self.early.retain(|id, (old, _)| coordinator_of(id) != from || (old.kind, old.gen, old.reference) != (ask.kind, ask.gen, ask.reference));
        if self.enter(ask, env).is_some() {
            self.send_commit(&ask.session);
            return;
        }
        // the record it speaks of may still be on its way, or its place taken
        let of_seat = self.early.keys().filter(|id| coordinator_of(id) == from).count();
        if of_seat < PER_COORDINATOR {
            self.early.insert(ask.session, (ask.clone(), env.now));
        }
    }

    fn on_early(&mut self, env: &SignEnv<'_>) {
        self.early.retain(|_, (_, at)| env.now < at.saturating_add(SHARE_SECS));
        let waiting: Vec<SignAsk> = self.early.values().map(|(ask, _)| ask.clone()).collect();
        for ask in waiting {
            if self.faulty(coordinator_of(&ask.session), env.now) || self.enter(&ask, env).is_some() {
                self.early.remove(&ask.session);
                self.send_commit(&ask.session);
            }
        }
    }

    fn send_commit(&mut self, id: &Hash) {
        if let Some(s) = self.sessions.get(id) {
            self.out.push(SignOut::Send(DipFrame::Commit(s.own.encode())));
        }
    }

    /// A seat that is heard and has not committed may have been away when the
    /// ask went out.
    fn ask_again(&mut self, id: &Hash, env: &SignEnv<'_>) {
        let me = self.me;
        let Some(s) = self.sessions.get_mut(id).filter(|s| s.package.is_none()) else { return };
        let age = env.now.saturating_sub(s.opened);
        if age < ASK_AGAIN_SECS {
            return;
        }
        let missed = |seat: &u16| *seat != me && !s.commits.contains_key(seat) && !s.again.contains(seat) && (env.silence)(*seat) < age;
        let seats: Vec<u16> = (env.present)(s.gen).into_iter().filter(missed).collect();
        if seats.is_empty() {
            return;
        }
        s.again.extend(seats);
        let ask = SignAsk { session: *id, kind: s.statement.kind, gen: s.gen, reference: s.statement.reference, digest: s.digest };
        self.out.push(SignOut::Send(DipFrame::Ask(ask)));
        self.send_commit(id);
    }

    /// The coordinator names t signers once it has enough.
    fn pack(&mut self, id: Hash, env: &SignEnv<'_>) {
        let Some(s) = self.sessions.get(&id).filter(|s| s.coordinator == self.me && s.package.is_none()) else { return };
        let Some(t) = self.keys.get(&s.gen).map(|k| usize::from(k.group().t())) else { return };
        let mut seats: Vec<u16> = s.commits.keys().copied().filter(|seat| !self.faulty(*seat, env.now)).collect();
        let prompt = |seat: &u16| !self.late.contains_key(seat) && !self.faulty(*seat, env.now);
        let has = seats.iter().filter(|seat| prompt(seat)).count();
        let may_come = || (env.present)(s.gen).iter().filter(|seat| prompt(seat) && (env.able)(**seat) && !s.commits.contains_key(seat)).count();
        if seats.len() < t || has < t && env.now < s.opened.saturating_add(SHARE_SECS) && has + may_come() >= t {
            return;
        }
        seats.sort_by_key(|seat| (*seat != self.me, self.late.get(seat), rank(&s.statement, *seat)));
        let named = seats.iter().take(t).filter_map(|seat| Some((*seat, s.commits.get(seat)?.0.clone()))).collect();
        if let Ok(package) = Package::new(&named) {
            self.out.push(SignOut::Send(DipFrame::Package(package.encode())));
            self.on_package(package, env);
        }
    }

    fn on_package(&mut self, package: Package, env: &SignEnv<'_>) {
        let id = *package.session();
        let Some(s) = self.sessions.get_mut(&id) else { return };
        let coordinator = s.coordinator;
        let wrong = match &s.package {
            Some((first, _)) if *first == package => return,
            Some(_) => Some(SignFault::TwoPackages),
            None => {
                let t = self.keys.get(&s.gen).map(|k| usize::from(k.group().t()));
                let fits = package.digest() == &s.digest
                    && t == Some(package.seats().count())
                    && package.seats().all(|seat| seat <= self.n);
                if fits && package.seats().any(|seat| seat == self.me) && !package.holds(self.me, &s.own) {
                    // the ask came twice, so this seat committed twice
                    self.sessions.remove(&id);
                    self.failed = true;
                    return;
                }
                (!fits).then_some(SignFault::BadPackage)
            }
        };
        if let Some(why) = wrong {
            self.fault(coordinator, why, env.now);
            self.sessions.remove(&id);
            self.failed = true;
            return;
        }
        let named = package.seats().any(|seat| seat == self.me);
        s.package = Some((package, env.now));
        if !named {
            s.nonce = None;
            self.combine(id, env);
            return;
        }
        self.answer(id, env);
    }

    /// This seat's share in answer to the package. What it says may not be on
    /// its disk yet: the nonce waits for that, as long as the session lasts.
    fn answer(&mut self, id: Hash, env: &SignEnv<'_>) {
        let Some(s) = self.sessions.get(&id).filter(|s| s.package.is_some() && s.nonce.is_some() && s.pin.is_none()) else { return };
        let (statement, digest, gen) = (s.statement, s.digest, s.gen);
        let Some(truth) = self.truth(&statement, gen, env).filter(|t| t.digest == digest) else { return };
        let Some(newest) = truth.pin else {
            self.share(id, env);
            return;
        };
        self.op += 1;
        self.pinning.insert(statement, digest);
        self.out.push(SignOut::Pin { op: self.op, statement, newest, digest });
        if let Some(s) = self.sessions.get_mut(&id) {
            s.pin = Some(self.op);
        }
    }

    /// The digest of [`SignOut::Pin`] is durable, or the write failed.
    pub(crate) fn pinned(&mut self, op: u64, ok: bool, env: &SignEnv<'_>) -> Vec<SignOut> {
        self.expire(env);
        let Some(id) = self.sessions.iter().find(|(_, s)| s.pin == Some(op)).map(|(id, _)| *id) else {
            return std::mem::take(&mut self.out);
        };
        if let Some(s) = self.sessions.get_mut(&id).filter(|_| ok) {
            s.pin = None;
            self.answer(id, env);
        } else {
            self.sessions.remove(&id);
        }
        std::mem::take(&mut self.out)
    }

    /// The share leaves: only over a stored digest and a statement that still
    /// holds.
    fn share(&mut self, id: Hash, env: &SignEnv<'_>) {
        let Some(s) = self.sessions.get(&id) else { return };
        let (statement, digest, gen) = (s.statement, s.digest, s.gen);
        let Some(Truth { message, .. }) = self.truth(&statement, gen, env).filter(|t| t.stands && t.digest == digest) else { return };
        self.pinning.remove(&statement);
        let share = self.sessions.get_mut(&id).and_then(|s| {
            let nonce = s.nonce.take()?;
            nonce.sign(self.keys.get(&s.gen)?, &message, &s.package.as_ref()?.0).ok()
        });
        let Some(share) = share else {
            self.sessions.remove(&id);
            return;
        };
        self.out.push(SignOut::Send(DipFrame::Share(share.encode())));
        if let Some(s) = self.sessions.get_mut(&id) {
            s.shares.insert(self.me, share);
        }
        self.combine(id, env);
    }

    fn combine(&mut self, id: Hash, env: &SignEnv<'_>) {
        let Some(s) = self.sessions.get(&id) else { return };
        let (Some((package, _)), Some(key)) = (&s.package, self.keys.get(&s.gen)) else { return };
        let hash = package.hash();
        let good = |seat: u16| s.shares.get(&seat).filter(|share| *share.package() == hash).cloned();
        let shares: BTreeMap<_, _> = package.seats().filter_map(|seat| Some((seat, good(seat)?))).collect();
        if shares.len() < package.seats().count() {
            return;
        }
        let Some(message) = (env.statement)(&s.statement).filter(|m| digest(m) == Ok(s.digest)) else { return };
        match aggregate(key.group(), &message, package, &shares) {
            Ok(signature) => {
                let (statement, gen) = (s.statement, s.gen);
                if s.coordinator == self.me {
                    self.late.retain(|seat, _| !shares.contains_key(seat));
                }
                self.done(statement, gen);
                self.out.push(SignOut::Signed { statement, gen, message, signature });
            }
            Err(_) => self.fail(id, env),
        }
    }

    /// The session ends without a signature: who is to blame?
    fn fail(&mut self, id: Hash, env: &SignEnv<'_>) {
        let Some(s) = self.sessions.remove(&id) else { return };
        self.failed = true;
        let mut faults = Vec::new();
        let mut late = Vec::new();
        if let (Some((package, _)), Some(key)) = (&s.package, self.keys.get(&s.gen)) {
            let message = (env.statement)(&s.statement).filter(|m| digest(m) == Ok(s.digest));
            for seat in package.seats().filter(|seat| *seat != self.me) {
                match s.shares.get(&seat).filter(|share| *share.package() == package.hash()) {
                    // only who led knows that all were sent this package
                    None => late.push(seat),
                    Some(share) => {
                        let bad = |m: &Vec<u8>| check_share(key.group(), m, package, seat, share).is_err();
                        if message.as_ref().is_some_and(bad) {
                            faults.push((seat, SignFault::BadShare));
                        }
                    }
                }
            }
        }
        for (seat, why) in faults {
            self.fault(seat, why, env.now);
        }
        if s.coordinator == self.me {
            late.into_iter().for_each(|seat| self.lags(seat, env.now));
            if let Some(job) = self.jobs.get_mut(&(s.statement, s.gen)) {
                job.again = true;
            }
        }
    }

    fn expire(&mut self, env: &SignEnv<'_>) {
        let over = |s: &Session| {
            env.now >= s.opened.saturating_add(SESSION_SECS)
                || s.package.as_ref().is_some_and(|(_, at)| env.now >= at.saturating_add(SHARE_SECS))
        };
        let gone: Vec<Hash> = self.sessions.iter().filter(|(_, s)| over(s)).map(|(id, _)| *id).collect();
        for id in gone {
            self.fail(id, env);
        }
    }

    /// Time passes.
    pub(crate) fn tick(&mut self, env: &SignEnv<'_>) -> Vec<SignOut> {
        self.expire(env);
        self.on_early(env);
        let own: Vec<Hash> = self.sessions.iter().filter(|(_, s)| s.coordinator == self.me).map(|(id, _)| *id).collect();
        for id in own {
            self.ask_again(&id, env);
            self.pack(id, env);
        }
        let named: Vec<Hash> = self.sessions.iter().filter(|(_, s)| s.package.is_some()).map(|(id, _)| *id).collect();
        for id in named {
            self.answer(id, env);
            self.combine(id, env);
        }
        self.lead(env);
        std::mem::take(&mut self.out)
    }

    /// Opens a session for each statement whose turn is this seat's.
    fn lead(&mut self, env: &SignEnv<'_>) {
        self.failed = false;
        // the one led longest ago first, or two could keep the rest waiting
        let mut jobs: Vec<_> = self.jobs.iter().map(|(k, j)| (j.led, *k, j.since, j.again)).collect();
        jobs.sort_unstable();
        for (led, (statement, gen), since, again) in jobs {
            if self.sessions.values().filter(|s| s.coordinator == self.me).count() >= PER_COORDINATOR {
                return;
            }
            if self.sessions.values().any(|s| s.coordinator == self.me && (s.statement, s.gen) == (statement, gen)) {
                continue;
            }
            let Some(t) = self.keys.get(&gen).map(|k| usize::from(k.group().t())) else { continue };
            let mut seats = (env.present)(gen);
            seats.push(self.me);
            seats.retain(|seat| (1..=self.n).contains(seat) && !self.faulty(*seat, env.now));
            // a place that moves may miss its turn, and two seats may take one:
            // either session gives the same text. So only what lasts moves it
            seats.sort_by_key(|seat| (*seat != self.me && !(env.able)(*seat), rank(&statement, *seat)));
            seats.dedup();
            if seats.len() < t {
                continue;
            }
            let count = u64::try_from(seats.len()).unwrap_or(1);
            let now = turn(env.now.saturating_sub(since), count);
            let mine = seats.iter().position(|seat| *seat == self.me).and_then(|at| u64::try_from(at).ok());
            if mine != Some(now % count) || led == Some(now) && !again {
                continue;
            }
            let Some(Truth { digest, .. }) = self.truth(&statement, gen, env) else { continue };
            let Some(random) = (env.random)() else { return };
            let session = session_id(*random, self.me);
            let ask = SignAsk { session, kind: statement.kind, gen, reference: statement.reference, digest };
            if self.enter(&ask, env).is_none() {
                continue;
            }
            if let Some(job) = self.jobs.get_mut(&(statement, gen)) {
                (job.led, job.again) = (Some(now), false);
            }
            self.out.push(SignOut::Send(DipFrame::Ask(ask)));
            self.send_commit(&session);
        }
    }
}
