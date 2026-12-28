// SPDX-License-Identifier: GPL-3.0-or-later

//! Files independent of the log. Only the last value for each target survives a refusal.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use molt_core::WorkspacePrefs;
use zeroize::Zeroizing;

use crate::log_tail::{LogState, RETRY};
use crate::{OpenedWorkspace, StorageError};

#[derive(PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Cache {
    Wiki,
    Vault,
    Payload(String),
}

impl Cache {
    fn remove(&self, ws: &OpenedWorkspace) -> Result<(), StorageError> {
        match self {
            Self::Wiki => ws.remove_wiki_base(),
            Self::Vault => ws.remove_vault_base(),
            Self::Payload(id) => ws.remove_vault_payload(id),
        }
    }
}

type Image = Option<(String, Vec<u8>)>;

#[derive(PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Key {
    Prefs,
    Name,
    Logo,
    Avatar(String),
    Wakes,
    Board,
    Wiki,
    Scan,
}

pub(super) enum Write {
    Prefs(Box<WorkspacePrefs>),
    Name(String),
    Logo(Image),
    Avatar(String, Image),
    Wakes(Vec<String>),
    Board(String),
    Wiki(String),
    Scan(Zeroizing<Vec<u8>>),
}

impl Write {
    pub(super) fn key(&self) -> Key {
        match self {
            Self::Prefs(_) => Key::Prefs,
            Self::Name(_) => Key::Name,
            Self::Logo(_) => Key::Logo,
            Self::Avatar(stem, _) => Key::Avatar(stem.clone()),
            Self::Wakes(_) => Key::Wakes,
            Self::Board(_) => Key::Board,
            Self::Wiki(_) => Key::Wiki,
            Self::Scan(_) => Key::Scan,
        }
    }

    fn write(&mut self, ws: &mut OpenedWorkspace) -> Result<(), StorageError> {
        match self {
            Self::Prefs(p) => ws.store_prefs(p),
            Self::Name(name) => ws.set_display_name(name),
            Self::Logo(image) => ws.store_logo(image),
            Self::Avatar(stem, image) => ws.store_avatar(stem, image),
            Self::Wakes(keys) => ws.write_board_wakes(keys),
            Self::Board(draft) => ws.write_board_draft(draft),
            Self::Wiki(draft) => ws.write_wiki_draft(draft),
            Self::Scan(bytes) => ws.write_wallet_scan(bytes),
        }
    }
}

#[derive(Default)]
pub(super) struct Files {
    writes: BTreeMap<Key, Write>,
    removals: BTreeSet<Cache>,
    tried: Option<Instant>,
}

impl Files {
    pub(super) fn wait(&self) -> Option<Duration> {
        self.tried.map(|at| RETRY.saturating_sub(at.elapsed()))
    }

    fn publish(&mut self, state: &LogState) {
        let owed = !self.writes.is_empty() || !self.removals.is_empty();
        if owed {
            self.tried.get_or_insert_with(Instant::now);
        } else {
            self.tried = None;
        }
        state.wakes_unwritten.store(self.writes.contains_key(&Key::Wakes), Ordering::SeqCst);
        state.files_failed.store(owed, Ordering::SeqCst);
    }

    pub(super) fn save(&mut self, ws: &mut OpenedWorkspace, state: &LogState, mut value: Write) {
        let old = if self.writes.is_empty() { None } else { self.writes.get_mut(&value.key()) };
        if let Some(old) = old {
            *old = value;
            // The checker sends the current budget explicitly on its own beat.
            if matches!(old, Write::Wakes(_)) && old.write(ws).is_ok() {
                self.writes.remove(&Key::Wakes);
                self.publish(state);
            }
        } else if let Err(e) = value.write(ws) {
            tracing::error!(error = %e, "storage writer: file write failed");
            self.writes.insert(value.key(), value);
            self.publish(state);
        }
    }

    /// A replacement supersedes an owed deletion at rename, even if its sync fails.
    pub(super) fn persist(
        &mut self,
        ws: &OpenedWorkspace,
        state: &LogState,
        cache: Cache,
        bytes: Option<Vec<u8>>,
    ) -> bool {
        let result = match &bytes {
            None => cache.remove(ws),
            Some(b) => match &cache {
                Cache::Wiki => ws.write_wiki_base(b),
                Cache::Vault => ws.write_vault_base(b),
                Cache::Payload(id) => ws.write_vault_payload(id, b),
            },
        };
        if matches!(result, Ok(()) | Err(StorageError::InPlace(_))) {
            self.removals.remove(&cache);
        }
        if let Err(e) = &result {
            tracing::error!(error = %e, "storage writer: cache update failed");
            if bytes.is_none() {
                self.removals.insert(cache);
            }
        }
        self.publish(state);
        result.is_ok()
    }

    pub(super) fn retry(&mut self, ws: &mut OpenedWorkspace, state: &LogState) {
        if self.tried.take().is_none() {
            return;
        }
        self.writes.retain(|_, value| value.write(ws).is_err());
        self.removals.retain(|cache| cache.remove(ws).is_err());
        self.publish(state);
    }
}
