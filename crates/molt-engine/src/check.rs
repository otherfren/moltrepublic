// SPDX-License-Identifier: GPL-3.0-or-later

//! The pre-check of text from outside (`docs_archive/consulate/client_text_precheck.md`):
//! who asks, and what is kept from them. The partners' part is in
//! `crate::diplomacy::check`.

pub(crate) mod held;
pub(crate) mod kept;
mod process;
pub(crate) mod runner;
pub(crate) mod shares;
pub(crate) mod verdict;

use std::collections::HashMap;

use molt_core::board_view::request_of_topic;
use molt_core::check::CheckState;
use molt_core::consulate::bots::{BotSet, CustomerSet, InviteSet, Reply as ReplyVote};
use molt_core::consulate::client::TextPrecheck;
use molt_core::consulate::{had_key, ConsulateOp, KeyRevoke, KeySet};
use molt_core::diplomacy::had_dao_key;
use molt_core::ext_store::Book;
use molt_core::{ChannelRef, MessageId, ProposalId, ProposalRecord, Surface, UiSnapshot};
use molt_net::ext_frames::Hash;

use crate::chain::finality::AppliedAt;
use crate::consulate::root_of;
use crate::consulate::thread::half_of;
use crate::diplomacy::check::Talk;
use crate::ext_store::bots::texts::{client, of_bot};
use crate::ext_store::consulate::{messages, request_of, Consulate};
use crate::ext_store::files::{outside_ids, BlobAt};
use crate::ext_store::shelf::{hash_of, RootEntry};
use crate::ext_store::Rules;
use crate::State;

/// How far a message's `about` is followed.
pub(crate) const ABOUT_DEPTH: usize = 8;

/// A text: its store, and its id there.
pub(crate) type TextId = (Book, Hash);

/// A text that counts for something now.
pub(crate) struct Open {
    pub(crate) since: u64,
    /// Whose it is: they take turns.
    pub(crate) client: String,
    /// It was read before anything checked it: the others go first.
    pub(crate) seen: bool,
    /// Where its content is, if it is a file.
    pub(crate) file: Option<BlobAt>,
}

/// Who gave a command.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Caller {
    /// The engine, or a handle nobody named: no window.
    #[default]
    Internal,
    /// This node's window.
    Window,
    /// An MCP client with the seat key, or on stdio.
    Seat,
    /// One with the read-only key.
    Read,
    /// The checker of text from outside.
    Checker,
}

impl Caller {
    /// Which surface it is, for the log.
    fn surface(self) -> &'static str {
        match self {
            Self::Window => "window",
            Self::Seat | Self::Read | Self::Checker => "mcp",
            Self::Internal => "engine",
        }
    }
}

/// What a channel is about, as far as text from outside goes.
enum About {
    Nothing,
    Root([u8; 16]),
    Partner(Talk),
    /// The client with this API key, whatever it wrote.
    Client(String),
    /// A customer of a bot, or all of a bot's, as [`crate::ext_store::bots::texts`]
    /// names them.
    Customers(String),
    /// It may be a request's; which one nobody here knows.
    Unknown,
}

fn half(hex: Option<&str>) -> About {
    hex.and_then(half_of).map_or(About::Unknown, About::Root)
}

/// What the Consulate vote `payload` is about.
fn talks_of_card(payload: &serde_json::Value) -> About {
    let on_text = || half(root_of(payload).and_then(|r| r.get(..32)));
    match serde_json::from_value(payload.clone()) {
        Ok(ConsulateOp::KeySet(KeySet { key, .. }) | ConsulateOp::KeyRevoke(KeyRevoke { key })) => About::Client(key),
        Ok(ConsulateOp::Settings(_) | ConsulateOp::Mode(_)) => About::Nothing,
        Ok(ConsulateOp::Approach(_) | ConsulateOp::Answer(_) | ConsulateOp::Discard(_) | ConsulateOp::Message(_)) | Err(_) => on_text(),
        Ok(ConsulateOp::BotSet(BotSet { bot, .. }) | ConsulateOp::InviteSet(InviteSet { bot, .. })) => About::Customers(of_bot(&bot)),
        Ok(ConsulateOp::CustomerSet(CustomerSet { customer, .. }) | ConsulateOp::Reply(ReplyVote { customer, .. })) => About::Customers(client(&customer)),
        // the card names no bot, and an import's list is not checked
        Ok(ConsulateOp::InviteEnd(_) | ConsulateOp::ImportSet(_) | ConsulateOp::ImportAdmit(_)) => About::Unknown,
    }
}

