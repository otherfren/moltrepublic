# Known debt — the living list (started 2026-08-16)

Status: **OPEN WORK.** The surviving deferred items whose home documents
were executed and archived. One entry per item, with its fix direction;
an item leaves in the change that closes it.

**Order (2026-12-27): useful and small first.**

1. Messages at risk: the first frame of an unheard sender; a reopen
   forgets some of the missing messages; failed resends of a released seq
   are not counted.
2. Small and visible: a fresh share's hold; signs the software renderer
   leaves blank; settings at a large font; replay-built state a snapshot
   does not carry.
3. Useful, more work: one member's height claim can freeze every seat's
   votes; a relay a member rejoined over cannot be voted out.
4. The rest, in no order.

## Replay-built state a snapshot does not carry (2026-11-13)

Found with the lost-votes fix (a snapshot covers the frames the tail
replay would have rebuilt from; the votes now ride the dump). Two smaller
pieces follow the same pattern and are lost at every clean close: the
blocks' DISPLAY stamps (`chain.block_ts`, filled from `Committed`
frames) and this seat's own file-series stamps (`files.series`, from
`FileServed`), so a later want re-queues a whole series instead of
re-announcing it. No longer display only: `restore_never_finished`
(`chain/membership.rs`) and the anchor re-push (`chain/sync.rs`) read
`block_ts` too. Fix direction: the same as the votes - carry them in
`EngineStateDump`, additive.

## A relay a member rejoined over cannot be voted out (2026-12-23)

`set_relays` is refused with "{m} reaches only {relay} - keep it or bridge
it" (`proposals.rs`, `propose_checked`) for a pool without any relay `m` declared.
Cause: only the block that restores a seat writes what it declares
(`chain.member_relays`), and nothing updates it when the member adds relays
later. So the relay of a rejoin stays in the pool until that member rejoins
again. A fix must let a member renew its own declaration, signed and in the
chain; a seat that really reaches only the old relay must stay protected, so
neither dropping the check nor letting others speak for the member will do.

## What a switch by another operator still costs (2026-12-25)

- **A text begun for a republic stays its own until it is sent or
  discarded.** The chat line and the wiki draft do; the Consulate's answer
  and the vault's seal are dropped at the switch.
- **An Organization dialog's draft comes back with its republic.** Name,
  charter, description, relays: today the switch closes the dialog and
  says that the text is gone.
- **An answer asked before a republic closed never lands after it opened
  again.** The window sees a close only in the session it reads, so a close
  and reopen between two reads passes unseen; the engine must count the
  openings.

## Window test groups that need more memory (2026-12-26)

A process with one live-preview window peaks at 1.3 GB; `gui::overlays`
reached 4.8, `diplomacy` and `wallet` 3.7, the vault groups 2.5. Cause unknown.

## Signs the software renderer leaves blank (2026-12-26)

It draws no colour font, so with `[ui] renderer = "software"` (or as the
fallback without OpenGL) these places, where a glyph is the only visible
sign, show nothing: discuss and rescue in the table of decided votes, save
image, adopt relay, delete a tag; the relay choice; the vote per
member; chat reactions and the chat's send and emoji buttons; the task
marks. Fix direction: `EmojiIcon` (`icons.slint`), as in the navigation and
the pane titles; `AppButton.emoji` covers most of them.

## Story 14 remainder - the Wallet's Stage 2

From `docs_archive/ui/mock_todo.md` §14. Memory, Vault, Kanban and the
Wallet's Stage 1 (`docs_archive/chain/wallet_treasury_design.md`, built
2026-10-10) are REAL. Spending (Stage 2, design §8) is unplanned and waits
for all three: `SalLegacyAlgorithm` over `ThresholdKeys<Ed25519>` in a
released monero-wallet, a proof or audit of threshold SA+L, fixed FCMP++
fork heights.

## Robo-Scrum remainder (2026-12-05)

