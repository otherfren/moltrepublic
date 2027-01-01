// SPDX-License-Identifier: GPL-3.0-or-later

//! Waking this node's own seat (`docs_archive/robo_scrum/robo_scrum_plan.md` §4.4):
//! the triggers (`poked`, `vote_pending`, `board`, `wait_due`,
//! `external`, `test`) mark a reason pending; ONE wake runs at a time and fires once the
//! running one ended and `wake_min_interval_secs` passed, with every
//! pending reason. No wake crosses the wire. The `read_actions` list says
//! what is due; the reasons are hints.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use molt_core::board_fold::BoardsState;
use molt_core::ext_store::Book;
use molt_core::wake::{
    board_wakes, is_external_vote, live_wait_keys, WakeAction, CHAIN_STUCK_REASON, EXTERNAL_REASON, TEST_REASON, WAKE_ENV,
};
use molt_core::{ChatKind, ChatMessage, MoltError, Reply, SessionScope};

use crate::check::runner::{BUDGET, SHARES};
use crate::ext_store::shelf::hash_of;
use crate::State;

/// Bytes of a test wake's stderr kept while it runs.
const STDERR_KEEP: usize = 4096;

/// Lines of it handed back.
const STDERR_LINES: usize = 8;

/// The rest after an `external` wake whose process never began; it doubles.
const START_REST_SECS: u64 = 30;
const START_REST_MAX_SECS: u64 = 1_800;
#[cfg(test)]
const NO_SPAWN: &str = "\0";
/// A command that runs so long got going.
const BEGAN: Duration = Duration::from_secs(5);

/// Wake lines kept for the chat (runtime only).
const LINES_KEEP: usize = 200;

/// How a wake ended, from its reaper thread.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(crate) struct WakeEnd {
    /// `exit <code>`, `exit signal`, `timeout`, `check failed`, `error: …`.
    outcome: String,
    /// The check a test wake failed; then nothing ran.
    check: String,
    /// The stderr tail of a test wake.
    stderr: String,
}

impl WakeEnd {
    fn of(outcome: impl Into<String>) -> WakeEnd {
        WakeEnd { outcome: outcome.into(), ..WakeEnd::default() }
    }
}

/// The wake bookkeeping. Runtime-only except `fired` (`board_wakes.json`).
#[derive(Default)]
pub(crate) struct WakeState {
    /// The wake command is running; cleared by its reaper thread.
    running: Arc<AtomicBool>,
    /// How the last wake ended, for the reaper to hand back.
    ended: Arc<Mutex<Option<WakeEnd>>>,
    /// The running wake carries the test reason.
    test_running: bool,
    /// The running wake's reasons (`MOLT_WAKE_REASON`).
    running_reason: String,
    /// The command a waiting test wake runs; `None` = the stored one.
    test_command: Option<String>,
    /// The poke and test wake lines of the open workspace's group chat.
    /// Never an event: nothing here reaches the log or the wire.
    pub(crate) lines: Vec<ChatMessage>,
    /// Reasons waiting for the next wake.
    pending: BTreeSet<String>,
    /// The newest member among the pending triggers (`MOLT_WAKE_BY`).
    pending_by: String,
    /// When the last wake fired, then when it ended (`presence_now`).
    last_at: Option<u64>,
    /// When each proposal was proposed (its envelope ts; display only).
    pub(crate) proposed_at: BTreeMap<u64, u64>,
    /// Pokes not yet answered by a chat read: poker → first arrival.
    pub(crate) pokes: BTreeMap<String, u64>,
    /// Open board batches ([`State::board_batch_begin`]); per-block board
    /// wakes hold while one is open.
    board_batch: u32,
    /// Fired `wait_due` keys (`board_wakes.json`, [`molt_core::wake::wait_key`]).
    pub(crate) fired: BTreeSet<String>,
    /// What `external` used up; saved beside `fired`.
    pub(crate) budget: external::Budget,
    /// The texts the checker was given today; the same.
    pub(crate) check_budget: external::Budget,
    /// Of these each client's.
    pub(crate) check_shares: BTreeMap<String, external::Budget>,
    /// The texts the running wake was told of, until its process began.
    covers: Vec<crate::check::TextId>,
    unstarted: bool,
    started: Arc<AtomicBool>,
    /// `external` wakes in a row whose process never began, and when the next
    /// may try.
    external_failed: (u32, u64),
    /// Test seam: no process begins.
    #[cfg(test)]
    pub(crate) no_spawn: bool,
    /// Every reason string fired, in order (tests only).
    #[cfg(test)]
    pub(crate) log: Vec<String>,
}

