# The Persistent-Change Chain

How a MoltRepublic republic keeps **one** shared, tamper-evident record of
everything that changes its persistent state. This document describes the chain
**abstractly** — what a block is, what it is signed over, and what a verifier
checks — then points at the code.

It is the state-model companion to `founding_ritual.md`: the founding produces
the chain's first block, and everything the republic later ratifies extends it.

> **Status (2026-07-08).** Phases 1–2 are implemented. Phase 1: the block
> format, its canonical bytes, and full hard-reject verification. Phase 2: the
> chain is persisted + verify-loaded, and **real threshold governance runs over
> the mesh** — a chain-governed republic signs approvals, gossips them, seals a
> block at m distinct signatures, broadcasts it, and every member converges
> (proven end-to-end over the direct MLS mesh in
> `two_instances.rs::founding_governs_over_the_direct_mesh`). Phase 3 (catch-up
> sync) is wired too — out-of-order buffering + a survivor-serves-the-suffix
> request/response. Phase 4 (recovery) is REAL end to end — the recovery ritual
> (`recovery_ritual.md`) re-admits a total-loss member by threshold block,
> re-keys the MLS group, serves the chain over the recovery channel, and the
> rejoiner verifies from genesis + materializes. §10 tracks the split.

---

## 1. Principle: one branch, threshold-signed, self-authenticating

Everything that **persistently** changes a republic is a *commit block* in a
single, strictly linear chain — "git patches", each referencing the last. Three
properties define it:

- **Threshold-signed.** A block is one change that reached the republic's
  *m*-of-*n* approval, carrying those *m* member signatures with it. The founding
  is block 0, sealed *n*-of-*n* (unanimous) — it already *is* such a block.
- **Self-authenticating.** A member — or a rejoiner who fetched the chain from an
  **untrusted** peer — verifies it alone: the signatures and the links, no live
  mesh and no trust in the deliverer. One surviving member with the full chain is
  enough for everyone else to catch up to its latest state (§8).
- **Single branch.** The settled chain is always linear — no persistent forks. A
  race between two approved patches for the next slot is serialized: one becomes
  step *n+1*, the loser re-bases onto *n+2* (§7). Members may briefly hold
  different heads, but they converge to an identical chain.

## 2. What is a block — and what is not

Chained (persistent, converged): the **founding**, every **gated** surface
transition that reaches threshold (`Applied`), and **membership** changes
(a seat joins, or a member re-keys after recovery).

**Not** chained (ephemeral, *flüchtig*): **chat** and its reactions/edits, and
the **deliberation itself** — proposing and approving is off-chain gossip. Only
the *committed* change becomes a block, with its *m* signatures bundled. Losing
ephemeral traffic is acceptable; a rejoiner is not handed old chat.

The boundary is not "chat vs. not-chat" but **ephemeral by default; the moment
content becomes durable republic knowledge it crosses into the chain through a
gated, threshold-approved change.** Deliberately persisting a chat excerpt into
the shared brain is itself such a change — so *that* promotion is a block, while
the live conversation stays ephemeral.

## 3. Anatomy of a block

```
ChainBlock {
  height : u64             // 0 = genesis, strictly monotonic, no gaps
  prev   : hash            // identity of the previous block (§5);
                           // GENESIS_PREV (32 zero bytes) for block 0
  change : ChainChange     // Genesis | Applied{proposal_id,surface,payload}
                           //         | Membership{op,member,identity_pk}
  sigs   : [ (member, signature) ]   // n-of-n at genesis, m-of-n afterwards
}
```

`ChainChange` is additive-only, exactly like `WorkspaceEvent`: a new kind of
gated mutation appends a variant, and a reader that meets an unknown variant must
refuse to extend the chain rather than apply a partial history.

A payload carries **whole numbers only**: signatures cover its JSON text,
so a value must read back from disk to the same bytes. A number that is no
64-bit integer (`0.5`, `1e3`) is refused when proposing, dropped from a peer
and never signed. `verify_chain` does not judge it: a chain that already
holds one stays valid.

## 4. The genesis is block 0

The founding ritual already produces `roster_canonical_bytes` signed by all *n*
members (the attestations — see `founding_ritual.md` §4–8). The chain **roots on
exactly those bytes**: block 0's `change` is the sealed constitution and its
`sigs` *are* the founding attestations. So the founding needs no new signing
path, and a rejoiner verifies the constitution the same way every member
ratified it. (`roster_canonical_bytes` carries its own version tag —
`molt-roster-v3` since etappe N1 bound the nostr transport anchor into the
signed bytes; the chain roots on whatever the ritual sealed.)

## 5. What is signed, and what links

Two distinct byte strings, deliberately separated:

- **Approval bytes — what the *m* members sign.** *Position-bound*: the block's
  `height` is folded in.

  ```
  approval_bytes(republic_id, height, change) =
      genesis  → roster_canonical_bytes(republic_id, m, n, identities, agenda)
      other    → "molt-chain-change-v1\0" ‖ republic_id ‖ height ‖ change-fields
  ```

  Because `height` is inside the signed bytes, a signature authenticates the
  change **at that exact sequence number**. A block cannot be reordered, moved,
  or spliced onto a different prefix without the members re-signing — which is
  precisely what a re-base is (§7). Reorder/splice is therefore dead: heights are
  gapless, every height needs its own *m* valid signatures, and the genesis is
  content-fixed.

- **Link bytes — what `prev` points at.** The next block's `prev` is the SHA-256
  of this block's link bytes, which commit to the height, the previous `prev`,
  the approval bytes, **and the exact signature set** (sorted by member):

  ```
  block_link_bytes = "molt-chain-block-v1\0" ‖ height ‖ prev
                     ‖ approval_bytes ‖ (member, sig) sorted by member
  ```

  So neither the change nor its signatures can be altered without breaking every
  downstream `prev`. Below the v2 activation `prev` is a **structural** link
  the verifier checks, not covered by the member signatures.

### 5.1 Block identity v2 and `prev` in the signature (v0.1.3)

From the activation height H the two layouts change together:

| | below H | from H |
|---|---|---|
| identity (what `prev` names) | `molt-chain-block-v1`: link bytes with the signer set | `molt-chain-block-v2` = tag ‖ height ‖ prev ‖ `approval_bytes` (v2 change bytes), no signer set |
| member signature | `molt-chain-change-v2`: `republic_id ‖ height ‖ change` | `molt-chain-change-v3`: `republic_id ‖ height ‖ prev ‖ change` |

- The block at H links to the v1 identity of H-1; every later block to the
  v2 identity of its predecessor. The genesis keeps its v1 hash and its
  roster signatures.
- Any valid m-subset attests a v2 block: two seats that sealed one decision
  with different signers hold ONE block. A holder keeps the first
  attestation it verified and never replaces it; another attestation is a
  duplicate (it clears a divergence like any duplicate), not a fork. The
  verifier still demands m valid signers - the identity vouches for the
  decision, not for the attestation.
- A v3 signature is valid on one branch only. A standing approval whose
  head moved at the same height (a tip swap) re-signs on the new
  predecessor; a signature that names another predecessor does not count.
  `relink_onto_variant` stays for history below H and never rewrites a
  block at or above it (a re-base takes its place).
- A signature for head+2 waits for its predecessor. Where the signature
  covers the predecessor it can only be verified once that block arrives.
  A signature further ahead waits only during catch-up, up to the highest
  reported head plus one. The signer's own copy takes priority over a relay.
  Both queues together hold 256 signatures, at most 64 per wire sender.
  At capacity a surplus relay is accepted and dropped. A direct vote stays
  owed unless the sender has frames held above the delivery window.
  A vote above the target may wait on an applied card in case a tip swap
  reopens it. It adds no stance while the card is closed.
- A restart rechecks waiting votes after chain adoption. Votes now due
  leave room for later signatures and the first delivery tick can try
  to seal. The limits apply after replay, newest admissions first, since
  catch-up can drop older votes without recording their removal.
  Restored catch-up votes beyond head+2 can wait seven days
  for missing peer reports. There is no general age limit on either queue.
- Stances on missing cards have a separate allowance of 64 card ids per
  voter and 1024 ids overall. Under pressure an entry older than seven
  days by local receipt gives up its place. Relayed current-height
  signatures in `pending_sigs` carry no stance or per-sender charge.
  Before the card arrives a later relay can replace an unverified relay.
  Direct votes retain priority, as do votes of unknown origin in old snapshots.
