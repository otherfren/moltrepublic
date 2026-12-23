// SPDX-License-Identifier: GPL-3.0-or-later

//! Diplomacy's rules for the store (`docs/12_dao_chat.md`): what may come in
//! and when it goes. Every seat judges each record itself, whoever brought it.

use std::collections::{BTreeMap, BTreeSet};

use molt_core::diplomacy::{Contact, Said, Statement};
use molt_core::ext_store::{inbox_root, Arrival, Book, DipMark, DipRecord, Inbound, Invite, Sent, Side};
use molt_net::ext_frames::Hash;
use molt_storage::{identity_sign, identity_verify};
use serde::{Deserialize, Serialize};

use super::contact::{self, INVITE_SECS};
use super::inbox_key;
use crate::ext_store::shelf::{hash_of, RootEntry, Slot, StoreRecord, Tomb};
use crate::ext_store::{ExtRuntime, Open, Rules, Verdict};
use crate::State;

/// Partners that may come by one link before the vote picks one.
const DRAFTS_PER_LINK: usize = 8;
/// Confirms kept of one partner.
const CONFIRMS_PER_PARTNER: usize = 8;
/// Open links of one seat.
const LINKS_PER_SEAT: usize = 32;
/// What a newer statement replaced stays this long.
const REPLACED_SECS: u64 = 86_400;
/// A clock this much ahead is taken.
const SKEW_SECS: u64 = 3_600;

const INBOUND: Slot = Slot(2, String::new());
const INVITE: Slot = Slot(6, String::new());

/// Diplomacy's book.
pub(crate) struct Diplomacy;

pub(super) type Entry = RootEntry<DipRecord, ()>;

/// Why a root is gone for good. Whatever else goes leaves no trace: what
/// refuses it here refuses it again.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum End {
    /// The link led to a contact.
    Used,
}

enum Fate {
    Stays,
    Goes,
    Used,
}

fn goes(yes: bool) -> Fate {
    if yes { Fate::Goes } else { Fate::Stays }
}

impl StoreRecord for DipRecord {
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
            Self::Content(_) => Slot(0, String::new()),
            Self::Statement(s) => Slot(1, s.key.clone()),
            Self::Inbound(_) => INBOUND,
            // one per seat: a single one could be displaced by a false time
            Self::Arrival(a) => Slot(3, a.via.clone()),
            Self::Receipt(r) => Slot(4, if r.side == Side::Ours { "ours" } else { "theirs" }.to_string()),
            // one per seat: a card may name any of them
            Self::InboxKey(k) => Slot(5, k.by.clone()),
            Self::Invite(_) => INVITE,
            Self::Mark(m) => Slot(7, m.by.clone()),
        }
    }

    fn beats(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Statement(a), Self::Statement(b)) => a.beats(b),
            (Self::Inbound(a), Self::Inbound(b)) => a.beats(b),
            (Self::Arrival(a), Self::Arrival(b)) => a.beats(b),
            (Self::Receipt(a), Self::Receipt(b)) => a.beats(b),
            (Self::InboxKey(a), Self::InboxKey(b)) => a.beats(b),
            (Self::Invite(a), Self::Invite(b)) => (a.at, &a.by, &a.sig) < (b.at, &b.by, &b.sig),
            (Self::Mark(a), Self::Mark(b)) => a.beats(b),
            _ => false,
        }
    }

    fn stub(&self) -> Option<Self> {
        None
    }

    fn payer(&self) -> Option<&str> {
        match self {
            Self::Statement(_) | Self::Inbound(_) | Self::Receipt(_) => None,
            Self::Content(c) => Some(&c.by),
            Self::Arrival(a) => Some(&a.via),
            Self::InboxKey(k) => Some(&k.by),
            Self::Invite(i) => Some(&i.by),
            Self::Mark(m) => Some(&m.by),
        }
    }

    fn opener(&self) -> Option<&str> {
        None
    }
}

pub(super) fn inbound(e: &Entry) -> Option<(&Inbound, Statement)> {
    match &e.at(&INBOUND)?.rec {
        DipRecord::Inbound(i) => Some((i, i.statement().ok()?)),
        _ => None,
    }
}

