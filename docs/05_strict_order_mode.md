# Strict Order Mode: ready to switch on, and able to switch off

**Status: PLAN for discussion, 2026-11-28; line numbers are master 92c202e4;
not approved, nothing built beyond the dark mode (re-checked 2026-12-26,
changes on master in §0a). Scheduled (owner decision 2026-11-28) AFTER
route 3 (`docs_archive/rejoin/rejoin_completion_plan.md` §D4), which shipped in
v0.1.5 except C.3 (`docs/01_c3_unanchored_device.md`).
The mode stays an OPTION per republic, never a replacement of today's
model, and a republic can leave it again.**

Tags: **[VERIFIED in code]** (read on 92c202e4, with file:line),
**[FROM SPEC]** (a document says so, code not checked), **[INFERRED]** (my
deduction), **[KNOWN]** (external protocol knowledge, §3). Seats are
invented (A, B, C). Paths without a crate are under
`crates/molt-engine/src/`.

## 0. Summary

1. "Strict Order Mode" names two designs. **B7** is built and dark: a
   Flexible Paxos lock per height with no signed-layout change
   (`docs_archive/chain/chain_lock_design.md`). **A'** is the rejected rework:
   majority quorums, a v4 layout with ballot and device incarnation
   (`docs_archive/chain/no_split_plan.md` §3.3). The ~310 h of
   `docs_archive/chain/merge_chain_design.md` §4.7 is A'. This plan builds on A'
   (OD1).
2. **Exit, recommended: X1 + X2.** X1: m seats leave by an ordinary value
   that the mode itself decides; no fork, nothing below it undone. X2: a
   consented restore may be sealed with today's quorum (m - 1 survivors +
   consent) under an explicit override, for one height; the mode stays on
   above it.
3. **Arithmetic that shapes the exit** [INFERRED, computed §4.2]: with 2m > n,
   a restore under the mode needs s(n, m) <= m survivors, and any exit
   needs m. So an orderly exit is never possible where a restore under the
   mode is not. "Leave to restore, then re-enter" rescues nothing. Only an
   override (X2) keeps the one-survivor restore.
4. **Price of X2:** the mode's promise becomes "no two blocks at one
   height, except a restore under override, which wins at its height".
   It is as strong as today's restore quorum, no stronger.
5. **Cost:** ~352 agent-hours after route 3 (range 300-420), of which the
   exit is ~74 h. Against the ~310 h figure: route 3 already pays C.3, N3
   and the effect gate (-32 h); the exit adds +74 h.

## 0a. On master since 92c202e4

| shipped | effect on this plan |
|---|---|
| C.1 stage 1, C.10, N3, the effect gate, the rank rule (v0.1.5) | the prerequisites of S3, S5 and X2 are met except C.3; the rank rule is on only where voted (`height-rank`) |
| a survivor's override of `seat still active` (v0.1.5) | refused under the lock (`restore_override_locked`, `chain/membership.rs`) |
| the free-signing fallback waits for answers (v0.1.7, `docs_archive/chain/persistent_chain.md` §7.7) | its residual race is the one only the mode closes |
| `final-hold`, by vote (v0.2.0, §7.8 there) | where it is on, a final block is never replaced: F3, r8 and C4 below hold only without it |

Not covered by this plan yet [INFERRED]: `final-hold` needs every seat's
signature on a cut, against OD9's recommendation (m); and it raises the
final height on the claims of fewer than all seats, so §6's row on D no
longer excludes an X2 restore at a height that is already final somewhere.

## 1. What is built today (dark)

