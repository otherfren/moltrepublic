# Recovery: survivors approve automatically, the rejoiner sees a checklist

**Status: EXECUTED 2026-08-23 — all seven WPs are on master, tested green.**
Keystones: `nostr_recovery.rs::a_recovery_needs_no_human_approval_when_survivors_are_online`
(3-of-3 recovery, no `Command::Approve`, rejoiner checklist complete —
verified red without WP1), `chain::tests::{a_consented_restore_is_approved_without_a_human,
a_forged_consent_never_auto_signs, a_restore_claiming_a_foreign_anchor_never_auto_signs,
the_coordinator_reports_the_vote_progress_for_a_pending_recovery}`, the
molt-ui checklist mapping + restore-modal state machine tests. Supersedes product decision (1) of
`docs_archive/ritual/recovery_approval_design.md` (membership proposals as
human-approved cards): for a **consented** re-admission the approval is now
automatic; the card remains as a visible record.
**§7e (restore consent v2, 2026-10-11): built.** Keystones:
`verify_tests::{a_v2_consent_replayed_at_another_height_rejects_the_chain,
a_v2_consent_replayed_after_a_cut_rejects_the_suffix,
a_v2_consent_with_swapped_relays_rejects_the_chain,
a_v2_consent_outside_its_window_rejects_the_chain,
a_v1_consent_chain_still_verifies}`,
`membership_tests::{a_v1_consent_is_left_to_the_human_vote,
a_v2_consent_beside_swapped_relays_never_auto_signs,
a_spent_or_stale_v2_consent_is_refused_at_the_coordinator,
a_v1_consent_is_not_cosigned_by_the_coordinator,
a_spent_v2_card_is_swept_from_the_registry,
a_stale_v2_card_is_swept_from_the_registry,
a_swept_v2_card_drops_the_coordinators_pending_recovery,
a_swept_v2_card_keeps_a_live_siblings_pending_recovery,
a_foreign_card_neither_keeps_nor_consumes_the_coordinators_recovery,
a_foreign_restore_block_sets_the_coordinators_recovery_aside,
a_swept_card_that_seals_after_all_still_rekeys,
a_lagging_survivor_registers_and_signs_a_v2_card_on_arrival,
a_seat_without_the_v2_capability_keeps_the_consent_at_v1,
every_seat_announcing_the_v2_capability_mints_a_v2_consent,
the_v2_capability_survives_a_reopen}` (the capability gate), the
molt-core byte pins `restore_consent_v{1,2}_bytes_are_pinned`.

## 1. The field defect

A rejoiner on a m≥3 republic hangs at "Waiting for the surviving members to
approve" until timeout: survivors hold a proposal card on the Organization
surface nobody looks at during a recovery, and nothing tells them to. The
rejoiner cannot see who has approved or how many approvals are missing.
Meanwhile the human vote adds no security (§2) — the minting survivor already
made the only human decision there is.

## 2. Security argument for auto-approval

What a `Membership{Restored}` proposal proves, verifiable on EVERY node:

- The **consent** signature covers `restore_consent_bytes(republic_id, member,
  identity_pk, nostr_pk)` and verifies against the seat's ANCHORED identity
  key — only the holder of the seat's recovery phrase can produce it.
  `verify_chain`/`try_commit` already enforce it block-level, fail-closed.
- `apply_membership` hard-rejects a Restored block that changes the anchored
  `identity_pk` — a re-admission re-keys the MLS leaf, never the roster.
- The single-use ticket + seat proof gate the request at the coordinator; the
  coordinator's human MINT of the recovery link is the human decision.

