// SPDX-License-Identifier: GPL-3.0-or-later

//! What partners did that waits for a seat, for `read_actions` and the wake
//! reason `external`.

use std::collections::BTreeSet;

use molt_core::diplomacy::{ModeValue, Said};
use molt_core::wake::{PartnerNews, WakeAction};
use molt_core::{ProposalState, Surface};
use molt_net::dip_frames::Hash;

use super::book::{arrivals, Diplomacy};
use super::contact::{came_by, cards, Signed};
use crate::ext_store::shelf::hash_of;
use crate::ext_store::Open;
use crate::State;

impl State {
    /// The DAOs that came by a link and are no contacts.
    pub(super) fn dip_drafts(&self, o: &Open<Diplomacy>) -> Vec<(String, Signed)> {
        let (g, ix) = (self.dip_group(), o.shelf.index());
        // the card of one we ended stays until it knows
        let linked = |pk: &str| ix.links.iter().chain(&ix.taken).any(|r| came_by(o, pk, &hex::encode(r)));
        let ours = |pk: &str| g.contacts.iter().any(|(_, c)| self.dip_cards(o, c, pk));
        let known = |pk: &str| ours(pk) || g.live(pk).is_some() || g.ended.iter().any(|e| e.contact.pk == pk) && !linked(pk);
        cards(o).filter(|(pk, _)| !known(pk)).collect()
    }

    /// The entries that stand for `news`.
    pub(crate) fn partner_shown(&self, news: &BTreeSet<Hash>) -> BTreeSet<Hash> {
        let ix = self.dip.ext.open.as_ref().map(|o| o.shelf.index());
        news.iter().map(|r| ix.and_then(|ix| ix.stands_for(&ix.inbound(r)?.said)).unwrap_or(*r)).collect()
    }

    /// What partners did that waits for this seat, the oldest first, and the
    /// record that says it.
    pub(crate) fn partner_news(&self) -> Vec<(Hash, WakeAction)> {
        let Some(o) = self.dip.ext.open.as_ref().filter(|o| o.shelf.meta.synced) else { return Vec::new() };
        if !self.diplomacy_enabled() || self.diplomacy_mode().value == ModeValue::Off {
            return Vec::new();
        }
        let (ix, g) = (o.shelf.index(), self.dip_group());
        let open = |op: &str, name: &str, value: &str| {
            self.proposals.values().any(|p| {
                let text = |k: &str| p.payload.get(k).and_then(serde_json::Value::as_str);
                p.surface == Surface::Diplomacy && p.state == ProposalState::Proposed && text("op") == Some(op) && text(name) == Some(value)
            })
        };
        let mut out: Vec<(Hash, WakeAction)> = Vec::new();
        let mut add = |root: &Hash, news: PartnerNews, id: String| {
            let since = o.shelf.root(root).map_or(0, |e| e.life.since);
            out.push((*root, WakeAction::Partner { news, id, since }));
        };
        for root in ix.all_messages() {
            if o.shelf.root(root).is_some_and(|e| e.life.unread) {
                add(root, PartnerNews::Message, hex::encode(root));
            }
        }
        for (_, c) in &g.contacts {
            let Some(conn) = self.dip_conn(o, c) else { continue };
            if let Some(root) = ix.separates_of(&conn).next().filter(|_| !open("separate", "peer", &c.peer)) {
                add(root, PartnerNews::Ended, c.peer.clone());
                continue;
            }
            for key in self.dip_announced(o, c).iter().filter(|k| !open("contact", "pk", k)) {
                let says = |r: &&Hash| ix.inbound(r).is_some_and(|t| t.said.from() == c.pk && matches!(t.said.said(), Said::Rekey { key: k, .. } if k == key));
                if let Some(root) = ix.rekeys_of(&conn).find(says) {
                    add(root, PartnerNews::Key, c.peer.clone());
                }
            }
        }
        for (pk, s) in self.dip_drafts(o) {
            let Some(root) = ix.cards_of(&pk).next_back() else { continue };
            // one this DAO took in itself is no news to it
            let imported = o.shelf.root(&root).is_some_and(|e| arrivals(e).filter_map(|a| a.invite.as_ref()).any(|r| ix.taken.contains(&hash_of(r))));
            if !imported && !open("contact", "pk", &pk) {
                add(&root, PartnerNews::Hello, s.digest);
            }
        }
        out.sort_by_key(|(root, a)| (if let WakeAction::Partner { since, .. } = a { *since } else { 0 }, *root));
        out
    }
}
