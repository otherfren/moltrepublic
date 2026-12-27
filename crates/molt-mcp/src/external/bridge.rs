// SPDX-License-Identifier: GPL-3.0-or-later

//! The routes of a bridge (`docs_archive/consulate/bots_and_customers.md`, "Calls of a
//! bridge"). What each answers is in `molt_core::consulate::door`.

use bytes::Bytes;
use http::{header, HeaderValue, Response, StatusCode};
use molt_core::consulate::client::ExternalError;
use molt_core::consulate::door::{BridgeAsk, BridgeTold, BODY_MAX, EVENTS_BODY_MAX};
use molt_core::ext_store::bots::ByMachine;
use serde::Deserialize;

use super::{reply_bytes, Body};

/// One call, its body and query still to be read.
pub(super) enum Call {
    Bots,
    Customers,
    Contacts,
    Redemptions,
    Events,
    Actions,
    Action(String),
    Receipts,
    File { action: String, sha256: String },
}

/// Where the path after `/v1/bridge/` leads, and by which method.
pub(super) fn route(parts: &[&str]) -> Option<(&'static str, Call)> {
    Some(match parts {
        ["bots"] => ("GET", Call::Bots),
        ["customers"] => ("GET", Call::Customers),
        ["contacts"] => ("POST", Call::Contacts),
        ["redemptions"] => ("POST", Call::Redemptions),
        ["events"] => ("POST", Call::Events),
        ["actions"] => ("GET", Call::Actions),
        ["actions", id] => ("GET", Call::Action((*id).to_string())),
        ["actions", id, "files", sha] => ("GET", Call::File { action: (*id).to_string(), sha256: (*sha).to_string() }),
        ["receipts"] => ("POST", Call::Receipts),
        _ => return None,
    })
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Events {
    events: Vec<ByMachine<molt_core::consulate::bridge::Event>>,
}

impl Call {
    /// The largest body it takes; `None`: it takes none.
    pub(super) fn body_max(&self) -> Option<usize> {
        match self {
            Self::Bots | Self::Customers | Self::Actions | Self::Action(_) | Self::File { .. } => None,
            Self::Events => Some(EVENTS_BODY_MAX),
            Self::Contacts | Self::Redemptions | Self::Receipts => Some(BODY_MAX),
        }
    }

    pub(super) fn ask(self, query: Option<&str>, body: &[u8]) -> Result<BridgeAsk, ExternalError> {
        let paged = matches!(self, Self::Customers | Self::Actions);
        if query.is_some() && !paged {
            return Err(ExternalError::malformed("no query here"));
        }
        Ok(match self {
            Self::Bots => BridgeAsk::Bots,
            Self::Customers => {
                let (bot, after) = page(query)?;
                BridgeAsk::Customers { bot, after: after.unwrap_or_default() }
            }
            Self::Actions => {
                let (bot, after) = page(query)?;
                BridgeAsk::Actions { bot, after }
            }
            Self::Action(id) => BridgeAsk::Action { id },
            Self::File { action, sha256 } => BridgeAsk::File { action, sha256 },
            Self::Contacts => BridgeAsk::Contact(read(body)?),
            Self::Redemptions => BridgeAsk::Redeem(read(body)?),
            Self::Events => BridgeAsk::Events { events: read::<Events>(body)?.events },
            Self::Receipts => BridgeAsk::Report(read(body)?),
        })
    }
}

/// serde's own text quotes values, so only the place is told.
fn read<'a, T: Deserialize<'a>>(body: &'a [u8]) -> Result<T, ExternalError> {
    serde_json::from_slice(body).map_err(|e| ExternalError::malformed(&format!("malformed at line {} column {}", e.line(), e.column())))
}

/// `bot=<id>` and maybe `after=<id>`, each once, in lowercase hex: nothing in
/// them is ever escaped.
fn page(query: Option<&str>) -> Result<(String, Option<String>), ExternalError> {
    let (mut bot, mut after) = (None, None);
    for pair in query.unwrap_or_default().split('&') {
        let (name, value) = pair.split_once('=').unwrap_or((pair, ""));
        let to = match name {
            "bot" => &mut bot,
            "after" => &mut after,
            _ => return Err(ExternalError::malformed("query: bot, after")),
        };
        let hex = !value.is_empty() && value.len() <= 64 && value.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'));
        if !hex || to.replace(value.to_string()).is_some() {
            return Err(ExternalError::malformed("query: bot and after in hex, each once"));
        }
    }
    Ok((bot.ok_or_else(|| ExternalError::malformed("query: bot"))?, after))
}

/// The engine's answer, a refusal of the bridge's own words too.
pub(super) fn reply(told: BridgeTold) -> Response<Body> {
    let status = StatusCode::from_u16(told.status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    let mut r = reply_bytes(status, Bytes::from(told.body.0));
    if let Some(secs) = told.retry_after {
        r.headers_mut().insert(header::RETRY_AFTER, HeaderValue::from(secs));
    }
    r
}
