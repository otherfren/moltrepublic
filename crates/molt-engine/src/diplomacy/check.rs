// SPDX-License-Identifier: GPL-3.0-or-later

//! The partners' part of the pre-check (`crate::check`): which texts are
//! theirs, and what goes with them. A partner writes messages, and its name
//! and description. The name we voted on counts as its words too: it is
//! mostly taken from its card.

use std::collections::{BTreeMap, BTreeSet};

use molt_core::check::{check_digest, partner_words_id, text_with_files, CheckItem, CheckState, Checked};
use molt_core::diplomacy::{CancelMessage, Card, Contact, DiplomacyOp, Limit, ModeValue, OutsideText, Purge, Said, Separate};
use molt_core::ext_store::{Book, DipRecord, ExtText};
use molt_core::wake::{PartnerNews, WakeAction};
use molt_core::{ProposalRecord, ProposalState, Reply, Surface};
use molt_net::ext_frames::Hash;
use serde_json::Value;

use super::book::{content, inbound_hash, Diplomacy};
use super::contact::{card_of, cards, signed_card};
use super::group::Party;
use crate::check::held::{HeldTexts, Owners};
use crate::check::{Caller, Open as OpenText, TextId, ABOUT_DEPTH};
use crate::ext_store::files::outside_ids;
use crate::ext_store::shelf::hash_of;
use crate::ext_store::Open;
use crate::State;

/// The client of the DAOs that are no contacts, all of them together.
const NEWCOMERS: &str = "p-new";

/// The client a contact is to the checker.
pub(crate) fn client(peer: &str) -> String {
    format!("p-{peer}")
}

/// Whether `client` is a partner, not an API key: those are hex.
pub(crate) fn is_partner(client: &str) -> bool {
    client.starts_with("p-")
}

/// What a partner is called, by itself or by us; of a card also the relays,
/// which are its own text too.
#[derive(Clone)]
struct Words {
    pk: String,
    name: String,
    desc: String,
    relays: Vec<String>,
}

impl Words {
    fn of_card(pk: &str, c: &Card) -> Self {
        Self { pk: pk.to_string(), name: c.name.clone(), desc: c.desc.clone(), relays: c.relays.clone() }
    }

    fn named(pk: &str, name: &str) -> Self {
        Self { pk: pk.to_string(), name: name.to_string(), desc: String::new(), relays: Vec::new() }
    }

    fn id(&self) -> Hash {
        hash_of(&partner_words_id(&self.pk, &self.name, &self.desc, &self.relays))
    }

    fn json(&self) -> ExtText {
        let mut out = serde_json::json!({ "name": self.name, "description": self.desc });
        if !self.relays.is_empty() {
            out["relays"] = self.relays.clone().into();
        }
        ExtText(out.to_string())
    }
}

/// What a Diplomacy vote is about, as far as a partner's words go.
pub(crate) enum Talk {
    Nothing,
    /// A reply of ours on the connection `peer`, to message `to`.
    Reply { peer: String, to: String },
    /// The contact `peer` with `pk` under `name`.
    Contact { peer: String, pk: String, name: String },
    /// The partner on the connection `peer`, whatever it wrote; `named`: the
    /// key and the name a vote gives it.
    Peer { peer: String, named: Option<(String, String)> },
    Unknown,
}

fn text_of(p: &Value, field: &str) -> String {
    p.get(field).and_then(Value::as_str).unwrap_or_default().to_string()
}

fn reply(peer: String, to: Option<String>) -> Talk {
    to.map_or(Talk::Nothing, |to| Talk::Reply { peer, to })
}

