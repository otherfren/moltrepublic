// SPDX-License-Identifier: GPL-3.0-or-later

//! Diplomacy's rules for the store (`docs_archive/diplomacy/diplomacy.md`): what may come in
//! and when it goes. Every seat judges each record itself, whoever brought it.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use molt_core::diplomacy::{connection, key_of, Contact, History, Said, Statement};
use molt_core::ext_store::{
    beside_root, content_digest, inbox_root, Arrival, Book, DipContent, DipMark, DipRecord, DipStatement, Inbound, Invite, PartnerAbilities, PartnerLogo, Receipt, Sent, Side,
};
use molt_net::ext_frames::Hash;
use molt_storage::{identity_sign, identity_verify};
use serde::{Deserialize, Serialize};

use super::contact::{self, INVITE_SECS};
use super::group::{Group, Party};
use super::inbox_key;
use super::index::{Index, Told};
use super::message::{signed_content, Votes};
use crate::ext_store::consulate::preview;
use crate::ext_store::files::{whole_bytes, Attached, Seed};
use crate::ext_store::shelf::{hash_of, json_len, len64, Room, RootEntry, RootLife, Slot, StoreRecord, Tomb, ENTRY_COST, MARK_COST, PARTNER, TEXTS};
use crate::ext_store::{ExtRuntime, Open, Rules, Verdict};
use crate::State;

/// Partners that may come by one link before the vote picks one.
const DRAFTS_PER_LINK: usize = 8;
/// Open links of one seat.
const LINKS_PER_SEAT: usize = 32;
/// What a newer statement replaced stays this long.
const REPLACED_SECS: u64 = 86_400;
/// The parts of a message nobody has put up, or whose vote failed.
const UNDECIDED_SECS: u64 = 86_400;
/// New messages of one partner in a day.
const DAY_MESSAGES: usize = 60;
/// A clock this much ahead is taken.
pub(super) const SKEW_SECS: u64 = 3_600;
/// The same for what a partner's builds can take: one that is far ahead would
/// hold off all it says later.
pub(super) const ABLE_AHEAD_SECS: u64 = 600;
/// How long a partner's other text under an id is held: until every seat had
/// the chance to see both.
const RIVAL_SECS: u64 = 3_600;

const CONTENT: Slot = Slot(0, String::new());
const INBOUND: Slot = Slot(2, String::new());
const ARRIVAL: u8 = 3;
const MARK: u8 = 7;
const INVITE: Slot = Slot(6, String::new());
const ABILITIES: Slot = Slot(8, String::new());
const LOGO: u8 = 9;

fn receipt_slot(side: Side) -> Slot {
    Slot(4, if side == Side::Ours { "ours" } else { "theirs" }.to_string())
}

/// Diplomacy's book.
pub(crate) struct Diplomacy;

pub(super) type Entry = RootEntry<DipRecord, Life>;

/// What this seat knows of a root beside its records.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Life {
    /// When it came, this seat's clock. What seats say of that is for the eye
    /// only: a false early time would delete it everywhere.
    pub(super) since: u64,
    /// The digest of the parts of our message.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) cd: Option<String>,
    /// When this seat first saw a partner use our new key, or agree to our
    /// limit: what was before ends some time after that.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) taken: Option<u64>,
    /// A partner's message this seat has not read; one it caught up on is
    /// none.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(super) unread: bool,
    /// This seat got it from the partner, not from another seat.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(super) direct: bool,
}

impl RootLife for Life {
    const LONGEST: u64 = 67;

    fn counts(&self) -> bool {
        false
    }

    fn since(&self) -> u64 {
        self.since
    }
}

/// Why a root is gone for good. Whatever else goes leaves no trace: what
/// refuses it here refuses it again.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum End {
    /// The link led to a contact.
    Used,
    /// Our message, over its time.
    Said,
    /// A partner's, over its time. It is still acknowledged: it was stored.
    Heard {
        /// The connection.
        peer: String,
        /// Our receipt.
        receipt: Option<String>,
    },
}

/// How a partner's statement comes in.
#[derive(Clone, Copy)]
struct Came {
    local: bool,
    /// Our DAO has signed for it.
    receipted: bool,
}

enum Fate {
    Stays,
    Goes,
    /// The tombstone's kind, and what a late repeat is found by.
    Ends(End, String),
}

fn goes(yes: bool) -> Fate {
    if yes { Fate::Goes } else { Fate::Stays }
}

impl StoreRecord for DipRecord {
    type Index = Index;

    fn index(index: &mut Index, id: &Hash, records: &mut dyn Iterator<Item = &Self>) {
        index.set(id, records);
    }

    fn read(bytes: &[u8]) -> Result<Self, String> {
        Self::from_bytes(bytes)
    }

    fn write(&self) -> Vec<u8> {
        self.to_bytes()
    }

    fn root(&self) -> Hash {
        // one without a root fails its check
        DipRecord::root(self).map(|r| hash_of(&r)).unwrap_or_default()
    }

    fn slot(&self) -> Slot {
        match self {
            Self::Content(_) => CONTENT,
            Self::Statement(s) => Slot(1, s.key.clone()),
            Self::Inbound(_) => INBOUND,
            // one per seat, as many as there are [`places`]
            Self::Arrival(a) => Slot(ARRIVAL, a.via.clone()),
            Self::Receipt(r) => receipt_slot(r.side),
            // one per seat: a card may name any of them
            Self::InboxKey(k) => Slot(5, k.by.clone()),
            Self::Invite(_) => INVITE,
            Self::Mark(m) => Slot(MARK, m.by.clone()),
            Self::Abilities(_) => ABILITIES,
            // one per seat: none can take the place of another's word
            Self::Logo(l) => Slot(LOGO, l.via.clone()),
        }
    }

