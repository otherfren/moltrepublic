// SPDX-License-Identifier: GPL-3.0-or-later

//! A seat's gap asks against a model of the answering sender's
//! `gap_loop`: per-asker coalescing, turns of 16 frames published at once,
//! the per-window, per-minute and per-seq budgets.

use super::*;
use crate::net::test_support::{T, id, presence_fixture};
use std::collections::{BTreeMap, BTreeSet};

const TURN: usize = 16;
const PER_WINDOW: usize = molt_net::gap::GAP_MAX_SEQS;
const WINDOW_SECS: u64 = 10;
const REFUSE_SECS: u64 = 60;
const LIST_EVERY_SECS: u64 = 5;

/// The answering sender: its log and its `gap_loop` state for one asker.
#[derive(Default)]
struct Bob {
    log: Vec<EventEnvelope>,
    seqs: BTreeSet<u64>,
    reserved: Option<u64>,
    range: Option<(u64, u64)>,
    queued: bool,
    refused: BTreeMap<u64, u64>,
    window: (u64, usize),
    minute: (u64, usize),
    listed: Option<u64>,
    busy_until: u64,
    /// Tenths of a second one publish takes; a turn's frames go out at once.
    tenths_per_publish: u64,
    resent: u64,
    full_answers: u64,
    per_seq: BTreeMap<u64, u32>,
}

impl Bob {
    fn cursor(&self) -> u64 {
        u64::try_from(self.log.len()).expect("small")
    }

    fn own(&self, seq: u64) -> Option<&EventEnvelope> {
        let i = usize::try_from(seq.checked_sub(1)?).ok()?;
        self.log.get(i).filter(|e| e.by == "bob" && !molt_core::unowed_on_the_wire(&e.body))
    }

    fn keep(&mut self, older: impl IntoIterator<Item = u64>) {
        self.seqs.extend(older);
        while self.seqs.len() > PER_WINDOW - 1 {
            self.seqs.pop_last();
        }
    }

    fn name(&mut self, want: Vec<u64>) {
        self.keep(want.iter().copied());
        if let Some(s) = want.into_iter().filter(|s| !self.seqs.contains(s)).min() {
            self.reserved = Some(s);
        }
        self.queued = true;
    }

    fn push(&mut self, chat: bool, prev: u64) -> u64 {
        let seq = self.cursor() + 1;
        let n = usize::try_from(seq).expect("small");
        let body = if chat {
            WorkspaceEvent::Chat(molt_core::ChatMessage::text(id(n), "bob", format!("b{seq}"), T))
        } else {
            WorkspaceEvent::chain_request(1, Vec::new())
        };
        self.log.push(EventEnvelope { seq, ts: T, by: "bob".to_string(), body, prev_seq: prev });
        seq
    }

    fn foreign(&mut self, n: u64) {
        for _ in 0..n {
            let seq = self.cursor() + 1;
            let body = WorkspaceEvent::Chat(molt_core::ChatMessage::text(id(usize::try_from(seq).expect("small")), "cid", "c", T));
            self.log.push(EventEnvelope { seq, ts: T, by: "cid".to_string(), body, prev_seq: 0 });
        }
    }

