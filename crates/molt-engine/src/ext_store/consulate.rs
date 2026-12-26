// SPDX-License-Identifier: GPL-3.0-or-later

//! The Consulate's rules for the store: what may come in, when a request
//! closes and goes, and what this seat's own mark says.

use std::collections::{BTreeMap, BTreeSet};

use molt_core::consulate::{self, ConsulateOp, ConsulateRefusal, Effect, Mode, DECISIONS_KEPT, MESSAGES_KEPT};
use molt_core::ext_store::{
    key_cancel_bytes, key_confirm_bytes, key_request_bytes, Book, Closed, ClosedKind, Confirm, Content, ExtRecord, ExtText,
    Intake, Mark, Message, Request, Role, RELEASED_MAX,
};
use molt_core::{ChainChange, ProposalState, SupersededKind, Surface};
use molt_net::ext_frames::Hash;
use molt_storage::{identity_sign, identity_verify};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

use super::files::{Attached, Seed};
use super::shelf::{hash_of, json_len, len64, Held, RootEntry, RootLife, Shelf, Slot, StoreRecord, Tomb, ENTRY_COST};
use super::{ExtRuntime, Open, Rules, Store, Verdict};
use crate::chain::finality::AppliedAt;
use crate::consulate::release::TEXTLESS_SECS;
use crate::State;

/// Versions one seat may put to one request.
const CONTENTS_PER_SEAT: usize = 8;
/// Undecided messages one seat may have under one key; twice as many are
/// taken from a peer, whose decisions may not have come yet.
pub(super) const MESSAGES_PER_SEAT: usize = 8;
/// A request that arrives closed waits this long for the others' marks.
pub(super) const LATE_SECS: u64 = 60;
/// A message whose card never came is dropped after this.
pub(super) const CARDLESS_SECS: u64 = 86_400;
/// How much of a text stays in the index.
const PREVIEW_CHARS: usize = 120;

pub(super) const ABOUT_UNKNOWN: &str = "about: not found";
const VERSIONS: &str = "versions";
const UNDECIDED: &str = "undecided messages";
const CLOSED: &str = "closed";

/// What a member or a client is told of a record that may not stay.
pub(super) fn refusal(why: &str, full: bool) -> ConsulateRefusal {
    match why {
        ABOUT_UNKNOWN => ConsulateRefusal::AboutUnknown,
        VERSIONS | UNDECIDED => ConsulateRefusal::TooManyDrafts,
        CLOSED => ConsulateRefusal::RequestClosed,
        _ if full => ConsulateRefusal::StoreFull,
        _ => ConsulateRefusal::Malformed(why.to_string()),
    }
}

const REQUEST: Slot = Slot(0, String::new());
const CANCEL: Slot = Slot(2, String::new());
const INTAKE_KIND: u8 = 1;
const CONTENT_KIND: u8 = 3;
const MARK_KIND: u8 = 4;
const MESSAGE_KIND: u8 = 5;
const CONFIRM_KIND: u8 = 6;

impl StoreRecord for ExtRecord {
    type Index = ();

    fn read(bytes: &[u8]) -> Result<Self, String> {
        Self::from_bytes(bytes)
    }

    fn write(&self) -> Vec<u8> {
        self.to_bytes()
    }

    fn root(&self) -> Hash {
        hash_of(match self {
            Self::Request(r) => &r.id,
            Self::Intake(i) => &i.request,
            Self::Cancel(c) => &c.request,
            Self::Content(c) => &c.request,
            Self::Mark(m) => &m.request,
            Self::Message(m) => &m.id,
            Self::Confirm(c) => &c.target,
        })
    }

    fn slot(&self) -> Slot {
        match self {
            Self::Request(_) => REQUEST,
            // one per seat: were the earliest the only one, any seat could
            // take a request over with a false time and an old epoch
            Self::Intake(i) => Slot(INTAKE_KIND, i.via.clone()),
            Self::Cancel(_) => CANCEL,
            Self::Content(c) => Slot(CONTENT_KIND, format!("{} {}", c.version, c.by)),
            Self::Mark(m) => Slot(MARK_KIND, m.by.clone()),
            // one per seat, as with an intake: the id does not bind the epoch
            Self::Message(m) => Slot(MESSAGE_KIND, m.by.clone()),
            Self::Confirm(c) => Slot(CONFIRM_KIND, c.version.clone()),
        }
    }

    fn is_a_clients(&self) -> bool {
        matches!(self, Self::Request(_) | Self::Intake(_))
    }

    fn beats(&self, other: &Self) -> bool {
        match (self, other) {
            // the same request signed again after a renewal
            (Self::Request(a), Self::Request(b)) => (a.gen, &a.key_sig) < (b.gen, &b.key_sig),
            (Self::Intake(a), Self::Intake(b)) => a.beats(b),
            (Self::Cancel(a), Self::Cancel(b)) => a.beats(b),
            (Self::Content(a), Self::Content(b)) => (a.at, &a.sig) < (b.at, &b.sig),
            (Self::Mark(a), Self::Mark(b)) => a.beats(b),
            (Self::Message(a), Self::Message(b)) => a.beats(b),
            (Self::Confirm(a), Self::Confirm(b)) => a.beats(b),
            _ => false,
        }
    }

    fn stub(&self) -> Option<Self> {
        let mut stub = self.clone();
        match &mut stub {
            Self::Request(r) => (r.text, r.json) = preview(r.text.take(), r.json.take()),
            Self::Content(c) => (c.text, c.json) = (None, None),
            Self::Message(m) => (m.text, m.json) = preview(m.text.take(), m.json.take()),
            _ => return None,
        }
        Some(stub)
    }

    fn attached<'a>(&'a self, group: &'a str) -> Option<Attached<'a>> {
        // a client learns nothing from naming a file only members have
        let (group, ours, salt, files) = match self {
            Self::Request(r) => (r.key.as_str(), false, &r.salt, &r.files),
            Self::Message(m) => (m.key.as_str(), true, &m.salt, &m.files),
            Self::Content(c) => (group, true, &c.salt, &c.files),
            _ => return None,
        };
        (!files.is_empty()).then_some(Attached { group, ours, seed: Seed::Salt(salt), files })
    }

    fn made_at(&self) -> Option<u64> {
        match self {
            Self::Intake(i) => Some(i.at),
            Self::Content(c) => Some(c.at),
            Self::Message(m) => Some(m.at),
            _ => None,
        }
    }

    fn payer(&self) -> Option<&str> {
        match self {
            Self::Request(_) => None,
            Self::Intake(i) => Some(&i.via),
            Self::Cancel(c) => Some(&c.via),
            Self::Content(c) => Some(&c.by),
            Self::Mark(m) => Some(&m.by),
            Self::Message(m) => Some(&m.by),
            Self::Confirm(c) => Some(&c.via),
        }
    }

    fn prepaid(&self) -> u64 {
        match self {
            Self::Intake(i) => intake_cost(json_len(&i.via)),
            Self::Mark(m) => mark_cost(json_len(&m.by)),
            _ => 0,
        }
    }

