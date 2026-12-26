// SPDX-License-Identifier: GPL-3.0-or-later

//! What waits for the checker, and its word on it. The queue is every open
//! text of the stores without a verdict.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicU64, Ordering};

use molt_core::check::{check_digest, check_status, is_checkable, is_text, text_with_files, CheckItem, CheckResult, CheckState, Checked, BEING_SAVED, JUDGED, NOT_WAITING};
use molt_core::consulate::is_revoked;
use molt_core::ext_store::{Book, ExtFile, ExtRecord, ExtText};
use molt_core::wake::EXTERNAL_REASON;
use molt_core::{MoltError, Reply};
use molt_net::ext_frames::Hash;

use super::kept::{Judged, Keeper, Text, To, Word, NOT_KEPT};
use super::runner::{Runner, DAILY_MAX, TRIES};
use super::{Caller, Open, TextId};
use crate::diplomacy::check::is_partner;
use crate::diplomacy::Diplomacy;
use crate::ext_store::bots::texts::is_customer;
use crate::ext_store::bots::Bots;
use crate::ext_store::consulate::{request_of, Consulate};
use crate::ext_store::files::BlobAt;
use crate::ext_store::shelf::{hash_of, RootLife as _};
use crate::State;

/// A text handed out and not judged by then has failed.
const SERVE_AGAIN_SECS: u64 = 120;
/// How long a text rests after its first failure, and after its second.
const REST_SECS: [u64; 2] = [300, 3_600];

const NOT_THE_CHECKER: &str = "only the checker's key";
const NOT_THE_SEAT: &str = "only the window or the seat key";
const UNKNOWN: &str = "no such text here";
const OTHER_CONTENT: &str = "the digest is not this content's";
pub(crate) const FILE_NOT_PASSED: &str = "file not passed: the checker's OK or check_release";
const NOT_TOGETHER: &str = "what was shown has changed, look again";
const NOT_RELEASABLE: &str = "only a rejected or failed text is released or checked again";

/// Which kind of client it is: an API key, a partner, a customer.
fn store_of(client: &str) -> usize {
    if is_partner(client) { 1 } else { usize::from(is_customer(client)) * 2 }
}

/// Names one opening of a workspace.
struct Opening([u8; 40]);

impl Default for Opening {
    fn default() -> Self {
        static COUNT: AtomicU64 = AtomicU64::new(0);
        let mut b = [0; 40];
        // without randomness the count still tells the openings of this run apart
        getrandom::getrandom(&mut b[..32]).ok();
        b[32..].copy_from_slice(&COUNT.fetch_add(1, Ordering::Relaxed).to_le_bytes());
        Self(b)
    }
}

/// A text the checker has: since when, and the digest of its content.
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
    /// What is handed out counts for this opening only: the same text can
    /// stand in two workspaces.
    opening: Opening,
    /// Each text that is out, whoever has it.
    served: BTreeMap<TextId, Out>,
    /// The run of each text whose time is over: a late word is still its own.
    late: BTreeMap<TextId, Option<u64>>,
    /// When a text that failed is due again.
    rest: BTreeMap<TextId, u64>,
    /// The client whose text went out last.
    last_key: String,
    pub(crate) runner: Runner,
    /// Key, command and switch as last seen.
    seen: Option<(String, String, bool)>,
    /// Votes nobody was woken for: a withheld text is behind them.
    pub(super) held_votes: BTreeSet<u64>,
    /// When the shares' origins were last noted.
    pub(crate) shares_at: u64,
    /// When the votes that may quote a gone text were last looked through.
    pub(crate) quoting_at: u64,
    /// Nothing is kept of a text that is gone.
    pub(crate) pruned: bool,
    /// The workspace is closing: nobody is woken.
    pub(super) closing: bool,
}