So for a consented restore, a survivor's approval click attests nothing the
node cannot check itself — the checkpoint precedent applies ("correctness
attestation, not a product decision", `receive_checkpoint_proposal`). The
threshold model is untouched: the block still carries m real position-bound
signatures; a seat = its phrase (product decision 2026-08-01, agents-are-seats).
A stolen phrase defeats manual approval equally (survivors cannot distinguish
the thief), so the click was never a defense.

**Hard rule: auto-sign ONLY what this node verified itself.** A consent-less
(legacy) restore and every `Joined` proposal keep the human card — there a
human voice IS the content. Never trust the proposing coordinator.

## 3. WP1 — engine: auto-approve a verified consented restore

`crates/molt-engine/src/chain.rs`, at the end of
`receive_membership_proposal` (so every wire receipt gets it), a new
`auto_approve_restore(id)`:

1. change is `Membership{op: Restored, member, identity_pk, nostr_pk,
   consent: Some(c)}`; proposal record (if any) still `Proposed`;
2. seat is anchored and `identity_pk` equals the anchored key;
3. `nostr_pk` (when `Some`) is canonical (`molt_net::canonical_nostr_pk`
   round-trips) and **no other seat holds it**;
4. `c` verifies over `restore_consent_bytes` against the anchored key;
5. replay guard (checkpoint pattern): not already signed at head+1;
6. then `chain_sign_and_gossip_approval(id)` + one structured log line.

Coordinator side unchanged (`self_cosign` already signs). Decline stays
possible in the race window; D2 semantics untouched.

Tests (red first, `chain.rs` mod tests, harness of
`a_membership_proposal_is_a_visible_approvable_record`):
- `a_consented_restore_is_approved_without_a_human` — receipt alone puts the
  receiver's verified signature in `pending_sigs`; with the coordinator's
  gossiped sig the block seals at m=3 with no `Command::Approve`.
- `a_consentless_restore_still_waits_for_the_human`.
- `a_forged_consent_never_auto_signs` (wrong key).
- `a_restore_claiming_a_living_seats_anchor_never_auto_signs`.

E2E keystone (`tests/nostr_recovery.rs`): 3-of-3 republic, all survivors
online, petra recovers — completes with **no** `Command::Approve` anywhere.
Red today (hangs), green with WP1.

## 3b. A refused consent waits for a person (2026-12-22)

A seat remembers the v2 consent of a restore card that was withdrawn, that
it declined itself, or that the vote rejected. A card with that consent -
whatever its id, whoever sends it - is registered and open to a vote, but
never signed automatically (`restore left to the human vote
reason=refused_before`). An open twin of the refused card loses the
approval this seat gave it.

- Unchanged: the same card served again, the same consent under another id
  while nobody refused it, a re-base, and a fresh consent.
- The coordinator co-signs the restore it verified itself, as before: that
  request carried a fresh seat proof. So a retry on the SAME link after a
  withdrawal needs the other approvals by hand; a new link needs none.
- Kept in the snapshot (`refused_restores`, and `restore_cards` for the
  open cards), rebuilt from the log after a hard kill, at most 64 per
  seat, dropped once the consent's window has passed (§7e).
- A local rule: the verifier is unchanged, so m-1 seats that do sign still
  seal such a card with its consent. An older build signs it by itself.

## 3a. The `seat still active` override (gap 6, built 2026-11-29)

The B3 hold (`docs_archive/ritual/recovery_ritual.md` §6) holds a restore
on every seat that heard the old device within the window. Owner decision
2026-11-29 (`docs_archive/rejoin/rejoin_completion_plan.md` Q4, option C): **every signer
overrides for itself**. Nothing about an override crosses the wire, no
signed or hashed layout changes, and a peer can neither carry nor trigger
one.

- Until this seat lifts the hold, NO signature of it goes out for that
  card: `sign_blocker` refuses with `held: seat still active - override
  first` on every path that signs (`approve`, auto-approval, the re-signing
  of a standing approval after a re-base, the coordinator's co-signature).
  A plain approve is refused. An
  automatic decision already standing (the coordinator's co-signature)
  stays standing and is signed when the hold lifts: the override, the seat
  going quiet, or C.10's evidence.
- `override_restore_hold { proposal }` (MCP tool; GUI: the card's `The
  running device will be removed` / `Das laufende Gerät wird entfernt`
  behind a confirm `Remove the running device?` / `Laufendes Gerät
  entfernen?` naming `<seat>: last heard <ago>` / `<seat>: zuletzt gehört
  <ago>`) lifts THIS seat's `seat still active` hold on that one open
  `Restored` card: its signature, auto-approval and seal hold then run as
  if that reason were absent. Every other rule stands: consent
  verification and v1-to-the-human, catching up (F2), the settle (F1), the
  threshold m, the sealer line, block-v2 and the rank; `chain diverged`
  holds auto-approval and the seal, not a human or standing signature
  (unchanged).
  Refusals: `unknown proposal`, `not a restore card`, `not held for seat
  still active`, `own seat`, `held by Strict Order Mode`, `already
  rejected/applied`. MCP has no confirm step; the tool description states
  the consequence.
- The minting operator decides the same at mint:
  `recover_invite_start { member, override_hold: true }` (GUI: the same
  button and confirm in the link dialog's `seat still active` state). A
  seat never mints for itself (`own seat`, with or without the override).
  The ticket carries the decision to the coordinator's request check while
  it is live, and the card that ticket proposes inherits it before the
  coordinator's own record and co-signature. A withdrawn run re-arms its
  ticket without the override: a re-run needs a new decision.
- The property: a survivor that heard the old device in the last 120 s
  signs and seals that restore only after its own operator overrides it
  (GUI or a seat-token MCP client, never a peer frame); a survivor that did
  not hear it signs automatically as before. So the overrides needed are
  m-1 minus the survivors that did not hear the device. In 2-of-3 a
  coordinator that does not hear the old device mints without an override,
  and its co-signature plus the consent seal: zero overrides. While held,
  a seat shows `hold: seat still active` and `hold_heard_secs` (MCP
  `list_proposals`, the GUI card line `held: seat still active`);
  `hold_overridden` marks a seat that lifted it, `hold_locked` one under
  Strict Order Mode, where no override is offered.
- One log line per card and seat: `restore_override id= member=`.
- Lifetime: bound to the card's id AND content; a different change
  registered under the id is not lifted. It survives a re-base of the same
  card (same id, same change), so a re-signed approval needs no second
  click, and only while the gate still holds does it matter. Dropped when
  the card closes (sealed, withdrawn, rejected; a displaced restore that
  C.10 reopens under the same id comes back held) and at a workspace close.
  Runtime only: a restart asks the human again. The decision names a device
  that is running NOW; a persisted override would outlive the evidence it
  was made on.
- Under Strict Order Mode the override is not honoured and the signature
  rule above stays off: the lock's subjects and acceptance read the
  unlifted gate on every seat alike (`lock_subjects`, `lock_gate`); a local
  lift there would make seats disagree on a restore's subjects, which needs
  design work first.
- C.10's exemption for a returned restore whose re-key merged here stays
  separate and needs no override (its re-seal signs without one); the old
  device stops once the restore seals (B2 eviction or N3
  `seat_stopped()`); the restore re-key stays ungated by the effect gate
  (E-K), the override fires nothing else.

Pinned: `chain/restore_override_tests.rs` (17) and
`nostr_recovery::a_heard_seat_restores_two_of_three_on_the_minting_override`,
`a_heard_seat_restores_three_of_five_on_two_overrides_not_on_plain_approves`.

## 4. WP2 — the rejoiner's checklist (engine + wire)

The rejoiner sits OUTSIDE the group; only the coordinator can tell it where
the vote stands. New ritual frame (additive, old peers ignore it):

- `molt-net invite.rs`: `RitualMsg::RecoverProgress { member, need: u32,
  roster: Vec<String>, approved: Vec<String> }` — display data, carries no
  authority (the Welcome stays the only thing that finishes a rejoin).
- Coordinator (`molt-engine`): `recover_progress_for(id)` builds the frame
  from `proposal_changes` + `pending_sigs[id].verified` (∪ the consenting
  member) + `rule_m` + the head roster, for a Restored proposal whose member
  has a `pending_recovery` entry. Sent (a) right after
  `verify_and_propose_restore` proposes, (b) on every verified approval
  arriving for that id (`Approved` wire arm), via gift wrap to the change's
  `nostr_pk` (the `coordinator_rekey_nostr` transport pieces). Loopback path:
  not wired (test transport; engine fn is unit-tested directly).
- Rejoiner: `RitualDelivery::Msg(RecoverProgress, sender == coordinator)` in
  the `recovery_rejoin` wait loop → new INTERNAL `Command::NetRecoverProgress`
  → `SessionView.recover: RecoverState` (new, `#[serde(default)]`):
  `{ member, need: u32, seats: Vec<RecoverSeat { member, approved: bool }> }`,
  roster order; reset on `RecoverStart`, kept on Done (shows the full list).
  MCP: `NetRecoverProgress` on the documented INTERNAL list; the session
  surface carries the state co-equally.

Tests: unit — `recover_progress_for` counts consent + verified sigs, roster
order; command — `NetRecoverProgress` respects the generation guard (stale
incarnation dropped, like `NetRecoverNote`); E2E — in the WP1 keystone the
rejoiner's `session.recover` names every survivor approved before Done.

## 5. WP3 — rejoiner UI: the checklist replaces the prose

`ui/app.slint` (the `rv-running` block in the restore wizard) + `molt-ui`:
- one compact header line: `Strings.rv-approvals` = "Approvals {have} of
  {need} - members approve automatically when online." (DE: "Zustimmungen
  {have} von {need} - Mitglieder stimmen automatisch zu, sobald sie online
  sind.") — replaces the "human step / can take a while" prose;
- under it one row per seat (RitualSeat-list pattern, small): dot
  green=approved / gray=pending + name; own seat pre-checked (consent);
- `rv-note` (the minutes ticker) stays as the last quiet line.
- molt-ui: map `SessionView.recover` → `rv-have`, `rv-need`,
  `rv-seats: [RecoverSeatRow]`; clear with the existing rv reset sites.

Tests: molt-ui lib tests over the live-preview stub build (mapping,
localization, reset), per the stub-test recipe.

## 6. WP4 — "A recovery is already running" banner fixes

`app.slint` run-banner row (link step): the goto `AppButton` is top-stuck —
center it (`y: (parent.height - self.height) / 2`, the codebase's own
pattern). Label `rw_join_goto` "Go to it"/"Dorthin" → "Show"/"Anzeigen"
(used by all three banner variants; verb, compact).

## 7. WP5 — follow-up story: restore-from-backup entry in Settings › Backup

The pipeline exists (`Command::RestoreStart { way: "s3", target, secret }`,
hard-verified chain, detached open — `backup_restore_design.md` §4). What is
missing is the entry point the user expects:

- Settings › Backup table: every ORPHAN row (bucket-only workspace) gets a
  compact "Restore" button;
- click → modal asking for the recovery phrase (masked field, paste, cancel/
  restore);
- confirm → `RestoreStart { way: "s3", target: <orphan id>, secret: phrase }`
  and navigate to the Restore screen's run step (`rw-step = 1`), where
  progress/outcome already render; `RestoreFinish` opens the workspace.
- No engine change expected; molt-ui wires the callback + modal state.

Tests: molt-ui mapping test (orphan rows expose the restore affordance,
locals do not), modal state machine test; the engine pipeline is already
pinned by `tests/restore_real.rs`.

## 7a. WP6 — a refused request answers the rejoiner (field log 2026-08-23)

The field showed the missing half of §1: a WRONG PHRASE was refused at the
coordinator (`recovery must re-derive the seat's own identity key`) while
the rejoiner sat out the full 15-minute deadline — indistinguishable from a
dead coordinator. New `RitualMsg::RecoverRefused { member, reason }`
(additive): sent ONLY from `cmd_net_recover_requested`'s validation-error
arm — behind the ticket + PoP gates, so an unknown/spent ticket stays a
silent drop and a probe learns nothing. The rejoiner fails immediately with
the coordinator's reason; the ticket stays unspent (retry with the right
phrase works on the same link). Keystone:
`nostr_recovery.rs::a_wrong_phrase_fails_the_rejoiner_fast_with_the_reason`
(verified red: the old build waits out the timeout).

## 7b. WP7 — the FOUNDER's seat could never recover (field bug 2026-08-23)

The field's `lnInks` refusal with the CORRECT phrase: `start_ritual` anchors
the founder's identity salted with a name-derived workspace id, every joiner
with the fixed "member" tag — and the rejoin task only ever derived the
joiner convention, so `verify_and_propose_restore` refused every founder
recovery ("recovery must re-derive the seat's own identity key"). The
restore path had already solved this (both derivations, verified head
picks); recovery now does the same:

- `RecoveryHandoverV2` gains `identity_pk` (the seat's ANCHORED pk, public;
  additive — old links carry none and keep the legacy joiner derivation);
- `founding::seat_identity(phrase, member, anchored)` resolves the matching
  convention — and refuses a wrong phrase LOCALLY, before any network round
  (bonus: instant feedback, no ticket round-trip);
- `cmd_net_recover_sealed` resolves against the VERIFIED head's anchor
  instead of assuming the joiner convention.

Keystones: `nostr_recovery.rs::the_founders_own_seat_recovers_over_relays`
(red before: the exact field refusal), the split wrong-phrase test (local
fast-fail on a pk-carrying link + the WP6 coordinator answer on a legacy
link), `founding::tests::seat_identity_resolves_both_ritual_conventions`.

## 7c. Follow-up (field, 2026-08-24): a deleted workspace's backups surface

Orphans were classified only when a LISTING RESULT landed — deleting the
local workspace afterwards never reclassified, so its bucket copies showed
no row and no Restore button. The engine now keeps the last real listing
(`State.backup_listing`) and re-runs the classification against the CURRENT
workspace list on every delete and restore/fetch (`reclassify_backups`);
the listing itself still refreshes on entering the Backup tab. Keystone:
`s3_list_backups.rs::a_deleted_workspace_becomes_a_restorable_orphan_without_a_new_listing`.

## 7d. Follow-up (field, 2026-08-24): the Restore button was never visible

The table's column budget (`name-w`) spent the whole row on the five
columns — the trailing Restore button sat beyond it and `clip: true` cut it
off on EVERY build since S7 (the "restore never worked" report), worse
under `ui-scale` (two fixed columns scale, the budget did not). Decision
(user): the affordance moves INTO the local column — a bucket-only row
shows the Restore button where a local row shows its name — and a
double-click anywhere on the row arms the same modal (foreign-key rows
inert). The budget now scales its fixed columns. Keystones (dev-ui chain):
`the_orphan_restore_button_sits_in_the_local_column_and_fits` (geometry at
ui-scale 1.43), `a_double_click_on_an_orphan_row_arms_the_restore_modal`.

## 7e. Restore consent v2 (audit 2026-10-10 #5, #6; decided 2026-10-11)

**Status: built 2026-10-11** (design note written before the code). v1 signs `(republic_id,
member, identity_pk, nostr_pk)` only, yet counts as a full voice: survivors
auto-signed any `relays` beside it (#5), and on m = 2 one member plus a
consent from the public chain sealed a `Restored` at any height, rolling the
seat back to an old anchor (#6).

**Preimage** (`molt_core::chain::restore_consent_bytes_v2`; `F` = le32
length + bytes, as everywhere):

    "molt-restore-consent-v2\0" F(republic_id) F(member) F(identity_pk)
    0x00 | 0x01 F(nostr_pk)          (the block's new anchor, as v1)
    le64(count) F(relay)...          (the block's `relays`, in block order)
    le64(anchor_height)
    F(prev_anchor)

- `relays` is exactly the list the block carries - the ledger entry the
  seat declares. A v2 restore therefore never takes the ratified-pool
  fallback: the coordinator puts the declaration in the block as signed.
- `anchor_height` is the chain height the rejoiner's consent anchors to:
  the head height of the node that minted its recovery link (a total-loss
  rejoiner holds no chain), or its own local head on the detached
  self-service path. The link carries it with `prev_anchor`
  (`ConsentAnchor`, additive on both link shapes).
- `prev_anchor` is the seat's WORKING transport anchor the restore
  replaces (the last `Restored` block's `nostr_pk`, else the founding
  roster's). Loopback anchors are empty, so single use holds only where
  restores carry a transport anchor (every production restore does).

**Carriage.** The consent string is self-describing:
`v2:<anchor_height>:<prev_anchor>:<sig hex>` - decimal height without
leading zeros, `prev_anchor` empty or lowercase hex. A v1 consent stays the
bare signature hex. The string rides `RecoverRequest.consent` and
`ChainChange::Membership.consent` unchanged in shape (no new wire or block
field), so `approval_bytes` binds the height and the previous anchor
through the consent bytes it already signs; a non-canonical rendering is
refused rather than normalized.

**Rules for a v2 consent**, checked on every path - the verifier's full,
suffix and wiki-export walks, the sealer (`try_commit`), the registration
gate (`sealable_membership`), the auto-approver and the coordinator's
ladder (`verify_and_propose_restore`). Rules 1-2 are
`chain::verify::verify_restore_consent`, rule 3 is
`chain::verify::consent_spends` (in `ChainWalk::step` and
`verify_wiki_export`); the live paths run both through
`State::restore_consent_at`:

1. the signature verifies over the v2 preimage against the ANCHORED
   identity key, with the block's own relays;
2. freshness window: `anchor_height < H <= anchor_height +
   RESTORE_CONSENT_WINDOW` (1024 blocks), `H` the block's height (the
   proposal's next height on the live paths);
3. single use: `prev_anchor` equals the seat's working anchor at `H - 1`.
   A sealed restore moves that anchor, so the same consent never seals
   twice, and an older unsealed consent dies with the first restore after
   it. The walk carries the working anchors (checkpoint-v5 `anchors`), so
   full and suffix holders decide identically; the export walk folds them
   from the genesis and every membership block it ships.

Rules 1-2 are block-local (they also gate the tie-break's cheap signature
check); rule 3 needs the walk state.

**Registry.** A registered v2 card that can no longer seal - spent, or
past its window - is dropped from the registry after every head move
(`State::sweep_consented_restores`), so it never holds the seat's
pending cap or R3; its card record is left as it is. The coordinator's
`recovery.pending` entry is bound to the card its request proposed: when
the sweep drops THAT card, the entry moves to `recovery.swept` (one per
seat), so the seat stops counting as in flight while another node's card
for it stays registered. Only a block carrying exactly that card re-keys
with its KeyPackage, from either map. Another card for the seat sealing
re-keys nothing here and sets the pending entry aside the same way; a
swept card a reorg re-serves and seals still gets its Welcome. A v2 consent
anchored at or above the receiver's head (the receiver lags the minter)
is not yet reachable rather than stale: it registers if its signature
verifies at `anchor_height + 1` (rule 3 waits for the sealer), and the
survivor auto-signs once its head reaches the anchor. One anchored a
full window or more above the head is refused.

**v1 acceptance.** A v1 consent keeps verifying byte-identically wherever
it did: the verifier and the sealer still count it as one voice, so every
sealed v1 block and every pre-v2 chain verifies unchanged, and the
coordinator still proposes a v1 request (its seat proof binds the
relays). What changes: no node **auto-signs a v1 consent** - neither a
survivor nor the coordinator, which proposes it without its own
co-signature - it binds neither relays nor position, so it gets the
human card, like a consent-less restore. **v1 cutoff (gap 18, built
2026-11-29):** from the rank activation H = e + 1, the height after the
enabling block (`persistent_chain.md` §7.4), a v1
consent is no voice: the verifier rejects the block (`consent_v1`), no
card registers, a registered one is dropped when H arrives, and the
coordinator mints v2 whatever it heard announced. A returner whose card
is dropped (v1 at H, or a stale v2) is refused `restore consent is v1 -
mint a new one` (or `is stale`); a v1 request after H gets `restore
consent is v1 for <seat> - mint a new one`. A card dropped as spent
refuses nothing: the spent anchor may be the returner's own sealed
restore. The enabling vote of
`height-rank` is signed only once every seat announced
`molt-height-rank-v1`, whose builds all mint v2, so it is the chain
record of "every seat announced v2" (Q8); a local announcement alone
never changes what verifies. Residual (recorded in known debt): below H,
and on a chain that never enables the key, a hostile member holding
m - 1 voices can still seal a block around a v1 consent from the chain.

**New rejoiners emit v2** whenever their link (or the detached reattach
context) carries a `ConsentAnchor`; a link minted by an older build, or
while a seat has not announced the capability (below), carries none, and
the rejoiner falls back to v1 (human approvals).

**Version skew.** An older build cannot verify a v2 consent (its v1
preimage does not match): it refuses the proposal and the block as an
invalid consent, not as an unknown layout, and keeps sealing its own
proposals. Where older builds together hold m voices they extend past
the v2 block and the chain splits until they upgrade.

**Capability gate (decided 2026-10-11, built the same day).** Every seat
announces `molt-restore-consent-v2`
(`molt_core::chain::RESTORE_CONSENT_V2_CAP`) in the `caps` field of its
status frame - the mirror declaration (`docs_archive/files/mirroring.md`
§3.4), sent as soon as its transport is up and every 6 h. Absent field =
not capable, so an older build never counts. The receiver keeps the last
seen list per seat in `WorkspacePrefs.seat_caps` (`prefs.toml`, beside
the presence memory, sealed with it in a phrase-sealed dir; only the
capabilities this build knows, so a peer's list cannot outgrow the prefs
read cap). Every declaration replaces it whatever its mirror `rev` - a
recovered seat restarts that revision - so a later status without the
field withdraws it. A restart keeps it, and so does a
restored backup (`transport.state` never travels, the prefs do), which
is what lets the detached self-service reattach still sign v2. A node puts a `ConsentAnchor` into a recovery link
(or the detached reattach context) only when every OTHER roster seat
announced the capability (`State::consent_anchor_for`; this node runs the
build); otherwise the link carries none and the rejoiner signs v1, which
survivors keep accepting as before (the human card). Conservative choices
the decision left open: the seat being restored counts as well (its last
announcement from before the loss), and a downgrade is seen only from
that seat's next status.

**Freshness window, conservative choice.** 1024 blocks bounds how late a
consent may seal; single use (rule 3) is what closes the replay. A link
whose mint height fell out of the window, or a detached seat more than
1024 blocks behind, is refused at the coordinator
(`restore consent is stale`); a fresh mint fixes it.

## 8. Execution order & landing

WP1 → WP2 → WP3+4 (one window build at the end) → WP5. TDD per WP; commit +
push per WP on master; `cargo clippy --all-targets` clean; final
`cargo build -j 1 -p molt-ui-window -p molt-ui`; then archive this doc with a
status flip and correct `recovery_approval_design.md`'s status note
(decision (1) superseded), `python3 scripts/check-doc-refs.py` after moves.
