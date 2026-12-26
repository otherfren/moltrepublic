// SPDX-License-Identifier: GPL-3.0-or-later

//! What waits for the checker, and its word on it. The queue is every open
//! request without a verdict.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::Ordering;

use molt_core::check::{check_digest, check_status, CheckItem, CheckResult, CheckState, JUDGED, NOT_WAITING};
use molt_core::consulate::is_revoked;
use molt_core::ext_store::{Book, ExtRecord};
use molt_core::wake::EXTERNAL_REASON;
use molt_core::{MoltError, Reply};
use molt_net::ext_frames::Hash;

use super::kept::{Judged, Keeper, Text, To, Word, NOT_KEPT};
use super::runner::{Runner, BUDGET_SHARE, DAILY_MAX, TRIES};
use super::Caller;
use crate::ext_store::consulate::{request_of, Entry};
use crate::ext_store::shelf::hash_of;
use crate::ext_store::Open;
use crate::State;

/// A text handed out and not judged by then has failed.
const SERVE_AGAIN_SECS: u64 = 120;
/// How long a text rests after its first failure, and after its second.
const REST_SECS: [u64; 2] = [300, 3_600];

const NOT_THE_CHECKER: &str = "only the checker's key";
const NOT_THE_WINDOW: &str = "a text is released or checked again in the window";
const UNKNOWN: &str = "no such text here";
const OTHER_CONTENT: &str = "the digest is not this content's";
const NOT_RELEASABLE: &str = "only a rejected or failed text is released or checked again";

/// A text the checker has: since when, and the digest it is to echo.
struct Out {
    at: u64,
    digest: String,
    /// The run that has it; none: a checker that connects by itself.
    run: Option<u64>,
}

/// What this seat remembers of the check beside its verdicts.
#[derive(Default)]
pub(crate) struct Checks {
    pub(crate) file: Keeper,
    /// Each text that is out, whoever has it.
    served: BTreeMap<Hash, Out>,
    /// The run of each text whose time is over: a late word is still its own.
    late: BTreeMap<Hash, Option<u64>>,
    /// When a text that failed is due again.
    rest: BTreeMap<Hash, u64>,
    /// The client whose text went out last.
    last_key: String,
    pub(crate) runner: Runner,
    /// Key, command and switch as last seen.
    seen: Option<(String, String, bool)>,
    /// Votes nobody was woken for: a withheld text is behind them.
    pub(super) held_votes: BTreeSet<u64>,
    /// When the shares' origins were last noted.
    pub(crate) shares_at: u64,
    /// Nothing is kept of a request that is gone.
    pub(crate) pruned: bool,
    /// The workspace is closing: nobody is woken.
    pub(super) closing: bool,
}

impl Checks {
    /// Forgets what belongs to the workspace.
    pub(crate) fn reset_workspace(&mut self) {
        self.served.clear();
        self.late.clear();
        self.rest.clear();
        self.last_key.clear();
        self.held_votes.clear();
        self.file = Keeper::default();
        self.shares_at = 0;
        self.pruned = false;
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

    /// The checker can do its work: its key and command are there, and an
    /// endpoint listens, which takes the seat key.
    pub(crate) fn check_ready(&self) -> bool {
        self.check_keyed() && self.mcp_ports.load(Ordering::SeqCst) > 0
    }

    fn check_keyed(&self) -> bool {
        !self.session.settings.mcp_token.is_empty() && !self.check_key().is_empty() && !self.session.settings.consulate_check_command.trim().is_empty()
    }

    /// Why the checker is given nothing now ([`check_status`]).
    pub(super) fn check_status(&self) -> &'static str {
        if !self.session.settings.consulate_check || self.ext.open.is_none() {
            return "";
        }
        let (now, budget) = (self.presence_now(), self.wake.check_budget);
        if !self.check_keyed() {
            check_status::NOT_SET_UP
        } else if !self.check_ready() {
            check_status::NO_PORT
        } else if self.count_unsaved() {
            check_status::COUNT_UNSAVED
        } else if budget.is_unreadable(now) {
            check_status::COUNT_UNREADABLE
        } else if !budget.admits(now, 0, DAILY_MAX) {
            check_status::DAILY_CAP
        } else if self.check.runner.is_mute() {
            check_status::SILENT
        } else {
            check_status::READY
        }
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
        self.check.runner.forget_last();
        // a new command is tried at once
        self.check.runner.retry_now();
        self.check.served.clear();
        self.check.late.clear();
        self.check.rest.clear();
        self.check_checker();
        self.check_switched();
    }

