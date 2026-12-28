// SPDX-License-Identifier: GPL-3.0-or-later

//! What the members read of the bots, their customers, the messages and the
//! replies.

use std::collections::BTreeMap;
use std::sync::Arc;

use molt_core::chain::CONSULATE_BOTS_FEATURE;
use molt_core::consulate::bots::{CustomerSet, CustomerState};
use molt_core::consulate::door::Stop;
use molt_core::consulate::desk::{
    BotView, BotsView, CustomerItem, CustomerView, CustomersView, EventContent, EventView, InviteView, NoteView, Outside,
    ReplyView,
};
use molt_core::consulate::{ConsulateOp, ConsulateRefusal, VoidReason};
use molt_core::ext_store::bots::{customer_root, event_order, BotRecord, DeliveryState, Note, PartResult};
use molt_core::ext_store::ExtText;
use molt_core::{MoltError, ProposalState, Reply, Surface};
use molt_net::ext_frames::Hash;

use crate::consulate::thread::half_of;
use crate::ext_store::shelf::RootLife;

use super::ground::{Facts, Fate};
use super::lists::{listed_context, listed_name, Listed};
use super::release::Served;
use super::texts::client;
use super::{contents, hash_of, kind_of, Bots, Entry, Kind};
use crate::ext_store::Open;
use crate::State;

/// Customers on one page.
const PAGE: usize = 100;

pub(super) fn count(n: usize) -> u32 {
    u32::try_from(n).unwrap_or(u32::MAX)
}

fn raw(t: Option<ExtText>) -> Option<String> {
    t.map(|t| t.0)
}

/// The members' notes on a customer, as far as the index holds them.
fn notes<'a>(o: &'a Open<Bots>, customer: &str) -> impl Iterator<Item = (&'a Hash, &'a Note)> + 'a {
    let e = o.shelf.root(&hash_of(&customer_root(customer)));
    let held = e.into_iter().flat_map(|e| e.records()).filter(|h| !h.inert);
    held.filter_map(|h| if let BotRecord::Note(n) = &h.rec { Some((&h.hash, n)) } else { None }).filter(|(_, n)| !n.text.0.is_empty())
}

/// What this caller reads of what the members wrote of one customer: it may
/// quote anything of theirs.
pub(super) struct Quotes {
    /// Every text of theirs that is here passed, or need not.
    passes: bool,
    /// What was written before may quote one that went.
    before: u64,
}

/// How many messages of a customer wait, and when the last one came here.
type Load = BTreeMap<String, (u32, u64)>;

/// The bots whose lists tell a member who somebody is.
const LISTS_READ: [&str; 2] = ["email", "teams"];

impl State {
    pub(super) fn bots_desk(&self) -> Result<(&Open<Bots>, Facts), MoltError> {
        if !self.bots_enabled() {
            return Err(MoltError::FeatureDisabled(CONSULATE_BOTS_FEATURE));
        }
        let o = self.bots_open().ok_or(MoltError::Consulate(ConsulateRefusal::StoreBehind))?;
        Ok((o, self.bots_facts(0, self.reply_cards(), self.presence_now())))
    }

    /// [`molt_core::Command::ConsulateBots`].
    pub(crate) fn cmd_consulate_bots(&self) -> Result<Reply, MoltError> {
        let (o, f) = self.bots_desk()?;
        let brought = Self::bots_brought(o);
        let there = |bot: &str| f.g.customers.values().filter(|(_, c)| c.bot == bot && c.state != CustomerState::Ended).count();
        let bots = f.g.bots.values().map(|(_, b)| BotView {
            rests: Self::bots_rest(&f, &b.bot),
            has_secret: self.bots_secret(o, &b.bot).is_some(),
            customers: count(there(&b.bot)),
            bot: b.bot.clone(),
            provider: b.provider.clone(),
            account: b.account.clone(),
            name: b.name.clone(),
            state: b.state,
            machine: b.machine.clone(),
            too_old_for_lists: self.too_old_for_lists(&b.provider),
            last_contact: self.bots_last_contact(b, &brought, f.now),
        });
        let open = f.g.invites.values().filter_map(|i| if let Fate::Open(i) = &i.fate { Some(i) } else { None });
        let invites = open.map(|i| InviteView {
            invite: i.invite.clone(),
            bot: i.bot.clone(),
            until: i.until,
            second_vote: i.second_vote,
            limits: i.limits,
            to_reveal: self.invite_to_reveal(&i.invite),
        });
        let view = BotsView { synced: o.shelf.meta.synced, bots: bots.collect(), invites: invites.collect(), imports: self.imports_view(o, &f) };
        Ok(Reply::ConsulateBots(Box::new(view)))
    }

