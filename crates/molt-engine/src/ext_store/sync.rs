// SPDX-License-Identifier: GPL-3.0-or-later

//! Who lacks what: the peers' summaries, the wants this seat sends, and what
//! it serves. Knows hashes only, so it is the same for every book.

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use molt_net::ext_frames::{Hash, RowDigest, PART_LEN};
use sha2::{Digest, Sha256};

/// A summary goes out this often.
pub(crate) const SUMMARY_SECS: u64 = 900;
/// While not caught up, and the least between two of one seat.
pub(crate) const SUMMARY_MIN_SECS: u64 = 60;
/// An unanswered want is repeated after this; twice as long each time once
/// caught up.
pub(crate) const ASK_SECS: u64 = 45;
/// Records still arriving put a repetition off by at most this.
const ASK_MORE_SECS: u64 = 255;
/// Asked in vain this often, a row is left alone.
const TRIES: u8 = 6;
/// While not caught up: for a root held in part, and for one not held.
const TRIES_PART: u8 = 3;
const TRIES_UNKNOWN: u8 = 5;
/// A row left alone is asked for again after this.
const TRIES_RESET_SECS: u64 = 3_600;
/// What a peer lists anew this long after a first catch-up began was not there
/// as it began: it is asked for, but does not hold it up.
const LATE_SECS: u64 = 3_600;
/// A difference brings the next summary forward until it has been asked
/// for this often, or told this long.
const TELL_TRIES: u8 = 3;
const TELL_SECS: u64 = 300;
/// Roots asked for at one time.
const ASKED_MAX: usize = 128;
/// The next holder steps in after this.
pub(crate) const STEP_SECS: u64 = 15;
/// A record just sent answers every want for it.
const RESENT_SECS: u64 = 30;
/// Records per asker whose senders are remembered.
const TRIED_MAX: usize = 8_192;
/// Roots queued for one asker.
pub(crate) const SERVE_ROOTS_MAX: usize = 256;
/// Bytes one asker can draw per hour, beside the size of the store.
pub(crate) const SERVE_BYTES: u64 = 16 * 1024 * 1024;
/// Wants sent per hour for one peer's rows; more while not caught up.
pub(crate) const WANTS_PER_HOUR: u64 = 64;
const WANTS_CATCHING_UP: u64 = 720;
/// Frames taken from one sender: at once, and per second.
pub(crate) const FRAMES_BURST: u64 = 512;
pub(crate) const FRAMES_PER_SEC: u64 = 16;

/// An allowance that refills evenly to `cap` within `secs`.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Bucket {
    used: u64,
    at: u64,
}

impl Bucket {
    pub(crate) fn new(now: u64) -> Self {
        Self { used: 0, at: now }
    }

    /// Takes `cost` if it is there.
    pub(crate) fn take(&mut self, now: u64, cost: u64, cap: u64, secs: u64) -> bool {
        let back = u128::from(now.saturating_sub(self.at)) * u128::from(cap) / u128::from(secs.max(1));
        let back = u64::try_from(back).unwrap_or(u64::MAX);
        if back > 0 {
            self.used = self.used.saturating_sub(back);
            self.at = now;
        }
        if self.used.saturating_add(cost) > cap {
            return false;
        }
        self.used += cost;
        true
    }

    fn give_back(&mut self, cost: u64) {
        self.used = self.used.saturating_sub(cost);
    }
}

/// What this seat has of a root, for one comparison.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Mine {
    /// Records with this digest.
    Digest(RowDigest),
    /// Nothing.
    None,
    /// Deleted, and back once a peer has what this seat missed: it is asked
    /// for, and holds nothing up.
    Gone,
    /// Deleted or refused for good; never for want of room.
    Settled,
}

#[derive(Debug, Clone)]
struct Row {
    theirs: RowDigest,
    mine: Mine,
    tries: u8,
    /// The last try, also one nobody got.
    asked: u64,
    /// The question under way that names it: not asked before a relay took that.
    on_way: Option<u64>,
    /// Asked for in vain with the same records on both sides: no longer a
    /// difference to tell anybody of.
    old: bool,
    /// The same without the hourly fresh start: with many peers a row waits
    /// longer than that for its turn.
    asks: u8,
    /// Asked for [`TRIES`] times, and the last answer is overdue. Stays while
    /// both sides hold the same.
    spent: bool,
    /// The same for the first catch-up, which asks less often.
    vain: bool,
    /// It came and could not be kept, and was not asked for since.
    short: bool,
    /// Listed anew after [`LATE_SECS`].
    late: bool,
}

impl Row {
    /// Of `tries` one more is due once there may be room.
    fn refuse(&mut self, tries: u8) {
        (self.short, self.spent, self.vain, self.asks) = (true, false, false, self.asks.min(tries.saturating_sub(1)));
    }
}

/// How often a row is asked for before it is left alone.
fn tries(catching_up: bool, here: Mine) -> u8 {
    match here {
        _ if !catching_up => TRIES,
        Mine::None => TRIES_UNKNOWN,
        _ => TRIES_PART,
    }
}

