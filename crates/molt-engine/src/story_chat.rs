// SPDX-License-Identifier: GPL-3.0-or-later

//! The story chat (`docs_archive/robo_scrum/robo_scrum_plan.md` D2): a topic thread under the
//! reserved name `story:<id>`, opened from the story, titled by the board.
//! No wire change: an older build shows an ordinary topic.

use std::collections::{BTreeSet, HashSet};

use molt_core::board_fold::{short_id, Id};
use molt_core::board_view::{is_reserved_topic, story_of_topic, story_topic, BoardView};
use molt_core::{ChannelInfo, ChannelRef, MoltError, Reply};

use crate::State;

/// The faults of the story chat doors, one line each.
const RESERVED: &str = "reserved topic name";
const UNKNOWN: &str = "unknown story";
const CLOSED: &str = "story closed";
const REUSED: &str = "story chat unavailable";

impl State {
    /// Whether thread `name` is alive: not ended, forgotten here or not.
    fn topic_alive(&self, name: &str) -> bool {
        self.thread_lives().get(name).is_some_and(|life| !life.expired(crate::now_secs()))
    }

    /// Fill `story` and `title` of every story-named topic in `infos`: the
    /// story's title, or the short id when the name names no story chat.
    pub(crate) fn annotate_story_channels(&self, infos: &mut [ChannelInfo]) {
        let named = |i: &ChannelInfo| match &i.channel {
            ChannelRef::Topic { name } => story_of_topic(name),
            _ => None,
        };
        if !infos.iter().any(|i| named(i).is_some()) {
            return;
        }
        let cache = self.board_state();
        for i in infos {
            let Some(id) = named(i) else { continue };
            // any node may hold a `story:` topic (an old build, by hand): it is a
            // story chat only while its id names a story never removed before
            let story = cache.boards.stories.get(&id).filter(|_| !cache.gone.contains(&id));
            i.title = story.map(|s| s.title.clone()).filter(|t| !t.is_empty()).unwrap_or_else(|| short_id(&id));
            i.story = story.map(|_| id);
        }
    }

    /// Set each story's `chat` while a thread of it is visible.
    pub(crate) fn annotate_story_chats(&self, view: &mut BoardView, gone: &BTreeSet<Id>) {
        let any = self.chat.iter().any(|m| matches!(&m.channel, ChannelRef::Topic { name } if story_of_topic(name).is_some()));
        if !any {
            return;
        }
        let open: HashSet<&str> = self
            .chat_visible()
            .filter_map(|m| match &m.channel {
                ChannelRef::Topic { name } => story_of_topic(name).map(|_| name.as_str()),
                _ => None,
            })
            .collect();
        for s in &mut view.stories {
            let name = story_topic(&s.id);
            if !gone.contains(&s.id) && open.contains(name.as_str()) {
                s.chat = Some(ChannelRef::Topic { name }.storage_key());
            }
        }
    }

    /// The creation door of a topic (`chat_send`, `share_file`): a reserved
    /// name opens a new thread only as a live story's chat.
    pub(crate) fn refuse_reserved_topic(&mut self, channel: &ChannelRef) -> Result<(), MoltError> {
        let ChannelRef::Topic { name } = channel else {
            return Ok(());
        };
        if !is_reserved_topic(name) || self.topic_alive(name) {
            return Ok(());
        }
        self.refresh_board_fold();
        let id = story_of_topic(name).ok_or_else(|| MoltError::BadPayload(RESERVED.into()))?;
        self.story_fault(&id, true)
    }

    /// Why story `id` has no chat; `new_thread` also refuses a closed story.
    fn story_fault(&self, id: &str, new_thread: bool) -> Result<(), MoltError> {
        let cache = self.board_state();
        let story = cache.boards.stories.get(id).ok_or_else(|| MoltError::BadPayload(UNKNOWN.into()))?;
        if cache.gone.contains(id) {
            return Err(MoltError::BadPayload(REUSED.into()));
        }
        if new_thread && story.verdict.is_some() {
            return Err(MoltError::BadPayload(CLOSED.into()));
        }
        Ok(())
    }

    /// `BoardStoryChat`: the story's chat channel. A live thread is
    /// returned as it stands; otherwise the story must be open, and the
    /// first `Chat` to the channel creates the thread.
    pub(crate) fn cmd_board_story_chat(&mut self, story: String) -> Result<Reply, MoltError> {
        let id = story.trim().to_ascii_lowercase();
        let name = story_topic(&id);
        if story_of_topic(&name).is_none() {
            return Err(MoltError::BadPayload(UNKNOWN.into()));
        }
        self.refresh_board_fold();
        let alive = self.topic_alive(&name);
        self.story_fault(&id, !alive)?;
        let channel = ChannelRef::Topic { name };
        let info = self.chat_channels().into_iter().find(|i| i.channel == channel);
        let info = info.unwrap_or_else(|| {
            let mut i = [ChannelInfo { channel, ..ChannelInfo::default() }];
            self.annotate_story_channels(&mut i);
            let [i] = i;
            i
        });
        Ok(Reply::StoryChat { channel: info })
    }
}

#[cfg(test)]
mod tests;
