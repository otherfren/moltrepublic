// SPDX-License-Identifier: GPL-3.0-or-later

//! The delivery guarantee's engine side
//! (`docs_archive/transport/delivery_guarantee.md`): the per-sender accept
//! windows and their debounced persists, the G7 in-order park, the ACK
//! flush and the group claim sheet, the live MLS-ratchet persist, and the
//! delivery tick that drives all of it. `cmd_net_delivered` is the accept
//! point; what an accepted envelope DOES is [`super::ingest`].

use super::*;

pub(super) mod early;
use early::{EarlyRanges, here};

/// Debounce for persisting the receive-side accept windows (delivery
/// guarantee §4.7): at most one `transport.state` merge per this many
/// seconds, riding the presence tick; a clean close always flushes.
const ACCEPT_SAVE_SECS: u64 = 5;

/// Delivery-ACK debounce (§4.3): an accepted or duplicate delivery arms an
/// ack to its sender no later than this many seconds out; a burst inside
/// the window is answered by ONE ack frame.
pub(super) const ACK_DEBOUNCE_SECS: u64 = 3;
/// A sheet that did not leave is said again after this long.
const ACK_AGAIN_SECS: u64 = 10;

/// Debounce for the live MLS-ratchet persist (§4.6 / E6): with mesh traffic,
/// the current ratchet reaches `transport.state` at least this often — the
/// hard-kill regression window.
const MLS_PERSIST_SECS: u64 = 10;

/// G7 (§10): bytes of decrypted, not yet applied envelopes kept across all
/// senders; past it the highest seq of the largest buffer is shed (it stays
/// owed: the listing and the sender's rounds bring it back).
pub(crate) const HOLD_BYTES_MAX: usize = 64 * 1024 * 1024;

/// A seq missing this long is asked for; younger gaps are mostly a
/// newest-first relay replay filling itself.
const GAP_ASK_AFTER_SECS: u64 = 2;

/// Re-ask a sender's still-missing seqs (and its listing) this often.
const GAP_ASK_EVERY_SECS: u64 = 10;

/// Relay skew after evidence that the gap will not fill (the sender
/// re-published it, or a resend round passed over it): settled after this.
pub(crate) const GAP_PASS_GRACE_SECS: u64 = 5;

/// Release order on missing frames after this wait. Only an already
/// delivered chat reference can also be accepted at the bound.
pub(crate) const GAP_FALLBACK_SECS: u64 = 60;

/// Missing and settled seqs tracked per sender (each); past it the lowest
/// missing one is settled.
const SETTLED_MAX: usize = 1024;

/// Seqs above the frontier remembered as seen this session, per sender.
const SESSION_MAX: usize = 65_536;

/// Re-publications of a listed seq that never landed before it is given up.
const LISTED_TRIES: u8 = 3;

/// Seqs a sender said it re-published that are tracked until they land.
const TOLD_MAX: usize = 4096;

/// Listing asks of ours a sender leaves unanswered before its repeats count
/// as resend rounds again (§10(c)): it answers every listing ask, so it is
/// no longer filling our gap. Named asks never count - a refused or
/// budget-cut one gets no answer at all.
const ANSWER_AGES_AFTER_ASKS: u32 = 3;

/// The open probe (§13): one switch, independent of the `behind` signal.
pub(crate) const OPEN_PROBE: bool = false;

/// The highest stream position a peer may name. A log counts its events up
/// from 1, so 2^40 is 34 years at a thousand a second; absolute, not
/// relative to the frontier, because an honest jump has no width limit.
const STREAM_POS_MAX: u64 = 1 << 40;

/// The probe's re-ask interval grows from [`GAP_ASK_EVERY_SECS`] to this.
const PROBE_EVERY_MAX_SECS: u64 = 600;

/// A stream counts as behind once its hold or gap is this old.
const BEHIND_AFTER_SECS: u64 = 10;

/// Repeats from one seat that make a hint.
const DUP_EPISODE_MIN: u32 = 32;

/// A hold warns first after this long, then at most once per
/// [`HOLD_WARN_EVERY_SECS`] - one INFO line followed by silence hid the
/// 2026-11-27 deadlock for four hours.
pub(crate) const HOLD_WARN_AFTER_SECS: u64 = 120;

/// The floor of the gap between two hold warnings.
pub(crate) const HOLD_WARN_EVERY_SECS: u64 = 600;

/// A reset window whose frontier stood still this long names its remedy:
/// a re-fetch that still walks must not be skipped.
pub(crate) const REMEDY_AFTER_SECS: u64 = 1_800;

/// One seat's run of frames a legacy window drops as already seen, while
/// nothing of that seat was accepted this session.
#[derive(Debug, Default)]
pub(crate) struct DupEpisode {
    first_seq: u64,
    last_seq: u64,
    count: u32,
    warned: bool,
    /// A frame of the seat was accepted this session: no more counting.
    fresh_seen: bool,
}

/// One missing seq of a sender's stream.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Gap {
    since: u64,
    asked_at: Option<u64>,
    /// Evidence it will not fill: settled at this instant.
    settle_at: Option<u64>,
    /// Named asks for a released seq: its interval grows with them.
    asks: u32,
}

#[derive(Debug)]
struct RefWait {
    prev: u64,
    since: u64,
}

#[derive(Debug)]
struct HeldFrame {
    env: EventEnvelope,
    size: usize,
    arrived_at: u64,
}

/// The sender's complete list of its own seqs in `(frontier, through]`.
#[derive(Debug, Default)]
struct Listing {
    through: u64,
    own: std::collections::BTreeSet<u64>,
}

/// G7 per sender (§10).
///
/// `frontier`: every envelope the sender owes at or below it is accepted or
/// proven unfillable, so nothing is accepted above `frontier +
/// ACCEPT_WINDOW_BITS` - the window can never age out an owed seq, and the
/// ack sheet never reports one as accepted. `held` keeps decrypted
/// envelopes that may not be applied yet, unaccepted: above that cap, or
/// order-sensitive behind a missing seq.
#[derive(Debug, Default)]
pub(crate) struct SenderHold {
    frontier: u64,
    /// Accepted envelopes above the frontier, `prev_seq -> seq`.
    ahead: std::collections::BTreeMap<u64, u64>,
    early: EarlyRanges,
    missing: std::collections::BTreeMap<u64, Gap>,
    /// Listed seqs the order bound released: they hold nothing behind them
    /// but are still owed and asked by name.
    released: std::collections::BTreeMap<u64, Gap>,
    held: std::collections::BTreeMap<u64, HeldFrame>,
    bytes: usize,
    settled: std::collections::BTreeSet<u64>,
    /// Delivered but left unaccepted (a decline or a pending chat reference).
    refused: std::collections::BTreeSet<u64>,
    pending_refs: std::collections::BTreeMap<u64, RefWait>,
    listing: Option<Listing>,
    /// Failed resends outlive the listing that first named a gap.
    tries: std::collections::BTreeMap<u64, u8>,
    listing_asked_at: Option<u64>,
    /// Seqs above the frontier received in THIS session. A second arrival
    /// of one is a fresh encryption (MLS refuses to open a consumed frame
    /// twice), so only the sender's resend round can produce it - unlike a
    /// stored frame re-read after a restart from a ratchet persisted late.
    session: std::collections::BTreeSet<u64>,
    /// An older sender's resend round passed (a repeat arrived), and the
    /// lowest repeat seen since.
    passed_at: Option<u64>,
    passed_low: u64,
    /// The current hold episode: start, logged, released out of order,
    /// shed, given up.
    since: Option<u64>,
    logged: bool,
    /// The last `inbound_held_stuck` warning of this episode.
    warned_at: Option<u64>,
    unordered: u32,
    shed: u32,
    lost: u32,
    /// The sender answers gap wants: its duplicates are targeted resends
    /// for other askers, never evidence about our gaps - until it leaves
    /// [`ANSWER_AGES_AFTER_ASKS`] of our listing asks unanswered.
    answers: bool,
    /// Our listing asks published this episode since the sender last
    /// answered us, and when it last did.
    unanswered: u32,
    answered_at: Option<u64>,
    /// A window reset for a restore: owed from seq 0.
    from_start: bool,
    /// Since this session opened, nothing proves the sender has no more:
    /// its frames read before a restart may be gone with the hold, and the
    /// relay copies no longer open. Ask for the listing until it ends.
    probe: bool,
    probe_asks: u32,
    /// The last listing was a full page: more is owed than listed so far.
    probe_more: bool,
    /// Since when the frontier has had an owed seq above it, whichever
    /// gap that is now: a freshly named predecessor does not restart it.
    owed_since: Option<u64>,
    /// The stored window stood more than a window above the frontier
    /// (an older build's trap): warned once.
    over_cap_warned: bool,
    /// The frontier as last seen by the gap beat, and since when it stands.
    stalled_at: u64,
    stalled_since: Option<u64>,
    /// This owed episode, for `inbound_gap_stuck`.
    gap: GapEpisode,
}

/// What became of the seqs asked by name in one owed episode.
#[derive(Debug, Default)]
struct GapEpisode {
    asked: u32,
    /// Answered `resent`, not arrived yet: seq -> when.
    told: std::collections::BTreeMap<u64, u64>,
    resent: u32,
    landed: u32,
    held_cap: u32,
    held_order: u32,
    declined: u32,
    /// Arrived while already accepted or held.
    repeat: u32,
    /// Not arrived within the sender's refusal window.
    absent: u32,
    warned_at: Option<u64>,
}

impl SenderHold {
    fn new(frontier: u64, links: Vec<(u64, u64)>) -> SenderHold {
        let mut hold = SenderHold { frontier, ..SenderHold::default() };
        hold.ahead = links.into_iter().filter(|(_, s)| *s > frontier).collect();
        hold.raise(frontier);
        hold
    }

    /// The hold a stored window stands for: its frontier (untracked reads
    /// as `high`, unless the start is owed), and the predecessors its links
    /// name but never got.
    fn of_window(w: &molt_core::AcceptedWindow, now: u64) -> SenderHold {
        let from_start = refetching(w);
        let start = if w.frontier > 0 || from_start { w.frontier } else { w.high };
        let mut hold = SenderHold { from_start, ..SenderHold::new(start, w.links.clone()) };
        if !w.early.is_empty() {
            hold.early = EarlyRanges(w.early.clone());
            hold.since = Some(now);
            hold.raise(start);
        }
        if w.known > hold.frontier {
            hold.owed_since = Some(now);
        }
        if let Some(gaps) = &w.gaps {
            for &(seq, since, tries) in gaps {
                if seq <= hold.frontier || seq > STREAM_POS_MAX || here(w, seq) {
                    continue;
                }
                if let Some(at) = since {
                    hold.note_missing(seq, at.min(now));
                } else {
                    hold.settled.insert(seq);
                }
                if tries > 0 {
                    hold.tries.insert(seq, tries);
                }
            }
        } else {
            for prev in hold.predecessors().filter(|p| !here(w, *p)).collect::<Vec<_>>() {
                hold.note_missing(prev, now);
            }
        }
        for &(seq, prev, since) in &w.pending_refs {
            if seq > hold.frontier && !here(w, seq) {
                hold.pending_refs.insert(seq, RefWait { prev, since: since.min(now) });
                hold.refused.insert(seq);
            }
        }
        // whether the sender answers is not stored: a repeat proves its
        // round only once our asks went unanswered as long as from one that does
        if hold.owed_since.is_some() || ((w.high > 0 || !w.early.is_empty()) && (from_start || !hold.missing.is_empty())) {
            hold.answers = true;
            hold.answered_at = Some(now);
        }
        hold
    }

    pub(super) fn saved_refs(&self) -> Vec<(u64, u64, u64)> {
        self.pending_refs.iter().map(|(&seq, r)| (seq, r.prev, r.since)).collect()
    }

    /// Track `seq` as received in this session.
    fn note_session(&mut self, seq: u64) {
        if seq > self.frontier {
            self.session.insert(seq);
        }
        // a sender naming endless far-ahead seqs keeps only its lowest
        while self.session.len() > SESSION_MAX {
            self.session.pop_last();
        }
    }

    /// What ends this hold, once its re-fetch holds frames and stopped
    /// moving.
    fn remedy(&self, now: u64) -> &'static str {
        let stalled = self.stalled_at == self.frontier
            && self.stalled_since.is_some_and(|t| now.saturating_sub(t) >= REMEDY_AFTER_SECS);
        if self.from_start && self.waiting() && stalled {
            "resync_seat"
        } else {
            ""
        }
    }

    fn cap(&self) -> u64 {
        self.frontier.saturating_add(molt_core::ACCEPT_WINDOW_BITS)
    }

    /// A held frame can gain the same proof as a fresh arrival when its predecessor lands.
    fn linked(&self, env: &EventEnvelope, accepted_prev: bool) -> bool {
        env.prev_seq != 0 && accepted_prev && env.prev_seq <= self.frontier
            && !molt_core::unowed_on_the_wire(&env.body)
    }

    /// Whether an order-sensitive envelope at `seq` must wait.
    fn blocks(&self, seq: u64) -> bool {
        self.missing.range(..seq).next().is_some() || self.held.range(..seq).next().is_some()
    }

    /// Track `seq` as missing unless held or settled already.
    fn note_missing(&mut self, seq: u64, now: u64) {
        if seq <= self.frontier || self.early.contains(seq) || self.held.contains_key(&seq)
            || self.settled.contains(&seq) || self.pending_refs.contains_key(&seq)
        {
            return;
        }
        self.missing.entry(seq).or_insert(Gap { since: now, asked_at: None, settle_at: None, asks: 0 });
        if self.missing.len() > SETTLED_MAX {
            if let Some((&lowest, _)) = self.missing.first_key_value() {
                self.settle(lowest);
            }
        }
    }

    /// Evidence from an older sender's resend round.
    fn passed(&mut self, seq: u64, now: u64) {
        if self.answers || seq <= self.frontier || !self.session.contains(&seq) {
            return;
        }
        if self.passed_at.is_none() {
            self.passed_low = seq;
        }
        self.passed_at.get_or_insert(now);
        self.passed_low = self.passed_low.min(seq);
        for gap in self.missing.range_mut(..seq).map(|(_, g)| g) {
            gap.settle_at.get_or_insert(now + GAP_PASS_GRACE_SECS);
        }
    }

    /// Order only: `seq` no longer holds what is behind it.
    fn settle(&mut self, seq: u64) -> bool {
        if self.missing.remove(&seq).is_none() {
            return false;
        }
        self.settled.insert(seq);
        while self.settled.len() > SETTLED_MAX {
            self.settled.pop_first();
        }
        true
    }

    /// Known to be behind: a listed own seq not here, or held content or
    /// an owed gap older than [`BEHIND_AFTER_SECS`] (a declined seq is
    /// parked, not owed).
    fn behind(&self, window: &molt_core::AcceptedWindow, now: u64, probe_on: bool) -> bool {
        let old = |since: u64| now.saturating_sub(since) >= BEHIND_AFTER_SECS;
        let listed = probe_on
            && (self.probe_more || self.listing.as_ref().is_some_and(|l| l.own.iter().any(|s| !here(window, *s))));
        let held = self.waiting() && self.since.is_some_and(old);
        let owed = self.missing.iter().any(|(s, g)| !self.refused.contains(s) && old(g.since))
            || !self.released.is_empty()
            || self.owed_since.is_some_and(old);
        listed || held || owed
    }

    /// Start or end the owed episode: a seq above the frontier not here -
    /// missing, released, held, or the unaccepted prev of an accepted one.
    fn note_owed(&mut self, window: &molt_core::AcceptedWindow, now: u64) {
        let open = |s: &u64| !self.refused.contains(s);
        let owed = window.known > self.frontier
            || self.missing.keys().any(open)
            || !self.released.is_empty()
            || self.waiting()
            || self.predecessors().any(|p| open(&p) && !here(window, p));
        if owed {
            self.owed_since.get_or_insert(now);
        } else {
            self.owed_since = None;
            self.gap = GapEpisode::default();
        }
    }

    /// Whether a missing seq is asked for now. Only inside `(frontier,
    /// cap]`: a sender reads one window below the highest seq named, and an
    /// older one answers `gone` for anything under that read (§13).
    fn askable(&self, seq: u64, gap: &Gap, now: u64) -> bool {
        seq <= self.cap()
            && now.saturating_sub(gap.since) >= GAP_ASK_AFTER_SECS
            && gap.asked_at.map_or(true, |t| now.saturating_sub(t) >= GAP_ASK_EVERY_SECS)
    }

    /// Whether the open probe asks now. Re-asks on a growing interval
    /// until a listing answers; a sender not known to answer listings
    /// gets one ask until it is.
    fn probe_due(&self, now: u64, capable: bool) -> bool {
        if !self.probe {
            return false;
        }
        let Some(at) = self.listing_asked_at else { return true };
        if !capable {
            return false;
        }
        let shift = self.probe_asks.saturating_sub(1).min(6);
        let every = GAP_ASK_EVERY_SECS.saturating_mul(1 << shift).min(PROBE_EVERY_MAX_SECS);
        now.saturating_sub(at) >= every
    }

    /// A gap owed past [`HOLD_WARN_AFTER_SECS`] warns, at most once per
    /// [`HOLD_WARN_EVERY_SECS`], with where the re-published frames went.
    fn warn_gap_stuck(&mut self, member: &str, window: &molt_core::AcceptedWindow, seen: u64, now: u64) {
        let refuse = molt_net::group_runtime::GAP_RESEND_REFUSE.as_secs();
        let before = self.gap.told.len();
        self.gap.told.retain(|_, at| now.saturating_sub(*at) < refuse);
        self.gap.absent = self.gap.absent.saturating_add(u32::try_from(before - self.gap.told.len()).unwrap_or(u32::MAX));
        let Some(since) = self.owed_since else { return };
        let due = self.gap.warned_at.map_or(now.saturating_sub(since) >= HOLD_WARN_AFTER_SECS, |t| {
            now.saturating_sub(t) >= HOLD_WARN_EVERY_SECS
        });
        if !due {
            return;
        }
        self.gap.warned_at = Some(now);
        let owed: Vec<u64> = self
            .missing
            .keys()
            .filter(|s| !self.refused.contains(s))
            .chain(self.released.keys())
            .copied()
            .collect();
        let unlisted = self.listing.iter().flat_map(|l| l.own.iter()).find(|s| !here(window, **s) && !self.held.contains_key(s));
        let oldest = owed.iter().chain(unlisted).min().copied().unwrap_or(self.frontier.saturating_add(1));
        let g = &self.gap;
        tracing::warn!(
            member = %member,
            frontier = self.frontier,
            oldest,
            owed_s = now.saturating_sub(since),
            owed = owed.len(),
            held = self.held.len(),
            listed = self.listing.as_ref().map_or(0, |l| l.through),
            seen,
            asked = g.asked,
            resent = g.resent,
            landed = g.landed,
            held_cap = g.held_cap,
            held_order = g.held_order,
            declined = g.declined,
            repeat = g.repeat,
            absent = g.absent,
            oldest_tries = self.tries.get(&oldest).copied().unwrap_or(0),
            waiting = g.told.len(),
            "inbound_gap_stuck"
        );
    }

    /// Chain `seq` (accepted, predecessor `prev`) onto the frontier.
    fn link(&mut self, prev: u64, seq: u64) {
        // no prev (a sender's first envelope after its reopen) proves
        // nothing below it: it joins once the frontier reaches it
        let prev = if prev == 0 { seq.saturating_sub(1) } else { prev };
        if prev <= self.frontier {
            self.raise(seq);
        } else {
            self.ahead.insert(prev, seq);
            self.early.merge(&self.ahead);
        }
    }

    fn follow_links(&mut self) {
        while let Some((&prev, &seq)) = self.ahead.first_key_value() {
            if prev > self.frontier {
                break;
            }
            self.ahead.pop_first();
            self.frontier = self.frontier.max(seq);
        }
    }

    /// Move the frontier up to `to` and on through every accepted envelope
    /// chained to it.
    fn raise(&mut self, to: u64) {
        self.frontier = self.frontier.max(to);
        for i in 0..self.early.0.len() {
            let (prev, _, last) = self.early.0[i];
            self.follow_links();
            if prev > self.frontier {
                break;
            }
            self.frontier = self.frontier.max(last);
        }
        self.follow_links();
        let f = self.frontier;
        self.missing.retain(|s, _| *s > f);
        self.released.retain(|s, _| *s > f);
        self.session.retain(|s| *s > f);
        self.refused.retain(|s| *s > f);
        self.pending_refs.retain(|s, _| *s > f);
        self.gap.told.retain(|s, _| *s > f);
        self.tries.retain(|s, _| *s > f);
        if self.listing.as_ref().is_some_and(|l| l.through <= f) {
            self.listing = None;
        }
    }
}