pub(super) fn invite(e: &Entry) -> Option<&Invite> {
    match &e.at(&INVITE)?.rec {
        DipRecord::Invite(i) => Some(i),
        _ => None,
    }
}

/// Our own statement with a signature.
pub(super) fn own(e: &Entry) -> Option<(&molt_core::ext_store::DipStatement, Statement)> {
    e.records().find_map(|h| match &h.rec {
        DipRecord::Statement(s) => Some((s, s.statement().ok()?)),
        _ => None,
    })
}

pub(super) fn arrivals(e: &Entry) -> impl Iterator<Item = &Arrival> {
    e.records().filter_map(|h| if let DipRecord::Arrival(a) = &h.rec { Some(a) } else { None })
}

pub(super) fn marks(e: &Entry) -> impl Iterator<Item = &DipMark> {
    e.records().filter_map(|h| if let DipRecord::Mark(m) = &h.rec { Some(m) } else { None })
}

/// When it reached the DAO.
pub(super) fn arrived(e: &Entry) -> u64 {
    arrivals(e).map(|a| a.at).min().unwrap_or(0)
}

/// The chain and the shelf as one sweep needs them.
pub(crate) struct Facts {
    now: u64,
    contacts: Vec<Contact>,
    /// A partner's newest card, by its key.
    cards: BTreeMap<String, u32>,
    /// Its latest confirm for us, by key and whether it names our nonce.
    confirms: BTreeMap<(String, bool), (u64, String)>,
    own_card: Option<(u32, String)>,
    /// The number of each own card held, by its digest.
    own_cards: BTreeMap<String, u32>,
    /// Links that led to a contact.
    used: BTreeSet<String>,
    epoch: Option<u32>,
}

impl Rules for Diplomacy {
    const BOOK: Book = Book::Diplomacy;
    const OPENS_OTHERS: bool = true;
    type Rec = DipRecord;
    type Life = ();
    type End = End;
    type Facts = Facts;

