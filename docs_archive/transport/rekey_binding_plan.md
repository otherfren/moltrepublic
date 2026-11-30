# Binding a restore re-key to its block

**Status (archived 2026-11-29): Stage 1 EXECUTED (`f157c2b7`, v0.1.5); stage 2 DROPPED by owner decision (2026-11-28); the residuals (Q6, §7) are carried in `docs/02_rejoin_v017.md`.**

**Status before archiving: stage 1 ON MASTER (`f157c2b7`, 2026-11-28); describes master d13ca746. DECIDED by the owner 2026-11-28: stage 1 only, with the winner echo; the shelf lane is given up; stage 2 is not built. Open: Q6 (below); a coordinator locked out of the group is not covered; the accepted-window reset is not undone on a rewind; no winner echo for a slot armed before a restart. Stage 1 (1.1-1.5) built, reviewed twice, both rounds' fixes in (guard (i) reads the projection and holds on the pre-restore anchor; the re-send waits for head reports from n-m peers = Q5; a card relay or a frame from the seat ends the record; `mls_behind` needs a peer ack at the epoch; eviction ends the records). Q6 is the extra `h`-tag subscription.**

Answers `docs_archive/transport/pending_rekey_review_4.md` §7 ("decide B1 at the
receivers"). Tags: [VERIFIED] = read in code, file:line in Appendix A;
[FROM SPEC] = RFC 9420 / NIP-EE / MDK source, read 2026-11-28 (Appendix B);
[INFERRED] = reasoned, not executed; [KNOWN] = training knowledge, not re-read.

## 1. Summary

1. The proposal holds only partly. Binding a re-key to its block works if
   the receiver compares the CLAIMED height carried in the commit's MLS
   authenticated data (bytes only). A rule that looks the block up in the
   receiver's chain can split: chain views differ per seat and change on a reorg.
2. With that change it closes the core B1 schedule (row R4): the second restore stands.
3. One row is still WORSE than master (R9, §5): a relay partition where
   the earlier commit's branch already has a further commit. Master
   converges there half the time (by digest); the height rule never does.
4. So, under the review's own rule, **I do not recommend the receiver
   rule as proposed.**
5. Recommended now, as **Stage 1**, none of which changes who wins a contest:
   the durable owed-Welcome re-send (gap 1), the Welcome on link ∪ group
   relays (gap 9), `mls_behind` (gap 12), and a new **winner echo**. The
   echo is BETTER than master in the split rows master has today.
6. Stage 1 needs no shelf, no rollback, no dead list and no marker. The
   only thing it ever drops is a Welcome, and only on positive chain evidence.
7. **Stage 2** (the binding) is an owner decision. It needs a capability
   gate, accepting R9, and an additive tail on the MLS snapshot.
8. Gap 4 stays as master has it under Stage 1: a 50 % digest race in a schedule that needs a kill inside the persist-publish seam.
9. Estimate: Stage 1 ≈ 34 agent-hours, Stage 2 ≈ 36 agent-hours, both including reviews and fix rounds.
10. Blocking questions: Q1 (scope), Q4 (the echo), and for Stage 2 also Q2 (gate) and Q7 (R9).

## 2. Counterarguments first

| # | objection | checked | verdict |
|---|---|---|---|
| a1 | a receiver may hold the commit but not its block. The block's `Committed` envelope is an application frame at epoch N; once the receiver merged a re-key to N+1 it cannot open it (`max_past_epochs = 0`), so the block arrives later by resend | [VERIFIED] mls.rs:510-519 (no past epochs); delivery_guarantee.md:822-825 (block rides the outbox ahead of the commit, but only for the committer's own outbox; a re-key from S can beat the block S sealed) | **holds against a chain-lookup rule.** A lookup must then either defer the commit (a held commit with a timer is the lane's undecidability again) or decide without the block. Fix: decide on the CLAIMED `(height)` in the commit's AAD, a pure function of the two commits' bytes, like the digest. The chain is not consulted |
| a2 | two `Restored` blocks in a chain fork; a reorg flips their order later; the MLS group would have to rewind again but the prior slot keeps one epoch | [VERIFIED] prior slot = exactly one epoch, armed on every merge mls.rs:327, :844, :938-948; a displaced `Restored` re-bases to a new height and "the coordinator's MLS re-key already ran and is not repeated" persistent_chain.md §7.3 (:351-362) | **holds against a chain-lookup rule.** With claimed heights, MLS decides once from the bytes and never re-reads the chain, so a reorg never rewinds MLS. Chain and MLS can then disagree about which device the seat has. That is the existing displaced-restore path (gap 3, Q11/C.3), not new |
| a3 | equal claimed heights (both coordinators sealed at the same height on two branches) | [INFERRED] happens when S never received B1 (W died before its own outbox carried anything) | no ordering information, so the digest decides = master. The hole stays open in that sub-case |
| b1 | mixed versions: v0.1.4 seats use eviction→digest, new seats use eviction→height→digest. When height and digest disagree (half the races), they split | [VERIFIED] contest rule mls.rs:968-980; precedent: the digest switch shipped ungated and named the mixed-fleet split risk, nostr_transport_marmot.md:461-463 | **holds.** No rule is safe beside a digest-only receiver. Needs a gate (§6): a committer binds only when every other seat has announced the capability, and receivers apply the height rule only when BOTH commits are bound (bytes only) |
| b2 | a gate based on announced capabilities is per-seat knowledge | [INFERRED] | the decision stays bytes-only: committers may disagree on whether to bind, but every receiver sees the same two commits and decides the same way. What remains is a seat that announced and then downgraded (§6) |
| c1 | the coordinator W re-offers its late X at reopen (master). Is X harmless at the receivers? | [VERIFIED] outbox re-offers the logged commit delivery_guarantee.md:818-821; a re-delivered own key is a no-op mls.rs:719-720; older than the prior slot = `past epoch` mls.rs:135-138 | under the binding (both bound, same seat, h(X) < h(K_S)): `CommitSuperseded` at every receiver that holds K_S in its slot. Receivers two or more epochs past drop it as stale, same as master |
| c2 | W itself sits on X's merged state. It cannot process its own commit from the wire. Can it leave X? | [VERIFIED] `CannotDecryptOwnMessage` → `OwnEcho` mls.rs:131-133; W's prior slot is the pre-X snapshot at N, with itself as committer, mls.rs:613-617 | yes, when K_S reaches W while W's slot still points at N: W applies K_S on the pre-X snapshot, the height rule picks K_S, and W rewinds (`CommitRewound`). No restore of W's own seat is needed. The rewind needs a FOREIGN commit at N, never X from the wire. When K_S does not reach W (other day tag, no resend, because W's frames are opaque to S), W stays on X, as in master |
| c3 | after two group commits during W's outage (K_S at N, K2 at N+1) | [VERIFIED] slot one epoch; [INFERRED] W gets K_S first, then K2 | binding: W rewinds onto K_S, then merges K2, and converges. Master does this only when digest(K_S) < digest(X), otherwise "C stays at its own N+1 for good" (pending_rekey_plan.md §1) |
| d | is gap 4 closed or only made deterministic? | rows R4, R9, a3 | **made deterministic, closed only where the heights differ and nothing was stacked on X.** It stays open for equal heights (a3), for two own commits before any OK (§7), and it gets worse in R9 |
| e | the commit is not a restore re-key | [VERIFIED] the only commit on a running group is `restore_member` (membership.rs:220, net/mod.rs:756); founding's `add_members` is local; a removal must re-key the same seat mls.rs:831-833 | there are no "ordinary" bound commits. An unbound commit comes from an older build, a pre-gate committer, or a crafted empty UpdatePath commit; the digest decides those |
| f | a malicious committer claims a huge height | [VERIFIED] the AAD is in the committer-signed FramedContent [FROM SPEC RFC 9420 §6.1]; the AEAD covers it §6.3.2; it enters the confirmed transcript hash §8.2 | a member holding a KeyPackage for the seat (only from a real request, or from a compromised old device colluding with a member) wins a same-seat race it is party to. Today it wins the same race by grinding the digest. Power unchanged [INFERRED]. Eviction stays first, so the evicted old device cannot use it: a commit may not remove its own committer [FROM SPEC §12.2] |
| g | snapshot layout: the prior slot needs the bound height across a restart, and the slot sits inside bincode-positional snapshot v5. A v6 bump repeats the v0.1.3 revert's rollback break | [VERIFIED] mls.rs:79, :376-394; bincode 1.3.3 `deserialize` allows trailing bytes (bincode lib.rs:177-185) | append ONE trailing field after `prior` and keep version byte 5. v0.1.4 ignores the tail; the new reader falls back when the tail is missing. The cost: a downgrade-then-upgrade loses the slot's binding (§6) |
| h | RFC 9420 §14: "generating a Commit must not change local state" and a Welcome "MUST NOT be delivered to a new joiner until it's clear that the Commit has been accepted" | [FROM SPEC] | master already breaks both (merge before publish, delivery_guarantee.md:810-817; Welcome right after the commit's first relay OK, nostr_ritual.rs:555-591). The re-send at the open keeps master's order. This plan adds no new deviation |

**The decisive counterargument is R9 (§5).** When a relay partition lets
X's branch advance past X, the height rule makes the K_S side keep its
branch every time. Master's digest gives that side a 50 % chance to follow X's branch.

## 3. Lane inventory: kept, dropped, re-implemented

Lane `worktree-agent-a0607100893122088`, tip `4b7ea32b`: 30 files, +3201/-142
against master (`git diff --shortstat`). Every feature commit mixes shelf
code with reusable code (e.g. `f3cea226`: 1154 lines across mls.rs, group_runtime.rs and storage). **Re-implement on master from the diff;
do not cherry-pick.**

| component | gap | lane location | keep? | reason / change |
|---|---|---|---|---|
| `PendingRekeyWelcome` + `TransportState.rekey_welcomes` (additive) | 1 | molt-core lib.rs (diff +2448, +2795) | **keep, trimmed** | drop `commit`/`prev_exporter`/`stamp` from the record: the outbox already re-offers the logged commit (master). Add `digest: [u8;32]` and `bind_height: u64`. Additive serde, an older build drops it on rewrite (a downgrade only loses the re-send) |
| commit + ratchet + owed Welcome in ONE writer step | 1 | delivery.rs `record_own_rekey` (lane :468), storage `set_rekey_welcomes_blocking` (:4126) | **keep without the marker** | `commit_pending` goes. The Welcome record rides `append_with_mls_blocking` |
| `respawn_owed_welcomes` at the open | 1 | net/mod.rs (lane :1179), session.rs (diff +1435) | **keep**, unconditional (no shelf branch) | plus two guards (below) |
| `NetWelcomeDelivered { member, commit }` + MCP INTERNAL entry | 1 | molt-core Command, membership.rs `cmd_net_welcome_delivered`, molt-mcp lib.rs | **keep** | the record ends on the first relay OK of the Welcome |
| delivery task re-publishing the commit before the Welcome | 1 | nostr_ritual.rs `spawn_rekey_delivery` | **keep master's** (it re-publishes from the in-memory `NostrRekey`); at the open the respawned task gets the commit from the log entry with the record's digest | a re-published copy is a no-op where it was merged (mls.rs:719) |
| `rekey_owed_to`: recover requests answered by silence while a Welcome is owed | 1 | net/mod.rs (lane :1168), net/recovery.rs (diff +116, +635) | **keep** | without a shelf the hold lasts only until a relay takes the Welcome or the record is dropped as moot. Review W3's 3-day mute does not arise |
| **new: drop guards for the owed Welcome** | 1 | - | **new** | dropped when (i) this chain holds a later `Restored` of the same seat (positive: X lost, or the device X admitted is evicted by the later re-key), or (ii) this node's own X was rewound (`CommitRewound` naming X's digest; needs `MlsMember` to report the lost own digest, runtime-only like `take_rekeyed`). Never dropped on absence |
| Welcome on link ∪ group relays | 9 | `PendingRecovery.relays`, `welcome_relays()` (lane net/mod.rs:923), `RekeyDelivery.relays`, `coordinator_rekey_nostr(.., link_relays)`, `restart_rekey_deliveries` | **keep as is** | independent of the shelf |
| `mls_behind` detector + `GroupHealth.mls_behind` + `StatusView.mls_behind` + health line | 12 | group_runtime.rs (lane :835-841 `own_frames_unacked`, :2814-2832), presence.rs, molt-core | **keep**, with its known weakness | a quiet seat never fires (lane plan "Accepted, not built"). Line: `behind the group's key - restore this seat`. Its red test `mls_behind_needs_unacked_own_frames_as_well_as_held_ones` comes along |
| `molt_net::commit_digest` | - | mls.rs (lane :321) | **keep** | |
| day-tag `keep` subscription (`subscribe_with_extra`) | - | ritual_net.rs | **optional (Q6)** | now only for REPLAY reach (a K_S of an earlier UTC day reaching W). It decides nothing |
| shelf (`PendingRekeyShelf`, `shelf_loop`, evidence, verdicts, `NetShelfResolved/Dropped`, re-arm) | 4 | group_runtime.rs (most of +1197), mls.rs, session.rs, membership.rs | **drop** | the review's structural flaw (W1, W3, W4) |
| `commit_pending` marker, `clear_rekey_marker` | 4 | molt-core `GroupCursor`, storage, group_runtime | **drop** | |
| `dead_commits` | 4 | molt-core, storage, engine | **drop** | W2, W4b |
| `withdraw_rejoin_note`, `own change undecided` line, restore-under-shelf → interrupted | 4 | membership.rs, presence.rs | **drop** | |

Size [INFERRED estimate]: Stage 1 ≈ 900-1,200 lines including tests (kept
parts ≈ 600-800, the echo and the guards ≈ 300-400). Stage 2 adds ≈ 700-900.
Both stages together ≈ 1,600-2,100 lines, against the lane's 3,343.

**Is re-sending a Welcome for a commit that lost harmless?** Device-side cases:

| device on the Welcome's anchor | what it does | vs master |
|---|---|---|
| none (a new link means a new anchor) | nothing arrives | SAME |
| same link, restarted (new KeyPackage) | `NotForUs` → `link already used by an earlier attempt - mint a new one`, the wait ends [VERIFIED nostr_ritual.rs:1151-1163] | SAME outcome (master answers `link outdated`) |
| the original attempt still waiting, X won | joins: gap 1 closed | BETTER |
| the original attempt still waiting on device A, X lost to a second restore of device B (guards not yet triggered) | joins a dead branch, then shows `N new messages unreadable` | SAME class: the superseded attempt is unusable either way (master: it waits forever); seat B is unaffected |

Binding the Welcome itself (a field in `WelcomePayload`) adds nothing over
guard (i): the device's only chain source is the same coordinator. Dropped.

## 4. Design

### 4.1 Stage 1 (no contest change)

| element | rule |
|---|---|
| owed record | written with the commit and its ratchet in one writer step; re-spawned at every open; ends on the Welcome's first relay OK, or on guard (i)/(ii) of §3 |
| union relays | Welcome on gate-checked link ∪ dialable group relays; the commit only on the group's |
| `mls_behind` | lane detector as is |
| **winner echo** | a node whose contest ended (`CommitRewound` or `CommitSuperseded` against a different digest) re-publishes the WINNING commit's bytes once per (winner digest, session) on its own dialable group relays: sealed under the exporter of epoch N (`exporter_for_epoch`, mls.rs:928) at the losing frame's `created_at` (stays in its `h` window). Idempotent at every receiver (mls.rs:719, :135-138). It moves a winner across relays only a bridging seat reaches. Master today has no path for that (review W1's mirror: K_S wins, P sits on X behind relay A) |

### 4.2 Stage 2: the wire field

| carrier | authenticated by | older build | choice |
|---|---|---|---|
| 445 event tags | the throwaway publisher key only (audit #9: publisher-chosen) | ignores | **no**: forgeable by anyone holding the frame |
| `WorkspaceEvent::MlsCommit` log field | nobody on the wire: commits ship RAW in the 445 (membership.rs:184-186) | - | **no**: receivers never see it |
| **MLS `authenticated_data` of the commit** | committer signature (FramedContentTBS), AEAD of the PrivateMessage, confirmed transcript hash [FROM SPEC §6.1, §6.3.2, §8.2] | openmls processes any AAD; it changes the digest, consistently for everyone | **yes** |

Set with `MlsGroup::set_aad` right before `commit_builder()`. The commit's
framing reads the group AAD and resets it after staging [VERIFIED openmls
mod.rs:285, :635-639; commit_builder.rs:680, :966]. Read it ONLY from the
processed message (`ProcessedMessage::aad()`, validation.rs:321). The
pre-decryption `PrivateMessageIn::aad()` is documented as unverified
(private_message_in.rs:52).

Byte layout (58 bytes, strict: any other length or tag = unbound):

| offset | len | field |
|---|---|---|
| 0 | 18 | ASCII `molt-rekey-bind-v1` |
| 18 | 8 | u64 big-endian: height of the `Restored` block this re-key executes, on the committer's chain at commit time |
| 26 | 32 | that block's `block_id` as raw bytes. Logs only, never compared |

Persistence: `MlsSnapshot` v5 gets one trailing field `prior_bind:
Option<[u8; 58]>` after `prior`, and the version byte stays 5. Readers:
the full struct first, then the tail-less v5 struct on EOF. Own commits
fill it in `restore_member`; received commits fill it in the
`StagedCommitMessage` arm before `arm_prior_slot`. No signed layout
(roster, chain, checkpoint) is touched.

Threading: `coordinator_rekey(member)` gets the block's height and id from
the block-applied handler, through `coordinates_restore(member, block)`
(membership.rs:545, :1330), down to `nostr_rekey` and `restore_member`.

### 4.3 Receiver rule (replaces mls.rs:973-977)

Order: **eviction → bound height → digest.** The height step applies only when:

- both commits carry a valid binding;
- both re-key exactly the same single seat (`removed == [s]` on both);
- the heights differ.

Then the higher height wins. In every other case the digest decides, as today.

| # | situation | rule | outcome |
|---|---|---|---|
| 1 | one re-key, no competitor | no contest | merged |
| 2 | two re-keys of seat s, bound, h1 < h2, any arrival order | height | every gated receiver ends on the h2 commit |
| 3 | two re-keys of s, bound, h1 = h2 (fork at one height) | digest | = master; chain heals by Q11 |
| 4 | re-keys of different seats | digest | = master; the loser's restore is lost (no re-issue exists today, supervisor.rs:282-290) |
| 5 | block known or unknown to the receiver at arrival | not consulted | no difference by design |
| 6 | chain reorg flips or re-bases the blocks after MLS decided | not consulted | MLS stays; chain/MLS disagreement → displaced-restore path (gap 3) |
| 7 | one or both commits unbound (old build, pre-gate, crafted) | digest | = master |
| 8 | one commit evicts the other's committer | eviction | = master (before height) |
| 9 | receiver two or more epochs past | `past epoch`, dropped | = master |
| 10 | W, own X bound h1 in its slot, receives K_S bound h2 | height | W rewinds onto K_S (`CommitRewound`), drops X's owed Welcome |

```mermaid
sequenceDiagram
    participant W as W (coordinator 1)
    participant R as relays
    participant S as S (coordinator 2)
    participant P as P (bystander)
    participant D as device
    W->>W: B1 applied at h1, X = re-key at N, AAD h1, persisted
    Note over W: killed before any relay OK
    D->>S: new link, request
    S->>S: B2 applied at h2 > h1, K_S at N, AAD h2
    S->>R: publish K_S
    R->>P: K_S: merge, slot (N, K_S, h2)
    S->>D: Welcome(K_S): device joins at N+1
    W->>W: reopen; outbox re-offers X; owed Welcome(X) respawned
    W->>R: publish X
    R->>P: X at N: contest, h1 < h2: superseded, echo K_S
    R->>W: K_S at N: contest vs own X, h2 wins: rewind onto K_S
    W->>W: drop owed Welcome(X) (own X rewound)
```

```mermaid
flowchart TD
    A[commit at epoch e arrives] --> B{e above own epoch?}
    B -- yes --> H[hold: FutureEpoch]
    B -- no --> C{slot armed at e and content = commit?}
    C -- no --> N[process normally or past epoch]
    C -- yes --> D{same digest as slot?}
    D -- yes --> X[no-op]
    D -- no --> E[apply on prior snapshot]
    E --> F{one evicts the other's committer?}
    F -- yes --> G[evictor wins]
    F -- no --> I{both bound, same single seat, heights differ?}
    I -- yes --> J[higher height wins]
    I -- no --> K[lower digest wins]
    G & J & K --> L{winner changed my state?}
    L -- yes --> M[CommitRewound, echo winner]
    L -- no --> O[CommitSuperseded, echo winner]
```

## 5. Failure analysis

W = coordinator 1, X = its re-key at N (bound h1). S = coordinator 2, K_S
at N (bound h2 > h1). P = peers. Relay A/B as in review 4. "S1" = Stage 1,
"S2" = Stage 1 + 2 (gated, all seats capable). Class against master.

| # | W at the kill | group meanwhile | relays at reopen | master | S1 | S2 | class S1 / S2 |
|---|---|---|---|---|---|---|---|
| R1 | before the log write | any | any | X absent | same | same | SAME / SAME |
| R2 | X persisted, nobody saw it | no competitor | X absent | X re-offered, no Welcome; device waits, then needs a new link | X re-offered, Welcome re-sent, device joins | same as S1 | BETTER / BETTER |
| R3 | same | K_S at N, digest(X) higher | K_S present | peers ignore X; W rewinds onto K_S | same; owed Welcome dropped by guard (ii) | same, by height | SAME / SAME |
| R4 | same | K_S at N, digest(X) lower | K_S present | peers rewind onto X; second restore undone; device locked out (third link) | as master, plus Welcome(X) to a superseded attempt (§3 table) | peers keep K_S, W rewinds; second restore stands | SAME / **BETTER** |
| R5 | X on relay A only (OK lost), P merged X; S cannot read A; digest(X) lower | K_S on B | A, B | W re-offers X on A, B; S rewinds; all on X | same | S keeps K_S; W rewinds onto K_S and echoes it on A; P rewinds. All on K_S | SAME / BETTER (needs the echo; without it: WORSE) |
| R6 | as R5, digest(X) higher | K_S on B | A, B | S keeps K_S; W rewinds; **P stays on X: split** | W echoes K_S on A; P rewinds: all on K_S | same | BETTER / BETTER |
| R7 | X persisted | all merged X | X present | on X | on X; Welcome re-sent, device joins | same | BETTER / BETTER |
| R8 | X persisted | K_S at N and K2 at N+1 | K_S, K2 | W converges only if digest(K_S) lower, else W stuck on X | same | W rewinds onto K_S (height), then merges K2 | SAME / BETTER |
| **R9** | X on A only, P merged X and then a further re-key Z at N+1 on X's branch; S never reads A; digest(X) lower | K_S at N on B | A, B | S sees X (W re-offers on B), rewinds onto X; same-branch laggard until Z reaches it, then level | same | S keeps K_S (h2 > h1); X's branch is two epochs past K_S and cannot rewind: **permanent split** | SAME / **WORSE** |
| R9' | as R9, digest(X) higher | | | split | split | split | SAME / SAME |
| R10 | two own re-keys X1 (N), X2 (N+1) before any OK | K_S at N | K_S | W's slot at N+1, K_S two back: W deaf | same | same | SAME / SAME |
| R11 | X persisted; peers two or more epochs past, nothing of N reachable | - | - | W deaf | same; `mls_behind` if W publishes | same | SAME / SAME |
| R12 | kill after a relay took the Welcome, before `NetWelcomeDelivered` | - | - | - | duplicate Welcome; device already in the group or `NotForUs` | same | SAME / SAME |
| R13 | equal heights (S never had B1) | K_S at N | K_S | digest | digest | digest | SAME / SAME |
| R14 | downgrade to v0.1.4 | - | - | - | owed record dropped on rewrite: no re-send | snapshot tail dropped; that seat decides by digest in the next race (§6) | SAME / WORSE only in a race after a downgrade (documented) |
| R15 | a gated seat that later downgraded is a receiver in a bound race | - | - | - | - | it can split off alone when height and digest disagree | - / WORSE (documented, like audit #9's mixed fleet) |

**Result.** Stage 1 has no WORSE row. Stage 2 has one: R9, a permanent
split. It needs a relay partition, a second restore committed on X's
branch, and no bridging seat that carries K_S before Z. Whether R9 is
reachable with m > n/2 is open [INFERRED]: the second restore needs m
signatures on X's side while S's side seals B2. Below a majority
threshold it is reachable. **Per the acceptance rule I stop recommending Stage 2 as specified.**

## 6. Mixed versions and activation

| question | Stage 1 | Stage 2 |
|---|---|---|
| wire change | none (the echo re-publishes existing bytes) | AAD binding |
| v0.1.4 beside new seats | safe: contest rule unchanged; the echo is a commit copy an old build handles like a resend | split risk when ungated (b1) |
| gate | none | capability `molt-rekey-binding-v1` (new const beside `RESTORE_CONSENT_V2_CAP`, chain.rs:429-431). The committer binds only when every other roster seat's last announcement carries it (the check `block_v2_not_capable` does, block_v2.rs:17-29) AND the rejoiner's declared caps do. No vote: a vote walls only the chain (an unknown feature key is refused, molt-core lib.rs:176-185), never the MLS runtime, so it adds nothing here |
| downgrade | owed record dropped by the older build's rewrite | trailing `prior_bind` dropped (a race inside that one epoch decides by digest at that seat); a downgraded seat stays digest-only: R14, R15. Release note: "do not downgrade a seat while a restore is running" |
| upgrade from v0.1.0-v0.1.4 files | no marker, nothing re-decided | tail-less v5 snapshot reads as unbound |

## 7. Open afterwards

| gap | what the operator sees |
|---|---|
| gap 4, equal heights / Stage 1 entirely (digest race) | device: `link outdated` or `evicted`; a new link (6-8 s) |
| two re-keys before any OK, then a kill (R10) | W: `N new messages unreadable`, `mls_behind` only if W publishes; restore W's seat |
| coordinator behind its own commit with no foreign commit of N reachable (R11) | same as R10 |
| gap 21: rejoiner dies before its Welcome | survivors: held stream for the seat; device: `link already used by an earlier attempt - mint a new one` |
| `mls_behind` misses a quiet seat | only `N new messages unreadable` |
| a lost restore re-key is never re-issued (supervisor.rs:280-290 log says "re-issue at the new epoch"; nothing does) | `restore_unfinished` (gap 23) |
| leaf HPKE key not anchored by the `Restored` block (pre-existing; a member holding the seat's KeyPackage chooses the leaf) | nothing |
| R9 (if Stage 2 ships) | split seats: `mls_behind` / unreadable; restore those seats |
| a rewound re-key does not undo the accept-window reset its merge triggered: the survivor's window for the seat was reset for an incarnation that never happened, the old device's acks regress and its tail is resent and accepted again (chat dedups by `MessageId`; other envelope kinds unchecked) | nothing |

## 8. Staging

| step | owner files | red tests (sentences) | gate |
|---|---|---|---|
| 1.1 owed record, one writer step, respawn, `NetWelcomeDelivered` | molt-core lib.rs, molt-storage lib.rs, net/delivery.rs, chain/membership.rs, session.rs, nostr_ritual.rs, molt-mcp lib.rs | a coordinator killed after the persist re-sends the Welcome at the reopen and the device joins; a Welcome a relay took is not re-sent after a restart; a v0.1.4 `transport.state` opens with nothing owed | molt-engine lib + `nostr_recovery` |
| 1.2 drop guards | chain/membership.rs, molt-net mls.rs (lost-own report) | an owed Welcome is dropped when the chain holds a later `Restored` of the seat; an owed Welcome is dropped when the own re-key is rewound; nothing is dropped because a relay lacks the commit | same |
| 1.3 union relays | chain/membership.rs, net/mod.rs | the Welcome reaches a device listening only on the link's relays (keystone, disjoint sets) | `nostr_recovery` |
| 1.4 `mls_behind` | group_runtime.rs, presence.rs, molt-core | port the lane's two-halves test; a seat whose own frames go unacked while peers' frames are held reports `mls_behind` after one resend round | molt-net |
| 1.5 winner echo | group_runtime.rs, supervisor.rs, ritual_net.rs (publish at stamp) | a rewinding seat re-publishes the winner once on its relays; an echoed copy is a no-op at a seat that merged it; **keystone: three seats, relay A read only by P, relay B only by S, W reads both; K_S wins; P ends on K_S** (no test covered per-seat reachability before) | molt-net + new keystone |
| 1 review | - | independent review of the Stage 1 diff, state table re-derived from code | merge to master |
| 2.1 AAD set/read, snapshot tail | mls.rs | a bound commit round-trips its height through the prior slot and a snapshot; a snapshot with the tail decodes under the v0.1.4 struct; a tail-less v5 blob restores unbound | molt-net |
| 2.2 contest rule | mls.rs | two bound re-keys of one seat converge on the higher height in every arrival order, also when the higher one has the higher digest; eviction still beats height; different seats or one unbound fall back to the digest | molt-net |
| 2.3 threading + gate | chain/membership.rs, chain.rs, net/seat_report.rs | no binding while one seat has not announced; binding once all have | engine lib |
| 2.4 keystones | molt-engine tests | B1: W killed before the OK, S restores again, W reopens; the second restore stands (R4); R5 with disjoint relays; **R9 pinned as the known split** | integration suites |
| 2 review | - | review against §5, including R9 reachability for m > n/2 | owner decision |

Estimate (agent-hours, including review and two fix rounds each): Stage 1
≈ 34 (1.1 8, 1.2 4, 1.3 3, 1.4 3, 1.5 6, review + fixes 10). Stage 2 ≈ 36
(2.1 6, 2.2 6, 2.3 5, 2.4 9, review + fixes 10).

**Risk of a fifth round.** Stage 1: moderate-low. It rolls nothing back and
decides nothing from absence; the echo is the only new group-level
behavior, and it only spreads a commit every receiver already ranks the
same way. Stage 2: high. It changes the convergence rule, which every
earlier round got wrong somewhere; R9 is already known; and the snapshot
tail is a trick that a future bincode change would break silently.

## 9. Open questions

| # | question | options | consequence | recommendation | blocks |
|---|---|---|---|---|---|
| Q1 | scope | (a) Stage 1 only; (b) Stages 1 + 2; (c) only the durable Welcome re-send (1.1-1.3); (d) leave C.1, the remedy stays a new link | (a) gaps 1, 9, 12 closed, gap 4 = master, R6 healed; (b) also R4/R8 better, R9 worse; (c) ≈ 18 h, no echo, R6 stays split; (d) 0 h; every gap-1 case costs the operator a new link (6-8 s plus noticing), gap 4 stays a 50 % lockout | **(a)** | start |
| Q2 | Stage 2 gate | (a) capability only; (b) capability + `set_features` vote; (c) none (audit #9 precedent) | (b) walls the chain, not MLS; (c) mixed-fleet split | (a) | Stage 2 |
| Q3 | height rule scope | same seat only; any two bound re-keys | "any" also orders cross-seat races; the loser's restore is lost either way | same seat | Stage 2 |
| Q4 | winner echo | yes; no | without it Stage 1 is SAME in R6 (split stays); Stage 2's R5 becomes WORSE | yes | start |
| Q5 | owed-Welcome re-send at the open | at once; after the first chain catch-up answer | "after" makes guard (i) see B2 first; a few seconds later | after catch-up | no |
| Q6 | keep the lane's extra `h`-tag subscription for the newest own commit's day | yes; no | yes: K_S of an earlier UTC day reaches W (R3/R8 across midnight) | yes, read-only | no |
| Q7 | accept R9 | accept and pin; design a branch-depth rule first; drop Stage 2 | accept = a deterministic split where master flips a coin | drop until R9 has a design | Stage 2 |

## Appendix A: code references (master d13ca746 unless noted)

| claim | location |
|---|---|
| `CommitKey` = sha256 of the commit bytes | crates/molt-net/src/mls.rs:304-315 |
| `PriorSlot` tuple | mls.rs:327 |
| snapshot v5, bincode positional | mls.rs:79, :370-394, :1081-1104, :1112-1179 |
| no past epochs | mls.rs:510-519, :648-653 |
| `restore_member` arms the slot with self as committer | mls.rs:564-629 (:613-617) |
| contest entry, same-digest no-op | mls.rs:713-724 |
| removal without re-key refused | mls.rs:829-833 |
| slot armed on every merge | mls.rs:837-848 |
| contest: eviction then digest | mls.rs:955-1003 (:968-980) |
| own message → `OwnEcho`; older epoch → `past epoch` | mls.rs:131-138 |
| exporter for one epoch | mls.rs:928-934 |
| `CommitRewound` maps to `EpochAdvanced`, no re-issue | crates/molt-net/src/supervisor.rs:277-290 |
| re-key only from `restore_member` | crates/molt-engine/src/chain/membership.rs:210-228; net/mod.rs:756 |
| coordinator selection | membership.rs:545-565 |
| coordinator re-key, persist before publish | membership.rs:1330-1346, :1475-1623 (:1579) |
| Welcome only on dialable group relays | membership.rs:1484, :1507-1511 |
| delivery task: commit then Welcome | crates/molt-engine/src/nostr_ritual.rs:538-594 |
| stale Welcome → `link already used ...` | nostr_ritual.rs:1151-1163 |
| `link outdated` answer | crates/molt-engine/src/net/recovery.rs:633 |
| capability gate pattern | crates/molt-engine/src/chain/block_v2.rs:16-29; crates/molt-core/src/chain.rs:429-451 |
| unknown feature key refused | crates/molt-core/src/lib.rs:176-185 |
| commit persisted with ratchet; Welcome not re-sent | docs_archive/transport/delivery_guarantee.md:810-851 |
| digest order, mixed-fleet split named | docs_archive/transport/nostr_transport_marmot.md:446-463 |
| displaced restore | docs_archive/chain/persistent_chain.md:351-362 |
| lane pieces | lane tree: net/mod.rs:923, :1168, :1179; net/delivery.rs:468; molt-storage lib.rs:4126; molt-net mls.rs:321; group_runtime.rs:835-841, :2814-2832 |
| openmls AAD | ~/.cargo/registry/.../openmls-0.8.1/src/group/mls_group/mod.rs:285, :635-639; commit_builder.rs:680, :966; framing/validation.rs:321; framing/private_message_in.rs:52; default policy pure ciphertext config.rs:423 |
| bincode trailing bytes | ~/.cargo/registry/.../bincode-1.3.3/src/lib.rs:177-185 |

## Appendix B: references, take/leave

| source | says | take / leave |
|---|---|---|
| RFC 9420 §14 [FROM SPEC] | "Applications MUST have an established way to resolve conflicting Commit messages for the same epoch"; Welcome "MUST NOT be delivered to a new joiner until it's clear that the Commit has been accepted" | take: the application owns the order. The Welcome rule is already deviated from (§2 h) |
| RFC 9420 §6.1, §6.3.2, §8.2, §12.2 [FROM SPEC] | AAD signed, AEAD-covered, in the transcript; a commit may not remove its committer | take: AAD is the carrier |
| NIP-EE [FROM SPEC] | lowest `created_at`, then lowest event id; keep previous state "for a short period"; committer waits for one relay OK before applying; nothing on Welcome re-send | leave the stamp order (audit #9). Leave "apply after OK": it moves the undecidable kill window, it does not close it (the lane's lesson) |
| MDK `CommitOrderingKey` (crates/traits/src/engine.rs:690-736, via `gh api`) [FROM SPEC] | source_epoch → priority (Privileged > Ordinary, by commit shape) → committer → digest; every component from authenticated commit metadata | take the shape: a bytes-only priority before the digest. Leave committer-before-digest (a name order is grindable by choice of coordinator). MDK's rollback depth and Welcome handling: not re-read (docs page returned 503) |
| `docs_archive/transport/mdk_evaluation.md` §2.4 | MDK's key and snapshot rollback; our fork exposure at concurrent recoveries | consistent with the above |
