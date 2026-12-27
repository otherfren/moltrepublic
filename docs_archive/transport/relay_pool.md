# Design: the Nostr relay pool — user-owned, nothing pre-trusted

Status: **DESIGN + BUILD (2026-07-31)**, decided by the user on 2026-07-31.
Read with `nostr_transport_marmot.md` §7.5 (reachability) and
`docs_archive/adr/0003-nostr-relay-policy-open-choice-onion-default.md`, whose
"curated onion default list" this document **supersedes**.

## 0. The decision

> No hard-coded relays. The app must not connect until the user has confirmed
> a relay in the config. Automatic background connections go to `.onion`
> relays only; connecting to a clearnet relay always requires a warning and an
> explicit user confirmation first.

The shipped configuration therefore contains **zero** relays. A fresh install
is deliberately offline: the republic cannot reach anyone until its operator
has named a relay and confirmed it. That is a feature, not a gap — a default
relay list is a default surveillance point, and it would make every
MoltRepublic node identifiable by its first outbound packet.

## 1. The pool

An **ordered** list of entries; the order IS the priority (position 0 is tried
first). Each entry is:

| field | meaning |
|---|---|
| `url` | `wss://…` (or `ws://…` for `.onion` and local addresses — see §2) |
| `confirmed` | the user's persisted "yes, use this relay" |

**`kind` is never stored.** Whether a relay is onion, clearnet or local is
*derived* from its URL every time it is needed. Storing it would create a
second source of truth that a hand-edited config could contradict — a clearnet
relay labelled `onion = true` would silently bypass the confirmation gate.

## 2. URL validation — the WHATWG parser, plus strictness on top

*(Rebuilt 2026-07-31 per `mdk_evaluation.md` §7.1/§7.2 — the hand-rolled
allow-list parser is gone; `url`, the parser every real WebSocket/Nostr
client dials with, is the authority for what a URL means.)*

- scheme must be `wss://` or `ws://`; there must be a host
- **the host comes from the parse** (`url::Url` — WHATWG), never from string
  slicing, so the classification can never disagree with what a client dials.
  On TOP of the parse, ingest is strict: ASCII only, no whitespace/control,
  no `\`, no credentials, no `#fragment`, ≤ 512 bytes (the MDK validator's
  bound), conservative domain labels (letters, digits, `-`; no empty label,
  no trailing dot)
- **one endpoint, one spelling**: anything the parser had to rewrite — a
  percent escape, an alternate IPv4 notation (`0x7f.1`, plain integer,
  octal, leading zeros), an odd port spelling — is refused as non-canonical
  rather than stored as a second reading of the same address. An explicit
  default port (`:443` on wss, `:80` on ws) is the one redundancy accepted,
  and it is dropped, so `wss://r:443` and `wss://r` are one pool entry. The
  path is stored canonical (dot-segments collapsed)
- **`Onion` requires a real v3 address**: 56 base32 characters (`a-z2-7`)
  before `.onion`. Merely *ending* in `.onion` does not earn the auto-dial
  privilege; a host that claims `.onion` without the right shape is refused at
  ingest rather than quietly demoted to clearnet (a clearnet badge and an
  IP-exposure warning would both be lies about an address that cannot resolve)
- **`Local` (§10.14, decided 2026-07-31)**: loopback, RFC1918-private,
  link-local and unique-local addresses, plus `localhost` names, classify as
  a third kind. A local relay is a legitimate self-host target but is reached
  DIRECTLY, never over Tor — so it rides exactly the clearnet gate: an
  explicit acknowledgement to confirm, which then also activates dialing and
  is remembered (ADR-0004 amendment 2026-08-01). Addresses
  nothing can listen on (unspecified, broadcast, multicast) are refused
- `ws://` (plaintext) is allowed for an onion host (the Tor circuit already
  encrypts and authenticates) and for a local one (no CA certifies private
  addresses; the exposure ends at the local path and sits behind the
  acknowledgement). Plaintext CLEARNET stays refused outright — it would
  publish every subscription in the clear