    fn beats(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Content(a), Self::Content(b)) => a.beats(b),
            (Self::Statement(a), Self::Statement(b)) => a.beats(b),
            (Self::Inbound(a), Self::Inbound(b)) => a.beats(b),
            (Self::Arrival(a), Self::Arrival(b)) => a.beats(b),
            (Self::Receipt(a), Self::Receipt(b)) => a.beats(b),
            (Self::InboxKey(a), Self::InboxKey(b)) => a.beats(b),
            (Self::Invite(a), Self::Invite(b)) => (a.at, &a.by, &a.sig) < (b.at, &b.by, &b.sig),
            (Self::Mark(a), Self::Mark(b)) => a.beats(b),
            (Self::Abilities(a), Self::Abilities(b)) => a.beats(b),
            (Self::Logo(a), Self::Logo(b)) => a.beats(b),
            _ => false,
        }
    }

    fn stub(&self) -> Option<Self> {
        let mut stub = self.clone();
        match &mut stub {
            Self::Content(c) => (c.text, c.json) = preview(c.text.take(), c.json.take()),
            Self::Inbound(i) if i.text.is_some() || i.json.is_some() => (i.text, i.json) = preview(i.text.take(), i.json.take()),
            _ => return None,
        }
        Some(stub)
    }

    fn payer(&self) -> Option<&str> {
        match self {
            Self::Statement(_) | Self::Inbound(_) | Self::Receipt(_) | Self::Abilities(_) | Self::Logo(_) => None,
            Self::Content(c) => Some(&c.by),
            Self::Arrival(a) => Some(&a.via),
            Self::InboxKey(k) => Some(&k.by),
            Self::Invite(i) => Some(&i.by),
            Self::Mark(m) => Some(&m.by),
        }
    }

    fn attached<'a>(&'a self, group: &'a str) -> Option<Attached<'a>> {
        let (group, ours, seed, files) = match self {
            Self::Content(c) => (c.peer.as_str(), true, Seed::Salt(&c.salt), c.files.as_slice()),
            Self::Inbound(i) => (group, false, Seed::Key(&i.key.as_ref()?.0), i.files.as_slice()),
            Self::Logo(l) => (l.peer.as_str(), false, Seed::Salt(&l.card), std::slice::from_ref(&l.file)),
            _ => return None,
        };
        (!files.is_empty()).then_some(Attached { group, ours, seed, files })
    }

    fn comes_ahead(&self) -> bool {
        matches!(self, Self::Inbound(_))
    }

    fn is_later(&self) -> bool {
        match self {
            // that build knows the field, and would sign it without the files' key
            Self::Content(c) => !c.files.is_empty(),
            _ => matches!(self, Self::Inbound(Inbound { key: Some(_), .. }) | Self::Abilities(_) | Self::Logo(_)),
        }
    }

    fn rests_on(index: &Index, root: &Hash) -> Option<Hash> {
        let acknowledged = || index.own(index.own_said(&hex::encode(root))?);
        if let Said::Message { id, .. } = index.own(root).or_else(acknowledged)?.said.said() { Some(hash_of(id)) } else { None }
    }

    fn made_at(&self) -> Option<u64> {
        if let Self::Content(c) = self { Some(c.at) } else { None }
    }

    fn account(&self, owner: &str) -> String {
        match self {
            Self::Content(c) => texts_of(&c.by),
            _ => self.payer().unwrap_or(owner).to_string(),
        }
    }

    fn prepaid(&self) -> u64 {
        match self {
            Self::Arrival(a) => small_cost(json_len(&a.via)),
            Self::InboxKey(k) => small_cost(json_len(&k.by)),
            Self::Mark(m) => small_cost(json_len(&m.by)),
            Self::Receipt(_) | Self::Statement(_) => MARK_COST,
            _ => 0,
        }
    }

    fn beside(&self) -> u64 {
        // the digest of its parts
        if matches!(self, Self::Content(_)) { 72 } else { 0 }
    }

    fn room(&self, payer: &str) -> Room {
        match self {
            _ if payer.starts_with(PARTNER) => Room::Partner,
            Self::Content(_) => Room::Text,
            _ => Room::Vital,
        }
    }

    fn opener(&self) -> Option<&str> {
        None
    }
}

fn texts_of(seat: &str) -> String {
    format!("{TEXTS}{seat}")
}

/// The arrivals a root holds, and the marks. With m of them fewer than m hostile
/// seats push out no honest one; more than eight would make a root too dear.
fn places(m: usize) -> usize {
    m.clamp(3, 8)
}

/// An arrival, a mark or an inbox secret at its longest; `name`: its seat's, as
/// JSON.
fn small_cost(name: u64) -> u64 {
    351 + ENTRY_COST + name
}

/// What the small records may cost that a root opened by `rec` can come to
/// hold; `name`: the longest of a seat, as JSON.
pub(super) fn reserve(rec: &DipRecord, seats: usize, m: usize, name: u64) -> u64 {
    let small = |n: usize| small_cost(name) * len64(n);
    match rec {
        // its receipt as well
        DipRecord::Inbound(_) => small(2 * places(m)) + MARK_COST,
        // its signature and that of a second key
        DipRecord::Statement(_) => small(places(m)) + 2 * MARK_COST,
        // a secret and a mark of each seat
        DipRecord::InboxKey(_) => small(2 * seats),
        DipRecord::Receipt(_) => MARK_COST,
        _ => 0,
    }
}

/// Who pays for what this partner sends.
pub(super) fn partner(c: &Contact) -> String {
    format!("{PARTNER}{}", c.peer)
}

pub(super) fn invite(e: &Entry) -> Option<&Invite> {
    match &e.at(&INVITE)?.rec {
        DipRecord::Invite(i) => Some(i),
        _ => None,
    }
}

/// Our statement's record.
pub(super) fn own(e: &Entry) -> Option<&DipStatement> {
    e.records().find_map(|h| if let DipRecord::Statement(s) = &h.rec { Some(s) } else { None })
}

/// The one signed by this key: a new key is signed by two.
pub(super) fn own_by<'a>(e: &'a Entry, key: &str) -> Option<&'a DipStatement> {
    let all = e.records().filter_map(|h| if let DipRecord::Statement(s) = &h.rec { Some(s) } else { None });
    all.into_iter().find(|s| s.key == key)
}

/// The partner's record, its text cut.
pub(super) fn inbound(e: &Entry) -> Option<&Inbound> {
    match &e.at(&INBOUND)?.rec {
        DipRecord::Inbound(i) => Some(i),
        _ => None,
    }
}

/// The parts of one of our messages, cut.
pub(super) fn content(e: &Entry) -> Option<&DipContent> {
    match &e.at(&CONTENT)?.rec {
        DipRecord::Content(c) => Some(c),
        _ => None,
    }
}

/// Whether what a message says is here with all its files.
pub(super) fn is_held(o: &Open<Diplomacy>, e: &Entry) -> bool {
    e.records().all(|h| o.is_whole(e, &h.rec))
}

/// The record of those parts, to read them in full.
pub(super) fn content_hash(e: &Entry) -> Option<Hash> {
    e.at(&CONTENT).map(|h| h.hash)
}

pub(super) fn inbound_hash(e: &Entry) -> Option<Hash> {
    e.at(&INBOUND).map(|h| h.hash)
}

pub(super) fn receipt(e: &Entry, side: Side) -> Option<&Receipt> {
    match &e.at(&receipt_slot(side))?.rec {
        DipRecord::Receipt(r) => Some(r),
        _ => None,
    }
}

/// The partner a record beside its statements is about.
fn beside(rec: &DipRecord) -> Option<&str> {
    match rec {
        DipRecord::Abilities(a) => Some(&a.peer),
        DipRecord::Logo(l) => Some(&l.peer),
        _ => None,
    }
}

pub(super) fn abilities(e: &Entry) -> Option<&PartnerAbilities> {
    if let DipRecord::Abilities(a) = &e.at(&ABILITIES)?.rec { Some(a) } else { None }
}

/// What the seats say of the partner's image, each for itself.
pub(super) fn logos(e: &Entry) -> impl Iterator<Item = &PartnerLogo> {
    e.records().filter_map(|h| if let DipRecord::Logo(l) = &h.rec { Some(l) } else { None })
}

/// One of them whose image is whole here: its hash says that the size is right.
pub(super) fn logo<'a>(o: &Open<Diplomacy>, e: &'a Entry) -> Option<&'a PartnerLogo> {
    e.records().filter(|h| o.is_whole(e, &h.rec)).find_map(|h| if let DipRecord::Logo(l) = &h.rec { Some(l) } else { None })
}

pub(super) fn arrivals(e: &Entry) -> impl Iterator<Item = &Arrival> {
    e.records().filter_map(|h| if let DipRecord::Arrival(a) = &h.rec { Some(a) } else { None })
}

pub(super) fn marks(e: &Entry) -> impl Iterator<Item = &DipMark> {
    e.records().filter_map(|h| if let DipRecord::Mark(m) = &h.rec { Some(m) } else { None })
}

/// What each seat said last of the share it holds: beside the newest inbox
/// secret it has marked. An older one may still name a share it lost.
pub(super) fn held_last(o: &Open<Diplomacy>) -> BTreeMap<String, u32> {
    let mut out = BTreeMap::new();
    for k in super::inbox_key::held(o) {
        for m in o.shelf.root(&hash_of(&inbox_root(k.epoch))).into_iter().flat_map(marks) {
            out.entry(m.by.clone()).or_insert(m.held_gen);
        }
    }
    out
}

/// When it reached the DAO, as its seats say, for the eye alone: one of them
/// could say anything.
pub(super) fn arrived(e: &Entry) -> u64 {
    arrivals(e).map(|a| a.at).min().unwrap_or(e.life.since)
}

