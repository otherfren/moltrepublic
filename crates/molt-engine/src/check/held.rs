// SPDX-License-Identifier: GPL-3.0-or-later

//! What becomes of a text from outside that goes without having passed: a
//! request, a partner's message, card or name, a customer's message or name. The votes there are then on its
//! client or partner may quote it, and stay withheld. Whose each held text is
//! stands on the disk before the text may go, so a stop in between loses
//! nothing; and nothing is concluded while a store catches up.

use std::collections::{BTreeMap, BTreeSet};

use molt_core::check::is_checkable;
use molt_core::ext_store::Book;
use molt_core::{ChannelRef, ProposalId, ProposalState, Surface};
use molt_net::ext_frames::Hash;
use serde_json::Value;

use super::kept::Word;
use super::{talks_of_card, About, TextId};
use crate::diplomacy::check::{client, Talk};
use crate::diplomacy::Diplomacy;
use crate::ext_store::bots::texts::is_customer;
use crate::ext_store::consulate::{request_of, Consulate};
use crate::ext_store::shelf::RootEntry;
use crate::ext_store::{Open, Rules};
use crate::State;

/// Whose a text is, or whom a vote is about: an API key, or a partner by its
/// connection and its key. Empty: nobody can tell, so it is anybody's.
pub(crate) type Owners = BTreeSet<String>;

/// How often the noted votes are looked through.
const PRUNE_SECS: u64 = 60;

/// The texts one store holds.
#[derive(Default)]
pub(crate) struct HeldTexts {
    pub(crate) texts: BTreeMap<Hash, Owners>,
    /// The names a vote ever gave a partner, as far as votes and chain tell,
    /// and whether each is still in use.
    pub(crate) names: Vec<(Hash, Owners, bool)>,
}

/// How the file names text `id`.
pub(super) fn name(id: &TextId) -> String {
    let store = match id.0 {
        Book::Consulate => "c",
        Book::Diplomacy => "d",
        Book::Bots => "b",
    };
    format!("{store}{}", hex::encode(id.1))
}

/// The other way round.
fn named(name: &str) -> Option<TextId> {
    let (store, id) = name.split_at_checked(1)?;
    let id = hex::decode(id).ok()?.try_into().ok()?;
    match store {
        "c" => Some((Book::Consulate, id)),
        "d" => Some((Book::Diplomacy, id)),
        "b" => Some((Book::Bots, id)),
        _ => None,
    }
}

fn concerns(text: &Owners, vote: &Owners) -> bool {
    text.is_empty() || !text.is_disjoint(vote)
}

impl State {
    fn text_passed(&self, id: &TextId) -> bool {
        self.check.file.kept.text(id).and_then(|t| t.judged.as_ref()).is_some_and(|j| j.word != Word::Rejected)
    }

    /// Whether text `id` of `of` may be deleted: it passed, or the disk says
    /// that it was here.
    pub(crate) fn text_may_go(&self, id: &TextId, of: &Owners) -> bool {
        self.active.is_none() || self.text_passed(id) || self.check.file.is_noted(id, of)
    }

    /// The same for the rejected files of `e`, which go with it.
    pub(crate) fn files_may_go<B: Rules>(&self, e: &RootEntry<B::Rec, B::Life>, of: &Owners) -> bool {
        self.refused_files::<B>(e).all(|id| self.text_may_go(&id, of))
    }

    /// Whom a vote on a client or partner as such is about.
    fn vote_is_on(&self, surface: Surface, payload: &Value) -> Option<(Book, Owners)> {
        match surface {
            Surface::Consulate => match talks_of_card(payload) {
                About::Client(key) => Some((Book::Consulate, Owners::from([key]))),
                About::Customers(owner) => Some((Book::Bots, Owners::from([owner]))),
                _ => None,
            },
            Surface::Diplomacy => match self.dip_talk(payload) {
                Talk::Peer { peer, named } => Some((Book::Diplomacy, named.map(|(pk, _)| pk).into_iter().chain([client(&peer)]).collect())),
                Talk::Contact { peer, pk, .. } => Some((Book::Diplomacy, Owners::from([client(&peer), pk]))),
                _ => None,
            },
            _ => None,
        }
    }

    /// Every such vote, open or decided.
    fn votes_on_clients(&self) -> Vec<(u64, Book, Owners)> {
        let open = self.proposals.iter().map(|(id, p)| (*id, p.surface, &p.payload));
        let requests = self.chain.consulate.group.iter().map(|(id, p)| (*id, Surface::Consulate, p));
        let messages = self.chain.diplomacy.group.iter().map(|(id, p)| (*id, Surface::Diplomacy, p));
        let of = |(id, surface, p)| self.vote_is_on(surface, p).map(|(book, of)| (id, book, of));
        open.chain(requests).chain(messages).filter_map(of).collect()
    }