- no duplicate URL in one pool

**Why the real parser and not our own** (two CRITICAL findings, 2026-07-31
adversarial review): the classifier decides whether something is dialed *with
no user interaction*, so it must never disagree with the parser that actually
dials. The first implementation ended the authority at `/ ? #` only and
treated everything before the last `:` as the host. Both
`wss://evil.example.org\x.onion` and `wss://abcd.onion:1234@attacker.example.org`
therefore classified as **Onion** here while WHATWG — what every WebSocket and
Nostr client uses — resolves them to `evil.example.org` and
`attacker.example.org`. Result: a green onion badge, no acknowledgement, no
session lock, and an automatic clearnet connection on every start. The fix on
top of the fix (`mdk_evaluation.md` §6): stop hand-rolling — parse with `url`
and apply policy to the PARSED host. `onion_classification_cannot_be_spoofed`
remains the regression net for any future change here.

**`relay_kind` is one code path with ingest.** It runs the same single parse
as `normalize_relay_url`, so the classifier and ingest cannot disagree — and
it does not assume its input passed ingest, because `config.toml` is
hand-editable and reaches the pool without it. Anything the parse refuses
counts as clearnet — the side of the gate that asks first.

## 2.5 Pools that did not come through the command surface

`config.toml` is hand-editable, so its pool is run through
`relay::sanitize_pool` at BOTH ingest points (boot in `molt-app`, the watcher
reload in `molt-engine/src/configstore.rs`): URLs are normalized, unusable
entries are dropped instead of being displayed as relays, duplicates collapse,
and the file order (the dial priority) survives. Without it an unvalidated
string would also be unreachable by the `Relay*` commands, which address
entries by their normalized URL — the row could be seen but never confirmed,
moved or removed.

**The config file is a trusted input, and that is deliberate.** An operator
editing their own file may add *and* confirm a relay; the template invites
exactly that. So anything able to write `config.toml` can pre-confirm a relay,
and a confirmed onion relay is dialed automatically. What still holds: the pool
is always visible in the relay settings, so a relay the operator never added is
on screen rather than hidden; a non-onion relay still needs its acknowledged
confirmation; and invalid URLs never reach a dial path. Note the honest limit
of the 2026-08-01 amendment: since the clearnet decision is persisted, a file
that sets `clearnet_enabled = true` AND confirms a clearnet relay does grant
non-onion dialing — the file is the operator's own authority, and the pool
stays visible in the settings where such an entry can be revoked.

**A hand-written `confirmed = true` does NOT imply the clearnet decision**
(decided 2026-08-01). The two flags stay independent: confirming a relay says
"I want to use this one", switching non-onion dialing on says "this node may
leave Tor at all" — the second is a property of the NODE, not of one entry,
and a file edit must not grant it as a side effect. The cost of that
separation is a state the operator cannot see the meaning of (a relay that
looks confirmed but is never dialed), so the honest diagnosis is load-bearing
and ships with the rule — in three places, because the state has to be legible
wherever it is met:

- **at load**, `molt-app`'s boot and the config watcher both `tracing::warn!`
  when every confirmed relay is non-onion and `clearnet_enabled` is false —
  the moment the state is created, not the moment something later fails on it;
- **at the gate**, `relay::pool_gap` (founding) and
  `relay::diagnose_invite_relays` (join) classify it, and the engine's
  `relay_msg` renders one line per relay naming the switch and the config key;
- **in the settings tab**, the entry itself reads "confirmed — but
  clearnet/local dialing is switched off".

## 3a. One classifier, three renderers

`relay::pool_gap(pool, clearnet_session) -> Option<PoolGap>` is the ONE answer
to "why can this node dial nothing" (`Empty` / `Unconfirmed` / `NonOnionOff`;
`None` = something is dialable). It had grown three independent
implementations — `tor_probe::target_gap`, an inline predicate in the GUI's
Tor panel, and a third added with the join diagnosis — which is how one pool
could be described one way by the Tor panel and another way by a refused
founding. All three now delegate; `target_gap` layers on only its own extra
rung (`LocalOnly`, relays that ARE dialable but bypass Tor by nature).