impl Checks {
    /// Forgets what belongs to the workspace.
    pub(crate) fn reset_workspace(&mut self) {
        self.opening = Opening::default();
        self.served.clear();
        self.late.clear();
        self.rest.clear();
        self.last_key.clear();
        self.held_votes.clear();
        self.file = Keeper::default();
        self.shares_at = 0;
        self.quoting_at = 0;
        self.pruned = false;
        self.runner.reset_workspace();
    }
}

impl Checks {
    /// The digest the checker gets for the content of `digest`, and echoes.
    fn handed_out(&self, digest: &str) -> String {
        let mut b = b"molt-check-handout-v1".to_vec();
        b.extend_from_slice(&self.opening.0);
        b.extend_from_slice(digest.as_bytes());
        molt_core::ext_store::sha256_hex(&b)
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
        if !self.session.settings.consulate_check || self.ext.open.is_none() && !self.dip_check_on() {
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
        } else if !budget.admits(now, 0, DAILY_MAX) || self.all_capped(now) {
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
        let missing = matches!(read, Ok(None));
        self.check.file.adopt(read);
        if missing && self.may_have_lost_checks() {
            tracing::warn!("checks=missing, votes on clients and partners stay withheld");
            self.check.file.edit(|k| k.lost_any = true);
        }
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
        let tried = kept.all().any(|t| t.tried > 0);
        if self.active.is_none() || !tried || kept.checker == self.checker_mark() {
            return;
        }
        self.check.file.edit(|k| {
            for t in k.all_mut().filter(|t| t.tried > 0) {
                (t.tried, t.failed) = (0, true);
            }
        });
    }

    /// What was withheld and became readable with the switch wakes the agent
    /// once; it waits until the stores have caught up.
    pub(super) fn check_switched(&mut self) {
        let on = self.session.settings.consulate_check;
        if self.check.file.kept.on == on || !self.stores_settled() {
            return;
        }
        let open = if on { BTreeMap::new() } else { self.open_texts() };
        let armed = self.wake_armed(EXTERNAL_REASON);
        self.check.file.edit(|k| {
            k.on = on;
            for (id, o) in open {
                let t = k.entry(&id);
                let passed = t.judged.as_ref().is_some_and(|j| j.word != Word::Rejected);
                t.owed |= armed && !passed && !t.told && !o.seen;
            }
        });
        self.check_save();
        self.wake_owed();
    }

    /// Every store the republic has is there and holds what the others do.
    pub(super) fn stores_settled(&self) -> bool {
        let (consulate, diplomacy) = (self.consulate_enabled(), self.diplomacy_enabled());
        let dip = || self.dip.ext.open.as_ref().is_some_and(|o| o.shelf.meta.synced);
        let bots = !self.bots_enabled() || self.bots_caught_up();
        (consulate || diplomacy) && bots && (!consulate || self.ext_caught_up().is_some()) && (!diplomacy || dip())
    }

    /// How text `id` stands; `open`: it is still checked.
    pub(crate) fn check_state(&self, id: &TextId, open: bool) -> CheckState {
        let text = self.check.file.kept.text(id);
        match text.and_then(|t| t.judged.as_ref()).map(|j| j.word) {
            Some(Word::Ok) => CheckState::Ok,
            Some(Word::Rejected) => CheckState::Rejected,
            Some(Word::Released) => CheckState::Released,
            // of the text, not of the moment: a member may still release it
            None if text.is_some_and(|t| t.failed || t.tried > 0) => CheckState::Failed,
            None if !self.check_ready() => CheckState::NotSetUp,
            None if !open => CheckState::NotChecked,
            None => CheckState::Waiting,
        }
    }

    /// The same for the content of `f`, a file from outside.
    pub(crate) fn file_state(&self, store: Book, f: &ExtFile, open: bool) -> CheckState {
        let id = (store, hash_of(&molt_core::check::file_text_id(store, &f.sha256)));
        if !self.judged(&id) && !self.is_readable(&id, f) {
            return CheckState::NotCheckable;
        }
        match self.check_state(&id, open) {
            // over, whatever is set up later
            CheckState::NotSetUp if !open => CheckState::NotChecked,
            s => s,
        }
    }

    /// As far as the checker is known to be able to read it.
    fn is_readable(&self, id: &TextId, f: &ExtFile) -> bool {
        is_checkable(f) && !self.check.file.kept.text(id).is_some_and(|t| t.no_text)
    }

    /// Whether text `id` failed so often that only a member has it checked
    /// again.
    pub(crate) fn check_stopped(&self, id: &Hash) -> bool {
        self.check_of(id).is_some_and(|s| self.check_gave_up(&(Book::Consulate, *id), s)) && self.ext_request_open(&hex::encode(id))
    }

    /// It failed so often that it is handed out no more.
    pub(crate) fn check_gave_up(&self, id: &TextId, state: CheckState) -> bool {
        state == CheckState::Failed && self.tried(id) >= TRIES
    }

    fn tried(&self, id: &TextId) -> u8 {
        self.check.file.kept.text(id).map_or(0, |t| t.tried)
    }

    /// How a text stands, in the row that carries it; `name_it`: the row's id
    /// is not the text's.
    pub(crate) fn text_checked(&self, of: TextId, open: bool, name_it: bool) -> Checked {
        if !self.session.settings.consulate_check {
            return Checked::default();
        }
        let state = self.check_state(&of, open);
        Checked {
            check: Some(state),
            withheld: self.caller != Caller::Window && !state.passes(),
            check_stopped: open && self.check_gave_up(&of, state),
            check_again: open && self.caller == Caller::Window && matches!(state, CheckState::Rejected | CheckState::Failed),
            check_id: name_it.then(|| hex::encode(of.1)),
            ..Checked::default()
        }
    }

    /// The open texts of the stores.
    fn open_texts(&self) -> BTreeMap<TextId, Open> {
        let shelf = self.ext.open.as_ref().map(|o| &o.shelf);
        let client = |id: &Hash| shelf.and_then(|s| s.root(id)).map(|e| e.group.clone()).unwrap_or_default();
        let requests = self.ext_requests_open().into_iter().map(|r| (hash_of(&r.id), r.since));
        let requests = requests.map(|(id, since)| ((Book::Consulate, id), Open { since, client: client(&id), seen: false, file: None }));
        let partners = self.dip_texts().into_iter().map(|(id, o)| ((Book::Diplomacy, id), o));
        let customers = self.customers_texts().into_iter().map(|(id, o)| ((Book::Bots, id), o));
        let mut open: BTreeMap<TextId, Open> = requests.chain(partners).chain(customers).collect();
        let files = self.open_files(&open);
        open.extend(files.into_iter().map(|(id, (o, _))| (id, o)));
        open
    }

    /// The files the checker can read, or that were judged, once the text of
    /// theirs among `texts` passed; each with its root.
    fn open_files(&self, texts: &BTreeMap<TextId, Open>) -> BTreeMap<TextId, (Open, TextId)> {
        let mut out = BTreeMap::new();
        for store in Book::ALL {
            for f in self.outside_files(store) {
                let (id, text) = ((store, f.id), (store, f.text));
                let Some((t, at)) = texts.get(&text).zip(f.at).filter(|_| self.judged(&id) || self.is_readable(&id, &f.file)) else { continue };
                if self.check_state(&text, true).passes() {
                    let file = Open { since: t.since, client: t.client.clone(), seen: t.seen, file: Some(at) };
                    out.entry(id).or_insert((file, (store, f.root)));
                }
            }
        }
        out
    }

    /// `id` is the content of a file from outside that is named here.
    fn is_file(&self, id: &TextId) -> bool {
        self.outside_files(id.0).iter().any(|f| f.id == id.1)
    }

    pub(crate) fn text_open(&self, id: &TextId) -> bool {
        self.open_texts().contains_key(id)
    }

    /// The open texts without a verdict.
    pub(super) fn check_waiting(&self) -> BTreeMap<TextId, Open> {
        if !self.session.settings.consulate_check {
            return BTreeMap::new();
        }
        let mut open = self.open_texts();
        open.retain(|id, _| !self.judged(id) && !self.check.file.is_changing(id));
        open
    }

    /// `texts` in the order they go out: the clients take turns, the one after
    /// the last served first; of each the fewest failures first, then what
    /// nobody read yet, then the oldest.
    fn check_turns(&self, texts: &BTreeMap<TextId, Open>) -> Vec<TextId> {
        let mut of: BTreeMap<&str, Vec<(u8, bool, u64, TextId)>> = BTreeMap::new();
        for (id, t) in texts {
            of.entry(&t.client).or_default().push((self.tried(id), t.seen, t.since, *id));
        }
        let mut out: Vec<(usize, bool, &str, TextId)> = Vec::new();
        for (key, mut texts) in of {
            texts.sort_unstable();
            let before = key <= self.check.last_key.as_str();
            out.extend(texts.into_iter().enumerate().map(|(turn, (_, _, _, id))| (turn, before, key, id)));
        }
        out.sort_unstable();
        out.into_iter().map(|(_, _, _, id)| id).collect()
    }

    /// What the checker may be given now: a text somebody has is out, a failed
    /// one rests, after [`TRIES`] failures it waits for a member, a run without
    /// a word holds all of them up, and the day has its cap.
    pub(crate) fn check_due(&self, now: u64) -> Vec<TextId> {
        self.check_turns(&self.check_dues(now))
    }

    fn check_dues(&self, now: u64) -> BTreeMap<TextId, Open> {
        if self.check.runner.pauses(now) || self.count_unsaved() || !self.wake.check_budget.admits(now, 0, DAILY_MAX) {
            return BTreeMap::new();
        }
        let (mut due, failed) = (self.check_waiting(), self.stores_failed());
        due.retain(|id, _| !failed.contains(&id.0) && !self.check.served.contains_key(id) && self.tried(id) < TRIES && self.check.rest.get(id).map_or(true, |at| now >= *at));
        // what is out or rests takes no turn
        let admits = self.day_shares(now);
        due.retain(|_, t| admits(&t.client));
        due
    }

    /// Whether a client still has some of the day. Beside others none gets more
    /// than its share, and the stores that have clients share alike: no partner
    /// and no customer takes the API keys' part, and the other way round.
    fn day_shares(&self, now: u64) -> impl Fn(&str) -> bool + '_ {
        let group = &self.chain.consulate.group;
        let keys = group.iter().filter_map(|(_, p)| match p.get("op")?.as_str()? {
            "key_set" => p.get("key")?.as_str().filter(|k| !is_revoked(group, k)),
            _ => None,
        });
        let keys = if self.ext.open.is_some() { keys.collect::<BTreeSet<_>>().len() } else { 0 };
        let clients = [keys, self.dip_check_clients(), self.customers_check_clients()];
        let stores = clients.iter().filter(|n| **n > 0).count().max(1);
        let max = DAILY_MAX / u64::try_from(stores).unwrap_or(1);
        let shares = &self.wake.check_shares;
        let used = [0, 1, 2].map(|store| {
            let of = shares.iter().filter(|(c, _)| store_of(c) == store);
            of.fold(0_u64, |n, (_, b)| n.saturating_add(b.used(now)))
        });
        move |client| {
            let store = store_of(client);
            let own = shares.get(client).map_or(0, |b| b.used(now));
            used[store] < max && (clients[store] < 2 || own < max / 2)
        }
    }

