// SPDX-License-Identifier: GPL-3.0-or-later

//! The customers' part of the pre-check (`crate::check`). A text is one
//! content of a message, under its digest, or what a customer calls itself:
//! another content under the same event id takes a word of its own.

use std::collections::{BTreeMap, BTreeSet};

use molt_core::check::{check_digest, customer_name_id, text_with_files, CheckItem, CheckState, Checked};
use molt_core::consulate::bots::CustomerState;
use molt_core::consulate::bridge::Contact;
use molt_core::consulate::ModeValue;
use molt_core::ext_store::bots::{customer_root, BotRecord};
use molt_core::ext_store::{Book, ExtText};
use molt_net::ext_frames::Hash;

use super::{hash_of, Bots, End, Entry};
use crate::check::held::{HeldTexts, Owners};
use crate::check::Open as OpenText;
use crate::consulate::thread::Hold;
use crate::ext_store::shelf::{Held, RootLife};
use crate::ext_store::Open;
use crate::State;

/// The client a customer is to the checker.
pub(crate) fn client(customer: &str) -> String {
    format!("c-{customer}")
}

/// Whether `client` is a customer, neither an API key nor a partner.
pub(crate) fn is_customer(client: &str) -> bool {
    client.starts_with("c-")
}

/// Who a vote on a bot is about: any of its customers.
pub(crate) fn of_bot(bot: &str) -> String {
    format!("bot-{bot}")
}

fn name_of(c: &Contact) -> Option<String> {
    let nothing = c.name.0.is_empty() && c.username.is_none() && c.home.is_none();
    (!nothing).then(|| customer_name_id(&c.customer, &c.name, c.username.as_ref(), c.home.as_ref()))
}

/// The text of a record, by its id; `None`: it has none.
pub(crate) fn text_of(rec: &BotRecord) -> Option<Hash> {
    match rec {
        BotRecord::Event(e) => {
            let said = &e.event.said;
            (said.text.is_some() || !said.files.is_empty()).then(|| hash_of(&e.digest))
        }
        BotRecord::Contact(c) => name_of(&c.said).map(|id| hash_of(&id)),
        _ => None,
    }
}

/// Whose it is: the customer's, and so one of their bot's.
fn whose(rec: &BotRecord) -> Option<(&str, &str)> {
    match rec {
        BotRecord::Event(e) => Some((&e.event.said.customer, &e.event.said.bot)),
        BotRecord::Contact(c) => Some((&c.said.customer, &c.said.bot)),
        _ => None,
    }
}

/// The texts under one root, and whose they are.
pub(crate) fn texts_under(e: &Entry) -> impl Iterator<Item = (Hash, Owners)> + '_ {
    e.records().filter_map(|h| {
        let (customer, bot) = whose(&h.rec)?;
        Some((text_of(&h.rec)?, Owners::from([client(customer), of_bot(bot)])))
    })
}

impl State {
    /// Whether the running command's caller reads what nothing checked.
    pub(super) fn reads_unchecked(&self) -> bool {
        self.caller == crate::Caller::Window || !self.session.settings.consulate_check
    }

    /// Whether the text of `rec` still counts for something.
    fn customers_text_open(&self, e: &Entry, rec: &BotRecord) -> bool {
        match rec {
            BotRecord::Event(_) => e.life.counts(),
            BotRecord::Contact(c) => {
                let g = self.bots_ground();
                g.mode.value != ModeValue::Off && g.customers.get(&c.said.customer).is_some_and(|(_, c)| c.state != CustomerState::Ended)
            }
            _ => false,
        }
    }

    /// Whether the texts here may be judged and read.
    pub(crate) fn bots_texts_current(&self) -> bool {
        self.bots_open().is_some_and(Open::is_current)
    }

    /// Whether what is not here may be taken for gone.
    pub(crate) fn bots_caught_up(&self) -> bool {
        self.bots_open().is_some_and(|o| o.shelf.meta.synced)
    }

    /// The customers' texts are checked: the store is there and the Consulate
    /// is not off.
    pub(crate) fn customers_check_on(&self) -> bool {
        self.bots_open().is_some() && self.bots_enabled() && self.consulate_mode().value != ModeValue::Off
    }

