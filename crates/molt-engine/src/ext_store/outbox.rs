// SPDX-License-Identifier: GPL-3.0-or-later

//! This seat's own records on their way out: what came from outside waits in
//! a line per client, the DAO's own in one beside them.

use std::collections::{BTreeMap, VecDeque};
use std::ops::Bound;

use molt_net::ext_frames::Hash;

/// Own records waiting to go out; a summary repairs what falls off.
pub(crate) const OUTBOX_MAX: usize = 1_024;

/// A record's name and the step that makes it durable.
type Waits = (Hash, u64);

/// A request and what is about it: peers can do little with a part.
struct Unit {
    root: Hash,
    records: VecDeque<Waits>,
}

/// Every second turn is the DAO's, the others go round the clients. A turn is
/// a [`Unit`], or one record of the DAO's.
pub(crate) struct Outbox {
    dao: VecDeque<Waits>,
    clients: BTreeMap<String, VecDeque<Unit>>,
    dao_next: bool,
    /// The client whose turn it was, and whether its first unit is under way.
    last: String,
    under_way: bool,
    pub(crate) max: usize,
}

impl Default for Outbox {
    fn default() -> Self {
        Self { dao: VecDeque::new(), clients: BTreeMap::new(), dao_next: false, last: String::new(), under_way: false, max: OUTBOX_MAX }
    }
}

fn records(line: &VecDeque<Unit>) -> usize {
    line.iter().map(|u| u.records.len()).sum()
}

impl Outbox {
    pub(crate) fn len(&self) -> usize {
        self.dao.len() + self.clients.values().map(records).sum::<usize>()
    }

    /// Queues a record of `root` with the others of it that still wait, else
    /// in the line of `client`.
    pub(crate) fn push(&mut self, client: Option<&str>, root: Hash, record: Waits) {
        if let Some(unit) = self.clients.values_mut().flatten().find(|u| u.root == root) {
            unit.records.push_back(record);
        } else if let Some(key) = client {
            self.clients.entry(key.to_string()).or_default().push_back(Unit { root, records: [record].into() });
        } else {
            self.dao.push_back(record);
        }
        if self.len() > self.max {
            self.drop_oldest();
        }
    }

    /// Of the longest line, whole.
    fn drop_oldest(&mut self) {
        let longest = self.clients.iter_mut().map(|(key, q)| (records(q), key, q)).max_by_key(|(n, ..)| *n);
        match longest {
            Some((n, key, q)) if n >= self.dao.len() => {
                // not the rest of what is half out
                let half = self.under_way && *key == self.last && q.len() > 1;
                q.remove(usize::from(half));
                self.under_way &= half || *key != self.last;
                self.clients.retain(|_, q| !q.is_empty());
            }
            _ => {
                self.dao.pop_front();
            }
        }
    }

    /// The next one that is `on_disk`.
    pub(crate) fn pop(&mut self, on_disk: impl Fn(u64) -> bool) -> Option<Hash> {
        let Some(key) = self.next_line(on_disk)? else {
            self.dao_next = false;
            return self.dao.pop_front().map(|(hash, _)| hash);
        };
        self.dao_next = true;
        let line = self.clients.get_mut(&key)?;
        let unit = line.front_mut()?;
        let (hash, _) = unit.records.pop_front()?;
        self.under_way = !unit.records.is_empty();
        if !self.under_way {
            line.pop_front();
        }
        if line.is_empty() {
            self.clients.remove(&key);
        }
        self.last = key;
        Some(hash)
    }

    pub(crate) fn is_ready(&self, on_disk: impl Fn(u64) -> bool) -> bool {
        self.next_line(on_disk).is_some()
    }

    /// `None` within: the DAO's own line.
    fn next_line(&self, on_disk: impl Fn(u64) -> bool) -> Option<Option<String>> {
        let first = |q: &VecDeque<Waits>| q.front().is_some_and(|(_, step)| on_disk(*step));
        let ready = |q: &VecDeque<Unit>| q.front().is_some_and(|u| first(&u.records));
        if self.under_way && self.clients.get(&self.last).is_some_and(ready) {
            return Some(Some(self.last.clone()));
        }
        let later = (Bound::Excluded(self.last.as_str()), Bound::Unbounded);
        let turn = self.clients.range::<str, _>(later).chain(&self.clients).find(|(_, q)| ready(q));
        match turn {
            _ if first(&self.dao) && (self.dao_next || turn.is_none()) => Some(None),
            turn => turn.map(|(key, _)| Some(key.clone())),
        }
    }
}