struct Peer {
    gen: u64,
    /// The highest `gen` so far.
    top: u64,
    heard: u64,
    /// Their rows that differ from this seat's.
    diff: BTreeMap<Hash, Row>,
    /// The roots it lacks, as one hash, and since when.
    lacks: (Hash, u64),
    wants: Bucket,
    turn: u64,
}

struct Item {
    due: u64,
    rank: u64,
    /// The seat that serves first.
    first: String,
    /// Records the asker lacks, in serving order.
    lacks: VecDeque<Hash>,
}

struct Serve {
    items: BTreeMap<Hash, Item>,
    spent: Bucket,
    /// Which seats sent it a record, and when: asked for again, it did not
    /// get there.
    tried: BTreeMap<Hash, (u64, BTreeSet<String>)>,
}

/// A record others may be serving: its parts, and which went by.
struct Seen {
    len: u64,
    parts: Vec<Hash>,
    got: BTreeSet<usize>,
}

/// The state of the exchange; nothing of it is stored.
#[derive(Default)]
pub(crate) struct Sync {
    /// This seat has not caught up: it asks sooner and more.
    pub(crate) catching_up: bool,
    /// Since when, in this run of the program.
    since: Option<u64>,
    peers: BTreeMap<String, Peer>,
    serves: BTreeMap<String, Serve>,
    seen: BTreeMap<Hash, Seen>,
    sent: BTreeMap<Hash, u64>,
    inbound: BTreeMap<String, Bucket>,
    last_took: u64,
    turns: u64,
    /// The questions under way: whose listing they are from, and the roots.
    asking: BTreeMap<u64, (String, BTreeSet<Hash>)>,
    last_served: String,
}

impl Sync {
    /// Whether one more frame of `from` is taken now.
    pub(crate) fn admits(&mut self, from: &str, now: u64) -> bool {
        let b = self.inbound.entry(from.to_string()).or_insert_with(|| Bucket::new(now));
        b.take(now, 1, FRAMES_BURST, FRAMES_BURST / FRAMES_PER_SEC)
    }

    /// Takes a peer's listing. `None`: an older one than the last.
    /// `Some(true)`: the two stores differ.
    pub(crate) fn listing(
        &mut self,
        from: &str,
        (gen, rows): (u64, BTreeMap<Hash, RowDigest>),
        now: u64,
        held: &BTreeSet<Hash>,
        mine: impl Fn(&Hash) -> Mine,
    ) -> Option<bool> {
        let old = self.peers.get(from);
        if old.is_some_and(|p| gen <= p.gen && now.saturating_sub(p.heard) < TRIES_RESET_SECS) {
            return None;
        }
        // roots only this seat has; the peer asks once it hears so
        let mut only = Sha256::new();
        let mut any = false;
        for id in held.iter().filter(|id| !rows.contains_key(*id)) {
            only.update(id);
            any = true;
        }
        let only: Hash = only.finalize().into();
        let lacks = old.map(|p| p.lacks).filter(|(set, _)| *set == only).unwrap_or((only, now));
        let mut differs = any && now.saturating_sub(lacks.1) < TELL_SECS;
        // all of a first list counts, whenever it comes
        let late = old.is_some() && self.since.is_some_and(|at| now.saturating_sub(at) >= LATE_SECS);
        let mut diff = BTreeMap::new();
        for (id, theirs) in rows {
            let here = mine(&id);
            if here == Mine::Settled || here == Mine::Digest(theirs) {
                continue;
            }
            let before = old.and_then(|p| p.diff.get(&id)).filter(|r| r.theirs == theirs && r.mine == here);
            let mut row = before.cloned().unwrap_or(Row { theirs, mine: here, tries: 0, asked: 0, on_way: None, old: false, asks: 0, spent: false, vain: false, short: false, late });
            row.old |= row.tries >= TELL_TRIES;
            if now.saturating_sub(row.asked) >= TRIES_RESET_SECS {
                row.tries = 0;
            }
            differs |= !row.old;
            diff.insert(id, row);
        }
        let p = self.peers.entry(from.to_string()).or_insert_with(|| Peer {
            gen,
            top: gen,
            heard: now,
            diff: BTreeMap::new(),
            lacks,
            wants: Bucket::new(now),
            turn: 0,
        });
        (p.gen, p.top, p.heard, p.diff, p.lacks) = (gen, p.top.max(gen), now, diff, lacks);
        Some(differs)
    }

    /// Whether `from` never listed under so high a number: an old listing may
    /// be taken again after a while, but says nothing of now.
    pub(crate) fn is_news(&self, from: &str, gen: u64) -> bool {
        self.peers.get(from).map_or(true, |p| gen > p.top)
    }

    /// The newest list of each peer, by its number.
    pub(crate) fn tops(&self) -> BTreeMap<String, u64> {
        self.peers.iter().map(|(from, p)| (from.clone(), p.top)).collect()
    }

    /// Whether `from` listed again since `since`, which [`Self::tops`] gave.
    pub(crate) fn listed_since(&self, from: &str, since: &BTreeMap<String, u64>) -> bool {
        since.get(from).map_or(true, |gen| self.peers.get(from).is_some_and(|p| p.top > *gen))
    }