| item | as built | basis |
|---|---|---|
| switch | `CHAIN_LOCK_AVAILABLE = false`; a test seam turns it on per engine | [VERIFIED in code] `chain/lock_wire.rs:30`, `lib.rs:516` |
| activation | the chain decides: lock at head+1 iff the effective feature set at the head holds `chain-lock` | [VERIFIED in code] `chain/lock_wire.rs:486-492` |
| how it is enabled | a `set_features` vote (m of n) naming `chain-lock`; a founding starts without it (seam `__found_locked` only) | [VERIFIED in code] `founding.rs:2724-2730`; [FROM SPEC] wiring plan §11 |
| gates on the enabling vote | own build capable; m >= 2; m < n; no restore card open; every other seat announced `molt-chain-lock-v1` | [VERIFIED in code] `chain/lock_wire.rs:522-560`, `proposals.rs:955-959` |
| switching off | impossible: the feature fold is a union, and a test pins "the lock stays on" | [VERIFIED in code] `chain/projection.rs:211-245`, `proposals.rs:924-952`, `chain/lock_wire_tests.rs:1310-1313` |
| leader choice | first seat of the sealing line (heard, not diverged, sorted by name), restore subjects left out | [VERIFIED in code] `chain/governance.rs:835-846`, `chain/lock_wire.rs:2061-2064` |
| leader starts | the line's first seat opens a ballot for head+1 as soon as its head moves | [VERIFIED in code] `chain/lock_wire.rs:2068-2097` |
| quorums | promises Q1 = n - m + 1; accept need = m, n for a cut, m for a consented restore where m < n | [VERIFIED in code] `chain/lock.rs:54-74`, `chain/lock_wire.rs:419-431` |
| what a seat signs | today's position signature (v2, or v3 with `prev` after block-v2), for the ballot's value only, after its acceptor state is on disk; a failed write sends nothing | [VERIFIED in code] `chain/lock_wire.rs:730-783, 1457`; `chain/lock.rs:166-190` |
| free signatures | refused where this seat holds lock state at the height; a free mark is written first, but only where the chain enabled the mode | [VERIFIED in code] `chain/lock_wire.rs:785-823` |
| stopped leader | k-th seat of the line asks for the block after k x grace, then opens its own ballot; retries back off up to 600 s with jitter; a value a promiser holds is forced | [VERIFIED in code] `chain/lock_wire.rs:2208-2306, 375-385`; test `tests/chain_lock.rs:257` (same change, same height) |
| release rule | a seat trades its lock state at h for a free mark once free seats make a lock decision there impossible | [VERIFIED in code] `chain/lock.rs:76-78, 217-224`; `chain/lock_wire.rs:653-669` |
| verifier and fork rule | mode-blind: `verify.rs` and `sync.rs` contain no lock logic; tie-break and deep reorg run unchanged | [VERIFIED in code] (grep, no lock references in either file) |
| older build, no mode code | drops lock frames, ignores unsigned intents, verifies and folds the blocks | [FROM SPEC] lock design §7, §8 |
| build with the mode dark, chain with the key | signs nothing, says `this republic uses Strict Order Mode - needs a newer build` | [VERIFIED in code] `chain/lock_wire.rs:55, 335-337`; `chain/governance.rs:278-281` |
| tests | 8 relay tests (`tests/chain_lock.rs`), engine tests, seeded simulation, exhaustive explorer | [VERIFIED in code] `tests/chain_lock.rs:231-746`; `chain/lock_sim.rs`, `chain/lock_explore_tests.rs` |
| size | ~4,400 non-test lines | [FROM SPEC] whitepaper §13.3 |

### 1.1 Known halts and forks

| # | shape | state | basis |
|---|---|---|---|
| H1 | the status line's "halt in 2-of-3": two imported (amnesiac) seats of three; the named exit "restore this seat" cannot be decided in that state | open | [FROM SPEC] wiring plan §12 (b), lock design §14 |
| F1 | the status line's "fork": a device restored by the ritual is not amnesiac, although the old device may have accepted at r + 1 (review's 4-seat schedule) | open | [FROM SPEC] wiring plan §12 (c) |
| H2 | a forced cut with a lost seat halts for good (cut needs n) | open | [FROM SPEC] lock design §14 (C-LOW-7, A-F6) |
| H3 | m = n: a seat lost mid-height pins it; not offered | refused at the gate | [VERIFIED in code] `chain/lock_wire.rs:531-536` |
| H4 | colluders reaching need pin a slot no honest seat can complete | residual | [FROM SPEC] lock design §14 |
| H5 | forced-value rule: four versions in six reviews; open decision (a) | open | [FROM SPEC] wiring plan §12 (a) |
| H6 | two founding wallet inits: the leader may pick a card a seat never claimed (2 of 7 runs) | open | [FROM SPEC] wiring plan §9 |
| F2 | a filesystem backup restoring an old lock file can re-promise | residual outside the model | [FROM SPEC] lock design §14 S6 |
| F3 | a pre-activation fork can still displace blocks decided under the lock (fork rule and verifier are mode-blind; activation is the enabling block, not a cut) | not documented as such | [INFERRED] from the two rows "verifier and fork rule" and "activation" above |