/// The last seat's word on that. No single one shortens it.
fn last_arrival(e: &Entry) -> u64 {
    arrivals(e).map(|a| a.at).max().unwrap_or(e.life.since)
}

/// The chain and the shelf as one sweep needs them.
pub(crate) struct Facts {
    now: u64,
    group: Arc<Group>,
    own_card: Option<(u32, String)>,
    /// Links that led to a contact.
    used: BTreeSet<String>,
    epoch: Option<u32>,
    retention: u64,
    /// Messages up for a vote.
    open: Votes,
}

impl Rules for Diplomacy {
    const BOOK: Book = Book::Diplomacy;
    const OPENS_OTHERS: bool = true;
    type Rec = DipRecord;
    type Life = Life;
    type End = End;
    type Facts = Facts;

    fn enabled(st: &State) -> bool {
        st.diplomacy_enabled()
    }

    /// Once caught up, one seat's claim of a longer chain counts for a while
    /// only.
    fn chain_waits(st: &State, o: &Open<Self>) -> bool {
        if o.shelf.meta.synced { st.chain_asking() || st.dao_behind() } else { st.chain_behind() }
    }

    fn runtime(st: &State) -> &ExtRuntime<Self> {
        &st.dip.ext
    }

    fn runtime_mut(st: &mut State) -> &mut ExtRuntime<Self> {
        &mut st.dip.ext
    }

    fn facts(st: &State, o: &mut Open<Self>, now: u64) -> Facts {
        st.dip_facts(o, now)
    }

    fn judge(st: &State, o: &mut Open<Self>, facts: &Facts, id: &Hash) {
        st.dip_judge(o, facts, id);
    }

    fn hands_on(st: &State, o: &Open<Self>, root: &Hash) -> Option<u64> {
        st.dip_hands_on(o, root)
    }

    fn dropped_without(st: &State, o: &Open<Self>, later: &BTreeSet<Hash>) -> Vec<Hash> {
        let (g, ix) = (st.dip_group(), o.shelf.index());
        let forgotten = later.iter().filter_map(|id| content(o.shelf.root(id)?)).filter(|c| g.message(&c.id).is_none());
        let said = forgotten.filter_map(|c| ix.own_message(&c.id));
        said.flat_map(|id| [Some(*id), ix.own(id).map(|t| hash_of(&t.digest))]).flatten().collect()
    }

    fn place(st: &State, o: &mut Open<Self>, rec: &DipRecord, now: u64, local: bool) -> Verdict {
        st.dip_place(o, rec, now, local).unwrap_or_else(|v| v)
    }

    /// What a partner said comes in with whichever record completes it. Another
    /// text under its id, or the next card, is no more than the first was.
    fn is_news(o: &Open<Self>, rec: &DipRecord) -> bool {
        let id = StoreRecord::root(rec);
        if o.shelf.root(&id).is_some() {
            return false;
        }
        let said = std::iter::once(rec).chain(o.waiting.of(&id)).find_map(|r| if let DipRecord::Inbound(i) = r { i.statement().ok() } else { None });
        said.is_some_and(|s| o.shelf.index().stands_for(&s).is_none())
    }
}

impl Diplomacy {
    fn is_message(rec: &DipRecord) -> bool {
        matches!(rec, DipRecord::Inbound(i) if i.text.is_some() || i.json.is_some() || !i.files.is_empty())
    }
}

impl State {
    pub(super) fn dip_facts(&self, o: &Open<Diplomacy>, now: u64) -> Facts {
        let group = self.dip_group();
        let ix = o.shelf.index();
        let mut used = BTreeSet::new();
        for (_, c) in group.contacts.iter().filter(|(id, _)| self.dao_settled(*id)) {
            let roots = ix.cards_of(&c.pk).filter_map(|id| o.shelf.root(&id));
            for link in roots.flat_map(arrivals).filter_map(|a| a.invite.clone()) {
                // the token stays the way there until the partner's nonce is known
                let taken = ix.taken.contains(&hash_of(&link));
                if !taken || self.dip_link(o, c).peer_nonce.is_some() {
                    used.insert(link);
                }
            }
        }
        Facts {
            now,
            group,
            own_card: self.dip_own_card(o, now).map(|c| (c.card.rev, c.digest)),
            used,
            epoch: self.dip_epoch(o, now),
            retention: self.dip_retention(),
            open: self.dip_open_votes(),
        }
    }

    fn dip_retention(&self) -> u64 {
        self.compaction_windows().0.saturating_mul(86_400)
    }

    fn dip_seat_signed(&self, seat: &str, bytes: &[u8], sig: &str) -> Result<(), Verdict> {
        let known = self.anchored_identity(seat).is_some_and(|pk| identity_verify(&pk, bytes, sig));
        known.then_some(()).ok_or(Verdict::No("seat signature"))
    }