/// The windows and the newest own chain frame once the log held `seq`.
pub(crate) struct AckMoment {
    seq: u64,
    windows: molt_storage::AcceptedWindows,
    chain_seq: u64,
}

/// Where the group stands, `None` while a merged re-key waits to be drained.
pub(super) fn settled_branch(mls: &std::sync::Mutex<molt_net::MlsMember>) -> Option<molt_net::GroupBranch> {
    let m = mls.lock().ok()?;
    (!m.rekeys_pending()).then(|| m.branch())
}

/// Whether `next` claims what `last` claimed: the stamp alone changes on
/// every sheet, and a duplicate burst must not republish an unchanged one.
pub(super) fn same_sheet(last: Option<&molt_net::group_ack::GroupAck>, next: &molt_net::group_ack::GroupAck) -> bool {
    last.is_some_and(|l| l.says_the_same(next))
}

/// Whether a stream owed from its start is still being fetched: a reset
/// nothing ended yet, or links without a frontier.
fn refetching(w: &molt_core::AcceptedWindow) -> bool {
    w.proof.is_reset() || (w.frontier == 0 && (!w.links.is_empty() || !w.early.is_empty()))
}

/// These kinds wait for missing predecessors unless a chat can be logged early.
pub(super) fn order_sensitive(body: &WorkspaceEvent) -> bool {
    matches!(
        body,
        WorkspaceEvent::Chat(_)
            | WorkspaceEvent::ChatReacted { .. }
            | WorkspaceEvent::ChatDeleted { .. }
            | WorkspaceEvent::ChatRead { .. }
            | WorkspaceEvent::FileRemoved { .. }
            | WorkspaceEvent::Approved { .. }
            | WorkspaceEvent::Declined { .. }
    )
}

/// D2: whether `body` states its sender's chain position, so a newer one
/// supersedes it. The keepalive states nothing.
pub(crate) fn is_chain_frame(body: &WorkspaceEvent) -> bool {
    match body {
        WorkspaceEvent::ChainRequest { from_height, known, .. } => *from_height != u64::MAX || !known.is_empty(),
        WorkspaceEvent::Committed(_) | WorkspaceEvent::VoteRefused { .. } | WorkspaceEvent::CheckpointProposed { .. } => true,
        _ => false,
    }
}

impl State {
    /// An authenticated peer event arrived. Validation failures are
    /// ack-and-skip (returning an error would wedge the supervisor on a
    /// poison event); T1's wire scope is [`crosses_wire`] — everything
    /// else is logged and ignored until MLS lands (T2).
    /// Forget a peer's accept window (delivery guarantee, E7 finding 1): a
    /// recovery re-key hands the seat to a NEW incarnation whose log seq
    /// space restarts — the old window's marks would swallow every fresh
    /// envelope as a duplicate. Called at the survivor's authenticated
    /// recovery-announce point; the next save persists the reset.
    pub(crate) fn reset_peer_accept_window(&mut self, member: &MemberId) {
        self.reaction_seqs.retain(|_, marks| {
            marks.remove(member);
            !marks.is_empty()
        });
        self.parked.reset_ref_sequences(member);
        // a fresh incarnation asks for its catch-up anew: the C3 debounce
        // keyed by name must not swallow the rejoiner's request because the
        // lost device asked within the last thirty seconds
        self.chain.served_at.remove(member);
        self.forget_peer_claim(member);
        self.delivery.seen_high.remove(member);
        self.delivery.chain_high.remove(member);
        self.delivery.chain_advertised.remove(member);
        self.forget_inbound(member);
    }

    /// The window, its hold, its ack deadline and its repeat count - not
    /// the request/claim gates, which belong to the incarnation.
    fn forget_inbound(&mut self, member: &MemberId) {
        // the window before the frame being applied is the forgotten one
        for slot in &mut self.delivery.landing {
            slot.take_if(|(m, _)| m == member);
        }
        if self.delivery.accepted.remove(member).is_some() {
            self.delivery.accepted_dirty = true;
        }
        // no ack made before now may claim the old window: not the waiting
        // one, not one queued, and the next is no repeat of the last
        self.delivery.ack_wait = None;
        if let Some(last) = self.delivery.last_group_ack.as_mut() {
            last.claims.remove(member);
        }
        if let Some(group) = self.group_net.as_ref() {
            group.handle.retract_claim(member);
        }
        // any pending ack deadline refers to the OLD window — drop it too
        self.delivery.ack_due.remove(member);
        // held successors chain into the OLD incarnation's seq space; the
        // new incarnation resends its own history anyway (G7)
        self.delivery.inbound.remove(member);
        self.delivery.dups.remove(member);
    }

    /// Empty `member`'s window as owed from its start, and hand it to the
    /// writer before any ratchet persist (§11). A re-key merge forgets the
    /// incarnation with it; an operator resync keeps it.
    fn forget_incarnation(&mut self, member: &str, proof: molt_core::RestoreProof) {
        let member = member.to_string();
        let high = self.delivery.accepted.get(&member).map_or(0, |w| w.high);
        // a resync of a window an older build wrote may face another
        // incarnation than it describes: forget that one's gates too
        let legacy = self.delivery.accepted.get(&member).map_or(true, |w| w.proof == molt_core::RestoreProof::Unknown);
        let reaction_start = if proof == molt_core::RestoreProof::Merge || legacy {
            self.reset_peer_accept_window(&member);
            self.next_seq
        } else {
            let start = self.delivery.accepted.get(&member).map_or(0, |w| w.reaction_start);
            self.forget_inbound(&member);
            start
        };
        self.delivery.accepted.insert(member.clone(), molt_core::AcceptedWindow { proof, reaction_start, ..Default::default() });
        self.delivery.reset_unsaved = true;
        self.save_accepted_now();
        tracing::info!(%member, high, via = proof.label(), "accept_window_reset");
    }

    /// Queue the windows now. A refused queue keeps them dirty, and a reset
    /// among them holds every ratchet persist back until it is queued: the
    /// writer is FIFO, so the reset reaches the disk first.
    pub(crate) fn save_accepted_now(&mut self) {
        self.delivery.accepted_dirty = true;
        let Some(active) = self.active.as_ref() else { return };
        if !self.drop_seam.refuses_window_saves() && active.handle.save_accepted(self.storable_windows()) {
            self.windows_queued();
        }
    }

    /// The windows without the frame being applied: a window on disk never
    /// claims a message the log does not hold.
    fn completed_windows(&self) -> molt_storage::AcceptedWindows {
        let mut windows = self.delivery.accepted.clone();
        for (from, before) in self.delivery.landing.iter().rev().flatten() {
            match before {
                Some(before) => windows.insert(from.clone(), before.clone()),
                None => windows.remove(from),
            };
        }
        windows
    }

    /// Preserve real waits separately from the synthetic links of a zero predecessor.
    pub(crate) fn storable_windows(&self) -> molt_storage::AcceptedWindows {
        let mut windows = self.completed_windows();
        self.parked.save(&mut windows);
        for (m, h) in &self.delivery.inbound {
            let Some(w) = windows.get_mut(m) else { continue };
            if self.delivery.landing.iter().flatten().any(|(from, _)| from == m) {
                continue;
            }
            w.pending_refs = h.saved_refs();
            if !w.links.is_empty() || !w.early.is_empty() || w.known > h.frontier {
                let waiting = h.missing.iter().map(|(s, gap)| (s, Some(gap.since)));
                let settled = h.settled.iter().map(|s| (s, None));
                w.gaps = Some(waiting.chain(settled)
                    .filter(|(s, _)| **s > h.frontier && !here(w, **s))
                    .map(|(s, at)| (*s, at, h.tries.get(s).copied().unwrap_or(0)))
                    .collect());
            }
        }
        windows
    }

    /// The windows a ratchet persist carries along in its write: the disk
    /// never holds a ratchet that consumed frames its windows do not know.
    pub(crate) fn windows_with_ratchet(&self) -> Option<molt_storage::AcceptedWindows> {
        (!self.drop_seam.refuses_window_saves()).then(|| self.storable_windows())
    }

    /// The windows were handed to the writer.
    pub(crate) fn windows_queued(&mut self) {
        if self.drop_seam.refuses_window_saves() {
            return;
        }
        self.delivery.accepted_dirty = !self.delivery.landing.is_empty();
        self.delivery.reset_unsaved = false;
        self.delivery.accepted_saved_at = self.presence_now();
    }

    /// Whether the live ratchet may be persisted: never while a window
    /// reset waits for the writer.
    pub(crate) fn ratchet_may_persist(&mut self) -> bool {
        if self.delivery.reset_unsaved {
            self.delivery.ratchet_held = self.delivery.ratchet_held.saturating_add(1);
            return false;
        }
        true
    }

    /// The live group ratchet, running or parked.
    pub(crate) fn group_mls(&self) -> Option<std::sync::Arc<std::sync::Mutex<molt_net::MlsMember>>> {
        self.group_net.as_ref().map(|g| g.mls.clone()).or_else(|| self.group_mls_parked.clone())
    }

    /// Reset every seat `mls` lists as re-keyed by a merged commit -
    /// received or this node's own. The list inside the group state is the
    /// source, so a lost `NetPeerRekeyed` loses nothing: every beat, every
    /// ratchet persist and every runtime rebuild drains it.
    pub(crate) fn drain_rekeys(&mut self, mls: &std::sync::Arc<std::sync::Mutex<molt_net::MlsMember>>) {
        let (taken, lost, rewound, evicted) = mls
            .lock()
            .map(|mut m| (m.take_rekeyed(), m.take_lost_own(), m.take_rewound(), m.is_evicted()))
            .unwrap_or_default();
        // before any persist of the rewound state: its Welcome must not outlive
        // it. A seat the winner re-keyed itself is not taken from its device
        self.drop_lost_welcomes(&lost, |seat| !evicted && !taken.iter().any(|t| t == seat));
        let me = self.member();
        // the rewind came before the winner's merge listed in `taken`
        for member in rewound.into_iter().filter(|m| *m != me) {
            self.note_rekey_rewound(&member);
        }
        for member in taken.into_iter().filter(|m| *m != me) {
            self.rekey_reset(&member);
        }
    }

    pub(crate) fn rekey_reset(&mut self, member: &str) {
        self.recovery.last_rekey = Some((member.to_string(), self.presence_now()));
        self.note_rekey_merged(member);
        if self.drop_seam.keeps_window_on_rekey() {
            // the seam: the window an older build kept after losing the reset
            if let Some(w) = self.delivery.accepted.get_mut(member) {
                w.proof = molt_core::RestoreProof::Unknown;
            }
            self.delivery.dups.remove(member);
            self.delivery.seen_high.remove(member);
            self.delivery.chain_high.remove(member);
            self.delivery.chain_advertised.remove(member);
        } else {
            self.reset_after_rekey(member);
        }
        // gap 23: an older snapshot would revive a cleared flag or lose a token
        self.snapshot_to_disk();
    }

    /// The ratchet to persist: none until every re-key it holds is drained
    /// and its window reset queued - checked under the lock the merge takes.
    pub(crate) fn ratchet_snapshot(&mut self, mls: &std::sync::Arc<std::sync::Mutex<molt_net::MlsMember>>) -> Option<Vec<u8>> {
        self.drain_rekeys(mls);
        if !self.ratchet_may_persist() {
            return None;
        }
        let g = mls.lock().ok()?;
        if g.rekeys_pending() {
            return None;
        }
        g.snapshot().ok()
    }

    /// [`Self::ratchet_snapshot`] for a clean close, with the exact own
    /// generation marks of that state (§16).
    pub(crate) fn ratchet_close_snapshot(
        &mut self,
        mls: &std::sync::Arc<std::sync::Mutex<molt_net::MlsMember>>,
    ) -> Option<(Vec<u8>, molt_net::OwnMarks)> {
        self.drain_rekeys(mls);
        if !self.ratchet_may_persist() {
            return None;
        }
        let g = mls.lock().ok()?;
        if g.rekeys_pending() {
            return None;
        }
        g.close_snapshot().ok()
    }

    /// Log a commit this seat made with the ratchet that merged it, in one
    /// writer step, through the gate of the debounced persist (re-keys
    /// drained, their resets queued first). No peer sends a seat its own
    /// commit back, so it never leaves before its epoch is on disk.
    /// `false` = the pair is not durable; the commit is logged regardless.
    #[cfg(test)]
    pub(crate) fn record_own_commit(
        &mut self,
        env: EventEnvelope,
        mls: &std::sync::Arc<std::sync::Mutex<molt_net::MlsMember>>,
    ) -> bool {
        let snap = self.ratchet_snapshot(mls);
        self.record_with_ratchet(env, snap, None)
    }

    /// Log an own re-key's commit with the ratchet that merged it and the
    /// owed Welcomes, in one writer step. `None` = commit `digest` lost its
    /// epoch by the state to be written: nothing is logged.
    pub(crate) fn record_own_rekey(
        &mut self,
        commit: WorkspaceEvent,
        mls: &std::sync::Arc<std::sync::Mutex<molt_net::MlsMember>>,
        digest: &[u8; 32],
    ) -> Option<bool> {
        // This blocking write carries the reset itself, even if the async queue was full.
        let snap = loop {
            self.drain_rekeys(mls);
            let Ok(group) = mls.lock() else { break None };
            if !group.rekeys_pending() {
                break group.snapshot().ok();
            }
        };
        if !self.recovery.rekey_welcomes.iter().any(|w| molt_net::commit_digest(&w.commit) == *digest) {
            return None;
        }
        let Some(snap) = snap else {
            tracing::error!("rekey=missing_snapshot");
            self.drop_lost_welcomes(&[*digest], |_| false);
            return None;
        };
        let owed = self.recovery.rekey_welcomes.clone();
        // made last: the drain above may record, and a lost commit takes no seq
        let env = self.make_env(self.member(), commit);
        self.delivery.unstored_commits.push((env.seq, *digest));
        let durable = self.record_with_ratchet(env, Some(snap), Some(owed));
        self.note_stored_commits(mls);
        Some(durable)
    }