    /// One `gap_loop` turn, when the last one's publishes are done.
    fn turn(&mut self, st: &mut State, now: u64) {
        if !self.queued || now < self.busy_until {
            return;
        }
        self.queued = false;
        let (seqs, reserved, range) = (std::mem::take(&mut self.seqs), self.reserved.take(), self.range.take());
        self.refused.retain(|_, t| now - *t < REFUSE_SECS);
        let cursor = self.cursor();
        if let Some((after, upto)) = range {
            if self.listed.map_or(true, |t| now - t >= LIST_EVERY_SECS) {
                self.listed = Some(now);
                let upto = upto.min(cursor).min(after + molt_net::gap::GAP_RANGE_MAX);
                let (through, own) = if upto <= after {
                    (after, Vec::new())
                } else {
                    let mut own: Vec<u64> = (after + 1..=upto).filter(|s| self.own(*s).is_some()).collect();
                    if own.len() > molt_net::gap::GAP_LIST_MAX {
                        own.truncate(molt_net::gap::GAP_LIST_MAX);
                        (*own.last().expect("full"), own)
                    } else {
                        (upto, own)
                    }
                };
                st.cmd_net_gap_listed(&"bob".to_string(), &"ada".to_string(), after, through, own);
            }
        }
        if now - self.window.0 >= WINDOW_SECS {
            self.window = (now, 0);
        }
        if now - self.minute.0 >= 60 {
            self.minute = (now, 0);
        }
        let room = (PER_WINDOW - self.window.1).min(TURN).min(molt_net::group_runtime::GAP_FRAMES_PER_MIN - self.minute.1);
        let servable = |s: u64| s <= cursor && !self.refused.contains_key(&s);
        let reserved = reserved.filter(|r| room > 0 && servable(*r));
        let mut base: Vec<u64> = seqs.into_iter().filter(|s| servable(*s)).collect();
        let later = base.split_off(room.saturating_sub(usize::from(reserved.is_some())).min(base.len()));
        if !later.is_empty() && room == TURN {
            self.keep(later);
            self.queued = true;
        }
        let mut serve = Vec::new();
        let mut reads = Vec::new();
        if let (Some(&lo), Some(&hi)) = (base.first(), base.last()) {
            let start = lo.max(hi.saturating_sub(molt_net::gap::GAP_RANGE_MAX));
            serve.extend(base.iter().copied().filter(|s| *s >= start));
            reads.push((start, hi));
        }
        if let Some(r) = reserved {
            match reads.first_mut() {
                Some((start, hi)) if r <= *start + molt_net::gap::GAP_RANGE_MAX => *hi = (*hi).max(r),
                _ => reads.push((r, r)),
            }
            serve.push(r);
        }
        serve.sort_unstable();
        let (mut resent, mut gone) = (Vec::new(), Vec::new());
        for s in serve {
            if let Some(env) = self.own(s).cloned() {
                self.refused.insert(s, now);
                self.window.1 += 1;
                self.minute.1 += 1;
                *self.per_seq.entry(s).or_default() += 1;
                st.cmd_net_delivered("bob".to_string(), env, None).expect("delivery");
                resent.push(s);
            } else if reads.iter().any(|(a, b)| s >= *a && s <= *b) {
                gone.push(s);
            }
        }
        let n = u64::try_from(resent.len()).expect("small");
        if n > 0 {
            self.busy_until = now + self.tenths_per_publish.div_ceil(10);
        }
        if resent.is_empty() && gone.is_empty() {
            return;
        }
        self.resent += n;
        if resent.len() == TURN {
            self.full_answers += 1;
        }
        st.cmd_net_gap_answered("bob".to_string(), "ada".to_string(), resent, gone);
    }
}

/// What the asker's last tick asked: the named seqs and the listing range.
fn asked(st: &State, now: u64) -> (Vec<u64>, Option<(u64, u64)>) {
    let Some(h) = st.delivery.inbound.get("bob") else { return (Vec::new(), None) };
    let mut named: Vec<u64> =
        h.missing.iter().chain(h.released.iter()).filter(|(_, g)| g.asked_at == Some(now)).map(|(s, _)| *s).collect();
    named.sort_unstable();
    let range = (h.listing_asked_at == Some(now)).then(|| (h.frontier, h.cap()));
    (named, range)
}

/// Where a run ended.
struct Outcome {
    level_at: Option<u64>,
    resent: u64,
    full_answers: u64,
    max_per_seq: u32,
    applied: usize,
}

