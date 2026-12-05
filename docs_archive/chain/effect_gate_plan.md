# The effect gate: no irreversible effect before its block is final

**Status (archived 2026-11-29): EXECUTED (G1-G7 and the review fix round on master for v0.1.5; shipped behaviour in `docs_archive/chain/persistent_chain.md` §7.5). Leftovers (the field run, the declared residuals) are carried in `docs/02_rejoin_v017.md`.**

**Status before archiving: G1-G7 BUILT on master (2026-11-29; target v0.1.5); the review
fix round landed (`eaa3fe8b`); the shipped behaviour is specified in
`docs_archive/chain/persistent_chain.md` §7.5 and the vault, files, chat
retention and wallet specs; both late keystones (G1 restored incarnation,
G4) are staged. Open: the field run; one test gap (G1: no mutant pins that
a kept `peer_on_branch_floor` blocks the new device's report). The E-W2
file-restore case (§4) is a declared residual. Owner decisions taken 2026-11-28: OD1 `max(a, c)`, OD2 the vault answer
waits for final (at most 24 h), OD3 `release_effects`.**
Describes master 654ab8f6. Background: `docs_archive/chain/chain_whitepaper.md`
§7 ("side effects") and §13.6 alternative D; the route discussion is in
`docs_archive/chain/merge_chain_design.md`, which points here for D.

Tags:
- **[VERIFIED in code]**: read on 654ab8f6; file:line in the tables and in §9.
- **[INFERRED]**: my deduction.
- **[FROM SPEC]**: from a document.

Seats A, B, C are invented. Field figures are counts from
`docs_archive/rejoin/rejoin_completion_plan.md` §A3.

## 0. Summary

- **What the gate does.** Every effect that leaves the process or destroys data when a block applies waits until that block is final. Final means: the block is at or below this seat's final height `F` (§2). Exceptions are named in §4.
- **No new consensus.** No wire change and no signed-layout change. Old builds are unaffected (§6).
- **The rule.** `F = max(anchor cut, min over every roster seat of the height it last showed on this seat's branch)`.
  - It uses evidence the engine already records (`peer_on_branch`, `sync.rs:1420-1426`).
  - With every seat online, a block is typically final within seconds (an early head report; the beacon is the fallback).
  - While any seat is silent, nothing new becomes final.
- **Six effects found, two of them destroy data today** and were not on the whitepaper's list:
  - **Mirror pieces.** Mirrored pieces are deleted within 5 s once a reorg drops the persist block that kept them (§1, E-M).
  - **Chat retention.** A not-yet-final shorter retention physically deletes chat (§1, E-R).
- **The vault's ask path must be gated too.** Readers ask every 10 s and holders answer each ask (`grant.rs:18, 307-330`). Gating only the commit path would be bypassed within 10 s.
- **Estimate: ~68 agent-hours** including review, fix round, field run and docs.
- **Three owner decisions**, all taken 2026-11-28 (§8).

## 1. The effects

| id | effect | fires today (file:line) | orphan schedule today (2 of 3) | under the gate |
|---|---|---|---|---|
| E-V | vault answer: this holder's share, sealed to the reader, published | commit: `vault/grant.rs:418-453` (answer at 446); every ask: `grant.rs:307-330`; queued flush: `grant.rs:389-400` [VERIFIED in code] | grant g applied at h on A, B and C; A and C answer; a lower block at h from a partitioned seat wins; g returns to the vote (`sync.rs:1029-1044`) and is declined or superseded by a replace (`deposit.rs:339-380`). The reader holds 2 shares of a grant the republic no longer approves | answer on commit, on ask and on flush only when g's block <= F; the reader's asks keep coming every 10 s (`grant.rs:366-385`), so the answer leaves at the first ask after F passes |
| E-W1 | wallet: key ceremony start and its round frames | `wallet_run.rs:1099-1116` (start at 1105), `wallet_start` `wallet_run.rs:622` | init I1 applied, run started, I1 displaced by I2: a wasted run; records of other runs pruned only when the purse is final below a cut (`wallet_run.rs:1187-1200`) | **not gated**: harmless today, and a key ceremony needs every seat online, so waiting would only add a round trip [INFERRED] |
| E-W2 | wallet: purse address committed, `WalletCreated` emitted, address shown | `wallet_run.rs:1119-1155` (emit 1123) | purse C1 applied, the address shown, members deposit; a reorg makes C2's run the purse; once C2 is final, C1's key records are pruned (`wallet_run.rs:1187-1200`) and the deposit at C1's address is lost | `WalletCreated` and the shown address only when the purse block <= F; before that the status shows the address as pending |
| E-F | files delete: the sharer forgets the share path (prefs written) | `governance.rs:1265-1266` -> `files_state.rs:287-294` -> `chat.rs:747-756` | delete applied, path forgotten and persisted; the delete block is displaced and re-voted down; the share reads persistent but its only holder no longer knows the file (gap 24's shape) | forget only once the delete block <= F |
| E-M | mirror pieces deleted from disk (`remove_dir_all`) | every 5 s: `net/mirror.rs:305-330` via `mirror_job_gone` `mirror.rs:293-299`, deletion `mirror.rs:434-452` | a persist block is displaced: the fold no longer knows the share (`None` = gone), and every mirroring seat deletes its pieces within 5 s; the persist re-seals and the pieces must be fetched again, and are lost for good if the sharer is gone. The same for a delete or an unpersist that a reorg later drops | mirrors start and resume on the current fold, as before. A series goes only when it is gone in the current fold AND the fold at F (the files fold over blocks <= F) holds positive evidence: a delete, or an unpersist whose window ended. A share neither fold knows (`None`) goes only as an orphan: F at the head and no open Files card naming it, continuously for 24 h (a displaced persist reopens its card, but a card materialized from the block is dropped, so the grace covers a re-seal this seat never heard of). The orphan clock is runtime-only: a restart restarts it, which delays the drop and costs disk only; the chat window is no evidence. A deleted share is not advertised as held [built, G3] |
| E-R | chat physically dropped by retention | `compaction.rs:69-72` (cutoff from `org_effective().retention_days`), thread grace `compaction.rs:144` [VERIFIED in code] | a `set_chat_retention` that shortens the window (365 -> 1 day) applies; compaction drops everything past the short window; the block is displaced; the chat is gone | the physical cutoff uses the LONGER of the current and the final window (chat and thread retention); the read filter (`proposals.rs:2265`) is unchanged |
| E-K | restore: coordinator MLS re-key, Welcome, the chain sent to the rejoiner | `governance.rs:1279-1309` -> `chain/membership.rs:1330-1346`, `1475-1483` | the field's case (§A3): `Restored` applied, re-key ran, the block lost against a card at one height; the device stayed in the group, unanchored, for 17 h | **not gated** (§4) |
| E-A | agent wake: runs the operator's `wake_command` | kanban apply `governance.rs:1247-1251`, `checkpoint.rs:520`; spawn `wake.rs:119-160` | a task block applied, the agent woken, the block displaced: the agent reads a board that changes back | **not gated**: a wake is a hint, the agent re-reads state and acts only through votes [INFERRED] |
| - | pokes, vote-pending wakes, `Event::Applied` to MCP clients, logo/avatar files, relay pool adoption, vault receipts | `chat.rs:1104, 1115`; `governance.rs:1259-1262`; `session.rs:1916-1930`; `projection.rs:296-318`; `vault/receipts.rs:253-261` | re-derived from the chain on every refold, or chat (ephemeral), or informational | not gated |
| - | the cut's own prune; base and vault-payload pruning at a cut | `governance.rs:1335-1360`; `vault/receipts.rs:265-273` | - | already final by definition |

## 2. What "final" means on today's chain

Today a reorg reaches down to this seat's last cut and no further; the
fork rule compares block identities at the first differing height, with no
depth bound (whitepaper R1, R2; `sync.rs:672-822`) [VERIFIED in code].

| candidate | definition | protects against | does not protect against | waits, all seats online | one seat away 1 day / 1 week |
|---|---|---|---|---|---|
| (a) below a cut | block height <= this seat's anchor cut | everything: a seat never reorgs below its cut; the cut covers a prefix every seat shared when it signed (n-of-n) | nothing | until the next cut: only the lowest seat proposes, after 32 blocks, with no card open (`checkpoint.rs:49-95`); the field ran 224 blocks without one [FROM SPEC] | waits 1 day / 1 week, and longer, because the lowest seat and "no card open" also gate it |
| (b) k blocks deep | head - height >= k | a competitor that arrives before k more blocks seal locally | any later competitor: the tie-break has no depth bound. The field's longest fork stayed open 19.4 h and its rebase dropped 36 decisions [FROM SPEC], so k >= 40 for that case alone. A partition beats any k | k blocks: minutes when busy, days in a quiet republic | does not wait for the seat, and is exactly unsafe then: the absent seat is the one that may hold the competitor |
| (c) every seat reports it | every roster seat other than me last showed, in a frame, a head at or above the block on this seat's branch (`peer_on_branch` `lib.rs:1423`, recorded from applied blocks `sync.rs:196`, duplicates `sync.rs:1086`, every fresh catch-up request and the ~300 s beacon `sync.rs:1452` via `net/ingest.rs:726`, beacon `sync.rs:483-488`) [VERIFIED in code] | every honest seat: an honest seat seals only at its own head+1, and the tie-break is a total order. A block that displaces h is a competitor at some g <= h; the sealer of the earliest one stood at g-1 when it sealed, so its counted report is at most g-1, or it has since shown only foreign samples, which cap its report (notes below) [INFERRED] | see the residuals below the table | seconds: a moved head is reported 2-5 s later; without that report one beacon round (300-360 s) | waits 1 day / 1 week |
| (a) or (c) | `F = max(anchor, min over seats of their on-branch height)`, my own head counted | as (c), and (a) where reports are missing after a restart (reports are not persisted; the anchor is) | as (c) | as (c) | as (c) |

**Recommendation: `F = max(a, c)` for every gated effect.** (b) is rejected:
it is unsafe in precisely the case the gate exists for.

Residuals of (c) [INFERRED]:

| residual | why (c) does not see it |
|---|---|
| a second live device of one seat | the old device, partitioned, holds position signatures at g-1 (N3 exists for it) |
| a `BranchChosen` block | it outranks the hash in the fork rule, so the total-order argument does not hold across it |
| seats with different block-v2 views | the same block has two identities; a report under the other identity is not recognized, or a tie-break orders differently |
| stale signatures sealed at an old height | below the block-v2 activation `prev` is unsigned, so collected signatures can seal a block at an old height on another prefix |
| a crash before a durable chain write | frames that reported a head went out, the head did not reach the disk; after restart the seat stands lower than its report |

Notes on the rule:

- On a reorg, F is recomputed. A pending effect whose block is gone is simply no longer pending.
- A report on a displaced block falls to the shared prefix below the first changed height (every `adopt_chain` and the tip swap); a report at or above that height naming no block of the replaced chain is dropped, never promoted [VERIFIED in code: `finality_tests.rs`].
- A fresh catch-up request with a sample above the anchor naming a block not held here caps that seat's report at its highest held sample below it; a seat merely ahead keeps its report [VERIFIED in code].
- Foreign samples only above my head leave a stale report in place: it reads as a seat ahead on my branch. The sealer argument in (c) bounds it [INFERRED].
- A seat in a lasting split (5f) never reports on this seat's branch, so (c) stalls rather than lies. (a) stays sound because a cut covers the shared prefix below its own height [INFERRED].
- A removed report keeps its sender's highest counted seq as a floor, so a late, older frame does not re-create it [VERIFIED in code: `finality_tests.rs`].
- A restored seat's new incarnation clears its old reports (`sync.rs:1262`, called from `net/delivery.rs:335`) [VERIFIED in code]. F then waits for the new device's first frame. Since v0.1.6 F never falls below the height it reached on this branch; only blocks above it wait for the new device (`persistent_chain.md` §7.5).

Liveness cost of `max(a, c)`:

| situation | gated effects |
|---|---|
| all seats online | final within seconds of the block: a seat whose head moved reports it 2-5 s later (measured 1.8 s, `tests/finality_liveness.rs`); after a reopen, every level peer answers the open's request at once, or within 10 s if it answered another open just before (measured 0.2 s); the beacon stays the fallback |
| one seat away 1 day | nothing new final for 1 day: the reader waits, path forgets and mirror drops wait (they hold disk; mirrors still start, so durability is unaffected), the purse address shows pending |
| one seat away 1 week, or lost and not restored | the same for the whole absence; the only exits are the seat's return or the operator release (§3, decision OD3) |

## 3. What the user sees

| where | content |
|---|---|
| `status.chain_sync.final_height` | F |
| `status.chain_sync.final_wait` | the seats whose report holds F back, e.g. `["c"]` |
| `status.effects_waiting` | `[{effect, id, height}]`, effect in `vault_answer`, `purse`, `file_forget`, `mirror_drop`, `retention` (built, G6; `status` and `read_session` are seat-scope, so the read-only key never reaches them; the MCP read-scope strip also drops a `purse` row, a belt that cannot trigger today) |
| one line (GUI Organization > Status, `read_session.effects_wait`) | `3 effects wait for c`; one effect `1 effect waits for c`; several seats `for b, c`; seats on another branch `... - other branch` (all) or `... - other branch: c` (some); nothing waiting: no line (built, G6; German via the Lexicon) |
| the purse | no address and the stage line `Address pending - waits for all members` until E-W2 fires (built, G5); the Receive pane says the same instead of "No purse yet" (built, G6) |
| the reader | the grant card: `answers wait for c` while the grant's block is above this seat's `F` and answers are short (built, G6) |

**Operator release (OD3):** a seat-scope command `release_effects` fires
every pending effect of THIS seat now. It is a human act with this seat's
own risk, it is logged `effects=released count=…`, and it is an MCP tool
and a GUI button (the co-equality test requires both). Built (G6): the
button sits beside the waiting line and asks once; it is hidden while
only a retention waits, on an evicted seat and on an abandoned branch.
The frontends refresh once `F` or the waiting count changes (the 1 s
tick), and after every release, so the line never outlives what it names.

| effect | a release |
|---|---|
| `vault_answer` | answers every grant still applied above `F` (G2) |
| `purse` | announces the purse now (`WalletCreated`, `wallet_announced` written): the address shows |
| `file_forget` | forgets the path of each own share deleted in the current fold, not at `F` |
| `mirror_drop` | drops the pieces of each series gone by a vote in the current fold (a delete, or an unpersist whose window ended), not at `F`; never an orphan (no fold knows it: a displaced persist may re-seal) |
| `retention` | **never released**: it is listed and counted, but a release would drop chat a fork may still want, and the plan never said a release covers it. Its button stays hidden when only a retention waits |

Refused (`a fork is open`, the button hidden) while the chain is unsettled
(a buffered rival, a heard seat on another branch) or a seat `F` waits for
is on another branch: the current fold may be the losing one. The line
then names it: `3 effects wait for c - other branch`, or with only some of
the seats there `3 effects wait for b, c - other branch: c`; status
carries `chain_sync.final_wait_diverged` and `chain_sync.fork_open`.

Each row fires only what `effects_waiting` lists: never a displaced
decision, never a final one (the beat's), and each once (a forgotten path,
a dropped job and an announced address are no longer listed). Refused on
an abandoned branch and for an evicted seat. A released grant a fork later
displaces logs `effect=released_then_displaced kind=vault_answer id=…`
(beside the existing displaced audit). Not built for the other effects: no
displacement hook names a forgotten path, a dropped series or an announced
purse; the file and purse cases stay visible only as their absent block.

## 4. Effects that cannot wait

| effect | why it cannot wait | what protects it instead |
|---|---|---|
| E-K restore re-key, Welcome | in 2 of 3 one survivor restores; waiting for every seat's report means waiting for the lost seat, i.e. forever (decided Q12, `docs_archive/rejoin/rejoin_completion_plan.md` §F) | the existing gate: refused while the seat was heard in 120 s or a divergence is seen (`chain/membership.rs:572-597`); m-1 survivors can each override the first for themselves (gap 6, `docs_archive/ritual/recovery_auto_approval.md` §3a), so an overridden restore evicts a live device on a block that is not final, and C.10 re-seals one a fork displaced; MLS concurrent commits converge by lowest digest (`crates/molt-net/CLAUDE.md:26-32`); a displaced restore re-registers its change and consent (`sync.rs:985-1027`); still needed: C.3 (evict an unanchored device), N3 (the old device stops), C.10 (a displaced restore re-seals). Outside this plan |
| E-W1 key ceremony | not irreversible in effect; waiting buys nothing | records kept until the purse is final (`wallet_run.rs:1187-1200`) |
| E-A wakes | hints only | the agent acts through votes |

E-W2 declared residual: the gate covers the purse view and `WalletCreated`, not
the `wallet_created` card's payload. Its address stays readable in `read_chain`,
the wallet applied and proposal rows, `list_proposals` and `read_proposal`,
because every member must see the vote's data to sign what it sees.

E-W2 open item: a backup never carries `transport.state`, so a file-restored
seat has neither peer reports nor `wallet_announced`. Its purse address stays
pending until the seat rejoins and hears its peers, or the operator releases
(`release_effects`, added by G2; the purse is in it since G6).

## 5. Persistence and displacement

| item | rule |
|---|---|
| what is pending | DERIVED, never stored: the applied blocks above F whose kind is gated. It survives a restart by construction, because the chain is on disk |
| finding a decision's block | every gated effect is an `Applied` change; `applied_at(proposal_id)` returns `Held(h)` (final iff h <= F), `BelowAnchor` (in the checkpoint blob's `consumed_ids`: final, block pruned) or `Absent` (never applied on this branch, or displaced: do not fire) |
| not firing twice: E-F, E-M, E-R | idempotent (forgetting a forgotten path, deleting a deleted folder, a cutoff); no state needed |
| not firing twice: E-W2 | the address shown is derived; `WalletCreated` goes out once per address: additive `TransportState.wallet_announced` (the address), written by its own writer message. An address this seat announced stays shown after a restart or a re-seal at another height, though F starts at the anchor again. A workspace without it (older snapshot, an import) announces its purse once more |
| not firing twice: E-V | today `answered` lives in memory only and every applied grant counts as answered at open (`grant.rs:26-33, 121-129`) [VERIFIED in code]. Under the gate a grant applied but not final at shutdown must stay pending, so the open rule becomes: answered = the persisted set below. New additive field `TransportState.vault_answered: Vec<String>` (grant ids), `#[serde(default, skip_serializing_if = "Vec::is_empty")]`, beside `vault_displaced` (`molt-core/src/lib.rs:2463-2465`), pruned at a cut. A workspace without the field (older snapshot) keeps today's rule once: every applied grant counts as answered |
| a pending effect whose block is displaced | no longer applied, so no longer pending: it never fires. If the decision re-seals later at another height, it is pending again under that height |
| an effect fired, then its block displaced | possible only in (c)'s residual (§2) or after an operator release; the existing audit lines stay (`vault_displaced`, `grant.rs:455-476`) |
| restart between F moving and the effect | (v0.1.6: status F keeps the reached R, firing starts at the anchor, `persistent_chain.md` §7.5) F is recomputed from the anchor at open; every level peer answers the open's catch-up request (its own form, asking from the top sample) with its head report, at once or within 10 s, never dropped, so F is back within seconds (measured 0.2 s, `tests/finality_liveness.rs`) and every report it holds is stamped after the open; E-V's persisted set prevents a second answer |

## 6. Compatibility

| item | state |
|---|---|
| wire | no change: reads `peer_on_branch` from frames that exist today; the vault answers the existing ask frame later |
| signed layouts | none touched |
| storage | two additive `#[serde(default)]` fields (E-V, E-W2); no `STORAGE_VERSION` bump; an older build ignores them |
| old builds in the group | unaffected. An older holder still answers at once; an older reader keeps asking every 10 s and receives the gated holders' answers once final |
| exception | none found. The status fields and the MCP tool are additive (an output schema grows, nothing on the wire) |

## 7. Staging

| step | what | owner files | after | h |
|---|---|---|---|---|
| G1 | `final_height()`, `final_wait()`, `is_final()`, `applied_at()`, status fields (built) | new `chain/finality.rs`, `chain/sync.rs` + `chain/projection.rs` (report caps), `molt-core/src/lib.rs` (status) | - | 6 |
| G2 | E-V: commit, ask and flush gated; `vault_answered` persisted; open rule (built; the beat sweep and the G6 seam below) | `vault/grant.rs`, `molt-core/src/lib.rs` | G1 | 8 |
| G3 | E-F and E-M: forget and mirror drop need final evidence (fold at F); 24 h orphan grace; mirrors start on the current fold (built) | `files_state.rs` (`files_state_final`, `forget_final_deletes`), `net/mirror.rs` (`settle_gone_shares`, `mirror_job_gone`, `mirror_candidate`, `own_mirror_holds`); `chat.rs` unchanged | G1 | 9 |
| G4 | E-R: the longer of the current and final windows, for the content cutoff, the thread grace, the peer grace, the ack clock, the share expiry that deletes (mirror drop, the sharer's path) and the forget marks (built) | `compaction.rs` (`compaction_windows`), `proposals.rs` (`retention_at_final`), `files_state.rs` (`share_gone_in`), `net/mirror.rs`, `threads.rs` | G1 | 4 |
| G5 | E-W2: purse pending until final; `WalletCreated` at final (built: `WalletView.address_pending`, no address until final; `WalletCreated` once per address, `TransportState.wallet_announced` keeps it across a restart, and an address this seat already announced stays shown) | `wallet_run.rs`, `wallet.rs`, `molt-ui` wallet line (run line; one `Strings` slot in `theme.slint`) | G1 | 5 |
| G6 | the waiting line, the grant card line, `release_effects` (if OD3) as MCP tool + GUI (built: `effects.rs`, the release per effect in §3) | `molt-mcp/src/lib.rs`, `molt-ui`, `.slint` (live-preview check) | G2-G5 | 10 |
| G7 | keystones (below) (built) | `crates/molt-engine/tests/effect_gate.rs` | G2-G5 | 8 |
| review + fix round | independent review of G1-G7 | - | all | 12 |
| docs | vault, files, wallet specs; `persistent_chain.md` finality note (built: `persistent_chain.md` §7.5, `vault_threshold_disclosure.md` §8, `delete_upload.md` D1, `mirroring.md` §3.3, `persistent_uploads.md` D2, `log_compaction.md` A.2, `chat_threads_lifecycle.md`, `wallet_treasury_design.md` §3.5/§6) | `docs_archive/...` | all | 3 |
| field run | a copy of a real republic on a local relay: one seat stopped, then started | - | all | 3 |
| **total** | | | | **~68** |

G2-G5 run in parallel after G1.

G2 as built [VERIFIED in code: `vault/grant_tests.rs`]:

| item | built |
|---|---|
| gate | `answer_gate`: due when the grant's block is final, or below the anchor (in the folded base), or when it is still applied in the SAME block after `FINAL_WAIT_MAX_SECS` (24 h) of waiting this seat observed. A grant not applied on this branch never answers. On an abandoned branch (`branch_abandoned()`) there is no 24 h exit |
| observed wait (OD2) | each grant's mark `VaultApplyMark { block, waited }` counts seconds per presence beat, each beat at most `BEAT_STEP_MAX_SECS` (60 s, two beats): a clock jump, a stale boot clock or a sleeping box adds one capped beat. A seat that is off does not advance it, so the bound runs late by that much (accepted). Nothing accrues while the branch is abandoned (a lost `branch.state` must not time it out). `waited` reaches the disk every 300 s |
| paths | commit (`on_commit`), ask (`cmd_net_vault_ask`, throttled only when answered), flush (`vault_flush_queued`), and a sweep on the presence beat (`grant::sweep`, every 30 s): a holder answers once F passes even when the reader is not asking. An answer on ask counts as answered. An answer `vault_answer` refuses (own share does not verify, not queued) is skipped by the beat for the rest of the incarnation; the reader's ask still retries it |
| persisted | `TransportState.vault_answered: Option<Vec<String>>` - `None` (written before the gate) is how the open rule tells an older snapshot from an empty set; `vault_applied: BTreeMap<grant_id, VaultApplyMark>`. Written as ops (`VaultAnswerOp`: answered, mark, unmark, prune) through the storage writer's own message `SaveVaultAnswers`, applied to the file state in queue order, so an older op never resurrects a removed mark. A mark is dropped when its grant is displaced or answered; pruned at a cut (`prune_answers`) to grants still applied (answered ids: also those audited as displaced) |
| block-keyed wait (decided) | a mark names the block that applied its grant: a grant a reorg keeps but in ANOTHER block waits afresh |
| open rule | `vault_load_grants`: `None` -> every applied grant counts as answered, once, and the set is written; a mark survives only for a grant still applied, unanswered, in the same block; an applied, unanswered grant without one starts at zero (never an immediate 24 h exit) |
| release (OD3, engine + MCP half) | `Command::ReleaseEffects`, MCP tool `release_effects` (seat scope; the read-only key never reaches it, a woken agent's wake script did not until 2026-12-05), `effects.rs::cmd_release_effects`: one line per gated effect (`vault_answer` via `vault_release_answers()`; G3/G5 add theirs - G3's `settle_gone_shares()` decides against the fold at F, so its release needs a current-fold variant: G6), logged `effects=released count=… by=…`, answers `Reply::Released {count}`. It fires only what waits: never a displaced grant, never a final one (the beat's), nothing a second time; refused for an evicted seat and on an abandoned branch. GUI button and waiting line stay with G6 |
| G6 seam | `vault_answers_waiting()` (status `effects_waiting`; wired in G6) |
| pre-gate open, base pending | the base's grants count as answered when it lands (`grant::on_base_adopted`); the set is written then, not at the open |
| residual | ops are queued, not synced: a crash right after an answer re-sends the same share to the same reader once. A pre-gate, base-pending open that commits a new grant and restarts before the base lands re-sends the base's grants once. `SaveVaultAnswers` and `SaveWalletAnnounced` go through `try_queue` (queue 1024), so backpressure can drop an op, not only a crash; if even the first vault op of a workspace is lost, the open rule (`None`) counts a grant pending at shutdown as answered, and only the reader's ask sends it |
| dropped | the per-incarnation "displaced line means answered earlier" heuristic in `on_commit`: the persisted set replaces it |
| end-to-end reads | with the prompt head report on master (`d1b6a6e9`) the all-online reads pass at their unchanged deadlines (`vault_grant.rs`, `vault_recovery.rs`, `vault_late_enable.rs`, `molt-mcp/tests/vault_tools.rs`); `the_reader_decrypts_with_one_seat_dead` goes through the release |

G7 as built (`tests/effect_gate.rs`, real engines over one relay):

| item | built |
|---|---|
| fork staging | one way: the seats sealing the gated block hear the others, never back (`__cut_off`). The rival at its height is a `set_name` card chosen among several by its predicted block-v2 identity, so it wins (displaces) or loses the tie-break by construction. A seat whose stance would re-seal the displaced decision at once is closed first where the test needs the decision to stay displaced |
| G1 | anchor without reports + lowest report; another branch holds F; restored incarnation: a seat that does not hear the new device drops the old device's report at the re-key and counts the new device's first report. Since v0.1.6 status F stays at the reached R and only firing falls back (`persistent_chain.md` §7.5) |
| G2 | displaced grant (commit + ask, also after the re-seal one height up); pending at shutdown answered after the restart; answered not answered again (one beat) |
| G3 | displaced delete keeps the path; displaced persist keeps the mirrored pieces; a final delete drops them in one beat |
| G4 | a shorter retention not final: the daily beat and the close keep chat the short window drops, a release fires nothing; final: the next beat drops it (test seam `__compaction_clock_ahead`: compaction runs days ahead) |
| G5 | displaced purse: no address, no `WalletCreated`, also after the re-seal |
| G6 | vault part: `final_wait` names the silent seat; `release_effects` fires once |
| not staged | nothing |
| G6, added with G6 | `with_one_seat_silent_status_lists_the_effect_and_the_line_names_it`, `the_release_forgets_the_waiting_path_once` (d closed, a's delete above F) |

G1's caps feed `seat_left_by_choice` (`branch_run.rs`): after a choice, a seat whose report was on the dropped tail counts as left by the choice until it shows up on the chosen branch [VERIFIED in code: `branch_run_tests.rs`].

Red tests, written first (one keystone per effect):

- G1: F is the anchor when no seat has reported; F rises to the lowest reported on-branch height; a seat on another branch holds F at the anchor; a restored seat's new incarnation holds F until its first frame. (v0.1.6: this is the firing F; status F keeps R, `persistent_chain.md` §7.5.)
- G2: **a vault grant whose block is displaced before F passes never sends a share** (commit path AND ask path); a grant answered before a restart is not answered again after it; a grant pending at shutdown is answered after the restart once F passes.
- G3: **a files delete whose block is displaced never forgets the path**; **a persist block displaced by a fork never deletes a mirrored piece**; a delete that is final deletes the pieces within one planning beat.
- G4: **a shorter retention whose block is displaced never drops chat older than the old window** (built: `compaction.rs` tests; end to end in `effect_gate.rs`).
- G5: **a purse block displaced before F never emits `WalletCreated`**; the address shows pending until final.
- G6: with one seat silent, status names it in `final_wait` and the line reads `N effects wait for C`; `release_effects` fires exactly the pending effects of this seat once (built: `files_gate_tests.rs` `with_one_seat_silent_the_line_names_it_and_a_release_fires_the_pending_once`).
- Unchanged, pinned: the restore re-key still runs before final; a kanban wake still fires on apply.

## 8. Owner decisions (all taken, 2026-11-28)

| # | decision | options | consequence | recommendation |
|---|---|---|---|---|
| OD1 | what "final" means | (a) below a cut; (b) k deep; (c) every seat reports; **max(a, c)** | (a) waits for days even with everyone online; (b) unsafe in a partition; max(a, c): seconds with everyone online (measured 1.8 s), nothing while any seat is silent | **max(a, c)** |
| OD2 | gate the vault answer | (a) gate (commit, ask, flush); (b) answer at once (today) | (a) no disclosure while any seat is silent (a reader may wait a week); (b) a grant a fork later drops may already have reached its reader | **DECIDED: (a)**, capped: a grant still applied 24 h after its block applied is answered even if not final. The apply time is persisted per grant, so a restart does not restart the clock; a displaced grant never answers. OD3 is the earlier exit |
| OD3 | an operator release | (a) `release_effects` per seat; (b) none | (a) a holder can unblock a reader while a seat is lost, at its own risk; (b) a lost seat blocks answers and deletes until it is restored | **DECIDED: (a)** |

Not decisions (no product trade):

- E-F, E-M, E-R, E-W2 gated: waiting holds disk or shows a "pending" label; mirrors still start before final, so no durability is lost.
- E-K, E-W1, E-A not gated: §4.

## 9. Code references (master 654ab8f6)

| claim | file:line |
|---|---|
| vault answer on commit, on ask, on flush; ask every 10 s | `crates/molt-engine/src/vault/grant.rs:18, 229-263, 307-330, 366-385, 389-400, 418-453` |
| `answered` in memory; applied grants count as answered at open | `crates/molt-engine/src/vault/grant.rs:26-33, 121-129` |
| displaced audit persisted | `crates/molt-engine/src/vault/grant.rs:402-413, 455-476`; `crates/molt-core/src/lib.rs:2463-2465` |
| wallet start, settle, emit, prune when final | `crates/molt-engine/src/wallet_run.rs:622, 1099-1155, 1187-1200` |
| files delete forgets the path | `crates/molt-engine/src/chain/governance.rs:1265-1266`; `crates/molt-engine/src/files_state.rs:287-294`; `crates/molt-engine/src/chat.rs:747-756` |
| files fold: delete not terminal | `crates/molt-engine/src/files_state.rs:236-271` |
| mirror drop every 5 s on gone / unknown | `crates/molt-engine/src/net/mirror.rs:293-299, 305-330, 434-452` |
| retention: physical cutoff, thread grace, read filter | `crates/molt-engine/src/compaction.rs:69-72, 144`; `crates/molt-engine/src/proposals.rs:2265` |
| restore re-key at apply; gate | `crates/molt-engine/src/chain/governance.rs:1279-1309`; `crates/molt-engine/src/chain/membership.rs:572-597, 1330-1346, 1475-1483` |
| wakes | `crates/molt-engine/src/chain/governance.rs:1247-1251`; `crates/molt-engine/src/chain/checkpoint.rs:520`; `crates/molt-engine/src/wake.rs:119-160`; `crates/molt-engine/src/chat.rs:1104, 1115` |
| on-branch evidence and beacon (re-read after G1) | `crates/molt-engine/src/lib.rs:1423`; `crates/molt-engine/src/chain/sync.rs:196, 483-488, 1086, 1262, 1440-1470`; `crates/molt-engine/src/net/ingest.rs:726`; `crates/molt-engine/src/net/delivery.rs:335` |
| reorg floor and deep reorg (re-read after G1) | `crates/molt-engine/src/chain/sync.rs:701-856`; tip swap `sync.rs:1077-1185` |
| displaced card and restore return | `crates/molt-engine/src/chain/sync.rs:985-1044` |
| automatic cut conditions | `crates/molt-engine/src/chain/checkpoint.rs:49-95` |
| prune at the cut | `crates/molt-engine/src/chain/governance.rs:1335-1360` |

Not verified:

- That `peer_on_branch` is refreshed by every beacon of every seat in practice was read from the code, not measured.
- The "in-flight competitor already lost at its sealer" argument (§2 c) is traced, not run.
- The field figures are from the plans.
