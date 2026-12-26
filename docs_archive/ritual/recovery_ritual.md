# The Recovery Ritual

> **Scope note (2026-07-30, etappe N-demo; updated 2026-08-09):** the SMP
> transport was removed in the Nostr transport replacement
> (`docs_archive/transport/nostr_transport_marmot.md`); the over-SMP drivers named
> in the status sections below were deleted with it. Since N4b (2026-08-04)
> production `RecoverStart` runs the full rejoin OVER RELAYS — keystone
> `nostr_recovery.rs::a_lost_seat_rejoins_the_republic_over_relays` — and
> the loopback `two_instances.rs` recovery suite stays the fast twin. The
> recovery UI shipped on both sides (§8).
>
> **One restore at a time (built 2026-11-29, gap 8 of
> `docs_archive/rejoin/rejoin_completion_plan.md`):** `cmd_recover_start` refuses with
> `a restore is running` while this node's rejoin task runs. A run ends
> by its seal, its failure report or a cancel; only then is a new start
> accepted. Nothing of it is persisted, so a restart leaves no run.

How a member who lost **everything but its recovery phrase** returns to a
republic: re-authenticated, re-admitted to the encrypted group, and caught up to
the latest shared state. This document describes the ritual **abstractly** — the
actors, the messages, the secrets that bind them, and what each side verifies —
then points at the code.

It is the total-loss twin of `founding_ritual.md` (a member *joins* a new
republic) and the recovery half of `persistent_chain.md` (a member *catches up*
the chain). Read both first.

> **Status (2026-07-11; UI closed since).** Implemented and proven end to
> end (§8), recovery UI included (§8 marks it ✅). Ticket persistence and
> coordinator failover are **decided**, not open work: the ticket set stays
> deliberately in-memory (fail-closed, §6) and failover is re-mint — any
> survivor runs a fresh round (§6).

---

## 1. Principle: same identity, fresh device

A recovering member `R` holds **only its recovery phrase**. From it — and nothing
persisted — it re-derives the *same* identity keypair it always had (derivation
is deterministic: `founding_ritual.md` §2). So its roster identity is unchanged;
what it lost is *device state*: the MLS group ratchets, the transport queues, and
its local chain.

Three properties follow and shape the whole ritual:

- **The phrase is the credential.** Only the phrase re-derives `R`'s identity
  signing key, so a challenge signed by that key **is** proof that this is the
  real seat owner. A leaked recovery link cannot answer it.
- **Re-admission is a group decision.** No single survivor lets `R` back in;
  the group re-admits it by a **threshold-approved chain block** (m-of-n), the
  same gate every persistent change passes.
- **Recovery is self-authenticating.** `R` trusts nothing a survivor *says* —
  it verifies the chain from the genesis (signatures + links), that its own
  `(name, key)` is in the roster, and that the republic id is content-derived.
  One survivor with the full chain suffices (`persistent_chain.md` §8).

---

## 2. Actors and their secrets

- `R` — the rejoiner. Re-derives its **identity keypair** (Ed25519) and a fresh
  **MLS `KeyPackage`** `kpᵣ` from that same key (one identity, two anchors). It
  has no chain, no MLS state, no queues.
- `S` — a surviving member that helps `R` back in (the *recovery coordinator*).
  It holds the group's MLS state (with `R`'s stale leaf still in it) and a chain
  at height `H`. Any survivor can be `S`.
- The other survivors — they hold the chain; their nodes co-sign a consented
  re-admission automatically (`recovery_auto_approval.md`, 2026-08-23).

The only thing shared a priori is `R`'s phrase (which `R` alone holds) and the
recovery link `S` mints (§3).

---

## 3. The recovery link

`R` cannot reach the group from its phrase alone: the phrase derives identity and
a workspace id, but **not** the group's transport queues (those lived in the lost
`transport.state`). So `S` mints a **single-use recovery link** and shares it
off-band, exactly like a founding invite for an already-filled seat:

- a **transport handover** — where and how to reach `S` (a recovery queue `S`
  receives on, its wrapping key); and
- a **recovery ticket** — a high-entropy, single-use secret.

The security core is the same as founding: the ticket binds the request by a
seat proof (§4), so a bare leaked queue address cannot start a recovery and a
replayed ticket is dead. A recovery link differs from a founding invite only in
intent (an existing seat, manually granted) and that approval is **not**
automatic — the group votes (§4, step ❹).

---

## 4. The ritual, phase by phase

```
  R (rejoiner)                                   S (coordinator) + survivors
  ────────────                                   ───────────────────────────
  ❶ re-derive identity (pkᵣ) from phrase
    build fresh MLS KeyPackage kpᵣ
    open reply queue Qᵣ
                          ◀──── recovery link (Qₛ, ticket) ── off-band ──
  ❷ seat_proof = sign(idₛₖᵣ,
       ticket ‖ kpᵣ ‖ republicId)
    ─── RecoverRequest{ member, pkᵣ, kpᵣ, ─────▶  ❸ verify seat_proof against the
        seat_proof, reply=Qᵣ } on Qₛ                  ANCHORED pkᵣ (from the chain
                                                       roster); spend the ticket
                                                    ❹ PROPOSE Membership{Restored,
                                                       member, pkᵣ} → chain
                                                       governance: survivors sign,
                                                       a block seals at m-of-n
                                                    ❺ on commit: restore_member(
                                                       member, kpᵣ) → (commit,
                                                       welcome); apply commit to
                                                       own group, BROADCAST the
                                                       raw commit over the mesh
                                                       to the other survivors
                          ◀── Welcome{ welcome, chain₀…ₕ₊₁ } on Qᵣ ──  ❼ serve the
  ❻ join MLS group from Welcome                        whole chain with the Welcome
    (now inside the encrypted group)                   (option A: the recovery
  ❽ VERIFY the whole chain from zero                   channel, no mesh needed)
    (sigs, links, threshold, own seat,
    genesis id = link id), materialize
    local workspace from it → current
```

