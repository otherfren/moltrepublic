# Merge, do not rebase: the decision DAG, and the routes beside it

**Status (archived 2026-11-29): DECISION CONSUMED. Route 3 including D is built for v0.1.5 (its last piece, C.3, is open in `docs/02_c3_unanchored_device.md`); routes 1 and 2 are not scheduled (§4.8 names what would reopen route 2).**

**Status before archiving: DESIGN for discussion, rev 2, after review (`docs_archive/chain/merge_chain_review.md`), 2026-11-28; describes master 654ab8f6 (chain code identical to cb4ea528, where rev 1 was read). DECIDED by the owner 2026-11-28: route 3 including D (§4.4, §4.8), for v0.1.5. Routes 1 and 2 and A are not scheduled; §4.8 names what would reopen route 2. Route 3 on master: D (`docs_archive/chain/effect_gate_plan.md`), the rank rule (`docs_archive/chain/persistent_chain.md` §7.4), C.10 and N3 merged; C.3 not built.**

Tags: **[VERIFIED in code]** (read on cb4ea528/654ab8f6, Appendix A),
**[FROM SPEC]** (a document says so), **[INFERRED]** (my deduction),
**[KNOWN]** (external system, §2a names the source). Seats are invented (A,
B, C, D, E). Field figures are counts from `docs_archive/rejoin/rejoin_completion_plan.md`
§A3. Rev 1's claims that the review refuted are corrected in place;
Appendix B lists every finding and its disposition.

## 1. Summary

1. **The core of B holds.** Roster keys and m are fixed after the founding (`verify.rs:309-332, 605-613`), so a decision certificate (DC) verifies without knowing its position [VERIFIED in code].
2. **The guarantees of rev 1 were wrong, and the review is right.** Rev 1 claimed four things that do not hold:
   - "only conflicting pairs change verdict": a late insert cascades through non-conflicting decisions;
   - "settled" rule (b) is neither safe nor live;
   - one seat could pump the height and expire every approval;
   - rev 1 silently broke two CLAUDE.md invariants and the wiki export verifier.
3. **Fixes adopted for routes 1 and 2.** A signature commits to its signer's view height (**R-view**). A block must carry a fresh decision (**R-fresh**). Expiry counts decision-carrying blocks (**K**). The verifier checks n for a cut, and a seat signs one cut per predecessor.
4. **What R-view does not fix.** One sealer can still flip a conflicting decision up to K decision-blocks back, but only against decisions none of its approvers knew. Today the same seat can do this down to the last cut, through a fork at an old position plus the wiki supersede walk [INFERRED, §4.5]. The review's "today it can only delay" is partly wrong.
5. **The review is right that today's "re-vote" is a machine re-sign** (`governance.rs:1417-1420`, `sync.rs:1029-1044`) [VERIFIED in code]. So the real cost of today's model is narrower than the whitepaper said:
   - approvers must be online again;
   - effects fire early;
   - restore collisions;
   - 5f;
   - partitions in old 2m <= n republics.