    /// An own commit may be echoed once the disk holds it: the writer syncs
    /// it together with its epoch.
    fn note_stored_commits(&mut self, mls: &std::sync::Arc<std::sync::Mutex<molt_net::MlsMember>>) {
        if self.delivery.unstored_commits.is_empty() {
            return;
        }
        let synced = self.active.as_ref().map_or(u64::MAX, |a| a.handle.synced_seq());
        let Ok(mut m) = mls.lock() else { return };
        self.delivery.unstored_commits.retain(|(seq, digest)| {
            if *seq <= synced {
                m.commit_stored(digest);
            }
            *seq > synced
        });
    }

    fn record_with_ratchet(
        &mut self,
        env: EventEnvelope,
        snap: Option<Vec<u8>>,
        welcomes: Option<Vec<molt_core::PendingRekeyWelcome>>,
    ) -> bool {
        let durable = self.record_with_welcomes(env, snap, welcomes);
        if durable {
            self.delivery.mls_persisted_at = self.presence_now();
            self.ratchet_queued();
        }
        durable
    }

    /// A re-key commit merged that re-admitted `member`: THE reset of a
    /// restore. The group runtime hands the merge over the same ordered
    /// sink as the frames, and no past epoch is kept, so every frame of
    /// `member` delivered after this is the new device's and none before it
    /// was. The `Restored` block resets nothing.
    pub(crate) fn reset_after_rekey(&mut self, member: &str) {
        self.delivery.marks_served.remove(member);
        self.apply_old_incarnation_hold(member);
        self.forget_incarnation(member, molt_core::RestoreProof::Merge);
    }

    /// The end of `member`'s old incarnation: what it left held behind a
    /// hole that will never fill is authenticated and owed nothing more,
    /// so it is applied in seq order before the window goes.
    pub(crate) fn apply_old_incarnation_hold(&mut self, member: &str) {
        let held = self.delivery.inbound.get_mut(member).map(|h| std::mem::take(&mut h.held)).unwrap_or_default();
        if held.is_empty() {
            return;
        }
        let count = held.len();
        for frame in held.into_values() {
            let _ = self.deliver_with_range(member.to_string(), frame.env, None, frame.arrived_at);
        }
        tracing::info!(%member, count, "inbound_hold_flushed");
    }

    /// After a restart: the stored high of a window that is this device's
    /// (one of an unknown proof may describe another device).
    fn stored_high(&self, from: &str) -> u64 {
        self.delivery
            .accepted
            .get(from)
            .filter(|w| w.proof != molt_core::RestoreProof::Unknown)
            .map_or(0, |w| w.known.max(w.high).max(w.early.last().map_or(0, |r| r.2)))
    }

    /// The highest seq accepted or held from `from` in its current
    /// incarnation this session - never a dropped duplicate, never a stored
    /// window's high (it may describe another device).
    pub(crate) fn seen_high(&self, from: &str) -> u64 {
        self.delivery.seen_high.get(from).copied().unwrap_or_else(|| self.stored_high(from))
    }

    /// D2: the highest seq of a chain frame of `from` held or applied here
    /// in its current incarnation.
    pub(crate) fn chain_high(&self, from: &str) -> u64 {
        self.delivery.chain_high.get(from).copied().unwrap_or_else(|| {
            self.delivery.accepted.get(from)
                .filter(|w| w.proof != molt_core::RestoreProof::Unknown)
                .map_or(0, |w| w.chain_high.unwrap_or(w.high))
        })
    }

    /// D2: whether chain frame `seq` of `from` may take live effects - no
    /// chain frame of `from` with a higher seq is known to exist.
    pub(crate) fn current_chain_frame(&self, from: &str, seq: u64) -> bool {
        let advertised = self.delivery.chain_advertised.get(from).copied().unwrap_or(0);
        seq >= self.chain_high(from).max(advertised)
    }

    /// The baseline before this session's first frame of `from` moves its
    /// window: a frame of any kind must not raise `chain_high`.
    pub(super) fn seed_chain_high(&mut self, from: &MemberId) {
        if !self.delivery.chain_high.contains_key(from) {
            let stored = self.chain_high(from);
            self.delivery.chain_high.insert(from.clone(), stored);
        }
    }

    pub(crate) fn raise_chain_high(&mut self, from: &MemberId, seq: u64) {
        let high = self.chain_high(from).max(seq);
        self.delivery.chain_high.insert(from.clone(), high);
    }

    /// A chain frame of `from` at `seq` arrived (held or accepted).
    pub(super) fn note_chain_frame(&mut self, from: &MemberId, seq: u64, body: &WorkspaceEvent) {
        if is_chain_frame(body) {
            self.raise_chain_high(from, seq);
        }
        let high = self.chain_high(from);
        if let Some(w) = self.delivery.accepted.get_mut(from) {
            if w.chain_high != Some(high) {
                w.chain_high = Some(high);
                self.delivery.accepted_dirty = true;
            }
        }
    }

    pub(super) fn note_outstanding(&mut self, from: &MemberId, seq: u64) {
        let w = self.delivery.accepted.entry(from.clone()).or_insert_with(|| molt_core::AcceptedWindow {
            proof: molt_core::RestoreProof::Current, ..Default::default()
        });
        // An operator skip leaves an empty entry. Its first frame sets the baseline too.
        if w.high == 0 && w.frontier == 0 && w.known == 0 && !refetching(w) {
            w.frontier = seq.saturating_sub(1);
        }
        if seq > w.known {
            w.known = seq;
            self.delivery.accepted_dirty = true;
        }
    }

    pub(super) fn wait_for_ref(&mut self, from: &MemberId, env: &EventEnvelope, arrived_at: u64) -> bool {
        let now = self.presence_now();
        // Time behind a gap or the window cap already counts toward the wait.
        if now.saturating_sub(arrived_at) >= GAP_FALLBACK_SECS {
            return false;
        }
        self.note_outstanding(from, env.seq);
        self.open_hold(from, now);
        let Some(h) = self.delivery.inbound.get_mut(from) else { return false };
        if env.seq <= h.frontier || (h.pending_refs.len() >= SETTLED_MAX && !h.pending_refs.contains_key(&env.seq)) {
            return false;
        }
        h.pending_refs.entry(env.seq).or_insert(RefWait { prev: env.prev_seq, since: arrived_at });
        h.released.remove(&env.seq);
        h.refused.insert(env.seq);
        self.delivery.accepted_dirty = true;
        true
    }

    pub(super) fn finish_ref(&mut self, from: &MemberId, seq: u64) {
        let Some(h) = self.delivery.inbound.get_mut(from) else { return };
        let Some(wait) = h.pending_refs.remove(&seq) else { return };
        h.refused.remove(&seq);
        h.link(wait.prev, seq);
        self.accept_envelope(from, seq);
        self.store_frontier(from);
        let due = self.presence_now() + ACK_DEBOUNCE_SECS;
        self.delivery.ack_due.entry(from.clone()).or_insert(due);
    }

    pub(super) fn note_seen(&mut self, from: &MemberId, seq: u64) {
        let high = self.seen_high(from).max(seq);
        self.delivery.seen_high.insert(from.clone(), high);
    }

    /// The operator resyncs `member`. `give_up` (the default): skip - what
    /// is held applies, the window starts over and the next frame is the
    /// baseline; while a re-fetch waits, it ends that wait. Otherwise the
    /// window is reset as a restore would and the gap asks re-fetch the
    /// retained history; a second re-fetch while one runs is refused.
    pub(crate) fn cmd_resync_seat(&mut self, member: MemberId, give_up: bool) -> Result<Reply, MoltError> {
        if self.active.is_none() && self.replica.is_none() {
            return Err(MoltError::Engine("no open republic".to_string()));
        }
        if member == self.member() {
            return Err(MoltError::Engine("cannot resync the own seat".to_string()));
        }
        if !self.roster().contains(&member) {
            return Err(MoltError::Engine(format!("{member} is not a seat")));
        }
        let running = self.resync_running(&member);
        if give_up && !running {
            let to = self.delivery.inbound.get(&member).map(|h| {
                let held = h.held.keys().next_back().copied().unwrap_or(0);
                let listed = h.listing.as_ref().map_or(0, |l| l.through);
                let missing = h.missing.keys().next_back().copied().unwrap_or(0);
                self.seen_high(&member).max(held).max(listed).max(missing)
            });
            let frontier = self.delivery.inbound.get(&member).map_or(0, |h| h.frontier);
            if let Some(to) = to {
                self.give_up_through(&member, to, "operator");
            }
            tracing::warn!(%member, count = to.unwrap_or(0).saturating_sub(frontier), first = frontier.saturating_add(1), via = "operator", "inbound_gap_lost");
            self.forget_incarnation(&member, molt_core::RestoreProof::Operator);
            if let Some(w) = self.delivery.accepted.get_mut(&member) {
                w.proof = molt_core::RestoreProof::Current;
            }
            self.save_accepted_now();
            self.emit_session(crate::SessionScope::Full);
            return Ok(Reply::Ack);
        }
        if give_up {
            // the new start: below what is held, else what was accepted;
            // nothing at all - the next frame is the baseline
            let hold = self.delivery.inbound.get(&member);
            let to = hold.and_then(|h| h.held.keys().next().map(|s| s.saturating_sub(1))).or_else(|| {
                hold.map(|h| {
                    let listed = h.listing.as_ref().map_or(0, |l| l.through);
                    let missing = h.missing.keys().next_back().copied().unwrap_or(0);
                    self.seen_high(&member).max(listed).max(missing)
                })
            });
            let frontier = hold.map_or(0, |h| h.frontier);
            tracing::warn!(%member, count = to.unwrap_or(0).saturating_sub(frontier), first = frontier.saturating_add(1), via = "operator", "inbound_gap_lost");
            if let Some(hold) = self.delivery.inbound.get_mut(&member) {
                hold.from_start = false;
            }
            if let Some(to) = to {
                self.give_up_through(&member, to, "operator");
            }
            // the re-fetch is over, for the next restart too
            if let Some(w) = self.delivery.accepted.get_mut(&member) {
                w.proof = molt_core::RestoreProof::Current;
                let waits = self.delivery.inbound.get(&member).is_some_and(SenderHold::waiting);
                if w.high == 0 && !waits {
                    // still nothing accepted: the next frame is the baseline
                    *w = molt_core::AcceptedWindow { proof: w.proof, reaction_start: w.reaction_start, ..Default::default() };
                    self.delivery.inbound.remove(&member);
                }
                self.save_accepted_now();
            }
            self.emit_session(crate::SessionScope::Full);
            return Ok(Reply::Ack);
        }
        if running {
            return Err(MoltError::Engine(format!("resync of {member} running - resync_seat ends the wait")));
        }
        self.forget_incarnation(&member, molt_core::RestoreProof::Operator);
        self.emit_session(crate::SessionScope::Full);
        Ok(Reply::Ack)
    }

    /// A reset window still filling: its start not reached yet, or a gap
    /// still asked for.
    pub(crate) fn resync_running(&self, member: &str) -> bool {
        let Some(w) = self.delivery.accepted.get(member) else { return false };
        w.proof.is_reset()
            && (w.high == 0
                || w.frontier == 0
                || self
                    .delivery
                    .inbound
                    .get(member)
                    .is_some_and(|h| h.waiting() || !h.missing.is_empty() || !h.ahead.is_empty() || h.listing.is_some()))
    }

    /// `member`'s repeat count once it warned, else 0.
    pub(crate) fn dup_streak(&self, member: &str) -> u32 {
        self.delivery.dups.get(member).filter(|e| e.warned).map_or(0, |e| e.count)
    }

    /// A hint, no action: a window an older build wrote dropping frames of
    /// `from` as already seen, at rising seqs, while nothing of `from` was
    /// accepted this session - a seat whose frames are accepted is not
    /// behind a stale window, or that window was overtaken (unprovable;
    /// the operator action stays).
    pub(super) fn note_dup(&mut self, from: &MemberId, seq: u64) {
        let legacy = self.delivery.accepted.get(from).is_some_and(|w| w.proof == molt_core::RestoreProof::Unknown);
        let e = self.delivery.dups.entry(from.clone()).or_default();
        if !legacy || e.fresh_seen || (e.count > 0 && seq <= e.last_seq) {
            return;
        }
        if e.count == 0 {
            e.first_seq = seq;
        }
        e.count = e.count.saturating_add(1);
        e.last_seq = seq;
        if e.count == DUP_EPISODE_MIN && !e.warned {
            e.warned = true;
            tracing::warn!(%from, first_seq = e.first_seq, last_seq = seq, count = e.count, "dup_streak");
        }
    }

    pub(super) fn note_fresh(&mut self, from: &MemberId) {
        let e = self.delivery.dups.entry(from.clone()).or_default();
        if e.fresh_seen {
            return;
        }
        if e.warned {
            tracing::info!(%from, count = e.count, "dup_streak_cleared");
        }
        *e = DupEpisode { fresh_seen: true, ..DupEpisode::default() };
    }

    /// Mark `seq` from `from` as engine-accepted (delivery guarantee §4.2 —
    /// the accept point's bookkeeping). `false` = the sender's window already
    /// held it: the envelope is a duplicate/resend and the caller drops it
    /// (G2). Freshness dirties the window for the debounced persist.
    pub(crate) fn accept_envelope(&mut self, from: &MemberId, seq: u64) -> bool {
        let window = self
            .delivery
            .accepted
            .entry(from.clone())
            .or_insert_with(|| molt_core::AcceptedWindow { proof: molt_core::RestoreProof::Current, ..Default::default() });
        let fresh = window.accept(seq);
        if fresh {
            self.delivery.accepted_dirty = true;
        }
        fresh
    }

    /// Debounced MLS-ratchet persist (delivery guarantee §4.6 / E6, the
    /// "per-drain persist" hardening in its pragmatic form): every
    /// [`MLS_PERSIST_SECS`] with mesh traffic since the last snapshot, merge
    /// the CURRENT ratchet into `transport.state`. A hard kill then regresses
    /// the ratchet by seconds, not by everything since mesh-up — so the
    /// reopen's rewind-resend re-encrypts a step or two past what the peers
    /// consumed instead of replaying a whole session into replay rejection.
    pub(crate) fn persist_mls_if_due(&mut self, now: u64) {
        if now.saturating_sub(self.delivery.mls_persisted_at) < self.drop_seam.mls_persist_secs(MLS_PERSIST_SECS)
            || !self.ratchet_may_persist()
        {
            return;
        }
        // A Nostr workspace has no `NetRuntime`, but it very much has a live
        // ratchet: the group runtime advances it on every publish. Without
        // this the reopen restores the founding blob and the next publish
        // REUSES sender generations — which every peer replay-rejects and
        // silently drops.
        if let Some(group) = self.group_net.as_ref() {
            let mls = group.mls.clone();
            let snap = self.ratchet_snapshot(&mls);
            if let (Some(snap), Some(active)) = (snap, self.active.as_ref()) {
                if active.handle.merge_mls_async(snap, self.windows_with_ratchet()) {
                    self.windows_queued();
                    self.delivery.mls_persisted_at = now;
                    self.ratchet_queued();
                }
            }
            return;
        }
        let Some(net) = self.net.as_ref() else { return };
        if !net.is_real() {
            return;
        }
        // only when the ratchet moved: an own control frame (ack, mirror
        // gossip) advances it without any logged event
        let Some(group) = net.group_arc() else { return };
        let Some((moves, mls)) = group.lock().ok().and_then(|m| {
            let moves = m.moves();
            (self.delivery.mls_persisted_moves != Some(moves)).then(|| m.snapshot().ok().map(|s| (moves, s)))?
        }) else {
            return;
        };
        if let Some(active) = self.active.as_ref() {
            // only a really-enqueued merge advances the debounce stamp — a
            // dropped one (writer backpressure) retries on the next beat
            if active.handle.merge_mls_async(mls, self.windows_with_ratchet()) {
                tracing::debug!("live MLS ratchet persist (debounced)");
                self.windows_queued();
                self.delivery.mls_persisted_at = now;
                self.delivery.mls_persisted_moves = Some(moves);
            }
        }
    }

    /// Debounced accept-window persist (rides the presence tick): at most one
    /// `transport.state` merge per [`ACCEPT_SAVE_SECS`], only when dirty.
    /// Fire-and-forget like the supervisor's cursor saves — a lost save only
    /// regresses the window, which resends + re-dedup absorb (§4.7).
    pub(crate) fn save_accepted_if_due(&mut self, now: u64) {
        // a reset the writer refused retries on every beat
        if !self.delivery.accepted_dirty
            || (!self.delivery.reset_unsaved && now.saturating_sub(self.delivery.accepted_saved_at) < ACCEPT_SAVE_SECS)
        {
            return;
        }
        self.save_accepted_now();
        self.delivery.accepted_saved_at = now;
    }

