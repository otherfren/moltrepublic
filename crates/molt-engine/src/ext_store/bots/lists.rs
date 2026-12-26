// SPDX-License-Identifier: GPL-3.0-or-later

//! The lists of customers to take over, a bridge's or mail addresses a member
//! typed: what they say, and what of them still comes in.

use std::collections::BTreeMap;
use std::sync::Arc;

use molt_core::consulate::bots::{self, BotState, CustomerState, ImportAdmit, ImportSet, Imported, CUSTOMERS_MAX, IMPORT_PART};
use molt_core::consulate::bridge::{context_id, customer_id, is_typed_address};
use molt_core::consulate::desk::{ImportAddress, ImportStep, ImportView};
use molt_core::consulate::export::Export;
use molt_core::consulate::{self, ConsulateOp, ConsulateRefusal, ModeValue, VoidReason};
use molt_core::ext_store::bots::{customer_root, list_root, BotRecord};
use molt_core::ext_store::ExtText;
use molt_core::{ProposalState, Surface};
use molt_net::ext_frames::Hash;
use serde_json::Value;

use super::ground::{Facts, Ground};
use super::{hash_of, Bots, Entry};
use crate::ext_store::Open;
use crate::State;

/// Lists kept as read; more are read anew.
const READ_MAX: usize = 16;
/// How long an import whose list is not here may still go on.
const LIST_WAIT_SECS: u64 = 86_400;

/// A list as the chain and the bridge name its customers.
pub(crate) struct Listed {
    /// The pieces it was read from.
    pieces: Vec<Hash>,
    pub(super) customers: Vec<Imported>,
    contexts: BTreeMap<String, ExtText>,
    /// Its bot is the one it was made for, and a card can show what it says.
    sound: bool,
}

/// An open import as this seat first saw it, and the part that is due.
#[derive(Debug, Clone, Copy)]
pub(super) struct Seen {
    first: u64,
    part: Option<u32>,
    since: u64,
}

/// A part the seats let in by themselves now.
pub(super) struct Due {
    pub(super) list: Hash,
    pub(super) part: ImportAdmit,
    /// This seat gave the list.
    pub(super) own: bool,
}

fn part_of(l: &Listed, part: u32) -> Option<&[Imported]> {
    l.customers.chunks(IMPORT_PART).nth(usize::try_from(part).ok()?)
}

fn known(g: &Ground, part: &[Imported]) -> bool {
    part.iter().any(|c| g.customers.contains_key(&c.customer))
}

/// The chat id or address of `customer`, where a list tells it. Their id is
/// made of it, so it does not matter whose list it is.
pub(super) fn listed_context(lists: &[Arc<Listed>], customer: &str) -> Option<ExtText> {
    lists.iter().find_map(|l| l.contexts.get(customer).cloned())
}

impl State {
    /// The list with `digest`, put together from the pieces one member gave.
    fn bots_export(&self, o: &Open<Bots>, e: &Entry, digest: &str) -> Option<Export> {
        let pieces: Vec<_> = e.records().filter_map(|h| if let BotRecord::List(l) = &h.rec { Some((l, h.hash)) } else { None }).collect();
        let mut seats: Vec<&str> = pieces.iter().map(|(l, _)| l.by.as_str()).collect();
        seats.sort_unstable();
        seats.dedup();
        seats.into_iter().find_map(|by| {
            let mut theirs: Vec<_> = pieces.iter().filter(|(l, _)| l.by == by).collect();
            theirs.sort_by_key(|(l, _)| l.part);
            let whole = theirs.iter().enumerate().all(|(n, (l, _))| {
                usize::try_from(l.part) == Ok(n) && usize::try_from(l.parts) == Ok(theirs.len())
            });
            let mut json = String::new();
            for (_, hash) in theirs.iter().filter(|_| whole) {
                // the index has a cut one
                let BotRecord::List(l) = self.bots_full(o, hash)? else { return None };
                json.push_str(&l.json.0);
            }
            Export::read(json.as_bytes()).ok().filter(|x| x.digest == digest)
        })
    }

