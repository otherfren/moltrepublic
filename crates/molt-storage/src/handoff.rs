// SPDX-License-Identifier: GPL-3.0-or-later

//! A full channel leaves the latest engine saves here until older saves have passed.

use std::collections::BTreeMap;
use std::sync::{mpsc, Mutex, MutexGuard, PoisonError};

use molt_core::vault::{VaultAnswerOp as Op, VaultApplyMark};

use crate::log_tail::{LogState, LogTail};
use crate::{pending, OpenedWorkspace, WalletSeat, WriterMsg};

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

    pub(super) fn send(&self, tx: &crate::progress::WriterQueue<WriterMsg>, mut save: Save) -> bool {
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
            Save::WalletAnnounced(_) => Target::WalletAnnounced,
            Save::SeatStop(..) => Target::SeatStop,
            Save::FinalReached(..) => Target::FinalReached,
            Save::LinkCoordinator(_) => Target::LinkCoordinator,
            Save::VaultStatus(_) => Target::VaultStatus,
            Save::VaultAnswers(ops) => {
                if !ops.is_empty() {
                    slots.answers.get_or_insert_with(|| {
                        tx.progress.start();
                        Answers::default()
                    }).fold(std::mem::take(ops));
                }
                return true;
            }
            Save::FetchJob(job) => Target::Fetch(job.series.clone()),
            Save::RemoveFetchJob(series) => Target::Fetch(series.clone()),
            Save::MirrorJob(series, _) | Save::RemoveMirrorJob(series) => Target::Mirror(series.clone()),
        };
        if slots.latest.insert(target, save).is_none() {
            tx.progress.start();
        }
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
        latest.into_values().chain(answers.map(|a| Save::VaultAnswers(a.into_ops())))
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

    fn into_ops(self) -> Vec<Op> {
        let mut ops = Vec::new();
        if let Some((answered, applied)) = self.keep {
            ops.push(Op::Prune { answered, applied });
        }
        ops.push(Op::Answered(self.added));
        ops.extend(self.marks.into_iter().map(|(id, mark)| match mark {
            Some(m) => Op::Mark(id, m),
            None => Op::Unmark(id),
        }));
        ops
    }
}

pub(super) enum Save {
    File(pending::Write),
    /// The engine's purse statuses and handed-over view key (wallet plan
    /// §7.8), its own message for the reason of `SaveAccepted`.
    WalletSeat(WalletSeat),
    /// The purse address `WalletCreated` went out for.
    WalletAnnounced(String),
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
    VaultAnswers(Vec<molt_core::vault::VaultAnswerOp>),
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
            Self::WalletAnnounced(address) => {
                log.edit_engine(ws, state, crypto_sealed, |ts| {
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
            Self::VaultAnswers(ops) => {
                log.edit_engine(ws, state, crypto_sealed, |ts| {
                    molt_core::vault::apply_answer_ops(ts, &ops)
                });
            }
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
