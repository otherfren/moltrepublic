// SPDX-License-Identifier: GPL-3.0-or-later

//! The client door: every call of an external client comes in here, over
//! whichever listener, and reads nothing but its own requests and messages.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::{Arc, Weak};

use molt_core::consulate::client::{
    Capabilities, ExternalAnswer, ExternalAsk, ExternalCall, ExternalCode as Code, ExternalError, ExternalStatus, FilesTaken, IntakeState,
    JsonPart, QueueEntry, QueueKind, ReportScope, RequestResult, RequestStatus, Serving, CAPABILITIES_SCHEMA,
    POLL_AFTER_CANCEL_SECS, POLL_AFTER_SECS, QUEUE_MAX,
};
use molt_core::consulate::bots::bots_of_key;
use molt_core::consulate::door::{BridgeAnswer, BridgeAsk, BRIDGE_PROTOCOL, CHECKS_PER_MIN};
use molt_core::consulate::{key_of, limits_of_key, settings_of, ConsulateRefusal, Limits, Mode, ModeValue};
use molt_core::ext_store::{
    canonical_json, clean_file_name, content_digest, files_ok, Book, idem_ok, request_id, Cancel, ClosedKind, Confirm, ExtFile,
    ExtRecord, ExtText, Intake, Request, Role, CONTENT_MAX, FILES_BYTES_MAX, FILES_MAX, IDEM_MAX,
};
use molt_core::{MoltError, Reply};
use molt_net::ext_frames::Hash;
use molt_storage::consulate_key::{check_key, ConsulateKey, KeyMatch};
use molt_storage::identity_sign;

use crate::ext_store::bots::Bots;
use crate::consulate::files::Beside;
use crate::ext_store::consulate::{
    closed_by_off, confirmed, contents, has_cancel, holds_version, intakes, is_held, is_message, marks, messages, request_of,
    retry_hash, Consulate, Entry,
};
use crate::ext_store::files::{whole_bytes, Placed};
use crate::ext_store::shelf::{hash_of, StoreRecord};
use crate::ext_store::{NotPut, Open};
use crate::State;

/// A head report older than this says nothing about now: two beacons, so
/// one lost frame does not stop the service.
const HEAD_FRESH_SECS: u64 = 720;
/// When to ask again if only the others' word on a new block is missing.
const NEXT_REPORT_SECS: u64 = 5;
pub(crate) const MINUTE: u64 = 60;
pub(crate) const HOUR: u64 = 3_600;

type Door<T> = Result<T, ExternalError>;

/// The calls of the last minute and the uploads under way per API key, in memory.
#[derive(Default)]
pub(crate) struct Calls {
    polls: BTreeMap<String, VecDeque<u64>>,
    submissions: BTreeMap<String, VecDeque<u64>>,
    confirms: BTreeMap<String, VecDeque<u64>>,
    /// See [`CHECKS_PER_MIN`].
    checks: BTreeMap<String, VecDeque<u64>>,
    files: BTreeMap<String, VecDeque<u64>>,
    /// By ticket: whose it is, and whether it still comes in.
    uploads: BTreeMap<(Book, u64), (String, Weak<()>)>,
}

/// Counts a call at `at` on the running clock, or says when the next passes.
fn admit(seen: &mut BTreeMap<String, VecDeque<u64>>, key: &str, max: u32, at: u64) -> Door<()> {
    let q = seen.entry(key.to_string()).or_default();
    while q.front().is_some_and(|first| at.saturating_sub(*first) >= MINUTE) {
        q.pop_front();
    }
    if let Some(over) = q.len().checked_sub(usize::try_from(max).unwrap_or(usize::MAX)) {
        let frees = q.get(over).map_or(1, |first| first.saturating_add(MINUTE).saturating_sub(at));
        return Err(ExternalError::rate_limited(frees));
    }
    q.push_back(at);
    Ok(())
}

/// Refuses while `max` of `times` lie within the last `span` seconds.
pub(crate) fn wait_for(mut times: Vec<u64>, max: u32, span: u64, now: u64) -> Door<()> {
    times.retain(|at| now.saturating_sub(*at) < span);
    times.sort_unstable();
    let max = usize::try_from(max).unwrap_or(usize::MAX);
    let Some(over) = times.len().checked_sub(max) else { return Ok(()) };
    let frees = times.get(over).map_or(1, |at| at.saturating_add(span).saturating_sub(now));
    Err(ExternalError::rate_limited(frees))
}

/// The key a call came under.
struct Caller {
    key: ConsulateKey,
    gen: u32,
    limits: Limits,
}

impl Caller {
    fn owns(&self, e: &Entry) -> bool {
        e.group == self.key.id()
    }
}

/// Text and JSON as they are stored, one of them at least.
pub(crate) fn parts(text: Option<ExtText>, json: Option<ExtText>, max: u32) -> Result<(Option<ExtText>, Option<ExtText>), Parts> {
    match parts_beside(text, json, max)? {
        (None, None) => Err(Parts::Malformed("text or json is required".to_string())),
        some => Ok(some),
    }
}

