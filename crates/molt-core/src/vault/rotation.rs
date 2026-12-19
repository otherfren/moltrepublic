// SPDX-License-Identifier: GPL-3.0-or-later

use serde::{Deserialize, Serialize};

/// Last locally observed contact of an unreachable seat.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct AbsentSeat {
    /// Roster name.
    pub member: crate::MemberId,
    /// Unix seconds, zero if an explicit link failure preceded first contact.
    pub last_seen: u64,
}

/// Presence prerequisite only. This never counts as signed participation.
#[derive(Default, Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct RotationReadiness {
    /// Current deposits with fixed keys and no rotation schedule.
    pub legacy_deposits: usize,
    /// Per-deposit schedules, latest activation and missing attestations.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub protected: Vec<RotationStatus>,
    /// Local outage prevents attributing silence to peers.
    pub local_down: bool,
    /// Unreachable peers in roster order.
    pub absent: Vec<AbsentSeat>,
    /// Seats with no evidence of either contact or a failed link.
    pub unknown: Vec<crate::MemberId>,
}

/// Local display only. A timer never authorizes a key change.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RotationAge {
    /// Before the two-week notice.
    Healthy,
    /// Within two weeks of the scheduled date.
    Upcoming,
    /// The scheduled day.
    Due,
    /// One to thirty completed days late.
    Overdue,
    /// Thirty-one to ninety completed days late.
    Degraded,
    /// More than ninety completed days late.
    Critical,
}

/// Timing of a protected deposit relative to its last activation.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct RotationSchedule {
    /// Next scheduled rotation in Unix seconds.
    pub due_at: u64,
    /// Age at the observation time.
    pub age: RotationAge,
}

impl RotationSchedule {
    /// Recompute after startup and on time changes using the same activation.
    #[must_use]
    pub fn at(activated: u64, now: u64) -> Self {
        const DAY: u64 = 86_400;
        let age = match now.saturating_sub(activated) / DAY {
            0..=75 => RotationAge::Healthy,
            76..=89 => RotationAge::Upcoming,
            90 => RotationAge::Due,
            91..=120 => RotationAge::Overdue,
            121..=180 => RotationAge::Degraded,
            _ => RotationAge::Critical,
        };
        Self {
            due_at: activated.saturating_add(90 * DAY),
            age,
        }
    }

    /// Whether a scheduled round should be requested.
    #[must_use]
    pub fn due(self) -> bool {
        !matches!(self.age, RotationAge::Healthy | RotationAge::Upcoming)
    }
}

/// Unanimous cancellation of the current attempt under one parent.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RotationAbort {
    /// Immutable protected version.
    pub secret_id: String,
    /// Current certificate digest or initial version id.
    pub parent: String,
    /// Digest of the authorized device roster.
    pub devices: String,
    /// Current attempt, starting at zero.
    pub attempt: u64,
    /// Identity signatures in founding order.
    pub signatures: Vec<String>,
}

impl RotationAbort {
    /// An abort cannot be used as approval of another stage or attempt.
    #[must_use]
    pub fn signing_bytes(&self, rid: &str, seat: &str) -> Vec<u8> {
        let mut bytes = b"molt-vault-rotation-abort-v1\0".to_vec();
        for field in [rid, &self.secret_id, &self.parent, &self.devices] {
            crate::put_bytes(&mut bytes, field.as_bytes());
        }
        bytes.extend(self.attempt.to_le_bytes());
        crate::put_bytes(&mut bytes, seat.as_bytes());
        bytes
    }

    /// Check the current version and parent. The caller checks the roster and signatures.
    #[must_use]
    pub fn extends(&self, rid: &str, dep: &super::VaultDeposit) -> bool {
        dep.protected_at.is_some()
            && dep.attempt == self.attempt
            && self.attempt.checked_add(1).is_some()
            && super::secret_id(rid, dep) == self.secret_id
            && self.parent
                == dep
                    .epoch
                    .as_ref()
                    .map_or_else(|| self.secret_id.clone(), |e| e.digest())
    }
}