/// The channels of one read, each asked for once.
#[derive(Default)]
pub(crate) struct Channels(HashMap<ChannelRef, (bool, bool)>);

impl Channels {
    /// Whether what is said in `channel` may quote a client or a partner, and
    /// whether it is withheld.
    pub(crate) fn of(&mut self, st: &State, channel: &ChannelRef) -> (bool, bool) {
        if let Some(known) = self.0.get(channel) {
            return *known;
        }
        let quotes = !matches!(st.talks_of(channel), About::Nothing) || st.is_on_partner(channel);
        let found = (quotes, st.withholds_channel(channel));
        self.0.insert(channel.clone(), found);
        found
    }
}

impl State {
    /// How the client text behind request, message or event `id` stands. `None`:
    /// the check is off, or no client's text is behind it.
    pub(crate) fn check_of(&self, id: &Hash) -> Option<CheckState> {
        self.check_behind(id, false)
    }

    /// The same for what members wrote about `id`: that may quote a file of the
    /// request too, and one the checker rejected closes it until it passes.
    pub(crate) fn check_quoted(&self, id: &Hash) -> Option<CheckState> {
        self.check_behind(id, true)
    }

    fn check_behind(&self, id: &Hash, mut quoted: bool) -> Option<CheckState> {
        if !self.session.settings.consulate_check {
            return None;
        }
        if let Some(state) = self.customers_root_check(id, quoted) {
            return Some(state);
        }
        let shelf = self.ext.open.as_ref().map(|o| &o.shelf);
        let mut id = *id;
        for _ in 0..ABOUT_DEPTH {
            // nothing says it was checked
            let Some(e) = shelf.and_then(|s| s.root(&id)) else { break };
            if request_of(e).is_some() {
                let state = self.check_state(&(Book::Consulate, id), e.life.is_open(self.presence_now()));
                return Some(if quoted { self.with_refused::<Consulate>(state, e) } else { state });
            }
            quoted = true;
            let Some(m) = messages(e).next() else { break };
            id = hash_of(m.about.as_ref()?);
        }
        Some(CheckState::NotChecked)
    }

    /// How what quotes the root `e` stands, whose own text stands at `state`.
    pub(crate) fn with_refused<B: Rules>(&self, state: CheckState, e: &RootEntry<B::Rec, B::Life>) -> CheckState {
        if state.passes() && self.refused_files::<B>(e).next().is_some() { CheckState::Rejected } else { state }
    }

    /// The files of `e` from outside that the checker rejected, or may have, and
    /// nobody let through since.
    pub(crate) fn refused_files<'a, B: Rules>(&'a self, e: &'a RootEntry<B::Rec, B::Life>) -> impl Iterator<Item = TextId> + 'a {
        let kept = &self.check.file.kept;
        outside_ids::<B>(e).filter(|id| kept.text(id).map_or(kept.lost_any, |t| t.is_refused() || kept.lost_any && t.judged.is_none()))
    }

    /// What a client is told of the check. Whether texts are withheld is asked
    /// of the gate every read goes through, with a request nobody has.
    pub(crate) fn precheck_report(&self) -> TextPrecheck {
        TextPrecheck {
            supported: true,
            configured: self.check_ready(),
            withholding_enforced: self.check_of(&Hash::default()).is_some_and(|c| !c.passes()),
            last_observed_run: self.check.runner.last(),
        }
    }

    /// Whether a text the agent may read stands behind `request`: only then
    /// it is woken.
    pub(crate) fn check_passed(&self, request: &str) -> bool {
        self.check_of(&hash_of(request)).map_or(true, CheckState::passes)
    }

    /// Whether an agent may read what members wrote about `request`.
    pub(crate) fn quotes_passed(&self, request: &str) -> bool {
        self.check_quoted(&hash_of(request)).map_or(true, CheckState::passes)
    }

    /// [`State::withholds`] for what members wrote about `id`.
    pub(crate) fn withholds_quotes(&self, id: &Hash) -> bool {
        self.caller != Caller::Window && self.check_quoted(id).is_some_and(|c| !c.passes())
    }

    /// Whether the running command must leave out the client text behind
    /// `id`.
    pub(crate) fn withholds(&self, id: &Hash) -> bool {
        self.caller != Caller::Window && self.check_of(id).is_some_and(|c| !c.passes())
    }

