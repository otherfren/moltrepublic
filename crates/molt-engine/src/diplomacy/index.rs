// SPDX-License-Identifier: GPL-3.0-or-later

//! What Diplomacy looks its records up by. A beat asks for every partner's
//! card and every message's receipt; walking the store for each would read
//! thousands of statements a second.

use std::collections::{BTreeMap, BTreeSet};

use molt_core::diplomacy::{Said, Statement};
use molt_core::ext_store::{DipRecord, Side};
use molt_net::ext_frames::Hash;

use crate::ext_store::shelf::hash_of;

/// Roots by a number that grows, and the root where two share one.
type Newest = BTreeSet<(u32, Hash)>;
/// Messages as a history has them, the newest last: when, and the root
/// [`turned`]. One whose time is not known here yet is last.
type Dated = BTreeSet<(u64, Hash)>;

/// The order of these is the other way round.
fn turned(id: &Hash) -> Hash {
    id.map(|b| !b)
}

/// A statement as held.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Told {
    pub(super) said: Statement,
    pub(super) digest: String,
    ours: bool,
    hex: String,
    /// It has our receipt, and a seat says it sent that.
    receipted: bool,
    answered: bool,
    /// When it came, as the seats that took it in say.
    at: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Row {
    Told(Box<Told>),
    /// The parts of one of our messages.
    Content { peer: String, at: u64 },
    InboxKey,
    /// A link's token; ours, or one we took in.
    Invite(bool),
}

#[derive(Default)]
pub(crate) struct Index {
    rows: BTreeMap<Hash, Row>,
    /// Each root [`turned`].
    cards: BTreeMap<String, Newest>,
    confirms: BTreeMap<String, Newest>,
    /// These by their connection: the partner's key can change.
    separates: BTreeMap<String, BTreeSet<Hash>>,
    /// A partner can say two things under one id.
    messages: BTreeMap<String, BTreeMap<String, BTreeSet<Hash>>>,
    dated: BTreeMap<String, Dated>,
    limits: BTreeMap<String, Newest>,
    rekeys: BTreeMap<String, Newest>,
    own_cards: BTreeMap<String, Newest>,
    own_confirms: BTreeMap<(String, String), Newest>,
    /// Every one by our nonce, whatever key said it to whom.
    own_about: BTreeMap<String, Newest>,
    own_messages: BTreeMap<String, Hash>,
    own_limits: BTreeMap<String, Newest>,
    own_rekeys: BTreeMap<String, Newest>,
    own_digests: BTreeMap<String, Hash>,
    contents: BTreeSet<Hash>,
    /// By their peer.
    dated_contents: BTreeMap<String, Dated>,
    pub(super) inbox_keys: BTreeSet<Hash>,
    pub(super) links: BTreeSet<Hash>,
    pub(super) taken: BTreeSet<Hash>,
    /// A partner's statements by the reference of their receipt.
    receipts: BTreeMap<Hash, Hash>,
    /// Those without our receipt, and those whose receipt nobody sent.
    pub(super) owed: BTreeSet<Hash>,
    pub(super) unsaid: BTreeSet<Hash>,
}

fn cut<K: Ord, S, T>(map: &mut BTreeMap<K, S>, key: &K, f: impl FnOnce(&mut S) -> T, empty: impl Fn(&S) -> bool) {
    if let Some(set) = map.get_mut(key) {
        f(set);
        if empty(set) {
            map.remove(key);
        }
    }
}

fn date(map: &mut BTreeMap<String, Dated>, of: &str, at: (u64, Hash), add: bool) {
    if add {
        map.entry(of.to_string()).or_default().insert(at);
    } else {
        cut(map, &of.to_string(), |s| s.remove(&at), BTreeSet::is_empty);
    }
}