impl WakeState {
    /// Forget the workspace-scoped part (a switch or close).
    pub(crate) fn reset_workspace(&mut self) {
        // a wake still running belongs to the workspace left: no line here
        self.running_reason.clear();
        self.pending.clear();
        self.pending_by.clear();
        self.last_at = None;
        self.proposed_at.clear();
        self.pokes.clear();
        self.fired.clear();
        self.budget = external::Budget::default();
        self.check_budget = external::Budget::default();
        self.check_shares.clear();
        self.covers.clear();
        self.unstarted = false;
        self.started = Arc::default();
        self.external_failed = (0, 0);
        self.lines.clear();
    }

    /// An `external` wake waits already, runs, or rests after a failed start.
    pub(crate) fn holds_external(&self, now: u64) -> bool {
        self.pending.contains(EXTERNAL_REASON) || self.is_busy() || now < self.external_failed.1
    }

    /// One runs, or how it ended was not looked at yet.
    fn is_busy(&self) -> bool {
        self.running.load(Ordering::SeqCst) || self.ended.lock().map_or(true, |e| e.is_some())
    }

    /// [`Self::adopt_fired`]; a file that does not read counts as a day used
    /// up, not as none.
    pub(crate) fn adopt_saved(&mut self, read: Result<Vec<String>, molt_storage::StorageError>, now: u64) {
        match read {
            Ok(keys) => self.adopt_fired(keys),
            Err(e) => {
                tracing::warn!(error = %e, "board_wakes=unreadable");
                self.adopt_fired(Vec::new());
                self.check_budget = external::Budget::unreadable(now);
            }
        }
    }

    /// The fired keys read at open.
    pub(crate) fn adopt_fired(&mut self, keys: Vec<String>) {
        self.fired = keys.into_iter().collect();
        self.budget = external::Budget::take_from(&mut self.fired, external::KEY);
        self.check_budget = external::Budget::take_from(&mut self.fired, BUDGET);
        let of = |k: &String| Some(k.strip_prefix(SHARES)?.split_once(':')?.0.to_string());
        let clients: BTreeSet<String> = self.fired.iter().filter_map(of).collect();
        self.check_shares =
            clients.into_iter().map(|c| (external::Budget::take_from(&mut self.fired, &format!("{SHARES}{c}:")), c)).map(|(b, c)| (c, b)).collect();
    }

    #[cfg(test)]
    pub(crate) fn set_running(&self, on: bool) {
        self.running.store(on, Ordering::SeqCst);
    }
}

impl State {
    /// A trigger: mark `reason` pending unless `wake_on` switches it off,
    /// then fire if nothing holds the wake back.
    pub(crate) fn wake_trigger(&mut self, reason: &str, by: &str) {
        if !self.wake_armed(reason) {
            tracing::debug!(reason, "wake=off");
            return;
        }
        self.wake.pending.insert(reason.to_string());
        if !by.is_empty() {
            self.wake.pending_by = by.to_string();
        }
        self.wake_pump();
    }

    /// Whether a `reason` trigger would wake: a command is set and `wake_on`
    /// holds the reason (test and chain-stuck wakes ignore `wake_on`).
    pub(crate) fn wake_armed(&self, reason: &str) -> bool {
        let s = &self.session.settings;
        reason == TEST_REASON
            || (!s.poke_wake_command.trim().is_empty()
                && (reason == CHAIN_STUCK_REASON || s.wake_on.iter().any(|r| r == reason)))
    }

