// SPDX-License-Identifier: GPL-3.0-or-later

//! The door for external clients: one call in, one answer out. An adapter
//! (REST, MCP) checks its transport and passes the rest through; what it
//! sends back is [`ExternalAnswer::body`] or the [`ExternalError`] as it is.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};

use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::Value;

use super::door::{BridgeAsk, BridgeTold};
use super::KeyText;
use crate::ext_store::{ExtFile, ExtText};

/// Ask again after this, seconds.
pub const POLL_AFTER_SECS: u64 = 60;
/// The same after a withdrawal.
pub const POLL_AFTER_CANCEL_SECS: u64 = 10;
/// The most entries one queue listing names.
pub const QUEUE_MAX: usize = 256;

/// The listener's port unless the operator names another.
pub const DOOR_PORT: u16 = 4050;

/// The listener's address unless the operator names another.
#[must_use]
pub fn default_door_bind() -> String {
    "127.0.0.1".to_string()
}

/// [`DOOR_PORT`], for serde.
#[must_use]
pub fn default_door_port() -> u16 {
    DOOR_PORT
}

/// Where the listener must bind: this machine and nothing else. It takes the
/// other loopback too where there is one.
pub fn door_addr(bind: &str, port: u16) -> Result<SocketAddr, &'static str> {
    let ip = match bind {
        "127.0.0.1" => IpAddr::V4(Ipv4Addr::LOCALHOST),
        "::1" => IpAddr::V6(Ipv6Addr::LOCALHOST),
        _ => return Err("consulate.bind: 127.0.0.1 or ::1"),
    };
    if port == 0 { Err("consulate.port: 1..65535") } else { Ok(SocketAddr::new(ip, port)) }
}

/// What the external listener is to do now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Door {
    /// Serve REST.
    pub rest: bool,
    /// Serve MCP.
    pub mcp: bool,
    /// See [`door_addr`].
    pub bind: String,
    /// See [`door_addr`].
    pub port: u16,
    /// The opening of the republic it serves; `None`: there is none.
    pub open: Option<u64>,
}

impl Default for Door {
    fn default() -> Self {
        Self { rest: false, mcp: false, bind: default_door_bind(), port: DOOR_PORT, open: None }
    }
}

/// One call of a client.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExternalCall {
    /// The API key as it was presented.
    pub key: KeyText,
    /// What it asks for.
    pub ask: ExternalAsk,
    /// The opening of the republic it was made to ([`Door::open`]); another
    /// one does not answer it.
    #[serde(default)]
    pub scope: Option<u64>,
}

/// What a client can ask for. `Debug` shows no text of the client's.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "ask", rename_all = "snake_case")]
pub enum ExternalAsk {
    /// Whether the key is good; an adapter asks before it reads a body.
    Check,
    /// A new request, or the same one again.
    Submit {
        /// The client's own name for it.
        idempotency_key: ExtText,
        /// The text part.
        #[serde(default)]
        text: Option<ExtText>,
        /// The JSON part as the client wrote it: parsed before, a large
        /// number or a key given twice would be lost unnoticed.
        #[serde(default)]
        json: Option<ExtText>,
        /// The message it answers.
        #[serde(default)]
        about: Option<ExtText>,
        /// The files that go with it, each brought before.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        files: Vec<ExtFile>,
    },
    /// Room for a file; its bytes go beside this door, off the engine.
    FileBegin {
        /// Its bytes.
        size: u64,
    },
    /// All bytes for an [`ExternalAnswer::Room`] are here. Another `Room`: the
    /// file is to take its place, off the engine.
    FileEnd {
        /// Which one.
        ticket: u64,
    },
    /// It is in its place.
    FileKept {
        /// Which one.
        ticket: u64,
    },
    /// A file of what is released now.
    File {
        /// The `answer_id`, or the message's id.
        id: ExtText,
        /// Which of the two it is; `None`: either.
        #[serde(default)]
        of: Option<QueueKind>,
        /// SHA-256 of its bytes.
        sha256: ExtText,
    },
    /// Withdraw a request.
    Cancel {
        /// The request.
        id: ExtText,
    },
    /// How a request stands.
    Status {
        /// The request.
        id: ExtText,
    },
    /// The same with the answer.
    Result {
        /// The request.
        id: ExtText,
    },
    /// Answers and messages not confirmed yet.
    Queue,
    /// Read a message.
    Message {
        /// The message.
        id: ExtText,
    },
    /// Take an answer or a message off the queue.
    Confirm {
        /// The `answer_id`, or the message's id.
        id: ExtText,
    },
    /// What this instance does with a client's text.
    Capabilities,
    /// A call of a bridge.
    Bridge(BridgeAsk),
}

/// What a client is told of a request.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExternalStatus {
    /// Not decided, or not released.
    Open,
    /// The withdrawal waits for the members.
    CancelRequested,
    /// The answer can be read.
    Answered,
    /// There will be no answer.
    Discarded,
    /// The withdrawal holds.
    Withdrawn,
}