impl State {
    /// What the vote `payload` is about.
    pub(crate) fn dip_talk(&self, payload: &Value) -> Talk {
        let Ok(op) = serde_json::from_value(payload.clone()) else { return Talk::Unknown };
        match op {
            DiplomacyOp::Message(m) => reply(m.peer, m.reply_to),
            DiplomacyOp::Contact(c) if c.rev > 1 || self.dip_group().peer(&c.peer).is_some() => Talk::Peer { peer: c.peer, named: Some((c.pk, c.name)) },
            DiplomacyOp::Contact(c) => Talk::Contact { peer: c.peer, pk: c.pk, name: c.name },
            DiplomacyOp::Limit(Limit { peer, .. }) | DiplomacyOp::Separate(Separate { peer, .. }) | DiplomacyOp::Purge(Purge { peer }) => Talk::Peer { peer, named: None },
            DiplomacyOp::KeyInit(_) | DiplomacyOp::KeySet(_) | DiplomacyOp::Profile(_) | DiplomacyOp::Mode(_) => Talk::Nothing,
            DiplomacyOp::Cancel(CancelMessage { id }) => {
                if let Some(d) = self.dip_group().message(&id) {
                    return reply(d.message.peer.clone(), d.message.reply_to.clone());
                }
                let c = self.dip.ext.open.as_ref().and_then(|o| o.shelf.root(&hash_of(&id))).and_then(content);
                c.map_or(Talk::Unknown, |c| reply(c.peer.clone(), c.reply_to.clone()))
            }
        }
    }

    /// Whether agents may read what is said of `talk`.
    pub(crate) fn dip_talk_passes(&self, talk: &Talk) -> bool {
        match talk {
            Talk::Nothing => true,
            Talk::Unknown => false,
            Talk::Reply { peer, to } => self.dip.ext.open.as_ref().is_some_and(|o| self.dip_reply_check(o, peer, to, 0).map_or(true, CheckState::passes)),
            Talk::Contact { peer, pk, name } => self.dip_named_passes(peer, pk, name),
            Talk::Peer { peer, named } => {
                if named.as_ref().is_some_and(|(pk, name)| !self.dip_named_passes(peer, pk, name)) {
                    return false;
                }
                let Some(o) = self.dip.ext.open.as_ref().filter(|o| o.shelf.meta.synced) else { return false };
                let g = self.dip_group();
                let Some(party) = g.peer(peer) else { return false };
                let live = self.dip_text_live(peer);
                let conn = self.dip_conn(o, party.contact()).unwrap_or_default();
                let names = self.dip_names_proposed().filter(|(p, _)| p == peer).map(|(_, w)| w);
                let mut names = names.chain([Words::named(&party.contact().pk, &party.contact().name)]);
                o.shelf.index().messages_of(&conn).all(|id| self.dip_quoted(o, id, live).passes())
                    && names.all(|w| self.dip_words_pass(&w))
                    && self.dip_keys_pass(o, peer)
            }
        }
    }

    /// Whether agents may read what the contact `peer` is called with `pk` and
    /// `name`.
    fn dip_named_passes(&self, peer: &str, pk: &str, name: &str) -> bool {
        let Some(o) = self.dip.ext.open.as_ref() else { return false };
        card_of(o, pk).is_some() && self.dip_words_pass(&Words::named(pk, name)) && self.dip_key_passes(o, pk) && self.dip_keys_pass(o, peer)
    }

    /// What the card of the vote `payload` itself shows of a partner.
    pub(crate) fn dip_card_talk(&self, payload: &Value) -> Talk {
        match self.dip_talk(payload) {
            Talk::Peer { peer, named: Some((pk, name)) } => Talk::Contact { peer, pk, name },
            Talk::Peer { named: None, .. } => Talk::Nothing,
            talk => talk,
        }
    }

    /// What `talk` is about is no longer held.
    pub(crate) fn dip_talk_gone(&self, talk: &Talk) -> bool {
        let Some(o) = self.dip.ext.open.as_ref().filter(|o| o.shelf.meta.synced) else { return false };
        match talk {
            Talk::Nothing | Talk::Unknown => false,
            Talk::Reply { peer, to } => self.dip_texts_under(o, peer, to).is_empty() && o.shelf.root(&hash_of(to)).and_then(content).is_none(),
            Talk::Contact { pk, .. } => card_of(o, pk).is_none(),
            Talk::Peer { peer, .. } => self.dip_group().peer(peer).is_none(),
        }
    }

