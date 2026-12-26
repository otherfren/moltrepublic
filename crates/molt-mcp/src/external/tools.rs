// SPDX-License-Identifier: GPL-3.0-or-later

//! The MCP door: the tools a client has, and nothing of the members'.

use std::borrow::Cow;
use std::sync::Arc;

use base64::engine::general_purpose::STANDARD;
use base64::Engine;
use bytes::Bytes;
use http::request::Parts;
use http::Response;
use http_body_util::Full;
use molt_core::consulate::client::{ExternalAsk, ExternalCall, ExternalCode as Code, ExternalError};
use molt_core::consulate::KeyText;
use molt_core::ext_store::ExtText;
use molt_engine::Given;
use rmcp::model::{
    CallToolRequestParams, CallToolResponse, CallToolResult, ContentBlock, Implementation, ListToolsResult,
    PaginatedRequestParams, ProtocolVersion, ServerCapabilities, ServerConfig,
};
use rmcp::service::RequestContext;
use rmcp::transport::streamable_http_server::session::local::LocalSessionManager;
use rmcp::transport::streamable_http_server::{StreamableHttpServerConfig, StreamableHttpService};
use rmcp::{ErrorData as McpError, RoleServer, ServerHandler};
use serde::Deserialize;
use serde_json::value::RawValue;
use serde_json::{json, Value};
use tokio::time::Instant;

use super::{files, rest, Ask, Body, MCP_BODY_MAX};

pub(super) type Service = StreamableHttpService<Client, LocalSessionManager>;

/// A file in a call, before base64.
pub(super) const FILE_MAX: usize = 1024 * 1024;

const INSTRUCTIONS: &str = "Send requests to this organisation and read its answers. Its members decide \
together, so an answer takes hours or days: keep the id request_submit returns, ask request_status no more \
often than poll_after_seconds says, then read request_result. queue_list names unconfirmed entries, \
including messages sent by the organisation. For queue_confirm, pass the answer_id of the answer you stored \
or the id of a standalone message. A file goes in with file_upload before the \
request that names it, and comes out with file_download; one over 1 MiB needs REST. After a renewal of your API key, repeat a request with the secret you \
first sent it with: under the new one it can become a second request. An instance that is behind the others \
answers invalid_key to a key it does not know yet: try another instance.";

pub(super) fn service(ask: Ask, scope: u64) -> Service {
    let config = StreamableHttpServerConfig::default()
        .with_legacy_session_mode(false)
        .with_json_response(true)
        .with_max_request_body_bytes(MCP_BODY_MAX);
    let client = Client { ask, scope };
    StreamableHttpService::new(move || Ok(client.clone()), Arc::new(LocalSessionManager::default()), config)
}

/// The key of the request being answered.
#[derive(Clone)]
struct Key(KeyText);

/// A call's arguments as they were written. rmcp gets `{}` in their place:
/// parsed, a name given twice is lost and a large number refused elsewhere.
#[derive(Clone)]
struct Raw(Arc<str>);

/// A file goes with this call, until then.
#[derive(Clone, Copy)]
struct Until(Instant);

#[derive(Deserialize)]
struct Envelope<'a> {
    #[serde(borrow)]
    params: Option<Params<'a>>,
}

#[derive(Deserialize)]
struct Params<'a> {
    #[serde(borrow)]
    arguments: Option<&'a RawValue>,
    #[serde(default)]
    name: Option<String>,
}

/// Whether the call is to bring or to take a file.
pub(super) fn moves_a_file(bytes: &[u8]) -> bool {
    let name = serde_json::from_slice::<Envelope>(bytes).ok().and_then(|e| e.params?.name);
    matches!(name.as_deref(), Some("file_upload" | "file_download"))
}

/// Answers one request whose key is good and whose body is here.
pub(super) async fn answer(service: &Service, mut head: Parts, bytes: Bytes, key: KeyText, file: Option<Instant>) -> Response<Body> {
    if let Some(at) = file {
        head.extensions.insert(Until(at));
    }
    head.extensions.insert(Key(key));
    let raw = serde_json::from_slice::<Envelope>(&bytes).ok().and_then(|e| e.params?.arguments).map(RawValue::get);
    let bytes = match raw {
        Some(raw) => {
            head.extensions.insert(Raw(raw.into()));
            without(&bytes, raw)
        }
        None => bytes,
    };
    head.headers.remove(http::header::CONTENT_LENGTH);
    service.handle(http::Request::from_parts(head, Full::new(bytes))).await
}

