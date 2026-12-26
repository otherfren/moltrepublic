// SPDX-License-Identifier: GPL-3.0-or-later

//! The routes and the one body of the REST door.

use std::fmt;

use http::Method;
use molt_core::consulate::client::{ExternalAsk, ExternalError, QueueKind};
use molt_core::ext_store::{ExtFile, ExtText};
use serde::de::{MapAccess, Visitor};
use serde::{Deserialize, Deserializer};
use serde_json::value::RawValue;

use super::{bridge, Miss, Route};

/// Where `path` leads.
pub(super) fn route(method: &Method, path: &str) -> Result<Route, Miss> {
    let parts: Vec<&str> = path.split('/').collect();
    let id = |t: &str| ExtText(t.to_string());
    let file = |of, r: &str, sha: &str| ExternalAsk::File { id: id(r), of: Some(of), sha256: id(sha) };
    let (allow, route) = match parts.as_slice() {
        ["", "v1", "requests"] => ("POST", Route::Submit),
        ["", "v1", "requests", r, "cancel"] => ("POST", Route::Ask(ExternalAsk::Cancel { id: id(r) })),
        ["", "v1", "requests", r, "status"] => ("GET", Route::Ask(ExternalAsk::Status { id: id(r) })),
        ["", "v1", "requests", r, "result"] => ("GET", Route::Ask(ExternalAsk::Result { id: id(r) })),
        ["", "v1", "queue"] => ("GET", Route::Ask(ExternalAsk::Queue)),
        ["", "v1", "queue", r, "confirm"] => ("POST", Route::Ask(ExternalAsk::Confirm { id: id(r) })),
        ["", "v1", "messages", r] => ("GET", Route::Ask(ExternalAsk::Message { id: id(r) })),
        ["", "v1", "files"] => ("POST", Route::Upload),
        ["", "v1", "answers", r, "files", sha] => ("GET", Route::Download(file(QueueKind::Answer, r, sha))),
        ["", "v1", "messages", r, "files", sha] => ("GET", Route::Download(file(QueueKind::Message, r, sha))),
        ["", "v1", "capabilities"] => ("GET", Route::Ask(ExternalAsk::Capabilities)),
        ["", "v1", "bridge", rest @ ..] => {
            let (allow, call) = bridge::route(rest).ok_or(Miss::Path)?;
            (allow, Route::Bridge(call))
        }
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
    /// be lost before the engine can refuse it.
    #[serde(default, borrow)]
    json: Option<&'a RawValue>,
    #[serde(default)]
    about: Option<ExtText>,
    #[serde(default)]
    files: Option<Vec<ExtFile>>,
}

/// Reads a submission.
pub(super) fn submission(bytes: &[u8]) -> Result<ExternalAsk, ExternalError> {
    let fields = [
        ("idempotency_key", Takes::Text),
        ("text", Takes::MaybeText),
        ("json", Takes::Any),
        ("about", Takes::MaybeText),
        ("files", Takes::Files),
    ];
    let s: Submission = read(bytes, &fields)?;
    Ok(ExternalAsk::Submit {
        idempotency_key: s.idempotency_key,
        text: s.text,
        json: s.json.map(|j| ExtText(j.get().to_string())),
        about: s.about,
        files: s.files.unwrap_or_default(),
    })
}

#[derive(Clone, Copy, PartialEq)]
pub(super) enum Takes {
    /// Required.
    Text,
    MaybeText,
    Any,
    Files,
}

type Fields = [(&'static str, Takes)];

/// Reads what `fields` describe. The refusal shows no value.
pub(super) fn read<'a, T: Deserialize<'a>>(bytes: &'a [u8], fields: &Fields) -> Result<T, ExternalError> {
    serde_json::from_slice(bytes).map_err(|e| ExternalError::malformed(&why(bytes, fields, &e)))
}

/// An unknown field's name is the client's: this much of it is shown.
const NAME_SHOWN: usize = 32;

/// serde's own text quotes values, so the field is looked up again.
fn why(bytes: &[u8], fields: &Fields, e: &serde_json::Error) -> String {
    let place = |e: &serde_json::Error| format!("malformed at line {} column {}", e.line(), e.column());
    if !e.is_data() {
        return place(e);
    }
    let given = match serde_json::from_slice::<Given>(bytes) {
        Ok(Given(all)) => all,
        Err(e) if e.is_data() => return "not a JSON object".to_string(),
        Err(e) => return place(&e),
    };
    for (i, (name, value)) in given.iter().enumerate() {
        let Some((known, takes)) = fields.iter().find(|(f, _)| f == name) else {
            let shown: String = name.chars().take(NAME_SHOWN).map(|c| if matches!(c, ' '..='~') { c } else { '?' }).collect();
            return format!("unknown field: {shown}");
        };
        if given.iter().take(i).any(|(before, _)| before == name) {
            return format!("field given twice: {known}");
        }
        if *takes == Takes::Files {
            if serde_json::from_str::<Option<Vec<ExtFile>>>(value).is_ok() {
                continue;
            }
            let list = value.starts_with('[');
            return format!("{known}: {}", if list { "each with name, mime, size and sha256" } else { "must be a list" });
        }
        let fits = value.starts_with('"') || *takes == Takes::Any || (*takes == Takes::MaybeText && *value == "null");
        if !fits {
            return format!("{known}: must be a string");
        }
    }
    let lacks = fields.iter().find(|(f, takes)| *takes == Takes::Text && !given.iter().any(|(name, _)| f == name));
    lacks.map_or_else(|| place(e), |(f, _)| format!("missing field: {f}"))
}

/// An object's fields in their order, one given twice included.
struct Given<'a>(Vec<(String, &'a str)>);

impl<'de> Deserialize<'de> for Given<'de> {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct All;
        impl<'de> Visitor<'de> for All {
            type Value = Given<'de>;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("an object")
            }

            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut all = Vec::new();
                while let Some((name, value)) = map.next_entry::<String, &RawValue>()? {
                    all.push((name, value.get()));
                }
                Ok(Given(all))
            }
        }
        d.deserialize_map(All)
    }
}