    /// Fire the pending reasons when no wake runs and the interval passed
    /// (a test wake does not wait for the interval).
    fn wake_pump(&mut self) {
        if self.wake.pending.is_empty() || self.wake.is_busy() {
            return;
        }
        let now = self.presence_now();
        let rest = self.session.settings.wake_min_interval_secs;
        let resting = self
            .wake
            .last_at
            .is_some_and(|last| now.saturating_sub(last) < rest);
        // a test wake runs alone: its command may be an unsaved draft
        if self.wake.pending.remove(TEST_REASON) {
            let command = self.wake.test_command.take();
            self.wake.last_at = Some(now);
            self.spawn_wake(&[TEST_REASON.to_string()], "", command);
            return;
        }
        if resting {
            return;
        }
        // held back alone: the other reasons fire
        let external = self.external_due(now);
        let mut pending = std::mem::take(&mut self.wake.pending);
        if !external && pending.remove(EXTERNAL_REASON) {
            self.wake.pending.insert(EXTERNAL_REASON.to_string());
        }
        if pending.is_empty() {
            return;
        }
        if external {
            self.external_spend(now);
        }
        let reasons: Vec<String> = pending.into_iter().collect();
        let by = std::mem::take(&mut self.wake.pending_by);
        self.wake.last_at = Some(now);
        self.spawn_wake(&reasons, &by, None);
    }

    /// The 1 s beat: hand back a finished wake, run the timed wakes, fire
    /// what waits.
    pub(crate) fn wake_tick(&mut self) {
        self.wake_started();
        let ended = self
            .wake
            .ended
            .lock()
            .map(|mut e| e.take())
            .unwrap_or_default();
        if let Some(end) = ended {
            // the rest runs from the end of a wake (§6.1)
            self.wake.last_at = Some(self.presence_now());
            self.wake_ended(end);
        }
        self.timed_wakes();
        self.wake_pump();
    }

    /// Its process began: what it was told of is told.
    pub(crate) fn wake_started(&mut self) {
        if !self.wake.started.swap(false, Ordering::SeqCst) {
            return;
        }
        self.wake.unstarted = false;
        let covers = std::mem::take(&mut self.wake.covers);
        self.wake.external_failed = (0, 0);
        if !covers.is_empty() {
            self.note_told(&covers);
        }
    }

    /// Surface how a wake ended: a test in `session.wake_test*`, a failed
    /// real one in the log and `session.wake_last`, both kinds of line in
    /// the chat.
    fn wake_ended(&mut self, end: WakeEnd) {
        let reason = std::mem::take(&mut self.wake.running_reason);
        self.wake_started();
        if std::mem::take(&mut self.wake.unstarted) && reason.split(',').any(|r| r == EXTERNAL_REASON) {
            let n = self.wake.external_failed.0.saturating_add(1);
            let rest = START_REST_SECS.saturating_mul(1 << n.min(6)).min(START_REST_MAX_SECS);
            self.wake.external_failed = (n, self.presence_now().saturating_add(rest));
            self.wake.covers.clear();
            self.wake.pending.insert(EXTERNAL_REASON.to_string());
        }
        let test = std::mem::take(&mut self.wake.test_running);
        let mut changed = self.wake_line(&reason, &result_line(&end));
        // a test's own failure is its answer; its timeout killed a process
        if end.outcome != "exit 0" && (!test || end.outcome == "timeout") {
            let exit = end.outcome.strip_prefix("exit ").unwrap_or(&end.outcome);
            tracing::warn!(%reason, %exit, "wake=failed");
        }
        if test {
            self.session.wake_test = end.outcome;
            self.session.wake_test_check = end.check;
            self.session.wake_test_stderr = end.stderr;
            changed = true;
        } else {
            let failed = if end.outcome == "exit 0" { String::new() } else { end.outcome };
            changed |= self.session.wake_last != failed;
            self.session.wake_last = failed;
        }
        if changed {
            self.emit_session(SessionScope::Full);
        }
    }

