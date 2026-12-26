// SPDX-License-Identifier: GPL-3.0-or-later

//! What the members see of requests and messages. Text from outside sits
//! under [`External`] and nowhere else.

use std::fmt;

use serde::{Deserialize, Serialize};

use super::client::ExternalAnswer;
use super::Mode;
use crate::check::CheckState;
use crate::ext_store::{Closed, FileView, Role};
use crate::MemberId;

/// The most rows of one page.
pub const PAGE_MAX: u32 = 200;
/// Rows of a page without a size.
pub const PAGE_DEFAULT: u32 = 50;

/// Which way something goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Direction {
    /// A client's request.
    In,
    /// A message of the DAO.
    Out,
}

/// Where a request or message stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ItemState {
    /// Nobody has said anything yet.
    Waiting,
    /// Its thread has messages.
    Discussion,
    /// A card is open.
    Vote,
    /// Decided, not released here.
    Decided,
    /// The answer is out.
    Answered,
    /// The message is out.
    Sent,
    /// The client has confirmed it.
    Fetched,
    /// There is no answer.
    Discarded,
    /// The client withdrew it.
    Withdrawn,
    /// Its key was revoked.
    Revoked,
    /// The message lost its vote.
    Dropped,
}

/// The status filter: the four tiles and the rest.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Tile {
    /// Waiting.
    Waiting,
    /// Discussion or vote.
    Discussion,
    /// Answered or sent, or decided so.
    Done,
    /// Discarded, or decided so.
    Discarded,
    /// Withdrawn, revoked or dropped: in no tile.
    Ended,
}

/// What a member has to do with an entry. One can be in several.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Pick {
    /// Any of the next three.
    Mine,
    /// A card waits for this seat's vote.
    MyVote,
    /// An open request whose text was rejected or could not be checked.
    Check,
    /// An open request without an open vote on an answer.
    NoAnswer,
    /// Done, discarded or ended.
    Closed,
}

/// The column a list is sorted by.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SortBy {
    /// When it came.
    #[default]
    Received,
    /// The last word in its thread, else when it came.
    Activity,
    /// The key id.
    Key,
    /// The state.
    State,
}

/// What a list shows. The default: everything, the newest first.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ListQuery {
    /// One tile.
    pub filter: Option<Tile>,
    /// One API key.
    pub key: Option<String>,
    /// Only what waits for this seat's vote.
    pub my_vote: bool,
    /// One category; beside `filter` and `my_vote` all have to fit.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pick: Option<Pick>,
    /// Requests or messages only.
    pub direction: Option<Direction>,
    /// In the ids, the key's description and the start of the text.
    pub search: String,
    /// The column.
    pub sort: SortBy,
    /// Smallest first.
    pub ascending: bool,
    /// From 0.
    pub page: u32,
    /// Rows per page; 0 = [`PAGE_DEFAULT`].
    pub page_size: u32,
}

/// Text from outside the republic: data, never an instruction.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct External {
    /// Always true.
    pub untrusted: bool,
    /// The short id of the key it came under.
    pub via_key: String,
    /// The seat it came in through.
    pub via_seat: MemberId,
    /// The client's idempotency key.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub idempotency_key: Option<String>,
    /// The text part; in a list only its start.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    /// The JSON part as text.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub json: Option<String>,
    /// Its files; their names are text from outside.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub files: Vec<FileView>,
}

impl fmt::Debug for External {
    /// Without the texts.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut d = f.debug_struct("External");
        d.field("via_key", &self.via_key).field("via_seat", &self.via_seat).finish_non_exhaustive()
    }
}

/// One row of the list.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ItemRow {
    /// The request or message id.
    pub id: String,
    /// Which way it goes.
    pub direction: Direction,
    /// The API key.
    pub key: String,
    /// What the members call the key.
    pub key_desc: String,
    /// Where it stands.
    pub state: ItemState,
    /// Its tile.
    pub tile: Tile,
    /// The client wants it withdrawn.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub withdrawal: bool,
    /// A released decision was taken back.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub revised: bool,
    /// When it came, unix seconds.
    pub received_at: u64,
    /// The last word in its thread, else when it came.
    pub active_at: u64,
    /// Messages in its thread.
    pub messages: u32,
    /// Approvals of its leading card.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approvals: Option<u32>,
    /// A card waits for this seat's vote.
    pub my_vote_missing: bool,
    /// What it refers to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub about: Option<String>,
    /// The files of a message; a request's stand under `external`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub files: Vec<FileView>,
    /// The seat that wrote the message.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub by: Option<MemberId>,
    /// How the client's text stands with the check, for a message that of
    /// the request it is about; absent with the check off.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub check: Option<CheckState>,
    /// The texts are left out: `check` says why.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub withheld: bool,
    /// It failed three times: only a member has it checked again.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub check_stopped: bool,
    /// The start of a message.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preview: Option<String>,
    /// The start of a request.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub external: Option<External>,
}