    /// The customers' texts that count for something now; none until the store
    /// is current.
    pub(crate) fn customers_texts(&self) -> BTreeMap<Hash, OpenText> {
        let Some(o) = self.bots_open().filter(|_| self.customers_check_on() && self.bots_texts_current()) else { return BTreeMap::new() };
        let mut out = BTreeMap::new();
        for (_, e) in o.shelf.roots() {
            for h in e.records().filter(|h| !h.inert && self.customers_text_open(e, &h.rec)) {
                if let (Some(id), Some((customer, _))) = (text_of(&h.rec), whose(&h.rec)) {
                    out.insert(id, OpenText { since: e.life.since, client: client(customer), seen: false, file: None });
                }
            }
        }
        out
    }

    /// Every text of a customer that is held, and every file of theirs the
    /// checker rejected: what is said may quote either.
    pub(crate) fn customers_held(&self, o: &Open<Bots>) -> HeldTexts {
        let mut texts: BTreeMap<Hash, Owners> = BTreeMap::new();
        for (_, e) in o.shelf.roots() {
            for (id, of) in texts_under(e) {
                self.refused_files::<Bots>(e).for_each(|(_, f)| texts.entry(f).or_default().extend(of.iter().cloned()));
                texts.entry(id).or_default().extend(of);
            }
        }
        HeldTexts { texts, names: Vec::new() }
    }

    /// How many clients the customers are to the checker: who can write, and
    /// who has a text that waits.
    pub(crate) fn customers_check_clients(&self) -> usize {
        if !self.customers_check_on() {
            return 0;
        }
        let g = self.bots_ground();
        let active = g.customers.iter().filter(|(_, (_, c))| c.state == CustomerState::Active).map(|(id, _)| client(id));
        let judged = |id: &Hash| self.check.file.kept.text(&(Book::Bots, *id)).is_some_and(|t| t.judged.is_some());
        let waits = self.customers_texts().into_iter().filter(|(id, _)| !judged(id)).map(|(_, t)| t.client);
        active.chain(waits).collect::<BTreeSet<_>>().len()
    }

    /// How the texts under root `id` stand, a message or what is known of a
    /// customer: what does not pass goes first. `None`: neither is here.
    /// `quoted`: with the files the checker rejected.
    pub(crate) fn customers_root_check(&self, id: &Hash, quoted: bool) -> Option<CheckState> {
        let e = self.bots_open()?.shelf.root(id)?;
        e.records().find(|h| whose(&h.rec).is_some())?;
        let texts = e.records().filter(|h| !h.inert).filter_map(|h| Some((text_of(&h.rec)?, &h.rec)));
        let states = texts.map(|(id, rec)| self.check_state(&(Book::Bots, id), self.customers_text_open(e, rec)));
        // where nobody wrote a word nothing is to be checked
        let state = states.min_by_key(|s| s.passes()).unwrap_or(CheckState::Ok);
        Some(if quoted { self.with_refused::<Bots>(state, e) } else { state })
    }

    /// [`State::text_may_go`] for all under one root.
    pub(super) fn texts_may_go(&self, e: &Entry) -> bool {
        texts_under(e).all(|(id, of)| self.text_may_go(&(Book::Bots, id), &of) && self.files_may_go::<Bots>(e, &of))
    }

    /// The message whose id starts with `half`, and what is held of it.
    pub(crate) fn event_under(&self, half: &[u8; 16]) -> Option<(Hash, &Entry)> {
        let shelf = &self.bots_open()?.shelf;
        let id = shelf.id_under(half)?;
        let is_event = |e: &&Entry| e.records().any(|h| matches!(h.rec, BotRecord::Event(_)));
        Some((id, shelf.root(&id).filter(is_event)?))
    }

    /// What the bots' store says of the talk on that message.
    pub(crate) fn event_talk(&self, half: &[u8; 16]) -> Hold {
        match self.bots_open() {
            _ if self.event_under(half).is_some() => Hold::Keep,
            Some(o) if o.shelf.tomb_under(half).is_some_and(|t| matches!(t.kind, End::Event(_))) => Hold::Gone,
            Some(o) if o.shelf.meta.synced => Hold::Ordinary,
            None if !self.bots_enabled() => Hold::Ordinary,
            _ => Hold::Keep,
        }
    }