    /// Judges one record and stores it if it may stay; `Err`: it does not.
    fn dip_place(&self, o: &mut Open<Diplomacy>, rec: &DipRecord, now: u64, local: bool) -> Result<Verdict, Verdict> {
        rec.check().map_err(|_| Verdict::No("shape"))?;
        let id = StoreRecord::root(rec);
        if o.shelf.tomb(&id).is_some() {
            return Err(Verdict::Never("deleted"));
        }
        let rid = self.republic_id();
        let ahead = |at: u64| at > now.saturating_add(SKEW_SECS);
        let found = |o: &Open<Diplomacy>| -> Vec<Arrival> {
            o.waiting.of(&id).filter_map(|w| if let DipRecord::Arrival(a) = w { Some(a.clone()) } else { None }).collect()
        };
        match rec {
            DipRecord::Statement(s) => self.dip_place_own(o, rec, s, now, local),
            DipRecord::Content(c) => {
                self.dip_seat_signed(&c.by, &c.signed_bytes(&rid), &c.sig)?;
                if ahead(c.at) {
                    return Err(Verdict::No("time"));
                }
                let cd = content_digest(c.text.as_ref(), c.json.as_ref(), &c.files);
                self.dip_content_stands(o, c, &cd, now)?;
                // the slot belongs to what was voted on, whoever came first
                let open = self.dip_open_votes();
                let fits = |c, cd: &str| self.dip_content_fits(o, &open, c, cd) == Some(true);
                let held = o.shelf.root(&id).and_then(|e| Some((content(e)?, e.life.cd.as_deref()?)));
                if held.is_some_and(|(h, old)| !fits(h, old)) && fits(c, &cd) {
                    o.shelf.discard(&id);
                    o.gone = true;
                } else if held.is_some_and(|(h, old)| h.derived_version_of(&rid, old) != c.derived_version_of(&rid, &cd)) {
                    return Ok(Verdict::Known);
                }
                self.dip_add(o, rec, &texts_of(&c.by), now, local)
            }
            DipRecord::Inbound(i) => {
                let st = i.statement().map_err(|_| Verdict::No("shape"))?;
                let both = match (st.said(), &i.new_sig) {
                    (Said::Rekey { key, .. }, Some(sig)) => identity_verify(key, &st.to_bytes(), sig),
                    _ => true,
                };
                if !both || !identity_verify(st.from(), &st.to_bytes(), &i.sig) {
                    return Err(Verdict::No("signature"));
                }
                let found = found(o);
                let receipted = self.dip_vouched(o, &id, &st);
                self.dip_admit(o, i, &st, &found, now, Came { local, receipted })
            }
            DipRecord::Arrival(a) => {
                self.dip_seat_signed(&a.via, &a.signed_bytes(&rid), &a.sig)?;
                if ahead(a.at) {
                    return Err(Verdict::No("time"));
                }
                if o.shelf.index().inbound(&id).is_some() {
                    return self.dip_add_few(o, rec, now, local);
                }
                let i = o.waiting.of(&id).find_map(|w| if let DipRecord::Inbound(i) = w { Some(i.clone()) } else { None });
                let i = i.ok_or(Verdict::Wait)?;
                let st = i.statement().map_err(|_| Verdict::No("shape"))?;
                let receipted = self.dip_vouched(o, &id, &st);
                self.dip_admit(o, &i, &st, std::slice::from_ref(a), now, Came { local, receipted })
            }
            DipRecord::Receipt(r) => {
                let ix = o.shelf.index();
                let waits = || o.waiting.of(&id).find_map(|w| if let DipRecord::Inbound(i) = w { Some(i.clone()) } else { None });
                // what alone would not come in any more: its receipt lets it in
                let late = if r.side == Side::Ours && ix.inbound(&id).is_none() { waits() } else { None };
                let said = match r.side {
                    Side::Ours => ix.inbound(&id).map(|t| t.said.clone()).or_else(|| late.as_ref()?.statement().ok()),
                    Side::Theirs => ix.own_said(&r.digest).and_then(|root| ix.own(root)).map(|t| t.said.clone()),
                };
                let st = said.ok_or(Verdict::Wait)?;
                let said = st.receipt().ok_or(Verdict::No("not to be acknowledged"))?;
                if r.side == Side::Ours && !self.dip_was_ours(o, said.from()) {
                    return Err(Verdict::Wait);
                }
                if !identity_verify(said.from(), &said.to_bytes(), &r.sig) {
                    return Err(Verdict::No("signature"));
                }
                if let Some(i) = late {
                    let found = found(o);
                    self.dip_admit(o, &i, &st, &found, now, Came { local, receipted: true })?;
                }
                self.dip_add(o, rec, "", now, local)
            }
            DipRecord::InboxKey(k) => {
                self.dip_seat_signed(&k.by, &k.signed_bytes(&rid), &k.sig)?;
                Self::dip_inbox_fits(o, k, now)?;
                self.dip_add(o, rec, &k.by, now, local)
            }
            DipRecord::Invite(i) => {
                self.dip_seat_signed(&i.by, &i.signed_bytes(&rid), &i.sig)?;
                if now >= i.at.saturating_add(INVITE_SECS) || ahead(i.at) {
                    return Err(Verdict::No("time"));
                }
                // the block with the key may come later
                if i.key.as_ref().is_some_and(|k| !self.dao_is_ours(k)) {
                    return Err(Verdict::Wait);
                }
                if self.dip_link_dead(o, i) {
                    return Err(Verdict::No("a link of an old key"));
                }
                let ix = o.shelf.index();
                let others = ix.links.iter().chain(&ix.taken).filter(|r| **r != id).filter_map(|r| o.shelf.root(r).and_then(invite));
                if others.filter(|x| x.by == i.by).count() >= LINKS_PER_SEAT {
                    return Err(Verdict::Full("links"));
                }
                self.dip_add(o, rec, &i.by, now, local)
            }
            DipRecord::Mark(m) => {
                self.dip_seat_signed(&m.by, &m.signed_bytes(&rid), &m.sig)?;
                if m.sent.is_some_and(|s| ahead(s.at)) {
                    return Err(Verdict::No("time"));
                }
                if o.shelf.root(&id).is_none() {
                    return Err(Verdict::Wait);
                }
                self.dip_add_few(o, rec, now, local)
            }
            DipRecord::Abilities(a) => {
                self.dip_seat_signed(&a.via, &a.signed_bytes(&rid), &a.sig)?;
                if u64::from(a.at) > now.saturating_add(ABLE_AHEAD_SECS) {
                    tracing::info!(peer = %a.peer, ahead = u64::from(a.at) - now, "diplomacy_abilities=refused");
                    return Err(Verdict::No("time"));
                }
                let (c, card) = self.dip_beside(o, &a.peer)?;
                // no seat makes a number up to stay ahead of the partner
                if a.card > card.card.rev {
                    return Err(Verdict::Wait);
                }
                self.dip_add(o, rec, &partner(&c), now, local)
            }
            DipRecord::Logo(l) => {
                self.dip_seat_signed(&l.via, &l.signed_bytes(&rid), &l.sig)?;
                let (c, card) = self.dip_beside(o, &l.peer)?;
                if card.digest != l.card || card.card.logo.as_deref() != Some(l.file.sha256.as_str()) {
                    return Err(Verdict::Wait);
                }
                // those of a card before go; our own keeps the image here until it is
                // made anew
                let me = self.member();
                let over = |x: &PartnerLogo, whole: bool| x.card != l.card && (x.via == l.via || x.via != me || !whole);
                self.dip_drop_logos(o, &id, over);
                self.dip_add(o, rec, &partner(&c), now, local)
            }
        }
    }

    /// Takes out what `goes` says of a partner's image; it also hears whether the
    /// image is whole here.
    fn dip_drop_logos(&self, o: &mut Open<Diplomacy>, id: &Hash, goes: impl Fn(&PartnerLogo, bool) -> bool) {
        let Some(e) = o.shelf.root(id) else { return };
        let whole = |l: &PartnerLogo| o.is_whole(e, &DipRecord::Logo(l.clone()));
        let over: Vec<Slot> = logos(e).filter(|l| goes(l, whole(l))).map(|l| Slot(LOGO, l.via.clone())).collect();
        over.iter().for_each(|slot| o.shelf.take_out(id, slot));
    }

    /// The live contact and its newest card: what is known beside its
    /// statements hangs on both.
    pub(super) fn dip_beside(&self, o: &Open<Diplomacy>, peer: &str) -> Result<(Contact, contact::Signed), Verdict> {
        let g = self.dip_group();
        let c = g.peer(peer).filter(|p| p.is_live()).ok_or(Verdict::Wait)?.contact().clone();
        let card = contact::card_of(o, &c.pk).ok_or(Verdict::Wait)?;
        Ok((c, card))
    }

    fn dip_place_own(&self, o: &mut Open<Diplomacy>, rec: &DipRecord, s: &DipStatement, now: u64, local: bool) -> Result<Verdict, Verdict> {
        let st = s.statement().map_err(|_| Verdict::No("shape"))?;
        let facts = self.dip_facts(o, now);
        // the block with the key may come later
        if !(self.dao_is_ours(&s.key) || self.dip_was_ours(o, &s.key) && self.dip_told(o, &st)) {
            return Err(Verdict::Wait);
        }
        if !identity_verify(&s.key, &st.to_bytes(), &s.sig) {
            return Err(Verdict::No("signature"));
        }
        let of_conn = |c: &Contact| self.dip_conn(o, c).as_deref() == st.conn();
        match st.said() {
            Said::Card(_) => {}
            // the vote may come later
            Said::Limit { rev, .. } => {
                let voted = |c: &Contact| facts.group.limit(&c.peer).is_some_and(|(_, l)| l.rev >= *rev);
                if !facts.group.contacts.iter().any(|(_, c)| of_conn(c) && voted(c)) {
                    return Err(Verdict::Wait);
                }
            }
            Said::Rekey { gen, key } => {
                let known = facts.group.keys.contains(&(*gen, key.clone())) || self.dip_was_ours(o, key);
                if !known || !facts.group.parties().any(|p| of_conn(p.contact())) {
                    return Err(Verdict::Wait);
                }
            }
            Said::Confirm { nonce, .. } if !facts.group.parties().any(|p| p.contact().nonce == *nonce) => return Err(Verdict::Wait),
            Said::Confirm { .. } => {}
            Said::Message { id, content, .. } => {
                let root = hash_of(id);
                if o.shelf.tomb(&root).is_some() {
                    return Err(Verdict::Never("deleted"));
                }
                let held = o.shelf.root(&root).and_then(|e| Some(signed_content(self::content(e)?, e.life.cd.as_deref()?)));
                if held.is_some_and(|cd| cd != *content) {
                    return Err(Verdict::No("another text"));
                }
                // so that its parts, which wait for it, come in after it
                let parts = o.waiting.of(&root).any(|w| matches!(w, DipRecord::Content(_)));
                if o.shelf.root(&root).is_none() && !parts && facts.group.message(id).is_none() {
                    return Err(Verdict::Wait);
                }
            }
            Said::Separate if !facts.group.ended.iter().any(|e| Some(e.contact.pk.as_str()) == st.to()) => return Err(Verdict::Wait),
            Said::Separate => {}
            Said::Receipt { .. } => return Err(Verdict::No("kind")),
        }
        if self.dip_own_over(o, &facts, &st, true) {
            return Err(Verdict::No("replaced"));
        }
        self.dip_add(o, rec, "", now, local)
    }

