// SPDX-License-Identifier: GPL-3.0-or-later

//! A file shared where a client may be quoted is withheld with what is said
//! there. Decided where a reply leaves the engine: what a seat mirrors, votes
//! on and serves does not depend on it.

use std::collections::BTreeMap;

use molt_core::{ChannelRef, MessageId, Reply, Surface, UploadView};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::{About, Caller};
use crate::State;

/// The release of v0.2.0, the first build with a Consulate: no share from
/// before quotes a client.
const CONSULATE_SINCE: u64 = 1_798_070_400;
/// How often the notes are brought up to date.
const NOTE_SECS: u64 = 60;

/// Where a persisted share comes from: it outlives its message.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct Origin {
    /// `None`: a place without clients.
    #[serde(skip_serializing_if = "Option::is_none")]
    channel: Option<ChannelRef>,
    /// The client's text there passed when it was last here.
    passed: bool,
}

pub(crate) type Origins = BTreeMap<String, Origin>;

impl State {
    /// Whether the running command must not hear of share `id`.
    pub(crate) fn withholds_share(&self, id: &MessageId) -> bool {
        if self.caller == Caller::Window || !self.session.settings.consulate_check {
            return false;
        }
        let noted = self.check.file.kept.shares.get(&id.to_string());
        let live = self.chat_by_id(id).ok().map(|(_, m)| m.channel.clone());
        let Some(channel) = live.or_else(|| noted.and_then(|o| o.channel.clone())) else {
            return noted.is_none() && !self.never_opened() && self.share_identity(id).map_or(true, |(s, _)| s.shared_ts >= CONSULATE_SINCE);
        };
        let passed = noted.is_some_and(|o| o.passed) && self.root_gone(&channel);
        !passed && self.withholds_channel(&channel)
    }

    /// `channel` is about a request that is no longer held.
    fn root_gone(&self, channel: &ChannelRef) -> bool {
        let About::Root(half) = self.talks_of(channel) else { return false };
        self.ext_caught_up().is_some_and(|s| s.id_under(&half).is_none())
    }

    /// Notes where the persisted shares come from while that can be told.
    pub(super) fn note_shares(&mut self, now: u64) {
        if now.abs_diff(self.check.shares_at) < NOTE_SECS || !self.session.settings.consulate_check {
            return;
        }
        self.check.shares_at = now;
        let states = self.files_state();
        let mut new = Origins::new();
        for id in states.keys() {
            let name = id.to_string();
            let old = self.check.file.kept.shares.get(&name);
            let live = self.chat_by_id(id).ok().map(|(_, m)| m.channel.clone());
            let Some(channel) = live.or_else(|| old.and_then(|o| o.channel.clone())) else {
                new.extend(old.map(|o| (name, o.clone())));
                continue;
            };
            let origin = if matches!(self.talks_of(&channel), About::Nothing) {
                Origin::default()
            } else if self.root_gone(&channel) {
                Origin { passed: old.is_some_and(|o| o.passed), channel: Some(channel) }
            } else {
                Origin { passed: !self.withholds_channel(&channel), channel: Some(channel) }
            };
            new.insert(name, origin);
        }
        if new != self.check.file.kept.shares {
            self.check.file.edit(|k| k.shares = new);
        }
    }

    /// [`State::uploads_view`] for the running command's caller.
    pub(crate) fn uploads_shown(&self) -> Vec<UploadView> {
        let mut rows = self.uploads_view();
        rows.retain(|u| !self.withholds_share(&u.id));
        rows
    }

    /// A vote on a withheld share keeps its id and loses the file.
    fn hide_share(&self, payload: &mut Value) {
        let id = payload.get("id").and_then(Value::as_str).and_then(|id| id.parse::<MessageId>().ok());
        // no share is named without an id
        if id.map_or(true, |id| self.withholds_share(&id)) {
            let kept = |k: &str| payload.get(k).cloned().unwrap_or_default();
            *payload = serde_json::json!({ "op": kept("op"), "id": kept("id"), "withheld": true });
        }
    }

    /// `reply` as the running command's caller may have it.
    pub(crate) fn hide_shares(&self, mut reply: Reply) -> Reply {
        if self.caller == Caller::Window || !self.session.settings.consulate_check {
            return reply;
        }
        match &mut reply {
            Reply::State(s) => {
                if s.surface == Surface::Files {
                    s.applied.iter_mut().for_each(|p| self.hide_share(p));
                }
                let cards = s.pending.iter_mut().chain(&mut s.declined).chain(&mut s.accepted);
                cards.filter(|p| p.surface == Surface::Files).for_each(|p| self.hide_share(&mut p.payload));
            }
            Reply::Proposals { proposals, .. } => {
                proposals.iter_mut().filter(|p| p.surface == Surface::Files).for_each(|p| self.hide_share(&mut p.payload));
            }
            Reply::Chain { blocks, .. } => {
                blocks.iter_mut().filter(|b| b.surface == Surface::Files.as_str()).for_each(|b| self.hide_share(&mut b.payload));
            }
            Reply::Mirror(m) => m.files.retain(|f| !self.withholds_share(&f.id)),
            Reply::Session(s) if self.names_withheld(&s.notice) => {
                s.notice = "share-failed".to_string();
            }
            _ => {}
        }
        reply
    }

    /// Whether `text` holds the name of a withheld file, one whose sharing
    /// failed included.
    pub(crate) fn names_withheld(&self, text: &str) -> bool {
        if text.is_empty() || self.caller == Caller::Window || !self.session.settings.consulate_check {
            return false;
        }
        let failed = self.check.share_failed.as_ref().filter(|(_, channel)| self.withholds_channel(channel));
        failed.is_some_and(|(name, _)| text.contains(name.as_str()))
            || self.uploads_view().iter().any(|u| !u.name.is_empty() && text.contains(&u.name) && self.withholds_share(&u.id))
    }
}