**❶ Re-derive.** `R` derives its identity from its phrase (same `pkᵣ` as always),
builds a fresh `KeyPackage` from that key, and opens a reply queue `Qᵣ`.

**❷ Request.** `R` activates the link and sends a `RecoverRequest` to `S`'s
recovery queue, carrying its name, `pkᵣ`, the fresh `kpᵣ`, the **seat proof**
`make_seat_proof(idₛₖᵣ, ticket, kpᵣ, republicId)`, and `Qᵣ`.

**❸ Authenticate.** `S` verifies `verify_seat_proof(anchoredPkᵣ, ticket, kpᵣ,
republicId, sig)` — `anchoredPkᵣ` read from `S`'s **chain roster** (the genesis
identity table). A pass proves `R` holds the seat's identity key (only the phrase
re-derives it) and binds this exact fresh `KeyPackage` and republic. The ticket
is spent; a bad or replayed proof is dropped without a trace.

**❹ Re-admit (threshold).** `S` proposes a `Membership{Restored, member, pkᵣ}`
change; a block seals at m-of-n (`persistent_chain.md` §7). Since 2026-08-08
(`recovery_approval_design.md`): the proposal appears as an ordinary
**proposal card** on every member's surface (the visible record), and `R`'s
request carries a **consent signature** over `restore_consent_bytes` that
counts as one distinct signer — which is what lets an m = n republic
re-admit a seat at all. Since 2026-08-23 (`recovery_auto_approval.md`) a
survivor that verifies that consent ITSELF co-signs automatically — the
recovery completes as soon as m survivors are online, no card-clicking;
only a consent-less (legacy) request still waits for human approvals. Since
2026-10-11 the consent is v2 (`recovery_auto_approval.md` §7e): it binds
`R`'s relay declaration, the link's mint height and the seat's previous
anchor, so it seals once, within 1024 blocks; a v1 consent (a link from an
older build) is left to human approvals. The
coordinator reports the vote to the waiting `R` as `RecoverProgress`
frames (the rejoiner's checklist). The block
records, tamper-evidently, that the group re-admitted `R` at height `H+1`.
Because `pkᵣ` equals the already-anchored key, the roster identity is
unchanged — the block re-keys only the **MLS leaf**, not the roster.

**❺ MLS re-key.** When the Restored block commits, `S` runs
`restore_member(member, kpᵣ)` → `(commit, welcome)`: an inline Remove(`R`'s stale
leaf) + Add(`R`'s fresh leaf) in one MLS commit. `S` applies the commit to its
own group and **broadcasts it raw over the runtime mesh** to the other survivors
(§6: a handshake frame riding the ordered per-link stream, so every group
advances past the same commit before any new-epoch traffic — one coordinator,
all apply, like the founder at founding); the **Welcome** goes to `R` on `Qᵣ`.

**❻ Rejoin the group.** `R` processes the Welcome and is back inside the
encrypted group — it can decrypt live traffic again. No wait has a
deadline (B4): a step ends on the Welcome, a refusal or `recover_cancel`,
and says what it waits for and since when at least every 30 s.

**The Welcome names the seats already re-keyed (gap 17, v0.2.0,
Nostr).** `R` joins past every earlier re-key and never merges those
commits, while the catch-up can bring their `Restored` blocks after its
own. So the Welcome carries `rekeyed`: each other seat with a `Restored`
block whose re-key merged at `S`, with its working anchor; a seat `S`
itself holds `restore_unfinished` is not named. `R` keeps at most one
well-formed anchor per other roster seat and raises no flag for exactly
those restores; a later restore of the seat has a new anchor and is owed
its own re-key. `R` takes the coordinator's word for this list: it
decides the flag on this device (and so whether the seat's capability
declarations count), never the C.10 proof. The field is optional and
unsigned, like `block_v2`; without it (an older `S`) the flag appears.
A device flagged before this keeps the flag until that seat is re-keyed
again.

**Anchor first, then seal (B4, 2026-11-21, Nostr).** A request carrying
`anchor_first` changes the order of ❹-❽ so a failed attempt leaves no
block and no key behind:

1. `S` runs every check of ❸/❹ (seat proof, KeyPackage binding, consent,
   relay gate, the B3 gates) but proposes nothing; it gift-wraps the
   chain anchor to `R`'s new key as `RecoverAnchor` pieces (blob parts of
   at most 24 KiB + the anchor block; a wrapped piece stays under 60 KiB).
   The attempt lives in memory, keyed by ticket.
2. `R` verifies the anchor standalone and answers `RecoverReady`; missing
   pieces it asks for by index (`RecoverWant`, backoff 10 s .. 120 s).
   With no piece and no word at all, `R` repeats its `Recover` request
   (30 s .. 600 s); `S` treats the identical request as "send it all
   again" (debounced 10 s), proposing and spending nothing. An older
   coordinator drops the repeat as a relay replay.
3. On Ready `S` proposes, the block seals, `S` re-keys and publishes the
   commit, then the Welcome, each until a relay takes it (backoff
   2 s .. 60 s, no cap). The ticket is spent here.
4. `R` materializes from the anchor it holds and catches up by `ChainRequest`.

A coordinator that lost the attempt (restart) answers `link outdated`.
Open attempts are bounded by count, not time: at most 4 per workspace,
the least recently heard rejoiner's goes first (it then hears `link
outdated`). An attempt also ends on its Ready, on a refused new run of
the same rejoiner, on a replacing run on the same link, on its
withdrawal and at workspace close. While open, `S` logs `recover_wait
for="ready" member= since_s= sent= accepted=` every 60 s. The seats it
restored anchor-first ride the engine snapshot, so a restart does not
start re-pushing their anchor. A request without `anchor_first` (older
rejoiner), an anchor too large for gift wraps, or an older coordinator
(Welcome with no anchor before it) runs the seal-first order above; there
`R` judges each sender's anchor frames on their own, then all together.

**One run, one id (review 2026-11-22).** Every run on one link derives
the same transport key (phrase + ticket), and relays replay stored gift
wraps, so a frame is bound to the RUN, not the link: `attempt` = a hash
of the run's fresh KeyPackage (`recover_attempt_id`; the seat proof binds
the KeyPackage). `S` echoes it in `RecoverRefused`, `RecoverAnchor` and
`RecoverProgress`; `R` carries it in `RecoverWant`, `RecoverReady` and
`RecoverFailed`, and its request carries `started` (inside the rumor its
own key seals, so no relay changes it). `R` drops an answer naming
another run. `S` checks Want/Ready against the run it holds and never
replaces that run by one it saw before on the ticket or by one that
started earlier; it answers only a sender that proved the seat - a valid
seat proof, or a Want/Ready for a ticket it minted (fingerprints of the
last 64 ride the snapshot) - and keeps one answer per run and 30 min, at
most 256. A new run on a link whose re-admission sealed and whose
device spoke past the re-key's epoch hears `link outdated` naming it
(before that, it takes the restore over: "Sealed, not yet re-keyed"
below); the spending
run's replay stays silent. Two rings
of run ids ride the snapshot (v0.1.5, the last 64 each, only ids of the
`recover_attempt_id` shape): runs that proposed stay silent after a
restart too; runs only refused are answered again past the window (a
refusal can be lost), logged at debug, and written at most once a minute.
A stopped device (N3) refuses
without noting. A run with a new id is judged as before. What a request
states about its run (id, `started`, capabilities) enters these bounded
books only once its seat proof verified; an unproven request is
remembered apart, only so that a relay replay of it is refused once.

**Withdrawal.** `recover_cancel` (or a new run) ends `R`'s task after one
`RecoverFailed` carrying its attempt. `S` drops the open attempt, or -
before the seal - withdraws the card through the ordinary `Withdrawn`
frame (every survivor stops signing it) and gives the ticket back; only
the run's own key with its own attempt id withdraws. After the seal
the block stands: `R` says `already re-admitted - a new link is needed`
when it saw the sealed report (`RecoverProgress.sealed`); a withdrawal
of a held re-key ends only the run's request, and a retry on the link
takes the restore over until its device speaks (v0.1.6, below). A
withdrawn unsealed card shows its live link on `S` again. A
cancel after the run asked for its card (Ready sent, or a vote report
seen) but before it saw the seal says `cancelled - the seat may already
be re-admitted` (v0.1.1): `R` cannot tell a won withdrawal from a lost
one.

**Abandoned after the re-key (F2, v0.1.1).** A `RecoverFailed` naming the
run `S` re-keyed for (seat, attempt and anchor match), before the seat
was heard again, means the chain holds the restore and no device holds
the leaf. `S` logs `restore_abandoned member= height=` and raises
`restore-abandoned:<member>` once. The seat is not heard, so a new link
mints at once and restores it. Memory only: after a restart of `S` the
frame is logged as `recovery_failed`, as before.

**Sealed, not yet re-keyed (C.2 and C.7, v0.1.6; gaps 2, 7, 21 of
`docs_archive/rejoin/rejoin_completion_plan.md`).** The re-key runs at
the seal for every rejoiner, as in v0.1.5, whenever the group is
reachable: the old leaf leaves within seconds of the seal.

- *Held when unreachable (C.2).* With no group runtime, no dialable
  relay or no dial route (consent withdrawn, no relay) the request and
  its KeyPackage are KEPT, not consumed: notice
  `recover-interrupted:<seat>` (the copy says it resumes by itself), log
  `rekey=held`. Until then the old leaf necessarily stays in the group,
  and every seat keeps showing `restore_unfinished` for the seat. The
  re-key runs by itself (Q3) once the group is reachable and the chain is
  level with the peers heard since the hold (`level_with_peers_since`,
  the owed-Welcome release rule); log `rekey=resumed`, notice
  `recover-resumed:<seat>`. It re-checks its block first: the block at
  its height must still carry the card and the seat's working anchor
  must be the card's; otherwise the kept request is dropped (log
  `rekey=dropped reason=block_moved`) and nothing is recorded. A kept
  request ends only when its run withdraws (`RecoverFailed` naming it)
  or a restore of the seat from a new link replaces it (a new card's
  request, or another `Restored` block of the seat); it never counts as
  a re-admission in flight, so a new link is not refused.
- *The same link heals a dead device (C.7 C).* Until the device speaks
  in the group at an epoch past the re-key's (a frame of the seat opened
  there), the link stays valid. A relay cannot fake the end of that
  window, but it can stretch it by withholding the device's frames from
  the coordinator. A newer run on it (same anchor, since the anchor derives from
  phrase + ticket; a later `started`; a valid seat proof; a KeyPackage
  whose credential is the seat and whose key the chain anchors; the gate
  capabilities; no newer link's run in flight) gets the anchor and, at
  its Ready, takes the restore over: no new block, the sealed one
  already anchors this device. The coordinator re-checks the block as
  above and re-keys again; `restore_member` removes whatever leaf the
  seat holds (found by credential), so the dead leaf goes with no
  separate eviction. It names the replaced run: log `recover_superseded
  member= superseded=<attempt> by=<attempt>`, notice
  `restore-superseded:<seat>`. Nothing is persisted on the device; its
  rejoiner passes over a Welcome for another KeyPackage (an earlier
  run's, replayed on the shared key) and keeps waiting for its own. A
  survivor books such a re-key, which follows no block, as nothing: a
  re-key of a seat whose working anchor is already proven here and which
  was not heard since that proof, with nothing owed and no card open,
  mints no re-key-ahead token, so the seat's next restore is still owed
  its own re-key. (A seat heard since keeps the old rule: its re-key may
  be a later restore's, arriving before its block.)
- *The Welcome waits for the contest (gap 17).* Two coordinators may
  re-key at one epoch; the digest rule rolls one back. So a re-key's
  Welcome is `held` for 5 s (`WELCOME_HOLD`) behind the publish of its
  commit, and leaves only on the actor's word (`NetWelcomeRelease`), which
  first judges every loss merged so far. A loss before that word: no
  Welcome of it ever leaves, and the kept request re-keys again at the
  winner's epoch with the same KeyPackage, without a person. The first
  re-key and three more (counted per run, a restart included), then the
  report below. Each round has one winner, which is then done, so two
  coordinators come to an end
  (`two_coordinators_taking_each_others_epoch_come_to_an_end`).
  - The Welcome record and the take-over marker are set right after the
    merge and before the first drain. A loss stays listed in the group
    state until a drain takes it, and only the actor drains: every loss
    finds the marker.
  - `held` is cleared on disk before the Welcome leaves; a write that
    fails refuses the release and the beat asks again
    (`a_release_the_disk_did_not_take_is_refused`). After a restart a
    held Welcome waits anew and may still be re-keyed; one no longer held
    may have left, so its loss is only reported.
  - An owed Welcome found on disk whose epoch another commit took is
    dropped like a loss.
  - A node re-keys no seat while it holds another's Welcome, nor within
    8 s of another seat's re-key merged there, whoever made it: one
    contest at a time, and that device joins before the next commit
    (`a_second_rekey_waits_for_the_first_ones_hold`).
  - A device that merges another seat's re-key before it caught up its
    own block keeps that evidence for the other's block above it
    (`a_rekey_merged_before_the_own_restore_is_caught_up_counts`).
  - A seat the winner itself re-keyed is not re-keyed again.
  - The anchor of a seal-first run and the group's rejoin line follow the
    release. The waiting device shows `approved - waiting for the Welcome`.
- *A re-key that lost after its Welcome left.* Its device may have
  joined and then sits on a dead epoch. That coordinator logs
  `rekey=lost member=`, raises `restore-rekey-lost:<seat>`, keeps the
  take-over marker and drops the re-key's Welcome, so it is never owed
  again (a restart included). A device heard at the losing epoch spent
  the link (both sides share one epoch number); the last spent marker of
  each seat stays in memory and the loss reopens it (not after a restart
  of that node: then the link answers `link outdated`, the safe
  direction). The loss clears the marker's epoch: the seat's old leaf is
  a member again and its frames must not spend the link. The notice ends
  with the take-over or a new link's restore of the seat (one notice per
  node: the newest lost seat is named). The same link heals it as above.
  Not re-issued by itself: a joined device used its KeyPackage.
  **Security residual:** until that second run the seat's old device
  (possibly a stolen one, which N3 does not stop if its build is
  modified) is a full group member again; the coordinator shows
  `restore-rekey-lost`, the survivors `restore_unfinished`, the stranded
  device `mls_behind` (`delivery_guarantee.md` §11); it never runs the
  link again by itself. Open candidate: an eviction commit justified by
  the chain's anchor (`docs/01_c3_unanchored_device.md`).
- *Never a silent wait.* A repeated request or Ready of the run a
  sealed restore holds or re-keyed for is answered with the sealed
  report, and a re-keyed run whose Welcome a relay took but lost gets it
  owed again (the seal-first rejoiner repeats its request on a backoff,
  30 s doubling to 600 s, for this). Any other run hears the take-over
  or `link outdated`.
- *Across a coordinator restart.* The kept request (seat, KeyPackage,
  card, height, run) and the take-over marker (seat, card, height, run,
  the re-key's epoch and Welcome, the KeyPackage while that is held) ride
  the engine snapshot, one per
  roster seat, the ticket only as its fingerprint. A sealed entry
  re-keys for a block that already sealed and is never proposed again,
  so this does not reopen "the pending recovery is never persisted"
  (§6): nothing in it can make a new decision. A reopened kept request
  waits for a level chain before it re-keys.

Not built: re-keying only after a fresh signed "still here" from the
device (Q10's option A). It would keep the old leaf in the group from
the seal until that answer, unbounded when it never comes; v0.1.5
removed it within seconds, which is the re-key's point (§6), and C
already heals a re-key to a dead device.

Mixed versions: nothing new on the wire. A v0.1.5 rejoiner is taken
over on its link like a new one. A v0.1.6 rejoiner against a v0.1.5
coordinator: the same link is refused after a dead run, as before; its
repeated request is dropped there as a replay.

**The settle (F1, v0.1.1).** The withdrawal leaves right behind its card
(the outbox publishes in order, often in one burst), so a seat that
signed or sealed on sight beat it (acceptance: 2 of 2 immediate
cancels). Over Nostr every seat - the coordinator included - signs and
seals a `Restored` card only `RESTORE_SETTLE_SECS` (5 s) after it first
judged it; held approvals retry on the 1 s delivery tick, held seals
drain there as before. Every restore gets 5-6 s slower. The settle comes
before the sealing line, so the line's grace periods start after it.
Not chosen: dropping the unpublished card from the outbox. The engine
cannot tell "not yet published" (the outbox reads a batch snapshot and
persists its cursor at the end of a pass; stall rewinds re-read the
log), and rewriting a recorded envelope would break the local log's
replay and the per-sender seq order. What still races: a withdrawal
more than 5 s behind its card (a relay that drops or stalls it, a
cancel seconds after the card left) - it ends in the report below.

**Restores at once (gap 17, v0.1.6).** A device that joined after a card
opened does not hold that card, so a restored seat moves to the tail of
the sealing line (`sealing_line`, so the B6 turn, `first_in_line`, the
lock's leader line and the cut tick's rank agree; the line is never
empty) until its signature is on a block above its `Restored` block in
this seat's copy of the chain. Before, the seat restored first headed
the line for the other restore and cost it a 60 s grace (105 s to
level; 12 s after). Why this evidence: a device signs at the head only
after its catch-up, which re-serves the open cards. Limits:

- It is read from a seat's copy of the chain, and copies of one block
  may differ in signers (since block-v2 a block's identity leaves them
  out and a tie-break keeps the first copy received), so two seats can
  readmit a restored seat at different times. Cost: two first sealers
  at one height - the same card gives the same block, different cards a
  tie-break and a re-sign round; liveness only, like a difference in
  presence. A cut (n-of-n, every copy carries all n signatures)
  readmits it identically everywhere.
- It shows a caught-up device, not every card (worst case: the grace
  of before). A seat truncated out of every block's signers (the m
  lowest names seal) stays at the tail until the next cut; others lead.
- A restored seat holding the only signatures is last in its own line
  and seals by the fallback (one grace per seat ahead, then the ask).
- A v0.1.5 seat keeps the restored seat in its line; worst case one
  tie-break plus one re-sign round when the restored seat is the lowest
  name.

Keystone: `crates/molt-engine/tests/two_restores.rs`; the displaced
shape's open points: `docs/02_rejoin_v017.md`, gap 17.

**A withdrawal is sticky (D1, 2026-11-22).** A seat that registered the
proposer's `Withdrawn` drops the card's change and every held approval
or seal for it, and never registers that id again: a re-served card, a
late signature, a retry tick or a card that aged out (`retired`) reopen
nothing. A withdrawal that outran its card is parked, kept in the own
log and in the snapshot (`parked_withdrawals`), so the card arrives
withdrawn after a restart too. The id is never reopened; the same change
may return under a new id, because every run on one link derives the same
anchor and consent. It then returns as a card a person approves: a seat
that saw the consent withdrawn or declined no longer signs it by itself
(`recovery_auto_approval.md` §3b). `S` still co-signs the retry it
verified itself. A new link brings a fresh consent and stays automatic.

**Sealed after the withdrawal.** The withdrawal is ordinary gossip, and
one survivor's signature plus the consent can seal: a seat that signed
before the `Withdrawn` reached it (a held approval released by its own
tick while the frame waits in the relay or the ordered park) seals the
block, and a sealed block stands. `S` then re-keys nothing - the run is
gone and its KeyPackage with it, so a Welcome would go to a dead key -
and leaves the group as it is: it logs `restore_sealed_after_withdrawal
member= height=`, raises the notice
`restore-sealed-after-withdrawal:<member>`, marks the card applied and
kills the old link (its anchor is in the chain). The seat keeps its old
leaf until it rejoins with a new link, whose re-key removes it.

**Anchor re-push (seal-first only).** The anchor is re-pushed over the
group every 10 min while the seat stays unheard - by the node that
coordinated the restore, or by the sealing line's first seat for a
restore sealed after its own open. It ends when the seat is heard, a
later restore of the seat sealed or is under way, or after 12 pushes;
the count rides the snapshot. Every push is stored on the relays and a
listening rejoiner reads all of them, so the count bounds the pusher's
work, not the rejoiner's wait.

**Mixed versions.** An older coordinator names no run: its refusal is
shown (`⚠ refused, maybe an earlier run: …`) and `R` keeps waiting - a
replayed refusal of an earlier run cannot be told from a fresh one
without trusting relay timestamps; the operator cancels. Its anchor
pieces and progress are taken as before. A B4 rejoiner without ids is
served as before, unbound. An older rejoiner sends no withdrawal: one on
the 15-minute deadline gives up before the Welcome and sends nothing (its
`RecoverFailed` came only after a seal), so its card stays open until
the consent window or a later restore of the seat ends it. An older
bystander (v0.0.20) honours a `Withdrawn` that arrives before it signs,
like any withdrawn card, but keeps the change registered, loses a
withdrawal parked ahead of its card on a restart and reopens a
withdrawn card that aged out when it is delivered again; it seals in
the race above as a new seat does.

**❼–❽ Catch up (option A: over the recovery channel).** The Welcome carries the
coordinator's **whole chain from genesis** — `R` has no mesh links yet, so the
recovery channel doubles as the catch-up channel. `R` **verifies the entire
chain from zero** — signatures, links, threshold, its own `(name, key)`
anchored, the genesis id equal to the seat-proof-bound link id (an untrusted
deliverer is safe). It then materializes its local workspace from the verified
chain and is current, holding the identical constitution + state as every
survivor — with an empty mesh; re-meshing is the separate *dynamic mesh
membership* feature (the mesh-based `ChainRequest{from: 0}` path from
`persistent_chain.md` stays available once meshed).

**❾ Every seat forgets the old incarnation.** `R`'s log seqs restart, so
each other seat empties its window for `R` when it merges the re-key commit
- the one point after which every frame of `R` is the new device's (one
ordered sink, no past epochs kept). The reset reaches the disk before the
merged ratchet does. The `Restored` block resets nothing. A window an older
build kept past the restore is left alone and shows as a hint; the operator
heals it with `resync_seat`. `R` refuses an ack that names seqs above its
own log, and rewinds a peer whose later ack no longer holds what an earlier
one acked (`delivery_guarantee.md` §11).

---

## 5. What the ritual guarantees

`R`, when finished, has verified — not trusted — that:

1. **It is a real member.** Its own `(name, pkᵣ)` appears in the genesis roster,
   and the whole chain verifies from block 0.
2. **Nothing was forged in its absence.** Every block carries m distinct member
   signatures over its exact change at its exact height; the links are unbroken.
3. **Its re-admission is on the record.** The `Membership{Restored}` block that
   let it back in is itself threshold-signed and in the chain.

The group gets the complementary guarantees:

1. **Seat ownership was proven.** Only the phrase-holder could sign the seat
   proof against the anchored key; the single-use ticket bound the request to
   the off-band grant.
2. **Re-admission was authorized.** It took m-of-n to seal the Restored block —
   no single survivor re-admitted `R` alone.
3. **`R` re-keyed cleanly.** Its stale MLS leaf was removed and its fresh one
   added in one coordinated commit; no ghost leaf lingers.

---

## 6. Load-bearing invariants — do not weaken them

- **Same identity, fresh MLS credential.** `R` re-derives the *same* identity key
  (so `pkᵣ` in the Restored block equals the anchored roster key — a verifier
  rejects a block that re-keys the roster identity to a different key), but a
  *fresh* `KeyPackage` (a new MLS leaf). Recovery re-keys the leaf, never the
  roster identity. (A deliberate identity **rotation** — a different `pkᵣ` — is a
  separate, out-of-scope concern.)
- **Threshold-gated re-admission.** Re-admission is a `Membership{Restored}`
  block that needs m signatures. A survivor that verifies the seat proof may
  *propose* re-admission; it cannot grant it.
- **Ticket-bound, single-use, ephemeral.** The recovery link's ticket binds the
  request (seat proof) and is spent on first use; an abandoned recovery leaves no
  trace and re-uses nothing. A run withdrawn before its block sealed never
  used the ticket: it is live again for the same seat. A spent ticket
  still lets a newer run of the same seat finish ITS sealed restore until
  the device speaks (C.7, §4); it never proposes a second block.
- **Deliberately never persisted (decided 2026-07-11: won't-do).** The
  spend-once ticket set and `pending_recovery` stay **in-memory on purpose**.
  This fails closed: after a coordinator crash or restart no old ticket
  verifies and nothing is replayable — the cost is availability, never
  security. A minted link dies with the coordinator's session; after a
  restart, mint again. The one exception (v0.1.6, §4 "Sealed, not yet
  re-keyed"): a restore whose block already SEALED keeps its request and
  take-over marker on disk, the ticket as a fingerprint. It can only
  re-key for that block, never propose, so nothing new becomes
  replayable.
- **No restore of a live seat, none by itself (B3, 2026-11-21,
  `docs_archive/chain/rejoin_divergence_build_plan.md`).** A coordinator refuses to
  mint, ingest, auto-approve or seal a `Restored` for a seat it heard
  within `SILENT_AFTER_SECS` (`seat still active`; "heard" = an
  MLS-authenticated frame of the seat's current leaf) or while it holds a
  divergence or fork candidates (`chain diverged`). A displaced restore's
  returned card that this seat sealed before, with its re-key recorded as
  merged here for that anchor, is held only by `chain diverged` (C.10).
  Each seat's operator may lift its OWN `seat still active` hold for one
  card (gap 6, `recovery_auto_approval.md` §3a): local, never on the wire,
  not under Strict Order Mode, gone with the card or a restart. A link-less request is
  answered `rejoin needs a link`; no node sends one. A still-running old
  device whose leaf a re-key removed reports `seat-evicted` and stops
  publishing (B2).
- **Verify-from-genesis.** `R` re-verifies the whole chain from block 0 before
  trusting any state — a survivor that served a doctored chain is caught by the
  signatures and links, so an untrusted deliverer is safe.
- **One coordinator applies the MLS commit.** The re-key commit is a single MLS
  group operation every member must apply in the same order; `S` produces it and
  distributes it, exactly as the founder builds the group once at founding —
  never two members re-keying the same seat concurrently (that forks the group).
- **Coordinator failover is re-mint, not persistence or gossip (decided
  2026-07-11).** If the coordinator dies — before *or* after the Restored block
  commits — any survivor mints a fresh link and a complete second round runs.
  This is safe because a **second** `Membership{Restored}` block for the same
  seat is valid (the same anchored `identity_pk` — only the MLS leaf re-keys
  again), and a committed Restored block whose re-key never ran is inert and
  harmless (the commit trigger requires a pending recovery entry). Pinned by
  `a_second_restored_block_for_the_same_seat_verifies` and
  `a_restored_commit_without_a_pending_recovery_is_inert` (engine chain tests)
  and `a_second_recovery_round_after_a_dead_first_attempt_succeeds`
  (`two_instances.rs`). On the rejoiner side nothing times out (B4): a dead
  coordinator is noticed by the operator, who cancels and retries with a
  fresh link; a restarted one answers `link outdated`. A cancelled run
  withdraws its unsealed card and the ticket is live again (§4).

**MLS distribution — RE-decided (2026-07-09, supersedes the 2026-07-08 star):
the commit rides the RUNTIME MESH.** `S` broadcasts `restore_member`'s commit to
the survivors as a `WorkspaceEvent::MlsCommit` over the existing mesh — sent
**raw** (an MLS handshake frame, not application-encrypted: a commit wrapped at
the old epoch could never be processed), riding the per-link ordered stream so
survivors apply it *before* any new-epoch traffic. Ordering comes free with the
mesh; a star would split commit and follow-on chat across two channels and need
cross-epoch buffering. Only the **Welcome (+ the full chain, option A)** goes
over the dedicated recovery queue to `R`, which has no mesh links yet.

Two sender-side orderings are load-bearing here (both pinned by E2E tests):
the coordinator registers the pending recovery **before** proposing (a lone
m=1 self-cosign coordinator commits synchronously inside the propose), and
`adopt_committed_block` records the `Committed` envelope **after** the re-key's
`MlsCommit` (the outbox encrypts lazily at send time — a Committed sequenced
before the raw commit would reach still-old-epoch survivors as undecryptable
new-epoch ciphertext and be silently lost).

---

## 7. Real vs. simulated

Like the founding, the **product** recovers for real over the configured
transport; an offline **test seam** drives the rejoiner side over the in-process
loopback hub so the coordinator-side re-admission has a fast two-instance test.
The product never uses the seam.

---

## 8. Implementation map (status as of 2026-07-11)

- **Seat-proof crypto** — ✅ `crates/molt-engine/src/founding.rs`
  (`make_seat_proof`, `verify_seat_proof`, `seat_proof_bytes`).
- **MLS re-key** — ✅ `crates/molt-net/src/mls.rs` (`restore_member` →
  `(commit, welcome)`; `join_from_welcome`). Unit-tested end to end.
- **Threshold re-admission** — ✅ `crates/molt-engine/src/chain.rs`: the
  `Membership{Restored}` producer (`propose_membership`), the coordinator's
  seat-proof→propose decision (`verify_and_propose_restore`), and the commit
  trigger that runs the re-key on a committed Restored block (`coordinator_rekey`).
  Since 2026-07-11 the §6 verifier claim is enforced in `verify_chain` itself
  (`apply_membership`): a Restored block that presents a non-anchored
  `identity_pk` is hard-rejected — before, only the coordinator's propose step
  checked it, so a threshold subset could have committed a seat-hijacking
  block every honest verifier accepted. Pinned by the counter-assertion in
  `a_second_restored_block_for_the_same_seat_verifies`.
- **Catch-up + genesis adoption** — ✅ `crates/molt-engine/src/chain.rs`
  (`receive_block` headless-genesis, `request_catchup`, `serve_chain_from`) +
  `recovery.rs::sealed_roster_from_genesis`.
- **Recovery wire vocabulary** — ✅ `RecoveryInvite` link + `RitualMsg::Recover`
  (request) + `RitualMsg::Welcome` (re-admit) in `molt-net`/`recovery.rs`.
- **Coordinator link-mint** — ✅ `Command::RecoverInviteStart` (co-equal tool) →
  `cmd_recover_invite_start` → `recovery::spawn_recovery_provisioning` (mints the
  dedicated recovery queue on the runtime transport, wires the recv loop, renders
  the link) + the spend-once ticket guard in `cmd_net_recover_requested`. Proven:
  `two_instances.rs::recovery_flows_over_a_coordinator_minted_link`.
  **The mint never involves the returning member's presence** — the link exists
  precisely because that member is unreachable; the only live dependency is the
  coordinator's OWN runtime mesh (the queue must be created on, and later
  received on, the coordinator's transport). Since 2026-07-16 the mint's
  lifecycle rides the session-notice channel: `recovery-link-pending:<member>`
  on the attempt, then `recovery-link:<link>` or `recovery-link-failed:<reason>`
  (a mint whose inbox no relay answers yet says why while it retries:
  `recovery-link-pending:<member>:no relay answers`; the link leaves the
  notice once its ticket is spent, its attempt evicted or the workspace
  closes, and shows again when a withdrawn run gives the ticket back)
  (`mesh-not-running` when the coordinator's mesh is not up — e.g. a reopen
  without a resumable transport — or the transport error when the off-actor
  queue provisioning fails, reported by the INTERNAL
  `Command::NetRecoverLinkFailed`, which also unregisters the dead mint's
  ticket). Operational states are notices; caller errors (unknown seat,
  no republic, no chain) and the B3 gate verdicts known at mint time
  (`seat still active`, `chain diverged`, D3) also answer the command as
  an error; `override_hold` lifts the first for this seat (gap 6). Pinned by
  `a_link_mint_without_a_running_mesh_reports_calmly_instead_of_erroring`
  (`two_instances.rs`) and
  `a_failed_queue_provisioning_reports_back_instead_of_silence` (`recovery.rs`).
- **Rejoiner driver** — ✅ `recovery.rs::run_rejoin` / `rejoin_over_smp`
  (re-derive identity → fresh KeyPackage → `RecoverRequest` → await `Welcome` →
  `join_from_welcome`). Proven with real crypto (post-rekey bidirectional
  decryption) + two authentication tests (wrong phrase, doctored link) in
  `two_instances.rs`.

- **Coordinator distribution** — ✅ `coordinator_rekey` (chain.rs): on a
  committed `Restored` block it records the raw `MlsCommit` broadcast (mesh, §6),
  `spawn_welcome_send`s the Welcome **+ the full chain** to the rejoiner's reply
  queue (option A catch-up over the recovery channel), and posts the "🔑 …
  rejoined" group-chat notice after the commit.
- **Rejoiner chain verification** — ✅ `run_rejoin` hard-verifies the served
  chain from block 0 (`verify_served_chain`: signatures, links, threshold,
  genesis id = the seat-proof-bound link id, own `(name, key)` anchored) and
  returns `RejoinOutcome{…, chain, sealed}`.
- **Rejoiner lifecycle + materialize (A2)** — ✅ co-equal
  `Command::RecoverStart{link, phrase}` (MCP tool `recover_start`) runs
  `rejoin_over_smp` off the actor; the INTERNAL `NetRecoverSealed` re-verifies
  everything on the actor (defence in depth) and materializes the recovered
  workspace, adopting the **full** chain (`materialize_workspace`'s
  `full_chain` param) with an empty mesh (option A). `NetRecoverFailed`
  surfaces failures.
- **Proven end to end** — ✅ `two_instances.rs`:
  `recovery_completes_end_to_end_and_the_rejoiner_materializes` (1-of-2, the
  lone coordinator's self-cosign commits; mint → real seat-proofed request →
  commit → re-key → welcome + chain → the rejoiner's fresh device materializes
  and enters) and `recovery_distributes_the_rekey_commit_to_a_live_survivor`
  (1-of-3 with a live survivor supervisor: the broadcast raw commit merges and
  the post-re-key chat notice decrypts at the survivor).

- **Rejoiner mesh re-establishment** — ✅ *dynamic mesh membership*
  (`dynamic_mesh.md`, 2026-07-09): the rejoiner announces fresh per-pair queues
  over the recovery channel, the coordinator relays the ciphertext over the
  runtime mesh, every survivor replies directly and folds a fresh link in by
  supervisor rebuild, and the rejoiner's engine stands its runtime net up over
  the re-established mesh. `RejoinOutcome.mesh` / `NetRecoverSealed.mesh`.

- **Cross-epoch delivery** — ✅ forward direction (2026-07-09). A message
  encrypted at an epoch the receiver has not reached classifies as
  `MlsIncoming::FutureEpoch` (the epoch header is compared before processing);
  the recv loop holds it — acks unfired, bounded buffer, shed = transport
  redelivery — and retries after every merged commit, so a chat (or the
  Proposed/Approved gossip of the lone-coordinator burst) racing ahead of the
  re-key commit is delivered, not lost. Pinned in `mls.rs` and
  `two_instances.rs::a_chat_racing_ahead_of_the_rekey_commit_is_buffered_not_lost`.
  The **backward** direction (a delayed pre-re-key message arriving after the
  commit) is deliberately NOT supported: a past-epoch receive window
  (`max_past_epochs`) would equally let the just-EVICTED device keep speaking
  as the member — defeating the re-key's whole point — so such messages are
  rejected (pinned by `the_evicted_leaf_cannot_speak_after_the_rekey` /
  `an_old_epoch_message_is_rejected_after_a_rekey`). Chat is ephemeral; chain
  blocks have catch-up.

- **Ticket persistence** — ✅ decided **won't-do** (2026-07-11): the spend-once
  ticket set and `pending_recovery` stay deliberately in-memory (§6) —
  fail-closed after a coordinator crash/restart, at the cost of availability
  only; a minted link dies with the coordinator's session (mint again).
- **Coordinator failover** — ✅ decided **re-mint** (2026-07-11): any survivor
  mints a fresh link and a complete second round runs (§6). Pinned by
  `a_second_restored_block_for_the_same_seat_verifies` and
  `a_restored_commit_without_a_pending_recovery_is_inert` (engine chain tests)
  and `a_second_recovery_round_after_a_dead_first_attempt_succeeds`
  (`two_instances.rs`).
- **No deadlines, anchor first** — ✅ (B4, 2026-11-21) the 15-minute
  `RECOVERY_WELCOME_TIMEOUT` is gone; the anchor-first order (§4 ❻) and its
  waits live in `nostr_ritual.rs` (`await_admission`) and `net/recovery.rs`
  (`start_anchor_first`, `cmd_net_recover_ready`/`_want`). Keystones in
  `nostr_recovery.rs`: `the_coordinator_holds_still_until_the_rejoiner_is_ready`,
  `a_cancel_after_the_anchor_changes_nothing_on_the_coordinator`,
  `the_welcome_survives_five_refused_publishes`, the two mixed-version
  pairs and `a_restarted_coordinator_answers_link_outdated`; the run
  binding and withdrawal in
  `a_retry_on_the_same_link_is_not_ended_by_an_earlier_runs_refusal`,
  `a_replayed_earlier_run_never_replaces_the_running_one`,
  `a_cancel_after_ready_withdraws_the_unsealed_card`,
  `a_new_run_on_a_spent_link_hears_link_outdated` and
  `a_finished_run_replayed_after_a_restart_stays_silent`; the settle and the
  abandoned report (v0.1.1) in
  `a_cancel_right_after_ready_beats_an_auto_approving_bystander` and
  `a_cancel_after_the_rekey_is_reported_and_a_new_link_heals_it`.

- **Recovery UI** — ✅ (2026-07-11, mint states 2026-07-16) both surfaces in
  `molt-ui`, driving the same co-equal commands. Coordinator: a per-member
  "Create recovery link" action (Organization → Members, offered only on a
  chain-governed republic — `StatusView.chain_governed`, never keyed on the
  member's presence) sends `RecoverInviteStart`; the mint notices drive one
  dialog through three calm states — pending, the copyable link (with the
  off-band/single-use/dies-with-the-session caution), or a localized failed
  explanation (`mesh-not-running` names THIS device's condition and says the
  returning member need not be online) — an error toast only for a gate
  verdict the mint answers itself (D3). Rejoiner: a "Recover"
  first-run path (link + phrase → `RecoverStart`), progress rendered from the
  `recover-started:` / `recover-failed:` / `recovered:` notices. The rejoin
  notice is a real system line: `ChatMessage.kind = ChatKind::System` —
  additive (`#[serde(default)]` + skip-if-user keeps the legacy wire shape
  byte-identical), threaded through the one engine read projection (GUI and
  MCP see the same rows), rendered via the UI's existing quiet system-line
  style. `Command::Chat` always posts `User`, so no operator can dress a
  message up as a system line.

The state model this completes is `persistent_chain.md` (Phase 4); the founding
it mirrors is `founding_ritual.md`.
