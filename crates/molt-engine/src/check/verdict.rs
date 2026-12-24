// SPDX-License-Identifier: GPL-3.0-or-later

//! What waits for the checker, and its word on it. The queue is every open
//! request without a verdict, so nothing else needs to be kept.

use std::collections::{BTreeMap, BTreeSet};

use molt_core::check::{check_digest, CheckItem, CheckResult, CheckState};
use molt_core::ext_store::{Book, ExtRecord};
use molt_core::wake::EXTERNAL_REASON;
use molt_core::{MoltError, Reply};
use molt_net::ext_frames::Hash;

use super::runner::{Runner, DAILY_MAX};
use super::Caller;
use crate::ext_store::consulate::{request_of, Entry, Judged, Word};
use crate::ext_store::shelf::hash_of;
use crate::ext_store::Open;
use crate::State;

/// A text handed out and not judged goes out again after this.
const SERVE_AGAIN_SECS: u64 = 120;

const NOT_THE_CHECKER: &str = "only the checker's key";
const NOT_THE_WINDOW: &str = "a text is released in the window";
const UNKNOWN: &str = "no such text here";
const OTHER_CONTENT: &str = "the digest is not this content's";
const JUDGED: &str = "already judged";
const NOT_RELEASABLE: &str = "only a rejected or failed text is released";
const NOT_WAITING: &str = "this text waits for no check";
const NOT_KEPT: &str = "not saved, try again";

/// What this seat remembers of the check beside its verdicts.
#[derive(Default)]
pub(crate) struct Checks {
    /// When each text last went out.
    served: BTreeMap<Hash, u64>,
    /// How many runs ended without a word on a text, and when it is due again.
    pub(super) failed: BTreeMap<Hash, (u32, u64)>,
    pub(crate) runner: Runner,
    /// Key, command and switch as last seen.
    seen: Option<(String, String, bool)>,
    /// Votes nobody was woken for: a withheld text is behind them.
    pub(super) held_votes: BTreeSet<u64>,
    /// The wakes a former session still owed were looked for.
    pub(super) owed_seen: bool,
}

impl Checks {
    /// Forgets what belongs to the workspace.
    pub(crate) fn reset_workspace(&mut self) {
        self.served.clear();
        self.failed.clear();
        self.held_votes.clear();
        self.owed_seen = false;
        self.runner.reset_workspace();
    }
}

impl State {
    /// The checker's key; none if a file gave it another group's.
    pub(crate) fn check_key(&self) -> &str {
        let s = &self.session.settings;
        let key = s.mcp_check_token.as_str();
        if key == s.mcp_token || key == s.mcp_read_token { "" } else { key }
    }

    /// A checker's key and its command are there, and the seat key without
    /// which no endpoint listens.
    pub(crate) fn check_ready(&self) -> bool {
        !self.session.settings.mcp_token.is_empty() && !self.check_key().is_empty() && !self.session.settings.consulate_check_command.trim().is_empty()
    }

    /// Logs who changed what of the check, without a value.
    pub(crate) fn note_check_settings(&mut self) {
        let s = &self.session.settings;
        let now = (s.mcp_check_token.clone(), s.consulate_check_command.clone(), s.consulate_check);
        let Some(old) = self.check.seen.replace(now.clone()) else { return };
        for (what, moved) in [("key", old.0 != now.0), ("command", old.1 != now.1), ("switch", old.2 != now.2)] {
            if moved {
                tracing::warn!(what, by = ?self.caller, on = now.2, "check=settings_changed");
            }
        }
        if old == now {
            return;
        }
        self.check.runner.cancel();
        // a new command is tried at once
        self.check.runner.retry_now();
        self.check.failed.values_mut().for_each(|f| f.1 = 0);
        if old.2 && !now.2 {
            let open = self.ext_requests_open().iter().map(|r| hash_of(&r.id)).collect();
            self.external_news(&open);
        }
    }

    pub(super) fn check_of_request(&self, id: &Hash, e: &Entry) -> CheckState {
        match e.life.check.as_ref().map(|j| j.word) {
            Some(Word::Ok) => CheckState::Ok,
            Some(Word::Rejected) => CheckState::Rejected,
            Some(Word::Released) => CheckState::Released,
            None if !self.check_ready() => CheckState::NotSetUp,
            None if !e.life.is_open(self.presence_now()) => CheckState::NotChecked,
            None if self.check.failed.contains_key(id) => CheckState::Failed,
            None => CheckState::Waiting,
        }
    }