    pub(crate) fn cmd_net_delivered(
        &mut self,
        from: MemberId,
        envelope: EventEnvelope,
        generation: Option<u64>,
    ) -> Result<Reply, MoltError> {
        if !self.net_generation_current(generation) {
            tracing::debug!(%from, "dropping a delivery from a torn-down mesh");
            return Ok(Reply::Ack);
        }
        if self.drop_seam.cuts(&from) || self.drop_seam.drops(&from, envelope.seq) || self.drop_seam.drops_chat(&envelope.body) {
            return Ok(Reply::Ack);
        }
        let known = match &self.net {
            Some(net) => net.peer_names.contains(&from),
            None => self.roster().contains(&from),
        };
        if !known || from == self.member() {
            tracing::warn!(%from, "dropping a delivery from an unknown or impersonated member");
            return Ok(Reply::Ack);
        }
        if envelope.by != from {
            tracing::warn!(%from, claimed = %envelope.by, "dropping a delivery whose author does not match its link");
            return Ok(Reply::Ack);
        }
        if envelope.seq == 0 || envelope.seq.max(envelope.prev_seq) > STREAM_POS_MAX {
            tracing::warn!(%from, seq = envelope.seq, prev_seq = envelope.prev_seq, "delivery=refused_position");
            return Ok(Reply::Ack);
        }
        // the disk takes nothing: no trace of the frame, it is offered again
        if self.active.as_ref().is_some_and(|a| a.handle.log_full()) {
            tracing::debug!(%from, seq = envelope.seq, "log=full");
            return Ok(Reply::Ack);
        }
        self.note_restored_seat_spoke(&from);
        self.note_relinkable_spoke(&from);
        // A founding device shares the genesis at position one. A replacement
        // entered mid-stream, and an operator skip explicitly chose a baseline.
        if envelope.seq > 1 && !self.delivery.accepted.contains_key(&from) && self.device_nostr_pk().is_some_and(|pk| {
            self.replica.as_ref().is_some_and(|r| {
                r.identities.iter().any(|i| i.member == r.member && i.nostr_pk == pk)
            })
        }) {
            self.delivery.accepted.insert(from.clone(), molt_core::AcceptedWindow {
                frontier: 1, proof: molt_core::RestoreProof::Current, ..Default::default()
            });
        }
        let window = self.delivery.accepted.get(&from);
        // a window reset for a restore owes the new incarnation from its start
        let has_history = window.is_some_and(|w| w.high > 0 || w.frontier > 0 || w.known > 0 || refetching(w));
        let is_dup = window.is_some_and(|w| {
            if molt_core::unowed_on_the_wire(&envelope.body) {
                w.is_accepted(envelope.seq)
            } else {
                here(w, envelope.seq)
            }
        });
        let prev_missing = envelope.prev_seq != 0
            && has_history
            && !window.is_some_and(|w| here(w, envelope.prev_seq));
        if !has_history {
            return self.deliver_gated(from, envelope);
        }
        let now = self.presence_now();
        self.open_hold(&from, now);
        let hold = self.delivery.inbound.entry(from.clone()).or_default();
        let told = hold.gap.told.remove(&envelope.seq).is_some();
        if is_dup || hold.held.contains_key(&envelope.seq) {
            hold.gap.repeat += u32::from(told);
            hold.passed(envelope.seq, now);
            hold.note_session(envelope.seq);
            if is_dup {
                return self.deliver_gated(from, envelope);
            }
            self.delivery.ack_due.entry(from).or_insert(now + ACK_DEBOUNCE_SECS);
            return Ok(Reply::Ack);
        }
        hold.missing.remove(&envelope.seq);
        hold.note_session(envelope.seq);
        if prev_missing {
            hold.note_missing(envelope.prev_seq, now);
        }
        // Above the cap only a chain link over an accepted prev passes: the
        // prev_seq names the sender's previous OWN ackable event, so an
        // accepted prev proves every seq between it and this one unowed -
        // the frontier skips them and nothing this receiver is owed can
        // age out unseen. Without that proof the hold stays (2026-11-27: a
        // flood of never-sent log entries between two owed envelopes
        // otherwise deadlocked the receiver behind the cap, its ack sheet
        // frozen, the sender's tail re-offered forever).
        // `prev_seq == 0`: a pre-G7 sender or a chain start, unordered as
        // ever - and never proof. The prev must also lie at or below the
        // frontier, and the frame must move the frontier (an unowed one does
        // not): a prev accepted above a hole proves nothing about the hole,
        // and `high` a window above it would read the hole as accepted.
        #[cfg(test)]
        let legacy = self.delivery.legacy_cap;
        #[cfg(not(test))]
        let legacy = false;
        let linked = !legacy && hold.linked(&envelope, !prev_missing);
        let wait = (envelope.seq > hold.cap() && !linked)
            || (envelope.prev_seq != 0 && order_sensitive(&envelope.body) && hold.blocks(envelope.seq));
        let early = if wait {
            self.delivery.inbound.get(&from).and_then(|h| self.early_plan(h, &envelope))
        } else {
            None
        };
        if wait && early.is_none() {
            let hold = self.delivery.inbound.entry(from.clone()).or_default();
            if told {
                if envelope.seq > hold.cap() && !linked {
                    hold.gap.held_cap += 1;
                } else {
                    hold.gap.held_order += 1;
                }
            }
            self.hold_envelope(&from, envelope, now);
            return Ok(Reply::Ack);
        }
        let seq = envelope.seq;
        let reply = if early.is_some() {
            self.deliver_with_range(from.clone(), envelope, early, now)
        } else {
            self.deliver_tracked(&from, envelope, now)
        };
        if told {
            let accepted = self.delivery.accepted.get(&from).is_some_and(|w| here(w, seq));
            if let Some(hold) = self.delivery.inbound.get_mut(&from) {
                if accepted {
                    hold.gap.landed += 1;
                } else {
                    hold.gap.declined += 1;
                }
            }
        }
        self.apply_ready(&from, "arrived");
        reply
    }

    /// A refused vote may be blocking the very blocks that free its place.
    pub(super) fn held_above_cap(&self, from: &str) -> bool {
        self.delivery.inbound.get(from).is_some_and(|h| {
            h.held.last_key_value().is_some_and(|(&seq, _)| seq > h.cap())
        })
    }

    /// Keep a decrypted envelope unaccepted until it may be applied; past
    /// [`HOLD_BYTES_MAX`] shed the highest seq of the largest buffer.
    pub(super) fn hold_envelope(&mut self, from: &MemberId, env: EventEnvelope, now: u64) {
        self.note_seen(from, env.seq);
        self.note_outstanding(from, env.seq);
        self.seed_chain_high(from);
        self.note_chain_frame(from, env.seq, &env.body);
        let size = serde_json::to_vec(&env).map_or(1024, |b| b.len());
        if let Some(hold) = self.delivery.inbound.get_mut(from) {
            hold.since.get_or_insert(now);
            hold.bytes += size;
            hold.held.insert(env.seq, HeldFrame { env, size, arrived_at: now });
        }
        self.delivery.ack_due.entry(from.clone()).or_insert(now + ACK_DEBOUNCE_SECS);
        let max = self.delivery.hold_bytes_cap.unwrap_or(HOLD_BYTES_MAX);
        while self.delivery.inbound.values().map(|h| h.bytes).sum::<usize>() > max {
            let Some((member, hold)) = self.delivery.inbound.iter_mut().max_by_key(|(_, h)| h.bytes) else { break };
            let Some((seq, frame)) = hold.held.pop_last() else { break };
            hold.bytes = hold.bytes.saturating_sub(frame.size);
            // owed again: what it held back keeps waiting for it
            hold.note_missing(seq, now);
            if hold.shed == 0 {
                tracing::warn!(member = %member, seq, held = hold.held.len(), "inbound_hold_shed");
            }
            hold.shed = hold.shed.saturating_add(1);
        }
    }

    /// Link accepted frames. Only a refused decline keeps the order wait.
    fn deliver_tracked(&mut self, from: &MemberId, env: EventEnvelope, arrived_at: u64) -> Result<Reply, MoltError> {
        let (seq, prev) = (env.seq, env.prev_seq);
        // D-F3: an unowed frame shares its prev with the next owed envelope;
        // linking it would take that envelope's link and stall the frontier
        let unowed = molt_core::unowed_on_the_wire(&env.body);
        let high_before = self.delivery.accepted.get(from).map_or(0, |w| w.high);
        let reply = self.deliver_with_range(from.clone(), env, None, arrived_at);
        let high = self.delivery.accepted.get(from).map_or(0, |w| w.high);
        let accepted = self.delivery.accepted.get(from).is_some_and(|w| w.is_accepted(seq));
        let now = self.presence_now();
        let legacy = self.legacy_cap_on();
        let Some(hold) = self.delivery.inbound.get_mut(from) else { return reply };
        if accepted {
            hold.refused.remove(&seq);
            hold.pending_refs.remove(&seq);
            if !unowed {
                hold.link(prev, seq);
            }
            // this accept never lifts `high` over the cap; a window an older
            // build stored over it already claims seqs it never held
            debug_assert!(
                high <= high_before || high <= hold.cap() || legacy,
                "high above frontier + window: seq={seq} frontier={}",
                hold.frontier
            );
            if high > hold.cap() && !legacy && !std::mem::replace(&mut hold.over_cap_warned, true) {
                tracing::warn!(member = %from, high, frontier = hold.frontier, remedy = "resync_seat", "window_high_over_cap");
            }
            self.store_frontier(from);
        } else if !hold.pending_refs.contains_key(&seq) {
            hold.refused.insert(seq);
            hold.note_missing(seq, now);
        }
        reply
    }

    /// Persist the frontier and the links above it with the window they
    /// guard.
    fn store_frontier(&mut self, from: &MemberId) {
        let Some(h) = self.delivery.inbound.get(from) else { return };
        let Some(w) = self.delivery.accepted.get_mut(from) else { return };
        let links: Vec<_> = h.ahead.iter().map(|(&p, &s)| (p, s)).collect();
        if w.known != 0 && w.known <= h.frontier {
            w.known = 0;
            self.delivery.accepted_dirty = true;
        }
        if w.frontier != h.frontier || w.links != links || w.early != h.early.0 {
            w.frontier = h.frontier;
            w.links = links;
            w.early.clone_from(&h.early.0);
            self.delivery.accepted_dirty = true;
        }
    }

    /// Apply, in seq order, every held envelope from `from` that may be
    /// applied now, under the same cap and order rules as a fresh arrival.
    fn apply_ready(&mut self, from: &MemberId, via: &str) {
        let legacy = self.legacy_cap_on();
        // a full log refuses them; the beat goes on once it has room
        while !self.active.as_ref().is_some_and(|a| a.handle.log_full()) {
            let Some(hold) = self.delivery.inbound.get_mut(from) else { return };
            if hold.early.0.first().is_some_and(|r| r.2 <= hold.frontier)
                && hold.held.range(..=hold.frontier).next().is_none()
            {
                self.join_early(from);
                continue;
            }
            let cap = hold.cap();
            let first_missing = hold.missing.keys().next().copied().unwrap_or(u64::MAX);
            let open = cap.min(first_missing.saturating_sub(1));
            let next = match hold.held.range(..=open).next() {
                Some((&s, _)) => Some(s),
                // past a missing seq only what needs no order
                None => hold
                    .held
                    .range(..=cap)
                    .find(|(_, f)| f.env.prev_seq == 0 || !order_sensitive(&f.env.body))
                    .map(|(s, _)| *s),
            };
            let next = next.or_else(|| {
                let (&seq, frame) = hold.held.first_key_value()?;
                let prev = self.delivery.accepted.get(from).is_some_and(|w| w.is_accepted(frame.env.prev_seq));
                (!legacy && hold.linked(&frame.env, prev) && (seq < first_missing || !order_sensitive(&frame.env.body))).then_some(seq)
            });
            let Some(seq) = next else { break };
            let Some(frame) = hold.held.remove(&seq) else { break };
            hold.bytes = hold.bytes.saturating_sub(frame.size);
            let _ = self.deliver_tracked(from, frame.env, frame.arrived_at);
        }
        let now = self.presence_now();
        let Some(hold) = self.delivery.inbound.get_mut(from) else { return };
        if hold.waiting() {
            return;
        }
        if let Some(since) = hold.since.take() {
            if hold.logged || hold.unordered > 0 || hold.shed > 0 || hold.lost > 0 {
                tracing::info!(
                    member = %from,
                    since_s = now.saturating_sub(since),
                    via,
                    unordered = hold.unordered,
                    shed = hold.shed,
                    lost = hold.lost,
                    "inbound_held_cleared"
                );
            }
        }
        hold.logged = false;
        hold.warned_at = None;
        hold.unordered = 0;
        hold.shed = 0;
        hold.lost = 0;
    }

    /// Order only: `seq` of `from`'s stream no longer holds what is behind
    /// it, then apply.
    fn settle_gap(&mut self, from: &MemberId, seq: u64, via: &str) {
        let Some(hold) = self.delivery.inbound.get_mut(from) else { return };
        if hold.settle(seq) {
            self.delivery.accepted_dirty = true;
            if hold.held.range(seq..).next().is_some() {
                hold.unordered = hold.unordered.saturating_add(1);
            }
            if via == "fallback" {
                tracing::warn!(member = %from, missing_seq = seq, held = hold.held.len(), via, "inbound_gap_skipped");
            } else {
                tracing::info!(member = %from, missing_seq = seq, held = hold.held.len(), via, "inbound_gap_skipped");
            }
        }
        self.apply_ready(from, via);
    }

    /// Give up every owed seq of `from` at or below `to` that never came,
    /// loudly, and raise the frontier there.
    pub(super) fn give_up_through(&mut self, from: &MemberId, to: u64, via: &str) {
        let window = self.delivery.accepted.get(from).cloned().unwrap_or_default();
        let Some(hold) = self.delivery.inbound.get_mut(from) else { return };
        if to <= hold.frontier {
            return;
        }
        let gone: Vec<u64> = hold
            .missing
            .range(..=to)
            .map(|(s, _)| *s)
            .chain(hold.listing.iter().flat_map(|l| l.own.range(..=to).copied()))
            .filter(|s| !here(&window, *s) && !hold.held.contains_key(s))
            .collect::<std::collections::BTreeSet<u64>>()
            .into_iter()
            .collect();
        if !gone.is_empty() {
            let n = u32::try_from(gone.len()).unwrap_or(u32::MAX);
            hold.lost = hold.lost.saturating_add(n);
            tracing::warn!(member = %from, count = gone.len(), first = gone[0], via, "inbound_gap_lost");
        }
        hold.raise(to);
        self.store_frontier(from);
        self.apply_ready(from, via);
    }

    /// Stop before any unapplied listed frame. Even a held one can be
    /// lost on restart if a full log prevents the drain before a join.
    fn listing_reach(&self, from: &MemberId) -> Option<u64> {
        let hold = self.delivery.inbound.get(from)?;
        let listing = hold.listing.as_ref()?;
        let window = self.delivery.accepted.get(from)?;
        // Even an unlisted, compacted frame may still be waiting for disk space.
        let listed = listing.own.iter().find(|s| !here(window, **s));
        let open = listed.into_iter().chain(hold.held.keys().next()).chain(hold.pending_refs.keys().next()).copied()
            .filter(|s| *s <= listing.through).min();
        Some(open.map_or(listing.through, |s| s.saturating_sub(1)))
    }