    fn beside(&self) -> u64 {
        // its place among the released ones
        if matches!(self, Self::Content(_)) { 67 } else { 0 }
    }

    fn opener(&self) -> Option<&str> {
        match self {
            Self::Intake(i) => Some(&i.via),
            Self::Message(m) => Some(&m.by),
            _ => None,
        }
    }
}

/// A mark at its longest, closed and with one version released; `name`: its
/// seat's, as JSON. A version released after another is the seat's to pay for.
pub(super) fn mark_cost(name: u64) -> u64 {
    413 + ENTRY_COST + name
}

/// An intake at its longest, an inert one.
pub(super) fn intake_cost(name: u64) -> u64 {
    286 + ENTRY_COST + name
}

/// What a request or message pays for the small records of all seats.
pub(super) fn seats_cost(message: bool, seats: usize, name: u64) -> u64 {
    let intake = if message { 0 } else { intake_cost(name) };
    (mark_cost(name) + intake) * len64(seats)
}

/// The start of the text, else of the JSON, for the lists; `…` ends one that
/// was cut.
pub(crate) fn preview(text: Option<ExtText>, json: Option<ExtText>) -> (Option<ExtText>, Option<ExtText>) {
    let cut = |t: ExtText| match t.0.chars().nth(PREVIEW_CHARS) {
        Some(_) => ExtText(t.0.chars().take(PREVIEW_CHARS - 1).chain(['…']).collect()),
        None => t,
    };
    match text {
        Some(t) => (Some(cut(t)), None),
        None => (None, json.map(cut)),
    }
}

/// How long the decision in `block` has waited here to become final.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Waited {
    pub(crate) block: String,
    pub(crate) secs: u64,
}

/// What this seat knows of a request beside its records.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub(crate) struct Life {
    /// When it came, this seat's clock.
    pub(crate) since: u64,
    /// It came while the store was not caught up: this seat may have signed
    /// on it and forgotten.
    pub(crate) caught: bool,
    /// It was listed before it came, or came while catching up: this seat
    /// did not see which intake was first.
    pub(crate) missed: bool,
    /// Whether it was closed when it came; `None` = not judged yet.
    pub(crate) late: Option<bool>,
    /// Closed here.
    pub(crate) closed: Option<Closed>,
    /// The deciding proposal; `None` on a decision known by marks alone.
    pub(crate) decided: Option<u64>,
    /// The version it decided on.
    pub(crate) version: Option<String>,
    /// This seat agreed to the withdrawal; never taken back.
    acked: bool,
    /// The versions it released.
    pub(crate) released: Vec<String>,
    /// The decision left through the release gate.
    pub(crate) let_out: bool,
    /// One that had left was displaced.
    pub(crate) revised: bool,
    pub(crate) waited: Option<Waited>,
}

impl Life {
    #[cfg(test)]
    pub(super) fn longest(released: Vec<String>) -> Self {
        let id = "f".repeat(64);
        Self {
            since: 9_999_999_999, caught: false, missed: false, late: Some(false), closed: Some(Closed { kind: ClosedKind::Withdrawn, at: 9_999_999_999 }),
            decided: Some(u64::MAX), version: Some(id.clone()), acked: false, released, let_out: false, revised: false,
            waited: Some(Waited { block: id, secs: u64::MAX }),
        }
    }

    /// Decided and never let out here, and the group no longer names it.
    pub(crate) fn forgotten(&self) -> bool {
        self.closed.is_some_and(|c| is_decision(c.kind) || c.kind == ClosedKind::Sent) && self.decided.is_none() && !self.let_out
    }

    /// Open, and not waiting to be closed for having come so.
    pub(crate) fn is_open(&self, now: u64) -> bool {
        self.closed.is_none() && (self.late != Some(true) || now >= self.since.saturating_add(LATE_SECS))
    }
}

/// An open request as the wake sees it.
pub(crate) struct OpenRequest {
    pub(crate) id: String,
    pub(crate) since: u64,
    /// Its sender wants it withdrawn.
    pub(crate) cancel: bool,
}

impl RootLife for Life {
    const LONGEST: u64 = 457;

    /// Open and undecided. One that came closed only waits for the others'
    /// marks.
    fn counts(&self) -> bool {
        self.closed.is_none() && self.decided.is_none() && self.late != Some(true)
    }

    fn is_taken_back(&self) -> bool {
        self.closed.as_ref().is_some_and(|c| c.kind == ClosedKind::Withdrawn)
    }
}

pub(crate) type Entry = RootEntry<ExtRecord, Life>;

pub(crate) fn request_of(e: &Entry) -> Option<&Request> {
    match &e.at(&REQUEST)?.rec {
        ExtRecord::Request(r) => Some(r),
        _ => None,
    }
}

/// The records that count.
fn live(e: &Entry) -> impl Iterator<Item = &Held<ExtRecord>> {
    e.records().filter(|h| !h.inert)
}

pub(crate) fn intakes(e: &Entry) -> impl Iterator<Item = &Intake> {
    live(e).filter_map(|h| if let ExtRecord::Intake(i) = &h.rec { Some(i) } else { None })
}

/// The copies of a message, one per seat that signed one; none in a request.
pub(crate) fn messages(e: &Entry) -> impl Iterator<Item = &Message> {
    live(e).filter_map(|h| if let ExtRecord::Message(m) = &h.rec { Some(m) } else { None })
}

pub(crate) fn is_message(e: &Entry) -> bool {
    messages(e).next().is_some()
}

pub(crate) fn marks(e: &Entry) -> impl Iterator<Item = &Mark> {
    e.records().filter_map(|h| if let ExtRecord::Mark(m) = &h.rec { Some(m) } else { None })
}

/// The versions put up, without their text.
pub(crate) fn contents(e: &Entry) -> impl Iterator<Item = (&Hash, &Content)> {
    live(e).filter_map(|h| if let ExtRecord::Content(c) = &h.rec { Some((&h.hash, c)) } else { None })
}

pub(crate) fn has_cancel(e: &Entry) -> bool {
    e.at(&CANCEL).is_some()
}

/// The client has confirmed `version`; a message has the empty one.
pub(crate) fn confirmed<'a>(e: &'a Entry, version: &str) -> Option<&'a Confirm> {
    match &e.at(&Slot(CONFIRM_KIND, version.to_string()))?.rec {
        ExtRecord::Confirm(c) => Some(c),
        _ => None,
    }
}

/// Whether `version` can be put to the vote, or sent, as `role`.
pub(crate) fn holds_version(e: &Entry, role: Role, version: &str) -> bool {
    contents(e).any(|(_, c)| c.role == role && c.version == version)
}

/// Whether the request or message itself is here with all its files; a draft
/// counts only where it is voted on or leaves.
pub(crate) fn is_held(o: &Open, e: &Entry) -> bool {
    let main = |h: &&Held<ExtRecord>| matches!(h.rec, ExtRecord::Request(_) | ExtRecord::Message(_));
    live(e).filter(main).all(|h| o.is_whole(e, &h.rec))
}