    fn enabled(st: &State) -> bool {
        st.diplomacy_enabled()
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

    fn place(st: &State, o: &mut Open<Self>, rec: &DipRecord, now: u64, local: bool) -> Verdict {
        st.dip_place(o, rec, now, local).unwrap_or_else(|v| v)
    }
}

impl State {
    fn dip_facts(&self, o: &Open<Diplomacy>, now: u64) -> Facts {
        let contacts = self.dip_contacts();
        let settled: BTreeSet<&str> =
            contacts.iter().filter(|(id, _)| self.dao_settled(*id)).map(|(_, c)| c.pk.as_str()).collect();
        let mut cards: BTreeMap<String, u32> = BTreeMap::new();
        let mut latest: BTreeMap<(String, bool), (u64, String)> = BTreeMap::new();
        let mut used = BTreeSet::new();
        for (id, e) in o.shelf.roots() {
            let Some((_, s)) = inbound(e) else { continue };
            match s.said() {
                Said::Card(c) => {
                    let rev = cards.entry(s.from().to_string()).or_default();
                    *rev = c.rev.max(*rev);
                    if settled.contains(s.from()) {
                        used.extend(arrivals(e).filter_map(|a| a.invite.clone()));
                    }
                }
                Said::Confirm { peer_nonce, .. } => {
                    let this = (arrived(e), hex::encode(id));
                    let slot = latest.entry((s.from().to_string(), peer_nonce.is_some())).or_default();
                    *slot = this.max(std::mem::take(slot));
                }
                _ => {}
            }
        }
        // the token stays the way there until the partner's nonce is known
        used.retain(|root| {
            let theirs = o.shelf.root(&hash_of(root)).and_then(invite).is_some_and(|i| i.card.is_some());
            !theirs || contacts.iter().any(|(_, c)| contact::link_of(o, c).peer_nonce.is_some() && contact::came_by(o, &c.pk, root))
        });
        Facts {
            now,
            contacts: contacts.into_iter().map(|(_, c)| c).collect(),
            cards,
            confirms: latest,
            own_card: self.dip_own_card(o, now).map(|c| (c.card.rev, c.digest)),
            own_cards: self.dip_own_cards(o).map(|c| (c.digest, c.card.rev)).collect(),
            used,
            epoch: self.dip_epoch(o, now),
        }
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
        match rec {
            DipRecord::Statement(s) => {
                let st = s.statement().map_err(|_| Verdict::No("shape"))?;
                if !matches!(st.said(), Said::Card(_) | Said::Confirm { .. }) {
                    return Err(Verdict::No("kind"));
                }
                // the block with the key may come later
                if !self.dip_own_keys().contains(&s.key) {
                    return Err(Verdict::Wait);
                }
                if !identity_verify(&s.key, &st.to_bytes(), &s.sig) {
                    return Err(Verdict::No("signature"));
                }
                let facts = self.dip_facts(o, now);
                if let Said::Confirm { nonce, card, .. } = st.said() {
                    if !facts.contacts.iter().any(|c| c.nonce == *nonce) || !facts.own_cards.contains_key(card) {
                        return Err(Verdict::Wait);
                    }
                }
                if Self::dip_own_over(&facts, &st) {
                    return Err(Verdict::No("replaced"));
                }
                self.dip_add(o, rec, "", local)
            }
            DipRecord::Inbound(i) => {
                let st = i.statement().map_err(|_| Verdict::No("shape"))?;
                if !identity_verify(st.from(), &st.to_bytes(), &i.sig) {
                    return Err(Verdict::No("signature"));
                }
                let found = o.waiting.of(&id).filter_map(|w| if let DipRecord::Arrival(a) = w { Some(a.clone()) } else { None });
                let found: Vec<Arrival> = found.collect();
                self.dip_admit(o, i, &st, &found, now, local)
            }
            DipRecord::Arrival(a) => {
                self.dip_seat_signed(&a.via, &a.signed_bytes(&rid), &a.sig)?;
                if a.at > now.saturating_add(SKEW_SECS) {
                    return Err(Verdict::No("time"));
                }
                if o.shelf.root(&id).is_some() {
                    return self.dip_add(o, rec, "", local);
                }
                let i = o.waiting.of(&id).find_map(|w| if let DipRecord::Inbound(i) = w { Some(i.clone()) } else { None });
                let i = i.ok_or(Verdict::Wait)?;
                let st = i.statement().map_err(|_| Verdict::No("shape"))?;
                self.dip_admit(o, &i, &st, std::slice::from_ref(a), now, local)
            }
            DipRecord::InboxKey(k) => {
                self.dip_seat_signed(&k.by, &k.signed_bytes(&rid), &k.sig)?;
                if let Some(why) = Self::dip_inbox_refusal(o, k, now) {
                    return Err(Verdict::No(why));
                }
                self.dip_add(o, rec, &k.by, local)
            }
            DipRecord::Invite(i) => {
                self.dip_seat_signed(&i.by, &i.signed_bytes(&rid), &i.sig)?;
                if now >= i.at.saturating_add(INVITE_SECS) || i.at > now.saturating_add(SKEW_SECS) {
                    return Err(Verdict::No("time"));
                }
                let of_seat = o.shelf.roots().filter(|(r, e)| **r != id && invite(e).is_some_and(|x| x.by == i.by)).count();
                if of_seat >= LINKS_PER_SEAT {
                    return Err(Verdict::Full("links"));
                }
                self.dip_add(o, rec, &i.by, local)
            }
            DipRecord::Mark(m) => {
                self.dip_seat_signed(&m.by, &m.signed_bytes(&rid), &m.sig)?;
                if o.shelf.root(&id).is_none() {
                    return Err(Verdict::Wait);
                }
                self.dip_add(o, rec, &m.by, local)
            }
            DipRecord::Content(_) | DipRecord::Receipt(_) => Err(Verdict::No("kind")),
        }
    }

