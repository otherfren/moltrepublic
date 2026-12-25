// SPDX-License-Identifier: GPL-3.0-or-later

//! What this seat's check remembers, in a file of its own beside the store.
//! A word counts once it is on the disk; the actor does not wait for that.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::mpsc::{Receiver, TryRecvError};

use molt_core::check::BEING_SAVED;
use molt_core::ext_store::Book;
use molt_core::{MoltError, Reply};
use molt_storage::StorageError;
use serde::{Deserialize, Serialize};
use tokio::sync::oneshot;

use super::shares::Origins;
use super::{Caller, TextId};
use crate::ext_store::shelf::hash_of;
use crate::State;

pub(super) const NOT_KEPT: &str = "not saved, try again";

/// How a text from outside was judged.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Word {
    Ok,
    Rejected,
    /// Let through by this seat's member, in the window or with its key.
    Released,
}

/// A verdict and the content it is about.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Judged {
    /// [`molt_core::check::check_digest`].
    pub(crate) digest: String,
    pub(crate) word: Word,
    pub(crate) at: u64,
}

/// One text.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct Text {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) judged: Option<Judged>,
    /// How often the checker was given it and said nothing.
    pub(crate) tried: u8,
    /// It was due when the checker did its work not at all.
    pub(crate) failed: bool,
    /// The agent's wake for it is still owed, or was given.
    pub(crate) owed: bool,
    pub(crate) told: bool,
    /// A member opened it while agents could not read it: it is news to them.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub(crate) unseen: bool,
}

/// What a partner calls itself, by its key.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct Partner {
    /// Its card's words now, by their id.
    pub(crate) words: String,
    /// Others went before them and never passed: what was said of the partner
    /// may quote these.
    pub(crate) replaced: bool,
}

/// The file.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct Kept {
    /// The switch as this workspace last saw it.
    pub(crate) on: bool,
    /// The republic had the Consulate, and an API key, at some time.
    pub(crate) opened: bool,
    pub(crate) keyed: bool,
    /// It had a DAO key: partners could write to it.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub(crate) partnered: bool,
    /// The first API key, by its id.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) first_key: Option<String>,
    /// The lowest height above which the chain once was another: what it
    /// keeps from there on may be younger than a key it does not show. Never
    /// taken back, whatever key comes later.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) fork: Option<u64>,
    /// By which checker the failures below arose: a keyed hash.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub(crate) checker: String,
    /// By request id.
    pub(crate) texts: BTreeMap<String, Text>,
    /// The partners', by message root or by the id of their words.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub(crate) partner_texts: BTreeMap<String, Text>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub(crate) partners: BTreeMap<String, Partner>,
    /// The votes on a client or partner that were there when a text of its
    /// went without having passed: they may quote it.
    #[serde(skip_serializing_if = "BTreeSet::is_empty")]
    pub(crate) quoting: BTreeSet<u64>,
    /// By share id.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub(crate) shares: Origins,
}

impl Kept {
    pub(crate) fn text(&self, id: &TextId) -> Option<&Text> {
        let of = match id.0 {
            Book::Consulate | Book::Bots => &self.texts,
            Book::Diplomacy => &self.partner_texts,
        };
        of.get(&hex::encode(id.1))
    }

    pub(super) fn entry(&mut self, id: &TextId) -> &mut Text {
        let of = match id.0 {
            Book::Consulate | Book::Bots => &mut self.texts,
            Book::Diplomacy => &mut self.partner_texts,
        };
        of.entry(hex::encode(id.1)).or_default()
    }

    /// Every text of both stores.
    pub(super) fn all_mut(&mut self) -> impl Iterator<Item = &mut Text> {
        self.texts.values_mut().chain(self.partner_texts.values_mut())
    }
}

/// What becomes of a text.
#[derive(Debug, Clone)]
pub(super) enum To {
    /// Judged; `owed`: the agent is to be woken for it.
    Word { judged: Judged, owed: bool, by: Caller },
    /// Back to the queue.
    Again { by: Caller },
}