    /// The list under root `id`; `None`: not all of it, or not the bot's
    /// secret, is here.
    fn bots_read_list(&self, o: &Open<Bots>, f: &Facts, id: &Hash) -> Option<Arc<Listed>> {
        let e = o.shelf.root(id)?;
        let (bot, digest) = e.records().find_map(|h| if let BotRecord::List(l) = &h.rec { Some((&l.bot, &l.digest)) } else { None })?;
        let mut pieces: Vec<Hash> = e.records().map(|h| h.hash).collect();
        pieces.sort_unstable();
        if let Some(l) = self.bots_lists_read.borrow().get(id).filter(|l| l.pieces == pieces) {
            return Some(l.clone());
        }
        let secret = self.bots_secret(o, bot)?;
        let (_, b) = f.g.bots.get(bot)?;
        let list = self.bots_export(o, e, digest)?;
        let (mut customers, mut contexts) = (Vec::new(), BTreeMap::new());
        for c in list.customers {
            let customer = customer_id(bot, &context_id(&secret, &b.provider, &b.account, &c.context.0));
            customers.push(Imported { customer: customer.clone(), state: c.state });
            contexts.insert(customer, c.context);
        }
        let shows = |c: &ExtText| b.provider != "email" || (is_typed_address(&c.0) && c.0 != b.account);
        let sound = list.provider == b.provider && list.account == b.account && contexts.values().all(shows);
        let l = Arc::new(Listed { pieces, customers, contexts, sound });
        let mut read = self.bots_lists_read.borrow_mut();
        if read.len() >= READ_MAX {
            read.clear();
        }
        read.insert(*id, l.clone());
        Some(l)
    }

    /// The customers of a list as the chain names them, in its order.
    pub(super) fn bots_listed(&self, o: &Open<Bots>, f: &Facts, bot: &str, digest: &str) -> Result<Arc<Listed>, ConsulateRefusal> {
        f.g.bots.get(bot).ok_or(ConsulateRefusal::NothingAsks)?;
        let l = self.bots_read_list(o, f, &hash_of(&list_root(bot, digest))).ok_or(ConsulateRefusal::ContentAwaited)?;
        if l.sound { Ok(l) } else { Err(ConsulateRefusal::NotTheList) }
    }

    /// Why a list for `bot` with `customers` leads nowhere now.
    pub(super) fn bots_import_blocker(&self, o: &Open<Bots>, f: &Facts, bot: &str, customers: &[Imported]) -> Option<ConsulateRefusal> {
        if known(&f.g, customers) {
            return Some(ConsulateRefusal::Void(VoidReason::CustomerKnown));
        }
        self.import_goes_on(o, f, bot).then_some(ConsulateRefusal::VoteOpen)
    }

    /// Whether the open import of `bot` can still let somebody in: another
    /// would replace it, and its people would silently never come.
    fn import_goes_on(&self, o: &Open<Bots>, f: &Facts, bot: &str) -> bool {
        let Some((set, parts)) = bots::open_import(&self.chain.consulate.group, bot) else { return false };
        match self.bots_listed(o, f, bot, &set.digest) {
            Ok(l) => !self.import_is_down(o, &set) && self.next_part(f, &set, &parts, &l).is_some(),
            Err(ConsulateRefusal::ContentAwaited) => {
                let first = self.bots_door.imports.get(&set.import).map_or(f.now, |s| s.first);
                f.now < first.saturating_add(LIST_WAIT_SECS)
            }
            Err(_) => false,
        }
    }

    /// The lowest part of an import that is missing and that the chain would
    /// take.
    fn next_part(&self, f: &Facts, set: &ImportSet, parts: &std::collections::BTreeSet<u32>, l: &Listed) -> Option<ImportAdmit> {
        let there = f.g.customers.values().filter(|(_, c)| c.state != CustomerState::Ended).count();
        if l.customers.len() != usize::try_from(set.count).ok()? {
            return None;
        }
        (0..u32::try_from(set.parts()).ok()?).filter(|p| !parts.contains(p)).find_map(|part| {
            let customers = part_of(l, part).filter(|c| !known(&f.g, c) && there + c.len() <= CUSTOMERS_MAX)?.to_vec();
            Some(ImportAdmit { import: set.import.clone(), bot: set.bot.clone(), part, customers })
        })
    }