    /// A record of `id` came and this seat could not keep it, whoever sent it:
    /// asking in vain is not what keeps it away.
    pub(crate) fn turned_away(&mut self, id: &Hash) {
        for row in self.peers.values_mut().filter_map(|p| p.diff.get_mut(id)) {
            row.refuse(tries(self.catching_up, row.mine));
        }
    }

    /// What became of a question. Only one a relay `took` was asked; the rows of
    /// any other rest as after an answer that did not come.
    pub(crate) fn asked(&mut self, question: u64, took: bool, now: u64) {
        let Some((from, ids)) = self.asking.remove(&question) else { return };
        let Some(p) = self.peers.get_mut(&from) else { return };
        if !took {
            p.wants.give_back(1);
        }
        for id in ids {
            let Some(row) = p.diff.get_mut(&id).filter(|r| r.on_way == Some(question)) else { continue };
            (row.on_way, row.asked) = (None, now);
            if took {
                (row.tries, row.asks) = (row.tries.saturating_add(1), row.asks.saturating_add(1));
                if row.short {
                    // the answer was here first, and could not be kept
                    row.refuse(tries(self.catching_up, row.mine));
                }
            }
        }
    }

    /// The disk took nothing for a while: the answers to the questions under
    /// way may have been turned away, so none was asked.
    pub(crate) fn void(&mut self) {
        for (question, (from, ids)) in std::mem::take(&mut self.asking) {
            let Some(p) = self.peers.get_mut(&from) else { continue };
            for id in ids {
                if let Some(row) = p.diff.get_mut(&id).filter(|r| r.on_way == Some(question)) {
                    row.on_way = None;
                }
            }
        }
    }

    /// A record was taken: what was asked for is still coming.
    pub(crate) fn took(&mut self, now: u64) {
        self.last_took = now;
    }

    fn waits(&self, row: &Row, now: u64) -> bool {
        let step = if self.catching_up { ASK_SECS } else { ASK_SECS << row.tries.saturating_sub(1).min(TRIES) };
        let since = row.asked.max(self.last_took.min(row.asked.saturating_add(ASK_MORE_SECS)));
        row.on_way.is_some() || row.asked > 0 && now < since.saturating_add(step)
    }

    /// Drops the rows that are settled by now and counts the peers whose last
    /// listing is met: each row that is not has been asked for in vain, not all
    /// of them at the same time, or is late. `full` says there was no room for a root as
    /// a peer sent it.
    pub(crate) fn settle(&mut self, now: u64, mine: impl Fn(&Hash) -> Mine, full: impl Fn(&Hash, &str) -> bool) -> usize {
        self.since = self.catching_up.then(|| self.since.unwrap_or(now));
        let mut peers = std::mem::take(&mut self.peers);
        for (from, p) in &mut peers {
            p.diff.retain(|id, row| {
                let here = mine(id);
                if here != row.mine {
                    // something came: the rest may too
                    (row.mine, row.tries, row.asks) = (here, row.tries.min(1), row.asks.min(1));
                    (row.spent, row.vain, row.short) = (false, false, false);
                }
                here != Mine::Settled && here != Mine::Digest(row.theirs)
            });
            for (id, row) in &mut p.diff {
                if full(id, from) {
                    row.refuse(tries(self.catching_up, row.mine));
                } else if !self.waits(row, now) {
                    row.spent |= row.asks >= TRIES;
                    row.vain |= row.asks >= tries(self.catching_up, row.mine);
                }
            }
        }
        self.peers = peers;
        self.peers.values().filter(|p| p.diff.values().all(|row| row.vain || row.late || row.mine == Mine::Gone)).count()
    }

    /// Whether it was asked for in vain as often as it is.
    fn given_up(&self, row: &Row) -> bool {
        row.spent || self.catching_up && row.vain
    }