/// A change that somebody waits for.
pub(super) struct Change {
    pub(super) id: TextId,
    pub(super) to: To,
    pub(super) reply: Option<oneshot::Sender<Result<Reply, MoltError>>>,
}

impl Change {
    fn apply(&self, kept: &mut Kept) {
        let text = kept.entry(&self.id);
        let unseen = text.unseen;
        *text = match &self.to {
            To::Word { judged, owed, .. } => Text { judged: Some(judged.clone()), owed: *owed && !text.told, told: text.told, unseen, ..Text::default() },
            To::Again { .. } => Text { told: text.told, unseen, ..Text::default() },
        };
    }
}

struct Saving {
    rx: Receiver<Result<(), StorageError>>,
    changes: Vec<Change>,
}

/// The file and what is on its way to it.
#[derive(Default)]
pub(crate) struct Keeper {
    pub(crate) kept: Kept,
    waiting: Vec<Change>,
    saving: Option<Saving>,
    dirty: bool,
    failed: bool,
}

impl Keeper {
    /// The file as read at open.
    pub(crate) fn adopt(&mut self, read: Result<Option<Vec<u8>>, StorageError>) {
        let parsed = read.and_then(|bytes| match bytes {
            // serde's error can quote the input
            Some(b) => serde_json::from_slice(&b).map_err(|_| StorageError::Corrupt("checks file".to_string())),
            None => Ok(Kept::default()),
        });
        let kept = parsed.unwrap_or_else(|e| {
            tracing::warn!(error = %e, "checks=unreadable, every text waits again");
            Kept::default()
        });
        *self = Self { kept, ..Self::default() };
    }

    /// Changes what nobody waits for; the next beat saves it.
    pub(crate) fn edit(&mut self, f: impl FnOnce(&mut Kept)) {
        f(&mut self.kept);
        self.dirty = true;
    }

    /// Changes text `id` likewise.
    pub(crate) fn edit_text(&mut self, id: &TextId, f: impl FnOnce(&mut Text)) {
        self.edit(|k| f(k.entry(id)));
    }

    /// A word on `id` is on its way to the disk.
    pub(super) fn is_changing(&self, id: &TextId) -> bool {
        let saving = self.saving.iter().flat_map(|s| &s.changes);
        self.waiting.iter().chain(saving).any(|c| c.id == *id)
    }

    #[cfg(test)]
    pub(crate) fn is_busy(&self) -> bool {
        self.saving.is_some()
    }

    fn take_done(&mut self, wait: bool) -> Option<(Vec<Change>, bool)> {
        let s = self.saving.as_ref()?;
        let gone = || Err(StorageError::Corrupt("the writer is gone".to_string()));
        let done = if wait {
            s.rx.recv().unwrap_or_else(|_| gone())
        } else {
            match s.rx.try_recv() {
                Ok(done) => done,
                Err(TryRecvError::Empty) => return None,
                Err(TryRecvError::Disconnected) => gone(),
            }
        };
        if let Err(e) = &done {
            if !self.failed {
                tracing::error!(error = %e, "checks=not_written");
            }
            self.dirty = true;
        }
        self.failed = done.is_err();
        self.saving.take().map(|s| (s.changes, done.is_ok()))
    }
}

impl State {
    /// Hands `changes` to the writer, as one; the caller hears once they are on
    /// the disk, and nobody hears of them before.
    pub(super) fn check_change(&mut self, changes: Vec<(TextId, To)>) -> Result<Reply, MoltError> {
        if changes.iter().any(|(id, _)| self.check.file.is_changing(id)) {
            return Err(MoltError::Check(BEING_SAVED));
        }
        if self.active.is_none() {
            return Err(MoltError::Check(NOT_KEPT));
        }
        let mut reply = self.deferred_reply.take();
        self.check.file.waiting.extend(changes.into_iter().map(|(id, to)| Change { id, to, reply: reply.take() }));
        self.check_save();
        Ok(Reply::Ack)
    }