    /// Note a poke or test wake in the open workspace's group chat: a
    /// line of THIS node, held outside the event log.
    fn wake_line(&mut self, reason: &str, body: &str) -> bool {
        let noted = reason.split(',').any(|r| r == "poked" || r == TEST_REASON);
        noted && self.note_line(body)
    }

    /// A local line in the open workspace's group chat, never on the wire.
    pub(crate) fn note_line(&mut self, body: &str) -> bool {
        if self.session.active_workspace.is_empty() {
            return false;
        }
        let Ok(id) = crate::chat::mint_message_id() else {
            return false;
        };
        // a repeat folds into one line that moves to the bottom
        let mut count = 1;
        if let Some(i) = self.wake.lines.iter().rposition(|m| folded(&m.body).0 == body) {
            count += folded(&self.wake.lines.remove(i).body).1;
        }
        let text = if count > 1 { format!("{body} ({count}x)") } else { body.to_string() };
        let line = ChatMessage::text(id, self.member(), &text, crate::now_secs())
            .with_kind(ChatKind::Wake);
        self.wake.lines.push(line);
        if self.wake.lines.len() > LINES_KEEP {
            self.wake.lines.remove(0);
        }
        true
    }

    /// The wake lines the group chat shows, unless switched off.
    pub(crate) fn wake_lines(&self) -> &[ChatMessage] {
        if self.session.settings.wake_chat_lines {
            &self.wake.lines
        } else {
            &[]
        }
    }

    /// The `wait_due` trigger on the 1 s beat: every time conditional due
    /// fires once per `at` while the trigger is armed; keys no open one
    /// holds are dropped once the chain is adopted.
    fn timed_wakes(&mut self) {
        if self.session.active_workspace.is_empty() {
            return;
        }
        self.refresh_board_cache();
        let mut changed = false;
        // a refused or not yet adopted chain projects no task: pruning
        // then would re-fire every due one after the catch-up
        if self.chain.head.is_some() {
            let mut live = live_wait_keys(&self.board_state().boards);
            let mut reasons = BTreeSet::new();
            for (reason, id) in self.workflow_wakes() {
                let key = format!("{reason}/{id}");
                live.insert(key.clone());
                if self.wake.fired.insert(key) {
                    changed = true;
                    reasons.insert(reason);
                }
            }
            let before = self.wake.fired.len();
            self.wake.fired.retain(|k| live.contains(k));
            changed |= self.wake.fired.len() != before;
            // A clock edge has no incoming proposal to refresh the open board.
            // Refresh even for seats that have disabled agent wake-ups.
            if reasons.contains("workflow_active") || reasons.contains("workflow_expired") {
                self.emit_session(SessionScope::Full);
            }
            for reason in reasons {
                self.wake_trigger(reason, "");
            }
        }
        let mut fire = false;
        let due = if self.wake_armed("wait_due") { self.waits_due(self.presence_now()) } else { Vec::new() };
        for w in due {
            if self.wake.fired.insert(w.key()) {
                tracing::debug!(task = %w.task, at = %w.at, "wait_due=fired");
                changed = true;
                fire = true;
            }
        }
        if changed {
            self.save_fired();
        }
        if fire {
            self.wake_trigger("wait_due", "");
        }
    }

    /// Whether the writer took it.
    pub(crate) fn save_fired(&self) -> bool {
        self.active.as_ref().is_some_and(|active| {
            let budgets = [self.wake.budget.key(external::KEY), self.wake.check_budget.key(BUDGET)];
            let shares = self.wake.check_shares.iter().filter_map(|(c, b)| b.key(&format!("{SHARES}{c}:")));
            active.handle.save_board_wakes(self.wake.fired.iter().cloned().chain(budgets.into_iter().flatten()).chain(shares).collect())
        })
    }