    /// Whether the parts of a message may stay: it was decided, is up for a
    /// vote, or its vote may still be on its way.
    fn dip_content_stands(&self, o: &Open<Diplomacy>, c: &DipContent, cd: &str, now: u64) -> Result<(), Verdict> {
        let f = self.dip_facts(o, now);
        let party = f.group.peer(&c.peer).ok_or(Verdict::Wait)?;
        if self.dip_erased(party) {
            return Err(Verdict::No("connection ended"));
        }
        if let Some(fits) = self.dip_content_fits(o, &f.open, c, cd) {
            return if fits { Ok(()) } else { Err(Verdict::No("another text")) };
        }
        let signed = |s: &Statement| matches!(s.said(), Said::Message { id, content, .. } if *id == c.id && *content == signed_content(c, cd));
        let waits = o.waiting.all().filter_map(|w| if let DipRecord::Statement(s) = w { s.statement().ok() } else { None });
        if now < c.at.saturating_add(UNDECIDED_SECS) || waits.into_iter().any(|s| signed(&s)) {
            return Ok(());
        }
        Err(Verdict::Wait)
    }

    /// The history with this partner is to be deleted, for good.
    fn dip_erased(&self, party: Party<'_>) -> bool {
        matches!(party, Party::Ended(e) if e.history == History::Delete && self.dao_settled(e.id))
    }

    /// What a key we had before may still bring into a store: its word of the
    /// next, and what the partner's receipt waits for.
    fn dip_told(&self, o: &Open<Diplomacy>, st: &Statement) -> bool {
        if matches!(st.said(), Said::Rekey { .. }) {
            return true;
        }
        let Some(said) = st.receipt().filter(|_| matches!(st.said(), Said::Message { .. } | Said::Limit { .. })) else { return false };
        let g = self.dip_group();
        let theirs = |c: &Contact| self.dip_says(o, c, said.from()) && self.dip_conn(o, c).as_deref() == st.conn();
        let signed = |w: &DipRecord| matches!(w, DipRecord::Receipt(r) if r.side == Side::Theirs && identity_verify(said.from(), &said.to_bytes(), &r.sig));
        g.parties().any(|p| theirs(p.contact())) && o.waiting.of(&hash_of(&st.digest())).any(signed)
    }

    /// Our receipt for this waits beside it: m of us have it, so whether it came
    /// in time is settled.
    fn dip_vouched(&self, o: &Open<Diplomacy>, id: &Hash, st: &Statement) -> bool {
        let Some(said) = st.receipt().filter(|s| self.dip_was_ours(o, s.from())) else { return false };
        let signed = |w: &DipRecord| matches!(w, DipRecord::Receipt(r) if r.side == Side::Ours && identity_verify(said.from(), &said.to_bytes(), &r.sig));
        o.waiting.of(id).any(signed)
    }

    /// Whether what this partner said counts: a key it had before is heard for
    /// a while, and then only for what we signed for in that time.
    fn dip_counts(&self, o: &Open<Diplomacy>, st: &Statement, receipted: bool, now: u64) -> bool {
        let g = self.dip_group();
        let mut of = g.parties().map(|p| p.contact()).filter(|c| self.dip_says(o, c, st.from())).peekable();
        receipted || of.peek().is_none() || of.any(|c| c.pk == st.from() || self.dip_prior_counts(o, c, st.from(), now))
    }