    /// Whether agents may read what the partner calls itself under `pk`.
    fn dip_key_passes(&self, o: &Open<Diplomacy>, pk: &str) -> bool {
        // one that another took the place of counts until it is gone
        o.shelf.index().cards_of(pk).filter_map(|id| signed_card(o, &id)).all(|c| self.dip_words_pass(&Words::of_card(pk, &c.card)))
    }

    /// The same of every key of the connection `peer`, if there is one.
    fn dip_keys_pass(&self, o: &Open<Diplomacy>, peer: &str) -> bool {
        self.dip_group().peer(peer).map_or(true, |p| self.dip_other_keys(o, p.contact()).iter().chain([&p.contact().pk]).all(|pk| self.dip_key_passes(o, pk)))
    }

    /// The keys of `c` before the one we voted on, and its new ones.
    fn dip_other_keys(&self, o: &Open<Diplomacy>, c: &Contact) -> BTreeSet<String> {
        self.dip_priors(o, c).into_iter().chain(self.dip_announced(o, c)).filter(|pk| *pk != c.pk).collect()
    }

    fn dip_words_pass(&self, w: &Words) -> bool {
        self.check_state(&(Book::Diplomacy, w.id()), true).passes()
    }

    /// Whether the name a contact vote gives `pk` is kept from agents.
    pub(crate) fn dip_name_kept(&self, pk: &str, name: &str) -> bool {
        !self.dip_words_pass(&Words::named(pk, name))
    }

    /// All texts the partner of `peer` sent under message id `id`: which one
    /// counts can change until we acknowledge one.
    fn dip_texts_under(&self, o: &Open<Diplomacy>, peer: &str, id: &str) -> Vec<Hash> {
        let g = self.dip_group();
        let conn = g.peer(peer).and_then(|p| self.dip_conn(o, p.contact()));
        conn.map(|c| o.shelf.index().texts_under(&c, id).copied().collect()).unwrap_or_default()
    }

    /// How the texts stand that a message of ours to `peer` answers, by what
    /// it replies to. `None`: no partner's is behind it. An id can name one of
    /// ours and one of theirs: both count, and what does not pass goes first.
    fn dip_reply_check(&self, o: &Open<Diplomacy>, peer: &str, to: &str, depth: usize) -> Option<CheckState> {
        let theirs = self.dip_texts_under(o, peer, to);
        let ours = o.shelf.root(&hash_of(to)).and_then(content);
        if depth >= ABOUT_DEPTH || theirs.is_empty() && ours.is_none() {
            return Some(CheckState::NotChecked);
        }
        let live = self.dip_text_live(peer);
        let next = ours.and_then(|c| self.dip_reply_check(o, peer, c.reply_to.as_deref()?, depth + 1));
        let all = theirs.iter().map(|id| self.dip_quoted(o, id, live)).chain(next);
        all.min_by_key(|s| s.passes())
    }

    /// How what members wrote about message `root` of a partner stands: a file
    /// of it that was rejected closes it too.
    fn dip_quoted(&self, o: &Open<Diplomacy>, root: &Hash, live: bool) -> CheckState {
        let state = self.check_state(&(Book::Diplomacy, *root), live);
        o.shelf.root(root).map_or(state, |e| self.with_refused::<Diplomacy>(state, e))
    }

    /// The partner of `peer` is a contact, and Diplomacy is not off: what it
    /// says goes to the checker.
    fn dip_text_live(&self, peer: &str) -> bool {
        self.diplomacy_mode().value != ModeValue::Off && self.dip_group().peer(peer).is_some_and(Party::is_live)
    }

    /// Whether the check is on for the running command, and `state` keeps the
    /// text from its caller.
    fn dip_standing(&self, state: Option<CheckState>) -> Checked {
        let withheld = self.caller != Caller::Window && state.is_some_and(|s| !s.passes());
        Checked { check: state, withheld, ..Checked::default() }
    }