**Classification lives in `molt-core`, prose does not.** The sentences name a
GUI tab and a config key, which a no-I/O contract crate has no business
knowing, and the same verdict must reach an English run log, a German GUI and
an MCP agent. `molt-core` returns `PoolGap` / `InviteRelayBlock` (both
`Serialize`), and `molt-engine::relay_msg` is the only place that turns them
into words.

## 2.6 Why a shared relay is required at all

**Nostr relays do not federate.** There is no gossip, no replication and no
forwarding between them: a relay is an independent store, and an event
published to relay A is invisible to anyone subscribed only to relay B. That
is a property of the protocol, not a choice made here.

So two participants can only reach each other if their pools INTERSECT — at
least one relay both of them use. This is the reason the join gate exists at
all, and it is why "we each run our own relay" is not by itself enough: each
side must also know the other's, exactly as a normal Nostr client lists
several relays including its peers'.

Two self-hosted relays therefore work fine — the operators just have to put
BOTH in BOTH pools (or agree on one shared third relay). What does not work is
each side knowing only its own.

**The invite already carries the founder's relay list**, and a refused join
names every one of them with its own fault (`relay::diagnose_invite_relays`).
What it deliberately does NOT do is adopt them: ADR-0004 says a pasted link
must never make this node dial somewhere its operator has not confirmed. The
rule is right; the FLOW is not — an operator should be offered the
add-and-confirm at that moment, not sent to copy a URL out of a log line into
the settings tab. Recorded as open UX work.

## 3. The gate — three rules, one pure function

`molt_core::relay::dialable(pool, clearnet_session)` returns the relays the
runtime may dial, in priority order. It is pure, lives in `molt-core`, and is
the ONLY place the policy exists — the N2 relay runtime must consume it rather
than read the pool directly.

1. **Unconfirmed is never dialed.** No confirmation, no connection — this is
   what makes a fresh install offline.
2. **Onion relays may be dialed automatically**, including at startup and in
   background reconnects.
3. **A non-onion relay is never dialed without an explicit decision** —
   clearnet and local alike (§10.14: both are reached outside Tor). On top of
   its persisted `confirmed` flag it needs the non-onion dialing switch
   (`clearnet_session`). Since the 2026-08-01 amendment that switch is
   **persisted in both directions**: the acknowledged confirmation turns it
   on and remembers it, and a deliberate off stays off across restarts. What
   is given up, knowingly: "after a restart no clearnet packet leaves until a
   human acts again" no longer holds for a node whose operator switched it
   on. What is gained: the consent is a decision the operator makes once,
   instead of a prompt they learn to click through. A withdrawal (switch
   off, revoke, remove) reaches the RUNNING republic at once: the group
   runtime, seat inbox and mirror fetches restart on the remaining set, and
   an open recovery inbox stops (re-mint) (`State::dialable_relays_changed`).
   Below that, ONE gate at the dial covers every other task (v0.1.3,
   `withdrawn_relay_gate_plan.md`): each engine keeps its dialable set in a
   `dial::RelayGateKeeper`, every dialer it hands out (`dialer_for`) carries
   a view of it, and the set is updated before the withdrawing command
   returns. `RelayWs::connect` refuses a relay outside the set before any
   socket opens (`NetError::Withdrawn`), and a dial in flight is dropped at
   the withdrawal, whether in its TCP/Tor connect, TLS or WebSocket
   handshake. An established socket ends at once: a waiting receive wakes
   on the gate, an idle pooled publish socket is closed by its watcher, a
   send or ping refuses. Retries do not run on a timer against a withdrawn relay: a
   subscription's supervisor, the re-key delivery, the recovery frames and
   the ritual inboxes wait for consent and resume on it; a piece publish
   and a refused publish end; the ritual publish legs keep their timers but
   log a withdrawal once. A task over several relays loses only the withdrawn one.
   The probe of a relay the operator is deciding on runs under its own
   one-URL keeper: a revoke, remove or switch-off drops it, the probe stops
   at once and its verdict confirms nothing. S3 and the wallet daemon dial
   no relay and are not gated. The Tor test is gated: its target is a
   dialable relay, so the gate only stops a test racing a withdrawal.
   Consent is per URL, not per host: `wss://h` revoked and `wss://h/x`
   confirmed still dials host `h`. Only a consent change withdraws: an
   ending (a cancel, a close, the engine dropped) keeps the last set, so
   its final frames - a recovery withdraw, a ritual abort - still leave.