    /// Of `heard`: how many listed nothing that may still come, and how many
    /// more only what there is no room for.
    pub(crate) fn compared<'a>(&self, heard: impl Iterator<Item = &'a String>, full: impl Fn(&Hash, &str) -> bool) -> (usize, usize) {
        let (mut done, mut short) = (0, 0);
        for (from, p) in heard.filter_map(|m| Some((m, self.peers.get(m)?))) {
            let mut open = p.diff.iter().filter(|(_, r)| !self.given_up(r) && r.mine != Mine::Gone).peekable();
            if open.peek().is_none() {
                done += 1;
            } else if open.all(|(id, r)| r.short || full(id, from)) {
                short += 1;
            }
        }
        (done, short)
    }

    /// The seats that listed something.
    pub(crate) fn listers(&self) -> impl Iterator<Item = &String> {
        self.peers.keys()
    }

    /// The roots `from` has in another state that are still asked for.
    pub(crate) fn fetching(&self, from: &str) -> impl Iterator<Item = Hash> + '_ {
        let rows = self.peers.get(from).into_iter().flat_map(|p| &p.diff);
        rows.filter(|(_, r)| !self.given_up(r) && r.mine != Mine::Gone).map(|(id, _)| *id)
    }

    /// Whether `id` is one of them.
    pub(crate) fn is_fetching(&self, from: &str, id: &Hash) -> bool {
        self.peers.get(from).and_then(|p| p.diff.get(id)).is_some_and(|r| !self.given_up(r) && r.mine != Mine::Gone)
    }

    /// The roots `from` listed that are not here; `None`: it listed nothing
    /// yet.
    pub(crate) fn missing(&self, from: &str) -> Option<Vec<Hash>> {
        let rows = &self.peers.get(from)?.diff;
        Some(rows.iter().filter(|(_, r)| r.mine == Mine::None).map(|(id, _)| *id).collect())
    }

    /// Whether a peer listed `id` as this seat lacked it.
    pub(crate) fn lists(&self, id: &Hash) -> bool {
        self.peers.values().any(|p| p.diff.get(id).is_some_and(|r| r.mine == Mine::None))
    }

    /// Whether a peer listed `id`, which this seat does not hold and still
    /// asks for.
    pub(crate) fn lacks(&self, id: &Hash) -> bool {
        let row = |p: &Peer| p.diff.get(id).is_some_and(|r| r.mine == Mine::None && r.tries < tries(self.catching_up, r.mine));
        self.peers.values().any(row)
    }

    /// The roots to ask for next, all from one peer's listing; at most
    /// `max`, and no more than the `room` hashes their records take. Those asked
    /// for in vain have their turn after all others, or they would take it; of
    /// each kind the one asked longest ago comes first. [`Self::asked`] has to
    /// hear what became of the question, named by its number.
    pub(crate) fn next_want(
        &mut self,
        now: u64,
        max: usize,
        records: impl Fn(&Hash) -> usize,
        room: usize,
        full: impl Fn(&Hash, &str) -> bool,
    ) -> Option<(u64, BTreeSet<Hash>)> {
        let mut busy = BTreeSet::new();
        for p in self.peers.values() {
            busy.extend(p.diff.iter().filter(|(_, r)| self.waits(r, now)).map(|(id, _)| *id));
        }
        let places = max.min(ASKED_MAX.saturating_sub(busy.len()));
        if places == 0 {
            return None;
        }
        let mut order: Vec<_> = self.peers.iter().filter(|(_, p)| !p.diff.is_empty()).map(|(m, p)| (p.turn, m.clone())).collect();
        order.sort();
        let wants = if self.catching_up { WANTS_CATCHING_UP } else { WANTS_PER_HOUR };
        for (again, member) in [false, true].into_iter().flat_map(|again| order.iter().map(move |(_, m)| (again, m))) {
            let Some(p) = self.peers.get(member) else { continue };
            let mut first: BTreeSet<(u64, Hash)> = BTreeSet::new();
            for (id, row) in &p.diff {
                let in_vain = if self.catching_up { row.vain } else { row.spent };
                if in_vain != again || row.tries >= tries(self.catching_up, row.mine) {
                    continue;
                }
                let at = (row.asked, *id);
                let late = first.len() >= places && first.last().is_some_and(|last| *last < at);
                if late || busy.contains(id) || full(id, member) {
                    continue;
                }
                first.insert(at);
                if first.len() > places {
                    first.pop_last();
                }
            }
            let mut ids = BTreeSet::new();
            let mut used = 0;
            for (_, id) in first {
                used += records(&id);
                if !ids.is_empty() && used > room {
                    break;
                }
                ids.insert(id);
            }
            let Some(p) = self.peers.get_mut(member) else { continue };
            if ids.is_empty() || !p.wants.take(now, 1, wants, 3_600) {
                continue;
            }
            self.turns += 1;
            p.turn = self.turns;
            for id in &ids {
                if let Some(row) = p.diff.get_mut(id) {
                    (row.on_way, row.short) = (Some(self.turns), false);
                }
            }
            self.asking.insert(self.turns, (member.clone(), ids.clone()));
            return Some((self.turns, ids));
        }
        None
    }

    /// Queues what `asker` lacks of `root`. `online` are the seats that may
    /// serve, sorted: the root picks who starts, the others stand by.
    pub(crate) fn queue(
        &mut self,
        asker: &str,
        root: Hash,
        lacks: Vec<Hash>,
        now: u64,
        me: &str,
        online: &[String],
    ) {
        self.sent.retain(|_, at| now.saturating_sub(*at) < RESENT_SECS);
        let lacks: VecDeque<Hash> = lacks.into_iter().filter(|h| !self.sent.contains_key(h)).collect();
        let serve =
            self.serves.entry(asker.to_string()).or_insert_with(|| Serve {
                items: BTreeMap::new(),
                spent: Bucket::new(now),
                tried: BTreeMap::new(),
            });
        serve.tried.retain(|_, (at, _)| now.saturating_sub(*at) < TRIES_RESET_SECS);
        if lacks.is_empty() {
            serve.items.remove(&root);
            return;
        }
        if serve.items.len() >= SERVE_ROOTS_MAX && !serve.items.contains_key(&root) {
            return;
        }
        let seats: Vec<&String> = online.iter().filter(|m| *m != asker).collect();
        let n = seats.len().max(1);
        let first = usize::from(root[0]) % n;
        let at = seats.iter().position(|m| *m == me).unwrap_or(0);
        let rank = u64::try_from((at + n - first) % n).unwrap_or(0);
        let first = seats.get(first).map_or(String::new(), |m| (*m).clone());
        serve.items.insert(root, Item { due: now + rank * STEP_SECS, rank, first, lacks });
    }

    /// The next record to serve, the askers in turn. One that `waits` holds up
    /// no other.
    pub(crate) fn next_serve(&mut self, now: u64, waits: impl Fn(&Hash) -> bool) -> Option<Hash> {
        let after = |m: &String| *m > self.last_served;
        let order: Vec<String> =
            self.serves.keys().filter(|m| after(m)).chain(self.serves.keys().filter(|m| !after(m))).cloned().collect();
        for asker in order {
            let Some(serve) = self.serves.get(&asker) else { continue };
            let ready = |i: &Item| Some(((i.rank, i.due), *i.lacks.iter().find(|h| !waits(h))?));
            let next = serve.items.values().filter(|i| i.due <= now).filter_map(ready).min_by_key(|(first, _)| *first);
            if let Some((_, hash)) = next {
                self.last_served = asker;
                return Some(hash);
            }
        }
        None
    }

    /// `hash` went out whole, from here or `by` another seat: nobody needs
    /// it twice, but an asker that asks again after `by` sent it waits for
    /// another. Whoever asked for it is charged. `false`: every asker has
    /// spent its share, so it is not to be sent.
    pub(crate) fn served(&mut self, hash: &Hash, by: Option<&str>, (len, store): (u64, u64), now: u64) -> bool {
        let cap = SERVE_BYTES.saturating_add(store);
        let mut paid = false;
        for serve in self.serves.values_mut() {
            if by.is_some_and(|by| serve.tried.get(hash).is_some_and(|(_, seats)| seats.contains(by))) {
                continue;
            }
            let mut asked = false;
            for item in serve.items.values_mut() {
                let before = item.lacks.len();
                item.lacks.retain(|h| h != hash);
                asked |= item.lacks.len() != before;
            }
            if asked {
                paid |= serve.spent.take(now, len, cap, 3_600);
                if let Some(by) = by.filter(|_| serve.tried.len() < TRIED_MAX || serve.tried.contains_key(hash)) {
                    let tried = serve.tried.entry(*hash).or_insert((now, BTreeSet::new()));
                    tried.0 = now;
                    tried.1.insert(by.to_string());
                }
            }
            serve.items.retain(|_, i| !i.lacks.is_empty());
            for item in serve.items.values_mut().filter(|i| asked && by == Some(i.first.as_str())) {
                // it is at work: the rest will come too
                item.due = item.due.max(now + item.rank * STEP_SECS);
            }
        }
        self.seen.remove(hash);
        if paid {
            self.sent.insert(*hash, now);
        }
        paid
    }

    /// A record that is no longer held is nobody's to serve.
    pub(crate) fn forget(&mut self, hash: &Hash) {
        self.seen.remove(hash);
        for serve in self.serves.values_mut() {
            for item in serve.items.values_mut() {
                item.lacks.retain(|h| h != hash);
            }
            serve.items.retain(|_, i| !i.lacks.is_empty());
        }
    }

    /// Whether this seat has `hash` queued for anybody.
    pub(crate) fn queued(&self, hash: &Hash) -> bool {
        self.serves.values().any(|s| s.items.values().any(|i| i.lacks.contains(hash)))
    }

    /// Notes a part another seat serves. `bytes` reads the record, once: a
    /// part counts only when it is the real one, so nobody can silence the
    /// others with junk. The record's length once all have gone by.
    pub(crate) fn part_by_other(
        &mut self,
        hash: &Hash,
        (index, part): (usize, &[u8]),
        bytes: impl FnOnce() -> Option<Vec<u8>>,
    ) -> Option<u64> {
        if !self.seen.contains_key(hash) {
            let b = bytes()?;
            let len = u64::try_from(b.len()).unwrap_or(u64::MAX);
            let parts = b.chunks(PART_LEN).map(|c| Sha256::digest(c).into()).collect();
            self.seen.insert(*hash, Seen { len, parts, got: BTreeSet::new() });
        }
        let seen = self.seen.get_mut(hash)?;
        if seen.parts.get(index).is_some_and(|want| Sha256::digest(part)[..] == *want) {
            seen.got.insert(index);
        }
        (seen.got.len() == seen.parts.len()).then_some(seen.len)
    }

    /// Forgets the parts seen of records nobody waits for any more.
    pub(crate) fn prune(&mut self) {
        let stale: Vec<Hash> = self.seen.keys().filter(|h| !self.queued(h)).copied().collect();
        for hash in stale {
            self.seen.remove(&hash);
        }
    }

    /// How often each root `from` listed was asked for.
    #[cfg(test)]
    pub(crate) fn asks(&self, from: &str) -> BTreeMap<Hash, u8> {
        self.peers.get(from).map(|p| p.diff.iter().map(|(id, r)| (*id, r.asks)).collect()).unwrap_or_default()
    }

    /// Roots queued for `asker`.
    #[cfg(test)]
    pub(crate) fn queued_for(&self, asker: &str) -> usize {
        self.serves.get(asker).map_or(0, |s| s.items.len())
    }
}