/// Whether `version` is here with all its files.
pub(crate) fn has_version(o: &Open, e: &Entry, version: &str) -> bool {
    live(e).any(|h| matches!(&h.rec, ExtRecord::Content(c) if c.version == version) && o.is_whole(e, &h.rec))
}

/// Which end holds where several apply, whatever came first here: the
/// reasons are asked for in this order.
fn rank(kind: ClosedKind) -> u8 {
    match kind {
        ClosedKind::Answer | ClosedKind::Discard | ClosedKind::Sent => 4,
        ClosedKind::Withdrawn => 3,
        ClosedKind::Off => 2,
        ClosedKind::Revoked => 1,
        ClosedKind::Dropped => 0,
    }
}

pub(crate) fn is_decision(kind: ClosedKind) -> bool {
    matches!(kind, ClosedKind::Answer | ClosedKind::Discard)
}

fn epochs(e: &Entry) -> impl Iterator<Item = u32> + '_ {
    intakes(e).map(|i| i.epoch).chain(messages(e).map(|m| m.epoch))
}

/// Every seat that took the request in, or signed the message, did so
/// before the latest `off`.
fn all_before_off(mode: &Mode, e: &Entry) -> bool {
    epochs(e).max().is_some_and(|epoch| mode.closes(epoch))
}

/// The latest `off` closed it, as far as this seat can tell. One it missed
/// takes no decision from it once any seat had it before.
pub(crate) fn closed_by_off(mode: &Mode, e: &Entry) -> bool {
    all_before_off(mode, e) || (e.life.missed && epochs(e).any(|epoch| mode.closes(epoch)))
}

/// No honest seat takes a request in while the Consulate is off.
fn while_off(mode: &Mode, epoch: u32) -> bool {
    mode.off_rev > 0 && epoch == mode.off_rev
}

/// The Consulate's book.
pub(crate) struct Consulate;

impl Rules for Consulate {
    const BOOK: Book = Book::Consulate;
    const NOTES_MISSING: bool = true;
    type Rec = ExtRecord;
    type Life = Life;
    type End = ClosedKind;
    type Facts = Facts;

    fn enabled(st: &State) -> bool {
        st.consulate_enabled()
    }

    fn runtime(st: &State) -> &ExtRuntime {
        &st.ext
    }

    fn runtime_mut(st: &mut State) -> &mut ExtRuntime {
        &mut st.ext
    }

    fn takes_from(st: &State, group: &str) -> bool {
        st.consulate_accepts(group, molt_storage::now_secs()).is_some()
    }

    fn facts(st: &State, o: &mut Open, now: u64) -> Facts {
        st.ext_facts(o, now)
    }

    fn judge(st: &State, o: &mut Open, facts: &Facts, id: &Hash) {
        st.ext_judge(o, facts, id);
    }

    fn place(st: &State, o: &mut Open, rec: &ExtRecord, now: u64, local: bool) -> Verdict {
        st.ext_place(o, rec, now, local)
    }

    fn swept(st: &State, o: &mut Open, now: u64, _: bool) {
        st.ext_release(o, now);
    }

    fn is_news(o: &Open, rec: &ExtRecord) -> bool {
        let root = o.shelf.root(&rec.root());
        root.is_none() || (matches!(rec, ExtRecord::Cancel(_)) && !root.is_some_and(has_cancel))
    }
}

/// What the chain says of a decision noted here.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Decided {
    Stands,
    /// It was so, as far as this seat can still tell.
    Forgotten,
    No,
}

/// The chain and the roster as one sweep needs them.
pub(crate) struct Facts {
    now: u64,
    me: String,
    seats: BTreeSet<String>,
    m: usize,
    mode: Mode,
    decisions: BTreeMap<String, (u64, ClosedKind, Option<String>)>,
    messages: BTreeMap<String, u64>,
    /// Messages with a card here; true while one may still pass.
    cards: BTreeMap<String, bool>,
    revoked: BTreeSet<String>,
    /// Requests with an answer or discard this seat signed that can still
    /// seal.
    signed: BTreeSet<String>,
    /// Signatures from before the store was caught up are dead.
    settled: bool,
    retention: u64,
}

/// So many others include an honest one, or are all there are.
pub(crate) fn vouchers(m: usize, seats: usize) -> usize {
    m.min(seats.saturating_sub(1)).max(1)
}

impl Facts {
    /// Seats that settle a question no block settles.
    fn quorum(&self) -> usize {
        (self.seats.len() + 1).saturating_sub(self.m).max(1)
    }

    fn vouchers(&self) -> usize {
        vouchers(self.m, self.seats.len())
    }

    /// How the others say `e` ended.
    fn others<'a>(&'a self, e: &'a Entry) -> impl Iterator<Item = Closed> + 'a {
        marks(e).filter(|m| m.by != self.me && self.seats.contains(&m.by)).filter_map(|m| m.closed)
    }

    /// The latest `off` closed it: every intake says so, or one does and
    /// enough others.
    fn off(&self, e: &Entry) -> bool {
        all_before_off(&self.mode, e)
            || epochs(e).any(|epoch| self.mode.closes(epoch))
                && self.others(e).filter(|c| c.kind == ClosedKind::Off).count() >= self.vouchers()
    }
}

impl State {
    pub(super) fn ext_facts(&self, o: &mut Open, now: u64) -> Facts {
        let group = &self.chain.consulate.group;
        let text = |p: &Value, f: &str| p.get(f).and_then(Value::as_str).unwrap_or_default().to_string();
        let mut decisions = BTreeMap::new();
        let mut messages = BTreeMap::new();
        let mut revoked = BTreeSet::new();
        for (id, p) in group {
            match p.get("op").and_then(Value::as_str) {
                Some("answer") => {
                    drop(decisions.insert(text(p, "request"), (*id, ClosedKind::Answer, Some(text(p, "version")))));
                }
                Some("discard") => drop(decisions.insert(text(p, "request"), (*id, ClosedKind::Discard, None))),
                Some("message") => drop(messages.insert(text(p, "id"), *id)),
                Some("key_revoke") => drop(revoked.insert(text(p, "key"))),
                _ => {}
            }
        }
        let fire = self.fire_height();
        if o.shelf.meta.signed.values().any(|h| *h <= fire) {
            o.shelf.meta.signed.retain(|_, h| *h > fire);
            o.shelf.touch();
        }
        let settled = fire > o.shelf.meta.settle_above;
        let meta = &mut o.shelf.meta;
        if settled && meta.synced && (meta.given_up_more || !meta.given_up.is_empty() || !meta.unheard.is_empty()) {
            (meta.given_up_more, meta.given_up, meta.unheard) = (false, BTreeSet::new(), BTreeSet::new());
            o.shelf.touch();
        }
        Facts {
            now,
            me: self.member(),
            seats: self.roster().into_iter().collect(),
            m: self.threshold(),
            mode: self.consulate_mode(),
            decisions,
            messages,
            cards: self.message_cards(),
            revoked,
            signed: o.shelf.meta.signed.keys().cloned().collect(),
            settled,
            retention: self.consulate_retention(&mut o.shelf),
        }
    }