/// How far a request has come into the republic.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IntakeState {
    /// On this instance.
    Stored,
    /// On another seat too.
    Replicated,
}

/// How a request stands.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RequestStatus {
    /// The request.
    pub id: String,
    /// Its status.
    pub status: ExternalStatus,
    /// How far it has come.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub intake: Option<IntakeState>,
    /// When it came in, unix seconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub received_at: Option<u64>,
    /// When to ask again.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub poll_after_seconds: Option<u64>,
    /// An earlier decision was taken back.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub revised: bool,
    /// Its content is deleted.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub expired: bool,
}

/// JSON as [`crate::ext_store::canonical_json`] wrote it; in a body it is a
/// value. `Debug` prints only its length.
#[derive(Clone, PartialEq, Eq)]
pub struct JsonPart(pub String);

impl std::fmt::Debug for JsonPart {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "<{} bytes>", self.0.len())
    }
}

impl Serialize for JsonPart {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        serde_json::from_str::<Value>(&self.0).map_err(serde::ser::Error::custom)?.serialize(s)
    }
}

impl<'de> Deserialize<'de> for JsonPart {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        Value::deserialize(d).map(|v| Self(v.to_string()))
    }
}

/// A request with its released answer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RequestResult {
    /// How it stands.
    #[serde(flatten)]
    pub status: RequestStatus,
    /// Names this answer; another one is another answer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub answer_id: Option<String>,
    /// The text part.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<ExtText>,
    /// The JSON part.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub json: Option<JsonPart>,
    /// Its files, by cleaned names.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub files: Vec<ExtFile>,
    /// Answers released before that no longer hold.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub replaces: Vec<String>,
    /// Deleted after this, unix seconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub available_until: Option<u64>,
}

/// What a queue entry is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QueueKind {
    /// The answer to a request.
    Answer,
    /// A message of the DAO's own.
    Message,
}

/// Something to fetch.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QueueEntry {
    /// What it is.
    #[serde(rename = "type")]
    pub kind: QueueKind,
    /// The request or message.
    pub id: String,
    /// The answer; what confirms it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub answer_id: Option<String>,
    /// What it refers to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub about: Option<String>,
    /// Deleted after this, unix seconds.
    pub available_until: u64,
}

/// The layout of [`Capabilities`]. A new field keeps it; a new word in a field
/// or another meaning raises it.
pub const CAPABILITIES_SCHEMA: u32 = 1;

/// How this instance stands, for whoever runs a client. The examples both
/// projects test against: `crates/molt-core/tests/capabilities.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Capabilities {
    /// [`CAPABILITIES_SCHEMA`].
    pub schema_version: u32,
    /// What it speaks for.
    pub scope: ReportScope,
    /// Whether it takes requests. Switched off it answers `paused` to all.
    pub consulate: Serving,
    /// The check of client text.
    pub text_precheck: TextPrecheck,
    /// The protocols for bridges ([`super::door::BRIDGE_PROTOCOL`]); empty:
    /// this DAO takes none.
    pub bridge_protocols: Vec<String>,
    /// Files; a build before them says nothing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub files: Option<FilesTaken>,
}

/// Whether this instance takes files.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct FilesTaken {
    /// Every seat's build reads them.
    pub accepted: bool,
    /// Text, JSON and files of one request together for this key, bytes.
    pub max_bytes: u64,
    /// Of one request.
    pub max_files: usize,
}

/// What a report speaks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReportScope {
    /// This node, no other of the DAO.
    LocalNode,
}

/// Whether requests are taken.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Serving {
    /// They are.
    Active,
    /// Not now; what there is can be read.
    Paused,
}

/// The check of client text on this node.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct TextPrecheck {
    /// This build has it.
    pub supported: bool,
    /// This node can start a checker: its key and command, the seat key, an open
    /// MCP port. Without them one may still connect by itself.
    pub configured: bool,
    /// Agents of this node do not get a client's text that has not passed.
    pub withholding_enforced: bool,
    /// The last sign of the checker.
    pub last_observed_run: LastRun,
}

/// What this node last saw of its checker, since it opened the DAO and since
/// key, command or switch changed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LastRun {
    /// It gave a word on a text.
    Ok,
    /// It ended, or its time did, without one.
    Unavailable,
    /// Nothing was seen.
    #[default]
    Unknown,
}