fn read(old: Option<&Row>, records: &mut dyn Iterator<Item = &DipRecord>) -> Option<Row> {
    let (mut told, mut receipted, mut answered, mut at) = (None, false, false, None::<u64>);
    for r in records {
        match r {
            DipRecord::Content(c) => return Some(Row::Content { peer: c.peer.clone(), at: c.at }),
            DipRecord::InboxKey(_) => return Some(Row::InboxKey),
            DipRecord::Invite(i) => return Some(Row::Invite(i.card.is_none())),
            DipRecord::Statement(s) => told = Some((true, &s.stmt)),
            DipRecord::Inbound(i) => told = Some((false, &i.stmt)),
            DipRecord::Receipt(r) => receipted |= r.side == Side::Ours,
            DipRecord::Mark(m) => answered |= m.sent.is_some(),
            DipRecord::Abilities(_) | DipRecord::Logo(_) => return None,
            DipRecord::Arrival(a) => at = Some(at.map_or(a.at, |t| t.min(a.at))),
        }
    }
    let (ours, hex) = told?;
    if let Some(Row::Told(t)) = old.filter(|o| matches!(o, Row::Told(t) if t.hex == *hex)) {
        return Some(Row::Told(Box::new(Told { receipted, answered, at, ..(**t).clone() })));
    }
    let said = Statement::from_bytes(&hex::decode(hex).ok()?).ok()?;
    Some(Row::Told(Box::new(Told { digest: said.digest(), said, ours, hex: hex.clone(), receipted, answered, at })))
}

impl Index {
    pub(super) fn set(&mut self, id: &Hash, records: &mut dyn Iterator<Item = &DipRecord>) {
        let new = read(self.rows.get(id), records);
        if self.rows.get(id) == new.as_ref() {
            return;
        }
        if let Some(old) = self.rows.remove(id) {
            self.change(id, &old, false);
        }
        if let Some(new) = new {
            self.change(id, &new, true);
            self.rows.insert(*id, new);
        }
    }

    fn change(&mut self, id: &Hash, row: &Row, add: bool) {
        let flip = |set: &mut BTreeSet<Hash>, yes: bool| {
            if add && yes { set.insert(*id) } else { set.remove(id) };
        };
        match row {
            Row::Content { peer, at } => {
                flip(&mut self.contents, true);
                date(&mut self.dated_contents, peer, (*at, turned(id)), add);
            }
            Row::InboxKey => flip(&mut self.inbox_keys, true),
            Row::Invite(ours) => {
                flip(&mut self.links, *ours);
                flip(&mut self.taken, !*ours);
            }
            Row::Told(t) => self.tell(id, t, add),
        }
    }

    fn tell(&mut self, id: &Hash, t: &Told, add: bool) {
        let newest = |map: &mut BTreeMap<String, Newest>, key: &str, rev: u32| {
            if add {
                map.entry(key.to_string()).or_default().insert((rev, *id));
            } else {
                cut(map, &key.to_string(), |s| s.remove(&(rev, *id)), BTreeSet::is_empty);
            }
        };
        let (from, to, conn) = (t.said.from(), t.said.to().unwrap_or_default(), t.said.conn().unwrap_or_default());
        if t.ours {
            if add {
                self.own_digests.insert(t.digest.clone(), *id);
            } else {
                self.own_digests.remove(&t.digest);
            }
            match t.said.said() {
                Said::Card(c) => newest(&mut self.own_cards, from, c.rev),
                Said::Confirm { rev, nonce, .. } => {
                    newest(&mut self.own_about, nonce, *rev);
                    let key = (from.to_string(), to.to_string());
                    if add {
                        self.own_confirms.entry(key).or_default().insert((*rev, *id));
                    } else {
                        cut(&mut self.own_confirms, &key, |s| s.remove(&(*rev, *id)), BTreeSet::is_empty);
                    }
                }
                Said::Message { id: m, .. } if add => drop(self.own_messages.insert(m.clone(), *id)),
                Said::Message { id: m, .. } => drop(self.own_messages.remove(m)),
                Said::Limit { rev, .. } => newest(&mut self.own_limits, conn, *rev),
                Said::Rekey { gen, .. } => newest(&mut self.own_rekeys, conn, *gen),
                _ => {}
            }
            return;
        }
        if matches!(t.said.said(), Said::Message { .. }) {
            date(&mut self.dated, conn, (t.at.unwrap_or(u64::MAX), turned(id)), add);
        }
        match t.said.said() {
            Said::Card(c) => {
                let at = (c.rev, turned(id));
                if add {
                    self.cards.entry(from.to_string()).or_default().insert(at);
                } else {
                    cut(&mut self.cards, &from.to_string(), |s| s.remove(&at), BTreeSet::is_empty);
                }
            }
            Said::Confirm { rev, .. } => newest(&mut self.confirms, from, *rev),
            Said::Limit { rev, .. } => newest(&mut self.limits, conn, *rev),
            Said::Rekey { gen, .. } => newest(&mut self.rekeys, conn, *gen),
            Said::Separate if add => drop(self.separates.entry(conn.to_string()).or_default().insert(*id)),
            Said::Separate => cut(&mut self.separates, &conn.to_string(), |s| s.remove(id), BTreeSet::is_empty),
            Said::Message { id: m, .. } if add => {
                self.messages.entry(conn.to_string()).or_default().entry(m.clone()).or_default().insert(*id);
            }
            Said::Message { id: m, .. } => {
                cut(&mut self.messages, &conn.to_string(), |s| cut(s, m, |s| s.remove(id), BTreeSet::is_empty), BTreeMap::is_empty);
            }
            _ => {}
        }
        let Some(receipt) = t.said.receipt().map(|r| hash_of(&r.reference())) else { return };
        if !add {
            self.receipts.remove(&receipt);
            self.owed.remove(id);
            self.unsaid.remove(id);
            return;
        }
        self.receipts.insert(receipt, *id);
        if !t.receipted {
            self.owed.insert(*id);
        } else if !t.answered {
            self.unsaid.insert(*id);
        }
    }

