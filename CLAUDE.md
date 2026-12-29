# Working in moltrepublic

MoltRepublic is a real product (not a demo): a Rust workspace for founding and
running small encrypted "republics"/DAOs over Nostr relays (NIP-EE/Marmot,
`docs_archive/transport/nostr_transport_marmot.md` — the production transport
since N4/N5; loopback stays the test transport), with MLS group encryption
and a Slint GUI. Grow the UI/UX stepwise while
implementing the real thing behind the same contract — never fake behavior a
user could mistake for real.

## Working style

- **Never point at a secret in a tracked artifact.** Naming or describing a
  secret in anything committed — a `.gitignore` comment, a commit message, a
  code comment, a doc — leaks it: it advertises that the secret exists and what
  it is, even when the value itself is elsewhere. Ignore secrets via a **generic
  path with no explanatory comment** (e.g. a bare `/.secrets/` line); keep any
  commit that touches secret handling **generic** (never name the file or its
  contents). When removing a secret from history, the rewrite's own commits and
  messages must not describe what was removed.
- **Nothing from a live republic ever lands in the repo.** No wiki content
  - not a page, a title, a path, a header value, a patch excerpt - and not
  the republic's or its members' names, in code, tests, fixtures, docs,
  commit messages or diagnostics. A live seat is evidence for an issue
  doc only as counts and shapes ("320 of 328 applied cards", "a
  two-path edit"); test fixtures are invented (page `a`, "one" -> "two").
  Anything captured from a live node stays outside the tree.
- **Work directly on master.** The user relies on the session's result being on
  master — other sessions build on it there. Branches/worktrees are short-lived
  tooling only (e.g. isolating parallel agents); merge back to master and delete
  them BEFORE reporting done, and never leave the deliverable on a side branch.
  If a plan document prescribes a branch workflow, this rule wins — raise the
  contradiction with the user instead of silently following the document.
- **Plan first, then act.** For anything non-trivial, lay out the plan (and for
  a security-critical flow, the design doc) before writing code — don't code your
  way into the design.
- **Test-first (TDD).** Write the failing test(s) that pin the behavior, watch
  them fail for the right reason, then implement until they pass. New behavior
  starts as a test, not as code-then-a-test-after. (Applies especially to the
  ritual/crypto/chain — the invariants belong in a red test first.)
- **Proceed on greenlit multi-step work — don't keep asking "weiter?".** Once a
  task is agreed, carry it through; commit at meaningful checkpoints.
- **Never invent a time limit.** Nobody has given you a deadline. "I ran out of
  time" is not a real constraint — it is a decision to stop, dressed up as one.
  When a task list is agreed, work it to the end; if something genuinely cannot
  be finished (blocked, needs a decision, would be unsafe to guess), say THAT
  and name the blocker. The user being away is not a deadline either.
- **Code-review every finished change-set, then land it green on master.**
  After finishing a chunk of work, run a code review over the diff (and fix
  the findings) BEFORE merging; the end state of a session is always
  tested-green on master — never unreviewed, never on a side branch.
- **But for a genuine fork or ambiguity, ask EARLY rather than guess.** The cost
  of a wrong guess in the ritual/crypto/state-model is high; a quick question up
  front is cheaper than building the wrong thing. Only stop for real
  product/design decisions, not for choices with an obvious default.
- Don't invent specs — fetch the real thing (e.g. exact OpenMLS APIs) and
  lock it against the compiler before building on it.
- **Don't hand-roll what a battle-tested library already does.** Before
  building any non-trivial mechanism — a parser, a protocol layer, a crypto
  envelope, a transport, a retry/backoff engine — SEARCH FIRST: is there an
  established crate, or a reference implementation of this very protocol? Look
  it up, read its actual code and API, weigh it, and write the verdict into the
  plan. "We'll implement it ourselves" is a decision that must be *argued*
  (layering, dependency posture, licence, maintenance), never the default
  because it is the fastest thing to start.
  - This rule was written after two CRITICAL bugs shipped in a HAND-ROLLED URL
    host parser (a backslash and a `userinfo@` component made a clearnet host
    classify as `.onion`, defeating the entire privacy gate) — while `url`,
    the WHATWG-correct parser every real client uses, was ALREADY in the
    dependency tree via `nostr`. Hand-rolled parsers fail exactly where the
    real parser disagrees, and that disagreement is the exploit.
  - A design doc dismissing an obvious candidate in one line ("overlaps our
    engine entirely") is NOT research. If a reference implementation exists
    for the protocol being built (for Nostr/NIP-EE: the Marmot MDK,
    `docs_archive/transport/mdk_evaluation.md`), it must be read and evaluated in the
    plan, with the take/leave decision recorded per component.
- **Prefer asking and researching over starting.** During planning it is
  cheaper to look again, research, think, and ask a question than to begin
  coding the wrong thing. A plan that begins with "I'll build X" without a
  paragraph on what already exists is not finished.

## Where documents live

- **`docs/`** — open work ONLY (rule since 2026-08-16). If it is here, it is
  a plan (or part of one) that is not built yet. One level of numbered files
  (`NN_name.md`), the number being the PRIORITY (since 2026-11-29; useful and
  little work comes first); the
  folder listing is the index, no README. A partly built plan goes to the
  archive (status PARTLY EXECUTED) and leaves a REMAINDER file here holding
  only its open items. A doc leaves for the archive in
  the same change that finishes its last open item.
- **`docs_archive/`** — everything else: the current specifications of
  shipping behaviour (the "read first" authorities CLAUDE.md points at),
  ADRs, executed plans, superseded designs (everything SMP/mesh), and
  analysis a decision consumed. The status line at the top says which of
  these a document is — **trust a spec's status, and never build new work
  from a doc marked superseded or executed;** open work lives in `docs/`.

Status lines are load-bearing — a doc claiming "not yet built" for shipped
work costs a planning session. Correct the status in the same change that
lands the work.

The read-first specs of shipping behaviour, all under `docs_archive/`:
`ritual/founding_ritual.md` and `ritual/recovery_ritual.md` (the two
rituals), `chain/persistent_chain.md` (the state model), `chat/chat_bus.md`
+ `chat/chat_threads_lifecycle.md` (temporary topic threads, relay deadlines),
`transport/nostr_transport_marmot.md` + `transport/relay_pool.md` (transport
and the user-owned relay pool), `transport/delivery_guarantee.md`,
`security/mcp-security.md` (the MCP endpoint and the agent's host boundary),
`ui/gui_over_mcp.md` (driving and reading the GUI headless),
`vault/vault_threshold_disclosure.md` (the vault: threshold escrow with an
elected reader), `robo_scrum/robo_scrum_concept.md` (the gated board: boards
of tasks in a voted order, time conditionals, marks, the task graph, agent wakes),
`chain/wallet_treasury_design.md` (the treasury: Stage 1 Monero purse,
founded by an m-of-n DKG, receive and watch only), `consulate/consulate.md`
(requests from external clients, work in progress) with
`consulate/bots_and_customers.md` (messenger bots, their customers and the
delivery of replies by a bridge), `diplomacy/diplomacy.md`
(messages between DAOs and the DAO key, work in progress),
`build/reproducible-builds.md`, and the ADRs under `adr/`.

After moving or renaming any document run **`python3
scripts/check-doc-refs.py`** (exit 0 = clean). Code comments cite doc paths
heavily, so a move silently rots them; the checker resolves every path and
every bare `*.md` mention, and its exception list names why each non-reference
is exempt.

## Architecture (read the workspace `Cargo.toml` header first)

Strict crate layering: a lower crate never depends on a higher one, and there is
**one** command set (`molt_core::Command`) executed in **one** place
(`molt-engine`); every frontend (MCP, GUI) drives that same set as a co-equal
operator. `molt-core` holds the Command/Event/Surface contract and has **no
I/O**. Order: core → config → storage → net → engine → mcp → ui → app;
`molt-vault` (the vault's crypto, pure functions) sits beside them on core
only, used by engine and ui.

The engine is a single-owner actor: command handlers are synchronous and never
await I/O. Off-actor work (transport round-trips, the join ritual) runs in spawned
tasks that feed results back as engine-internal `Net*`/`Command` variants — the
same pattern as the tickers.

## User-facing text: compact and to the point

**Every string a human reads — error messages, run-log lines, toasts, status
copy, log output — states the ONE important thing and stops.** No explanatory
prose around it, no re-teaching the concept, no repeating the fix once per
item. People tire of walls of text within seconds and then read nothing at
all, so a verbose message is not "more helpful", it is *less* read than a
short one.

Concretely:
- Name the fault, not the lecture: `not confirmed` beats `in this node's pool,
  but not confirmed — confirm it under Settings › X (a clearnet or local relay
  needs the exposure acknowledgement)`.
- One item per line, aligned and scannable, when there are several.
- The remedy appears ONCE — in the summary line — not attached to every item.
- Mention a config key or a settings path only where it is the actual missing
  piece, and then just the key.
- Diagnostics in logs are structured fields, not sentences
  (`relay=… via=… error=…`), so they stay greppable and one line long.

This is a REVIEW CRITERION: prose creeping back into a user-facing string is a
finding, the same as a bug.

**No em dash in UI or HTML.** In every string a human sees (Slint labels,
`molt-ui` strings, `landing_page/`) write a plain `-`, never `—` and never
`&mdash;`. Documents under `docs/` are unaffected.

## Conventions that will trip you up

- **clippy is kept at 0, including tests.** `unwrap_used = "warn"` applies to all
  targets — use `.expect("…")` in tests, never `.unwrap()`. `cargo clippy
  --all-targets` must be clean before you commit — run it PER CRATE: at
  workspace level, or for `molt-ui`/`molt-app` in the normal profile, it
  check-builds the 400k-line window module (~11 GiB, measured 2026-09-06),
  so those two get the window build's care (once per change-set, `-j 1`,
  never beside a live run); the live-preview flavour of `molt-ui` is the
  cheap everyday clippy.
- **Co-equality is enforced by a test.** Every `Command` variant must be either
  an MCP tool (`crates/molt-mcp/src/lib.rs::tools()`) or on the documented
  `INTERNAL` list in that file — `co_equality_every_command_is_a_tool_or_documented_internal`
  fails otherwise. Adding a `Command` means updating one of those. Network/ritual
  tasks speaking *to* the engine are INTERNAL (an MCP agent must not be able to
  forge a peer/ritual member); human decisions (approve, propose, confirm) are
  tools on **both** surfaces. Since ADR-0007 the seat token operates the
  MACHINE (`docs_archive/security/mcp-security.md`, "The machine boundary"):
  host posture, any path, the clearnet consent and the recovery phrase are
  all on the surface (a stored workspace's phrase as a pull, `reveal_seed`;
  `read_session` only flags `has_seed`). What stays INTERNAL is only what would let a client
  speak AS someone else - `ui_publish` (the window) and every `net_*`
  channel (the transport/ritual tasks) - plus `as_operator`, which the
  posting tools build from their own arguments. The four stored secrets
  (`mcp_token`, `mcp_read_token`, `s3_secret_key`, `wallet_daemon_login`)
  stay write-only, and the read-only key never sees a phrase, a secret or
  the `wallet` surface.
- **`WorkspaceEvent::Founded`, `SealedRoster`, and `roster_canonical_bytes`
  ripple widely.** Adding a field touches ~15 sites, many of them test harnesses
  that recompute the signed table. `roster_canonical_bytes` is versioned
  (v3 bound each member's `nostr_pk` third anchor (N1), v4 the ratified
  relay pool (R3), and `molt-roster-v5` the ratified FEATURE selection
  (`docs_archive/ritual/charter_features.md`) — **conditionally: `features: None`
  emits v4 bytes byte-identically**, which is what keeps live republics
  verifying), and `molt-roster-v6` each seat's `vault_pk` as a fourth member
  field (`docs_archive/vault/vault_threshold_disclosure.md` §6, conditional
  the same way: a table with no `vault_pk` emits v5/v4 bytes unchanged;
  every new founding is keyed - the vault prepared, enabled at founding
  or by a later `set_features` vote - so only an older founder's table
  stays v5/v4) — bump the tag if you change the byte layout, and update
  every recompute site (founder canonical, `verify_sealed_roster`,
  `verify_seal_proposal`, the tests) together or signatures silently break.
  The same rule holds for its sibling layouts: `molt-republic-id-v2`
  (`molt_storage::republic_id` — le32-length-prefixed + entry-counted, so the
  preimage stays injective for arbitrary field content; never regress it to
  separators) and `molt-chain-checkpoint-v10`
  (`molt_core::checkpoint_canonical_bytes` — both identity tables hash all
  three anchors (v2), the ratified relay pool rides along (v3), the applied
  projection is SUMMARIZED rather than archived (v4, `applied_lww_slot`),
  the WORKING transport anchors ride along too (v5) — without them a cut
  strands every seat that had recovered — the relay LEDGER as well (v6,
  R3b): a cut must not forget who declared which relays — and the ratified
  founding feature set (v7, conditional like roster-v5: a state without one
  hashes as v6), and an applied group for a surface outside the frozen
  `Surface::CHECKPOINT_V7_SURFACES` (v8, conditional: `genesis_base` seeds
  only the frozen six, `fold_one` adds a later surface's group with its
  first entry, so a cut made before that surface existed keeps its bytes
  and its JSON shape; under v8 a presence byte precedes the feature run,
  the group count is explicit, and every group present is hashed, so a
  phantom group fails the signed hash), the wiki folded to one
  commitment entry (v9, `knowledge_base_scale.md` §4.9.3), and `vault_pk`
  in both identity tables (v10, a roster-v6 republic only, enabled or
  only prepared; its cut is its own
  `ChainChange::CheckpointVault` variant, so an older build stops instead
  of hashing differently). A new surface therefore only
  extends `Surface::ALL`, never the frozen set; its first applied block
  strands any seat on a build that predates it (`charter_features.md`
  D1)). Each has byte-pin tests that go red on an unbumped change.
- **Additive-only event evolution.** New `WorkspaceEvent` fields get
  `#[serde(default)]`; an older reader meeting an unknown variant must not write.
- **Chat addressing is by `MessageId` — never reintroduce indices.** Every chat
  message carries a random 128-bit id minted by the sender's engine
  (`chat::mint_message_id`; core stays RNG-free); reactions/deletes/quotes/file
  ops address by id, which is why they can cross the wire and converge. Legacy
  (pre-id) log entries get deterministic synthetic ids at the two ingest choke
  points (`events.rs`: `apply`'s Chat arm + `restore_dump` — the
  `molt-chat-legacy-id` sha256 formula; both must stay identical or the
  determinism keystones break). The id→position map is `State.chat_pos`
  (runtime-only, never persisted). Channels (`ChannelRef`) are *views, never
  boundaries*: exactly one per message, filtering is engine-side on `ReadState`
  (never client-side — co-equality), tags carry no governance meaning, and the
  chat surface's byte-identity fixtures in `molt-core` mod tests pin the legacy
  wire shape — treat a red one as a design stop. Read `docs_archive/chat/chat_bus.md`
  before touching chat/channel code.
- **Loopback mesh (test-only): drain the outbound path, don't `abort()` it.**
  `molt-engine/src/loopback_mesh.rs` + `molt_net::mesh` run on no production
  path (Nostr's 445 runtime needs no per-pair mesh), but the tests lean on
  them: a node's last outbound frame may still sit in the `channel → encrypt →
  send` pipeline when its inbound work is done, and aborting those tasks drops
  it — the peer waits forever (an intermittent, load-dependent deadlock). Drop
  the sender, `.await` the task, abort only the inbound reader.
- **`TransportState` has more than one owner.** `SaveTransport` merges only
  the supervisor's allow-list (the cursors); a field the ENGINE owns gets its
  own writer message (`SaveAccepted`, `SaveVaultAnswers`,
  `SaveWalletAnnounced`, `SaveLinkCoordinator`, the owed Welcomes via
  `SetRekeyWelcomes`) and never
  rides the allow-list, or a stale supervisor clone writes it back.
- **A final block is never replaced where `final-hold` is on**
  (`persistent_chain.md` §7.8): every door that swaps held blocks asks
  `holds_final` first; only a human branch choice outranks it.
- **A new irreversible effect on apply goes through the effect gate**: it
  fires only once `applied_at`/`is_final` say its block is final, and it is
  listed in `effects_waiting` (`docs_archive/chain/persistent_chain.md`
  §7.5).
- **`ChainRequest` has three forms, told apart by `from_height`** against the
  top sample: open request, catch-up request, head statement
  (`docs_archive/chain/persistent_chain.md` §7). A new sender picks its form
  on purpose; only the open request is answered with a report.

## The founding ritual is the security-critical core

Read `docs_archive/ritual/founding_ritual.md` before touching the ritual code:
`founding.rs`, `lifecycles.rs`, `nostr_ritual.rs`, `ritual_member.rs` and
`molt-net/src/ritual_net.rs` (production runs it over relays; loopback is the
fast test twin). Its total-loss twin, the recovery ritual
(`docs_archive/ritual/recovery_ritual.md`; consent + auto-approval in
`recovery_auto_approval.md`), governs `recovery.rs` and `net/recovery.rs` —
read it first there too. Load-bearing invariants — do not weaken them:

- **Sign-what-you-see.** A member recomputes the canonical table from the
  proposal it is shown (`verify_seal_proposal`) and signs *that* — never an
  opaque blob the founder supplied. It checks its own **three-anchor seat**
  `(name, identity_pk, nostr_pk)` is in the roster, that the republic id is the
  content-derived value, and that every OTHER seat's nostr anchor is valid,
  canonical and roster-unique (format+uniqueness are what everyone can verify
  for everyone). The check closes at the GENESIS: `run_ritual_member` compares
  the distributed sealed roster's canonical bytes against the exact bytes it
  ratified — a founder cannot seal a different (even fully self-consistent)
  table than the one everybody signed.
- **One identity, three anchors — bound differently, know the difference.** A
  member's derived Ed25519 key is both its roster identity and its MLS
  credential key; the founder enforces that pairing at join
  (`molt_net::mls::key_package_binding` — the KeyPackage's credential must equal
  the anchored `name` and its signature key the MAC-bound `identity_pk`), which
  also gives Ed25519 proof-of-possession. The **nostr transport anchor**
  (`nostr_pk`, ticket-salted secp256k1) is bound by invite MAC v2 + ingest
  validation (`molt_net::canonical_nostr_pk` at `cmd_net_join_requested` —
  normalize-or-reject, plus cross-seat uniqueness) + the member's own
  sign-what-you-see re-check. It is **NOT MLS-bound and has NO
  proof-of-possession** (the secp256k1 key signs nothing during the ritual) —
  never design N2+ code on the assumption that an anchored `nostr_pk` is a
  possessed key.
- **Tamper-evident charter.** The deliberated name+agenda are bound into the
  signed bytes and the genesis; `verify_sealed_roster` recomputes over them, so a
  founder cannot seal a charter different from what everyone ratified.
- The ritual is **ephemeral** (no disk write before the final seal; crash/cancel
  leaves no trace) and **one-shot** for `CreatePropose` (re-proposing would
  corrupt collected signatures — cancel and re-mint to change the charter).

## The persistent-change chain is the shared state model

Read `docs_archive/chain/persistent_chain.md` before touching
`molt-core/src/chain.rs` or the `molt-engine/src/chain/` module (verify,
governance, projection, checkpoint, membership, sync). The republic's
persistent state is a **single-branch,
threshold-signed commit-block chain** ("git patches"); the founding is block 0.
It is the state-model twin of the founding ritual — load-bearing invariants:

- **Chain persistent changes only; chat + deliberation stay ephemeral.** Blocks
  are the founding, gated `Applied` transitions, and `Membership` changes. Chat,
  reactions, and the propose/approve gossip are *flüchtig* — never blocks. The
  boundary: ephemeral by default; content becomes a block only when a gated,
  threshold-approved change makes it durable republic knowledge.
- **The genesis reuses the roster bytes.** Block 0's `sigs` *are* the founding
  attestations and its `approval_bytes` *is* `roster_canonical_bytes` — do not
  fork a second signing path for it. Genesis is n-of-n; later blocks are m-of-n.
- **Signatures are position-bound.** Members sign over `republic_id ‖ height ‖
  change`, so a block cannot move/reorder/splice without re-signing. A "re-base"
  onto a contended slot means a **new height → the members re-sign**. Below the
  `block-v2` activation `prev` is a structural hash-link only; from it on the
  signature covers `prev` too (`molt-chain-change-v3`), so a tip change at the
  same height re-signs as well.
- **`verify_chain` is hard-reject, all-or-nothing.** Bad sig, broken `prev`,
  height gap, below-threshold, repeated/unknown signer, double-applied proposal,
  forged genesis id → the whole chain is rejected. A partially-trusted prefix
  could fork state, so there is no soft path. Deterministic convergence demands it.
- **Versioned byte layouts, like the roster.** `approval_bytes` /
  `block_link_bytes` carry `molt-chain-change-v2` / `molt-chain-block-v1`; from
  the `block-v2` activation height (`persistent_chain.md` §5.1)
  `approval_bytes_v3` / `block_id_bytes` carry `molt-chain-change-v3` /
  `molt-chain-block-v2` (the identity without the signer set; every identity
  comparison goes through `block_id`, never `block_link_bytes` or struct
  equality) — bump the tag and update `verify_chain` together if you change a
  layout, or signatures silently break. `ChainChange` is additive-only (`WorkspaceEvent`
  rule): an unknown variant must stop a reader from extending the chain.
- **Additive, not an `EventEnvelope` change.** The chain is a *separate*
  structure; the local ephemeral event log (chat + materialized blocks) is
  untouched. Phase 2 is wired: a chain-governed republic runs **real threshold
  governance over the mesh** (`cmd_approve` signs; the engine collects distinct
  signatures and seals a block at *m*, deterministically — the m lowest-named
  signers — then broadcasts it; `crosses_wire` carries `Proposed`/`Approved`/
  `Committed`). The legacy counted simulation is OFF for chain workspaces (guard
  on `is_chain_governed`), and `self.chain.applied` is a *separate* projection
  from the legacy `self.applied` so the two never collide (reads concat them).
  The identity signing key must reach `materialize_workspace` from the ritual
  (`ritual.founder_sk()` / `founding::member_identity`) — re-deriving it from the
  member handle gives the WRONG key (the ritual salts identity with a
  workspace-id string). Phases 3–4 are built as well: catch-up sync
  (`chain/sync.rs` — extend / tie-break / buffer + `ChainRequest`, and the
  anchor bootstrap a coordinator hands a rejoiner) and recovery (the recovery
  ritual, `recovery.rs`).

## Pure-Rust posture — aspirational, with known C exceptions

The crypto stack aims for **pure-Rust, no C toolchain** (rustls-rustcrypto, the
pure-Rust Ed25519, OpenMLS — `k256` sits in the default graph via
`openmls_rust_crypto → hpke-rs-rust-crypto`, pure Rust and unrelated to the
nostr backend below), and MLS/TLS/signatures hold to it. The **DEFAULT build
graph is ring-free** since etappe N-demo (2026-07-30) deleted the SMP cert-pin
verifier. The sanctioned exceptions:

- **`libsqlite3-sys` (C) rides the OPT-IN `embedded-tor` feature** only: arti's
  `tor-dirmgr` depends on `rusqlite` non-optionally, and no arti feature removes
  it. Accepted (2026-07-11 decision) for that opt-in build; the **default build
  never pulls it** (the feature is off by default). See
  `crates/molt-net/Cargo.toml` `[features]`.
- **C `secp256k1` arrives via rust-nostr** (ADR-0002 — deliberately the
  battle-tested C library, NOT k256). In the DEFAULT build since N1 promoted
  `nostr` into src/ for the identity work (`molt-net/src/nostr.rs`, the
  ticket-salted transport anchor); contained to molt-net — roster/chain
  signing stays pure-Rust Ed25519.

Standing guard: the default build must **not silently re-adopt `ring`** —
rust-nostr's relay pool (`nostr-relay-pool` → `async-wsocket`) hard-pins a
ring-flavored `tokio-rustls`; ADR-0005 (2026-07-31) decided against the pool
(N2 drives `tokio-tungstenite` over rustls-rustcrypto + the T4 dialer).
`cargo tree -p molt-net -e no-dev -i ring` must stay empty — enforced by
`crates/molt-net/tests/ring_free_guard.rs` since 2026-07-31.

- **Ring-free means NO process-level rustls default provider.** Our own TLS
  configs pass the rustcrypto provider explicitly, but a dependency that
  calls `rustls::ClientConfig::builder()` (arti's tor-rtcompat does) needs
  `CryptoProvider::install_default()` first, or it PANICS - and the release
  profile is `panic = "abort"`, so v0.0.2 died with SIGABRT on the first
  embedded-Tor dial (field report 2026-09-07). `tor_embedded::ArtiShared::new`
  installs the X25519 rustcrypto provider. The trap that hid it: molt-net's
  DEV-dependency `nostr-relay-pool` enables `rustls/ring`, so every molt-net
  test - the live smoke test included - runs in a graph where rustls
  auto-selects a provider. A graph-shape regression is only caught in the
  BINARY's graph (`crates/molt-app/tests/embedded_tor.rs`, an
  `--features embedded-tor` build).

- **The wiki meaning search (`model2vec-rs` + `tokenizers`) has NO exception.**
  `crates/molt-engine/tests/embedding_c_free_guard.rs` resolves five
  workspace feature sets (default, `embedded-tor`, `ui-testing`,
  `live-preview`, all) plus seven host triples and pins the whole closure
  as `(name, version, source)` with build-script, `links`, proc-macro and
  off-host marks; every crate needs a crates.io checksum in Cargo.lock, and
  its packaged sources are scanned for sockets, native linking, foreign
  `extern` blocks, `asm!`, `Command::new` and shipped C/object files
  against per-crate allowlists. It names whoever flips `esaxx-rs/cpp`,
  `onig` or `hf-hub` back on. Updating a pinned crate (any `cargo update`
  touching it) means reading the new version's build script, shipped
  non-Rust files and features before changing its PIN row.

Keep new code pure-Rust where you can; these are the sanctioned exceptions.

## MLS / OpenMLS + transport-crate specifics

Moved to `crates/molt-net/CLAUDE.md`, which loads only when you work under
that crate: OpenMLS version pairing and API traps, the concurrent-commit
convergence rule, and the reusable test doubles.

## Transport (Nostr in production, loopback in tests) + the delivery guarantee

**Since N4/N5 (2026-08) the production transport is Nostr/NIP-EE**: founding,
join, recovery and the running 445 group runtime all go over relays
(`docs_archive/transport/nostr_transport_marmot.md`; the user-owned relay pool
is `relay_pool.md`, its ratified sharing rules `nostr_transport_marmot.md`
§10.15 — `relay_topology_plan.md` is the EXECUTED plan, not a spec). The SMP
transport and its per-pair mesh machinery were removed in etappe N-demo
(2026-07-30; `docs_archive/transport/mesh/` keeps the designs as history).
What remains beside the Nostr runtime: the queue-shaped `Transport` trait,
the loopback hub — THE test transport, with the hidden
`__spawn_with_reopen_transport` seam for the hard-kill tests — the
supervisor's delivery-guarantee core with a single-queue inbound redial loop,
and the T4 Tor dialer at `crates/molt-net/src/dial.rs` (S3 and the relay
WebSockets use it). `LoopbackTransport` is **permissive** — its queues live in the shared hub,
so any clone can subscribe to any queue; a real transport gates receive on
credentials, so don't lean on that forgiveness. **The delivery
guarantee (2026-07-28, `docs_archive/transport/delivery_guarantee.md`) sits on top of
the transport**: every wire event is at-least-once end-to-end within the compaction
grace. Receivers keep a per-sender `AcceptedWindow` (envelope dedup + the
payload of `MESH_ACK_TAG` control frames, sent debounced after every delivery
— duplicates included, a dup re-arms the ack); the supervisor consumes acks
itself and keeps a monotonic `acked_floor`/`ack_seen` on each outbound
cursor; EVERY supervisor build rewinds proven-acking peers to their floor
under a bumped `resend_epoch` (fresh msg ids — epoch 0 is byte-identical to
the legacy id), and a stalled tail rewinds itself on a 10s..600s backoff,
going loud (send_failed) after 8 fruitless rounds but never silently giving
up. On the 445 runtime a round publishes only while a peer still owed the
tail is heard (2 open rounds per start excepted) and never on a locked-out
seat; the tail stays owed and a heard peer resumes it at once. Resends are always FRESH encryptions (cache evicted on rewind). Old
nodes never ack → they keep exactly the plain cursor behavior. The former
"per-drain MLS persist" gap is closed pragmatically: `persist_mls_if_due`
merges the live ratchet every ≤10s of traffic (riding `record()` and the
1s `NetDeliveryTick`, which also flushes due ACKs and the accept-window
saves — the 30s presence tick alone stretched every "seconds" debounce to
half a minute), so a hard kill regresses the ratchet by seconds and the
rewind-resend outruns the few replay-rejects. The acked floor is a LOG
position (it advances over foreign/commit seqs; only own unacked events
pin it) — an "own-events-only" floor read as a permanently-unacked tail on
every quiet listener. A recovery announce resets the survivor's accept
window for the rejoiner (its fresh incarnation reuses seqs). Sender-ratchet windows are
explicit (out-of-order tolerance `5_000`, forward `100_000` — the openmls
defaults of 5/1000 bricked any leg whose deaf window swallowed more). WP4a's
compaction gates a proven-acking peer on its ACKED floor (unacked tail stays
resendable); the guarantee's horizon IS the WP4a peer grace. Keystones:
`crates/molt-engine/tests/delivery_guarantee.rs` (clean-close + hard-kill,
both verified red-without/green-with).

## Build, test, run

- **Watch the disk (`df -h /home`); at 90 %+ clear stale build output
  before building on.** cargo never prunes: `target/` reached 1.3 TB and
  filled `/home` (2026-10-11, agents died on ENOSPC). Safe to delete
  once no cargo/rustc uses that target dir (check `/proc/<pid>/cwd` and
  `CARGO_TARGET_DIR`): `target/*/incremental` and `target/*/deps` under
  `debug` and `dev-ui/debug`. Keep `target/release` and
  `target/embedded-tor` (a ~40 min rebuild). Worktree agents build their
  own `target/`, so a parallel run multiplies the usage.
- `cargo build` builds the whole workspace including the Slint GUI (slow first
  build). Headless vs GUI is a runtime choice, not a separate build.
- **The Slint-generated window lives in its own crate, `molt-ui-window`, as a
  compile-time firewall** (2026-07-13). **Measured 2026-12-07 (25 GiB box,
  rustc 1.95.0 + Slint 1.17, `cargo build -j 1`, dev profile): the window
  rustc peaks at 11.4 GiB RSS, 5m18s for window + molt-ui, generated module
  59.6 MB.** Before that day's fix it was 22.3 GiB and 161.9 MB: an `opacity`
  on `AppButton`'s root made Slint inline it at every use, and every
  `Theme.<color>` read pasted the whole palette (issue 17). A component whose
  root carries `opacity`, `visible`, a drop shadow or a percentage size is
  inlined at each use; keep those off the root of anything used often. The
  figures below are the history before that fix. `ui/app.slint` compiles to a ~400k-line
  Rust module whose single rustc **peaked at 13.4 GiB RSS / 8m23s — measured
  2026-09-04 on the 15.9 GiB box, rustc 1.95.0 + Slint 1.17, `cargo build -j 1`,
  dev profile, incremental and debuginfo both off per the pins below** (the
  8.66 GiB / 12m50s figure is 2026-08-18, the ~6 GiB / ~4 min one older still;
  re-measure and re-date this line after a toolchain or Slint bump rather than
  trusting it). **THE HEADROOM IS ESSENTIALLY GONE, and it is structural:** the
  generated module grew 60.9 MB (2026-07-24) → 85.5 MB (08-18) → 102.0 MB
  (09-04), +67 % since late July, while the `.slint` SOURCES grew only ~5 %
  since 08-18 — the generator scales superlinearly, so trimming a few hundred
  source lines buys almost nothing. Two OOM kills at 14.1 GiB anon-RSS on
  2026-09-04 were separated from the successful run by ~1 GiB of machine
  weather. If a build dies here, it is capacity, not your change; the cheap
  lever is more SWAP (the peak is one process, and swap keeps the authoritative
  build) — shrinking the module is the weakest one. The RELEASE profile
  (`scripts/build-release.sh`, measured 2026-09-06) sampled 13.97 GiB on the
  same step and needed 8 of the 9 GiB swap; 29m34s end to end. 2026-09-08
  (v0.0.4): OOM-killed twice at 15.9 + 10 GiB swap with ~6 GiB held by other
  processes, built at 15.9 + 18 GiB (`swapon /rw/swapfile2`, not in fstab -
  re-add after a reboot). 2026-09-09 (v0.0.5): built at 15.9 + 17 GiB swap
  with ~2 GiB held by other processes, 39m04s, window rustc peak 12.6 GiB
  RSS, swap 15 of 17 GiB in use at the peak. 2026-11-30 (v0.1.5): 71m50s at
  31 GiB RAM + 33 GiB swap with nothing beside it; the window rustc was
  sampled at 28.6 GiB RSS and still rising (peak not captured), RAM full -
  plan for well over 30 GiB RAM+swap free, not the older figures. 2026-12-08
  (v0.1.9, after the inlining fix): 39m25s, window rustc sampled at 13.5 GiB
  RSS nine minutes in (peak not captured). 2026-12-11 (v0.1.10): 38m49s. 2026-12-13 (v0.1.11): 44m20s, generated
  module 61.0 MB. 2026-12-14 (v0.1.12): 40m46s. 2026-12-16 (v0.1.13, test suite beside it):
  43m54s. 2026-12-24 (v0.2.0, test suite beside it): 68m13s, window
  rustc peak 20.1 GiB RSS, generated module 81.1 MB.
  2026-12-25 (v0.2.1, alone): 49m42s, generated module 92.0 MB; beside the
  window tests it ran out of memory.
  2026-12-27 (v0.2.2): the window from a trial build of the same version was
  reused; the other crates and the final link took 44m07s with `-j 6`.
  2026-12-27 (v0.2.3, engine tests beside it): 66m37s with `-j 6`,
  generated module 103.8 MB.
  2026-12-28 (v0.2.4, other builds and tests beside it): 96m25s with
  `-j 6`, window rustc sampled at 20.5 GiB RSS, generated module 103.8 MB.
  2026-12-28 (v0.2.5, small builds beside it): 58m43s with `-j 6`.
  2026-12-28 (v0.2.6, end of the engine tests beside it): 76m42s with `-j 6`,
  generated module 103.9 MB.
  That cost is paid ONLY when
  a `.slint` file changes; GUI-logic edits (`molt-ui`) rebuild in ~2 s at <1 GiB.
  A SIGKILL during the window compile is the kernel OOM-killer. Three things
  keep it survivable, and only one of them is yours to remember:
  - **The workspace pins `[profile.dev.package.molt-ui-window] incremental =
    false`** (root `Cargo.toml`). Do NOT delete it and do NOT export
    `CARGO_INCREMENTAL=0` on top of it. What the kernel log shows
    (2026-08-21/22): with incremental ON, the SINGLE window rustc was
    OOM-killed three runs in a row at **11.6 / 13.1 / 13.7 GiB anon-RSS** —
    one process each time, no concurrency involved. With the override, two
    consecutive full window rebuilds finished in **9m33s and 8m11s**, and the
    unit's rustc line carries no `-C incremental=` while `molt-ui`'s still
    does — the override is scoped to this one crate, so every other crate
    keeps its fast incremental rebuilds.
  - **The workspace also pins `debug = 0` for that same crate.** Measured
    2026-09-04: worth only ~1.1 % of peak RSS (13.53 → 13.38 GiB) — kept
    because at a margin this thin every hundred MB counts, but do NOT read
    it as the thing that decides: a full build WITH debuginfo finished here
    the same day (11m15s, exit 0, before this pin existed). What decides is
    how much memory the machine has free. Reach for swap, not for another
    profile switch.
  - **Build the window with `-j 1`.** Plain `-j 2` puts the lib and test
    rustc side by side and died by SIGKILL here (2026-08-18, with a second
    session on the box). Never run two window-scale builds concurrently —
    and note that a worktree agent with its OWN target dir is NOT serialized
    by cargo's build lock against a build in the main checkout.

  **`cargo build -p molt-app --features ui-testing` is a SECOND full window
  build** (10m44s, 2026-09-06): the feature changes the window crate's unit
  hash, so the `gui_walk.py` prerequisite costs the same as the authoritative
  build — plan both, never concurrently.
  **Do NOT run the full window build per change-set** (user decision
  2026-09-08): the live-preview chain runs the whole Slint compiler and the
  GUI tests, and that is the pre-commit check. The full build is for a
  release (`scripts/build-release.sh`) or when the user asks. When it does
  run: `cargo build -j 1 -p molt-ui-window -p
  molt-ui` — **one** invocation naming BOTH: `-p molt-ui-window` alone
  resolves a different `slint` feature set, so a solo window build is thrown
  away the moment `-p molt-ui` is built after it
  (`UnitDependencyInfoChanged`, verified 2026-08-21 — it cost a full
  10-minute rebuild). After it, `python3 scripts/check-window-inlining.py`
  fails if a shared control got inlined again (issue 17).
- **GUI iteration goes through `scripts/dev-ui.sh` — NOT the 9-GiB build.**
  It sets `SLINT_LIVE_PREVIEW=1` + the `live-preview` feature chain
  (molt-app → molt-ui → molt-ui-window → `slint/live-preview`, Slint ≥ 1.13):
  slint-build then emits ~2.6k-line interpreter-backed stubs with the identical
  API instead of the ~400k-line module — measured 2026-07-14: a .slint edit
  recompiles in **~2 s at <1 GiB** instead of the full window build. `dev-ui.sh run`
  starts moltd with runtime .slint hot-reload (properties/models/callbacks
  survive a save; an *incompatible* interface change panics the running app —
  restart it, still no recompile). The script uses its own `target/dev-ui`
  cache so the feature set never thrashes the normal build's cache (first fill
  is a one-time full-stack build, but RAM-light). The SAME mechanism runs the
  GUI-logic TESTS in seconds: `CARGO_TARGET_DIR=target/dev-ui
  SLINT_LIVE_PREVIEW=1 cargo test -p molt-ui --lib --features
  molt-ui/live-preview` (2026-08-15: 129 tests in ~11 s incl. build; 180 tests by
  2026-09-03; 283 by 2026-09-06). The whole suite runs in ONE process:
  352 tests at a 347 MB peak (2026-10-05, `--test-threads=1`, 7 GiB box).
  **A GUI test shows its window ONLY via `show_headless(&ui)`** and binds
  the guard (`let _shown = …`; helpers return `(ui, shown)`): a shown
  Slint window keeps its component alive until `hide`, so a bare
  `.show()` left every window resident (~200 MB each in debug) until the
  12 GiB OOM kill that used to force running the suite in shards
  (`tests/gui/window_lifetime.rs` pins both the freeing and the rule)
  — iterate there, and run the expensive window build ONCE per change-set.
  Dev-only: never enable the feature by default in a Cargo.toml. The .slint compiler still runs fully, so
  `dev-ui.sh build` catches .slint errors and API breaks in molt-ui, and
  is the pre-commit check; the full window build is reserved for releases.
- **Driving a REAL node by hand goes over MCP, and needs a relay.** Founding
  refuses without one ("cannot found: no relay configured"), and the suite's
  `MockRelay` lives inside the test process — so there is
  `cargo run -p molt-net --example dev_relay`, which prints a
  `ws://127.0.0.1:<port>` URL and stays up. Then: `moltd --generate-config
  <path>`, set `node.headless = true` plus a scratch `workspace_dir`, start
  it with stdin held open (`tail -f /dev/null | moltd --config <path>` — it
  serves MCP on stdio AND on `[mcp].port`, and exits when stdio closes), and
  talk newline-delimited JSON-RPC to the TCP port with the config's token in
  `initialize`. Two configs on two ports found and join a real republic in
  under a minute; it is the only way to exercise the command surface end to
  end without a window.
  **As a service** (`scripts/moltd.service`, 2026-09-07): `--mcp-tcp` on a
  second port keeps the process up without stdin, `[node] open_on_start`
  opens a workspace with no client (a phrase-sealed one only logs a warning
  and the node stays up), and SIGTERM/SIGINT run the durable close (exit 0).
  Pinned by `crates/molt-app/tests/service.rs`. The log goes to stderr
  and to `<config dir>/logs/<config stem>/` (daily, 7 kept, `[node]
  log_file`); `read_log` and Settings › Error log read it back.
- Before a release: `scripts/check-advisories.sh` (known advisories and why
  each does not apply: `deny.toml`). Fuzz targets: `fuzz/README.md`.
- Tests that need a real network are `#[ignore]`d — the Nostr real-relay PoC
  twin (`crates/molt-net/tests/nostr_relay_poc.rs`), the live-S3 probe, and the
  embedded-tor bootstrap; the founding+join+MLS flow is proven fast over
  loopback in `crates/molt-engine/tests/two_instances.rs`.
- **Never launch a GUI window on `DISPLAY=:0`** — that is the user's own X
  session, and there is no headless display. GUI changes are validated
  without pixels: the Slint compiler (a clean `cargo build -p molt-ui-window
  -p molt-ui`), the headless GUI tests in `crates/molt-ui/src/tests/gui/`
  (the real `AppWindow` against a real engine on `i-slint-backend-testing`
  — element geometry and real mouse events; every test that looks an
  element up — id, type name, accessible label, a click on it — is
  `#[cfg(feature = "live-preview")]`, because the compiled window carries
  no Slint element info (`SLINT_EMIT_DEBUG_INFO` is not set; measured
  2026-09-06: the element tree reads as EMPTY there), so the normal
  profile runs only the property/model tests),
  and `scripts/gui_walk.py`, which brings two real `moltd` nodes up on the
  testing backend (`ui-testing` feature) and reads the window back over MCP
  (`docs_archive/ui/gui_over_mcp.md`).
