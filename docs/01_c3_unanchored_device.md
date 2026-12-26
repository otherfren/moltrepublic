# C.3: a device the chain does not anchor

**Status: DESIGN DRAFT for discussion, not built; six owner decisions
open (OD1-OD6, §8). Re-checked 2026-12-26; what master gained since the
draft is in §0a.** Lane 5 of
`docs_archive/rejoin/rejoin_completion_plan.md` §D4; gaps 3 and 15; decisions Q2, Q11,
Q12. Line numbers are master `fdadc8ba` (2026-11-29, before N3). Tags:
[VERIFIED] = read in code, file:line in §9; [FROM SPEC] = read in a spec
or a dependency's source; [INFERRED] = reasoned, not executed;
[UNVERIFIED] = a claim this plan could not settle, with the check that would.

## 0. Summary

| | |
|---|---|
| what C.3 fixes | a seat whose only MLS leaf belongs to a device the chain does not anchor, after C.10 could not re-seal its restore: every seat that can prove it says so (`device_unanchored`), the device says so about itself, and two remedies run: **keep this device** (re-anchor the chain to it, no re-key) or **replace it** (a link restore that passes the activity gate while that device is heard) |
| what it does not fix | the field's 17 h: C.10 (built) re-seals that shape, and the rank rule (lane 2) prevents it. The cut stall was not caused by the missing anchor (§1.2) |
| what changes against the plan's one-liner | no bare "remove commit for the leaf the chain does not name". Under today's tree that leaf is the seat's ONLY leaf; removing it leaves the seat leafless, receivers refuse a removal without its re-add (`mls.rs:865-869`), and a removal no chain decision binds is the single-member split `nostr_transport_marmot.md` §5 warns about. The replacement re-key of a link restore is the eviction |
| wire / signed layouts | none. Additive engine-dump fields, one additive status field, a wake reason, at most one new `Command` |
| gap 15 | not an unanchored device; it closes with the rejoin's own re-key. Moves to the branch-choice lane (C.6, dark) |
| size | ≈ 35 agent-h core, + 10 for "keep this device", + 4 for the one-leaf hardening (§7) |

## 0a. On master since the draft

| built | where | effect on this plan |
|---|---|---|
| N3 (v0.1.5) | `crates/molt-engine/src/net/seat_stop.rs` | it stops a device only if its own key anchored the seat on this branch (or is latched final), so D' keeps running: the behaviour OD4 recommends, pinned by `a_restored_device_whose_restore_is_displaced_does_not_stop`. S4's cut test is still missing |
| gap 6's override (v0.1.5) | `cmd_override_restore_hold`, `recover_invite_start { override_hold }` | an operator can already lift `seat still active` by hand, for this seat's own signature and link. S2's waiver would do it on evidence, without that act |
| one seat per commit, never a used KeyPackage (v0.2.0, `bcc94993`) | `crates/molt-net/src/mls.rs`, `used_packages` | closes the re-commit of a merged KeyPackage (§2.4) and the third [UNVERIFIED] item of S0. S6's check of the resulting leaf count is not built |
| wake reasons moved | `crates/molt-core/src/wake.rs` (was `kanban_wake.rs`) | §5, §9 |

## 1. The situation after C.10 (and N3)

### 1.1 The field case, walked through

2-of-3, seats ana, ben, cai; cai restored onto device D' (anchor A').
Old device D (anchor A).