    fn message_cards(&self) -> BTreeMap<String, bool> {
        let mut out: BTreeMap<String, bool> = BTreeMap::new();
        for (id, p) in self.proposals.iter().filter(|(_, p)| p.surface == Surface::Consulate) {
            if p.payload.get("op").and_then(Value::as_str) != Some("message") {
                continue;
            }
            let open = match p.state {
                ProposalState::Proposed => self.consulate_moot(&p.payload).is_none(),
                ProposalState::Applied => !matches!(self.consulate_effect(*id), Some(Effect::Void(_))),
                // closed with its message: open again when that is displaced
                ProposalState::Rejected => {
                    p.superseded
                        && p.superseded_kind == Some(SupersededKind::Conflict)
                        && self.consulate_moot(&p.payload).is_none()
                }
            };
            if let Some(m) = p.payload.get("id").and_then(Value::as_str) {
                *out.entry(m.to_string()).or_default() |= open;
            }
        }
        out
    }

    /// A shorter retention holds once its block is final.
    pub(super) fn consulate_retention<R: StoreRecord, X: RootLife, K>(&self, shelf: &mut Shelf<R, X, K>) -> u64
    where
        K: Clone + Serialize + serde::de::DeserializeOwned,
    {
        let group = &self.chain.consulate.group;
        let new = consulate::settings_of(group).retention_secs;
        let id = group.iter().rev().find(|(_, p)| p.get("op").and_then(Value::as_str) == Some("settings")).map(|(id, _)| *id);
        let is_final = id.map_or(true, |id| match self.applied_at(id) {
            AppliedAt::Held(h) => self.is_final(h),
            AppliedAt::BelowAnchor => true,
            AppliedAt::Absent => false,
        });
        let last = shelf.meta.retention;
        if is_final && last != Some(new) {
            shelf.meta.retention = Some(new);
            shelf.touch();
        }
        u64::from(if is_final { new } else { last.unwrap_or(new).max(new) })
    }

    fn seat_signed(&self, seat: &str, bytes: &[u8], sig: &str) -> bool {
        self.anchored_identity(seat).is_some_and(|pk| identity_verify(&pk, bytes, sig))
    }

    /// The public key that signed under generation `gen`.
    fn key_at(&self, key: &str, gen: u32) -> Result<String, Verdict> {
        let group = &self.chain.consulate.group;
        if consulate::is_revoked(group, key) {
            return Err(Verdict::Never("key revoked"));
        }
        let Some(k) = consulate::key_of(group, key) else { return Err(Verdict::Wait) };
        let Some(back) = k.gen.checked_sub(gen) else { return Err(Verdict::Wait) };
        let at = usize::try_from(back).unwrap_or(usize::MAX);
        std::iter::once(k.pk).chain(k.past).nth(at).ok_or(Verdict::No("key too old"))
    }

    /// Shape, ids and signatures, in the order of design 3.3.
    fn ext_verify(&self, rec: &ExtRecord, rid: &str) -> Result<(), Verdict> {
        rec.check(rid).map_err(|_| Verdict::No("shape"))?;
        let seat = |who: &str, bytes: Vec<u8>, sig: &str| {
            if self.seat_signed(who, &bytes, sig) { Ok(()) } else { Err(Verdict::No("seat signature")) }
        };
        let client = |key: &str, gen: u32, bytes: Vec<u8>, sig: &str| {
            let pk = self.key_at(key, gen)?;
            if identity_verify(&pk, &bytes, sig) { Ok(()) } else { Err(Verdict::No("key signature")) }
        };
        // only an id proves its key: a cancel or confirm naming another must
        // not get the root refused
        let foreign = |v| if let Verdict::Never(why) = v { Verdict::No(why) } else { v };
        match rec {
            ExtRecord::Request(r) => client(&r.key, r.gen, key_request_bytes(rid, &r.key, &r.id), &r.key_sig),
            ExtRecord::Intake(i) => seat(&i.via, i.signed_bytes(rid), &i.sig),
            ExtRecord::Cancel(c) => {
                seat(&c.via, c.signed_bytes(rid), &c.sig)?;
                client(&c.key, c.gen, key_cancel_bytes(rid, &c.key, &c.request), &c.key_sig).map_err(foreign)
            }
            ExtRecord::Content(c) => seat(&c.by, c.signed_bytes(rid), &c.sig),
            ExtRecord::Mark(m) => seat(&m.by, m.signed_bytes(rid), &m.sig),
            ExtRecord::Message(m) => {
                seat(&m.by, m.signed_bytes(rid), &m.sig)?;
                let group = &self.chain.consulate.group;
                if consulate::is_revoked(group, &m.key) {
                    return Err(Verdict::Never("key revoked"));
                }
                consulate::key_of(group, &m.key).map(|_| ()).ok_or(Verdict::Wait)
            }
            ExtRecord::Confirm(c) => {
                seat(&c.via, c.signed_bytes(rid), &c.sig)?;
                client(&c.key, c.gen, key_confirm_bytes(rid, &c.key, &c.target, &c.version), &c.key_sig).map_err(foreign)
            }
        }
    }

    /// Judges one record and stores it if it may stay.
    pub(super) fn ext_place(&self, o: &mut Open, rec: &ExtRecord, now: u64, local: bool) -> Verdict {
        let id = rec.root();
        if o.shelf.tomb(&id).is_some() {
            return Verdict::Never("deleted");
        }
        if let Err(v) = self.ext_verify(rec, &self.republic_id()) {
            return v;
        }
        if o.shelf.root(&id).is_none() {
            if local && !about_found(&o.shelf, rec) {
                return Verdict::No(ABOUT_UNKNOWN);
            }
            return match rec {
                ExtRecord::Message(m) => self.ext_open_message(o, m, now, local),
                ExtRecord::Request(r) => {
                    let found = o.waiting.of(&id).filter_map(|w| if let ExtRecord::Intake(i) = w { Some(i.clone()) } else { None });
                    let found: Vec<Intake> = found.collect();
                    self.ext_open(o, r, found, now, local)
                }
                ExtRecord::Intake(i) => {
                    let found = o.waiting.of(&id).find_map(|w| if let ExtRecord::Request(r) = w { Some(r.clone()) } else { None });
                    let Some(r) = found else { return Verdict::Wait };
                    self.ext_open(o, &r, vec![i.clone()], now, local)
                }
                _ => Verdict::Wait,
            };
        }
        self.ext_add(o, rec, local)
    }

    /// The longest name of a seat, as JSON.
    pub(crate) fn longest_name(&self) -> u64 {
        self.roster().iter().map(json_len).max().unwrap_or_default()
    }