    /// Whether a workspace without a checks file, as from a backup, may have
    /// had one that said what went: it has a vote on a client or partner, or a
    /// discussion whose card is not here.
    pub(super) fn may_have_lost_checks(&self) -> bool {
        let outside = self.consulate_enabled() || self.diplomacy_enabled() || !self.chain.consulate.group.is_empty() || !self.chain.diplomacy.group.is_empty();
        let cardless = |c: &ChannelRef| matches!(c, ChannelRef::Patch { .. }) && matches!(self.talks_of(c), About::Unknown);
        !self.votes_on_clients().is_empty() || outside && self.chat.iter().any(|m| cardless(&m.channel))
    }

    /// Whether what is said of vote `id` may quote a text that went without
    /// having passed.
    pub(super) fn may_quote_a_gone_text(&self, id: u64, surface: Surface, payload: &Value) -> bool {
        let kept = &self.check.file.kept;
        if kept.quoting.contains_key(&id) {
            return true;
        }
        let Some((book, of)) = self.vote_is_on(surface, payload) else { return false };
        kept.lost_any || self.text_went(book, &of)
    }

    /// What a member wrote of customer `owner` before this time may quote a
    /// text that went without having passed.
    pub(crate) fn quotes_before(&self, owner: &str) -> u64 {
        let kept = &self.check.file.kept;
        if !self.session.settings.consulate_check {
            return 0;
        }
        if kept.lost_any || self.text_went(Book::Bots, &Owners::from([owner.to_string()])) {
            return u64::MAX;
        }
        kept.customers_lost.get(owner).map_or(0, |at| at.saturating_add(1))
    }

    /// A member let note or reply `id` through.
    pub(crate) fn quote_released(&self, id: &Hash) -> bool {
        self.text_passed(&(Book::Bots, *id))
    }

    /// Whom of the customers `lost` is about, or all: up to now, and up to the
    /// latest a member wrote of them, whatever their clock said.
    fn customers_losing(&self, lost: &[Owners], all: bool, now: u64) -> BTreeMap<String, u64> {
        let mut out = self.check.file.kept.customers_lost.clone();
        let theirs = |c: &String| lost.iter().any(|of| of.contains(c));
        if !all && !lost.iter().flatten().any(|c| is_customer(c)) {
            return out;
        }
        let known = self.customers_known();
        out.extend(known.iter().filter(|c| all || theirs(c)).map(|c| (c.clone(), now)));
        for (owner, at) in self.customers_quotes().into_values().filter(|(c, _)| all || theirs(c)) {
            out.entry(owner).and_modify(|to| *to = at.max(*to));
        }
        out.retain(|c, _| known.contains(c));
        out
    }

    /// Whether one went that the beat has not settled yet.
    fn text_went(&self, book: Book, of: &Owners) -> bool {
        let kept = &self.check.file.kept;
        let its = kept.held.iter().filter(|(_, whose)| concerns(whose, of)).filter_map(|(n, _)| named(n));
        let mut its = its.filter(|id| id.0 == book && !self.text_passed(id)).map(|id| id.1);
        match book {
            Book::Bots => {
                let Some(o) = self.ext_bots.open.as_ref() else { return its.next().is_some() };
                let mut held = None;
                its.any(|id| !held.get_or_insert_with(|| self.customers_held(o)).texts.contains_key(&id))
            }
            Book::Consulate => its.any(|id| self.ext.open.as_ref().map_or(true, |o| o.shelf.root(&id).is_none())),
            Book::Diplomacy => {
                let Some(o) = self.dip.ext.open.as_ref() else { return its.next().is_some() };
                let mut held = None;
                let mut gone = |id: &Hash| o.shelf.root(id).is_none() && !held.get_or_insert_with(|| self.dip_held(o)).texts.contains_key(id);
                its.any(|id| gone(&id)) || self.dip_names_ever().iter().any(|(id, whose, used)| !used && concerns(whose, of) && self.name_is_lost(id))
            }
        }
    }

    /// A name no longer in use never passed, and nobody noted that yet.
    fn name_is_lost(&self, id: &Hash) -> bool {
        !self.check.file.kept.names_gone.contains(&hex::encode(id)) && !self.text_passed(&(Book::Diplomacy, *id))
    }

    /// A rejected file counts beside its text: what is said may quote either.
    fn requests_held(&self, o: &Open<Consulate>) -> HeldTexts {
        let mut texts: BTreeMap<Hash, Owners> = BTreeMap::new();
        for (id, e) in o.shelf.roots() {
            let Some(r) = request_of(e) else { continue };
            for id in self.refused_files::<Consulate>(e).map(|f| f.1).chain([*id]) {
                texts.entry(id).or_default().insert(r.key.clone());
            }
        }
        HeldTexts { texts, names: Vec::new() }
    }