    /// Takes in what a partner said, if a seat vouches for having got it.
    fn dip_admit(
        &self,
        o: &mut Open<Diplomacy>,
        i: &Inbound,
        st: &Statement,
        found: &[Arrival],
        now: u64,
        Came { local, receipted }: Came,
    ) -> Result<Verdict, Verdict> {
        let rec = DipRecord::Inbound(i.clone());
        let id = StoreRecord::root(&rec);
        if o.shelf.root(&id).is_some() {
            return self.dip_add(o, &rec, "", now, local);
        }
        let g = self.dip_group();
        if self.dao_is_ours(st.from()) {
            return Err(Verdict::No("our own"));
        }
        if let Some(to) = st.to().filter(|to| !self.dao_is_ours(to)) {
            // a confirm to an old key says nothing any more
            if local || matches!(st.said(), Said::Confirm { .. }) {
                return Err(Verdict::No("not to us"));
            }
            if !receipted || !self.dip_was_ours(o, to) {
                return Err(Verdict::Wait);
            }
        }
        let card = matches!(st.said(), Said::Card(_));
        if !matches!(st.said(), Said::Card(_) | Said::Rekey { .. }) && !self.dip_counts(o, st, receipted, now) {
            return Err(Verdict::Wait);
        }
        // the time of the key before begins with our confirm to the next
        let unconfirmed = |c: &Contact| c.pk != st.from() && self.dip_says(o, c, st.from()) && contact::first_confirm(o, &c.nonce, Some(&c.pk)).is_none();
        let waits = matches!(st.said(), Said::Message { .. } | Said::Separate | Said::Limit { .. });
        if waits && !receipted && g.parties().any(|p| unconfirmed(p.contact())) {
            return Err(Verdict::Wait);
        }
        let is = |c: &Contact| self.dip_says(o, c, st.from()) || card && self.dip_cards(o, c, st.from());
        let contact = g.contacts.iter().map(|(_, c)| c).find(|c| is(c));
        let party = g.parties().find(|p| is(p.contact()) && (p.is_live() || self.dip_remembered(o, *p, now)));
        // what a partner can send without end is its own to pay for
        let mut payer = None;
        let by = match st.said() {
            Said::Card(c) => {
                let old = contact::card_of(o, st.from());
                match old {
                    Some(old) if c.rev < old.card.rev => return Err(Verdict::Never("an older card")),
                    Some(old) if c.rev == old.card.rev && hash_of(&old.digest) < id => {
                        return Err(Verdict::Never("another card of that number"));
                    }
                    Some(old) => drop(o.touched.insert(hash_of(&old.digest))),
                    None => {}
                }
                if c.inbox_not_after <= now {
                    return Err(Verdict::Never("card over"));
                }
                // it may name another logo
                o.touched.extend(contact.map(|c| hash_of(&beside_root(&c.peer))));
                let ix = o.shelf.index();
                let open_link = |a: &&Arrival| a.invite.as_ref().is_some_and(|r| {
                    let r = hash_of(r);
                    ix.links.contains(&r) || ix.taken.contains(&r)
                });
                let by = if party.is_some() { found.first() } else { found.iter().find(open_link) };
                let by = by.ok_or(Verdict::Wait)?;
                if let Some(link) = by.invite.as_ref().filter(|_| contact.is_none()) {
                    let others = ix.carded().filter(|pk| *pk != st.from() && contact::came_by(o, pk, link));
                    if others.count() >= DRAFTS_PER_LINK {
                        return Err(Verdict::Full("partners of one link"));
                    }
                }
                by
            }
            Said::Confirm { rev, nonce, peer_nonce, .. } => {
                match (contact, peer_nonce) {
                    (Some(c), named) => {
                        let pinned = self.dip_link(o, c).pinned;
                        if named.as_ref().is_some_and(|n| *n != c.nonce) || pinned.is_some_and(|n| n != *nonce) {
                            return Err(Verdict::No("another connection"));
                        }
                    }
                    // our own block may come later, the card as well
                    (None, Some(_)) => return Err(Verdict::Wait),
                    (None, None) if contact::card_of(o, st.from()).is_none() => return Err(Verdict::Wait),
                    (None, None) => {}
                }
                // the number says which is newer: a repeat arrives late
                let newest = o.shelf.index().confirms_of(st.from()).next_back().copied();
                let of = newest.and_then(|r| Some((contact::rev_of(&o.shelf.index().inbound(&r)?.said), r)));
                if of.is_some_and(|of| (*rev, id) < of) {
                    return Err(Verdict::Never("an older confirm"));
                }
                o.touched.extend(newest);
                found.first().ok_or(Verdict::Wait)?
            }
            Said::Message { id: m, .. } => {
                // the same key may have had a connection before
                let mut why = Verdict::Wait;
                let mut found_in = None;
                for p in g.parties().filter(|p| self.dip_says(o, p.contact(), st.from())) {
                    match self.dip_conn_fits(o, p.contact(), st) {
                        Ok(()) => found_in = Some(p),
                        Err(Verdict::Wait) => {}
                        Err(no) => why = no,
                    }
                }
                let party = found_in.ok_or(why)?;
                let c = party.contact();
                let over = !party.is_live() || self.dip_ended_by_partner(o, c);
                // what another seat took in before the end is kept history
                if over && (local || self.dip_erased(party)) {
                    return Err(Verdict::Never("connection ended"));
                }
                let gone = |t: &Tomb<End>| t.retry == *m && matches!(&t.kind, End::Heard { peer, .. } if *peer == c.peer);
                let conn = st.conn().unwrap_or_default();
                if o.shelf.tombs().any(gone) {
                    return Err(Verdict::Never("another text under this id"));
                }
                let ix = o.shelf.index();
                let rival = ix.message(conn, m).copied().filter(|r| ix.is_receipted(r) || *r < id);
                if !receipted && rival.is_some_and(|r| ix.is_receipted(&r)) {
                    return Err(if local { Verdict::No("another text under this id") } else { Verdict::Wait });
                }
                if rival.is_some() && local {
                    return Err(Verdict::No("another text under this id"));
                }
                // or seats would hand each other for good what each lets go
                let term = if rival.is_some() { RIVAL_SECS } else { self.dip_unheard_secs(st) };
                if !receipted && !found.iter().any(|a| now < a.at.saturating_add(term)) {
                    return Err(Verdict::Wait);
                }
                if local && whole_bytes(i.text.as_ref(), i.json.as_ref(), &i.files) > u64::from(self.dip_takes(o, c, now)) {
                    return Err(Verdict::Never("over the limit"));
                }
                if local && self.dip_day_full(o, conn, now) {
                    return Err(Verdict::Full("messages of a day"));
                }
                payer = Some(partner(c));
                found.first().ok_or(Verdict::Wait)?
            }
            Said::Separate => {
                // also one that crossed ours, which is over by now for all else
                let of = |p: &Party<'_>| self.dip_says(o, p.contact(), st.from()) && self.dip_conn_fits(o, p.contact(), st).is_ok();
                if !g.parties().any(|p| of(&p)) {
                    return Err(Verdict::Wait);
                }
                found.first().ok_or(Verdict::Wait)?
            }
            Said::Limit { rev, .. } => {
                self.dip_conn_fits(o, contact.ok_or(Verdict::Wait)?, st)?;
                let ix = o.shelf.index();
                let newest = ix.limit_of(st.conn().unwrap_or_default(), st.from()).copied();
                if newest.and_then(|r| Some((contact::rev_of(&ix.inbound(&r)?.said), r))).is_some_and(|of| (*rev, id) < of) {
                    return Err(Verdict::Never("an older limit"));
                }
                o.touched.extend(newest);
                found.first().ok_or(Verdict::Wait)?
            }
            Said::Rekey { key, .. } => {
                // a key it had before tells of none but those on the way to this one
                let leads = |c: &Contact| c.pk == *key || self.dip_priors(o, c).contains(key);
                let c = g.parties().map(|p| p.contact()).find(|c| c.pk == st.from() || leads(c)).ok_or(Verdict::Wait)?;
                self.dip_conn_fits(o, c, st)?;
                if g.own_keys.contains(key) || g.contacts.iter().any(|(_, x)| x.pk == *key && x.peer != c.peer) {
                    return Err(Verdict::No("a key somebody has"));
                }
                if !self.dip_keys(o, c, Some((id, st))).kept.contains(&id) {
                    // one on the way may only lack the next step
                    return Err(if c.pk == st.from() { Verdict::Never("enough new keys") } else { Verdict::Wait });
                }
                // it may take the place of another
                o.touched.extend(o.shelf.index().rekeys_of(st.conn().unwrap_or_default()));
                found.first().ok_or(Verdict::Wait)?
            }
            Said::Receipt { .. } => return Err(Verdict::No("kind")),
        };
        let verdict = self.dip_add(o, &rec, payer.as_deref().unwrap_or(&by.via), now, local)?;
        for a in found {
            if let Err(why) = self.dip_add_few(o, &DipRecord::Arrival(a.clone()), now, local) {
                tracing::debug!(?why, "diplomacy_arrival=refused");
            }
        }
        Ok(verdict)
    }

    pub(super) fn dip_conn_fits(&self, o: &Open<Diplomacy>, c: &Contact, st: &Statement) -> Result<(), Verdict> {
        let theirs = self.dip_link(o, c).peer_nonce.ok_or(Verdict::Wait)?;
        let fits = st.conn() == Some(connection(&c.nonce, &theirs).as_str());
        fits.then_some(()).ok_or(Verdict::No("another connection"))
    }

    /// How long a message waits for our receipt. One to a key we replaced may
    /// have had to wait for a block first.
    fn dip_unheard_secs(&self, s: &Statement) -> u64 {
        let newest = key_of(&self.chain.diplomacy.group).is_some_and(|k| s.to() == Some(k.key()));
        self.dip_retention().saturating_mul(if newest { 1 } else { 2 })
    }

    /// The partner has said its share for a day. Only the seat that gets the
    /// mail counts, or a seat that catches up would refuse the rest.
    fn dip_day_full(&self, o: &Open<Diplomacy>, conn: &str, now: u64) -> bool {
        let held = o.shelf.index().messages_of(conn).filter_map(|r| o.shelf.root(r)).filter(|e| e.life.direct);
        held.filter(|e| e.life.since > now.saturating_sub(86_400)).count() >= DAY_MESSAGES
    }