    /// The members voted a part of it down.
    fn import_is_down(&self, o: &Open<Bots>, set: &ImportSet) -> bool {
        let e = o.shelf.root(&hash_of(&list_root(&set.bot, &set.digest)));
        // the same list may have come under another import before
        let its = |card: &u64| self.proposals.get(card).map_or(true, |p| p.payload.get("import").and_then(Value::as_str) == Some(&set.import));
        e.and_then(|e| e.life.decided).as_ref().is_some_and(its)
    }

    /// Notes since when each open import is here, and its part that is due.
    pub(super) fn bots_watch_imports(&mut self, now: u64) {
        let group = &self.chain.consulate.group;
        let mut seen = BTreeMap::new();
        for set in bots::imports(group) {
            let part = self.bots_door.imports.get(&set.import).copied();
            seen.insert(set.import, part.unwrap_or(Seen { first: now, part: None, since: now }));
        }
        self.bots_door.imports = seen;
    }

    /// The parts of the open imports the seats let in now, one of each: the
    /// vote on the list decided it, and nothing of it is new.
    pub(super) fn parts_due(&self, o: &Open<Bots>, f: &Facts) -> Vec<Due> {
        if f.g.mode.value != ModeValue::On {
            return Vec::new();
        }
        let me = self.member();
        let on = f.g.bots.values().filter(|(_, b)| b.state == BotState::On);
        on.filter_map(|(_, b)| {
            let (set, parts) = bots::open_import(&self.chain.consulate.group, &b.bot)?;
            let l = self.bots_listed(o, f, &b.bot, &set.digest).ok()?;
            let part = self.next_part(f, &set, &parts, &l).filter(|_| !self.import_is_down(o, &set))?;
            let list = hash_of(&list_root(&b.bot, &set.digest));
            let own = o.shelf.root(&list)?.records().any(|h| matches!(&h.rec, BotRecord::List(l) if l.by == me));
            Some(Due { list, part, own })
        })
        .collect()
    }

    /// Since when `part` is due here. The turns count from there: after a vote
    /// of days, or a part that took long, all of them would be over at once.
    pub(super) fn part_since(&mut self, part: &ImportAdmit, now: u64) -> u64 {
        let first = Seen { first: now, part: None, since: now };
        let seen = self.bots_door.imports.entry(part.import.clone()).or_insert(first);
        if seen.part != Some(part.part) {
            (seen.part, seen.since) = (Some(part.part), now);
        }
        seen.since
    }

    /// Whether `a` is a part of an open import: no member is asked for it. One
    /// that is not of the list asks for a no.
    pub(super) fn part_asks_nobody(&self, f: &Facts, a: &ImportAdmit) -> bool {
        use ConsulateRefusal as Why;
        let open = bots::open_import(&self.chain.consulate.group, &a.bot).is_some_and(|(s, parts)| s.import == a.import && !parts.contains(&a.part));
        open && matches!(self.bots_import_op_blocker(f, &ConsulateOp::ImportAdmit(a.clone())), None | Some(Why::ContentAwaited | Why::StoreBehind))
    }

    /// Whether the card on part `a` came to its end: its people are in, or its
    /// import was replaced.
    pub(super) fn part_is_over(&self, a: &ImportAdmit) -> bool {
        let group = &self.chain.consulate.group;
        let open = bots::open_import(group, &a.bot);
        open.is_some_and(|(s, _)| s.import != a.import) || known(&self.bots_ground(), &a.customers)
    }

    /// Drops what was read of a list that is gone.
    pub(super) fn bots_forget_lists(&self) {
        let o = self.bots_open();
        self.bots_lists_read.borrow_mut().retain(|id, _| o.is_some_and(|o| o.shelf.root(id).is_some()));
    }

    /// Every list that can be read here.
    pub(super) fn bots_all_lists(&self, o: &Open<Bots>, f: &Facts) -> Vec<Arc<Listed>> {
        let is_list = |e: &Entry| matches!(e.records().next().map(|h| &h.rec), Some(BotRecord::List(_)));
        o.shelf.roots().filter(|(_, e)| is_list(e)).filter_map(|(id, _)| self.bots_read_list(o, f, id)).collect()
    }