    /// The file as read at open.
    pub(crate) fn check_adopt(&mut self, read: Result<Option<Vec<u8>>, molt_storage::StorageError>) {
        self.check.file.adopt(read);
        self.check_checker();
        self.check_history();
    }

    /// Key and command of the checker, as only this workspace can tell them
    /// from others.
    fn checker_mark(&self) -> String {
        let s = &self.session.settings;
        let parts = [s.mcp_check_token.as_bytes(), s.consulate_check_command.trim().as_bytes()];
        self.active.as_ref().map(|a| a.handle.keyed_mark(&parts)).unwrap_or_default()
    }

    /// The failures of another checker say nothing about this one.
    fn check_checker(&mut self) {
        let kept = &self.check.file.kept;
        if self.active.is_none() || !kept.texts.values().any(|t| t.tried > 0) || kept.checker == self.checker_mark() {
            return;
        }
        self.check.file.edit(|k| {
            for t in k.texts.values_mut().filter(|t| t.tried > 0) {
                (t.tried, t.failed) = (0, true);
            }
        });
    }

    /// What was withheld and became readable with the switch wakes the agent
    /// once; it waits until the store has caught up.
    pub(super) fn check_switched(&mut self) {
        let on = self.session.settings.consulate_check;
        if self.check.file.kept.on == on || self.ext_caught_up().is_none() {
            return;
        }
        let open = if on { Vec::new() } else { self.ext_requests_open() };
        let armed = self.wake_armed(EXTERNAL_REASON);
        self.check.file.edit(|k| {
            k.on = on;
            for r in open {
                let t = k.texts.entry(r.id).or_default();
                let passed = t.judged.as_ref().is_some_and(|j| j.word != Word::Rejected);
                t.owed |= armed && !passed && !t.told;
            }
        });
        self.check_save();
        self.wake_owed();
    }

    pub(super) fn check_of_request(&self, id: &Hash, e: &Entry) -> CheckState {
        let text = self.check.file.kept.text(id);
        match text.and_then(|t| t.judged.as_ref()).map(|j| j.word) {
            Some(Word::Ok) => CheckState::Ok,
            Some(Word::Rejected) => CheckState::Rejected,
            Some(Word::Released) => CheckState::Released,
            // of the text, not of the moment: a member may still release it
            None if text.is_some_and(|t| t.failed || t.tried > 0) => CheckState::Failed,
            None if !self.check_ready() => CheckState::NotSetUp,
            None if !e.life.is_open(self.presence_now()) => CheckState::NotChecked,
            None => CheckState::Waiting,
        }
    }

    /// Whether text `id` failed so often that only a member has it checked
    /// again.
    pub(crate) fn check_stopped(&self, id: &Hash) -> bool {
        self.tried(id) >= TRIES && self.check_of(id) == Some(CheckState::Failed) && self.ext_request_open(&hex::encode(id))
    }

    fn tried(&self, id: &Hash) -> u8 {
        self.check.file.kept.text(id).map_or(0, |t| t.tried)
    }

    /// The open requests without a verdict, and since when.
    pub(super) fn check_waiting(&self) -> BTreeMap<Hash, u64> {
        if !self.session.settings.consulate_check {
            return BTreeMap::new();
        }
        let open = self.ext_requests_open().into_iter().map(|r| (hash_of(&r.id), r.since));
        open.filter(|(id, _)| !self.judged(id) && !self.check.file.is_changing(id)).collect()
    }