/// [`parts`] beside files, where both may be missing; an empty text and a `null` are none.
pub(crate) fn parts_beside(text: Option<ExtText>, json: Option<ExtText>, max: u32) -> Result<(Option<ExtText>, Option<ExtText>), Parts> {
    let len = |p: Option<&ExtText>| p.map_or(0, |p| p.0.len());
    let max = usize::try_from(max.min(CONTENT_MAX)).unwrap_or(usize::MAX);
    let text = text.filter(|t| !t.0.is_empty());
    // bounded before it is parsed; blanks do not count twice
    if len(text.as_ref()) > max || len(json.as_ref()) > 8 * max {
        return Err(Parts::TooLarge);
    }
    let json = json.map(|j| canonical_json(&j.0)).transpose().map_err(|e| Parts::Malformed(format!("json: {e}")))?;
    let json = json.filter(|j| j != "null").map(ExtText);
    if len(text.as_ref()) + len(json.as_ref()) > max {
        return Err(Parts::TooLarge);
    }
    Ok((text, json))
}

pub(crate) enum Parts {
    TooLarge,
    Malformed(String),
}

/// An id as a client gave it; any other text is one nobody has.
fn id_of(text: &ExtText) -> Option<Hash> {
    let t = &text.0;
    (t.len() == 64 && t.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))).then(|| hash_of(t))
}

/// What the client is told of a held request; `None`: this seat only knows
/// from others that it is decided.
fn status_of(e: &Entry, off: bool) -> Option<ExternalStatus> {
    let undecided = if has_cancel(e) { ExternalStatus::CancelRequested } else { ExternalStatus::Open };
    let out = |s| {
        if e.life.let_out {
            return Some(s);
        }
        e.life.decided.map(|_| undecided)
    };
    match e.life.closed.map(|c| c.kind) {
        Some(ClosedKind::Answer) => out(ExternalStatus::Answered),
        Some(ClosedKind::Discard) => out(ExternalStatus::Discarded),
        Some(ClosedKind::Withdrawn) => Some(ExternalStatus::Withdrawn),
        Some(_) => Some(ExternalStatus::Discarded),
        None if off => Some(ExternalStatus::Discarded),
        None => Some(undecided),
    }
}

fn is_open(s: ExternalStatus) -> bool {
    matches!(s, ExternalStatus::Open | ExternalStatus::CancelRequested)
}

/// When it was taken in; a time ahead of this seat's counts as the moment
/// it came here.
fn taken_in(e: &Entry) -> impl Iterator<Item = u64> + '_ {
    intakes(e).map(|i| i.at.min(e.life.since))
}

impl State {
    /// Gives back the room of uploads that broke off.
    pub(crate) fn end_uploads(&mut self) {
        let Some(o) = self.ext.open.as_mut() else { return };
        let gone: Vec<(Book, u64)> = o.calls.uploads.iter().filter(|(_, (_, alive))| alive.strong_count() == 0).map(|(t, _)| *t).collect();
        for (book, ticket) in gone {
            self.upload_over(book, ticket);
            let _ = match book {
                Book::Bots => self.ext_file_staged::<Bots>(ticket, None),
                _ => self.ext_file_staged::<Consulate>(ticket, None),
            };
        }
    }

    /// [`molt_core::Command::ConsulateExternal`].
    pub(crate) fn cmd_consulate_external(&mut self, call: &ExternalCall) -> Result<Reply, MoltError> {
        Ok(Reply::ConsulateExternal { result: Box::new(self.external(call)) })
    }