/// Tick the asker once a second for `secs`, `bob.turn` after each tick,
/// until its frontier reaches `top`.
async fn run(st: &mut State, bob: &mut Bob, secs: u64, top: u64) -> Outcome {
    let mut level_at = None;
    for t in 1..=secs {
        st.presence.clock_override = Some(T + t);
        st.cmd_net_delivery_tick().expect("tick");
        // the control queue drains on the runtime
        tokio::task::yield_now().await;
        let (named, range) = asked(st, T + t);
        if !named.is_empty() {
            bob.name(named);
        }
        if range.is_some() {
            bob.range = range;
            bob.queued = true;
        }
        bob.turn(st, t);
        if st.delivery.inbound.get("bob").map_or(0, |h| h.frontier) >= top {
            level_at = Some(t);
            break;
        }
    }
    Outcome {
        level_at,
        resent: bob.resent,
        full_answers: bob.full_answers,
        max_per_seq: bob.per_seq.values().copied().max().unwrap_or(0),
        applied: st.chat.iter().filter(|m| m.from == "bob").count(),
    }
}

/// Fifty chats of bob ada holds, then `gap` own frames ada never got, 1:3
/// with foreign log entries, behind `away` foreign ones; the newest
/// arrives. Returns the newest seq and bob's chat count.
fn behind(away: u64, gap: u64, tenths_per_publish: u64) -> (State, Bob, u64, usize) {
    let mut st = presence_fixture();
    crate::net::delivery_tests::attach_dead_group(&mut st, false);
    let mut bob = Bob { tenths_per_publish, ..Bob::default() };
    let mut prev = 0;
    for _ in 0..50 {
        prev = bob.push(true, prev);
        let env = bob.log[usize::try_from(prev - 1).expect("small")].clone();
        st.cmd_net_delivered("bob".to_string(), env, None).expect("delivery");
        bob.foreign(1);
    }
    bob.foreign(away);
    let mut chats = 50;
    for i in 0..gap {
        let chat = i % 3 != 0;
        prev = bob.push(chat, prev);
        chats += usize::from(chat);
        bob.foreign(3);
    }
    let top = bob.push(true, prev);
    let env = bob.log[usize::try_from(top - 1).expect("small")].clone();
    st.cmd_net_delivered("bob".to_string(), env, None).expect("delivery");
    (st, bob, top, chats + 1)
}

/// Issue 20's wake: thousands of foreign log entries while bob was away,
/// its first frame back lost. Listings walk the frontier over the foreign
/// span; one resend closes the gap.
#[tokio::test]
async fn a_wake_behind_a_long_foreign_span_closes_with_one_resend() {
    let (mut st, mut bob, top, chats) = behind(5_000, 1, 12);
    let out = run(&mut st, &mut bob, 600, top).await;
    assert!(out.level_at.is_some_and(|t| t <= 90), "level at {:?}", out.level_at);
    assert_eq!(out.resent, 1);
    assert_eq!(out.applied, chats);
}

/// A seat 1000 own frames behind, the sender at 1.2 s a publish: every
/// frame is re-published once, in turns of 16, and the stream ends level
/// within five minutes (25 minutes while a turn published one frame after
/// another).
#[tokio::test]
async fn a_long_refetch_republishes_each_owed_frame_once() {
    let (mut st, mut bob, top, chats) = behind(0, 1_000, 12);
    let out = run(&mut st, &mut bob, 3_600, top).await;
    eprintln!("level_at={:?} resent={} full_answers={}", out.level_at, out.resent, out.full_answers);
    assert!(out.level_at.is_some_and(|t| t <= 300), "level at {:?}", out.level_at);
    assert_eq!(out.resent, 1_000);
    assert_eq!(out.max_per_seq, 1);
    assert!(out.full_answers * 10 >= (out.resent / 16) * 8, "turns of 16: {}", out.full_answers);
    assert_eq!(out.applied, chats);
}

/// Which own frames a sender puts before the next re-offer of a rewound
/// walk (§18).
#[derive(Clone, Copy, Debug, PartialEq)]
enum Order {
    TailFirst,
    /// Fresh ones up to `FRESH_AHEAD_MAX` above the receiver's floor.
    FreshFirst,
    /// Fresh ones however far ahead.
    Unbounded,
}

/// What a re-offer walk drew from the seat that missed the tail.
#[derive(Debug)]
struct Walked {
    republished: u64,
    named_asks: u64,
    /// Seqs the order bound released.
    released: usize,
    /// Chats applied before an older one.
    out_of_order: usize,
    missing: usize,
    level_at: Option<u64>,
}

