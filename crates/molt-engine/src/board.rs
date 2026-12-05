// SPDX-License-Identifier: GPL-3.0-or-later

//! The Robo-Scrum boards in the engine (`docs_archive/robo_scrum/robo_scrum_plan.md` §4.1,
//! §4.6): canonicalization and the precheck at propose, the wire check at
//! ingest, the fold cache over the applied Quests log (the wiki fold-cache
//! precedent), and what a card and the read show.

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};

use molt_core::board_fold::{
    board_canonicalize, board_dry_run, board_fold_one, board_precheck, derive, short_id, validate_board_wire,
    wait_closes, BoardsState, Derived, FoldStep, Id, StoryStatus,
};
use molt_core::board_review::{advisories, render_acts, WOULD_VOID_PREFIX};
use molt_core::board_view::{board_view, board_view_marked, BoardView, StoryKindView};
use molt_core::datetime::fmt_datetime;
use molt_core::wake::{board_wakes, waits_due, BoardWake, WaitDue, WakeAction};
use molt_core::{MoltError, Surface};
use serde_json::Value;

use crate::State;

/// The clock gate's refusal; a standing approval meets it on every head move.
pub(crate) const WAIT_NOT_DUE: &str = "wait story not due";

/// The fold reads no seat; its `seats` argument stays for the API's sake.
fn no_seats() -> &'static BTreeSet<String> {
    static NONE: BTreeSet<String> = BTreeSet::new();
    &NONE
}