From `docs_archive/robo_scrum/robo_scrum_plan.md`, executed.

- **A recovered seat does not learn the others' marks** until they are
  set again. By design of D1 (marks travel like chat); a re-announce on
  a recovery would close it.
- **The desktop notice "Board changed" fires on every board package.**
  Coalesce or narrow to the three voted events.
- **`read_actions`' board entries (`task`, `wait_due`) have no row in
  the GUI.**
- **A workspace switch from MCP drops a queued GUI draft save** (warn
  logged).
- **The draft flush on quit and the single render per mirror push have
  no test of their own.**
- **Vote load is unmeasured**: recurring work costs two votes a round.

## Upgrade edges found by the v0.1.9 release review (2026-12-08)

- A pending `kanban_ops` card from v0.1.8 shows no content on v0.1.9 and
  can still be approved into a block that does nothing
  (`proposals.rs`, `vote_moot` / `sign_blocker`).
- A retired board op dropped at ingest (`net/ingest.rs`) does not call
  `note_dropped_proposal`; the older proposer sees its card open forever.
- The marks restore refusal (`board/marks.rs`) holds even with the
  Quests feature off.

## Board graph remainder (2026-12-06)

From `docs_archive/robo_scrum/board_graph.md`.

- **A Tab-focused field in a scrolled modal does not scroll into
  view.**
- **The drag ghost is an outline only**, not the card.
- **No culling for large boards.** Every card is drawn; a board of
  several hundred cards is unmeasured (no 300-card test yet).
- **The fold's differential generator never produces a cycle in an
  otherwise accepted package**; only a hand-written test covers
  `waits_for forms a cycle`.
- **A ui-scale change re-lays the graph only on the next render.**
- **A time conditional's time is free text** (`YYYY-MM-DD HH:MM`, UTC),
  no picker.
- **A running board that vanishes whole in a branch switch wakes
  nobody**: the `board` wake compares one package's before and after.

## Wallet Stage 1 - open items (2026-10-10)

- **Manual three-instance walk** (plan §16) not run: founding with the
  purse stage, same address, warning, mining, close/reopen, export/import,
  phrase recovery watch-only, a later enable via the panel. Use isolated
  test data. Ask members what can be spent before opening Receive, whose
  action is needed and how an offline purse differs from an empty one.
  Record where the wording or layout confused them
  ([Wallet UX](../docs_archive/ui/wallet_ux.md)).
- **Retention pin**: while a `.lost` keys file exists, copies older than
  it are kept for good; only a restore or removing the file releases
  them. The dialog offers no restore. Decide on a restore-from-S3 action.
- **Output cap**: `molt_treasury::scan::MAX_OUTPUTS` (50k) never shrinks
  (no spend detection in Stage 1). Dust no longer counts (design §7,
  2026-10-11), but 50k outputs of 0.0001 XMR or more (about 5 XMR spent
  on spam) still stop scanning for good as `daemon fault: too many
  outputs`.
- **Release note, backup version skew** (design §6): an older build
  exports without the keys file and refuses to import a blob carrying it.
  The purse shipped in v0.0.9 without that line; it still has to be said.

## A v1 restore consent still counts as a voice (audit 2026-10-10)