    /// `texts` in the order they go out: the clients take turns, the one after
    /// the last served first; of each the fewest failures first, then the
    /// oldest.
    fn check_turns(&self, texts: impl Iterator<Item = (Hash, u64)>) -> Vec<Hash> {
        let mut of: BTreeMap<&str, Vec<(u8, u64, Hash)>> = BTreeMap::new();
        for (id, since) in texts {
            if let Some(key) = self.check_key_of(&id) {
                of.entry(key).or_default().push((self.tried(&id), since, id));
            }
        }
        let mut out: Vec<(usize, bool, &str, Hash)> = Vec::new();
        for (key, mut texts) in of {
            texts.sort_unstable();
            let before = key <= self.check.last_key.as_str();
            out.extend(texts.into_iter().enumerate().map(|(turn, (_, _, id))| (turn, before, key, id)));
        }
        out.sort_unstable();
        out.into_iter().map(|(_, _, _, id)| id).collect()
    }

    /// What the checker may be given now: a text somebody has is out, a failed
    /// one rests, after [`TRIES`] failures it waits for a member, a run without
    /// a word holds all of them up, and the day has its cap.
    pub(super) fn check_due(&self, now: u64) -> Vec<Hash> {
        if self.check.runner.pauses(now) || self.ext_write_failed() || self.count_unsaved() || !self.wake.check_budget.admits(now, 0, DAILY_MAX) {
            return Vec::new();
        }
        let mut due = self.check_waiting();
        due.retain(|id, _| !self.check.served.contains_key(id) && self.tried(id) < TRIES && self.check.rest.get(id).map_or(true, |at| now >= *at));
        // beside others, no client gets more than its share of the day
        let group = &self.chain.consulate.group;
        let clients = group.iter().filter_map(|(_, p)| match p.get("op")?.as_str()? {
            "key_set" => p.get("key")?.as_str().filter(|k| !is_revoked(group, k)),
            _ => None,
        });
        if clients.collect::<BTreeSet<_>>().len() > 1 {
            due.retain(|id, _| {
                let share = self.check_key_of(id).and_then(|k| self.wake.check_shares.get(k));
                share.map_or(true, |b| b.admits(now, 0, BUDGET_SHARE))
            });
        }
        // what is out or rests takes no turn
        self.check_turns(due.into_iter())
    }

    /// The day's count is not on the disk: a restart would not know it.
    fn count_unsaved(&self) -> bool {
        self.active.as_ref().is_some_and(|a| a.handle.board_wakes_unwritten())
    }

    /// Writes it again until it is.
    pub(super) fn retry_count(&self) {
        if self.count_unsaved() {
            self.save_fired();
        }
    }

    /// The client behind text `id`.
    fn check_key_of(&self, id: &Hash) -> Option<&str> {
        self.ext.open.as_ref()?.shelf.root(id).map(|e| e.group.as_str())
    }

    /// The checker was given `id` and said nothing.
    pub(super) fn check_failed(&mut self, id: Hash, now: u64) {
        let tried = self.tried(&id).saturating_add(1);
        self.check.file.edit_text(&id, |t| t.tried = tried);
        self.check.file.kept.checker = self.checker_mark();
        self.check.rest.insert(id, now.saturating_add(REST_SECS[usize::from(tried > 1)]));
        if tried == TRIES {
            tracing::warn!(id = %hex::encode(id), tries = TRIES, "check=stopped");
        }
    }

    /// The checker did not ask for a text: what waits for one failed, and none
    /// was tried; how many.
    pub(super) fn check_mute(&mut self) -> usize {
        let mut waiting = self.check_waiting();
        waiting.retain(|id, _| !self.check.served.contains_key(id));
        for id in waiting.keys() {
            if self.check.file.kept.text(id).map_or(true, |t| !t.failed) {
                self.check.file.edit_text(id, |t| t.failed = true);
            }
        }
        waiting.len()
    }

