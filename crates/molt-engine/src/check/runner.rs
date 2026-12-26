// SPDX-License-Identifier: GPL-3.0-or-later

//! Runs the checker's command while a text waits: one run at a time, outside
//! the wake's rest and budget. It gets nothing but its own command line; the
//! texts it reads with its key.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use molt_core::check::{check_digest, CheckItem, CheckResult};
use molt_core::consulate::client::LastRun;
use molt_core::consulate::had_key;
use molt_core::diplomacy::had_dao_key;
use molt_core::ext_store::{sha256_hex, Book, ExtText};
use molt_core::{MoltError, Reply};

use super::kept::{Partner, Word};
use super::process::Job;
use crate::wake::check::{check_command, CheckEnv};
use crate::State;

/// How long one run may take.
const RUN_SECS: u64 = 120;
/// Texts handed to the checker a UTC day.
pub(crate) const DAILY_MAX: u64 = 200;
/// Of these at most so many of one store, while both have clients. And half of
/// what a store may have for one client, where it has several.
pub(crate) const BUDGET_SHARE: u64 = DAILY_MAX / 2;
/// So many failures and a text waits for a member.
pub(crate) const TRIES: u8 = 3;
/// The keys that carry the counts among the fired wake keys.
pub(crate) const BUDGET: &str = "client_check:";
pub(crate) const SHARES: &str = "client_check_by:";
/// The pause after a run without a word. It doubles up to
/// [`PAUSE_MAX_SECS`] while the checker does not even ask for a text.
const PAUSE_SECS: u64 = 60;
const PAUSE_MAX_SECS: u64 = 3_600;
/// Between two test runs.
const TEST_SECS: u64 = 60;

/// The run under way.
struct Run {
    /// It runs the command that is set, not another a member tries.
    own: bool,
    /// Tells it from the others.
    seq: u64,
    /// It got a client's text.
    given: bool,
    /// It said a word on one of its own, whatever became of it.
    spoke: bool,
    /// It asked for one.
    asked: bool,
    /// It said a word on one.
    judged: bool,
    /// A member tries the command: it gets a text of our own.
    test: Option<Sample>,
}

/// The text of a test run.
struct Sample {
    item: CheckItem,
    given: bool,
    word: Option<CheckResult>,
}

impl Sample {
    fn new() -> Self {
        let text = Some(ExtText("Hello, when does your next meeting take place?".to_string()));
        let id = sha256_hex(b"molt-check-test");
        let digest = check_digest(Book::Consulate, &id, text.as_ref(), None, None);
        let item = CheckItem { store: Book::Consulate, id, digest, text, json: None, idempotency_key: None };
        Self { item, given: false, word: None }
    }
}

/// The runner. Runtime only; the day's count is saved with the wakes.
#[derive(Default)]
pub(crate) struct Runner {
    /// A process is running; cleared by its reaper thread.
    running: Arc<AtomicBool>,
    /// How it ended.
    ended: Arc<Mutex<Option<String>>>,
    /// The process of the last run.
    job: Arc<Job>,
    /// None once the workspace it began for was left.
    run: Option<Run>,
    /// The runs so far.
    seq: u64,
    /// The last sign of the checker that is set.
    last: LastRun,
    /// The command a member wants tried next.
    test: Option<String>,
    tested_at: Option<u64>,
    /// Runs in a row that asked for no text, and when the next may begin.
    mute: u32,
    not_before: u64,
    /// How often a run began (tests only).
    #[cfg(test)]
    pub(crate) runs: usize,
}

/// The pause after the `n`th failure in a row.
fn pause(n: u32) -> u64 {
    PAUSE_SECS.saturating_mul(1 << n.saturating_sub(1).min(10)).min(PAUSE_MAX_SECS)
}

impl Runner {
    pub(super) fn reset_workspace(&mut self) {
        self.cancel();
        self.test = None;
        self.last = LastRun::Unknown;
        self.retry_now();
    }

    pub(crate) fn last(&self) -> LastRun {
        self.last
    }

    /// Another checker, or the same under another switch: nothing is known.
    pub(super) fn forget_last(&mut self) {
        self.last = LastRun::Unknown;
    }

    /// A text went out: to which run, whose end will tell; none to a checker
    /// that connects by itself.
    pub(super) fn note_given(&mut self, store: Book) -> Option<u64> {
        let r = self.run.as_mut()?;
        r.given |= store == Book::Consulate;
        Some(r.seq)
    }