Tor does not waive rule 3. Routing a clearnet relay over Tor hides the node's
IP from the relay operator, but it is still a clearnet endpoint with a
clearnet operator; the user decides, and the warning names which of the two
situations they are in. A local relay cannot be routed over Tor at all —
that is exactly why it sits behind the same gate.

**N2 dialer obligation (review 2026-07-31):** the plaintext allowance for
`localhost`/`*.localhost` rests on those names resolving to loopback
(RFC 6761 *SHOULD*). The N2 dialer must pin them to loopback itself —
resolve `localhost` names to `127.0.0.1`/`::1` without asking the system
resolver — before honoring the `ws://` allowance, so a non-conforming
resolver can never carry plaintext off the machine.

## 4. Command surface (co-equal on GUI and MCP)

Adding, ordering, confirming and activating relays are **human decisions**, so
they are tools on both surfaces (co-equality rule) — never engine-internal:

| command | effect |
|---|---|
| `RelayAdd { url }` | validate + append, **unconfirmed** |
| `RelayRemove { url }` | drop the entry |
| `RelayMove { url, up }` | change priority by one position |
| `RelayConfirm { url, accept_clearnet }` | persist the confirmation; the engine **refuses** a clearnet or local URL unless `accept_clearnet` is true |
| `RelayRevoke { url }` | withdraw the confirmation |
| `RelayClearnetSession { unlock }` | switch non-onion (clearnet + local) dialing on or off — **persisted both ways** |

`accept_clearnet` is enforced in the engine, not in the GUI: an MCP agent
faces exactly the same gate as a human clicking through the warning dialog.
The GUI renders the warning and only then sends the command with the flag set.

**The read side is co-equal too** — `read_session` exposes the pool with its
*derived* per-entry state (`kind`, whether it would be dialed right now, and
why not), so the whole feature is drivable and inspectable head-less over
MCP: add a relay, see it unconfirmed, confirm it, watch the dial set change,
without touching the GUI. That is the developer-test path.

## 5. config.toml

```toml
[transport.nostr]
# Relays this node may use, in priority order. EMPTY BY DEFAULT — the app
# connects to nothing until you add a relay here (or in the GUI) and confirm
# it. Onion relays connect automatically; a clearnet or local relay also needs
# `clearnet_enabled = true` below, which its acknowledged confirmation sets.
[[transport.nostr.relay]]
url = "wss://your-relay.onion"
confirmed = false
```

The template ships this as **shape documentation with a placeholder host**,
not a reachable address. The relay array is rewritten wholesale on save (the
entries are app-managed structured data); comments elsewhere in the file keep
their format-preserving guarantee.

### 5.1 Relay deadlines (2026-11-13)

```toml
[transport.nostr]
connect_timeout_secs = 60   # dial (Tor circuit, onion rendezvous), TLS, WS upgrade
publish_timeout_secs = 30   # one EVENT -> OK round-trip on a live connection
```

Both accept 5..=600; a value outside falls back to the default. The
generated template writes them commented out, so a moltd older than
v0.0.12 (whose `[transport.nostr]` refuses unknown keys) still reads a file
a newer build wrote. They are
file-owned like `[node] open_on_start` (never in `Settings`, so a save leaves
them alone) and read once at start (`molt_net::timeouts`). The connect bound
covers the subscription connect, the publish channel's fresh dial, the raw
socket dial in `dial.rs` (so S3 and the purse daemon dial under it too),
the relay probe's reachability phase and the Tor test (+ 15 s); the
publish bound covers the round-trip that follows. A publish returns 2 s
after the first relay accepted (`PUBLISH_GRACE`): a slower relay's attempt
runs on in its own task, so a long deadline costs that relay time, not the
node's outbox. A kept socket that never answers trips the breaker instead
of dialing again in the same attempt. They used to be one 10 s
bound for dial + OK on the publish path: an onion relay whose dial took 12 s
was cut off on every attempt and never received a publish, while the
subscription to it (20 s then) connected fine (live node, 2026-11-13).