    /// Opens a request a seat vouches for having received.
    fn ext_open(&self, o: &mut Open, r: &Request, mut found: Vec<Intake>, now: u64, local: bool) -> Verdict {
        let mode = self.consulate_mode();
        found.retain(|i| i.epoch <= mode.rev && !while_off(&mode, i.epoch));
        found.sort_by(|a, b| if a.beats(b) { std::cmp::Ordering::Less } else { std::cmp::Ordering::Greater });
        let group = &self.chain.consulate.group;
        let Some(key) = consulate::key_of(group, &r.key) else { return Verdict::Wait };
        let limit = usize::try_from(key.limits.over(&consulate::settings_of(group).limits).open).unwrap_or(usize::MAX);
        let small = seats_cost(false, self.roster().len(), self.longest_name());
        let mut verdict = Verdict::Wait;
        for i in &found {
            if o.shelf.open_of(&r.key, Slot(INTAKE_KIND, i.via.clone())) >= limit.saturating_mul(2) {
                verdict = Verdict::Full("open requests");
                continue;
            }
            match o.shelf.open_paid(ExtRecord::Request(r.clone()), &i.via, &r.key, small, local) {
                Err(why) => verdict = Verdict::Full(why),
                Ok(id) => {
                    let (caught, listed) = (forgotten(&o.shelf, &id), o.sync.lists(&id));
                    o.shelf.edit(&id, |life| (life.since, life.caught, life.missed) = (now, caught, caught || listed));
                    for i in &found {
                        if let Err(why) = o.shelf.put(ExtRecord::Intake(i.clone()), local) {
                            tracing::debug!(why, "ext_intake=refused");
                        }
                    }
                    // before the next one asks for a place
                    if o.shelf.root(&id).is_some_and(|e| all_before_off(&mode, e)) || decided_on(group, &r.id) {
                        o.shelf.edit(&id, |life| life.late = Some(true));
                    }
                    o.touched.insert(id);
                    return Verdict::Took;
                }
            }
        }
        verdict
    }

    /// Opens a message.
    fn ext_open_message(&self, o: &mut Open, m: &Message, now: u64, local: bool) -> Verdict {
        let mode = self.consulate_mode();
        if m.epoch > mode.rev {
            return Verdict::Wait;
        }
        if while_off(&mode, m.epoch) {
            return Verdict::No("switched off");
        }
        if undecided(&o.shelf, m) >= if local { MESSAGES_PER_SEAT } else { 2 * MESSAGES_PER_SEAT } {
            return Verdict::Full(UNDECIDED);
        }
        let rec = ExtRecord::Message(m.clone());
        let small = seats_cost(true, self.roster().len(), self.longest_name());
        match o.shelf.open_paid(rec, &m.by, &m.key, small, local) {
            Err(why) => Verdict::Full(why),
            Ok(id) => {
                let (caught, listed) = (forgotten(&o.shelf, &id), o.sync.lists(&id));
                o.shelf.edit(&id, |life| (life.since, life.caught, life.missed) = (now, caught, caught || listed));
                o.touched.insert(id);
                Verdict::Took
            }
        }
    }

    /// Adds a record to a request or message that is here.
    fn ext_add(&self, o: &mut Open, rec: &ExtRecord, local: bool) -> Verdict {
        let id = rec.root();
        let Some(e) = o.shelf.root(&id) else { return Verdict::Wait };
        let mode = self.consulate_mode();
        let decided = self.chain.consulate.group.iter().any(|(_, p)| match rec {
            ExtRecord::Content(c) => p.get("version").and_then(Value::as_str) == Some(c.version.as_str()),
            _ => false,
        });
        match rec {
            ExtRecord::Request(_) | ExtRecord::Intake(_) | ExtRecord::Cancel(_) | ExtRecord::Content(_) if is_message(e) => {
                return Verdict::No("a message");
            }
            ExtRecord::Message(_) if !is_message(e) => return Verdict::No("a request"),
            ExtRecord::Message(m) if m.epoch > mode.rev => return Verdict::Wait,
            ExtRecord::Message(m) if while_off(&mode, m.epoch) => return Verdict::No("switched off"),
            ExtRecord::Confirm(c) if e.group != c.key => return Verdict::No("key"),
            ExtRecord::Confirm(c) if !to_fetch(e, &c.version) => return Verdict::No("version"),
            ExtRecord::Cancel(c) if request_of(e).map_or(true, |r| r.key != c.key) => return Verdict::No("key"),
            ExtRecord::Intake(i) if i.epoch > mode.rev => return Verdict::Wait,
            ExtRecord::Intake(i) if while_off(&mode, i.epoch) => return Verdict::No("switched off"),
            ExtRecord::Mark(m) if m.by == self.member() && !local => {
                return self.ext_own_mark_back(o, m);
            }
            _ => {}
        }
        let old = e.at(&rec.slot());
        if old.is_some_and(|h| h.hash == o.shelf.name(rec) || !rec.beats(&h.rec)) {
            return Verdict::Known;
        }
        let ended = e.life.closed.is_some() || all_before_off(&mode, e);
        let new = old.is_none();
        // the others may have had it before the end: kept, and not counted
        let inert = new
            && match rec {
                // it would reopen what an off had closed
                ExtRecord::Intake(_) | ExtRecord::Message(_) => ended,
                ExtRecord::Content(_) => ended && !decided,
                _ => false,
            };
        if inert && local {
            return Verdict::No(CLOSED);
        }
        if new {
            match rec {
                ExtRecord::Message(m) if !inert && undecided(&o.shelf, m) >= 2 * MESSAGES_PER_SEAT => {
                    return Verdict::No("messages");
                }
                ExtRecord::Content(c) => {
                    let of_seat = e.records().filter(|h| matches!(&h.rec, ExtRecord::Content(x) if x.by == c.by)).count();
                    if of_seat >= CONTENTS_PER_SEAT && !decided {
                        return Verdict::No(VERSIONS);
                    }
                }
                _ => {}
            }
        }
        match o.shelf.put(rec.clone(), local) {
            Ok(()) => {
                if inert {
                    o.shelf.set_inert(&id, |r, was| was || r.slot() == rec.slot());
                }
                o.touched.insert(id);
                Verdict::Took
            }
            Err(why) => Verdict::Full(why),
        }
    }

    /// An own mark a peer still had: what it promised holds, and the next
    /// one counts on from it.
    fn ext_own_mark_back(&self, o: &mut Open, m: &Mark) -> Verdict {
        let id = hash_of(&m.request);
        let slot = Slot(MARK_KIND, m.by.clone());
        let Some(e) = o.shelf.root(&id) else { return Verdict::Wait };
        let old = e.at(&slot).map(|h| h.rec.clone());
        let rec = ExtRecord::Mark(m.clone());
        let newer = old.as_ref().map_or(true, |old| rec.beats(old));
        let says_more = m.ack && !e.life.acked || m.released.iter().any(|v| !e.life.released.contains(v));
        if !newer && !says_more {
            return Verdict::Known;
        }
        o.shelf.edit(&id, |life| {
            life.acked |= m.ack;
            for v in &m.released {
                if !life.released.contains(v) && life.released.len() < RELEASED_MAX {
                    life.released.push(v.clone());
                }
            }
        });
        if newer {
            if let Err(why) = o.shelf.put(rec, false) {
                tracing::warn!(why, "ext_own_mark=refused");
            }
        }
        o.touched.insert(id);
        Verdict::Took
    }