    /// Settles what went out and did not come back in time.
    pub(super) fn check_unanswered(&mut self, now: u64) {
        if self.ext_write_failed() || self.ext_caught_up().is_none() {
            // no word can be taken: the time begins anew afterwards
            self.check.served.values_mut().for_each(|out| out.at = now);
            return;
        }
        let c = &self.check;
        let over = |id: &Hash, at: u64| now.saturating_sub(at) >= SERVE_AGAIN_SECS && !c.file.is_changing(id);
        let over: Vec<Hash> = c.served.iter().filter(|(id, out)| over(id, out.at)).map(|(id, _)| *id).collect();
        if over.is_empty() {
            return;
        }
        let waiting = self.check_waiting();
        self.check.late.retain(|id, _| waiting.contains_key(id));
        let mut failed = 0_u32;
        for id in over {
            let out = self.check.served.remove(&id);
            if waiting.contains_key(&id) {
                if let Some(o) = out {
                    self.check.late.insert(id, o.run);
                    if o.run.is_none() {
                        self.check.runner.note_unanswered();
                    }
                }
                self.check_failed(id, now);
                failed += 1;
            }
        }
        if failed > 0 {
            tracing::warn!(failed, "check=unanswered");
        }
        self.emit_session(crate::SessionScope::Full);
    }