/// What a call gives. The variants serialise as their contents.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum ExternalAnswer {
    /// To [`ExternalAsk::Result`].
    Result(Box<RequestResult>),
    /// To a submission, a withdrawal and a status call.
    Request {
        /// How it stands.
        #[serde(flatten)]
        status: RequestStatus,
        /// This call made it. Not in the body.
        #[serde(skip)]
        created: bool,
    },
    /// To [`ExternalAsk::Queue`].
    Queue {
        /// Oldest decision first.
        entries: Vec<QueueEntry>,
        /// When to ask again.
        poll_after_seconds: u64,
    },
    /// To [`ExternalAsk::Message`].
    Message {
        /// The message.
        id: String,
        /// The request it follows up.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        about: Option<String>,
        /// The text part.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        text: Option<ExtText>,
        /// The JSON part.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        json: Option<JsonPart>,
        /// Its files, by cleaned names.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        files: Vec<ExtFile>,
        /// Deleted after this, unix seconds.
        available_until: u64,
    },
    /// To [`ExternalAsk::Check`]; not for the client.
    Checked {
        /// Text and JSON of one request together, bytes.
        max_bytes: u32,
        /// The key id.
        key: String,
    },
    /// To [`ExternalAsk::FileBegin`]; not for the client.
    Room {
        /// What [`ExternalAsk::FileEnd`] names.
        ticket: u64,
    },
    /// To [`ExternalAsk::File`]; the bytes come beside it.
    File(ExtFile),
    /// To [`ExternalAsk::FileEnd`].
    Staged {
        /// SHA-256 of what came in.
        sha256: String,
        /// Its bytes.
        size: u64,
    },
    /// To [`ExternalAsk::Confirm`].
    Confirmed {
        /// What the client named.
        id: String,
    },
    /// To [`ExternalAsk::Capabilities`].
    Capabilities(Capabilities),
    /// To [`ExternalAsk::Bridge`], its refusals too.
    Bridge(BridgeTold),
}

impl ExternalAnswer {
    /// The body both doors send.
    #[must_use]
    pub fn body(&self) -> Value {
        serde_json::to_value(self).unwrap_or(Value::Null)
    }
}

/// Why a call failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExternalCode {
    /// The call does not read.
    BadRequest,
    /// Missing, unknown, wrong or revoked.
    InvalidKey,
    /// The transport's own rules.
    Forbidden,
    /// Unknown, or another key's.
    NotFound,
    /// The idempotency key named another content.
    Conflict,
    /// Over the key's size.
    TooLarge,
    /// Too many open requests.
    LimitOpen,
    /// Too many calls.
    RateLimited,
    /// This instance cannot tell.
    NotSynced,
    /// The DAO takes nothing now.
    Paused,
    /// Try again shortly.
    Busy,
    /// A request names a file that did not come in under its key, or too long ago.
    FileMissing,
    /// No room for a file.
    NoRoom,
    /// Not every seat's build reads files.
    FilesUnavailable,
}

impl ExternalCode {
    /// The HTTP status.
    #[must_use]
    pub fn http(self) -> u16 {
        match self {
            Self::BadRequest => 400,
            Self::InvalidKey => 401,
            Self::Forbidden => 403,
            Self::NotFound => 404,
            Self::Conflict => 409,
            Self::TooLarge => 413,
            Self::FileMissing => 422,
            Self::LimitOpen | Self::RateLimited => 429,
            Self::NotSynced | Self::Paused | Self::Busy | Self::FilesUnavailable => 503,
            Self::NoRoom => 507,
        }
    }

    fn text(self) -> (&'static str, Option<u64>) {
        match self {
            Self::BadRequest => ("malformed", None),
            Self::InvalidKey => ("invalid API key", None),
            Self::Forbidden => ("not allowed", None),
            Self::NotFound => ("not found", None),
            Self::Conflict => ("idempotency key used for other content", None),
            Self::TooLarge => ("too large", None),
            Self::LimitOpen => ("too many open requests", None),
            Self::RateLimited => ("too many calls", Some(60)),
            Self::NotSynced => ("not synchronised", Some(60)),
            Self::Paused => ("paused", Some(3_600)),
            Self::Busy => ("busy", Some(10)),
            Self::FileMissing => ("file not uploaded", None),
            Self::NoRoom => ("no room for files", Some(3_600)),
            Self::FilesUnavailable => ("files are not taken yet", Some(3_600)),
        }
    }
}

/// The body of a failed call.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExternalError {
    /// The code.
    #[serde(rename = "error")]
    pub code: ExternalCode,
    /// One line.
    pub message: String,
    /// Also the `Retry-After` header.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retry_after_seconds: Option<u64>,
}

impl From<ExternalCode> for ExternalError {
    fn from(code: ExternalCode) -> Self {
        let (message, retry_after_seconds) = code.text();
        Self { code, message: message.to_string(), retry_after_seconds }
    }
}

impl ExternalError {
    /// The call does not read, and why.
    #[must_use]
    pub fn malformed(why: &str) -> Self {
        Self { message: why.to_string(), ..ExternalCode::BadRequest.into() }
    }

    /// Too many calls; the next one passes after `secs`.
    #[must_use]
    pub fn rate_limited(secs: u64) -> Self {
        Self { retry_after_seconds: Some(secs.max(1)), ..ExternalCode::RateLimited.into() }
    }
}
