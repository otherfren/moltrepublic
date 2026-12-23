// SPDX-License-Identifier: GPL-3.0-or-later

//! The routes and the one body of the REST door.

use http::Method;
use molt_core::consulate::client::{ExternalAsk, ExternalError};
use molt_core::ext_store::ExtText;
use serde::{Deserialize, Deserializer};
use serde_json::value::RawValue;

use super::{Miss, Route};

/// Where `path` leads.
pub(super) fn route(method: &Method, path: &str) -> Result<Route, Miss> {
    let parts: Vec<&str> = path.split('/').collect();
    let id = |t: &str| ExtText(t.to_string());
    let (allow, route) = match parts.as_slice() {
        ["", "v1", "requests"] => ("POST", Route::Submit),
        ["", "v1", "requests", r, "cancel"] => ("POST", Route::Ask(ExternalAsk::Cancel { id: id(r) })),
        ["", "v1", "requests", r, "status"] => ("GET", Route::Ask(ExternalAsk::Status { id: id(r) })),
        ["", "v1", "requests", r, "result"] => ("GET", Route::Ask(ExternalAsk::Result { id: id(r) })),
        ["", "v1", "queue"] => ("GET", Route::Ask(ExternalAsk::Queue)),
        ["", "v1", "queue", r, "confirm"] => ("POST", Route::Ask(ExternalAsk::Confirm { id: id(r) })),
        ["", "v1", "messages", r] => ("GET", Route::Ask(ExternalAsk::Message { id: id(r) })),
        _ => return Err(Miss::Path),
    };
    if method.as_str() == allow { Ok(route) } else { Err(Miss::Method(allow)) }
}

/// What both doors take for a request.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Submission<'a> {
    idempotency_key: ExtText,
    #[serde(default)]
    text: Option<ExtText>,
    /// As written: parsed here, a name given twice or a digit too many would
    /// be lost before the engine can refuse it. `null` is a value too.
    #[serde(default, borrow, deserialize_with = "written")]
    json: Option<&'a RawValue>,
    #[serde(default)]
    about: Option<ExtText>,
}

fn written<'de: 'a, 'a, D: Deserializer<'de>>(d: D) -> Result<Option<&'a RawValue>, D::Error> {
    <&RawValue>::deserialize(d).map(Some)
}

/// Reads a submission. The refusal quotes nothing of it.
pub(super) fn submission(bytes: &[u8]) -> Result<ExternalAsk, ExternalError> {
    let s: Submission = serde_json::from_slice(bytes).map_err(|e| unread(&e))?;
    Ok(ExternalAsk::Submit {
        idempotency_key: s.idempotency_key,
        text: s.text,
        json: s.json.map(|j| ExtText(j.get().to_string())),
        about: s.about,
    })
}

/// Where the reading stopped.
pub(super) fn unread(e: &serde_json::Error) -> ExternalError {
    ExternalError::malformed(&format!("malformed at line {} column {}", e.line(), e.column()))
}
