# Concept: Delivery guarantee for mesh messages (at-least-once, end to end)

**After v0.2.5.** §33 updates first contact, re-key recovery, gap
tracking and chat references. The wire and sheet rules are unchanged.

**v0.2.5 amendment.** §32 supersedes the visibility and hold rules below
for frames that can be applied early. The sheet and log rules in §§30–31
still apply.

> **Scope note (2026-07-30, etappe N-demo):** the SMP transport was removed in
> the Nostr transport replacement (`docs_archive/transport/nostr_transport_marmot.md`).
> The delivery-guarantee CORE this document designs — `AcceptedWindow` dedup,
> `MESH_ACK_TAG` frames, the log-position acked floor, rewind-resend with
> fresh encryptions, the live-ratchet persist, G7 in-order delivery (§3,
> §4.1–4.8, §9) — stays load-bearing over the loopback transport and will
> carry the Nostr runtime in N5. The §4.9 V1/V8 fixes ALSO survive: they live
> in the mesh-extension path (`net.rs`), which stays live for recovery until
> N4/N5, and the hard-kill keystone (§5 item 8) still runs over the loopback
> `expire_queue` seam. Historical are only the SMP-specific triggers: the
> Stage-B/rotate rebuild machinery and the server-queue mechanics behind the
> V1/V2-rotation/V8 loss paths in §2, replaced by the relay equivalents in N5.

Status: **BUILT + REVIEWED 2026-07-28, E1–E7 on master** (E7: two
independent adversarial review runs, 7 findings fixed — §8). Implementation refinements over
the first draft are marked inline ("BUILT, refined"); the main ones:
ACK consumption in the supervisor instead of per command (§4.3), dup-triggered
re-ACKs instead of a keepalive piggyback (§4.3), and the live-ratchet persist
(MLS_PERSIST_SECS=10) hangs off `record()` AND the presence tick — the tick
alone is a 30 s beat, a hard kill in between would have regressed the ratchet by a
whole burst. E2E keystones:
`crates/molt-engine/tests/delivery_guarantee.rs` (clean-close and
hard-kill variants, both verified as real pins: red without
rewind/persist, green with).

Originally: DECIDED 2026-07-28 (user request in the 3-node live test, nodes
`classic`/`dark`/`brutal`): *"I want a guarantee that all messages are sent to
everyone - chat messages should be queued and then sent to the
respective client as soon as it is reachable again. This applies to all
kinds of messages, including vote proposals, votes etc. - in general always for
all messages."* Execution-ready, test-first. Read first:
`docs_archive/transport/mesh/stage_b.md`, `docs_archive/transport/mesh/mesh_selfheal.md`,
`docs_archive/transport/mesh/mesh_rotation_trackc.md`, `docs_archive/chain/log_compaction.md` and the
transport section in `CLAUDE.md` - this concept builds directly on their
machinery and changes **nothing** about the ritual, chain or roster.

## 0. Mandate, product decision, scope

