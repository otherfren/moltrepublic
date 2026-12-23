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
    ContactState, ContactView, ContactsView, DiplomacyOp, DiplomacyRefusal, DraftView, KeyInit, KeyReason, Mode,
    ModeValue, Outside, Profile, Said, Statement, VoidReason, LINK_PREFIX, RELAYS_MAX, RELAY_LEN_MAX,
};
use molt_core::ext_store::{invite_root, Arrival, DipRecord, Inbound, Invite, MemberSecret};
use molt_core::{MoltError, Reply, Surface};
use molt_net::dip_frames::SignKind;
use molt_storage::{identity_sign, identity_verify};
use zeroize::Zeroizing;

use super::book::{arrivals, arrived, inbound, invite, own, Diplomacy};
use super::inbox_key::{self, held};
use super::sign;
use crate::chain::finality::AppliedAt;
use crate::ext_store::shelf::hash_of;
use crate::ext_store::{NotPut, Open};
use crate::State;

/// How long a link works.
pub(super) const INVITE_SECS: u64 = 30 * 86_400;
const LINK_MAX: usize = 4_096;
const TOKEN_LEN: usize = 32;
const SIG_LEN: usize = 64;
/// The card's number counts these, so that it grows with every new text and
/// one that failed to get its signatures blocks no later one.
const CARD_SLOT_SECS: u64 = 600;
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
    /// It named our nonce.
    pub(super) active: bool,
}

/// Every partner's card held, with its key.
pub(super) fn cards(o: &Open<Diplomacy>) -> impl Iterator<Item = (String, Signed)> + '_ {
    o.shelf.roots().filter_map(|(_, e)| {
        let (i, s) = inbound(e)?;
        let Said::Card(card) = s.said() else { return None };
        let signed = Signed { digest: s.digest(), card: card.clone(), stmt: i.stmt.clone(), sig: i.sig.clone() };
        Some((s.from().to_string(), signed))
    })
}

/// The newest card of `pk`.
pub(super) fn card_of(o: &Open<Diplomacy>, pk: &str) -> Option<Signed> {
    cards(o).filter(|(from, _)| from == pk).map(|(_, c)| c).max_by_key(|c| c.card.rev)
}

/// Whether a card of `pk` came by the link of this root.
pub(super) fn came_by(o: &Open<Diplomacy>, pk: &str, root: &str) -> bool {
    o.shelf.roots().any(|(_, e)| {
        inbound(e).is_some_and(|(_, s)| s.from() == pk && matches!(s.said(), Said::Card(_)))
            && arrivals(e).any(|a| a.invite.as_deref() == Some(root))
    })
}

pub(super) fn link_of(o: &Open<Diplomacy>, c: &Contact) -> Link {
    let mut best: Option<(bool, u64, String)> = None;
    for (_, e) in o.shelf.roots() {
        let Some((_, s)) = inbound(e).filter(|(_, s)| s.from() == c.pk) else { continue };
        let Said::Confirm { nonce, peer_nonce, .. } = s.said() else { continue };
        // one that names another nonce belongs to an earlier connection
        if peer_nonce.as_ref().is_some_and(|n| *n != c.nonce) {
            continue;
        }
        best = best.max(Some((peer_nonce.is_some(), arrived(e), nonce.clone())));
    }
    best.map(|(active, _, nonce)| Link { peer_nonce: Some(nonce), active }).unwrap_or_default()
}

/// The token of the link by which we got to know `pk`.
pub(super) fn token_to(o: &Open<Diplomacy>, pk: &str) -> Option<MemberSecret> {
    let theirs = o.shelf.roots().filter_map(|(id, e)| Some((hex::encode(id), invite(e)?))).filter(|(_, i)| i.card.is_some());
    theirs.filter(|(root, _)| came_by(o, pk, root)).max_by_key(|(_, i)| i.at).map(|(_, i)| i.token.clone())
}

fn refused(r: DiplomacyRefusal) -> MoltError {
    MoltError::Diplomacy(r)
}