    /// Why the request is closed by what is known now.
    fn ext_reason(f: &Facts, e: &Entry, id: &str) -> Option<(ClosedKind, Option<u64>)> {
        if let Some((pid, kind, _)) = f.decisions.get(id) {
            return Some((*kind, Some(*pid)));
        }
        // the group may have dropped the decision: the others know
        let known: Vec<Closed> = f.others(e).filter(|c| is_decision(c.kind)).collect();
        if f.decisions.len() >= DECISIONS_KEPT && known.len() >= f.quorum().max(f.vouchers()) {
            return known.iter().max_by_key(|c| c.at).map(|c| (c.kind, None));
        }
        // a seat may take its agreement back: enough others saw it whole
        let acks = marks(e).filter(|m| f.seats.contains(&m.by) && m.ack).count();
        let seen = f.others(e).filter(|c| c.kind == ClosedKind::Withdrawn).count();
        if e.at(&CANCEL).is_some() && (acks >= f.quorum() || seen >= f.vouchers()) {
            return Some((ClosedKind::Withdrawn, None));
        }
        if f.off(e) {
            return Some((ClosedKind::Off, None));
        }
        f.revoked.contains(&e.group).then_some((ClosedKind::Revoked, None))
    }

    /// The same for a message; a decision alone closes none.
    fn ext_message_reason(f: &Facts, e: &Entry, name: &str, life: &Life) -> Option<(ClosedKind, Option<u64>)> {
        if life.let_out && life.decided.is_some() {
            return Some((ClosedKind::Sent, life.decided));
        }
        let sent = f.others(e).filter(|c| c.kind == ClosedKind::Sent).count();
        let forgotten = f.messages.len() >= MESSAGES_KEPT && life.decided.is_none();
        if forgotten && sent >= f.quorum().max(f.vouchers()) {
            return Some((ClosedKind::Sent, None));
        }
        if f.off(e) {
            return Some((ClosedKind::Off, None));
        }
        if f.revoked.contains(&e.group) {
            return Some((ClosedKind::Revoked, None));
        }
        let lost = match f.cards.get(name) {
            Some(open) => !open,
            None => f.now >= life.since.saturating_add(CARDLESS_SECS),
        };
        (life.decided.is_none() && lost).then_some((ClosedKind::Dropped, None))
    }

    /// Whether the chain decided `name` as noted here. The group names every
    /// decision until it is full; one it no longer names must have its block,
    /// or be below the anchor.
    fn ext_decided(&self, f: &Facts, e: &Entry, name: &str) -> Decided {
        let Some(pid) = e.life.decided else { return Decided::Forgotten };
        let message = is_message(e);
        let named = if message {
            f.messages.get(name).map(|id| *id == pid)
        } else {
            let life = &e.life;
            f.decisions.get(name).map(|(id, kind, version)| {
                *id == pid && life.closed.is_some_and(|c| c.kind == *kind) && life.version == *version
            })
        };
        let full = if message { f.messages.len() >= MESSAGES_KEPT } else { f.decisions.len() >= DECISIONS_KEPT };
        match named {
            Some(true) => Decided::Stands,
            None if full && self.ext_block_decides(e, name, pid) => Decided::Forgotten,
            _ => Decided::No,
        }
    }

    /// The held block of `pid` decides `name` as noted, or there is none any
    /// more.
    fn ext_block_decides(&self, e: &Entry, name: &str, pid: u64) -> bool {
        let AppliedAt::Held(h) = self.applied_at(pid) else { return self.applied_at(pid) == AppliedAt::BelowAnchor };
        let block = self.chain.blocks.iter().find(|b| b.height == h);
        let Some(ChainChange::Applied { surface: Surface::Consulate, payload, .. }) = block.map(|b| &b.change) else {
            return false;
        };
        match consulate::check(payload) {
            Ok(ConsulateOp::Answer(v)) => v.request == name && e.life.version.as_ref() == Some(&v.version),
            Ok(ConsulateOp::Discard(d)) => d.request == name && e.life.version.is_none(),
            Ok(ConsulateOp::Message(m)) => m.id == name,
            _ => false,
        }
    }

    /// Whether what closed the request still holds.
    fn ext_stands(&self, f: &Facts, e: &Entry, name: &str, c: Closed) -> bool {
        match c.kind {
            ClosedKind::Answer | ClosedKind::Discard | ClosedKind::Sent => {
                e.life.decided.is_none() || self.ext_decided(f, e, name) != Decided::No
            }
            ClosedKind::Off => f.off(e),
            ClosedKind::Revoked => f.revoked.contains(&e.group),
            ClosedKind::Withdrawn => true,
            ClosedKind::Dropped => !f.messages.contains_key(name) && f.cards.get(name) != Some(&true),
        }
    }

