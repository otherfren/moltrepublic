// SPDX-License-Identifier: GPL-3.0-or-later

//! The discussion of a request (`docs_archive/consulate/consulate.md`) or of a
//! customer's message: the topic `request:<half its id>` and the vote chats of its cards live as long as
//! the store holds the request and go with it, whatever their age.

use std::collections::BTreeSet;

use molt_core::board_fold::short_id;
use molt_core::board_view::{is_request_topic, request_of_topic, request_topic};
use molt_core::{ChannelInfo, ChannelRef, MoltError, ProposalId, Reply, Surface};

use super::root_of;
use crate::ext_store::shelf::hash_of;
use crate::ext_store::Store;
use crate::State;

const RESERVED: &str = "reserved topic name";
const UNKNOWN: &str = "unknown request";
const DELETED: &str = "request deleted";
const FIXED: &str = "a request's thread ends with the request";

/// What the store says about a channel's messages.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Hold {
    /// Not a request's: the chat rules decide.
    Ordinary,
    /// The request is held.
    Keep,
    /// The request was deleted.
    Gone,
}

/// The requests as one pass over the chat needs them.
pub(crate) struct RequestChats<'a> {
    st: &'a State,
    /// `None`: not open yet.
    shelf: Option<&'a Store>,
}

/// Half a request id, as its topic names it.
pub(crate) fn half_of(hex32: &str) -> Option<[u8; 16]> {
    let mut half = [0u8; 16];
    hex::decode_to_slice(hex32, &mut half).is_ok().then_some(half)
}

impl RequestChats<'_> {
    /// [`root_of`] card `id`, open or applied.
    fn request_of_card(&self, id: ProposalId) -> Option<&str> {
        let card = self.st.proposals.get(&id.0).filter(|p| p.surface == Surface::Consulate).map(|p| &p.payload);
        let applied = || self.st.chain.consulate.group.iter().find(|(pid, _)| *pid == id.0).map(|(_, p)| p);
        root_of(card.or_else(applied)?)
    }

    pub(crate) fn hold(&self, channel: &ChannelRef) -> Hold {
        let named = match channel {
            ChannelRef::Group => None,
            ChannelRef::Topic { name } => request_of_topic(name),
            ChannelRef::Patch { id } => self.request_of_card(*id).and_then(|r| r.get(..32)),
        };
        let Some(half) = named.and_then(half_of) else { return Hold::Ordinary };
        match self.shelf {
            Some(shelf) if shelf.root_under(&half).is_some() => Hold::Keep,
            Some(shelf) if shelf.tomb_under(&half).is_some() => Hold::Gone,
            shelf => match self.st.event_talk(&half) {
                // the peers may still hold it
                Hold::Ordinary if !shelf.is_some_and(|s| s.meta.synced) => Hold::Keep,
                hold => hold,
            },
        }
    }

    /// Its thread may open: a request or a message of that id is here.
    fn holds(&self, half: &[u8; 16]) -> bool {
        self.shelf.is_some_and(|s| s.root_under(half).is_some()) || self.st.event_under(half).is_some()
    }
}

/// [`RequestChats::hold`] in a republic that may have no Consulate.
pub(crate) fn hold(chats: Option<&RequestChats<'_>>, channel: &ChannelRef) -> Hold {
    chats.map_or(Hold::Ordinary, |c| c.hold(channel))
}