    fn bots_load(o: &Open<Bots>) -> Load {
        let mut load = Load::new();
        for (_, e) in o.shelf.roots().filter(|(_, e)| e.life.aside.is_none()) {
            let recs: Vec<&BotRecord> = e.records().map(|h| &h.rec).collect();
            if kind_of(&recs) == Some(Kind::Event) {
                let l = load.entry(e.group.clone()).or_default();
                *l = (l.0 + u32::from(e.life.counts()), l.1.max(e.life.since));
            }
        }
        load
    }

    fn customer_item(&self, o: &Open<Bots>, f: &Facts, c: &CustomerSet, load: &Load, lists: &[Arc<Listed>]) -> CustomerItem {
        let root = hash_of(&customer_root(&c.customer));
        let contact = o.shelf.root(&root).and_then(|e| {
            let recs = self.bots_fitting(f, o, e).0;
            recs.into_iter().find_map(|r| if let BotRecord::Contact(c) = r { Some(&c.said) } else { None })
        });
        let checked = self.name_checked(&c.customer, contact);
        // the members typed it themselves, so nothing checks it
        let typed = c.invite.is_none() && f.g.bots.get(&c.bot).is_some_and(|(_, b)| b.provider == "email");
        let colleague = f.g.bots.get(&c.bot).is_some_and(|(_, b)| b.provider == "teams");
        let context = || contact.map(|c| c.context.clone()).or_else(|| listed_context(lists, &c.customer));
        let address = raw(if typed { context() } else { None });
        let (open, last) = load.get(&c.customer).copied().unwrap_or_default();
        CustomerItem {
            customer: c.customer.clone(),
            address,
            listed_name: if colleague && contact.is_none() { listed_name(lists, &c.customer) } else { None },
            bot: c.bot.clone(),
            gen: c.gen,
            state: c.state,
            limits: c.limits,
            pending: matches!(self.bots_served(o, f, &c.customer), Served::Waits),
            held_until: self.bots_held(o, f, &c.customer),
            reachable: contact.map(|c| c.reachable),
            open,
            last_at: (last > 0).then_some(last),
            external: contact.filter(|_| !checked.withheld).map(|c| Outside {
                untrusted: true,
                name: Some(c.name.0.clone()),
                username: raw(c.username.clone()),
                home: raw(c.home.clone()),
                ..Outside::default()
            }),
            checked,
        }
    }

    /// [`molt_core::Command::ConsulateCustomers`].
    pub(crate) fn cmd_consulate_customers(&self, bot: Option<&str>, after: Option<&str>, search: &str) -> Result<Reply, MoltError> {
        let (o, f) = self.bots_desk()?;
        let load = Self::bots_load(o);
        let theirs = f.g.customers.iter().filter(|(id, (_, c))| bot.map_or(true, |b| c.bot == b) && after.map_or(true, |a| id.as_str() > a));
        let open = f.g.customers.keys().filter_map(|id| load.get(id)).map(|l| l.0).sum();
        let needle = search.trim().to_lowercase();
        let lists = self.bots_all_lists(o, &f, &LISTS_READ);
        let theirs = theirs.map(|(_, (_, c))| self.customer_item(o, &f, c, &load, &lists)).filter(|r| needle.is_empty() || self.customer_found(o, r, &needle));
        let mut rows: Vec<CustomerItem> = theirs.take(PAGE + 1).collect();
        let more = rows.len() > PAGE;
        rows.truncate(PAGE);
        let next = rows.last().filter(|_| more).map(|r| r.customer.clone());
        Ok(Reply::ConsulateCustomers(Box::new(CustomersView { synced: o.shelf.meta.synced, open, rows, next })))
    }