    pub(super) fn told(&self, id: &Hash) -> Option<&Told> {
        match self.rows.get(id)? {
            Row::Told(t) => Some(t),
            _ => None,
        }
    }

    /// A partner's statement.
    pub(super) fn inbound(&self, id: &Hash) -> Option<&Told> {
        self.told(id).filter(|t| !t.ours)
    }

    /// One of ours.
    pub(super) fn own(&self, id: &Hash) -> Option<&Told> {
        self.told(id).filter(|t| t.ours)
    }

    /// The keys that sent a card.
    pub(super) fn carded(&self) -> impl Iterator<Item = &String> {
        self.cards.keys()
    }

    /// The newest last, and of two with one number the lowest digest.
    pub(super) fn cards_of(&self, pk: &str) -> impl DoubleEndedIterator<Item = Hash> + '_ {
        self.cards.get(pk).into_iter().flatten().map(|(_, id)| turned(id))
    }

    pub(super) fn confirms_of(&self, pk: &str) -> impl DoubleEndedIterator<Item = &Hash> {
        self.confirms.get(pk).into_iter().flatten().map(|(_, id)| id)
    }

    /// The notices of one connection.
    pub(super) fn separates_of(&self, conn: &str) -> impl Iterator<Item = &Hash> {
        self.separates.get(conn).into_iter().flatten()
    }

    /// The newest limit that this key of the partner's said.
    pub(super) fn limit_of(&self, conn: &str, from: &str) -> Option<&Hash> {
        self.limits.get(conn)?.iter().rev().map(|(_, id)| id).find(|id| self.inbound(id).is_some_and(|t| t.said.from() == from))
    }

    /// Our confirms that name this nonce of ours, the newest last.
    pub(super) fn own_about(&self, nonce: &str) -> impl DoubleEndedIterator<Item = &Hash> {
        self.own_about.get(nonce).into_iter().flatten().map(|(_, id)| id)
    }

    /// The one of a partner's texts under this id that counts: with our
    /// receipt before without, then the lowest digest. Every seat that has the
    /// same records takes the same.
    pub(super) fn message(&self, conn: &str, id: &str) -> Option<&Hash> {
        self.counts(self.messages.get(conn)?.get(id)?)
    }

    fn counts<'a>(&self, texts: &'a BTreeSet<Hash>) -> Option<&'a Hash> {
        texts.iter().min_by_key(|r| (!self.is_receipted(r), **r))
    }

    /// What a member sees in the place of `s`: the text under its id that
    /// counts, or its sender's newest card.
    pub(super) fn stands_for(&self, s: &Statement) -> Option<Hash> {
        match s.said() {
            Said::Message { id, .. } => self.message(s.conn()?, id).copied(),
            Said::Card(_) => self.cards_of(s.from()).next_back(),
            _ => None,
        }
    }

    pub(super) fn is_receipted(&self, id: &Hash) -> bool {
        self.inbound(id).is_some_and(|t| t.receipted)
    }

    /// Also those that do not count.
    pub(super) fn messages_of(&self, conn: &str) -> impl Iterator<Item = &Hash> {
        self.messages.get(conn).into_iter().flat_map(BTreeMap::values).flatten()
    }

    /// Every text a partner sent under this id.
    pub(super) fn texts_under(&self, conn: &str, id: &str) -> impl Iterator<Item = &Hash> {
        self.messages.get(conn).and_then(|m| m.get(id)).into_iter().flatten()
    }

    /// Every message of a partner, counting or not.
    pub(super) fn all_texts(&self) -> impl Iterator<Item = &Hash> {
        self.messages.values().flat_map(BTreeMap::values).flatten()
    }

    pub(super) fn all_messages(&self) -> impl Iterator<Item = &Hash> {
        self.messages.values().flat_map(BTreeMap::values).filter_map(|texts| self.counts(texts))
    }

    /// The partner's messages that count, the newest first; `false`: its time
    /// is not known here, and these come before all others.
    pub(super) fn latest(&self, conn: &str) -> impl Iterator<Item = (bool, Hash)> + '_ {
        let mut counts: BTreeMap<&str, Option<&Hash>> = BTreeMap::new();
        let all = self.messages.get(conn);
        self.dated.get(conn).into_iter().flatten().rev().filter_map(move |(_, root)| {
            let root = turned(root);
            let t = self.inbound(&root)?;
            let Said::Message { id, .. } = t.said.said() else { return None };
            // once per id: a partner can say many things under one
            let one = *counts.entry(id).or_insert_with(|| self.counts(all?.get(id)?));
            (one == Some(&root)).then_some((t.at.is_some(), root))
        })
    }

    /// Our texts for `peer`, the newest first.
    pub(super) fn latest_contents(&self, peer: &str) -> impl Iterator<Item = Hash> + '_ {
        self.dated_contents.get(peer).into_iter().flatten().rev().map(|(_, root)| turned(root))
    }

    pub(super) fn all_contents(&self) -> impl Iterator<Item = &Hash> {
        self.contents.iter()
    }

    pub(super) fn own_cards_of(&self, key: &str) -> impl DoubleEndedIterator<Item = &Hash> {
        self.own_cards.get(key).into_iter().flatten().map(|(_, id)| id)
    }

    /// Our confirms from `key` for `pk`: the newest of each connection.
    pub(super) fn own_confirms_of(&self, key: &str, pk: &str) -> impl DoubleEndedIterator<Item = &Hash> {
        self.own_confirms.get(&(key.to_string(), pk.to_string())).into_iter().flatten().map(|(_, id)| id)
    }

    /// Our message as signed.
    pub(super) fn own_message(&self, id: &str) -> Option<&Hash> {
        self.own_messages.get(id)
    }

    #[cfg(test)]
    pub(super) fn own_messages(&self) -> usize {
        self.own_messages.len()
    }

    /// Our limits on this connection, as signed.
    pub(super) fn own_limits(&self, conn: &str) -> impl Iterator<Item = &Hash> {
        self.own_limits.get(conn).into_iter().flatten().map(|(_, id)| id)
    }

    /// Our word on this connection of a new key of ours.
    pub(super) fn own_rekeys(&self, conn: &str) -> impl Iterator<Item = &Hash> {
        self.own_rekeys.get(conn).into_iter().flatten().map(|(_, id)| id)
    }

    pub(super) fn all_own_rekeys(&self) -> impl Iterator<Item = &Hash> {
        self.own_rekeys.values().flatten().map(|(_, id)| id)
    }
    /// The partner's word on this connection of new keys, the lowest number
    /// first.
    pub(super) fn rekeys_of(&self, conn: &str) -> impl Iterator<Item = &Hash> {
        self.rekeys.get(conn).into_iter().flatten().map(|(_, id)| id)
    }

    /// Our statement of this digest.
    pub(super) fn own_said(&self, digest: &str) -> Option<&Hash> {
        self.own_digests.get(digest)
    }

    /// The statement that the receipt of this reference acknowledges.
    pub(super) fn receipted_by(&self, reference: &Hash) -> Option<&Hash> {
        self.receipts.get(reference)
    }
}