    /// Counts a text of client `key` about to be handed out; `false`: the
    /// count could not be passed to the writer.
    pub(crate) fn check_spend(&mut self, now: u64, key: &str) -> bool {
        let before = (self.wake.check_budget, self.wake.check_shares.clone());
        self.wake.check_budget = before.0.spend(now);
        self.wake.check_shares.retain(|_, b| b.is_of(now));
        let share = self.wake.check_shares.entry(key.to_string()).or_default();
        *share = share.spend(now);
        if !self.save_fired() {
            (self.wake.check_budget, self.wake.check_shares) = before;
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
        if self.check.runner.is_test() {
            let item = self.check.runner.take_sample().map(Box::new);
            return Ok(Reply::CheckItem { item });
        }
        self.check.runner.note_asked();
        // a write that failed since the last beat
        let ready = self.ext_ready_for_client(now);
        self.check_unanswered(now);
        if !ready {
            return Ok(Reply::CheckItem { item: None });
        }
        for id in self.check_due(now) {
            let item = self.ext.open.as_ref().and_then(|o| self.check_item(o, &id));
            // its file may not be readable now: the next one
            if let Some(item) = item {
                let key = self.check_key_of(&id).unwrap_or_default().to_string();
                if !self.check_spend(now, &key) {
                    break;
                }
                self.check.last_key = key;
                let run = self.check.runner.note_given();
                self.check.served.insert(id, Out { at: now, digest: item.digest.clone(), run });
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

    /// The digest of text `id`; of one that is out without a look at the disk.
    fn digest_of(&self, store: Book, id: &str) -> Result<(Hash, String), MoltError> {
        let hash = hash_of(id);
        let held = self.ext.open.as_ref().is_some_and(|o| o.shelf.root(&hash).is_some());
        let out = self.check.served.get(&hash).filter(|_| held && store == Book::Consulate && hex::encode(hash) == id);
        out.map_or_else(|| self.checked_text(store, id).map(|(hash, item)| (hash, item.digest)), |o| Ok((hash, o.digest.clone())))
    }

    /// Keeps `word` on the content of `digest`: on the disk before anybody
    /// hears of it, or not at all.
    fn judge(&mut self, id: Hash, digest: String, word: Word) -> Result<Reply, MoltError> {
        let owed = word != Word::Rejected && self.wake_armed(EXTERNAL_REASON);
        let judged = Judged { digest, word, at: self.presence_now() };
        self.check_change(id, To::Word { judged, owed })
    }

    /// `to` is on the disk.
    pub(super) fn check_changed(&mut self, id: &Hash, to: &To) {
        self.check.served.remove(id);
        self.check.late.remove(id);
        self.check.rest.remove(id);
        let name = hex::encode(id);
        match to {
            To::Word { judged, .. } if judged.word == Word::Released => tracing::info!(store = Book::Consulate.as_str(), id = %name, "check=released"),
            To::Word { .. } => {
                self.check.runner.note_judged();
                // the checker works: what failed before need not wait so long
                let soon = self.presence_now().saturating_add(REST_SECS[0]);
                self.check.rest.values_mut().for_each(|at| *at = soon.min(*at));
            }
            To::Again => {
                self.check.runner.retry_now();
                tracing::info!(store = Book::Consulate.as_str(), id = %name, "check=asked_again");
            }
        }
    }

    fn judged(&self, id: &Hash) -> bool {
        self.check.file.kept.text(id).is_some_and(|t| t.judged.is_some())
    }

    /// [`molt_core::Command::CheckSubmit`].
    pub(crate) fn cmd_check_submit(&mut self, store: Book, id: &str, digest: &str, result: CheckResult) -> Result<Reply, MoltError> {
        self.require_checker()?;
        if let Some(sample) = self.check.runner.sample().filter(|s| s.id == id) {
            if sample.digest != digest {
                return Err(MoltError::Check(OTHER_CONTENT));
            }
            self.check.runner.note_sample(result);
            return Ok(Reply::Ack);
        }
        let now = self.presence_now();
        let ready = self.ext_ready_for_client(now) && self.ext_caught_up().is_some();
        self.check_unanswered(now);
        let (hash, known) = self.digest_of(store, id)?;
        if known != digest {
            return Err(MoltError::Check(OTHER_CONTENT));
        }
        let had = self.check.served.get(&hash).map(|o| o.run).or_else(|| self.check.late.get(&hash).copied());
        if let Some(run) = had {
            self.check.runner.note_spoke(run);
        }
        if self.judged(&hash) {
            return Err(MoltError::Check(JUDGED));
        }
        // its last try is over: a member was asked
        if self.tried(&hash) >= TRIES {
            return Err(MoltError::Check(NOT_WAITING));
        }
        if !self.session.settings.consulate_check {
            return Err(MoltError::Check(NOT_WAITING));
        }
        if !ready {
            return Err(MoltError::Check(NOT_KEPT));
        }
        // a block since the last beat may have closed it
        if !self.ext_request_open(id) {
            return Err(MoltError::Check(NOT_WAITING));
        }
        self.judge(hash, known, if result == CheckResult::Ok { Word::Ok } else { Word::Rejected })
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
        self.judge(hash, item.digest, Word::Released)
    }

    /// [`molt_core::Command::CheckAgain`]. A member's alone: an agent could
    /// ask until the checker errs.
    pub(crate) fn cmd_check_again(&mut self, store: Book, id: &str) -> Result<Reply, MoltError> {
        if self.caller != Caller::Window {
            return Err(MoltError::Check(NOT_THE_WINDOW));
        }
        let (hash, _) = self.checked_text(store, id)?;
        if !matches!(self.check_of(&hash), Some(CheckState::Rejected | CheckState::Failed)) {
            return Err(MoltError::Check(NOT_RELEASABLE));
        }
        if !self.ext_request_open(id) {
            return Err(MoltError::Check(NOT_WAITING));
        }
        self.check_change(hash, To::Again)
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
        self.wake_owed();
    }

    /// The requests the agent may read now and was to be woken for.
    pub(crate) fn owed(&self) -> Vec<Hash> {
        let owed = self.check.file.kept.texts.iter().filter(|(id, t)| t.owed && self.ext_request_open(id));
        owed.map(|(id, _)| hash_of(id)).filter(|id| self.check_of(id).map_or(true, CheckState::passes)).collect()
    }

    /// Asks for the wake that is still owed.
    pub(crate) fn wake_owed(&mut self) {
        let idle = !self.check.closing && !self.wake.holds_external(self.presence_now()) && self.wake_armed(EXTERNAL_REASON);
        if idle && !self.owed().is_empty() {
            self.wake_trigger(EXTERNAL_REASON, "");
        }
    }

    /// The wake that covers `ids` began: it is owed no longer, and the switch
    /// does not bring them up again.
    pub(crate) fn note_told(&mut self, ids: &[Hash]) {
        for id in ids {
            if self.check.file.kept.text(id).map_or(true, |t| t.owed || !t.told) {
                self.check.file.edit_text(id, |t: &mut Text| (t.owed, t.told) = (false, true));
            }
        }
        self.check_save();
    }

    /// Nothing is left to act on.
    pub(crate) fn drop_owed(&mut self) {
        let ids: Vec<Hash> = self.owed();
        if !ids.is_empty() {
            self.note_told(&ids);
        }
    }
}