    /// Whether list `id` names somebody who is a customer and of whom the
    /// bridge has not told: nobody else could say the address. The other
    /// messengers' bridges bring theirs along.
    pub(super) fn list_is_needed(&self, o: &Open<Bots>, f: &Facts, id: &Hash, bot: &str) -> bool {
        if !f.g.bots.get(bot).is_some_and(|(_, b)| b.provider == "email" && b.state != BotState::Ended) {
            return false;
        }
        if self.bots_secret(o, bot).is_none() {
            return true;
        }
        let Some(l) = self.bots_read_list(o, f, id) else { return false };
        let told = |customer: &str| {
            let e = o.shelf.root(&hash_of(&customer_root(customer)));
            e.is_some_and(|e| e.records().any(|h| !h.inert && matches!(h.rec, BotRecord::Contact(_))))
        };
        l.customers.iter().any(|c| f.g.standing(&c.customer) && !told(&c.customer))
    }

    /// The lists put to the vote or being taken in, for the members.
    pub(super) fn imports_view(&self, o: &Open<Bots>, f: &Facts) -> Vec<ImportView> {
        let view = |set: &ImportSet, step: ImportStep, card: Option<u64>| {
            let l = self.bots_read_list(o, f, &hash_of(&list_root(&set.bot, &set.digest)));
            let mail = f.g.bots.get(&set.bot).is_some_and(|(_, b)| b.provider == "email");
            let addresses = l.iter().filter(|_| mail).flat_map(|l| l.customers.iter().filter_map(|c| {
                let address = l.contexts.get(&c.customer)?.0.clone();
                Some(ImportAddress { address, known: f.g.customers.contains_key(&c.customer) })
            }));
            let addresses = addresses.collect();
            ImportView { import: set.import.clone(), bot: set.bot.clone(), count: set.count, step, card, held: l.is_some(), addresses }
        };
        let open = bots::imports(&self.chain.consulate.group);
        let open = open.iter().map(|set| {
            let step = if self.import_goes_on(o, f, &set.bot) { ImportStep::Open } else { ImportStep::Stuck };
            view(set, step, None)
        });
        let mut cards: Vec<(u64, ImportSet)> = self
            .proposals
            .iter()
            .filter(|(_, p)| p.surface == Surface::Consulate && p.state == ProposalState::Proposed)
            .filter(|(_, p)| p.payload.get("op").and_then(Value::as_str) == Some("import_set"))
            .filter_map(|(id, p)| if let Ok(ConsulateOp::ImportSet(i)) = consulate::check(&p.payload) { Some((*id, i)) } else { None })
            .collect();
        cards.sort_by_key(|(id, _)| *id);
        open.chain(cards.iter().map(|(id, set)| view(set, ImportStep::Voting, Some(*id)))).collect()
    }

    /// Why this seat does not sign one of the two operations of an import.
    pub(super) fn bots_import_op_blocker(&self, f: &Facts, op: &ConsulateOp) -> Option<ConsulateRefusal> {
        let o = match self.bots_open().filter(|o| o.is_current()) {
            Some(o) => o,
            None => return Some(ConsulateRefusal::StoreBehind),
        };
        match op {
            ConsulateOp::ImportSet(i) => match self.bots_listed(o, f, &i.bot, &i.digest) {
                Ok(l) if usize::try_from(i.count) != Ok(l.customers.len()) => Some(ConsulateRefusal::NotTheList),
                Ok(l) => self.bots_import_blocker(o, f, &i.bot, &l.customers),
                Err(why) => Some(why),
            },
            ConsulateOp::ImportAdmit(a) => {
                let (set, _) = bots::open_import(&self.chain.consulate.group, &a.bot).filter(|(s, _)| s.import == a.import)?;
                match self.bots_listed(o, f, &a.bot, &set.digest) {
                    Ok(l) => (part_of(&l, a.part) != Some(a.customers.as_slice())).then_some(ConsulateRefusal::NotTheList),
                    Err(why) => Some(why),
                }
            }
            _ => None,
        }
    }
}

#[cfg(test)]
impl State {
    /// Every seat has waited for the others.
    pub(crate) fn bots_turns_are_over(&mut self) {
        self.bots_door.imports.values_mut().for_each(|s| s.since = 0);
    }
}