- Which signers a block records is first arrival ("the first stays"):
  `applied_sigs`, `approved_by_me`, `last_signed`/`stale_signers` and the
  recover progress are per-seat display values, never consensus.
- The gate of the binding (`block_identity_plan.md` §3b), measured
  2026-11-24 with `tests/chain_prev_binding.rs`: 2-of-3 over a local relay,
  one seat 6 s behind, 50 cards per run, three runs each. Median
  propose-to-sealed 30.8-32.7 s without the binding, 28.4-33.0 s with it;
  no fork decision in any run. At 200 cards per run (three runs each):
  p95 63.2/65.0/65.1 s without, 62.5/64.2/65.3 s with; p99 80.0/76.6/78.5
  against 65.5/74.5/77.6. The slow cards are the last of a burst: every
  standing card re-signs at each new height in both modes, and the
  binding adds a re-sign only on a tip change at the same height.
- Activation (`block_identity_plan.md` §4): the feature key `block-v2`.
  A new founding ratifies it in its charter (H = 1). An existing republic
  enables it by a `set_features` vote, proposed and signed only once every
  seat announced the capability `molt-block-identity-v2` in its mirror
  declaration; H is the height after the enabling block. Everything that
  compares blocks (`ChainRequest.known`, `seats[].head_hash`,
  `chain_sync.head_hash`, the tie-break, the catch-up serve) uses the
  identity. `status.chain_sync.block_v2_since` reports H (a pruned holder
  whose anchor lies above the enabling block reports its anchor),
  `block_v2_wait` the seat that keeps the vote back.
- Downgrade wall: a chain on disk that enables `block-v2` raises the
  manifest to `STORAGE_VERSION_BLOCK_V2 = 5`; an older binary refuses the
  workspace. An older build on the network applies the enabling block and
  refuses the block at H (`threshold`: H still links, but its signatures
  cover `prev`), so it stops extending. An older-build rejoiner after H is
  refused by the coordinator (no `molt-block-identity-v2` capability in its
  recover request); were a chain served to it anyway, `verify_served`
  refuses it, full or anchored on a cut above H (`threshold`), before it
  materializes anything.

## 6. Verification — every check is hard-reject

`verify_chain` walks from the genesis and returns the verified head (height,
hash, the content-derived republic id, *m*, and the live roster). Any failure
rejects the **whole** chain — a partially-valid chain is not a thing, because a
rejoiner that trusted a prefix could fork the republic's state. A workspace
whose stored chain fails the walk does not open and keeps its file: open, it
would run on counted votes and take a peer's genesis over it. The checks:

- **Genesis (block 0).** height 0, `prev = GENESIS_PREV`; `republic_id` is the
  neutral content-derived value recomputed from the roster; `0 < m ≤ n`; the
  roster has *n* identities; and it is signed **unanimously** — every anchored
  member's attestation verifies over `roster_canonical_bytes`.
- **Each later block.** `height = prev.height + 1` (gapless); `prev` equals the
  predecessor's identity (§5.1); at least *m* **distinct** roster members have a valid
  signature over the block's signed bytes (v2, or v3 from H) (a repeated or unknown signer never
  inflates the count); and no proposal id is `Applied` twice.
- **Roster evolution.** A `Membership` block grows the roster (`Joined`) or
  re-admits an existing seat (`Restored`). `Restored` never moves the anchored
  identity key — the verifier hard-rejects a block that presents a different
  one (recovery re-keys the MLS leaf, not the roster identity;
  `recovery_ritual.md` §6) — so a newcomer's signatures count on the blocks
  that follow and a restored member's keep counting unchanged.