    /// The order of the checks is part of the contract.
    fn external(&mut self, call: &ExternalCall) -> Door<ExternalAnswer> {
        if !self.net_scope_current(call.scope) {
            return Err(Code::Busy.into());
        }
        let now = self.presence_now();
        // first: a stranger learns nothing of how this instance stands
        let caller = self.caller(call)?;
        match call.ask {
            ExternalAsk::FileEnd { ticket } => return self.external_file_end(&caller, ticket, false),
            ExternalAsk::FileKept { ticket } => return self.external_file_end(&caller, ticket, true),
            _ => {}
        }
        if !self.consulate_serves(now) {
            let mut e = ExternalError::from(Code::NotSynced);
            if self.seats_meet(now, 1) {
                e.retry_after_seconds = Some(NEXT_REPORT_SECS);
            }
            return Err(e);
        }
        let ask = &call.ask;
        if matches!(ask, ExternalAsk::Check) {
            return Ok(ExternalAnswer::Checked {
                max_bytes: caller.limits.bytes.min(CONTENT_MAX),
                key: caller.key.id().to_string(),
            });
        }
        // a bridge brings and takes nothing but its customers' messages
        let bridge = !bots_of_key(&self.chain.consulate.group, caller.key.id()).is_empty();
        match ask {
            ExternalAsk::Bridge(ask) => return self.external_bridge(&caller, ask),
            // a file waits for the event that names it
            ExternalAsk::Capabilities | ExternalAsk::FileBegin { .. } => {}
            _ if bridge => return Err(Code::Forbidden.into()),
            _ => {}
        }
        match self.consulate_mode().value {
            ModeValue::Off => return Err(Code::Paused.into()),
            ModeValue::Paused if matches!(ask, ExternalAsk::Submit { .. } | ExternalAsk::FileBegin { .. }) => return Err(Code::Paused.into()),
            _ => {}
        }
        if !self.ext_ready_for_client(now) {
            return Err(Code::Busy.into());
        }
        let again = self.beside.as_ref().is_some_and(|b| b.is_again());
        let (max, at) = (caller.limits.polls_per_min, self.passed_secs());
        let calls = &mut self.ext.open.as_mut().ok_or(Code::NotSynced)?.calls;
        match ask {
            ExternalAsk::Cancel { .. } => {}
            ExternalAsk::Submit { .. } => {
                // A separate local budget bounds retries and malformed submissions.
                // New requests also pass both intake windows in external_submit.
                admit(&mut calls.submissions, caller.key.id(), max.max(caller.limits.per_min), at)?;
            }
            ExternalAsk::Confirm { .. } => admit(&mut calls.confirms, caller.key.id(), max, at)?,
            ExternalAsk::File { .. } if again => {}
            ExternalAsk::FileBegin { .. } | ExternalAsk::File { .. } => admit(&mut calls.files, caller.key.id(), max, at)?,
            _ => admit(&mut calls.polls, caller.key.id(), max, at)?,
        }
        let answer = match ask {
            ExternalAsk::Check | ExternalAsk::FileEnd { .. } | ExternalAsk::FileKept { .. } | ExternalAsk::Bridge(_) => Err(Code::BadRequest.into()),
            ExternalAsk::Submit { idempotency_key, text, json, about, files } => {
                self.external_submit(&caller, idempotency_key, (text.clone(), json.clone(), files), about.as_ref(), now)
            }
            ExternalAsk::FileBegin { size } => self.external_file_begin(&caller, *size),
            ExternalAsk::File { id, of, sha256 } => self.external_file(&caller, id, *of, sha256, again),
            ExternalAsk::Cancel { id } => self.external_cancel(&caller, id, now),
            ExternalAsk::Status { id } => {
                let status = self.external_status(&caller, id)?;
                Ok(ExternalAnswer::Request { status, created: false })
            }
            ExternalAsk::Result { id } => Ok(ExternalAnswer::Result(Box::new(self.external_result(&caller, id)?))),
            ExternalAsk::Queue => self.external_queue(&caller),
            ExternalAsk::Message { id } => self.external_message(&caller, id),
            ExternalAsk::Confirm { id } => self.external_confirm(&caller, id, now),
            ExternalAsk::Capabilities => Ok(ExternalAnswer::Capabilities(Capabilities {
                schema_version: CAPABILITIES_SCHEMA,
                scope: ReportScope::LocalNode,
                consulate: if self.consulate_mode().value == ModeValue::Paused { Serving::Paused } else { Serving::Active },
                text_precheck: self.precheck_report(),
                bridge_protocols: if self.bots_enabled() { vec![BRIDGE_PROTOCOL.to_string()] } else { Vec::new() },
                files: Some(FilesTaken {
                    accepted: self.ext_files_unready().is_none(),
                    max_bytes: u64::from(caller.limits.bytes).min(FILES_BYTES_MAX),
                    max_files: FILES_MAX,
                }),
            })),
        }?;
        // a repeat may have met a record still on its way to the disk
        let acknowledges = matches!(ask, ExternalAsk::Submit { .. } | ExternalAsk::Cancel { .. } | ExternalAsk::Confirm { .. });
        if acknowledges && !self.with_ext(|st, o: &mut Open| st.ext_write(o, now)).unwrap_or(false) {
            return Err(Code::Busy.into());
        }
        Ok(answer)
    }

    /// A bridge's call. While the DAO rests it is answered too: each answer
    /// says so itself.
    fn external_bridge(&mut self, caller: &Caller, ask: &BridgeAsk) -> Door<ExternalAnswer> {
        let (key, at) = (caller.key.id(), self.passed_secs());
        let again = self.beside.as_ref().is_some_and(|b| b.is_again());
        let calls = &mut self.ext.open.as_mut().ok_or(Code::NotSynced)?.calls;
        if let BridgeAsk::File { .. } = ask {
            if !again {
                admit(&mut calls.files, key, caller.limits.polls_per_min, at)?;
            }
        } else if ask.is_check() {
            admit(&mut calls.checks, key, CHECKS_PER_MIN, at)?;
        } else {
            admit(&mut calls.polls, key, caller.limits.polls_per_min, at)?;
        }
        let told = match ask.clone() {
            BridgeAsk::File { action, sha256 } => match self.bridge_file(key, &action, &sha256, again) {
                Ok((file, from)) => {
                    if !again {
                        self.beside.as_ref().ok_or(Code::Busy)?.put(Beside::Bytes(from));
                    }
                    return Ok(ExternalAnswer::File(file));
                }
                Err(why) => Err(why),
            },
            BridgeAsk::Bots => self.bridge_bots(key).map(BridgeAnswer::Bots),
            BridgeAsk::Customers { bot, after } => self.bridge_customers(key, &bot, &after).map(BridgeAnswer::Customers),
            BridgeAsk::Contact(m) => self.bridge_contact(key, *m).map(BridgeAnswer::Contact),
            BridgeAsk::Redeem(m) => self.bridge_redeem(key, *m).map(BridgeAnswer::Admission),
            BridgeAsk::Events { events } => self.bridge_events(key, events).map(BridgeAnswer::Events),
            BridgeAsk::Actions { bot, after } => self.bridge_actions(key, &bot, after.as_deref()).map(BridgeAnswer::Actions),
            BridgeAsk::Action { id } => self.bridge_action(key, &id).map(|a| BridgeAnswer::Action(Box::new(a))),
            BridgeAsk::Report(m) => self.bridge_report(key, *m).map(BridgeAnswer::Report),
        };
        Ok(ExternalAnswer::Bridge(told.into()))
    }