#[cfg(test)]
mod tests {
    use molt_net::ext_frames::SUMMARY_ROWS_MAX;

    use super::*;

    /// One question, and a relay took it.
    fn ask(s: &mut Sync, now: u64) -> BTreeSet<Hash> {
        let Some((question, ids)) = s.next_want(now, 32, |_| 1, 1_024, |_, _| false) else { return BTreeSet::new() };
        s.asked(question, true, now);
        ids
    }

    /// Nobody gives what all of them list; each is asked in its turn.
    #[test]
    fn a_comparison_ends_however_many_peers_there_are() {
        for peers in [1_u8, 2, 6, 12] {
            let (mut s, id) = (Sync::default(), [7; 32]);
            let names: BTreeSet<String> = (0..peers).map(|n| format!("p{n}")).collect();
            let (mut now, mut asked, mut ended) = (1_000_000, 0, None);
            for beat in 0..100_000_u64 {
                now += 1;
                if beat % 900 == 0 {
                    for from in &names {
                        s.listing(from, (now, BTreeMap::from([(id, [1; 16])])), now, &BTreeSet::new(), |_| Mine::None);
                    }
                }
                s.settle(now, |_| Mine::None, |_, _| false);
                if s.compared(names.iter(), |_, _| false) == (names.len(), 0) {
                    ended = Some(beat);
                    break;
                }
                asked += ask(&mut s, now).len();
            }
            assert!(ended.is_some() && asked >= usize::from(peers) * usize::from(TRIES), "{peers} peers: {ended:?} after {asked}");
        }
    }