6. **Three routes, each including D (68 h).** Route 1 (DAG merge) ~670 h. Route 2 (linear chain with position-free decisions) ~430 h. Route 3 (three targeted rules on today's model) ~166 h. A (no-split) has 164 h in its own plan, ~310 h by the same accounting. §4 compares them on F1-F7.
7. **D comes first, on today's chain, as its own plan (`docs_archive/chain/effect_gate_plan.md`, ~68 h, v0.1.4).** Final there means "below this seat's cut, or every seat has reported the block on this seat's branch". It needs no consensus change. Nothing new becomes final while any seat is silent; OD1-OD3 there are the owner's trade.
8. **Recommendation.** Route 3 now (D first). Decide route 2 on field data from route 3. Drop route 1. Do not schedule A.
9. **What blocks the start.** D is blocked by OD1-OD3 in the effect gate plan. The route choice is blocked by QR1-QR4 (§9).

## 2. Counterarguments first

Rev 1's table, re-tested against the code and the review.

| # | argument against merging | finding | verdict (rev 2) |
|---|---|---|---|
| K1 | apply is order-dependent | wiki VOID (`wiki_fold.rs:294-358`), kanban VOID (`kanban_fold.rs:1-5`), LWW slots (`chain.rs:686-724`), features a union (`projection.rs:226-245`), wallet first-wins (`wallet_run.rs:1099-1186`) [VERIFIED in code]. Three hard rejects (vault enabled `verify.rs:860-864`, consent stale/spent `verify.rs:500-504, 513-530`, id applied twice `verify.rs:576-581`) must become voids in route 1; route 2 keeps them as rejects (§4.3) | cost |
| K2 | a late insert flips decisions that do NOT conflict with it | review MEDIUM-1, schedule X/A/B over strict patches: true. Rev 1 §5's "only conflicting pairs" is withdrawn | **accepted**: gating must handle applied->void AND void->applied, which is the displaced machinery under another name (§5.7) |
| K3 | effects fired on an order that later changes are orphaned | vault answer `grant.rs:418-453`, files delete `files_state.rs:287-294`, purse `wallet_run.rs:1099-1186`, re-key `governance.rs:1279-1309` [VERIFIED in code] | real in every route except A; D (§3) for all but the re-key, which cannot wait (Q12) |
| K4 | membership changes alter who may sign | keys and m fixed, `Joined` refused [VERIFIED in code] | wrong for this product |
| K5 | one sealer gets a retroactive veto | review HIGH-1: true without a bound. With R-view and K, the flip is limited to conflicts with decisions none of the approvers knew, at most K decision-blocks back. Today: down to the cut (§4.5) | accepted with a fix; the residual is smaller than today's |
| K6 | one seat pumps the height and expires everything | review HIGH-2: true for rev 1 (height = raw depth). Fixed by R-fresh plus K in decision-blocks | accepted |
| K7 | the old or stolen device keeps the key for life | `verify.rs:319-332` [VERIFIED in code]. Today it signs and seals positions as that seat; under routes 1/2 it signs and seals DCs. Equal power; N3 (it stops on its own seat's restore) is a prerequisite in every route | accepted; added to §4.5 |
| K8 | "verify is hard-reject, all-or-nothing" and "signatures are position-bound" (CLAUDE.md) are overridden | route 1 breaks both; route 2 only the second; route 3 neither | accepted; route 1/2 need an ADR (QR2) |
| K9 | untrusted catch-up loses its completeness proof | route 1: a server can serve a downward-closed sub-DAG, a state no seat had (review MEDIUM-3). Route 2 keeps the hash chain: a stale prefix is a real state | accepted for route 1 |
| K10 | migration strands the republics that need it most | activation needs every seat's capability; a republic with a lost seat never activates (review MEDIUM-5) | accepted: legacy code stays until every republic has activated; nothing is deleted on a timer |
| K11 | non-I-confluent kinds (purse, ids, anchors) need consensus to be stable (BEC Theorem 3.1) | routes 1/2 hold them by deterministic voiding, which is NOT the I-confluent merge Kleppmann proves things about; it is plain deterministic replay with undo | accepted; rev 1 over-cited the paper |

**Fatal: none.** Route 1 is not unsound with the fixes, but its cost and
its two overridden invariants buy little over route 2.

### 2a. Prior art (corrected use)

| system [KNOWN, sources read 2026-11-28 by a research pass] | what we take | correction after review |
|---|---|---|
| Kleppmann & Howard BEC (arXiv 2012.00472), "Making CRDTs BFT" | hash ids; validity judged on the causal past; the I-confluence test as the gate per kind | our voiding is deterministic replay, not an I-confluent merge; the theorem says why purse/ids need finality, nothing more |
| Inclusive block-chain protocols | linearize, then first-wins per conflict key | their backdating resistance is the proof-of-work main chain; rev 1 dropped it and put nothing in its place. R-view + K is that replacement here |
| Matrix state resolution v2/v2.1 (`ruma-state-res` 0.19, MIT) | preconditions first, then data | v2.1 exists because v2 reset state retroactively: the same failure class as K2. Leave the crate |
| SSB / Hypercore | equivocation evidence | - |
| Bullshark / GHOSTDAG / `p2panda-auth` / `automerge` | nothing (n >= 3f+1; single-author; unsigned) | leave |
| `stateright` 0.31 [FROM SPEC, `no_split_plan.md` §2] | model checking | the property is **stability** (a decision settled at any seat is never later voided or reordered, with an adversarial sealer and a duplicated device), not "no two final states", which every deterministic order satisfies |

No crate supplies the stability property; it is the risk in routes 1 and 2.

## 3. D: effect gating on today's chain (any route, build first)

**D is specified on its own in `docs_archive/chain/effect_gate_plan.md`** (v0.1.4, ~68 h, owner decisions OD1-OD3). What the routes below take from it:

| item | content |
|---|---|
| final | `F = max(this seat's anchor cut, min over every roster seat of the height it last showed on this seat's branch)`, from the existing `peer_on_branch` evidence; no wire or layout change. Rev 2's first draft ("below a cut" only) is replaced: it waits for days even with every seat online |
| gated | vault answer (commit, ask AND flush paths), purse address, files delete, mirror piece deletion, chat retention drop |
| not gated | restore re-key and Welcome (cannot wait; C.3, N3, C.10 protect), key-ceremony start, agent wakes |
| liveness | ~5-6 min with all seats online; nothing new final while any seat is silent; an operator release is OD3 |
| independent of 5f and 5e | (c) stalls rather than lies across a 5f split; finality no longer waits for cuts, so 5e is not a prerequisite |

Two effects in the plan were missing from rev 1 and from the whitepaper,
and both destroy data on today's chain:

- **Mirror pieces** are deleted within 5 s once a reorg drops the persist block that kept them (`net/mirror.rs:293-299, 305-330, 434-452`).
- **A not-yet-final shorter chat retention** physically drops chat (`compaction.rs:69-72, 144`).

[VERIFIED in code]

## 4. Three routes compared

### 4.1 Shared pieces of routes 1 and 2 (after the review)

| rule | content |
|---|---|
| DC | `molt-decision-v1\0 ‖ put_bytes(republic_id) ‖ change body` (today's `change_bytes` without `change_head`: variant tag, proposal id, surface, payload / membership fields). `decision_id = sha256`. **No base**: the review's LOW "re-sign splits the vote" is fixed by keeping the id independent of when it was signed |
| signature | `molt-decision-sig-v1\0 ‖ decision_id ‖ view u64 le`, where `view` = the height of the signer's head when it signed. A certificate = DC + m distinct `(member, view, sig)`; a restore = m-1 survivors + the consent (counted once, `verify.rs:400-447`) |
| **R-view** (hard reject) | a block carrying the DC has `height > max(view)`: a decision lands after everything any of its approvers had seen. This is the review's R-signers, as a height rather than an ancestry. An ancestry form would make a DC signed on a branch that later loses unsealable on the winner (route 2) |
| **K** (hard reject) | `height <= min(view) + K` (QR3: K = 64; the field's worst fork dropped 36 decisions [FROM SPEC]). A standing approval re-signs with a fresh view once `head >= view + K/2` (the same id; the freshest signature per signer counts). A superseded or withdrawn card stops re-signing, so its old signatures die within K |
| **R-fresh** (hard reject) | every non-cut block carries at least one DC not consumed in its ancestry. Height then moves only with certified decisions, so K and the consent window (`chain.rs:427`) count decisions and cannot be pumped |
| sealing | any seat holding a certificate seals; the block carries one sealer signature over `molt-merge-block-v1` (route 1) or `molt-seal-block-v1` (route 2); block id excludes the sealer and the signature sets |
| proposal ids | the same proposal id with another change: route 1 voids the later; route 2 refuses to seal it (the sealer checks); evidence either way |
| features | no feature may change DC validity except at a cut; `chain-lock` refused from H; `block-v2` must be active before H |
| cuts | the verifier checks n distinct roster signatures for the new cut variant (today it checks m, `verify.rs:605-613`; n only at the sealer, `governance.rs:784-791`) [VERIFIED in code]; a seat signs at most one cut per predecessor (durable, like the lock's promise record); vault/wiki cut flags kept as today (`verify.rs:701-721`) |
| ADR | overrides "signatures are position-bound" (both routes) and, route 1 only, "verify is all-or-nothing" |
| wiki export | the bundle carries the sealer blocks (route 2: heights + prev links; route 1: the merge blocks of the ancestry) and the certificates; `verify_wiki_export` (`verify.rs:1067`) and `wiki_export.rs` are rewritten |

### 4.2 Route 1: full DAG merge

Detailed in §5. In short:

- blocks have parent sets; height = 1 + max(parents);
- order (height, block id), DCs inside a block by decision id;
- concurrent blocks both apply;
- the three rejects become voids judged at the DC's position;
- a pre-cut concurrent block is re-sealed above the cut;
- a rejoiner treats everything above its cut as unsettled (MEDIUM-3).

### 4.3 Route 2: a linear chain with position-free decisions

| item | content |
|---|---|
| block | `(height, prev, DC ids, sealer)`; one sealer signature; `prev` = the predecessor's id as today. Linear: `verify_next` keeps height+1, prev, all-or-nothing [INFERRED] |
| fork choice | at the first differing height: rank = (cut 0, carries a `Restored` 1, other 2), then lower block id. Deterministic and the same in `tie_break` and `try_reorg` |
| the losing branch | every unconsumed DC of the dropped part is queued and re-sealed above the winner by whichever seat holds it first, with no human and no re-sign, as long as R-view and K still hold. Past K: the approvers' machine re-sign (today's path) |
| what is undone | the dropped blocks' decisions are un-applied and re-applied later in the order. A decision that conflicts with something the winner applied, or that the K2 cascade reaches, ends void. The same as route 1's flips, but bounded by the fork, not by arbitrary insertion |
| state-dependent rejects | kept as rejects: the sealer checks validity at the new position before sealing. A DC invalid there is never sealed and its card reads `voided`. The verifier stays hard-reject, all-or-nothing |
| two restores of one seat | both certified; the first sealed spends the anchor; the second fails consent (`verify.rs:513-530`) and is voided. MLS mismatch as in every route, so C.3 |
| cut versus card | the rank puts the cut first; the card's DC is re-sealed above the cut. 5f closed |
| catch-up | today's linear catch-up and samples; a hash chain, so completeness as today |
| activation | feature key, capability, H = the height after the enabling block (as §C.4c); storage version 6; an older build stops at the first sealer block (unknown variant) |
| layouts | decision, decision signature, seal block, cut with n check; checkpoint-v11 (consumed decision ids alongside proposal ids) |
| deletes (of the 30) | 5 parking, 6 per-block re-sign (now per K/2), 7 re-send, 19 heal-loop counting, 26 branch choice (F3 converges), 28 lag guard, 29 (absorbed by the rank). Shrinks: 22-23 (return-to-vote becomes re-seal queue), 24, 21. Keeps: 1-4 (fewer forks = fewer reorders), 8-9 (simpler returns), 11-18, 20, 25, 27, 30 |
| lines | about -1,800 (branch choice 1,400 + ~400), +2,500 [INFERRED] |

### 4.4 Route 3: D plus three targeted rules on today's model

| item | content |
|---|---|
| D | §3 |
| rank rule | at one height: (cut with n signatures 0, `Restored` 1, other 2), then lower identity. The cut part is §C.4c (decided); the `Restored` part is new. **A consensus rule: one chain-recorded activation for both** (§C.4c: H = e+1, owner decision 2026-11-29). A content class, nothing to grind |
| C.10 | the consent and the survivors' stances already survive displacement: `return_displaced_restore` re-registers the change with its consent and restores the own approval (`sync.rs:985-1027`), and `resign_standing_approvals` re-signs it (`governance.rs:371-383`) [VERIFIED in code]. The field failure is unexplained; the one path that loses it is `card=unknown` (`sync.rs:1010-1013`, the sealed-restore record forgotten). Work: pin the field shape red, persist `sealed_restores`, fix what the test finds |
| prerequisites | C.3 (evict the device the chain does not anchor), N3 (an old device stops on its own seat's restore), D (`effect_gate_plan.md`) |
| deletes | none; adds ~600-900 lines [INFERRED] |

**Today's "re-vote", verified.** When a fork displaces a card, the card
reopens, and each seat whose signature or vote was in the dropped block puts
the card back in its own approvals (`sync.rs:1029-1044`). On the next head
move the standing approvals re-sign at head+1; "the human is not asked
again" (`governance.rs:1417-1420, 356-383`) [VERIFIED in code].

The real residual cost of today's model:

| # | residual | in route 3 |
|---|---|---|
| r1 | the displaced card needs m of its approvers online again to re-sign | remains |
| r2 | a displaced decision whose object the winner changed is superseded for good (wiki walk `proposals.rs:4128-4216`, vault `deposit.rs:339-380`, wallet `wallet_run.rs:1158-1185`) | remains: the same loss as a void under routes 1/2 |
| r3 | effects fired before the displacement | closed by D, except the re-key |
| r4 | a restore displaced by a card (the field's 17 h) | closed by the rank rule |
| r5 | 5f permanent split | closed by the rank rule |
| r6 | F3 in an old 2m <= n republic: two branches each sealing | remains a split (the branch choice is dark) |
| r7 | 30 healing mechanisms and their bugs | remain |
| r8 | reorg depth unbounded down to the last cut | remains |

### 4.5 Security per route

| actor | today / route 3 | route 2 | route 1 | A |
|---|---|---|---|---|
| one malicious seat | holds standing position signatures for every card at every height it stood. Can seal one of them at an old height h on a fork, win by lower identity, and displace everything above h down to the last cut: machine re-sign, plus a permanent loss for decisions that conflict with the sealed one (r2). Route 3's rank removes nothing here | forks only with DCs whose `min(view)+K >= h`, so at most K decision-blocks deep. Non-conflicting decisions are only re-sealed; conflicting ones (plus the cascade) void | as route 2, plus serving a sub-DAG to a rejoiner (unsettled UI) and equivocating blocks (flagged) | cannot fork among unmodified builds; can stall as a leader |
| stale old device (same key) | signs and seals as the seat until N3 stops it | same | same | an old incarnation's signatures are invalid after the restore height |
| m-1 colluders | nothing beyond one seat | same | same | same |
| proposer | - | grinds `decision_id` to win order inside one block (accepted residual: needs m approvals anyway) | grinds the order at one height (same) | - |

### 4.6 The yardstick: F1-F7 per route

| scenario | today | route 3 | route 2 | route 1 | A |
|---|---|---|---|---|---|
| F1/F2 two cards at h | loser displaced, machine re-sign (approvers online); effects early | same; effects gated | loser re-sealed, nobody needed; conflict pair: one void | both apply; conflict + cascade void | no fork |
| F3 partition, 2 of 5 | permanent split | **permanent split** | the fork choice converges; the minority's DCs re-sealed (within K, else re-sign) | merges | both sides halt (quorum 4) |
| F4 two restores of one seat | two branches; MLS mismatch possible | same + rank does not apply (both `Restored`); C.3 | second voided (spent); C.3 | second void; C.3 | one per height; needs s(n,m) survivors |
| F5 restore vs card at h | card may win; device unanchored (17 h) | restore wins; card re-signed | restore wins (rank); card re-sealed | both apply | no fork |
| F6 cut vs card | split in ~half the orders | cut wins; card re-signed above | cut wins; card re-sealed | card re-sealed above the cut | no fork |
| F7 signer variants | fixed by block-v2 | - | - | - | - |
| what applied can be undone | anything above the last cut (re-signed; conflicts lost) | same | conflicts and cascades, <= K deep for an adversary; to the cut for an honest long fork | conflicts and cascades, <= K deep | nothing |
| one-survivor restore (2-of-3) | yes | yes | yes | yes | **no** |
| liveness, one seat away | cards seal; cuts stop | + gated effects stop | same | same | 2-of-3 ok; restores stop |

### 4.7 Cost per route (the review's accounting)

| | route 3 | route 2 | route 1 | A |
|---|---|---|---|---|
| D (`effect_gate_plan.md`) | 68 | 68 | 68 | ~10 (only the re-key and wakes need thought) |
| core build | 40 (rank rule + activation 24, C.10 16) | 184 | 300 | 164 [FROM SPEC] |
| missing items the review named (wiki export, ADR + doc rewrites, height-keyed state, DoS bounds, recovery over the new shape) | 6 | 40 | 110 | 30 [INFERRED] |
| C.3 + N3 (with reviews) | 26 | 26 | 26 | 26 |
| reviews and fix rounds | 16 | 85 | 130 | 50 |
| field runs | 10 | 30 | 40 | 30 |
| **total** | **~166** | **~430** | **~670** | **~310** |
| range | 150-200 | 360-480 | 580-750 | 250-350 |
| release | patch-sized lanes (one activation) | own release | own release | own release |

### 4.8 Recommendation

Route 3 now, D first. It closes the field's worst shapes:

- the 17 h unanchored device (r4);
- 5f (r5);
- irreversible effects (r3);

for about a third of route 2's cost, overrides no invariant, and keeps
one-survivor restores. Route 2 is the follow-up candidate: it removes r1
and r6 and bounds r8 to K, at about 430 h and one ADR. Route 1 buys almost
nothing over route 2 for about 240 h more, two overridden invariants and
lost completeness: drop it. A is not worth scheduling (it removes one-survivor
restores, which the owner rejected).

What would change it:

| observation | consequence |
|---|---|
| after route 3, the field shows cards stuck because their approvers were away when a fork displaced them (r1), or a split in a 2m <= n republic (r6) | go to route 2 |
| the owner wants vault answers and the purse final while a seat is away | only A gives that; reconsider A and its restore price |
| D's finality stalls too often in the field (seats silent for days) | OD3 releases, or route 2 |

## 5. Route 1 in detail (kept for the record; not recommended)

### 5.1 Model

- DAG of single-sealer merge blocks: `molt-merge-block-v1 = rid, height = 1 + max(parent heights), sorted parent ids, sorted decision ids, sealer`.
- An honest sealer names every tip.
- Order: blocks by `(height, block_id)`, DCs inside by `decision_id`, first occurrence applies.
- R-view, K, R-fresh as §4.1.
- Height = DAG depth, which R-fresh makes a count of decision blocks.

### 5.2 Hard reject versus void

| check | today | route 1 |
|---|---|---|
| sealer sig, DC sigs >= m distinct, consent sig, static payload (`check_vault_op`), height rule, R-view, K, R-fresh, known variant | reject | reject the block and its descendants (overrides all-or-nothing: ADR) |
| vault enabled, feature on, consent fresh/spent, proposal id reuse | reject | void at the DC's position in the order |
| the same DC again in a concurrent block | reject | skipped (first occurrence) |
| wiki / kanban / vault / wallet rules | void | void |

### 5.3 Per surface

| surface | merge rule | conflicts | effects |
|---|---|---|---|
| Memory | strict fold over the order | later patch VOID; **cascades** (K2) | none |
| Quests | changeset fold | later breaking changeset VOID; cascades | wake (harmless) |
| Organization | LWW slots; features a union | last in order wins | relay pool: only with merged tips |
| Files | LWW per share; delete is NOT terminal in the fold (`files_state.rs:236-271`): a concurrent persist ordered later revives the share | last wins | delete forgets the path: D |
| Vault | fold; grant valid on the current version | grant vs concurrent replace | answer: D (effect gate OD2) |
| Wallet | first init / purse in order | later VOID | purse: D |
| `Restored` | first in order spends the anchor | second restore of one seat VOID | re-key early; C.3, N3 |
| Cuts | n-of-n (verifier checks n), one per predecessor, frontier = the proposer's tips | blocks outside the frontier re-sealed above | prune |

### 5.4 Receive

```mermaid
flowchart TD
    R[merge block arrives] --> V{known variant?}
    V -- no --> STOP[older build: stop]
    V -- yes --> D{held already?}
    D -- yes --> IGN[ignore]
    D -- no --> S{sigs, height rule, R-view, K, R-fresh?}
    S -- no --> REJ[reject it and descendants; evidence]
    S -- yes --> P{parents held?}
    P -- yes --> INS[insert; refold from its position; card verdicts may flip both ways]
    P -- no --> CUT{height at or below my cut?}
    CUT -- yes --> RS[re-seal its unconsumed, unexpired DCs above my tips]
    CUT -- no --> BUF[buffer; have/want with my tips]
    INS --> UNS[everything above my cut stays unsettled; gated effects wait for the next cut]
```

### 5.5 Smallest example (F1)

```mermaid
sequenceDiagram
    participant A
    participant B
    participant C
    Note over A,C: head height h-1
    Note over A: A signs D1 with view h-1
    Note over C: C signs D2 with view h-1
    Note over B: B signs D1 and D2, view h-1, once each
    B->>A: B on D1
    B->>C: B on D2
    Note over A: seals X = {D1}, parents {T}, height h (h > h-1, h <= h-1+K)
    Note over C: seals Y = {D2}, parents {T}, height h
    A->>C: X
    C->>A: Y
    Note over A,C: both apply in decision-id order; a conflict voids the later, possibly cascading
```

### 5.6 Cuts and catch-up

| item | rule |
|---|---|
| signed | `CutFrontier { frontier, state_hash, flags }` over `molt-merge-cut-v1`, checkpoint-v11 (consumed decision ids, the frontier) |
| verifier | n distinct signers (MEDIUM-2) |
| one per predecessor | a seat signs at most one cut per previous cut, durably; two n-signed cuts over different frontiers are then impossible |
| co-sign | fetch the frontier's ancestry if missing, then sign; extra local blocks are re-sealed above after the seal (no decline, no re-cut: no livelock) |
| open cards | allowed (their DCs survive the cut within K) |
| cut height | 1 + max(frontier heights); anchors = the cut block; frontier blocks are pruned |
| catch-up | have/want; **a rejoiner treats all above its cut as unsettled until the next cut**: no completeness proof (MEDIUM-3) |

### 5.7 Deletion table, corrected

The verdicts of rev 1 that the review overturned are marked **(rev 2)**.
Nothing is deleted before every republic has activated.

| # | mechanism | route 1 | ~lines |
|---|---|---|---|
| 1-4 | pace, sealing line, fallback turns, smallest first | shrink to a politeness delay | -150 |
| 5 | parking head+2 | delete | -50 |
| 6 | re-sign per head move | shrink: per K/2 **(rev 2)** | -80 |
| 7 | re-send after heal | delete | -30 |
| 8-9 | tie-break, deep reorg | delete; replaced by insert + refold | -265 |
| 10 | signer-variant relink | legacy only | 0 |
| 11-12 | block-v2, change-v3 | keep (legacy verification) | 0 |
| 13-14 | divergence marks, stale filter | delete | -100 |
| 15-17 | samples, backoff, beacon | change / keep | 0 |
| 18-21 | escalation, heal rounds, push, unsettled gates | shrink / delete | -140 |
| 22-24 | displaced card, displaced restore, displaced vault audit | **shrink, not delete (rev 2)**: verdict flips both ways (applied->void, void->applied) need the same card-state return, stance bookkeeping and audit, now driven by the refold | -50 |
| 25 | evidence bundles | shrink to a DAG export | -300 |
| 26 | branch choice | delete | -1,400 |
| 27 | Strict Order Mode | keep dark | 0 |
| 28-30 | lag guard, cut-over-card plan, 2m>n rule | delete / delete / keep | 0 |

About -2,500 lines; +4,500-5,500 added (DAG store, verifier, refold-driven
card flips, have/want, cuts, wiki export, the height-keyed state across 27
files) [INFERRED].

### 5.8 Migration

| item | content |
|---|---|
| activation | feature key, every seat's capability, `block-v2` active; H = the height after the enabling block |
| a republic with a lost seat or a lasting fork | never activates. **The legacy code stays until every republic has activated** (MEDIUM-5), so nothing of §5.7 is deleted on a release timer |
| wall | storage version 6; an older build stops at the first merge block |
| rollback | none after H |

## 6. Staging of the recommended route (3)

| step | what | owns | after | parallel | h |
|---|---|---|---|---|---|
| D | `docs_archive/chain/effect_gate_plan.md` §7 (G1-G7) | `chain/finality.rs`, `vault/grant.rs`, `files_state.rs`, `net/mirror.rs`, `compaction.rs`, `wallet_run.rs` | OD1-OD3 | C.10, C.3 | 68 |
| C.10 | pin the field shape red; persist `sealed_restores`; fix what it finds | `chain/sync.rs`, `chain/governance.rs` | - | D | 16 |
| C.3 + N3 | eviction of an unanchored device; an old device stops on its own restore | `chain/membership.rs`, `molt-net/src/mls.rs`, `net/presence.rs` | C.1 merged | D | 26 |
| rank | (cut, `Restored`, other) at one height, one activation (§C.4c's design); the ignored `a_cut_and_a_card_at_one_height_end_on_one_chain` turns green | `chain/sync.rs` `tie_break`/`try_reorg`, `chain/projection.rs`, activation | D, C.10 | - | 24 |
| field + docs | Tor runs on copies; `persistent_chain.md`, `chain_reorg.md`, the whitepaper | - | all | - | 16 |
| reviews | one per step | - | each | - | 16 |
| **total** | | | | | **~166** |

Red tests for the rank step:

- a `Restored` and an `Applied` at one height end on the `Restored` in every arrival order;
- a cut with n signatures beats a card at its height in every order;
- a seat never crosses its anchor cut;
- the rank applies from H only;
- two seats on mixed builds before H keep today's rule.

## 7. Staging of route 2 (if chosen later)

| step | what | h |
|---|---|---|
| S1 | ADR; layouts (decision, decision signature, seal block, cut, checkpoint-v11) + byte pins | 22 |
| S2 | verifier: sealer sig, certificates, R-view, K, R-fresh, n for cuts, one cut per predecessor | 30 |
| S3 | governance: sign once, re-sign per K/2, seal by any holder | 30 |
| S4 | sync: rank fork choice, re-seal queue instead of return-to-vote, card-state flips | 40 |
| S5 | activation, wall, mixed versions, a forked republic | 18 |
| S6 | wiki export rework | 16 |
| S7 | MCP / status / GUI (.slint, window build) | 18 |
| S8 | stateright stability model + keystones F1-F7 | 30 |
| C.3 + N3, D | prerequisites | 94 |
| reviews and fix rounds | | 85 |
| field runs, docs | | 47 |
| **total** | | **~430** |

Byte pins: `decision_bytes_v1_pins_every_change_arm`,
`decision_sig_v1_pin`, `decision_id_excludes_views_and_signers`,
`seal_block_v1_pin`, `cut_v1_pin_and_n_signers`,
`checkpoint_v11_pin_and_legacy_hashes_as_v10`.

Stability keystones:

- a decision settled at one seat is never later voided under an adversarial sealer within K;
- a DC whose signers saw height v never lands at or below v;
- a sealer cannot raise the height without a fresh decision;
- an old device's seals after N3 are refused.

## 8. What the review changed in the cost picture

Rev 1's 293 h for route 1 is withdrawn. Rev 1 left out, among other things:

- reviews at the observed per-lane rate;
- field runs;
- the wiki export;
- the R-view layout;
- cut rules;
- the height-keyed state;
- C.3 and N3;
- docs and the ADR.

Route 1 is now ~670 h with D, inside the review's 450-700 range.

## 9. Open questions

**Block D:** OD1-OD3 in `docs_archive/chain/effect_gate_plan.md` §8 (final = max(cut, every seat reports); gate the vault answer; an operator release). They block v0.1.4, not the route choice.

**Block the route choice:**

| # | question | options | recommendation |
|---|---|---|---|
| QR1 | which route | 3 now / 2 now / 1 / A | 3 now; decide 2 on field data |
| QR2 | accept overriding "signatures are position-bound" (routes 1, 2) and "verify is all-or-nothing" (route 1) by an ADR | yes / no | only if route 2 is chosen; never for route 1 |
| QR3 | K (routes 1, 2) | 32 / 64 / 256 | 64: covers the field's worst fork (36 decisions) and bounds an adversary's flip |
| QR4 | legacy code lifetime | until every republic has activated / on a timer | until every republic activated (a timer strands the republics with a lost seat) |

**Do not block:**

| # | question | recommendation |
|---|---|---|
| Q5 | one activation for the two rank rules, or the cut rule alone first | one activation |
| Q6 | random proposal ids for new cards | not needed for route 3 |
| Q7 | A in the release after | no; revisit only if vault answers must be final while a seat is away |
| Q8 | the 2m > n founding rule | keep |
| Q9 | how a voided or re-sealed decision shows in the UI (routes 1, 2) | `voided by a concurrent decision` / `moved` |
| Q10 | what an old or stolen device may do as a sealer | nothing after N3 in every route; before N3 the same as today |
| Q11 | do settlement witnesses need empty blocks | no: rule (b) is dropped, finality is the cut |

## Appendix A. Code references (cb4ea528 = 654ab8f6 for `crates/molt-engine/src/chain`)

| claim | file:line |
|---|---|
| change bytes v2/v3; variant tags | `crates/molt-core/src/chain.rs:249-393` |
| unknown variant must stop a reader | `crates/molt-core/src/chain.rs:64-67` |
| consent v2 bytes; window 1024 | `crates/molt-core/src/chain.rs:427, 554-581` |
| LWW slots | `crates/molt-core/src/chain.rs:686-724` |
| block identity v2 without signers | `crates/molt-core/src/chain.rs:916-923` |
| wiki strict apply, VOID | `crates/molt-core/src/wiki_fold.rs:294-358, 380-411` |
| kanban changeset VOID | `crates/molt-core/src/kanban_fold.rs:1-5` |
| `Joined` refused; `Restored` keeps the key | `crates/molt-engine/src/chain/verify.rs:309-332` |
| consent counted once | `crates/molt-engine/src/chain/verify.rs:400-447` |
| consent fresh / spent rejects | `crates/molt-engine/src/chain/verify.rs:500-504, 513-530` |
| height, prev, double apply; m for every kind including cuts | `crates/molt-engine/src/chain/verify.rs:562-613` |
| vault/legacy cut kinds; folded once | `crates/molt-engine/src/chain/verify.rs:701-721` |
| vault op rejected before enabled | `crates/molt-engine/src/chain/verify.rs:860-867` |
| wiki export verifier over position-bound blocks | `crates/molt-engine/src/chain/verify.rs:1067-1097` |
| features a union | `crates/molt-engine/src/chain/projection.rs:226-245` |
| full refold | `crates/molt-engine/src/chain/projection.rs:552-592` |
| standing approvals; re-sign; re-send | `crates/molt-engine/src/chain/governance.rs:230-244, 356-411` |
| cut needs n at the sealer only | `crates/molt-engine/src/chain/governance.rs:784-791` |
| block effects; re-key at apply; cut arm and prune | `crates/molt-engine/src/chain/governance.rs:1196-1379` |
| "the human is not asked again" | `crates/molt-engine/src/chain/governance.rs:1417-1470` |
| auto cut: lowest seat, no vote open | `crates/molt-engine/src/chain/checkpoint.rs:49-95` |
| deep reorg; tie-break | `crates/molt-engine/src/chain/sync.rs:672-822, 1048-1156` |
| displaced restore re-registers change + consent; `card=unknown` | `crates/molt-engine/src/chain/sync.rs:985-1027, 1010-1013` |
| displaced card reopens with the own approval | `crates/molt-engine/src/chain/sync.rs:1029-1044` |
| re-key irreversible | `crates/molt-engine/src/chain/membership.rs:1330-1346, 1475-1483` |
| proposal ids strided per seat | `crates/molt-engine/src/proposals.rs:597-611` |
| supersede walk | `crates/molt-engine/src/proposals.rs:4128-4216` |
| vault effects, stale cards | `crates/molt-engine/src/vault/deposit.rs:316-380` |
| vault answer on commit | `crates/molt-engine/src/vault/grant.rs:418-453` |
| files fold: delete not terminal; delete forgets the path; open-vote door | `crates/molt-engine/src/files_state.rs:236-271, 287-294, 490-493` |
| wallet first init / purse; prune when final | `crates/molt-engine/src/wallet_run.rs:1099-1200` |
| `block_ts` keyed by height | `crates/molt-engine/src/lib.rs:1199` |
| MLS lowest commit digest | `crates/molt-net/CLAUDE.md:26-32` |

## Appendix B. Review findings and their disposition

| finding | disposition | where changed / why |
|---|---|---|
| HIGH-1 backdating | **partly** | fix accepted: R-view + K (§4.1); residual flip <= K, only against decisions no approver knew. Refuted: "today a seat can only delay". Standing position signatures exist for every standing card at every height (`governance.rs:356-383`); sealing one at an old height on a fork and winning by identity (`sync.rs:672-822`) supersedes conflicting winners for good (`proposals.rs:4128-4216`), down to the cut (§4.5) |
| HIGH-2 height pumping, old device | **partly** | R-fresh and K in decision-blocks accepted (§4.1); the old-device actor added (§2 K7, §4.5). A per-sealer rate bound is refuted as redundant: with R-fresh the height moves only with certified decisions |
| HIGH-3 settled (b) | accepted | dropped; D's finality is `max(cut, every seat reports)` on today's chain (`effect_gate_plan.md` §2), a rule that is live with every seat online and stalls, never lies, with one silent; route 1 above-cut stays unsettled (§5.4) |
| HIGH-4 invariants, wiki export | accepted | ADR (QR2), the wiki export in §4.1 and both stagings |
| MEDIUM-1 cascade | accepted | K2; §5.7 items 22-24 now "shrink"; the model property is stability (§2a, §7) |
| MEDIUM-2 cuts | accepted | n in the verifier, one cut per predecessor, no decline / re-cut loop, cut height and kinds specified (§4.1, §5.6) |
| MEDIUM-3 catch-up completeness | accepted | route 1 treats above-cut as unsettled (§5.6); route 2 keeps the hash chain (§4.3) |
| MEDIUM-4 MLS mismatch | accepted | C.3 and N3 are prerequisites, estimated in every route (§4.7) |
| MEDIUM-5 stranding | accepted | legacy code until every republic has activated (§5.8, QR4) |
| LOW proposer grinding | accepted as a residual | §4.5; no fix without a shared random source |
| LOW re-sign splits the vote | accepted | base removed from the DC; id independent of the view (§4.1) |
| LOW features changing verification | accepted | §4.1 "features" |
| LOW files delete never voided | **refuted** | the fold is LWW, not terminal: a later persist overwrites a delete (`files_state.rs:236-271`); the door refusing it is local only (`files_state.rs:490-493`). D still matters in routes 1/2 |
| LOW height-keyed code | accepted | route 1's estimate (§4.7); routes 2, 3 keep heights |
| review Q1 | accepted | QR3 with R-view + R-fresh |
| review Q2 | accepted | K in decision-blocks |
| review Q3 | **partly** | vault and purse gated (`effect_gate_plan.md` OD2, E-W2); the files part refuted as above; the re-key prerequisite accepted |
| review Q4 | accepted | QR4 |
| six questions the doc should have asked | accepted | QR2, §4.1 wiki export, §4.1 cuts, Q10, `effect_gate_plan.md` OD1/OD2, Q11 |
| simpler routes | accepted | §4 |
| "today's re-vote is a machine re-sign" | verified | `governance.rs:1417-1470`, `sync.rs:1029-1044`; residual cost in §4.4 |
| prior art name-dropped | accepted | §2a |
| cost | accepted | §4.7, §8 |

Counts: 18 accepted, 3 partly, 1 refuted.

## Appendix C. Not verified

- All estimates are inferences.
- The line counts are rounded from function spans.
- K = 64 rests on one field figure (36 decisions dropped by one rebase).
- That `sealed_restores` forgetting is the field's C.10 failure is a hypothesis; the red test decides it.
- Prior art was read by a research pass, not line by line by me.
- The claim that a malicious seat today can fork at an old height with standing position signatures is traced through `own_signature_stands`, `tie_break` and `try_reorg`, not run.