    /// The texts of event `id`.
    pub(crate) fn event_texts(&self, id: &str) -> Vec<Hash> {
        let e = self.bots_open().and_then(|o| o.shelf.root(&hash_of(id)));
        e.into_iter().flat_map(|e| texts_under(e).map(|(id, _)| id)).collect()
    }

    /// Whether every text held of `owner`, a customer or all of a bot's,
    /// passed.
    pub(crate) fn customers_pass(&self, owner: &str) -> bool {
        let Some(o) = self.bots_open().filter(|o| o.is_current()) else { return false };
        let passes = |id: &Hash| self.check_state(&(Book::Bots, *id), false).passes();
        self.customers_held(o).texts.iter().filter(|(_, of)| of.contains(owner)).all(|(id, _)| passes(id))
    }

    /// What the members wrote of customers, notes and replies: whose it is and
    /// when it was written.
    pub(crate) fn customers_quotes(&self) -> BTreeMap<Hash, (String, u64)> {
        let roots = self.bots_open().into_iter().flat_map(|o| o.shelf.roots());
        let quote = |(root, h): (&Hash, &Held<BotRecord>)| match &h.rec {
            BotRecord::Note(n) => Some((h.hash, (client(&n.customer), n.at))),
            BotRecord::Reply(r) => Some((*root, (client(&r.customer), r.at))),
            _ => None,
        };
        roots.flat_map(|(root, e)| e.records().map(move |h| (root, h))).filter_map(quote).collect()
    }

    /// Whether a member has to let note or reply `id` through.
    pub(crate) fn quote_asks(&self, id: &Hash) -> bool {
        let quote = self.customers_quotes().remove(id);
        quote.is_some_and(|(owner, at)| at < self.quotes_before(&owner) && !self.quote_released(id))
    }

    /// The customers a loss of their texts is still remembered of.
    pub(crate) fn customers_known(&self) -> BTreeSet<String> {
        let g = self.bots_ground();
        let quoted = self.customers_quotes().into_values().map(|(owner, _)| owner);
        g.customers.keys().map(|c| client(c)).chain(quoted).collect()
    }

    /// How one content of a message stands, in its row.
    pub(super) fn content_checked(&self, e: &Entry, rec: &BotRecord) -> Checked {
        text_of(rec).map_or_else(Checked::default, |id| self.text_checked((Book::Bots, id), self.customers_text_open(e, rec), false))
    }

    /// How a customer's name stands, in their row.
    pub(super) fn name_checked(&self, customer: &str, c: Option<&Contact>) -> Checked {
        let e = self.bots_open().and_then(|o| o.shelf.root(&hash_of(&customer_root(customer))));
        let (Some(e), Some(id)) = (e, c.and_then(name_of)) else { return Checked::default() };
        let rec = e.records().map(|h| &h.rec).find(|r| text_of(r) == Some(hash_of(&id)));
        self.text_checked((Book::Bots, hash_of(&id)), rec.is_some_and(|r| self.customers_text_open(e, r)), true)
    }

    /// Text `id` as the checker gets it.
    pub(crate) fn customers_check_item(&self, id: &Hash) -> Option<CheckItem> {
        let o = self.bots_open()?;
        let mut all = o.shelf.roots().flat_map(|(_, e)| e.records());
        let held = all.find(|h| !h.inert && text_of(&h.rec) == Some(*id))?;
        let (text, json) = match &held.rec {
            BotRecord::Event(_) => match self.bots_full(o, &held.hash)? {
                BotRecord::Event(full) => (text_with_files(full.event.said.text, &full.event.said.files), None),
                _ => return None,
            },
            BotRecord::Contact(c) => {
                let mut json = serde_json::json!({ "name": c.said.name.0, "username": c.said.username.as_ref().map(|u| &u.0) });
                if let Some(home) = &c.said.home {
                    json["home"] = home.0.clone().into();
                }
                (None, Some(ExtText(json.to_string())))
            }
            _ => return None,
        };
        let id = hex::encode(id);
        let digest = check_digest(Book::Bots, &id, text.as_ref(), json.as_ref(), None);
        Some(CheckItem { store: Book::Bots, id, digest, text, json, idempotency_key: None })
    }
}