    /// What this caller is not shown is not searched either.
    fn customer_found(&self, o: &Open<Bots>, r: &CustomerItem, needle: &str) -> bool {
        let names = r.external.iter().flat_map(|x| [x.name.as_deref(), x.username.as_deref(), x.home.as_deref()]).flatten();
        let mut it = names.chain(r.address.as_deref()).chain(r.listed_name.as_deref()).chain([r.customer.as_str()]);
        let has = |t: &str| t.to_lowercase().contains(needle);
        // the index holds the beginning of a long one
        let long = |hash, n: &Note| n.text.0.ends_with('…') && matches!(self.bots_full(o, hash), Some(BotRecord::Note(n)) if has(&n.text.0));
        if it.any(has) {
            return true;
        }
        let quotes = self.quotes_of(&r.customer);
        let read = |hash, n: &Note| !self.quote_shut(&quotes, n.at, hash).0;
        notes(o, &r.customer).any(|(hash, n)| read(hash, n) && (has(&n.text.0) || long(hash, n)))
    }

    pub(super) fn quotes_of(&self, customer: &str) -> Quotes {
        let owner = client(customer);
        Quotes { passes: self.reads_unchecked() || self.customers_pass(&owner), before: self.quotes_before(&owner) }
    }

    /// Whether the note or reply `id` of time `at` is withheld, and its name
    /// where a member has to let it through.
    pub(super) fn quote_shut(&self, q: &Quotes, at: u64, id: &Hash) -> (bool, Option<String>) {
        let asks = at < q.before && !self.quote_released(id);
        (!q.passes || asks && !self.reads_unchecked(), asks.then(|| hex::encode(id)))
    }

    fn notes_view(&self, o: &Open<Bots>, customer: &str) -> Vec<NoteView> {
        let quotes = self.quotes_of(customer);
        let mut all: Vec<NoteView> = notes(o, customer)
            .map(|(hash, n)| {
                let (withheld, check_id) = self.quote_shut(&quotes, n.at, hash);
                let full = if withheld { None } else { self.bots_full(o, hash) };
                let text = if let Some(BotRecord::Note(n)) = full { Some(n.text.0) } else { None };
                NoteView { by: n.by.clone(), at: n.at, text, withheld, check_id }
            })
            .collect();
        all.sort_by(|a, b| (a.at, &a.by).cmp(&(b.at, &b.by)));
        all
    }

    /// [`molt_core::Command::ConsulateCustomer`].
    pub(crate) fn cmd_consulate_customer(&self, customer: &str) -> Result<Reply, MoltError> {
        let (o, f) = self.bots_desk()?;
        let unknown = MoltError::Consulate(ConsulateRefusal::Void(VoidReason::UnknownCustomer));
        let of_event = customer.get(..32).and_then(half_of).and_then(|h| self.event_under(&h)).filter(|(id, _)| hex::encode(id) == customer);
        let customer = of_event.map_or(customer, |(_, e)| e.group.as_str());
        let (_, c) = f.g.customers.get(customer).ok_or(unknown)?;
        let (mut events, mut replies) = (Vec::new(), Vec::new());
        for (id, e) in o.shelf.roots().filter(|(_, e)| e.group == customer && e.life.aside.is_none()) {
            let recs = self.bots_fitting(&f, o, e).0;
            match kind_of(&recs) {
                Some(Kind::Event) => {
                    let Some(first) = contents(&recs).map(|c| &c.event.said).min_by(|a, b| event_order(a).cmp(&event_order(b))) else { continue };
                    let (at, ids, name) = event_order(first);
                    events.push(((at, ids, name.to_string()), self.event_view(o, &hex::encode(id), e)));
                }
                Some(Kind::Reply) => replies.extend(self.reply_view(o, &f, e, &hex::encode(id))),
                _ => {}
            }
        }
        events.sort_by(|a, b| a.0.cmp(&b.0));
        replies.sort_by(|a, b| (a.at, &a.reply).cmp(&(b.at, &b.reply)));
        let row = self.customer_item(o, &f, c, &Self::bots_load(o), &self.bots_all_lists(o, &f, &LISTS_READ));
        let events = events.into_iter().filter_map(|(_, e)| e).collect();
        Ok(Reply::ConsulateCustomer(Box::new(CustomerView { row, notes: self.notes_view(o, customer), events, replies })))
    }