    #[test]
    fn what_finds_no_room_is_neither_here_nor_coming() {
        let (mut s, id, p) = (Sync::default(), [7; 32], "p".to_string());
        s.listing("p", (1, BTreeMap::from([(id, [1; 16])])), 1, &BTreeSet::new(), |_| Mine::None);
        assert_eq!(s.compared([&p].into_iter(), |_, _| true), (0, 1));
        assert_eq!(s.compared([&p].into_iter(), |_, _| false), (0, 0));
        s.turned_away(&id);
        assert_eq!(s.compared([&p].into_iter(), |_, _| false), (0, 1));
        assert_eq!(ask(&mut s, 2).len(), 1);
        assert_eq!(s.compared([&p].into_iter(), |_, _| false), (0, 0), "it may come now");
    }

    /// Any number is well formed, also the last one.
    #[test]
    fn a_peer_may_list_under_the_highest_number() {
        let mut s = Sync::default();
        let p = "p".to_string();
        for (gen, after) in [(u64::MAX - 1, u64::MAX), (u64::MAX, u64::MAX)] {
            s.listing(&p, (gen, BTreeMap::new()), 1, &BTreeSet::new(), |_| Mine::None);
            let since = s.tops();
            assert!(!s.listed_since(&p, &since));
            s.listing(&p, (after, BTreeMap::new()), 2, &BTreeSet::new(), |_| Mine::None);
            assert_eq!(s.listed_since(&p, &since), after > gen);
        }
    }

    /// The last answer came and found no room.
    #[test]
    fn no_room_outranks_asking_in_vain() {
        let (mut s, id, p) = (Sync::default(), [7; 32], "p".to_string());
        let list = |s: &mut Sync, now| s.listing("p", (now, BTreeMap::from([(id, [1; 16])])), now, &BTreeSet::new(), |_| Mine::None);
        list(&mut s, 1_000_000);
        let (mut now, mut asked) = (1_000_000, 0);
        while asked < TRIES {
            now += 1;
            s.settle(now, |_| Mine::None, |_, _| false);
            asked += u8::try_from(ask(&mut s, now).len()).expect("few");
        }
        for _ in 0..5_000 {
            now += 1;
            s.settle(now, |_| Mine::None, |_, _| true);
        }
        assert_eq!(s.compared([&p].into_iter(), |_, _| true), (0, 1));
        // room again: it is asked for before it counts as given up
        s.settle(now, |_| Mine::None, |_, _| false);
        assert_eq!(s.compared([&p].into_iter(), |_, _| false).0, 0);
        list(&mut s, now);
        assert_eq!(ask(&mut s, now).len(), 1);
        now += 5_000;
        s.settle(now, |_| Mine::None, |_, _| false);
        assert_eq!(s.compared([&p].into_iter(), |_, _| false), (1, 0));
    }

    /// Far more roots than are asked for at once, and none is given.
    #[test]
    fn every_root_has_its_turn() {
        let count = 4 * ASKED_MAX + 1;
        let rows: BTreeMap<Hash, RowDigest> = (0..count).map(|n| (Sha256::digest(n.to_le_bytes()).into(), [1; 16])).collect();
        let (mut s, p) = (Sync::default(), "p".to_string());
        let (mut asked, mut ended) = (BTreeSet::new(), None);
        for beat in 0..20_000_u64 {
            let now = 1_000_000 + 5 * beat;
            if beat % 180 == 0 {
                s.listing("p", (now, rows.clone()), now, &BTreeSet::new(), |_| Mine::None);
            }
            s.settle(now, |_| Mine::None, |_, _| false);
            if s.compared([&p].into_iter(), |_, _| false) == (1, 0) {
                ended = Some(5 * beat);
                break;
            }
            asked.extend(ask(&mut s, now));
        }
        assert_eq!(asked.len(), count);
        assert!(ended.is_some_and(|secs| secs < 6 * 3_600), "{ended:?}");
    }