fn not_put(e: NotPut, refusal: DiplomacyRefusal) -> MoltError {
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
fn named(kind: SignKind, s: &Statement) -> sign::Statement {
    sign::Statement { kind, reference: hash_of(&s.reference()) }
}

impl State {
    /// The contacts that have not ended, with their blocks' proposals.
    pub(super) fn dip_contacts(&self) -> Vec<(u64, Contact)> {
        let group = &self.chain.diplomacy.group;
        let of = |p: &serde_json::Value| match serde_json::from_value(p.clone()) {
            Ok(DiplomacyOp::Contact(c)) => Some(c),
            _ => None,
        };
        let is = |p: &serde_json::Value| p.get("op").and_then(serde_json::Value::as_str) == Some("contact");
        let all = group.iter().filter(|(_, p)| is(p)).filter_map(|(id, p)| Some((*id, of(p)?)));
        all.filter(|(_, c)| separation_of(group, &c.peer).is_none()).collect()
    }

    /// Every DAO key of ours on the chain.
    pub(super) fn dip_own_keys(&self) -> Vec<String> {
        let set = |p: &serde_json::Value| match serde_json::from_value(p.clone()) {
            Ok(DiplomacyOp::KeySet(k)) => Some(k.key().to_string()),
            _ => None,
        };
        let is = |p: &serde_json::Value| p.get("op").and_then(serde_json::Value::as_str) == Some("key_set");
        self.chain.diplomacy.group.iter().filter(|(_, p)| is(p)).filter_map(|(_, p)| set(p)).collect()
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
        let key = self.dao.key().map(|(_, k)| k.to_string());
        o.shelf.roots().filter_map(move |(_, e)| {
            let (d, s) = own(e).filter(|(d, _)| Some(&d.key) == key.as_ref())?;
            let Said::Card(card) = s.said() else { return None };
            Some(Signed { digest: s.digest(), card: card.clone(), stmt: d.stmt.clone(), sig: d.sig.clone() })
        })
    }

    /// The newest card of ours that is signed and has not ended.
    pub(super) fn dip_own_card(&self, o: &Open<Diplomacy>, now: u64) -> Option<Signed> {
        self.dip_own_cards(o).filter(|c| now < c.card.inbox_not_after).max_by_key(|c| c.card.rev)
    }

    /// Whether a new card is to be signed: the signed one says something
    /// else than the chain and the store do.
    fn dip_card_due(&self, o: &Open<Diplomacy>, now: u64) -> bool {
        let Some(signed) = self.dip_own_card(o, now) else { return true };
        let Some(s) = self.dip_card(o, signed.card.rev, now) else { return false };
        let Said::Card(want) = s.said() else { return false };
        let of_epoch = held(o).into_iter().filter(|k| k.epoch == signed.card.inbox_epoch);
        let known = of_epoch.filter_map(inbox_key::public).any(|pk| pk == signed.card.inbox_pk);
        !known || Card { inbox_pk: signed.card.inbox_pk.clone(), ..want.clone() } != signed.card
    }

    /// Our confirm for `c` as it stands.
    pub(super) fn dip_confirm(&self, o: &Open<Diplomacy>, c: &Contact, now: u64) -> Option<Statement> {
        let (_, key) = self.dao.key()?;
        let card = self.dip_own_card(o, now)?.digest;
        let peer_nonce = link_of(o, c).peer_nonce;
        let conn = peer_nonce.as_ref().map(|n| connection(&c.nonce, n));
        let said = Said::Confirm { nonce: c.nonce.clone(), peer_nonce, card };
        Statement::new(key, Some(&c.pk), conn.as_deref(), said).ok()
    }

    /// Nothing of the DAO is signed or sent now.
    pub(super) fn dip_silent(&self) -> bool {
        let caught_up = self.dip.ext.open.as_ref().is_some_and(|o| o.shelf.meta.synced);
        let given_up = is_compromised(&self.chain.diplomacy.group);
        self.diplomacy_mode().value != ModeValue::On || given_up || self.branch_abandoned() || !caught_up
    }

    /// What the DAO has to sign now.
    pub(super) fn dip_wants(&self, now: u64) -> Vec<sign::Statement> {
        let Some(o) = self.dip.ext.open.as_ref().filter(|_| !self.dip_silent()) else { return Vec::new() };
        let mut out = Vec::new();
        if self.dip_card_due(o, now) {
            let slot = u32::try_from(now / CARD_SLOT_SECS).ok();
            out.extend(slot.and_then(|rev| self.dip_card(o, rev, now)).map(|s| named(SignKind::Card, &s)));
        }
        for (id, c) in self.dip_contacts() {
            if self.dip_gate(id) != Gate::Due {
                continue;
            }
            let Some(s) = self.dip_confirm(o, &c, now) else { continue };
            if o.shelf.root(&hash_of(&s.reference())).and_then(own).is_none() {
                out.push(named(SignKind::Confirm, &s));
            }
        }
        out
    }

    /// The statement's bytes, built from this seat's chain and store alone.
    /// `None`: the DAO does not say it, or not now.
    pub(super) fn dip_truth(&self, st: &sign::Statement, now: u64) -> Option<Vec<u8>> {
        let o = self.dip.ext.open.as_ref().filter(|_| !self.dip_silent())?;
        let fits = |s: &Statement| hash_of(&s.reference()) == st.reference;
        let said = match st.kind {
            SignKind::Card => {
                let slot = u32::try_from(now / CARD_SLOT_SECS).ok()?;
                [slot, slot.saturating_sub(1), slot.saturating_add(1)].into_iter().find_map(|rev| self.dip_card(o, rev, now).filter(fits))
            }
            SignKind::Confirm => {
                let due = self.dip_contacts().into_iter().filter(|(id, _)| self.dip_gate(*id) == Gate::Due);
                due.filter_map(|(_, c)| self.dip_confirm(o, &c, now)).find(fits)
            }
            _ => None,
        };
        said.map(|s| s.to_bytes())
    }

    // --- the gate -----------------------------------------------------------

    /// Whether the partner may hear of the decision `id`.
    pub(super) fn dip_gate(&self, id: u64) -> Gate {
        match self.applied_at(id) {
            AppliedAt::Absent => Gate::Gone,
            AppliedAt::BelowAnchor => Gate::Due,
            AppliedAt::Held(h) if self.is_final(h) || self.dip.post.stood(id, &self.dip_block(h)) => Gate::Due,
            AppliedAt::Held(h) => Gate::Wait(h),
        }
    }

    /// `(proposal, height)` of each contact whose block is not final yet.
    pub(crate) fn dip_waiting(&self) -> Vec<(u64, u64)> {
        if self.diplomacy_mode().value != ModeValue::On {
            return Vec::new();
        }
        let wait = |id| if let Gate::Wait(h) = self.dip_gate(id) { Some((id, h)) } else { None };
        self.dip_contacts().into_iter().filter_map(|(id, _)| wait(id)).collect()
    }

    /// An active partner still knows us by the key before the one of `gen`.
    pub(super) fn dip_owes_handover(&self, gen: u32) -> bool {
        let Some(o) = self.dip.ext.open.as_ref().filter(|o| o.shelf.meta.synced) else { return true };
        let Some(set) = super::drive::key_set_of(&self.chain.diplomacy.group, gen) else { return true };
        let key = set.key();
        let told = |c: &Contact| {
            let names = |s: Statement| s.from() == c.pk && s.to() == Some(key) && matches!(s.said(), Said::Confirm { .. });
            o.shelf.roots().filter_map(|(_, e)| inbound(e)).any(|(_, s)| names(s))
        };
        self.dip_contacts().iter().any(|(_, c)| link_of(o, c).active && !told(c))
    }

    pub(super) fn dip_block(&self, height: u64) -> String {
        self.chain.blocks.iter().find(|b| b.height == height).map(|b| self.block_id_of(b)).unwrap_or_default()
    }

    // --- commands -----------------------------------------------------------

    fn dip_require(&self) -> Result<(), MoltError> {
        if self.diplomacy_enabled() {
            return Ok(());
        }
        Err(MoltError::FeatureDisabled(Surface::Diplomacy.as_str()))
    }

    fn dip_propose(&mut self, op: DiplomacyOp) -> Result<Reply, MoltError> {
        let payload = serde_json::to_value(op).map_err(|e| MoltError::Engine(e.to_string()))?;
        self.propose_payload(Surface::Diplomacy, payload)
    }

    fn dip_store(&self) -> Result<&Open<Diplomacy>, MoltError> {
        let o = self.dip.ext.open.as_ref().filter(|o| o.shelf.meta.synced);
        o.map(|o| &**o).ok_or(refused(DiplomacyRefusal::StoreBehind))
    }

    /// The DAO's key, for a command that needs it.
    fn dip_ready_key(&self) -> Result<String, MoltError> {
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
        let live = self.dip_contacts();
        let mut drafts = Vec::new();
        if let (Some(o), Some(key)) = (o, &key) {
            for (pk, c) in cards(o).filter(|(pk, _)| !live.iter().any(|(_, c)| c.pk == *pk)) {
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
                } else if o.is_some_and(|o| link_of(o, &c).active) {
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
        let links = o.map_or(0, |o| o.shelf.roots().filter(|(_, e)| invite(e).is_some_and(|i| i.card.is_none())).count());
        let card = o.is_some_and(|o| self.dip_own_card(o, now).is_some());
        let mode = self.diplomacy_mode().value;
        Ok(Reply::DiplomacyContacts(Box::new(ContactsView { mode, key, card, links, drafts, contacts })))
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
        if self.dip_own_keys().iter().any(|k| k == s.from()) {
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