### 5.2 Relay refusals (v0.1.2)

A relay that answers `OK false` is live; only a broken connection or a
missing OK is an outage (the publish breaker, the subscription backoff).
`molt_net::relay_refusal::classify` reads NIP-01's machine-readable prefix
with `nostr::message::MachineReadablePrefix::parse` (nostr 0.44.6) and
sorts the refusal:

| prefix | class | on this relay |
|---|---|---|
| `duplicate:` | landed | counts as published |
| `rate-limited:`, `error:` (any text), no prefix | transient | asked again |
| `invalid:`, `blocked:`, `pow:`, `restricted:`, `unsupported:`, `auth-required:` | permanent | not asked again for this event |

`error:` texts naming a storage or load hiccup ("database is locked",
"busy", "try again", ...) get the shape `busy`; any other `error:` text is
shape `error` and still transient. A transient refusal is asked again on the
same socket on the breaker's schedule (1 s doubling) while the next attempt
starts within one publish deadline (`publish_timeout_secs`) of the first
send, so a relay that always errors costs one deadline per event and never
spins. The backoff is the relay's, shared across events (the publish
pool's slot keeps it; a landing resets it): the next event waits out the
remainder instead of starting at 1 s, and one whose deadline the wait
would pass fails as `busy` without a send. It never trips the breaker, and
nobody holds the relay's slot while waiting.
This holds after another relay already took the event (its attempt runs on
past `PUBLISH_GRACE`): relays do not federate, and a peer reading only the
busy relay needs it. A subscription `CLOSED` reason is counted the same
way; the session ends and redials on its backoff as before. NOTICE frames
are not counted (they name no event).

Every refusal is tallied per relay (`busy` = transient refusals in the last
hour, the last shape and its time), shown as `status.relay_refusals`; the
first refusal of a shape per relay per hour is logged at WARN
(`relay= shape= retries= reason=`), every repeat at DEBUG. Field shape
behind it: one relay answered `error: database is locked` to a few publishes
a day, and each read as `unreachable` in the log.

### 5.3 Relay size caps (v0.1.6)

The node's own gate stays `DEFAULT_SIZE_BUDGET` (128 KiB of the whole
`["EVENT",...]` message) and the verdict stays: **one accepting relay =
delivered** (owner decision 2026-11-30). What is added is node-local
knowledge and a warning; nothing travels to other seats, no wire change.

**How relays say "too large"** (sources read 2026-11-30; no common prefix
exists, NIP-01 `bec0fc89` names none for size):

| relay | limit (default) | on an oversize event | NIP-11 |
|---|---|---|---|
| strfry `4cd3cf64` | `events.maxEventSize` 65536 (`golpe.yaml` L132) | `OK false "invalid: event too large: N"` (`src/events.cpp` L115) | advertises `maxWebsocketPayloadSize` 131072 (`RelayWebsocket.cpp` L98), NOT the event limit |
| strfry | `relay.maxWebsocketPayloadSize` 131072 | uWS terminates the socket, no OK (`WebSocketProtocol.h` L123) | as above |
| nostr-rs-relay `dbf922f5` | `max_event_bytes` 256 KiB (`config.rs` L328) | `NOTICE "event exceeded max size"`, no OK (`server.rs` L1033) | `max_ws_message_bytes` (`info.rs` L119) |
| khatru `9f99b982` | `MaxMessageSize` 512000 (`relay.go` L45) | close 1009, no OK (gorilla read limit) | none by default |