- **Restore consent.** A `Restored` block's `consent` counts as the returning
  seat's voice. A v2 consent (2026-10-11, `recovery_auto_approval.md` §7e)
  also binds the block's relays, lies in its window (`anchor_height < height
  <= anchor_height + 1024`) and names the seat's working anchor before the
  block - a sealed consent never seals twice, on full and suffix walks
  alike. A v1 consent verifies as before, except from the rank activation
  H = e + 1 (§7.4) on: there it rejects the block (`consent_v1`, gap 18).

### 6.1 Extending a prefix we already verified

Hard-reject is about **trust**, not about redoing arithmetic. Re-walking the
chain from its anchor for every arriving block made a catch-up of *N* blocks
cost `m·N(N+1)` signature verifications (twice that before the duplicate probe
went), all inside one uninterruptible actor turn — so a node catching up was
indistinguishable from a dead one, which is what the delivery guarantee
escalates on.

The walk is therefore a value (`ChainWalk`) that a holder keeps. It carries
everything the verification accumulates: the head, the applied-id guard, and
the checkpoint projection. `verify_chain`, `verify_suffix_chain` and the
holder's extension all drive the **same** `step` — extending by one block is
not a second implementation that could drift from verifying from the anchor,
it is the same code with the intermediate state kept instead of discarded.

The trust boundary does not move. A **full** walk stays mandatory wherever a
chain arrives from outside the holder's own verified prefix: adoption, the
restore import, a checkpoint re-anchor, and load from disk. The incremental
path only ever appends to a prefix this node walked itself.

Two properties the cache depends on, both pinned by tests:

- **A refused block leaves the walk byte-identical.** The double-apply guard
  is consulted *before* the signatures, so a step that recorded ids as it went
  would let one unsigned block burn a proposal id forever — and this holder
  would then refuse a block every other node accepts. `verify_next` therefore
  only reads the guard, returning the id for the caller to record after every
  check has passed.
- **The guard survives a prune.** After compaction the blocks carrying the
  pre-cut ids are gone, so it must be seeded from the checkpoint blob's
  `consumed_ids` — never re-derived from the surviving suffix.

### 6.2 A failed local write (v0.2.4)

The engine remembers a failed write of `chain.state` or `branch.state`
separately for each file. The delivery beat retries each outstanding file
at most once a second, even without another block. Each attempt writes the
current state, including any rollback since the failure. A successful write
ends retries for that file.

Close tries once more before compaction, even just after a beat. Both
paths retry the chain before saving the reached F (§7.5). If the chain
still fails, F still waits. See `delivery_guarantee.md` §31 for the notice.

### 6.3 Sign only after saving the chain (v0.2.5)

The engine makes block signatures and final claims (`held_final`) only
after the writer confirms the current chain. The existing batch write
suffices. Plain heads, earlier signatures and incoming blocks continue
as usual. A failed local seal gets no automatic broadcast on retry.

“Waiting for disk” records a decision in memory. The next retry saves
one snapshot for the burst. After success, recheck open votes and cuts
at the current head, keeping strict order and branch write requirements.
A temporary seat stop defers this work. On close the snapshot carries
standing decisions into the next open, where the seat signs them.

## 7. Ordering — single branch, re-base = new sequence number + re-sign

There is exactly one branch. A patch that gathers its *m* approvals is
*einsortiert* — placed as the next step at the current head. If two patches race
for slot *n+1*, one wins the slot and the other **re-bases**: it takes a **new
sequence number** (*n+2*), and because the approval signatures are height-bound,
its members must **re-sign** over the new height. There is never a lasting fork
and never a choice between rival histories — only a transient difference in how
far each member has advanced along the same line.

### 7.1 A stance outlives its signature (v0.1.2)

A seat's **stance** on an open card - approved or declined - is durable
state; a signature is only its expression at one head+1.

- The stance register is `own_approvals` (persisted). A decline or a
  withdraw removes the card from it; nothing else does while the card is
  open, and with Strict Order Mode dark an applied card is not pruned
  from it either (the wallet's consent reads it after the init applied).
- An approval is of one change: the register keeps a height-free digest
  of the change it was given for (`own_approval_digests`), and it stands -
  re-signs, re-sends, counts as consent - only while the id names that
  very change. An id that stops naming anything here (a swept cut, a
  retired card) takes its approval along.
- The automatic co-signature of a cut (§7.6) attests a recomputed state
  and is no stance: it never enters the register.
- A snapshot older than the digests lists ids only. On open such an id
  stands again only where a signature of this seat (the kept vote, or the
  block that sealed it) covers the change the id names; else it is
  dropped (`own_approval=dropped`) and the member approves again. An
  older build reads the ids and ignores the digests.
- A card displaced by a tip swap or a re-base re-enters it
  only when this seat's own signature on the displaced block verifies
  (height, `prev`, change, the layout of that branch) and the open card
  holds the same change; a name in the block or among the voters is not
  enough.
- Whenever the head+1 a seat would sign at changes - append, tip swap,
  re-base, relink - the seat signs every standing approval whose own
  signature does not stand at the new head+1. A signed one stands, so
  this happens once per (card, height). A batch of blocks applied in one
  turn (a catch-up drain, a re-base, a relink) signs once, at its final
  head.
- When a divergence ends (a peer is back on this branch) or a losing tip
  contender shows a peer still has to swap onto ours, the seat also
  **re-sends** each standing signature once per (card, head+1); a heal
  with another peer re-sends again. The side that kept its branch thus
  re-expresses votes the other side dropped while the two chains differed.
- Cost: one head move costs one `Approved` frame per standing open card
  without a signature at the new head+1; a fork adds at most one re-send
  per standing card per heal.
- `approve` on a card this seat already approved re-sends its signature
  and answers the same vote; it never counts twice.
- A confirmed stance is on disk before its reply (v0.1.6). An operator command
  (not a `net_*` channel or tick) that recorded an own `Proposed`,
  `Approved`, `Declined`, `Withdrawn`, membership or branch-choice frame,
  or held a decision in the snapshot, answers only once the log is
  flushed and fsynced (`sync_votes`). The wait runs off the actor, which
  moves on. A failed flush answers `storage: vote not confirmed on disk`
  except for the explicit “waiting for disk” reply (§6.3). That reply
  acknowledges a decision in memory. It can still be lost on restart
  if its own write failed. Re-signs on a head move ride
  the 50 ms group commit. Chat is not synced per message (ephemeral; a
  kill can lose the last group commit and the writer queue).
- `approvals` in the vote reply counts the verified signatures held here
  at head+1, the own one included. The proposer's co-signature travels in
  its own frame after the card, so a vote cast between the two reads one
  short and `proposed`; with m held and the seal waiting its turn the
  reply carries `held_for_secs` (MCP `state: "sealing"`).
- A seat's `open` row on a still-proposed card carries `held` (v0.1.8)
  while this node holds that seat's inbound frames (a `status.inbound_held`
  row with `held > 0` or `from_start`). The local row also shows `held`
  during the disk wait (§6.3).
- An automatic re-sign passes every `sign_blocker` gate and the vault and
  wallet checks of the signing path; it skips `approve`'s operator gates.
  It shares the height check below with the human vote and the
  proposer's automatic signature. A held decision is retried on the
  delivery tick even when the head has not moved.
- A tip swap stores the walk it verified with (`chain.walk`): a kept
  stale walk still lists the displaced card as consumed.

### 7.2 Divergence is judged by the peer's latest report (v0.1.2)

- A peer is marked diverged by a block of another branch only when no
  NEWER frame of that peer (by its log seq) showed it on this branch: a
  catch-up request whose top sample this node holds, a block it delivered
  that extended this chain, or a duplicate of a block held here - only
  when that frame named a height at or above the block's (a shared block
  below the fork proves nothing), and only while this node still holds
  it. Likewise a duplicate clears a mark only at or above its fork height. A late first
  delivery of a block from a branch the peer has since left is dropped
  (`fork=stale_block`, debug): it is neither marked nor stashed.
- A delivered block is evidence only with m valid signatures of current
  seats (a restore's consent counts), under this chain's signed layout or
  either one its own branch may run (§5.1). One without them is refused
  (`threshold`) as if it had not arrived: it marks no peer, is no fork
  candidate, is not buffered past a gap, asks for no catch-up and raises no
  height claim. A fork run ends before it; the signed block at its height
  continues the run. A seat without a head still buffers; it judges the rest once it has a roster.
- A refused delivered block is logged as `refused a chain block height=
  hash=<12 hex> from= rule= error=` and kept (the last 8) in
  `status.chain_sync.refused`. The `rule` codes are stable: `height`,
  `link`, `genesis_late`, `genesis_foreign`, `double_apply`, `cut_upto`,
  `cut_state`, `cut_floor`, `cut_kind`, `threshold`, `consent_spent`,
  `consent_stale`, `consent_v1`, `consent_invalid`, `consent_malformed`, `consent_twice`,
  `consent_misplaced`, `unknown_member`, `restore_key`, `joined`, `vault`,
  `branch`, `below_cut` (a branch choice, `docs_archive/chain/chain_rescue_plan.md`),
  `far_future`, `final` (§7.8), `other`.
- A catch-up round that moves nothing is a heal round: on the server, the
  same peer asking from the same height with the same top sample; on the
  asker, the same refused (or unlinkable) block from the same peer. Three
  rounds in a row set `status.chain_sync.heal_stuck` (peer, since, height,
  rule) and announce it once through the `chain_heal_stuck` path (warning,
  wake, notice; no chat line since issue #16) - so it is not purely
  diagnostic: one wake per stuck round. A head move of the asker, or a request at or
  beyond the server's head, ends the round. The rounds are part of the
  snapshot; after a restart one more round re-flags with the original
  `since`. Only the newest `ChainRequest` of a sender (by seq, per
  incarnation) counts, serves, clears a divergence or sets the seat's
  reported head; a re-delivered older one is history. A divergence that went loud (`chain_heal_stuck` after 900 s)
  reads there too.
- **A chain frame speaks for its sender only while it is current (v0.1.7,
  D2 of `docs_archive/chain/fallback_fork_plan.md`).** Chain frames: `Committed`,
  `ChainRequest` except the keepalive, `VoteRefused`, `CheckpointProposed`.
  One is current when no chain frame of the same sender with a higher seq
  is known to exist (`chain_high`, per incarnation: raised when one is
  held or accepted, and by the sender's advertised `chain_seq`,
  `delivery_guarantee.md` §21 - a request is served unless a newer chain
  frame is held or applied here, whatever the sheet advertised; reset with the accept window; after a
  restart it starts at the stored window high). A non-current one does not
  clear a divergence, count as a head
  claim or fresh report (`peer_heights`, `peer_head_at`, `peer_head_n`,
  the seat's reported head), count a heal round,
  move `peer_on_branch` or cap a report, or raise the `vote-refused`
  notice. It keeps the accept, dedup and ack, the block ingest itself
  (verify, extend, buffer, tie-break, stash, re-base), a block's
  divergence mark (the F1 rule above decides it: an older block of
  another branch still marks unless a newer frame showed the sender on
  this branch), the `Holds` raise
  of `peer_heights`, presence and the sealing line, and the D1 turn answer
  (handled before this gate). No clock decides it: an in-order backlog
  with nothing newer known (an older sender, or one whose sheets lag
  too) still counts, and
  `status.seats[].head_ts`, the sender's stamp of the reporting frame,
  shows its age. Log: `chain_frame=superseded from= seq= chain_high=`
  (debug).
- `fork=unlinked` logs at info with both hashes and proposal ids; the
  `chain_catchup=requested` / `served` lines carry the first and last hash
  of their range. An identical line goes out once per key per minute, the
  next one carries `repeated=<n>`.
- One frame, `ChainRequest`, in three forms told apart by `from_height` against the top sample t: the OPEN request (an open or a rejoin, also with a catch-up mark standing, or a fallback's turn ask marked `turn`, §7.7) asks from t; the beacon (every 300-360 s) from t+1; any other catch-up request from what it needs, but never from t (a heal retry or reorg ask that would asks from t-1); a head STATEMENT from t+2. A server holding a sample serves all three alike (from the highest held sample + 1); one holding none serves from `from_height`, which a new build reads as t+1 for the open and the statement (so an open at the anchor - 1 gets the suffix, not the blob) - an older build serves a statement from t+2, so that gap waits up to one beacon round, and an open request from t, which is a competitor at a held height (fork path) or a duplicate (dropped quietly).
- A turn ask (§7.7) is answered by a v0.1.7 seat at once, before the freshness gate below, with one statement carrying `turn: answer`; that statement stands in for the open's answer. Only the OPEN request is answered with a report, and only by a fresh, level server (requester's top at or below its head, nothing to serve): one statement at once, or when the 10 s answer window ends - never dropped, one answer covering every request owed; only a head report of this seat (a request or a statement) settles an owed answer, its own seal does not. Statements: a head moved by anything but this seat's own seal, once it stood still 2 s or at most 5 s after the move; and the answers. Neither on a locked-out seat. So F follows a block in seconds and a reopened seat regains it from its open (`docs_archive/chain/effect_gate_plan.md` §2). An early statement never goes out while the chain is unsettled - a diverged live peer, a block buffered in `pending_blocks` (a dead branch's included), an open `catchup_from` (a tip swap during the open's catch-up); those fall back to the beacon.
- A catch-up beyond the server's head gets no blocks. The asker retires
  an open catch-up above its head once every heard peer reported below
  that height since the ask and no counted claim reaches it. The lone
  claim rule below can also retire the ask. `chain_sync.catchup_unheld`
  keeps the height until the head reaches it or another ask opens.
- Gaps in a signed chain, a turn answer at or above the target (§7.7),
  an unlinked fork, heal retries and beacons still fetch blocks. A
  stopped seat or an abandoned branch makes no claim requests.

#### Waiting for a higher head

`head_lag` in `chain/height_claim.rs` judges reports from distinct roster
seats on this branch. A higher `ChainRequest` sample, a `VoteRefused`
addressed to this seat or a `CheckpointProposed` can report a height
without proving it. A newer head report can lower a claim.

- Two seats reporting higher heads keep the wait in force, even if the
  heights differ. A higher block carrying the threshold across a gap
  takes precedence immediately, even after a lower report or a release.
  Even outside the catch-up buffer, that evidence survives an advance
  or a tip swap until this seat reaches the signed height. A block that
  extends this head is applied as usual.
- One unsupported claim holds for 20 seconds from first sight at this
  local head. Repeating, lowering and raising it do not buy more time.
  Each peer has its own clock. A new verified head, including a tip swap,
  starts over. A new device loses that peer's evidence. A restart loses
  all these clocks and answers. The 20, 30 and 60 second intervals use
  the local monotonic clock.
- On the next delivery tick ask for the suffix with an open
  `ChainRequest` carrying a turn ask for head + 1. Repeat every 30 seconds
  while the lone claim stands, even after the catch-up mark retires.
  These requests are separate from the fallback sealer's asks (§7.7).
- After 20 seconds set the claim aside only while at least
  `max(m, floor(n/2) + 1)` seats including this one show the same height
  and full block id. Count a peer only after its current answer names our
  ask sequence and target. The ask must follow the first sighting and be
  less than 60 seconds old by our clock. An unsolicited matching report
  cannot start or extend that interval. A stale answer, a different
  branch or a missing majority leaves the vote waiting.
- Approve and decline name the seat being waited for. Automatic signatures,
  ordinary seals, catch-up retirement, votes for later heights and record
  fetching use the same judgement. The independent wait for answers on
  open, restore, Strict Order Mode, finality, bot reply lists and the
  fallback sealer's turn retain their own checks. Status shows the raw
  report in `chain_lag`, `chain_sync` and the seat row throughout.
- The snapshot keeps a held checkpoint with the other unsigned decisions.
  After reopening or healing a divergence, the seat checks the proposed
  cut against its current head and recomputes the state hash before signing.

A matching answer makes no promise. In a 2-of-3 with A first in line,
B can seal X at 41 with C's signature while A is offline. A returns
at 40 and hears B's report of 41 before the block. C still holds 40
and answers A's ask with that head. C also signs Y at 41 before hearing
of X. After 20 seconds A can sign and seal Y with C's signature. Both
blocks carry valid signatures when X finally arrives. The existing fork
and finality rules apply.

Builds v0.2.1 through v0.2.3 answer these frames but can
still wait indefinitely on a lone claim. Progress may require enough
updated signers and a sealer whose turn is clear.

#### Comparing another seat's samples (v0.2.5)

`chain_compare` requires the seat key and compares `samples` locally.
It sends no request and changes no divergence mark. Supply 1 to 64
`{height, hash}` pairs in any order. The cap matches the dense part of a
catch-up retry and limits the actor to 64 block identity checks per call.

Use the height and 12 hex digits from `status.seats[].head_height` and
`head_hash`, or a block's height and full 64 hex digits from `branch_status`.
Both compare against `block_id` (§5.1), ignoring hex case. A short hash
compares only the prefix. Invalid hashes fail the whole call.

`chain_compared` gives the inclusive range `held_from` (genesis or retained
checkpoint) through `held_to` (head). MCP lists samples outside it by height
in `not_held`. Only held heights count toward `first_differs`, the lowest
sampled mismatch or `null` if none. Unexamined heights may differ. A seat
without a chain returns an error.

### 7.3 A fork that does not heal: the branch choice (v0.1.3)

- `ChainChange::BranchChosen` is sealed m-of-n at `tip_height + 1` on the
  chosen branch (`docs_archive/chain/chain_rescue_plan.md`). Its `tip_hash` must
  equal the block's `prev`, so the signed bytes name one branch; the walk
  checks `base_hash` and `chosen_root` against its own chain, never below
  its anchor or its last cut (for full and pruned holders alike), refuses
  a choice that drops no second branch, and requires 2m > n for this
  change kind only.
- "No reset without a second branch" is a signer-side rule: the verifier
  sees only a different hash at base+1, and m colluding seats can always
  decide anything.
- Dark in this build (`BRANCH_CHOICE_AVAILABLE = false`): such a block is
  refused in verification.
- A seat holding the tip adopts it and drops what lies above; a seat on
  another branch stops (`status.chain_sync.abandoned`) and rejoins by link.
- On a seat holding a choice, a block of another branch at or below it
  never wins the tie-break (`fork_decision outcome=chosen`).
- The rule's second transport (v0.1.7): evidence of another branch a
  seat offers over the wrapped channel (`chain_rescue_plan.md` §5a) goes
  through the same rule on `evidence_adopt` (`adopt_branch`,
  `chain/sync.rs`). The run's tail is stashed as fork candidates, its
  first block enters `receive_block_at` from the offering seat with no
  log seq, and what the run holds above the resulting head extends.
  Theirs wins: the seat re-bases or swaps its tip at once. Ours wins:
  nothing changes (`kept`) and the sender is marked diverged, as a
  delivery would. Every check and bookkeeping step of the rule runs
  unchanged; the branch choice stays the only override.

### 7.3 A displaced restore (v0.1.3)

A `Restored` block that loses its height to a tip swap or a re-base
returns to the vote like an applied card: the card it sealed reopens with
the block's change, consent included (a consent binds neither height nor
`prev`; a v2 one is re-judged at the new height), and the seat's stance
re-signs. The coordinator's MLS re-key already ran and is not repeated.
`seat still active` does not hold it (C.10): a seat that sealed this
exact card (`sealed_restores`, persisted until a cut) and recorded its
re-key merging for that anchor hears the restored device; only a fork
holds it. The seat itself passes only holding the restored anchor's key.
Known gap: if the reopened card then fails - declined, withdrawn, or its
v2 consent's window passed - the new device stays in the MLS group while
the chain keeps the old transport anchor, and nothing signals "re-key
merged, block gone" today. Planned: a status flag for that case and an
eviction re-key once the card is dead.

### 7.4 The rank at one height (v0.1.5)

From the activation height H two valid blocks at one height compare by
class first, then by the lower identity as before
(`docs_archive/rejoin/rejoin_completion_plan.md` §C.4c, `chain/rank.rs`):

| class | block |
|---|---|
| 0 | a cut (`Checkpoint`, `CheckpointFolded`, `CheckpointVault`) with a valid signature of every roster seat |
| 1 | a `Restored` membership block |
| 2 | anything else, `BranchChosen` included (the chosen guard applies within the class) |

- Activation: the feature key `height-rank`, enabled by a `set_features`
  vote that is put up and signed only when every seat announced
  `molt-height-rank-v1`, `block-v2` is on and no cut is open. H = e + 1,
  e the height of the enabling block (owner decision 2026-11-29; a founding
  that ratifies the key: e = 0). Every contest at or above H shares the
  prefix through e, so both contenders compute the same H. Below H the rule
  is byte-for-byte today's.
- The same H ends the v1 restore consent (gap 18, Q8 of the rejoin plan):
  from H a v1 consent is no voice. Every seat that enabled the key runs a
  build that mints v2, so the enabling vote is the chain record of the
  announcements Q8 names. One fold computes H everywhere (`rank_seed`,
  `rank_after` in `chain/rank.rs`): `State::rank_from`, the full and suffix
  walks, a branch run. A suffix walker whose blob enables the key places
  H at its anchor a, the full walker at e + 1 <= a; it judges only heights
  above a, where both agree. Blocks between e + 1 and a it never sees, so
  it cannot judge them differently. `set_features` occupies no last-write
  slot, so a blob keeps every enabling vote. A wiki export does not apply
  the rule: it need not ship the enabling block (no completeness), and a
  `Restored` block moves no identity key nor any wiki payload. The
  coupling rests on `own_caps` (`net/mirror.rs`): every list that carries
  `molt-height-rank-v1` carries `molt-restore-consent-v2`, pinned by a
  test. A future rank key does not carry the v1 cutoff along; it stays
  tied to `height-rank`.
- Sites: `tie_break` at the tip, `tie_break` below the tip at this seat's
  anchor cut (kept and our branch served; the sender stays marked as
  diverged), `try_reorg` at the fork height. A seat pruned at a cut whose
  state enables the key knows H lies at or below its anchor; it keeps its
  anchor (R2), and the seats holding the other block rank from the prefix.
- The race at the first cut after the enabling block is ranked too (the
  first-cut residual of the earlier H = c + 1 design is closed). A race at
  the enabling block's own height keeps today's rule.
- A displaced card or restore returns to the vote and re-seals above.
- Under the final hold (§7.8) the rank decides only above F: a final block
  stays, and a branch enough seats claim as final is taken, whatever the
  rank says.
- Status: `chain_sync.rank_since` = H (0 = not enabled; a pruned holder
  whose cut state enables the key by a vote reports its anchor).
- Downgrade wall: a chain that enables the key raises the manifest to
  `STORAGE_VERSION_RANK = 6`; a rejoiner without the capability is refused,
  the enabling vote waits while a restore card is open, and a sealed restore
  welcomes its device only if it runs the rank. Every seat that applies a
  `Restored` block forgets the old device's gate capabilities ("has not
  announced" until the new one declares); the coordinator keeps the
  welcomed device's gate capabilities.
- Residual R1: a seat ignores a restored seat's declarations until the
  re-key merged there (`restore_unfinished`, persisted), so the old
  device is not heard; a seat whose re-key never merges stays unheard.
- Residual R2: a new device's declaration taken before this seat applied
  the block is forgotten with the old one; the seat is asked again at once
  (`seats_without_caps`), within the ask backoff, not the 6 h repeat.
- Open (owner decision): whether new foundings ratify the key in the
  charter; today they enable it by the vote.

### 7.5 Finality and the effect gate (v0.1.5)

An applied block's irreversible effects wait until the block is final on
this seat (`chain/finality.rs`, `effects.rs`; plan and residuals in
`docs_archive/chain/effect_gate_plan.md`). No wire or signed-layout change.

- **Two readings of F (v0.1.6).** The reports' F is `S = max(anchor,
  min(own head, the on-branch height of every other roster seat))`.
  - **Firing** (`fire_height`, `is_final`): an effect not fired yet fires
    only for a block at or below S, and only while no fork is open
    (`effects_fork_open`: a buffered rival, a heard seat on another
    branch, or a seat S waits for there); while one is, nothing new fires
    (the firing F is the anchor). A foreign sample, a diverged mark or a
    new incarnation below the head therefore freezes every effect not yet
    fired, as before v0.1.6. Every firing site reads this: the vault
    answer, the purse, the path forget and the mirror drop (`files_state_final`),
    the 24 h mirror orphan, the N3 seat stop and latch.
  - **Status and listing** (`final_height`): `F = max(S, R)`, R the
    highest F this seat reached on this branch. It keeps `status.chain_sync.final_height`
    from falling back and an effect that already took effect from being
    listed again (a chat retention lists against the window folded at
    R). The physical cut is a recurring effect: it folds the window at
    the firing F (`retention_at_fire`), so while firing is frozen the cut
    uses the longer window and only keeps chat longer.
    Every other row of `effects_waiting` is an effect not fired yet,
    listed above the firing F; one that fired carries its own mark (the
    answered set, the forgotten path, the dropped job, the announced
    address) and is never listed again.
  - **What R does not claim.** "No honest seat seals at or below h once
    every seat showed h" does not hold for a seat that is behind: a
    restored device catching up stands at g-1 below R and may hold
    signatures of a race lost at g (block-v2 binds them to prev(g-1),
    valid on this branch). Under the final hold such a late block no longer
    replaces the one R names here, but the seat that sealed it is on another
    branch until §7.8 brings it back. So R never fires anything. A seat that
    knows of a gap holds its seal (below). A lone report can be true
    even after the matching majority answers (§7.2).
  - R is `(height, block id)`, raised whenever F is computed - on a chain
    that enables the final hold (§7.8) as soon as a report or a claim arrives -
    persisted
    in `transport.state` (`final_reached`, `final_reached_id`) by the
    engine's own `SaveFinalReached`, loaded at open before the chain is
    adopted (no write before the load), and counts only while that block
    is held. It falls only when this seat itself displaces a block at or
    below it (`adopt_chain`, the tip swap): to the held block just below
    the first changed height, logged `final=displaced` at WARN, at ERROR on
    a chain that enables the final hold: there only a human branch choice
    lowers R (§7.8). Field run
    v0.1.6: without R, a restore by link dropped status F from 14 to 0 on
    both survivors and listed a long-final retention again.
  - Keystones whose meaning changed with R: status F no longer falls on a
    new incarnation, a reopen or a diverged seat (`effect_gate.rs`
    `a_reopen_keeps_f_and_f_rises_to_the_lowest_report`,
    `a_restored_seat_holds_f_until_its_new_device_reports`,
    `finality_liveness.rs` `a_reopened_seat_is_final_again_within_seconds`,
    `finality_tests.rs` `a_seat_on_another_branch_stops_f_and_freezes_firing`);
    firing is held by the same contrary evidence as before, so G1's
    safety statement stays true for firing.
- **A seal waits while catching up.** `try_commit` uses the height
  judgement in §7.2. An ordinary open above the head also holds the
  seal until every heard seat reports at or below this head after the
  ask, at most twice the 10 second answer window. The delivery tick
  retries held seals every second. A head move drops stale signatures
  through `rebase_pending_approvals`.
- **The automatic cut** reads the reports alone (`shown_by_all_at`): neither
  R nor a claim (§7.8) stands in for a seat's signature.
- **On-branch height** of a seat: the height and block id it last showed
  in a frame (`peer_on_branch`), counted only while this seat still holds
  that block and the seat is not marked diverged; otherwise the anchor.
  Evidence comes from a block it delivered that extended this chain, a
  duplicate of a held block, and the top sample of its newest fresh
  `ChainRequest` (all three forms of §7.2) when that sample is held here.
  A frame older than the sender's newest counted one is ignored
  (`peer_on_branch_floor`).
- **Head report** = a `ChainRequest` of this seat: the open request, the
  beacon, any catch-up request, and the head statement (§7.2 for the
  forms and when each goes out). Reports are runtime-only: after a restart
  status F starts at R, firing at the anchor, and both pass with the
  first reports; the open request is answered at once or within 10 s by
  every level peer.
- **`final_wait`**: while F is below the head, the seats whose
  on-branch height is at or below F (sorted); empty when F reaches the
  head.
- **Caps.** When the chain is replaced (`adopt_chain`, the tip swap), a
  report on a block that changed falls to the held block just below the
  first changed height; a report there naming no block of the replaced
  chain is dropped. A fresh request with a sample above the anchor naming
  a block not held here caps that seat's report, if at or above it, at its
  highest held sample below, or drops it. A new incarnation of a seat
  (`forget_peer_claim`) clears its report and its seq floor. None of
  these lowers R.
- **Status** (`status.chain_sync`): `final_height`; `final_wait`;
  `final_wait_diverged` (those of `final_wait` on another branch);
  `fork_open` (a buffered rival block, a heard seat on another branch, or
  a waited-for seat there). `status.effects_waiting`: this seat's gated
  effects whose block is above F, `{effect, id, height}`, lowest height
  first; `effect` is `vault_answer`, `purse`, `file_forget`,
  `mirror_drop`, `retention` or `vault_erase` (the undelivered shares of a
  deposit whose card ended, id = its `secret_id`; listed once the block at
  the noted height exists). Derived from the chain and R, `vault_erase`
  from the vault journals. The
  read-only MCP key never sees a `purse` row.
- **The waiting line** (`read_session.effects_wait`, GUI Organization
  status): `3 effects wait for c`, `1 effect waits for b, c`; with waited
  seats on another branch `... - other branch` (all) or `... - other
  branch: c` (some); none while nothing waits (`effects_wait_line`). The
  1 s delivery tick pushes the session when F, the count or `fork_open`
  changes.
- **`release_effects`** (MCP seat tool, GUI button beside the line):
  fires now, at this seat's risk, every listed `vault_answer`, `purse`
  (announces the address), `file_forget` and `mirror_drop`; answers
  `released {count}`, logs `effects=released count= by=`. It fires only
  what is listed: never a displaced decision, never an orphaned mirror
  job, nothing twice. It never releases a `retention`, a `vault_erase` or a
  `consulate_release` (final or ten minutes, `docs_archive/consulate/consulate.md`). Refused while
  `fork_open` (`a fork is open`), on an abandoned branch, and on an
  evicted seat. The GUI hides the button when only those wait or
  a release would be refused.
- **Not gated**: the restore re-key and Welcome, the wallet key ceremony's
  start, agent wakes.
- **Gated effects, specified where they live**: the vault answer
  (`docs_archive/vault/vault_threshold_disclosure.md` §8), the vault
  erasure (`docs_archive/vault/vault_key_rotation.md` §5), the path
  forget and mirror drop (`docs_archive/files/delete_upload.md` D1,
  `docs_archive/files/mirroring.md` §3.3), chat retention
  (`docs_archive/chain/log_compaction.md` A.2), the purse address
  (`docs_archive/chain/wallet_treasury_design.md` §3.5).

### 7.6 Who proposes a cut (v0.1.6)

A cut (`Checkpoint`, `CheckpointFolded`, `CheckpointVault`) seals n-of-n
(`try_commit`). Its automatic proposer (`chain/checkpoint.rs`; rejoin plan
gap 5e) has two triggers. No wire or signed-layout change.

- **On its own seal** (`maybe_auto_checkpoint`, unchanged): the lowest
  roster seat, once the local chain (anchor included) holds 32 blocks.
- **On the 1 s delivery tick** (`auto_checkpoint_tick`): the seat at rank
  r of the sealing line (`sealing_line`: the seats heard within 120 s,
  this seat always, by name) once the chain holds 32 + 8·r blocks AND the
  head stood still for the pacing round + r·60 s (`seal_pace_secs`: 5 s
  over Nostr, none on loopback; `SEALER_GRACE_SECS`).
  Only once every other seat showed this head (F = head, §7.5): a seat
  offline or catching up could not sign, and a cut it missed is not
  offered again at that head. Not while a peer reports a higher head,
  and once per head.
- **Both, before proposing**: no cut registered, no adjacent buffered
  block, no catch-up, no base loading, the chain settled, and no card that
  may take head+1. Without the rank (§7.4) that is today's rule: any open
  card or any held signature holds the cut back. With the rank active at
  head+1 only a signature held for head+1 does.
- **Two cuts at one head.** Their ids differ (seat-strided mint), their
  change is the same (`Checkpoint` carries no id). A v0.1.6 seat moves to
  any lower id it sees, at most once per (head, proposer): it drops the
  higher registration, carries the others' verified signatures over (the
  signed bytes carry no id) and signs the lower. Honest proposers send one
  id per head, so every v0.1.6 seat ends on the lowest one. A proposer
  sending several descending ids moves each seat once; it can split the
  seats, which it could as well by not signing. `propose_checkpoint`
  beside an open identical cut answers its id instead of minting one. A
  v0.1.5 seat keeps the first id it saw: in a mixed republic a split
  stalls that head until the next block sweeps both (`CheckpointStale`).
  Never a fork of state: both ids carry one change, and the sealing line
  seals one per height. Under Strict Order Mode the leader's ballot
  registers its cut through the same path (`lock_register`); the lock's
  value is the change digest, so a move does not change what the lock
  chooses, but the acceptor resolves the ballot's id through the registry
  and withholds an id that is not (or no longer) registered here, as it
  did before for a duplicate.
- **Seats disagree on who is heard.** Rank is local. A seat that hears
  fewer seats below it acts earlier, one that hears more acts later; at
  worst two seats propose at one head (above). Never a wrong cut: each
  signer recomputes the state at its own head (verify-before-sign), and a
  cut at a stale head misses the signatures of the seats above it.
- **Cut against card.** A cut does nothing to an open card: it stays
  Proposed; when the cut seals, the card's signatures at the old head+1
  are dropped and the stances re-sign at the new one
  (`rebase_pending_approvals`). A card sealing first stales the cut. Only
  a change holding signatures at head+1 can seal there next; a card
  without them needs m fresh approvals inside the cut's round. Without the
  rank the tick path keeps today's exposure per proposal (and it fires
  only after a quiet round, when re-signs after a head move have
  arrived). With the rank a cut outranks the card at that height, and the
  card re-seals above.
- **Mixed versions.** A v0.1.5 signer co-signs a cut from any proposer
  and with cards open (its receive path checks only the head, the
  recomputed hash, the id and the base). A v0.1.5 lowest seat proposes
  right after its seal; a v0.1.6 seat of rank r waits at least 5 s +
  r·60 s of quiet head, so the old seat's cut arrives first. No gate.
- **Why a seat does not sign** (`status.chain_sync.cut_wait`): `base
  loading`, `offline`, `state differs` (the seat recomputed another hash
  and said so, once per proposer and head), `too large`, `unknown`.
- **A cut nobody could hand on is not made**: a seat neither proposes nor
  signs one whose state does not fit the 128 parts of a served blob.
  An older proposer reads `state differs` as `unknown`.

### 7.7 The fallback waits for answers (v0.1.7)

Free signing (Strict Order Mode off). Rank 0 of the sealing line (§7.6:
the seats heard within 120 s and not diverged, by name) seals at once.
Rank k waits k grace periods (`SEALER_GRACE_SECS`, 60 s) since a card
first became sealable at the height, then asks, then seals only once
every seat ahead of it is clear. No clock seals it (owner decision
2026-12-02; before v0.1.7 it sealed 30 s after asking, answered or not).

- **The ask.** One `ChainRequest` in the OPEN form (from its top sample t,
  `known` = its samples) with `turn: {kind: ask, height: t + 1}`. The
  frame is owed: the delivery guarantee resends it, no re-ask timer; the
  block itself never hangs on a resend - any head claim above this seat
  fetches it (§7.2). A
  v0.1.5/v0.1.6 seat answers the open form with a plain statement; a seat
  holding the block serves it as before.
- **The answer.** A v0.1.7 seat answers a turn ask of a roster seat at
  once, before the freshness gate (a stale ask still gets one: the answer
  carries the answerer's current state), with one head statement carrying
  `turn: {kind: answer, asker, seq, height, sealing}`: `seq` is the ask's
  envelope seq, `sealing` = it holds an open card sealable at `height`
  itself. Recorded on an unreachable seat too (it goes when it can); not
  on a seat restored elsewhere. One answer per ask frame (the accept
  window).
- **Clear.** For every seat s ahead (the line recomputed at every check):
  s's newest answer (by its seq) to one of this seat's asks for the
  target has a top sample below the target and `sealing: false`. Without
  an answer, a seat on a declared build below 0.1.7 or on no declared
  build is cleared by a head report counted after the first ask
  (`peer_head_n` above the mark) below the target - weaker (an old report
  in flight counts), but no clock. A seat on 0.1.7 or later is cleared
  only by its answer.
- **Holds.** An answer whose top reaches the target: no seal; this seat
  is behind and asks for the block (a tie-break if it is another one). An
  answer with `sealing: true`: wait for that seat's block or for it to
  leave the line. Rank 2 behind a waiting rank 1 waits on rank 1's flag.
- **Re-ask.** A new target is a new wait. A seat ahead whose incarnation
  changes loses its answer, and one new ask goes out.
- **The presence door.** A seat ahead that reads as silent (no decrypted
  frame for 120 s) or diverged has left the line; a seat that becomes
  first that way seals at once. Waiting on silent seats would stall a
  2-of-3 whenever one seat is offline. Cost: a seat ahead that just went
  offline holds the height until it reads as silent (120 s), not k grace
  periods + 30 s as before.
- **Residual race.** A seat ahead can answer "nothing sealable" and a
  moment later receive the signature it lacked and seal beside this one.
  The window shrinks from "a clock ran out" to "a seat ahead changed its
  mind after answering", plus the presence door. Closing it needs a
  promise to yield the height: Strict Order Mode. A pre-v0.1.7 seat keeps
  sealing on the clock.
- **Stall.** A seat ahead that is heard but never answers holds the
  height; `status.chain_sync.seal_waits_on` names the seats ahead not yet
  clear. The dark lock's takeover keeps its own ask round
  (`FALLBACK_ASK_SECS`).
- Logs: `sealer=fallback target= rank= ahead=`, `sealer=answer from=
  target= top= sealing=` (debug), `sealer=answered from= ask= target=
  sealing=` (debug), `sealer=clear target= rank=`.

### 7.8 The final hold

A seat never replaces a block that is final here (`chain/hold.rs`).

- Activation: the feature key `final-hold`, enabled by a `set_features`
  vote under the gates of the rank (§7.4): put up and signed only when
  every seat announced `molt-final-hold-v1`, `block-v2` is on and no cut or
  restore is open. The rank itself is not required.
- The hold is on once the enabling block K is itself final here (F >= K,
  §7.5), that is once every seat showed it. A founding with the key holds
  at once (K = 0); a holder whose cut state names it does from its anchor.
- The rule: a held block at or below F stays, whatever a wire block, a
  buffered run or adopted evidence brings. It is judged before the rank,
  the identity and an attestation variant, on arrival and again when a
  buffered run is decided. One exception runs before it: a rival of this
  seat's anchor cut below the head is refused as in §7.4, and our branch
  is served. Above F everything decides as before.
- A refused rival is `final` in `chain_sync.refused` and one WARN
  (`fork=refused rule=final`). Its id and the ids of what builds on it are
  remembered (the last 4096, runtime only): such a block is dropped with a
  debug line, never buffered, counted as a heal round or asked for. Its
  sender is marked diverged and gets one head statement per height it was
  marked for (below `block-v2` one decision has any number of ids); its own
  request is served as ever.
- The heal retry leaves out a seat that parted at or below F: asking again
  cannot bring it back. It stays marked until it shows this branch.
- A cut above K is valid only with the signature of every seat
  (`cuts_need_every_seat` in `chain/verify.rs`, refused as `threshold`),
  as under vault rotation: a cut makes its state final here, so m seats
  cannot do that for the others. At the tip it is refused before it is
  swapped in. The state below the cut decides, so a
  whole chain and one anchored at the cut get the same verdict. Below K,
  and without the key, m signatures stay enough.
- `final=displaced` (§7.5) is an ERROR on a chain that enables the key.
- A served cut replaces the held chain only if its state carries every
  decision final here, each with the payload it was made with, and enables
  the hold; else it is
  refused as `final` and the stash is freed. A `Restored` block a cut state
  does not carry needs no check: a branch without the enabling block fails on
  that missing decision, and above it the cut needs every signature, this
  seat's included.
- **Claims.** While the hold is on every `ChainRequest` carries
  `held_final`, the height and id of F here: additive, unsigned, never
  proof. Each roster seat's newest request counts; one without the field
  takes the older claim back. q = max(1, min(m, n-1)) other seats that
  claim a held block, or one above it on this branch, raise F to it. A claim
  that rests on a link's word (`final_by_link`, see the restored device below)
  is no voice of its own: it counts only once every other seat claims, for
  then no seat is left to disagree. With
  fewer than m hostile seats one of the q is honest and never leaves its
  final block. A claim fires no effect: that reads the reports alone (§7.5).
- **The way back.** A run of another branch that holds a block q seats claim
  is taken up to that block, whatever the rank or the identity says, if it
  parts above F here. It is verified as any other, its branch has to enable
  the key, and F rises to the claimed block, so the seat does not go back.
  The run is found from the claimed block down along `prev`, one path for
  each claim, so a losing rival hides none and the work grows with the
  blocks held. While the path has a gap the seat waits, undecided, until the
  candidates expire (1200 s), and asks at most once in 60 s. A block another
  one displaced at its height is kept beside it (256 at most, first out is
  one on no such path); of one `block-v2` block attested twice the fuller
  stays. An own F whose block a crash lost counts like q claims, and a run
  or a next block that passes its height without that block is refused and
  the lost one asked for. An own seal, or a value the lock decided, waits
  there as well. If nobody serves the lost block within 1200 s of the first
  such block that carried the threshold, it is given up, and §7.4 and the
  claims decide again; claims alone do not shorten that wait. Meanwhile and
  after it F stays at the highest held block shown as final, not at the
  head: that may be of a branch this seat had left for the lost block. R is
  saved only once the chain that holds its block is on disk; a save the
  writer had no room for is retried on the 1 s tick. Order at one height:
  anchor cut, hold, claims, then §7.4.
- **A restored device** has no past to hold it. The seat whose link restored
  it (`TransportState.link_coordinator`, its transport key) counts alone in
  both rules until the device's own `Restored` block is final by the reports
  or by q claims, and only on a branch that enables the key. Until then the
  device's own requests carry `final_by_link`, so one seat is not counted
  twice.
- **What waits while a seat that parted at or below F is heard.**

  | what | waits | until |
  |---|---|---|
  | cards, and a restore of another seat with its re-key | no: that branch cannot move a block here (`heal_open_besides`) | - |
  | effects, `release_effects` included | yes: they fire on every seat's report | the seat shows this branch, or is restored |
  | cuts | yes: they need every seat's signature | the same |
  | held relay approvals | yes: a relay change could cut off the seat that has yet to come back | the same, or it falls silent |

- **How a split ends.** By itself when q seats hold the final block: the
  seat that left takes their branch once it hears them. In a 2-of-3 q is 2,
  so one seat alone cannot bring the others back: one of them is restored by
  a link from the seat that kept the block, and the third follows when it
  hears both. A seat alone with its final block among q others that went on
  needs a link from one of them.
- **What remains.**
  - Until every seat has shown a block it is not final and can still be
    replaced; one silent seat keeps history open.
  - The hold turns a rewrite into a split: the seats stay apart until a link
    or the claims end it, and what a seat has fired stays fired.
  - While a seat stays on another branch nothing new fires and no cut is
    made; decisions still seal with m. No rule removes a seat.
  - Claims are not signed: they rest on the group's sender check and on
    fewer than m dishonest seats.
  - A restored device follows the seat whose link it took. Which seat to ask
    for the link is a human choice.
  - A run longer than the buffer (4096 blocks) cannot reach its claimed
    block: it expires after 1200 s and is asked for again.
- A human branch choice (§7.3) outranks the hold: it lowers F and forgets
  the claims and the refused ids.
- Status: `chain_sync.hold_since` (0 = off) and `final_kept` (peer, height,
  hash, at) while a seat that parted at or below F is still elsewhere.
- Downgrade wall: a chain that enables the key raises the manifest to
  `STORAGE_VERSION_FINAL_HOLD = 8`; a restore request, its re-request
  after the seal and the welcome all refuse a device without the capability.

## 8. Threshold and recovery fall out of the chain

- **Real threshold, no FROST.** A gated change is authorized iff its block
  carries *m* valid, distinct member signatures. The threshold *is* the chain; no
  separate threshold-signature machine is needed. (This replaces the current
  "counted approvals" simulation — see `events.rs`.)
- **Recovery = catch-up.** A returning member fetches the linear chain from any
  peer, verifies it here from the genesis, and is current — no live
  reintegration. Re-keying its seat (the MLS leaf — the identity key stays the
  anchored one) is a `Membership{Restored}` block, itself threshold-approved,
  so the recovery is recorded in the same tamper-evident line. (Confidentiality/transport is MLS's job; the chain owns authenticity.)
- **Checkpointing (later).** A long chain will eventually be compacted —
  squashing settled history into a signed checkpoint so newcomers need not replay
  everything. Out of scope until the chain is wired; noted so the format leaves
  room.

## 9. What the chain guarantees a verifier

Having verified a chain, a member knows — not trusts — that:

1. **The constitution is genuine.** Block 0's id matches its roster content and
   carries every founder's signature (the founding guarantees, `founding_ritual.md` §8).
2. **Every change was approved.** Each block has *m* distinct member signatures
   over its exact change at its exact position.
3. **Nothing was reordered, inserted, or dropped.** Heights are gapless and the
   `prev` links form an unbroken line from the genesis; moving anything breaks a
   signature or a link.
4. **No change was applied twice.** Proposal ids are unique across the chain.

## 10. Real vs. planned

- **Real (Phase 1).** `ChainBlock`/`ChainChange` and their canonical bytes
  (`molt-core`), the block hash (`molt-storage`), and `verify_chain` with its
  hard-reject checks (`molt-engine`), unit-tested for build/verify and for
  tamper rejection (bad sig, broken link, height gap, below-threshold, repeated
  signer, double-apply, forged genesis id, roster growth).
- **Real (Phase 2).** The founding roots + persists block 0 (`chain.state`,
  sealed like `transport.state`), and a reopen verify-loads it and restores the
  signing key. `cmd_approve` on a chain-governed republic signs the change at
  the head's next height and gossips the signature over the mesh
  (`crosses_wire`); the engine collects distinct valid signatures and, at *m*,
  deterministically seals a block (the m lowest-named signers, so concurrent
  committers seal the byte-identical block), broadcasts it, and re-projects the
  gated surfaces from the chain. A peer verifies + adopts the broadcast block.
  The legacy counted simulation is disabled for chain republics. Proven E2E over
  the direct MLS mesh; a `receive_block` unit test covers the follower path.
  Single-branch re-base (new height → re-sign) and a tip tie-break by min-hash
  are wired; deep reorg + concurrent-race stress are light until Phase 3.
- **Real (Phase 3).** Catch-up sync: a block that arrives ahead of the head is
  buffered (`pending_blocks`) and applied once the gap fills, so a suffix
  converges regardless of arrival order. A lagging or reconnecting member
  broadcasts `ChainRequest{from_height}` (also on reopen); any peer that is
  further ahead re-serves those blocks straight from its own `chain.state` (as
  `Committed`), so **a single survivor with the full chain reconstitutes it for
  everyone**, independent of who originally committed each block. Trade-off: the
  server re-serves through the log (the outbox), so serving grows its log — the
  chain compaction the model already anticipates addresses this.
  Since 2026-07-17 a catch-up answer also re-serves the **open** governance
  state (`serve_open_governance`, next to `serve_chain_from`): per open surface
  proposal a regular `Proposed` plus every collected `Approved` — verbatim and
  position-bound, nothing is re-signed, and nothing new is persisted (the
  ephemeral-until-block boundary stands; a reopened member simply asks the mesh
  instead of the disk). Re-gossip of identical events is idempotent on every
  receiver (`receive_proposed` or-inserts, `collect_sig` keeps one signature
  per member, `try_commit` refuses decided proposals), so several answering
  peers converge harmlessly; membership (recovery) proposals are deliberately
  not re-served — their window is mesh-liveness-bound by design.
  Since gap 26 (2026-11-27, review fix 2026-11-28) the governance re-serve
  answers a peer's first catch-up request since this seat's start, the
  peer's new incarnation (`forget_peer_claim`) or its return (its presence
  pill had gone offline), unless its top `known` sample is above this
  seat's head; after that only a request whose top sample sits below this
  seat's head and differs from the one last served (`governance_claim`).
  A level retry, from any branch, gets no governance broadcast, and a seat
  with fork candidates, buffered blocks or a catch-up at or below its head
  serves none. The serve is a group broadcast: a peer heard before the last
  one, within the serve debounce, is marked served without another. A peer
  that acked the serve and lost it in a hard kill is not served again until
  its claim moves or it returns. This seat's own withdrawn cards inside the
  retention re-serve to one peer at most once per incarnation or return
  (`tombstones_served`). A returner's open cards thus come from the
  relay's stored frames, the sender's resend (only to a peer that had
  acked it) and this one serve per return.
- **Real (WP4b, 2026-07-18): threshold-signed chain checkpoints.** The
  republic compacts the way it governs: `propose_checkpoint` (a co-equal
  verb — MCP tool + GUI button) cuts at the current head; every member
  recomputes the canonical state (`molt-chain-checkpoint-v6`: founding
  table for republic-id recomputation, current roster, ratified relay pool,
  per-surface applied projection — SUMMARIZED, not archived: a
  last-write-wins slot keeps only its current value, accumulating items all
  survive — consumed proposal ids, every one of them, the working transport
  anchors (v5) and the relay ledger (v6, R3b)) from its OWN chain
  and auto-co-signs only on an exact hash match. The sealed
  `ChainChange::Checkpoint { upto, state_hash }` block (upto == height-1,
  enforced) lets every node drop history below the cut automatically;
  the blob becomes the suffix's trust anchor (`verify_suffix_chain`:
  blob hash, founding recomputation, FOUNDING-bound anchor signatures —
  no circular roster trust — and the double-apply guard seeded across
  the cut). Catch-up serves `CheckpointServed { blob }` + suffix;
  recovery Welcomes carry the pruned wire shape; the first prune raises
  the manifest version so older binaries refuse the workspace instead
  of running chainless. Design + v1 limits: `docs_archive/chain/log_compaction.md`
  Teil B.
- **A cut seals n-of-n, and folds through ONE function** (round 3, D9/A2).
  Unlike a governance block, a checkpoint needs EVERY roster member's
  co-signature: it drops history each seat has to be able to reproduce, and
  a cut has no hurry - a silent seat leaves it pending, the catch-up answer
  re-serves it, and the next committed block re-proposes it at the new
  head. And the fold that produces a folded cut's bytes
  (`knowledge_base_scale.md` §4.9) runs at ONE site for propose, co-sign,
  receive-verify and apply, over the shared-memory base the holder holds at
  that moment: **a full holder folds from its blob, a suffix holder from
  its fetched base, and both reach the proposer's commitment.** A verifier
  that kept the base as a cached field instead partitioned the seat that
  had just co-signed the cut.
- **Real (Phase 4).** Recovery as catch-up-from-genesis + MLS re-key: a
  `Membership{Restored}` block re-admits the seat by threshold, the coordinator
  re-keys the group (`restore_member`) and broadcasts the raw commit over the
  mesh, the Welcome carries the whole chain over the recovery channel, and the
  rejoiner hard-verifies from block 0 and materializes (`recovery_ritual.md`
  has the ritual + its own implementation map; proven E2E in
  `two_instances.rs`). Still open: concurrent-race hardening (deep reorg beyond
  a tip tie-break), moving deliberation truly out-of-band (today it rides the
  local log as transport), and the rejoiner's mesh re-establishment (dynamic
  mesh membership).

## 11. Implementation map

- **Types + canonical bytes** — `crates/molt-core/src/chain.rs`
  (`ChainBlock`, `ChainChange`, `MembershipOp`, `approval_bytes`,
  `block_link_bytes`, `GENESIS_PREV`).
- **Block hash** — `crates/molt-storage/src/lib.rs` (`content_hash`; alongside
  `republic_id`, `identity_sign`/`identity_verify`).
- **Verification** — `crates/molt-engine/src/chain.rs` (`verify_chain`,
  `block_hash`, `ChainHead`; a strict generalization of
  `founding.rs::verify_sealed_roster`).
- **Finality and the effect gate** (§7.5) —
  `crates/molt-engine/src/chain/finality.rs`, `crates/molt-engine/src/effects.rs`.
- **The fallback's turn ask** (§7.7) — `crates/molt-core/src/lib.rs`
  (`TurnFrame`, `ChainSync::seal_waits_on`),
  `crates/molt-engine/src/chain/governance.rs` (`sealer_wait`,
  `sealer_turn`, `line_ahead_clear`, `note_turn_answer`),
  `crates/molt-engine/src/chain/sync.rs` (`ask_turn`, `answer_turn_ask`),
  `crates/molt-engine/src/net/ingest.rs` (the `ChainRequest` arm),
  `crates/molt-engine/src/net/seat_report.rs` (`answers_turn`); keystone
  `crates/molt-engine/tests/fallback_wait.rs`.

The founding that produces block 0 is `founding_ritual.md`; the transport that
will carry blocks and gossip is `concept-transport-simplex-tor.md`.
