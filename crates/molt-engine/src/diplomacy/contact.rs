// SPDX-License-Identifier: GPL-3.0-or-later

//! Contacts (`docs_archive/diplomacy/diplomacy.md`): the DAO's card, invitation links, and
//! how a connection stands. A connection is active once both DAOs voted: our
//! block, and the partner's confirm that names our nonce.
//!
//! The card and each confirm follow from the chain and the store, so any seat
//! writes the same bytes and signs nothing it is handed.

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use base64::Engine as _;
use molt_core::diplomacy::{
    agreed_limit, connection, contact_of, fingerprint, key_of, profile_of, same_fingerprint, separation_of, Card, CardRelays, Contact,
    ContactState, ContactView, ContactsView, DiplomacyOp, DiplomacyRefusal, DraftView, History, KeyInit, KeyReason, Limit, LimitTerms, Message,
    Mode, ModeValue, OtherRelays, Outside, Profile, Said, StateCheck, Statement, TalkView, VoidReason, LINK_PREFIX, RELAYS_MAX, RELAY_LEN_MAX,
};
use molt_core::ext_store::{invite_root, Arrival, DipRecord, Inbound, Invite, MemberSecret, Side};
use molt_core::{ChainChange, MoltError, Reply, Surface};
use molt_net::dip_frames::{Hash, SignKind};
use molt_storage::{identity_sign, identity_verify};
use sha2::{Digest, Sha256};
use zeroize::Zeroizing;

use super::book::{arrivals, content, inbound, invite, is_held, own, own_by, receipt, Diplomacy, SKEW_SECS};
use super::message::signed_content;
use super::group::{Decided, Group, Party};
use super::index::Told;
use super::inbox_key::{self, held};
use super::check::worse;
use super::sign;
use crate::chain::finality::AppliedAt;
use crate::ext_store::shelf::hash_of;
use crate::ext_store::{NotPut, Open};
use crate::State;

/// How long a link works.
pub(super) const INVITE_SECS: u64 = 30 * 86_400;
/// A partner is heard this long after our notice went out.
const LINGER_SECS: u64 = 30 * 86_400;
/// Statements of one kind that wait for signers at once.
const WANTS_OF_KIND: usize = 12;
/// How long those stay the same ones, time enough to get a signature.
const TURN_SECS: u64 = 1_800;
/// How long the key before is still heard and still signs, after a partner
/// took the new one: something may be under way.
const GRACE_SECS: u64 = 14 * 86_400;
/// So many keys before are followed back.
const PATH_MAX: usize = 16;
/// New keys of one partner that wait for a vote.
const ANNOUNCED_MAX: usize = 4;
const LINK_MAX: usize = 4_096;
const TOKEN_LEN: usize = 32;
const SIG_LEN: usize = 64;
/// The card's number counts these, so that it grows with every new text and
/// one that failed to get its signatures blocks no later one.
const CARD_SLOT_SECS: u64 = 600;
/// A card that differs in its relays alone waits this long.
const RELAYS_SECS: u64 = 86_400;
/// Seats that must reach a relay before a partner is met there.
const RELAY_SEATS: usize = 2;

/// When the card of this number was signed.
pub(super) fn card_time(rev: u32) -> u64 {
    u64::from(rev).saturating_mul(CARD_SLOT_SECS)
}

/// The first [`WANTS_OF_KIND`] of what waits, one partner after the other: what
/// one of them brings on itself costs its own places only. Each comes as the
/// partner, its own id and itself. Every turn has an order of its own, and in it
/// one that is done moves none of the others from its place.
pub(super) fn in_turns<K, I, T, U>(all: impl Iterator<Item = (K, I, T)>, turn: u64, wanted: impl Fn(T) -> Option<U>) -> Vec<U>
where
    K: Ord + AsRef<[u8]>,
    I: AsRef<[u8]>,
{
    let place = |id: &[u8]| -> [u8; 32] { Sha256::new().chain_update(turn.to_le_bytes()).chain_update(id).finalize().into() };
    let mut by: BTreeMap<K, Vec<([u8; 32], T)>> = BTreeMap::new();
    for (partner, id, one) in all {
        by.entry(partner).or_default().push((place(id.as_ref()), one));
    }
    let mut partners: Vec<_> = by.into_iter().map(|(k, all)| (place(k.as_ref()), all)).collect();
    partners.sort_by_key(|(at, _)| *at);
    let mut queues: VecDeque<VecDeque<T>> = VecDeque::new();
    for (_, mut all) in partners {
        all.sort_by_key(|(at, _)| *at);
        queues.push_back(all.into_iter().map(|(_, one)| one).collect());
    }
    let mut out = Vec::new();
    while let Some(mut q) = queues.pop_front().filter(|_| out.len() < WANTS_OF_KIND) {
        if let Some(one) = std::iter::from_fn(|| q.pop_front()).find_map(&wanted) {
            out.push(one);
            queues.push_back(q);
        }
    }
    out
}

/// Whether the key before the one taken into use at `taken` still counts.
fn in_grace(taken: Option<u64>, now: u64) -> bool {
    taken.map_or(true, |at| now < at.saturating_add(GRACE_SECS))
}

/// A card with its signature.
pub(super) struct Signed {
    /// The key it is of.
    pub(super) pk: String,
    pub(super) digest: String,
    pub(super) card: Card,
    /// The statement, hex.
    pub(super) stmt: String,
    pub(super) sig: String,
}

/// What a partner said of its keys.
#[derive(Debug, Default)]
pub(super) struct Keys {
    /// Those before the one we voted on, the last one first: each told us of
    /// the next, and that one signed it too.
    path: Vec<String>,
    /// The new ones nobody here has voted on.
    announced: Vec<String>,
    /// The statements that say so.
    pub(super) kept: BTreeSet<Hash>,
}

/// What came from the partner of a contact.
#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct Link {
    /// Its nonce, once it told us.
    pub(super) peer_nonce: Option<String>,
    /// The nonce our own confirm named. From then on the connection is this
    /// one: another nonce is another connection, which needs our vote.
    pub(super) pinned: Option<String>,
    /// The key we know it by has confirmed our nonce.
    pub(super) active: bool,
}

/// The number of a card or confirm.
pub(super) fn rev_of(s: &Statement) -> u32 {
    match s.said() {
        Said::Card(Card { rev, .. }) | Said::Confirm { rev, .. } | Said::Limit { rev, .. } | Said::Rekey { gen: rev, .. } => *rev,
        _ => 0,
    }
}

pub(super) fn signed_card(o: &Open<Diplomacy>, root: &Hash) -> Option<Signed> {
    let (t, e) = (o.shelf.index().told(root)?, o.shelf.root(root)?);
    let Said::Card(card) = t.said.said() else { return None };
    let (stmt, sig) = own(e).map(|d| (&d.stmt, &d.sig)).or_else(|| inbound(e).map(|i| (&i.stmt, &i.sig)))?;
    Some(Signed { pk: t.said.from().to_string(), digest: t.digest.clone(), card: card.clone(), stmt: stmt.clone(), sig: sig.clone() })
}

/// Every partner's newest card, with its key.
pub(super) fn cards(o: &Open<Diplomacy>) -> impl Iterator<Item = (String, Signed)> + '_ {
    o.shelf.index().carded().filter_map(|pk| Some((pk.clone(), card_of(o, pk)?)))
}

/// The newest card of `pk`.
pub(super) fn card_of(o: &Open<Diplomacy>, pk: &str) -> Option<Signed> {
    signed_card(o, &o.shelf.index().cards_of(pk).next_back()?)
}

/// Whether a card of `pk` came by the link of this root.
pub(super) fn came_by(o: &Open<Diplomacy>, pk: &str, root: &str) -> bool {
    let cards = o.shelf.index().cards_of(pk).filter_map(|id| o.shelf.root(&id));
    cards.flat_map(arrivals).any(|a| a.invite.as_deref() == Some(root))
}

/// The token of the link by which we got to know `pk`.
pub(super) fn token_to(o: &Open<Diplomacy>, pk: &str) -> Option<MemberSecret> {
    let theirs = o.shelf.index().taken.iter().filter_map(|id| Some((hex::encode(id), invite(o.shelf.root(id)?)?)));
    theirs.filter(|(root, _)| came_by(o, pk, root)).max_by_key(|(_, i)| i.at).map(|(_, i)| i.token.clone())
}

/// The partner acknowledged this statement of ours.
pub(super) fn is_acknowledged(o: &Open<Diplomacy>, digest: &str) -> bool {
    o.shelf.root(&hash_of(digest)).is_some_and(|e| receipt(e, Side::Theirs).is_some())
}

/// m of the partner's seats say they have the message.
pub(super) fn is_delivered(o: &Open<Diplomacy>, id: &str) -> bool {
    let ix = o.shelf.index();
    ix.own_message(id).and_then(|root| ix.own(root)).is_some_and(|t| is_acknowledged(o, &t.digest))
}

/// Our first confirm about this nonce, of those to `to` if given.
pub(super) fn first_confirm<'a>(o: &'a Open<Diplomacy>, nonce: &str, to: Option<&str>) -> Option<&'a Statement> {
    let ix = o.shelf.index();
    ix.own_about(nonce).filter_map(|id| ix.own(id)).map(|t| &t.said).find(|s| to.map_or(true, |to| s.to() == Some(to)))
}

pub(super) fn refused(r: DiplomacyRefusal) -> MoltError {
    MoltError::Diplomacy(r)
}

impl State {
    pub(crate) fn not_put(&self, e: NotPut, refusal: DiplomacyRefusal) -> MoltError {
        refused(match e {
            NotPut::Refused(_) => refusal,
            NotPut::Full(_) => DiplomacyRefusal::Full,
            NotPut::Disk => DiplomacyRefusal::NotWritten,
            NotPut::Incomplete | NotPut::NotOpen => DiplomacyRefusal::StoreBehind,
            NotPut::FilesUnready => DiplomacyRefusal::FilesUnready(self.ext_files_unready().unwrap_or_default()),
            NotPut::FileMissing => DiplomacyRefusal::FileMissing,
        })
    }
}