/// A reopened sender re-offers a 1,500-chat tail at `ms` per publish, a
/// chat every 2 s meanwhile: `nostr_fresh_first_long_walk.rs` on the
/// virtual clock, so a slow machine is a number here.
async fn long_walk(order: Order, ms: u64) -> Walked {
    const TAIL: u64 = 1_500;
    const ROUND_AFTER: u64 = 3;
    let (mut st, mut bob, mut prev, _) = behind(0, 0, 1);
    let env = |bob: &Bob, seq: u64| bob.log[usize::try_from(seq - 1).expect("small")].clone();
    let mut walk = prev;
    for _ in 0..TAIL {
        prev = bob.push(true, prev);
    }
    // the reopened sender's catch-up request goes out before the round
    prev = bob.push(false, prev);
    let tail_end = prev;
    let mut offered = tail_end - 1;
    let fresh_for = TAIL * ms / 1_000;
    let mut budget = 0;
    let (mut named_asks, mut released, mut level_at) = (0, BTreeSet::new(), None);
    for t in 1..=3_600 {
        st.presence.clock_override = Some(T + t);
        // the floor the sender read off the last ack sheet
        let floor = st.delivery.inbound.get("bob").map_or(0, |h| h.frontier);
        if t % 2 == 0 && t <= fresh_for {
            prev = bob.push(true, prev);
        }
        budget += 1_000;
        while budget >= ms {
            let fresh = (offered + 1..=bob.cursor()).find(|s| bob.own(*s).is_some());
            let ahead = match order {
                Order::TailFirst => 0,
                Order::FreshFirst => floor + molt_net::group_runtime::FRESH_AHEAD_MAX,
                Order::Unbounded => u64::MAX,
            };
            let walking = t > ROUND_AFTER && walk < tail_end;
            let seq = match fresh {
                Some(s) if !walking || s <= ahead => {
                    offered = s;
                    s
                }
                _ if walking => {
                    walk = (walk + 1..=tail_end).find(|s| bob.own(*s).is_some()).unwrap_or(tail_end);
                    walk
                }
                _ => {
                    budget = 0;
                    break;
                }
            };
            budget -= ms;
            let env = env(&bob, seq);
            st.cmd_net_delivered("bob".to_string(), env, None).expect("delivery");
        }
        st.cmd_net_delivery_tick().expect("tick");
        tokio::task::yield_now().await;
        if let Some(h) = st.delivery.inbound.get("bob") {
            released.extend(h.released.keys().copied());
            released.extend(h.settled.iter().copied());
        }
        let (named, range) = asked(&st, T + t);
        if !named.is_empty() {
            named_asks += 1;
            bob.name(named);
        }
        if range.is_some() {
            bob.range = range;
            bob.queued = true;
        }
        bob.turn(&mut st, t);
        if t > fresh_for && st.delivery.inbound.get("bob").map_or(0, |h| h.frontier) >= prev {
            level_at = Some(t);
            break;
        }
    }
    let applied: Vec<u64> =
        st.chat.iter().filter(|m| m.from == "bob").filter_map(|m| m.body.strip_prefix('b')?.parse().ok()).collect();
    let mut oldest_after = u64::MAX;
    let mut out_of_order = 0;
    for s in applied.iter().rev() {
        out_of_order += usize::from(*s > oldest_after);
        oldest_after = oldest_after.min(*s);
    }
    let chats = bob.log.iter().filter(|e| e.by == "bob" && matches!(e.body, WorkspaceEvent::Chat(_))).count();
    Walked { republished: bob.resent, named_asks, released: released.len(), out_of_order, missing: chats - applied.len(), level_at }
}

