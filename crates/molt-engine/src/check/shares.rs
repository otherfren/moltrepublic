// SPDX-License-Identifier: GPL-3.0-or-later

//! A file shared where a client may be quoted is withheld with what is said
//! there. Decided where a reply leaves the engine: what a seat mirrors, votes
//! on and serves does not depend on it.

use std::cell::OnceCell;
use std::collections::{BTreeMap, BTreeSet};

use molt_core::consulate::had_key;
use molt_core::diplomacy::had_dao_key;
use molt_core::{ChainChange, ChannelRef, MessageId, Reply, Surface, UploadView};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::{About, Caller};
use crate::ext_store::consulate::request_of;
use crate::State;

/// The notice of a file that could not be shared; its name follows.
pub(crate) const SHARE_FAILED: &str = "share-failed";
/// How often the notes are brought up to date.
const NOTE_SECS: u64 = 60;

/// So many notes of files no longer kept stay; one without a note is withheld.
pub(crate) const GONE_NOTES: usize = 1_000;

/// Where a persisted share comes from: it outlives its message.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct Origin {
    /// `None`: a place where nobody outside is quoted.
    #[serde(skip_serializing_if = "Option::is_none")]
    channel: Option<ChannelRef>,
    /// The client's text there passed when it was last here.
    passed: bool,
    /// Noted by a build that knew partners may be quoted too.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    partners: bool,
}

impl Origin {
    fn new(channel: Option<ChannelRef>, passed: bool) -> Self {
        Self { channel, passed, partners: true }
    }

    pub(super) fn channel(&self) -> Option<&ChannelRef> {
        self.channel.as_ref()
    }

    fn free() -> Self {
        Self::new(None, false)
    }
}

pub(crate) type Origins = BTreeMap<String, Origin>;

/// The files kept before the first key for anybody outside, read once per reply.
#[derive(Default)]
pub(crate) struct Early(OnceCell<BTreeSet<MessageId>>);

impl Early {
    fn has(&self, st: &State, id: &MessageId) -> bool {
        self.0.get_or_init(|| st.kept_before_keys()).contains(id)
    }
}

impl State {
    /// Whether the running command must not hear of share `id`.
    pub(crate) fn withholds_share(&self, id: &MessageId) -> bool {
        self.withholds_share_in(id, &Early::default())
    }

    fn withholds_share_in(&self, id: &MessageId, early: &Early) -> bool {
        self.caller != Caller::Window && self.session.settings.consulate_check && self.is_kept_from_agents(&self.share_talks_of(id, early, 0))
    }

    /// Whose text the place share `id` was shared in is about.
    pub(super) fn share_talks_of(&self, id: &MessageId, early: &Early, depth: usize) -> About {
        let noted = self.check.file.kept.shares.get(&id.to_string());
        let live = self.chat_by_id(id).ok().map(|(_, m)| m.channel.clone());
        let Some(channel) = live.or_else(|| noted.and_then(|o| o.channel.clone())) else {
            let free = noted.is_some_and(|o| self.note_counts(o)) || self.never_outside() || early.has(self, id);
            return if free { About::Nothing } else { About::Unknown };
        };
        let about = self.talks_from(&channel, early, depth);
        let passed = noted.is_some_and(|o| o.passed) && self.root_gone(&about);
        if passed { About::Nothing } else { about }
    }

    /// Whether a note without a place says that nobody outside is quoted there.
    fn note_counts(&self, o: &Origin) -> bool {
        o.partners || !self.was_partnered()
    }

    /// The lowest fork a branch choice still on the chain names.
    pub(super) fn fork_held(&self) -> Option<u64> {
        let bases = self.chain.blocks.iter().filter_map(|b| match &b.change {
            ChainChange::BranchChosen { base_height, .. } => Some(*base_height),
            _ => None,
        });
        bases.min()
    }

    /// [`super::kept::Kept::fork`] as of now; 0 where a key this seat saw is
    /// not on the chain and nothing tells since when.
    pub(super) fn fork_seen(&self) -> Option<u64> {
        let (kept, group) = (&self.check.file.kept, &self.chain.consulate.group);
        let known = self.fork_held().into_iter().chain(kept.fork).min();
        known.or_else(|| {
            let missing = match &kept.first_key {
                Some(key) => !group.iter().any(|(_, p)| p.get("key").and_then(Value::as_str) == Some(key)),
                None => kept.keyed && !had_key(group),
            };
            let missing = missing || kept.partnered && !had_dao_key(&self.chain.diplomacy.group);
            missing.then_some(0)
        })
    }

    /// The shares kept before the first API key and the first DAO key: nobody
    /// outside can be quoted there. By the order on the chain, never by a sharer's clock.
    fn kept_before_keys(&self) -> BTreeSet<MessageId> {
        let persisted = |p: &Value| {
            let id = p.get("id").and_then(Value::as_str).filter(|_| p.get("op").and_then(Value::as_str) == Some("persist"));
            id.and_then(|id| id.parse::<MessageId>().ok())
        };
        let mut kept = BTreeSet::new();
        // which came first below a cut, nobody can tell
        if had_key(&self.consulate_seed().group) || had_dao_key(&self.diplomacy_seed().group) {
            return kept;
        }
        // above a fork the dropped branch may have had a key
        let fork = self.fork_seen();
        let below = |height: u64| fork.map_or(true, |f| height <= f);
        let blob = self.chain.checkpoint_blob.as_ref().filter(|b| below(b.upto));
        let cut = blob.and_then(|b| b.applied.iter().find(|(s, _)| *s == Surface::Files));
        kept.extend(cut.iter().flat_map(|(_, list)| list).filter_map(|(_, p)| persisted(p)));
        for block in self.chain.blocks.iter().take_while(|b| below(b.height)) {
            match &block.change {
                ChainChange::Applied { surface: Surface::Files, payload, .. } => kept.extend(persisted(payload)),
                ChainChange::Applied { surface: Surface::Consulate, payload, .. } if had_key(&[(0, payload.clone())]) => break,
                ChainChange::Applied { surface: Surface::Diplomacy, payload, .. } if had_dao_key(&[(0, payload.clone())]) => break,
                _ => {}
            }
        }
        kept
    }

