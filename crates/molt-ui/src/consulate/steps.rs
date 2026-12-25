// SPDX-License-Identifier: GPL-3.0-or-later
//! How far an entry is, and what it waits for.

use super::*;

/// One step on the way of a request or message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Step {
    pub(crate) label: String,
    pub(crate) stand: Stand,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Stand {
    ToCome,
    Now,
    Done,
    /// It ended here, and not as hoped.
    Ended,
}

/// What stands in the way or is asked of this seat.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Hint {
    pub(crate) text: String,
    /// It asks for this seat's vote, on `version` if on one.
    pub(crate) vote: bool,
    pub(crate) version: String,
}

/// Whether the client is told of a released answer. A seat that serves no
/// client right now knows no better than its own state.
fn told(i: &ItemView) -> bool {
    let status = match i.client_sees.as_ref() {
        Some(ExternalAnswer::Result(r)) => &r.status,
        Some(ExternalAnswer::Request { status, .. }) => status,
        _ => return true,
    };
    status.status == ExternalStatus::Answered
}

pub(crate) fn steps(l: &Lexicon, i: &ItemView) -> Vec<Step> {
    let r = &i.row;
    let incoming = r.direction == Direction::In;
    let step = |label: &str, stand| Step { label: label.to_string(), stand };
    let mut out: Vec<Step> = incoming.then(|| step(l.cs_p_received, Stand::Done)).into_iter().collect();
    // decision, release, pickup
    let at: usize = match r.state {
        ItemState::Waiting | ItemState::Discussion | ItemState::Vote => 0,
        ItemState::Decided => 1,
        ItemState::Answered if !told(i) => 1,
        ItemState::Answered | ItemState::Sent => 2,
        ItemState::Fetched => 3,
        ItemState::Discarded => {
            out.push(step(l.cs_discarded, Stand::Done));
            return out;
        }
        ItemState::Withdrawn | ItemState::Revoked | ItemState::Dropped => {
            out.push(step(state_word(l, r.state).0, Stand::Ended));
            return out;
        }
    };
    let lost = i.release.as_ref().is_some_and(|x| x.held.as_deref() == Some(FORGOTTEN));
    // a refusal is told, not picked up
    let last = if r.tile == Tile::Discarded { 2 } else { 3 };
    for (n, label) in [l.cs_p_decision, l.cs_p_release, l.cs_p_pickup].into_iter().enumerate().take(last) {
        let stand = match n.cmp(&at) {
            std::cmp::Ordering::Less => Stand::Done,
            std::cmp::Ordering::Equal if lost => Stand::Ended,
            std::cmp::Ordering::Equal => Stand::Now,
            std::cmp::Ordering::Greater => Stand::ToCome,
        };
        out.push(step(label, stand));
    }
    out
}

impl ConsulateUi {
    pub(crate) fn steps(&self) -> Vec<Step> {
        self.item.as_ref().map(|i| steps(&self.lex(), i)).unwrap_or_default()
    }

    /// The most urgent first.
    pub(crate) fn hints(&self) -> Vec<Hint> {
        let l = self.lex();
        let Some(item) = self.item.as_ref() else { return Vec::new() };
        let mut out = Vec::new();
        let plain = |text: String| Hint { text, vote: false, version: String::new() };
        let open = || item.cards.iter().filter(|c| c.state == ProposalState::Proposed);
        // the one on screen before the others
        let owed = || open().filter(|c| c.my_vote_missing);
        if let Some(c) = owed().find(|c| c.version == self.version).or_else(|| owed().next()) {
            let version = c.version.clone().unwrap_or_default();
            let text = if version.is_empty() { l.cs_my_vote.to_string() } else { fill(l.cs_owed, &self.version_name(&version)) };
            // showing the one on screen is no choice of a version
            let version = if c.version == self.version { String::new() } else { version };
            out.push(Hint { text, vote: true, version });
        }
        let release = self.release();
        if !release.is_empty() {
            out.push(plain(release));
        }
        if open().next().is_some() && self.reachable < self.threshold {
            out.push(plain(l.cs_online.replace("{a}", &self.reachable.to_string()).replace("{b}", &self.threshold.to_string())));
        }
        out
    }
}
