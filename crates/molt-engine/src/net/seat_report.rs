// SPDX-License-Identifier: GPL-3.0-or-later

//! What each seat says about itself: its build (from its mirror
//! declaration) and the head it last reported (from its catch-up request
//! or beacon). Runtime only: the one who-ask at open makes every peer
//! declare again. Group members only - both ride the MLS group.

use std::collections::HashMap;

use molt_core::MemberId;

use crate::State;

/// This build, as a declaration names it. No commit id: the build embeds none.
pub(crate) const BUILD: &str = env!("CARGO_PKG_VERSION");

/// Hex digits of a head hash in `status.seats[]`.
const HEAD_HASH_HEX: usize = 12;

/// Longest build string a peer's declaration may name.
const BUILD_MAX: usize = 32;

/// The first build whose window never reads a hole as accepted
/// (`delivery_guarantee.md` §20).
const KEEPS_HOLES_SINCE: (u64, u64, u64) = (0, 1, 6);

/// Whether a declared build keeps a hole from reading as accepted.
pub(crate) fn keeps_holes(build: &str) -> bool {
    build_at_least(build, KEEPS_HOLES_SINCE)
}

/// The first build that answers a fallback's turn ask (D1).
const ANSWERS_TURN_SINCE: (u64, u64, u64) = (0, 1, 7);

/// Whether a declared build is at least `since`.
fn build_at_least(build: &str, since: (u64, u64, u64)) -> bool {
    let mut parts = build.split(['.', '-', '+']).map(|p| p.parse::<u64>().ok());
    match (parts.next().flatten(), parts.next().flatten(), parts.next().flatten()) {
        (Some(a), Some(b), Some(c)) => (a, b, c) >= since,
        _ => false,
    }
}

/// Whether a declared build answers a turn ask itself.
pub(crate) fn answers_turn(build: &str) -> bool {
    build_at_least(build, ANSWERS_TURN_SINCE)
}

/// The first build that reads a list of people for a `teams` bot.
const READS_TEAMS_LISTS_SINCE: (u64, u64, u64) = (0, 2, 3);
/// The first build that tells partners of a pause or a switch-off.
const TELLS_SWITCH_SINCE: (u64, u64, u64) = (0, 2, 4);

/// The seats' own reports, as last heard.
#[derive(Debug, Default)]
pub(crate) struct SeatReports {
    /// member -> its build ("" = it declared without one: an older build)
    builds: HashMap<MemberId, String>,
    /// member -> (height, 12-hex hash prefix, the frame's stamp) of the
    /// head it last reported
    heads: HashMap<MemberId, (u64, String, u64)>,
}

impl SeatReports {
    pub(crate) fn clear(&mut self) {
        self.builds.clear();
        self.heads.clear();
    }
}

impl State {
    /// Whether `member` reported a build (v0.1.2 and later; every such
    /// build answers gap listings).
    pub(crate) fn reported_build(&self, member: &MemberId) -> bool {
        self.seat_reports.builds.get(member).is_some_and(|b| !b.is_empty())
    }

    /// A declaration's build; called only when its capabilities are taken
    /// (the same order: the sender's clock).
    pub(crate) fn note_seat_build(&mut self, from: &MemberId, build: &str) {
        // a peer's text reaches status and logs: a safe shape or unknown
        let safe = build.len() <= BUILD_MAX
            && build.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '+' | '-'));
        let build = if safe { build.to_string() } else { String::new() };
        self.seat_reports.builds.insert(from.clone(), build);
    }

    /// Whether `member` declared a build that answers a turn ask (D1).
    pub(crate) fn seat_answers_turn(&self, member: &str) -> bool {
        self.seat_reports.builds.get(member).is_some_and(|b| answers_turn(b))
    }

    /// Whether `member` declared a build that reads a list of people for a
    /// `teams` bot; `None`: it declared nothing yet.
    pub(crate) fn seat_reads_teams_lists(&self, member: &str) -> Option<bool> {
        self.seat_reports.builds.get(member).map(|b| build_at_least(b, READS_TEAMS_LISTS_SINCE))
    }

    /// Whether `member` declared a build that tells partners of the switch;
    /// `None`: it named none.
    pub(crate) fn seat_tells_switch(&self, member: &str) -> Option<bool> {
        self.seat_reports.builds.get(member).filter(|b| !b.is_empty()).map(|b| build_at_least(b, TELLS_SWITCH_SINCE))
    }

    /// The seats on a build that keeps a hole from reading as accepted:
    /// their floors do not bound fresh frames (§18).
    pub(crate) fn fresh_safe_seats(&self) -> std::collections::BTreeSet<MemberId> {
        self.seat_reports.builds.iter().filter(|(_, b)| keeps_holes(b)).map(|(m, _)| m.clone()).collect()
    }

    /// The head a peer's own catch-up request names, with the request's
    /// stamp; only a current request reaches here (`fresh_chain_request`). Only a hex hash is
    /// taken, and only the prefix status shows.
    pub(crate) fn note_seat_head(&mut self, from: &MemberId, top: &molt_core::HeightHash, ts: u64) {
        if *from == self.member() {
            return;
        }
        if top.hash.len() < HEAD_HASH_HEX || !top.hash.chars().all(|c| c.is_ascii_hexdigit()) {
            return;
        }
        self.seat_reports.heads.insert(from.clone(), (top.height, top.hash[..HEAD_HASH_HEX].to_string(), ts));
    }

    /// Fill the reported fields of `status.seats[]`.
    pub(crate) fn fill_seat_reports(&self, seats: &mut [molt_core::SeatSync]) {
        let me = self.member();
        let short = |h: &str| h.chars().take(HEAD_HASH_HEX).collect::<String>();
        for seat in seats {
            if seat.member == me {
                seat.build = Some(BUILD.to_string());
                if let Some(head) = self.chain.head.as_ref() {
                    seat.head_hash = Some(short(&head.hash));
                    seat.head_height = Some(head.height);
                }
                continue;
            }
            seat.build = self.seat_reports.builds.get(&seat.member).filter(|b| !b.is_empty()).cloned();
            if let Some((height, hash, ts)) = self.seat_reports.heads.get(&seat.member) {
                seat.head_hash = Some(short(hash));
                seat.head_height = Some(*height);
                seat.head_ts = Some(*ts);
            }
            seat.diverged = self.chain.diverged.contains_key(&seat.member);
        }
    }
}
