// SPDX-License-Identifier: GPL-3.0-or-later

//! The task chat (`docs_archive/robo_scrum/board_graph.md` §3): a topic thread under the
//! reserved name `task:<id>`, opened from the task, titled by the board.
//! No wire change: an older build shows an ordinary topic.

use std::collections::{BTreeSet, HashSet};

use molt_core::board_fold::{short_id, Id};
use molt_core::board_view::{is_reserved_topic, task_of_topic, task_topic, BoardView};
use molt_core::{ChannelInfo, ChannelRef, MoltError, Reply};

use crate::State;

/// The faults of the task chat doors, one line each.
const RESERVED: &str = "reserved topic name";
const UNKNOWN: &str = "unknown task";
const CLOSED: &str = "task closed";
const REUSED: &str = "task chat unavailable";

impl State {
    /// Whether thread `name` is alive: not ended, forgotten here or not.
    fn topic_alive(&self, name: &str) -> bool {
        self.thread_lives().get(name).is_some_and(|life| !life.expired(crate::now_secs()))
    }

    /// Fill `task` and `title` of every task-named topic in `infos`: the
    /// task's title, or the short id when the name names no task chat.
    pub(crate) fn annotate_task_channels(&self, infos: &mut [ChannelInfo]) {
        let named = |i: &ChannelInfo| match &i.channel {
            ChannelRef::Topic { name } => task_of_topic(name),
            _ => None,
        };
        if !infos.iter().any(|i| named(i).is_some()) {
            return;
        }
        let cache = self.board_state();
        for i in infos {
            let Some(id) = named(i) else { continue };
            if let Some((t, _)) = self.workflow_task(&id) {
                i.title = t["title"].as_str().unwrap_or_default().into();
                i.task = Some(id);
                continue;
            }
            // any node may hold a `task:` topic (by hand): it is a task chat
            // only while its id names a task never removed before
            let task = cache.boards.tasks.get(&id).filter(|_| !cache.gone.contains(&id));
            i.title = task.map(|t| t.title.clone()).filter(|t| !t.is_empty()).unwrap_or_else(|| short_id(&id));
            i.task = task.map(|_| id);
        }
    }

    /// Set each task's `chat` while a thread of it is visible.
    pub(crate) fn annotate_task_chats(&self, view: &mut BoardView, gone: &BTreeSet<Id>) {
        let any = self.chat.iter().any(|m| matches!(&m.channel, ChannelRef::Topic { name } if task_of_topic(name).is_some()));
        if !any {
            return;
        }
        let open: HashSet<&str> = self
            .chat_visible()
            .filter_map(|m| match &m.channel {
                ChannelRef::Topic { name } => task_of_topic(name).map(|_| name.as_str()),
                _ => None,
            })
            .collect();
        for t in &mut view.tasks {
            let name = task_topic(&t.id);
            if !gone.contains(&t.id) && open.contains(name.as_str()) {
                t.chat = Some(ChannelRef::Topic { name }.storage_key());
            }
        }
    }

    /// The creation door of a topic (`chat_send`, `share_file`): a reserved
    /// name opens a new thread only as a live task's chat or on a held request.
    pub(crate) fn refuse_reserved_topic(&mut self, channel: &ChannelRef) -> Result<(), MoltError> {
        self.refuse_request_channel(channel, |name| self.topic_alive(name))?;
        let ChannelRef::Topic { name } = channel else {
            return Ok(());
        };
        if !is_reserved_topic(name) || self.topic_alive(name) {
            return Ok(());
        }
        self.refresh_board_fold();
        let id = task_of_topic(name).ok_or_else(|| MoltError::BadPayload(RESERVED.into()))?;
        self.task_fault(&id, true)
    }

    /// Why task `id` has no chat; `new_thread` also refuses a closed task.
    fn task_fault(&self, id: &str, new_thread: bool) -> Result<(), MoltError> {
        let cache = self.board_state();
        if let Some((task, live)) = self.workflow_task(id) {
            return if new_thread && (!live || task["status"] == "done") {
                Err(MoltError::BadPayload(CLOSED.into()))
            } else {
                Ok(())
            };
        }
        let task = cache.boards.tasks.get(id).ok_or_else(|| MoltError::BadPayload(UNKNOWN.into()))?;
        if cache.gone.contains(id) {
            return Err(MoltError::BadPayload(REUSED.into()));
        }
        if new_thread && task.verdict.is_some() {
            return Err(MoltError::BadPayload(CLOSED.into()));
        }
        Ok(())
    }

    /// `BoardTaskChat`: the task's chat channel. A live thread is
    /// returned as it stands; otherwise the task must be open, and the
    /// first `Chat` to the channel creates the thread.
    pub(crate) fn cmd_board_task_chat(&mut self, task: String) -> Result<Reply, MoltError> {
        let id = task.trim().to_ascii_lowercase();
        let name = task_topic(&id);
        if task_of_topic(&name).is_none() {
            return Err(MoltError::BadPayload(UNKNOWN.into()));
        }
        self.refresh_board_fold();
        let alive = self.topic_alive(&name);
        self.task_fault(&id, !alive)?;
        let channel = ChannelRef::Topic { name };
        let info = self.chat_channels().into_iter().find(|i| i.channel == channel);
        let info = info.unwrap_or_else(|| {
            let mut i = [ChannelInfo { channel, ..ChannelInfo::default() }];
            self.annotate_task_channels(&mut i);
            let [i] = i;
            i
        });
        Ok(Reply::TaskChat { channel: info })
    }
}

#[cfg(test)]
mod tests;