/// Compact unanimous certificate. The transcript commits to the source
/// vectors, signed readiness, device keys and durable holder receipts.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EpochCertificate {
    /// Immutable protected version.
    pub secret_id: String,
    /// Seat with no share.
    pub depositor: String,
    /// Previous certificate digest or initial version id.
    pub parent: String,
    /// First redistribution is one.
    pub counter: u64,
    /// Current attempt under this parent, starting at zero.
    pub attempt: u64,
    /// Round nonce.
    pub nonce: String,
    /// Ordered device and source proposal digest.
    pub proposal: String,
    /// Verified redistribution transcript digest.
    pub transcript: String,
    /// Current roster's approved transport incarnation digest.
    pub devices: String,
    /// Agreed schedule origin in Unix seconds.
    pub activated_at: u64,
    /// New Feldman commitments.
    pub commitments: Vec<String>,
    /// Proposal signatures in founding order.
    pub ready: Vec<String>,
    /// Storage receipts in founding order, excluding the depositor.
    pub stored: Vec<String>,
    /// Final signatures in founding order.
    pub confirmations: Vec<String>,
}

impl EpochCertificate {
    /// The final statement, independent of the order signatures arrived.
    #[must_use]
    pub fn digest(&self) -> String {
        let mut bytes = b"molt-vault-epoch-v1\0".to_vec();
        for field in [
            &self.secret_id,
            &self.depositor,
            &self.parent,
            &self.nonce,
            &self.proposal,
            &self.transcript,
            &self.devices,
        ] {
            crate::put_bytes(&mut bytes, field.as_bytes());
        }
        bytes.extend(self.counter.to_le_bytes());
        bytes.extend(self.attempt.to_le_bytes());
        bytes.extend(self.activated_at.to_le_bytes());
        crate::put_count(&mut bytes, self.commitments.len());
        for c in &self.commitments {
            crate::put_bytes(&mut bytes, c.as_bytes());
        }
        super::sha256_hex(&bytes)
    }

    /// Reject a stale or unrelated transition during the ordered fold.
    #[must_use]
    pub fn extends(&self, rid: &str, dep: &super::VaultDeposit) -> bool {
        dep.protected_at.is_some()
            && dep.attempt == self.attempt
            && dep.depositor == self.depositor
            && super::secret_id(rid, dep) == self.secret_id
            && dep.epoch.as_ref().map_or(0, |e| e.counter).checked_add(1) == Some(self.counter)
            && self.parent
                == dep
                    .epoch
                    .as_ref()
                    .map_or_else(|| self.secret_id.clone(), |e| e.digest())
            && self.commitments.first() == dep.commitments.first()
            && self.activated_at
                >= dep
                    .epoch
                    .as_ref()
                    .map_or(dep.protected_at.unwrap_or_default(), |e| e.activated_at)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rotation_deadlines_use_completed_days() {
        let start = 123456;
        for (day, expected) in [
            (75, RotationAge::Healthy),
            (76, RotationAge::Upcoming),
            (89, RotationAge::Upcoming),
            (90, RotationAge::Due),
            (91, RotationAge::Overdue),
            (120, RotationAge::Overdue),
            (121, RotationAge::Degraded),
            (180, RotationAge::Degraded),
            (181, RotationAge::Critical),
        ] {
            let at = start + day * 86400;
            let schedule = RotationSchedule::at(start, at);
            assert_eq!(schedule.age, expected);
            assert_eq!(schedule.due_at, start + 90 * 86400);
            assert_eq!(schedule.due(), day >= 90);
            assert_eq!(RotationSchedule::at(start, at + 86399), schedule);
        }
        assert!(!RotationSchedule::at(u64::MAX, 1).due());
    }
}

#[cfg(test)]
mod wire_tests {
    use super::*;
    use crate::vault::{deposit_signing_bytes, secret_id, VaultDeposit};