    /// The end of a store's beat: notes whose the texts are that it holds, and
    /// the votes that may quote one it held before.
    pub(crate) fn note_held(&mut self, book: Book) {
        let found = match book {
            Book::Consulate => self.ext.open.as_ref().map(|o| (self.requests_held(o), self.ext_caught_up().is_some())),
            Book::Diplomacy => self.dip.ext.open.as_ref().map(|o| (self.dip_held(o), o.shelf.meta.synced)),
            Book::Bots => self.ext_bots.open.as_ref().map(|o| (self.customers_held(o), o.shelf.meta.synced)),
        };
        let Some((found, synced)) = found else { return };
        let kept = &self.check.file.kept;
        let mut held: BTreeMap<String, Owners> = BTreeMap::new();
        for (id, mut of) in found.texts {
            let id = (book, id);
            if !self.text_passed(&id) {
                let name = name(&id);
                of.extend(kept.held.get(&name).into_iter().flatten().cloned());
                held.insert(name, of);
            }
        }
        let mut lost: Vec<Owners> = Vec::new();
        for (name, of) in &kept.held {
            let Some(id) = named(name) else { continue };
            if id.0 != book || !synced {
                held.entry(name.clone()).or_insert_with(|| of.clone());
            } else if !held.contains_key(name) && !self.text_passed(&id) {
                lost.push(of.clone());
            }
        }
        let mut names_gone = kept.names_gone.clone();
        if book == Book::Diplomacy && synced {
            names_gone.clear();
            for (id, of, used) in found.names {
                if used {
                    continue;
                }
                if self.name_is_lost(&id) {
                    lost.push(of);
                }
                names_gone.insert(hex::encode(id));
            }
        }
        let all = kept.lost_any && self.stores_settled();
        let now = self.presence_now();
        let mut quoting = kept.quoting.clone();
        if all || !lost.is_empty() {
            let on = self.votes_on_clients().into_iter();
            let on = on.filter(|(_, b, of)| all || *b == book && lost.iter().any(|whose| concerns(whose, of)));
            quoting.extend(on.map(|(id, _, _)| (id, now)));
        }
        let lost_any = kept.lost_any && !all;
        let files = |book| self.outside_files(book).into_iter().map(move |f| ((book, f.id), f.file));
        // any of these may have been rejected
        let books = [Book::Consulate, Book::Diplomacy, Book::Bots].into_iter().filter(|_| all);
        let doubted: Vec<TextId> = books.flat_map(files).filter(|(id, f)| is_checkable(f) && !self.judged(id)).map(|(id, _)| id).collect();
        // what a member sends on needs its word also once it went here
        let ours = self.members_files(book);
        let sent_on: Vec<TextId> = files(book).map(|(id, _)| id).filter(|id| ours.contains(&id.1) && kept.text(id).is_none()).collect();
        let losing = self.customers_losing(&lost, all, now);
        if (&held, &names_gone, &quoting, &losing, lost_any) != (&kept.held, &kept.names_gone, &kept.quoting, &kept.customers_lost, kept.lost_any) {
            let to = (held, names_gone, quoting, losing, lost_any);
            self.check.file.edit(|k| (k.held, k.names_gone, k.quoting, k.customers_lost, k.lost_any) = to);
            self.check_save();
        }
        if !(doubted.is_empty() && sent_on.is_empty()) {
            self.check.file.edit(|k| {
                for id in &sent_on {
                    k.entry(id);
                }
                doubted.iter().for_each(|id| k.entry(id).refused = true);
            });
            self.check_save();
        }
    }

    /// Lets go of a noted vote nobody can read anything of here any more: it is
    /// decided, no message of its discussion is held and no file shared there,
    /// and one still under way would be too old to be taken.
    pub(crate) fn prune_quoting(&mut self, now: u64) {
        if now.abs_diff(self.check.quoting_at) < PRUNE_SECS || self.check.file.kept.quoting.is_empty() {
            return;
        }
        self.check.quoting_at = now;
        let vote = |c: &ChannelRef| if let ChannelRef::Patch { id: ProposalId(id) } = c { Some(*id) } else { None };
        let kept = &self.check.file.kept;
        let said = self.chat.iter().filter_map(|m| vote(&m.channel));
        let read: BTreeSet<u64> = said.chain(kept.shares.values().filter_map(|o| vote(o.channel()?))).collect();
        let open = |id: &u64| self.proposals.get(id).is_some_and(|p| p.state == ProposalState::Proposed);
        let cutoff = self.compaction_cutoff(now);
        let over = kept.quoting.iter().filter(|(id, at)| **at < cutoff && !open(id) && !read.contains(id));
        let over: Vec<u64> = over.map(|(id, _)| *id).collect();
        if !over.is_empty() {
            self.check.file.edit(|k| k.quoting.retain(|id, _| !over.contains(id)));
        }
    }

    /// [`State::text_may_go`] for a text of a partner's record `id`.
    pub(crate) fn dip_may_go(&self, o: &Open<Diplomacy>, id: &Hash) -> bool {
        let files = |of: &Owners| o.shelf.root(id).map_or(true, |e| self.files_may_go::<Diplomacy>(e, of));
        self.dip_text_of(o, id).map_or(true, |(text, of)| self.text_may_go(&(Book::Diplomacy, text), &of) && files(&of))
    }
}
