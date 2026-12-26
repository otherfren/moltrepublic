// SPDX-License-Identifier: GPL-3.0-or-later
//! The versions of a request: which one is on screen, how each stands, and
//! two of them compared.

use super::compare::{compare, laid_out, Compared};
use super::*;
use crate::ConsulateVersionRow;

/// Two versions compared. A version never changes, so this holds until
/// another pair is chosen or a text arrives.
#[derive(Default)]
pub(crate) struct Comparison {
    pair: [String; 2],
    /// Both contents are here.
    pub(crate) whole: bool,
    pub(crate) text: Compared,
    pub(crate) json: Compared,
    pub(crate) files: Compared,
}

impl ConsulateUi {
    fn version_index(&self, id: &str) -> Option<usize> {
        self.item.as_ref()?.versions.iter().position(|v| v.version == id)
    }

    /// `Answer 2`.
    pub(crate) fn version_name(&self, id: &str) -> String {
        let l = self.lex();
        let Some((at, item)) = self.version_index(id).zip(self.item.as_ref()) else { return String::new() };
        let kind = if item.versions[at].role == Role::Approach { l.cs_approach } else { l.cs_answer };
        format!("{kind} {}", at + 1)
    }

    pub(crate) fn version_rows(&self) -> Vec<ConsulateVersionRow> {
        let Some(item) = self.item.as_ref() else { return Vec::new() };
        let l = self.lex();
        let row = |v: &VersionView| {
            let card = item.cards.iter().rfind(|c| c.version.as_ref() == Some(&v.version));
            let tally = card.and_then(|c| self.pending_of(c.id));
            let (state, tone) = match card.map(|c| c.state) {
                _ if v.fetched => (l.cs_st_fetched.to_string(), 3),
                _ if v.decided => (l.cs_st_decided.to_string(), 3),
                Some(ProposalState::Applied) => (l.cs_st_decided.to_string(), 3),
                Some(ProposalState::Rejected) => (l.cs_v_rejected.to_string(), 0),
                Some(ProposalState::Proposed) => match tally {
                    Some(p) => (format!("{} {}/{}", l.cs_st_vote, p.approvals, p.threshold), 2),
                    None => (l.cs_st_vote.to_string(), 2),
                },
                None => (l.cs_v_no_vote.to_string(), 0),
            };
            ConsulateVersionRow {
                id: v.version.as_str().into(),
                name: self.version_name(&v.version).into(),
                by: v.by.as_str().into(),
                state: state.into(),
                tone,
                owed: card.is_some_and(|c| c.state == ProposalState::Proposed && c.my_vote_missing),
                shown: self.version.as_ref() == Some(&v.version),
            }
        };
        item.versions.iter().map(row).collect()
    }

    /// The member's own choice: it stays, whatever comes in.
    pub(crate) fn pick_version(&mut self, id: &str) {
        if self.version_index(id).is_some() {
            (self.version, self.picked, self.pair, self.by_hand) = (Some(id.to_string()), true, None, true);
        }
    }

    pub(crate) fn answer_open(&self) -> bool {
        self.item.as_ref().is_some_and(has_open_answer)
    }

    /// The version on screen beside the one before it.
    pub(crate) fn open_compare(&mut self) {
        let Some(at) = self.version.as_deref().and_then(|v| self.version_index(v)) else { return };
        let Some(versions) = self.item.as_ref().map(|i| &i.versions).filter(|v| v.len() > 1) else { return };
        let (a, b) = if at == 0 { (0, 1) } else { (at - 1, at) };
        let pair = [versions[a].version.clone(), versions[b].version.clone()];
        self.pair_ids = versions.iter().map(|v| v.version.clone()).collect();
        self.pair = Some(pair);
    }

    /// What can be compared: the ids and their names.
    pub(crate) fn pair_names(&mut self) -> Vec<String> {
        if self.pair.is_none() {
            return Vec::new();
        }
        let versions = self.item.iter().flat_map(|i| &i.versions);
        let new: Vec<_> = versions.map(|v| &v.version).filter(|v| !self.pair_ids.contains(v)).cloned().collect();
        self.pair_ids.extend(new);
        let rows = self.version_rows();
        let name = |id: &String| rows.iter().find(|r| r.id == id).map_or_else(|| "-".to_string(), |r| format!("{} · {}", r.name, r.by));
        self.pair_ids.iter().map(name).collect()
    }

    /// Take the version at `at` of [`Self::pair_names`] as side 0 or 1.
    pub(crate) fn compare_with(&mut self, side: usize, at: usize) {
        let id = self.pair_ids.get(at).filter(|id| self.version_index(id).is_some()).cloned();
        if let (Some(slot), Some(id)) = (self.pair.as_mut().and_then(|p| p.get_mut(side)), id) {
            *slot = id;
        }
    }

    /// The places of the two in the list of versions.
    pub(crate) fn pair_at(&self) -> Option<[usize; 2]> {
        let [a, b] = self.pair.as_ref()?;
        Some([self.version_index(a)?, self.version_index(b)?])
    }

    pub(crate) fn compared(&mut self) -> Option<&Comparison> {
        fn part(t: &Option<String>) -> &str {
            t.as_deref().unwrap_or_default()
        }
        let at = self.pair_at()?;
        let (pair, versions) = (self.pair.clone()?, &self.item.as_ref()?.versions);
        let [a, b] = at.map(|i| &versions[i]);
        let whole = !loading(a) && !loading(b);
        if !self.comparison.as_ref().is_some_and(|c| c.pair == pair && c.whole == whole) {
            let mut new = Comparison { pair, whole, ..Comparison::default() };
            if whole {
                new.text = compare(part(&a.text), part(&b.text));
                new.files = compare(&ext_files::lines(&a.files), &ext_files::lines(&b.files));
                new.json = compare(&laid_out(part(&a.json)), &laid_out(part(&b.json)));
            }
            self.comparison = Some(new);
        }
        self.comparison.as_ref()
    }
}