    /// Writes what is owed to the file, one write at a time.
    pub(super) fn check_save(&mut self) {
        let f = &mut self.check.file;
        if f.saving.is_some() || (f.waiting.is_empty() && !f.dirty) {
            return;
        }
        let Some(active) = self.active.as_ref() else { return };
        let changes = std::mem::take(&mut f.waiting);
        let mut next = f.kept.clone();
        changes.iter().for_each(|c| c.apply(&mut next));
        let cmd_tx = self.cmd_tx.clone();
        let done = move || {
            if let Some(tx) = cmd_tx.upgrade() {
                crate::try_send_internal(&tx, molt_core::Command::NetCheckKept);
            }
        };
        let rx = serde_json::to_vec(&next).ok().and_then(|plain| active.handle.save_ext_checks(Book::Consulate, plain, done));
        match rx {
            Some(rx) => {
                f.dirty = false;
                f.saving = Some(Saving { rx, changes });
            }
            None => {
                f.dirty = true;
                self.check_done(changes, false);
            }
        }
    }

    /// Drops what was kept of texts that are gone.
    pub(super) fn check_prune(&mut self) {
        let behind = self.ext.open.as_ref().is_some_and(|o| !o.shelf.meta.synced) || self.dip.ext.open.as_ref().is_some_and(|o| !o.shelf.meta.synced);
        if behind {
            // it may lose some until it has caught up
            self.check.pruned = false;
            return;
        }
        if std::mem::replace(&mut self.check.pruned, true) {
            return;
        }
        let kept = &self.check.file.kept;
        let gone = |id: &&String| self.ext.open.as_ref().is_some_and(|o| o.shelf.root(&hash_of(id)).is_none());
        let requests: Vec<String> = kept.texts.keys().filter(gone).cloned().collect();
        let (mut texts, mut keys) = (Vec::new(), Vec::new());
        if let Some((held, partners)) = self.dip_texts_held() {
            texts.extend(kept.partner_texts.keys().filter(|id| !held.contains(&hash_of(id))).cloned());
            keys.extend(kept.partners.keys().filter(|pk| !partners.contains(*pk)).cloned());
        }
        if !(requests.is_empty() && texts.is_empty() && keys.is_empty()) {
            self.check.file.edit(|k| {
                requests.iter().for_each(|id| drop(k.texts.remove(id)));
                texts.iter().for_each(|id| drop(k.partner_texts.remove(id)));
                keys.iter().for_each(|pk| drop(k.partners.remove(pk)));
            });
        }
    }

    /// Takes over what the writer finished. `wait`: until nothing is on its
    /// way.
    pub(crate) fn check_settle(&mut self, wait: bool) {
        while let Some((changes, kept)) = self.check.file.take_done(wait) {
            self.check_done(changes, kept);
            if !self.check.file.waiting.is_empty() {
                self.check_save();
            }
        }
    }

    fn check_done(&mut self, changes: Vec<Change>, kept: bool) {
        if changes.is_empty() {
            return;
        }
        for c in changes {
            if kept {
                c.apply(&mut self.check.file.kept);
                self.check_changed(&c.id, &c.to);
                // its text may have gone meanwhile
                self.check.pruned = false;
            }
            if let Some(reply) = c.reply {
                let _ = reply.send(if kept { Ok(Reply::Ack) } else { Err(MoltError::Check(NOT_KEPT)) });
            }
        }
        if kept {
            self.wake_owed();
            self.emit_session(crate::SessionScope::Full);
        }
    }

    /// Before the workspace closes: nothing said here gets lost, and nobody
    /// is woken any more.
    pub(crate) fn check_flush(&mut self) {
        self.wake_started();
        self.check_write_out();
    }

    /// Waits until everything is written, waking nobody. `false`: it is not.
    pub(super) fn check_write_out(&mut self) -> bool {
        self.check.closing = true;
        self.check_settle(true);
        self.check_save();
        self.check_settle(true);
        self.check.closing = false;
        !self.check.file.dirty
    }
}
