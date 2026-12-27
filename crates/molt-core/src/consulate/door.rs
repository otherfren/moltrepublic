// SPDX-License-Identifier: GPL-3.0-or-later

//! What a bridge is told at the door (`docs_archive/consulate/bots_and_customers.md`, "Calls
//! of a bridge"). Every word here is part of the contract with it.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use super::bots::{BotState, CustomerState};
use super::bridge::{Contact, Event, Redemption, Report};
use super::client::JsonPart;
use crate::ext_store::bots::{ByMachine, DeliveryState, PartResult};
use crate::ext_store::{ExtFile, ExtText, MemberSecret};

/// The calls and layouts of this build, as `capabilities.bridge_protocols`
/// names them.
pub const BRIDGE_PROTOCOL: &str = "molt-bridge-v1";
/// Events in one call.
pub const EVENTS_MAX: usize = 32;
/// Rows on one page.
pub const PAGE_MAX: usize = 100;
/// How far ahead of the door's clock a contact or a beginning may be, milliseconds.
pub const AHEAD_MS: u64 = 600_000;
/// Looks at one reply and reports a minute, together and per key. Everything
/// else counts under the key's own limit.
pub const CHECKS_PER_MIN: u32 = 600;
/// The largest body, bytes: of events, and of any other call.
pub const EVENTS_BODY_MAX: usize = 4 * 1024 * 1024;
/// See [`EVENTS_BODY_MAX`].
pub const BODY_MAX: usize = 256 * 1024;
/// The longest a reply may wait to be begun, seconds.
pub const REPLY_WAIT_MAX: u64 = 30 * 86_400;

/// One call of a bridge.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "call", rename_all = "snake_case")]
pub enum BridgeAsk {
    /// `GET /v1/bridge/bots`.
    Bots,
    /// `GET /v1/bridge/customers`.
    Customers {
        /// The bot.
        bot: String,
        /// The last one of the page before; empty for the first.
        after: String,
    },
    /// `POST /v1/bridge/contacts`.
    Contact(Box<ByMachine<Contact>>),
    /// `POST /v1/bridge/redemptions`.
    Redeem(Box<ByMachine<Redemption>>),
    /// `POST /v1/bridge/events`.
    Events {
        /// In the order they came.
        events: Vec<ByMachine<Event>>,
    },
    /// `GET /v1/bridge/actions`.
    Actions {
        /// The bot.
        bot: String,
        /// The last one of the page before.
        after: Option<String>,
    },
    /// `GET /v1/bridge/actions/{id}`.
    Action {
        /// The reply.
        id: String,
    },
    /// `POST /v1/bridge/receipts`.
    Report(Box<ByMachine<Report>>),
    /// `GET /v1/bridge/actions/{id}/files/{sha256}`: the bytes come beside the
    /// answer.
    File {
        /// The reply.
        action: String,
        /// SHA-256 of its bytes.
        sha256: String,
    },
}

impl BridgeAsk {
    /// Whether it counts under [`CHECKS_PER_MIN`].
    #[must_use]
    pub fn is_check(&self) -> bool {
        matches!(self, Self::Action { .. } | Self::Report(_))
    }
}

/// The answer to a [`BridgeAsk`] as the listener sends it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BridgeTold {
    /// The HTTP status.
    pub status: u16,
    /// The `Retry-After` header, seconds.
    pub retry_after: Option<u64>,
    /// The body.
    pub body: JsonPart,
}

impl From<Result<BridgeAnswer, BridgeRefusal>> for BridgeTold {
    fn from(r: Result<BridgeAnswer, BridgeRefusal>) -> Self {
        let (status, retry_after, body) = match r {
            Ok(a) => (200, None, a.body()),
            Err(e) => (e.http(), e.retry_after(), e.body()),
        };
        Self { status, retry_after, body: JsonPart(body.to_string()) }
    }
}

/// Why a call has no result.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "error", rename_all = "snake_case")]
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
        #[serde(rename = "message")]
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

impl BridgeRefusal {
    /// The HTTP status.
    #[must_use]
    pub fn http(&self) -> u16 {
        match self {
            Self::Malformed { .. } => 400,
            Self::NoBridge | Self::NotYourBot | Self::Machine => 403,
            Self::NotFound | Self::UnknownCustomer => 404,
            Self::NotSynced | Self::Busy => 503,
            Self::Conflict
            | Self::Ahead
            | Self::WrongGen { .. }
            | Self::OpReused
            | Self::NotBegun
            | Self::PartBefore { .. }
            | Self::Stopped { .. } => 409,
        }
    }