    /// G7 beat (§10): advance frontiers on listings and resend evidence,
    /// settle ordering gaps with evidence or past the bound, ask for the
    /// rest - named seqs, and the listing of what lies above the frontier.
    pub(crate) fn inbound_gap_tick(&mut self, now: u64) {
        let me = self.member();
        // a stored replay still coming in fills its gaps itself, newest
        // first: ask only once every relay's replay ended and was read
        let replaying = self.group_net.as_ref().is_some_and(|g| g.health.borrow().replaying);
        let quiet_since = if replaying {
            self.delivery.replay_quiet_since = None;
            now
        } else {
            *self.delivery.replay_quiet_since.get_or_insert(now)
        };
        if self.drop_seam.holds_wants() {
            return;
        }
        let replaying = replaying || now.saturating_sub(quiet_since) < GAP_ASK_AFTER_SECS;
        // the first replay read through: what it brought is not asked for
        let caught_up = self.group_net.as_ref().is_some_and(|g| {
            let h = g.health.borrow();
            h.subscribed && !h.catching_up
        });
        let probe_on = self.open_probe();
        if probe_on && caught_up && !replaying {
            self.open_probes(&me);
        }
        let members: Vec<MemberId> = self.delivery.inbound.keys().cloned().collect();
        for m in members {
            let Some(hold) = self.delivery.inbound.get(&m) else { continue };
            let expired: Vec<_> = hold.pending_refs.iter()
                .filter(|(_, r)| now.saturating_sub(r.since) >= GAP_FALLBACK_SECS)
                .map(|(&seq, _)| seq).collect();
            for seq in expired {
                self.finish_ref(&m, seq);
            }
            // a listing complete up to some seq: raise there
            if let Some(reach) = self.listing_reach(&m) {
                if let Some(hold) = self.delivery.inbound.get_mut(&m) {
                    if reach > hold.frontier {
                        hold.raise(reach);
                        self.store_frontier(&m);
                        self.apply_ready(&m, "listed");
                    }
                }
            }
            let window = self.delivery.accepted.get(&m).cloned().unwrap_or_default();
            let capable = self.reported_build(&m);
            let seen = self.seen_high(&m);
            let Some(hold) = self.delivery.inbound.get_mut(&m) else { continue };
            // a re-fetch that reached the sender's position is over: the
            // window is an ordinary one again, and a later gap is no resync
            let through = hold.from_start
                && hold.frontier > 0
                && hold.frontier >= seen
                && !hold.waiting()
                && hold.missing.is_empty()
                && hold.released.is_empty()
                && hold.ahead.is_empty()
                && hold.listing.is_none();
            if through {
                hold.from_start = false;
                if let Some(w) = self.delivery.accepted.get_mut(&m).filter(|w| w.proof.is_reset()) {
                    w.proof = molt_core::RestoreProof::Current;
                    self.delivery.accepted_dirty = true;
                }
            }
            // the stall clock runs only while frames wait behind the frontier
            if !hold.waiting() {
                hold.stalled_since = None;
            } else if hold.stalled_since.is_none() || hold.stalled_at != hold.frontier {
                hold.stalled_at = hold.frontier;
                hold.stalled_since = Some(now);
            }
            let capable = capable || hold.answers;
            // an older sender's round passed: below its top, what did not
            // come will not; the frontier may go as far as the held ones
            let mut jump = None;
            if let Some(at) = hold.passed_at {
                if now >= at + GAP_PASS_GRACE_SECS {
                    if !hold.answers {
                        let lowest_held = hold.held.keys().next().map_or(u64::MAX, |s| s.saturating_sub(1));
                        // The round proves absence below its lowest resend, including
                        // a compacted predecessor of the first early frame.
                        let below_early = hold.early.0.first().map_or(u64::MAX, |r| r.1.saturating_sub(1));
                        let lowest_refused = hold.refused.iter().next().map_or(u64::MAX, |s| s.saturating_sub(1));
                        // a round starts at the sender's floor and goes up:
                        // only below its lowest re-offer is a seq proven
                        // outside it
                        let below_round = hold.passed_low.saturating_sub(1);
                        jump = Some(hold.cap().min(below_round).min(lowest_held).min(lowest_refused).min(below_early));
                    }
                    hold.passed_at = None;
                }
            }
            // listed seqs whose re-publication did not land count a try
            let mut given_up = Vec::new();
            if let Some(l) = hold.listing.as_mut() {
                for (released, gaps) in [(false, &mut hold.missing), (true, &mut hold.released)] {
                    for (&seq, gap) in gaps {
                        if l.own.contains(&seq) && gap.settle_at.is_some_and(|t| now >= t) && !here(&window, seq) {
                            gap.settle_at = None;
                            let tries = hold.tries.entry(seq).or_insert(0);
                            self.delivery.accepted_dirty = true;
                            *tries = tries.saturating_add(1);
                            // A late relay can still deliver a released frame (§15).
                            if !released && *tries >= LISTED_TRIES {
                                given_up.push(seq);
                            }
                        }
                    }
                }
            }
            let filled: Vec<u64> = hold.missing.keys().copied().filter(|s| here(&window, *s)).collect();
            for s in filled {
                hold.missing.remove(&s);
            }
            hold.released.retain(|s, _| !here(&window, *s));
            let mut settle: Vec<(u64, &str)> = Vec::new();
            let mut ask: Vec<u64> = Vec::new();
            for (&seq, gap) in &hold.missing {
                let refused = hold.refused.contains(&seq);
                let listed = hold.listing.as_ref().is_some_and(|l| l.own.contains(&seq));
                if !refused && !listed && gap.settle_at.is_some_and(|t| now >= t) {
                    settle.push((seq, "resend_passed"));
                } else if (!probe_on || !listed || refused) && now.saturating_sub(gap.since) >= GAP_FALLBACK_SECS {
                    settle.push((seq, "fallback"));
                } else if !refused && hold.askable(seq, gap, now) {
                    ask.push(seq);
                }
            }
            // owed while the sender holds it, never given up: asked less
            // often, 10 s doubling to 600 s
            for (&seq, gap) in &hold.released {
                let every = GAP_ASK_EVERY_SECS.saturating_mul(1 << gap.asks.min(6)).min(PROBE_EVERY_MAX_SECS);
                if seq <= hold.cap() && gap.asked_at.map_or(true, |t| now.saturating_sub(t) >= every) {
                    ask.push(seq);
                }
            }
            ask.sort_unstable();
            // a listed seq the bound releases stays owed and asked
            let released: Vec<u64> = settle
                .iter()
                .filter(|(s, via)| {
                    *via == "fallback" && !hold.refused.contains(s) && hold.listing.as_ref().is_some_and(|l| l.own.contains(s))
                })
                .map(|(s, _)| *s)
                .collect();
            for s in released {
                // the replay bound below counts from when the seq went missing
                if let Some(gap) = hold.missing.get(&s) {
                    hold.released.insert(s, Gap { asked_at: None, ..*gap });
                }
            }
            if hold.waiting() {
                if let Some(since) = hold.since {
                    if !hold.logged && now.saturating_sub(since) >= GAP_ASK_AFTER_SECS {
                        hold.logged = true;
                        let missing_seq = hold.missing.keys().next().copied().unwrap_or(hold.frontier.saturating_add(1));
                        tracing::info!(member = %m, missing_seq, held = hold.held.len(), frontier = hold.frontier, since_s = now - since, "inbound_held");
                    }
                    let warn_due = hold.warned_at.map_or(
                        now.saturating_sub(since) >= HOLD_WARN_AFTER_SECS,
                        |t| now.saturating_sub(t) >= HOLD_WARN_EVERY_SECS,
                    );
                    if warn_due {
                        hold.warned_at = Some(now);
                        let remedy = hold.remedy(now);
                        if remedy.is_empty() {
                            tracing::warn!(member = %m, held = hold.held.len(), frontier = hold.frontier, since_s = now - since, "inbound_held_stuck");
                        } else {
                            tracing::warn!(member = %m, held = hold.held.len(), frontier = hold.frontier, since_s = now - since, remedy, "inbound_held_stuck");
                        }
                    }
                }
            }
            // anything known above the frontier: ask for the listing of it
            let above = window.known > hold.frontier
                || !hold.ahead.is_empty()
                || hold.waiting()
                || !hold.missing.is_empty()
                || (hold.from_start && window.high > hold.frontier);
            if !above && hold.listing.is_none() {
                hold.unanswered = 0;
            }
            let probing = !above && hold.listing.is_none() && hold.probe_due(now, capable);
            let list_due = probing
                || (above
                    && hold.listing.is_none()
                    && hold.listing_asked_at.map_or(true, |t| now.saturating_sub(t) >= GAP_ASK_EVERY_SECS)
                    && hold.since.map_or(true, |s| now.saturating_sub(s) >= GAP_ASK_AFTER_SECS));
            // a replay excuses a missing seq only up to the order bound: one
            // that never ends held a reset window at frontier 0 for hours
            // (field 2026-12-04)
            if replaying {
                ask.retain(|s| {
                    hold.missing.get(s).or_else(|| hold.released.get(s)).is_some_and(|g| now.saturating_sub(g.since) >= GAP_FALLBACK_SECS)
                });
            }
            ask.truncate(molt_net::gap::GAP_MAX_SEQS);
            let mut asked = false;
            if let Some(group) = self.group_net.as_ref() {
                // the LISTING ask runs even while a replay is still coming
                // in: it re-publishes nothing, and a flood between two owed
                // envelopes needs it to move the frontier (2026-11-27)
                if list_due {
                    let want = molt_net::gap::GapWant::range(me.clone(), m.clone(), hold.frontier, hold.cap());
                    // the seam loses the frame on the wire: it went out
                    if self.drop_seam.drops_listing_ask() || group.handle.publish_control(want.to_frame()) {
                        tracing::debug!(member = %m, after = hold.frontier, probe = probing, "gap_list_ask");
                        hold.listing_asked_at = Some(now);
                        asked = true;
                        if probing {
                            hold.probe_asks = hold.probe_asks.saturating_add(1);
                        }
                    }
                }
                if !ask.is_empty() {
                    let want = molt_net::gap::GapWant::new(me.clone(), m.clone(), ask.clone());
                    if group.handle.publish_control(want.to_frame()) {
                        tracing::debug!(member = %m, seqs = ?ask, "gap_want");
                        hold.gap.asked = hold.gap.asked.saturating_add(u32::try_from(ask.len()).unwrap_or(u32::MAX));
                        for s in &ask {
                            if let Some(g) = hold.missing.get_mut(s) {
                                g.asked_at = Some(now);
                            } else if let Some(g) = hold.released.get_mut(s) {
                                g.asked_at = Some(now);
                                g.asks = g.asks.saturating_add(1);
                            }
                        }
                    }
                }
            }
            hold.warn_gap_stuck(&m, &window, seen, now);
            if asked && hold.answers {
                hold.unanswered = hold.unanswered.saturating_add(1);
                // never inside the sender's own refusal window: a seq it
                // re-published to us may still be coming
                let refuse = molt_net::group_runtime::GAP_RESEND_REFUSE.as_secs();
                let quiet = hold.answered_at.map_or(true, |t| now.saturating_sub(t) >= refuse);
                if hold.unanswered >= ANSWER_AGES_AFTER_ASKS && quiet {
                    hold.answers = false;
                    tracing::debug!(member = %m, asks = hold.unanswered, "gap_answers_aged");
                }
            }
            for seq in given_up {
                if let Some(hold) = self.delivery.inbound.get_mut(&m) {
                    if let Some(l) = hold.listing.as_mut() {
                        l.own.remove(&seq);
                    }
                    hold.missing.remove(&seq);
                    hold.released.remove(&seq);
                    hold.lost = hold.lost.saturating_add(1);
                }
                tracing::warn!(member = %m, count = 1, first = seq, via = "resent_absent", "inbound_gap_lost");
            }
            if let Some(to) = jump {
                self.give_up_through(&m, to, "resend_passed");
            }
            for (seq, via) in settle {
                self.settle_gap(&m, seq, via);
            }
            self.apply_ready(&m, "filled");
            self.retry_early(&m);
        }
        let empty = molt_core::AcceptedWindow::default();
        for (m, h) in self.delivery.inbound.iter_mut() {
            h.note_owed(self.delivery.accepted.get(m).unwrap_or(&empty), now);
        }
        let behind = self.behind_peers();
        if behind != self.delivery.behind {
            self.delivery.behind = behind;
            self.recompute_net_health();
        }
    }

    /// A gap want reached this node: only the named sender answers, off
    /// the actor (§10).
    pub(crate) fn cmd_net_gap_wanted(
        &mut self,
        from: &MemberId,
        of: &MemberId,
        seqs: Vec<u64>,
        range: Option<(u64, u64)>,
    ) {
        if !self.gap_want_is_ours(from, of) {
            return;
        }
        if let Some(&lo) = seqs.iter().min() {
            let now = self.presence_now();
            self.delivery.gap_asked.insert(from.clone(), (now, lo));
        }
        if let Some(group) = self.group_net.as_ref() {
            group.handle.answer_gap(from.clone(), seqs, range);
        }
    }

    /// Only a roster member's want, and only for this node's own stream.
    pub(crate) fn gap_want_is_ours(&self, from: &MemberId, of: &MemberId) -> bool {
        *of == self.member() && *from != self.member() && self.roster().contains(from)
    }

    /// The sender answered our gap want: `gone` never comes, `resent` must
    /// land within the skew grace.
    pub(crate) fn cmd_net_gap_answered(&mut self, from: MemberId, to: MemberId, resent: Vec<u64>, gone: Vec<u64>) {
        if to != self.member() {
            return;
        }
        let now = self.presence_now();
        let Some(hold) = self.delivery.inbound.get_mut(&from) else { return };
        hold.answers = true;
        hold.unanswered = 0;
        hold.answered_at = Some(now);
        hold.passed_at = None;
        for s in &resent {
            if let Some(g) = hold.missing.get_mut(s).or_else(|| hold.released.get_mut(s)) {
                g.settle_at.get_or_insert(now + GAP_PASS_GRACE_SECS);
            }
            if *s > hold.frontier {
                hold.gap.resent = hold.gap.resent.saturating_add(1);
                hold.gap.told.insert(*s, now);
            }
        }
        while hold.gap.told.len() > TOLD_MAX {
            hold.gap.told.pop_first();
        }
        // a `gone` outside what this seat asked is no answer: an older
        // sender says it for seqs it never read (§13)
        let asked = |h: &SenderHold, s: u64| s > h.frontier && s <= h.cap();
        let (valid, stray): (Vec<u64>, Vec<u64>) = gone.into_iter().partition(|s| asked(hold, *s));
        if !stray.is_empty() {
            tracing::debug!(%from, count = stray.len(), first = stray[0], "gap_gone_ignored");
        }
        for s in valid {
            if let Some(h) = self.delivery.inbound.get_mut(&from) {
                h.released.remove(&s);
                if let Some(l) = h.listing.as_mut() {
                    l.own.remove(&s);
                }
            }
            self.settle_gap(&from, s, "gone");
        }
    }

    /// The sender listed its own seqs in `(after, through]`: what is not
    /// listed is not owed, what is listed and not here is asked for.
    pub(crate) fn cmd_net_gap_listed(&mut self, from: &MemberId, to: &MemberId, after: u64, through: u64, own: Vec<u64>) {
        if *to != self.member() {
            return;
        }
        let now = self.presence_now();
        let window = self.delivery.accepted.get(from).cloned().unwrap_or_default();
        let probe_on = self.open_probe();
        let Some(hold) = self.delivery.inbound.get_mut(from) else { return };
        hold.answers = true;
        hold.unanswered = 0;
        hold.answered_at = Some(now);
        hold.passed_at = None;
        // too wide, too high, or a stale page beside a newer one held:
        // changes nothing
        if through > STREAM_POS_MAX
            || through > after.saturating_add(molt_net::gap::GAP_RANGE_MAX)
            || hold.listing.as_ref().is_some_and(|l| l.through >= through)
        {
            return;
        }
        // a full page, or a range that reached its width: there may be more,
        // also on an ask sent before the probe armed
        hold.probe = (hold.probe || probe_on)
            && (own.len() >= molt_net::gap::GAP_LIST_MAX || through >= after.saturating_add(molt_net::gap::GAP_RANGE_MAX));
        hold.probe_more = hold.probe;
        hold.probe_asks = 0;
        // A level answer can retire a saved hint alone. It proves no delivery.
        if after == hold.frontier && through == after && own.is_empty() && window.known > after
            && hold.listing_asked_at.is_some()
            && !hold.waiting() && hold.ahead.is_empty() && hold.missing.is_empty()
            && hold.released.is_empty() && hold.refused.is_empty()
        {
            if let Some(w) = self.delivery.accepted.get_mut(from) {
                w.known = 0;
                self.delivery.accepted_dirty = true;
            }
        }
        if after > hold.frontier || through <= hold.frontier {
            return;
        }
        let own: std::collections::BTreeSet<u64> = own.into_iter().filter(|s| *s > hold.frontier && *s <= through).collect();
        let unlisted: Vec<u64> = hold.missing.range(..=through).map(|(s, _)| *s).filter(|s| !own.contains(s)).collect();
        for s in &own {
            if !here(&window, *s) && !hold.refused.contains(s) {
                // settled at the order bound before this page named it: nobody
                // would ask for it again, and the probe would stay behind
                if probe_on {
                    hold.settled.remove(s);
                } else if hold.settled.contains(s) {
                    hold.released.entry(*s).or_insert(Gap { since: now, asked_at: None, settle_at: None, asks: 0 });
                    continue;
                }
                hold.note_missing(*s, now);
            }
        }
        if let (Some(w), Some(&last)) = (self.delivery.accepted.get_mut(from), own.last()) {
            if last > w.known && !here(w, last) {
                w.known = last;
                self.delivery.accepted_dirty = true;
            }
        }
        hold.listing = Some(Listing { through, own });
        for s in unlisted {
            self.settle_gap(from, s, "gone");
        }
        if let Some(reach) = self.listing_reach(from) {
            if let Some(hold) = self.delivery.inbound.get_mut(from) {
                if reach > hold.frontier {
                    hold.raise(reach);
                    self.store_frontier(from);
                }
            }
        }
        self.apply_ready(from, "listed");
    }

    /// Take over the stored windows at open, and with them every debt they
    /// name; a window that names none, or belongs to no seat, is not asked
    /// about.
    pub(crate) fn resume_windows(
        &mut self,
        mut windows: std::collections::BTreeMap<MemberId, molt_core::AcceptedWindow>,
    ) {
        self.parked.resume(&mut windows);
        // Replay can include the old device's last reaction before a re-key.
        self.reaction_seqs.retain(|_, marks| {
            marks.retain(|m, (local, _)| windows.get(m).map_or(true, |w| *local >= w.reaction_start));
            !marks.is_empty()
        });
        self.delivery.accepted = windows;
        let now = self.presence_now();
        for m in self.roster() {
            if !self.delivery.accepted.get(&m).is_some_and(|w| {
                refetching(w) || !w.links.is_empty() || !w.early.is_empty() || w.known > w.frontier
            }) {
                continue;
            }
            self.open_hold(&m, now);
        }
        // The log can already contain the target when the saved window
        // predates the last drain. Replay through the normal authority checks.
        let ready: Vec<_> = self
            .parked
            .targets_in_order()
            .filter(|id| self.chat_pos.contains_key(id))
            .collect();
        for id in ready {
            self.drain_chat_refs(id);
        }
    }

    /// `member`'s hold, built from its window unless this session has one.
    fn open_hold(&mut self, member: &MemberId, now: u64) {
        if self.delivery.inbound.contains_key(member) {
            return;
        }
        if let Some(w) = self.delivery.accepted.get_mut(member) {
            self.delivery.inbound.insert(member.clone(), SenderHold::of_window(w, now));
            w.gaps = None;
            w.pending_refs.clear();
            self.join_early(member);
        }
    }