    /// Takes in what a partner said, if a seat vouches for having got it.
    fn dip_admit(
        &self,
        o: &mut Open<Diplomacy>,
        i: &Inbound,
        st: &Statement,
        found: &[Arrival],
        now: u64,
        local: bool,
    ) -> Result<Verdict, Verdict> {
        let rec = DipRecord::Inbound(i.clone());
        let id = StoreRecord::root(&rec);
        if o.shelf.root(&id).is_some() {
            return self.dip_add(o, &rec, "", local);
        }
        let ours = self.dip_own_keys();
        if ours.iter().any(|k| k == st.from()) {
            return Err(Verdict::No("our own"));
        }
        let contact = self.dip_contacts().into_iter().map(|(_, c)| c).find(|c| c.pk == st.from());
        let open_link = |a: &&Arrival| a.invite.as_ref().is_some_and(|r| o.shelf.root(&hash_of(r)).and_then(invite).is_some());
        let by = match st.said() {
            Said::Card(c) => {
                match contact::card_of(o, st.from()) {
                    Some(old) if c.rev < old.card.rev => return Err(Verdict::Never("an older card")),
                    Some(old) if c.rev == old.card.rev => return Err(Verdict::Never("another card of that number")),
                    _ => {}
                }
                if c.inbox_not_after <= now {
                    return Err(Verdict::Never("card over"));
                }
                let by = if contact.is_some() { found.first() } else { found.iter().find(open_link) };
                let by = by.ok_or(Verdict::Wait)?;
                if let Some(link) = by.invite.as_ref().filter(|_| contact.is_none()) {
                    let same = |pk: &str| contact::came_by(o, pk, link);
                    let others: BTreeSet<String> = contact::cards(o).map(|(pk, _)| pk).filter(|pk| pk != st.from() && same(pk)).collect();
                    if others.len() >= DRAFTS_PER_LINK {
                        return Err(Verdict::Full("partners of one link"));
                    }
                }
                by
            }
            Said::Confirm { peer_nonce, .. } => {
                if !st.to().is_some_and(|to| ours.iter().any(|k| k == to)) {
                    return Err(Verdict::No("not to us"));
                }
                match (&contact, peer_nonce) {
                    (Some(c), Some(n)) if *n != c.nonce => return Err(Verdict::No("another connection")),
                    (Some(_), _) => {}
                    // our own block may come later, the card as well
                    (None, Some(_)) => return Err(Verdict::Wait),
                    (None, None) if contact::card_of(o, st.from()).is_none() => return Err(Verdict::Wait),
                    (None, None) => {}
                }
                let named = peer_nonce.is_some();
                let same = |s: &Statement| {
                    s.from() == st.from() && matches!(s.said(), Said::Confirm { peer_nonce, .. } if peer_nonce.is_some() == named)
                };
                let kept = o.shelf.roots().filter(|(_, e)| inbound(e).is_some_and(|(_, s)| same(&s))).map(|(_, e)| e);
                let (kept, last) = kept.fold((0, 0), |(n, at), e| (n + 1, arrived(e).max(at)));
                let at = found.iter().map(|a| a.at).min().unwrap_or(now);
                if at < last && now >= last.saturating_add(REPLACED_SECS) {
                    return Err(Verdict::No("replaced"));
                }
                if kept >= CONFIRMS_PER_PARTNER {
                    return Err(Verdict::Full("confirms"));
                }
                found.first().ok_or(Verdict::Wait)?
            }
            _ => return Err(Verdict::No("kind")),
        };
        let verdict = self.dip_add(o, &rec, &by.via, local)?;
        for a in found {
            if let Err(why) = o.shelf.put(DipRecord::Arrival(a.clone()), local) {
                tracing::debug!(why, "diplomacy_arrival=refused");
            }
        }
        Ok(verdict)
    }

    /// Opens its root for `owner`, or puts it into the one that is here.
    fn dip_add(&self, o: &mut Open<Diplomacy>, rec: &DipRecord, owner: &str, local: bool) -> Result<Verdict, Verdict> {
        let id = StoreRecord::root(rec);
        if let Some(e) = o.shelf.root(&id) {
            let old = e.at(&rec.slot());
            if old.is_some_and(|h| h.hash == o.shelf.name(rec) || !rec.beats(&h.rec)) {
                return Ok(Verdict::Known);
            }
            o.shelf.put(rec.clone(), local).map_err(Verdict::Full)?;
        } else {
            o.shelf.open_root(rec.clone(), owner, "", self.roster().len(), local).map_err(Verdict::Full)?;
        }
        o.touched.insert(id);
        Ok(Verdict::Took)
    }