    /// The open requests without a verdict: the fewest failures first, then
    /// the oldest.
    pub(super) fn check_queue(&self) -> Vec<Hash> {
        if !self.session.settings.consulate_check {
            return Vec::new();
        }
        let Some(o) = self.ext.open.as_ref() else { return Vec::new() };
        let mut out: Vec<(u32, u64, Hash)> = Vec::new();
        for r in self.ext_requests_open() {
            let id = hash_of(&r.id);
            if o.shelf.root(&id).is_some_and(|e| e.life.check.is_none()) {
                out.push((self.check.failed.get(&id).map_or(0, |f| f.0), r.since, id));
            }
        }
        out.sort_unstable();
        out.into_iter().map(|(_, _, id)| id).collect()
    }

    /// What the checker may be given now: a failed text rests, a run without
    /// a word holds all of them up, and the day has its cap.
    pub(super) fn check_due(&self, now: u64) -> Vec<Hash> {
        if self.check.runner.pauses(now) || !self.wake.check_budget.admits(now, 0, DAILY_MAX) {
            return Vec::new();
        }
        let mut due = self.check_queue();
        due.retain(|id| self.check.failed.get(id).map_or(true, |f| now >= f.1));
        due
    }

    /// Counts a text about to be handed out; `false`: the count could not be
    /// passed to the writer.
    pub(crate) fn check_spend(&mut self, now: u64) -> bool {
        let before = self.wake.check_budget;
        self.wake.check_budget = before.spend(now);
        if !self.save_fired() {
            self.wake.check_budget = before;
            return false;
        }
        if !self.wake.check_budget.admits(now, 0, DAILY_MAX) {
            tracing::warn!(texts = DAILY_MAX, "check=daily_cap");
        }
        true
    }

    /// Request `id` as the checker gets it.
    fn check_item(&self, o: &Open, id: &Hash) -> Option<CheckItem> {
        let e = o.shelf.root(id)?;
        request_of(e)?;
        let held = e.records().find(|h| matches!(h.rec, ExtRecord::Request(_)))?;
        let Some(ExtRecord::Request(r)) = self.full_record(o, &held.hash) else { return None };
        let digest = check_digest(Book::Consulate, &r.id, r.text.as_ref(), r.json.as_ref(), Some(&r.idem));
        Some(CheckItem { store: Book::Consulate, id: r.id, digest, text: r.text, json: r.json, idempotency_key: Some(r.idem) })
    }

    fn require_checker(&self) -> Result<(), MoltError> {
        if self.caller == Caller::Checker { Ok(()) } else { Err(MoltError::Check(NOT_THE_CHECKER)) }
    }

    /// [`molt_core::Command::CheckNext`].
    pub(crate) fn cmd_check_next(&mut self) -> Result<Reply, MoltError> {
        self.require_checker()?;
        if self.check.runner.left_over() {
            return Ok(Reply::CheckItem { item: None });
        }
        let now = self.presence_now();
        self.check.served.retain(|_, at| now.saturating_sub(*at) < SERVE_AGAIN_SECS);
        for id in self.check_due(now) {
            if self.check.runner.gave(&id).unwrap_or_else(|| self.check.served.contains_key(&id)) {
                continue;
            }
            let item = self.ext.open.as_ref().and_then(|o| self.check_item(o, &id));
            // its file may not be readable now: the next one
            if let Some(item) = item {
                if !self.check_spend(now) {
                    break;
                }
                self.check.served.insert(id, now);
                self.check.runner.note_served(id);
                return Ok(Reply::CheckItem { item: Some(Box::new(item)) });
            }
        }
        Ok(Reply::CheckItem { item: None })
    }

    /// The content of text `id`, or why there is none.
    fn checked_text(&self, store: Book, id: &str) -> Result<(Hash, CheckItem), MoltError> {
        let unknown = MoltError::Check(UNKNOWN);
        let hash = hash_of(id);
        if store != Book::Consulate || hex::encode(hash) != id {
            return Err(unknown);
        }
        let item = self.ext.open.as_ref().and_then(|o| self.check_item(o, &hash));
        item.map(|i| (hash, i)).ok_or(unknown)
    }