/// `whole` with `{}` for `part`, which is a slice of it.
fn without(whole: &Bytes, part: &str) -> Bytes {
    let starts = |i: &usize| whole.get(*i..).is_some_and(|rest| std::ptr::eq(rest.as_ptr(), part.as_ptr()));
    let from = (0..whole.len()).find(starts).unwrap_or(whole.len());
    let (head, tail) = (whole.get(..from), whole.get(from.saturating_add(part.len())..));
    [head.unwrap_or_default(), b"{}", tail.unwrap_or_default()].concat().into()
}

#[derive(Clone)]
pub(super) struct Client {
    ask: Ask,
    scope: u64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Named {
    id: ExtText,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Bytes64 {
    data: ExtText,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FileOf {
    id: ExtText,
    sha256: ExtText,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Nothing {}

/// `file_upload`'s bytes.
fn file_in(args: &str) -> Result<Vec<u8>, ExternalError> {
    let given = rest::read::<Bytes64>(args.as_bytes(), &[("data", rest::Takes::Text)])?;
    let bytes = STANDARD.decode(given.data.0.as_bytes()).map_err(|_| ExternalError::malformed("data: not base64"))?;
    if bytes.len() > FILE_MAX { Err(over_rest()) } else { Ok(bytes) }
}

fn over_rest() -> ExternalError {
    ExternalError { message: format!("over {FILE_MAX} bytes: use REST"), ..Code::TooLarge.into() }
}

/// The call `name` stands for; `None`: no such tool.
fn ask_of(name: &str, args: &str) -> Option<Result<ExternalAsk, ExternalError>> {
    let id = |to: fn(ExtText) -> ExternalAsk| {
        rest::read::<Named>(args.as_bytes(), &[("id", rest::Takes::Text)]).map(|n| to(n.id))
    };
    Some(match name {
        "request_submit" => rest::submission(args.as_bytes()),
        "request_cancel" => id(|id| ExternalAsk::Cancel { id }),
        "request_status" => id(|id| ExternalAsk::Status { id }),
        "request_result" => id(|id| ExternalAsk::Result { id }),
        "queue_list" => rest::read::<Nothing>(args.as_bytes(), &[]).map(|_| ExternalAsk::Queue),
        "message_read" => id(|id| ExternalAsk::Message { id }),
        "queue_confirm" => id(|id| ExternalAsk::Confirm { id }),
        "capabilities_read" => rest::read::<Nothing>(args.as_bytes(), &[]).map(|_| ExternalAsk::Capabilities),
        "file_upload" => file_in(args).map(|b| ExternalAsk::FileBegin { size: u64::try_from(b.len()).unwrap_or(u64::MAX) }),
        "file_download" => {
            let of = rest::read::<FileOf>(args.as_bytes(), &[("id", rest::Takes::Text), ("sha256", rest::Takes::Text)]);
            of.map(|f| ExternalAsk::File { id: f.id, of: None, sha256: f.sha256 })
        }
        _ => return None,
    })
}

fn tools() -> Value {
    let one = |name: &str, what: &str, id: &str| {
        json!({ "name": name, "description": what, "inputSchema": {
            "type": "object", "properties": { "id": { "type": "string", "description": id } },
            "required": ["id"], "additionalProperties": false } })
    };
    let request = "the id request_submit returned";
    json!([
        { "name": "request_submit",
          "description": "Send a request. The same idempotency_key with the same content returns the same request.",
          "inputSchema": { "type": "object", "properties": {
              "idempotency_key": { "type": "string", "description": "your own name for it, 1 to 128 printable ASCII characters" },
              "text": { "type": "string", "description": "the text part; text and json together at most 65536 bytes; one of text, json and files is required" },
              "json": { "description": "the JSON part, any value; null counts as absent" },
              "about": { "type": "string", "description": "the id of the message it answers" },
              "files": { "type": "array", "maxItems": 8, "description": "files uploaded before with file_upload or POST /v1/files, within the hour",
                "items": { "type": "object", "properties": {
                  "name": { "type": "string" }, "mime": { "type": "string", "description": "the media type" },
                  "size": { "type": "integer", "description": "bytes" },
                  "sha256": { "type": "string", "description": "as the upload returned it" } },
                "required": ["name", "mime", "size", "sha256"], "additionalProperties": false } } },
            "required": ["idempotency_key"], "additionalProperties": false } },
        one("request_cancel", "Withdraw a request.", request),
        one("request_status", "How a request stands.", request),
        one("request_result", "How a request stands, with the answer once there is one.", request),
        { "name": "queue_list", "description": "Answers and messages not confirmed yet.",
          "inputSchema": { "type": "object", "properties": {}, "additionalProperties": false } },
        one("message_read", "Read a message of the organisation.", "the message id from queue_list"),
        one(
            "queue_confirm",
            "Take an answer or a message off the queue once it is stored on your side.",
            "the stored answer's answer_id or the standalone message's id",
        ),
        { "name": "capabilities_read",
          "description": "How this one instance treats what clients write: whether its agents see a text before it was checked. It speaks for no other instance.",
          "inputSchema": { "type": "object", "properties": {}, "additionalProperties": false } },
        { "name": "file_upload",
          "description": "Upload a file for a request, at most 1 MiB. It is kept for an hour; name it in request_submit by the sha256 and size returned.",
          "inputSchema": { "type": "object", "properties": {
              "data": { "type": "string", "description": "the bytes in base64" } },
            "required": ["data"], "additionalProperties": false } },
        { "name": "file_download",
          "description": "Read a file of an answer or a message, at most 1 MiB, as base64.",
          "inputSchema": { "type": "object", "properties": {
              "id": { "type": "string", "description": "the answer_id, or the message's id" },
              "sha256": { "type": "string", "description": "which file, as listed there" } },
            "required": ["id", "sha256"], "additionalProperties": false } },
    ])
}

impl Client {
    /// [`Self::body`]; nothing of a file moves without its place and time.
    async fn in_time(&self, call: ExternalCall, args: &str, until: Option<Until>) -> Result<Value, ExternalError> {
        match until {
            Some(Until(at)) => tokio::time::timeout_at(at, self.body(call, args)).await.map_err(|_| Code::Busy)?,
            None if matches!(call.ask, ExternalAsk::FileBegin { .. } | ExternalAsk::File { .. }) => Err(Code::Busy.into()),
            None => self.body(call, args).await,
        }
    }

    /// The body of the answer, a file's bytes in it or taken from `args`.
    async fn body(&self, call: ExternalCall, args: &str) -> Result<Value, ExternalError> {
        match (self.ask)(call).await? {
            Given::Answer(answer) => Ok(answer.body()),
            Given::Upload(to) => files::store(to, file_in(args)?).await.map(|a| a.body()),
            Given::Download(from) if usize::try_from(from.file.size).map_or(true, |n| n > FILE_MAX) => Err(over_rest()),
            Given::Download(from) => {
                let (f, bytes) = files::collect(from).await?;
                Ok(json!({ "name": f.name, "mime": f.mime, "size": f.size, "sha256": f.sha256, "data": STANDARD.encode(bytes) }))
            }
        }
    }
}

impl ServerHandler for Client {
    fn supported_protocol_versions(&self) -> Cow<'static, [ProtocolVersion]> {
        Cow::Borrowed(crate::supported_versions())
    }

    fn get_info(&self) -> ServerConfig {
        let mut info = ServerConfig::new(ServerCapabilities::builder().enable_tools().build());
        info.protocol_version = ProtocolVersion::V_2025_11_25;
        info.server_info = Implementation::new("consulate", env!("CARGO_PKG_VERSION"));
        info.instructions = Some(INSTRUCTIONS.to_string());
        info
    }

    async fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        _ctx: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, McpError> {
        let tools = serde_json::from_value(tools()).map_err(|e| McpError::internal_error(e.to_string(), None))?;
        Ok(ListToolsResult::with_all_items(tools))
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        ctx: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, McpError> {
        let head = ctx.extensions.get::<Parts>();
        let Some(Key(key)) = head.and_then(|p| p.extensions.get::<Key>()).cloned() else {
            return Err(McpError::internal_error("no key", None));
        };
        let raw = head.and_then(|p| p.extensions.get::<Raw>()).map(|r| r.0.clone());
        let args = raw.as_deref().unwrap_or("{}");
        let ask = match ask_of(&request.name, args) {
            Some(ask) => ask,
            None => return Err(McpError::invalid_params("unknown tool", None)),
        };
        let result = match ask {
            Ok(ask) => {
                let until = head.and_then(|p| p.extensions.get::<Until>()).copied();
                self.in_time(ExternalCall { key, ask, scope: Some(self.scope) }, args, until).await
            }
            Err(e) => Err(e),
        };
        Ok(match result {
            Ok(body) => CallToolResult::success(vec![ContentBlock::text(body.to_string())]),
            Err(e) => {
                let body = serde_json::to_string(&e).unwrap_or_default();
                CallToolResult::error(vec![ContentBlock::text(body)])
            }
        }
        .into())
    }
}
