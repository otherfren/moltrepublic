// SPDX-License-Identifier: GPL-3.0-or-later

//! What a bridge is told at the door (`docs/17_bots_and_customers.md`, "Calls
//! of a bridge"). Every word here is part of the contract with it.

use std::collections::BTreeMap;

use serde::Serialize;

use super::bots::{BotState, CustomerState};
use crate::ext_store::bots::{DeliveryState, PartResult};
use crate::ext_store::{ExtFile, ExtText, MemberSecret};

/// Events in one call.
pub const EVENTS_MAX: usize = 32;
/// Rows on one page.
pub const PAGE_MAX: usize = 100;
/// How far ahead of the door's clock a contact or a beginning may be, milliseconds.
pub const AHEAD_MS: u64 = 600_000;
/// The longest a reply may wait to be begun, seconds.
pub const REPLY_WAIT_MAX: u64 = 30 * 86_400;

/// Why a call has no result.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "code", rename_all = "snake_case")]
pub enum BridgeRefusal {
    /// No bot names this key.
    NoBridge,
    /// This seat does not know enough to speak for the DAO.
    NotSynced,
    /// The disk or the store takes nothing now.
    Busy,
    /// Another bridge runs that bot, or nobody does.
    NotYourBot,
    /// Not signed by the bot's present machine.
    Machine,
    /// A field is wrong.
    Malformed {
        /// Which, one line.
        why: String,
    },
    /// Nothing under that id.
    NotFound,
    /// Something else is stored under that id.
    Conflict,
    /// Its time is too far ahead.
    Ahead,
    /// The redemption asks for another generation than the next. Nothing is
    /// stored, no invitation used up.
    WrongGen {
        /// The one to ask for.
        gen: u32,
    },
    /// Two redemptions came under this operation id: neither lets anybody in.
    OpReused,
    /// The DAO does not know the customer.
    UnknownCustomer,
    /// `begun` is not stored.
    NotBegun,
    /// A part before it has no result.
    PartBefore {
        /// The first one.
        part: u32,
    },
    /// The reply may not be begun now.
    Stopped {
        /// Why.
        stop: Stop,
    },
}

/// Where a redemption stands: one list for the first call and every repeat.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum AdmissionState {
    /// Ask again.
    Pending,
    /// They are a customer.
    Admitted {
        /// The one they are in now.
        generation: u32,
    },
    /// The invitation let somebody else in, or them once before.
    Used,
    /// The members ended the invitation.
    Ended,
    /// Its time is over.
    Expired,
    /// No invitation has this code.
    WrongCode,
    /// The members shut them out.
    Blocked,
    /// The members voted against it.
    Declined,
}

/// What became of one event of a call.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(tag = "result", rename_all = "snake_case")]
pub enum EventResult {
    /// Taken in.
    Stored,
    /// It is here already.
    Duplicate,
    /// Another content is here under its id; both are kept.
    Conflict,
    /// Too many for now.
    Limit {
        /// Try again then, seconds.
        retry_after: u64,
    },
    /// Larger than this customer may send; it never passes.
    TooLarge,
    /// A member holds the customer.
    Held {
        /// Until then, unix seconds.
        until: u64,
    },
    /// The bot or the Consulate rests.
    Paused,
    /// The DAO does not know them, or not yet for good.
    UnknownCustomer,
    /// Their generation is over.
    StaleGeneration,
    /// A file it names was not uploaded.
    FileMissing,
    /// An earlier one of this customer was not stored.
    AfterEarlier,
}

impl EventResult {
    /// Whether the later ones of the customer wait for it.
    #[must_use]
    pub fn holds_later(self) -> bool {
        matches!(self, Self::Limit { .. } | Self::Held { .. } | Self::Paused | Self::FileMissing)
    }
}

/// What became of a contact.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(tag = "result", rename_all = "snake_case")]
pub enum ContactResult {
    /// It is the newest.
    Stored,
    /// One at least as new is here.
    Outdated {
        /// Its time, milliseconds.
        at_ms: u64,
    },
}

/// What became of a report.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ReportResult {
    /// Kept.
    Stored,
    /// The same is here already.
    Duplicate,
    /// Kept, and it contradicts another: the members see it.
    Contradicts,
}

/// An open invitation, as a bridge tells codes apart.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct InviteRow {
    /// The invitation.
    pub invite: String,
    /// SHA-256 of its code.
    pub code: String,
    /// Until when it lets somebody in, unix seconds.
    pub until: u64,
}

/// What a bridge runs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct BridgeBots {
    /// The republic id: everything the machine key signs contains it.
    pub republic: String,
    /// Its bots.
    pub bots: Vec<BotRow>,
}

/// A bot of the calling bridge.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct BotRow {
    /// The bot.
    pub bot: String,
    /// Its messenger.
    pub provider: String,
    /// Its account there.
    pub account: String,
    /// The machine key the DAO expects.
    pub pk: String,
    /// `paused` too while the Consulate rests.
    pub state: BotState,
    /// The context secret; `None`: not here yet.
    pub secret: Option<MemberSecret>,
    /// The invitations that still let somebody in.
    pub invites: Vec<InviteRow>,
}

/// A customer whose admission counts.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CustomerRow {
    /// The customer.
    pub customer: String,
    /// Their context id; `None`: nothing here tells it.
    pub context_id: Option<String>,
    /// The chat itself, from the stored contact; `None`: there is none. The
    /// context id cannot be turned back, and a bridge may have lost its store.
    pub context: Option<ExtText>,
    /// Their generation; a redemption of somebody ended asks for one more.
    pub generation: u32,
    /// Their state.
    pub state: CustomerState,
    /// Until when a member holds them, unix seconds.
    pub held_until: Option<u64>,
}

/// Why nothing more of a reply may be sent now.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(tag = "why", rename_all = "snake_case")]
pub enum Stop {
    /// Its block may still be displaced.
    Waits,
    /// Its block was displaced.
    Displaced,
    /// A member holds the customer.
    Held {
        /// Until then, unix seconds.
        until: u64,
    },
    /// The bot or the Consulate rests.
    Paused,
    /// The customer is blocked, ended, or came back since.
    GenerationOver,
    /// An earlier reply to this customer is not at its end.
    Earlier,
    /// A part waits for the operator; so does the first one without a result
    /// where another machine began.
    Uncertain,
    /// Two different `begun` are stored: only a reported end settles it.
    Contradicts,
    /// It is at its end.
    Ended,
}

/// A reply before its end.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ActionRow {
    /// Its id, the version id.
    pub action: String,
    /// The customer it goes to.
    pub customer: String,
    /// Where it stands.
    pub state: DeliveryState,
}

/// One reply, as it stands now. The bridge asks before each part.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ActionView {
    /// Its id, the version id.
    pub action: String,
    /// The bot.
    pub bot: String,
    /// The customer.
    pub customer: String,
    /// The generation it is for.
    pub gen: u32,
    /// Where it stands.
    pub state: DeliveryState,
    /// Until when it may be begun; `None`: displaced.
    pub until: Option<u64>,
    /// Why nothing may be sent; `None`: begin, or send `next`.
    pub stop: Option<Stop>,
    /// The first part without a result, of one begun; `None` where that part
    /// is in doubt.
    pub next: Option<u32>,
    /// The digests of its parts, once begun.
    pub parts: Option<Vec<String>>,
    /// What came of each part.
    pub results: BTreeMap<u32, PartResult>,
    /// Two reports contradict each other.
    pub contradicted: bool,
    /// The text; `None` too while nothing may be sent.
    pub text: Option<ExtText>,
    /// The files.
    pub files: Vec<ExtFile>,
}