    /// Whether this instance may speak for the DAO: with itself, the seats
    /// at this head meet every set that could have decided something else.
    pub(crate) fn consulate_serves(&self, now: u64) -> bool {
        self.seats_meet(now, 0)
    }

    /// Whether `member` told its head lately.
    pub(crate) fn shows_head(&self, member: &str, now: u64) -> bool {
        self.chain.peer_on_branch.get(member).is_some_and(|(_, _, _, at)| now.abs_diff(*at) <= HEAD_FRESH_SECS)
    }

    /// [`Self::consulate_serves`], the others at most `behind` blocks below
    /// this head: with 1, only their word on the newest block is missing.
    fn seats_meet(&self, now: u64, behind: u64) -> bool {
        if !self.consulate_enabled()
            || self.seat_stop_error().is_some()
            || self.branch_abandoned()
            || self.identity_sk.is_none()
            || !self.ext_synced()
            || self.chain_behind()
            || self.furthest_peer_ahead().is_some()
            || self.effects_fork_open(&self.fire_wait())
        {
            return false;
        }
        let Some(head) = self.chain.head.as_ref().map(|h| h.height) else { return false };
        let me = self.member();
        let roster = self.roster();
        let here = |m: &String| {
            self.shows_head(m, now) && self.on_branch_height(m).is_some_and(|h| h <= head && head - h <= behind)
        };
        let with = roster.iter().filter(|m| **m != me && here(m)).count();
        with >= roster.len().saturating_sub(self.threshold()).max(1)
    }

    fn caller(&self, call: &ExternalCall) -> Door<Caller> {
        let now = molt_storage::now_secs();
        let found = check_key(&call.key.0, |id| self.consulate_accepts(id, now));
        let (key, which) = found.ok_or(Code::InvalidKey)?;
        let group = &self.chain.consulate.group;
        let set = key_of(group, key.id()).ok_or(Code::InvalidKey)?;
        let gen = match which {
            KeyMatch::Current => set.gen,
            KeyMatch::Previous => set.gen.saturating_sub(1),
        };
        Ok(Caller { gen, limits: limits_of_key(group, key.id()), key })
    }