    /// Our own statement is no longer said. It follows from the statement
    /// and the chain, or seats would hand each other what one has dropped.
    fn dip_own_over(f: &Facts, s: &Statement) -> bool {
        let newer = |digest: &str, of: Option<u32>| {
            let since = f.own_card.as_ref().filter(|(rev, d)| d != digest && of.map_or(true, |of| of < *rev));
            since.is_some_and(|(rev, _)| f.now >= contact::card_time(*rev).saturating_add(REPLACED_SECS))
        };
        match s.said() {
            Said::Card(c) => f.now >= c.inbox_not_after || newer(&s.digest(), Some(c.rev)),
            Said::Confirm { nonce, card, .. } => !f.contacts.iter().any(|c| c.nonce == *nonce) || newer(card, f.own_cards.get(card).copied()),
            _ => false,
        }
    }

    fn dip_fate(o: &Open<Diplomacy>, f: &Facts, e: &Entry, name: &str) -> Fate {
        let contact = |pk: &str| f.contacts.iter().any(|c| c.pk == pk);
        if let Some(i) = invite(e) {
            return if f.used.contains(name) { Fate::Used } else { goes(f.now >= i.at.saturating_add(INVITE_SECS)) };
        }
        if let Some((_, s)) = own(e) {
            return goes(Self::dip_own_over(f, &s));
        }
        if let Some((_, s)) = inbound(e) {
            let link = || arrivals(e).filter_map(|a| a.invite.as_ref()).any(|r| o.shelf.root(&hash_of(r)).is_some());
            return goes(match s.said() {
                Said::Card(c) if f.cards.get(s.from()).is_some_and(|rev| c.rev < *rev) => true,
                Said::Card(_) => !contact(s.from()) && !link(),
                Said::Confirm { .. } if !contact(s.from()) => !f.cards.contains_key(s.from()),
                Said::Confirm { peer_nonce, .. } => {
                    let last = f.confirms.get(&(s.from().to_string(), peer_nonce.is_some()));
                    last.is_some_and(|(at, id)| id != name && f.now >= at.saturating_add(REPLACED_SECS))
                }
                _ => false,
            });
        }
        let epoch = e.records().find_map(|h| if let DipRecord::InboxKey(k) = &h.rec { Some(k.epoch) } else { None });
        goes(epoch.is_some_and(|e| f.now >= inbox_key::not_after(e)))
    }

    fn dip_judge(&self, o: &mut Open<Diplomacy>, f: &Facts, id: &Hash) {
        let Some(e) = o.shelf.root(id) else { return };
        let name = hex::encode(id);
        match Self::dip_fate(o, f, e, &name) {
            Fate::Stays => {}
            Fate::Goes => return o.shelf.discard(id),
            Fate::Used => {
                let (owner, now) = (e.owner.clone(), f.now);
                let tomb = Tomb { id: name, owner, retry: String::new(), group: String::new(), kind: End::Used, closed_at: now, deleted_at: now };
                return o.shelf.bury(id, tomb);
            }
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
            stored: true,
            sent: sent.or(old.and_then(|m| m.sent)),
            released: false,
            held_gen: self.dao.held_gen(),
            sig: old.map(|m| m.sig.clone()).unwrap_or_default(),
        };
        if old == Some(&mark) {
            return;
        }
        mark.n = mark.n.saturating_add(1);
        mark.sig = identity_sign(sk, &mark.signed_bytes(&self.republic_id()));
        let rec = DipRecord::Mark(mark);
        let hash = o.shelf.name(&rec);
        match o.shelf.put(rec, false) {
            Ok(()) => o.broadcast(hash),
            Err(why) => tracing::debug!(why, "diplomacy_mark=refused"),
        }
    }
}
