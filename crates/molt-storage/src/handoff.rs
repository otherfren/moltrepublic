// SPDX-License-Identifier: GPL-3.0-or-later

//! A full channel leaves the latest engine saves here until older saves have passed.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex, MutexGuard, PoisonError};

use molt_core::vault::{VaultAnswerOp as Op, VaultApplyMark};

use crate::log_tail::{LogState, LogTail};
use crate::{pending, OpenedWorkspace, WalletSeat, WriterMsg};

/// Confirmation of one engine save, including its directory sync.
#[derive(Clone, Default)]
pub struct EffectMark(Arc<AtomicBool>);

impl EffectMark {
    /// A failed write stays pending until the writer retries it.
    pub fn saved(&self) -> bool {
        self.0.load(Ordering::Acquire)
    }
}

#[derive(Default)]
pub(super) struct EffectMarks {
    wallet: Option<EffectMark>,
    answers: BTreeMap<String, EffectMark>,
}

impl EffectMarks {
    pub(super) fn confirm(&mut self, ts: &molt_core::TransportState) {
        if let Some(mark) = self.wallet.take() {
            mark.0.store(true, Ordering::Release);
        }
        // A prune can overtake a pending answer in the folded batch.
        for (id, mark) in std::mem::take(&mut self.answers) {
            if !ts.vault_applied.contains_key(&id) && ts.vault_answered.as_ref().is_some_and(|ids| ids.contains(&id)) {
                mark.0.store(true, Ordering::Release);
            }
        }
    }
}

#[derive(Default)]
pub(super) struct Handoff(Mutex<Slots>);

#[derive(Default)]
struct Slots {
    closed: bool,
    queued: usize,
    latest: BTreeMap<Target, Save>,
    answers: Option<Answers>,
}

impl Handoff {
    fn slots(&self) -> MutexGuard<'_, Slots> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(super) fn send(&self, tx: &mpsc::SyncSender<WriterMsg>, mut save: Save) -> bool {
        let mut slots = self.slots();
        if slots.closed {
            return false;
        }
        // Once full, keep folding until the writer takes the slots. A newly
        // free channel position must not let a newer save overtake them.
        if slots.latest.is_empty() && slots.answers.is_none() {
            match tx.try_send(WriterMsg::Save(save)) {
                Ok(()) => {
                    slots.queued += 1;
                    return true;
                }
                Err(mpsc::TrySendError::Disconnected(_)) => return false,
                Err(mpsc::TrySendError::Full(WriterMsg::Save(value))) => save = value,
                Err(mpsc::TrySendError::Full(_)) => unreachable!(),
            }
        }
        let target = match &mut save {
            Save::File(file) => Target::File(file.key()),
            Save::WalletSeat(_) => Target::WalletSeat,
            Save::WalletAnnounced(..) => Target::WalletAnnounced,
            Save::SeatStop(..) => Target::SeatStop,
            Save::FinalReached(..) => Target::FinalReached,
            Save::LinkCoordinator(_) => Target::LinkCoordinator,
            Save::VaultStatus(_) => Target::VaultStatus,
            Save::VaultAnswers(ops, marks) => {
                if !ops.is_empty() {
                    let answers = slots.answers.get_or_insert_with(Answers::default);
                    answers.fold(std::mem::take(ops));
                    answers.receipts.append(marks);
                }
                return true;
            }
            Save::FetchJob(job) => Target::Fetch(job.series.clone()),
            Save::RemoveFetchJob(series) => Target::Fetch(series.clone()),
            Save::MirrorJob(series, _) | Save::RemoveMirrorJob(series) => Target::Mirror(series.clone()),
        };
        slots.latest.insert(target, save);
        true
    }

    pub(super) fn received(&self) {
        self.slots().queued -= 1;
    }

    pub(super) fn close(&self) {
        self.slots().closed = true;
    }

    /// Take before the next receive, including flush and close. No I/O under the lock.
    pub(super) fn take(&self) -> impl Iterator<Item = Save> {
        let (latest, answers) = {
            let mut slots = self.slots();
            if slots.queued == 0 {
                (std::mem::take(&mut slots.latest), slots.answers.take())
            } else {
                (BTreeMap::new(), None)
            }
        };
        latest.into_values().chain(answers.map(Answers::into_save))
    }
}

#[derive(PartialEq, Eq, PartialOrd, Ord)]
enum Target {
    File(pending::Key),
    WalletSeat,
    WalletAnnounced,
    SeatStop,
    FinalReached,
    LinkCoordinator,
    VaultStatus,
    Fetch(String),
    Mirror(String),
}

/// The effect of all prunes on the unknown disk state, then surviving additions.
#[derive(Default)]
struct Answers {
    receipts: BTreeMap<String, EffectMark>,
    keep: Option<(Vec<String>, Vec<String>)>,
    added: Vec<String>,
    marks: BTreeMap<String, Option<VaultApplyMark>>,
}