    /// Closes, reopens or deletes one request, then brings this seat's mark
    /// up to date.
    pub(super) fn ext_judge(&self, o: &mut Open, f: &Facts, id: &Hash) {
        let Some(e) = o.shelf.root(id) else { return };
        let name = hex::encode(id);
        let mut life = e.life.clone();
        let stands = life.closed.is_some_and(|c| self.ext_stands(f, e, &name, c));
        if life.closed.is_some() && !stands {
            life.revised |= life.let_out;
            (life.closed, life.decided, life.version, life.let_out) = (None, None, None, false);
        }
        if life.decided.is_some() && !life.let_out && self.ext_decided(f, e, &name) == Decided::Forgotten {
            life.decided = None;
            if is_message(e) {
                life.closed.get_or_insert(Closed { kind: ClosedKind::Sent, at: f.now });
            }
        }
        let reason = if is_message(e) {
            let held = life.decided.filter(|_| self.ext_decided(f, e, &name) != Decided::No);
            life.decided = f.messages.get(&name).copied().or(held);
            life.let_out &= life.decided.is_some();
            Self::ext_message_reason(f, e, &name, &life)
        } else {
            Self::ext_reason(f, e, &name)
        };
        let late = *life.late.get_or_insert(reason.is_some());
        if late && reason.is_none() && life.closed.is_none() {
            life.late = Some(false);
        }
        if let Some((kind, pid)) = reason {
            let over = life.closed.filter(|c| rank(kind) > rank(c.kind));
            let waits = late && f.now < life.since.saturating_add(LATE_SECS);
            if (life.closed.is_none() || over.is_some()) && !waits {
                let at = match over {
                    // what a decision leaves is kept from its release
                    Some(c) if rank(kind) < rank(ClosedKind::Sent) => c.at,
                    None if late => Self::ext_closed_at(f, e),
                    _ => f.now,
                };
                life.closed = Some(Closed { kind, at });
            }
            if life.closed.is_some_and(|c| c.kind == kind) && pid.is_some() {
                life.decided = pid;
                life.version = f.decisions.get(&name).and_then(|d| d.2.clone());
            }
        }
        let over = |c: &Closed| f.now >= c.at.saturating_add(f.retention);
        // it cannot leave here any more
        let textless = self.lacks_its_text(o, id, TEXTLESS_SECS);
        let gone = life.closed.filter(|c| {
            let held_back = !textless
                && is_decision(c.kind)
                && life.decided.is_some()
                && !life.let_out
                && f.mode.value != consulate::ModeValue::Off
                && !f.revoked.contains(&e.group);
            over(c) && !held_back
        });
        let may_go = || {
            let of = request_of(e).map(|r| crate::check::held::Owners::from([r.key.clone()]));
            of.map_or(true, |of| self.text_may_go(&(Book::Consulate, *id), &of) && self.files_may_go::<Consulate>(e, &of))
        };
        let gone = gone.filter(|_| {
            let goes = may_go();
            if !goes {
                o.touched.insert(*id);
            }
            goes
        });
        if let Some(c) = gone {
            let retry = request_of(e).map(|r| retry_hash(&r.key, &r.idem.0)).unwrap_or_default();
            // decided, but the off came before it left
            let kind = if is_decision(c.kind) && life.decided.is_some() && !life.let_out && !textless { ClosedKind::Off } else { c.kind };
            let tomb = Tomb {
                id: name,
                owner: e.owner.clone(),
                group: e.group.clone(),
                retry,
                kind,
                closed_at: c.at,
                deleted_at: f.now,
            };
            o.shelf.bury(id, tomb);
            o.changed = true;
            o.gone = true;
            return;
        }
        let reopened = e.life.closed.is_some() && life.closed.is_none();
        let version = life.version.clone().filter(|_| life.version != e.life.version);
        if e.at(&CANCEL).is_some() && o.shelf.meta.synced && life.closed.is_none() {
            let forgotten = life.caught && !f.settled;
            life.acked |= !forgotten && !f.signed.contains(&name);
        }
        if life != e.life {
            o.shelf.edit(id, |l| *l = life);
            o.changed = true;
        }
        if reopened || version.is_some() {
            let decided = |r: &ExtRecord| matches!(r, ExtRecord::Content(c) if Some(&c.version) == version.as_ref());
            o.shelf.set_inert(id, |r, was| was && !reopened && !decided(r));
        }
        self.ext_mark(o, f, id);
    }

    /// The latest the others name, so one false mark never hastens the
    /// deletion.
    fn ext_closed_at(f: &Facts, e: &Entry) -> u64 {
        let at: Vec<u64> = f.others(e).map(|c| c.at).collect();
        if at.len() < f.vouchers() {
            return f.now;
        }
        at.into_iter().max().unwrap_or(f.now).min(f.now)
    }

    /// Signs this seat's mark anew when it says something else than before.
    fn ext_mark(&self, o: &mut Open, f: &Facts, id: &Hash) {
        let (Some(e), Some(sk)) = (o.shelf.root(id), self.identity_sk.as_ref()) else { return };
        if !o.shelf.meta.synced {
            return;
        }
        let old = match e.at(&Slot(MARK_KIND, f.me.clone())).map(|h| &h.rec) {
            Some(ExtRecord::Mark(m)) => Some(m),
            _ => None,
        };
        let mut mark = Mark {
            request: hex::encode(id),
            by: f.me.clone(),
            n: old.map_or(0, |m| m.n),
            stored: is_held(o, e),
            ack: e.life.acked,
            closed: e.life.closed,
            released: e.life.released.clone(),
            sig: old.map(|m| m.sig.clone()).unwrap_or_default(),
        };
        if old == Some(&mark) {
            return;
        }
        let own = intakes(e).any(|i| i.via == f.me);
        let news = old.is_none() || mark.stored && old.is_some_and(|m| !m.stored);
        let first = news && !own && intakes(e).next().is_some();
        mark.n = mark.n.saturating_add(1);
        mark.sig = identity_sign(sk, &mark.signed_bytes(&self.republic_id()));
        let rec = ExtRecord::Mark(mark);
        let hash = o.shelf.name(&rec);
        match o.shelf.put(rec, false) {
            Ok(()) if first => o.broadcast_mark(hash),
            Ok(()) => o.broadcast(hash),
            Err(why) => tracing::debug!(why, "ext_mark=refused"),
        }
    }

    /// Notes that the decision on `id` left through the release gate, with
    /// the released version of an answer; for a message that is its id. What
    /// waited long is kept as long as what left at once.
    pub(crate) fn ext_note_released(o: &mut Open, id: Hash, version: Option<&str>, at: u64) {
        let Some(message) = o.shelf.root(&id).map(is_message) else { return };
        o.shelf.edit(&id, |life| {
            life.let_out = true;
            life.waited = None;
            if message {
                life.closed = Some(Closed { kind: ClosedKind::Sent, at });
            } else if let Some(c) = life.closed.as_mut() {
                c.at = c.at.max(at);
            }
            if let Some(v) = version.filter(|v| !life.released.iter().any(|r| r == v)) {
                if life.released.len() >= RELEASED_MAX {
                    life.released.remove(0);
                }
                life.released.push(v.to_string());
            }
        });
        o.touched.insert(id);
    }

    /// Notes durably, before it is given, this seat's signature on what ends
    /// a request: a vote taken back does not take it back. `false`: not
    /// noted, so it must not be given.
    pub(crate) fn ext_note_signed(&mut self, height: u64, change: &ChainChange) -> bool {
        let ChainChange::Applied { surface: Surface::Consulate, payload, .. } = change else { return true };
        let request = match consulate::check(payload) {
            Ok(ConsulateOp::Answer(v)) => v.request,
            Ok(ConsulateOp::Discard(d)) => d.request,
            _ => return true,
        };
        let now = self.presence_now();
        self.ext_open_store::<Consulate>();
        let noted = self.with_ext::<Consulate, _>(|st, o| {
            let old = o.shelf.meta.signed.get(&request).copied();
            if old.is_some_and(|h| h >= height) && o.shelf.is_durable(o.shelf.stamp()) {
                return true;
            }
            o.shelf.meta.signed.insert(request, old.map_or(height, |h| h.max(height)));
            o.shelf.touch();
            st.ext_write(o, now)
        });
        if noted != Some(true) {
            tracing::warn!(height, "consulate=not_signed reason=store");
        }
        noted == Some(true)
    }

    pub(crate) fn ext_caught_up(&self) -> Option<&Store> {
        self.ext.open.as_ref().map(|o| &o.shelf).filter(|s| s.meta.synced)
    }

    /// The requests held here and open; none until the store has caught up.
    pub(crate) fn ext_requests_open(&self) -> Vec<OpenRequest> {
        let Some(o) = self.ext.open.as_ref().filter(|o| o.shelf.meta.synced) else { return Vec::new() };
        let now = self.presence_now();
        let open = o.shelf.roots().filter(|(_, e)| request_of(e).is_some() && e.life.is_open(now));
        open.map(|(id, e)| OpenRequest { id: hex::encode(id), since: e.life.since, cancel: has_cancel(e) }).collect()
    }