**Guarantee (new):** Every wire event a member authors (chat,
reactions, deletes, ChatRead, FileRemoved, Proposed/Approved/Declined,
Committed, checkpoint gossip - everything in `crosses_wire`,
`molt-engine/src/net.rs:495`) reaches **every current seat** of the republic
at least once (at-least-once, receiver deduplicates), as long as the
receiver returns within the **guarantee horizon**. The horizon is
the existing WP4a peer grace (2 × retention window, default 14 days,
`peers_holding_the_log` in `compaction.rs`) - the same limit that already
determines how long an absent peer holds the log. Since 2026-10-11
(audit #32, `log_compaction.md` F4b) it also applies to a peer that is in
contact but does not ack: if its acked floor does not move for 2 × retention window,
it no longer holds the log, and the guarantee ends for the part
below the floor. Beyond that the honest gap still applies (bounded
storage beats unbounded queue).

**What this does NOT reverse:** `chat_bus.md` Q4 ("no history backfill") still holds
for **total-loss rejoiners** (recovery ritual, new device): the
guarantee is *sender-side* - every sender re-delivers its **own**
unconfirmed events. Nobody reconstructs foreign history, nothing is relayed
via third parties, ACKs never land in the log. A recovery rejoiner gets chain as
before, but no foreign chat history; what peers still **owe** it, however
(their unconfirmed own events within the horizon),
it receives after the re-key, as far as the new epoch keys
allow decryption (resends are freshly encrypted anyway, §4.5).

## 1. Current state: what already holds, with anchors

- **The outbox is already a persistent per-peer queue.** The
  encrypted workspace log IS the send journal (`StorageLog`,
  `molt-engine/src/net.rs:441-457`); per peer an `outbox_task` runs
  (`molt-net/src/supervisor.rs:658-713`) that reads from the persisted cursor
  (`TransportState.outbound`, `molt-core/src/lib.rs:1466`) and sends **own**
  events (`env.by == me`, supervisor.rs:694). Transport errors are
  retried endlessly with jitter backoff (`send_one`, supervisor.rs:786-820) -
  nothing is lost at this level.
- **SMP queues are store-and-forward on the server side**: a peer that is offline
  but whose queue lives gets everything on resubscribe (Stage B).
- **The cursor advances on server accept** (`advance_outbound`,
  supervisor.rs:704, 837-852) - "the server has it" is NOT "the peer has it".
  This is the root of the structural losses (§2 V2/V3).
- **On the receiving side there is no per-sender bookkeeping on the MLS path**:
  the sender's `env.seq` is never read, `TransportState.inbound` is never
  advanced (supervisor.rs:1222-1232, the `continue` at :1303);
  ordering is "MLS's job". Dedup exists only per event kind (chat by
  `MessageId`, net.rs:1007-1029; MeshAnnounce by nonce, net.rs:1190-1201) -
  reactions/votes rely on idempotent appliers.
- **MLS windows are unconfigured OpenMLS defaults**: `out_of_order_tolerance
  = 5`, `maximum_forward_distance = 1000`, `max_past_epochs = 0`
  (`molt-net/src/mls.rs:179-191`, :306; openmls 0.8.1 defaults).
- **Ciphertext cache**: one MLS ciphertext per log seq, shared across all
  peers, never evicted, lifetime = one supervisor incarnation
  (supervisor.rs:57, 97-116; `MlsChannel::from_shared` starts empty).
- **msg_id is keyed on `(me, peer, log_seq)`** (supervisor.rs:745) - a
  resend carries the same id as the original.
- **Teardown = abort**: `teardown_net` drops the `JoinSet` (supervisor.rs:598),
  cursor progress of the running batch is lost → the next incarnation
  resends from the cursor (dups, no loss - the receiver dedup must really
  carry that, though, §2 V4).

## 2. Loss paths (all verified, with anchors)

- **V1 - Cooldown burn on the rotate broadcast** *(the live log of 2026-07-27)*:
  `spawn_mesh_extension` stamps the 60 s cooldown (`mesh_extension_at.insert`,
  net.rs:1572) BEFORE `send_targets` checks whether the announce carries a queue
  for us at all (net.rs:1578). A stage-3 rotate announce is broadcast to ALL
  (net.rs:1182-1216) but carries queues only for the one
  target peer. Consequence: brutal's announce-for-dark burns the slot at classic
  ("carries no usable queue"), brutal's announce-for-classic 300 ms later is
  discarded as "inside the cooldown", classic never adopts, brutal's rotate runs
  into the 20 s timeout, the leg stays deaf for ≥ 60 s longer per cycle - and in
  that window classic feeds brutal's dead queue.
- **V2 - Accepted ≠ delivered + rotation orphans queues**: A queue that lives
  on the server but whose subscriber is deaf swallows SENDs (cursor
  advances). If the peer then rotates to fresh queues, the old leg is
  only removed from the mesh vec (net.rs:1719-1721), its content is gone - the
  sender considers everything delivered. (The old queues are also never
  deleted server-side - leak, V8.)
- **V3 - Receiver discard is acked**: Every MLS decrypt error (replay,
  > 5 behind the ratchet, > 1000 ahead, wrong/older epoch due to
  `max_past_epochs = 0`) is classified as `Discard` → `warn` +
  process counter → **`ack_all`** (supervisor.rs:1293-1301, 941-944). For the
  transport the message is thereby delivered; it is gone for good.
  Concretely lossy: an app message of epoch N arrives after the
  commit to N+1 (via another leg) has already been merged.
- **V4 - msg_id dedup swallows resends**: A resend after a rebuild is a fresh
  encryption, but the SAME msg_id (seq-keyed). If the id is still in the
  reassembler's 256-entry `completed` ring (`chunk.rs:165-167, 38`), the resend is
  **acked away unread** - even if the first decrypt failed (V3).
  Resend healing and V3 thus block each other.
- **V5 - Forward window breaks the leg permanently**: > 1000 own messages
  while a leg is deaf (the sender ratchet keeps running, one advance
  per log seq) → after healing the jump is beyond
  `maximum_forward_distance` → every further frame is discarded (and acked via
  V3) → the leg never converges again.
- **V6 - Pruning horizon writes off silently**: If a peer falls out of the
  2× grace, `compact_once` ignores its cursor (`molt-storage/src/
  lib.rs:2381-2391`), segments drop, `read_log_from` skips the
  range **silently** (lib.rs:1383-1423), the cursor jumps to the first
  surviving seq. Already documented-accepted (log_compaction.md:471) -
  becomes the explicit guarantee horizon (§0), but the gate must from now on
  sit on the ACK state, not on the send cursor (§4.9).
- **V7 - Local skips advance anyway**: if encrypt/chunk/wrap fails locally,
  the seq is skipped, the log cursor still advances at the batch end
  (supervisor.rs:689-704) - gone for good for this peer. Pathological
  (broken ratchet), but the resend loop (§4.4) now heals it for free:
  unconfirmed stays unconfirmed, the next pass retries.
- **V8 - Queue leak on rotation/extension**: replaced legs leave their
  N queues on the server until idle expiry; `delete_queue` is only called
  on error paths of freshly minted queues (net.rs:1610-1618, 1816-1827,
  1898). No message loss (the ACK mechanics cover the content), but
  hygiene + server garbage.

## 3. Target invariants (testable, numbered)

- **G1 (at-least-once):** Every own wire event reaches every current
  seat that becomes reachable again within the horizon - across deafness,
  rotation, reopen, hard kill of the sender, epoch changes.
- **G2 (exactly-once effect):** Resends/fan-out copies never change the
  workspace state twice: envelope dedup by `(sender, env.seq)` in the
  receive window, in addition to the existing per-kind dedups.
- **G3 (delivered = engine accepted):** A peer's ACK state
  moves only when its **engine** has accepted the envelope after the generation and
  roster gate - never by server accept, never by
  transport ack, never by a discard.
- **G4 (no silent loss):** Every path that finally gives up on a message
  (horizon, attempt cap, roster removal) does so **loudly** (WARN +
  session notice), never by silently advancing the cursor.
- **G5 (additivity):** Old nodes stay functional: new
  `TransportState` fields serde-additive, the ACK frame is a new
  control tag that old nodes warn-and-drop as a discard; no
  data-path wire format changes. The guarantee only takes effect once both
  sides have the update - before that exactly today's behavior.
- **G7 (in-order, retrofitted 2026-07-28 from the live evaluation):** The
  events of ONE sender become visible at every receiver in send order
  - a re-delivered predecessor never appears AFTER its successor. Order across senders
  stays unpromised as before.
- **G6 (bounded):** All new state is bounded: receive window W
  bits/peer, resend backoff capped, cache eviction below the min ACK,
  horizon = grace. No unbounded queues, no unbounded maps.

## 4. Design

### 4.1 Overview

Three cursor levels per direction of a leg:

```
Sender:    log ──► sent cursor (today: outbound.log_seq, server accept)
                └► acked floor (NEW: everything ≤ floor is engine-confirmed)
Receiver:  accepted window per sender (NEW: high + W bitmap over log seqs)
                └── serves BOTH as envelope dedup (G2) and ACK source
```

The receiver periodically reports its window back as an MLS control frame
(§4.3). From it the sender computes its `acked` state, rewinds to the floor on every
leg re-establishment and resends unconfirmed own seqs with
**fresh encryption and fresh msg_id** (§4.4/4.5). Discards stay
unconfirmed and are thereby healed instead of buried.

### 4.2 Accept point & receive window (receiver)

The **accept point** is `cmd_net_delivered` AFTER the generation gate
(net.rs:969-972) and the roster/impersonation gate (net.rs:973-984), BEFORE the
kind-specific arm: there "the engine accepted the envelope authenticated"
holds - also for kinds the arm then deliberately ignores
(fall-through net.rs:1239) or kind-dedups: ignoring is semantics,
not transport loss. A generation drop (old mesh incarnation) does
NOT mark - the envelope comes back via resend. A roster drop does NOT mark
(the sender runs into the attempt cap, G4 - a removed seat is no longer a
delivery target, §4.4).

**Window state** per sender S (in the engine state, persisted §4.7):

```rust
/// molt-core: additive in TransportState
pub struct AcceptedWindow {
    pub high: u64,          // highest accepted env.seq from S
    pub bits: Vec<u64>,     // W=1024 bits: seq high-1 … high-W (1 = accepted)
}
```

Update on accept of seq s: s > high → shift the window up (bits
slide, high = s); s ≤ high ∧ bit set → **duplicate, drop the envelope**
(G2 - before any kind arm); s ≤ high-W → below the window: treat as a duplicate
(conservative; a legitimate first receipt this far below the high
is practically ruled out by resend cadence + near-in-order, and the kind dedups
additionally catch chat/announce). Important: the bits are over the
**log-seq space of the sender** (which contains own seqs only sparsely - foreign
events, non-wire events in between); zero bits are therefore NOT automatically
losses - only the sender can diff them against its sent set (§4.4).

### 4.3 The ACK frame

New NUL-prefixed control tag next to keepalive/probe
(`molt-net/src/lib.rs:77`):

```rust
pub const MESH_ACK_TAG: &[u8] = b"\x00molt-mesh-ack-v1";
// frame plaintext: MESH_ACK_TAG ‖ serde_json(AckPayload)
pub struct AckPayload { pub high: u64, pub bits: Vec<u64> }  // = AcceptedWindow
```

- MLS app message on the existing leg, sent like a keepalive
  (`send_ping` pattern, net.rs:2555) - per pair, never logged, never relayed.
- The payload ALWAYS describes "what I have accepted from YOU (the leg peer)"
  - pairwise, no map over members needed.
- **Cadence (BUILT, refined):** (a) debounced after EVERY delivery -
  fresh OR duplicate (`ACK_DEBOUNCE_SECS = 3`, one frame per burst): a
  dup means "my previous ACK was lost/late" - the re-ACK is what
  ends the sender's resend loop, so there is NO need for a
  periodic ACK; (b) immediately due on leg-up (flush on the next
  presence tick), so a rewinding peer trims its resend extent
  before the resends flow. The originally sketched keepalive piggyback
  is DROPPED: in a mixed mesh it would have replaced the queue warming of old nodes
  (which discard the ACK tag) and thus produced false deaf alarms.
- **Consumption (BUILT, refined): in the SUPERVISOR, not in the engine.**
  Decode arm `strip_prefix(MESH_ACK_TAG)` → `MlsDecode::Ack(from, window)`;
  the recv loop pins `from == leg peer`, stamps presence, reads the
  own log from the old floor (`OutboxLog::read_from` - the supervisor
  owns log AND cursor) and advances `outbound[peer].acked_floor`
  monotonically (`advance_acked_floor`/`record_acked`, supervisor.rs). NO new
  `Command`, co-equality untouched; a regressed ACK can never pull the floor
  back (no resend storm of confirmed history).
- Old nodes: unknown plaintext → `Discard` warning, acked - harmless
  (G5); the old sender resends nothing, behaves exactly as today.

### 4.4 Sender: floor, rewind, resend

**State** (additive on `OutboundCursor`, molt-core/src/lib.rs:1388):

```rust
pub struct OutboundCursor {
    pub log_seq: u64,                     // as today: sent (server accept)
    pub wire_seq: u64,                    // as today (plaintext path)
    #[serde(default)] pub acked_floor: u64,   // everything own ≤ floor confirmed
    #[serde(default)] pub resend_epoch: u32,  // msg_id salt, ++ per rewind
}
```

On `NetAckReceived`: read the sent set of the range `(acked_floor, sent]` from the
log (own seqs, `MlsCommit` bodies excepted - §4.5), diff it against
`high`+`bits`, `acked_floor` = largest f such that every own sent
seq ≤ f is confirmed. Seqs below `high−W` without a bit count as confirmed
(window aging, G6 - W is large against the resend cadence).

**Rewind rule (the core):** On EVERY supervisor build for peer P (reopen,
rotate adopt `cmd_net_mesh_extended`, extension, recovery fold)
`outbound[P].log_seq` is reset to `acked_floor` and `resend_epoch`
incremented - the outbox then reads from floor+1 on its own and resends the
unconfirmed tail (the same loop as today, supervisor.rs:684).
This makes every healing self-redelivering, without a second send path.

**Periodic resend** (heals V3 discards on a HEALTHY leg): a tick on the
existing presence tick (like `rotate_deaf_legs`, net.rs:2454): if for P
`sent > acked_floor` for longer than `RESEND_AFTER_SECS = 30` without ACK progress
AND the leg is up → rewind as above. Backoff per peer doubles without
progress (cap `RESEND_MAX_BACKOFF_SECS = 600`), reset on floor progress.
Leg down/peer offline → NO resend tick (the outbox sits in the
send_one backoff anyway; the rebuild rewind covers the healing).

**Attempt cap (G4):** if a specific seq stays unconfirmed over `RESEND_GIVEUP_EPOCHS = 8`
rewinds, WARN with seq+peer and session notice
(`zustellung-haengt:<peer>`); keep trying at max backoff (the guarantee
never gives up silently - only the horizon §0 or a
membership removal of the peer ends it for good: removed seats are struck from `outbound`/
resend consideration when the chain applies the membership change).

### 4.5 msg_id, ciphertext cache, MlsCommit

- **msg_id** becomes `resend_epoch`-dependent: `msg_id(me, peer, seq, epoch)`
  (epoch 0 ⇒ byte-identical to today - compat G5; implementation: existing
  derivation, additional salt for epoch > 0). Fan-out copies of ONE round
  share the id (ring dedup catches copies), a rewind gets fresh ids
  (ring dedup can no longer swallow resends - V4 dead). Real
  content dups are caught by the receive window (G2).
- **Cache**: on rewind for P the cache entries of the range
  `(floor, sent_P]` are evicted → resends are ALWAYS fresh encryptions at
  the current ratchet position/epoch (heals the V3 epoch cases and makes
  MLS replay rejects impossible for resends). Additionally global eviction:
  entries ≤ min(acked_floor over all peers) go (finitely bounded
  cache - today's "grows with in-flight" is thereby fixed too).
- **MlsCommit is ack-exempt**: its frame is the raw commit bytes
  (supervisor.rs:106-110), the receiver consumes it in the supervisor
  (EpochAdvanced), an envelope never reaches the engine → it can never be
  confirmed. The sender skips commit seqs in the floor diff and in the resend.
  The loss model for commits stays MLS/recovery (a peer that
  misses a commit is epoch-detached and runs into the existing
  recovery machinery - not the job of this guarantee).

### 4.6 MLS window configuration (V5)

Set `SenderRatchetConfiguration` EXPLICITLY (create AND join config,
mls.rs:179-191/:306): `out_of_order_tolerance = 5` (as default; fan-out is
per round, skew small), `maximum_forward_distance = 100_000` (a forward skip
costs only chain derivation, no storage; 1000 is far too small against a
14-day horizon). `max_past_epochs` stays 0 (forward secrecy;
epoch discards are now healed by the resend, not by a key archive).

### 4.7 Persistence & additivity

- `TransportState` (molt-core/src/lib.rs:1460): NEW
  `#[serde(default)] accepted: BTreeMap<MemberId, AcceptedWindow>`;
  `OutboundCursor` as in §4.4. Old files read with defaults (floor 0,
  epoch 0, empty accepted) - behavior as today until ACKs flow.
- Write paths as before: `SaveTransport` now merges `outbound`, `inbound`
  AND `accepted` (molt-storage/src/lib.rs:2479-2499); `MergeCrypto`
  carries them with the ratchet since §30. Fire-and-forget semantics stay: a lost
  window persist regresses `accepted` → the peer resends → the
  window deduplicates the rebuilt part; non-idempotent kind appliers
  could in theory apply twice within the regression window - accepted
  residual risk (small: debounce seconds), documented here.
- The SENDER's ACK state (`acked_floor`) on a lost persist only
  regresses downward → more resend, never loss.
- Additive sheet fields under the same `v1` tag: `at` (v0.1.2) and
  `chain_seq` (v0.1.7, §21); both absent when 0, so an older reader and
  an older writer meet the bytes they know.

### 4.8 Compatibility old ↔ new

| Constellation | Behavior |
|---|---|
| new → old | Old discards ACK frames (warn); the new sender never gets ACKs, `acked_floor` stays 0 → do rewinds resend from 0? NO: without ever having seen an ACK from P (`accepted` counterpart unknown), the rewind stays on today's behavior (`log_seq` untouched). Only the FIRST ACK from P activates floor semantics for P. |
| old → new | New acks dutifully, old ignores (does not know the tag → discard-warn) - today's behavior. |
| new → new | full guarantee. |

The "only from the first ACK" gate (`ack_seen: bool` transient per peer, derived
from `accepted_floor > 0 ∨ ACK received this session`) prevents a
mixed mesh from flooding old peers with resend storms from seq 0.

### 4.9 Flanking fixes

- **V1 fix:** `mesh_extension_at.insert` only AFTER a successful
  `send_targets` (net.rs:1572→after :1584); the "carries no usable
  queue" case of a nonce'd relay announce becomes `debug!` instead of `warn!`
  (expected case: broadcast hits non-addressees). The cooldown still
  protects the expensive part (queue mint + rebuild) - which in the
  no-queue case never happens anyway.
- **V8 fix:** in `cmd_net_mesh_extended` after a successful rebuild, best-effort
  `delete_queue` the rcv queues of the REPLACED leg (spawn, only log
  errors - they are our own queues; content is covered by the rewind).
- **Pruning gate on ACK state (V6):** `compact_once` for holding
  peers now takes `min(outbound[peer].acked_floor.max(known log_seq minimum))`
  - concretely: the floor candidate per peer is `acked_floor` if an ACK was
  ever seen (otherwise `log_seq` as today); the unconfirmed tail is thereby kept
  segment-wise until the peer confirms or falls out of the grace.
  The horizon itself (2×retention) stays unchanged; since 2026-10-11
  it also counts from the last ACK progress (F4b, §0).

### 4.10 Deliberate non-goals

- No relay via third parties, no gossip repair - the sender outbox is the
  only truth about own events.
- ACKs/windows NEVER appear in the event log (no log growth, no
  chain contact, `crosses_wire` unchanged).
- No ordering promise across senders (as before: convergent
  application, ids instead of indices).
- No change to ritual, chain verify, roster bytes, recovery.
- The plaintext/demo path (WireFrame + wire_seq) stays untouched - the
  guarantee applies to the real MLS mesh.

## 5. Test strategy (TDD - red before code)

Order = stage order §6. Loopback gets two test levers in the hub:
`kill_queue(id)` (simulates server expiry: SENDs fail) and
`mute_queue(id)` (queue accepts but no longer delivers - simulates the
deaf subscription). Both only under `#[cfg(any(test, feature = "test-hooks"))]`.

1. **V1 (unit, engine):** A rotate announce without an own queue does not burn
   the cooldown: first an announce for someone else, then an announce for us in the same
   window → extension starts (red today).
2. **Window mechanics (unit, core/engine):** AcceptedWindow shift/dup/aging;
   an envelope dup is dropped before the kind arm; accept after the roster gate counts,
   a generation drop does not.
3. **ACK roundtrip (unit, supervisor):** ack frame decode → sink; old path:
   an unknown tag discards as before (compat pin).
4. **Floor diff (unit):** sparse own seqs + commit exempt + window aging →
   correct `acked_floor`; no floor progress without an ACK (`ack_seen` gate).
5. **Rewind + fresh msg_id (unit, supervisor):** rewind evicts the cache range,
   resend carries a new id (epoch > 0), first send epoch 0 = today's id bytes
   (byte pin like the chat fixtures).
6. **E2E mute→rotate (loopback, 3 nodes):** dark sends 5 chats, brutal's
   inbound is `mute`d, brutal rotates, leg heals → **all 5 at brutal**
   (red today: lost). Likewise with `kill_queue` (today: only hangs, green through
   retry - pin against regression).
7. **E2E epoch discard (loopback):** a message of the old epoch arrives after a
   commit → discard → periodic resend re-delivers (red today).
8. **E2E reopen/hard kill (loopback):** sender hard-killed after server accept
   into a muted queue, reopen → rewind re-delivers; receiver window
   deduplicates the dups (state assertion: exactly-once effect).
9. **E2E votes/proposals:** the same pattern with Proposed/Approved instead of chat -
   a vote cast during the deafness reaches the collector, the block
   seals (red today with mute+rotate).
10. **Pruning gate (storage unit):** an unconfirmed tail holds the floor,
    a confirmed one releases it; grace expiry behaves as today.
11. **Backlog > 1000 (unit, mls):** explicit SenderRatchet config pin +
    decrypt after a five-digit forward jump.

Existing keystones (chat byte fixtures, co_equality, determinism) stay
green - nothing in the log/chain formats changes.

## 6. Stages (each ends green + pushed to master)

- **E1 ✅ (82c27e7) - V1 cooldown fix** (net.rs, test 1).
- **E2 ✅ (5f7198e) - receive window + envelope dedup** (molt-core
  AcceptedWindow, TransportState additive; engine accept point; SaveAccepted
  merge arm in molt-storage).
- **E3 ✅ (6723292) - ACK frame** (MESH_ACK_TAG; consumption in the SUPERVISOR -
  no new command, §4.3 refined; dup-triggered re-ACKs; leg-up ACK).
- **E4 ✅ (636b71e) - sender floor, build rewind, periodic resend with
  backoff + give-up loudness, msg_id epoch (byte pin for epoch 0),
  cache eviction (rewind + min floor).**
- **E5 ✅ (0d8fc3e) - E2E keystone** (delivery_guarantee.rs clean-close;
  loopback revive_queue + hub() seam; red check verified).
- **E6 ✅ (1c5aa73) - live-ratchet persist (record-coupled) + hard-kill
  E2E pin + SenderRatchetConfiguration(5, 100k) + pruning gate on
  acked floor + V8 queue delete.**
- **E7 ✅ - review round over the whole diff** (2 independent adversarial
  runs, 7 findings fixed incl. 3× HIGH - §8), doc closeout (this
  document, CLAUDE.md transport section, MEMORY.md).

## 7. Risks & edge cases (decided)

- **Resend duplicates on window regression** (§4.7): accepted, small,
  documented; chat/announce doubly covered by kind dedup.
- **W=1024 too small at extreme log pace:** aging declares unconfirmed
  below high−W confirmed - practically unreachable with 3–9-person republics
  and second-scale debounce; constant is central, raise it if needed.
- **Poisoned message** (roster drop, unconfirmed forever): attempt cap → loud +
  max backoff; finally cleaned up by the horizon or a membership block.
- **Mixed-version mesh:** the `ack_seen` gate keeps old peers on today's
  behavior; ACK discard warnings at the old node are cosmetic and end
  with its update.
- **ACK forgery:** excluded - the frame is MLS-authenticated
  (credential = sender), and `NetAckReceived` is INTERNAL (no MCP access).
  A malicious member can at most lie about ITS OWN acks (self-harm:
  it forgoes re-delivery or forces resends to itself -
  capped by the backoff cap).

## 8. E7 review (2026-07-28): 2 independent adversarial runs, findings + resolution

Both reviewers confirmed core mechanics, bit math, ACK authentication,
msg_id epochs, the mixed-version path and the writer-merge separation as correct.
Fixed (all with a test):

1. **Recovery incarnation vs. accept window (HIGH):** A recovery rejoin
   restarts the seq space; the survivors' old window would have swallowed EVERY new
   envelope as a duplicate and falsely acked it. Fix:
   `reset_peer_accept_window` at the authenticated one-shot point of the
   recovery announce. The restore variant of the finding is VERIFIED
   CLOSED (2026-07-28, branch delivery-followups): a backup blob may
   per the §3.3 allowlist NEVER carry a `transport.state` (import.rs hard
   reject; pinned in `stage_and_commit_round_trip_into_a_fresh_root` -
   "no queue credentials are ever imported"), so EVERY product
   restore opens without mesh creds → offline → re-attach only via the recovery ritual
   → exactly there this reset fires. The originally sketched
   next_seq fast-forward would moreover have had to loosen the WP4a integrity check (key table
   first_seq == position count, open-scan hard reject) -
   discarded. Residual risk: only manual directory copying bypassing the product
   (no product path).
2. **`seq 0` panic (HIGH):** u64 underflow in the window (`overflow-checks`
   applies in release too) - a crafted envelope from a roster member
   killed the actor, redelivery = crash loop. Fix: seq 0 is never valid,
   reject in `accept`.
3. **Seq-space confusion floor↔cursor (HIGH, both reviewers):** The floor
   lived in the "own events" space, the outbox cursor is a whole-log position →
   permanent rewind loop + false degraded for silent listeners, and the
   WP4a gate got stuck for weeks on lurker nodes. Fix: the floor IS
   now a log position (`advance_acked_floor` runs freely over foreign/commit seqs;
   only own unconfirmed ackable events stop it), and the
   outbox self-advances over purely foreign spans without an ACK (one cached
   log check per (floor, head) span).
4. **ACK cadence hung off the 30 s presence tick (MEDIUM):** The "3 s"
   debounce was really 3–33 s and lost the race against the 30 s resend timer. Fix:
   a dedicated 1 s `NetDeliveryTick` (INTERNAL) for ACK flush + the debounced
   persists; the leg-up immediate ACK now really is immediate.
5. **ACK spam amplification (MEDIUM):** Full processing (log read on the
   writer thread + snapshot save) per frame. Fix: 500 ms throttle per peer,
   persist only on actual floor/ack_seen progress.
6. **`merge_mls_async` blocked the actor (LOW):** `send` on a full
   writer queue in the `record()` hot path. Fix: `try_send` + drop warn; the
   debounce stamp only advances on a merge that was really enqueued.
7. **Hard-kill E2E was jitter-green (test robustness):** The persist proof
   hung on RNG timing. Fix: deterministic - after the debounce has elapsed
   a third chat PROVABLY forces the record-coupled persist before
   the kill; the ACK goes out three times instead of hoping for a 700 ms window;
   both re-deliveries ("two" + "three") are asserted.

Known open small items (deliberately deferred, LOW):
- A member removed via membership leaves an `ack_seen` cursor until the
  reopen that pins the min-floor cache eviction (RAM only).
- The E2E heals via `revive_queue` (same queue); the rotate-adopt path
  with resend onto FRESH queues is only unit-pinned (`rewind_unacked`) -
  a full rotate E2E is a follow-up.

## 9. G7 - In-order delivery (addendum from the live evaluation, 2026-07-28)

The live validation showed: at-least-once alone is not enough - an A healed by
resend appeared ~60 s AFTER B. The user's request on this: *"Messages
must not arrive in the wrong order! If A cannot be sent to client3, then B must not
be sent either as long as A has not been
sent."* Implementation (branch delivery-followups):

- **`prev_seq` chain (additive):** Every self-authored envelope carries the
  seq of the previous OWN ackable event (`make_env` stamps; `apply`
  derives the chain - on replay too; `MlsCommit`s are excepted,
  a receiver could never accept them). `0` = chain start/old writer →
  unordered as before; `skip_serializing_if` keeps all old bytes
  (fixtures, log frames, hashes) identical. Re-recorded peer events carry
  no chain (they are never fanned out).
- **Receiver hold:** `cmd_net_delivered` parks an envelope whose
  `prev_seq` is not in the accept window - UNMARKED: the sender
  considers it unconfirmed, the floor stalls below it, the resend delivers the missing
  predecessor; a crash of the receiver costs only the RAM park, which the
  resend machinery refills by itself. Once the predecessor lands,
  the park drains in seq order through the same `deliver_gated` path.
  Dup-tolerant, cleared along with the recovery window reset. **Superseded by §10
  (v0.1.1):** only order-sensitive kinds wait, the gap is asked for, the
  900 s valve and the shed-newest cap are gone.
- **Latency flanks:** `out_of_order_tolerance` 5 → 5000 - the ORIGINALS of the
  deaf window stored on the server arrive after the heal with long-overtaken
  generations and were all discarded as
  `TooDistantInThePast` (live log: "292 < 415"); now
  they decrypt immediately, the resend is only a backstop. `RESEND_AFTER_SECS` 30 → 10
  (the ACK latency is ≤ ~4 s since the 1 s tick), so that a missing
  predecessor hides its successors for seconds instead of a minute.
- **Pins:** `a_successor_shows_once_but_waits_for_its_predecessor_to_join`
  (updated in §32), `make_env_chains_own_ackable_events_and_
  skips_commits`, `the_park_clears_on_reset_and_releases_stale_entries`,
  `prev_seq_is_byte_invisible_at_zero_and_roundtrips_otherwise`,
  `frames_far_behind_the_ratchet_still_decrypt_after_the_heal`.
- **Evidence vs. silence in a claim sheet (2026-08-04):** `apply_group_ack`
  latches `ack_seen` whenever the sheet SPEAKS about us
  (`window_for(me).is_some()`) — the implied floor may be 0. The rule the
  guard exists for is "a sheet that says nothing ABOUT US proves nothing",
  and requiring a non-zero floor on top of it stranded a REJOINER, whose
  honest floor is zero: `group_floor` stayed `None`, so `rewind_group`
  never republished the span its catch-up was parked on. Pinned from both
  sides (`a_fresh_incarnations_sheet_counts_as_evidence_at_floor_zero`,
  `a_sheet_that_is_silent_about_us_still_proves_nothing`).
- **Fresh-incarnation rule (2026-08-04, N4b §3.1a):** a sender this node
  holds NO accepted history with (empty `AcceptedWindow`) delivers its first
  envelope UNORDERED and seeds the window as the ordering baseline; G7 is
  fully in force from there on. A rejoiner or late joiner enters the
  broadcast mid-stream: the stamped predecessors were published at epochs
  its exporter ring can never open, so parking held the recovery catch-up
  hostage to frames that cannot exist for it — the rejoiner verified its
  anchor and then never saw a block again. Pin:
  `a_first_contact_envelope_delivers_without_a_history_to_order_against`.
- **Re-offer only to owed peers that can hear (2026-11-21, broadcast
  outbox).** §4.4's "peer offline → no resend tick", restored on the 445
  channel: a stall round goes out only if some peer still owed an own
  envelope (`ack_seen`, floor below it) is HEARD - an authenticated frame
  decrypted within the engine's silence window (`chain_lag().silent`,
  120 s). It rewinds only to the lowest floor among those peers. The
  engine hands the verdict over `GroupHandle::set_reach` (1 s delivery
  tick, and at once on `peer_seen` of a silent peer); a quiet stall
  resumes on that event. Skipped rounds publish nothing and spend no
  budget, but keep the ladder and count toward the 8-round `send_failed`.
  Exceptions: the first 2 rounds after a runtime start go out regardless
  (old stamps; a quiet live listener proves itself only by acking), and a
  runtime start publishes one claim sheet, so a returning seat is heard
  even when the relay kept nothing. A seat that concluded
  `seat_locked_out` re-offers nothing until it reads a peer's frame, is
  reopened or rejoins. The tail itself stays owed and un-compacted
  exactly as before. Pins: `a_silent_peer_gets_no_re_offers_until_it_is_heard`,
  `a_heard_slow_peer_keeps_its_resends_beside_a_silent_one`,
  `a_locked_out_seat_re_offers_nothing`,
  `crates/molt-engine/tests/nostr_outbox_quiet.rs`.
- **A resend round skips served checkpoint parts (v0.1.4).** A rewound
  round (below `GroupCursor.offered`) does not re-offer an own
  `CheckpointServedPart`: a part goes out again only as a freshly recorded
  part - on a new chain request, or by the anchor re-push for a returner
  that cannot ask (`ANCHOR_REPUSH_SECS` 600, at most `ANCHOR_REPUSH_MAX`
  12, `molt-engine/src/chain/sync.rs`). A commit is still re-offered (a
  laggard needs it); the dark lock frames keep their own rules. A relay's
  open publish breaker counts the publishes it skips and logs them once,
  when it closes (`relay_resumed relay= skipped=`), not one WARN per
  publish. Pins: `group_runtime::tests::{a_resend_round_skips_served_parts_and_a_first_offer_does_not,
  a_rewound_pass_publishes_past_a_served_part_and_moves_the_cursor_over_it}`,
  `relay_runtime::tests::{a_breaker_episode_reports_its_skips_once,
  an_open_breaker_counts_its_skips_and_a_success_takes_the_count}`.

## 10. G7 by need: a frontier per sender, a buffer, the gap asked for (v0.1.1)

Field 2026-11: after a restart one missing predecessor per sender held a
node deaf for the full 900 s valve - every later envelope of that sender
parked behind it, the park filled (512) and shed the newest, which opened
the next gap. The original of a missing envelope often can never arrive
(MLS: a generation spent before the restart or behind the 5 000
out-of-order window of a newest-first replay; relay: paged out, expired,
pruned), and the sender's stall round is on a 10..600 s ladder plus an
hourly budget, unmoved by a hold that changes no window. Worse, the acked
floor only moves forward (`apply_group_ack`, and the mesh's twin): an
accept window that regressed across a hard stop (saved every 5 s, the
ratchet every 10 s) leaves a seq the sender already counts as acked - no
stall round ever re-offers it, §4.7's "resends absorb a lost save" does
not hold for it.

The accept window itself is the second trap: a seq more than 1024 below
`high` reads as accepted (aged out), the sheet reports it so, and the
sender's floor passes it for good. Whatever lets `high` jump past an
unseen owed seq loses it silently.

- **Frontier.** Per sender, `frontier` C: every envelope the sender owes
  at or below C is accepted or proven unfillable. It is persisted with the
  window (`AcceptedWindow.frontier`, and `links` - the `(prev_seq, seq)`
  pairs accepted above it - both receiver-local, stripped from every ack
  sheet; `0` = legacy, read as `high`, unless the start is still owed,
  §11). **Nothing is accepted above C +
  1024 without a chain link over an accepted prev**: an envelope whose
  `prev_seq` is an accepted seq of that sender passes at any height - its
  `prev_seq` names the sender's previous OWN ackable event, so nothing
  owed hides between prev and seq and C rises straight to it (2026-11-27:
  ~1,700 log entries that never cross the wire sat between two owed
  envelopes of a flooded sender; the second owed one was held by the cap,
  the receiver's sheet froze, the sender's floor stalled and its tail
  re-offered forever). Anything else above C + 1024 - a `prev_seq` of 0,
  or one the window never accepted - is held as before, so no owed seq
  ever ages out unseen and the sender's floor never
  passes one. C rises only on proof: (a) an accepted envelope whose
  `prev_seq` is at or below C (then on through the stored links); (b) the
  sender's listing of its own seqs above C, up to the first listed seq
  that is neither accepted nor held; (c) for a sender that never answers a
  want, or has left 3 of our listing asks unanswered in this hold episode
  and answered nothing for its 60 s refusal window (`GAP_RESEND_REFUSE`);
  named asks never count, a refused one gets no answer. An answering
  sender is filling the gap and its repeats may be resends for other
  askers (2026-11-28): its resend round passed - a second arrival, in this session, of a
  seq above C (MLS opens a consumed frame only once, so a relay re-delivery
  cannot fake it; a frame re-read after a restart is from an earlier
  session and does not count) - then 5 s later C jumps to just below the
  lowest seq that round re-offered (the round starts at the sender's floor
  and goes up; a hole below it is outside it), never past a held or a D7
  refused seq. Seqs passed over by (c), and listed seqs re-published 3
  times that never landed, are the only losses: `inbound_gap_lost
  member= count= first= via=` (WARN).
- **Buffer.** Decrypted envelopes that may not be applied yet are kept,
  unaccepted: anything above C + 1024, and an order-sensitive one behind a
  missing seq. They are applied bottom-up as C rises, so a newest-first
  replay catches up entirely from what the relay sent, without a resend.
  Bounded by 64 MiB across all senders (a card nears the 70 KiB payload
  budget: ~900 of the largest, tens of thousands of chat and votes); past
  it the highest seq of the largest buffer is shed, becomes missing again
  and stays owed. A restart loses the buffer; its frames are spent, the
  window never claimed them, C and the links come back with it, and what
  is still owed is listed or re-offered.
- **Order.** Order-free kinds at or below the cap are applied at once:
  `Proposed`, `Withdrawn` (terminal, parks on its card's id), `Committed`,
  `ChainRequest`, `Checkpoint*`, `MembershipProposed`, `VoteRefused`,
  `MeshAnnounced`, `File*`. Chat (`Chat`, `ChatReacted`, `ChatDeleted`,
  `ChatRead`, `FileRemoved`) and stances (`Approved`, `Declined`) wait while
  a seq of their sender below them is missing or held. For ORDER only that
  wait ends when the seq arrives, is answered `gone` or not listed, was
  `resent` and is absent 5 s later, a round passed it, or after 60 s;
  none of these moves C. A seq left unaccepted by the D7 decline park is
  not re-asked and is settled by nothing but the 60 s: re-publishing it
  changes nothing, and longer would hold that member's chat behind a local
  park.
- **Ask.** `GapWant` (`\x00molt-gapwant-v1`): named seqs (≤ 64, a seq
  missing for 2 s, re-asked every 10 s), or `range (after, upto]` (≤ 1024)
  whenever something is known above C. No NAMED want goes out while a
  stored replay is coming in (`GroupHealth.replaying`) - the relay's
  replay fills those itself - for a seq missing less than the 60 s order
  bound; one missing longer is asked during a replay too (v0.1.8: a replay
  that never ended held a reset window at C = 0 for hours, its listed seqs
  never asked; a seq the bound releases keeps its age). The LISTING ask does go out while a replay
  runs: it re-publishes nothing, and a flood between two owed envelopes
  needs it to move C (2026-11-27: the gated ask left a seat 4 hours
  behind a replay flag). A replay is open
  from its REQ until its final EOSE (all pages and the tail), until it is
  given up as stuck (3 rounds), or until its session dies (a reconnect
  opens it again), and it counts as in until the consumer has read every
  frame queued up to that end; then 2 s. Asking a NAMED want earlier made
  the sender re-publish what the relay was about to deliver: an EOSE
  arrives while the last page is still queued unread. What a finished replay still
  lacks is a real hole - among them the rest of a second that held more
  stored frames than one page (`relay replay skipped one second`). The sender re-publishes named own
  envelopes as fresh frames and answers `GapAnswer` (`\x00molt-gapans-v1`)
  `resent`/`gone`; a range is answered with `listing {after, through,
  own}` (≤ 256 seqs, never past its publish cursor), nothing re-published.
  Bounds per asker: each seq re-published at most once per 60 s, 64 frames
  per 10 s, one listing per 5 s, a queue of 64 named seqs (lowest
  first plus one reserved, §13); 384 re-published frames per minute in all; askers served
  round-robin, each read bounded to the asked span; a turn's frames are
  published at once (§27).
- **Visibility.** `inbound_held member= missing_seq= held= frontier=
  since_s=` once per episode (after 2 s); a hold stuck for minutes repeats
  `inbound_held_stuck member= held= frontier= since_s=` (WARN, first at
  120 s, then at most once per 600 s; an owed gap and the sender's
  answers have their own lines, §26; a `from_start` hold that
  holds frames behind a frontier that stood still for 1800 s adds
  `remedy=resync_seat`) - one INFO line followed by silence
  hid the 2026-11-27 deadlock for four hours; `inbound_held_cleared member=
  since_s= via= unordered= shed= lost=`; `inbound_gap_skipped` per seq
  settled for order (WARN for the 60 s); `inbound_hold_shed` once per
  episode. `StatusView.inbound_held`: per sender `frontier`, `missing_seq`,
  `missing`, `held`, `bytes`, `since`, `known` and `owed_since` (§28),
  `remedy` (v0.1.8: `resync_seat`
  on a `from_start` row that holds frames behind a frontier that stood
  still for 1800 s, whose default call ends it; absent otherwise, so a
  re-fetch that walks is not skipped; a re-fetch that reached the
  sender's position turns the window into an ordinary one, `proof`
  `current`),
  and the vote rows of that seat read `held` beside `open`
  (`persistent_chain.md` §7.1); a row appears too while accepted
  links hang above the frontier. During a long catch-up the frontier
  rises page by page and `held` drains; a frontier that stands still while
  `held` grows is stuck. The restore
  settle (`recovery_auto_approval.md`) keeps waiting while the
  coordinator's stream has a missing or held seq here.
- **Mixed versions.** An older build drops both tags as unknown control
  frames: as a receiver it keeps its old park and ignores `frontier` and
  `links` (it reads `high` as before; what this build buffered is memory
  and gone, still owed); as a sender it never answers, so its holes close
  by its resend rounds (≤ 600 s, its hourly budget) via (c).

Pins: `net::delivery_tests` (`a_newest_first_replay_past_the_window_loses_nothing`,
`an_older_senders_hole_is_never_acked_and_closes_on_its_round`,
`a_listed_hole_is_resent_and_the_frontier_walks_up`,
`a_shed_envelope_stays_owed_and_is_recovered`,
`a_restart_mid_catch_up_loses_nothing_owed`,
`a_frame_re_read_after_a_restart_is_no_round`,
`a_cut_round_passes_only_what_lies_below_it`,
`a_gap_distinguishes_applied_from_accepted`,
`a_gap_the_sender_disowns_releases_at_once`,
`an_unanswered_gap_falls_back_far_below_the_old_valve`,
`a_resend_round_passing_the_gap_settles_it`,
`a_flood_behind_a_gap_loses_nothing`,
`an_answering_senders_duplicates_are_no_evidence`,
`a_gap_want_is_ours_only_from_the_roster_for_our_stream`,
`an_envelope_chained_to_an_accepted_prev_passes_the_cap`,
`a_far_envelope_without_an_accepted_prev_stays_held`,
`a_long_hold_warns_again_at_a_bounded_rate` (2026-11-27: the cap's chain
link, its pins and the bounded hold warning),
`a_sender_whose_hold_has_answered_still_self_heals_a_cap_held_tail`,
`an_answering_sender_in_progress_never_lets_a_repeat_jump_the_frontier`,
`an_answer_does_not_age_inside_the_senders_refusal_window`,
`a_refused_named_ask_does_not_age_the_flag`,
`unanswered_asks_do_not_carry_into_the_next_episode`
(2026-11-28: the answer flag ages out),
`net::delivery::tests::a_listing_ask_also_runs_while_a_replay_is_coming_in`,
`net::delivery::tests::a_resynced_window_walks_under_a_replay_that_never_ends`),
`crates/molt-engine/tests/nostr_resync_endless_replay.rs`,
and the loopback keystone `an_envelope_chained_to_an_accepted_prev_crosses_a_log_flood_without_a_re_offer` in
`crates/molt-engine/tests/delivery_guarantee.rs`,
`group_runtime::tests::a_gap_want_is_answered_with_exactly_the_missing_frames`,
`chain::membership_tests::a_restore_keeps_settling_while_the_coordinators_stream_has_a_gap`,
`crates/molt-engine/tests/nostr_inbound_gap.rs`,
`crates/molt-engine/tests/nostr_long_replay.rs`,
`crates/molt-engine/tests/nostr_slow_replay.rs`.

## 11. A restored seat's new incarnation (v0.1.2)

A restored seat's new device numbers its log from the start (the
materialized genesis is seq 1). A window that still holds the old
incarnation's marks drops the new device's frames as duplicates
(everything 1024 below its old `high` reads as accepted), every duplicate
re-arms the ack, and the sheet's old `high` walks the new device's acked
floor past frames nobody applied. Three sources of truth decide what
happens; none of the new rules reads a wall clock (two older §10 rules
do, below).

**1. The re-key merge resets.** The group runtime decodes in one task and
hands a merged re-key (`NetPeerRekeyed`) to the engine over the same
ordered sink as the frames, and MLS keeps no past epoch (`max_past_epochs
= 0`): every frame of that seat delivered after the merge is the new
leaf's, none delivered before it is. So the merge - and the coordinator's
own commit - empties the window (`AcceptedWindow.proof` `merge`) and the
incarnation's request/claim gates with it. The `Restored` block resets
nothing. A window born by first contact in this build (`current`) is
trusted: every later restore of that seat reaches it as a merge.
- **Disk order.** Every merge - received, or this node's own commit -
  lists the re-keyed seat inside the MLS state; that list, not the
  `NetPeerRekeyed` message, is the source: every delivery beat, every
  ratchet persist and every runtime rebuild drains it and resets each seat
  taken, so a message lost to an aborted inbox loses nothing. No ratchet
  snapshot is taken while the list is non-empty (checked under the lock
  the merge takes) or while a reset is not yet queued; a refused queue
  keeps it dirty and retries every beat. The coordinator resets before it
  records the commit. The writer is FIFO: on disk the pair is both-old or
  both-new; a kill in between merges the re-key again at the reopen.
- **Paths that reach a new epoch without the hook.** A seat joining by
  Welcome (founding, a rejoiner's own bootstrap) holds no window yet. The
  epoch-hold retry calls the hook. An import or a restore from an export
  carries no `transport.state` (no window, no ratchet). The one path left
  is an older build that persisted the merged ratchet and lost the window
  save: that window is legacy (2). The test transport's `NetRuntime` path
  snapshots its ratchet without consulting the re-key list (test
  transport only).
- **The committer persists before it publishes.** No peer sends a seat its
  own commit back, so a committer whose merged epoch missed the disk stays
  an epoch behind for good (every frame `past epoch` or opaque). The
  coordinator therefore logs the commit and the ratchet through the gate
  above as ONE writer step (`append_with_mls_blocking`, synced, acked with
  the write's result; `rekey_persist=unconfirmed` when it failed). The
  outbox reads the log through the same writer, so no read returns the
  commit before its epoch is on disk; the delivery task starts after. A
  kill after that leaves it at most AHEAD of the group: the
  outbox publishes own log entries from its persisted cursor, so the
  logged commit goes out at the reopen, sealed under the exporter of the
  epoch it was made at (the ring is part of the MLS snapshot). The late
  merge resets the bystanders' window for the seat; what they sent at the
  old epoch meanwhile reaches the coordinator by re-send. The `Restored`
  block is applied in the same handler, before the re-key, and rides the
  same outbox ahead of it. The owed Welcome rides the same writer step
  (`append_rekey_blocking`, `TransportState::rekey_welcomes`). A reopen
  re-sends it, commit first, on the group's relays plus the restore
  card's, but only after its first catch-up: n-m peers other than the
  restored seat reported their head since the open, on this seat's
  branch (a block it holds; a report off it may hide a later restore
  sealed there), none is ahead and
  nothing is pending (`release_owed_welcomes`, on the beat). A later
  restore this seat did not sign has a signer among any n-m of them. With
  fewer peers heard it waits; nothing gives up. Level peers answer the
  open's catch-up request with their head report (`persistent_chain.md`
  §7.2), so with them online the wait is seconds, not a beacon round. The record ends when a
  relay took the Welcome - one of the card's dialable relays when the
  card names any (`NetWelcomeDelivered`; after a group relay's OK the
  re-sends go to the card's relays only) - or when a frame from the
  restored seat opens here past the re-key's epoch. Until then the waiting
  device is never answered `link outdated`. It also ends when the
  projection names a third device for the seat (`working_nostr_pk`,
  checked on every block applied, every projection rebuild and every
  beat), when the own commit lost a contest, and when this seat is
  evicted (`docs_archive/transport/rekey_binding_plan.md` stage 1). It is held
  (nothing sent) while the projection is back on the seat's pre-restore
  anchor (`from`: a displaced `Restored` block that re-seals without a
  new re-key) or a restore card for the seat names another device; a
  record without `from` holds instead of ending. A held record does not
  mute the old link's device (it hears `link outdated` again). Displaced
  with its own card gone from the vote too, the restore died: the record
  ends once n-m peers reported their head on this branch since the hold began (a
  catch-up may still bring the card back right after a displacement).
  An older build drops the record on rewrite and only loses the re-send.
  A delivery restart that overtakes a queued delivery report sends one
  duplicate Welcome; the device ignores it (`NotForUs` or already in). The delivery of commit and Welcome starts again on
  the relays this node may dial whenever that set moves, and ends with the
  workspace (`a_rekey_delivery_moves_to_a_relay_allowed_after_its_own_were_withdrawn`).
  That link mints only once the seat was silent for
  the window (120 s): before, the mint answers `seat still active`
  (`restore_gate`); the test sets the window to 0. Founding's `add_members` is written whole at the
  seal (the ritual's first disk write). Pins:
  `a_coordinator_killed_right_after_its_rekey_reopens_at_the_new_epoch`,
  `a_coordinator_killed_before_its_rekey_went_out_welcomes_the_device_at_the_reopen`,
  `an_owed_welcome_ends_only_on_positive_evidence`,
  `an_owed_welcome_ends_when_its_own_commit_loses`,
  `an_owed_welcome_ends_at_the_open_when_the_chain_restored_the_seat_again`,
  `a_reopened_coordinator_owes_nothing_out_before_the_catch_up`,
  `a_restore_known_only_from_a_checkpoint_ends_the_owed_welcome`,
  `an_evicted_coordinator_ends_its_owed_welcomes`,
  `a_displaced_restore_holds_the_owed_welcome_until_it_reseals`,
  `a_reopen_waits_for_n_minus_m_head_reports`,
  `a_restore_card_for_another_device_holds_the_owed_welcome`,
  `a_held_owed_welcome_does_not_mute_the_old_links_device`,
  `a_held_owed_welcome_ends_once_its_card_is_gone_and_the_seat_is_level`,
  `a_frame_from_the_restored_seat_ends_the_owed_welcome`,
  `a_rekey_welcome_reaches_a_relay_only_the_restore_card_names`,
  `a_welcome_only_a_group_relay_took_is_sent_again_to_the_card_relay`,
  `a_rekey_welcome_reaches_a_device_listening_only_on_its_card_relay`,
  `a_reopened_coordinator_welcomes_a_device_listening_only_on_its_card_relay`.
- **v0.1.3 note.** (a) Closed by the owed Welcome above. (b) A seat
  behind the group's key reports `mls_behind` (status, and the health
  line `behind the group's key - restore this seat`) once a peer acked it
  at its current epoch, then live frames stood unreadable past one resend
  round while its own frames went unacked: an own, ackable log entry above
  every peer's acked floor, never a peer's entry
  (`foreign_entries_above_the_acked_floor_are_not_mls_behind`,
  `an_own_unacked_frame_below_foreign_entries_is_mls_behind`). Since v0.2.0 the round starts
  anew with every peer frame that opens, so an ack beside a held frame no
  longer silences it for good
  (`an_ack_beside_a_held_frame_does_not_silence_mls_behind`,
  `a_seat_that_reads_a_peer_is_not_mls_behind`), and a restored device
  needs no ack at the epoch its runtime started at
  (`a_restored_device_never_acked_is_mls_behind`). It clears on the next peer ack
  or once the held frames open (`mls_behind_rises_on_a_missed_commit_and_clears_with_it`,
  `a_peer_ack_clears_mls_behind`). A junk frame with no peer heard is no
  lag (`a_junk_frame_alone_online_is_not_mls_behind`); a quiet seat
  (`a_quiet_seat_with_an_unreadable_frame_is_not_mls_behind`) never
  fires and still shows only as `N new messages unreadable`. (d) A seat
  that decided a contest re-publishes the winning commit once per session
  on its own relays (the winner echo,
  `a_winner_crosses_to_a_seat_only_a_bridging_seat_reaches`), stamped
  with the frame that decided it, or with the time when the contest was
  decided off the inbox (drained on the next idle slice). A copy is a
  no-op wherever the winner merged, an older build handles it like a
  resend, and the contest rule is unchanged. A slot armed before a
  restart has no commit bytes, so a contest it wins is not echoed.
  (c) An own commit that never left races a later one. Coordinator C makes
  K_C at epoch N, persists, dies before any relay took it; the device gets
  a new link from seat S, which makes K_S at N. C reopens and re-offers
  K_C: with the lower digest every seat rewinds onto it (the second
  restore undone, the device locked out again); after two or more commits
  during the outage the others ignore K_C and C stays split. v0.1.1 had
  the same (its log re-offered the commit too). v0.1.3 keeps the re-offer;
  a shelf built for it was reverted (it touched states older builds wrote
  and could not replay a re-key of an earlier day). The digest still
  decides this race (stage 2 of `docs_archive/transport/rekey_binding_plan.md` is
  not built). The owed Welcome adds one case: C re-sends it only after its
  catch-up from n-m peers besides the restored seat, and drops it once the
  projection names the second device; any n-m of them include a signer of
  the second restore. With m=1 no reopen ever releases (the device then
  needs a new link).
- Pins: `mls::tests::the_evicted_leaf_cannot_speak_after_the_rekey` and
  the exporter-ring test (an old-epoch frame is refused after the merge),
  `mls::tests::a_merged_rekey_stays_listed_until_taken`,
  `net::restore_reset_tests` (`the_merge_resets_once_and_the_block_resets_nothing`,
  `a_first_contact_window_is_trusted_at_any_time`,
  `the_committers_ratchet_never_reaches_the_disk_before_its_reset`,
  `a_lost_rekey_report_is_drained_and_the_ratchet_persists_again`,
  `an_own_commit_is_logged_with_its_ratchet_in_one_write`,
  `an_own_commit_without_its_ratchet_is_not_called_durable`).

**2. A legacy window is left alone.** A window an older build wrote
(`proof` absent, `unknown`) is neither reset nor proven stale: nothing
the sender sends can prove it - a listing reveals only the publish
cursor, which every stall round rewinds. It gives a hint instead:
duplicates it drops from one seat at rising seqs are counted while
nothing of that seat was accepted this session; at 32 `dup_streak from=
first_seq= last_seq= count=` WARN, once; the first fresh frame ends it
(`dup_streak_cleared`); `status.seats[].dup_streak` carries the count. A
seat whose frames are accepted is not behind a stale window - or that
window was overtaken by the new device's seqs, which nothing can prove:
the hint is off then and `resync_seat` stays available. Accepting frames
does not promote the window: it stays `unknown`, and a resync of it
forgets the request/claim gates too (3).

**3. The operator resyncs.** `resync_seat { member }` (a seat tool, on the
wake skill's allowed side) skips by default (v0.1.8; `give_up` defaults
to true): what this node holds of the seat applies, its window starts
over (`accept_window_reset via=operator`) and the next frame is the
baseline; nothing is held, what lies below is lost (`inbound_gap_lost
via=operator`). While a re-fetch waits, the same call ends it (below).
Field 2026-12-04: re-fetches of two healthy, busy seats held all their
traffic, votes and blocks included, for hours and across a restart. The
GUI's seat table (Organization > Status) follows: the skip is the row's
first action, the re-fetch the second (inline only on a `dup_streak`
row); a row whose `inbound_held` entry names a `remedy` reads `messages
held here` with the skip beside it, and an `open` vote with `held` reads
`held here` in its pill.

`resync_seat { member, give_up: false }` re-fetches the history instead:
it empties that seat's window (`proof` `operator`). A `current`/`merge`
window is the same incarnation: its request/claim gates and its
newest-seen seq stay. An `unknown` window may describe another
incarnation: they go too. It is the heal for a legacy window that holds
the old device (`dup_streak`, `window_high_over_cap`), and the only one
that keeps the history once the new device's seqs passed the old `high`.
Both forms are refused for the own seat and a non-seat; while the history
is owed a second re-fetch answers so.

**A reset window owes the stream from its start.** An empty reset window
is history at seq 0: the frontier starts at 0, a later envelope waits
behind its missing predecessors, and the gap asks fetch them - however
long that takes, over a restart too: a stored window with `frontier` 0
that holds links, or that a reset made, starts at 0 again, not at its
`high` (since v0.2.3; v0.1.2 to v0.2.2 started at `high` and claimed the
missing start as accepted).

*A restart takes the debts over (v0.2.3).* At open every window that
names one - a reset proof nothing ended yet, or links above its frontier -
gets its hold back (`SenderHold::of_window`): `from_start`, and each
linked predecessor that never came as missing. So the order behind the
gap, the asks, the status row, `resync_seat` and a restore's settle go on
as before the restart. The re-fetch ends once (`proof` reads `current`
again), also when the operator ends it. A window that names no debt gets
no hold and nothing is asked about it, nor does the window of somebody who
is no seat; the open probe (§13) stays off. A re-fetch with `high` above
its frontier asks for the listing also without a link (an unowed frame
leaves none).
A frame the window already holds counts as received in this session from
its first arrival on, so a later one can prove an older sender's round -
without that, a start such a sender had lost was asked for without end.
Whether the sender answers wants is not stored, so such a hold starts as
if it did: repeats, which may be resends for other seats, prove a round
only after 3 unanswered listing asks and 60 s (§10(c)).
`resync_seat` with nothing accepted yet makes the next frame the baseline,
unless frames are still held (behind a decline the full D7 park refused):
those keep their hold and their order.

`status.inbound_held` shows the seat with `from_start`
(waiting for its history). No new rule drops it on a timer; two §10 rules
from v0.1.1 apply to it as to any hold and DO decide a loss by a fixed
time: a sender's resend round that passed (5 s grace, then the frontier
goes below the round's lowest seq: `inbound_gap_lost via=resend_passed`),
and a listed seq re-published three times without landing, each try
given 5 s (`via=resent_absent`). So a v0.1.0 sender ends the wait with
its next resend round, losing what lies below it; one with no unacked
tail never does. `resync_seat { member }` ends it in any state: below
what is held, else at the highest seq accepted, else the next frame is
the baseline (`inbound_gap_lost via=operator count=`; `count` in log
positions). Once it holds frames behind a frontier that stood still for 1800 s the
row carries `remedy: resync_seat`, and so does the stuck warning.

**A re-delivered chain frame acts only if it is current.** The newest
chain frame heard from that seat sets the comparison point (§32).
A dropped duplicate cannot move it. A `ChainRequest` (round, serve, divergence
clear, claim, seat head) and a `VoteRefused` (notice) act only for a frame
at that seq; an older one - a gap-filler after a restart included - is
applied to state as history. Since gap 26 (2026-11-27) the governance part
of the serve answers a peer's first request since the server's start or
the peer's return, then only a request whose top `known` sample sits below
the server's head with a claim not served before (`persistent_chain.md`);
a tombstone re-serves to one peer at most once per incarnation or return
(the recovery-announce reset clears the peer's mark, so a rejoiner gets
the verdicts again). A
merge reset starts it anew, an operator
resync of a legacy window too; one of a `current` window keeps it. After
a legacy `resync_seat` the seat's re-fetched history arrives ascending
with nothing seen yet, so its old catch-up requests each act once as they
pass: about one per 5 minutes of that device's history, serving at most
once per 30 s, ending with the first frame at its top - a one-off cost of
the operator action (next release: keep `served_at` on an operator resync
and bind `clear_divergence` there to `peer_on_branch`). A
`Committed` block's divergence mark keeps its rule - excused only by a
newer frame that showed the sender on this branch (`peer_on_branch`) -
which an operator resync keeps too.

**Stances** are ordered per card and member by (stamp, wire seq): the
kept own-log event carries the wire seq in `prev_seq` (it is never
published), so the replay rebuilds the marks; an equal pair is the same
frame. A re-delivered old decline never joins a newer one into a
rejection, an old approval never clears a newer decline. Arrival order
between DIFFERENT members still decides a rejection (a decline tips the
card when it lands) - unchanged.

**The sender side.**
- **Ack-ahead guard** (`apply_group_ack`). A sheet whose `high` for us lies
  beyond our log (the tail read from that seq is empty - only the tail is
  read; a failed read decides nothing, §22) proves nothing: once per episode the peer's floor falls to 0 with
  `ack_seen`, `ack_ahead from= window_high= own_high=` WARN, and the stall
  rounds re-offer the log. After 8 such rounds (`RESEND_GIVEUP_ROUNDS`,
  the `send_failed` count) the peer is no longer re-offered to; its tail
  stays owed. Only a sheet BELOW the high that opened the episode ends it
  (the peer reset its window): one at or above it may be that stale
  window, overtaken once this log grew past it - acking from it would mark
  frames the peer never had. Meanwhile that peer's floor stays at 0, which
  holds compaction for it until the F4b ack-progress grace releases it
  (`log_compaction.md`); what the peer lacks is then compacted and a later
  resync cannot bring it back. The honest case: a
  seat that imported an export older than its last run reuses seqs its
  peers hold - known limit; restore the seat with a recovery link instead.
- **Regression rewind.** Every sheet carries its writer's clock in
  milliseconds (`GroupAck.at`, additive; an older build writes none and
  never triggers a rewind). This orders ONE peer's sheets by that peer's
  own clock - not a comparison across clocks. The cursor keeps the `high`
  and the stamp of the sheet that last moved the floor (`ack_high`,
  `ack_at`); a sheet stamped later whose `high` is below that `high` no
  longer holds what was acked: the floor falls to what it proves
  (recomputed from `high - 1025`, the last aged-out seq), never below the
  log (`compacted=` counts dropped positions once), `ack_regressed from=
  reported= floor= compacted=` WARN once per episode. A peer whose clock
  once jumped far ahead pins `ack_at`; its rewinds stay off until real time
  passes it (the safe direction). A rewind publishes nothing itself: the
  rounds stay inside the hourly budget (12 plus one heal round).

**Receiver dedup of re-delivered frames**: chat by `MessageId`;
`ChatReacted` with an `op` as an idempotent set/unset; `ChatDeleted`,
`FileRemoved` terminal; `ChatRead` by id; `Proposed` by id; `Committed` by
height; `FileWanted`/`FileServed`/`FileRequested` soft state; stances as
above. A legacy reaction without `op` toggles; no current build sends one.
A chat message older than the retention that a full replay re-lands is
hidden by the read filter and dropped again by the next compaction.

**What heals what**, the restored seat's build × the build of a seat that
kept its old window:

| restored seat \ old-window seat | v0.1.0 / v0.1.1 | v0.1.2 |
|---|---|---|
| v0.1.0 | nothing; frames above the old `high` pass | `resync_seat` (skip); the re-fetch (`give_up: false`) gets no answer: its next resend round, or a second call, ends the wait (what it does not re-offer stays lost) |
| v0.1.1 | nothing; frames above the old `high` pass | `resync_seat` (skip), or the re-fetch: the history comes by listings and named wants (about 6 frames/s) |
| v0.1.2 | refuses the stale acks, re-offers 8 rounds, then waits; frames above the old `high` pass | `resync_seat` (skip), or the re-fetch: gap asks plus the sender's rewind on the lower sheet |

A window lost to a v0.1.2 merge cannot occur (1).

**Fixed times left in this path**: the accept-window save (5 s), the ack
debounce (3 s) and the live ratchet persist (10 s) are persistence
cadences; the gap asks (after 2 s, every 10 s) and the 60 s order bound
are §10's (order only); the resend ladder (10..600 s) and its hourly
budget are §4.4's. Two pre-existing §10 rules decide a loss by a fixed
time: the 5 s grace after a passed resend round and the 5 s per listed
re-publication (above). None decides a reset or an episode.

**Development nodes.** `RestoreProof` values and the `stances` shape
changed between untagged commits; decoding is tolerant - an unknown
`proof` reads as `unknown`, a `stances` of another shape as empty - so a
workspace never fails to open over them.

Pins: `net::restore_reset_tests`, `chain::stance_order_tests`,
`mls::tests::a_merged_rekey_stays_listed_until_taken`,
`tests::a_development_builds_window_and_card_still_decode` (molt-core),
`group_runtime::tests::{a_sheet_acking_above_the_own_log_is_refused_and_rewinds_the_peer,
a_frozen_stale_sheet_does_not_end_the_episode_once_the_log_passes_it,
an_ack_ahead_episode_reads_the_tail_only_and_stops_after_the_give_up_rounds,
a_newer_sheet_below_the_floor_rewinds_once_per_episode,
a_late_older_or_unstamped_sheet_does_not_rewind,
a_rewind_below_the_compacted_log_counts_what_is_gone,
a_rewind_reads_the_last_explicit_bit_as_unacked}`,
`group_ack::tests::the_stamp_is_additive_both_ways`,
`crates/molt-engine/tests/nostr_recovery.rs`
(`a_seat_that_kept_its_old_window_hears_the_restored_seat_after_a_resync`,
`a_coordinator_killed_right_after_its_rekey_reopens_at_the_new_epoch`,
`a_coordinator_killed_before_its_rekey_went_out_publishes_it_at_the_reopen`),
`crates/molt-engine/tests/nostr_delivery_guarantee.rs`
(`a_receiver_whose_window_regressed_gets_the_tail_again_and_applies_it_once`).

## 12. A clean close publishes what was recorded (v0.1.3, bounded in v0.1.4)

Field, v0.1.3: not one clean close in two days. The close waited for the
round in flight, which never checked the stop, over a backlog of ~5,800
own envelopes at 60-100 a minute; every forced stop then threw the round's
progress away (the cursor was saved at the round's end only), so the next
start re-published the same backlog. v0.1.4 bounds both.

Measured on v0.1.1 and v0.1.2: five `chat_send` answered `ok`, SIGTERM
under a millisecond later - the other seat held one or two until the
stopped seat's next start. The outbox was parked on its wakeup when the
stop came, and the stop won.

**Rule.** A clean close (`CloseWorkspace`, a workspace switch, founding
or joining another republic while one is open, the service's
SIGTERM/SIGINT - all run `persist_net_crypto_on_close`) waits for the
log's sync, 5 s at most (§31: a read shows only what is on disk), and closes
the group runtime with `GroupHandle::close`: the engine blocks in it, so
it accepts nothing meanwhile. A round in flight ends after the envelope
it is publishing (the stop is checked before every envelope). Then the
outbox offers the own envelopes that no round ever offered - above
`GroupCursor.offered`, the highest seq ever published, which a rewind
never lowers - at most `CLOSE_FIRST_OFFERS_MAX` (64) of them, each to
every relay ONCE, ending at the first one no relay took. A resend round's
remainder (rewound, below `offered`) is not re-offered at the close; it
and anything past the bound are owed from the saved cursor at the next
start. The cursor is saved before every stop and every
`CURSOR_SAVE_EVERY` (32) envelopes of a round, so a hard kill re-offers
at most that many. The gap answers stop at their next turn. Then the ratchet snapshot is taken, so it covers every frame the
pass sealed. `outbox=closed sent= left= [held_at= error=]`. The pass calls
nothing back into the engine, and every sink call of the outbox gives way
to the stop - a blocked engine answers nothing.

**No clock decides the drain.** What bounds it is the transport's
per-publish bounds (`[transport.nostr] connect_timeout_secs` 60,
`publish_timeout_secs` 30): a relay costs at most a dial plus one OK
round-trip, re-asked on a transient refusal only inside that publish
bound - about connect + 2 x publish (120 s by default) - and the relays
are asked concurrently. Every relay unreachable: the first envelope
fails within that bound and the pass ends. One relay accepting while
another hangs: each envelope waits the accepting relay plus the 2 s
grace until the hung one trips its breaker. After a stop by signal, a
second SIGTERM/SIGINT ends the process at once (`stop=forced`, exit 1, no
durable close); a run that ended otherwise (the window closed, stdio
closed) keeps its close. SIGKILL always ends it. Past the close the
process waits at most 5 s for blocking work still running, such as the
read on an open stdin. The service unit's
`TimeoutStopSec` (180) lies above the farewells' 15 s plus one attempt.
The close shows no progress meanwhile, and MCP requests wait for it.

**Not drained.** A withdrawal (`withdraw()`, a relay left the dialable
set) closes the channel: the pass publishes nothing. A relay the dial gate
refuses (`Withdrawn`) counts as refused: the pass never waits for consent. A plain drop or
`shutdown()` (eviction, the parked-re-key seam, a context reset) stops
at once as before. A hard kill is unchanged - the at-least-once resend
covers it. A current-thread runtime (unit tests) cannot block in place
and drops the handle instead.

Pins: `group_runtime::tests::{a_close_mid_backlog_returns_after_the_bounded_tail_and_the_restart_republishes_nothing,
the_cursor_on_disk_trails_a_running_round_by_at_most_the_save_interval,
the_close_offers_only_what_was_never_offered, the_close_offers_at_most_its_bound,
a_clean_close_publishes_the_tail_the_outbox_never_read,
a_publish_in_flight_at_the_close_is_finished_and_the_pass_sends_the_rest,
a_plain_shutdown_takes_no_final_pass}`; bounds (they hold without the
pass too): `a_withdrawn_close_publishes_nothing`,
`a_gate_withdrawn_relay_ends_the_close_at_once`,
`an_unanswering_relay_holds_the_close_for_one_attempt_only`;
`crates/molt-engine/tests/nostr_clean_stop.rs`,
`crates/molt-app/tests/service.rs` (`a_second_sigterm_ends_a_waiting_close`).

## 13. A tail read before a restart (v0.1.3)

Field shape (a long history): a seat holds a sender's stream behind a gap
while more than a window (1024) of newer envelopes arrives. Those above
`frontier + 1024` are decrypted and held, never accepted - the ack sheet
reports only accepted seqs, so the sender keeps them owed. A restart loses
the hold; the relay copies no longer open (their MLS generations were
consumed), so nothing above the frontier is visible and the seat asks
nothing, while the sender's hourly budget for blind rounds may be spent.
Result: a seat many envelopes short with every surface green.

**v0.1.3 ships the visibility; the open probe is built and switched off**
(`OPEN_PROBE = false`). With it off, gap handling is v0.1.2's, plus the
visibility and the two fixes below.

- **Visible.** `status.behind` and `net_health` (`behind: <seat>`) name a
  sender this seat is short on: held content or an owed gap older than
  10 s (a declined, parked seq is not owed). A sender whose spent budget
  holds a tail reports it in its own field: `status.resend_held` (the owed
  seats) and `resend_held_since`, and in `net_health` as `resend budget
  spent, owed: <seats>`; a granted round, a settled floor, a tail acked
  while held (v0.1.6: before, this one left the note standing) or a
  runtime rebuild clears it. It is not a send failure and never counts
  toward the locked-out verdict. The log has one line per edge:
  `outbox=resend_held floor= owed=` (WARN) when the hold begins,
  `outbox=resend_held_cleared via=round|heal_round|acked` when it ends;
  before v0.1.6 it warned on every stall tick, every 10 s while the floor
  moved (each move resets the ladder). Pin:
  `group_runtime::tests::a_spent_hold_logs_its_edges_only_and_clears_when_the_tail_is_acked`.
- **A `gone` only for what was read** (H1, in v0.1.2 too: a silent
  permanent loss). A sender answering a named ask reads one window below
  the highest seq named; it answered `gone` for every named seq under that
  read, and the asker settled them and walked its frontier past them. Now
  the sender answers only for seqs inside its read; the asker names only
  seqs inside `(frontier, cap]` and ignores a `gone` outside that span. The
  asker's bound alone protects a new seat against a v0.1.2 sender: every
  seq still missing lies above the frontier and every ask below `frontier +
  1024`, so the union of what is pending at the sender never spans more
  than its read.
- **Ask timestamps** move only when the listing ask was published.

**The probe** (built, tested with the switch forced on by a test seam):
after the first replay of a session, a seat asks every sender it holds
history with for the listing of `(frontier, frontier + 1024]`, page by
page, until a short page or an empty "nothing above" listing (`through ==
after`, which this build sends and reads; a v0.1.1/v0.1.2 receiver drops
it). An unanswered ask is judged when the next is due; a sender known to
answer listings is asked again on 10 s doubling to 600 s; one not known
gets one ask. With the probe on, listed seqs are exempt from the 60 s
order bound (never a parked one) - one settled at the bound before a page
listed it is owed again - and a listing or a full page not yet
followed by a short one shows as behind (a full page arms the probe, also
one answering an ask sent before the probe armed). A want or a listing is never
charged to the hourly budget (its own bound: 64 frames per asker per 10 s,
384 per minute, one listing per asker per 5 s).

Why it is off: (1) the fallback exemption holds a stream without bound
when a listed seq is never delivered - a sender that answered and then
went offline keeps its stream held for as long as it is gone; (2) the
three-tries give-up (`LISTED_TRIES`), unreachable in v0.1.2, becomes
reachable through the exemption and gives seqs up as lost; (3) a parked
seq held its sender's stream (fixed, `|| refused`, kept for its return).

**v0.1.4, before it is switched on:** a bound for the exemption tied to the
sender being heard (a sender silent for the order bound releases the
order, as today); `probe_more` (a full page shows as behind) only for
senders known to send the empty listing; a field run over real relays and
Tor. Also: a sender before v0.1.1 answers no listing; the held frames are
memory-only, so a restart fetches them a second time; a sheet field
carrying the sender's log end (additive) would show the gap without a
probe.

**A named seq above a full queue (v0.1.5).** The sender keeps one queue
of at most 64 named seqs per asker. The asker names, per 1 s tick, up to
64 of its lowest missing seqs not named in the last 10 s, never above
`frontier + 1024`. A seq settled for order is not named again; with the
probe on, a page that lists it makes it owed again. So a long tail
arrives as ascending wants. The queue kept the lowest 64, so while more
than 64 lower seqs were outstanding a higher named one was dropped on
every ask (2026-11-29: one seq asked six times, never served, settled at
the order bound). Rule: the queue keeps the lowest 63 named seqs plus one
reserved slot for the lowest seq of the newest want that those 63 leave
out; a turn serves the reserved seq first, then the lowest. Lowest first
moves the asker's frontier fastest (serving the newest want first cut it
from 58 to 16 seqs at 60 s for 200 missing at 1 s a frame); the reserve
costs it at most one frame per turn. The lowest seq the newest want
leaves out is served the next turn; each later want that leaves one out
takes the slot, and a seq inside a chunk of lower ones waits for them -
it may settle at the order bound, then the resend round brings it. A
reserved seq beyond one window above the turn's lowest is read on its
own, so the lowest keep their read. A want that lands while its asker's
turn is out takes the slot when the turn requeues its remainder: its
lowest seq above the remainder is reserved, the rest of it is asked
again (v0.1.11; before, it queued behind the remainder and a spent window
dropped it with the whole entry,
`group_runtime::tests::a_want_landing_during_a_turn_is_reserved_on_requeue`). Budgets
(64 frames per asker per 10 s, 384 per minute, the 60 s per-seq refusal)
and the wire are unchanged. With the probe off, a seq the order bound
settled is not named again but stays owed: the frontier never passes it,
so the ack sheet never claims it; what the sender's queue still holds
serves it, else the resend round from the acked floor - a delay of up to
the round ladder (10..600 s, 12 rounds per hour), not a loss.

Pins: `net::delivery_tests`
(`the_switch_off_keeps_v0_1_2_gap_timing_and_a_parked_seq_never_holds`,
`a_gone_outside_the_asked_window_is_ignored`,
`a_rebuild_drops_the_held_resend_note`,
`a_held_resend_is_its_own_note_and_never_a_lockout`,
`a_lying_or_stale_listing_changes_nothing`,
`a_hole_settled_before_its_page_is_owed_again_when_listed`),
`net::delivery::probe_tests` (`a_named_ask_stays_inside_the_cap`,
`a_full_page_before_the_probe_armed_stays_behind_once_delivered` and the
probe's own), `group_runtime::tests::{a_seq_below_the_read_window_is_never_answered_gone,
a_spent_budget_names_the_peers_owed_the_tail,
a_named_seq_above_a_full_queue_is_served_inside_the_budget,
a_long_tail_moves_the_frontier_as_lowest_first_does,
a_seq_named_above_a_full_queue_is_served_within_bounded_turns,
a_reserved_seq_far_above_the_lowest_is_read_on_its_own}`,
`crates/molt-engine/tests/nostr_settled_gap.rs` (the probe-off settle
path: a settled seq still arrives),
`gap::tests::a_gap_want_is_bounded_and_never_names_seq_zero` (the empty
listing); with the probe forced on: `nostr_inbound_gap.rs`
(`a_restart_that_lost_a_far_ahead_hold_shows_it_is_behind_and_fetches_the_tail`,
`a_lost_probe_ask_is_asked_again`,
`two_seats_probing_one_sender_both_get_the_tail`), `nostr_open_probe.rs`.

## 14. Which seat the tail waits for; the sender keepalive (v0.1.5)

Field 2026-11-29: one seat's floor stood still for ~18 h over 80 re-offer
rounds, and the give-up warning named every member, so the stuck one was
not visible. The outbox now reports each peer's acked floor
(`status.seats[].acked_floor`; absent = never acked, the plain-cursor
peer of §4.8). Blame follows each seat's OWN floor, not the group's: at
every re-offer round a seat that is heard and still owed the tail counts
one more round if its floor stands where it stood at the last round; a
moved floor, silence, a paid-off tail or a lockout start the count over.
After 3 such rounds the seat is marked (`pins_floor`), after 8
(`RESEND_GIVEUP_ROUNDS`) `send_failed` (`not acknowledging deliveries -
still resending`) names it; both clear the moment its floor moves. So a
silent seat holding the group floor for days never gets a healthy seat
blamed for the moments it is owed a fresh message, and a returning seat
working through its backlog is not marked. The `send_ok` that clears the
warning also lifts the unreachable pin `send_failed` set. A seat that
never acked is never named. In the channel verdict a named seat reads
`<seat>: <reason>`; the broadcast outbox's own stall (`send_failed` on the
own seat) reads as the bare reason and logs `outbox keeps failing
channel=group` (v0.1.11; it used to log the own seat as a failing member
and drop the peer's name from the verdict,
`net::presence_tests::a_stuck_outbox_names_the_channel_and_a_stuck_peer_its_seat`).
Pins:
`group_runtime::tests::{a_seat_pins_only_while_its_own_floor_stands_heard_and_owed,
the_give_up_warning_names_only_the_seat_that_pins_the_floor,
a_silent_seat_is_not_blamed_for_the_floor,
a_healthy_seat_is_never_blamed_beside_a_silent_one,
a_returning_seat_with_a_moving_floor_is_not_marked,
seats_that_never_ack_are_never_named}`,
`net::seat_report_tests::{status_shows_each_seats_acked_floor_and_the_seat_that_pins_it,
send_ok_lifts_the_pin_send_failed_set}`.

**Sender keepalive (v0.1.5).** Once `KEEPALIVE_SPAN` (384, 3/8 of the
window) log positions passed since a seat's last own ackable envelope,
the next record appends `ChainRequest { from_height: u64::MAX, known: []
}`, so a receiver on v0.1.1-v0.1.3 (v0.1.0 has no cap) - which holds
anything above `frontier + 1024` even when chained - never sees two of
its envelopes further apart than the window, not even around one lost
keepalive plus the envelope in flight. Per receiving build:

| build | what the keepalive does there |
|---|---|
| v0.1.0, v0.1.1 | accepted, acked, beyond its head with no sample: not served; two INFO lines |
| v0.1.2, v0.1.3 | the same, plus `request_seq` advances and the server-side heal loop for the sender is dropped |
| v0.1.4 | accepted, acked; the gap-26 rule finds no claim and serves the open votes ONCE per sender per session (DEBUG), never again until close or `forget_peer_claim` |
| v0.1.5 | dropped right after the accept point: no serve, no claim, no finality report |

So the only positions it adds to another log are v0.1.4's one serve per
sender and session: keepalives do not cascade, and a seat that is behind
(catching up) may send them too. Two LOW side effects on older builds:
on v0.1.2-v0.1.4 each keepalive drops that seat's heal loop for the
sender, so it never raises "heal stuck" about a v0.1.5 seat; on v0.1.2+
a real request with a lower seq arriving after a keepalive is dropped as
stale (the next retry gets through). From v0.1.7 the keepalive is no
chain frame (`persistent_chain.md` §7.2): it never makes a real request
stale. A quiet log sends none, a stopped or
locked-out seat none, and the keepalive never sends another from inside
its own record (a guard, not only the raised `last_own_ackable`). The
open records its own catch-up request (`request_catchup_on_open`), so
`last_own_ackable` is set at once even when compaction removed the last
own envelope; a restored device is first contact for its peers. Pins:
`net::keepalive_tests` (the span's margin is a compile-time assertion;
the gap, a quiet log, a stopped seat, three seats bounded and settling
under a worst-case echo,
`a_keepalive_is_accepted_and_inert_at_a_peer_ahead_and_a_level_one`,
`a_keepalive_never_recurses_into_another`, and an older receiver's cap
emulated by the `legacy_cap` seam).

## 15. The reopen tail (v0.1.6, gap 10)

A seat hard-killed in a burst can come back short a TAIL: frames its
persisted ratchet already consumed but its engine never accepted. Nothing
above them arrives, so nothing shows a gap. What exposes it: the reopen
records its own catch-up request, and a live sender answers it with a
report, an own envelope chained on its last one (`prev_seq`); the missing
predecessor is then asked for by name (measured: a pure tail of one frame
in 3.6 s). A reopen mid-burst also has open gaps whose listings name the
tail. Otherwise the sender's beacon (300 s) or its resend round brings it.

A log end on the claim sheet (`GroupAck.end`, a receiver below it asking
for the listing) was built for v0.1.6, measured unnecessary end to end -
every tail here arrived with it switched off - and removed before
release; the sheet's bytes are those of v0.1.5.

**A long tail.** A listed seq the 60 s order bound releases holds nothing
behind it but stays owed and named (`released`); a seq the bound settled
before a page listed it is owed again the same way. The frontier waits
for both; it never passes a seq as lost while its sender still holds it.
A released seq is named on a growing interval (10 s doubling to 600 s,
so an offline sender draws a handful of asks, not one per seat every
10 s) and is exempt from the `LISTED_TRIES` give-up: resends that a slow
relay delivers late do not make it lost. Only the sender's `gone`, or the
resend-round rule for a sender that answers nothing (§10(c)), passes it.
Measured 2026-11-30 on a local relay, two seats sharing one
sender's budget, every frame only by ask: 500 frames each in 131 s; 1,000
each (2,000 frames) in 309 s, no resend round. The rate is the sender's
budget: 64 frames per asker per 10 s, 384 per minute in all.

`behind` stays shown for the whole owed episode, not per gap: from the
first seq above the frontier that is not here (missing, released, held,
or the unaccepted prev of an accepted envelope) until the frontier is
level, once it is 10 s old. Between two pages no listed seq is missing
and the top of the tail, arriving by name, names a fresh predecessor;
gap ages alone cleared `behind` there for 10 s with the tail still owed
(2026-11-30, 2 of 3 runs of the ask-only test). Pin:
`net::delivery::tests::behind_holds_between_pages_while_the_tail_is_owed`.

**The open probe stays off.** A reopened seat records its catch-up
request and every live sender answers it with a report chained on its
last own envelope, which exposes a tail the probe would find; what only
the probe adds is a sender that answers nothing, whose own rounds bring
it anyway. Against that it keeps two of §13's three defects:
listed seqs are exempt from the 60 s order bound (a sender that answered
and went offline holds its stream as long as it is gone), and the exemption
makes `LISTED_TRIES` reachable (a seq resent three times without landing is
given up and the frontier passes it). The v0.1.4 conditions (a bound tied
to the sender being heard, a field run) are not built. The engine suite
with the switch on (2026-11-30): 2,066 passed, 5 failed, every failure a
pin of the switch-off behaviour (`the_switch_off_keeps_v0_1_2_gap_timing...`,
`a_hole_settled_before_its_page_is_owed_again_when_listed`,
`a_full_page_before_the_probe_armed_stays_behind_once_delivered`,
`nostr_settled_gap.rs`); none reaches the two defects, which no test covers.

Pins: `net::delivery::tests::{a_listed_seq_released_by_the_order_bound_is_still_asked,
a_seq_settled_before_its_page_is_asked_when_listed,
a_released_seq_of_an_offline_sender_is_asked_less_often_and_kept,
a_released_seq_resent_into_a_slow_relay_is_never_given_up}`,
`nostr_inbound_gap.rs::two_seats_fetch_a_tail_only_the_ask_brings_with_the_probe_off`
(red without `released`: 115 chats never arrived), and the keystone
`crates/molt-engine/tests/nostr_reopen_tail.rs` (a seat hard-killed in a
2,000-chat burst while reading chat, its last frame spent and never
accepted, holds all of them once; the sender's beacon held, its round
pinned at 600 s and never run; red without §16).

## 16. Own sender generations are reserved before use (v0.1.6)

The live ratchet is persisted debounced (`MLS_PERSIST_SECS`, 10 s). A
hard kill therefore restored a ratchet that had already used the
generations sent after the last persist, and the reopened seat used them
again: every peer dropped those frames as spent (`stale group frame
reason="generation already spent"`) until the seat's generation passed
them. Measured before this section: a seat that read chat (one receipt
per read) during a 2,000-chat burst had every ask dropped for more than
4 min after the reopen.

**Rule.** No own sender generation is used twice, whatever the stop,
within two bounds stated below: a skip is capped at `OWN_SKIP_MAX`, and
the first open after the upgrade from v0.1.5 skips a fixed span.

- **Counter.** OpenMLS 0.8.1 does not expose the own generation
  (`RatchetSecret::generation` and `SecretTree::secret_for_encryption` are
  `pub(crate)`, `tree/sender_ratchet.rs:113,119`, `tree/secret_tree.rs:354`),
  and the ratchet secret is HKDF-chained, so stored state is never edited.
  `MlsMember` counts its own successful encrypts per epoch (`OwnSends`).
  The counter trails the v5 snapshot blob (bincode 1 reads ignore trailing
  bytes, so v0.1.3..v0.1.5 restore it unchanged); a blob without it reads
  as 0, which undercounts by a constant within the epoch - safe, see below.
  A contest rewind swaps the counter with the prior-state snapshot and
  makes the epoch align again: the winning branch may carry sends of an
  earlier session under the same epoch number.
- **Reservation.** `TransportState.own_marks` holds, per epoch (4 kept:
  the sender's current one, then the newest), a mark no own generation at
  or above has been used.
  Before the generation equal to the mark is used, the next block
  (`OWN_RESERVE_BLOCK` = 256) is written through the engine's own synced
  writer message (`ReserveOwn`, not the supervisor's allow-list) and the
  send waits for it; a refused write refuses the send (`MlsError::Reserve`,
  one `own_generation_unreserved` warning per refusal episode). The outbox
  then holds its cursor at that envelope and retries on the held-frame
  timer, the close leaves it owed from the cursor; a claim sheet or control
  frame is dropped silently (the next one supersedes it), and a gap answer
  re-publishes nothing, so its asker asks again.
  The clean close writes the marks in the same step as the snapshot
  (`persist_close_crypto_blocking`): the exact position where this session
  moved up to the epoch's mark, else the higher of the mark and the
  position (a session that sent nothing after a hard kill must not lower
  the killed session's mark). A clean reopen after a session that sent
  skips nothing. The loopback test runtime's close keeps the marks, so its
  clean reopen skips up to one block.
- **Skip.** The first own send of a session in an epoch first moves the
  ratchet up to that epoch's mark by `create_message` with an empty payload
  whose ciphertext is dropped (no API advances it otherwise). It runs under
  the same lock as every encrypt, so no frame leaves below the mark. A
  restored snapshot an epoch behind skips when it merges back into the
  epoch the mark names. A blob of an older build (no counter) with no mark
  for its epoch skips `OWN_LEGACY_SKIP` (4,096) once: more than v0.1.5 sends
  between two ratchet persists. A skip above `OWN_SKIP_MAX` (8,192) is cut
  to it with one `own_generation_skip_capped` warning and the send goes on:
  a mark that far above the restored position is damage, and stalling the
  seat would be worse than the reuse it may leave. Burnt generations do not raise the mark; only real
  sends do, so a crash loop without sends never walks the receivers'
  forward window. Like any send, the skip is refused while a proposal is
  pending (`create_message`, `application.rs:27`); this build stores none
  between commits.
- **Why an undercount is safe.** Within an epoch the counter and the real
  generation move together, so they differ by a constant `d >= 0`. Every
  generation used before the stop is below `mark + d`; after the skip the
  real generation is `mark + d`.
- **Handshake.** Commits go out as PrivateMessage under the handshake
  ratchet (`PURE_CIPHERTEXT_WIRE_FORMAT_POLICY` is the default,
  `group/mls_group/config.rs:421-424`), but an own commit is logged with the
  ratchet that made it in one synced writer step (`append_with_mls_blocking`)
  before the outbox can read it, and the epoch then moves on, so a
  handshake generation is never used twice.

**Receivers.** A skip is at most the sends after the last persist plus
one block, and never above 8,192. Every group since v0.1.3 is configured with an out-of-order
tolerance of 5,000 and a forward distance of 100,000 (`ratchet_window`,
`mls.rs:75` at v0.1.3..v0.1.5): a jump is decrypted at once; the
receiver derives the skipped generations and keeps their key and nonce
(about 30 bytes each) until 5,000 are held (`DecryptionRatchet`,
`tree/sender_ratchet.rs:233-254`). No older build sees anything but the
jump.

**Cost.** A skip is one `create_message` per generation (an Ed25519
signature and an AEAD seal), measured 2026-11-30 over 512 generations:
29 ms in a release build (about 15 ms per block), 287 ms in a debug
build. A reservation is one synced `transport.state` write per 256 own
sends.

**Residuals.** A crash loop with one undelivered send per session raises
the mark a block per restart: about 390 restarts in one epoch reach the
receivers' 100,000 forward limit. `ReserveOwn` rewrites and fsyncs the
whole `transport.state` once per 256 own sends while the MLS lock is
held, so inbound decrypts wait for that write.

Pins: `mls::tests::{a_hard_kill_never_reuses_an_own_generation,
a_close_without_sends_keeps_the_mark_of_a_killed_session,
a_rewind_after_a_reopen_aligns_the_winning_branch_again,
a_legacy_blob_skips_once_past_what_the_older_build_may_have_used,
a_skip_beyond_the_cap_is_capped_and_the_send_goes_on,
the_close_keeps_the_newest_marks_only,
a_clean_close_reopens_without_a_jump, a_refused_reservation_refuses_the_send,
the_own_counter_trails_the_v5_snapshot}`,
`tests::{own_generation_marks_rise_and_the_close_writes_them_exactly,
own_generation_marks_keep_the_newest_epochs}` (molt-storage), and the
keystone `nostr_reopen_tail.rs` with receipts on.

## 17. A frame part of the pool refused for its size (v0.1.6)

The guarantee's "published" stays one accepting relay: a frame a relay
refused for its size while another took it is delivered to every peer
that reads the taker, and the ack floor proves the rest. What a seat that
reads only the refusing relay misses is now visible on the sender: each
relay's learned cap, the partial frames, and a warning on a proposal
larger than a known cap (`relay_pool.md` §5.3). Nothing re-offers such a
frame on another path; a pool that holds only small-cap relays for some
seat stays the operator's call.

## 18. Fresh frames first (v0.1.6)

Field 2026-11-29 (counts only): a seat's acked floor stood ~18 h while its
cursor grew ~2,400 positions, 80 re-offer rounds. Each round rewound the
cursor to the floor and walked the whole tail in log order; a frame
recorded meanwhile went out after it - a whole walk late, and with the
stall clock's deadline already due, the `select!` could start the next
round first (measured: 370 re-offers before one fresh frame).

**Rule.** The cursor pair already holds two cursors: `offered`, which a
rewind never lowers, is the fresh cursor, and `log_seq` is the re-offer
cursor. A pass whose `log_seq` equals `offered` is unchanged (log order).
A rewound pass (`publish_pass`, `group_runtime.rs:1707`) walks the
re-offers `(log_seq, offered]` in log order, and before each own re-offer
publishes up to `FRESH_RUN_MAX` (32) own envelopes above `offered`
(`Fresh::run`), reading what the log gained whenever the wakeup moved;
each raises `offered` (saved every 32 and at the end of a run). A fresh
frame waits for at most the one re-offer in flight, and any stream of
fresh frames leaves the tail at least one re-offer per 33 publishes.

**The bound, for older receivers only.** A fresh envelope goes ahead
only while its seq is at most `FRESH_AHEAD_MAX` (640, 5/8 of the window)
above the lowest acked floor among the peers NOT known to run v0.1.6 or
later (`fresh_bound`; a peer that never acked counts at 0, so fresh-first
stays off while one with an unknown build has never acked - the choice
that cannot hurt it). Further up it goes after the tail in the same pass
(before: after the walk, and often after the next round too). The engine
hands the runtime the seats whose declared build is v0.1.6 or later
(`OutboxReach.fresh_safe`, from `status.seats[].build`, updated as each
declaration arrives; builds are runtime-only, so a seat not heard since
the open counts as unknown). With every seat on v0.1.6 or later,
fresh-first is unconditional.

**Why the distance bound.** Without it a seat missing a long tail lost
chats for good (measured: 15 of a 1,500-chat tail in 3 of 3 runs, 0 in 3
tail-first runs). Its window accepted the order-free `ChainRequest` the
reopen records, once that request lay within `frontier + 1024`; the
fresh chats chained on it then passed the cap, and once the 60 s order
bound released them `high` stood more than 1024 above the hole. The
window reads every seq below `high - 1024` as accepted, so the hole was
dropped as a duplicate when the walk brought it, and the claim sheet
acked it (`window_high` 1520 at an acked floor of 497). A bound on the
walk's position (384 above the next re-offer) cured it only while the
receiver kept pace: under a full test suite's load the same run lost
chats again. The trap is the receiver's and older than this rule: v0.1.6
receivers close it (§20); v0.1.4 and v0.1.5 receivers keep it, and only
the sender can keep them out of it. Such a receiver's frontier is at
least its acked floor as the sender last read it, so a fresh frame at
most 640 above that floor stays below its cap. The slack is honest only
while the stored floor is not ahead of the real frontier: after a hard
kill the receiver's window is restored from its last save (every 5 s,
`ACCEPT_SAVE_SECS`), and the sender keeps the floor it read before. The
384 positions between 640 and the cap absorb a regression of up to 384
log positions; a sender that recorded more than that in the receiver's
last 5 s before the kill can still lift its `high` past a hole until its
first sheet after the reopen lowers the floor (`rewind_regressed`).
When the tail is through, `log_seq` jumps to the fresh mark and the rest
goes in log order. A fresh publish that fails is not reported in the run:
the run stops for this pass, the tail is still walked, and the envelope is
published again after it, where the hold and its report happen as before
(a frame refused for good does not keep the tail from going out). No wire
change, no new field; the trickle's busy flag is up only while fresh
frames go out. A pass that consumed a wakeup and then holds marks it
again, so what it queued is not left to the stall clock. The close (§12)
stops first offers at a refused reservation as it does at a held frame:
a later first offer must not raise `offered` over it, now that `offered`
bounds the gap answers. The jump needs the tail read to its end: a read
that fails (§22) or stops below `offered` moves nothing
(`outbox=read_empty`) and is retried on the held-frame timer without a
round. A round does
not re-offer what it first offered itself: the outbox keeps the `offered`
mark the round began at (in memory, reset by a granted round and by a
walked pass), and a pass after a held one skips the tail above it. A
spent hold is not ended by a quiet round or a shutdown: with the owed
peers unreachable the tail is still held, and the engine keeps showing it.

**Gap answers are bounded by `offered`** (`gap_loop`, `:871`, was
`log_seq`): a named seq above the rewound cursor but offered before was
neither served nor answered (`servable = s <= cursor`, `:910`) until the
walk reached it, and a listing stopped at the cursor (`:875`). A seq above
`offered` stays the outbox's.

**Design answers.**

1. *Receivers.* A fresh frame above a hole is what a lagging receiver
   already sees between rounds (every frame recorded after the tail was
   missed): order-free kinds apply at once, chat and stances wait for the
   hole (`delivery.rs:811`) and the re-offers behind it fill it in the
   same pass, buffered frames apply bottom-up as the frontier rises. If
   the rest of the walk takes longer than the 60 s order bound
   (`GAP_FALLBACK_SECS`), such a chat is released before older ones - the
   same as between rounds today, so not new. A receiver that has the tail
   applies the fresh frame at once (its `prev_seq` is accepted). Gap asks
   the hole may draw are answered from the walk's range now (3.); counts
   under **Measured**. v0.1.3..v0.1.5 (`git show <tag>:crates/molt-engine/src/net/delivery.rs`)
   all buffer frames above a hole or above `frontier + 1024`
   (`HOLD_BYTES_MAX`, 64 MiB) and apply them as the frontier rises; the
   pre-v0.1.4 cap holds a fresh frame far above the frontier until the
   walk moves it, which happens in the same pass. Their round detection
   (§10 (c): a second arrival above the frontier, then the lowest
   re-offered seq) sees fresh frames as first arrivals and the re-offers
   still ascending from the floor. The keepalive's spacing is a property
   of the log, not of the publish order. Not worse for any of them.
2. *One pass, two existing cursors.* A second persisted cursor would
   duplicate `offered`. `published_through` stays the re-offer walk's;
   the held-frame retry, the per-relay breaker and the size refusal sit in
   `publish_with_backoff`, shared by both through `publish_one`; the
   reservation hold (§16) is the same `held.failed(false)`. The group
   runtime has no `resend_epoch`: every publish is a fresh encryption.
   MLS generations follow publish order, not seq order; a re-offer has
   always taken a generation far above that of later seqs, and the
   receivers' tolerance (5,000 back, 100,000 forward) is per generation.
   Nothing reads generation order as seq order.
3. *Gap bound:* `log_seq.max(offered)` for the named seqs and the listing.
4. *Fairness:* fresh first, at most 32 per re-offer and at most 640
   positions above the lowest acked floor; the tail is never
   starved and a fresh frame waits for at most one re-offer.

**Measured** (local relay, 50 ms per publish; the 1,500-chat rows with
both v0.1.6 seats counted as unknown builds, so the bound applies, and
with §20 on the receiver):

| walk | measure | tail first | fresh first |
|---|---|---|---|
| 120 chats, ~6 s, one chat mid-walk | that chat at the healthy third seat | 2.7-6.5 s (59-131 publishes) | 0.11-0.17 s (12-13 publishes) |
| same | the lagging seat's gap asks | 0..4 | 0..4 |
| 1,500 chats, ~75 s, a chat every 2 s (38) | sender's gap re-publishes | 192 | 192 |
| same | lagging seat's named asks | 14 | 14 |
| same | releases at the order bound (`via=fallback`) | 0 | 0 |
| same | chats applied out of order | 0 | 0 |
| same | lagging seat complete after | 90 s | 76 s |
| same, the bound switched off (receiver rule §20 alone) | lagging seat complete after | - | 76 s, nothing lost (15 lost before §20) |

Answering gap wants inside `(log_seq, offered]` while the walk runs costs
nothing measurable here, so it stays.

The draw follows the pace of the walk, not its order (the same walk on a
virtual clock, `net::gap_sim_tests`): at 50 and 60 ms per publish 384 gap
re-publishes in every order, at 100 ms 773 tail first and 768 fresh first.
From about 80 ms the walk outlasts the 60 s order bound. No chat is lost,
but about 60 of 1,560 are applied before an older one with fresh frames
first, 1 to 5 with the tail first.

*Stances.* An older decline released after a newer approval cannot flip
the outcome: each member's stance on a card carries a `(stamp, wire seq)`
mark, and an older one is dropped (`newer_stance`, `proposals.rs:1569`,
called by the approval arm `net/ingest.rs:519` and `register_decline`
`proposals.rs:1594`); arrival order does not decide.
The mark also holds while the card is not known here (v0.2.3): a decline
waits in the park and an approval in `early_approvals`. Each member can
retain declines for up to four payload variants per card id. The latest
decline for each payload survives arrival reordering and snapshot restore.
Only matching declines and legacy id-only declines can affect the card
when it lands. Waiting approvals and declines share 64 card ids
per member and 1024 overall. At capacity a direct stance stays unacked
unless later frames of that sender are held above the window. Then a
retry can pass even without room, so the blocks that free space can land.
A surplus relayed signature is accepted and dropped. Open cards are
served again. A refused vote that replaced no decline
takes no mark. The snapshot keeps them (`parked_stances`, additive), the
own log each mark taken. A signature relayed by another seat is no stance
of its signer, is logged once, and is not served again by a signer that
declined since. A full
park gives up declines that waited here over 7 days, by its own clock and
never the voter's stamp: the voter serves its decline of an open card
again. Only this seat's count and view follow from it: the signed bytes
and the check of a block know no stance. Pins:
`chain/stance_order_tests.rs`.

**Residuals.** A seat on v0.1.5 or older, or one not
heard since the open, whose floor stands more than 640 positions below
the log end (the 18 h field seat) holds fresh frames behind the walk for
everyone, as before this rule, minus the extra round.

Pins: `group_runtime::tests::{a_fresh_frame_goes_out_before_a_long_owed_tail,
the_tail_moves_under_a_steady_stream_of_fresh_frames,
a_gap_want_above_the_rewound_cursor_is_served,
a_fresh_frame_refused_for_good_leaves_the_tail_walk_and_holds_after_it,
a_held_rewound_pass_keeps_the_wakeup_of_what_it_queued,
a_fresh_frame_never_goes_ahead_a_window_above_the_lowest_floor,
a_far_behind_seat_on_a_safe_build_does_not_hold_fresh_frames_back,
a_build_learned_mid_walk_lets_fresh_frames_go_first,
a_failed_read_is_retried_without_a_round,
a_failed_log_read_does_not_count_a_rewound_round_as_walked,
a_round_does_not_re_offer_what_it_first_offered}`, the keystones
`crates/molt-engine/tests/nostr_fresh_first.rs` and
`nostr_fresh_first_long_walk.rs` (both orders, and fresh-first with the
bound off: red before §20); the orders compared at a fixed pace,
`net::gap_sim_tests::{a_long_walk_draws_the_same_whichever_order_it_goes,
a_walk_past_the_order_bound_loses_order_but_no_chat}`; `net::seat_report_tests::only_a_seat_declared_on_a_safe_build_frees_fresh_frames`.

## 19. A round still being acknowledged is no stall (v0.1.6)

Field 2026-11-30 (counts only): after one restart with ~110 owed frames a
peer's hourly budget (`RESEND_ROUNDS_PER_HOUR`, 12, shared with the file
series, plus one heal round) was spent about two minutes in, and the
spent-budget warning repeated every 10 s with a rising floor.
`observe_floor` returned the ladder to its first step (10 s) on every
floor move, so a seat that acked part of each round drew the next round
10 s later, each re-offering the whole remaining tail.

**Rule.** A granted round re-offers up to its end: the cursor (the
`offered` mark) before it rewound (`StallClock::walked_to`). A floor that
moves but stays below that end is the round still being acknowledged:
progress, not a stall, and no reason for a new round. It keeps the
ladder's step and restarts the wait from the move, but never later than
one extra step after the round began (and never past the ladder's
ceiling): the next round comes at most `min(2 x step, 600 s)` after the
round it follows (`step` = the delay the ladder stands at, at least the
step itself). Only a floor at or past the end (or with no round out)
returns the ladder to its first step, as before.

- *Liveness.* With no move the clock runs as before: a truly stalled
  peer waits exactly today's ladder (10 s doubling to 600 s). With moves,
  rounds still come at most one extra step apart, so a seat creeping up
  one frame at a time (hostile, or catching up through gap answers)
  cannot hold off the rounds another seat with a hole above it needs.
- *Fruitless rounds and blame.* A move of the group floor resets the
  fruitless count (only the log level of the round line); the loud
  `send_failed` (8) and the pinning mark (3) count each seat's own floor
  per round, and since rounds keep coming, a seat whose own floor stands
  while it is heard reaches both.
- *Keepalive, fresh-first, heal round.* The end is a log position: a
  keepalive or a fresh frame below it is part of the walk, one above it
  is acked past the end and resets the ladder as any paid tail does. A
  heal round is a granted round and sets its end the same way.

**Measured** (pure ladder over an hour of virtual seconds, production
ladder and budget, a 110-frame tail):

| peer | before | after |
|---|---|---|
| acks a quarter of each round's remainder 5 s after it | 12 rounds in 120 s, budget spent, 10 spent ticks | 10 rounds in the hour, budget not spent |
| acks a quarter of the tail every 15 s from round 1 (60 s) | 4 rounds, paid at 70 s | 2 rounds, paid at 70 s |
| acks 30 frames 5 s into round 1, then nothing | next round 10 s after round 1 | 25 s after (step 20 s from the move) |
| acks the round at once | 1 round | 1 round |
| lowest seat creeps one frame per 9 s, another stands | a round every 10 s, the budget spent in 2 min | rounds at 10, 50, 130, 290, 610, 1210 s ...; the standing seat marked after 3 |

The quarter-per-round peer needs 14 rounds in either rule; the ladder,
not the budget, now paces them. Since §25 a round re-offers only what its
peers lack.

Pins: `group_runtime::tests::{a_peer_acking_a_quarter_of_each_round_does_not_spend_the_hour_in_minutes,
a_slow_steady_acker_costs_one_round_per_walk,
a_peer_that_acks_part_and_stops_still_gets_the_next_round,
a_healthy_peer_pays_the_tail_with_one_round_and_resets_the_ladder,
a_creeping_floor_never_holds_off_the_rounds_for_a_standing_seat,
the_stall_clock_counts_forward_progress_only_and_reports_once}`.

## 20. A hole never reads as accepted (v0.1.6)

The window reads every seq below `high - ACCEPT_WINDOW_BITS` as accepted
(§4.2), and the frontier's cap (§10) was meant to keep `high` within a
window of the first hole. The chain link broke that: an envelope above
the cap passed whenever its `prev_seq` was accepted, even when that prev
itself lay above a hole. An order-free envelope inside the cap above a
hole is accepted; one chained on it beyond the cap passed; order-free
ones chained further passed too, and order-sensitive ones followed once
the 60 s bound settled the hole. `high` then stood more than a window
above the hole: the hole read as accepted, the claim sheet claimed it,
the sender's floor passed it, and its late copy was dropped as a
duplicate. Silent loss, reachable without fresh-first wherever a hole
stays open while its sender records more than a window.

**Rule.** A chain link passes the cap only when its `prev_seq` lies at
or below the frontier and the envelope moves the frontier (an unowed one
does not, D-F3): the frontier then rises to it, so `high <= frontier +
ACCEPT_WINDOW_BITS` holds at every accept (a debug assertion in
`deliver_tracked`). An envelope without a `prev_seq` (measured: a reopened sender's first
own envelope, its catch-up request; see *Why prev 0* below) proves nothing about what lies below
it: once the frontier is tracked it joins the frontier only when the
frontier reaches the seq right below it, or a listing passes it; before,
it lifted the frontier straight over a hole, which was then never asked
again (14 chats lost in the long-walk keystone). Anything else above the cap waits in the hold
(bounded by `HOLD_BYTES_MAX`; what it sheds stays owed and is asked
again) and is applied as the frontier rises. The 2026-11-27 flood case
(the prev accepted at the frontier, a span of foreign positions) still
passes. Every other path that accepts goes through the same check or
below the cap: held envelopes apply only up to the cap (`apply_ready`,
the order-bound release included), a gap answer is an ordinary arrival,
a reset or restored window starts from its persisted frontier. Receiver
only: no wire or sheet change. A v0.1.4 or v0.1.5 receiver keeps the
trap; §18's bound keeps fresh frames from walking it into it.

- *A window already trapped.* One an older build stored over the cap
  (`high` more than a window above its frontier) already claims seqs it
  never held. The check is on each accept (it must not lift `high` over
  the cap), not on the stored window, so such a window is warned once per
  sender (`window_high_over_cap member= high= frontier= remedy=resync_seat`)
  and the stream goes on; `resync_seat` for that sender re-fetches what
  it lost.
- *Why prev 0.* The state dump did not carry the own chain
  (`last_own_ackable` is derived only by `apply`), so a seat reopened
  from a snapshot sent its first own envelope with `prev_seq` 0. The
  dump now carries it (`EngineStateDump.last_own_ackable`, additive; an
  older dump falls back to 0). The receiver keeps its prev-0 rule for
  older senders.
- *A gone sender.* A restore's re-key ends the old incarnation's stream:
  what it left held behind a hole that will never fill is applied in seq
  order before the window is reset (`inbound_hold_flushed member=
  count=`), at the merge and at the mesh recovery announce; before, it
  was dropped with the hold. Stances keep their newest-wins marks; no
  window of that incarnation survives, so nothing is lifted.
- *Latency, accepted.* Own frames above the cap that move no frontier
  (`Lock*`, `BranchChoice*`, `CheckpointServedPart`, unowed on the wire)
  wait behind a hole until the frontier is within a window of them: Strict
  Order Mode runs slower while such a hole is open.

Pins: `net::delivery_tests::{an_order_free_chain_never_lifts_the_window_over_a_hole,
the_window_never_rises_a_window_above_the_frontier_in_any_arrival_order,
a_chain_waiting_behind_a_hole_stays_inside_the_hold_bound,
an_envelope_without_a_prev_never_lifts_the_frontier_over_a_hole,
a_stored_window_already_over_the_cap_is_warned_not_fatal,
a_restore_applies_what_the_old_incarnation_left_held,
an_envelope_chained_to_an_accepted_prev_passes_the_cap,
a_far_envelope_without_an_accepted_prev_stays_held}`, the keystone
`delivery_guarantee.rs::an_envelope_chained_to_an_accepted_prev_crosses_a_log_flood_without_a_re_offer`,
`nostr_fresh_first_long_walk.rs` with the sender's bound off, and
`events::tests::a_restored_dump_keeps_the_own_chain_for_the_next_envelope`.

## 21. The sheet names the sender's newest chain frame (v0.1.7)

A receiver judges a seat's chain frames by the newest one it knows of
(`persistent_chain.md` §7.2). When a seat's outbox walk lags hours behind
and its backlog arrives in seq order, nothing newer is in sight and the
backlog would read as current. The claim sheet travels on its own task
(`ack_loop`), ahead of that walk, so it carries the position:

- `GroupAck.chain_seq`: the seq of the writer's newest own chain frame
  (`is_chain_frame`: `Committed`, `ChainRequest` but the keepalive,
  `VoteRefused`, `CheckpointProposed`). Additive, `#[serde(default,
  skip_serializing_if = "is_zero")]`, tag stays `v1` as `at` did; a sheet
  without it keeps the legacy bytes exactly. Derived by `apply` for own
  frames (live and replayed); not in the dump, so after a restart it is
  exact from the first own chain frame of the replayed tail on, else 0.
- A moved value is a new sheet (`same_sheet` compares it); the 1 s beat
  sends one even when no ack is due.
- The runtime hands a non-zero value to the engine over the INTERNAL
  `net_peer_chain_seq` before the sheet's claims are applied (a sheet
  silent about this seat still counts); the engine keeps it per roster
  seat (`chain_advertised`), never lowers it. A re-key reset drops it
  with the window. No clock is read anywhere.
- The advertised seq decides what a frame STATES (head claim, seat head,
  divergence clear, heal round), not whether a request is SERVED: the
  sheet outruns every frame, so on a healthy link a request is often
  below it on arrival, and dropping it would cost the asker a retry
  round. Serving is judged on the frames held or applied here.

| sender | receiver | effect |
|---|---|---|
| v0.1.7 | v0.1.7 | a backlog below the advertised seq states nothing (its requests are still served); the advertised frame states the position on arrival |
| v0.1.6 or older | v0.1.7 | no field: 0 = unknown, the receiver-local rule only (an in-order backlog with nothing newer known still counts) |
| v0.1.7 | v0.1.6 or older | the field is ignored (no `deny_unknown_fields`) |

Residual: when ALL of a seat's traffic lags, its sheets lag too and
nothing clock-free helps; an advertised frame that never arrives (shed,
compacted past the grace) leaves the seat's claims frozen until its
next chain frame (a beacon at the latest). Pins:
`group_ack::tests::{a_sheet_carries_the_chain_seq,
an_older_sheet_reads_chain_seq_zero}`,
`group_runtime::tests::a_sheets_chain_seq_reaches_the_engine`,
`net::resync_field_tests::{a_backlog_below_the_advertised_chain_seq_is_served_but_states_no_head,
an_in_order_backlog_with_nothing_newer_still_counts}`,
`net::restore_reset_tests::a_moved_chain_seq_sends_a_sheet`.

## 22. An unreadable own log is unknown, not empty (v0.1.8)

Field, 2026-12-03: a log whose tail no longer authenticated (a migration
killed mid-rewrite, since fixed) answered every read with an empty list.
The outbox saw nothing owed, named wants were answered `gone`, range
wants listed no own seqs, and every valid sheet read as `ack_ahead`,
zeroing its floor. Now `StorageHandle::read_log_range` returns
`Err`, `OutboxLog` reads are `LogRead = Result<_, LogUnreadable>`, and
every caller treats a failed read as unknown:

| path | on a failed read |
|---|---|
| outbox pass, rest of a rewound walk, stall tail read | cursor stays, retried on the held-frame timer, no round; `send_failed(own, "own log unreadable")` once per episode (`outbox=log_unreadable`), `send_ok` on the next good read (`outbox=log_readable`) |
| fresh run | nothing queued; the walk's end reads it again |
| close (§12) | nothing published, `outbox=closed reason="own log unreadable"` |
| named want | a seq no successful read covered is neither resent nor `gone` (the asker re-asks); a genuinely absent seq is still `gone` |
| range want | no listing |
| ack sheet | no `ack_ahead` verdict, no floor move or reset (`ack_unread`, DEBUG) |

The storage writer raises `log_unreadable()` for its read-failure
episode (first failure until a read covering the failed range succeeds,
or 60 s without a failure). `StatusView.own_log_unreadable`
mirrors it; the channel verdict degrades with `own log unreadable`, which
never counts toward the locked-out verdict. A log the killed migration
already damaged is re-aligned at the next open (§24). Pins:
`molt-storage` `a_failed_log_read_is_an_error_and_raises_the_flag`,
`group_runtime::tests::{an_unreadable_want_is_never_answered_gone,
an_unreadable_range_is_not_listed, an_unreadable_log_refuses_no_sheet_as_ahead,
an_unreadable_own_log_is_loud_and_holds_the_cursor}`,
`net::presence_tests::an_unreadable_own_log_is_a_status_fact_and_degrades_health`.

## 23. A page walk survives a resubscribe and a restart (v0.1.11)

Field, 2026-12-04: one relay logged `relay replay paged` with the same
`until` four times in 11 hours. A stored replay moves the cursor only at
its final EOSE (C7) and the walk (`Replay.until`, `newest`) lived only in
the relay's supervisor, so every new `Subscription` (runtime rebuild, the
445 window roll, restart) began again at page 1; a backlog that takes
longer to walk than the gap between two of those never finished.

Now the walk is kept per relay in a `WalkBook`
(`RelayRuntime::with_walks(book, key)`) and persisted as
`TransportState.relay_walks` (`RelayWalk { key, since, until, newest }`,
additive). Supervisor-owned: it moves with the cursors (only a page or
an EOSE changes it), so it rides `SaveTransport` beside them, written by
the inbox through `StateStore::update` when the book ticks.

| event | walk |
|---|---|
| a page hits the bound, and the consumer took that page | stored: `until` of the next page, `newest` so far, the cursor it ran under |
| an EOSE that is not the end (below), and the consumer took that page | stored the same way |
| final EOSE, stuck, relay withdrawn, once the consumer took what came before | dropped |
| subscribe | resumed if `key` matches, `since` equals the relay's current cursor and `until <= newest + 1`; otherwise dropped, page 1 |
| subscribe | walks of relays outside the pool dropped |

**An EOSE is not the end (v0.2.2).** A relay answers a REQ with at most
its own page (strfry 500, eventstore's SQL backends 100) and says EOSE all
the same. Before, that EOSE ended the replay: a seat with a longer
backlog kept the newest page, moved its cursor past the rest, and got it
only through gap asks (64 seqs per 10 s) from a sender that was online.
Now:

- A replay ends at the EOSE of a page with fewer than 50 stored events
  (`TRUSTED_EOSE_BELOW`), or of one that brings nothing older. Otherwise
  the next page is asked with `until` = oldest + 1 s, by the same rule
  (`next_page`) as a page cut at the bound.
- It is asked on the same connection beside the live subscription, which
  stays open, so such a walk needs no tail. Only a walk that began without
  one (cut at the bound, resumed, reconnected) is followed by the tail;
  the tail is paged the same way and unbounded.
- Progress is strictly downwards and counts verified events of the asked
  filter only; no page asks below the REQ's own `since`.
- A page that stays inside one second: that second is asked once more,
  then the one below. If older events follow, the rest of that second was
  skipped (`relay replay skipped one second`).
- Only events under the page's own id count for it, and only they keep it
  from reading as unanswered. Events under an id that is neither the
  page's nor the live one are still delivered; more of them than the bound
  during one page end the session, and the walk resumes.
- A page of a walk that has no live subscription and stays unanswered for
  the idle bound ends the session too, pings answered or not.
- A relay whose pages come back newer than `until` ignores it: the replay
  ends as read (`relay ignores until`).
- A page asked beside the live subscription and refused, or unanswered for
  the idle bound: the walk goes on alone after a reconnect; in the tail it
  ends there.

Known limits; the sender's re-offer and the gap asks bring the rest:

- A relay whose page is smaller than 50 is not recognised. None is known.
- A relay that takes one subscription per connection: a tail longer than
  its page is not read to the end. The tail re-reads 48 h, so asking on
  over a reconnect would page it after every reconnect.
- A cut second that is the oldest one is not logged: its page looks like
  a complete one.

Every subscription reads through this one loop: group (live, recent,
catch-up), ritual and recovery inboxes, files, Diplomacy lane.
Pins: `relay_flood_bound`
`a_relay_with_its_own_page_size_is_read_to_the_end`,
`the_live_stream_stays_open_under_a_walk`,
`a_second_fuller_than_a_page_does_not_end_the_replay`,
`only_a_cut_second_is_logged_as_skipped`,
`live_events_do_not_answer_for_a_page`,
`late_events_of_a_left_page_count_for_none`,
`events_under_an_invented_id_are_bounded`,
`an_auth_after_the_replay_opens_it_again`,
`an_auth_after_the_tail_replays_within_the_bound`,
`an_unanswered_page_of_a_resumed_walk_is_asked_again`,
`a_relay_ignoring_until_ends_its_replay`, `junk_moves_no_page`,
`a_small_replay_asks_once`, `no_page_reaches_below_since`,
`a_relay_taking_one_subscription_is_read_to_the_end`,
`a_walk_over_a_capped_relay_survives_a_kill`;
`molt-engine/tests/nostr_capped_replay.rs`.

The book moves only behind the consumer: a page's walk rides the fan-in
channel after that page's events and lands in the book when
`Subscription::recv` takes it, so a page read off the relay but still in
the channel (up to a page plus 64) is never walked past. A rebuild (the
window roll, a runtime restart) drops the channel and resumes at the last
page the consumer took; a kill after a save re-reads from the same place.
A frame the inbox took into the epoch hold
(`docs_archive/ritual/detached_reattach.md` §2.4) counts as taken: the
hold is memory-only, as it was behind the cursor before the walk, and a
frame lost from it is covered like any other, by the sender's re-offer
of what this seat's sheet does not mark (own commits ride the log and are
re-offered too, §25).

A resumed walk can only skip events newer than its `until` that its own
filter did not name; the tail after the last page re-reads from the
cursor less 48 h. So a key may span filters only where that tail covers
every event the changed filter adds. Only the live 445 subscription
opts in (`445-live-v1`): its tags change by whole day windows inside the
skew margin, all younger than the tail's reach. Catch-up, ritual, recent
and file subscriptions keep page 1. A session that dies mid-page still
re-reads that page. A resume logs `relay_walk=resumed relay= until=`, a
misfit `relay_walk=discarded`. Pins: `relay_flood_bound`
`a_rebuilt_subscription_resumes_the_page_walk`,
`a_mismatching_stored_walk_is_discarded`,
`a_page_left_unread_in_the_channel_is_read_again_after_a_rebuild`,
`a_rebuild_resumes_at_the_last_consumed_page`;
`group_runtime::tests::the_inbox_resumes_and_saves_the_persisted_page_walk`;
`molt-storage` `a_transport_save_persists_the_relay_walks`.

## 24. A log the killed migration shifted is re-aligned at open (v0.1.11)

The pre-fix segment-key migration (fixed in `ce3b230b`) dropped the
frames a run had appended under the new key from the active segment.
Every frame appended after it sat below its seq: the AAD
(`workspace_id | segment | seq`) binds the seq, so those frames failed
to authenticate and the next open refused the log.

When `replay_log` fails to authenticate a frame in a keyed segment,
`open_workspace` runs `realign_shifted_log` on that segment, never on a
log that reads fine. A torn last append was already cut off by then
(the normal open's torn-tail rule), so a shifted segment with a torn
tail re-aligns like any other.

- Refused before any search: a normal segment behind the damaged one
  (`after > 0`), and a failing frame whose successor opens at its own
  seq (damage in place, e.g. a rotten nonce the CRC does not cover, not
  a shift).
- Frames that open at their position stay, byte for byte.
- Each later frame is searched upward from where the previous one ended,
  under the segment's key, at most `SEGMENT_ROTATE_BYTES / 48 + 1` seqs
  (more frames than a segment holds; the open's total search is bounded
  at four times that). It is placed only where it AUTHENTICATES and its
  envelope's own `seq` equals that seq. Nothing is accepted
  unauthenticated.
- Each run of consecutive seqs past a gap is re-sealed into a new
  segment `no+1, no+2, ...` under a fresh key; its key-table entry
  carries `realigned: true` and the run's `first_seq`. Replay accepts a
  first seq above the running count only for such an entry; an older
  build refuses the gap.
- Order: keep the damaged segment as `log/realign.damaged-<no>` (never
  overwritten), write the new segments, the key table, then swap the
  shortened segment in. A kill before the swap leaves the damaged segment
  in place and the next open runs it again.
- A frame it cannot place, or a normal segment behind the damaged one,
  writes nothing: the open fails as before.
- The kept copy goes when compaction drops segment `<no>` (WP4a): part
  of it may be sealed under the workspace key, which compaction must not
  leave readable. An orphaned copy (a crash between key erase and unlink)
  is swept at open like a keyless segment.

Logged once: `log_realign=done|refused segment= frames= moved= unplaced=
after=`. The dropped frames are lost; their seqs read as absent, so a
named want for one is answered `gone`. Not handled: a shifted segment
that rotated before the restart (`after > 0`), and a dropped run at the
end of a non-active segment (a gap before the next segment, no frame
shifted; the open still refuses it). Pins: `molt-storage`
`a_log_shifted_by_the_killed_migration_is_realigned_at_open`,
`a_log_with_an_unplaceable_frame_is_left_as_it_was`,
`a_realignment_killed_before_the_swap_finishes_at_the_next_open`,
`bit_rot_in_a_keyed_segment_is_refused_without_a_search`,
`a_shifted_segment_with_one_behind_is_refused_before_the_search`,
`a_shifted_log_with_a_torn_tail_is_realigned`,
`a_kept_damaged_segment_goes_with_its_compacted_segment`.

## 25. A round re-offers only what its peers lack (v0.1.11)

Field 2026-11-29 (§14, §18): 80 rounds each re-offered the whole owed
tail (about 2,400 positions) although the lagging seat held most of it.
The sheet that keeps the floor down already says what is missing: its
window (`high` plus 1,024 bits, §4.2) marks every seq the peer accepted
in `(high - 1024, high]`, and the floor proves everything below. No wire
or sheet change.

**Rule.** A granted round serves its *audience*: the configured peers it
may reach (heard, or all of them in the open rounds, §9) that are owed an
own envelope or never acked. In the rewound walk `(log_seq, offered]` a
re-offer is published only if some audience peer lacks it; skipped seqs
move the walk's cursor like foreign ones. First offers (§18's fresh run,
the rest above `offered`), gap answers (§10) and the close (§12) are
unchanged. Per audience peer, judged when the envelope's turn comes, so a
sheet landing mid-walk counts for the rest of it:

| peer | lacks |
|---|---|
| usable sheet | a seq above its floor that the sheet neither names as `high` nor marks in its window; below the window (which the window reads as accepted) counts as lacking |
| no usable sheet | the whole walk |

A sheet is usable when this runtime applied it to the peer's floor (§4.4,
including §11's regression rewind). A newer one (`at`) replaces it; an
older-or-equal one narrows it to what both hold (the lower floor, the
seqs both mark), since the peer's clock may have stepped back across a
regression; a sheet with no stamp (`at = 0`, an older build) leaves none.
The runtime forgets a peer's sheet on: a sheet silent about this seat (a reset
window, an operator resync), an `ack_ahead` verdict or a held ahead
episode (§11), an unread log (§22), and its own merge of that peer's
re-key. Sheets live in memory only: after a runtime start, a walk resumed
from a persisted rewound cursor, or a peer heard of only before the start,
gets the whole walk. A never-acked peer (an older build) or an
`ack_ahead` peer before its give-up lacks everything, so a round reaching
one is the whole-tail round as before. A given-up `ack_ahead` peer is not
in the audience (§11). An empty audience serves everyone.

Why the union, and why "lacking" in doubt: one publish reaches every peer;
a re-sent frame is a duplicate its holder drops, a withheld one is a loss
until the next round.

Unchanged: every re-offer is a fresh encryption; the floor, its
monotonicity and its meaning, the compaction gate (WP4a, F4b), the round
budget, the ladder (§19: the round still walks to the same end) and the
pin and give-up counts (§14). A round that publishes a subset, or
nothing, is a round.

Residuals: a window that regresses after its last sheet (a hard kill)
gets what it lost one round later, after its next sheet - as the floor,
which stood on the same claims. The coordinator's own re-key commit does
not forget the restored seat's sheet; the new device's first sheet is
silent about this seat and does. An own unowed frame (`Lock*`,
`BranchChoice*`) that every audience peer's floor passes or window marks
is no longer re-offered by chance beside another peer's hole; nothing
relied on that: the lock re-sends as fresh frames on its own timer
(`LOCK_RETRANSMIT_SECS`, asks included), branch choice is dark, and a
`CheckpointServedPart` below `offered` was skipped before as well.

Pins: `group_runtime::tests::{a_round_re_offers_only_the_scattered_seqs_a_peer_lacks,
two_lagging_peers_get_the_union_of_what_they_lack,
a_peer_without_a_sheet_gets_the_whole_tail,
a_peer_whose_window_was_reset_gets_the_whole_tail_again,
a_sheet_holds_only_what_it_marks_above_the_floor,
a_sheet_is_kept_only_while_it_is_the_newest_usable_one,
an_older_sheet_narrows_the_held_one_to_what_both_hold,
an_older_stamped_sheet_lacking_a_seq_brings_it_back}`.

## 26. A gap that stays owed says where its frames went (v0.1.11)

Field 2026-12-12 (issue 20): a sender logged `gap_answered resent=16
gone=0` 543 times in five hours for one asker, with no seqs and no log
from the asker. A long re-fetch that walks and a loop that re-serves the
same seqs read the same. Both sides now name it. No wire change.

**Sender.** Every gap turn logs where each asked seq went, as count plus
lowest and highest seq:

`gap_answered to= resent= resent_lo= resent_hi= gone= gone_lo= gone_hi=
asked= asked_lo= asked_hi= refused= refused_lo= refused_hi= cut= cut_lo=
cut_hi= failed= beyond=` (INFO when something was re-published or is
gone; the same fields as `gap_unanswered` at DEBUG otherwise). `refused`:
re-published to this asker within 60 s; `beyond`: above the publish
cursor (the outbox's); `failed`: framing failed or no relay took it;
`cut`: the rest - past the turn, the window or minute budget, or below a
read window. A re-fetch shows `resent_lo` rising turn by turn; a loop
shows the same span again after each 60 s refusal.

**Asker.** Per sender, an owed episode (`owed_since`, a missing, released
or held seq, or an unaccepted prev) older than 120 s warns, then at most
once per 600 s:

`inbound_gap_stuck member= frontier= oldest= owed_s= owed= held= listed=
seen= asked= resent= landed= held_cap= held_order= declined= repeat=
absent= waiting=`

`oldest`: the lowest owed seq (missing, released, or listed and neither
accepted nor held); `owed`: missing plus released; `listed`: the held
listing's `through`; `seen`: the highest seq seen this session; `asked`:
seqs named this episode; `resent`: seqs the sender answered `resent`
above the frontier. Each of those is followed until it arrives:
`landed` (accepted), `held_cap` (above the cap without a link),
`held_order` (behind a lower missing or held seq), `declined` (the D7
park left it unaccepted), `repeat` (already accepted or held), `absent`
(not arrived within the sender's 60 s refusal window); `waiting` are
still inside it (at most 4,096 followed). The counts reset when the
episode ends. A walking re-fetch shows `frontier` and `landed` rising; a
frame that never reaches the engine shows `absent`.

The sender's `status.seats[].acked_floor` for the asker rises with the
asker's frontier during a re-fetch and stands during a loop: readable
without the asker's log.

Pins: `group_runtime::tests::a_gap_turn_report_accounts_for_every_asked_seq`,
`net::delivery::tests::a_stuck_gap_says_where_the_resent_frames_went`;
`net::delivery::gap_sim_tests::{a_wake_behind_a_long_foreign_span_closes_with_one_resend,
a_long_refetch_republishes_each_owed_frame_once}` drive the asker
against a model of the sender's gap loop (one resend per owed frame,
turns of 16 published at once, §27).

## 27. A gap turn publishes its frames at once (v0.1.11)

Field 2026-12-12 (issue 20): a seat catching up on thousands of a
sender's own frames was served at about 50 a minute. `gap_loop`
published the up to 16 frames of a turn one after another, each waiting
for the first relay's OK plus up to the 2 s `PUBLISH_GRACE` for the
others, while the budgets allow 384 a minute. Meanwhile the sender's
new frames sat held above the asker's cap, so its chat looked lost for
hours.

A turn now frames its seqs in seq order (MLS encryption is stateful)
and publishes them with `GAP_TURN_PUBLISHES` (= the turn's 16) in
flight; the answer follows once all have settled. Every bound stays as
it was: 16 per turn, 64 per asker per 10 s, 384 a minute, round-robin
between askers; the budgets count each framed seq, landed or not. Order
does not matter: the asker holds and orders. Only a seq a relay took is
`resent` and refused to that asker for 60 s; one no relay took
(`failed`) stays askable at once (before, it was refused for 60 s
unseen).

The pool still serializes per relay (one EVENT -> OK round-trip per
slot, `PublishPool`), so a single relay's round-trip still paces a turn;
what overlaps is the grace and the relays among each other. A burst of
16 can meet a relay's rate limit: its transient refusal backs that relay
off in the pool (`busy_until`), a seq no relay took is `failed`, and the
asker names it again.

Modelled (`gap_sim_tests`, 1.2 s a publish, 1,000 owed frames): level
after 183 s instead of 1,514 s; the per-asker window (64 per 10 s) is
now the bound.

Pins: `group_runtime::tests::{a_gap_turn_publishes_its_frames_concurrently_within_the_bounds,
a_failed_gap_publish_is_not_resent_and_stays_askable}`,
`net::delivery::gap_sim_tests::a_long_refetch_republishes_each_owed_frame_once`.

## 28. A long catch-up reads in status, both ways (v0.1.11)

Issue 20, second half: a seat hours into a catch-up looked healthy
except for its log. Status now carries it as numbers, no prose.

**This node catching up on a seat.** `status.inbound_held[]` gains
`known` (the highest seq of that seat's stream known here: seen this
session, held, missing or listed by the sender) and `owed_since` (unix
seconds the current owed episode began, §26; 0 = nothing owed). With
`frontier`, `held` and `missing` that is the progress: `frontier` rises
toward `known` as resends land, `held` is that seat's newer traffic
(chat among it) waiting. A row also stands while only an owed episode
is open (listed seqs not here yet), and clears when the stream is
level. `net_health` names such a seat as `behind: <seat>` once its gap
is older than 10 s (`BEHIND_AFTER_SECS`), so a long catch-up never reads
as healthy.

**A seat catching up on this node.** `status.seats[]` gains
`gap_asked_at` (unix seconds the seat last named this node's own seqs
to re-publish; absent = not this session) and `gap_asked_seq` (the
lowest seq that want named). A listing ask re-publishes nothing and
leaves both alone. During a re-fetch `gap_asked_seq` rises with the
seat's frontier, beside `acked_floor` (§26).

All four are runtime-only and additive (`#[serde(default)]`); `status`
is a seat-key tool, so the read key sees none of them.

Pins: `net::delivery::catch_up_status_tests::{a_catch_up_reads_as_progress_in_status_and_clears_when_level,
a_peer_catching_up_on_ours_reads_in_its_seat_row}`,
`molt-mcp` `catch_up_progress_is_described_at_status_and_seat_only`.

## 29. What a peer or a relay may make a seat keep (v0.2.0)

**Positions.** A stream position is refused above 2^40
(`STREAM_POS_MAX`), and position 0 names nothing. The bound holds for an
envelope's `seq` and `prev_seq`, a gap listing's reach and a sheet's
`chain_seq`; a frame past it is acked and dropped
(`delivery=refused_position`). 2^40 is out of reach for a log that grows
by one per event. Position arithmetic saturates, so a window an older
build stored near the top opens; `resync_seat` resets it.

**Ratchets.** openmls 0.8.1 moves the named sender's receive ratchet and
drops the keys it passed before it checks the content, and stores that
before it checks the signature. `mls::process_or_roll_back` undoes both,
in memory and in the storage, for a frame that does not authenticate. A
replay, a generation outside the window and an own echo are refused
before anything moves and cost no reload. Order (5 000 back, 100 000
forward) and replay protection are unchanged.
Measured in a release build (2026-12-22): undoing costs under 0.1 ms on a
fresh epoch and about 1.1 ms with one full 5 000-key window. The forward
jump costs about 1 us per generation, 0.1 s for 90 000, the same for a
refused frame and an honest one.

**Prior state.** The snapshot carries the state before the last commit so
a race can be rewound - one level. An older build nested them, one more
per commit; a restore prunes that, and the next persist writes it out.

**Buffers.** The frames held for a missing commit are bounded by 512 and
by 64 MiB (`EPOCH_HOLD_BYTES_MAX`), oldest out first. An evicted one was
never accepted, so the sender's floor stays below it and the resend
brings it back. A subscription's queue is bounded by 64 MiB as well
(`FAN_IN_BYTES_MAX`); past it the relay readers wait for the consumer,
nothing is dropped. An event that does not match the subscription's own
filter (kind, `h`) is dropped before its signature is checked.

**Contests.** A commit that lost against the merged one is remembered by
digest until the next merge: a copy is superseded without another
rewind. A winner echo carries the triggering frame's stamp only while
that lies in the current `h` window and not ahead of the clock, else the
current time.

Open: each DIFFERENT commit of the prior epoch still costs one contest
(two restores and one processing), and a refused frame costs its forward
jump. Both need a current group key.

Pins: `net::delivery_tests` (positions), `mls::tests::{
a_frame_that_does_not_open_moves_no_ratchet,
a_frame_under_another_seats_signature_moves_no_ratchet,
a_refused_frame_leaves_order_and_replay_as_they_were,
snapshots_do_not_nest, a_restore_prunes_a_nested_prior,
a_reopen_at_any_point_keeps_the_rewind, a_lost_commit_is_contested_once}`,
`group_runtime::tests::{the_epoch_hold_evicts_its_oldest_frames_by_count_and_by_bytes,
a_frame_evicted_from_the_hold_comes_back_with_the_resend,
an_echo_is_stamped_inside_the_current_window}`,
`relay_flood_bound.rs::{events_outside_the_filter_are_not_queued,
a_replay_past_the_byte_budget_waits_for_the_consumer}`.

## 30. The ratchet and the accept windows are one write (v0.2.4)

Saved apart (windows every 5 s, ratchet every 10 s), a hard kill in a
burst could leave a ratchet on disk that had consumed frames its windows
did not know: they no longer opened and came back only by gap asks, at
most 64 per 10 s, from a sender that is online.

**Rule.** On the Nostr runtime every write of the ratchet carries the windows of the same
moment (`State::windows_with_ratchet`): the debounced persist, an own
commit, an eviction, the clean close. The writer syncs the log first, so
nothing on disk claims a message the log does not hold; while the log is
behind, neither is written (§31). A frame that is being applied is marked in the
window before its message is logged, so it is left out of any window
stored meanwhile (`DeliveryState::landing`, a stack: a re-key inside a
delivery applies the old device's held frames), and the debounced persist
waits for the next 1 s beat. The windows still go alone every 5 s when
only they moved: a window ahead of the ratchet costs repeats, which it
drops. §11's order holds: a reset the writer refused still holds the
ratchet back.

**What a kill can still cost.** A frame opened by the runtime and not yet
handed to the engine (one at a time), and frames held behind a gap, which
live in memory only (§10). Both are asked for again. The third: a frame
whose delivery re-keys a seat. The ratchet stored with that re-key has
consumed it and the windows leave it out, so a kill before its message is
logged leaves it to the sender's resend.

**Cost** (dev build under load, median of 21 saves, snapshot / file /
time): 3 members 15 KB / 53 KB / 12 ms; 30 members 43 KB / 153 KB /
29 ms. A newest-first replay keeps one key per skipped frame: 4,900
skipped frames of one sender make it 735 KB / 2.3 MB / 440 ms, until they
arrive or the epoch ends. This is why the interval stays at 10 s.

Pinned by `a_kill_around_the_ratchet_save_leaves_windows_ratchet_and_log_together`
(molt-storage), `a_stored_ratchet_is_never_ahead_of_the_stored_windows` and
`a_window_stored_mid_delivery_leaves_the_frame_out`
(`crates/molt-engine/src/net/restore_reset_tests.rs`).

## 31. Nothing passes the log (v0.2.4)

A message whose append or fsync failed (a full disk) used to be gone, and
no later one could be appended before a restart, while windows and ratchet
were saved on.

**Rule.** A frame counts once an fsync covered it. After a failed write or
fsync the writer (`molt-storage/src/log_tail.rs`) cuts the segment back to
the last good fsync and writes everything since then again, in order: a
later fsync that succeeds says nothing of the pages an earlier one lost.
It tries at every message that needs the log, and once a second.

- Until the log is complete, windows, ratchet, cursors and snapshot wait
  in the writer, merged into one pending state: the newer replaces the
  older before anything is written, and does not hurry a write the disk just
  refused; a caller that waits does. One function (`LogTail::settle`) syncs
  the log, publishes its synced seq and writes that state; every writer arm
  goes through it. A state write that fails is kept and tried again on the
  same 1 s beat. Blocking callers get `false`. Compaction does not run.
- The final ratchet of a close waits like any other. The close tries once
  more; then it cuts off what no fsync covered and syncs the cut, so the
  older, whole state is what opens.
- A read of the log shows only what is synced, at no fsync of its own, and
  the writer wakes the outbox when the synced log grew. An own message
  leaves up to one group commit (50 ms) later than before.
- An own commit waits together with its ratchet, windows and owed
  Welcomes. It is synced before its state is written; if that write fails,
  the commit is cut out of the log again. A state that is in place while its
  folder did not sync (`StorageError::InPlace`) is no failed write: the
  commit stays, and neither it nor anything after it counts as synced until
  the folder is.
- The snapshot waits for windows, ratchet and cursors too: it tells of merges
  whose ratchet they carry. One a caller waited for and was refused is not
  written later; the caller takes back what it told of.
- The segments' key table in use is always the one on the disk.
- The state file is read once, at the open. A failed write changes neither
  the file nor what the handle holds. An absent or damaged file opens as
  defaults (the damage said loudly); one the disk does not hand out refuses
  the open, and a replace by an import, instead of being written over. The
  same holds for `prefs.toml` and its sealed twin wherever they are changed,
  and for `branch.state` at the open.
- A rewrite of the active segment that failed half-way (compaction) leaves
  the log behind until the segment is open again.
- Past 16 MiB of unsynced appends (`BACKLOG_MAX`) no peer's frame is taken:
  not marked, not acked, no trace kept, so the sender offers it again. An entry
  counts whole, its windows and Welcomes included, from the moment the writer
  takes it to its sync. Messages held behind a gap stay held meanwhile. The
  seat's own events are never dropped and not bounded.
- An append out of order is a fault of the engine, not of the disk, and no
  retry mends it. The writer refuses it and all after it, stores what came
  before, and says `log=out_of_order` once. Windows, ratchet, acks and
  peers' frames stop until a restart, which starts from a whole state.
- The engine retries outstanding writes of `chain.state` and `branch.state`
  on the 1 s delivery beat and once at close, before saving the reached F
  (`persistent_chain.md` §6.2). The notice `storage-failed` clears only
  when the log is complete, both files are current and the writer has
  no other failure flagged. A close reports any remaining failure before
  dropping the workspace. An export and a close also report missing
  windows, ratchet, cursors or snapshot.

**Writes beside the log (v0.2.5).** Once the writer takes a save, a
disk refusal leaves the latest value pending. The writer retries on its
own 1 s beat, even on a quiet workspace, and once more at close. A flush
or export also tries immediately. The ordinary path adds no fsync.

- The engine hands the following saves to the writer without waiting for
  channel space. A full channel leaves one slot per target beside it.
  New saves replace that target until the writer takes the slots after
  older queued saves. A job and its removal share a slot. Vault answers
  retain the combined pruning and the surviving changes per grant.
  Closing ends submissions and drains the slots before the last retry.
- The engine sends the reached final height and id, link coordinator,
  seat stop, wallet seat and announcement, vault status and answers, and
  fetch and mirror jobs separately. The writer folds edits in arrival
  order, keeping one result per field, including job removals and answer
  pruning. It overlays only those fields on the current transport state.
  The supervisor's cursor allow-list stays separate. After the closing
  crypto merge the engine can still save F and the link as the chain
  catches up. A workspace switch seals the old writer only after the
  target passes its open checks.
- Downloads and mirrors each have one writer per running fetch. Removal
  or restart revokes that writer before the next change, so a late save
  or cancellation cannot overwrite it. A local cut waits for the anchor
  it prunes to reach disk. A served cut waits for any existing latch.
- Preferences, name, logo, each avatar, fired board wakes and budgets,
  board and wiki drafts, and the wallet scan each keep one value. A newer
  draft replaces an older one, including an empty draft that clears it.
  A failed removal of a wiki or vault base or a vault payload keeps only
  the target. A replacement cancels that removal once renamed, even
  if its directory sync fails. An earlier failure leaves the removal due.
- A blocking caller still hears a refusal. Key protocols decide whether
  to retry, reload or refuse the step. The engine clears an import's
  unknown-lock flag only when the chain on disk covers the answered
  floor and the lock is saved. It retries that save, local Consulate
  erasures and overlap times, and the rewrite of held wallet records
  after an acknowledged loss, including at close. Moving the damaged
  file starts that obligation even if pinning older backups fails.
  Repeating attestations and proposing the purse wait for recovery.
  An open `wallet_created` waits too. Automatic and member approvals
  keep the decision and sign once both records and chain are on disk.
  A close leaves that review to the next open.
- A matching wallet record, image or display name after a failed directory
  sync still owes that sync. The manifest cache follows the completed rename.
  A reservation failure and a Welcome write failure each clear on the
  next confirmed success of the same kind.
- The same `storage-failed` notice covers these outstanding writes.
  It clears when all have recovered. An export reports any outstanding
  writer work. A close reports what still failed. Pending values live
  in memory and cannot survive a kill or a failed close.

**Acks.** A sheet claims only what the log has synced. The writer reports
its newest synced seq. When an ack is due and newer events are still on
their way to the disk, the storable windows and the own chain seq of that
moment wait for it (`AckMoment`) and no newer moment takes their place, so
steady traffic delays an ack by about one 1 s beat and never starves it:
one try per beat, with everybody who is due. A rebuilt transport's first
sheet follows the same rule and is empty while the log lags. A window reset
throws the waiting sheet away and takes the member out of the queued one
and out of the last one.

A sheet is queued with the epoch and the last commit its windows were read
at (`MlsMember::branch`, local, never on the wire). None is made while a
merged re-key waits for its reset, and one leaves only if the group still
stands there, checked under the lock that encrypts it. A sheet that did not
leave, for this or because no relay took it, is said again after 10 s,
though nothing changed. One no relay took goes out as the same bytes while
it claims the same on the same branch, so a try costs no own generation and
the interval need not grow: it leaves within 10 s of a relay's return.

**Workspace.** The group's frames carry their workspace to the actor: one
still queued when another workspace opens is refused there.

**Own re-key.** While the log is behind, the commit is in no log the outbox
reads and the Welcome is not sent; the chain beat sends the owed Welcome
and the same commit once the log is complete. The owed record refuses a
second re-key of the seat meanwhile. The winner echo of a contest leaves
out an own commit until the disk holds it (`MlsMember::commit_stored`); one
that loses a later contest takes its waiting echo with it.

## 32. Applying messages behind a gap (v0.2.5)

Only a chat message that would wait, including its quote and file card,
can run early. It needs a stable id, a nonzero predecessor below its seq
and the usual share and decision checks. Only all-chat content qualifies.
Reactions, deletes, file removals, read receipts (including batches),
approvals and declines keep the ordinary order wait and its 60 s fallback.
All other gates, including the first-frame baseline, stay unchanged.

Each sender's local `early` list holds up to 256 ordered triples of
predecessor, first and last seq. Connected own links merge, including
through accepted links. An overlap, invalid link or lack of room keeps
the frame waiting. The beat revisits the hold. A range can extend past
the 1,024-position window. It suppresses repeated application and gap
asks for its contents. Its missing predecessor remains owed. A range
alone keeps catch-up active but cannot hold restore past the order wait.

A listing stops before unapplied or buffered content. An older sender's
passed round can close a gap up to the position before the first early
frame, subject to the usual repeat, hold, refusal and window bounds.
After reset a zero predecessor cannot lift the frontier unless it has
reached the preceding position. On restart the highest seen position
includes ranges. Separate local `chain_high` keeps a chat from superseding
a chain request. Older windows fall back to their accepted high, and
unknown provenance supplies neither baseline.

When the frontier reaches a predecessor it follows the range and linked
successors. Drain held frames through the frontier, including unowed
frames, before marking the range accepted and removing it. Open finishes
pending joins. Only the ordinary high and bits go on the sheet.

The landing guard excludes in-flight changes. The writer syncs the log
before saving a window that names a range. A crash before that save or
an older reader ignoring the local fields can cause replay. Chat ids
deduplicate it. See [the chat bus](../chat/chat_bus.md) for read order.

## 33. Restart and redelivery after v0.2.5

1. An own re-key takes the merged ratchet, reset windows and owed Welcomes
   in the blocking commit write even if an asynchronous reset could not
   queue. A crash between log sync and state replacement leaves one final
   frame. Before starting the outbox, open verifies the local author and
   the commit's input epoch against the saved group. If that epoch has
   not advanced, storage checks the final frame again and truncates it.
   The sealed restore can retry without a stored Welcome.
2. A full log stops admission and ordinary drains. At a re-key the bounded
   hold of the old device drains into the writer before reset. That device
   cannot resend later. A queued chat operation survives in the local
   window without its old delivery position. The reset resolves legacy
   toggles in queue order so a replay cannot toggle them twice.
3. The local window keeps the highest outstanding held or listed position
   and bounded gap records. Reopen asks for a listing again. The original
   wait, an order release and failed attempts survive. An empty gap list
   distinguishes a synthetic link for a zero predecessor from a real wait.
   Older windows still infer waits from links. No held payload is stored.
   An empty listing at the current frontier ends a lone outstanding
   hint without advancing the frontier or accepting any position.
4. A device with its original founding key starts an unheard sender at
   the shared genesis position. A replacement enters mid-stream. Explicit
   operator skips and the reset rules of §11 still apply.
5. Once admitted in order (§32), a read receipt is accepted immediately.
   Known targets are processed in the same batch. Up to 16 unknown
   targets per frame can wait in memory without delaying acceptance.
   A reaction, deletion or file removal can wait for its target for
   60 seconds from local arrival, including time held behind a gap or
   the window cap. If the minute has passed when the frame is released,
   it is accepted on release. The local window saves the position,
   predecessor and start time of a pending wait. It also saves the
   bounded queue of operations in FIFO order across senders, even after
   timeout. These records stay local and never enter an acknowledgement
   sheet. Reopen drains operations whose targets already reached the log.
   A resend can refill an evicted entry until acceptance.
   Draining the target accepts and
   links the position immediately. The timeout does the same and leaves
   the operation parked. A decision line drains its references whether
   posted here or received from a peer. A first pending reference after
   an operator skip sets the baseline just below its position.
   Peer reactions use the local copy's `prev_seq` for the sender sequence.
   Snapshots keep the last reaction positions, including removals, until
   the chat is pruned. The reset window records the first local log
   position of the new device so replay cannot revive old ordering.
6. Each unanswered delivery after a listed `resent` and its grace counts
   once, including after release. The count saturates at 255 and follows
   the gap across listings. §15 still protects a released seq from the
   three-try cutoff. The stuck-gap log includes `oldest_tries`.

All additional fields are local with defaults. An older reader can open
the workspace and can discard the extra evidence on its next save.
Only high and bits leave on the sheet. Regression tests are in
`net::restore_reset_tests` and `net::delivery::tests` (filter `loss_`).