    /// `board` (C§8): the applied Quests package `id` started or stopped a
    /// board or brought a task onto a running one. Only a block applied
    /// here calls this; a refold never does.
    pub(crate) fn board_wake_of(&mut self, id: u64) {
        if self.wake.board_batch > 0 {
            return;
        }
        let wakes = self.board_wakes_of(id);
        if !wakes.is_empty() {
            tracing::debug!(id, events = wakes.len(), "board_wake");
            self.wake_trigger("board", "");
        }
    }

    /// Open a batch whose blocks are settled after one wholesale
    /// re-projection (a branch switch, a relink, a tip swap, a branch
    /// choice): the board before it. Its blocks wake nothing one by one.
    pub(crate) fn board_batch_begin(&mut self) -> BoardsState {
        self.refresh_board_fold();
        self.wake.board_batch += 1;
        self.board_state().boards.clone()
    }

    /// Close the batch: one `board` wake if the board before it and the
    /// board after it differ by a C§8 event.
    pub(crate) fn board_batch_end(&mut self, before: &BoardsState) {
        self.wake.board_batch = self.wake.board_batch.saturating_sub(1);
        if self.wake.board_batch > 0 {
            return;
        }
        self.refresh_board_fold();
        let wakes = board_wakes(before, &self.board_state().boards);
        if !wakes.is_empty() {
            tracing::debug!(events = wakes.len(), "board_wake=batch");
            self.wake_trigger("board", "");
        }
    }

    /// `read_actions`: what this seat can act on now, derived on demand -
    /// votes, requests from outside, time conditionals due, tasks in
    /// progress, unread pokes.
    pub(crate) fn read_actions(&mut self) -> Vec<WakeAction> {
        let me = self.member();
        let mut out: Vec<WakeAction> = self
            .proposals
            .iter()
            .filter(|(id, p)| self.waits_on(**id, p, &me) && !self.vote_withheld(p) && !self.asks_nobody(p))
            .map(|(id, p)| (id, p, is_external_vote(p.surface, &p.payload)))
            .filter(|(id, _, external)| self.lists_vote(**id, *external))
            .map(|(id, p, external)| WakeAction::Vote {
                proposal: *id,
                surface: p.surface,
                since: self.wake.proposed_at.get(id).copied().unwrap_or(0),
                external,
            })
            .collect();
        // the proposals map is a HashMap: its order is no order
        out.sort_unstable_by_key(|a| match a {
            WakeAction::Vote { proposal, since, .. } => (*since, *proposal),
            _ => (0, 0),
        });
        out.extend(self.external_requests());
        out.extend(self.external_waits());
        self.refresh_board_cache();
        out.extend(self.task_actions(self.presence_now()));
        out.extend(self.wake.pokes.iter().map(|(by, since)| WakeAction::Poke {
            by: by.clone(),
            since: *since,
        }));
        out
    }

    /// [`molt_core::Command::TestWake`] (§6.2).
    pub(crate) fn cmd_test_wake(&mut self, command: Option<String>) -> Result<Reply, MoltError> {
        let command = command.map(|c| c.trim().to_string());
        let tested = command.as_deref().unwrap_or(&self.session.settings.poke_wake_command);
        if tested.trim().is_empty() {
            return Err(MoltError::Settings("no wake command".to_string()));
        }
        crate::session::validate_wake_command(tested)?;
        self.wake.test_command = command;
        let waiting = self.wake.is_busy();
        self.session.wake_test = if waiting { "waiting" } else { "started" }.to_string();
        self.session.wake_test_check.clear();
        self.session.wake_test_stderr.clear();
        self.wake_trigger(TEST_REASON, "");
        self.emit_session(SessionScope::Full);
        Ok(Reply::Ack)
    }