impl State {
    /// `None` without the Consulate: `request:` is an ordinary name then.
    pub(crate) fn request_chats(&self) -> Option<RequestChats<'_>> {
        self.consulate_enabled().then(|| RequestChats { st: self, shelf: self.ext.open.as_ref().map(|o| &o.shelf) })
    }

    /// Whether `channel` is a request's thread, which nobody closes,
    /// reopens or forgets.
    pub(crate) fn is_request_thread(&self, channel: &ChannelRef) -> bool {
        matches!(channel, ChannelRef::Topic { name } if request_of_topic(name).is_some()) && self.consulate_enabled()
    }

    /// Refuse to close, reopen or forget a request's thread.
    pub(crate) fn refuse_request_thread_op(&self, name: &str) -> Result<(), MoltError> {
        if self.is_request_thread(&ChannelRef::Topic { name: name.trim().to_string() }) {
            return Err(MoltError::BadPayload(FIXED.into()));
        }
        Ok(())
    }

    /// The posting door: a thread opens only on a request held here, and
    /// nothing more is said about a deleted one. `alive`: the thread is there.
    pub(crate) fn refuse_request_channel(&self, channel: &ChannelRef, alive: impl Fn(&str) -> bool) -> Result<(), MoltError> {
        let refuse = |why: &str| Err(MoltError::BadPayload(why.into()));
        let Some(chats) = self.request_chats() else { return Ok(()) };
        if chats.hold(channel) == Hold::Gone {
            return refuse(DELETED);
        }
        let ChannelRef::Topic { name } = channel else { return Ok(()) };
        if !is_request_topic(name) {
            return Ok(());
        }
        let half = request_of_topic(name).and_then(half_of);
        let held = half.is_some_and(|h| chats.holds(&h));
        if held || alive(name) {
            return Ok(());
        }
        refuse(if half.is_some() { UNKNOWN } else { RESERVED })
    }

    /// Title every request topic in `infos` by its ids, never by the
    /// client's words, and say since when it is complete here.
    pub(crate) fn annotate_request_channels(&self, infos: &mut [ChannelInfo]) {
        let Some(chats) = self.request_chats() else { return };
        for i in infos {
            let ChannelRef::Topic { name } = &i.channel else { continue };
            let Some(id) = request_of_topic(name) else { continue };
            i.title = short_id(id);
            (i.closed, i.closed_by) = (false, String::new());
            if chats.hold(&i.channel) != Hold::Keep {
                continue;
            }
            i.expires_at = 0;
            let Some(half) = half_of(id) else { continue };
            let request = chats.shelf.and_then(|s| s.root_under(&half)).map(|e| (&e.group, e.life.caught, e.life.since));
            let found = request.or_else(|| self.event_under(&half).map(|(_, e)| (&e.group, false, e.life.since)));
            if let Some((whose, caught, since)) = found {
                i.title = format!("{} · {}", i.title, whose.get(..4).unwrap_or(whose));
                if caught {
                    i.complete_since = since;
                }
            }
        }
    }

    /// [`molt_core::Command::ConsulateThread`].
    pub(crate) fn cmd_consulate_thread(&self, request: &str) -> Result<Reply, MoltError> {
        self.require_consulate()?;
        Ok(Reply::TaskChat { channel: self.request_thread(request)? })
    }

    /// The channel of a held request or message, there or not yet.
    pub(crate) fn request_thread(&self, request: &str) -> Result<ChannelInfo, MoltError> {
        let channel = ChannelRef::Topic { name: request_topic(request) };
        self.refuse_request_channel(&channel, |_| false)?;
        // the topic names half the id only
        let id = hash_of(request);
        let is_event = || request.get(..32).and_then(half_of).and_then(|h| self.event_under(&h)).is_some_and(|(e, _)| e == id);
        let held = self.ext.open.as_ref().is_some_and(|o| o.shelf.root(&id).is_some()) || is_event();
        if !held || hex::encode(id) != request {
            return Err(MoltError::BadPayload(UNKNOWN.into()));
        }
        let found = self.chat_channels().into_iter().find(|i| i.channel == channel);
        Ok(found.unwrap_or_else(|| {
            let mut i = [ChannelInfo { channel, ..ChannelInfo::default() }];
            self.annotate_request_channels(&mut i);
            let [i] = i;
            i
        }))
    }

    /// The cards of held requests, and of deleted ones whose vote chat is
    /// still here: only the card ties that chat to its request.
    pub(crate) fn cards_tied_to_requests(&self) -> BTreeSet<u64> {
        let Some(chats) = self.request_chats() else { return BTreeSet::new() };
        let mut out: BTreeSet<u64> = self
            .chat
            .iter()
            .filter(|m| chats.hold(&m.channel) != Hold::Ordinary)
            .filter_map(|m| if let ChannelRef::Patch { id } = &m.channel { Some(id.0) } else { None })
            .collect();
        let held = |id: u64| chats.hold(&ChannelRef::Patch { id: ProposalId(id) }) == Hold::Keep;
        out.extend(self.proposals.keys().copied().filter(|id| held(*id)));
        out
    }
}
