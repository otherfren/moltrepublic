//! A bridge with a messenger behind it, as small as the contract allows. It
//! talks to a seat through the few functions at the end: another way in only
//! has to replace those.

use std::collections::BTreeMap;

use molt_core::consulate::bots::CustomerState as Is;
use molt_core::consulate::door::{ActionRow, ActionView, AdmissionState, BridgeAnswer, BridgeRefusal, ContactResult, EventResult, ReportResult, ReportTold, Stop};

use super::examples::{possible, possible_rows};
use super::*;

pub(super) type Told<T> = Result<T, BridgeRefusal>;

/// What the messenger does with the next parts.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Mood {
    Takes,
    /// It takes the part, and nobody hears of it.
    Silent,
    Refuses,
}

pub(super) struct Bridge {
    pub(super) key: String,
    pub(super) machine: Machinery,
    pub(super) rid: String,
    /// What reached whom: the reply and the part.
    pub(super) sent: Vec<(String, u32)>,
    pub(super) mood: Mood,
    /// When it began each reply, as its disk has it.
    pub(super) own: BTreeMap<String, u64>,
}

impl Bridge {
    pub(super) fn of(t: &Town) -> Self {
        Self { key: t.w.key.id().to_string(), machine: t.machine.clone(), rid: t.w.rid(), sent: Vec::new(), mood: Mood::Takes, own: BTreeMap::new() }
    }

    pub(super) fn sign<T: Said>(&self, said: T) -> ByMachine<T> {
        let sig = identity_sign(&self.machine.0, &said.bytes(&self.rid));
        ByMachine { said, pk: self.machine.1.clone(), sig }
    }

    pub(super) fn event(&self, n: u64, gen: u32, m: u32, text: &str) -> Event {
        Event {
            bot: BOT.into(),
            customer: person(n),
            context_id: chat(n),
            gen,
            provider_event: format!("m:{m}"),
            at: T0 + u64::from(m),
            edits: None,
            reply_to: None,
            text: Some(x(text)),
            omitted: None,
            omitted_why: None,
            files: vec![],
        }
    }

    pub(super) fn redemption(op: &str, invite: u8, with: u8, n: u64) -> Redemption {
        let code = KeyText(hex::encode(code(with)));
        Redemption { bot: BOT.into(), op: op.repeat(32), invite: invite_of(invite), code, context: x(&n.to_string()), gen: 1 }
    }

    /// Sends reply `id` in `parts` parts as far as the DAO lets it: `begun`
    /// first, a look before each part, a report after it.
    /// It asks again for a while where too few seats know.
    pub(super) fn deliver(&mut self, t: &mut Town, seat: &str, id: &str, parts: usize) -> Told<()> {
        let mut view = self.action(t.st(seat), id)?;
        let mut asked = 0;
        if view.parts.is_none() {
            if let Some(stop) = view.stop {
                return Err(BridgeRefusal::Stopped { stop });
            }
            let at = t.w.now;
            self.report_of(t.st(seat), id, at, begun(parts))?;
            self.own.insert(id.to_string(), at);
        }
        loop {
            view = self.action(t.st(seat), id)?;
            let by = view.begun.as_ref().expect("begun");
            if by.machine == self.machine.1 && self.own.get(id) != Some(&by.at) {
                return Err(BridgeRefusal::Stopped { stop: Stop::Contradicts });
            }
            match (view.stop, view.next) {
                (None, Some(part)) => {
                    self.sent.push((id.to_string(), part));
                    match self.mood {
                        Mood::Takes => self.report(t.st(seat), id, accepted(part))?,
                        Mood::Silent => return Ok(()),
                        Mood::Refuses => self.report(t.st(seat), id, Step::Refused { part, reason: x("no") })?,
                    };
                }
                (Some(Stop::Seats { .. }), _) if asked < 6 => {
                    asked += 1;
                    t.live(1);
                }
                (Some(Stop::Ended), _) => return Ok(()),
                (Some(stop), _) => return Err(BridgeRefusal::Stopped { stop }),
                (None, None) => panic!("neither a part nor a reason"),
            }
        }
    }

    // --- the calls --------------------------------------------------------------

    pub(super) fn redeem(&self, st: &mut State, r: Redemption) -> Told<AdmissionState> {
        st.bridge_redeem(&self.key, self.sign(r))
    }

    pub(super) fn contact(&self, st: &mut State, c: Contact) -> Told<ContactResult> {
        st.bridge_contact(&self.key, self.sign(c))
    }

    pub(super) fn events(&self, st: &mut State, events: Vec<Event>) -> Told<Vec<EventResult>> {
        st.bridge_events(&self.key, events.into_iter().map(|e| self.sign(e)).collect())
    }

    /// The customers it is told of, with their generation and state.
    pub(super) fn customers(&self, st: &mut State) -> Vec<(String, u32, Is)> {
        let all = st.bridge_customers(&self.key, BOT, "").expect("told");
        all.into_iter().map(|c| (c.customer, c.generation, c.state)).collect()
    }

    pub(super) fn actions(&self, st: &mut State) -> Vec<ActionRow> {
        let rows = st.bridge_actions(&self.key, BOT, None).expect("told");
        possible_rows(&BridgeAnswer::Actions(rows.clone()).body()["actions"]);
        rows
    }

    pub(super) fn action(&self, st: &mut State, id: &str) -> Told<ActionView> {
        let view = st.bridge_action(&self.key, id)?;
        possible(&BridgeAnswer::Action(Box::new(view.clone())).body());
        Ok(view)
    }

    pub(super) fn report(&self, st: &mut State, id: &str, step: Step) -> Told<ReportResult> {
        let at = st.presence_now();
        self.report_of(st, id, at, step)
    }

    pub(super) fn report_of(&self, st: &mut State, id: &str, at: u64, step: Step) -> Told<ReportResult> {
        self.report_told(st, id, at, step).map(|r| r.result)
    }

    pub(super) fn report_told(&self, st: &mut State, id: &str, at: u64, step: Step) -> Told<ReportTold> {
        st.bridge_report(&self.key, self.sign(Report { bot: BOT.into(), action: id.to_string(), at, step }))
    }
}
