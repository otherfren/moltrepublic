// SPDX-License-Identifier: GPL-3.0-or-later

//! Contacts (`docs/12_dao_chat.md`): the DAO's card, invitation links, and
//! how a connection stands. A connection is active once both DAOs voted: our
//! block, and the partner's confirm that names our nonce.
//!
//! The card and each confirm follow from the chain and the store, so any seat
//! writes the same bytes and signs nothing it is handed.

use std::collections::BTreeSet;

use base64::Engine as _;
use molt_core::diplomacy::{
    connection, contact_of, fingerprint, is_compromised, key_of, profile_of, same_fingerprint, separation_of, Card, Contact,
    ContactState, ContactView, ContactsView, DiplomacyOp, DiplomacyRefusal, DraftView, History, KeyInit, KeyReason, Message,
    Mode, ModeValue, Outside, Profile, Said, Statement, VoidReason, LINK_PREFIX, RELAYS_MAX, RELAY_LEN_MAX,
};
use molt_core::ext_store::{invite_root, Arrival, DipRecord, Inbound, Invite, MemberSecret, Side};
use molt_core::{MoltError, Reply, Surface};
use molt_net::dip_frames::{Hash, SignKind};
use molt_storage::{identity_sign, identity_verify};
use zeroize::Zeroizing;

use super::book::{arrivals, content, inbound, invite, own, receipt, Diplomacy};
use super::group::{Decided, Group, Party};
use super::inbox_key::{self, held};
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

/// A card with its signature.
pub(super) struct Signed {
    pub(super) digest: String,
    pub(super) card: Card,
    /// The statement, hex.
    pub(super) stmt: String,
    pub(super) sig: String,
}

/// What came from the partner of a contact.
#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct Link {
    /// Its nonce, once it told us.
    pub(super) peer_nonce: Option<String>,
    /// The nonce our own confirm named. From then on the connection is this
    /// one: another nonce is another connection, which needs our vote.
    pub(super) pinned: Option<String>,
    /// Its newest confirm names our nonce.
    pub(super) active: bool,
}

/// The number of a card or confirm.
pub(super) fn rev_of(s: &Statement) -> u32 {
    match s.said() {
        Said::Card(Card { rev, .. }) | Said::Confirm { rev, .. } => *rev,
        _ => 0,
    }
}

fn signed_card(o: &Open<Diplomacy>, root: &Hash) -> Option<Signed> {
    let (t, e) = (o.shelf.index().told(root)?, o.shelf.root(root)?);
    let Said::Card(card) = t.said.said() else { return None };
    let (stmt, sig) = own(e).map(|d| (&d.stmt, &d.sig)).or_else(|| inbound(e).map(|i| (&i.stmt, &i.sig)))?;
    Some(Signed { digest: t.digest.clone(), card: card.clone(), stmt: stmt.clone(), sig: sig.clone() })
}

/// Every partner's newest card, with its key.
pub(super) fn cards(o: &Open<Diplomacy>) -> impl Iterator<Item = (String, Signed)> + '_ {
    o.shelf.index().carded().filter_map(|pk| Some((pk.clone(), card_of(o, pk)?)))
}

/// The newest card of `pk`.
pub(super) fn card_of(o: &Open<Diplomacy>, pk: &str) -> Option<Signed> {
    signed_card(o, o.shelf.index().cards_of(pk).next_back()?)
}

