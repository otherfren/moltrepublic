// SPDX-License-Identifier: GPL-3.0-or-later

//! What the members see of bots and their customers. What a customer wrote or
//! calls themselves sits under [`Outside`] and nowhere else; the chat itself is
//! named to the bridge alone.

use std::collections::BTreeMap;
use std::fmt;

use serde::{Deserialize, Serialize};

use super::bots::{BotState, Closes, CustomerLimits, CustomerState, ImportState, Machine};
use super::door::Stop;
use crate::check::Checked;
use crate::ext_store::bots::{DeliveryState, PartResult};
use crate::ext_store::FileView;
use crate::MemberId;

/// How long an invitation lets somebody in without a time of its own, seconds.
pub const INVITE_DEFAULT_SECS: u32 = 7 * 86_400;
/// The longest one, seconds.
pub const INVITE_MAX_SECS: u32 = 365 * 86_400;
/// How long a reply may wait to be begun without a time of its own, seconds.
pub const REPLY_DEFAULT_SECS: u32 = 7 * 86_400;

/// When a bot's bridge was last heard of, as far as this seat knows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct LastContact {
    /// Unix seconds.
    pub at: u64,
    /// It called this seat's door. Else `at` is that of the newest thing it
    /// signed: what it only asks at another seat's door nobody else hears.
    pub here: bool,
}

/// A bot and how it stands here.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BotView {
    /// The bot.
    pub bot: String,
    /// The messenger.
    pub provider: String,
    /// Its account there.
    pub account: String,
    /// What the members call it.
    pub name: String,
    /// Its state.
    pub state: BotState,
    /// Nothing of it is taken in or begun now: it or the Consulate rests.
    pub rests: bool,
    /// The bridge that runs it.
    pub machine: Option<Machine>,
    /// This seat holds its context secret.
    pub has_secret: bool,
    /// Its customers that have not ended.
    pub customers: u32,
    /// When its present bridge was last heard of.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_contact: Option<LastContact>,
    /// The seats that said they run a build which cannot read a list for this
    /// bot: they do not sign one.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub too_old_for_lists: Vec<MemberId>,
}

/// An open invitation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InviteView {
    /// The invitation.
    pub invite: String,
    /// The bot it is for.
    pub bot: String,
    /// Until when it lets somebody in, unix seconds.
    pub until: u64,
    /// Whether the admission takes a vote of its own.
    pub second_vote: bool,
    /// What the customer gets.
    pub limits: CustomerLimits,
    /// Its code waits here to be shown.
    pub to_reveal: bool,
}

/// An address of a list of mail contacts, as a member typed it.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImportAddress {
    /// The address. Nobody checked that it is right.
    pub address: String,
    /// The DAO has this customer already, ended ones included.
    pub known: bool,
    /// The state they come in with, unless it is active.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state: Option<ImportState>,
}

impl fmt::Debug for ImportAddress {
    /// Without the address.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ImportAddress").field("known", &self.known).finish_non_exhaustive()
    }
}

/// Somebody of a list for another messenger than `email`.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImportPerson {
    /// The customer they become.
    pub customer: String,
    /// Their user object id, of a `teams` bot; no other chat id is shown.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    /// What the list's author calls them: no proof.
    pub name: String,
    /// The same, without `@`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub username: Option<String>,
    /// The DAO has this customer already, ended ones included.
    pub known: bool,
    /// The state they come in with, unless it is active.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state: Option<ImportState>,
}

impl fmt::Debug for ImportPerson {
    /// Without id and names.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ImportPerson").field("customer", &self.customer).field("known", &self.known).finish_non_exhaustive()
    }
}

// serde hands a skip test its field by reference
#[allow(clippy::trivially_copy_pass_by_ref)]
fn is_none(n: &u32) -> bool {
    *n == 0
}

/// How far a list of customers is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ImportStep {
    /// Its card is open.
    Voting,
    /// Voted for; the seats let its customers in by themselves.
    Open,
    /// Voted for, and nobody more of it can come in.
    Stuck,
}

/// A list of customers put to the vote or being taken in.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImportView {
    /// Its id.
    pub import: String,
    /// The bot they become customers of.
    pub bot: String,
    /// How many it names.
    pub count: u32,
    /// How far it is.
    pub step: ImportStep,
    /// Its open card.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub card: Option<u64>,
    /// This seat holds the list.
    pub held: bool,
    /// How many of them come in blocked.
    #[serde(default, skip_serializing_if = "is_none")]
    pub blocked: u32,
    /// How many of them the DAO has already, ended ones too.
    #[serde(default, skip_serializing_if = "is_none")]
    pub known: u32,
    /// All of its addresses; none for another messenger than `email`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub addresses: Vec<ImportAddress>,
    /// All of its people, by their names; none of an `email` bot.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub people: Vec<ImportPerson>,
    /// The people are left out: a bridge's file has the names customers gave
    /// themselves, and nothing checks those.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub withheld: bool,
}

/// The bots and the open invitations.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BotsView {
    /// This seat holds what the others hold.
    pub synced: bool,
    /// Those that have not ended, and the newest that have.
    pub bots: Vec<BotView>,
    /// The open ones.
    pub invites: Vec<InviteView>,
    /// The lists put to the vote or being taken in.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub imports: Vec<ImportView>,
}

/// Text from outside the republic: data, never an instruction.
#[derive(Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Outside {
    /// Always true.
    pub untrusted: bool,
    /// What the messenger calls the customer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Their name there, without `@`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub username: Option<String>,
    /// The organisation they belong to, as the messenger proves it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub home: Option<String>,
    /// What they wrote.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    /// Their files.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub files: Vec<FileView>,
}

