// SPDX-License-Identifier: GPL-3.0-or-later

//! The partners' part of the pre-check (`crate::check`): which texts are
//! theirs, and what goes with them. A partner writes messages, and its name
//! and description. The name we voted on counts as its words too: it is
//! mostly taken from its card.

use std::collections::{BTreeMap, BTreeSet};

use molt_core::check::{check_digest, partner_words_id, CheckItem, CheckState, Checked};
use molt_core::diplomacy::{Card, Contact, ModeValue, OutsideText, Said};
use molt_core::ext_store::{Book, DipRecord, ExtText};
use molt_core::wake::{PartnerNews, WakeAction};
use molt_core::{ProposalState, Surface};
use molt_net::ext_frames::Hash;
use serde_json::Value;

use super::book::{content, inbound_hash, Diplomacy};
use super::contact::{card_of, cards};
use super::group::Party;
use crate::check::{Caller, Open as OpenText, ABOUT_DEPTH};
use crate::ext_store::shelf::hash_of;
use crate::ext_store::Open;
use crate::State;

/// The client of the DAOs that are no contacts, all of them together.
const NEWCOMERS: &str = "p-new";

/// The client a contact is to the checker.
fn client(peer: &str) -> String {
    format!("p-{peer}")
}

/// Whether `client` is a partner, not an API key: those are hex.
pub(crate) fn is_partner(client: &str) -> bool {
    client.starts_with("p-")
}

/// What a partner is called, by itself or by us.
#[derive(Clone)]
struct Words {
    pk: String,
    name: String,
    desc: String,
}

impl Words {
    fn of_card(pk: &str, c: &Card) -> Self {
        Self { pk: pk.to_string(), name: c.name.clone(), desc: c.desc.clone() }
    }

    fn named(pk: &str, name: &str) -> Self {
        Self { pk: pk.to_string(), name: name.to_string(), desc: String::new() }
    }

    fn id(&self) -> Hash {
        hash_of(&partner_words_id(&self.pk, &self.name, &self.desc))
    }

    fn json(&self) -> ExtText {
        ExtText(serde_json::json!({ "name": self.name, "description": self.desc }).to_string())
    }
}

