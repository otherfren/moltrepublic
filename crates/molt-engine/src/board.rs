// SPDX-License-Identifier: GPL-3.0-or-later

//! The Robo-Scrum boards in the engine (`docs/06_robo_scrum.md` §4.1,
//! §4.6): canonicalization and the precheck at propose, the wire check at
//! ingest, the fold cache over the applied Quests log (the wiki fold-cache
//! precedent), and what a card and the read show.

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};

use molt_core::board_fold::{
    board_canonicalize, board_fold_one, board_precheck, derive, validate_board_wire, BoardsState,
    Derived, FoldStep, StoryStatus,
};
use molt_core::board_marks::prune;
use molt_core::board_review::{advisories, render_acts};
use molt_core::board_view::{board_view_marked, BoardView};
use molt_core::wake::WakeAction;
use molt_core::{MoltError, Surface};
use serde_json::Value;

use crate::State;

/// The fold reads no seat; its `seats` argument stays for the API's sake.
fn no_seats() -> &'static BTreeSet<String> {
    static NONE: BTreeSet<String> = BTreeSet::new();
    &NONE
}

/// The folded boards, kept across reads. A pure derivation of the applied
/// Quests logs: dropping it costs a refold, never a different board.
#[derive(Clone)]
pub(crate) struct BoardCache {
    pub(crate) boards: BoardsState,
    /// Entries folded from the legacy / the chain log (concat order).
    legacy: usize,
    chain: usize,
    epoch: u64,
    /// Applied packages the fold voided, by proposal: the reason.
    void: BTreeMap<u64, String>,
    /// `derive(boards)` for the revision it was taken at.
    derived: Option<(u64, Derived)>,
}

impl BoardCache {
    fn empty(legacy: usize, chain: usize, epoch: u64) -> BoardCache {
        BoardCache {
            boards: BoardsState::default(),
            legacy,
            chain,
            epoch,
            void: BTreeMap::new(),
            derived: None,
        }
    }

    /// THE fold step, for the full fold and the extension alike.
    fn step(&mut self, id: Option<u64>, payload: &Value) {
        if let (FoldStep::Void(reason), Some(id)) = (board_fold_one(&mut self.boards, payload, no_seats()), id) {
            self.void.insert(id, reason.0);
        }
    }

    fn derived_now(&self) -> Option<&Derived> {
        self.derived
            .as_ref()
            .filter(|(rev, _)| *rev == self.boards.rev)
            .map(|(_, d)| d)
    }

    fn derived(&self) -> Cow<'_, Derived> {
        self.derived_now()
            .map_or_else(|| Cow::Owned(derive(&self.boards)), Cow::Borrowed)
    }
}

impl State {
    fn board_lens(&self) -> (usize, usize) {
        (
            self.applied.get(&Surface::Quests).map_or(0, Vec::len),
            self.chain.applied.get(&Surface::Quests).map_or(0, Vec::len),
        )
    }

    fn board_cache_current(&self, c: &BoardCache) -> bool {
        c.epoch == self.applied_epoch && (c.legacy, c.chain) == self.board_lens()
    }

    pub(crate) fn fold_boards(&self) -> BoardCache {
        let (legacy, chain) = self.board_lens();
        let mut cache = BoardCache::empty(legacy, chain, self.applied_epoch);
        for (id, payload) in self.applied_entries(Surface::Quests) {
            cache.step(id, payload);
        }
        cache
    }

    /// [`Self::refresh_board_fold`], then derive unless that is cached.
    pub(crate) fn refresh_board_cache(&mut self) {
        self.refresh_board_fold();
        if let Some(cache) = self.board_cache.as_mut() {
            if cache.derived_now().is_none() {
                cache.derived = Some((cache.boards.rev, derive(&cache.boards)));
            }
        }
    }