fn next(rev: u32) -> Result<u32, MoltError> {
    rev.checked_add(1).ok_or(refused(DiplomacyRefusal::Void(VoidReason::Stale)))
}

fn link_text(card: &Signed, token: &MemberSecret) -> Option<MemberSecret> {
    let mut raw = Zeroizing::new(hex::decode(&card.stmt).ok()?);
    raw.extend(hex::decode(&card.sig).ok()?);
    raw.extend(hex::decode(&token.0).ok()?);
    Some(MemberSecret(format!("{LINK_PREFIX}{}", base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(&*raw))))
}

/// A link's card and token; the card's signature holds.
fn read_link(text: &str) -> Option<(Statement, Signed, MemberSecret)> {
    let body = text.trim().strip_prefix(LINK_PREFIX).filter(|b| b.len() <= LINK_MAX)?;
    let raw = Zeroizing::new(base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(body).ok()?);
    let (rest, token) = raw.split_at_checked(raw.len().checked_sub(TOKEN_LEN)?)?;
    let (stmt, sig) = rest.split_at_checked(rest.len().checked_sub(SIG_LEN)?)?;
    let s = Statement::from_bytes(stmt).ok()?;
    let Said::Card(card) = s.said() else { return None };
    let sig = hex::encode(sig);
    let signed = Signed { pk: s.from().to_string(), digest: s.digest(), card: card.clone(), stmt: hex::encode(stmt), sig };
    identity_verify(s.from(), stmt, &signed.sig).then_some((s, signed, MemberSecret(hex::encode(token))))
}

/// The number of the key a link was made with.
pub fn link_fingerprint(link: &MemberSecret) -> Option<String> {
    read_link(&link.0).map(|(s, _, _)| fingerprint(s.from()))
}

/// A statement as the signer names it.
pub(super) fn named(kind: SignKind, s: &Statement) -> sign::Statement {
    sign::Statement { kind, reference: hash_of(&s.reference()) }
}

impl State {
    /// The contacts that have not ended, with their blocks' proposals.
    pub(super) fn dip_contacts(&self) -> Vec<(u64, Contact)> {
        self.dip_group().contacts.clone()
    }

    /// How far the partner of `c` has come.
    pub(super) fn dip_link(&self, o: &Open<Diplomacy>, c: &Contact) -> Link {
        let ix = o.shelf.index();
        let pinned = ix.own_about(&c.nonce).rev().filter_map(|id| ix.own(id)).find_map(|t| match t.said.said() {
            Said::Confirm { peer_nonce, .. } => peer_nonce.clone(),
            _ => None,
        });
        // the store keeps the newest that is about this connection
        let newest = |pk: &str| ix.confirms_of(pk).rev().filter_map(|id| ix.inbound(id)).find_map(|t| match t.said.said() {
            Said::Confirm { nonce, peer_nonce, .. } => {
                let ours = peer_nonce.as_ref().map_or(true, |n| *n == c.nonce) && pinned.as_ref().map_or(true, |n| n == nonce);
                ours.then(|| (nonce.clone(), peer_nonce.is_some()))
            }
            _ => None,
        });
        let now = newest(&c.pk);
        Link {
            active: now.as_ref().is_some_and(|(_, named)| *named),
            peer_nonce: pinned.clone().or(now.map(|(nonce, _)| nonce)),
            pinned,
        }
    }

    /// The partner's keys, as its statements and `more` tell of them. Of new
    /// ones few are kept, the lowest number and digest first: it depends on
    /// nothing but the set, so every seat ends with the same.
    pub(super) fn dip_keys(&self, o: &Open<Diplomacy>, c: &Contact, more: Option<(Hash, &Statement)>) -> Keys {
        let ix = o.shelf.index();
        let conn = self.dip_conn(o, c).unwrap_or_default();
        let held = ix.rekeys_of(&conn).filter_map(|id| Some((*id, &ix.inbound(id)?.said)));
        let told = held.chain(more).filter_map(|(id, s)| if let Said::Rekey { gen, key } = s.said() { Some((*gen, id, s.from(), key.as_str(), s.to())) } else { None });
        let all: BTreeSet<_> = told.collect();
        let mut out = Keys::default();
        // one of each to every key of ours
        let mut seen = BTreeSet::new();
        while out.path.len() < PATH_MAX {
            let to = out.path.last().unwrap_or(&c.pk).clone();
            let new = |from: &str| from != c.pk && !out.path.iter().any(|k| k == from);
            let Some(from) = all.iter().find(|(_, _, from, key, _)| *key == to && new(from)).map(|t| t.2) else { break };
            let step = all.iter().filter(|(_, _, f, key, _)| *key == to && *f == from);
            out.kept.extend(step.filter(|(_, _, f, key, at)| seen.insert((*f, *key, *at))).map(|t| t.1));
            out.path.push(from.to_string());
        }
        for (_, id, from, key, at) in &all {
            if *from != c.pk || *key == c.pk || out.path.iter().any(|k| k == key) {
                continue;
            }
            if !out.announced.iter().any(|k| k == key) {
                if out.announced.len() >= ANNOUNCED_MAX {
                    continue;
                }
                out.announced.push(key.to_string());
            }
            if seen.insert((*from, *key, *at)) {
                out.kept.insert(*id);
            }
        }
        out
    }

    /// The same, and those we once confirmed to.
    pub(super) fn dip_priors(&self, o: &Open<Diplomacy>, c: &Contact) -> BTreeSet<String> {
        let ix = o.shelf.index();
        let told = ix.own_about(&c.nonce).filter_map(|id| ix.own(id)?.said.to()).map(str::to_string);
        told.filter(|to| *to != c.pk).chain(self.dip_keys(o, c, None).path).collect()
    }

    /// The key before is still heard: something may have been under way when we
    /// confirmed to the new one. The time is in that confirm, so every seat
    /// ends it alike, a new store too.
    pub(super) fn dip_prior_counts(&self, o: &Open<Diplomacy>, c: &Contact, from: &str, now: u64) -> bool {
        let since = first_confirm(o, &c.nonce, Some(&c.pk)).map(|s| card_time(rev_of(s)));
        self.dip_keys(o, c, None).path.first().is_some_and(|k| k == from) && in_grace(since, now)
    }

    /// Whether `from` is this partner, by the key we voted on or one before.
    pub(super) fn dip_says(&self, o: &Open<Diplomacy>, c: &Contact, from: &str) -> bool {
        c.pk == from || self.dip_priors(o, c).contains(from)
    }

    pub(super) fn dip_conn(&self, o: &Open<Diplomacy>, c: &Contact) -> Option<String> {
        self.dip_link(o, c).peer_nonce.map(|n| connection(&c.nonce, &n))
    }

    /// The key of ours the partner's newest confirm names. Its key before says
    /// nothing any more once the one we voted on has.
    fn dip_known_as(&self, o: &Open<Diplomacy>, c: &Contact) -> Option<String> {
        let ix = o.shelf.index();
        let pinned = self.dip_link(o, c).pinned;
        let about = |s: &&Statement| {
            matches!(s.said(), Said::Confirm { nonce, peer_nonce, .. }
                if peer_nonce.as_ref().map_or(true, |n| *n == c.nonce) && pinned.as_ref().map_or(true, |n| n == nonce))
        };
        let newest = |pk: &str| ix.confirms_of(pk).rev().filter_map(|id| ix.inbound(id)).map(|t| &t.said).find(about);
        let before = || self.dip_priors(o, c).iter().filter_map(|pk| newest(pk)).max_by_key(|s| rev_of(s));
        newest(&c.pk).or_else(before)?.to().map(str::to_string)
    }

    /// The partner has not answered yet, by any key of its own.
    fn dip_unanswered(&self, o: &Open<Diplomacy>, c: &Contact) -> bool {
        !self.dip_link(o, c).active && self.dip_priors(o, c).is_empty()
    }

    /// Our key before is kept for this partner: without end once we replied to
    /// its answer, else as long as a link works.
    fn dip_waits_on(&self, o: &Open<Diplomacy>, c: &Contact) -> bool {
        let ix = o.shelf.index();
        let replied = |t: &Told| matches!(t.said.said(), Said::Confirm { peer_nonce: Some(_), .. });
        let asked = || first_confirm(o, &c.nonce, None).map(|s| card_time(rev_of(s)));
        ix.own_about(&c.nonce).filter_map(|id| ix.own(id)).any(replied)
            || asked().map_or(true, |at| self.presence_now() < at.saturating_add(INVITE_SECS))
    }

    /// Since when this key of ours is in use: its first card.
    pub(super) fn dip_key_since(o: &Open<Diplomacy>, key: &str) -> Option<u64> {
        let ix = o.shelf.index();
        ix.own_cards_of(key).next().and_then(|id| ix.own(id)).map(|t| card_time(rev_of(&t.said)))
    }

    /// The number of this key of ours, if it is not the current one and still
    /// speaks.
    fn dip_older(&self, key: &str) -> Option<String> {
        let (now, _) = self.dao.key()?;
        self.dip_gen_of(key).filter(|gen| *gen != now).map(|_| fingerprint(key))
    }

    /// The older number of ours that `pk` compares, not being a contact yet.
    fn dip_addressed(&self, o: &Open<Diplomacy>, pk: &str) -> Option<String> {
        let ix = o.shelf.index();
        self.dip_older(ix.confirms_of(pk).next_back().and_then(|id| ix.inbound(id)?.said.to())?)
    }

    /// The same of a contact, until it is connected: then the new one is to be
    /// compared. One that has not answered may vote on the key that asked it.
    fn dip_compared(&self, o: &Open<Diplomacy>, c: &Contact) -> Option<String> {
        if self.dip_relinks(o, c) || !self.dip_unanswered(o, c) || !self.dip_announced(o, c).is_empty() {
            return None;
        }
        let ix = o.shelf.index();
        let asked = || {
            let (_, before) = self.dip_before(self.dao.key()?.0)?;
            let by_it = |id: &Hash| ix.own(id).is_some_and(|t| t.said.from() == before);
            (self.dip_waits_on(o, c) && ix.own_about(&c.nonce).any(by_it)).then_some(before)
        };
        self.dip_older(&self.dip_known_as(o, c).or_else(asked)?)
    }