    /// Puts an arrival or a mark into its root. Those of the highest rank
    /// stay, whatever order they come in; the secrets' marks say who holds a
    /// share, one per seat.
    fn dip_add_few(&self, o: &mut Open<Diplomacy>, rec: &DipRecord, now: u64, local: bool) -> Result<Verdict, Verdict> {
        let (id, slot) = (StoreRecord::root(rec), rec.slot());
        let ix = o.shelf.index();
        if ix.told(&id).is_none() && !ix.inbox_keys.contains(&id) {
            return Err(Verdict::No("kind"));
        }
        let e = o.shelf.root(&id).filter(|e| !ix.inbox_keys.contains(&id) && e.at(&slot).is_none());
        let places = places(self.threshold());
        let least = |n: usize, least: Option<(Slot, bool)>| least.filter(|_| n >= places);
        let out = e.and_then(|e| match rec {
            DipRecord::Arrival(a) => {
                let last = arrivals(e).min_by(|x, y| x.rank().cmp(&y.rank()));
                least(arrivals(e).count(), last.map(|x| (Slot(ARRIVAL, x.via.clone()), a.rank() > x.rank())))
            }
            DipRecord::Mark(m) => {
                let last = marks(e).min_by(|x, y| x.rank().cmp(&y.rank()));
                least(marks(e).count(), last.map(|x| (Slot(MARK, x.by.clone()), m.rank() > x.rank())))
            }
            _ => None,
        });
        match out {
            Some((_, false)) => return Ok(Verdict::Known),
            Some((last, true)) => o.shelf.take_out(&id, &last),
            None => {}
        }
        self.dip_add(o, rec, "", now, local)
    }

    /// Opens its root for `owner`, or puts it into the one that is here.
    fn dip_add(&self, o: &mut Open<Diplomacy>, rec: &DipRecord, owner: &str, now: u64, local: bool) -> Result<Verdict, Verdict> {
        let id = StoreRecord::root(rec);
        if let Some(e) = o.shelf.root(&id) {
            let old = e.at(&rec.slot());
            if old.is_some_and(|h| h.hash == o.shelf.name(rec) || !rec.beats(&h.rec)) {
                return Ok(Verdict::Known);
            }
            o.shelf.put(rec.clone(), local).map_err(Verdict::Full)?;
        } else {
            let small = reserve(rec, self.roster().len(), self.threshold(), self.longest_name());
            // files count against the partner that sent them
            let group = match rec {
                DipRecord::Inbound(i) if i.key.is_some() => owner.strip_prefix(PARTNER).unwrap_or_default(),
                DipRecord::Abilities(a) => &a.peer,
                DipRecord::Logo(l) => &l.peer,
                _ => "",
            };
            o.shelf.open_paid(rec.clone(), owner, group, small, local).map_err(Verdict::Full)?;
            let cd = if let DipRecord::Content(c) = rec { Some(content_digest(c.text.as_ref(), c.json.as_ref(), &c.files)) } else { None };
            let unread = o.shelf.meta.synced && Diplomacy::is_message(rec);
            o.shelf.edit(&id, |l| *l = Life { since: now, cd, taken: None, unread, direct: local });
        }
        o.touched.insert(id);
        // the card it takes the place of goes next
        let before: Vec<Hash> = o.shelf.index().inbound(&id).filter(|t| matches!(t.said.said(), Said::Card(_))).map(|t| t.said.from().to_string()).map(|pk| o.shelf.index().cards_of(&pk).collect()).unwrap_or_default();
        o.touched.extend(before);
        Ok(Verdict::Took)
    }

    /// Nobody can meet us by this link of ours: its key is given up or gone, or
    /// it was made after the next key was in use.
    pub(super) fn dip_link_dead(&self, o: &Open<Diplomacy>, i: &Invite) -> bool {
        let Some(key) = &i.key else { return false };
        let g = self.dip_group();
        let newest = g.keys.last().filter(|(_, k)| k != key);
        let since = newest.and_then(|(_, k)| Self::dip_key_since(o, k));
        !self.dao_is_ours(key) || self.dao_given_up_for_good() || since.is_some_and(|at| i.at > at.saturating_add(SKEW_SECS))
    }

    /// Our own statement is no longer said. It follows from the statement
    /// and the chain, or seats would hand each other what one has dropped.
    /// `new`: it is not in the store.
    fn dip_own_over(&self, o: &Open<Diplomacy>, f: &Facts, s: &Statement, new: bool) -> bool {
        let ix = o.shelf.index();
        match s.said() {
            // the first of each key says since when that is in use
            Said::Card(c) if ix.own_cards_of(s.from()).next().and_then(|r| ix.own(r)).map_or(true, |t| c.rev <= contact::rev_of(&t.said)) => {
                !self.dao_is_ours(s.from())
            }
            Said::Card(c) => {
                let newer = f.own_card.as_ref().filter(|(rev, d)| *d != s.digest() && c.rev < *rev);
                let replaced = newer.is_some_and(|(rev, _)| f.now >= contact::card_time(*rev).saturating_add(REPLACED_SECS));
                f.now >= c.inbox_not_after || replaced
            }
            // the newest stays as long as its contact: the next one counts on.
            // The first to each key too: it says since when we know that
            Said::Confirm { rev, nonce, .. } => {
                let same = |t: &&Told| matches!(t.said.said(), Said::Confirm { nonce: n, .. } if n == nonce);
                let all = ix.own_confirms_of(s.from(), s.to().unwrap_or_default()).rev().filter_map(|r| ix.own(r));
                let last = all.into_iter().find(same);
                let older = last.is_some_and(|t| (contact::rev_of(&t.said), t.said.reference()) > (*rev, s.reference()));
                let first = contact::first_confirm(o, nonce, s.to()).map_or(true, |t| *rev <= contact::rev_of(t));
                older && !first || !f.group.parties().any(|p| p.contact().nonce == *nonce)
            }
            Said::Message { id, .. } => !new && f.group.message(id).is_none() && o.shelf.root(&hash_of(id)).is_none(),
            Said::Separate => !f.group.ended.iter().any(|e| Some(e.contact.pk.as_str()) == s.to()),
            Said::Limit { rev, .. } => {
                let voted = |c: &Contact| f.group.limit(&c.peer).is_some_and(|(_, l)| l.rev == *rev);
                !f.group.contacts.iter().any(|(_, c)| self.dip_conn(o, c).as_deref() == s.conn() && voted(c))
            }
            Said::Rekey { key, .. } => {
                // of an older one the partner may still vote on it, and it proves
                // the key before
                let named = f.group.keys.iter().any(|(_, k)| k == key) || self.dip_was_ours(o, key);
                !named || !f.group.parties().any(|p| self.dip_conn(o, p.contact()).as_deref() == s.conn())
            }
            Said::Receipt { .. } => true,
        }
    }

    fn dip_fate(&self, o: &Open<Diplomacy>, f: &Facts, id: &Hash, e: &Entry) -> Fate {
        let ix = o.shelf.index();
        if let Some(i) = invite(e) {
            let used = f.used.contains(&hex::encode(id));
            let over = f.now >= i.at.saturating_add(INVITE_SECS) || self.dip_link_dead(o, i);
            return if used { Fate::Ends(End::Used, String::new()) } else { goes(over) };
        }
        if let Some(peer) = e.records().find_map(|h| beside(&h.rec)) {
            return goes(!f.group.peer(peer).is_some_and(|p| p.is_live()));
        }
        if let Some(t) = ix.own(id) {
            return goes(self.dip_own_over(o, f, &t.said, false));
        }
        if let Some(c) = content(e) {
            return self.dip_content_fate(o, f, c, e);
        }
        if let Some(t) = ix.inbound(id) {
            return self.dip_inbound_fate(o, f, id, e, t);
        }
        if let Some(r) = receipt(e, Side::Theirs) {
            return goes(ix.own_said(&r.digest).is_none());
        }
        let epoch = e.records().find_map(|h| if let DipRecord::InboxKey(k) = &h.rec { Some(k.epoch) } else { None });
        goes(epoch.map_or(true, |e| f.now >= inbox_key::not_after(e)))
    }