    fn many(count: usize) -> BTreeMap<Hash, RowDigest> {
        (0..count).map(|n| (Sha256::digest(n.to_le_bytes()).into(), [1; 16])).collect()
    }

    /// As many as a peer may list, and none is given.
    #[test]
    fn a_first_catch_up_ends_however_much_is_asked_in_vain() {
        let rows = many(SUMMARY_ROWS_MAX);
        let mut s = Sync { catching_up: true, ..Sync::default() };
        let (mut asked, mut ended) = (BTreeMap::<Hash, u8>::new(), None);
        for beat in 0..2_880_u64 {
            let now = 1_000_000 + 15 * beat;
            if beat % 20 == 0 {
                s.listing("p", (now, rows.clone()), now, &BTreeSet::new(), |_| Mine::None);
            }
            if s.settle(now, |_| Mine::None, |_, _| false) == 1 {
                ended = Some(15 * beat);
                break;
            }
            for id in (0..8).flat_map(|_| ask(&mut s, now)).collect::<Vec<_>>() {
                *asked.entry(id).or_default() += 1;
            }
        }
        assert_eq!(asked.len(), rows.len());
        assert!(asked.values().all(|n| *n >= TRIES_UNKNOWN), "{:?}", asked.values().min());
        assert!(ended.is_some(), "never");
    }

    /// Somebody may have them by now.
    #[test]
    fn the_one_asked_longest_ago_comes_first() {
        let rows = many(8 * ASKED_MAX);
        let (mut s, p) = (Sync::default(), "p".to_string());
        let mut last: BTreeMap<Hash, u64> = BTreeMap::new();
        let (mut done, mut again) = (None, None);
        for beat in 0..12_000_u64 {
            let now = 1_000_000 + 5 * beat;
            if beat % 180 == 0 {
                s.listing("p", (now, rows.clone()), now, &BTreeSet::new(), |_| Mine::None);
            }
            s.settle(now, |_| Mine::None, |_, _| false);
            if done.is_none() && s.compared([&p].into_iter(), |_, _| false) == (1, 0) {
                done = Some(now);
            }
            last.extend(ask(&mut s, now).into_iter().map(|id| (id, now)));
            if done.is_some_and(|at| last.values().all(|t| *t > at)) {
                again = Some(now);
                break;
            }
        }
        let left = last.values().filter(|t| Some(**t) <= done).count();
        assert!(done.is_some() && again.is_some(), "{left} were not asked for again after {done:?}");
    }

    /// Until it is known what became of the question.
    #[test]
    fn a_question_under_way_was_not_asked() {
        let (mut s, id, p) = (Sync::default(), [7; 32], "p".to_string());
        let mut now = 1_000_000;
        s.listing("p", (now, BTreeMap::from([(id, [1; 16])])), now, &BTreeSet::new(), |_| Mine::None);
        for n in 0..TRIES {
            now += 5_000;
            s.settle(now, |_| Mine::None, |_, _| false);
            assert_eq!(s.compared([&p].into_iter(), |_, _| false), (0, 0), "{n} times");
            let (lost, _) = s.next_want(now, 8, |_| 1, 8, |_, _| false).expect("due");
            assert!(s.next_want(now + 5_000, 8, |_| 1, 8, |_, _| false).is_none(), "one at a time");
            s.asked(lost, false, now);
            now += 5_000;
            let (question, _) = s.next_want(now, 8, |_| 1, 8, |_, _| false).expect("again");
            // the listing comes again meanwhile
            s.listing("p", (now, BTreeMap::from([(id, [1; 16])])), now, &BTreeSet::new(), |_| Mine::None);
            now += 5_000;
            s.settle(now, |_| Mine::None, |_, _| false);
            assert_eq!(s.compared([&p].into_iter(), |_, _| false), (0, 0), "{n} times");
            s.asked(question, true, now);
        }
        s.settle(now + 5_000, |_| Mine::None, |_, _| false);
        assert_eq!(s.compared([&p].into_iter(), |_, _| false), (1, 0));
        assert!(s.asking.is_empty());
    }

    /// The answer to the last question was here before word of the question.
    #[test]
    fn an_answer_turned_away_early_is_not_in_vain() {
        let (mut s, id, p) = (Sync::default(), [7; 32], "p".to_string());
        let mut now = 1_000_000;
        s.listing("p", (now, BTreeMap::from([(id, [1; 16])])), now, &BTreeSet::new(), |_| Mine::None);
        for _ in 1..TRIES {
            now += 5_000;
            assert_eq!(ask(&mut s, now).len(), 1);
        }
        now += 5_000;
        let (question, _) = s.next_want(now, 8, |_| 1, 8, |_, _| false).expect("the last");
        s.turned_away(&id);
        s.asked(question, true, now);
        s.settle(now + 5_000, |_| Mine::None, |_, _| false);
        assert_eq!(s.compared([&p].into_iter(), |_, _| false), (0, 1));
    }