    /// Spawn the wake command, fire-and-forget (a detached thread reaps
    /// it). The command string comes ONLY from local posture or this
    /// node's own operator; wire content never reaches the command line -
    /// context rides `MOLT_WAKE_*` env vars, and the woken agent reads the
    /// actual state over MCP.
    fn spawn_wake(&mut self, reasons: &[String], by: &str, command: Option<String>) {
        let cmd = command
            .unwrap_or_else(|| self.session.settings.poke_wake_command.clone())
            .trim()
            .to_string();
        if cmd.is_empty() {
            return;
        }
        let reason = reasons.join(",");
        let test = reasons.iter().any(|r| r == TEST_REASON);
        let workspace = self.session.active_workspace.clone();
        let list = self.read_actions();
        let pending = list.iter().filter(|a| matches!(a, WakeAction::Vote { .. })).count();
        let actions = list.len();
        tracing::info!(reason = %reason, %by, pending, actions, "wake=spawned");
        #[cfg(test)]
        self.wake.log.push(reason.clone());
        self.wake.test_running = test;
        self.wake.running_reason.clone_from(&reason);
        self.wake_started();
        self.wake.unstarted = true;
        self.wake.covers.clear();
        if reasons.iter().any(|r| r == EXTERNAL_REASON) {
            let told = list.iter().filter_map(|a| match a {
                WakeAction::Request { request, customer: None, .. } => Some((Book::Consulate, hash_of(request))),
                a => self.dip_news_text(a).map(|id| (Book::Diplomacy, id)),
            });
            let messages = list.iter().filter_map(|a| if let WakeAction::Request { request, customer: Some(_), .. } = a { Some(request) } else { None });
            let messages = messages.flat_map(|id| self.event_texts(id)).map(|id| (Book::Bots, id));
            self.wake.covers = told.chain(messages).chain(self.owed()).collect();
        }
        let start = if by.is_empty() {
            format!("wake: {reason}")
        } else {
            format!("wake: {reason} by {by}")
        };
        if self.wake_line(&reason, &start) {
            self.emit_session(SessionScope::Full);
        }
        let timeout = Duration::from_secs(self.session.settings.wake_timeout_secs.max(1));
        let running = self.wake.running.clone();
        let ended = self.wake.ended.clone();
        self.wake.started = Arc::default();
        let started = self.wake.started.clone();
        #[cfg(test)]
        let cmd = if self.wake.no_spawn { NO_SPAWN.to_string() } else { cmd };
        running.store(true, Ordering::SeqCst);
        // one value per name, or this fails to compile
        let vals: [String; WAKE_ENV.len()] = [
            reason,
            by.to_string(),
            workspace,
            pending.to_string(),
            actions.to_string(),
        ];
        // `Builder::spawn`, never `thread::spawn`: the latter PANICS when the
        // OS refuses a thread, and this runs on the single-owner actor
        let spawned = std::thread::Builder::new()
            .name("molt-wake".to_string())
            .spawn(move || {
                let env = WAKE_ENV.iter().copied().zip(vals).collect();
                let end = run_wake(&cmd, env, timeout, test, &started);
                if let Ok(mut slot) = ended.lock() {
                    *slot = Some(end);
                }
                running.store(false, Ordering::SeqCst);
            });
        if let Err(e) = spawned {
            self.wake.running.store(false, Ordering::SeqCst);
            if let Ok(mut slot) = self.wake.ended.lock() {
                *slot = Some(WakeEnd::of(format!("error: {e}")));
            }
        }
    }
}

/// The chat line a wake's end leaves.
fn result_line(end: &WakeEnd) -> String {
    if end.check.is_empty() {
        format!("wake: {}", end.outcome)
    } else {
        format!("wake: {} - {}", end.outcome, end.check)
    }
}