    fn dip_content_fate(&self, o: &Open<Diplomacy>, f: &Facts, c: &DipContent, e: &Entry) -> Fate {
        let Some(party) = f.group.peer(&c.peer) else { return Fate::Goes };
        if self.dip_erased(party) {
            return Fate::Goes;
        }
        if e.life.cd.as_deref().is_some_and(|cd| self.dip_content_fits(o, &f.open, c, cd) == Some(false)) {
            return Fate::Goes;
        }
        let decided = f.group.message(&c.id);
        let signed = o.shelf.index().own_message(&c.id).is_some();
        if decided.is_none() && !signed {
            return goes(!f.open.contains_key(&c.id) && f.now >= c.at.saturating_add(UNDECIDED_SECS));
        }
        // one the partner has not got outlives the history
        let stands = decided.is_some_and(|d| !d.cancelled) && !self.dip_ended_by_partner(o, party.contact());
        let waits = stands && !contact::is_delivered(o, &c.id);
        if waits || f.now < e.life.since.saturating_add(f.retention) {
            return Fate::Stays;
        }
        Fate::Ends(End::Said, String::new())
    }

    fn dip_inbound_fate(&self, o: &Open<Diplomacy>, f: &Facts, id: &Hash, e: &Entry, t: &Told) -> Fate {
        let ix = o.shelf.index();
        let pk = t.said.from();
        let is = |c: &Contact| self.dip_says(o, c, pk);
        let live = f.group.contacts.iter().map(|(_, c)| c).find(|c| self.dip_cards(o, c, pk));
        // also of one we ended: a branch choice may take that back
        let of_conn = || f.group.parties().any(|p| self.dip_conn(o, p.contact()).as_deref() == t.said.conn());
        let lingers = || f.group.parties().any(|p| is(p.contact()) && self.dip_remembered(o, p, f.now));
        let receipted = receipt(e, Side::Ours).is_some();
        if matches!(t.said.said(), Said::Confirm { .. } | Said::Separate | Said::Limit { .. }) && !self.dip_counts(o, &t.said, receipted, f.now) {
            return Fate::Goes;
        }
        match t.said.said() {
            Said::Card(_) => {
                let link = |r: &String| ix.links.contains(&hash_of(r)) || ix.taken.contains(&hash_of(r));
                let linked = || arrivals(e).filter_map(|a| a.invite.as_ref()).any(link);
                goes(ix.cards_of(pk).next_back() != Some(*id) || live.is_none() && !linked() && !lingers())
            }
            Said::Confirm { nonce, peer_nonce, .. } => {
                let other = live.is_some_and(|c| {
                    let pinned = self.dip_link(o, c).pinned;
                    peer_nonce.as_ref().is_some_and(|n| *n != c.nonce) || pinned.is_some_and(|n| n != *nonce)
                });
                let unknown = live.is_none() && !lingers() && ix.cards_of(pk).next().is_none();
                goes(ix.confirms_of(pk).next_back() != Some(id) || other || unknown)
            }
            Said::Message { id: m, .. } => {
                let Some(party) = f.group.parties().find(|p| is(p.contact()) && self.dip_conn_fits(o, p.contact(), &t.said).is_ok()) else {
                    // without the partner's nonce nothing says whose it is
                    return goes(!f.group.parties().any(|p| is(p.contact())));
                };
                if self.dip_erased(party) {
                    return Fate::Goes;
                }
                let receipt = receipt(e, Side::Ours).map(|r| r.sig.clone());
                if receipt.is_none() {
                    // no trace: the partner may say it again
                    let first = ix.message(t.said.conn().unwrap_or_default(), m);
                    if first.is_some_and(|r| ix.is_receipted(r)) {
                        // decided: no arrival, true or false, keeps the other one
                        return Fate::Goes;
                    }
                    let counts = first == Some(id);
                    let to = t.said.to().unwrap_or_default();
                    if counts && !f.group.own_keys.contains(to) && self.dao_is_ours(to) {
                        // the key may come back, and with it the receipt
                        return Fate::Stays;
                    }
                    let term = if counts { self.dip_unheard_secs(&t.said) } else { RIVAL_SECS };
                    return goes(f.now >= last_arrival(e).saturating_add(term));
                }
                if f.now < e.life.since.saturating_add(f.retention) {
                    return Fate::Stays;
                }
                Fate::Ends(End::Heard { peer: party.contact().peer.clone(), receipt }, m.clone())
            }
            Said::Separate => goes(!f.group.parties().any(|p| is(p.contact()))),
            Said::Limit { .. } => goes(ix.limit_of(t.said.conn().unwrap_or_default(), pk) != Some(id) || !of_conn()),
            Said::Rekey { .. } => {
                let of = |c: &Contact| self.dip_conn(o, c).as_deref() == t.said.conn() && self.dip_keys(o, c, None).kept.contains(id);
                goes(!f.group.parties().any(|p| of(p.contact())))
            }
            Said::Receipt { .. } => Fate::Goes,
        }
    }

    fn dip_judge(&self, o: &mut Open<Diplomacy>, f: &Facts, id: &Hash) {
        let Some(e) = o.shelf.root(id) else { return };
        match self.dip_fate(o, f, id, e) {
            Fate::Stays if e.life.taken.is_none() && self.dip_taken(o, id) => o.shelf.edit(id, |l| l.taken = Some(f.now)),
            Fate::Stays => {}
            _ if !self.dip_may_go(o, id) => {
                o.touched.insert(*id);
                return;
            }
            Fate::Goes => {
                o.gone = true;
                return o.shelf.discard(id);
            }
            Fate::Ends(kind, retry) => {
                let (owner, now) = (e.owner.clone(), f.now);
                let tomb = Tomb { id: hex::encode(id), owner, retry, group: String::new(), kind, closed_at: now, deleted_at: now };
                o.gone = true;
                return o.shelf.bury(id, tomb);
            }
        }
        let peer = o.shelf.root(id).and_then(|e| logos(e).next()).map(|l| l.peer.clone());
        if let Some((_, card)) = peer.and_then(|p| self.dip_beside(o, &p).ok()) {
            self.dip_drop_logos(o, id, |l, _| card.card.logo.as_deref() != Some(l.file.sha256.as_str()));
        }
        // who holds a share is said beside the inbox secret in use
        if f.epoch.is_some_and(|epoch| hash_of(&inbox_root(epoch)) == *id) {
            self.dip_mark(o, id, None);
        }
    }

    /// Signs this seat's mark on a root when it says something new.
    pub(super) fn dip_mark(&self, o: &mut Open<Diplomacy>, id: &Hash, sent: Option<Sent>) {
        let (Some(e), Some(sk)) = (o.shelf.root(id), self.identity_sk.as_ref()) else { return };
        if !o.shelf.meta.synced {
            return;
        }
        let me = self.member();
        let old = marks(e).find(|m| m.by == me);
        let mut mark = DipMark {
            root: hex::encode(id),
            by: me.clone(),
            n: old.map_or(0, |m| m.n),
            stored: is_held(o, e),
            sent: sent.or(old.and_then(|m| m.sent)),
            released: false,
            held_gen: self.dao.held_gen(),
            sig: old.map(|m| m.sig.clone()).unwrap_or_default(),
        };
        if old == Some(&mark) {
            return;
        }
        // the others wait for it, but what this seat drew goes first
        let own = e.records().any(|h| matches!(&h.rec, DipRecord::InboxKey(k) if k.by == mark.by));
        let first = old.is_none() && !own;
        // also above one of ours that others had no more room for
        mark.n = mark.n.saturating_add(1).max(mark.sent.map_or(0, |s| s.at));
        mark.sig = identity_sign(sk, &mark.signed_bytes(&self.republic_id()));
        let rec = DipRecord::Mark(mark);
        let hash = o.shelf.name(&rec);
        match self.dip_add_few(o, &rec, self.presence_now(), false) {
            Ok(Verdict::Took) if first => o.broadcast_mark(hash),
            Ok(Verdict::Took) => o.broadcast(hash),
            why => tracing::debug!(?why, "diplomacy_mark=refused"),
        }
    }
}
