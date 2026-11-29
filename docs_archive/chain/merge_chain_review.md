# Review of the merge chain design

**Status (archived 2026-11-29): ANALYSIS CONSUMED by rev 2 of `docs_archive/chain/merge_chain_design.md` (Appendix B there lists each finding's disposition).**

**Status before archiving: REVIEW of 2026-11-28 against the untracked design draft; verdict: not sound as written, fixable with named changes.**

Adversarial, read-only review of the merge chain design ("merge, do not
rebase"). Tags: **[VERIFIED in code]** (read on master df312a19),
**[FROM DOC]** (the merge chain design or another cited document says so),
**[INFERRED]** (deduction). "Design :N" means line N of the merge chain
design. Seats A, B, C (D, E) are invented.

## 1. Verdict

**Not sound as written; sound with named changes.** The core idea holds:
roster identity keys and m are fixed after founding (`Joined` hard-rejected,
`Restored` must keep the key, `crates/molt-engine/src/chain/verify.rs:301-332`;
`rule_m` copied from the genesis and never changed, `verify.rs:617-627`)
[VERIFIED in code], so a decision certificate (DC) verifies without its
position, and a deterministic linearization of a block SET converges.

What does not hold is the set of guarantees built around it: one sealer can
backdate a decision and void others retroactively (HIGH-1); one seat can
pump the height and expire every approval and restore consent (HIGH-2);
"settled" rule (b) is neither safe nor live (HIGH-3); two binding invariants
are overridden silently and a public verifier breaks (HIGH-4); "only
conflicting pairs change verdict" is false (MEDIUM-1); cuts lack a
one-per-predecessor rule and an n-of-n verifier check (MEDIUM-2); untrusted
catch-up loses its completeness proof (MEDIUM-3); the double-restore MLS
repair depends on unbuilt lanes (MEDIUM-4); Q4(a) strands the republics that
need the change most (MEDIUM-5). None of this argues for alternative A.

## 2. Findings

### HIGH-1: one sealer backdates a certified decision and voids decisions applied long ago

- **Rule as written.** A merge block's height is `1 + max(parent heights)`
  (design :107, :137); the only placement constraint is R-base: the DC's
  `base_id` must be in the containing block's ancestry (design :130)
  [FROM DOC].
- **Schedule (n=3, m=2).** C proposes wiki patch d on base T (height 100);
  A and C sign it, the card stays open. Meanwhile patch e on the same page
  is sealed at height 140 and applied everywhere; its effects fire. C, who
  holds m signatures for d, seals a block with parents `{T}` (height 101).
  Order: d before e; e is VOID on every seat. Reach: up to W = 1024 heights
  back (design :142) or to the last cut.
- **Self-contradiction.** The design rejects option (a) because "a card open
  two days sorts into the past and can void a decision applied two days
  ago" (design :96), then grants exactly that power to any single sealer in
  option (c) [FROM DOC].
- **Comparison with today is wrong.** The design says a seat today "can grind
  a lower block identity and displace a whole branch" (design :33, :276).
  Under block-v2 the identity excludes the signer set and member signatures
  cover `height ‖ prev ‖ change`
  (`crates/molt-core/src/chain.rs:911-929`) [VERIFIED in code]; a single
  seat can only seal what m signed at that exact position. Displacement
  today ends in an automatic re-sign, "the human is not asked again"
  (`crates/molt-engine/src/chain/governance.rs:1417-1420`) [VERIFIED in
  code]. Under the design the loss is a permanent void. One seat moves from
  "can cause delay" to "can retroactively void a ratified decision"
  [INFERRED].
- **Change required.** Each signer's signature commits to its own view (its
  tips, or the highest block it held); a block must have every signer's
  view in its ancestry (call it R-signers, a hard reject). The DC's lower
  bound becomes the join of what its m approvers had seen, so a flip is
  only possible against decisions none of them knew.

### HIGH-2: one seat pumps the height and expires every approval and restore consent

- **Rule as written.** A block needs only one DC, already-consumed DCs are
  allowed ("a DC already applied: keep the block", design :215), height is
  depth (design :107, :137) [FROM DOC].
- **Schedule.** Seat C chains 1024 blocks, each re-carrying an old consumed
  DC, in seconds. Every open DC passes `base_height + W` and is VOID
  (design :142). Restore consent v2 freshness is counted in heights
  (`verify.rs:500-501`, window `chain.rs:424-427`) [VERIFIED in code]: a
  returning device's consent goes stale before it can seal, for as long as
  C keeps pumping.
- **Today** the height moves only with an m-signed block (`verify.rs:595-602`)
  [VERIFIED in code], so this power is new.
- **The old-device actor.** A restore keeps the identity key
  (`verify.rs:319-332`) [VERIFIED in code], so a lost or stolen old device
  keeps sealer power for life, bounded only by whether it can still inject
  into the transport. The design's security table (design :274-279) never
  considers this actor, which is exactly the one recovery exists for.
- **Change required.** A block must carry at least one DC not in its
  ancestry; expiry measured in decision-carrying blocks or cut epochs, never
  raw depth; a per-sealer rate bound; the old-device actor added to the
  security section.

### HIGH-3: "settled" rule (b) is neither safe nor live

- **Rule as written.** Settled at seat r once r holds, from every roster
  seat, a block sealed by that seat with the decision in its ancestry
  (design :179-184) [FROM DOC].
- **Not live.** Sealing stays "lowest heard signer seals first" (design
  :299) and a block needs at least one decision (design :109). A seat that
  never seals never produces a witness, so (b) never fires; files delete
  and the wallet purse then wait for a cut, and cuts are n-of-n
  (`governance.rs:784-791`) [VERIFIED in code]. Schedule: n=5, m=3, seat E
  away for a week: nothing settles for a week.
- **Not safe.** HIGH-1 voids a decision (b) already called settled; a
  restored seat's old device seals blocks the new device's witness never
  covers (the design admits "heuristic", design :183).
- **Consequence.** S1 (D) is built on (b), so the design ships irreversible
  effects gated by a rule one bad seat, or one honest old device, breaks.
- **Change required.** Explicit empty witness blocks AND R-signers, or drop
  (b) and state plainly that gated effects wait for an n-of-n cut, a product
  regression for wallet and file deletes while any seat is offline.

### HIGH-4: two binding invariants overridden silently; the public wiki export verifier breaks

- `CLAUDE.md:310` "Signatures are position-bound" and `CLAUDE.md:316`
  "`verify_chain` is hard-reject, all-or-nothing ... no soft path"
  [VERIFIED in code]. The design removes the first and softens the second
  (§3.6 voids; per-block reject with descendants, design :36) [FROM DOC]
  without naming either.
- `verify_wiki_export` and its example binary prove a chain SUBSET through
  position-bound signatures (`verify.rs:1046-1068`, `verify.rs:1067`;
  `crates/molt-engine/src/wiki_export.rs:13, 280`) [VERIFIED in code]. Under
  the design a wiki bundle cannot prove order or voids without the merge
  blocks. Neither the deletion list (design §8) nor the staging (design
  §11) mentions it.
- **Change required.** An ADR overriding both invariants explicitly; a wiki
  export layout and verifier rework, staged and estimated.

### MEDIUM-1: a late insert flips decisions that do not conflict with it

- **Claim.** "only conflicting pairs can change verdict" (design :212)
  [FROM DOC].
- **Schedule.** Patch X edits line 2; patch A edits lines 1-2; patch B edits
  line 1. Order A, B: A applied, B void. X arrives and sorts before A: A
  void, B applied. B does not conflict with X, yet flipped. The wiki apply
  is strict all-or-nothing (`crates/molt-core/src/wiki_fold.rs:294-358`,
  cited by the design) [FROM DOC].
- **Model check targets the wrong property.** S10's "no two final states"
  (design :405) holds trivially for any deterministic linearization. The
  property to check is stability: a decision settled at any seat is never
  later voided, with an adversarial sealer and a duplicated device.
- **Change required.** Drop the claim; effect gating must handle both
  applied-to-void and void-to-applied, which is the "displaced" machinery
  design §8 items 22-24 claim to delete, renamed.

### MEDIUM-2: cuts lack a predecessor rule, and the verifier accepts m-of-n cuts

- **Verifier.** `verify_next` checks `signers >= rule_m` for every kind,
  cuts included (`verify.rs:595-602`); n-of-n is enforced only on the
  sealing side (`governance.rs:784-791`) [VERIFIED in code]. Under the
  design the cut is the only real finality, so the verifier must check n
  for `CutFrontier`.
- **Two cuts.** Nothing says a seat signs at most one cut per predecessor
  (design :261-266) [FROM DOC]. Q5(b), and the "decline once" of Q5(a),
  let a seat sign a frontier that misses a block it holds. Schedule: cut K1
  with frontier containing P but not Q, cut K2 containing Q but not P, both
  reach n; seats prune to different floors and fold the re-sealed DCs in
  different orders: a split.
- **Liveness.** The design removes "no card open" (design :263) while blocks
  keep arriving; today the vote-open guard prevents the re-propose loop
  (`crates/molt-engine/src/chain/checkpoint.rs:73-89`) [VERIFIED in code].
  Cut rounds can livelock in a busy republic [INFERRED].
- **Unspecified.** R-pre and R-base for a DC whose base was re-sealed (not
  pruned) and no longer exists; whether frontier blocks stay as anchors; the
  cut's own height; the vault versus non-vault cut kinds
  (`verify.rs:701-712`) [VERIFIED in code] collapsed into one `CutFrontier`.

### MEDIUM-3: catch-up from an untrusted server loses its completeness proof

- Today a hash chain forces a server to serve a stale prefix, a state that
  existed. Under the design it can serve a downward-closed sub-DAG: drop tip
  X, keep tip Y. If X sorts before Y and conflicts, the rejoiner shows Y as
  applied, a state no honest seat ever had [INFERRED].
- Have/want with "my tips plus up to 16 sampled ancestors" (design :213) is
  not a proof. Effects are safe only if D is sound (back to HIGH-3).
- **Change required.** A rejoiner treats everything above its cut as
  unsettled until witnesses arrive, and the UI does not present it as
  current.

### MEDIUM-4: the double-restore MLS mismatch depends on unbuilt lanes

- Each coordinator re-keys when it applies the restore
  (`governance.rs:1279-1309`) [VERIFIED in code]. The chain picks the winner
  by decision-id order; MLS by lowest commit digest
  (`crates/molt-net/CLAUDE.md:26-40`) [VERIFIED in code]. Independent, so a
  mismatch in about half the F4 schedules [INFERRED].
- **Schedule.** R1 (A + B' consent) and R2 (C + B'' consent), both naming
  B's old anchor. Chain keeps R1; MLS keeps C's commit (B''). B' holds the
  working anchor but no MLS leaf.
- "Evict the device" is C.3, an open lane: evict B'' and re-add B' through
  another commit with the KeyPackage A still holds. B'' keeps full chain
  voting and sealing power (same identity key), so N3 is load-bearing.
  F4's fix under the design depends on C.3 and N3, which are not in its
  estimate.

### MEDIUM-5: Q4(a) strands exactly the republics that need the change most

- Activation needs an n-of-n cut (design :358, :361) [FROM DOC]. A republic
  with a lost seat, or a fork that never heals, never activates; Q4(a) then
  ships "a build refuses to extend a legacy chain" one release later
  (design :423), and those republics stop.
- **Change required.** Keep the legacy code until every republic has
  activated (Q4(b)), or give activation a path that does not need n-of-n.

### LOW

- **Proposer grinding.** "The id is content-fixed, so a sealer cannot grind
  it" (design :135); the PROPOSER can grind `decision_id`, and Q6(b)'s
  random proposal ids (design :425) make it free. Proposers then win
  equal-height conflicts.
- **Re-sign at W splits the vote.** A re-sign is a new DC with a new id and
  the same change (design :143). Signatures split across the two ids, so at
  m = 2 neither may certify. The rule for "same proposal id, same change,
  different base" is unspecified.
- **Features that change verification.** block-v2 is position-dependent
  (`verify.rs:129-140`) and `chain-lock` exists (`chain.rs:441`) [VERIFIED
  in code]. The design needs a general rule: no feature may change DC
  validity except at a cut; refuse `chain-lock` from H.
- **Files delete.** Files is last-write-wins, so under the design a delete is
  never voided, only overwritten later; D for files matters only on the
  legacy chain [INFERRED].
- **Height-keyed code is underestimated.** `block_ts: HashMap<u64, u64>`
  (`crates/molt-engine/src/lib.rs:1199`) and its users
  (`governance.rs:1257`); 418 non-test `.height` uses in 27 molt-engine
  files; 88 `chain.blocks` sites [VERIFIED in code].

## 3. The doc's open questions

- **Q1 (sealer chooses position).** (a) is right, but only with R-signers
  (HIGH-1) and a fresh decision required per block (HIGH-2). Without them
  (a) gives one seat a retroactive veto.
- **Q2 (signature lifetime).** (c), measured in decision-carrying blocks or
  cut epochs, never raw depth.
- **Q3 (when each irreversible effect fires).**
  - Vault answer at once: acceptable only with R-signers; the remaining flip
    is against a truly concurrent replace, and the reader then gets a
    version the voters approved.
  - Files: settled-gating is unnecessary under the design (LWW).
  - Purse address "only below a cut" ties the treasury to n-of-n liveness;
    say so to the owner, or define a witness rule that is actually live.
  - Restore re-key cannot wait, so C.3 and N3 are prerequisites, not
    residuals.
- **Q4 (legacy lifetime, feature key).** (b), or (a) only with a
  non-n-of-n activation path (MEDIUM-5).

**Questions the doc should have asked:**

1. Do we accept overriding two CLAUDE.md invariants (an ADR)?
2. What replaces `verify_wiki_export`?
3. May a seat sign two cuts, and must the verifier check n?
4. What may an old or stolen device, holding the unchanged identity key, do
   as a sealer?
5. Is "nothing settles while one seat is away" acceptable for wallet and
   files?
6. Do settlement witnesses need empty blocks?

## 4. Simpler routes the doc skipped

- **Today's "re-vote" is already a machine re-sign**
  (`governance.rs:1417-1420`) [VERIFIED in code]. The real field costs are
  that m approvers must be online again, and the restore and cut
  collisions.
- **D plus three targeted rules** would cover the field's worst cases at a
  fraction of the cost [INFERRED]:
  1. At a tie, a `Restored` always beats an `Applied` (a content class,
     nothing to grind). Fixes the F5 / 17-hour shape.
  2. Ship the already-decided cut-over-card rule (5f).
  3. Make the restore's consent and survivor signatures survive
     displacement automatically.
- **A linear chain with position-free decision signatures.** A single
  sealer, a deterministic fork choice, the losing branch's DCs re-sealed
  automatically above the winner. Same "no re-vote" semantics, but it keeps
  the linear verifier, the height-keyed code and most of the hash-chain
  completeness. Needs the same R-signers bound. Not among the options the
  design weighs in its §3.2 [INFERRED].
- **Prior art is partly name-dropped.** The inclusive block-chain protocols
  resist backdating through main-chain weighting (proof of work); the
  design drops that and puts nothing in its place. Kleppmann's results
  concern I-confluent updates; the design's voiding is plain deterministic
  replay. "Leave `ruma-state-res`" is correct. The hand-rolled algorithm is
  small; the risk is the unproven stability property, which no crate
  supplies [INFERRED].

## 5. Cost

293 h is not credible. Reviews get 45 h for 11 security-core steps, while
recent lanes each needed a fix round after review. Missing from the staging:

- the wiki export rework,
- the R-signers layout,
- witness blocks,
- the cut predecessor rule and the n-of-n verifier check,
- recovery and anchor-bootstrap paths over a DAG,
- the height-keyed state across 27 files,
- the old-device and DoS bounds,
- the ADR and rewrites of `docs_archive/chain/persistent_chain.md` and
  `CLAUDE.md`,
- field runs,
- the .slint history view plus the window build,
- C.3 and N3 as prerequisites.

**Range: 450-700 agent-hours, centred near 550** [INFERRED]: roughly 300
build, 100 for the missing items, 120 for reviews and fix rounds, 40 for
field runs. For comparison, the rejected plan in
`docs_archive/chain/no_split_plan.md` was about 164 h. D alone (about 24 h)
is plausible and should ship first regardless. Alternative A on top of the
design is not worth deciding before the design's actual guarantees are
fixed.