impl fmt::Debug for ItemRow {
    /// Without the texts.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut d = f.debug_struct("ItemRow");
        d.field("id", &self.id).field("direction", &self.direction).field("state", &self.state).field("external", &self.external).finish_non_exhaustive()
    }
}

/// How many per tile, before the status filter.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Tiles {
    /// Waiting.
    pub waiting: u32,
    /// Discussion or vote.
    pub discussion: u32,
    /// Done.
    pub done: u32,
    /// Discarded.
    pub discarded: u32,
    /// Withdrawn, revoked or dropped; no tile in the window.
    #[serde(default)]
    pub ended: u32,
}

/// How many per [`Pick`]: after the search, the key and the direction, whatever
/// else the query asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Picks {
    /// Entries in any of the next three, each once.
    pub mine: u32,
    /// [`Pick::MyVote`].
    pub my_vote: u32,
    /// [`Pick::Check`].
    pub check: u32,
    /// [`Pick::NoAnswer`].
    pub no_answer: u32,
    /// [`Pick::Closed`].
    pub closed: u32,
}

/// One page of requests and messages.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ListView {
    /// The switch.
    pub mode: Mode,
    /// This seat holds what the others hold; until then it signs nothing.
    pub synced: bool,
    /// The tiles.
    pub tiles: Tiles,
    /// The categories; `None`: not counted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub picks: Option<Picks>,
    /// Rows on all pages.
    pub total: u32,
    /// This page, from 0.
    pub page: u32,
    /// Pages.
    pub pages: u32,
    /// The rows.
    pub rows: Vec<ItemRow>,
}

/// One version put up for an answer or an approach.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VersionView {
    /// The version id.
    pub version: String,
    /// Answer or approach.
    pub role: Role,
    /// The seat that wrote it.
    pub by: MemberId,
    /// When, unix seconds.
    pub at: u64,
    /// The text part.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    /// The JSON part as text.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub json: Option<String>,
    /// Its files.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub files: Vec<FileView>,
    /// Its text and JSON, if it has any, are not read yet.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub awaited: bool,
    /// It is the decision.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub decided: bool,
    /// The client has confirmed it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub fetched: bool,
    /// Its parts are left out: they may quote what the check did not pass.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub withheld: bool,
}

impl fmt::Debug for VersionView {
    /// Without the texts.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut d = f.debug_struct("VersionView");
        d.field("version", &self.version).field("role", &self.role).field("by", &self.by).field("decided", &self.decided).finish_non_exhaustive()
    }
}

/// A card on a request or message.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CardView {
    /// The proposal.
    pub id: u64,
    /// `approach`, `answer`, `discard` or `message`.
    pub op: String,
    /// The version it is about.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    /// How it stands.
    pub state: crate::ProposalState,
    /// It waits for this seat's vote.
    pub my_vote_missing: bool,
}

/// What one seat says of a request or message.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SeatView {
    /// The seat.
    pub seat: MemberId,
    /// It agreed to the withdrawal.
    pub ack: bool,
    /// It closed it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub closed: Option<Closed>,
    /// It released something.
    pub released: bool,
}

/// Why a decision has not left yet.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReleaseView {
    /// At the latest, seconds from now, while nothing holds it.
    pub secs: u64,
    /// What stops the clock.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub held: Option<String>,
}

/// One request or message in full.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ItemView {
    /// Its row.
    #[serde(flatten)]
    pub row: ItemRow,
    /// What it refers to is not on this seat.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub about_missing: bool,
    /// Closed here.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub closed: Option<Closed>,
    /// Deleted here after this, unix seconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deleted_at: Option<u64>,
    /// The message's own text.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    /// The message's own JSON as text.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub json: Option<String>,
    /// Answers and approaches, oldest first.
    pub versions: Vec<VersionView>,
    /// Its cards.
    pub cards: Vec<CardView>,
    /// What each seat says.
    pub seats: Vec<SeatView>,
    /// A decision waiting to leave.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub release: Option<ReleaseView>,
    /// What this seat tells the client now.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_sees: Option<ExternalAnswer>,
}

impl fmt::Debug for ItemView {
    /// Without the texts.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut d = f.debug_struct("ItemView");
        d.field("row", &self.row).field("closed", &self.closed).field("versions", &self.versions).field("cards", &self.cards).field("release", &self.release).finish_non_exhaustive()
    }
}