    /// Bring the fold up to the current logs: extend it by the appended
    /// entries while the other half stood still, else refold.
    pub(crate) fn refresh_board_fold(&mut self) {
        let (legacy, chain) = self.board_lens();
        let epoch = self.applied_epoch;
        let mut cache = self
            .board_cache
            .take()
            .filter(|c| {
                c.epoch == epoch
                    && ((c.chain == 0 && chain == 0 && c.legacy <= legacy)
                        || (c.legacy == legacy && c.chain <= chain))
            })
            .unwrap_or_else(|| BoardCache::empty(0, 0, epoch));
        let tail = self
            .applied
            .get(&Surface::Quests)
            .into_iter()
            .flatten()
            .skip(cache.legacy)
            .chain(
                self.chain
                    .applied
                    .get(&Surface::Quests)
                    .into_iter()
                    .flatten()
                    .skip(cache.chain),
            )
            .map(|(id, v)| (*id, v));
        let mut dropped = 0;
        for (id, payload) in tail {
            cache.step(id, payload);
            // §6: a mark goes AT the step that closes or removes its task,
            // so a reused id starts clean - a refold steps the same way
            if !self.board_marks.is_empty() {
                dropped += prune(&mut self.board_marks, &cache.boards);
            }
        }
        cache.legacy = legacy;
        cache.chain = chain;
        self.board_cache = Some(cache);
        if dropped > 0 {
            self.emit_session(molt_core::SessionScope::Full);
        }
    }

    /// The cache while it describes the current logs, else a fresh fold.
    pub(crate) fn board_state(&self) -> Cow<'_, BoardCache> {
        match self.board_cache.as_ref() {
            Some(c) if self.board_cache_current(c) => Cow::Borrowed(c),
            _ => Cow::Owned(self.fold_boards()),
        }
    }

    /// The propose door for a `board_ops` package: canonicalize, then
    /// refuse what would void now with the first reason. Returns the minted
    /// ids.
    pub(crate) fn prepare_board_proposal(&mut self, payload: &mut Value) -> Result<Vec<String>, MoltError> {
        let canon = board_canonicalize(payload, &mut || {
            crate::chat::mint_message_id()
                .map(|m| hex::encode(m.0))
                .map_err(|e| e.to_string())
        })
        .map_err(MoltError::BadPayload)?;
        self.refresh_board_cache();
        board_precheck(&self.board_state().boards, &canon.payload, no_seats())
            .map_err(|f| MoltError::BadPayload(f.reason.0))?;
        *payload = canon.payload;
        Ok(canon.minted)
    }

    /// The wire door: the canonical shape only; anything else on Quests,
    /// a `kanban_ops` changeset of an old build included, is dropped.
    pub(crate) fn board_wire_check(&self, payload: &Value) -> Result<(), String> {
        validate_board_wire(payload)
    }

    /// The advisory lines a pending card shows.
    pub(crate) fn board_advisories(&self, payload: &Value) -> Vec<String> {
        advisories(&self.board_state().boards, payload)
    }

    /// A pending package's acts against the current board.
    pub(crate) fn board_rendered(&self, payload: &Value) -> Vec<String> {
        render_acts(&self.board_state().boards, payload)
    }

    /// Why the fold voided this applied package, if it did.
    pub(crate) fn board_void(&self, id: u64) -> Option<String> {
        self.board_state().void.get(&id).cloned()
    }

    /// The typed read.
    pub(crate) fn board_read(&self) -> BoardView {
        let cache = self.board_state();
        board_view_marked(&cache.boards, &cache.derived(), &self.board_marks, &self.member())
    }

    /// The read as the snapshot carries it.
    pub(crate) fn board_view_json(&self) -> Value {
        serde_json::to_value(self.board_read()).unwrap_or(Value::Null)
    }

    /// `read_actions`' board part: every story in progress, in view order.
    pub(crate) fn story_actions(&self) -> Vec<WakeAction> {
        self.board_read()
            .stories
            .into_iter()
            .filter(|s| s.status == StoryStatus::InProgress)
            .map(|s| WakeAction::Story { story: s.id, board: s.board, title: s.title })
            .collect()
    }
}

mod marks;

#[cfg(test)]
mod tests;