NIP-11 (`11.md` L117): `max_message_length` bounds the whole message in
bytes; `max_content_length` (L137) the content in characters, inside it.
So the field case - a relay refusing at 64 KiB without advertising it -
is strfry's default.

**Learned** (`molt_net::relay_size`, process-wide per relay URL, like the
refusal tally): an advertised cap (nostr's own `nip11::Limitation` type
reads `max_message_length` and `max_content_length` + the event framing;
when another `limitation` value is out of range for that type, the two
fields are read on their own, so the admission probe's "below 128 KiB =
unusable" check never silently lapses). The admission probe and the first
publish of a frame of at least 16 KiB ask the document in the background;
a failed read is asked again on a later large frame after 1 min, doubling
to 1 h. An observed cap is the smallest message refused for its size. A
size refusal is an `OK false` whose text names the event's or message's
size (`event too large`, `message too large`, `exceeded max size`, ...;
shape `too_large`, permanent, never retried there); any other text keeps
its §5.2 class. A NOTICE naming the size ends the OK wait only for a large
frame (16 KiB and up, larger than anything the relay took): the slot lock
serializes one EVENT -> OK round-trip per relay, so it is this event's,
and without it nostr-rs-relay cost a full publish deadline plus the
breaker; for a small frame it is a leftover and the wait goes on. A
freshly dialed socket dying on such a large frame (khatru, strfry's frame
limit) is an accident the first time - a collapsed circuit, a restart -
and trips the breaker as before; a second one within 10 min is the cap
(source `closed`). A relay that drops an oversize frame without a word (no
OK, no NOTICE, socket open) is indistinguishable from a mute relay: it
trips the breaker as before and teaches nothing. A landing of a frame at
least as large drops a bound it disproves; claims below 4 KiB are not
credible and ignored. Lost at restart; a residual.

**Flagged.** Each publish pool keeps the large frames (16 KiB and up, the
last 64) whose relays split: some took it, some refused it for size -
however late the refusal came. `status.partial_frames` (`total`, the last
16 with bytes, at, landed count, missed relays), `status.relay_caps` (per
group relay: `cap`, `source` nip11|refused|closed, `missed`), and the log line
`relay_size_refused relay= bytes= cap=`. Settings › Nostr relays shows it
on the relay's row: `3 large frames refused`, else `takes up to 63 KiB`
(a cap at or above the node's budget is not shown).

**Warned before sending.** A proposal whose largest frame (the block with
every seat's signature, the lock frame under Strict Order Mode) is larger
than a group relay's known cap still goes; its reply carries
`relay_cap: <KiB>, <relay> takes <KiB>` in `warnings` (never a refusal,
not even on `wiki_edit`, where other warnings refuse), and
`status.oversize_proposals` lists the seat's open ones (sizes measured once per
proposal). A `wiki_edit` dry run carries the same warning. Not a refusal
because the verdict is node-local: another seat may know different caps,
and the shared size verdict stays `DEFAULT_SIZE_BUDGET`.

Pins: `crates/molt-net/tests/relay_size.rs` (the three refusal ways, a
disproving landing, NIP-11), `relay_size::tests`,
`molt-engine/tests/org_effective.rs::a_size_refused_proposal_is_flagged_and_the_next_one_warns`,
`molt-ui` `a_size_capped_relay_says_so_in_the_pool`.

### 5.4 A standing subscription that loses its relays (v0.1.11)

The live 445 subscription (`GroupSub::recv`) ends each quiet slice by
asking its relays: with none `Up` it answers `Deaf("no live relay
connection (0 of n up, reconnecting)")`, which the group inbox turns into
`GroupHealth.deaf` and the channel verdict into `relays: ...` (Degraded).
The next quiet slice with a relay up again, or the next frame, lifts it
(`group inbox hears again`). Before, only a failed window-roll
re-placement said `Deaf`, so a node whose only relay went away read `ok`
(v0.1.10 acceptance run). A cleanly closed socket goes `Down` at once; a
silently dropped flow only at the idle bound (150 s, keepalive 45 s). A
relay `Down` only between two replay pages (`replay_bound`, until the next
page's connect resolves) counts as up here, so a one-relay pool does not
read deaf at every page. A page the relay itself ended is followed by the
next one on the same connection (`delivery_guarantee.md` §23): the relay
stays `Up`. Pins:
`group_runtime::tests::a_standing_subscription_that_loses_its_only_relay_reads_deaf`,
`tests/relay_flood_bound.rs::a_lone_relay_between_replay_pages_does_not_read_deaf`.

A relay's redials after a session ended log `relay connect failed` (or
`relay connect timed out`) at WARN on attempts 1, 2, 4, 8 ... of the
streak and on the first attempt with a reason this streak has not warned
yet, at DEBUG otherwise, with `relay= via= attempt= retry_in_ms=
error=`; `relay connected attempt=` ends the streak. Before, every repeat
of the same error text was DEBUG, so attempts 2 to 5 were invisible (and
two alternating texts warned on every attempt; now once each). Pins:
`tests/relay_diagnostics.rs::{a_redial_streak_logs_at_doubling_attempts,
a_new_redial_reason_warns_at_once}`.

## 6. What the user sees

- Settings → Nostr relays is a dedicated tab with the relay-pool editor: add, remove, reorder (the
  priority), a per-entry confirm toggle, and an onion/clearnet badge derived
  from the URL.
- Confirming a clearnet relay opens a warning that names the concrete
  exposure (the operator sees your subscriptions and, unless Tor is on, your
  IP address) and requires an explicit acknowledgement.
- With no confirmed relay the network state reads honestly as "no relay
  confirmed — not connected", never as an error or a spinner.
- Clearnet relays confirmed while non-onion dialing is switched off are shown
  as exactly that, with the switch next to them — and a join refused over such
  a relay says so per relay, naming the switch and the `clearnet_enabled`
  config key rather than a flat "no relay in common" (§7).
- A pasted join or recovery link lists ITS relays under the link field
  (2026-11-08), each with this node's verdict. A usable relay can be
  deselected; a blocked one is adopted on click (onion: added and
  confirmed; clearnet/local: through the same warning). The pick rides
  `JoinStart.relays` / `RecoverStart.relays` (MCP: `relays` on
  `join_start` / `recover_start`): empty = every relay of the link this
  node can dial, and a picked relay the link does not name or this node
  cannot dial is refused, never dropped (`molt_core::relay::pick_dial_relays`,
  the founding pick's rule).
- Several blocked relays adopt with one `Add all (n)`: onion confirmed,
  every clearnet and local one named in ONE exposure warning with one
  acknowledgement (2026-11-08).
- **Amendment to §0 (user decision 2026-11-08):** a relay a ratified pool
  edit ADDS is written into every member's pool when the block is
  appended live (once per batch, against the pool the batch ends on) -
  onion confirmed, clearnet/local unconfirmed until the
  warning. A rebuild (open, reorg, restore) adopts nothing, so a removed
  relay stays removed. What a node still cannot dial is listed under
  Settings › Nostr relays (`StatusView.missing_relays`).
  Plan: `relay_adoption_followups.md`.

## 7. Keystones

- an empty/unconfirmed pool yields an empty dial set
- an onion relay is dialed automatically; a clearnet relay is not, until
  non-onion dialing is switched on — and that decision survives a restart
- a join whose invite names no dialable relay diagnoses EVERY named relay
  individually (not in the pool / unconfirmed / non-onion dialing off), and
  only calls the pools disjoint when every named relay is genuinely unknown
- `RelayConfirm` on a clearnet URL without `accept_clearnet` is refused
- `ws://` clearnet and malformed URLs are refused at ingest
- priority order survives the config round-trip
- a busy `error:` refusal is asked again and lands, `invalid:` is not, a dead
  connection still reads unreachable (`crates/molt-net/tests/relay_refusal.rs`)
- a size refusal (OK, NOTICE or a close) teaches the cap and flags the frame
  only part of the pool took, which still counts as delivered (§5.3)