    /// Also the `Retry-After` header, seconds.
    #[must_use]
    pub fn retry_after(&self) -> Option<u64> {
        match self {
            Self::NotSynced => Some(60),
            Self::Busy => Some(10),
            _ => None,
        }
    }

    fn text(&self) -> &str {
        match self {
            Self::NoBridge => "no bot names this key",
            Self::NotSynced => "not synchronised",
            Self::Busy => "busy",
            Self::NotYourBot => "not a bot of this key",
            Self::Machine => "not signed by the bot's machine",
            Self::Malformed { why } => why,
            Self::NotFound => "not found",
            Self::Conflict => "other content under this id",
            Self::Ahead => "time too far ahead",
            Self::WrongGen { .. } => "another generation is next",
            Self::OpReused => "operation id used twice",
            Self::UnknownCustomer => "unknown customer",
            Self::NotBegun => "not begun",
            Self::PartBefore { .. } => "an earlier part has no result",
            Self::Stopped { .. } => "may not be begun now",
        }
    }

    /// The body: the word, one line, and what belongs to it.
    #[must_use]
    pub fn body(&self) -> Value {
        let mut body = serde_json::to_value(self).unwrap_or_default();
        body["message"] = json!(self.text());
        if let Some(secs) = self.retry_after() {
            body["retry_after_seconds"] = json!(secs);
        }
        body
    }
}

/// What a call of a bridge is answered, status 200.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BridgeAnswer {
    /// `GET /v1/bridge/bots`.
    Bots(BridgeBots),
    /// `GET /v1/bridge/customers`.
    Customers(Vec<CustomerRow>),
    /// `POST /v1/bridge/contacts`.
    Contact(ContactResult),
    /// `POST /v1/bridge/redemptions`.
    Admission(AdmissionState),
    /// `POST /v1/bridge/events`, in their order.
    Events(Vec<EventResult>),
    /// `GET /v1/bridge/actions`.
    Actions(Vec<ActionRow>),
    /// `GET /v1/bridge/actions/{id}`.
    Action(Box<ActionView>),
    /// `POST /v1/bridge/receipts`.
    Report(ReportTold),
}

impl BridgeAnswer {
    /// The body. A full page names in `next` where the one after it goes on.
    #[must_use]
    pub fn body(&self) -> Value {
        let next = |len: usize, last: Option<&String>| last.filter(|_| len >= PAGE_MAX).cloned();
        match self {
            Self::Bots(b) => json!(b),
            Self::Customers(all) => json!({ "customers": all, "next": next(all.len(), all.last().map(|c| &c.customer)) }),
            Self::Contact(r) => json!(r),
            Self::Admission(r) => json!(r),
            Self::Events(all) => json!({ "results": all }),
            Self::Actions(all) => json!({ "actions": all, "next": next(all.len(), all.last().map(|a| &a.action)) }),
            Self::Action(a) => json!(a),
            Self::Report(r) => json!(r),
        }
    }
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

/// The answer to a report. A stop hinders sending, never the storing of what
/// is told.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct ReportTold {
    /// What became of it.
    pub result: ReportResult,
    /// Why nothing more may be sent now, as in [`ActionView::stop`].
    pub stop: Option<Stop>,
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
    /// Calls a minute under this key, but for those in `checks_per_min`.
    pub polls_per_min: u32,
    /// [`CHECKS_PER_MIN`].
    pub checks_per_min: u32,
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
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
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
    /// Not enough seats have stored what comes before the next part: ask
    /// again.
    Seats {
        /// The seats that have.
        have: usize,
        /// More than half of them.
        need: usize,
    },
    /// Two `begun` are stored and the seats name neither, or they name
    /// another than the one just told.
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
    /// The same as [`ActionView::answers`].
    pub answers: Vec<String>,
    /// The same as [`ActionView::stop`].
    pub stop: Option<Stop>,
    /// The same as [`ActionView::machine`].
    pub machine: Option<String>,
}

/// The beginning of a delivery that counts.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Begun {
    /// The machine that told it.
    pub machine: String,
    /// The time it named: a bridge sends only after its own.
    pub at: u64,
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
    /// The messenger's ids of the messages it answers, as far as they are
    /// still here.
    pub answers: Vec<String>,
    /// Where it stands.
    pub state: DeliveryState,
    /// Until when it may be begun; `None`: displaced.
    pub until: Option<u64>,
    /// Why nothing may be sent; `None`: begin, or send `next`.
    pub stop: Option<Stop>,
    /// The key of the machine that runs the bot now: any other sends no part
    /// and begins nothing.
    pub machine: Option<String>,
    /// The first part without a result, of one begun; `None` while a part is
    /// in doubt.
    pub next: Option<u32>,
    /// The `begun` that counts.
    pub begun: Option<Begun>,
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