    /// How a partner's text stands, in a row.
    fn dip_text_checked(&self, id: Hash, open: bool, name_it: bool) -> Checked {
        if !self.session.settings.consulate_check {
            return Checked::default();
        }
        let of = (Book::Diplomacy, id);
        let state = self.check_state(&of, open);
        Checked {
            check_stopped: open && self.check_gave_up(&of, state),
            check_again: open && self.caller == Caller::Window && matches!(state, CheckState::Rejected | CheckState::Failed),
            check_id: name_it.then(|| hex::encode(id)),
            ..self.dip_standing(Some(state))
        }
    }

    /// The same of message `root` of a contact.
    pub(super) fn dip_message_checked(&self, root: &Hash, party: &Party<'_>) -> Checked {
        self.dip_text_checked(*root, self.dip_is_checked(party), false)
    }

    /// What `party` wrote still goes to the checker.
    pub(super) fn dip_is_checked(&self, party: &Party<'_>) -> bool {
        party.is_live() && self.diplomacy_mode().value != ModeValue::Off
    }

    /// The same of the one that sent message `root`.
    pub(crate) fn dip_root_open(&self, root: &Hash) -> bool {
        let Some(o) = self.dip.ext.open.as_ref() else { return false };
        let Some(t) = o.shelf.index().inbound(root) else { return false };
        self.dip_group().parties().find(|p| self.dip_conn_fits(o, p.contact(), &t.said).is_ok()).is_some_and(|p| self.dip_is_checked(&p))
    }

    /// The same of a message of ours, by what it answers.
    pub(super) fn dip_own_checked(&self, o: &Open<Diplomacy>, peer: &str, to: Option<&str>) -> Checked {
        if !self.session.settings.consulate_check {
            return Checked::default();
        }
        self.dip_standing(to.and_then(|to| self.dip_reply_check(o, peer, to, 0)))
    }

    /// The same of a card.
    pub(super) fn dip_card_checked(&self, pk: &str, card: &Card) -> Checked {
        self.dip_text_checked(Words::of_card(pk, card).id(), true, true)
    }

    /// A contact's words in its row: its card's, then the name we gave it.
    pub(super) fn dip_contact_checked(&self, c: &Contact, live: bool, card: Option<(&str, &Card)>) -> [Checked; 2] {
        let name = self.dip_text_checked(Words::named(&c.pk, &c.name).id(), self.dip_check_on(), true);
        let card = card.map(|(pk, card)| self.dip_text_checked(Words::of_card(pk, card).id(), live, true));
        [card.unwrap_or_else(|| name.clone()), name]
    }

    /// Every name and description of a partner that is held.
    fn dip_words(&self, o: &Open<Diplomacy>) -> Vec<Words> {
        let g = self.dip_group();
        let mut out: Vec<Words> = cards(o).map(|(pk, s)| Words::of_card(&pk, &s.card)).collect();
        out.extend(g.parties().map(|p| Words::named(&p.contact().pk, &p.contact().name)));
        out.extend(self.dip_names_proposed().map(|(_, w)| w));
        out
    }