    /// Texts wait, and none of their clients has anything left of the day.
    fn all_capped(&self, now: u64) -> bool {
        let mut waiting = self.check_waiting();
        waiting.retain(|id, _| self.tried(id) < TRIES);
        let admits = self.day_shares(now);
        !waiting.is_empty() && !waiting.values().any(|t| admits(&t.client))
    }

    /// The stores that take nothing now: the last write failed.
    fn stores_failed(&self) -> Vec<Book> {
        let of = [
            (Book::Consulate, self.ext_write_failed::<Consulate>()),
            (Book::Diplomacy, self.ext_write_failed::<Diplomacy>()),
            (Book::Bots, self.ext_write_failed::<Bots>()),
        ];
        of.into_iter().filter(|(_, failed)| *failed).map(|(book, _)| book).collect()
    }

    /// [`State::ext_ready`], and the store has caught up.
    fn store_ready(&mut self, book: Book, now: u64) -> bool {
        match book {
            Book::Consulate => self.ext_ready::<Consulate>(now) && self.ext_caught_up().is_some(),
            Book::Diplomacy => self.ext_ready::<Diplomacy>(now) && self.dip.ext.open.as_ref().is_some_and(|o| o.shelf.meta.synced),
            Book::Bots => self.ext_ready::<Bots>(now) && self.bots_texts_current(),
        }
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

    /// The checker was given `id` and said nothing.
    pub(super) fn check_failed(&mut self, id: TextId, now: u64) {
        let tried = self.tried(&id).saturating_add(1);
        self.check.file.edit_text(&id, |t| t.tried = tried);
        self.check.file.kept.checker = self.checker_mark();
        self.check.rest.insert(id, now.saturating_add(REST_SECS[usize::from(tried > 1)]));
        if tried == TRIES {
            tracing::warn!(store = id.0.as_str(), id = %hex::encode(id.1), tries = TRIES, "check=stopped");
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
        let mut stuck = self.stores_failed();
        if self.ext_caught_up().is_none() {
            stuck.push(Book::Consulate);
        }
        if !self.dip.ext.open.as_ref().is_some_and(|o| o.shelf.meta.synced) {
            stuck.push(Book::Diplomacy);
        }
        if !self.bots_texts_current() {
            stuck.push(Book::Bots);
        }
        // no word can be taken: the time begins anew afterwards
        self.check.served.iter_mut().filter(|(id, _)| stuck.contains(&id.0)).for_each(|(_, out)| out.at = now);
        let c = &self.check;
        let over = |id: &TextId, at: u64| now.saturating_sub(at) >= SERVE_AGAIN_SECS && !c.file.is_changing(id);
        let over: Vec<TextId> = c.served.iter().filter(|(id, out)| over(id, out.at)).map(|(id, _)| *id).collect();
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
                    if o.run.is_none() && id.0 == Book::Consulate {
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

    /// Text `id` as the checker gets it.
    fn check_item(&self, id: &TextId) -> Option<CheckItem> {
        if id.0 == Book::Diplomacy {
            return self.dip_check_item(&id.1);
        }
        if id.0 == Book::Bots {
            return self.customers_check_item(&id.1);
        }
        let o = self.ext.open.as_ref()?;
        let e = o.shelf.root(&id.1)?;
        request_of(e)?;
        let held = e.records().find(|h| matches!(h.rec, ExtRecord::Request(_)))?;
        let Some(ExtRecord::Request(r)) = self.full_record(o, &held.hash) else { return None };
        let text = text_with_files(r.text, &r.files);
        let digest = check_digest(Book::Consulate, &r.id, text.as_ref(), r.json.as_ref(), Some(&r.idem));
        Some(CheckItem { store: Book::Consulate, id: r.id, digest, text, json: r.json, idempotency_key: Some(r.idem) })
    }

    fn require_checker(&self) -> Result<(), MoltError> {
        if self.caller == Caller::Checker { Ok(()) } else { Err(MoltError::Check(NOT_THE_CHECKER)) }
    }

    /// The member's own say: the window, or the agent it gave the seat key.
    fn require_seat(&self) -> Result<(), MoltError> {
        if matches!(self.caller, Caller::Window | Caller::Seat) { Ok(()) } else { Err(MoltError::Check(NOT_THE_SEAT)) }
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
        self.ext_ready::<Consulate>(now);
        self.ext_ready::<Diplomacy>(now);
        self.ext_ready::<Bots>(now);
        self.check_unanswered(now);
        let mut due = self.check_dues(now);
        // one file a turn: the engine waits for the disk meanwhile
        let (mut looked, mut put_off) = (false, false);
        for id in self.check_turns(&due) {
            let Some(Open { client: key, file, .. }) = due.remove(&id) else { continue };
            let item = match file {
                None => self.check_item(&id),
                Some(_) if looked => {
                    put_off = true;
                    None
                }
                Some(at) => {
                    looked = true;
                    self.file_item(&id, &at, now)
                }
            };
            if let Some(mut item) = item {
                if !self.check_spend(now, &key) {
                    break;
                }
                self.check.last_key = key;
                let run = self.check.runner.note_given(id.0);
                self.check.served.insert(id, Out { at: now, digest: item.digest.clone(), run });
                item.digest = self.check.handed_out(&item.digest);
                return Ok(Reply::CheckItem { item: Some(Box::new(item)) });
            }
        }
        if put_off {
            self.check.runner.note_put_off();
        }
        Ok(Reply::CheckItem { item: None })
    }

    /// File `id` as the checker gets it; one that is no text, or cannot be read
    /// now, is not in the way of the next.
    fn file_item(&mut self, id: &TextId, at: &BlobAt, now: u64) -> Option<CheckItem> {
        let mut all = Vec::new();
        let read = at.open().and_then(|mut f| std::io::Read::read_to_end(&mut f, &mut all));
        if let Err(e) = read {
            tracing::warn!(store = id.0.as_str(), id = %hex::encode(id.1), error = %e, "check=file_not_read");
            self.check_failed(*id, now);
            return None;
        }
        let Some(text) = String::from_utf8(all).ok().filter(|t| is_text(t)) else {
            self.check.file.edit_text(id, |t| t.no_text = true);
            return None;
        };
        let name = hex::encode(id.1);
        Some(CheckItem { store: id.0, digest: name.clone(), id: name, text: Some(ExtText(text)), json: None, idempotency_key: None })
    }

    /// Text `id` and the digest of its content, or why there is none. A file's
    /// id names its content already.
    fn checked_text(&self, store: Book, id: &str) -> Result<(TextId, String), MoltError> {
        let text = (store, hash_of(id));
        let digest = match hex::encode(text.1) {
            own if own != id => None,
            own if self.is_file(&text) || store == Book::Bots && self.quote_asks(&text.1) => Some(own),
            _ => self.check_item(&text).map(|i| i.digest),
        };
        digest.map(|d| (text, d)).ok_or(MoltError::Check(UNKNOWN))
    }

    /// The digest of text `id`; of one that is out without a look at the disk.
    fn digest_of(&self, store: Book, id: &str) -> Result<(TextId, String), MoltError> {
        let text = (store, hash_of(id));
        let held = store != Book::Consulate || self.ext.open.as_ref().is_some_and(|o| o.shelf.root(&text.1).is_some()) || self.is_file(&text);
        let out = self.check.served.get(&text).filter(|_| held && hex::encode(text.1) == id);
        out.map_or_else(|| self.checked_text(store, id), |o| Ok((text, o.digest.clone())))
    }

    /// `word` on the content of `digest`, which is text `id`.
    fn word(&self, id: &TextId, digest: String, word: Word) -> To {
        let quotes = id.0 == Book::Bots && self.quote_asks(&id.1);
        let owed = word != Word::Rejected && !quotes && self.wake_armed(EXTERNAL_REASON);
        let news = word != Word::Rejected && id.0 == Book::Diplomacy && self.is_file(id);
        To::Word { judged: Judged { digest, word, at: self.presence_now() }, owed, news, by: self.caller }
    }

    /// `to` is on the disk.
    pub(super) fn check_changed(&mut self, id: &TextId, to: &To) {
        self.check.served.remove(id);
        self.check.late.remove(id);
        self.check.rest.remove(id);
        let (store, name) = (id.0.as_str(), hex::encode(id.1));
        match to {
            To::Word { judged, by, .. } if judged.word == Word::Released => tracing::info!(store, id = %name, by = by.surface(), "check=released"),
            To::Word { judged, .. } => {
                if judged.word == Word::Rejected {
                    // what was shared about it is no longer noted as passed
                    self.check.shares_at = 0;
                }
                self.check.runner.note_judged();
                // the checker works: what failed before need not wait so long
                let soon = self.presence_now().saturating_add(REST_SECS[0]);
                self.check.rest.values_mut().for_each(|at| *at = soon.min(*at));
            }
            To::Again { by } => {
                self.check.runner.retry_now();
                tracing::info!(store, id = %name, by = by.surface(), "check=asked_again");
            }
        }
    }

    pub(super) fn judged(&self, id: &TextId) -> bool {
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
        let ready = self.store_ready(store, now);
        self.check_unanswered(now);
        let (hash, known) = self.digest_of(store, id)?;
        if self.check.handed_out(&known) != digest {
            return Err(MoltError::Check(OTHER_CONTENT));
        }
        let had = self.check.served.get(&hash).map(|o| o.run).or_else(|| self.check.late.get(&hash).copied());
        // the report is about the clients' texts alone
        if let Some(run) = had.filter(|_| store == Book::Consulate) {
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
        if !self.text_open(&hash) {
            return Err(MoltError::Check(NOT_WAITING));
        }
        let to = self.word(&hash, known, if result == CheckResult::Ok { Word::Ok } else { Word::Rejected });
        self.check_change(vec![(hash, to)])
    }

    /// Whether text `id` was rejected or failed, or is a file nobody can check
    /// or will check any more.
    fn refused_or_failed(&self, id: &TextId) -> bool {
        let refused = |s| matches!(s, CheckState::Rejected | CheckState::Failed);
        let unchecked = |s| matches!(s, CheckState::NotCheckable | CheckState::NotChecked);
        if id.0 == Book::Bots && self.quote_asks(&id.1) {
            return true;
        }
        let files = || self.outside_files(id.0).into_iter().filter(|f| f.id == id.1);
        let mut of_file = files().map(|f| self.file_state(id.0, &f.file, self.root_open(id.0, &f.root)));
        self.session.settings.consulate_check && (refused(self.check_state(id, false)) || of_file.any(|s| refused(s) || unchecked(s)))
    }

    /// The request or message `root` is one whose files are still checked.
    fn root_open(&self, store: Book, root: &Hash) -> bool {
        match store {
            Book::Consulate => self.ext.open.as_ref().and_then(|o| o.shelf.root(root)).is_some_and(|e| e.life.is_open(self.presence_now())),
            Book::Diplomacy => self.dip_root_open(root),
            Book::Bots => self.ext_bots.open.as_ref().and_then(|o| o.shelf.root(root)).is_some_and(|e| e.life.counts()),
        }
    }

    /// The texts a member's word is about, with their digests: `id`, and
    /// `beside` where both still stand in one row. All of them, or none.
    fn meant(&self, store: Book, id: &str, beside: Option<&str>) -> Result<Vec<(TextId, String)>, MoltError> {
        self.require_seat()?;
        let mut out = Vec::new();
        for id in std::iter::once(id).chain(beside) {
            let (text, digest) = self.checked_text(store, id)?;
            if !self.refused_or_failed(&text) {
                return Err(MoltError::Check(NOT_RELEASABLE));
            }
            if self.check.file.is_changing(&text) {
                return Err(MoltError::Check(BEING_SAVED));
            }
            out.push((text, digest));
        }
        if let [(a, _), (b, _)] = out.as_slice() {
            if store != Book::Diplomacy || !self.dip_stand_together(&a.1, &b.1) {
                return Err(MoltError::Check(NOT_TOGETHER));
            }
        }
        Ok(out)
    }

    /// [`molt_core::Command::CheckRelease`].
    pub(crate) fn cmd_check_release(&mut self, store: Book, id: &str, beside: Option<&str>) -> Result<Reply, MoltError> {
        let texts = self.meant(store, id, beside)?;
        let to = |(text, digest)| (text, self.word(&text, digest, Word::Released));
        let changes = texts.into_iter().map(to).collect();
        self.check_change(changes)
    }

    /// [`molt_core::Command::CheckAgain`].
    pub(crate) fn cmd_check_again(&mut self, store: Book, id: &str, beside: Option<&str>) -> Result<Reply, MoltError> {
        let texts = self.meant(store, id, beside)?;
        if !texts.iter().all(|(text, _)| self.text_open(text)) {
            return Err(MoltError::Check(NOT_WAITING));
        }
        self.check_change(texts.into_iter().map(|(text, _)| (text, To::Again { by: self.caller })).collect())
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

    /// The texts the agent may read now and was to be woken for.
    pub(crate) fn owed(&self) -> Vec<TextId> {
        let kept = &self.check.file.kept;
        let owed = kept.texts.iter().filter(|(id, t)| t.owed && self.ext_request_open(id)).map(|(id, _)| hash_of(id));
        let mut out: Vec<TextId> = owed.filter(|id| self.check_of(id).map_or(true, CheckState::passes)).map(|id| (Book::Consulate, id)).collect();
        let files: Vec<(TextId, TextId)> = if kept.texts.iter().chain(&kept.partner_texts).chain(&kept.customer_texts).any(|(_, t)| t.owed) {
            let files = self.open_files(&self.open_texts()).into_iter().map(|(id, (_, root))| (id, root));
            let read = |id: &TextId| !self.session.settings.consulate_check || self.check_state(id, true).passes();
            files.filter(|(id, _)| kept.text(id).is_some_and(|t| t.owed) && read(id)).collect()
        } else {
            Vec::new()
        };
        out.extend(files.iter().map(|(id, _)| *id).filter(|id| id.0 != Book::Diplomacy));
        if kept.partner_texts.values().any(|t| t.owed) {
            let (open, waits) = (self.dip_texts(), self.dip_waits_for_agent());
            out.extend(files.iter().filter(|(_, root)| root.0 == Book::Diplomacy && waits(&root.1)).map(|(id, _)| *id));
            let owed = kept.partner_texts.iter().filter(|(_, t)| t.owed).map(|(id, _)| hash_of(id));
            let due = owed.filter(|id| open.contains_key(id) && self.dip_passes(id) && waits(id));
            out.extend(due.map(|id| (Book::Diplomacy, id)));
        }
        if kept.customer_texts.values().any(|t| t.owed) {
            // a name wakes nobody, and a message once all of it may be read
            let open = self.bots_events_open().into_keys().filter(|id| self.check_passed(id));
            let due = open.flat_map(|id| self.event_texts(&id)).map(|id| (Book::Bots, id));
            out.extend(due.filter(|id| kept.text(id).is_some_and(|t| t.owed)));
        }
        out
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
    pub(crate) fn note_told(&mut self, ids: &[TextId]) {
        for id in ids {
            if self.check.file.kept.text(id).map_or(true, |t| t.owed || !t.told) {
                self.check.file.edit_text(id, |t: &mut Text| (t.owed, t.told) = (false, true));
            }
        }
        self.check_save();
    }

    /// Nothing is left to act on.
    pub(crate) fn drop_owed(&mut self) {
        let ids = self.owed();
        if !ids.is_empty() {
            self.note_told(&ids);
        }
    }
}