/// What a Diplomacy vote is about, as far as a partner's words go.
pub(crate) enum Talk {
    Nothing,
    /// A reply of ours on the connection `peer`, to message `to`.
    Reply { peer: String, to: String },
    /// A contact with `pk` under `name`.
    Contact { pk: String, name: String },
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
        let to = |p: &Value| p.get("reply_to").and_then(Value::as_str).map(str::to_string);
        match payload.get("op").and_then(Value::as_str) {
            Some("message") => reply(text_of(payload, "peer"), to(payload)),
            Some("contact") => Talk::Contact { pk: text_of(payload, "pk"), name: text_of(payload, "name") },
            Some("cancel") => {
                let id = text_of(payload, "id");
                if let Some(d) = self.dip_group().message(&id) {
                    return reply(d.message.peer.clone(), d.message.reply_to.clone());
                }
                let c = self.dip.ext.open.as_ref().and_then(|o| o.shelf.root(&hash_of(&id))).and_then(content);
                c.map_or(Talk::Unknown, |c| reply(c.peer.clone(), c.reply_to.clone()))
            }
            _ => Talk::Nothing,
        }
    }

    /// Whether agents may read what is said of `talk`.
    pub(crate) fn dip_talk_passes(&self, talk: &Talk) -> bool {
        match talk {
            Talk::Nothing => true,
            Talk::Unknown => false,
            Talk::Reply { peer, to } => self.dip.ext.open.as_ref().is_some_and(|o| self.dip_reply_check(o, peer, to, 0).map_or(true, CheckState::passes)),
            Talk::Contact { pk, name } => {
                let card = self.dip.ext.open.as_ref().and_then(|o| card_of(o, pk));
                let words = card.map(|c| Words::of_card(pk, &c.card));
                // what it called itself before may be quoted there
                let earlier = self.check.file.kept.partners.get(pk).is_some_and(|p| p.replaced);
                !earlier && words.is_some_and(|w| self.dip_words_pass(&w)) && self.dip_words_pass(&Words::named(pk, name))
            }
        }
    }

    /// What `talk` is about is no longer held.
    pub(crate) fn dip_talk_gone(&self, talk: &Talk) -> bool {
        let Some(o) = self.dip.ext.open.as_ref().filter(|o| o.shelf.meta.synced) else { return false };
        match talk {
            Talk::Nothing | Talk::Unknown => false,
            Talk::Reply { peer, to } => self.dip_texts_under(o, peer, to).is_empty() && o.shelf.root(&hash_of(to)).and_then(content).is_none(),
            Talk::Contact { pk, .. } => card_of(o, pk).is_none(),
        }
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
        let all = theirs.iter().map(|id| self.check_state(&(Book::Diplomacy, *id), live)).chain(next);
        all.min_by_key(|s| s.passes())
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
        self.dip_text_checked(*root, party.is_live() && self.diplomacy_mode().value != ModeValue::Off, false)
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
            out.entry(w.id()).or_insert_with(|| OpenText { since, client: client.to_string(), seen: false });
        };
        for p in g.parties() {
            let c = p.contact();
            let of = client(&c.peer);
            words(&Words::named(&c.pk, &c.name), &of);
            if p.is_live() {
                for pk in std::iter::once(c.pk.clone()).chain(self.dip_announced(o, c)) {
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
                out.insert(*root, OpenText { since: e.life.since, client: client(&c.peer), seen });
            }
        }
        out
    }

    /// How many clients the partners are to the checker.
    pub(crate) fn dip_check_clients(&self) -> usize {
        let Some(o) = self.dip_checking() else { return 0 };
        self.dip_group().contacts.len() + usize::from(!self.dip_drafts(o).is_empty())
    }

    /// A member opened message `root` while agents could not read it.
    pub(super) fn dip_unseen_by_agent(&self, root: &Hash) -> bool {
        self.check.file.kept.text(&(Book::Diplomacy, *root)).is_some_and(|t| t.unseen)
    }

    /// Notes who has looked at message `root`: what a member opens before an
    /// agent may read it still waits for the agent.
    pub(super) fn dip_note_read(&mut self, root: &Hash, passes: bool) {
        if self.dip_unseen_by_agent(root) == passes {
            self.check.file.edit_text(&(Book::Diplomacy, *root), |t| t.unseen = !passes);
        }
    }

    /// Text `id` as the checker gets it.
    pub(crate) fn dip_check_item(&self, id: &Hash) -> Option<CheckItem> {
        let o = self.dip.ext.open.as_ref()?;
        let (text, json) = if let Some(e) = o.shelf.root(id) {
            let Some(Said::Message { .. }) = o.shelf.index().inbound(id).map(|t| t.said.said()) else { return None };
            let bytes = self.ext_bytes(o, &inbound_hash(e)?)?;
            let Ok(DipRecord::Inbound(i)) = DipRecord::from_bytes(&bytes) else { return None };
            (i.text, i.json)
        } else {
            (None, Some(self.dip_words(o).into_iter().find(|w| w.id() == *id)?.json()))
        };
        let id = hex::encode(id);
        let digest = check_digest(Book::Diplomacy, &id, text.as_ref(), json.as_ref(), None);
        Some(CheckItem { store: Book::Diplomacy, id, digest, text, json, idempotency_key: None })
    }

    /// The texts of partners that are held, in use or not; `None`: the store
    /// may still lose some.
    pub(crate) fn dip_texts_held(&self) -> Option<(BTreeSet<Hash>, BTreeSet<String>)> {
        let o = self.dip.ext.open.as_ref().filter(|o| o.shelf.meta.synced)?;
        let words = self.dip_words(o);
        let messages = o.shelf.index().all_texts().copied();
        let keys = words.iter().map(|w| w.pk.clone()).collect();
        Some((messages.chain(words.iter().map(Words::id)).collect(), keys))
    }

    /// The words each partner's card has now, by its key.
    pub(crate) fn dip_card_words(&self) -> Vec<(String, Hash)> {
        let Some(o) = self.dip.ext.open.as_ref().filter(|o| o.shelf.meta.synced) else { return Vec::new() };
        cards(o).map(|(pk, s)| (pk.clone(), Words::of_card(&pk, &s.card).id())).collect()
    }

    /// The other words a member sees beside `id` and lets through with it: the
    /// name we voted on for the same key.
    pub(crate) fn dip_words_beside(&self, id: &Hash) -> Vec<Hash> {
        let Some(o) = self.dip.ext.open.as_ref() else { return Vec::new() };
        let all = self.dip_words(o);
        let Some(pk) = all.iter().find(|w| w.id() == *id).map(|w| w.pk.clone()) else { return Vec::new() };
        let same: BTreeSet<Hash> = all.iter().filter(|w| w.pk == pk).map(Words::id).filter(|i| i != id).collect();
        same.into_iter().collect()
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
        let news: BTreeSet<Hash> = self.partner_news().iter().filter_map(|(_, a)| self.dip_news_text(a)).collect();
        let vote = self.proposals.iter().any(|(id, p)| p.surface == Surface::Diplomacy && self.external_vote_waits(*id));
        move |id| vote || news.contains(id)
    }

    /// Whether message `root` waits for the running command's caller. For the
    /// window: nobody opened it. For an agent also one a member opened before
    /// an agent could read it, until it is answered.
    pub(super) fn dip_message_waits(&self, o: &Open<Diplomacy>, root: &Hash) -> bool {
        let unread = o.shelf.root(root).is_some_and(|e| e.life.unread);
        if self.caller == Caller::Window {
            return unread;
        }
        if !unread && !self.dip_unseen_by_agent(root) || !self.dip_passes(root) {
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
    let one = if rank(&name) < rank(&card) { name } else { card };
    Checked { withheld, ..one }
}