### 1.2 Code that contradicts or sharpens the documents

| # | document says | code does | basis |
|---|---|---|---|
| C1 | "the chain decides, not a belief" (lock design §8) | a capable seat promises to any peer's `LockPrepare` without checking that the chain enabled the mode; lock state at a height then makes that height locked for it | [VERIFIED in code] `chain/lock_wire.rs:1565-1588, 581-597` |
| C2 | the free/lock exclusivity per height holds | where the mode is not enabled, a free signature leaves no free mark (W7); with C1 a seat can sign freely and then promise at the same height. Harmless today (nobody sends lock frames on such chains); a trap for any exit | [VERIFIED in code] `chain/lock_wire.rs:796-799`; consequence [INFERRED] |
| C3 | `lock_since` is "the first locked height" | it returns the FIRST enabling block it finds; wrong after an exit and a re-entry | [VERIFIED in code] `chain/lock_wire.rs:497-516` |
| C4 | "finality is immediate" under the mode (no-split plan §5.1) | true only for A' with a cut-anchored activation; the built lock has no finality beyond today's (F3) | [VERIFIED in code] see F3; [FROM SPEC] lock design §14 B-F1 ("only a cut is final") |
| C5 | whitepaper §11/§13.6 and merge design §4.6 call both B7 and A' "Strict Order Mode" / "A" | two designs with different restore quorums, layouts and residuals | [FROM SPEC] both documents |

## 2. Counterarguments first

| # | against building the mode at all | weight |
|---|---|---|
| K1 | ~352 h for a trade the owner rejected once (2026-11-27, the restore cost) | high |
| K2 | with X2 the mode is fork-free except at restores, and restores were the field's split shape (T3/T4 in no-split §1.1). Without X2 a 2-of-3 republic loses the one-survivor restore | high: this is the core tension |
| K3 | two models for ever: route 3 below H and in every republic without the mode, the mode above H. Legacy code cannot be deleted while one republic has not activated (merge design QR4) | high |
| K4 | six review rounds on B7 found defects every time, all in the wiring around a ~250-line core | medium: A' moves the rules into one pure core with a model checker |
| K5 | the sandbox never forks; the benefit shows only over Tor with absent seats, and route 3's field data is not in yet | medium |
| K6 | route 2 (~430 h, merge design §4.3) removes r1 and bounds r8 for every republic and keeps one-survivor restores without an override | medium: the honest competitor |
| K7 | an exit makes the promise conditional (§4.7) | low with X1 alone; real with X2 |

What route 3 already gives, and what only the mode adds
(residuals from `docs_archive/chain/merge_chain_design.md` §4.4):