    /// Arm the open probe once per session for every sender this seat holds
    /// history with; a runtime rebuild keeps the holds, so it re-arms none.
    pub(super) fn open_probes(&mut self, me: &MemberId) {
        let fresh: Vec<MemberId> = self
            .delivery
            .accepted
            .iter()
            .filter(|(m, w)| *m != me && w.high > 0 && !self.delivery.probed.contains(*m))
            .map(|(m, _)| m.clone())
            .collect();
        for m in fresh {
            self.delivery.probed.insert(m.clone());
            self.open_hold(&m, self.presence_now());
            if let Some(hold) = self.delivery.inbound.get_mut(&m) {
                hold.probe = true;
            }
        }
    }

    /// The senders whose stream this seat knows it is behind on, for at
    /// least the ask delay.
    pub(crate) fn behind_peers(&self) -> Vec<MemberId> {
        let now = self.presence_now();
        let empty = molt_core::AcceptedWindow::default();
        let probe_on = self.open_probe();
        let mut peers: Vec<MemberId> = self
            .delivery
            .inbound
            .iter()
            .filter(|(m, h)| h.behind(self.delivery.accepted.get(*m).unwrap_or(&empty), now, probe_on))
            .map(|(m, _)| m.clone())
            .collect();
        peers.sort();
        peers
    }

    /// The open probe: the release switch, or a test forcing it on.
    pub(crate) fn open_probe(&self) -> bool {
        OPEN_PROBE || self.drop_seam.forces_probe()
    }

    /// A seq of `member` delivered but left unaccepted (the D7 park).
    #[cfg(test)]
    pub(crate) fn park_for_test(&mut self, member: &str, seq: u64) {
        if let Some(h) = self.delivery.inbound.get_mut(member) {
            h.refused.insert(seq);
        }
    }

    /// The own outbox holds a tail these seats are owed: its hourly budget
    /// is spent (empty = a round went out again).
    pub(crate) fn cmd_net_resend_held(&mut self, owed: Vec<MemberId>, generation: Option<u64>) -> Result<Reply, MoltError> {
        if !self.net_generation_current(generation) {
            return Ok(Reply::Ack);
        }
        let now = self.presence_now();
        self.delivery.resend_held = if owed.is_empty() {
            None
        } else {
            Some((owed, self.delivery.resend_held.as_ref().map_or(now, |(_, since)| *since)))
        };
        self.recompute_net_health();
        Ok(Reply::Ack)
    }

    /// The own outbox's floor report.
    pub(crate) fn cmd_net_ack_floors(
        &mut self,
        floors: std::collections::BTreeMap<MemberId, u64>,
        pinning: Vec<MemberId>,
        generation: Option<u64>,
    ) -> Result<Reply, MoltError> {
        if self.net_generation_current(generation) {
            self.delivery.ack_floors = molt_net::group_runtime::AckFloors { floors, pinning };
        }
        Ok(Reply::Ack)
    }

    /// A hold whose only content is a missing seq (a D7-refused first frame).
    #[cfg(test)]
    pub(crate) fn note_missing_for_test(&mut self, member: &str, seq: u64) {
        let now = self.presence_now();
        let hold = self.delivery.inbound.entry(member.to_string()).or_insert_with(|| SenderHold::new(0, Vec::new()));
        hold.note_missing(seq, now);
    }

    #[cfg(test)]
    pub(crate) fn listing_asked_for_test(&self, member: &str) -> Option<u64> {
        self.delivery.inbound.get(member).and_then(|h| h.listing_asked_at)
    }

    #[cfg(test)]
    pub(crate) fn listing_through_for_test(&self, member: &str) -> Option<u64> {
        self.delivery.inbound.get(member).and_then(|h| h.listing.as_ref()).map(|l| l.through)
    }

    #[cfg(test)]
    pub(crate) fn inbound_held_has(&self, member: &str, seq: u64) -> bool {
        self.delivery.inbound.get(member).is_some_and(|h| h.held.contains_key(&seq))
    }

    fn legacy_cap_on(&self) -> bool {
        #[cfg(test)]
        return self.delivery.legacy_cap;
        #[cfg(not(test))]
        false
    }

    #[cfg(test)]
    pub(crate) fn window_over_cap_warned(&self, member: &str) -> bool {
        self.delivery.inbound.get(member).is_some_and(|h| h.over_cap_warned)
    }

    #[cfg(test)]
    pub(crate) fn inbound_held_bytes(&self, member: &str) -> usize {
        self.delivery.inbound.get(member).map_or(0, |h| h.bytes)
    }

    /// Restore waits for ordering, even if delivery remains owed afterwards.
    pub(crate) fn inbound_held_from(&self, member: &str) -> bool {
        self.delivery.inbound.get(member).is_some_and(|h| !h.held.is_empty() || !h.missing.is_empty())
    }

    /// The held streams, for the status view.
    pub(crate) fn inbound_held_view(&self) -> Vec<molt_core::InboundHeld> {
        let now = self.presence_now();
        let mut rows: Vec<molt_core::InboundHeld> = self
            .delivery
            .inbound
            .iter()
            .filter(|(_, h)| {
                h.waiting()
                    || !h.missing.is_empty()
                    || !h.ahead.is_empty()
                    || h.owed_since.is_some()
                    || (h.from_start && h.frontier == 0)
            })
            .map(|(m, h)| molt_core::InboundHeld {
                member: m.clone(),
                missing_seq: h.missing.keys().next().copied().unwrap_or(h.frontier.saturating_add(1)),
                held: u32::try_from(h.held.len()).unwrap_or(u32::MAX),
                since: h.since.unwrap_or(0),
                frontier: h.frontier,
                bytes: u64::try_from(h.bytes).unwrap_or(u64::MAX),
                missing: u32::try_from(h.missing.len()).unwrap_or(u32::MAX),
                from_start: h.from_start,
                remedy: h.remedy(now).to_string(),
                known: self
                    .seen_high(m)
                    .max(self.delivery.accepted.get(m).map_or(0, |w| w.known))
                    .max(h.held.keys().next_back().copied().unwrap_or(0))
                    .max(h.missing.keys().next_back().copied().unwrap_or(0))
                    .max(h.listing.as_ref().and_then(|l| l.own.iter().next_back().copied()).unwrap_or(0)),
                owed_since: h.owed_since.unwrap_or(0),
            })
            .collect();
        // a reset window nothing has reached yet waits all the same
        for (m, w) in &self.delivery.accepted {
            if w.proof.is_reset() && w.high == 0 && !self.delivery.inbound.contains_key(m) {
                rows.push(molt_core::InboundHeld { member: m.clone(), missing_seq: 1, from_start: true, ..Default::default() });
            }
        }
        rows
    }

    /// The seats whose inbound frames this node holds back.
    pub(crate) fn inbound_held_seats(&self) -> std::collections::BTreeSet<MemberId> {
        self.inbound_held_view()
            .into_iter()
            .filter(|r| r.from_start || self.delivery.inbound.get(&r.member).is_some_and(SenderHold::waiting))
            .map(|r| r.member)
            .collect()
    }

    /// Publish ONE claim sheet covering every member we owe an ack.
    ///
    /// The mesh emits per leg and skips a member it has no link to; on a
    /// broadcast that member is precisely the one the ack must still reach, so
    /// the per-peer loop is deleted rather than ported.
    ///
    /// The sheet is FULL STATE, so an unchanged one is not republished: on a
    /// quiet republic the steady state is zero frames.
    fn flush_group_ack(&mut self, due: &[MemberId]) {
        // a re-key not drained yet: the windows here are older than the group
        let Some(on) = self.group_net.as_ref().and_then(|g| settled_branch(&g.mls)) else { return };
        let Some(moment) = self.ack_moment() else { return };
        self.settle_ack_due(due, &moment);
        let Some(ack) = self.group_ack_of(due, &moment) else { return };
        if let Some(group) = self.group_net.as_ref() {
            group.handle.publish_ack(ack.clone(), on);
            self.delivery.last_group_ack = Some(ack);
            self.delivery.ack_lost = false;
        }
    }

    /// Every sender is owed an ack by `at`.
    pub(crate) fn owe_acks(&mut self, at: u64) {
        for m in self.delivery.accepted.keys() {
            let due = self.delivery.ack_due.entry(m.clone()).or_insert(at);
            *due = at.min(*due);
        }
    }

    /// A (re)started seat speaks once: peers holding a tail for it re-offer
    /// only to a seat they hear (delivery guarantee §4.4). What the log has
    /// not synced follows with the next beat.
    pub(crate) fn first_group_ack(&mut self) -> molt_net::group_ack::GroupAck {
        let Some(moment) = self.ack_moment() else {
            self.delivery.last_group_ack = None;
            self.owe_acks(self.presence_now());
            return molt_net::group_ack::GroupAck::new(self.member(), std::collections::BTreeMap::new());
        };
        let sheet = moment.windows.iter().map(|(m, w)| (m.clone(), w.for_sheet())).collect();
        let mut ack = molt_net::group_ack::GroupAck::new(self.member(), sheet);
        ack.chain_seq = moment.chain_seq;
        ack
    }

    /// What an ack may claim now: only messages the log has synced. While
    /// newer ones are on their way to the disk, the windows of this moment
    /// wait for them, and no newer moment takes their place.
    fn ack_moment(&mut self) -> Option<AckMoment> {
        let seq = self.next_seq.saturating_sub(1);
        let synced = self.active.as_ref().map_or(seq, |a| a.handle.synced_seq());
        if synced < seq {
            if let Some(waiting) = self.delivery.ack_wait.take() {
                if waiting.seq <= synced {
                    return Some(waiting);
                }
                self.delivery.ack_wait = Some(waiting);
                return None;
            }
        }
        let now = AckMoment { seq, windows: self.completed_windows(), chain_seq: self.delivery.own_chain_seq };
        if synced < seq {
            self.delivery.ack_wait = Some(now);
            return None;
        }
        self.delivery.ack_wait = None;
        Some(now)
    }

    /// `due` is answered; who sent more since `moment` is owed another ack.
    fn settle_ack_due(&mut self, due: &[MemberId], moment: &AckMoment) {
        let again = self.presence_now() + ACK_DEBOUNCE_SECS;
        for m in due {
            if self.delivery.accepted.get(m) == moment.windows.get(m) {
                self.delivery.ack_due.remove(m);
            } else {
                self.delivery.ack_due.insert(m.clone(), again);
            }
        }
    }

    #[cfg(test)]
    pub(crate) fn next_group_ack(&mut self, due: &[MemberId]) -> Option<molt_net::group_ack::GroupAck> {
        let moment = self.ack_moment()?;
        self.group_ack_of(due, &moment)
    }

    /// The sheet to publish now, `None` = say nothing. Every subject we
    /// owe, plus everyone the last sheet already spoke about - dropping a
    /// subject would read as "no longer accepting", and the receiver would
    /// keep resending what we hold.
    fn group_ack_of(&self, due: &[MemberId], moment: &AckMoment) -> Option<molt_net::group_ack::GroupAck> {
        let mut claims: std::collections::BTreeMap<MemberId, molt_core::AcceptedWindow> =
            std::collections::BTreeMap::new();
        let subjects: Vec<MemberId> = due
            .iter()
            .cloned()
            .chain(
                self.delivery.last_group_ack
                    .as_ref()
                    .map(|a| a.claims.keys().cloned().collect::<Vec<_>>())
                    .unwrap_or_default(),
            )
            .collect();
        for m in subjects {
            if let Some(win) = moment.windows.get(&m) {
                claims.insert(m, win.for_sheet());
            }
        }
        let chain_seq = moment.chain_seq;
        if claims.is_empty() && chain_seq == 0 {
            return None;
        }
        let mut ack = molt_net::group_ack::GroupAck::new(self.member(), claims);
        ack.chain_seq = chain_seq;
        // nothing changed - say nothing, if the last one left
        (self.delivery.ack_lost || !same_sheet(self.delivery.last_group_ack.as_ref(), &ack)).then_some(ack)
    }

    /// D2 Q1-B: an own chain frame recorded since the last sheet.
    fn chain_seq_moved(&self) -> bool {
        self.delivery.own_chain_seq != self.delivery.last_group_ack.as_ref().map_or(0, |a| a.chain_seq)
    }

    /// D2 Q1-B: `from`'s sheet names its newest own chain frame; every
    /// frame of it below that seq is superseded.
    pub(crate) fn cmd_net_peer_chain_seq(&mut self, from: MemberId, seq: u64, generation: Option<u64>) -> Result<Reply, MoltError> {
        if !self.net_generation_current(generation) || self.drop_seam.cuts(&from) {
            return Ok(Reply::Ack);
        }
        if seq == 0 || seq > STREAM_POS_MAX || from == self.member() || !self.roster().contains(&from) {
            return Ok(Reply::Ack);
        }
        let e = self.delivery.chain_advertised.entry(from).or_insert(0);
        *e = (*e).max(seq);
        Ok(Reply::Ack)
    }

    /// The delivery-guarantee beat (1 s ticker, E7 review): flush the due
    /// delivery ACKs and run the debounced accept-window / live-ratchet
    /// persists. Its own fast tick — riding the 30 s presence tick alone
    /// stretched the 3 s ack debounce into a 33 s latency that lost the race
    /// against the sender's 30 s resend timer, and widened the accept-window
    /// crash-regression from seconds to half a minute.
    pub(crate) fn cmd_net_delivery_tick(&mut self) -> Result<Reply, MoltError> {
        let now = self.presence_now();
        if let Some(mls) = self.group_mls() {
            self.drain_rekeys(&mls);
            self.note_stored_commits(&mls);
        }
        if let Some((member, seq)) = self.drop_seam.take_regress() {
            self.regress_window(&member, seq, now);
        }
        for (from, block) in self.drop_seam.take_blocks() {
            self.receive_block_at(&from, None, block);
        }
        self.save_chain_if_owed(false);
        self.retry_local_writes();
        self.note_log_state();
        // the ratchet's write carries the windows; the rest of the time
        // they go alone
        self.persist_mls_if_due(now);
        self.save_accepted_if_due(now);
        self.save_final_if_owed();
        self.save_link_coordinator_if_owed();
        self.flush_due_acks(now);
        // N3: the final height moves without a block
        self.note_seat_restored_elsewhere();
        // a peer falling silent has no event of its own: this beat carries it
        self.push_outbox_reach();
        // G7: settle or ask for the gaps a held stream waits on
        self.inbound_gap_tick(now);
        self.release_decision_lines(now);
        // the mirror worker's planning beat (mirroring §3.3; gated inside)
        self.mirror_worker_tick(now);
        self.download_tick(crate::now_secs());
        self.mirror_decl_tick(now);
        self.wiki_base_tick();
        self.vault_payload_tick();
        self.vault_base_tick();
        self.ext_tick(now);
        self.dip_tick(now);
        self.bots_tick(now);
        self.dao_tick();
        // after the DAO key's frames: a signature waits for them
        self.ext_send(now);
        self.retry_settled_restore_approvals();
        // A2.2: held seals land once their round has passed
        self.drain_held_seals();
        self.auto_checkpoint_tick();
        self.lock_tick();
        if self.drop_seam.beacon_now.swap(false, std::sync::atomic::Ordering::SeqCst) {
            self.chain.beacon_at = 1;
        }
        self.chain_heal_tick();
        self.sign_held_approvals();
        self.wake_tick();
        self.check_tick();
        self.wallet_run_tick(now);
        self.effects_tick();
        Ok(Reply::Ack)
    }

    // A read can see a transition between beats. Notify the other mirror then too.
    pub(crate) fn note_writer_progress(&mut self) {
        let delayed = self.active.as_ref().is_some_and(|active| {
            let (_, elapsed) = active.handle.writer_progress();
            elapsed >= std::time::Duration::from_secs(2)
        });
        if std::mem::replace(&mut self.session.storage_delayed, delayed) != delayed {
            self.emit_session(crate::SessionScope::Full);
        }
    }

    /// A recovered file cannot clear another file's failure or a log backlog.
    pub(crate) fn note_log_state(&mut self) {
        self.note_writer_progress();
        let Some(active) = &self.active else { return };
        let behind = self.storage_owed() || active.handle.failed();
        if std::mem::replace(&mut self.delivery.storage_behind, behind) == behind
            && (!behind || self.session.notice == "storage-failed")
        {
            return;
        }
        if behind {
            self.session.notice = "storage-failed".to_string();
        } else if self.session.notice == "storage-failed" {
            self.session.notice.clear();
        }
        self.emit_session(crate::SessionScope::Full);
    }

    /// Send every delivery ACK that has come due (§4.3): one control frame
    /// per owed sender, carrying this node's accept window over THAT
    /// sender's events. Best-effort off the actor (the send_ping path); a
    /// lost ack is re-armed by the sender's next resend arriving as a dup.
    /// Test seam body: keep only `member`'s accept marks at or below `seq`.
    fn regress_window(&mut self, member: &MemberId, seq: u64, now: u64) {
        let Some(old) = self.delivery.accepted.get(member).cloned() else { return };
        let mut w = molt_core::AcceptedWindow { proof: old.proof, ..Default::default() };
        for s in seq.saturating_sub(molt_core::ACCEPT_WINDOW_BITS)..=seq.min(old.high) {
            if s > 0 && old.is_accepted(s) {
                let _ = w.accept(s);
            }
        }
        w.frontier = old.frontier.min(w.high);
        w.links = old.links.iter().copied().filter(|(_, s)| *s <= w.high).collect();
        self.delivery.accepted.insert(member.clone(), w);
        self.delivery.inbound.remove(member);
        self.delivery.accepted_dirty = true;
        self.delivery.ack_due.insert(member.clone(), now);
    }