/// §18 and §20 at the pace the relay twin publishes and a little slower:
/// both walks show fresh chats before the tail closes, at the same cost.
#[tokio::test]
async fn a_long_walk_draws_the_same_whichever_order_it_goes() {
    for ms in [50, 60] {
        let before = long_walk(Order::TailFirst, ms).await;
        assert!(before.missing == 0 && before.released == 0 && before.out_of_order > 0, "{ms} ms: {before:?}");
        assert!(before.republished <= 448 && before.named_asks <= 40, "{ms} ms: {before:?}");
        for order in [Order::FreshFirst, Order::Unbounded] {
            let after = long_walk(order, ms).await;
            let both = format!("{ms} ms {order:?}: {after:?} vs {before:?}");
            assert!(after.missing == 0 && after.released == 0 && after.out_of_order > 0, "{both}");
            assert!(after.republished <= before.republished + 64, "{both}");
            assert!(after.named_asks <= before.named_asks + 8, "{both}");
            assert!(after.level_at.zip(before.level_at).is_some_and(|(a, b)| a <= b + 30), "{both}");
        }
    }
}

/// A sender so slow that the walk outlasts the order bound: chats are
/// released before older ones (§18, *Receivers*), none is lost, and the
/// draw stays that of the tail-first order.
#[tokio::test]
async fn a_walk_past_the_order_bound_loses_order_but_no_chat() {
    let before = long_walk(Order::TailFirst, 100).await;
    let after = long_walk(Order::FreshFirst, 100).await;
    let both = format!("{after:?} vs {before:?}");
    assert_eq!((before.missing, after.missing), (0, 0), "{both}");
    assert!(after.released > 0 && after.out_of_order > 0, "{both}");
    assert!(after.republished <= before.republished + 64, "{both}");
    assert!(after.named_asks <= before.named_asks + 8, "{both}");
}

/// A replay interleaves own chat and chain requests, three foreign log
/// entries between them. The first frame and every 31st after it are lost.
#[tokio::test]
async fn mixed_replays_at_three_range_limits_lose_no_messages() {
    for (count, every) in [(300, 3), (1500, 10), (1500, 3)] {
        for reverse in [true, false] {
            for limit in [64, 256, 1024] {
                let (mut st, mut bob, mut prev, _) = behind(0, 0, 1);
                if limit != 1024 {
                    st.drop_seam.set_early_limit(Some(limit));
                }
                let base = st.chat.len();
                let mut delivered = Vec::new();
                let mut lost = Vec::new();
                let mut offered = 0;
                for i in 0..count {
                    let chat = i % every != 0;
                    bob.foreign(3);
                    prev = bob.push(chat, prev);
                    if i % 31 == 0 {
                        lost.push(prev);
                    } else {
                        delivered.push(prev);
                        offered += usize::from(chat);
                    }
                }
                if reverse {
                    delivered.reverse();
                }
                for seq in delivered {
                    let env = bob.own(seq).expect("own").clone();
                    st.cmd_net_delivered("bob".into(), env, None).expect("delivery");
                }
                let w = &st.delivery.accepted["bob"];
                let ranges = w.early.len();
                let bytes = serde_json::to_vec(&w.early).expect("ranges").len();
                let held = st.inbound_held_bytes("bob");
                let shown = st.chat.len() - base;
                assert!(ranges <= limit && shown <= offered);
                if limit == 1024 {
                    assert_eq!(shown, offered, "all offered chats fit");
                }
                assert!(lost.iter().all(|s| !w.for_sheet().is_accepted(*s)));
                let out = run(&mut st, &mut bob, 600, prev).await;
                let seconds = out.level_at.expect("caught up");
                eprintln!("own={count} request_every={every} reverse={reverse} limit={limit} ranges={ranges} shown={shown}/{offered} range_bytes={bytes} held_bytes={held} seconds={seconds} resent={}", out.resent);
                let want: BTreeSet<_> = bob.log.iter().filter_map(|e| match &e.body {
                    WorkspaceEvent::Chat(m) if e.by == "bob" => Some(m.id),
                    _ => None,
                }).collect();
                assert_eq!(out.applied, want.len());
                assert_eq!(st.chat.iter().map(|m| m.id).collect::<BTreeSet<_>>(), want);
                assert_eq!(out.resent, u64::try_from(lost.len()).expect("small"));
                assert!(st.delivery.accepted["bob"].early.is_empty());
            }
        }
    }
}