    /// The caller's own root `id`. Unknown and foreign give one answer.
    fn own<'a>(&self, o: &'a Open, caller: &Caller, id: &ExtText, message: bool) -> Door<(Hash, &'a Entry)> {
        let found = id_of(id).and_then(|h| o.shelf.root(&h).map(|e| (h, e)));
        found.filter(|(_, e)| caller.owns(e) && is_message(e) == message).ok_or_else(|| Self::not_here(o, id))
    }

    /// One another seat listed is on its way; of anything else that is
    /// missing here the caller learns nothing.
    fn not_here(o: &Open, id: &ExtText) -> ExternalError {
        let listed = id_of(id).is_some_and(|h| o.shelf.root(&h).is_none() && o.sync.lacks(&h));
        if listed { Code::NotSynced.into() } else { Code::NotFound.into() }
    }

    fn opened(&self) -> Door<&Open> {
        self.ext.open.as_deref().ok_or_else(|| Code::NotSynced.into())
    }

    fn put_external(&mut self, records: Vec<ExtRecord>) -> Door<()> {
        self.ext_put_local(records).map_err(|why| match why {
            ConsulateRefusal::AboutUnknown => Code::NotFound.into(),
            ConsulateRefusal::StoreBehind => Code::NotSynced.into(),
            ConsulateRefusal::FileMissing => Code::FileMissing.into(),
            ConsulateRefusal::FilesUnready(_) => Code::FilesUnavailable.into(),
            why => {
                tracing::warn!(reason = %why, "consulate_call=not_stored");
                Code::Busy.into()
            }
        })
    }

    fn seat_sig(&self, bytes: &[u8]) -> String {
        self.identity_sk.as_ref().map(|sk| identity_sign(sk, bytes)).unwrap_or_default()
    }

    // --- requests -----------------------------------------------------------

    fn external_submit(
        &mut self,
        caller: &Caller,
        idem: &ExtText,
        (text, json, files): (Option<ExtText>, Option<ExtText>, &[ExtFile]),
        about: Option<&ExtText>,
        now: u64,
    ) -> Door<ExternalAnswer> {
        if !idem_ok(&idem.0) {
            return Err(ExternalError::malformed(&format!("idempotency_key: 1 to {IDEM_MAX} printable ASCII characters")));
        }
        let (rid, key) = (self.republic_id(), caller.key.id().to_string());
        let named = about;
        let about = about.map(|a| id_of(a).map(hex::encode).ok_or(Code::NotFound)).transpose()?;
        // over the key's own size only once it is known to be new
        let parts = if files.is_empty() { parts(text, json, CONTENT_MAX) } else { parts_beside(text, json, CONTENT_MAX) };
        let (text, json) = parts.map_err(|e| match e {
            Parts::TooLarge => Code::TooLarge.into(),
            Parts::Malformed(why) => ExternalError::malformed(&why),
        })?;
        let whole = whole_bytes(text.as_ref(), json.as_ref(), files);
        if whole > FILES_BYTES_MAX {
            return Err(Code::TooLarge.into());
        }
        files_ok(files, 0).map_err(|why| ExternalError::malformed(&why))?;
        let digest = content_digest(text.as_ref(), json.as_ref(), files);
        let o = self.opened()?;
        let same: Vec<(&Hash, &Entry, &Request)> = o
            .shelf
            .roots()
            .filter(|(_, e)| caller.owns(e))
            .filter_map(|(id, e)| request_of(e).filter(|r| r.idem == *idem).map(|r| (id, e, r)))
            .collect();
        // the stored salt: a renewed key derives another
        let again = same.iter().find(|(id, _, r)| {
            hash_of(&request_id(&rid, &key, &idem.0, about.as_deref(), &r.salt, &digest)) == **id
        });
        if let Some((id, e, _)) = again {
            return Ok(ExternalAnswer::Request { status: self.held_status(o, id, e)?, created: false });
        }
        if !same.is_empty() {
            return Err(Code::Conflict.into());
        }
        let retry = retry_hash(&key, &idem.0);
        if let Some(t) = o.shelf.tombs().find(|t| t.group == key && t.retry == retry) {
            // its salt went with it: only the same secret shows the same content
            let salt = caller.key.request_salt(&rid, &idem.0);
            if request_id(&rid, &key, &idem.0, about.as_deref(), &salt, &digest) != t.id {
                return Err(Code::Conflict.into());
            }
            return Ok(ExternalAnswer::Request { status: tomb_status(&t.id, t.kind), created: false });
        }
        // after the repeats: the message may be deleted before its reply
        if let Some(parent) = named {
            let (_, e) = self.own(o, caller, parent, true)?;
            Self::to_confirm(e).ok_or_else(|| Self::not_here(o, parent))?;
        }
        if whole > u64::from(caller.limits.bytes) {
            return Err(Code::TooLarge.into());
        }
        let own = || o.shelf.roots().map(|(_, e)| e).filter(|e| caller.owns(e) && !is_message(e));
        let mode = self.consulate_mode();
        let open = o.shelf.roots().filter(|(id, e)| caller.owns(e) && self.client_open(o, &mode, id, e)).count();
        if open >= usize::try_from(caller.limits.open).unwrap_or(usize::MAX) {
            return Err(Code::LimitOpen.into());
        }
        let times: Vec<u64> = own().filter_map(|e| taken_in(e).max()).collect();
        wait_for(times.clone(), caller.limits.per_min, MINUTE, now)?;
        wait_for(times, caller.limits.per_hour, HOUR, now)?;

        let salt = caller.key.request_salt(&rid, &idem.0);
        let id = request_id(&rid, &key, &idem.0, about.as_deref(), &salt, &digest);
        let request = Request {
            key_sig: caller.key.sign_request(&rid, &id),
            id: id.clone(),
            key,
            gen: caller.gen,
            idem: idem.clone(),
            about,
            salt,
            text,
            json,
            files: files.to_vec(),
        };
        let mut intake =
            Intake { request: id.clone(), via: self.member(), at: now, epoch: self.consulate_mode().rev, sig: String::new() };
        intake.sig = self.seat_sig(&intake.signed_bytes(&rid));
        self.put_external(vec![ExtRecord::Request(request), ExtRecord::Intake(intake)])?;
        tracing::info!(request = %id, "consulate=request");
        let status = RequestStatus {
            id,
            status: ExternalStatus::Open,
            intake: Some(IntakeState::Stored),
            received_at: Some(now),
            poll_after_seconds: Some(POLL_AFTER_SECS),
            revised: false,
            expired: false,
        };
        Ok(ExternalAnswer::Request { status, created: true })
    }

    /// Whether the client is told that its request is open: what its limit
    /// counts.
    pub(super) fn client_open(&self, o: &Open, mode: &Mode, id: &Hash, e: &Entry) -> bool {
        !is_message(e) && status_of(e, closed_by_off(mode, e)).is_some_and(is_open) && !self.behind(o, id, e)
    }

    /// The status of a held request.
    fn held_status(&self, o: &Open, id: &Hash, e: &Entry) -> Door<RequestStatus> {
        let status = status_of(e, closed_by_off(&self.consulate_mode(), e)).ok_or(Code::NotSynced)?;
        if is_open(status) && self.behind(o, id, e) {
            return Err(Code::NotSynced.into());
        }
        let roster = self.roster();
        let me = self.member();
        // only a seat with all of it, its files included, counts
        let others = marks(e).filter(|m| m.stored && m.by != me && roster.contains(&m.by)).map(|m| &m.by);
        let holders = others.collect::<BTreeSet<_>>().len() + usize::from(is_held(o, e));
        let received = taken_in(e).min();
        Ok(RequestStatus {
            id: hex::encode(id),
            status,
            intake: Some(if holders > 1 { IntakeState::Replicated } else { IntakeState::Stored }),
            received_at: received,
            poll_after_seconds: match status {
                ExternalStatus::Open => Some(POLL_AFTER_SECS),
                ExternalStatus::CancelRequested => Some(POLL_AFTER_CANCEL_SECS),
                _ => None,
            },
            revised: is_open(status) && (e.life.revised || !e.life.released.is_empty()),
            expired: false,
        })
    }

    fn external_status(&self, caller: &Caller, id: &ExtText) -> Door<RequestStatus> {
        let o = self.opened()?;
        let gone = id_of(id).and_then(|h| o.shelf.tomb(&h)).filter(|t| t.group == caller.key.id());
        // a message leaves no trace a client could ask for
        if let Some(t) = gone.filter(|t| !matches!(t.kind, ClosedKind::Sent | ClosedKind::Dropped) && !t.retry.is_empty()) {
            return Ok(tomb_status(&t.id, t.kind));
        }
        let (id, e) = self.own(o, caller, id, false)?;
        self.held_status(o, &id, e)
    }

    fn external_cancel(&mut self, caller: &Caller, id: &ExtText, now: u64) -> Door<ExternalAnswer> {
        let mut status = self.external_status(caller, id)?;
        if status.status == ExternalStatus::Open {
            let rid = self.republic_id();
            let mut cancel = Cancel {
                request: status.id.clone(),
                key: caller.key.id().to_string(),
                gen: caller.gen,
                key_sig: caller.key.sign_cancel(&rid, &status.id),
                via: self.member(),
                at: now,
                sig: String::new(),
            };
            cancel.sig = self.seat_sig(&cancel.signed_bytes(&rid));
            self.put_external(vec![ExtRecord::Cancel(cancel)])?;
            tracing::info!(request = %status.id, "consulate=withdrawal");
            status = self.external_status(caller, id)?;
        }
        Ok(ExternalAnswer::Request { status, created: false })
    }

    /// The files of a record as the client is told of them.
    fn told_files(e: &Entry, rec: &ExtRecord) -> Vec<ExtFile> {
        let named = |f: &ExtFile| ExtFile { name: ExtText(clean_file_name(&f.name.0)), ..f.clone() };
        rec.attached(&e.group).map(|a| a.files.iter().map(named).collect()).unwrap_or_default()
    }

    /// The bytes of the content record `slot` picks.
    fn stored_parts(&self, o: &Open, e: &Entry, pick: impl Fn(&ExtRecord) -> bool) -> Door<(Option<ExtText>, Option<ExtText>)> {
        let hash = e.records().find(|h| pick(&h.rec)).map(|h| h.hash).ok_or(Code::Busy)?;
        let rec = self.ext_bytes(o, &hash).and_then(|b| ExtRecord::from_bytes(&b).ok());
        match rec {
            Some(ExtRecord::Content(c)) => Ok((c.text, c.json)),
            Some(ExtRecord::Message(m)) => Ok((m.text, m.json)),
            Some(ExtRecord::Request(r)) => Ok((r.text, r.json)),
            _ => Err(Code::Busy.into()),
        }
    }

    fn external_result(&self, caller: &Caller, id: &ExtText) -> Door<RequestResult> {
        let status = self.external_status(caller, id)?;
        let mut out =
            RequestResult { status, answer_id: None, text: None, json: None, files: Vec::new(), replaces: Vec::new(), available_until: None };
        if out.status.status != ExternalStatus::Answered || out.status.expired {
            return Ok(out);
        }
        let o = self.opened()?;
        let (_, e) = self.own(o, caller, id, false)?;
        let version = e.life.version.clone().ok_or(Code::NotSynced)?;
        let is_it = |r: &ExtRecord| matches!(r, ExtRecord::Content(c) if c.version == version);
        let (text, json) = self.stored_parts(o, e, is_it)?;
        out.files = e.records().find(|h| is_it(&h.rec)).map(|h| Self::told_files(e, &h.rec)).unwrap_or_default();
        let roster = self.roster();
        // one seat alone could name a draft
        let mut said: BTreeMap<&String, usize> = BTreeMap::new();
        for v in marks(e).filter(|m| roster.contains(&m.by)).flat_map(|m| m.released.iter().collect::<BTreeSet<_>>()) {
            *said.entry(v).or_default() += 1;
        }
        let sure = said.into_iter().filter(|(_, n)| *n >= self.threshold()).map(|(v, _)| v);
        let replaces: BTreeSet<&String> = sure.chain(&e.life.released).filter(|v| **v != version).collect();
        let replaces = replaces.into_iter().filter(|v| holds_version(e, Role::Answer, v)).cloned().collect();
        out.available_until = self.kept_until(e);
        (out.text, out.json) = (text, json.map(|j| JsonPart(j.0)));
        (out.answer_id, out.replaces) = (Some(version), replaces);
        Ok(out)
    }

    // --- the queue ----------------------------------------------------------

    /// When this seat deletes it.
    pub(super) fn kept_until(&self, e: &Entry) -> Option<u64> {
        let keep = self.ext.open.as_ref()?.shelf.meta.retention;
        let new = settings_of(&self.chain.consulate.group).retention_secs;
        Some(e.life.closed?.at.saturating_add(u64::from(keep.unwrap_or(new))))
    }

    /// What this seat let out and the client has not confirmed: the version,
    /// empty for a message.
    pub(super) fn to_confirm(e: &Entry) -> Option<String> {
        let out = e.life.let_out && e.life.decided.is_some();
        match e.life.closed.map(|c| c.kind) {
            _ if !out => None,
            Some(ClosedKind::Answer) => e.life.version.clone(),
            Some(ClosedKind::Sent) => Some(String::new()),
            _ => None,
        }
    }

    fn external_queue(&self, caller: &Caller) -> Door<ExternalAnswer> {
        let o = self.opened()?;
        let mut found: Vec<(u64, QueueEntry)> = Vec::new();
        let own = || o.shelf.roots().filter(|(_, e)| caller.owns(e));
        let heights = self.heights(own().filter_map(|(_, e)| e.life.decided).collect());
        for (id, e) in own() {
            let Some(version) = Self::to_confirm(e).filter(|v| confirmed(e, v).is_none()) else { continue };
            let height = e.life.decided.and_then(|pid| heights.get(&pid)).copied().unwrap_or(0);
            let message = is_message(e);
            let about = if message { messages(e).next().and_then(|m| m.about.clone()) } else { None };
            found.push((height, QueueEntry {
                kind: if message { QueueKind::Message } else { QueueKind::Answer },
                id: hex::encode(id),
                answer_id: (!message).then_some(version),
                about,
                available_until: self.kept_until(e).unwrap_or_default(),
            }));
        }
        found.sort_by(|a, b| (a.0, &a.1.id).cmp(&(b.0, &b.1.id)));
        let entries = found.into_iter().map(|(_, e)| e).take(QUEUE_MAX).collect();
        Ok(ExternalAnswer::Queue { entries, poll_after_seconds: POLL_AFTER_SECS })
    }

    fn external_message(&self, caller: &Caller, id: &ExtText) -> Door<ExternalAnswer> {
        let o = self.opened()?;
        let (id, e) = self.own(o, caller, id, true)?;
        if Self::to_confirm(e).is_none() {
            return Err(Code::NotFound.into());
        }
        let (text, json) = self.stored_parts(o, e, |r| matches!(r, ExtRecord::Message(_)))?;
        Ok(ExternalAnswer::Message {
            id: hex::encode(id),
            about: messages(e).next().and_then(|m| m.about.clone()),
            text,
            json: json.map(|j| JsonPart(j.0)),
            files: e.records().find(|h| matches!(h.rec, ExtRecord::Message(_))).map(|h| Self::told_files(e, &h.rec)).unwrap_or_default(),
            available_until: self.kept_until(e).unwrap_or_default(),
        })
    }

    /// What the client may have now by `id`, an answer's or a message's: its
    /// root and [`Self::to_confirm`].
    fn released<'a>(o: &'a Open, caller: &Caller, id: &ExtText) -> Door<(Hash, &'a Entry, String)> {
        // the answer by its own id: another may have taken its place since
        let token = id_of(id).ok_or(Code::NotFound)?;
        let direct = o.shelf.root(&token).filter(|e| caller.owns(e) && is_message(e)).map(|e| (token, e));
        let answer = || {
            o.shelf.roots().find_map(|(root, e)| {
                (caller.owns(e) && !is_message(e) && e.life.version.as_ref() == Some(&id.0)).then_some((*root, e))
            })
        };
        let (root, entry) = direct.or_else(answer).ok_or_else(|| Self::not_here(o, id))?;
        let version = Self::to_confirm(entry).ok_or_else(|| Self::not_here(o, id))?;
        Ok((root, entry, version))
    }

    fn external_confirm(&mut self, caller: &Caller, id: &ExtText, now: u64) -> Door<ExternalAnswer> {
        let (root, entry, version) = Self::released(self.opened()?, caller, id)?;
        if confirmed(entry, &version).is_none() {
            let target = hex::encode(root);
            let rid = self.republic_id();
            let mut c = Confirm {
                key_sig: caller.key.sign_confirm(&rid, &target, &version),
                target,
                version,
                key: caller.key.id().to_string(),
                gen: caller.gen,
                via: self.member(),
                at: now,
                sig: String::new(),
            };
            c.sig = self.seat_sig(&c.signed_bytes(&rid));
            self.put_external(vec![ExtRecord::Confirm(c)])?;
        }
        Ok(ExternalAnswer::Confirmed { id: id.0.clone() })
    }

    // --- files ---------------------------------------------------------------

    fn external_file_begin(&mut self, caller: &Caller, size: u64) -> Door<ExternalAnswer> {
        if size == 0 {
            return Err(ExternalError::malformed("file: empty"));
        }
        if size > u64::from(caller.limits.bytes).min(FILES_BYTES_MAX) {
            return Err(Code::TooLarge.into());
        }
        self.end_uploads();
        let (book, begun) = if self.is_bridge(caller.key.id()) {
            (Book::Bots, self.ext_file_begin::<Bots>(caller.key.id(), false, size))
        } else {
            (Book::Consulate, self.ext_file_begin::<Consulate>(caller.key.id(), false, size))
        };
        let (ticket, blobs) = begun.map_err(|why| ExternalError::from(match why {
            NotPut::FilesUnready => Code::FilesUnavailable,
            NotPut::Full("files") => Code::NoRoom,
            NotPut::NotOpen => Code::NotSynced,
            _ => Code::Busy,
        }))?;
        let alive = Arc::new(());
        let calls = &mut self.ext.open.as_mut().ok_or(Code::NotSynced)?.calls;
        calls.uploads.insert((book, ticket), (caller.key.id().to_string(), Arc::downgrade(&alive)));
        // without a way for the bytes its room is free again at once
        self.beside.as_ref().ok_or(Code::Busy)?.put(Beside::Room(blobs, alive));
        Ok(ExternalAnswer::Room { ticket })
    }

    /// Needs no word of the others: what is staged reaches nobody until a
    /// request names it.
    fn external_file_end(&mut self, caller: &Caller, ticket: u64, kept: bool) -> Door<ExternalAnswer> {
        if self.consulate_mode().value == ModeValue::Off {
            return Err(Code::Paused.into());
        }
        let book = if self.is_bridge(caller.key.id()) { Book::Bots } else { Book::Consulate };
        let calls = &mut self.ext.open.as_mut().ok_or(Code::NotSynced)?.calls;
        if calls.uploads.get(&(book, ticket)).map_or(true, |(key, _)| key != caller.key.id()) {
            return Err(Code::NotFound.into());
        }
        if kept {
            return self.external_file_kept(book, ticket);
        }
        let Some(Beside::Whole(blob)) = self.beside.as_ref().and_then(|b| b.take()) else { return Err(Code::Busy.into()) };
        let placed = match book {
            Book::Bots => self.ext_file_place::<Bots>(ticket, &blob),
            _ => self.ext_file_place::<Consulate>(ticket, &blob),
        };
        let beside = self.beside.as_ref().ok_or(Code::Busy)?;
        match placed {
            Ok(Placed::At(scope)) => {
                beside.put(Beside::Place(blob, scope));
                Ok(ExternalAnswer::Room { ticket })
            }
            Ok(Placed::Here(id)) => {
                // removing it is no work for the actor
                beside.put(Beside::Whole(blob));
                self.upload_over(book, ticket);
                Ok(ExternalAnswer::Staged { sha256: id.sha256, size: id.size })
            }
            Err(why) => {
                beside.put(Beside::Whole(blob));
                Err(Self::not_stored(&why))
            }
        }
    }

    fn external_file_kept(&mut self, book: Book, ticket: u64) -> Door<ExternalAnswer> {
        let kept = match book {
            Book::Bots => self.ext_file_kept::<Bots>(ticket),
            _ => self.ext_file_kept::<Consulate>(ticket),
        };
        let id = kept.map_err(|why| Self::not_stored(&why))?;
        self.upload_over(book, ticket);
        Ok(ExternalAnswer::Staged { sha256: id.sha256, size: id.size })
    }

    fn upload_over(&mut self, book: Book, ticket: u64) {
        if let Some(o) = self.ext.open.as_mut() {
            o.calls.uploads.remove(&(book, ticket));
        }
    }

    fn not_stored(why: &NotPut) -> ExternalError {
        if matches!(why, NotPut::Full("files")) {
            return Code::NoRoom.into();
        }
        tracing::warn!(reason = ?why, "consulate_file=not_stored");
        Code::Busy.into()
    }

    fn external_file(&self, caller: &Caller, id: &ExtText, of: Option<QueueKind>, sha256: &ExtText, again: bool) -> Door<ExternalAnswer> {
        let o = self.opened()?;
        let (root, e, version) = Self::released(o, caller, id)?;
        let kind = if is_message(e) { QueueKind::Message } else { QueueKind::Answer };
        if of.is_some_and(|of| of != kind) {
            return Err(Code::NotFound.into());
        }
        let rec = e.records().find(|h| match &h.rec {
            ExtRecord::Content(c) => c.version == version,
            ExtRecord::Message(_) => true,
            _ => false,
        });
        let rec = rec.ok_or(Code::NotFound)?;
        let file = Self::told_files(e, &rec.rec).into_iter().find(|f| f.sha256 == sha256.0).ok_or(Code::NotFound)?;
        if again {
            return Ok(ExternalAnswer::File(file));
        }
        // it was whole here when it was released: the seat fetches it again
        let at = self.ext_file_at(o, &root, &rec.hash, &file.sha256).ok_or(Code::NotSynced)?;
        self.beside.as_ref().ok_or(Code::Busy)?.put(Beside::Bytes(at));
        Ok(ExternalAnswer::File(file))
    }

    /// What this seat tells the client of `id` now, for the members.
    pub(super) fn client_sees(&self, o: &Open, id: &Hash, e: &Entry) -> Option<ExternalAnswer> {
        let status = self.held_status(o, id, e).ok()?;
        let version = e.life.version.clone().filter(|_| status.status == ExternalStatus::Answered);
        let content = version.as_ref().and_then(|v| contents(e).find(|(_, c)| c.version == *v));
        Some(ExternalAnswer::Result(Box::new(RequestResult {
            status,
            answer_id: content.map(|(_, c)| c.version.clone()),
            text: None,
            json: None,
            files: Vec::new(),
            replaces: Vec::new(),
            available_until: version.and_then(|_| self.kept_until(e)),
        })))
    }
}

fn tomb_status(id: &str, kind: ClosedKind) -> RequestStatus {
    RequestStatus {
        id: id.to_string(),
        status: match kind {
            ClosedKind::Answer => ExternalStatus::Answered,
            ClosedKind::Withdrawn => ExternalStatus::Withdrawn,
            _ => ExternalStatus::Discarded,
        },
        intake: None,
        received_at: None,
        poll_after_seconds: None,
        revised: false,
        expired: true,
    }
}
