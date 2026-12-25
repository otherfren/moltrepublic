// SPDX-License-Identifier: GPL-3.0-or-later

//! This seat's own records on their way out: what came from outside waits in
//! a line per client, the DAO's own in one beside them.

use std::collections::{BTreeMap, VecDeque};
use std::ops::Bound;

use molt_net::ext_frames::Hash;

/// Own records waiting to go out; a summary repairs what falls off.
pub(crate) const OUTBOX_MAX: usize = 1_024;

struct Waits {
    root: Hash,
    hash: Hash,
    /// The step that makes it durable.
    step: u64,
}

/// Every second turn is the DAO's, the others go round the clients.
#[derive(Default)]
pub(crate) struct Outbox {
    dao: VecDeque<Waits>,
    clients: BTreeMap<String, VecDeque<Waits>>,
    dao_next: bool,
    /// The client whose turn it was.
    last: String,
}

impl Outbox {
    pub(crate) fn len(&self) -> usize {
        self.dao.len() + self.clients.values().map(VecDeque::len).sum::<usize>()
    }

    /// Queues a record of `root` in the line of `client`, or in the one where
    /// another of that root still waits: peers can do nothing with it before.
    pub(crate) fn push(&mut self, client: Option<&str>, root: Hash, (hash, step): (Hash, u64)) {
        let behind = self.clients.iter().find(|(_, q)| q.iter().any(|w| w.root == root)).map(|(key, _)| key.clone());
        let line = match behind.or_else(|| client.map(str::to_string)) {
            Some(key) => self.clients.entry(key).or_default(),
            None => &mut self.dao,
        };
        line.push_back(Waits { root, hash, step });
        if self.len() > OUTBOX_MAX {
            let longest = self.clients.iter().max_by_key(|(_, q)| q.len()).filter(|(_, q)| q.len() >= self.dao.len());
            let longest = longest.map(|(key, _)| key.clone());
            self.take(longest.as_deref());
        }
    }

    /// The next one that is `on_disk`.
    pub(crate) fn pop(&mut self, on_disk: impl Fn(u64) -> bool) -> Option<Hash> {
        let line = self.next_line(on_disk)?;
        self.dao_next = line.is_some();
        if let Some(key) = &line {
            self.last.clone_from(key);
        }
        self.take(line.as_deref())
    }

    pub(crate) fn is_ready(&self, on_disk: impl Fn(u64) -> bool) -> bool {
        self.next_line(on_disk).is_some()
    }

    /// `None` within: the DAO's own line.
    fn next_line(&self, on_disk: impl Fn(u64) -> bool) -> Option<Option<String>> {
        let ready = |q: &VecDeque<Waits>| q.front().is_some_and(|w| on_disk(w.step));
        let later = (Bound::Excluded(self.last.as_str()), Bound::Unbounded);
        let turn = self.clients.range::<str, _>(later).chain(&self.clients).find(|(_, q)| ready(q));
        match turn {
            _ if ready(&self.dao) && (self.dao_next || turn.is_none()) => Some(None),
            turn => turn.map(|(key, _)| Some(key.clone())),
        }
    }

    fn take(&mut self, line: Option<&str>) -> Option<Hash> {
        let Some(key) = line else { return self.dao.pop_front().map(|w| w.hash) };
        let q = self.clients.get_mut(key)?;
        let first = q.pop_front();
        if q.is_empty() {
            self.clients.remove(key);
        }
        first.map(|w| w.hash)
    }
}