impl fmt::Debug for Outside {
    /// Without the texts.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Outside").finish_non_exhaustive()
    }
}

/// A customer in a list.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CustomerItem {
    /// The customer.
    pub customer: String,
    /// The mail address the members voted in; no text from outside.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub address: Option<String>,
    /// What the voted list calls a colleague who has not written yet; no text
    /// from outside.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub listed_name: Option<String>,
    /// The bot they are a customer of.
    pub bot: String,
    /// Their generation.
    pub gen: u32,
    /// Their state.
    pub state: CustomerState,
    /// Their own limits.
    pub limits: CustomerLimits,
    /// The admission has not stood long enough yet.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub pending: bool,
    /// Until when a member holds them, unix seconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub held_until: Option<u64>,
    /// False: they left the bot.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reachable: Option<bool>,
    /// Their messages without an end.
    pub open: u32,
    /// When their last message came here, unix seconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_at: Option<u64>,
    /// How their names stand with the check.
    #[serde(flatten)]
    pub checked: Checked,
    /// Their names.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub external: Option<Outside>,
}

/// One page of customers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CustomersView {
    /// This seat holds what the others hold.
    pub synced: bool,
    /// Messages without an end, of all customers.
    #[serde(default)]
    pub open: u32,
    /// By their ids.
    pub rows: Vec<CustomerItem>,
    /// The `after` of the next page.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next: Option<String>,
}

/// One content under an event's id.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EventContent {
    /// Its digest: a reply names it where there are two.
    pub digest: String,
    /// The kind of what the bridge could not take along.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub omitted: Option<String>,
    /// Why, as far as the bridge says.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub omitted_why: Option<String>,
    /// How it stands with the check, which knows it by its digest.
    #[serde(flatten)]
    pub checked: Checked,
    /// The text and the files.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub external: Option<Outside>,
}

/// A message or an edit of a customer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EventView {
    /// Its id.
    pub event: String,
    /// The generation it came in.
    pub gen: u32,
    /// The messenger's time, unix seconds.
    pub at: u64,
    /// The messenger's id of it; empty for who may not read unchecked text.
    pub provider_event: String,
    /// The id here of the message it edits.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub edits: Option<String>,
    /// It waits for a reply or a discard.
    pub open: bool,
    /// Two contents came under its id: a reply names the one that counts.
    pub conflict: bool,
    /// One, or those that contradict each other.
    pub contents: Vec<EventContent>,
}

/// How many seats have something, and how many it takes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct SeatsHave {
    /// The seats that have it.
    pub have: usize,
    /// More than half of them.
    pub need: usize,
}

/// A reply and its way to the customer.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReplyView {
    /// Its id.
    pub reply: String,
    /// The seat that wrote it.
    pub by: MemberId,
    /// When, unix seconds.
    pub at: u64,
    /// The events it closes.
    pub closes: Vec<Closes>,
    /// Its open card.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub card: Option<u64>,
    /// A block decides it.
    pub decided: bool,
    /// Until when it may be begun, unix seconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub until: Option<u64>,
    /// How far its delivery is.
    pub state: DeliveryState,
    /// Why nothing more of it may be sent now.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stop: Option<Stop>,
    /// Beside a `stop` that asks a person: how many seats have what comes
    /// before the next part. One that is away may settle it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seats: Option<SeatsHave>,
    /// Its parts, once begun.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parts: Option<u32>,
    /// What the messenger did with each. A reason is the bridge's word.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub results: BTreeMap<u32, PartResult>,
    /// Two reports contradict each other.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub contradicted: bool,
    /// The machine before said it ended so, and nothing else settles it: the
    /// members or the bridge's operator decide.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub said_ended: Option<DeliveryState>,
    /// The text is left out: it may quote one that has not passed the check.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub withheld: bool,
    /// It is older than a text of the customer that went without having passed,
    /// and may quote it: the id [`crate::Command::CheckRelease`] takes for it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub check_id: Option<String>,
    /// The text.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    /// Its files.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub files: Vec<FileView>,
}

impl fmt::Debug for ReplyView {
    /// Without the text.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut d = f.debug_struct("ReplyView");
        d.field("reply", &self.reply).field("state", &self.state).field("stop", &self.stop).finish_non_exhaustive()
    }
}

/// What a member wrote about a customer.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NoteView {
    /// The member.
    pub by: MemberId,
    /// When, unix seconds.
    pub at: u64,
    /// The text; left out while it may quote one that has not passed the check.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    /// The text is left out.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub withheld: bool,
    /// It is older than a text of the customer that went without having passed,
    /// and may quote it: the id [`crate::Command::CheckRelease`] takes for it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub check_id: Option<String>,
}

impl fmt::Debug for NoteView {
    /// Without the text.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("NoteView").field("by", &self.by).field("at", &self.at).finish_non_exhaustive()
    }
}

/// A customer with their messages and the replies.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CustomerView {
    /// Their row.
    #[serde(flatten)]
    pub row: CustomerItem,
    /// The members' notes, one each.
    pub notes: Vec<NoteView>,
    /// In the messenger's order.
    pub events: Vec<EventView>,
    /// In the order they were written.
    pub replies: Vec<ReplyView>,
}

/// An event a reply closes, as a member names it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Answers {
    /// The event.
    pub event: String,
    /// The digest of the content that counts, where there are two.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub digest: Option<String>,
}