| residual | route 3 | the mode (A' + X1 + X2) |
|---|---|---|
| r1 displaced card needs its approvers online again | remains | gone above H, except on the losing side of an X2 restore |
| r2 decision superseded for good after a fork | remains | same as r1 |
| r3 effects before displacement | closed by D (re-key excepted) | closed; D stays (§6) |
| r4 restore displaced by a card | closed by the rank rule | rank rule still needed for X2 |
| r5 5f split | closed by the rank rule | no forks above H |
| r6 split in a 2m <= n republic | remains | remains: the mode is not offered there |
| r7 30 healing mechanisms | remain | remain for heights < H; dark above H |
| r8 reorg depth to the last cut | remains | none above a cut-anchored H, except one X2 height |

Verdict [INFERRED]: build it only on the same trigger as route 2 (route 3
field data shows r1/r2 in practice), and then weigh it against route 2.
The mode wins only where members want "nothing ever re-voted" and accept
fewer missing members.

## 3. Prior art for leaving and reconfiguring

[KNOWN] In Paxos state-machine replication (Lamport, "Paxos Made Simple")
a configuration change is itself a command decided in the log, and it
takes effect a fixed number of instances later. Stoppable Paxos (Lamport,
Malkhi, Zhou, 2008) decides a "stop" command; nothing after it is decided
by the old instance, and the next system starts from the decided state.
Raft changes membership by a log entry, with joint consensus (old and new
configuration both needed) during the change. No consensus protocol lets
fewer than a quorum leave safely. Production systems offer operator tools
that may lose committed writes for exactly that case (etcd
`--force-new-cluster`, CockroachDB `unsafe-remove-dead-replicas`), always
explicit, never automatic.

| idea | take / leave | why |
|---|---|---|
| the switch is a value decided by the old protocol (Stoppable Paxos) | TAKE: X1 | the exit inherits the mode's safety |
| effect after a window of alpha instances | LEAVE: alpha = 1 | one height is decided at a time; the next height asks the head |
| joint consensus | LEAVE | we switch protocols, not members; the boundary is one decided block |
| failure-detector or timer exit | LEAVE | a timer may decide when to try, never what is chosen (user rule: no fixed deadlines) |
| operator "unsafe" recovery that may lose a decision | TAKE in narrowed form: X2, restores only | the owner's requirement; recorded on the chain, deterministic outcome |

## 4. The exit

### 4.1 What must hold

| property | statement |
|---|---|
| E-SAFE | among unmodified builds, every height in a mode span has at most one block, except an X2 restore, which wins at its height |
| E-KEEP | a block decided under the mode is never displaced by a block above the exit |
| E-ONE | every seat computes the same mode for every height, full or pruned holder, by chain state only |
| E-LIVE | the exit seals whenever the mode can seal any value |
| E-BACK | a republic can re-enter; the earlier span's records are not needed for it |

### 4.2 The arithmetic

Under A' a restore needs s(n, m) = max(m - 1, n - m + 1, floor((n - 1)/2)
+ 1) survivors plus the consent; the mode needs 2m > n and m < n
[FROM SPEC] no-split §4.3, §3.3. With 2m > n: n - m + 1 <= m and
floor((n - 1)/2) + 1 <= m, so **s <= m** [INFERRED, computed]. Any exit
(the mode's own value, or a free block under today's rules) needs m
signatures. Hence:

| (n, m) | restore today | restore in the mode | orderly exit needs | X2 restore |
|---|---|---|---|---|
| 3, 2 | 1 | 2 | 2 | 1 |
| 4, 3 | 2 | 2 | 3 | 2 |
| 5, 3 | 2 | 3 | 3 | 2 |
| 5, 4 | 3 | 3 | 4 | 3 |
| 7, 4 | 3 | 4 | 4 | 3 |
| 7, 5 | 4 | 4 | 5 | 4 |

[INFERRED, computed from the formula; survivors counted without the
restored seat]

**Consequence:** when the chain is halted because too few seats are
online, no exit can be sealed by any rule, under the mode or today's.
When m seats are online, the mode itself is live for ordinary values
(Q1 = Q2 = m), so the exit is just another value and reintroduces no
fork. The only halts with m seats online are a forced value whose
approvers are gone (approve-to-complete prompt), a forced cut needing a
lost seat (gone with m-cuts, OD9) and imported seats (restore them,
s <= m). None of these needs an exit [INFERRED].

### 4.3 Exit designs