    /// The first half of the id of the request or message `channel` talks
    /// about: its thread, or the discussion of a card on it or on a file
    /// shared there.
    fn talks_of(&self, channel: &ChannelRef) -> About {
        self.talks_from(channel, &shares::Early::default(), 0)
    }

    fn talks_from(&self, channel: &ChannelRef, early: &shares::Early, depth: usize) -> About {
        match channel {
            ChannelRef::Group => About::Nothing,
            // an ordinary name where the Consulate never was
            ChannelRef::Topic { .. } if self.never_opened() => About::Nothing,
            ChannelRef::Topic { name } => request_of_topic(name).map_or(About::Nothing, |h| half(Some(h))),
            ChannelRef::Patch { id: ProposalId(id) } if self.files_vote(*id).is_some() => {
                let share = self.files_vote(*id).and_then(|p| p.get("id")?.as_str()?.parse::<MessageId>().ok());
                // a peer can make a ring of votes and files
                share.filter(|_| depth < ABOUT_DEPTH).map_or(About::Unknown, |s| self.share_talks_of(&s, early, depth + 1))
            }
            ChannelRef::Patch { id: ProposalId(id) } => match self.proposals.get(id) {
                Some(p) if self.may_quote_a_gone_text(*id, p.surface, &p.payload) => About::Unknown,
                Some(p) if p.surface == Surface::Diplomacy => self.talks_of_vote(&p.payload),
                Some(p) if p.surface != Surface::Consulate => About::Nothing,
                Some(p) => talks_of_card(&p.payload),
                None => match self.decided_outside(*id) {
                    Some((surface, p)) if self.may_quote_a_gone_text(*id, surface, p) => About::Unknown,
                    Some((Surface::Diplomacy, p)) => self.talks_of_vote(p),
                    Some((_, p)) => talks_of_card(p),
                    None if self.no_request_card(*id) => About::Nothing,
                    // its card may come yet, and the vote that opens the
                    // Consulate with it
                    None => About::Unknown,
                },
            },
        }
    }

    /// The decided vote `id` of the Consulate or of Diplomacy.
    fn decided_outside(&self, id: u64) -> Option<(Surface, &serde_json::Value)> {
        let of = [(Surface::Consulate, &self.chain.consulate.group), (Surface::Diplomacy, &self.chain.diplomacy.group)];
        of.into_iter().find_map(|(surface, group)| group.iter().find(|(pid, _)| *pid == id).map(|(_, p)| (surface, p)))
    }

    fn talks_of_vote(&self, payload: &serde_json::Value) -> About {
        match self.dip_talk(payload) {
            Talk::Nothing => About::Nothing,
            Talk::Unknown => About::Unknown,
            talk => About::Partner(talk),
        }
    }

    /// Whether every text held of the client with `key` passed.
    fn client_passes(&self, key: &str) -> bool {
        let Some(shelf) = self.ext_caught_up() else { return false };
        let mut its = shelf.roots().filter(|(_, e)| request_of(e).is_some_and(|r| r.key == key));
        its.all(|(id, _)| self.check_quoted(id).map_or(true, CheckState::passes))
    }

    /// The discussion of a Diplomacy vote, or of one nobody here knows.
    fn is_on_partner(&self, channel: &ChannelRef) -> bool {
        let ChannelRef::Patch { id: ProposalId(id) } = channel else { return false };
        if let Some(p) = self.proposals.get(id) {
            return p.surface == Surface::Diplomacy;
        }
        let elsewhere = || self.chain.applied.iter().any(|(s, list)| *s != Surface::Diplomacy && list.iter().any(|(pid, _)| *pid == Some(*id)));
        !self.chain.diplomacy.group.is_empty() && !elsewhere()
    }

    /// The vote on a file that card `id` is, open or decided.
    fn files_vote(&self, id: u64) -> Option<&serde_json::Value> {
        match self.proposals.get(&id) {
            Some(p) => Some(&p.payload).filter(|_| p.surface == Surface::Files),
            None => self.chain.applied.get(&Surface::Files)?.iter().find(|(pid, _)| *pid == Some(id)).map(|(_, p)| p),
        }
    }

    /// The republic never had the Consulate, as far as a seat that is not
    /// behind can tell.
    fn never_opened(&self) -> bool {
        !self.check.file.kept.opened && !self.consulate_enabled() && self.chain.consulate.group.is_empty() && !self.chain_behind()
    }