#[cfg(test)]
thread_local! {
    /// Fold steps taken on this thread (cost tests).
    pub(crate) static FOLD_STEPS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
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
    /// Stories a package removed: their id never names a story chat again
    /// (`docs_archive/robo_scrum/robo_scrum_plan.md` §6).
    pub(crate) gone: BTreeSet<Id>,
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
            gone: BTreeSet::new(),
        }
    }

    /// THE fold step, for the full fold and the extension alike. It drops
    /// no task mark: the block may still be swapped out (§4.5).
    fn step(&mut self, id: Option<u64>, payload: &Value) {
        #[cfg(test)]
        FOLD_STEPS.with(|c| c.set(c.get() + 1));
        let removes = payload["acts"]
            .as_array()
            .is_some_and(|acts| acts.iter().any(|a| matches!(a["act"].as_str(), Some("story_remove" | "board_remove"))));
        let before: Vec<Id> = if removes { self.boards.stories.keys().cloned().collect() } else { Vec::new() };
        if let (FoldStep::Void(reason), Some(id)) = (board_fold_one(&mut self.boards, payload, no_seats()), id) {
            self.void.insert(id, reason.0);
        }
        for story in before {
            if !self.boards.stories.contains_key(&story) {
                self.gone.insert(story);
            }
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
        for (id, payload) in tail {
            cache.step(id, payload);
        }
        cache.legacy = legacy;
        cache.chain = chain;
        self.board_cache = Some(cache);
    }

    /// The wake events of the applied Quests package `id` (C§8): the board
    /// before it against the board after it. Leaves the fold at `id`; an
    /// entry folded past already costs a refold up to it.
    pub(crate) fn board_wakes_of(&mut self, id: u64) -> Vec<BoardWake> {
        let (legacy, _) = self.board_lens();
        let Some(at) = self
            .chain
            .applied
            .get(&Surface::Quests)
            .and_then(|v| v.iter().rposition(|(i, _)| *i == Some(id)))
        else {
            return Vec::new();
        };
        let epoch = self.applied_epoch;
        let mut cache = self
            .board_cache
            .take()
            .filter(|c| c.epoch == epoch && c.legacy == legacy && c.chain <= at)
            .unwrap_or_else(|| {
                let mut c = BoardCache::empty(legacy, 0, epoch);
                for (pid, payload) in self.applied.get(&Surface::Quests).into_iter().flatten() {
                    c.step(*pid, payload);
                }
                c
            });
        let entries = self.chain.applied.get(&Surface::Quests).map_or(&[][..], Vec::as_slice);
        for (pid, payload) in &entries[cache.chain..at] {
            cache.step(*pid, payload);
        }
        let before = cache.boards.clone();
        let (pid, payload) = &entries[at];
        cache.step(*pid, payload);
        cache.chain = at + 1;
        let wakes = board_wakes(&before, &cache.boards);
        self.board_cache = Some(cache);
        wakes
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
        if let Some(why) = self.board_refusal(&canon.payload) {
            return Err(MoltError::BadPayload(why));
        }
        *payload = canon.payload;
        Ok(canon.minted)
    }

    /// [`molt_core::Command::BoardPreview`]: one pass of the fold over the
    /// draft, the offers for its next act, and what propose would refuse.
    pub(crate) fn cmd_board_preview(&mut self, payload: Value) -> Result<molt_core::Reply, MoltError> {
        let empty = payload["acts"].as_array().is_some_and(Vec::is_empty);
        let canon = if empty {
            None
        } else {
            Some(
                board_canonicalize(&payload, &mut || {
                    crate::chat::mint_message_id()
                        .map(|m| hex::encode(m.0))
                        .map_err(|e| e.to_string())
                })
                .map_err(MoltError::BadPayload)?
                .payload,
            )
        };
        self.refresh_board_cache();
        // too large for the relays: refused before the fold runs over it
        let oversize = canon.as_ref().and_then(|p| self.board_size_refusal(p));
        let cache = self.board_state();
        let dry = board_dry_run(&cache.boards, if oversize.is_some() { None } else { canon.as_ref() })
            .map_err(MoltError::BadPayload)?;
        let mut view = board_view_marked(&dry.state, &derive(&dry.state), &self.board_marks, &self.member());
        self.annotate_story_chats(&mut view, &cache.gone);
        let advisories: Vec<String> = dry.void.iter().map(|f| format!("{WOULD_VOID_PREFIX}{}", f.reason.0)).collect();
        let refusals: Vec<String> = match (&canon, oversize) {
            (_, Some(why)) => vec![why],
            (Some(p), None) if advisories.is_empty() => self.wait_not_due(p).into_iter().collect(),
            _ => Vec::new(),
        };
        Ok(molt_core::Reply::BoardPreview { view, advisories, refusals, offers: dry.offers })
    }

    /// Why this seat refuses to propose a canonical package that applies:
    /// the clock gate, then the transport size. Propose and preview share it.
    pub(crate) fn board_refusal(&self, payload: &Value) -> Option<String> {
        self.wait_not_due(payload).or_else(|| self.board_size_refusal(payload))
    }

    /// The transport size refusal of a canonical package.
    pub(crate) fn board_size_refusal(&self, payload: &Value) -> Option<String> {
        match crate::proposals::validate_payload_fits(Surface::Quests, payload, &self.roster(), self.lock_enabled()) {
            Ok(()) => None,
            Err(MoltError::BadPayload(m)) => Some(m),
            Err(e) => Some(e.to_string()),
        }
    }

    /// The clock gate (C§2.4): a wait story this package closes before its
    /// `at` by THIS seat's clock. Propose and sign only; the chain never checks.
    pub(crate) fn wait_not_due(&self, payload: &Value) -> Option<String> {
        let now = i64::try_from(self.presence_now()).unwrap_or(i64::MAX);
        wait_closes(&self.board_state().boards, payload)
            .into_iter()
            .find(|(_, at)| at.and_utc().timestamp() > now)
            .map(|(id, at)| format!("{WAIT_NOT_DUE}: {} {}", short_id(&id), fmt_datetime(at)))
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

    /// The typed read, each story with its chat (D2).
    pub(crate) fn board_read(&self) -> BoardView {
        let cache = self.board_state();
        let mut view = board_view_marked(&cache.boards, &cache.derived(), &self.board_marks, &self.member());
        self.annotate_story_chats(&mut view, &cache.gone);
        view
    }

    /// The board alone: no chats, no marks.
    fn board_read_plain(&self) -> BoardView {
        let cache = self.board_state();
        board_view(&cache.boards, &cache.derived())
    }

    /// The read as the snapshot carries it.
    pub(crate) fn board_view_json(&self) -> Value {
        serde_json::to_value(self.board_read()).unwrap_or(Value::Null)
    }

    /// The wait stories in progress whose `at` is reached at `now`.
    pub(crate) fn waits_due(&self, now: u64) -> Vec<WaitDue> {
        let cache = self.board_state();
        waits_due(&cache.boards, &cache.derived(), now)
    }

    /// `read_actions`' board part: the wait stories due, then every work
    /// story in progress in view order; a wait story not yet due is no action.
    pub(crate) fn story_actions(&self, now: u64) -> Vec<WakeAction> {
        let mut out: Vec<WakeAction> = self
            .waits_due(now)
            .into_iter()
            .map(|w| WakeAction::WaitDue { story: w.story, board: w.board, title: w.title, at: w.at })
            .collect();
        out.extend(
            self.board_read_plain()
                .stories
                .into_iter()
                .filter(|s| s.status == StoryStatus::InProgress && matches!(s.kind, StoryKindView::Work { .. }))
                .map(|s| WakeAction::Story { story: s.id, board: s.board, title: s.title }),
        );
        out
    }
}

mod marks;

#[cfg(test)]
pub(crate) use marks::NOT_THE_SEATS_DEVICE;

#[cfg(test)]
mod tests;

#[cfg(test)]
mod clock_tests;