    pub(crate) fn flush_due_acks(&mut self, now: u64) {
        let due: Vec<MemberId> = self
            .delivery.ack_due
            .iter()
            .filter(|(_, at)| **at <= now)
            .map(|(m, _)| m.clone())
            .collect();
        // N5.3: a Nostr workspace acks over the group channel — ONE 445 for
        // the whole republic. Read FIRST, because everything below is a
        // queue-mesh concept and the mesh branch would otherwise drop these
        // deadlines on the floor, which is how the guarantee was silently
        // 100% off over broadcast.
        if let Some(group) = self.group_net.as_ref() {
            if group.handle.take_ack_lost() {
                self.delivery.ack_lost = true;
                self.owe_acks(now + ACK_AGAIN_SECS);
            }
            // one try with all that is due: a second would spend the moment
            if !due.is_empty() || self.chain_seq_moved() {
                self.flush_group_ack(&due);
            }
            return;
        }
        if due.is_empty() {
            return;
        }
        let (transport, group, peers) = {
            let Some(net) = self.net.as_ref() else {
                // no live mesh to ack over — drop the deadlines (the sender's
                // resend after the mesh returns re-arms them)
                for m in &due {
                    self.delivery.ack_due.remove(m);
                }
                return;
            };
            if !net.is_real() {
                for m in &due {
                    self.delivery.ack_due.remove(m);
                }
                return;
            }
            let (Some(transport), Some(group)) = (net.runtime_transport(), net.group_arc())
            else {
                return;
            };
            let peers: Vec<PeerLink> =
                net.mesh().iter().filter_map(PeerLink::from_mesh).collect();
            (transport, group, peers)
        };
        let Some(moment) = self.ack_moment() else { return };
        self.settle_ack_due(&due, &moment);
        for member in due {
            let Some(window) = moment.windows.get(&member) else {
                continue; // nothing ever accepted — nothing to report
            };
            let Some(peer) = peers.iter().find(|p| p.member == member) else {
                continue; // no leg to this member right now
            };
            let Ok(mut payload) = serde_json::to_vec(&window.for_sheet()) else {
                continue;
            };
            let mut frame = molt_net::MESH_ACK_TAG.to_vec();
            frame.append(&mut payload);
            tokio::spawn(Self::send_ping(
                transport.clone(),
                group.clone(),
                peer.clone(),
                frame,
            ));
        }
    }

    /// Encrypt one control `payload` on the SHARED group and send it onto
    /// `peer`'s inbound queue (best-effort). The single send path for the
    /// control frames — today [`molt_net::MESH_ACK_TAG`]`‖window` (the
    /// delivery guarantee's ACK, §4.3).
    pub(crate) async fn send_ping(
        transport: molt_net::LoopbackTransport,
        group: Arc<Mutex<molt_net::MlsMember>>,
        peer: PeerLink,
        tag: Vec<u8>,
    ) {
        // one ratchet advance per ping, on the shared group (same Arc the
        // supervisor uses — locked in sequence)
        let Some(ct) = group.lock().ok().and_then(|mut g| g.encrypt(&tag).ok()) else {
            tracing::debug!(member = %peer.member, "encrypting the mesh ping failed");
            return;
        };
        // a fresh random id per ping: the receiver's reassembler dedups by
        // message id, so a reused id would be dropped before it could stamp
        // liveness (and a random 16 bytes never collides with the outbox's
        // derived ids)
        let mut idb = [0u8; 16];
        if getrandom::getrandom(&mut idb).is_err() {
            return;
        }
        if let Err(e) =
            supervisor::send_framed(&transport, peer.snd0(), &peer.wrap_out, molt_net::MsgId(idb), &ct)
                .await
        {
            tracing::debug!(member = %peer.member, error = %e, "mesh ping send failed");
        }
    }
}

#[cfg(test)]
mod probe_tests {
    use super::*;

    fn hold(probe: bool) -> SenderHold {
        SenderHold { probe, ..SenderHold::new(10, Vec::new()) }
    }

    /// An unanswered ask is judged when the next one is due, never on the
    /// tick after it; a sender known to answer is asked again on a
    /// growing interval and never given up on by time.
    #[test]
    fn the_probe_re_asks_a_capable_sender_on_a_growing_interval() {
        let mut h = hold(true);
        assert!(h.probe_due(100, true), "the first ask goes at once");
        h.listing_asked_at = Some(100);
        h.probe_asks = 1;
        assert!(!h.probe_due(101, true), "not on the next tick");
        assert!(!h.probe_due(109, true));
        assert!(h.probe_due(110, true), "due after the ask interval");
        h.listing_asked_at = Some(110);
        h.probe_asks = 2;
        assert!(!h.probe_due(129, true) && h.probe_due(130, true), "the interval doubles");
        h.probe_asks = 30;
        assert!(h.probe_due(110 + PROBE_EVERY_MAX_SECS, true), "capped, never given up");
        assert!(h.probe, "still armed");
    }

    /// A sender not known to answer listings (an older build) gets the one
    /// ask; silence after it asks nothing more until it is known.
    #[test]
    fn an_old_sender_gets_one_ask_then_silence() {
        let mut h = hold(true);
        assert!(h.probe_due(100, false));
        h.listing_asked_at = Some(100);
        h.probe_asks = 1;
        assert!(!h.probe_due(100 + PROBE_EVERY_MAX_SECS * 10, false), "no second ask");
        assert!(h.probe_due(100 + GAP_ASK_EVERY_SECS, true), "a reported build resumes it");
    }

    /// The probe ends on a short page or on a "nothing above" answer, and
    /// goes on after a full one.
    #[test]
    fn the_probe_pages_on_a_full_listing_and_ends_on_a_short_or_level_one() {
        let mut st = crate::net::test_support::presence_fixture();
        let bob = "bob".to_string();
        let me = st.member();
        st.delivery.inbound.insert(bob.clone(), hold(true));
        let full: Vec<u64> = (11..).take(molt_net::gap::GAP_LIST_MAX).collect();
        let through = *full.last().expect("full");
        st.cmd_net_gap_listed(&bob, &me, 10, through, full);
        assert!(st.delivery.inbound[&bob].probe && st.delivery.inbound[&bob].probe_more, "a full page: more to come");
        st.delivery.inbound.insert(bob.clone(), hold(true));
        st.cmd_net_gap_listed(&bob, &me, 10, 12, vec![11, 12]);
        assert!(!st.delivery.inbound[&bob].probe, "a short page ends it");
        st.delivery.inbound.insert(bob.clone(), hold(true));
        st.cmd_net_gap_listed(&bob, &me, 10, 10, Vec::new());
        assert!(!st.delivery.inbound[&bob].probe && !st.delivery.inbound[&bob].probe_more, "level: nothing above");
    }

    /// A full page answering an ask sent before the probe armed (a replay
    /// still coming in) still promises more: delivering it must not clear
    /// `behind` before the next page is asked. With the switch off nothing
    /// arms.
    #[test]
    fn a_full_page_before_the_probe_armed_stays_behind_once_delivered() {
        for force in [true, false] {
            let mut st = crate::net::test_support::presence_fixture();
            st.drop_seam.force_probe.store(force, std::sync::atomic::Ordering::SeqCst);
            let bob = "bob".to_string();
            let me = st.member();
            st.delivery.inbound.insert(bob.clone(), hold(false));
            let full: Vec<u64> = (11..).take(molt_net::gap::GAP_LIST_MAX).collect();
            let through = *full.last().expect("full");
            st.cmd_net_gap_listed(&bob, &me, 10, through, full);
            let mut w = molt_core::AcceptedWindow::default();
            for s in 1..=through {
                assert!(w.accept(s));
            }
            st.delivery.accepted.insert(bob.clone(), w);
            let h = st.delivery.inbound.get_mut(&bob).expect("hold");
            h.raise(through);
            assert!(h.listing.is_none(), "the page is delivered");
            let behind = if force { vec![bob.clone()] } else { Vec::new() };
            assert_eq!(st.behind_peers(), behind, "more was promised: force={force}");
            assert_eq!(st.delivery.inbound[&bob].probe, force, "the next page is asked: force={force}");
        }
    }

    /// `behind` holds while a listed own seq is not here, whatever its age,
    /// and clears only when the window has it.
    #[test]
    fn behind_holds_until_the_listed_tail_is_accepted() {
        let mut h = hold(false);
        let mut w = molt_core::AcceptedWindow::default();
        assert!(w.accept(10));
        h.listing = Some(Listing { through: 12, own: [11, 12].into_iter().collect() });
        assert!(h.behind(&w, 0, true), "listed and not here");
        assert!(w.accept(11));
        assert!(h.behind(&w, 0, true));
        assert!(w.accept(12));
        assert!(!h.behind(&w, 0, true), "level");
        h.probe_more = true;
        assert!(h.behind(&w, 0, true), "a full page promised more");
        assert!(!h.behind(&w, 0, false), "with the probe off a listing shows nothing");
    }

    /// H1: a named ask never reaches past the cap, however far above it a
    /// missing seq sits (the prev of a far-ahead frame, a shed one), so no
    /// sender's read window can leave a low seq unread.
    #[test]
    fn a_named_ask_stays_inside_the_cap() {
        let mut h = hold(false);
        h.note_missing(11, 0);
        h.note_missing(10 + molt_core::ACCEPT_WINDOW_BITS + 500, 0);
        let ask: Vec<u64> = h.missing.iter().filter(|(s, g)| h.askable(**s, g, 100)).map(|(s, _)| *s).collect();
        assert_eq!(ask, vec![11]);
    }