    #[test]
    fn protected_identity_survives_a_cut_but_never_downgrades() {
        let mut d = VaultDeposit::default();
        let legacy = (secret_id("r", &d), deposit_signing_bytes("r", &d));
        d.protected_at = Some(42);
        let sid = secret_id("r", &d);
        let sig = deposit_signing_bytes("r", &d);
        assert_ne!(sid, legacy.0);
        assert_ne!(sig, legacy.1);
        d.epoch = Some(Box::new(EpochCertificate {
            counter: 1,
            ..Default::default()
        }));
        assert_eq!(sid, secret_id("r", &d));
        assert_eq!(sig, deposit_signing_bytes("r", &d));
        d.protected_at = Some(43);
        assert_ne!(sig, deposit_signing_bytes("r", &d));
        assert_ne!(sid, secret_id("r", &d));
    }

    #[test]
    fn abort_and_retry_are_bound_to_the_current_attempt_without_renaming_the_deposit() {
        let mut d = VaultDeposit::default();
        let genesis = serde_json::to_value(&d).expect("deposit");
        assert!(genesis.get("attempt").is_none());
        d.protected_at = Some(42);
        let sid = secret_id("r", &d);
        let signature = deposit_signing_bytes("r", &d);
        let mut a = super::RotationAbort {
            secret_id: sid.clone(),
            parent: sid.clone(),
            devices: "ab".repeat(32),
            attempt: 0,
            signatures: Vec::new(),
        };
        assert!(a.extends("r", &d));
        let op = crate::vault::VaultOp::AbortRotation(Box::new(a.clone()));
        let wire = serde_json::to_value(&op).expect("abort");
        assert_eq!(wire["op"], "abort_rotation");
        assert_eq!(
            serde_json::from_value::<crate::vault::VaultOp>(wire).expect("op"),
            op
        );
        d.attempt = 1;
        assert_eq!(secret_id("r", &d), sid);
        assert_eq!(deposit_signing_bytes("r", &d), signature);
        assert!(!a.extends("r", &d));
        a.attempt = 1;
        assert!(a.extends("r", &d));
        d.epoch = Some(Box::new(EpochCertificate {
            counter: 1,
            ..Default::default()
        }));
        assert!(!a.extends("r", &d));
        a.parent = d.epoch.as_ref().expect("epoch").digest();
        assert!(a.extends("r", &d));
    }
}

/// Local observation of the next required barrier.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RotationPhase {
    /// Collecting authenticated device declarations.
    Joining,
    /// Waiting for unanimous cancellation of a disputed attempt.
    Aborting,
    /// No pending request.
    Scheduled,
    /// Waiting for participation in one proposal.
    Ready,
    /// All-seat agreement on the opened commitment vectors.
    Transcript,
    /// All holders need to store verified shares.
    Storage,
    /// Waiting for final signatures.
    Confirm,
    /// Signed and awaiting a covering checkpoint.
    Checkpoint,
    /// Local pointer switch and retirement still pending.
    Cleanup,
}

/// Protected deposit status, also returned to MCP readers.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct RotationStatus {
    /// Majority-approved grant freeze, independent of rotation.
    #[serde(default)]
    pub frozen: bool,
    /// Local emergency pause pending a vote.
    #[serde(default)]
    pub paused: bool,
    /// Deposit id.
    pub secret_id: String,
    /// Display name.
    pub name: String,
    /// Last covered generation.
    pub epoch: u64,
    /// Schedule origin.
    pub activated_at: u64,
    /// Scheduled due date.
    pub due_at: u64,
    /// Complete days overdue.
    pub overdue_days: u64,
    /// Current barrier.
    pub phase: RotationPhase,
    /// Required seats with no verified acknowledgment yet.
    pub missing: Vec<String>,
    /// Total required in this phase.
    pub required: usize,
    /// Locally observed duration.
    pub wait_seconds: u64,
    /// Fewer than m positions declared custody after all seats responded.
    pub insufficient: bool,
    /// Latest certificate digest or initial deposit id.
    #[serde(default)]
    pub digest: String,
    /// Peers whose local retirement has not been acknowledged.
    #[serde(default)]
    pub cleanup_pending: Vec<String>,
}

/// Local schedule and cleanup observations. Never authority to change shares.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct Retirement {
    /// Covered epoch digest.
    pub digest: String,
    /// Local time of successful durable activation.
    pub activated_at: u64,
    /// Current devices reporting removal of prior staging data.
    pub devices: std::collections::BTreeMap<String, String>,
}