    /// Keeps `word` on the content of `digest`: on the disk before anybody
    /// hears of it, or not at all.
    fn judge(&mut self, id: Hash, digest: String, word: Word) -> Result<Reply, MoltError> {
        let at = self.presence_now();
        let untold = word != Word::Rejected && self.wake_armed(EXTERNAL_REASON);
        let kept = self.with_ext(|st, o: &mut Open| {
            let before = o.shelf.root(&id)?.life.check.clone();
            o.shelf.edit(&id, |l| l.check = Some(Judged { digest, word, at, untold }));
            let kept = st.ext_write(o, at);
            if !kept {
                o.shelf.edit(&id, |l| l.check = before);
            }
            o.changed |= kept;
            Some(kept)
        });
        if !kept.flatten().ok_or(MoltError::Check(UNKNOWN))? {
            return Err(MoltError::Check(NOT_KEPT));
        }
        self.check.served.remove(&id);
        self.check.failed.remove(&id);
        self.check.runner.note_judged();
        if word != Word::Rejected {
            self.external_news(&BTreeSet::from([id]));
        }
        Ok(Reply::Ack)
    }

    fn judged(&self, id: &Hash) -> bool {
        self.ext.open.as_ref().and_then(|o| o.shelf.root(id)).is_some_and(|e| e.life.check.is_some())
    }

    /// [`molt_core::Command::CheckSubmit`].
    pub(crate) fn cmd_check_submit(&mut self, store: Book, id: &str, digest: &str, result: CheckResult) -> Result<Reply, MoltError> {
        self.require_checker()?;
        let (hash, item) = self.checked_text(store, id)?;
        if item.digest != digest {
            return Err(MoltError::Check(OTHER_CONTENT));
        }
        if self.judged(&hash) {
            return Err(MoltError::Check(JUDGED));
        }
        // a block since the last beat may have closed it
        if !self.session.settings.consulate_check || !self.ext_ready_for_client(self.presence_now()) || !self.ext_request_open(id) {
            return Err(MoltError::Check(NOT_WAITING));
        }
        self.judge(hash, item.digest, if result == CheckResult::Ok { Word::Ok } else { Word::Rejected })
    }

    /// [`molt_core::Command::CheckRelease`].
    pub(crate) fn cmd_check_release(&mut self, store: Book, id: &str) -> Result<Reply, MoltError> {
        if self.caller != Caller::Window {
            return Err(MoltError::Check(NOT_THE_WINDOW));
        }
        let (hash, item) = self.checked_text(store, id)?;
        if !matches!(self.check_of(&hash), Some(CheckState::Rejected | CheckState::Failed)) {
            return Err(MoltError::Check(NOT_RELEASABLE));
        }
        let reply = self.judge(hash, item.digest, Word::Released)?;
        tracing::info!(store = store.as_str(), %id, "check=released");
        Ok(reply)
    }

    /// Notes card `id` as one whose wake waits for a check.
    pub(crate) fn hold_vote(&mut self, id: u64) {
        self.check.held_votes.insert(id);
    }

    /// The beat: wakes for the votes whose text passed since, and for what a
    /// former session let through and told nobody.
    pub(super) fn check_wakes(&mut self) {
        let me = self.member();
        let mut held = std::mem::take(&mut self.check.held_votes);
        let mut by = None;
        held.retain(|id| {
            let Some(p) = self.proposals.get(id).filter(|p| self.waits_on(*id, p, &me)) else { return false };
            let still = self.vote_withheld(p);
            if !still {
                by = Some(p.by.clone());
            }
            still
        });
        self.check.held_votes = held;
        if let Some(by) = by {
            self.wake_trigger("vote_pending", &by);
        }
        if !self.check.owed_seen && self.ext_caught_up().is_some() {
            self.check.owed_seen = true;
            if !self.untold().is_empty() {
                self.wake_trigger(EXTERNAL_REASON, "");
            }
        }
    }

    fn untold(&self) -> Vec<Hash> {
        let roots = self.ext.open.iter().flat_map(|o| o.shelf.roots());
        roots.filter(|(_, e)| e.life.check.as_ref().is_some_and(|j| j.untold)).map(|(id, _)| *id).collect()
    }

    /// The agent is being woken for what passed.
    pub(crate) fn note_told(&mut self) {
        let ids = self.untold();
        self.with_ext(|_, o: &mut Open| {
            for id in ids {
                o.shelf.edit(&id, |l| l.check.iter_mut().for_each(|j| j.untold = false));
            }
        });
    }
}