    /// A gap shorter than the behind delay, or a declined (parked) seq, is
    /// not "behind": ordinary reordering does not flap the health.
    #[test]
    fn a_short_gap_or_a_parked_seq_is_not_behind() {
        let mut h = hold(false);
        let w = molt_core::AcceptedWindow::default();
        h.note_missing(11, 100);
        assert!(!h.behind(&w, 100 + BEHIND_AFTER_SECS - 1, true));
        assert!(h.behind(&w, 100 + BEHIND_AFTER_SECS, true));
        h.refused.insert(11);
        assert!(!h.behind(&w, 1_000, true), "parked, not owed");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::net::test_support::{T, id, presence_fixture};

    #[test]
    fn meet_a_refused_reset_holds_only_its_own_workspace() {
        let mut st = presence_fixture();
        st.forget_incarnation("a", molt_core::RestoreProof::Merge);
        assert!(st.delivery.accepted_dirty && !st.ratchet_may_persist());
        st.reset_workspace_state();
        assert!(!st.delivery.accepted_dirty && st.ratchet_may_persist());
    }

    /// A stream standing at the top position is beaten, warned about and
    /// shown without overflow.
    #[test]
    fn a_frontier_at_the_top_position_does_not_overflow() {
        let mut st = presence_fixture();
        let env = EventEnvelope {
            seq: 5,
            ts: T,
            by: "bob".to_string(),
            body: WorkspaceEvent::Chat(molt_core::ChatMessage::text(id(5), "bob", "held", T)),
            prev_seq: 4,
        };
        let mut h = SenderHold { frontier: u64::MAX, since: Some(T), owed_since: Some(T), ..SenderHold::default() };
        h.held.insert(5, HeldFrame { env, size: 1, arrived_at: T });
        st.delivery.inbound.insert("bob".to_string(), h);
        assert_eq!(st.inbound_held_view()[0].missing_seq, u64::MAX);
        st.inbound_gap_tick(T + HOLD_WARN_AFTER_SECS);
    }

    fn chat(seq: u64, prev: u64, body: &str) -> EventEnvelope {
        let n = usize::try_from(seq).expect("small");
        EventEnvelope {
            seq,
            ts: T,
            by: "bob".to_string(),
            body: WorkspaceEvent::Chat(molt_core::ChatMessage::text(id(n), "bob", body, T)),
            prev_seq: prev,
        }
    }

    fn land(st: &mut State, env: EventEnvelope) {
        st.cmd_net_delivered("bob".to_string(), env, None).expect("delivery");
    }

    /// The 2026-11-27 deadlock's second half: while a stored replay is
    /// still coming in, the LISTING ask (it re-publishes nothing) still
    /// goes, at most once per the ask interval; only the named asks stay
    /// paused - the replay fills those itself. After the listing's answer
    /// the frontier jumps.
    #[tokio::test]
    async fn a_listing_ask_also_runs_while_a_replay_is_coming_in() {
        let mut st = presence_fixture();
        land(&mut st, chat(1, 0, "base"));
        land(&mut st, chat(2, 1, "second"));
        land(&mut st, chat(5, 4, "hole")); // missing 4, held 5
        let far = 2 + molt_core::ACCEPT_WINDOW_BITS + 500;
        land(&mut st, chat(far, far - 1, "far")); // missing far-1, held far
        crate::net::delivery_tests::attach_dead_group(&mut st, true);
        at(&mut st, GAP_ASK_AFTER_SECS);
        st.cmd_net_delivery_tick().expect("tick");
        let hold = st.delivery.inbound.get("bob").expect("hold");
        assert_eq!(
            hold.listing_asked_at,
            Some(T + GAP_ASK_AFTER_SECS),
            "the listing ask went out despite the replay"
        );
        assert_eq!(
            hold.missing.get(&4).and_then(|g| g.asked_at),
            None,
            "no named ask while the replay runs"
        );
        // the listing's answer (a range cannot reach the held far one) lets
        // the frontier jump
        let top = 2 + molt_core::ACCEPT_WINDOW_BITS;
        st.cmd_net_gap_listed(&"bob".to_string(), &"ada".to_string(), 2, top, vec![top]);
        assert_eq!(
            st.delivery.accepted["bob"].frontier,
            top - 1,
            "the listing raised the frontier while the replay ran"
        );
    }

    fn at(st: &mut State, secs: u64) {
        st.presence.clock_override = Some(T + secs);
    }

    /// The seqs named in a want at `now`.
    fn named_at(st: &State, now: u64) -> Vec<u64> {
        let Some(h) = st.delivery.inbound.get("bob") else { return Vec::new() };
        let mut seqs: Vec<u64> =
            h.missing.iter().chain(h.released.iter()).filter(|(_, g)| g.asked_at == Some(now)).map(|(s, _)| *s).collect();
        seqs.sort_unstable();
        seqs
    }

    /// Field 2026-12-04: a reset window under a stored replay that never
    /// ends. The named asks wait for the replay only up to the order bound;
    /// after it the listed seqs are asked and the window walks to the
    /// sender's position.
    #[tokio::test]
    async fn a_resynced_window_walks_under_a_replay_that_never_ends() {
        let mut st = presence_fixture();
        land(&mut st, chat(1, 0, "base"));
        land(&mut st, chat(2, 1, "second"));
        st.cmd_resync_seat("bob".to_string(), false).expect("resync");
        crate::net::delivery_tests::attach_dead_group(&mut st, true);
        let (_replay, health) = tokio::sync::watch::channel(molt_net::group_runtime::GroupHealth {
            subscribed: true,
            replaying: true,
            ..molt_net::group_runtime::GroupHealth::default()
        });
        st.group_net.as_mut().expect("group").health = health;
        // more than one listing page
        let own: Vec<u64> = (3..=900).step_by(3).collect();
        let top = *own.last().expect("own");
        let prev_of = |s: u64| own.iter().copied().take_while(|o| *o < s).last().unwrap_or(0);
        at(&mut st, 0);
        land(&mut st, chat(top, prev_of(top), "fresh"));
        assert!(!st.delivery.accepted["bob"].is_accepted(top), "still owed");
        assert_eq!(st.chat.len(), 3);
        let mut first_named = None;
        let mut level_at = None;
        for t in 1..=600 {
            at(&mut st, t);
            st.cmd_net_delivery_tick().expect("tick");
            let asked = st.delivery.inbound.get("bob").filter(|h| h.listing_asked_at == Some(T + t) && h.listing.is_none());
            if let Some(after) = asked.map(|h| h.frontier) {
                let mut page: Vec<u64> = own.iter().copied().filter(|s| *s > after && *s <= after + molt_net::gap::GAP_RANGE_MAX).collect();
                let through = if page.len() > molt_net::gap::GAP_LIST_MAX {
                    page.truncate(molt_net::gap::GAP_LIST_MAX);
                    *page.last().expect("a full page")
                } else {
                    (after + molt_net::gap::GAP_RANGE_MAX).min(top)
                };
                st.cmd_net_gap_listed(&"bob".to_string(), &"ada".to_string(), after, through, page);
            }
            if level_at.is_none() && st.delivery.accepted["bob"].frontier == top {
                level_at = Some(t);
            }
            for s in named_at(&st, T + t) {
                first_named.get_or_insert(t);
                land(&mut st, chat(s, prev_of(s), "resent"));
            }
        }
        let first_named = first_named.expect("no seq was ever named under the replay");
        assert!(first_named >= GAP_FALLBACK_SECS, "named at {first_named} s, inside the replay's pause");
        assert_eq!(st.delivery.accepted["bob"].frontier, top, "the window did not walk");
        // two pages, each waiting out the bound once
        assert!(level_at.is_some_and(|t| t <= 4 * GAP_FALLBACK_SECS), "level at {level_at:?} s");
        assert!(st.chat.iter().any(|m| m.body == "fresh"), "the fresh frame was not applied");
    }

    /// Seq 3..=300 listed, then released by the order bound at 60 s.
    fn released_tail() -> State {
        let mut st = presence_fixture();
        land(&mut st, chat(1, 0, "base"));
        land(&mut st, chat(2, 1, "second"));
        crate::net::delivery_tests::attach_dead_group(&mut st, false);
        at(&mut st, 0);
        st.cmd_net_gap_listed(&"bob".to_string(), &"ada".to_string(), 2, 300, (3..=300).collect());
        at(&mut st, GAP_FALLBACK_SECS);
        st.cmd_net_delivery_tick().expect("tick");
        assert!(st.delivery.inbound.get("bob").is_some_and(|h| h.released.contains_key(&3)), "released");
        st
    }

    /// Ticks once a second through `(from, to]`; how often seq 3 was named.
    fn named_asks(st: &mut State, from: u64, to: u64, answer: bool) -> usize {
        let asked = |st: &State| st.delivery.inbound.get("bob").and_then(|h| h.released.get(&3)).and_then(|g| g.asked_at);
        let mut asks = 0;
        let mut last = asked(st);
        for t in from + 1..=to {
            at(st, t);
            st.cmd_net_delivery_tick().expect("tick");
            if asked(st) != last {
                asks += 1;
                last = asked(st);
                if answer {
                    st.cmd_net_gap_answered("bob".to_string(), "ada".to_string(), vec![3], Vec::new());
                }
            }
        }
        asks
    }

    /// Re-review 8: a released seq of a sender that answers nothing is
    /// asked on a growing interval, never given up, never passed.
    #[tokio::test]
    async fn a_released_seq_of_an_offline_sender_is_asked_less_often_and_kept() {
        let mut st = released_tail();
        // ten every-10-s asks fit before the dead test relay mutes the seat
        let asks = named_asks(&mut st, GAP_FALLBACK_SECS, GAP_FALLBACK_SECS + 105, false);
        assert!(asks <= 5, "backed off: {asks} asks");
        let hold = st.delivery.inbound.get("bob").expect("hold");
        assert!(hold.released.contains_key(&3), "still owed");
        assert!(st.delivery.accepted["bob"].frontier < 3, "never passed");
    }

    fn reopen_gaps(st: &mut State) {
        let saved = serde_json::to_vec(&st.storable_windows()).expect("windows");
        st.delivery = Default::default();
        st.resume_windows(serde_json::from_slice(&saved).expect("open"));
    }

    #[test]
    fn loss_restart_keeps_the_order_deadline_and_release() {
        let mut st = presence_fixture();
        at(&mut st, 0);
        land(&mut st, chat(1, 0, "base"));
        land(&mut st, chat(3, 2, "early"));
        at(&mut st, 55);
        reopen_gaps(&mut st);
        st.inbound_gap_tick(T + 59);
        assert!(st.delivery.inbound["bob"].blocks(4));
        st.inbound_gap_tick(T + 60);
        assert!(!st.delivery.inbound["bob"].blocks(4));
        reopen_gaps(&mut st);
        assert!(!st.delivery.inbound["bob"].blocks(4));
        assert!(!st.delivery.accepted["bob"].is_accepted(2));
    }

    #[test]
    fn loss_restart_does_not_invent_a_named_predecessor() {
        let mut st = presence_fixture();
        land(&mut st, chat(1, 0, "base"));
        land(&mut st, chat(4, 0, "no predecessor"));
        reopen_gaps(&mut st);
        assert!(!st.delivery.inbound["bob"].blocks(5));
        assert_eq!(st.delivery.inbound["bob"].frontier, 1);
    }

    #[tokio::test]
    async fn loss_restart_keeps_a_released_attempt_on_the_next_listing() {
        let mut st = released_tail();
        st.cmd_net_gap_answered("bob".into(), "ada".into(), vec![3], vec![]);
        st.inbound_gap_tick(T + GAP_FALLBACK_SECS + GAP_PASS_GRACE_SECS);
        reopen_gaps(&mut st);
        st.cmd_net_gap_listed(&"bob".into(), &"ada".into(), 2, 300, (3..=300).collect());
        let h = &st.delivery.inbound["bob"];
        assert_eq!(h.tries.get(&3), Some(&1));
        assert!(h.released.contains_key(&3));
        assert!(!st.delivery.accepted["bob"].is_accepted(3));
    }

    #[tokio::test]
    async fn loss_released_resends_count_once_without_claiming_a_missing_frame() {
        let mut st = released_tail();
        let tries = |st: &State| st.delivery.inbound["bob"].tries.get(&3).copied().unwrap_or_default();
        for n in 1..=4 {
            let time = GAP_FALLBACK_SECS + 60 * n;
            at(&mut st, time);
            st.cmd_net_gap_answered("bob".into(), "ada".into(), vec![3], vec![]);
            st.inbound_gap_tick(T + time + GAP_PASS_GRACE_SECS - 1);
            assert_eq!(u64::from(tries(&st)), n - 1);
            st.inbound_gap_tick(T + time + GAP_PASS_GRACE_SECS);
            assert_eq!(u64::from(tries(&st)), n);
            assert!(!st.delivery.accepted["bob"].for_sheet().is_accepted(3));
        }
        land(&mut st, chat(3, 2, "late"));
        assert!(st.delivery.accepted["bob"].is_accepted(3));
    }

    /// Re-review 8: a slow relay - the sender re-publishes, the frame does
    /// not land within the grace - never gives a released seq up.
    #[tokio::test]
    async fn a_released_seq_resent_into_a_slow_relay_is_never_given_up() {
        let mut st = released_tail();
        let asks = named_asks(&mut st, GAP_FALLBACK_SECS, 1_800, true);
        assert!(asks >= 3, "asked and answered: {asks}");
        let hold = st.delivery.inbound.get("bob").expect("hold");
        assert!(hold.released.contains_key(&3), "still owed");
        assert_eq!(hold.lost, 0, "nothing given up");
        assert!(st.delivery.accepted["bob"].frontier < 3, "never passed");
    }

    /// A seq the order bound settled before any listing named it is still
    /// owed when a page lists it: asked by name, never left behind the
    /// listing (the frontier would wait on it for good).
    #[tokio::test]
    async fn a_seq_settled_before_its_page_is_asked_when_listed() {
        let mut st = presence_fixture();
        land(&mut st, chat(1, 0, "base"));
        land(&mut st, chat(2, 1, "second"));
        crate::net::delivery_tests::attach_dead_group(&mut st, false);
        at(&mut st, 0);
        land(&mut st, chat(4, 3, "four"));
        at(&mut st, GAP_FALLBACK_SECS);
        st.cmd_net_delivery_tick().expect("tick");
        assert!(st.delivery.inbound.get("bob").is_some_and(|h| h.settled.contains(&3)), "settled at the bound");
        st.cmd_net_gap_listed(&"bob".to_string(), &"ada".to_string(), 2, 10, vec![3, 4]);
        at(&mut st, GAP_FALLBACK_SECS + GAP_ASK_EVERY_SECS);
        st.cmd_net_delivery_tick().expect("tick");
        assert!(
            st.delivery.inbound.get("bob").is_some_and(|h| h.released.get(&3).is_some_and(|g| g.asked_at.is_some())),
            "listed, so owed and asked"
        );
        land(&mut st, chat(3, 2, "three"));
        st.cmd_net_delivery_tick().expect("tick");
        assert_eq!(st.delivery.accepted["bob"].frontier, 10, "the listing walks the frontier up");
    }

    /// Review F1: a listed seq the order bound releases is still owed and
    /// still asked by name; the frontier walks up once it lands.
    #[tokio::test]
    async fn a_listed_seq_released_by_the_order_bound_is_still_asked() {
        let mut st = presence_fixture();
        land(&mut st, chat(1, 0, "base"));
        land(&mut st, chat(2, 1, "second"));
        crate::net::delivery_tests::attach_dead_group(&mut st, false);
        at(&mut st, 0);
        st.cmd_net_gap_listed(&"bob".to_string(), &"ada".to_string(), 2, 300, (3..=300).collect());
        at(&mut st, GAP_FALLBACK_SECS);
        st.cmd_net_delivery_tick().expect("tick");
        at(&mut st, GAP_FALLBACK_SECS + GAP_ASK_EVERY_SECS);
        st.cmd_net_delivery_tick().expect("tick");
        let hold = st.delivery.inbound.get("bob").expect("hold");
        assert!(
            hold.released.get(&3).is_some_and(|g| g.asked_at == Some(T + GAP_FALLBACK_SECS + GAP_ASK_EVERY_SECS)),
            "released by the order bound, still asked"
        );
        assert!(st.status().behind.contains(&"bob".to_string()), "still owed");
        for s in 3..=300u64 {
            land(&mut st, chat(s, s - 1, "t"));
        }
        assert_eq!(st.delivery.accepted["bob"].frontier, 300);
        assert!(st.delivery.inbound.get("bob").is_some_and(|h| h.released.is_empty()));
    }

    /// A page lands and the top of the tail arrives by name, naming a fresh
    /// predecessor: the next page is not listed yet, so no known gap is
    /// old. Still owed: `behind` must not clear until the frontier is level.
    #[tokio::test]
    async fn behind_holds_between_pages_while_the_tail_is_owed() {
        let mut st = presence_fixture();
        land(&mut st, chat(1, 0, "base"));
        land(&mut st, chat(2, 1, "second"));
        crate::net::delivery_tests::attach_dead_group(&mut st, false);
        at(&mut st, 0);
        land(
            &mut st,
            EventEnvelope {
                seq: 10,
                ts: T,
                by: "bob".to_string(),
                body: WorkspaceEvent::chain_request(1, Vec::new()),
                prev_seq: 9,
            },
        );
        st.cmd_net_gap_listed(&"bob".to_string(), &"ada".to_string(), 2, 5, vec![3, 4, 5]);
        let bob = vec!["bob".to_string()];
        for t in 1..=20 {
            at(&mut st, t);
            st.cmd_net_delivery_tick().expect("tick");
        }
        assert_eq!(st.status().behind, bob, "the page is owed");
        for s in 3..=5u64 {
            land(&mut st, chat(s, s - 1, "t"));
        }
        land(&mut st, chat(9, 8, "top"));
        for t in 21..=40 {
            at(&mut st, t);
            st.cmd_net_delivery_tick().expect("tick");
            assert_eq!(st.status().behind, bob, "6..=9 still owed at {t}");
        }
        for s in 6..=8u64 {
            land(&mut st, chat(s, s - 1, "t"));
        }
        at(&mut st, 41);
        st.cmd_net_delivery_tick().expect("tick");
        assert_eq!(st.delivery.accepted["bob"].frontier, 10, "level");
        assert!(st.status().behind.is_empty(), "level, not behind");
    }

    /// A gap that stays owed warns at a bounded rate with where the frames
    /// the sender says it re-published went: one held behind a lower seq,
    /// two that never arrived.
    #[tokio::test]
    async fn a_stuck_gap_says_where_the_resent_frames_went() {
        let logs = crate::net::test_support::logged_during(|| {
            let mut st = presence_fixture();
            land(&mut st, chat(1, 0, "base"));
            land(&mut st, chat(2, 1, "second"));
            crate::net::delivery_tests::attach_dead_group(&mut st, false);
            at(&mut st, 0);
            land(&mut st, chat(6, 5, "six"));
            st.cmd_net_gap_listed(&"bob".to_string(), &"ada".to_string(), 2, 10, vec![3, 4, 5, 6]);
            st.cmd_net_delivery_tick().expect("tick");
            at(&mut st, GAP_ASK_AFTER_SECS);
            st.cmd_net_delivery_tick().expect("tick");
            assert_eq!(named_at(&st, T + GAP_ASK_AFTER_SECS), vec![3, 4, 5], "asked");
            st.cmd_net_gap_answered("bob".to_string(), "ada".to_string(), vec![3, 4, 5], Vec::new());
            let mut toggle = chat(4, 3, "four");
            toggle.body = WorkspaceEvent::ChatReacted {
                id: Some(id(1)), index: 0, by: "bob".into(), emoji: "👍".into(), op: None,
            };
            land(&mut st, toggle);
            for t in GAP_ASK_AFTER_SECS + 1..=HOLD_WARN_AFTER_SECS + HOLD_WARN_EVERY_SECS + 5 {
                at(&mut st, t);
                st.cmd_net_delivery_tick().expect("tick");
            }
        });
        let warns: Vec<&str> = logs.lines().filter(|l| l.contains("inbound_gap_stuck")).collect();
        assert_eq!(warns.len(), 2, "{logs}");
        let first = warns[0];
        for field in ["member=bob", "oldest=3", "owed=2", "resent=3", "held_order=1", "held_cap=0", "declined=0", "absent=2"] {
            assert!(first.contains(field), "{field} missing: {first}");
        }
    }
}

#[cfg(test)]
mod catch_up_status_tests {
    use super::*;
    use crate::net::test_support::{T, id, presence_fixture};

    fn chat(seq: u64, prev: u64) -> EventEnvelope {
        let n = usize::try_from(seq).expect("small");
        EventEnvelope {
            seq,
            ts: T,
            by: "bob".to_string(),
            body: WorkspaceEvent::Chat(molt_core::ChatMessage::text(id(n), "bob", format!("b{seq}"), T)),
            prev_seq: prev,
        }
    }

    fn land(st: &mut State, env: EventEnvelope) {
        st.cmd_net_delivered("bob".to_string(), env, None).expect("delivery");
    }

    fn tick_at(st: &mut State, secs: u64) {
        st.presence.clock_override = Some(T + secs);
        st.cmd_net_delivery_tick().expect("tick");
    }

    fn row(st: &State) -> Option<molt_core::InboundHeld> {
        st.status().inbound_held.into_iter().find(|r| r.member == "bob")
    }

    fn behind(st: &State) -> bool {
        matches!(&st.session.net_health, molt_core::NetHealth::Degraded { reason } if reason.contains("behind: bob"))
    }

    /// Issue 20: a seat this node is catching up on reads in status as
    /// numbers - frontier, the highest seq known, held, owed since - that
    /// move as resends land and clear when level; the health names it.
    #[tokio::test]
    async fn a_catch_up_reads_as_progress_in_status_and_clears_when_level() {
        let mut st = presence_fixture();
        land(&mut st, chat(1, 0));
        land(&mut st, chat(2, 1));
        crate::net::delivery_tests::attach_dead_group(&mut st, false);
        tick_at(&mut st, 0);
        land(&mut st, chat(6, 5));
        st.cmd_net_gap_listed(&"bob".to_string(), &"ada".to_string(), 2, 10, vec![3, 4, 5, 6, 8]);
        tick_at(&mut st, 0);
        tick_at(&mut st, BEHIND_AFTER_SECS);
        let r = row(&st).expect("a row");
        assert_eq!((r.frontier, r.known, r.held, r.owed_since), (2, 8, 0, T), "{r:?}");
        assert!(behind(&st), "{:?}", st.session.net_health);

        land(&mut st, chat(3, 2));
        let r = row(&st).expect("still catching up");
        assert_eq!((r.frontier, r.known, r.held, r.owed_since), (3, 8, 0, T), "{r:?}");

        land(&mut st, chat(4, 3));
        land(&mut st, chat(5, 4));
        land(&mut st, chat(8, 6));
        tick_at(&mut st, BEHIND_AFTER_SECS + 1);
        assert_eq!(row(&st), None, "level");
        assert!(!behind(&st), "{:?}", st.session.net_health);
    }

    /// A seat that names our own seqs is catching up on our stream: its
    /// status row says when it last asked and from which seq.
    #[tokio::test]
    async fn a_peer_catching_up_on_ours_reads_in_its_seat_row() {
        let mut st = presence_fixture();
        crate::net::delivery_tests::attach_dead_group(&mut st, false);
        let seat = |st: &State| st.status().seats.into_iter().find(|s| s.member == "bob").expect("bob's row");
        assert_eq!((seat(&st).gap_asked_at, seat(&st).gap_asked_seq), (None, None));
        st.presence.clock_override = Some(T + 5);
        st.cmd_net_gap_wanted(&"bob".to_string(), &"ada".to_string(), vec![9, 7], None);
        assert_eq!((seat(&st).gap_asked_at, seat(&st).gap_asked_seq), (Some(T + 5), Some(7)));
        st.presence.clock_override = Some(T + 20);
        st.cmd_net_gap_wanted(&"bob".to_string(), &"ada".to_string(), vec![23], None);
        assert_eq!((seat(&st).gap_asked_at, seat(&st).gap_asked_seq), (Some(T + 20), Some(23)), "it moves");
        // a listing probe re-publishes nothing: no catch-up on our frames
        st.cmd_net_gap_wanted(&"bob".to_string(), &"ada".to_string(), Vec::new(), Some((30, 40)));
        assert_eq!(seat(&st).gap_asked_seq, Some(23));
        // a want for someone else's stream is not ours
        st.cmd_net_gap_wanted(&"cid".to_string(), &"bob".to_string(), vec![1], None);
        let cid = st.status().seats.into_iter().find(|s| s.member == "cid");
        assert!(cid.map_or(true, |c| c.gap_asked_at.is_none()));
        // a same-named seat of the next workspace asked nothing yet
        st.reset_workspace_state();
        assert!(st.delivery.gap_asked.is_empty());
    }
}

#[cfg(test)]
#[path = "gap_sim_tests.rs"]
mod gap_sim_tests;