    /// The key of ours before the one of `gen`, while the chain keeps it.
    fn dip_before(&self, gen: u32) -> Option<(u32, String)> {
        self.dip_group().keys.iter().rev().find(|(g, _)| *g < gen).cloned()
    }

    /// The key we speak to this partner with, and its generation: the one it
    /// knows, and the current one while it has said nothing. `None`: it knows
    /// only one that says nothing any more.
    pub(super) fn dip_key_for(&self, o: &Open<Diplomacy>, c: &Contact) -> Option<(u32, String)> {
        let (gen, key) = self.dao.key()?;
        match self.dip_known_as(o, c) {
            Some(known) if known != key => self.dip_before(gen).filter(|(_, k)| *k == known && self.dip_waits_on(o, c)),
            _ => Some((gen, key.to_string())),
        }
    }

    /// It knows us by a key that will not speak again.
    fn dip_lost(&self, o: &Open<Diplomacy>, c: &Contact) -> bool {
        let ours = || self.dip_known_as(o, c).is_some_and(|k| self.dao_is_ours(&k));
        self.dao.key().is_some() && self.dip_key_for(o, c).is_none() && !(ours() && self.dip_waits_on(o, c))
    }

    /// Nothing we say reaches it any more: the connection has to be made anew.
    pub(super) fn dip_relinks(&self, o: &Open<Diplomacy>, c: &Contact) -> bool {
        self.dip_lost(o, c) || self.dip_key_for(o, c).is_some_and(|(gen, _)| self.dao.cut_off(gen))
    }

    /// Whether this seat knows what the others know of our key and of the
    /// partners' answers to it.
    pub(super) fn dip_checked(&self) -> StateCheck {
        let Some(o) = self.dip.ext.open.as_ref().filter(|_| self.dao.key().is_some()) else {
            let coming = self.active.is_some() && self.dip.ext.may_open() && self.dao_key_may_come();
            return if coming { StateCheck::Running } else { StateCheck::Unknown };
        };
        let level = self.dao_in_touch() && !self.dao_chain_waits() && !self.chain_asking() && self.dao.level() && self.dao_key_waiting().is_none();
        match self.ext_compared(o) {
            Some(true) if level => StateCheck::Done,
            None if level => StateCheck::Unknown,
            _ => StateCheck::Running,
        }
    }

    /// What comparing cannot tell this seat of `c`: whether the others hold the
    /// key it knows, or what it said to a key the chain names no more. That is
    /// taken in nowhere now, and a store from that time has our own word by it.
    fn dip_unsure(&self, o: &Open<Diplomacy>, c: &Contact, state: ContactState) -> bool {
        if state != ContactState::WaitingPartner {
            let live = matches!(state, ContactState::Active | ContactState::VerifyAgain);
            return live && self.dip_key_for(o, c).is_some_and(|(gen, _)| self.dao.unknown_of(gen));
        }
        let g = self.dip_group();
        let is = |p: &serde_json::Value, op: &str| p.get("op").and_then(serde_json::Value::as_str) == Some(op);
        let ours = |p: &serde_json::Value| is(p, "contact") && p.get("peer").and_then(serde_json::Value::as_str) == Some(&c.peer);
        let list = &self.chain.diplomacy.group;
        let listed = c.rev == 1 && list.iter().find(|(_, p)| is(p, "key_set") || ours(p)).is_some_and(|(_, p)| is(p, "key_set"));
        // a change took the place of the entry; the block that made it may still be here
        let oldest = g.keys.first().map(|(gen, _)| *gen);
        let names = |p: &serde_json::Value| is(p, "key_set") && p.get("gen").and_then(serde_json::Value::as_u64) == oldest.map(u64::from);
        let blocks: Vec<_> = self.chain.blocks.iter().filter_map(|b| match &b.change {
            ChainChange::Applied { surface: Surface::Diplomacy, payload, .. } => Some(payload),
            _ => None,
        }).collect();
        let made = blocks.iter().position(|p| ours(p) && p.get("rev") == Some(&1.into()));
        let key = blocks.iter().rposition(|p| names(p));
        let younger = listed || made.is_some_and(|at| key.map_or(true, |k| k < at));
        let ix = o.shelf.index();
        let was_here = || ix.own_about(&c.nonce).filter_map(|id| ix.own(id)).any(|t| !self.dao_is_ours(t.said.from()));
        g.keys.first().is_some_and(|(gen, _)| *gen > 1) && !younger && !was_here()
    }

    /// Nobody is told to end a connection over what may only be missing here.
    pub(super) fn dip_relink_refusal(&self) -> DiplomacyRefusal {
        if self.dip_checked() == StateCheck::Done { DiplomacyRefusal::Relink } else { DiplomacyRefusal::StoreBehind }
    }

    /// The keys that sign now: the current one, and the one before for
    /// partners that know no other.
    pub(super) fn dip_signing_keys(&self) -> Vec<(u32, String)> {
        let Some((gen, key)) = self.dao.key() else { return Vec::new() };
        std::iter::once((gen, key.to_string())).chain(self.dip_before(gen)).collect()
    }

    /// The generation that signs what `from` says now.
    fn dip_gen_of(&self, from: &str) -> Option<u32> {
        self.dip_signing_keys().into_iter().find(|(_, k)| k == from).map(|(gen, _)| gen)
    }

    /// It is or was ours, though the chain names it no more: it told of the next
    /// key, and that one signed it too.
    pub(super) fn dip_was_ours(&self, o: &Open<Diplomacy>, key: &str) -> bool {
        if self.dao_is_ours(key) {
            return true;
        }
        let ix = o.shelf.index();
        let told = ix.all_own_rekeys().filter_map(|id| ix.own(id)).map(|t| &t.said);
        let mut steps: Vec<_> = told.filter_map(|s| if let Said::Rekey { gen, key } = s.said() { Some((*gen, s.from(), key.as_str())) } else { None }).collect();
        steps.sort_unstable();
        let mut known = BTreeSet::new();
        for (_, from, next) in steps.into_iter().rev() {
            if known.contains(next) || self.dao_is_ours(next) {
                known.insert(from);
            }
        }
        known.contains(key)
    }

    /// Our word to a partner that knows us by the key before: the new one.
    pub(super) fn dip_rekey(&self, o: &Open<Diplomacy>, c: &Contact) -> Option<Statement> {
        let (gen, new) = self.dao.key()?;
        let (_, old) = self.dip_key_for(o, c).filter(|(g, _)| *g < gen)?;
        let conn = self.dip_conn(o, c).filter(|_| self.dip_link(o, c).active)?;
        Statement::new(&old, Some(&c.pk), Some(&conn), Said::Rekey { gen, key: new.to_string() }).ok()
    }

    /// The card that says where this partner is met: of the key we voted on, and
    /// only once that is over of one it told us of.
    pub(super) fn dip_card_of(&self, o: &Open<Diplomacy>, c: &Contact, now: u64) -> Option<Signed> {
        let lasts = |s: &Signed| now < s.card.inbox_not_after;
        let new = || self.dip_announced(o, c).iter().filter_map(|pk| card_of(o, pk)).filter(lasts).max_by_key(|s| s.card.rev);
        card_of(o, &c.pk).filter(lasts).or_else(new)
    }

    /// The new keys this partner told us of and nobody here has voted on.
    pub(super) fn dip_announced(&self, o: &Open<Diplomacy>, c: &Contact) -> Vec<String> {
        self.dip_keys(o, c, None).announced
    }

    fn dip_announces(&self, o: &Open<Diplomacy>, c: &Contact, pk: &str) -> bool {
        self.dip_announced(o, c).iter().any(|k| k == pk)
    }

    /// Whether a card of `pk` is this partner's.
    pub(super) fn dip_cards(&self, o: &Open<Diplomacy>, c: &Contact, pk: &str) -> bool {
        self.dip_says(o, c, pk) || self.dip_announces(o, c, pk)
    }

    /// Whether mail of `from` in this partner's mailbox is heard. A partner
    /// may have said something with the old key before it heard of our vote.
    pub(super) fn dip_heard(&self, o: &Open<Diplomacy>, c: &Contact, said: &Statement, now: u64) -> bool {
        let from = said.from();
        if from == c.pk {
            return true;
        }
        if matches!(said.said(), Said::Card(_)) {
            return self.dip_announces(o, c, from);
        }
        !matches!(said.said(), Said::Rekey { .. }) && self.dip_prior_counts(o, c, from, now)
    }

    /// The partner has confirmed the new key of ours this record tells of, or
    /// voted for the same limit.
    pub(super) fn dip_taken(&self, o: &Open<Diplomacy>, id: &Hash) -> bool {
        let Some(t) = o.shelf.index().own(id) else { return false };
        let g = self.dip_group();
        let Some((_, c)) = g.contacts.iter().find(|(_, c)| self.dip_conn(o, c).as_deref() == t.said.conn()) else { return false };
        match t.said.said() {
            Said::Rekey { key, .. } => self.dip_known_as(o, c).as_ref() == Some(key),
            Said::Limit { rev, bytes, .. } => {
                matches!(self.dip_terms(o, c), [Some(ours), Some(theirs)] if ours.rev == *rev && theirs.bytes == *bytes)
            }
            _ => false,
        }
    }

