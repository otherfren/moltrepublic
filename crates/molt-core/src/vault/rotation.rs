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
        Self { due_at: activated.saturating_add(90 * DAY), age }
    }

    /// Whether a scheduled round should be requested.
    #[must_use]
    pub fn due(self) -> bool {
        !matches!(self.age, RotationAge::Healthy | RotationAge::Upcoming)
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