| step | field, v0.1.3 | master `fdadc8ba` (C.10) | + rank rule (lane 2, active) |
|---|---|---|---|
| ana seals `Restored(cai, A')` at h, re-keys (removes D's leaf, adds D') | 17:26 | same | same |
| D merges the re-key | evicted, stops (`seat_evicted`) | same [VERIFIED presence.rs:252-272, lib.rs:2390-2396] | same |
| ben's card sealed at h, lower identity | `Restored` displaced 18:12 | same | `Restored` outranks the card: no displacement |
| displaced card | returns, held `seat still active` (D' is heard) forever | returns with its consent; ana sealed this card and merged its re-key, so only a fork holds it [VERIFIED membership.rs:606-616] | - |
| result | D' in the group, chain anchors A, 17 h | re-seals at h' > h, chain anchors A' | anchored at h |

### 1.2 Why every cut stopped, and what C.3 has to do with it

- A cut needs n-of-n roster signatures; a seat signs with its phrase-derived identity key, which D and D' share. No signing or cut path checks the seat's nostr anchor: the only own-anchor check is `rekey_merged_for` (membership.rs:620-630), a restore gate [VERIFIED by search: `nostr_pk_for_sk` appears there and in two ritual sites only].
- So the missing anchor did not stop D' from signing. D was evicted and stopped; D' "signed nothing". Why D' signed nothing is **not established from the code** [UNVERIFIED]. The same window shows a base holder serving nothing for 20 min (5d) and stuck catch-ups (25); either keeps a seat from signing a cut (5a/5b).
- Consequence: **C.3 is not a cut fix.** It is a consistency fix (chain anchor ≠ group leaf) with real functional cost: every gift-wrap to the seat goes to the working anchor (`projection.rs:130-147`), so an unanchored device misses Welcomes, evidence offers and recovery frames addressed to its seat, and its own gift-wraps map to no seat (`evidence.rs:179-183`) [VERIFIED].
- A trap for N3: if N3 stops any device whose key is not the working anchor, it stops D', the seat's only device in the group, and REPRODUCES the cut stall by design. N3's trigger must stay "a sealed `Restored` of my seat names another anchor than mine, newer than my own admission" (§8 OD4).

### 1.3 What is left for C.3: the ways C.10 fails

| # | shape | why C.10 cannot re-seal | today |
|---|---|---|---|
| F-a | two restores of one seat on two branches (merge design F4); the chain keeps `Restored(A1)`, the MLS digest contest keeps D2's leaf (A2) | the returned card's v2 consent names `prev_anchor` = the pre-restore anchor, which `Restored(A1)` spent: `consent is spent` [VERIFIED verify.rs:513-530]. The rank rule does not order two `Restored` | D2 reads, unanchored; D1 anchored but on the losing MLS branch (deaf) |
| F-b | the card returns more than 1,024 blocks later | `consent is stale` [VERIFIED verify.rs:500-504, molt-core chain.rs:427] | as F-a |
| F-c | the card is withdrawn, declined, or comes back `card=unknown` | nothing to re-seal [VERIFIED sync.rs:1152-1155] | as F-a |
| F-d | the returned card waits for approvers (merge design r1) | not a failure: it seals once m-1 approvers are online | not flagged (§2.2) |

Not C.3: a dead first leaf of C.7 option C. The second restore's re-key removes whatever leaf the seat has (`restore_member` finds it by credential, mls.rs:618-624) [VERIFIED; built in v0.1.6 and pinned by `a_second_rekey_of_one_sealed_restore_replaces_the_dead_leaf`].

## 2. Identification

### 2.1 Facts the design rests on

| fact | tag |
|---|---|
| one leaf per seat in an honest tree: join checks it (`check_tree`, mls.rs:1134-1151); the only commit is `restore_member`, one remove + one add of the same seat (mls.rs:600-665); receivers refuse a removal without its re-add (mls.rs:865-869) | [VERIFIED] |
| receivers do NOT enforce one leaf per seat on a commit: adds are checked for the anchored identity key only (mls.rs:819-832); at runtime start `check_tree` only warns (net/mod.rs:1035-1050). A committer holding two KeyPackages of a seat could add two leaves (since v0.2.0 a commit adds at most one leaf, from a package the seat never used; the leaf count itself is still unchecked) | [VERIFIED] code; [INFERRED] exploit |
| both devices of a seat share credential and signature key; a sender is authenticated as the SEAT, never as a device (mls.rs:765-776) | [VERIFIED] |
| the 445 frame's Nostr author is a fresh key per event (ritual_net.rs:461): it carries no device identity, and comparing it with `nostr_pk` is meaningless | [VERIFIED] |
| neither `ChainChange::Membership` nor the consent bytes carry the KeyPackage (verify.rs:466-507) | [VERIFIED] |
| no commit is bound to a chain decision: `ChainOracle` / `authorize_group_data` are `cfg(test)` (mls.rs:241-249, 913-925); the engine books every merged re-key without a check (delivery.rs:406-419 → recovery.rs:998-1044) | [VERIFIED] |
| C.10's books attribute a merge to an anchor only on positive evidence: a merge proves `(seat, anchor)` when it settles the last owed re-key, single anchor, untainted (recovery.rs:916-933); a rewind inverts it (recovery.rs:978-995) | [VERIFIED] |

So "the leaf the chain does not name" has exactly one operational meaning
without a wire change: **the seat's current leaf was installed by a re-key
this seat attributed to anchor A', and A' is not the seat's working anchor.**

### 2.2 The rule

Computed per seat S about seat X ≠ S, from S's own books; persisted with them.

| input | source |
|---|---|
| `leaf_anchor[X]` = `Proven(A')` when the newest merged re-key of X proved `(X, A')`; `Unknown` when the newest merge proved nothing (tainted, unattributed, settled none); absent before any re-key of X | new record, written in `note_rekey_merged`, carried by the merge step and inverted by `note_rekey_rewound` like the rest of C.10's books |
| `working_nostr_pk(X)` | projection.rs:138 |
| open restore cards of X | `chain.proposal_changes` |

`device_unanchored(X)` holds at S iff `leaf_anchor[X] = Proven(A')`, A' ≠
`working_nostr_pk(X)`, and no open `Restored` card of X naming A' passes
`restore_consent_at(change, head + 1)` (membership.rs:518-539). A card that
can still seal is C.10's to finish (F-d), never flagged.

On X's own device: `own nostr pk ≠ working_nostr_pk(X)`, the group runtime
up, not evicted, and no own open card that can seal. This is the device's
own key against the chain, the one unforgeable observation in the system.

### 2.3 Who can compute it

| seat | evidence | flag |
|---|---|---|
| the coordinator of the displaced restore | applied the block, then merged its own re-key: proven (governance.rs:1293, 1313) | yes |
| a survivor online at the merge, card known | proven via owed or `rekey_ahead_for` | yes |
| a survivor that merged with no card on record, or two cards open | tainted / unattributed: `Unknown` | no (status shows nothing; §5 residual) |
| X's device D' | own key | yes, always |
| X's old device D | evicted, its runtime is down | - |

### 2.4 Threats

| actor | can make the flag show | can suppress it | power gained |
|---|---|---|---|
| relay | nothing it lacks a commit for: proof needs a merged, MLS-authenticated re-key | delay it by withholding commits or cards | none |
| one dishonest seat Y | a false `Proven` at seats that hold an open card of X: Y re-commits X's last KeyPackage (every member saw it in the Add) while that card is open, and C.10 attributes it to the card. This is C.10's documented residual (rejoin plan §C.10, "closed properly only by binding the KeyPackage") [INFERRED]. Since v0.2.0 only with a package not merged before on this branch: a used one is refused | turn proofs into `Unknown` with an extra re-key of X | the same commit, with an unused package, evicts X's live device TODAY, flag or not (`rekey_binding_plan.md` §7, "a member holding the seat's KeyPackage chooses the leaf"). C.3 adds: a false flag waives the activity gate for X (§3); a restore still needs X's phrase (consent, seat proof). Net: noise, no new power |
| the unanchored device | nothing beyond what the phrase gives it | stays silent | none: it holds the phrase |
| a phrase thief whose restore was displaced | - | - | keeps reading until replaced (E2) or forever if the owner never acts; a bare removal would stop it, and costs §3 |

## 3. The command and its authorisation

### 3.1 Options

| | what | evicts the reader | needs | split risk | power | verdict |
|---|---|---|---|---|---|---|
| E1 bare removal | one seat commits `remove(leaf of X)`; the seat is leafless until a restore | at once | receiver rule change at mls.rs:865-869 (refused today, deliberately: else an evicted leaf evicts its evictor), `restore_member` add-only path (mls.rs:620-624 errors with no leaf), a capability gate, and an authorisation | yes: an old build refuses the commit and stays one epoch behind. A receiver re-check against its own chain view splits too (`rekey_binding_plan.md` a1). Fork-proof only with the deciding block bound into the commit and dropped before merge (`nostr_transport_marmot.md` §5) | unilateral without that binding: one seat evicts anyone | **reject now**; alternative with layout cost (§6.2) |
| E1b remove + re-add the anchored device | re-key X back to D1/D | yes | D1's KeyPackage: the one it sent was consumed by its coordinator's re-key (membership.rs:1365-1385), its private init key used for the losing Welcome [INFERRED]. A fresh one = a new request = a link | - | - | collapses into E2 |
| **E2 replace by link** | an operator mints a link for X; the owner restores on any device; the restore's re-key removes the unanchored leaf | when the re-key merges | the activity gate waived for a flagged seat (`restore_gate`, membership.rs:572-591) at mint, request, approve and seal | none: today's restore commit | none new: link (operator), phrase (consent), threshold | **recommended** (Q2's "on an operator's command" = the mint) |
| **E3 keep this device** | D' signs a fresh v2 consent (`prev_anchor` = working anchor, `nostr_pk` = own) and submits a `Restored` card for its own seat; no re-key, its leaf is already in | no reader to evict: the chain follows the group | a self-proposed consented card; the waiver; no owed re-key where the leaf is proven | none: an ordinary consented `Restored` block (verify.rs:423-425: the consent counts, X does not co-sign) | none new: phrase + threshold, as any restore | **recommended, on D's operator's command** (OD1) |

### 3.2 E2, end to end

| step | 2-of-3 (field, F-a) | 3-of-5 |
|---|---|---|
| flag | ana (coordinator of A2) and ben show `device_unanchored cai`; D2 shows its own line; wake `seat_unanchored` once per episode | the coordinator plus every survivor with proof |
| mint | ben mints a link; `restore_gate(cai)` no longer answers `seat still active`: the heard leaf is proven to be A2's | same |
| request, approve | coordinator + cai's consent = m; the gate waiver holds at the coordinator | needs 2 survivors whose waiver holds; a survivor with `Unknown` holds while D2 is heard (residual: stop D2, or E3) |
| seal, re-key | `Restored(cai, A3)` seals; `restore_member` removes D2's leaf, adds D3 | same |
| D2 | merges the re-key: `Evicted`, stops (presence.rs:252-272) | same |
| books | normal owed/settle; `leaf_anchor[cai] = Proven(A3)` = working anchor: flag clears | same |

### 3.3 E3, end to end

| step | 2-of-3 | 3-of-5 |
|---|---|---|
| command | cai's operator on D2: `keep_device` (own seat only) | same |
| card | `Restored(cai, A2)`, fresh v2 consent at head, `prev_anchor` = A1 | same |
| approve, seal | ana's gate: the card's anchor = `leaf_anchor[cai]` → waived; 1 survivor + consent seals | 2 survivors with proof; one holding `Unknown` holds while D2 is heard |
| apply | `note_restored_block`: `rekeyed_for(cai, A2)` is true at proof holders, nothing owed (recovery.rs:874-879); no coordinator → no re-key (`coordinates_restore`, membership.rs:545-565) | a seat without proof owes a re-key that never comes: `restore_unfinished cai` stays there until cai's next restore (residual, §5) |
| D1 (anchored, deaf, if alive) | sees a sealed `Restored` of its seat naming A2: N3 stops it | same |

### 3.4 Who may issue

| act | issuer | binds |
|---|---|---|
| mint (E2) | any seat's operator, as today (`recover_invite_start`, Scope::Seat) | the restore's consent and threshold |
| `keep_device` (E3) | the unanchored device's own operator, its own seat only | consent + threshold |
| bare removal (E1) | not offered | - |

No receiver re-checks chain evidence before merging, because no new commit
exists: E2's commit is today's restore commit, E3 has none.

## 4. Receivers and contests

| item | effect |
|---|---|
| contest rule (eviction, then digest; mls.rs:992-1055) | unchanged. E2's re-key evicts D2; D2 never commits (only coordinators do), so eviction-first is never contested by it |
| winner echo (C.1 stage 1) | unchanged; it carries E2's commit like any re-key |
| `take_rewound` | a rewound E2 re-key inverts `leaf_anchor[X]` with the rest of the step: the flag returns, the waiver holds again |
| `recovery.owed` | E2: one owed, settled by its re-key. E3: owed nothing at proof holders; one never-settled owe at seats without proof (residual) |
| `sealed_restores` | E3's card is a new card id; C.10's exception (`restore_gate_for`) is not involved, the waiver is |
| hardening (OD5) | refuse before merge a commit that leaves any seat with ≠ 1 leaf. Only a malicious commit is refused, so the split it can cause is against a malicious committer, the same class as the anchored-key check at mls.rs:819-832 |

## 5. Surfaces and strings

| surface | content |
|---|---|
| status, per seat | `SeatSync.device_unanchored: bool` (additive, `serde(default)`, skipped when false), beside `restore_unfinished` (sync.rs:1720-1745) |
| status, own device | `StatusView.device_unanchored: bool` |
| log | `device_unanchored seat=<s> anchor=<a'> evidence=proven` once per episode; `device_unanchored_cleared seat=<s>` |
| wake | reason `seat_unanchored`, like `chain_stuck` never switched off by `wake_on` (`CHAIN_STUCK_REASON`, `crates/molt-core/src/wake.rs`), once per (seat, anchor) |
| GUI, Organization › Status › Seats | row line `device not on the chain - restore with a new link`; button opens the existing link flow |
| GUI, own device | notice `this device is not on the chain - keep it or restore`; button `Keep this device` (E3) |
| MCP | E2: `recover_invite_start` unchanged (its "seat still active" sentence gains "unless flagged"); E3: new tool `keep_device` (Scope::Seat, no arguments). Co-equality test covers it |
| read-only key | sees nothing: the read scope is wiki and uploads only (molt-mcp lib.rs:5324-5345) |
| DE strings | `Gerät nicht in der Kette - mit neuem Link wiederherstellen`; `Dieses Gerät ist nicht in der Kette - behalten oder wiederherstellen`; `Gerät behalten` |

Residuals shown nowhere: a seat with `Unknown` shows no flag; an E3 re-anchor
leaves `restore_unfinished` at seats without proof.

## 6. Compatibility and layouts

### 6.1 The recommended path

| item | change |
|---|---|
| roster, chain, checkpoint, consent bytes | none |
| wire (445 frames, gift-wraps, MLS AAD) | none |
| MLS snapshot | none |
| engine dump | additive: `leaf_anchor` per seat, its inverse in the merge step (`DumpedMergeStep`, molt-core) |
| status | additive fields |
| `Command` | E3 adds `KeepDevice` (MCP tool + GUI) |
| v0.1.4 seats | no flag, no waiver: they hold approvals while D2 is heard. E3's card is an ordinary consented `Restored` to them |
| downgrade | the older build drops `leaf_anchor` on rewrite; nothing else |

### 6.2 The alternative that identifies the device in MLS itself

Shape of MDK's account-devices model (§6.3): bind each leaf to its device.

| piece | carrier | cost |
|---|---|---|
| the leaf names its device | a LeafNode extension `(nostr_pk, sig_nostr(leaf encryption key))`: proof of possession of the transport key, which the ritual lacks today | KeyPackage format change; openmls must carry the extension in capabilities [UNVERIFIED in openmls 0.8.1] |
| the restore names its leaf | `kp_hash` in a consent v3 | a consent layout bump + capability gate; closes C.10's attribution residual |
| eviction | E1 with the deciding block's id bound in the commit AAD, checked before merge from the commit's bytes | a new `ChainChange` variant (a wall for older readers) and the R9-class contest questions of `rekey_binding_plan.md` §5 |

Every seat could then compute the flag from the tree alone. ≈ 40-60 agent-h
[INFERRED]. Nothing in §7 depends on it.

### 6.3 Prior art

| source | says | take / leave |
|---|---|---|
| openmls 0.8.1 [FROM SPEC] | `MlsGroup::remove_members` (membership.rs:186), `leave_group` = a Remove proposal another member commits (:228), `leave_group_via_self_remove` needs a non-ciphertext-only wire policy (:273); a committer cannot remove itself | leave: E3 needs no MLS op; ours is ciphertext-only |
| MDK `cgka-engine/src/commit_class.rs` (read via `gh api`, 2026-11-29) [FROM SPEC] | every receiver classifies each commit against its parent state before merge: self-update, SelfRemove-only, same-account (adds or removes leaves of the committer's own account, by value, when the group requires its account-devices component), else admin-required. Admin-required commits rank `privileged` before ordinary ones; a conformance vector "own-device removal loses to admin remove" | take the principle: authority is a pure function of the commit and the parent MLS state, never of a chain lookup. Our admins are m-of-n, so E1 needs a bound chain decision (§6.2). Its device roster lives in the group context: the §6.2 shape |
| NIP-EE `admin_pubkeys` | gates group-data changes to admins | non-enforcing under per-event keys (`nostr_transport_marmot.md` §5) |
| `docs_archive/transport/mdk_evaluation.md` | MDK's `max_past_epochs = 5` vs our 0 | ours keeps a replaced leaf from reading the next epoch: E2's eviction is real |

## 7. Staging

Owner files: `crates/molt-engine/src/net/recovery.rs` (books, flag),
`chain/membership.rs` (gate, E3 card), `chain/sync.rs` (status rows),
`net/presence.rs` (own flag, notice), `wake.rs`, `crates/molt-core/src/lib.rs`
(status, dump, `Command`), `crates/molt-mcp/src/lib.rs`, `crates/molt-ui`
(+ `.slint` via `scripts/dev-ui.sh`), `crates/molt-net/src/mls.rs` (S6 only).

| step | content | red first (name: invariant) | h |
|---|---|---|---|
| S0 | settle the [UNVERIFIED] items: a consented card proposed by the restored seat itself is ingested (E3); `RecoverStart` on a device that holds the workspace | - | 2 |
| S1 | `leaf_anchor`, its inversion, the flag rule, `SeatSync`/`StatusView` fields, log, wake | `a_restore_card_that_cannot_reseal_flags_the_device`: positive evidence flags. `a_correct_restore_is_never_flagged` (re-key before block, displaced and re-sealed, plain): no false flag. `an_unattributed_rekey_flags_nothing`: Unknown never flags. `a_rewound_rekey_withdraws_the_flag`: rewind inverts | 8 |
| S2 | the waiver in `restore_gate` for a flagged seat | `a_flagged_seat_restores_while_its_device_is_heard` (MockRelay, 2-of-3, F-a): E2 seals, the replaced leaf decrypts nothing afterwards, flag clears. `an_unflagged_live_seat_still_refuses_a_link`: B3 holds | 5 |
| S3 | E3 `KeepDevice` (if OD1) | `keep_device_reanchors_without_a_rekey`: epoch unchanged, anchor = device, nothing owed at proof holders, gift-wraps to the seat reach it. `keep_device_is_refused_for_an_anchored_device` | 10 |
| S4 | N3 interplay: the trigger already spares D' (§0a), the cut test is missing | `an_unanchored_only_device_keeps_signing_cuts`: the n-of-n cut seals with D' signing (OD4) | 2 |
| S5 | MCP tool, GUI rows and buttons, EN/DE strings | GUI-logic tests under live-preview; co-equality | 6 |
| S6 | one leaf per seat before merge (if OD5) | `a_commit_leaving_two_leaves_for_a_seat_is_refused_before_merge` (molt-net) | 4 |
| review | independent review against §2-§4, fix round | each finding's test | 8 |
| field | a copy of a real republic: F-a by two coordinators at one height, then E2 and E3 | - | (lane 6) |

Total: core (S0-S2, S4, S5, review) ≈ 31; + S3 10; + S6 4.
C.10, N3 and the rank rule are on master.

## 8. Open owner decisions

| # | question | options | consequence | recommendation |
|---|---|---|---|---|
| OD1 | build "keep this device" (E3)? | yes, on the device operator's command / yes, automatic / no | command: one click keeps the owner's device, no link. Automatic: the chain silently picks the device the MLS contest picked (a value choice without an operator, against Q2's rule). No: every F-a costs a new link | yes, on command |
| OD2 | the eviction verb | reuse `recover_invite_start` with the waiver / a separate `evict_device` tool that mints the same link | same act; a second verb only renames it | reuse |
| OD3 | phrase-less eviction (E1: seat leafless, chain-bound commit) | not now / build with §6.2 | not now: a displaced thief keeps reading until the owner restores. Build: layout, wire, contest work, ≈ 40-60 h | not now |
| OD4 | does an unanchored device keep signing? | yes / stop it like N3 | stop: it is the seat's only device in the group, every cut stalls again (the 17 h by design) | yes |
| OD5 | refuse a commit leaving a seat with ≠ 1 leaf, in this lane | yes / later | yes: closes a two-leaf seat a dishonest committer can build today, no wire change | yes |
| OD6 | gap 15 out of C.3 | move to C.6 / keep | dropped-branch seats are anchored members; their rejoin's re-key ends the old leaf; the choice is dark (branch.rs:16) | move |

Gap 15, for OD6: an abandoned seat refuses governance and restore commands
(branch.rs:40-54) but keeps its leaf, so it reads the kept branch's traffic
until its rejoin re-keys it [VERIFIED; no ingest gate found]. It is a roster
member with an anchor on the kept branch, not an unanchored device. Q2's
automatic exception ("the choice's own coordinator after a rejoin") is
already that rejoin's re-key (`coordinator_rekey`, governance.rs:1313). If a
left-behind seat was restored on the DROPPED branch and kept-branch seats
merged that re-key, §2.2 flags it like any other.

## 9. Code references (master `fdadc8ba`)

| claim | location |
|---|---|
| `restore_member`: anchored-key check, leaf by credential, remove + add, own re-key listed | crates/molt-net/src/mls.rs:600-665 (:605-617, :618-624, :659) |
| decrypt: contest entry, sender roster-key check | mls.rs:749-761, :765-776 |
| add authorisation, replacement check, removal without re-add refused, `Evicted` | mls.rs:819-832, :835-848, :851-869, :893-894 |
| contest, eviction before digest | mls.rs:992-1055 (:1006-1018) |
| `take_rekeyed`, `take_rewound` | mls.rs:1073-1075, :1099-1101 |
| `check_tree` | mls.rs:1134-1151; armed with a warning only: crates/molt-engine/src/net/mod.rs:1035-1050 |
| `ChainOracle`, `authorize_group_data` test-only | mls.rs:241-249, :913-925 |
| `key_package_binding` | mls.rs:1333 |
| 445 frame signed by a fresh key | crates/molt-net/src/ritual_net.rs:455-462 |
| `restore_gate`, `restore_gate_for`, `rekey_merged_for`, `restore_seal_held` | crates/molt-engine/src/chain/membership.rs:572-591, :606-616, :620-630, :636-657 |
| consent judged at a height | membership.rs:518-539 |
| `coordinates_restore`, `coordinator_rekey` | membership.rs:545-565, :1365-1385 |
| gates at request and auto-approval | membership.rs:1174, :906 |
| mint gate | crates/molt-engine/src/net/recovery.rs:1264 |
| heard = MLS frame or presence | recovery.rs:296-307 |
| `note_restored_block`, `settle_owed_rekey`, `rekeyed_for`, `note_rekey_rewound`, `note_rekey_merged` | recovery.rs:861-900, :916-933, :961-963, :978-995, :998-1044 |
| re-key drain, own seat skipped | crates/molt-engine/src/net/delivery.rs:406-419 |
| `Restored` applied → books → coordinator re-key | crates/molt-engine/src/chain/governance.rs:1280-1314 |
| `enter_evicted`; evicted / abandoned command guard | crates/molt-engine/src/net/presence.rs:252-272; crates/molt-engine/src/lib.rs:2390-2396 |
| `return_displaced_restore`, `card=unknown` | crates/molt-engine/src/chain/sync.rs:1133-1172 (:1152-1155) |
| seat status rows | sync.rs:1720-1745; `SeatSync` crates/molt-core/src/lib.rs:9209-9250 |
| consent verify, window, spend, consent-plus-signature | crates/molt-engine/src/chain/verify.rs:466-507, :513-530, :423-425; crates/molt-core/src/chain.rs:427 |
| `working_nostr_pk` (every gift-wrap), `seat_of_anchor` | crates/molt-engine/src/chain/projection.rs:130-147; crates/molt-engine/src/chain/evidence.rs:179-183 |
| branch choice dark, `stopped_when_abandoned`, `enter_abandoned`, `seat_left_by_choice` | crates/molt-engine/src/chain/branch.rs:16, :40-54; crates/molt-engine/src/chain/branch_run.rs:1057-1073, :1080-1093 |
| wake reasons, trigger | crates/molt-core/src/kanban_wake.rs:17-21; crates/molt-engine/src/wake.rs:119-125 |
| `recover_invite_start`, read scope | crates/molt-mcp/src/lib.rs:3243-3258, :5324-5345 |
| openmls removal APIs | ~/.cargo/registry/.../openmls-0.8.1/src/group/mls_group/membership.rs:186, :228, :273 |
| displaced-restore keystones (C.10) | crates/molt-engine/tests/displaced_restore.rs |
| field shape, Q2/Q11/Q12, gaps 3 and 15 | `docs_archive/rejoin/rejoin_completion_plan.md` §A3, §B, §C.10, §F |
| rank rule, r4, F4 | `docs_archive/chain/merge_chain_design.md` §4.4, §4.6 |
| C.1 stage 1, pre-existing KeyPackage residual | `docs_archive/transport/rekey_binding_plan.md` §4.1, §7 |
| group-data commits must be chain-bound before merge | `docs_archive/transport/nostr_transport_marmot.md` §5 |