| design | who | when the mode is halted | fork risk | complexity |
|---|---|---|---|---|
| **X1** leave by a value the mode decides | m of n, inside the mode | cannot seal (nothing can, §4.2) | none | low: a value plus a boundary rule |
| **X2** override restore, one height | one survivor operator + m - 2 other survivors + the consent (today's restore quorum) | restores the seat; the mode continues above | a lock block at the same height may lose (rank rule decides) | medium: ballot 0, verifier rule, override command |
| X3 override restore that also ends the mode | as X2 | restores, then today's model | as X2, plus every later height | medium; must persist "left by override" across cuts |
| X4 leave n of n | all seats | never | none | low; useless exactly when a seat is lost |
| X5 leave after T without progress | a timer | yes | full: a timer choosing what is decided | rejected by user rule |
| X6 leave only at a cut | m vote + next cut (n) | never | none | low; a lost seat blocks it for good |

**Recommendation: X1 + X2** [INFERRED]. X1 gives the owner's "can be taken
back" with no new risk. X2 is the only way to keep the one-survivor
restore (§4.2). X3 gives the same restore with a larger loss (every later
height in today's model) and needs extra cut-surviving state; X2's hole
is one height and the mode resumes because the restored device can vote
at once (A' §4.2: a new incarnation starts with an empty record).

### 4.4 X1 in detail

| question | answer |
|---|---|
| who decides | m of n, the mode's own quorum. Same as entering. n of n is refused (X4) [INFERRED] |
| what is decided | a `set_features` card with the next epoch key (OD6): `strict-order-<k>`, odd k = on, even k = off; the mode at head+1 is the parity of the highest k in the effective features. The union fold keeps it deterministic and order-free; nothing is ever removed from the set [INFERRED; union as built `chain/projection.rs:211-245`] |
| gate | k must be current + 1 at propose and approve; an exit card is refused while no span is on. No other gate: an exit must stay possible whenever the mode can decide |
| verifier | tracks the spans like `block_v2_from` (`chain/verify.rs:84-96, 129-141`); a pruned holder reads the highest k from the anchor blob's organization entries, as `blob_block_v2` does (`chain/verify.rs:155-165`). v4 signatures inside a span, v3 outside [INFERRED] |
| boundary | exit block X at height x is decided by the mode, so it is unique. A seat runs today's rules at x + 1 only once its head is X; a seat at head x - 1 still runs the mode at x. No height is half-run among honest seats [INFERRED; mirror of the entry boundary, lock design §8] |
| lock frames above x | a seat whose head is in a free span answers a lock frame by writing a free mark first, then a free `Nack`. Fixes C1/C2 for exits [INFERRED] |
| in-flight rounds | a round at x for another value loses to X (one value per height); its card stays open with its stances, which are signed freely at x + 1 as today (`chain/lock_wire.rs:694-713`) [VERIFIED in code: the mechanism exists] |
| signatures given under the mode | v4, bound to height, prev, ballot and incarnation; valid only in blocks <= x; cannot be pooled with v3 signatures because the verifier picks one layout per height [INFERRED] |
| "nothing applied is undone" | blocks <= x: never displaced by anything above x, since every fork above x has its common ancestor at or above x [INFERRED]. Blocks between the entry and x are final once the entry was anchored at a cut (A' §6: H = c + 1), except an X2 height |
| a cut at the boundary | not needed for safety. The first cut above x lets every seat delete its voting record (records only matter for undecided heights) |
| re-entering | the entry path again (capability, m >= 2, m < n, 2m > n, no restore open), anchored at the first cut above the enabling block (H2 = c + 1). Records start empty: every height below H2 is decided and final, so no amnesia at re-entry [INFERRED]. No cool-down |
| mixed versions | ONE capability `molt-strict-order-v1` covers enter and exit; the mode never ships without its exit. Entry requires every seat to announce it; a rejoiner without it gets no Welcome (A-F2 precedent); the manifest wall refuses a downgrade [FROM SPEC] no-split §6 |
| an older build (no mode) | keeps unknown feature keys (union) [VERIFIED in code] `chain/projection.rs:217-220`; refuses v4 blocks and stops extending [FROM SPEC] no-split §6. After an exit it still cannot pass the v4 span unless it bootstraps from a cut above x [INFERRED] |
| status | `Strict Order Mode off from height <x+1>`; MCP carries the same field |

### 4.5 X2 in detail

| question | answer |
|---|---|
| when | a consented (v2) `Restored` card cannot seal under the mode: fewer than s(n, m) survivors reachable, or an imported seat must be restored and the rest are fewer than s |
| who | the operator of one survivor confirms an explicit override; the other survivors needed (m - 2) approve as usual. Today's restore quorum: m - 1 survivors + consent (`chain/verify.rs:400-447`) [VERIFIED in code: the quorum] |
| what the seat does | records the override durably (drops its own lock state at h, writes a free mark), signs the restore at h with ballot 0, seals with today's quorum |
| verifier | inside a span, ballot 0 is accepted only for a consented `Restored`; anything else at ballot 0 is a hard reject [INFERRED] |
| two blocks at h | a ballot-0 restore beats a mode block by the route 3 rank rule (`Restored` over other); two ballot-0 restores of one seat: lower identity, C.3 evicts the loser's device; any other pair: stop with evidence (no-split §5.4) |
| above h | the mode continues: the survivor and the restored device are m in 2-of-3 and can decide at h + 1 |
| the other side | seats that sealed at h without the survivor (possible only with the old device of the restored seat) lose h and above when they meet the restore; N3 stops the old device when it sees its own restore; their cards return as open cards (C.10 path) |
| effects | the losing side's effects never fired: they were not final (§6) |
| UI and MCP | one command on both surfaces (co-equality); status `restore needs 2 members online - C offline`, then the override `restore with 1 member - a decision C took meanwhile may be undone` |
| no automation | never offered by a timer; only the operator triggers it |

### 4.6 What having an exit costs, said plainly

| exit | the promise becomes | bounded by |
|---|---|---|
| X1 only | unchanged for every height up to x; after x, today's model. m seats choose that, and m seats can already approve any change | nothing more needed [INFERRED] |
| X1 + X2 | "no two blocks at one height among unmodified builds, except a restore under override, which wins at its height". The mode is as strong as the restraint of m - 1 survivors plus one consenting device, which is today's restore quorum | only `Restored`; v2 consent (single use, window, names the replaced anchor); an explicit override on one survivor; visible on the chain (ballot 0) and in every seat's status; deterministic outcome (rank rule); N3 bounds the old device; the effect gate holds the losing side's effects |

### 4.7 Mode states as a table

| state | enters by | leaves by |
|---|---|---|
| off (today's model, route 3) | founding default; an X1 block | an entry vote; active from the first cut above it |
| entering (vote sealed, cut not yet) | entry vote | the cut (then on); route 3 rank decides cut vs card there |
| on | the cut | an X1 block (off from the next height) |
| on, override height | an X2 restore at h | next height: on again |

## 5. Restores under the mode

| case (2-of-3 unless noted) | today | mode, no exit | mode + X1 | mode + X1 + X2 |
|---|---|---|---|---|
| B lost, A and C online | A or C + consent | A and C | same | same |
| B lost, C offline, A alone | A + consent | waits for C | waits (exit needs 2) | A + consent, with override |
| B and C lost | A restores both, alone | halted for good: refound | same | A restores B with override, then A + B restore C under the mode |
| B imported from a backup | votes at once | passive until restored (A + C) | same | A + consent with override if C is away |
| 3-of-5, two lost, three online | 2 + consent | 3 | same | 3 under the mode, no override needed |
| two links for B at once | two branches, lower identity | one `Restored` per height | same | same, unless both are overrides: lower identity, C.3 |

[INFERRED from §4.2, §4.5; the "today" column FROM SPEC no-split §7]

Leaving to restore and re-entering is never needed and never possible
where it would help (§4.2). If the owner wants the mode off after an
override, X1 is the next value the survivor and the restored device
decide.

## 6. Interaction with route 3

| route 3 part | under the mode | basis |
|---|---|---|
| D, the effect gate (`docs_archive/chain/effect_gate_plan.md`) | keep `F = max(cut, every seat reports)` unchanged. A mode block at h can lose only to an X2 restore from a seat whose head is below h; F needs every seat at or above h, which excludes that. Immediate finality only for a republic that refuses X2 (OD3) | [INFERRED] |
| rank rule (cut, `Restored`, other) | required: it decides X2 at mode heights and the cut-vs-card race while entering. Its activation must lie at or below the first mode height | [INFERRED]; [FROM SPEC] merge design §4.4 |
| C.10 displaced restore re-proposed | needed below H and for the losing side of X2; idle above H otherwise | [INFERRED] |
| N3 old device stops on its own restore | prerequisite of X2's bound and of A' §4.2 | [FROM SPEC] rejoin plan §C2 |
| C.3 evict an unanchored device | needed for two X2 restores of one seat | [INFERRED] |
| C.1 stage 1 durable re-key | prerequisite (A' §9): a restore must not be lost to a crash | [FROM SPEC] no-split §9 |

## 7. Staging

Each step starts with red tests; each merge waits for its review gate; a
reviewer gets the code and §4.1, not this plan's conclusions. Hours
include the review and one fix round.

| step | content | red tests first | owner files | after | h (exit share) |
|---|---|---|---|---|---|
| S0 | field harness: toxiproxy recipe, loopback delay layer, fork counter; red baseline on the route 3 release | the baseline shows fork decisions with two proposal ids | `tests/chain_convergence.rs`, scripts | route 3 | 16 |
| S1 | pure core `seal_core` from `chain/lock.rs`; `stateright` model with entry, X1, X2, crash, device loss, import, older seat | E-SAFE with X1 and X2 in the model; mutation: drop the boundary rule, drop ballot 0's restriction, each must give a counterexample | `chain/lock.rs` (moved), new core module | S0 | 48 (10) |
| S2 | v4 layout (ballot, incarnation), verifier spans, ballot 0, byte pins | a v3 signature inside a span rejects; ballot 0 on a non-restore rejects; a pruned holder computes the same spans as a full one | `molt-core/src/chain.rs`, `chain/verify.rs` | - | 32 (6) |
| S3 | engine adapter: frames, durable record, intents, takeover, seal, trace replay | a stopped leader completes the same change; a restarted seat keeps its promise (ported from `tests/chain_lock.rs`) | `chain/lock_wire.rs` (replaced), `chain/governance.rs` | S1, S2, C.1 | 48 |
| S4 | restore s(n, m), incarnation start, import passive, status | 2-of-3 restore needs both survivors; an import never signs | `chain/membership.rs`, `chain/lock_wire.rs` | S3 | 30 |
| S5 | entry: epoch keys, gates, cut-anchored H, founding option default off, modal and MCP data, approve-to-complete control (one window build) | entry at c + 1 on full and pruned holders; the gate names the missing seat | `proposals.rs`, `chain/projection.rs`, `founding.rs`, `molt-mcp/src/lib.rs`, `molt-ui` | S4, rank rule | 36 |
| S6 | guards for the B6 machinery above H; stop with evidence on a second block | a second non-restore block at a mode height stops the chain with evidence | `chain/sync.rs` | S3 | 12 |
| X1 | exit value, boundary rule, free `Nack` above x, re-entry with empty records; replace the "stays on" pin | `the_enabling_refusal_names_the_seat_and_the_lock_stays_on` turns into "an exit vote ends the mode at x + 1"; a lock frame above x gets a free mark first (C1/C2); re-entry after exit and cut is not amnesiac; `lock_since` after re-entry (C3) | `proposals.rs`, `chain/projection.rs`, `chain/verify.rs`, core module | S5 | 25 (25) |
| X2 | override command (MCP + GUI), ballot-0 restore, rank at mode heights | 2-of-3, A alone + consent restores B; C returns with a mode block at h and ends on A's chain; the old device stops (N3); without the override the restore waits | `chain/membership.rs`, `chain/sync.rs`, `molt-mcp/src/lib.rs`, `molt-ui` | X1, rank rule, N3, C.3 | 23 (23) |
| S7 | field acceptance on copies (counts only): 0 forks without override, entry, exit, re-entry, one override restore; Tor traffic | the S0 schedule on the mode | - | all | 30 (6) |
| M | the items the review named for A: wiki export over v4, ADR, `persistent_chain.md` and CLAUDE.md updates, DoS bounds, recovery over the new shape | per item | docs, `chain/verify.rs` | S5 | 30 |
| R | final adversarial review: entry, exit, override, import, older build | each finding gets a test | - | all | 18 (4) |
| F | effect gate check: F unchanged under the mode, override case | a mode block that loses to an X2 restore fired no effect | the finality module of route 3's G1 | X2 | 4 |
| **total** | | | | | **~352 (74)** |

Derivation [INFERRED]: merge design §4.7 puts A at ~310 h. Route 3 already
pays C.3 + N3 (26 h) and D (A's share was ~10 h; 4 h remain as step F).
Base after route 3: ~278 h. The exit adds ~74 h (X1 25, X2 23, its parts
of S1, S2, S7 and R 26). Range 300-420. Serial lane: S1, S3, S4, S5, X1,
X2, S7.

## 8. Owner decisions

| # | decision | options | consequence | recommendation |
|---|---|---|---|---|
| OD1 | which design is "the mode" | A' rebuild / finish B7 as built | A': v4 layout, majority only, imports passive, the broken parts deleted. B7: no layout change, seven open design decisions, the amnesia ask (most-broken part) stays | A' |
| OD2 | who may leave | m (X1) / n (X4) / m plus next cut (X6) | m: possible whenever the mode can decide. n or cut: blocked by one lost seat | m |
| OD3 | the one-survivor restore | none (pure mode) / X2 one height / X3 leave for good | none: 2-of-3 with two lost seats refounds. X2: fork at one height, deterministic. X3: today's model from then on | X2 |
| OD4 | how explicit the override is | the restore approval alone / a separate confirmation naming the risk | separate: one more step, but no silent use | separate confirmation |
| OD5 | re-entry | allowed at the next cut / never | allowed: records start empty, no amnesia | allowed |
| OD6 | how the switch is recorded | epoch feature keys / a new organization op | keys: reuse the union fold and the block-v2 cut path. New op: needs an ordered fold that survives cuts (not verified, §9) | epoch keys |
| OD7 | the dark B7 code | delete after S3 is green / keep | keeping it: two engines to review | delete; wire variants stay decodable |
| OD8 | founding wizard | offer the mode, default off / not offered at founding | default off matches "an option" | offer, default off |
| OD9 | cuts under the mode (no-split Q3) | m / n | n: a seat lost mid-cut halts for good (H2) | m |
| OD10 | when to schedule | after route 3 on the route 2 trigger / after route 3 regardless | regardless: ~352 h before field data says it is needed | on the trigger, weighed against route 2 |

Inherited and still open from `docs_archive/chain/no_split_plan.md` §10:
Q1 (imports passive), Q2 (incarnation = working anchor), Q7 (timer may
trigger a takeover), Q8 (no mode where m = n or 2m <= n). Recommendations
there stand.

## 8a. Carried over from the lock wiring plan

The dark B7 lock is built (`CHAIN_LOCK_AVAILABLE = false`). Its open
items stay in the archived text,
`docs_archive/chain/chain_lock_wiring_plan.md`; they are listed here so
they are not lost:

- §11 Activation by the members: the Organization modal and its MCP
  data; the founding wizard's choice (default off).
- §12 Not built, required before the mode leaves the dark: the answer
  frame for a withheld acceptance; an approve control for a withdrawn
  card; status texts for every not-ready state; the activation modal and
  its MCP data; the rejoiner's new device in the simulation; two
  simultaneous founding wallet inits; a Tor traffic measurement; a field
  acceptance.
- §12, sixth review, open design decisions:
  - (a) the forced-value rule;
  - (b) every import is amnesiac (two overlapping imports wait forever);
  - (c) a ritual-restored device is not amnesiac;
  - (d) completion cards can be flooded and misattributed;
  - (e) review items #9, #10 and a lying amnesia answer;
  - (f) the misbehaving-member row is unproven;
  - (g) the alternative: one block signature per seat and round (E0, §13).

OD1 (A' rebuild or finish B7) decides which of these still matter.

## 9. Not verified

- Which two findings the B7 status line means by "a halt and a fork in
  2-of-3"; H1 and F1 are my reading of wiring plan §12 (b), (c).
- Whether organization entries keep their applied order across a cut
  (matters for OD6's second option).
- That a pruned holder can read epoch keys from the anchor blob exactly as
  `blob_block_v2` reads `block-v2`; inferred from the code shape, not run.
- The s(n, m) formula and the A' design: taken from the no-split plan, not
  re-proven; the table in §4.2 is computed from it.
- That an older build can bootstrap past a v4 span from a cut above the
  exit.
- All hour figures, including the ~310 h base from the merge design.
- The B7 field figures (frames per block, fork counts): from the wiring
  plan, loopback only.
- Prior art (§3) is from protocol knowledge, not re-read for this plan.