Audit #5, #6 closed for v2 (`recovery_auto_approval.md` §7e). Since
2026-11-29 (gap 18) the cutoff exists: from the `height-rank` activation
H = e + 1 (the height after the enabling block) a v1 consent is no voice
(`persistent_chain.md` §7.4); an existing chain gets it by the enabling
vote. Residual: below H, and on a chain that never enables the key, the
verifier and sealer keep counting a v1 consent, so on m = 2 a hostile
member can still seal a `Restored` around a v1 consent taken from the
chain (rolling the seat's anchor back or rewriting its relays). No node
auto-signs one, the coordinator included. A wiki export bundle does not
apply the cutoff (it need not ship the enabling block); a `Restored` in
it moves no identity key nor any wiki payload.

## Security audit 2026-10-10 - other open items

From `docs_archive/reviews/security_audit_2026-10-10.md` (its accepted
residuals are listed there, not here):

- **#20 homoglyph handles**: new handles are ASCII + ä ö ü ß since
  2026-10-11; ASCII look-alikes (`l`/`I`, `0`/`O`) and already anchored
  rosters remain.
- **Compaction grace charges a clean close to the peer**: a close and
  reopen within one retention window counts against the silent peer's
  ack progress (`log_compaction.md` F4b; predates the grace).

## An unsigned card loses its `rebase` at a hard-kill reopen

From `docs_archive/reviews/supersede_verdict_survives_apply.md` §3: the
reopen dates a card by an own tail signature or by the snapshot's
`chain_height`. A card registered after the last snapshot that this seat
never signed has neither, so a `rebase` the live seat showed reads `null`
after a hard kill (card intact and votable; also every card under a
snapshot written before `chain_height` existed). Fix direction: record
the head height a card registered at in its `Proposed` log frame.

## A wiki base near 512 MiB fails the whole backup

`READ_CAP_WIKI_BASE` and the restore cap (`RESTORE_MAX_BYTES`) are both
512 MiB, and the S3 ticker refuses an over-cap blob as a whole
(`backup.rs`). Since 2026-10-05 the base rides every export, so a
knowledge base near the cap stops ALL backups rather than just its own.
Far beyond the K6 target (100 MiB), hence debt, not a defect. Fix
direction: raise the restore cap with the base's own bound, or ship the
base as its own S3 object beside the blob.

## Which renderer a GPU-less box should ship

From `docs_archive/ui/wiki_pane_performance.md` §4 step 5 / §5 Q1-Q2: the
`[ui] renderer` key exists (`auto` | `software` | `gl`), but nobody has
measured the software renderer against femtovg-on-llvmpipe on the live
Qubes nodes (`SLINT_BACKEND=winit-software` plus
`SLINT_DEBUG_PERFORMANCE=refresh_lazy,console,overlay`), nor run the wiki
on the compiled release build at all. Decide the default from that
measurement; until then `auto`.

## The seat token is all-or-nothing (field report v0.0.2, F5)

One write key admits all seat tools, `delete_workspace` and
`export_workspace` included; the narrower keys are fixed sets (read-only,
and the checker's two tools).
A per-token tool allowlist ("may chat and propose, not exfiltrate or
destroy") is a scope of its own beside them and a design question
against ADR-0007's "one seat, one operator". Not built. The follow-up
report's `[mcp] allow_seed_reveal` knob is the same question in a smaller
coat: refusing `reveal_seed` alone is theatre while `export_workspace`
still carries the seed - a per-token allowlist covers both, a lone knob
covers neither.
Source: `docs_archive/reviews/field_report_v0.0.2_headless_seat.md`.

## A reasoned decline delays the seal (agent round 2, A4)

From `docs_archive/reviews/mcp_agent_friction_fixes_round_2.md` §A4: a
decline with a reason should hold the seal for a moment so the other
voters see it before the threshold closes - a governance question the
republic has to decide (how long, and whether a decline can hold at all).
Not built; everything else of that round is on master.

## Charter features are a hand-rolled column per feature

Every feature key is wired by hand at ~19 sites (wizard grid, both
`CharterView`s, the Organization list, the enable modal's arming
expression + payload string, `mirror.rs` setters) — a fifth key rolled
out on 2026-08-28 and was removed again on 2026-09-03, each direction
touching every site. Fix direction: one `FeatureRow
{key,label,checked,enabled}` model built in Rust from
`Surface::ALL.filter(is_charter_feature)`, rendered by ONE component at
all five sites.

## The consumed-frame ring is in-memory: every start re-decrypts the day window

The 445 subscription names the day's `h` tag with no `since` (`place_req`
clamps a reconnect to cursor − 48 h anyway), so every subscribe replays
the window; `SeenCiphertexts` starts empty per runtime, and each consumed
frame costs one outer AEAD plus a ratchet lookup ending in
`MlsError::Stale` (debug since 2026-09-03). Own echoes and frames sealed
outside the 8-deep exporter ring replay the same way and no ring catches
them. Cost: bounded by `MAX_STORED_EVENTS_PER_REQ` per start, no loss.
Fix direction, if ever: a ring INSIDE `MlsMember` (noted under the member
lock, snapshotted with the ratchet, so it can never run ahead of it) - a
separate file cannot hold that invariant. Open: a v3 snapshot blob strands
a downgraded seat.

## Review 2026-08-25 — the deferred findings

`docs_archive/reviews/code_review_2026-08-25.md` holds the full review (every crate,
eight passes); its CRITICAL/HIGH items were fixed the same night. The items
still OPEN there, by id (each carries its fix direction in the review):

- Chain: C3 residual (a non-logged direct serve).
- Engine: E3 residual (insider system line).
- Ritual/recovery: R4 (design: a survivor capturing a reattaching seat) ·
  R9 residual (`nostr_sk` in the two `Net*Sealed` commands).
- MLS/delivery: M1 residual (`ChainOracle` allowance design) · M2 open half
  (chain-backed commits outrank at the tiebreak, design).
- Transport: T10 residual (test-only cursor API).
- Storage: S1 residual (`openat2` beneath the workspace).
- MCP privileges (section 9): P8 ritual abandon on context switch
  (product) · P10 send-side rate limits.

## The compiled window is invisible to `ElementHandle` (2026-09-06)

`i-slint-backend-testing`'s element queries answer NOTHING against the
generated window: ids, type names, accessible labels and the descendant
walk all read as empty (measured with a diagnostic test in the normal
profile, round-3 fix G1), because the compiled flavour emits element
info only under `SLINT_EMIT_DEBUG_INFO`. So the GUI tests that look an
element up (about 300, 2026-12-26) are `#[cfg(feature = "live-preview")]` and prove the
INTERPRETED window, never the shipped one. Fix direction:
`slint_build::CompilerConfiguration::with_debug_info(true)` in
`crates/molt-ui-window/build.rs` for the dev profile only, then drop the
gates; unmeasured cost on a window build that has no RSS headroom left
(CLAUDE.md, build section) - measure once, alone, before adopting.


## The loopback runtime skips the ratchet-queue rule (2026-11-29)

C.10's proof of a re-key may reach the disk only behind the ratchet that
merged it (`ratchet_queued()`, `net/recovery.rs`). The Nostr group paths
call it; the loopback `NetRuntime` paths do not: the debounced persist
in `net/delivery.rs` (`persist_mls_if_due`, the `net.is_real()` branch)
and the close in `net/mod.rs` (`persist_net_crypto_on_close`, after
`crypto_for_close`). Test transport only, so no shipped seat is
affected; a test that hard-kills a loopback node can see a proof without
its ratchet. Fix direction: call `ratchet_queued()` after a successful
merge on both paths.

## The loopback close keeps the own generation marks (2026-11-30)

The Nostr close writes the exact own generation position with its
snapshot (`persist_close_crypto_blocking`); the loopback `NetRuntime`
close (`crypto_for_close`, `net/mod.rs`) does not, so a clean loopback
reopen skips up to one block of 256 generations. Test transport only.
Fix direction: take `close_snapshot` there as well.

## A fresh share's hold waits for the next status beat (2026-11-29)

`cmd_net_file_shared` (`crates/molt-engine/src/chat.rs`) does not call
`note_mirror_holds_changed`; only the share-failure path does. A new
hold therefore reaches the peers with the next `MirrorStatus` beat: up
to 30 s, or up to about 90 s when an empty status went out just before
(`STATUS_MIN_SECS`). Fix direction: call it on success as well.

## One member's height claim can freeze every seat's votes (2026-11-30)

Found in the lane H review (v0.1.6). A roster member that claims a
height nobody holds keeps every other seat "behind" for good. Closed for
`Committed` in v0.2.0 (`25d36370`): `receive_block_at` notes a claim only
from a block this seat holds or one with m valid signatures. Open:

- A `ChainRequest` sample above the receiver's head is noted as the
  sender's head (`net/ingest.rs`, the `ChainRequest` arm) with a hash
  nobody can check.
- `peers_ahead` (`chain_lag`) then stays > 0: `refuse_a_lagging_vote`
  refuses every approve and decline (since v0.1.5), the open catch-up
  never retires (`catchup_nobody_holds`: `claimed`), and since lane H
  `try_commit` holds every seal (`chain_behind`).

A `Head` claim from the same member replaces the height, so honest
software heals it with its next beacon; a hostile member simply sends
none. Not fixed in lane H: the fix touches the honest "you are behind"
signal on every path above and needs its own tests (about 150 lines).
Fix direction: a claim above head+1 for which N catch-up rounds
(a constant) delivered no verifiable block counts as unheld for
`peers_ahead` and `chain_behind`, and is restored the moment a verified
block above the head arrives from anyone. A seat really behind must
still be told so and still refuse to vote until it caught up. Tests: a
junk claim of 10^12 freezes nothing after the rounds; an honest peer
ahead still holds votes until this seat is level.

## Delivery hardening residuals (2026-12-12)

What `docs_archive/transport/delivery_hardening.md` left; section numbers
are `docs_archive/transport/delivery_guarantee.md`.

- **(e) re-offer what is missing (§25).** Sheets live in memory: after a
  restart, a round serves the whole walk until each audience peer sent a
  sheet; a never-acked heard peer keeps every round whole. A peer whose
  clock stepped back keeps a sheet narrowed to what its sheets agree on
  until its clock passes the held stamp: rounds re-offer more meanwhile.
- **(d) fresh frames first (§18).** A seat on v0.1.5 or older, or one not
  heard since the open, whose floor stands more than 640 positions below
  the log end holds fresh frames behind the walk for everyone. A sender
  that recorded more than 384 positions in such a receiver's last 5 s
  before a hard kill can still lift its `high` past a hole until the
  receiver's first sheet after the reopen.
- **(f) size cliff (§17).** Learned caps live in the process and are
  relearned after a restart (persist them engine-owned in
  `TransportState` if a field run shows the gap); the window shows a
  relay's cap and missed frames, not which proposal missed it
  (`status.oversize_proposals` has it). Nothing re-offers a size-refused
  frame on another path. Small.
- **(h) stall ladder (§19).** A seat that acks steadily over more than
  one step still draws a round per extra step (60 s of acks: 2 rounds).
- **(i) receiver trap (§20).** v0.1.4/v0.1.5 receivers keep it; only
  (d)'s bound protects them; closed by upgrading. A window an older build
  stored over the cap is warned once (`window_high_over_cap`) and needs
  `resync_seat`. Own frames that move no frontier (`Lock*`,
  `BranchChoice*`, `CheckpointServedPart`) wait behind an open hole:
  Strict Order Mode runs slower meanwhile.
- **(k) persisted walk (§23).** The relay's page order and what ended
  each session in the field are still unconfirmed (needs a DEBUG log);
  the stored walk assumes newest first, like the paging. A session that
  dies mid-page re-reads that page. A frame in the epoch hold at a kill is
  not re-read; only the sender's re-offer brings it back.
- **(l) log re-alignment (§24).** A shifted segment that rotated
  before the restart, and a dropped run at the end of a non-active
  segment, are still refused at open.

## Tests leak their temp directories (2026-12-04)

11,005 `.tmpXXXX`
directories (about 520 MB) stood in a 1 GiB tmpfs `/tmp` and an agent's
build died on ENOSPC. Suspects: the hard-kill tests (a killed engine
keeps handles until the process ends) and every test that panics before
its `TempDir` drops. Find the leaking suites by counting `/tmp/.tmp*`
before and after each test binary; until then run long suites with
`TMPDIR` on a disk.

## Wiki meaning search remainder (2026-12-12)

From `docs_archive/wiki/wiki_search.md`, executed.
- No German number on a public benchmark was looked up; §13.2 has only
  the eval corpus's 20 invented de queries.
- The GUI's checking / loading / ready rows are tested from the session
  view only: the engine's test model is a `cfg(test)` pin out of reach of
  molt-ui, and no GUI test loads a real model. Fix direction: a
  test-only pin behind a feature molt-ui's tests can enable.

## Settings at a large font (2026-12-26)

At 990x600 with the 21 px font the tab "Workspace chain history" ends right
of the window (pictures `settings-files-room-*`).

## A reopen forgets some of the missing messages (2026-12-27)

A seat holds messages above a gap in memory only. After a close and a
reopen the held frames are not read again (their generation is spent).
Since v0.2.3 a gap below an accepted frame survives, since the window's
links name it. A gap that only held frames showed does not: `inbound_held`
and `behind` are empty and health reads `ok` until the sender is heard
again; only `chain_lag.silent` names it, once it is silent. Fix direction:
keep the highest seq known per sender with the accept window, additive,
and show the sender as behind until it is reached or given up.
- The 60 s order bound of a missing seq (`GAP_FALLBACK_SECS`) starts over at
  a restart: neither its start nor a release already given is stored.
- After a restart the stand-in predecessor of an envelope with `prev_seq` 0
  (its seq - 1) counts as missing, and holds chat behind it up to 60 s; the
  stored link does not tell it from a named one.

## Failed resends of a released seq are not counted (2026-12-27)

A listed seq is given up after three resends that did not land
(`LISTED_TRIES`). The count runs over `hold.missing` only. After 60 s
(`GAP_FALLBACK_SECS`) the seq moves to `hold.released`, where resends are
answered and asked for again but not counted, so the seq stays owed and
the frontier stays below it. A restart starts the count over. Fix
direction: count for `released` too, and note `resent` there
(`cmd_net_gap_answered`).

## The first frame of an unheard sender sets its window (2026-12-27)

A seat holding no accepted history with a sender takes that sender's first
arriving frame as the baseline (`cmd_net_delivered`), since a rejoiner
enters mid-stream. Relays replay newest first, so frames more than
`ACCEPT_WINDOW_BITS` (1024) seqs below that first one read as already
accepted and are not applied. It takes a seat that went away before it
heard the member once, and more than 1024 of that member's log seqs since.
Fix direction: set the baseline from what the seat is owed, not from
arrival order.

## A replay starts the 7 days of a waiting decline again (2026-12-27)

A decline whose card is not known gives its place up after 7 days here
(`PARKED_DECLINE_MAX_SECS`). The snapshot keeps when it came, the own log
does not: after a hard kill it counts from the replay, so a full park can
drop a decline it had accepted. Fix direction: keep the local time of
receipt in the log entry, additive, and judge by it in the replay.

## A parked reaction is lost by a hard kill (2026-12-27)

A reaction, deletion or receipt that comes before its message waits in
memory (`ParkedRefs`), accepted and acked. A hard kill before the message
comes loses it. Fix direction: log it, or accept it only once applied.

## An own re-key can be logged without its epoch (2026-12-27)

Two ways: a kill between the commit's frame and `transport.state`, written
in that order in one writer step; or a window reset the full writer queue
refused twice, which holds the ratchet back while the commit is logged.
After the next start the outbox sends the commit, the others move on, and
this seat stays an epoch behind: no peer sends it its own commit back. It
needs a restore. Fix direction: at open, an own `MlsCommit` past the stored
epoch is not sent and its re-key is made anew.

## A re-key the disk never takes holds up other restores (2026-12-28)

While the log is behind, the owed Welcome stays `held`, and
`holds_other_welcome` makes every other seat's restore wait. On a disk that
never recovers that lasts until a restart. Fix direction: after a time, go
back to the last stored group state and plan the restore anew; dropping the
held record alone would be unsafe.

## Failed writes beside the log (2026-12-28)

The log writer already retries cursors, windows, ratchet and snapshot
(`delivery_guarantee.md` §31). Check the remaining paths separately.

- **Chain lock.** Failed steps roll back. `lock_amnesia_over` ignores
  the write result. Check it before clearing the import flag.
- **Transport state.** The engine counts a queued update as saved for
  `final_reached`, `link_coordinator`, seat stop, wallet seat and announcement,
  vault status and answers, and fetch and mirror jobs. Keep failed updates
  for retry in the writer arms in `molt-storage/src/lib.rs`.
- **Preferences and display.** A failed write of prefs, name, logo or
  avatar waits for another change. Open rebuilds the images. Retry the rest.
- **Board wakes.** `check_tick` retries the day's count via
  `board_wakes_unwritten`. Check coverage of other wakes and close.
- **Board and wiki drafts, wallet scan.** A failure only logs a warning.
  The engine treats a queued scan as saved. Keep the latest draft or scan
  pending until written.
- **Wallet keys.** Check that callers act on failed writes.
- **Wiki and vault bases, vault payloads.** Removals ignore the writer's
  answer. Keep failed removals pending.
- **Vault epoch, consulate keys and DAO key files.** Trace failure handling
  through the callers. The first two already return a result.

## The engine waits without a limit for the storage writer (2026-12-28)

`append` on a full queue and every `*_blocking` call block the actor. A
file system call that hangs stops the whole engine; a disk that answers
with an error does not. Fix direction: a queue with a backlog state, and
results that come back as messages.

## A cut between two beats counts as heard (2026-12-28)

The last minute of a key run's wait has to be in one piece. `dao_tick` looks
once a second, and the group's health follows its relays by up to one receive
slice (5 s). Every relay gone and back within that shows no gap. Fix
direction: the transport counts its interruptions, and a changed count starts
the minute anew.

## A full log drops the old device's held messages at a re-key (2026-12-28)

A re-key applies what was held back of the seat's old device before its
window is reset. Over the backlog bound (`BACKLOG_MAX`) that landing is
refused, and nobody offers those messages again: the old device is gone.
Fix direction: let these pass the bound; the hold is bounded itself.

## A signature waiting for its height is lost over a restart (2026-12-27)

A vote for a later height waits in `parked_approvals` / `future_approvals`,
in memory only; the log and the snapshot keep its stance without the
signature. The voter signs again when its head moves and serves its open
cards again once it saw this seat return; after a restart too short to be
seen as a return, and with no new block, the vote is missing here. Fix
direction: keep the waiting signatures in the snapshot, additive.

## Waiting approvals have no age and no common bound (2026-12-27)

An approval of a card not known yet keeps its mark in `early_approvals`, 64
per member. Unlike a waiting decline it never ages, and the 1024 ids for
all members do not count it. Past the 64 an approval counts without a mark.
Fix direction: the decline park's age and id bound for both.

## A decline of another payload replaces an early approval (2026-12-27)

On a known card the payload hash is checked before the mark moves. On an
unknown card it cannot be: a decline naming another payload replaces the
member's waiting approval and is dropped when the card lands. Fix
direction: keep both until the card shows which one counts.

## A superseded wiki card can show another reason after a replay (2026-12-27)

Declines that came before their wiki card are replayed before the wiki
base is judged: live the card reads as superseded, after a hard kill as
declined, with another time and name. It is rejected either way. Fix
direction: judge both in one order.