    /// A word on a text that `run` was given.
    pub(super) fn note_spoke(&mut self, run: Option<u64>) {
        self.last = LastRun::Ok;
        if let Some(r) = self.run.as_mut().filter(|r| Some(r.seq) == run) {
            r.spoke = true;
        }
    }

    /// One that connects by itself let its time run out.
    pub(super) fn note_unanswered(&mut self) {
        self.last = LastRun::Unavailable;
    }

    /// Ends the run under way, which then says nothing about any text.
    pub(super) fn cancel(&mut self) {
        self.job.cancel();
        self.run = None;
    }

    /// The process of a run that was cancelled is not gone yet.
    pub(super) fn left_over(&self) -> bool {
        self.run.is_none() && self.running.load(Ordering::SeqCst)
    }

    pub(super) fn pauses(&self, now: u64) -> bool {
        now < self.not_before
    }

    pub(crate) fn retry_now(&mut self) {
        (self.mute, self.not_before) = (0, 0);
    }

    /// The checker did not ask for a text the last time.
    pub(super) fn is_mute(&self) -> bool {
        self.mute > 0
    }

    pub(crate) fn is_test(&self) -> bool {
        self.run.as_ref().is_some_and(|r| r.test.is_some())
    }

    pub(super) fn sample(&self) -> Option<&CheckItem> {
        self.run.as_ref()?.test.as_ref().filter(|t| t.given).map(|t| &t.item)
    }

    /// The test's text, once.
    pub(super) fn take_sample(&mut self) -> Option<CheckItem> {
        let t = self.run.as_mut()?.test.as_mut()?;
        (!std::mem::replace(&mut t.given, true)).then(|| t.item.clone())
    }

    pub(super) fn note_sample(&mut self, word: CheckResult) {
        let Some(r) = self.run.as_mut() else { return };
        let Some(t) = r.test.as_mut() else { return };
        t.word = Some(word);
        r.spoke = true;
        if r.own {
            self.last = LastRun::Ok;
        }
    }

    pub(super) fn note_asked(&mut self) {
        if let Some(r) = self.run.as_mut() {
            r.asked = true;
        }
    }

    pub(super) fn note_judged(&mut self) {
        self.retry_now();
        if let Some(r) = self.run.as_mut() {
            r.judged = true;
        }
    }

    #[cfg(test)]
    pub(crate) fn set_running(&self, on: bool) {
        self.running.store(on, Ordering::SeqCst);
    }