    /// Also the last one the first catch-up asks: it came, and found no room.
    #[test]
    fn a_first_catch_up_asks_again_for_what_was_turned_away() {
        for (here, tries) in [(Mine::None, TRIES_UNKNOWN), (Mine::Digest([2; 16]), TRIES_PART)] {
            let (mut s, id) = (Sync { catching_up: true, ..Sync::default() }, [7; 32]);
            let list = |s: &mut Sync, now| s.listing("p", (now, BTreeMap::from([(id, [1; 16])])), now, &BTreeSet::new(), |_| here);
            let mut now = 1_000_000;
            list(&mut s, now);
            for _ in 0..tries {
                now += 100;
                assert_eq!(s.settle(now, |_| here, |_, _| false), 0);
                assert_eq!(ask(&mut s, now).len(), 1);
            }
            s.turned_away(&id);
            for full in [true, false] {
                now += 300;
                assert_eq!(s.settle(now, |_| here, |_, _| full), 0, "{tries}: full {full}");
            }
            now += TRIES_RESET_SECS;
            list(&mut s, now);
            assert_eq!(s.settle(now, |_| here, |_, _| false), 0);
            let (question, _) = s.next_want(now, 8, |_| 1, 8, |_, _| false).expect("once more");
            assert_eq!(s.settle(now + 5_000, |_| here, |_, _| false), 0, "nobody got it yet");
            s.asked(question, true, now);
            assert_eq!(s.settle(now + 5_000, |_| here, |_, _| false), 1);
        }
    }

    /// Its last list counts, not one before.
    #[test]
    fn a_peer_with_something_new_is_not_met() {
        let mut s = Sync { catching_up: true, ..Sync::default() };
        let (one, mut now) = (BTreeMap::from([([7; 32], [1; 16])]), 1_000_000);
        let list = |s: &mut Sync, from: &str, rows: &BTreeMap<Hash, RowDigest>, now| s.listing(from, (now, rows.clone()), now, &BTreeSet::new(), |_| Mine::None);
        list(&mut s, "b", &BTreeMap::new(), now);
        assert_eq!(s.settle(now, |_| Mine::None, |_, _| false), 1);
        now += 60;
        list(&mut s, "b", &one, now);
        list(&mut s, "c", &BTreeMap::new(), now);
        assert_eq!(s.settle(now, |_| Mine::None, |_, _| false), 1, "only c");
        for _ in 0..TRIES_UNKNOWN {
            now += 100;
            list(&mut s, "b", &one, now);
            assert_eq!(s.settle(now, |_| Mine::None, |_, _| false), 1);
            ask(&mut s, now);
        }
        assert_eq!(s.settle(now + 100, |_| Mine::None, |_, _| false), 2);
    }

    /// Two peers list one more every ten seconds, and give it when asked.
    #[test]
    fn a_first_catch_up_ends_while_others_write() {
        let mut s = Sync { catching_up: true, ..Sync::default() };
        let (mut held, mut coming) = (BTreeSet::new(), Vec::<(u64, Hash)>::new());
        let row = |n: u64| -> Hash { Sha256::digest(n.to_le_bytes()).into() };
        let mut ended = None;
        for beat in 0..7_200_u64 {
            let now = 1_000_000 + beat;
            coming.retain(|(at, id)| *at > now || !held.insert(*id));
            let mine = |id: &Hash| if held.contains(id) { Mine::Digest([1; 16]) } else { Mine::None };
            for (from, at) in [("b", 0), ("c", 25)] {
                if beat % 60 == at {
                    let rows = (0..2_000 + beat / 10).map(|n| (row(n), [1; 16])).collect();
                    s.listing(from, (now, rows), now, &held, mine);
                }
            }
            if beat > 25 && s.settle(now, mine, |_, _| false) == 2 {
                ended = Some(beat);
                break;
            }
            coming.extend(ask(&mut s, now).into_iter().map(|id| (now + 10, id)));
        }
        assert!(ended.is_some(), "never");
    }

    /// One more every ten seconds, and nobody gives any: those of the first hour
    /// are each asked for in vain, the later ones hold nothing up.
    #[test]
    fn a_first_catch_up_ends_though_new_ones_never_come() {
        let mut s = Sync { catching_up: true, ..Sync::default() };
        let row = |n: u64| -> Hash { Sha256::digest(n.to_le_bytes()).into() };
        let (mut asked, mut ended) = (BTreeMap::<Hash, u8>::new(), None);
        for beat in 0..6 * 3_600_u64 {
            let now = 1_000_000 + beat;
            if beat % 60 == 0 {
                let rows = (0..10 + beat / 10).map(|n| (row(n), [1; 16])).collect();
                s.listing("b", (now, rows), now, &BTreeSet::new(), |_| Mine::None);
            }
            if s.settle(now, |_| Mine::None, |_, _| false) == 1 {
                ended = Some(beat);
                break;
            }
            for id in ask(&mut s, now) {
                *asked.entry(id).or_default() += 1;
            }
        }
        assert!(ended.is_some_and(|secs| secs > 3_600), "{ended:?}");
        assert!((0..360).all(|n| asked.get(&row(n)).is_some_and(|n| *n >= TRIES_UNKNOWN)));
    }
}