/// Run one wake to its end or its timeout. A test wake is checked first
/// and hands back its stderr tail; a real one runs with stderr closed.
fn run_wake(cmd: &str, env: Vec<(&str, String)>, timeout: Duration, test: bool, started: &AtomicBool) -> WakeEnd {
    #[cfg(test)]
    if cmd == NO_SPAWN {
        return WakeEnd::of("error: no process".to_string());
    }
    if test {
        if let Err(check) = check::check_command(cmd, &check::CheckEnv::of_process()) {
            return WakeEnd { outcome: "check failed".to_string(), check, stderr: String::new() };
        }
    }
    let stderr = if test { std::process::Stdio::piped() } else { std::process::Stdio::null() };
    // a shell that forks for the line would take the timeout's kill itself
    let line = if check::runs_one_program(cmd) { format!("exec {cmd}") } else { cmd.to_string() };
    let mut child = match std::process::Command::new("sh")
        .arg("-c")
        .arg(line)
        .envs(env)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(stderr)
        .spawn()
    {
        Ok(child) => child,
        Err(e) => return WakeEnd::of(format!("error: {e}")),
    };
    let tail = child.stderr.take().map(tail_reader);
    let began = Instant::now();
    let deadline = began + timeout;
    let mut told = false;
    let outcome = loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                break status
                    .code()
                    .map_or_else(|| "exit signal".to_string(), |c| format!("exit {c}"));
            }
            Ok(None) if Instant::now() >= deadline => {
                // the script only: what it started keeps running
                let _ = child.kill();
                let _ = child.wait();
                break "timeout".to_string();
            }
            Ok(None) => {
                if !told && began.elapsed() >= BEGAN {
                    told = true;
                    started.store(true, Ordering::SeqCst);
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            Err(e) => break format!("error: {e}"),
        }
    };
    // so the shell says that it could not start the command
    if !told && !matches!(outcome.as_str(), "exit 126" | "exit 127") {
        started.store(true, Ordering::SeqCst);
    }
    let stderr = tail.map(Tail::take).unwrap_or_default();
    WakeEnd { outcome, check: String::new(), stderr }
}

/// The last bytes of a child's stderr, read beside it.
struct Tail {
    kept: Arc<Mutex<Vec<u8>>>,
    done: Arc<AtomicBool>,
}

fn tail_reader(mut pipe: std::process::ChildStderr) -> Tail {
    let tail = Tail { kept: Arc::default(), done: Arc::default() };
    let (kept, done) = (tail.kept.clone(), tail.done.clone());
    let reader = std::thread::Builder::new().name("molt-wake-err".to_string()).spawn(move || {
        use std::io::Read as _;
        let mut buf = [0u8; 1024];
        while let Ok(n @ 1..) = pipe.read(&mut buf) {
            if let Ok(mut k) = kept.lock() {
                k.extend_from_slice(&buf[..n]);
                let over = k.len().saturating_sub(STDERR_KEEP);
                k.drain(..over);
            }
        }
        done.store(true, Ordering::SeqCst);
    });
    if reader.is_err() {
        tail.done.store(true, Ordering::SeqCst);
    }
    tail
}

impl Tail {
    /// The last lines. A grandchild may hold the pipe open past the
    /// script's end, so the reader gets a moment, not a join.
    fn take(self) -> String {
        let until = Instant::now() + Duration::from_millis(300);
        while !self.done.load(Ordering::SeqCst) && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(5));
        }
        let bytes = self.kept.lock().map(|k| k.clone()).unwrap_or_default();
        let text = String::from_utf8_lossy(&bytes);
        let lines: Vec<&str> = text.lines().filter(|l| !l.trim().is_empty()).collect();
        lines[lines.len().saturating_sub(STDERR_LINES)..].join("\n")
    }
}

/// A wake line's body split into its text and how often it occurred.
fn folded(body: &str) -> (&str, u32) {
    body.strip_suffix("x)")
        .and_then(|b| b.rsplit_once(" ("))
        .and_then(|(text, n)| n.parse().ok().filter(|n| *n > 1).map(|n| (text, n)))
        .unwrap_or((body, 1))
}

/// Wait until the running wake ended (tests only).
#[cfg(test)]
pub(crate) fn await_idle(s: &State) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while s.wake.running.load(Ordering::SeqCst) {
        assert!(std::time::Instant::now() < deadline, "the wake never ended");
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
}

pub(crate) mod check;
pub(crate) mod external;
#[cfg(test)]
pub(crate) mod tests;
