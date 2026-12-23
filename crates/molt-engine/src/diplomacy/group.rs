// SPDX-License-Identifier: GPL-3.0-or-later

//! The surface's group on the chain, read once per head.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use molt_core::diplomacy::{self as dip, Contact, DiplomacyOp, History, Limit, Message, Mode};

use molt_core::{ChainBlock, ChainChange, MembershipOp, Surface};

use crate::chain::finality::AppliedAt;
use crate::State;

/// A connection we ended.
#[derive(Debug, Clone)]
pub(super) struct Ended {
    /// The deciding proposal: the separation, or the purge after it.
    pub(super) id: u64,
    pub(super) contact: Contact,
    pub(super) history: History,
}

/// A decided message.
#[derive(Debug, Clone)]
pub(super) struct Decided {
    pub(super) id: u64,
    pub(super) message: Message,
    /// A vote, or a switch-off, took it back.
    pub(super) cancelled: bool,
}

#[derive(Debug)]
pub(super) struct Group {
    pub(super) contacts: Vec<(u64, Contact)>,
    pub(super) ended: Vec<Ended>,
    pub(super) messages: Vec<Decided>,
    /// Our replies that stand, by the message they answer: partner and id.
    replies: BTreeMap<String, Vec<(String, String)>>,
    /// Every DAO key of ours that the chain still names.
    pub(super) own_keys: BTreeSet<String>,
    /// The same with their generations, the newest last.
    pub(super) keys: Vec<(u32, String)>,
    /// Our latest vote on each connection's size limit.
    pub(super) limits: Vec<(u64, Limit)>,
    /// The votes on the mode this chain still has the blocks of, the current
    /// one last; none if that is older.
    pub(super) modes: Vec<(u64, Mode)>,
    /// The block that last let each seat back in.
    pub(super) restored: BTreeMap<String, u64>,
    /// Where each decision stands, and its block.
    at: BTreeMap<u64, (AppliedAt, String)>,
}

/// A partner DAO by its connection.
#[derive(Clone, Copy)]
pub(super) enum Party<'a> {
    Live(u64, &'a Contact),
    Ended(&'a Ended),
}

impl<'a> Party<'a> {
    pub(super) fn contact(self) -> &'a Contact {
        match self {
            Self::Live(_, c) => c,
            Self::Ended(e) => &e.contact,
        }
    }

    pub(super) fn is_live(self) -> bool {
        matches!(self, Self::Live(..))
    }
}

impl Group {
    pub(super) fn parties(&self) -> impl Iterator<Item = Party<'_>> {
        let live = self.contacts.iter().map(|(id, c)| Party::Live(*id, c));
        live.chain(self.ended.iter().map(Party::Ended))
    }

    pub(super) fn live(&self, pk: &str) -> Option<&Contact> {
        self.contacts.iter().map(|(_, c)| c).find(|c| c.pk == pk)
    }

    /// The connection `peer`.
    pub(super) fn peer(&self, peer: &str) -> Option<Party<'_>> {
        self.parties().find(|p| p.contact().peer == peer)
    }

    pub(super) fn limit(&self, peer: &str) -> Option<&(u64, Limit)> {
        self.limits.iter().find(|(_, l)| l.peer == peer)
    }

    /// Whether a decided reply to message `to` of the connection `peer`
    /// stands, `but` left out.
    pub(super) fn is_answered(&self, peer: &str, to: &str, but: Option<&str>) -> bool {
        self.replies.get(to).is_some_and(|all| all.iter().any(|(p, id)| p == peer && but != Some(id.as_str())))
    }

    pub(super) fn message(&self, id: &str) -> Option<&Decided> {
        self.messages.iter().find(|m| m.message.id == id)
    }
}

/// The group as last read, and the head it was read at.
pub(super) type Read = std::cell::RefCell<Option<(String, Arc<Group>)>>;

impl super::DipRt {
    /// The projection changed.
    pub(crate) fn forget_group(&mut self) {
        self.group = Read::default();
    }
}

impl State {
    pub(super) fn dip_group(&self) -> Arc<Group> {
        let head = self.chain.head.as_ref().map(|h| h.hash.clone()).unwrap_or_default();
        if let Some((at, g)) = self.dip.group.borrow().as_ref() {
            if *at == head {
                return g.clone();
            }
        }
        let g = Arc::new(self.dip_read_group());
        *self.dip.group.borrow_mut() = Some((head, g.clone()));
        g
    }