    /// No text from outside ever came to the republic, as far as the same
    /// seat can tell.
    fn never_outside(&self) -> bool {
        self.never_opened() && !self.was_partnered()
    }

    /// The republic has or had a DAO key: without one no partner writes.
    fn was_partnered(&self) -> bool {
        self.check.file.kept.partnered || had_dao_key(&self.chain.diplomacy.group)
    }

    /// Whether card `id`, not held here, is known to be on no text from
    /// outside: the check and the Consulate are off, or it was decided on a
    /// chain without an API key and without a DAO key.
    fn no_request_card(&self, id: u64) -> bool {
        if !self.session.settings.consulate_check && !self.consulate_enabled() {
            return true;
        }
        let retired = || self.retired.contains(&id) && !self.chain_behind();
        !self.was_partnered() && !self.check.file.kept.keyed && !had_key(&self.chain.consulate.group) && (self.applied_at(id) == AppliedAt::BelowAnchor || retired())
    }

    /// Whether `p` is a vote on a message that follows up a withheld text, or
    /// on one not here yet.
    pub(crate) fn vote_withheld(&self, p: &ProposalRecord) -> bool {
        if p.surface == Surface::Diplomacy && p.payload.get("op").and_then(|o| o.as_str()) == Some("cancel") {
            return self.session.settings.consulate_check && self.is_kept_from_agents(&self.talks_of_vote(&p.payload));
        }
        let message = p.surface == Surface::Consulate && p.payload.get("op").and_then(|o| o.as_str()) == Some("message");
        message && root_of(&p.payload).is_some_and(|r| !self.quotes_passed(r))
    }

    /// Whether agents may read what the card of the Diplomacy vote `payload`
    /// shows.
    pub(crate) fn partner_vote_passed(&self, payload: &serde_json::Value) -> bool {
        !self.session.settings.consulate_check || self.dip_talk_passes(&self.dip_card_talk(payload))
    }

    /// [`State::withholds`] for what is said in `channel`.
    pub(crate) fn withholds_channel(&self, channel: &ChannelRef) -> bool {
        self.caller != Caller::Window && self.channel_kept_from_agents(channel)
    }

    /// Whether what is said in `channel` goes to the window alone.
    pub(crate) fn channel_kept_from_agents(&self, channel: &ChannelRef) -> bool {
        self.session.settings.consulate_check && self.is_kept_from_agents(&self.talks_of(channel))
    }

    fn is_kept_from_agents(&self, about: &About) -> bool {
        match about {
            About::Nothing => false,
            About::Unknown => true,
            About::Partner(talk) => !self.dip_talk_passes(talk),
            About::Client(key) => !self.client_passes(key),
            About::Customers(owner) => !self.customers_pass(owner),
            About::Root(half) => {
                let shelf = self.ext.open.as_ref().map(|o| &o.shelf);
                let root = shelf.and_then(|s| s.id_under(half)).or_else(|| self.event_under(half).map(|(id, _)| id));
                root.map_or(true, |id| self.check_quoted(&id).is_some_and(|c| !c.passes()))
            }
        }
    }

    /// Whether message `id` may go to the running command's caller.
    pub(crate) fn withholds_message(&self, id: &MessageId) -> bool {
        self.chat_by_id(id).is_ok_and(|(_, m)| self.withholds_channel(&m.channel))
    }

    /// The window's last chat lines, less those that quote a withheld text.
    pub(crate) fn ui_state_shown(&self) -> Option<UiSnapshot> {
        let mut s = self.ui_state.clone()?;
        if self.caller == Caller::Window || !self.session.settings.consulate_check {
            return Some(s);
        }
        // without a workspace it may be one the window has not cleared yet
        if !s.toast_plain && (self.active.is_none() || self.may_name_withheld()) {
            s.toast.clear();
        }
        let ids = std::mem::take(&mut s.chat_last_ids);
        for (i, line) in s.chat_last.iter_mut().enumerate() {
            let known = ids.get(i).is_some_and(|id| {
                id.is_empty()
                    || id.parse().is_ok_and(|id| {
                        self.wake.lines.iter().any(|l| l.id == id)
                            || self.chat_by_id(&id).is_ok_and(|(_, m)| !self.withholds_channel(&m.channel))
                    })
            });
            if !known {
                line.clear();
                s.chat_withheld += 1;
            }
        }
        Some(s)
    }
}