/// Whether a card of `pk` came by the link of this root.
pub(super) fn came_by(o: &Open<Diplomacy>, pk: &str, root: &str) -> bool {
    let cards = o.shelf.index().cards_of(pk).filter_map(|id| o.shelf.root(id));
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

pub(super) fn refused(r: DiplomacyRefusal) -> MoltError {
    MoltError::Diplomacy(r)
}

pub(super) fn not_put(e: NotPut, refusal: DiplomacyRefusal) -> MoltError {
    refused(match e {
        NotPut::Refused(_) => refusal,
        NotPut::Full(_) => DiplomacyRefusal::Full,
        NotPut::Disk => DiplomacyRefusal::NotWritten,
        NotPut::Incomplete | NotPut::NotOpen => DiplomacyRefusal::StoreBehind,
    })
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
    let signed = Signed { digest: s.digest(), card: card.clone(), stmt: hex::encode(stmt), sig };
    identity_verify(s.from(), stmt, &signed.sig).then_some((s, signed, MemberSecret(hex::encode(token))))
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
        let g = self.dip_group();
        let own = g.own_keys.iter().flat_map(|key| ix.own_confirms_of(key, &c.pk).rev().filter_map(|id| ix.own(id)));
        let pinned = own.into_iter().find_map(|t| match t.said.said() {
            Said::Confirm { nonce, peer_nonce, .. } if *nonce == c.nonce => peer_nonce.clone(),
            _ => None,
        });
        // the store keeps the newest that is about this connection
        let newest = ix.confirms_of(&c.pk).rev().filter_map(|id| ix.inbound(id)).find_map(|t| match t.said.said() {
            Said::Confirm { nonce, peer_nonce, .. } => {
                let ours = peer_nonce.as_ref().map_or(true, |n| *n == c.nonce) && pinned.as_ref().map_or(true, |n| n == nonce);
                ours.then(|| (nonce.clone(), peer_nonce.is_some()))
            }
            _ => None,
        });
        Link {
            active: newest.as_ref().is_some_and(|(_, named)| *named),
            peer_nonce: pinned.clone().or(newest.map(|(nonce, _)| nonce)),
            pinned,
        }
    }

    /// The partner's notice for this connection is here.
    pub(super) fn dip_ended_by_partner(&self, o: &Open<Diplomacy>, c: &Contact) -> bool {
        let ix = o.shelf.index();
        let mut notices = ix.separates_of(&c.pk).filter_map(|id| ix.inbound(id)).peekable();
        if notices.peek().is_none() {
            return false;
        }
        let conn = self.dip_link(o, c).peer_nonce.map(|n| connection(&c.nonce, &n));
        conn.is_some_and(|conn| notices.any(|t| t.said.conn() == Some(conn.as_str())))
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
        let secret = held(o).into_iter().find(|k| k.epoch == epoch)?;
        let card = Card {
            rev,
            name: profile.name,
            desc: profile.desc,
            logo: None,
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

    /// Whether a new card is to be signed: the signed one says something
    /// else than the chain and the store do.
    fn dip_card_due(&self, o: &Open<Diplomacy>, now: u64) -> bool {
        let Some(signed) = self.dip_own_card(o, now) else { return true };
        let Some(s) = self.dip_card(o, signed.card.rev, now) else { return false };
        let Said::Card(want) = s.said() else { return false };
        let of_epoch = held(o).into_iter().filter(|k| k.epoch == signed.card.inbox_epoch);
        let known = of_epoch.filter_map(inbox_key::public).any(|pk| pk == signed.card.inbox_pk);
        let want = Card { inbox_pk: signed.card.inbox_pk.clone(), ..want.clone() };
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
        let Some((_, key)) = self.dao.key() else { return Vec::new() };
        let Some(card) = self.dip_own_card(o, now).map(|c| c.digest) else { return Vec::new() };
        let peer_nonce = self.dip_link(o, c).peer_nonce;
        let ix = o.shelf.index();
        let last = ix.own_confirms_of(key, &c.pk).next_back().and_then(|r| ix.own(r)).map(|t| &t.said);
        let same = last.filter(|s| {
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
            Statement::new(key, Some(&c.pk), conn.as_deref(), said).ok()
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
        let (_, key) = self.dao.key()?;
        let e = o.shelf.root(&hash_of(&m.id))?;
        let cd = e.life.cd.clone()?;
        content(e).filter(|p| p.peer == m.peer && p.derived_version_of(&self.republic_id(), &cd) == m.version)?;
        let theirs = self.dip_link(o, c).peer_nonce?;
        let said = Said::Message { id: m.id.clone(), reply_to: m.reply_to.clone(), content: cd };
        Statement::new(key, Some(&c.pk), Some(&connection(&c.nonce, &theirs)), said).ok()
    }

    /// The notice that `c` has ended. A partner that never said its nonce has
    /// no connection to end.
    pub(super) fn dip_notice(&self, o: &Open<Diplomacy>, c: &Contact) -> Option<Statement> {
        let (_, key) = self.dao.key()?;
        let theirs = self.dip_link(o, c).peer_nonce?;
        Statement::new(key, Some(&c.pk), Some(&connection(&c.nonce, &theirs)), Said::Separate).ok()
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
        if self.dip_link(o, &e.contact).peer_nonce.is_none() {
            return false;
        }
        let notice = self.dip_notice(o, &e.contact).and_then(|s| o.shelf.root(&hash_of(&s.reference())));
        notice.map_or(true, |e| now < e.life.since.saturating_add(LINGER_SECS))
    }

    /// Nothing at all is signed or sent: no key, no store, or a branch left.
    pub(super) fn dip_mute(&self) -> bool {
        let caught_up = self.dip.ext.open.as_ref().is_some_and(|o| o.shelf.meta.synced);
        is_compromised(&self.chain.diplomacy.group) || self.branch_abandoned() || !caught_up
    }

    /// Nothing of what a pause holds up is signed or sent.
    pub(super) fn dip_silent(&self) -> bool {
        self.diplomacy_mode().value != ModeValue::On || self.dip_mute()
    }

    /// Whether a message may go to `c`: both decided and nobody took it back.
    pub(super) fn dip_open(&self, o: &Open<Diplomacy>, c: &Contact) -> bool {
        self.dip_link(o, c).active && !self.dip_ended_by_partner(o, c)
    }

    /// The receipt for a partner's statement: of a partner that may hear of
    /// us, and only for what is on this seat's own disk.
    fn dip_receipt(&self, o: &Open<Diplomacy>, root: &Hash, now: u64) -> Option<Statement> {
        let t = o.shelf.index().inbound(root)?;
        let notice = matches!(t.said.said(), Said::Separate);
        if !notice && self.diplomacy_mode().value == ModeValue::Off || t.said.to() != self.dao.key().map(|(_, k)| k) {
            return None;
        }
        let g = self.dip_group();
        g.parties().filter(|p| p.contact().pk == t.said.from()).find(|p| match p {
            Party::Live(id, _) => self.dip_gate(*id) == Gate::Due,
            Party::Ended(_) => self.dip_lingers(o, *p, now),
        })?;
        o.shelf.root(root)?.records().all(|h| o.shelf.on_disk(&h.hash) || matches!(h.rec, DipRecord::Mark(_))).then(|| t.said.receipt())?
    }

    /// What the DAO has to sign now. Few of a kind at once: one that finds no
    /// signers must not keep another kind from them.
    pub(super) fn dip_wants(&self, now: u64) -> Vec<sign::Statement> {
        let Some(o) = self.dip.ext.open.as_ref().filter(|_| !self.dip_mute()) else { return Vec::new() };
        let g = self.dip_group();
        let mut out = Vec::new();
        let missing = |s: &Statement| o.shelf.root(&hash_of(&s.reference())).is_none();
        let ended = g.ended.iter().filter(|e| self.dip_gate(e.id) == Gate::Due);
        let notices = ended.filter_map(|e| self.dip_notice(o, &e.contact)).filter(|s| missing(s));
        out.extend(notices.take(WANTS_OF_KIND).map(|s| named(SignKind::Separate, &s)));
        let receipts = o.shelf.index().owed.iter().filter_map(|root| self.dip_receipt(o, root, now));
        out.extend(receipts.take(WANTS_OF_KIND).map(|s| named(SignKind::Receipt, &s)));
        if self.diplomacy_mode().value != ModeValue::On {
            return out;
        }
        if self.dip_card_due(o, now) {
            let slot = u32::try_from(now / CARD_SLOT_SECS).ok();
            out.extend(slot.and_then(|rev| self.dip_card(o, rev, now)).map(|s| named(SignKind::Card, &s)));
        }
        let due = g.contacts.iter().filter(|(id, _)| self.dip_gate(*id) == Gate::Due);
        let confirms = due.filter_map(|(_, c)| self.dip_confirm(o, c, now)).filter(|s| missing(s));
        out.extend(confirms.take(WANTS_OF_KIND).map(|s| named(SignKind::Confirm, &s)));
        let unsigned = g.messages.iter().filter(|d| !d.cancelled && o.shelf.index().own_message(&d.message.id).is_none());
        let messages = unsigned.filter_map(|d| self.dip_message_due(o, &g, d));
        out.extend(messages.take(WANTS_OF_KIND).map(|s| named(SignKind::Message, &s)));
        out
    }

    /// The message, if the partner may have it now.
    pub(super) fn dip_message_due(&self, o: &Open<Diplomacy>, g: &Group, d: &Decided) -> Option<Statement> {
        let (_, c) = g.contacts.iter().find(|(_, c)| c.peer == d.message.peer)?;
        if d.cancelled || self.dip_gate(d.id) != Gate::Due || !self.dip_open(o, c) {
            return None;
        }
        self.dip_message(o, c, &d.message)
    }

    /// The statement's bytes, built from this seat's chain and store alone.
    /// `None`: the DAO does not say it, or not now.
    pub(super) fn dip_truth(&self, st: &sign::Statement, now: u64) -> Option<Vec<u8>> {
        let o = self.dip.ext.open.as_ref().filter(|_| !self.dip_mute())?;
        let on = self.diplomacy_mode().value == ModeValue::On;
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
    /// messages, and which of them end a connection.
    pub(super) fn dip_decisions(&self) -> Vec<(u64, bool)> {
        let g = self.dip_group();
        let done = |id: &str| self.dip.ext.open.as_ref().is_some_and(|o| is_delivered(o, id));
        let messages = g.messages.iter().filter(|d| !d.cancelled && !done(&d.message.id)).map(|d| (d.id, false));
        let ends = g.ended.iter().map(|e| (e.id, true));
        g.contacts.iter().map(|(id, _)| (*id, false)).chain(ends).chain(messages).collect()
    }

    /// `(proposal, height)` of each decision whose block is not final yet and
    /// that has not stood for ten minutes.
    pub(crate) fn dip_waiting(&self) -> Vec<(u64, u64)> {
        let on = self.diplomacy_mode().value == ModeValue::On;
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

    /// An active partner still knows us by the key before the one of `gen`.
    pub(super) fn dip_owes_handover(&self, gen: u32) -> bool {
        let Some(o) = self.dip.ext.open.as_ref().filter(|o| o.shelf.meta.synced) else { return true };
        let Some(set) = super::drive::key_set_of(&self.chain.diplomacy.group, gen) else { return true };
        let (key, ix) = (set.key(), o.shelf.index());
        let told = |c: &Contact| ix.confirms_of(&c.pk).filter_map(|id| ix.inbound(id)).any(|t| t.said.to() == Some(key));
        self.dip_group().contacts.iter().any(|(_, c)| self.dip_link(o, c).active && !told(c))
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

    fn dip_draft(&self, o: &Open<Diplomacy>, key: &str, pk: &str, c: &Signed) -> DraftView {
        DraftView {
            draft: c.digest.clone(),
            imported: token_to(o, pk).is_some(),
            fingerprint: fingerprint(key, pk),
            common: self.dip_common(&c.card),
            external: outside(&c.card),
        }
    }

    /// [`molt_core::Command::DiplomacyContacts`].
    pub(crate) fn cmd_diplomacy_contacts(&self) -> Result<Reply, MoltError> {
        self.dip_require()?;
        let now = self.presence_now();
        let key = self.dao.key().map(|(_, k)| k.to_string());
        let o = self.dip.ext.open.as_ref();
        let group = &self.chain.diplomacy.group;
        let g = self.dip_group();
        // the card of one we ended stays until it knows
        let linked = |pk: &str| o.is_some_and(|o| o.shelf.index().links.iter().chain(&o.shelf.index().taken).any(|r| came_by(o, pk, &hex::encode(r))));
        let known = |pk: &str| g.live(pk).is_some() || g.ended.iter().any(|e| e.contact.pk == pk) && !linked(pk);
        let mut drafts = Vec::new();
        if let (Some(o), Some(key)) = (o, &key) {
            for (pk, c) in cards(o).filter(|(pk, _)| !known(pk)) {
                drafts.push(self.dip_draft(o, key, &pk, &c));
            }
        }
        let peers = group.iter().filter(|(_, p)| p.get("op").and_then(serde_json::Value::as_str) == Some("contact"));
        let peers = peers.filter_map(|(id, p)| Some((*id, contact_of(group, p.get("peer")?.as_str()?)?)));
        let contacts = peers
            .map(|(id, c)| ContactView {
                state: if separation_of(group, &c.peer).is_some() {
                    ContactState::Separated
                } else if self.dip_gate(id) != Gate::Due {
                    ContactState::Settling
                } else if o.is_some_and(|o| self.dip_ended_by_partner(o, &c)) {
                    ContactState::EndedByPartner
                } else if o.is_some_and(|o| self.dip_link(o, &c).active) {
                    ContactState::Active
                } else {
                    ContactState::WaitingPartner
                },
                fingerprint: key.as_ref().map(|k| fingerprint(k, &c.pk)).unwrap_or_default(),
                external: o.and_then(|o| card_of(o, &c.pk)).map(|c| outside(&c.card)),
                peer: c.peer,
                name: c.name,
                relays: c.relays,
            })
            .collect();
        let links = o.map_or(0, |o| o.shelf.index().links.len());
        let card = o.is_some_and(|o| self.dip_own_card(o, now).is_some());
        let mode = self.diplomacy_mode().value;
        Ok(Reply::DiplomacyContacts(Box::new(ContactsView { mode, key, key_trouble: self.dao_key_trouble(), card, links, drafts, contacts })))
    }

    fn dip_invite(&self, token: MemberSecret, card: Option<String>, now: u64) -> Result<Invite, MoltError> {
        let sk = self.identity_sk.as_ref().ok_or(refused(DiplomacyRefusal::StoreBehind))?;
        let mut i = Invite { token, card, by: self.member(), at: now, sig: String::new() };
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
        self.ext_put::<Diplomacy>(vec![DipRecord::Invite(i)]).map_err(|e| not_put(e, DiplomacyRefusal::Full))?;
        tracing::info!("diplomacy_link=made");
        Ok(Reply::DiplomacyLink { link })
    }

    /// [`molt_core::Command::DiplomacyLinkImport`].
    pub(crate) fn cmd_diplomacy_link_import(&mut self, link: &MemberSecret) -> Result<Reply, MoltError> {
        let key = self.dip_ready_key()?;
        self.dip_store()?;
        let now = self.presence_now();
        let bad = || refused(DiplomacyRefusal::BadLink);
        let (s, card, token) = read_link(&link.0).ok_or_else(bad)?;
        if self.dip_group().own_keys.contains(s.from()) {
            return Err(refused(DiplomacyRefusal::OwnLink));
        }
        if self.dip_contacts().iter().any(|(_, c)| c.pk == s.from()) {
            return Err(refused(DiplomacyRefusal::Void(VoidReason::KeyTaken)));
        }
        let i = self.dip_invite(token, Some(card.digest.clone()), now)?;
        let root = invite_root(&i.token);
        let arrival = self.dip_arrival(card.digest.clone(), Some(root), now).ok_or_else(bad)?;
        let inbound = Inbound { stmt: card.stmt.clone(), sig: card.sig.clone(), new_sig: None, text: None, json: None };
        let records = vec![DipRecord::Invite(i), DipRecord::Inbound(inbound), DipRecord::Arrival(arrival)];
        self.ext_put::<Diplomacy>(records).map_err(|e| not_put(e, DiplomacyRefusal::BadLink))?;
        tracing::info!(card = %&card.digest[..8], "diplomacy_link=imported");
        Ok(Reply::DiplomacyDraft(Box::new(self.dip_draft(self.dip_store()?, &key, s.from(), &card))))
    }

    /// [`molt_core::Command::DiplomacyContactPropose`].
    pub(crate) fn cmd_diplomacy_contact_propose(
        &mut self,
        draft: &str,
        typed: &str,
        relays: Vec<String>,
    ) -> Result<Reply, MoltError> {
        let key = self.dip_ready_key()?;
        let o = self.dip_store()?;
        let old = self.dip_contacts().into_iter().map(|(_, c)| c).find(|c| c.peer == draft);
        let found = match &old {
            Some(c) => card_of(o, &c.pk).map(|s| (c.pk.clone(), s)),
            None => cards(o).find(|(_, s)| s.digest == draft),
        };
        let (pk, card) = found.ok_or(refused(DiplomacyRefusal::UnknownDraft))?;
        if !same_fingerprint(typed, &fingerprint(&key, &pk)) {
            return Err(refused(DiplomacyRefusal::Fingerprint));
        }
        let common = self.dip_common(&card.card);
        let relays = if relays.is_empty() { common.clone() } else { relays };
        if relays.is_empty() || relays.iter().any(|r| !common.contains(r)) {
            return Err(refused(DiplomacyRefusal::NoCommonRelay));
        }
        let name = card.card.name;
        let op = match old {
            Some(c) if c.relays == relays && c.name == name => return Err(refused(DiplomacyRefusal::NoChange)),
            Some(c) => Contact { rev: next(c.rev)?, name, relays, ..c },
            None => {
                let dry = || MoltError::Engine("no random numbers".into());
                let (peer, nonce) = (super::drive::random().ok_or_else(dry)?, super::drive::random().ok_or_else(dry)?);
                Contact { peer: hex::encode(&peer[..8]), rev: 1, pk, name, nonce: hex::encode(*nonce), relays }
            }
        };
        self.dip_propose(DiplomacyOp::Contact(op))
    }

    /// [`molt_core::Command::DiplomacyProfile`].
    pub(crate) fn cmd_diplomacy_profile(&mut self, name: String, desc: String) -> Result<Reply, MoltError> {
        self.dip_require()?;
        let cur = profile_of(&self.chain.diplomacy.group);
        if cur.as_ref().is_some_and(|c| c.name == name && c.desc == desc) {
            return Err(refused(DiplomacyRefusal::NoChange));
        }
        let rev = next(cur.map_or(0, |c| c.rev))?;
        self.dip_propose(DiplomacyOp::Profile(Profile { rev, name, desc, logo: false }))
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

fn outside(c: &Card) -> Outside {
    Outside { untrusted: true, name: c.name.clone(), desc: c.desc.clone() }
}