    fn dip_read_group(&self) -> Group {
        let list = &self.chain.diplomacy.group;
        let mode: Mode = dip::mode_of(list);
        let mut g = Group { contacts: Vec::new(), ended: Vec::new(), messages: Vec::new(), replies: BTreeMap::new(), own_keys: BTreeSet::new(), keys: Vec::new(), limits: Vec::new(), modes: self.dip_modes(&mode), restored: self.dip_restored(), at: BTreeMap::new() };
        let mut cancels = BTreeSet::new();
        let mut ends: BTreeMap<String, (u64, History)> = BTreeMap::new();
        for (id, p) in list {
            match serde_json::from_value(p.clone()) {
                Ok(DiplomacyOp::Contact(c)) => g.contacts.push((*id, c)),
                Ok(DiplomacyOp::Separate(s)) => drop(ends.insert(s.peer, (*id, s.history))),
                Ok(DiplomacyOp::Purge(p)) => drop(ends.insert(p.peer, (*id, History::Delete))),
                Ok(DiplomacyOp::Message(message)) => {
                    let cancelled = mode.closes(message.epoch);
                    g.messages.push(Decided { id: *id, message, cancelled });
                }
                Ok(DiplomacyOp::Cancel(c)) => drop(cancels.insert(c.id)),
                Ok(DiplomacyOp::KeySet(k)) => {
                    g.own_keys.insert(k.key().to_string());
                    g.keys.push((k.gen, k.key().to_string()));
                }
                Ok(DiplomacyOp::Limit(l)) => g.limits.push((*id, l)),
                _ => {}
            }
        }
        g.keys.sort();
        for m in &mut g.messages {
            m.cancelled |= cancels.contains(&m.message.id) || ends.contains_key(&m.message.peer);
        }
        for m in g.messages.iter().filter(|m| !m.cancelled).map(|m| &m.message) {
            if let Some(to) = &m.reply_to {
                g.replies.entry(to.clone()).or_default().push((m.peer.clone(), m.id.clone()));
            }
        }
        let (gone, live) = std::mem::take(&mut g.contacts).into_iter().partition(|(_, c)| ends.contains_key(&c.peer));
        g.contacts = live;
        let end = |(_, contact): (u64, Contact)| ends.get(&contact.peer).map(|(id, history)| Ended { id: *id, history: *history, contact });
        g.ended = Vec::from_iter::<Vec<_>>(gone).into_iter().filter_map(end).collect();
        let ids = g.contacts.iter().map(|(id, _)| *id).chain(g.ended.iter().map(|e| e.id)).chain(g.messages.iter().map(|m| m.id)).chain(g.limits.iter().map(|(id, _)| *id)).chain(g.modes.iter().map(|(id, _)| *id));
        g.at = ids
            .map(|id| {
                let at = self.applied_at(id);
                let block = if let AppliedAt::Held(h) = at { self.dip_block(h) } else { String::new() };
                (id, (at, block))
            })
            .collect();
        g
    }

    fn dip_restored(&self) -> BTreeMap<String, u64> {
        let of = |b: &ChainBlock| match &b.change {
            ChainChange::Membership { op: MembershipOp::Restored, member, .. } => Some((member.clone(), b.height)),
            _ => None,
        };
        self.chain.blocks.iter().filter_map(of).collect()
    }

    fn dip_modes(&self, current: &Mode) -> Vec<(u64, Mode)> {
        let mut out: Vec<(u64, Mode)> = Vec::new();
        for b in &self.chain.blocks {
            let ChainChange::Applied { proposal_id, surface: Surface::Diplomacy, payload } = &b.change else { continue };
            let Ok(DiplomacyOp::Mode(m)) = serde_json::from_value(payload.clone()) else { continue };
            if self.diplomacy_effect(*proposal_id) == Some(dip::Effect::Took) {
                out.push((*proposal_id, m));
            }
        }
        if out.last().is_some_and(|(_, m)| m == current) { out } else { Vec::new() }
    }

    /// [`State::applied_at`] and the block's id.
    pub(super) fn dip_applied(&self, id: u64) -> (AppliedAt, String) {
        let known = self.dip_group().at.get(&id).cloned();
        known.unwrap_or_else(|| (self.applied_at(id), String::new()))
    }
}