    /// `about` is a text that is no longer held.
    fn root_gone(&self, about: &About) -> bool {
        if let About::Partner(talk) = about {
            return self.dip_talk_gone(talk);
        }
        if let About::Client(key) = about {
            return self.ext_caught_up().is_some_and(|s| !s.roots().any(|(_, e)| request_of(e).is_some_and(|r| r.key == *key)));
        }
        let About::Root(half) = about else { return false };
        self.ext_caught_up().is_some_and(|s| s.id_under(half).is_none())
    }

    /// Notes where the persisted shares come from while that can be told.
    pub(super) fn note_shares(&mut self, now: u64) {
        if now.abs_diff(self.check.shares_at) < NOTE_SECS || !self.session.settings.consulate_check {
            return;
        }
        self.check.shares_at = now;
        let states = self.files_state();
        let early = Early::default();
        let mut new = Origins::new();
        // a change of branch can bring one back
        let known = self.check.file.kept.shares.keys().filter_map(|id| id.parse::<MessageId>().ok());
        let gone: Vec<MessageId> = known.filter(|id| !states.contains_key(id)).take(GONE_NOTES).collect();
        for id in states.keys().chain(&gone) {
            let name = id.to_string();
            let old = self.check.file.kept.shares.get(&name);
            let live = self.chat_by_id(id).ok().map(|(_, m)| m.channel.clone());
            let Some(channel) = live.or_else(|| old.and_then(|o| o.channel.clone())) else {
                // a cut would take the order from the chain
                let noted = old.filter(|o| self.note_counts(o)).map(|_| Origin::free());
                let origin = noted.or_else(|| early.has(self, id).then(Origin::free));
                new.extend(origin.map(|o| (name, o)));
                continue;
            };
            let about = self.talks_from(&channel, &early, 0);
            let origin = if matches!(about, About::Nothing) {
                Origin::free()
            } else if self.root_gone(&about) {
                Origin::new(Some(channel), old.is_some_and(|o| o.passed))
            } else {
                Origin::new(Some(channel), !self.is_kept_from_agents(&about))
            };
            new.insert(name, origin);
        }
        if new != self.check.file.kept.shares {
            self.check.file.edit(|k| k.shares = new);
        }
    }

    /// [`State::uploads_view`] for the running command's caller.
    pub(crate) fn uploads_shown(&self) -> Vec<UploadView> {
        let early = Early::default();
        let mut rows = self.uploads_view();
        rows.retain(|u| !self.withholds_share_in(&u.id, &early));
        rows
    }

    /// A vote on a withheld share keeps its id and loses the file.
    fn hide_share(&self, payload: &mut Value, early: &Early) {
        let id = payload.get("id").and_then(Value::as_str).and_then(|id| id.parse::<MessageId>().ok());
        // no share is named without an id
        if id.map_or(true, |id| self.withholds_share_in(&id, early)) {
            let kept = |k: &str| payload.get(k).cloned().unwrap_or_default();
            *payload = serde_json::json!({ "op": kept("op"), "id": kept("id"), "withheld": true });
        }
    }

    /// The name in a vote on a partner is mostly the partner's own.
    fn hide_name(&self, payload: &mut Value) {
        let of = |k: &str| payload.get(k).and_then(Value::as_str).unwrap_or_default();
        if of("op") == "contact" && self.dip_name_kept(of("pk"), of("name")) {
            payload["name"] = Value::String(String::new());
            payload["withheld"] = Value::Bool(true);
        }
    }

    /// Leaves out of a payload of `surface` what is withheld.
    fn hide_in(&self, surface: &str, payload: &mut Value, early: &Early) {
        if surface == Surface::Files.as_str() {
            self.hide_share(payload, early);
        } else if surface == Surface::Diplomacy.as_str() {
            self.hide_name(payload);
        }
    }

    /// `reply` as the running command's caller may have it.
    pub(crate) fn hide_shares(&self, mut reply: Reply) -> Reply {
        if self.caller == Caller::Window || !self.session.settings.consulate_check {
            return reply;
        }
        let early = &Early::default();
        match &mut reply {
            Reply::State(s) => {
                let of = s.surface.as_str();
                s.applied.iter_mut().for_each(|p| self.hide_in(of, p, early));
                let cards = s.pending.iter_mut().chain(&mut s.declined).chain(&mut s.accepted);
                cards.for_each(|p| self.hide_in(p.surface.as_str(), &mut p.payload, early));
            }
            Reply::Proposals { proposals, .. } => {
                proposals.iter_mut().for_each(|p| self.hide_in(p.surface.as_str(), &mut p.payload, early));
            }
            Reply::Chain { blocks, .. } => {
                blocks.iter_mut().for_each(|b| self.hide_in(&b.surface, &mut b.payload, early));
            }
            Reply::Mirror(m) => m.files.retain(|f| !self.withholds_share_in(&f.id, early)),
            Reply::Session(s) if s.notice.starts_with(SHARE_FAILED) && self.may_name_withheld() => {
                s.notice = SHARE_FAILED.to_string();
            }
            _ => {}
        }
        reply
    }

    /// Whether a notice or a toast may name what is withheld from the
    /// running command's caller.
    pub(crate) fn may_name_withheld(&self) -> bool {
        self.caller != Caller::Window && self.session.settings.consulate_check && !self.never_outside()
    }
}