    fn event_view(&self, o: &Open<Bots>, id: &str, e: &Entry) -> Option<EventView> {
        let mut out: Option<EventView> = None;
        for h in e.records().filter(|h| !h.inert) {
            let BotRecord::Event(cut) = &h.rec else { continue };
            let said = &cut.event.said;
            let checked = self.content_checked(e, &h.rec);
            let full = if checked.withheld { None } else { self.bots_full(o, &h.hash) };
            let external = if let Some(BotRecord::Event(full)) = full {
                let files = self.files_shown(o, e, &h.rec, false, e.life.counts());
                Some(Outside { untrusted: true, text: raw(full.event.said.text), files, ..Outside::default() })
            } else {
                None
            };
            let content = EventContent { digest: cut.digest.clone(), omitted: said.omitted.clone(), omitted_why: said.omitted_why.clone(), checked, external };
            let view = out.get_or_insert_with(|| EventView {
                event: id.to_string(),
                gen: said.gen,
                at: said.at,
                provider_event: if self.reads_unchecked() { said.provider_event.clone() } else { String::new() },
                edits: said.edits.clone(),
                open: e.life.counts(),
                conflict: false,
                contents: Vec::new(),
            });
            view.contents.push(content);
            view.conflict = view.contents.len() > 1;
        }
        out
    }

    fn reply_view(&self, o: &Open<Bots>, f: &Facts, e: &Entry, id: &str) -> Option<ReplyView> {
        let a = self.act(o, f, id)?;
        let r = a.draft;
        let (withheld, check_id) = self.quote_shut(&self.quotes_of(&r.customer), r.at, &hash_of(id));
        let card = self.proposals.iter().filter(|(_, p)| p.surface == Surface::Consulate && p.state == ProposalState::Proposed);
        let mut card = card.filter(|(_, p)| matches!(molt_core::consulate::check(&p.payload), Ok(ConsulateOp::Reply(x)) if x.version == id));
        let full = if withheld { None } else { self.bots_full(o, &a.hash) };
        let text = if let Some(BotRecord::Reply(r)) = full { raw(r.text) } else { None };
        let files = if withheld { Vec::new() } else { self.files_shown(o, e, &BotRecord::Reply(r.clone()), false, false) };
        let (decided, begun) = (a.until.is_some(), a.delivery.is_begun());
        let mut results = a.delivery.results.clone();
        // nothing checks the messenger's words
        for x in results.values_mut().filter(|_| !self.reads_unchecked()) {
            match x {
                PartResult::Refused { reason } | PartResult::Uncertain { reason } => reason.0.clear(),
                PartResult::Accepted { reference } => reference.clear(),
            }
        }
        if let Some(part) = a.doubt {
            results.insert(part, PartResult::Uncertain { reason: ExtText(String::new()) });
        }
        let stop = if decided || begun { self.act_stops(o, f, &a) } else { None };
        Some(ReplyView {
            reply: id.to_string(),
            by: r.by.clone(),
            at: r.at,
            closes: r.closes.clone(),
            card: card.next().map(|(id, _)| *id),
            decided,
            until: a.until,
            state: a.state,
            seats: a.away.filter(|_| matches!(stop, Some(Stop::Uncertain | Stop::Contradicts))),
            stop,
            parts: a.delivery.parts.as_ref().map(|p| count(p.len())),
            results,
            contradicted: a.delivery.contradicted,
            said_ended: a.delivery.said_ended().filter(|_| a.state == DeliveryState::Uncertain),
            withheld,
            check_id,
            text,
            files,
        })
    }
}