    #[cfg(test)]
    pub(crate) fn await_idle(&self) {
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while self.running.load(Ordering::SeqCst) {
            assert!(std::time::Instant::now() < deadline, "the check never ended");
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}

impl Drop for Runner {
    fn drop(&mut self) {
        self.job.cancel();
    }
}

impl State {
    /// [`molt_core::Command::TestCheck`]: a run once no text is due.
    pub(crate) fn cmd_test_check(&mut self, command: Option<String>) -> Result<Reply, MoltError> {
        let s = &self.session.settings;
        let command = command.unwrap_or_else(|| s.consulate_check_command.clone()).trim().to_string();
        if command.is_empty() {
            return Err(MoltError::Settings("no check command".to_string()));
        }
        crate::session::validate_command("consulate.check_command", &command)?;
        if s.mcp_token.is_empty() || self.check_key().is_empty() {
            return Err(MoltError::Settings("no checker's key".to_string()));
        }
        self.check.runner.test = Some(command);
        self.session.check_test = "waiting".to_string();
        self.emit_session(crate::SessionScope::Full);
        Ok(Reply::Ack)
    }

    /// The 1 s beat: settles a finished run, begins the next.
    pub(crate) fn check_tick(&mut self) {
        let now = self.presence_now();
        let ended = self.check.runner.ended.lock().ok().and_then(|mut e| e.take());
        if let Some(outcome) = ended {
            self.check_ended(&outcome, now);
        }
        let r = &self.check.runner;
        let testing = r.test.is_some() || r.is_test();
        if !testing && matches!(self.session.check_test.as_str(), "waiting" | "started") {
            // ended by a changed setting or a closed workspace
            self.session.check_test.clear();
            self.emit_session(crate::SessionScope::Full);
        }
        self.check_settle(false);
        self.check_unanswered(now);
        self.retry_count();
        self.check_history();
        self.note_partner_words();
        self.note_gone_texts();
        self.check_prune();
        self.note_shares(now);
        self.check_switched();
        self.check_wakes();
        self.check_pump(now);
        self.check_save();
        let status = self.check_status();
        if self.session.check_status != status {
            self.session.check_status = status.to_string();
            self.emit_session(crate::SessionScope::Full);
        }
    }

    /// What the republic once had decides what an unknown topic or card may
    /// be, also after a change of branch.
    pub(super) fn check_history(&mut self) {
        if self.chain.unsaved {
            // a restart may bring back the chain before it
            return self.note_choice();
        }
        let (had, group) = (&self.check.file.kept, &self.chain.consulate.group);
        let opened = had.opened || self.consulate_enabled();
        let keyed = had.keyed || had_key(group);
        let partnered = had.partnered || had_dao_key(&self.chain.diplomacy.group);
        // a key that is missing may still come while the seat is behind
        let certain = self.fork_held().is_some() || !self.chain_behind();
        let fork = if certain { self.fork_seen() } else { had.fork };
        let first = || group.iter().find_map(|(_, p)| p.get("key").filter(|_| had_key(&[(0, p.clone())]))?.as_str().map(str::to_string));
        let first_key = had.first_key.clone().or_else(first);
        if (opened, keyed, partnered, fork, &first_key) != (had.opened, had.keyed, had.partnered, had.fork, &had.first_key) {
            self.check.file.edit(|k| (k.opened, k.keyed, k.partnered, k.fork, k.first_key) = (opened, keyed, partnered, fork, first_key));
        }
    }

    /// Notes what each partner's card says, before the store forgets the last
    /// one: what never passed may be quoted by then.
    fn note_partner_words(&mut self) {
        let mut cards = self.dip.ext.open.as_mut().map(|o| std::mem::take(&mut o.cards_before)).unwrap_or_default();
        cards.extend(self.dip_card_words());
        let kept = &self.check.file.kept;
        let passed = |words: &str| kept.partner_texts.get(words).and_then(|t| t.judged.as_ref()).is_some_and(|j| j.word != Word::Rejected);
        let mut new: BTreeMap<String, Partner> = BTreeMap::new();
        for (pk, id) in cards {
            let (words, had) = (hex::encode(id), new.get(&pk).or_else(|| kept.partners.get(&pk)));
            if had.map_or(true, |p| p.words != words) {
                let replaced = had.is_some_and(|p| p.replaced || !passed(&p.words));
                new.insert(pk, Partner { words, replaced });
            }
        }
        // a new key takes over what may be quoted of the one before
        let held: BTreeSet<String> = self.dip_card_words().into_iter().map(|(pk, _)| pk).collect();
        for (pk, others) in self.dip_partner_keys() {
            let of = |pk: &String| new.get(pk).or_else(|| kept.partners.get(pk));
            let quoted = |k: &String| of(k).is_some_and(|p| p.replaced || !held.contains(k) && !passed(&p.words));
            let mine = of(&pk).cloned().unwrap_or_default();
            if !mine.replaced && others.iter().any(quoted) {
                new.insert(pk, Partner { replaced: true, ..mine });
            }
        }
        if !new.is_empty() {
            self.check.file.edit(|k| k.partners.extend(new));
        }
    }

    /// Notes the votes that may quote a text which went without having passed.
    fn note_gone_texts(&mut self) {
        let requests = self.ext.open.as_mut().map(|o| std::mem::take(&mut o.texts_gone)).unwrap_or_default();
        let messages = self.dip.ext.open.as_mut().map(|o| std::mem::take(&mut o.texts_gone)).unwrap_or_default();
        let all = requests.into_iter().map(|t| (Book::Consulate, t)).chain(messages.into_iter().map(|t| (Book::Diplomacy, t)));
        let judged = |id: &super::TextId| self.check.file.kept.text(id).and_then(|t| t.judged.as_ref()).is_some_and(|j| j.word != Word::Rejected);
        let lost: Vec<(Book, Option<String>)> = all.filter(|(book, (_, id))| !judged(&(*book, *id))).map(|(book, (of, _))| (book, of)).collect();
        if lost.is_empty() {
            return;
        }
        let mut votes: BTreeSet<u64> = BTreeSet::new();
        for (id, book, client) in self.votes_on_clients() {
            if lost.iter().any(|(b, of)| *b == book && of.as_ref().map_or(true, |c| *c == client)) {
                votes.insert(id);
            }
        }
        if !votes.is_subset(&self.check.file.kept.quoting) {
            self.check.file.edit(|k| k.quoting.extend(votes));
        }
    }

    /// Notes the fork a branch choice on the chain names.
    fn note_choice(&mut self) {
        let had = self.check.file.kept.fork;
        let fork = self.fork_held().into_iter().chain(had).min();
        if fork != had {
            self.check.file.edit(|k| k.fork = fork);
        }
    }

    /// Before a cut drops blocks: what only they tell is on the disk.
    /// `false`: it is not. What came with the cut is not saved yet, so a key
    /// is not noted here; the cut carries it.
    pub(crate) fn check_before_cut(&mut self) -> bool {
        self.note_choice();
        self.active.is_none() || self.fork_held().is_none() || self.check_write_out()
    }

    fn check_ended(&mut self, outcome: &str, now: u64) {
        let Some(run) = self.check.runner.run.take() else { return };
        // one that asked and got nothing shows nothing of the model
        if run.own && !run.spoke && (run.given || !run.asked || run.test.is_some()) {
            self.check.runner.last = LastRun::Unavailable;
        }
        let exit = outcome.strip_prefix("exit ").unwrap_or(outcome);
        if let Some(test) = run.test {
            self.session.check_test = match test.word {
                Some(CheckResult::Ok) => "OK".to_string(),
                Some(CheckResult::Rejected) => "REJECTED".to_string(),
                None => outcome.to_string(),
            };
            self.emit_session(crate::SessionScope::Full);
            return;
        }
        // what it was given is out until its own time is over
        let mute = !run.asked;
        let failed = if mute { self.check_mute() } else { 0 };
        if !run.judged {
            let r = &mut self.check.runner;
            r.mute = if mute { r.mute.saturating_add(1) } else { 0 };
            r.not_before = now.saturating_add(pause(r.mute));
        }
        if failed > 0 {
            tracing::warn!(failed, mute, exit, "check=failed");
            self.emit_session(crate::SessionScope::Full);
        }
    }

    fn check_pump(&mut self, now: u64) {
        let r = &self.check.runner;
        // one that ended just now is settled first
        let busy = r.running.load(Ordering::SeqCst) || r.ended.lock().map_or(true, |e| e.is_some());
        if busy {
            return;
        }
        let waiting = if self.check_ready() { self.check_due(now).len() } else { 0 };
        let r = &mut self.check.runner;
        let may_test = waiting == 0 && r.tested_at.map_or(true, |at| now.abs_diff(at) >= TEST_SECS);
        let test = if may_test { r.test.take() } else { None };
        let testing = test.is_some();
        let cmd = if let Some(cmd) = test {
            tracing::info!("check=test");
            r.tested_at = Some(now);
            self.session.check_test = "started".to_string();
            self.emit_session(crate::SessionScope::Full);
            cmd
        } else {
            if waiting == 0 {
                return;
            }
            tracing::info!(waiting, "check=spawned");
            self.session.settings.consulate_check_command.trim().to_string()
        };
        let own = cmd == self.session.settings.consulate_check_command.trim();
        let r = &mut self.check.runner;
        r.seq += 1;
        #[cfg(test)]
        {
            r.runs += 1;
        }
        r.run = Some(Run { own, seq: r.seq, given: false, spoke: false, asked: false, judged: false, test: testing.then(Sample::new) });
        r.running.store(true, Ordering::SeqCst);
        r.job = Arc::default();
        let (running, ended, job) = (r.running.clone(), r.ended.clone(), r.job.clone());
        let end = move |outcome: String| {
            if let Ok(mut slot) = ended.lock() {
                *slot = Some(outcome);
            }
            running.store(false, Ordering::SeqCst);
        };
        let refused = end.clone();
        // `Builder::spawn`: `thread::spawn` panics when the OS refuses a thread
        let spawned = std::thread::Builder::new()
            .name("molt-check".to_string())
            .spawn(move || {
                let fault = if testing { check_command(&cmd, &CheckEnv::of_process()).err() } else { None };
                end(fault.unwrap_or_else(|| job.run(&cmd, Duration::from_secs(RUN_SECS))));
            });
        if let Err(e) = spawned {
            refused(format!("error: {e}"));
        }
    }
}