    pub(crate) fn ext_request_open(&self, request: &str) -> bool {
        self.ext.open.as_ref().filter(|o| o.shelf.meta.synced).is_some_and(|o| {
            o.shelf.root(&hash_of(request)).is_some_and(|e| e.life.is_open(self.presence_now()))
        })
    }

    fn ext_message_blocker(&self, id: &str, key: &str) -> Option<ConsulateRefusal> {
        let Some(shelf) = self.ext_caught_up() else { return Some(ConsulateRefusal::StoreBehind) };
        let Some(e) = shelf.root(&hash_of(id)).filter(|e| is_message(e) && e.group == key) else {
            return Some(ConsulateRefusal::MessageUnknown);
        };
        if self.consulate_accepts(key, molt_storage::now_secs()).is_none() {
            return Some(ConsulateRefusal::KeyStopped);
        }
        (e.life.closed.is_some() || closed_by_off(&self.consulate_mode(), e)).then_some(ConsulateRefusal::MessageClosed)
    }

    /// Whether the client of `request` wants it withdrawn.
    fn ext_withdrawing(&self, request: &str) -> bool {
        let e = self.ext.open.as_ref().and_then(|o| o.shelf.root(&hash_of(request)));
        e.is_some_and(has_cancel)
    }

    /// Card `id` decides on a request being withdrawn: this seat's
    /// signature is not sent again.
    pub(crate) fn ext_card_withdrawing(&self, id: u64) -> bool {
        let card = self.proposals.get(&id).filter(|p| p.surface == Surface::Consulate);
        card.and_then(|p| p.payload.get("request")).and_then(Value::as_str).is_some_and(|r| self.ext_withdrawing(r))
    }

    /// Why request `request` of `key` takes no decision now.
    pub(crate) fn ext_request_blocker(&self, request: &str, key: &str) -> Option<ConsulateRefusal> {
        let Some(shelf) = self.ext_caught_up() else { return Some(ConsulateRefusal::StoreBehind) };
        let Some(e) = shelf.root(&hash_of(request)).filter(|e| !is_message(e) && e.group == key) else {
            return Some(ConsulateRefusal::RequestUnknown);
        };
        if has_cancel(e) {
            return Some(ConsulateRefusal::Withdrawing);
        }
        (e.life.closed.is_some() || closed_by_off(&self.consulate_mode(), e)).then_some(ConsulateRefusal::RequestClosed)
    }

    /// Why this seat signs no approach, answer, discard or message now,
    /// going by its store.
    pub(crate) fn ext_sign_blocker(&self, payload: &Value) -> Option<ConsulateRefusal> {
        let (request, key, version) = match consulate::check(payload) {
            Ok(ConsulateOp::Reply(r)) => return self.bots_reply_blocker(&r),
            Ok(ConsulateOp::Discard(d)) if !consulate::bots::bots_of_key(&self.chain.consulate.group, &d.key).is_empty() => {
                return self.bots_event_blocker(&d.request, &super::bots::On::Key(&d.key));
            }
            Ok(ConsulateOp::Approach(v)) => (v.request, v.key, Some((Role::Approach, v.version))),
            Ok(ConsulateOp::Answer(v)) => (v.request, v.key, Some((Role::Answer, v.version))),
            Ok(ConsulateOp::Discard(d)) => (d.request, d.key, None),
            Ok(ConsulateOp::Message(m)) => {
                let Some(why) = self.ext_message_blocker(&m.id, &m.key) else {
                    let o = self.ext.open.as_ref()?;
                    return (!is_held(o, o.shelf.root(&hash_of(&m.id))?)).then_some(ConsulateRefusal::FilesAwaited);
                };
                return Some(if self.ext_awaits(&m.id) { ConsulateRefusal::ContentAwaited } else { why });
            }
            _ if consulate::bots::is_bot_op(payload) => return self.bots_op_blocker(payload),
            _ => return None,
        };
        if let Some(why) = self.ext_request_blocker(&request, &key) {
            return Some(if self.ext_awaits(&request) { ConsulateRefusal::ContentAwaited } else { why });
        }
        let (role, version) = version?;
        let held = self.ext_caught_up()?.root(&hash_of(&request))?;
        if holds_version(held, role, &version) {
            let o = self.ext.open.as_ref()?;
            return (!is_held(o, held) || !has_version(o, held, &version)).then_some(ConsulateRefusal::FilesAwaited);
        }
        let otherwise = contents(held).any(|(_, c)| c.version == version);
        Some(if otherwise { ConsulateRefusal::VersionUnknown } else { ConsulateRefusal::ContentAwaited })
    }

    /// Whether nothing of `id` came here yet, though the store has caught up.
    fn ext_awaits(&self, id: &str) -> bool {
        self.ext_caught_up().is_some_and(|s| s.root(&hash_of(id)).is_none() && s.tomb(&hash_of(id)).is_none())
    }
}

/// Whether this seat may have signed on `id` and lost the note of it.
fn forgotten(shelf: &Store, id: &Hash) -> bool {
    let meta = &shelf.meta;
    !meta.synced || meta.given_up_more || meta.given_up.contains(&hex::encode(id))
}

/// Whether the chain answered or discarded `request`.
fn decided_on(group: &[(u64, Value)], request: &str) -> bool {
    let of = |p: &Value| p.get("request").and_then(Value::as_str) == Some(request);
    group.iter().any(|(_, p)| of(p) && matches!(p.get("op").and_then(Value::as_str), Some("answer" | "discard")))
}

/// Messages of this one's writer and key that have neither a decision nor
/// an end.
fn undecided(shelf: &Store, m: &Message) -> usize {
    shelf.open_of(&m.key, Slot(MESSAGE_KIND, m.by.clone()))
}

/// Whether what `rec` refers to is here, under the same key: a request
/// answers a message, a message follows up a request.
fn about_found(shelf: &Store, rec: &ExtRecord) -> bool {
    let (about, key, message) = match rec {
        ExtRecord::Request(r) => (&r.about, &r.key, true),
        ExtRecord::Message(m) => (&m.about, &m.key, false),
        _ => return true,
    };
    let Some(about) = about else { return true };
    shelf.root(&hash_of(about)).is_some_and(|e| e.group == *key && is_message(e) == message)
}

/// Whether the client could have fetched `version` here.
fn to_fetch(e: &Entry, version: &str) -> bool {
    if is_message(e) {
        return version.is_empty();
    }
    e.records().any(|h| matches!(&h.rec, ExtRecord::Content(c) if c.role == Role::Answer && c.version == version))
}

/// What a tombstone is found by when the client retries.
pub(crate) fn retry_hash(key: &str, idem: &str) -> String {
    let mut out = Vec::new();
    for part in [key, idem] {
        molt_core::put_bytes(&mut out, part.as_bytes());
    }
    hex::encode(Sha256::digest(&out))
}