    /// The names up for a vote, with the connection.
    fn dip_names_proposed(&self) -> impl Iterator<Item = (String, Words)> + '_ {
        let open = self.proposals.values().filter(|p| p.surface == Surface::Diplomacy && p.state == ProposalState::Proposed);
        let open = open.filter(|p| p.payload.get("op").and_then(Value::as_str) == Some("contact"));
        open.map(|p| (text_of(&p.payload, "peer"), Words::named(&text_of(&p.payload, "pk"), &text_of(&p.payload, "name"))))
    }

    /// The partners' texts are checked: the store is there and Diplomacy is not
    /// off.
    pub(crate) fn dip_check_on(&self) -> bool {
        self.dip.ext.open.is_some() && self.diplomacy_enabled() && self.diplomacy_mode().value != ModeValue::Off
    }

    fn dip_checking(&self) -> Option<&Open<Diplomacy>> {
        self.dip.ext.open.as_deref().filter(|o| self.dip_check_on() && o.shelf.meta.synced)
    }

    /// The partners' texts that count for something now; none until the store
    /// has caught up.
    pub(crate) fn dip_texts(&self) -> BTreeMap<Hash, OpenText> {
        let Some(o) = self.dip_checking() else { return BTreeMap::new() };
        let (g, ix) = (self.dip_group(), o.shelf.index());
        let mut out: BTreeMap<Hash, OpenText> = BTreeMap::new();
        let mut words = |w: &Words, client: &str| {
            let since = ix.cards_of(&w.pk).next_back().and_then(|r| o.shelf.root(&r)).map_or(0, |e| e.life.since);
            out.entry(w.id()).or_insert_with(|| OpenText { since, client: client.to_string(), seen: false, file: None });
        };
        for p in g.parties() {
            let c = p.contact();
            let of = client(&c.peer);
            words(&Words::named(&c.pk, &c.name), &of);
            if p.is_live() {
                for pk in std::iter::once(c.pk.clone()).chain(self.dip_other_keys(o, c)) {
                    if let Some(card) = card_of(o, &pk) {
                        words(&Words::of_card(&pk, &card.card), &of);
                    }
                }
            }
        }
        for (pk, card) in self.dip_drafts(o) {
            words(&Words::of_card(&pk, &card.card), NEWCOMERS);
        }
        for (peer, w) in self.dip_names_proposed() {
            words(&w, &if g.peer(&peer).is_some() { client(&peer) } else { NEWCOMERS.to_string() });
        }
        for (_, c) in &g.contacts {
            let Some(conn) = self.dip_conn(o, c) else { continue };
            for root in ix.messages_of(&conn) {
                let Some(e) = o.shelf.root(root) else { continue };
                let seen = !e.life.unread && !self.dip_unseen_by_agent(root);
                out.insert(*root, OpenText { since: e.life.since, client: client(&c.peer), seen, file: None });
            }
        }
        out
    }

    /// How many clients the partners are to the checker: who can still write,
    /// and who has a text that waits.
    pub(crate) fn dip_check_clients(&self) -> usize {
        let g = self.dip_group();
        let writes: BTreeSet<String> = g.contacts.iter().map(|(_, c)| client(&c.peer)).chain([NEWCOMERS.to_string()]).collect();
        let judged = |id: &Hash| self.check.file.kept.text(&(Book::Diplomacy, *id)).is_some_and(|t| t.judged.is_some());
        let of = self.dip_texts().into_iter().filter(|(id, t)| writes.contains(&t.client) || !judged(id));
        of.map(|(_, t)| t.client).collect::<BTreeSet<_>>().len()
    }

    /// A member opened message `root` and no agent has read it.
    pub(super) fn dip_unseen_by_agent(&self, root: &Hash) -> bool {
        self.check.file.kept.text(&(Book::Diplomacy, *root)).is_some_and(|t| t.unseen)
    }

    /// The files of message `root` that opened since an agent read it.
    fn dip_new_files(&self, root: &Hash) -> Vec<TextId> {
        let e = self.dip.ext.open.as_ref().and_then(|o| o.shelf.root(root));
        let new = |id: &TextId| self.check.file.kept.text(id).is_some_and(|t| t.unseen);
        e.map(|e| outside_ids::<Diplomacy>(e).filter(new).collect()).unwrap_or_default()
    }

    /// Notes who has looked at message `root`, `new` until now: what a member
    /// opens stays news for the agent until an agent has read it.
    pub(super) fn dip_note_read(&mut self, root: &Hash, new: bool, passes: bool) {
        let had = self.dip_unseen_by_agent(root);
        let unseen = if self.caller == Caller::Window { had || !passes || new && self.session.settings.consulate_check } else { had && !passes };
        if unseen != had {
            self.check.file.edit_text(&(Book::Diplomacy, *root), |t| t.unseen = unseen);
        }
        if self.caller != Caller::Window && passes {
            for id in self.dip_new_files(root) {
                self.check.file.edit_text(&id, |t| t.unseen = false);
            }
        }
    }

    /// Text `id` as the checker gets it.
    pub(crate) fn dip_check_item(&self, id: &Hash) -> Option<CheckItem> {
        let o = self.dip.ext.open.as_ref()?;
        let (text, json) = if let Some(e) = o.shelf.root(id) {
            let Some(Said::Message { .. }) = o.shelf.index().inbound(id).map(|t| t.said.said()) else { return None };
            let bytes = self.ext_bytes(o, &inbound_hash(e)?)?;
            let Ok(DipRecord::Inbound(i)) = DipRecord::from_bytes(&bytes) else { return None };
            (text_with_files(i.text, &i.files), i.json)
        } else {
            (None, Some(self.dip_words(o).into_iter().find(|w| w.id() == *id)?.json()))
        };
        let id = hex::encode(id);
        let digest = check_digest(Book::Diplomacy, &id, text.as_ref(), json.as_ref(), None);
        Some(CheckItem { store: Book::Diplomacy, id, digest, text, json, idempotency_key: None })
    }

    /// The texts of partners that are held, in use or not; `None`: the store
    /// may still lose some.
    pub(crate) fn dip_texts_held(&self) -> Option<BTreeSet<Hash>> {
        let o = self.dip.ext.open.as_ref().filter(|o| o.shelf.meta.synced)?;
        Some(self.dip_held(o).texts.into_keys().collect())
    }

    /// Whose the words under key `pk` are: the key's, and those of every
    /// connection that has or had it.
    fn dip_owners_of(&self, o: &Open<Diplomacy>, pk: &str) -> Owners {
        let g = self.dip_group();
        let has = |p: &Party<'_>| p.contact().pk == pk || self.dip_other_keys(o, p.contact()).contains(pk);
        g.parties().filter(has).map(|p| client(&p.contact().peer)).chain([pk.to_string()]).collect()
    }

    /// The text of record `id`, a message or a card, and whose it is.
    pub(crate) fn dip_text_of(&self, o: &Open<Diplomacy>, id: &Hash) -> Option<(Hash, Owners)> {
        let t = o.shelf.index().inbound(id)?;
        match t.said.said() {
            Said::Message { .. } => {
                let g = self.dip_group();
                let its = g.parties().filter(|p| self.dip_conn(o, p.contact()).as_deref() == t.said.conn());
                Some((*id, its.map(|p| client(&p.contact().peer)).collect()))
            }
            Said::Card(c) => Some((Words::of_card(t.said.from(), c).id(), self.dip_owners_of(o, t.said.from()))),
            _ => None,
        }
    }

    /// Every text of a partner that is held: messages, each card that is still
    /// there, and the names in use.
    pub(crate) fn dip_held(&self, o: &Open<Diplomacy>) -> HeldTexts {
        let (g, ix) = (self.dip_group(), o.shelf.index());
        let mut texts: BTreeMap<Hash, Owners> = ix.all_texts().map(|id| (*id, Owners::new())).collect();
        for p in g.parties() {
            let Some(conn) = self.dip_conn(o, p.contact()) else { continue };
            for id in ix.messages_of(&conn) {
                texts.entry(*id).or_default().insert(client(&p.contact().peer));
            }
        }
        for pk in ix.carded() {
            let of = self.dip_owners_of(o, pk);
            for card in ix.cards_of(pk).filter_map(|id| signed_card(o, &id)) {
                texts.entry(Words::of_card(pk, &card.card).id()).or_default().extend(of.iter().cloned());
            }
        }
        let files = |(id, of): (&Hash, &Owners)| {
            let ids: Vec<Hash> = o.shelf.root(id).map(|e| self.refused_files::<Diplomacy>(e).map(|f| f.1).collect()).unwrap_or_default();
            ids.into_iter().map(|f| (f, of.clone())).collect::<Vec<_>>()
        };
        for (id, of) in texts.iter().flat_map(files).collect::<Vec<_>>() {
            texts.entry(id).or_default().extend(of);
        }
        let names = self.dip_names_ever();
        for (id, of, _) in names.iter().filter(|(_, _, used)| *used) {
            texts.entry(*id).or_default().extend(of.iter().cloned());
        }
        HeldTexts { texts, names }
    }

    /// The names the votes that are known here gave partners, and whether each
    /// is in use: adopted, or up for a vote.
    pub(crate) fn dip_names_ever(&self) -> Vec<(Hash, Owners, bool)> {
        let g = self.dip_group();
        let mut used: BTreeSet<Hash> = g.parties().map(|p| Words::named(&p.contact().pk, &p.contact().name).id()).collect();
        used.extend(self.dip_names_proposed().map(|(_, w)| w.id()));
        let cards = self.proposals.values().filter(|p| p.surface == Surface::Diplomacy).map(|p| &p.payload);
        let all = cards.chain(self.chain.diplomacy.group.iter().map(|(_, p)| p));
        let mut out: BTreeMap<Hash, Owners> = BTreeMap::new();
        for p in all.filter(|p| p.get("op").and_then(Value::as_str) == Some("contact")) {
            let pk = text_of(p, "pk");
            let id = Words::named(&pk, &text_of(p, "name")).id();
            out.entry(id).or_default().extend([client(&text_of(p, "peer")), pk]);
        }
        out.into_iter().map(|(id, of)| (id, of, used.contains(&id))).collect()
    }

    /// Whether a member sees texts `a` and `b` in one row now, neither passed.
    pub(crate) fn dip_stand_together(&self, a: &Hash, b: &Hash) -> bool {
        let Ok(Reply::DiplomacyContacts(v)) = self.cmd_diplomacy_contacts() else { return false };
        let asked = BTreeSet::from([hex::encode(a), hex::encode(b)]);
        v.contacts.into_iter().any(|c| match (c.precheck.check_id, c.precheck.check_beside) {
            (Some(a), Some(b)) => BTreeSet::from([a, b]) == asked,
            _ => false,
        })
    }

    /// How the name an open vote gives a partner stands.
    pub(crate) fn dip_vote_checked(&self, p: &ProposalRecord) -> Checked {
        let field = |k: &str| p.payload.get(k).and_then(Value::as_str);
        if p.surface != Surface::Diplomacy || p.state != ProposalState::Proposed || field("op") != Some("contact") {
            return Checked::default();
        }
        let name = Words::named(field("pk").unwrap_or_default(), field("name").unwrap_or_default());
        self.dip_text_checked(name.id(), self.dip_check_on(), true)
    }

    /// The texts of partners `talk` is about.
    fn dip_talk_texts(&self, talk: &Talk) -> Vec<Hash> {
        let Some(o) = self.dip.ext.open.as_ref() else { return Vec::new() };
        match talk {
            Talk::Nothing | Talk::Unknown | Talk::Peer { .. } => Vec::new(),
            Talk::Contact { pk, name, .. } => {
                let card = card_of(o, pk).map(|c| Words::of_card(pk, &c.card));
                card.iter().chain([&Words::named(pk, name)]).map(Words::id).collect()
            }
            Talk::Reply { peer, to } => {
                let (mut out, mut to) = (Vec::new(), Some(to.clone()));
                for _ in 0..ABOUT_DEPTH {
                    let Some(id) = to else { break };
                    out.extend(self.dip_texts_under(o, peer, &id));
                    to = o.shelf.root(&hash_of(&id)).and_then(content).and_then(|c| c.reply_to.clone());
                }
                out
            }
        }
    }

    /// The text behind a piece of news; the others carry none.
    pub(crate) fn dip_news_text(&self, news: &WakeAction) -> Option<Hash> {
        let WakeAction::Partner { news, id, .. } = news else { return None };
        match news {
            PartnerNews::Message => Some(hash_of(id)),
            PartnerNews::Hello => {
                let (pk, s) = cards(self.dip.ext.open.as_ref()?).find(|(_, s)| s.digest == *id)?;
                Some(Words::of_card(&pk, &s.card).id())
            }
            PartnerNews::Key | PartnerNews::Ended => None,
        }
    }

    /// Whether text `id` is part of what waits for this seat now: news, or
    /// behind a vote.
    pub(crate) fn dip_waits_for_agent(&self) -> impl Fn(&Hash) -> bool {
        let mut texts: BTreeSet<Hash> = self.partner_news().iter().filter_map(|(_, a)| self.dip_news_text(a)).collect();
        for (_, p) in self.proposals.iter().filter(|(id, p)| p.surface == Surface::Diplomacy && self.external_vote_waits(**id)) {
            texts.extend(self.dip_talk_texts(&self.dip_card_talk(&p.payload)));
        }
        move |id| texts.contains(id)
    }

    /// Whether message `root` waits for the running command's caller. For the
    /// window: nobody opened it. For an agent also one a member opened before
    /// an agent could read it, until it is answered, and one of which a file
    /// opened since.
    pub(super) fn dip_message_waits(&self, o: &Open<Diplomacy>, root: &Hash) -> bool {
        let unread = o.shelf.root(root).is_some_and(|e| e.life.unread);
        if self.caller == Caller::Window {
            return unread;
        }
        if !self.dip_passes(root) {
            return false;
        }
        if !self.dip_new_files(root).is_empty() {
            return true;
        }
        if !unread && !self.dip_unseen_by_agent(root) {
            return false;
        }
        let answered = || {
            let t = o.shelf.index().inbound(root)?;
            let Said::Message { id, .. } = t.said.said() else { return None };
            let g = self.dip_group();
            let party = g.parties().find(|p| self.dip_conn_fits(o, p.contact(), &t.said).is_ok())?;
            Some(self.dip_answered(o, &party.contact().peer, id, None))
        };
        unread || answered() != Some(true)
    }

    /// Whether the running command's caller may read the words of this card.
    pub(super) fn dip_card_passes(&self, pk: &str, card: &Card) -> bool {
        self.caller == Caller::Window || self.dip_passes(&Words::of_card(pk, card).id())
    }

    /// Whether the running command's caller gets the addresses on this card
    /// that are no relays of ours: an agent only after the check.
    pub(super) fn dip_relays_shown(&self, pk: &str, card: &Card) -> bool {
        self.caller == Caller::Window || self.session.settings.consulate_check && self.dip_card_passes(pk, card)
    }

    /// Whether agents may read text `id` of a partner.
    pub(crate) fn dip_passes(&self, id: &Hash) -> bool {
        !self.session.settings.consulate_check || self.check_state(&(Book::Diplomacy, *id), true).passes()
    }
}

/// A partner's text without its content.
pub(super) fn blank(text: &mut Option<OutsideText>) {
    if let Some(t) = text {
        (t.text, t.json) = (None, None);
    }
}

/// The one of a contact's two that speaks for its row: what does not pass goes
/// first, and what a member can act on before what only waits. Withheld is said
/// of both.
pub(super) fn worse(card: Checked, name: Checked) -> Checked {
    let rank = |c: &Checked| match c.check {
        Some(CheckState::Rejected | CheckState::Failed) => 0,
        Some(s) if !s.passes() => 1,
        _ => 2,
    };
    let withheld = card.withheld || name.withheld;
    let (one, other) = if rank(&name) < rank(&card) { (name, card) } else { (card, name) };
    let check_beside = other.check_id.clone().filter(|id| rank(&other) == 0 && one.check_id.as_ref() != Some(id));
    Checked { withheld, check_beside, ..one }
}