impl Answers {
    fn fold(&mut self, ops: Vec<Op>) {
        for op in ops {
            match op {
                Op::Answered(ids) => {
                    for id in ids {
                        if !self.added.contains(&id) {
                            self.added.push(id);
                        }
                    }
                }
                Op::Mark(id, mark) => {
                    self.marks.insert(id, Some(mark));
                }
                Op::Unmark(id) => {
                    self.marks.insert(id, None);
                }
                Op::Prune { answered, applied } => {
                    self.added.retain(|id| answered.contains(id));
                    self.marks.retain(|id, _| applied.contains(id));
                    if let Some((ids, marks)) = &mut self.keep {
                        ids.retain(|id| answered.contains(id));
                        marks.retain(|id| applied.contains(id));
                    } else {
                        self.keep = Some((answered, applied));
                    }
                }
            }
        }
    }

    fn into_save(self) -> Save {
        let mut ops = Vec::new();
        if let Some((answered, applied)) = self.keep {
            ops.push(Op::Prune { answered, applied });
        }
        ops.push(Op::Answered(self.added));
        ops.extend(self.marks.into_iter().map(|(id, mark)| match mark {
            Some(m) => Op::Mark(id, m),
            None => Op::Unmark(id),
        }));
        Save::VaultAnswers(ops, self.receipts)
    }
}

pub(super) enum Save {
    File(pending::Write),
    /// The engine's purse statuses and handed-over view key (wallet plan
    /// §7.8), its own message for the reason of `SaveAccepted`.
    WalletSeat(WalletSeat),
    /// The purse address `WalletCreated` went out for.
    WalletAnnounced(String, EffectMark),
    /// N3: the device key latched final and the stop's hold height.
    SeatStop(String, u64),
    /// The reached final height and its block id (effect gate).
    FinalReached(u64, String),
    /// `TransportState::link_coordinator`, engine-owned.
    LinkCoordinator(String),
    /// The engine's vault receipts and reveal outcomes, its own message for
    /// the reason of `SaveAccepted`.
    VaultStatus(Box<molt_core::vault::VaultStatusStore>),
    /// The engine's vault answer ops (effect gate E-V), applied to the
    /// file state in queue order.
    VaultAnswers(Vec<Op>, BTreeMap<String, EffectMark>),
    /// A piece fetch's bookkeeping (mirroring §3.2): upsert by series.
    FetchJob(Box<molt_core::FetchJob>),
    /// The fetch of this series ended.
    RemoveFetchJob(String),
    /// A mirror's bookkeeping (mirroring §3.3): upsert by series.
    MirrorJob(String, Box<molt_core::MirrorJob>),
    /// The mirror of this series is gone.
    RemoveMirrorJob(String),
}

impl Save {
    pub(super) fn apply(
        self,
        ws: &mut OpenedWorkspace,
        log: &mut LogTail,
        state: &LogState,
        files: &mut pending::Files,
        crypto_sealed: bool,
    ) {
        match self {
            Self::File(value) => files.save(ws, state, value),
            Self::WalletSeat(seat) => {
                log.edit_engine(ws, state, crypto_sealed, |ts| {
                    ts.wallet_status = seat.status;
                    ts.wallet_view = seat.view;
                    true
                });
            }
            Self::SeatStop(anchor_final, held_at) => {
                log.edit_engine(ws, state, crypto_sealed, |ts| {
                    ts.anchor_final = anchor_final;
                    ts.stop_held_at = held_at;
                    true
                });
            }
            Self::FinalReached(height, id) => {
                log.edit_engine(ws, state, false, |ts| {
                    ts.final_reached = height;
                    ts.final_reached_id = id;
                    true
                });
            }
            Self::LinkCoordinator(key) => {
                log.edit_engine(ws, state, false, |ts| {
                    ts.link_coordinator = key;
                    true
                });
            }
            Self::WalletAnnounced(address, mark) if !crypto_sealed => {
                log.effects.wallet = Some(mark);
                log.edit_engine(ws, state, false, |ts| {
                    ts.wallet_announced = address;
                    true
                });
            }
            Self::VaultStatus(status) => {
                log.edit_engine(ws, state, crypto_sealed, |ts| {
                    ts.vault_status = *status;
                    true
                });
            }
            Self::VaultAnswers(ops, marks) if !crypto_sealed => {
                let confirm = !marks.is_empty();
                log.effects.answers.extend(marks);
                log.edit_engine(ws, state, false, |ts| {
                    molt_core::vault::apply_answer_ops(ts, &ops) || confirm
                });
            }
            Self::WalletAnnounced(..) | Self::VaultAnswers(..) => {}
            Self::FetchJob(job) => {
                log.edit_engine(ws, state, crypto_sealed, |ts| {
                    match ts.file_jobs.fetch.iter_mut().find(|j| j.series == job.series) {
                        Some(slot) => *slot = *job,
                        None => ts.file_jobs.fetch.push(*job),
                    }
                    true
                });
            }
            Self::MirrorJob(series, job) => {
                log.edit_engine(ws, state, crypto_sealed, |ts| {
                    ts.mirror.jobs.insert(series, *job);
                    true
                });
            }
            Self::RemoveMirrorJob(series) => {
                log.edit_engine(ws, state, crypto_sealed, |ts| {
                    ts.mirror.jobs.remove(&series).is_some()
                });
            }
            Self::RemoveFetchJob(series) => {
                log.edit_engine(ws, state, crypto_sealed, |ts| {
                    let before = ts.file_jobs.fetch.len();
                    ts.file_jobs.fetch.retain(|j| j.series != series);
                    before != ts.file_jobs.fetch.len()
                });
            }
        }
    }
}
