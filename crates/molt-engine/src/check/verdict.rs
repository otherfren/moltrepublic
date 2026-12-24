// SPDX-License-Identifier: GPL-3.0-or-later

//! What waits for the checker, and its word on it. The queue is every open
//! request without a verdict, so nothing else needs to be kept.

use std::collections::{BTreeMap, BTreeSet};

use molt_core::check::{check_digest, CheckItem, CheckResult, CheckState};
use molt_core::ext_store::{Book, ExtRecord};
use molt_core::{MoltError, Reply};
use molt_net::ext_frames::Hash;

use super::runner::Runner;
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
}

impl Checks {
    /// Forgets what belongs to the workspace.
    pub(crate) fn reset_workspace(&mut self) {
        self.served.clear();
        self.failed.clear();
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

    /// A checker's key and its command are there.
    pub(crate) fn check_ready(&self) -> bool {
        !self.check_key().is_empty() && !self.session.settings.consulate_check_command.trim().is_empty()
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
        let now = self.presence_now();
        self.check.served.retain(|_, at| now.saturating_sub(*at) < SERVE_AGAIN_SECS);
        for id in self.check_queue() {
            if self.check.runner.gave(&id).unwrap_or_else(|| self.check.served.contains_key(&id)) {
                continue;
            }
            let item = self.ext.open.as_ref().and_then(|o| self.check_item(o, &id));
            // its file may not be readable now: the next one
            if let Some(item) = item {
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

    /// Keeps `word` on the content of `digest`.
    fn judge(&mut self, id: Hash, digest: String, word: Word) -> Result<Reply, MoltError> {
        let at = self.presence_now();
        let kept = self.with_ext(|_, o: &mut Open| {
            o.shelf.edit(&id, |l| l.check = Some(Judged { digest, word, at }));
            o.changed = true;
        });
        kept.ok_or(MoltError::Check(UNKNOWN))?;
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
}