    /// The partner's newest limit: of the key we voted on, whatever number one
    /// of a key before has.
    fn dip_their_limit<'a>(&self, o: &'a Open<Diplomacy>, c: &Contact) -> Option<&'a Statement> {
        let ix = o.shelf.index();
        let conn = self.dip_conn(o, c)?;
        let keys = std::iter::once(c.pk.clone()).chain(self.dip_keys(o, c, None).path).chain(self.dip_priors(o, c));
        keys.into_iter().find_map(|k| ix.inbound(ix.limit_of(&conn, &k)?)).map(|t| &t.said)
    }

    fn dip_terms(&self, o: &Open<Diplomacy>, c: &Contact) -> [Option<LimitTerms>; 2] {
        let g = self.dip_group();
        let ours = g.limit(&c.peer).map(|(_, l)| LimitTerms { rev: l.rev, bytes: l.bytes, was: l.was, saw: l.saw });
        let theirs = self.dip_their_limit(o, c).and_then(|s| match s.said() {
            Said::Limit { rev, bytes, was, saw } => Some(LimitTerms { rev: *rev, bytes: *bytes, was: *was, saw: *saw }),
            _ => None,
        });
        [ours, theirs]
    }

    /// Bytes per message both DAOs agreed on.
    pub(super) fn dip_agreed(&self, o: &Open<Diplomacy>, c: &Contact) -> u32 {
        let [ours, theirs] = self.dip_terms(o, c);
        agreed_limit(ours, theirs)
    }

    /// The most a message of this partner may have: what is agreed, and for a
    /// while what it can still have been decided under.
    pub(super) fn dip_takes(&self, o: &Open<Diplomacy>, c: &Contact, now: u64) -> u32 {
        let [ours, theirs] = self.dip_terms(o, c);
        let agreed = agreed_limit(ours, theirs);
        let (ix, conn) = (o.shelf.index(), self.dip_conn(o, c).unwrap_or_default());
        // since when it is agreed, whichever key of ours said it
        let since = |rev: u32| {
            let said = ix.own_limits(&conn).filter(|id| ix.own(id).is_some_and(|t| rev_of(&t.said) == rev));
            said.filter_map(|id| o.shelf.root(id)?.life.taken).min()
        };
        match ours {
            Some(t) if since(t.rev).map_or(true, |at| in_grace(Some(at), now)) => agreed.max(t.bytes).max(t.was),
            _ => agreed,
        }
    }

    /// A vote rests on something of the partner's this seat does not see: a
    /// limit on other numbers, or a new key nobody told us of.
    pub(crate) fn dip_unseen(&self, payload: &serde_json::Value) -> Option<DiplomacyRefusal> {
        let op = serde_json::from_value(payload.clone()).ok()?;
        let g = self.dip_group();
        let o = self.dip.ext.open.as_ref();
        let l = match op {
            DiplomacyOp::Contact(new) => {
                let c = g.peer(&new.peer)?.contact();
                let told = new.pk == c.pk || o.is_some_and(|o| self.dip_announces(o, c, &new.pk));
                return (!told).then_some(DiplomacyRefusal::StoreBehind);
            }
            DiplomacyOp::Limit(l) => l,
            _ => return None,
        };
        let c = g.peer(&l.peer)?.contact();
        let Some(o) = o else { return Some(DiplomacyRefusal::StoreBehind) };
        let theirs = self.dip_terms(o, c)[1].map_or(0, |t| t.rev);
        ((l.was, l.saw) != (self.dip_agreed(o, c), theirs)).then_some(DiplomacyRefusal::LimitMoved)
    }

    /// Our decided limit for `c`.
    pub(super) fn dip_limit(&self, o: &Open<Diplomacy>, c: &Contact) -> Option<Statement> {
        let g = self.dip_group();
        let (id, l) = g.limit(&c.peer)?;
        if self.dip_gate(*id) != Gate::Due || !self.dip_open(o, c) {
            return None;
        }
        let conn = self.dip_conn(o, c)?;
        let said = Said::Limit { rev: l.rev, bytes: l.bytes, was: l.was, saw: l.saw };
        // one the partner has is enough, else it hears it from the key it knows
        let ix = o.shelf.index();
        let known = |t: &&Told| *t.said.said() == said && is_acknowledged(o, &t.digest);
        if let Some(t) = ix.own_limits(&conn).filter_map(|id| ix.own(id)).find(known) {
            return Some(t.said.clone());
        }
        Statement::new(&self.dip_key_for(o, c)?.1, Some(&c.pk), Some(&conn), said).ok()
    }

    /// The partner's notice for this connection is here.
    pub(super) fn dip_ended_by_partner(&self, o: &Open<Diplomacy>, c: &Contact) -> bool {
        self.dip_conn(o, c).is_some_and(|conn| o.shelf.index().separates_of(&conn).next().is_some())
    }

    /// Where partners meet us: what at least two seats reach, the group's
    /// own relays first. Every seat gets the same from the chain.
    fn dip_relays(&self) -> Vec<String> {
        let group = self.effective_relays();
        let ledger: BTreeSet<String> = self.roster().iter().flat_map(|m| self.member_relays(m)).collect();
        let rest = ledger.into_iter().filter(|r| !group.contains(r));
        let mut all: Vec<String> = Vec::new();
        for r in group.iter().cloned().chain(rest) {
            if r.len() <= RELAY_LEN_MAX && !all.contains(&r) && self.dip_reached(&r) {
                all.push(r);
            }
        }
        all.truncate(RELAYS_MAX);
        all
    }

    fn dip_reached(&self, relay: &str) -> bool {
        self.roster().iter().filter(|m| self.member_relays(m).iter().any(|r| r == relay)).count() >= RELAY_SEATS
    }

    /// The card this seat would sign now under number `rev`.
    fn dip_card(&self, o: &Open<Diplomacy>, rev: u32, now: u64) -> Option<Statement> {
        let (_, key) = self.dao.key()?;
        let group = &self.chain.diplomacy.group;
        let id = group.iter().rfind(|(_, p)| p.get("op").and_then(serde_json::Value::as_str) == Some("profile"))?.0;
        // it goes to strangers: a name another branch could still replace waits
        let profile = profile_of(group).filter(|_| self.dao_settled(id))?;
        let epoch = self.dip_epoch(o, now)?;
        // partners seal to it: it must survive a crash here
        let secret = held(o).into_iter().find(|k| k.epoch == epoch)?;
        if !o.shelf.on_disk(&o.shelf.name(&DipRecord::InboxKey(secret.clone()))) {
            return None;
        }
        let card = Card {
            rev,
            name: profile.name,
            desc: profile.desc,
            logo: self.dip_card_logo(None),
            inbox_epoch: epoch,
            inbox_pk: inbox_key::public(secret)?,
            inbox_not_after: inbox_key::not_after(epoch),
            relays: self.dip_relays(),
        };
        Statement::new(key, None, None, Said::Card(card)).ok()
    }

    pub(super) fn dip_own_cards<'a>(&self, o: &'a Open<Diplomacy>) -> impl Iterator<Item = Signed> + 'a {
        let key = self.dao.key().map(|(_, k)| k.to_string()).unwrap_or_default();
        o.shelf.index().own_cards_of(&key).rev().filter_map(|id| signed_card(o, id))
    }

    /// The newest card of ours that is signed and has not ended.
    pub(super) fn dip_own_card(&self, o: &Open<Diplomacy>, now: u64) -> Option<Signed> {
        self.dip_own_cards(o).find(|c| now < c.card.inbox_not_after)
    }

    /// Our key and the number of the newest card `c` said it has, while both
    /// are still here.
    pub(super) fn dip_card_known(&self, o: &Open<Diplomacy>, c: &Contact) -> Option<(String, u32)> {
        let ix = o.shelf.index();
        let mut heard = ix.own_about(&c.nonce).rev().filter_map(|r| ix.own(r)).filter(|t| t.said.to() == Some(c.pk.as_str()) && is_acknowledged(o, &t.digest));
        heard.find_map(|t| {
            let Said::Confirm { card, .. } = t.said.said() else { return None };
            self.dip_own_cards(o).find(|k| k.digest == *card).map(|k| (k.pk, k.card.rev))
        })
    }

    /// Whether a new card is to be signed: the signed one says something
    /// else than the chain and the store do.
    fn dip_card_due(&self, o: &Open<Diplomacy>, now: u64) -> bool {
        let Some(signed) = self.dip_own_card(o, now) else { return true };
        let Some(s) = self.dip_card(o, signed.card.rev, now) else { return false };
        let Said::Card(want) = s.said() else { return false };
        let of_epoch = held(o).into_iter().filter(|k| k.epoch == signed.card.inbox_epoch);
        let known = of_epoch.filter_map(inbox_key::public).any(|pk| pk == signed.card.inbox_pk);
        let want = Card { inbox_pk: signed.card.inbox_pk.clone(), logo: self.dip_card_logo(signed.card.logo.as_deref()), ..want.clone() };
        if !known || (Card { relays: signed.card.relays.clone(), ..want.clone() }) != signed.card {
            return true;
        }
        // each card is a confirm to every partner, and relays come and go
        want.relays != signed.card.relays && now >= card_time(signed.card.rev).saturating_add(RELAYS_SECS)
    }

    /// Our confirm for `c` as it stands: the signed one while it says the same,
    /// else with each number it may get. A higher one is the newer, so none is
    /// at or below the last.
    fn dip_confirms(&self, o: &Open<Diplomacy>, c: &Contact, now: u64) -> Vec<Statement> {
        let Some((_, key)) = self.dip_key_for(o, c) else { return Vec::new() };
        let Some(card) = self.dip_own_card(o, now).map(|c| c.digest) else { return Vec::new() };
        let peer_nonce = self.dip_link(o, c).peer_nonce;
        let ix = o.shelf.index();
        let last = ix.own_about(&c.nonce).next_back().and_then(|r| ix.own(r)).map(|t| &t.said);
        let same = last.filter(|s| (s.from(), s.to()) == (key.as_str(), Some(c.pk.as_str()))).filter(|s| {
            matches!(s.said(), Said::Confirm { nonce, peer_nonce: p, card: d, .. } if (nonce, p, d) == (&c.nonce, &peer_nonce, &card))
        });
        if let Some(s) = same {
            return vec![s.clone()];
        }
        let last = last.map_or(0, rev_of);
        let slot = u32::try_from(now / CARD_SLOT_SECS).unwrap_or(u32::MAX);
        let next = last.saturating_add(1);
        let revs = BTreeSet::from([slot.saturating_sub(1), slot.max(next), slot.saturating_add(1), next]);
        let conn = peer_nonce.as_ref().map(|n| connection(&c.nonce, n));
        let of = |rev| {
            let said = Said::Confirm { rev, nonce: c.nonce.clone(), peer_nonce: peer_nonce.clone(), card: card.clone() };
            Statement::new(&key, Some(&c.pk), conn.as_deref(), said).ok()
        };
        let mut out: Vec<Statement> = revs.into_iter().filter(|rev| *rev > last).filter_map(of).collect();
        // the one this seat asks for comes first
        let asks = slot.max(next);
        out.sort_by_key(|s| rev_of(s) != asks);
        out
    }

    pub(super) fn dip_confirm(&self, o: &Open<Diplomacy>, c: &Contact, now: u64) -> Option<Statement> {
        self.dip_confirms(o, c, now).into_iter().next()
    }

    /// Our decided message to `c`.
    pub(super) fn dip_message(&self, o: &Open<Diplomacy>, c: &Contact, m: &Message) -> Option<Statement> {
        let ix = o.shelf.index();
        let e = o.shelf.root(&hash_of(&m.id))?;
        let cd = e.life.cd.clone()?;
        content(e).filter(|p| p.peer == m.peer && p.derived_version_of(&self.republic_id(), &cd) == m.version)?;
        let conn = self.dip_conn(o, c)?;
        let said = Said::Message { id: m.id.clone(), reply_to: m.reply_to.clone(), content: signed_content(content(e)?, &cd) };
        // as signed, whatever keys came since: a second one would be refused
        if let Some(t) = ix.own_message(&m.id).and_then(|id| ix.own(id)).filter(|t| *t.said.said() == said) {
            return Some(t.said.clone());
        }
        Statement::new(&self.dip_key_for(o, c)?.1, Some(&c.pk), Some(&conn), said).ok()
    }

    /// The notice that `c` has ended. A partner that never said its nonce has
    /// no connection to end.
    pub(super) fn dip_notice(&self, o: &Open<Diplomacy>, c: &Contact) -> Option<Statement> {
        let mut said = self.dip_notices(o, c);
        // what the partner knew us by may have left the store by now
        let kept = said.iter().position(|(s, _)| is_acknowledged(o, &s.digest())).or_else(|| (!said.is_empty() && self.dip_known_as(o, c).is_none()).then_some(0));
        if let Some(i) = kept {
            return Some(said.swap_remove(i).0);
        }
        let (_, key) = self.dip_key_for(o, c)?;
        Statement::new(&key, Some(&c.pk), Some(&self.dip_conn(o, c)?), Said::Separate).ok()
    }

    /// The notices for `c` as signed, by whichever key, and since when each is
    /// here.
    fn dip_notices(&self, o: &Open<Diplomacy>, c: &Contact) -> Vec<(Statement, u64)> {
        let Some(conn) = self.dip_conn(o, c) else { return Vec::new() };
        let of = |(_, key): (u32, String)| {
            let s = Statement::new(&key, Some(&c.pk), Some(&conn), Said::Separate).ok()?;
            let since = o.shelf.root(&hash_of(&s.reference()))?.life.since;
            Some((s, since))
        };
        self.dip_signing_keys().into_iter().filter_map(of).collect()
    }

    /// The partner of this connection is still heard: it may not know the end.
    pub(super) fn dip_lingers(&self, o: &Open<Diplomacy>, party: Party<'_>, now: u64) -> bool {
        let Party::Ended(e) = party else { return true };
        !self.dip_mute() && self.dip_gate(e.id) != Gate::Gone && self.dao.key().is_some() && self.dip_remembered(o, party, now)
    }

    /// What this partner said is still needed. Not the same as whether it is
    /// heard: a seat that has just started has no key yet, and must not
    /// forget the partner over that.
    pub(super) fn dip_remembered(&self, o: &Open<Diplomacy>, party: Party<'_>, now: u64) -> bool {
        let Party::Ended(e) = party else { return true };
        if self.dip_lost(o, &e.contact) || self.dip_link(o, &e.contact).peer_nonce.is_none() {
            return false;
        }
        let first = self.dip_notices(o, &e.contact).into_iter().map(|(_, since)| since).min();
        first.map_or(true, |since| now < since.saturating_add(LINGER_SECS))
    }

    /// The partner of an ended connection may still get our notice.
    fn dip_untold(&self, o: &Open<Diplomacy>, party: Party<'_>, now: u64) -> bool {
        let known = self.dip_notice(o, party.contact()).is_some_and(|s| is_acknowledged(o, &s.digest()));
        !known && self.dip_remembered(o, party, now)
    }

    /// Nothing at all is signed or sent: no key, no store, or a branch left.
    pub(super) fn dip_mute(&self) -> bool {
        let caught_up = self.dip.ext.open.as_ref().is_some_and(|o| o.shelf.meta.synced);
        self.dao_given_up() || self.branch_abandoned() || !caught_up
    }

    /// The mode as far as something may leave: a stricter one counts at once, a
    /// looser one like any other decision, so the strictest of all that are open.
    pub(super) fn dip_mode(&self) -> ModeValue {
        self.dip_strictest(|id| self.dip_gate(id) == Gate::Due)
    }

    /// The strictest mode from the last that is `settled` on.
    fn dip_strictest(&self, settled: impl Fn(u64) -> bool) -> ModeValue {
        let g = self.dip_group();
        let Some((_, first)) = g.modes.first() else { return self.diplomacy_mode().value };
        let from = g.modes.iter().rposition(|(id, _)| settled(*id));
        let before = match first.value {
            _ if from.is_some() => ModeValue::On,
            ModeValue::On | ModeValue::Paused if first.off_rev > 0 && first.off_rev.checked_add(1) == Some(first.rev) => ModeValue::Off,
            ModeValue::On => ModeValue::Paused,
            ModeValue::Paused | ModeValue::Off => ModeValue::On,
        };
        let open = g.modes.iter().skip(from.unwrap_or(0)).map(|(_, m)| m.value);
        let rank = |v: &ModeValue| match v {
            ModeValue::On => 0,
            ModeValue::Paused => 1,
            ModeValue::Off => 2,
        };
        open.chain([before]).max_by_key(rank).unwrap_or(before)
    }

    /// Nothing of what a pause holds up is signed or sent.
    pub(super) fn dip_silent(&self) -> bool {
        self.dip_mode() != ModeValue::On || self.dip_mute()
    }

    /// The switch as partners may hear of it: once its vote is released.
    pub(super) fn dip_switch(&self) -> Option<Mode> {
        let is_due = self.dip_group().modes.last().map_or(true, |(id, _)| self.dip_gate(*id) == Gate::Due);
        (is_due && !self.dip_mute()).then(|| self.diplomacy_mode())
    }

    /// Whether a message may go to `c`: both decided and nobody took it back.
    pub(super) fn dip_open(&self, o: &Open<Diplomacy>, c: &Contact) -> bool {
        self.dip_link(o, c).active && !self.dip_ended_by_partner(o, c)
    }

    /// The receipt for a partner's statement: of a partner that may hear of
    /// us, and only for what is on this seat's own disk. Who else heard it is no
    /// part of that.
    fn dip_receipt(&self, o: &Open<Diplomacy>, root: &Hash, now: u64) -> Option<Statement> {
        let t = o.shelf.index().inbound(root)?;
        let notice = matches!(t.said.said(), Said::Separate);
        if !notice && self.dip_mode() == ModeValue::Off || t.said.to().and_then(|to| self.dip_gen_of(to)).is_none() {
            return None;
        }
        let g = self.dip_group();
        g.parties().filter(|p| self.dip_says(o, p.contact(), t.said.from())).find(|p| match p {
            Party::Live(id, _) => self.dip_gate(*id) == Gate::Due,
            Party::Ended(_) => self.dip_lingers(o, *p, now),
        })?;
        // one of two texts under an id
        if matches!(t.said.said(), Said::Message { id, .. } if o.shelf.index().message(t.said.conn().unwrap_or_default(), id) != Some(root)) {
            return None;
        }
        let stored = |root: &Hash| o.shelf.root(root).is_some_and(|e| e.records().any(|h| matches!(h.rec, DipRecord::Inbound(_)) && o.shelf.on_disk(&h.hash) && o.is_whole(e, &h.rec)));
        // the partner sends the card that comes with these no more
        let card_of = match t.said.said() {
            Said::Rekey { key, .. } => Some(key.as_str()),
            Said::Confirm { .. } => Some(t.said.from()),
            _ => None,
        };
        let card = card_of.map_or(true, |pk| o.shelf.index().cards_of(pk).next_back().is_some_and(|card| stored(&card)));
        (card && stored(root)).then(|| t.said.receipt())?
    }

    /// What the DAO has to sign now. Few of a kind at once: one that finds no
    /// signers must not keep another kind from them, nor another partner.
    pub(super) fn dip_wants(&self, now: u64) -> Vec<(sign::Statement, u32)> {
        let Some(o) = self.dip.ext.open.as_ref().filter(|_| !self.dip_mute()) else { return Vec::new() };
        let g = self.dip_group();
        let mut out: Vec<(sign::Statement, u32)> = Vec::new();
        let turn = now / TURN_SECS;
        // each with the key that says it
        let ask = |kind, s: &Statement| s.signers().into_iter().filter_map(|k| Some((named(kind, s), self.dip_gen_of(k)?))).collect::<Vec<_>>();
        let missing = |s: &Statement| o.shelf.root(&hash_of(&s.reference())).is_none();
        let ended = g.ended.iter().filter(|e| self.dip_gate(e.id) == Gate::Due);
        let notices = in_turns(ended.map(|e| (&e.contact.peer, "", e)), turn, |e| self.dip_notice(o, &e.contact).filter(missing));
        out.extend(notices.iter().flat_map(|s| ask(SignKind::Separate, s)));
        let ix = o.shelf.index();
        let owed = ix.owed.iter().filter_map(|root| Some((ix.inbound(root)?.said.from(), root, root)));
        let receipts = in_turns(owed, turn, |root| self.dip_receipt(o, root, now));
        out.extend(receipts.iter().flat_map(|s| ask(SignKind::Receipt, s)));
        if self.dip_mode() != ModeValue::On {
            return out;
        }
        if self.dip_card_due(o, now) {
            let slot = u32::try_from(now / CARD_SLOT_SECS).ok();
            out.extend(slot.and_then(|rev| self.dip_card(o, rev, now)).into_iter().flat_map(|s| ask(SignKind::Card, &s)));
        }
        let due = || g.contacts.iter().filter(|(id, _)| self.dip_gate(*id) == Gate::Due).map(|(_, c)| (&c.peer, "", c));
        let confirms = in_turns(due(), turn, |c| self.dip_confirm(o, c, now).filter(missing));
        out.extend(confirms.iter().flat_map(|s| ask(SignKind::Confirm, s)));
        let rekeys = in_turns(due(), turn, |c| self.dip_rekey(o, c).filter(|s| self.dip_unsigned(o, s)));
        out.extend(rekeys.iter().flat_map(|s| ask(SignKind::Rekey, s)));
        let limits = in_turns(g.contacts.iter().map(|(_, c)| (&c.peer, "", c)), turn, |c| self.dip_limit(o, c).filter(missing));
        out.extend(limits.iter().flat_map(|s| ask(SignKind::Limit, s)));
        let unsigned = g.messages.iter().filter(|d| !d.cancelled && ix.own_message(&d.message.id).is_none());
        let messages = in_turns(unsigned.map(|d| (&d.message.peer, &d.message.id, d)), turn, |d| self.dip_message_due(o, &g, d));
        out.extend(messages.iter().flat_map(|s| ask(SignKind::Message, s)));
        out
    }

    fn dip_rekeys<'a>(&'a self, o: &'a Open<Diplomacy>, g: &'a Group) -> impl Iterator<Item = Statement> + 'a {
        g.contacts.iter().filter(|(id, _)| self.dip_gate(*id) == Gate::Due).filter_map(|(_, c)| self.dip_rekey(o, c))
    }

    /// A key that has to sign it has not.
    pub(super) fn dip_unsigned(&self, o: &Open<Diplomacy>, s: &Statement) -> bool {
        let e = o.shelf.root(&hash_of(&s.reference()));
        s.signers().into_iter().any(|k| e.and_then(|e| own_by(e, k)).is_none())
    }

    /// The message, if the partner may have it now.
    pub(super) fn dip_message_due(&self, o: &Open<Diplomacy>, g: &Group, d: &Decided) -> Option<Statement> {
        let (_, c) = g.contacts.iter().find(|(_, c)| c.peer == d.message.peer)?;
        if d.cancelled || self.dip_gate(d.id) != Gate::Due || !self.dip_open(o, c) {
            return None;
        }
        // who signs has seen it leave whole
        o.shelf.root(&hash_of(&d.message.id)).filter(|e| is_held(o, e))?;
        self.dip_message(o, c, &d.message)
    }

    /// The statement's bytes, built from this seat's chain and store alone.
    /// `None`: the DAO does not say it, or not now.
    pub(super) fn dip_truth(&self, st: &sign::Statement, now: u64) -> Option<Vec<u8>> {
        let o = self.dip.ext.open.as_ref().filter(|_| !self.dip_mute())?;
        let on = self.dip_mode() == ModeValue::On;
        let fits = |s: &Statement| hash_of(&s.reference()) == st.reference;
        let g = self.dip_group();
        let said = match st.kind {
            SignKind::Card if on && self.dip_card_due(o, now) => {
                let slot = u32::try_from(now / CARD_SLOT_SECS).ok()?;
                [slot, slot.saturating_sub(1), slot.saturating_add(1)].into_iter().find_map(|rev| self.dip_card(o, rev, now).filter(fits))
            }
            SignKind::Confirm if on => {
                let due = g.contacts.iter().filter(|(id, _)| self.dip_gate(*id) == Gate::Due);
                due.flat_map(|(_, c)| self.dip_confirms(o, c, now)).find(fits)
            }
            SignKind::Message if on => g.messages.iter().filter_map(|d| self.dip_message_due(o, &g, d)).find(fits),
            SignKind::Rekey if on => self.dip_rekeys(o, &g).find(fits),
            SignKind::Limit if on => g.contacts.iter().filter_map(|(_, c)| self.dip_limit(o, c)).find(fits),
            SignKind::Separate => {
                let due = g.ended.iter().filter(|e| self.dip_gate(e.id) == Gate::Due);
                due.filter_map(|e| self.dip_notice(o, &e.contact)).find(fits)
            }
            SignKind::Receipt => self.dip_receipt(o, o.shelf.index().receipted_by(&st.reference)?, now),
            _ => None,
        };
        said.map(|s| s.to_bytes())
    }

    // --- the gate -----------------------------------------------------------

    /// Whether the partner may hear of the decision `id`.
    pub(super) fn dip_gate(&self, id: u64) -> Gate {
        let (at, block) = self.dip_applied(id);
        match at {
            AppliedAt::Absent => Gate::Gone,
            AppliedAt::BelowAnchor => Gate::Due,
            AppliedAt::Held(h) if self.is_final(h) || self.dip.post.stood(id, &block) => Gate::Due,
            AppliedAt::Held(h) => Gate::Wait(h),
        }
    }

    /// The decisions a partner hears of, the undelivered ones among the
    /// messages, and which of them count in every mode: an end of a connection,
    /// and the switch.
    pub(super) fn dip_decisions(&self) -> Vec<(u64, bool)> {
        let g = self.dip_group();
        let done = |id: &str| self.dip.ext.open.as_ref().is_some_and(|o| is_delivered(o, id));
        let messages = g.messages.iter().filter(|d| !d.cancelled && !done(&d.message.id)).map(|d| (d.id, false));
        let last = self.dip_strictest(|id| matches!(self.dip_applied(id).0, AppliedAt::Held(h) if self.is_final(h)));
        let is_looser = last != self.diplomacy_mode().value;
        let is_told = |id: &u64, m: &Mode| m.value != ModeValue::On && !g.contacts.is_empty() && g.modes.last().is_some_and(|(l, _)| l == id);
        let modes = g.modes.iter().filter(|(id, m)| is_looser || is_told(id, m)).map(|(id, _)| *id);
        let ends = g.ended.iter().map(|e| e.id).chain(modes).map(|id| (id, true));
        let limits = g.limits.iter().map(|(id, _)| (*id, false));
        g.contacts.iter().map(|(id, _)| (*id, false)).chain(limits).chain(ends).chain(messages).collect()
    }

    /// `(proposal, height)` of each decision whose block is not final yet and
    /// that has not stood for ten minutes.
    pub(crate) fn dip_waiting(&self) -> Vec<(u64, u64)> {
        let on = self.dip_mode() == ModeValue::On;
        let wait = |(id, _)| if let Gate::Wait(h) = self.dip_gate(id) { Some((id, h)) } else { None };
        self.dip_decisions().into_iter().filter(|(_, ends)| on || *ends).filter_map(wait).collect()
    }

    /// The same of each history to be deleted.
    pub(crate) fn dip_erasures_waiting(&self) -> Vec<(u64, u64)> {
        let g = self.dip_group();
        let wait = |id| match self.dip_applied(id).0 {
            AppliedAt::Held(h) if !self.is_final(h) => Some((id, h)),
            _ => None,
        };
        g.ended.iter().filter(|e| e.history == History::Delete).filter_map(|e| wait(e.id)).collect()
    }

    /// Until when a link with the key before `key` can work, also one its seat
    /// told nobody of. None is good that was made after the first card of `key`;
    /// before there is one, none outlives the last card it can carry. That one
    /// may be unknown here, so it counts from when this seat knew `key`.
    fn dip_links_end(o: &Open<Diplomacy>, key: &str) -> u64 {
        if let Some(at) = Self::dip_key_since(o, key) {
            return at.saturating_add(SKEW_SECS + INVITE_SECS);
        }
        let known = o.shelf.meta.key_since.as_ref().filter(|(k, _)| k == key);
        known.map_or(u64::MAX, |(_, at)| at.saturating_add(inbox_key::CARD_MAX_SECS))
    }

    /// Notes since when the DAO's key is the current one here. A time still to
    /// come is a clock that was set back.
    pub(super) fn dip_note_key(&mut self) {
        let now = self.presence_now();
        let Some(key) = self.dao.key().map(|(_, k)| k.to_string()) else { return };
        let Some(o) = self.dip.ext.open.as_mut() else { return };
        if !o.shelf.meta.key_since.as_ref().is_some_and(|(k, at)| *k == key && *at <= now) {
            o.shelf.meta.key_since = Some((key, now));
            o.shelf.touch();
        }
    }

    /// A partner still knows us by the key before the one of `gen`, or did a
    /// moment ago: what it sent to that key gets its receipt. Or one may come by
    /// a link of that key.
    pub(super) fn dip_owes_handover(&self, gen: u32) -> bool {
        let Some(o) = self.dip.ext.open.as_ref().filter(|o| o.shelf.meta.synced) else { return true };
        let Some(set) = super::drive::key_set_of(&self.chain.diplomacy.group, gen) else { return true };
        let now = self.presence_now();
        let Some((_, before)) = self.dip_before(set.gen) else { return false };
        if now < Self::dip_links_end(o, set.key()) {
            return true;
        }
        let ix = o.shelf.index();
        self.dip_group().parties().any(|p| {
            let c = p.contact();
            let conn = self.dip_conn(o, c).unwrap_or_default();
            let told_of = |k: &str| {
                let of = move |id: &&Hash| ix.own(id).is_some_and(|t| matches!(t.said.said(), Said::Rekey { key, .. } if key == k));
                ix.own_rekeys(&conn).filter(of).filter_map(|id| o.shelf.root(id)).map(|e| e.life.taken).collect::<Vec<_>>()
            };
            // more than one: the partner's key changed as well
            let first = told_of(set.key()).into_iter().min_by_key(|t| t.unwrap_or(u64::MAX));
            let named = self.dip_known_as(o, c);
            // a partner told of the key before may vote on it yet, or answer it
            let may = named.as_deref() != Some(set.key()) && !told_of(&before).is_empty();
            let by_it = |id: &Hash| ix.own(id).is_some_and(|t| t.said.from() == before);
            let asked = named.is_none() && self.dip_unanswered(o, c) && ix.own_about(&c.nonce).any(by_it);
            let asks = (may || asked || named.as_ref() == Some(&before)) && self.dip_waits_on(o, c);
            match p {
                // ended for good: only the notice is still to be said
                Party::Ended(e) if self.dao_settled(e.id) => asks && self.dip_untold(o, p, now),
                _ => asks || first.is_some_and(|taken| in_grace(taken, now)),
            }
        })
    }

    pub(super) fn dip_block(&self, height: u64) -> String {
        self.chain.blocks.iter().find(|b| b.height == height).map(|b| self.block_id_of(b)).unwrap_or_default()
    }

    // --- commands -----------------------------------------------------------

    pub(super) fn dip_require(&self) -> Result<(), MoltError> {
        if self.diplomacy_enabled() {
            return Ok(());
        }
        Err(MoltError::FeatureDisabled(Surface::Diplomacy.as_str()))
    }

    pub(super) fn dip_propose(&mut self, op: DiplomacyOp) -> Result<Reply, MoltError> {
        let payload = serde_json::to_value(op).map_err(|e| MoltError::Engine(e.to_string()))?;
        self.propose_payload(Surface::Diplomacy, payload)
    }

    pub(super) fn dip_store(&self) -> Result<&Open<Diplomacy>, MoltError> {
        let o = self.dip.ext.open.as_ref().filter(|o| o.shelf.meta.synced);
        o.map(|o| &**o).ok_or(refused(DiplomacyRefusal::StoreBehind))
    }

    /// The DAO's key, for a command that needs it.
    pub(super) fn dip_ready_key(&self) -> Result<String, MoltError> {
        self.dip_require()?;
        if self.diplomacy_mode().value != ModeValue::On {
            return Err(refused(DiplomacyRefusal::NotOn));
        }
        self.dao.key().map(|(_, k)| k.to_string()).ok_or(refused(DiplomacyRefusal::NoKey))
    }

    fn dip_common(&self, card: &Card) -> Vec<String> {
        card.relays.iter().filter(|r| self.dip_reached(r)).cloned().collect()
    }

    fn dip_others(&self, pk: &str, card: &Card) -> OtherRelays {
        let urls: Vec<String> = card.relays.iter().filter(|r| !self.dip_reached(r)).cloned().collect();
        let count = urls.len();
        let urls = if self.dip_relays_shown(pk, card) { urls } else { Vec::new() };
        OtherRelays { count, untrusted: !urls.is_empty(), urls }
    }

    fn dip_card_relays(&self, o: &Open<Diplomacy>, pk: &str) -> Option<CardRelays> {
        let card = card_of(o, pk)?.card;
        Some(CardRelays { fingerprint: fingerprint(pk), common: self.dip_common(&card), others: self.dip_others(pk, &card) })
    }

    /// The first open vote on a contact with this field that can still take
    /// effect.
    fn dip_vote_on(&self, field: &str, value: &str) -> Option<u64> {
        let is = |p: &serde_json::Value, field: &str, value: &str| p.get(field).and_then(serde_json::Value::as_str) == Some(value);
        let open = self.proposals.iter().filter(|(_, p)| p.surface == Surface::Diplomacy && p.state == molt_core::ProposalState::Proposed);
        let ours = open.filter(|(_, p)| is(&p.payload, "op", "contact") && is(&p.payload, field, value));
        ours.filter(|(_, p)| self.diplomacy_moot(&p.payload).is_none()).map(|(id, _)| *id).min()
    }

    fn dip_draft(&self, o: &Open<Diplomacy>, pk: &str, c: &Signed) -> DraftView {
        let precheck = self.dip_card_checked(pk, &c.card);
        DraftView {
            draft: c.digest.clone(),
            imported: token_to(o, pk).is_some(),
            fingerprint: fingerprint(pk),
            our_fingerprint: self.dip_addressed(o, pk),
            common: self.dip_common(&c.card),
            others: self.dip_others(pk, &c.card),
            vote: self.dip_vote_on("pk", pk),
            external: outside(&c.card, precheck.withheld),
            precheck,
        }
    }

    /// [`molt_core::Command::DiplomacyContacts`].
    pub(crate) fn cmd_diplomacy_contacts(&self) -> Result<Reply, MoltError> {
        self.dip_require()?;
        let now = self.presence_now();
        let key = self.dao.key().map(|(_, k)| k.to_string());
        let o = self.dip.ext.open.as_ref();
        let group = &self.chain.diplomacy.group;
        let drafts = |o: &Open<Diplomacy>| self.dip_drafts(o).iter().map(|(pk, c)| self.dip_draft(o, pk, c)).collect();
        let drafts = o.filter(|_| key.is_some()).map(|o| drafts(o)).unwrap_or_default();
        let peers = group.iter().filter(|(_, p)| p.get("op").and_then(serde_json::Value::as_str) == Some("contact"));
        let peers = peers.filter_map(|(id, p)| Some((*id, contact_of(group, p.get("peer")?.as_str()?)?)));
        let mut unread: BTreeMap<String, usize> = BTreeMap::new();
        for conn in o.into_iter().flat_map(|o| super::news::unread(o).filter_map(|r| o.shelf.index().inbound(r)?.said.conn())) {
            *unread.entry(conn.to_string()).or_default() += 1;
        }
        let (checked, open_votes) = (self.dip_checked(), self.dip_open_votes());
        let contacts = peers
            .map(|(id, c)| {
                let new = o.map(|o| self.dip_announced(o, &c)).unwrap_or_default();
                let [ours, theirs] = o.map_or([None, None], |o| self.dip_terms(o, &c));
                let limit = agreed_limit(ours, theirs);
                let our_fingerprint = o.and_then(|o| self.dip_compared(o, &c));
                let state = if separation_of(group, &c.peer).is_some() {
                    ContactState::Separated
                } else if self.dip_gate(id) != Gate::Due {
                    ContactState::Settling
                } else if o.is_some_and(|o| self.dip_ended_by_partner(o, &c)) {
                    ContactState::EndedByPartner
                } else if o.is_some_and(|o| self.dip_relinks(o, &c)) {
                    ContactState::Relink
                } else if !new.is_empty() {
                    ContactState::VerifyAgain
                } else if o.is_some_and(|o| self.dip_link(o, &c).active) {
                    ContactState::Active
                } else {
                    ContactState::WaitingPartner
                };
                let live = !matches!(state, ContactState::Separated | ContactState::EndedByPartner);
                let votable = if new.is_empty() { std::slice::from_ref(&c.pk) } else { new.as_slice() };
                let cards = o.filter(|_| state != ContactState::Separated).map(|o| votable.iter().filter_map(|pk| self.dip_card_relays(o, pk)).collect()).unwrap_or_default();
                let vote = self.dip_vote_on("peer", &c.peer);
                let open = |t: Option<LimitTerms>| t.map(|t| t.bytes).filter(|b| live && *b != limit);
                let card = o.and_then(|o| self.dip_card_of(o, &c, now));
                let [of_card, of_name] = self.dip_contact_checked(&c, live, card.as_ref().map(|s| (s.pk.as_str(), &s.card)));
                ContactView {
                state,
                checked: if checked == StateCheck::Done && o.is_some_and(|o| self.dip_unsure(o, &c, state)) { StateCheck::Unknown } else { checked },
                talk: o.map(|o| TalkView { last: self.dip_last(o, &c.peer, &open_votes), unread: self.dip_conn(o, &c).and_then(|conn| unread.get(&conn).copied()).unwrap_or(0) }),
                fingerprint: fingerprint(&c.pk),
                new_fingerprints: new.iter().map(|k| fingerprint(k)).collect(),
                knows_old_key: live && our_fingerprint.is_none() && key.is_some() && o.is_some_and(|o| self.dip_known_as(o, &c).is_some_and(|k| key.as_ref() != Some(&k))),
                our_fingerprint: our_fingerprint.filter(|_| live),
                limit: live.then_some(limit),
                limit_ours: open(ours),
                limit_theirs: open(theirs),
                takes_files: live && o.is_some_and(|o| self.dip_takes_files(o, &c, now)),
                mode_said: o.filter(|_| live).and_then(|o| self.dip_mode_said(o, &c, now)),
                logo: self.dip_logo_at(&c.peer).is_some(),
                external: card.map(|s| outside(&s.card, of_card.withheld)),
                peer: c.peer,
                name: if of_name.withheld { String::new() } else { c.name },
                precheck: worse(of_card, of_name),
                relays: c.relays,
                rev: c.rev,
                cards,
                vote,
            }})
            .collect();
        let made = o.filter(|_| !self.dao_given_up()).into_iter().flat_map(|o| o.shelf.index().links.iter().filter_map(|id| invite(o.shelf.root(id)?)).filter(|i| !self.dip_link_dead(o, i)));
        let made: Vec<_> = made.collect();
        let (links, old_fingerprint) = (made.len(), made.iter().filter_map(|i| i.key.as_ref()).find_map(|k| self.dip_older(k)));
        let card = o.is_some_and(|o| self.dip_own_card(o, now).is_some());
        let mode = self.diplomacy_mode().value;
        Ok(Reply::DiplomacyContacts(Box::new(ContactsView { mode, own_fingerprint: key.as_deref().map(fingerprint), old_fingerprint, key, key_trouble: self.dao_key_trouble(), key_run: self.dao_key_run(), waits: self.dip_waits(), key_shares: self.dao_key_shares(), synced: o.is_some_and(|o| o.shelf.meta.synced), logo: self.dip_shows_logo(), logo_unfit: self.dip_logo_unfit(), logo_waits: o.and_then(|o| self.dip_logo_waits(o, now)), card, links, drafts, contacts })))
    }

    fn dip_invite(&self, token: MemberSecret, card: Option<String>, now: u64) -> Result<Invite, MoltError> {
        let sk = self.identity_sk.as_ref().ok_or(refused(DiplomacyRefusal::StoreBehind))?;
        let key = if card.is_none() { self.dao.key().map(|(_, k)| k.to_string()) } else { None };
        let mut i = Invite { token, card, key, by: self.member(), at: now, sig: String::new() };
        i.sig = identity_sign(sk, &i.signed_bytes(&self.republic_id()));
        Ok(i)
    }

    /// This seat vouches for having got a statement.
    pub(super) fn dip_arrival(&self, digest: String, invite: Option<String>, now: u64) -> Option<Arrival> {
        let mut a = Arrival { digest, via: self.member(), at: now, invite, sig: String::new() };
        a.sig = identity_sign(self.identity_sk.as_ref()?, &a.signed_bytes(&self.republic_id()));
        Some(a)
    }

    /// [`molt_core::Command::DiplomacyLinkCreate`].
    pub(crate) fn cmd_diplomacy_link_create(&mut self) -> Result<Reply, MoltError> {
        self.dip_ready_key()?;
        let now = self.presence_now();
        let o = self.dip_store()?;
        if profile_of(&self.chain.diplomacy.group).is_none() {
            return Err(refused(DiplomacyRefusal::NoProfile));
        }
        let card = self.dip_own_card(o, now).ok_or(refused(DiplomacyRefusal::NoCard))?;
        let token = super::drive::random().ok_or_else(|| MoltError::Engine("no random numbers".into()))?;
        let token = MemberSecret(hex::encode(*token));
        let link = link_text(&card, &token).ok_or(refused(DiplomacyRefusal::NoCard))?;
        let i = self.dip_invite(token, None, now)?;
        self.ext_put::<Diplomacy>(vec![DipRecord::Invite(i)]).map_err(|e| self.not_put(e, DiplomacyRefusal::Full))?;
        tracing::info!("diplomacy_link=made");
        Ok(Reply::DiplomacyLink { link })
    }

    /// [`molt_core::Command::DiplomacyLinkImport`].
    pub(crate) fn cmd_diplomacy_link_import(&mut self, link: &MemberSecret) -> Result<Reply, MoltError> {
        self.dip_ready_key()?;
        self.dip_store()?;
        let now = self.presence_now();
        let bad = || refused(DiplomacyRefusal::BadLink);
        let (s, card, token) = read_link(&link.0).ok_or_else(bad)?;
        if self.dip_group().own_keys.contains(s.from()) {
            return Err(refused(DiplomacyRefusal::OwnLink));
        }
        let o = self.dip_store()?;
        // a contact voted on needs a new one if false arrivals hid its first
        let cut_off = |c: &Contact| c.pk == s.from() && token_to(o, &c.pk).is_none() && self.dip_link(o, c).peer_nonce.is_none();
        if let Some((_, c)) = self.dip_contacts().iter().find(|(_, c)| self.dip_cards(o, c, s.from()) && !cut_off(c)) {
            let over = self.dip_ended_by_partner(o, c);
            return Err(refused(if over { DiplomacyRefusal::EndFirst } else { DiplomacyRefusal::Void(VoidReason::KeyTaken) }));
        }
        let i = self.dip_invite(token, Some(card.digest.clone()), now)?;
        let root = invite_root(&i.token);
        let arrival = self.dip_arrival(card.digest.clone(), Some(root), now).ok_or_else(bad)?;
        let inbound = Inbound { stmt: card.stmt.clone(), sig: card.sig.clone(), new_sig: None, text: None, json: None, files: Vec::new(), key: None };
        let records = vec![DipRecord::Invite(i), DipRecord::Inbound(inbound), DipRecord::Arrival(arrival)];
        self.ext_put::<Diplomacy>(records).map_err(|e| self.not_put(e, DiplomacyRefusal::BadLink))?;
        tracing::info!(card = %&card.digest[..8], "diplomacy_link=imported");
        Ok(Reply::DiplomacyDraft(Box::new(self.dip_draft(self.dip_store()?, s.from(), &card))))
    }

    /// [`molt_core::Command::DiplomacyContactPropose`].
    pub(crate) fn cmd_diplomacy_contact_propose(
        &mut self,
        draft: &str,
        typed: &str,
        name: Option<String>,
        relays: Vec<String>,
        rev: Option<u32>,
    ) -> Result<Reply, MoltError> {
        self.dip_ready_key()?;
        let o = self.dip_store()?;
        let old = self.dip_contacts().into_iter().map(|(_, c)| c).find(|c| c.peer == draft);
        if rev.is_some_and(|r| r != old.as_ref().map_or(0, |c| c.rev)) {
            return Err(refused(DiplomacyRefusal::Changed));
        }
        let missing = || refused(DiplomacyRefusal::UnknownDraft);
        let wrong = || refused(DiplomacyRefusal::Fingerprint);
        let (pk, card) = match &old {
            Some(c) => {
                let new = self.dip_announced(o, c);
                let of = if new.is_empty() { vec![c.pk.clone()] } else { new };
                let pk = of.into_iter().find(|pk| same_fingerprint(typed, &fingerprint(pk))).ok_or_else(wrong)?;
                let card = card_of(o, &pk).ok_or_else(missing)?;
                (pk, card)
            }
            None => {
                let (pk, card) = cards(o).find(|(_, s)| s.digest == draft).ok_or_else(missing)?;
                if !same_fingerprint(typed, &fingerprint(&pk)) {
                    return Err(wrong());
                }
                (pk, card)
            }
        };
        let common = self.dip_common(&card.card);
        let relays = if relays.is_empty() { common.clone() } else { relays };
        if relays.is_empty() || relays.iter().any(|r| !common.contains(r)) {
            return Err(refused(DiplomacyRefusal::NoCommonRelay));
        }
        let name = name.or_else(|| old.as_ref().map(|c| c.name.clone())).ok_or(refused(DiplomacyRefusal::NameNeeded))?;
        // their order means nothing
        let set = |r: &[String]| r.iter().cloned().collect::<BTreeSet<_>>();
        let op = match old {
            Some(c) if set(&c.relays) == set(&relays) && c.name == name && c.pk == pk => return Err(refused(DiplomacyRefusal::NoChange)),
            Some(c) => Contact { rev: next(c.rev)?, pk, name, relays, ..c },
            None => {
                let dry = || MoltError::Engine("no random numbers".into());
                let (peer, nonce) = (super::drive::random().ok_or_else(dry)?, super::drive::random().ok_or_else(dry)?);
                Contact { peer: hex::encode(&peer[..8]), rev: 1, pk, name, nonce: hex::encode(*nonce), relays }
            }
        };
        self.dip_propose(DiplomacyOp::Contact(op))
    }

    /// [`molt_core::Command::DiplomacyLimit`].
    pub(crate) fn cmd_diplomacy_limit(&mut self, peer: String, bytes: u32) -> Result<Reply, MoltError> {
        self.dip_ready_key()?;
        let o = self.dip_store()?;
        let g = self.dip_group();
        let c = g.contacts.iter().map(|(_, c)| c).find(|c| c.peer == peer).ok_or(refused(DiplomacyRefusal::Void(VoidReason::UnknownContact)))?;
        if self.dip_relinks(o, c) {
            return Err(refused(self.dip_relink_refusal()));
        }
        if !self.dip_open(o, c) {
            return Err(refused(DiplomacyRefusal::NotActive));
        }
        let [ours, theirs] = self.dip_terms(o, c);
        let was = agreed_limit(ours, theirs);
        // one that is not agreed may be voted on again
        if was == bytes && ours.map_or(true, |t| t.bytes == bytes) {
            return Err(refused(DiplomacyRefusal::NoChange));
        }
        let (rev, saw) = (next(ours.map_or(0, |t| t.rev))?, theirs.map_or(0, |t| t.rev));
        self.dip_propose(DiplomacyOp::Limit(Limit { peer, rev, bytes, was, saw }))
    }

    /// [`molt_core::Command::DiplomacyProfile`].
    pub(crate) fn cmd_diplomacy_profile(&mut self, name: String, desc: String, logo: Option<bool>) -> Result<Reply, MoltError> {
        self.dip_require()?;
        let cur = profile_of(&self.chain.diplomacy.group);
        let logo = logo.unwrap_or_else(|| cur.as_ref().is_some_and(|c| c.logo));
        if cur.as_ref().is_some_and(|c| c.name == name && c.desc == desc && c.logo == logo) {
            return Err(refused(DiplomacyRefusal::NoChange));
        }
        let rev = next(cur.map_or(0, |c| c.rev))?;
        self.dip_propose(DiplomacyOp::Profile(Profile { rev, name, desc, logo }))
    }

    /// [`molt_core::Command::DiplomacyMode`].
    pub(crate) fn cmd_diplomacy_mode(&mut self, value: ModeValue) -> Result<Reply, MoltError> {
        self.dip_require()?;
        let cur = self.diplomacy_mode();
        if cur.value == value {
            return Err(refused(DiplomacyRefusal::NoChange));
        }
        let rev = next(cur.rev)?;
        let off_rev = if value == ModeValue::Off { rev } else { cur.off_rev };
        self.dip_propose(DiplomacyOp::Mode(Mode { rev, value, off_rev }))
    }

    /// [`molt_core::Command::DiplomacyKeyInit`].
    pub(crate) fn cmd_diplomacy_key_init(&mut self, reason: KeyReason) -> Result<Reply, MoltError> {
        self.dip_require()?;
        let gen = next(key_of(&self.chain.diplomacy.group).map_or(0, |k| k.gen))?;
        self.dip_propose(DiplomacyOp::KeyInit(KeyInit { gen, reason }))
    }
}

/// Whether a decision may leave.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Gate {
    Due,
    /// Its block at this height is not final.
    Wait(u64),
    Gone,
}

fn outside(c: &Card, withheld: bool) -> Outside {
    let shown = |t: &String| if withheld { String::new() } else { t.clone() };
    Outside { untrusted: true, name: shown(&c.name), desc: shown(&c.desc) }
}
