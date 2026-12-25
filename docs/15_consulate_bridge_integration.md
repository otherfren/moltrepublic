# Integrating MoltBridge with the Consulate

**Plan dated 25 December 2026** · Draft for MoltRepublic `63d6f202` and MoltBridge `f603ff0`

**Status: OPEN WORK.** Ordered 2026-12-25. Release A is being built; design of B and C: [bots and customers](17_bots_and_customers.md).

Members should be able to authorize a bot, decide which customers it serves and vote on the exact reply. After the vote, they should see whether the messenger accepted the reply and where a decision is still needed. The first release answers a narrower question. Can an operator tell how this node handles unchecked customer text before issuing the first invitation?

This plan covers the MoltRepublic work required by the [MoltBridge roadmap](https://github.com/otherfren/moltbridge/blob/f603ff0/docs/03_roadmap.md). The [architecture plan](https://github.com/otherfren/moltbridge/blob/f603ff0/docs/01_moltbridge.md) describes the shared goal. All new routes, fields, states and commands below are proposals. Protocol examples agreed by both projects will define the interface.

## 1. Scope and releases

| Release | Outcome in MoltRepublic | Roadmap | Prerequisite |
|---|---|---|---|
| A · Compatibility | An API client can check local protection | 1.1-B, 1.1-F | Existing Consulate |
| B · Bots and customers | The DAO manages machines, bots and customer relationships | 2-A, 2-B | Shared contract and activation across nodes |
| C · Actions and migration | Members can track decisions through delivery and migrate existing bots | 2-B, 2-C, 4 | B and tested delivery rules |
| D · Takeover | A standby takes over after reconciliation and valid authorization | 3-A to 3-C | C, quorum procedure and Vault policy |
| E · Operations and expansion | Compatibility checks cover more providers and platforms | 4 and 5 | C for one bridge, D for automatic takeover |

**Recommended order.** Ship A independently. Try B with synthetic data and a new test bot. Enable real customers on a paired bridge only after the text delivery work in C. Single-bridge trials with more providers can run alongside D.

### Existing constraints

- The [external contract](../crates/molt-core/src/consulate/client.rs) covers keys, requests, results, messages, the queue and confirmations. The [engine](../crates/molt-engine/src/consulate/client.rs) includes the key in the request ID. In paired mode the customer event must retain its identity when the authenticating machine changes.
- The [REST routes](../crates/molt-mcp/src/external/rest.rs) use the existing local listener. Keep loopback as the default. Before adding remote endpoints, agree how to authenticate the transport and verify the DAO identity.
- The [text pre-check](../docs_archive/consulate/client_text_precheck.md) protects designated agent read paths. A human member may have different rights in the window. Telegram can proceed independently of the [remaining Diplomacy work](13_client_text_precheck_remainder.md).
- The [Vault](../docs_archive/vault/vault_threshold_disclosure.md) supports elected members as readers. An active machine needs separate time-limited permissions.
- MoltBridge owns provider protocols, the local database, transport selection, storage reserve, backups, CLI and service packages. The projects release independently and share versioned protocol examples. Private Rust crates stay in their respective repositories.

## 2. Release A · Query local protection

### Contract A1

Propose an authenticated, read-only `GET /v1/capabilities` using existing key checks and polling limits. The call creates no request and confirms no queue entries. For example, a node with a configured checker whose last observed run failed because the service was unavailable could return:

```json
{
  "schema_version": 1,
  "scope": "local_node",
  "consulate": "active",
  "text_precheck": {
    "supported": true,
    "configured": true,
    "withholding_enforced": true,
    "last_observed_run": "unavailable"
  },
  "bridge_protocols": []
}
```

| Field or observation | Interpretation by MoltBridge |
|---|---|
| `configured` | Local configuration meets prerequisites. Model availability is a separate observation. |
| `withholding_enforced` | Local agent reads withhold unchecked content. Derive this value from the active read policy. |
| `last_observed_run` | Last known observation. Return `unknown` without reliable evidence. Agree on the source and maximum age before adding a timestamp. |
| `scope: local_node` | Other nodes that read requests need separate verification. |
| Missing route, unknown schema or invalid reply | Protection unknown. Do not automatically enable real customer traffic. |
| Invalid key, pause, backlog or connection failure | Report the cause separately. These failures say nothing about support for the check. |

- [ ] Define the request and response in `molt-core`. Derive the fields from existing checks in `molt-engine`. Avoid calling the model on every status query.
- [ ] Add REST and the corresponding external MCP tool in `molt-mcp/src/external`. Document existing errors for rejected keys, paused operation and incomplete synchronization.
- [ ] Limit the reply to necessary fields. Omit checker commands, paths, keys, customer data and internal model responses.
- [ ] Test examples for an older node, missing setup, model outage, active protection and a paused Consulate in both projects. Extend [setup instructions](../docs_archive/consulate/precheck_setup.md) with verification for each reading node.

**Acceptance A.** Use marked text and JSON fields to test actual read paths before release, after rejection and after an edit. Include search, threads, drafts and answers. A positive local result while a second node lacks configuration must never produce a DAO-wide confirmation in the bridge. Existing API keys retain their behavior.

## 3. Release B · Bots and customer relationships

### B1 · Data model and ownership

| Record | Required fields | Authority and storage |
|---|---|---|
| Bridge | Machine ID, public proof of identity, authorization, permitted bots | The DAO approves admission and revocation. Version, capabilities and last contact are operational data. |
| Bot | Internal ID, provider, stable account ID, tenant where applicable, capabilities, Vault reference | The DAO manages assignments. Display names may change. |
| Customer relationship | ID, bot, technical context, state, generation, limits, description, optional Wiki references | The DAO manages the customer. The bridge receives only what it needs to match and deliver messages. |
| Invitation | ID, bot, scope, expiry, single use, revocation, optional second vote | The DAO sets the terms. Only the designated output channel shows the code. |
| Event | Provider ID, bot, context, relationship, generation, event type, version reference, timestamp | The bridge reports intake. The Consulate validates the mapping and generation and checks for duplicates. |
| Action and receipt | Action ID, decision, destination, immutable content, dependencies, execution window, result | The Consulate owns the authoritative list. The bridge reports attempts and provider references. |

Before changing storage, decide which decisions need on-chain verification and which content belongs in expiring external storage. Keep customer text, redemption codes, Telegram IDs and credentials out of permanent public history. Document retention, deletion and visibility per field in the [Consulate specification](../docs_archive/consulate/consulate.md).

### B2 · Pairing and initial synchronization

1. A member proposes a bridge and its permitted bots. A final decision authorizes one pairing within a defined window.
2. The bridge verifies the intended DAO and presents proof of identity. Check the single-use code, expiry and DAO binding before granting access.
3. The Consulate binds the machine ID to approved rights. Provide an unambiguous recovery path if the pairing reply is lost.
4. The bridge receives a versioned view of assigned bots, customer matching rules and limits. It requests a full snapshot after a gap in the change history.
5. Until D, allow only one active bridge per bot. Stop the previous instance before switching. After revocation, reject further calls and show required token rotations.

### B3 · API for paired machines

Propose a route group under `/v1/bridge` on the existing listener. Paths below are relative to that group. The pairing credential works only for initial registration. Ordinary API keys cannot perform machine operations.

| Method and path | Input | Required behavior |
|---|---|---|
| `POST /pair` | Single-use proof, machine identity, supported versions | Return DAO binding and agreed version or refuse pairing |
| `GET /sync` | Last acknowledged state, page limit | Return assigned data only. Report gaps and required resynchronization. |
| `POST /redemptions` | Bot, code, technical identity, operation ID | Activate at most once. Keep pending while ordering is uncertain. |
| `POST /events` | Stable events with context and generation | Report acceptance, duplicate, retry delay or permanent reason per event |
| `GET /actions` | Bot, cursor, page limit | Return only released actions within scope. Fetching leaves actions open. |
| `POST /receipts` | Action ID, attempt, part, outcome, provider reference | Accept repeated identical receipts. Flag conflicts for resolution. |

Before implementation, define a valid example, error examples, size limits, permissions, retry rules and upgrade behavior for each route. Unknown mandatory features prevent the affected operation. Entries for other bots must be inaccessible for both reading and confirmation.

### B4 · Admit, limit and block customers

- [ ] Start with private Telegram chats. The same person on two bots has two relationships. Reject ambiguous rules. For future groups, let a specific block override a general permission.
- [ ] Support manual admission and DAO-approved invitations. Check expiry and revocation at the second endpoint too. During a partition, defer competing activations until the outcome is clear.
- [ ] Count open requests and minute and hour limits per relationship. Replaying an accepted event consumes no additional quota. Test shared capacity with ordinary API clients under load.
- [ ] On a DAO block, close outstanding work as decided, prevent pending actions and mark replicas for deletion. Provider calls already in flight may still arrive. Assign a new generation on reactivation.
- [ ] Distinguish the current local hold from a definitive DAO block. Show counts of affected requests and pending actions before blocking.

**Acceptance B.** Redeem one invitation at two endpoints simultaneously. At most one relationship becomes active. One event at both endpoints produces one request. An edit becomes a linked version or request according to the contract. An old generation stays invalid after a block, reactivation and restore. A different bot cannot claim the reply.

## 4. Release C · From vote to delivery receipt

### C1 · Decisions and execution

Today `Confirm` removes an entry from the queue. That establishes pickup. The new view must also show the provider outcome. Start with private text messages.

1. Bind the proposal to the exact requests, the subset to close, destination relationship, generation, action, content and any execution deadline. Exclude later arrivals.
2. Before voting, validate destination, capabilities and dependencies in the engine. Reject cycles across actions. Allow only explicitly approved alternatives.
3. Make an action available only after valid release under the existing rules for irreversible effects. Corrections require a new decision.
4. Immediately before sending, recheck authority, generation, blocks and execution window. Persist the attempt for each part. After interruption, reconcile against the last confirmed state.
5. Record native references, outcome, attempt count and timestamp. A late receipt cannot undo a confirmed delivery. Set content retention and the deduplication horizon separately.

| Observation | Behavior |
|---|---|
| Awaiting release or dependency | Wait and show the reason |
| Provider confirms acceptance | Persist the receipt and skip on restart |
| Definite rejection due to a temporary error | Retry within the execution window at a bounded rate |
| Telegram connection lost after possible acceptance | Mark the outcome uncertain, hold the affected send and request resolution |
| Permanent rejection or expired window | Record the reason and execute only approved follow-up actions |
| Read receipt missing | Never trigger a resend |

**Decision before C1.** The general architecture considers retries after uncertain acceptance. Telegram retains the stricter [Stage 1](https://github.com/otherfren/moltbridge/blob/f603ff0/docs/02_stage_1_telegram.md) rule. Define retry safety and proof of acceptance separately for each additional provider.

### C2 · UI and MCP

Coordinate with P2, P4 and P6 through P8 of the executed [UX plan](../docs_archive/consulate/consulate_diplomacy_ux.md). Keep origin and check status visible on each request. Link the work list to the customer relationship and back. Show decision, release, pickup and provider acceptance as separate steps.

| Member task | Proposed MCP tools | Shared engine check |
|---|---|---|
| Inspect machines and bots | `consulate_bridges`, `consulate_bots` | Show permitted metadata and age of last contact |
| Propose pairing or revocation | `consulate_bridge_propose`, `consulate_bridge_revoke` | Show the decision process and consequences |
| Manage customers and invitations | `consulate_customers`, `consulate_invite`, `consulate_customer_block` | Check destination, generation, permissions and work in progress |
| Review an action proposal | `consulate_action_propose` | Submit the exact version shown in the window for a vote |
| Trace delivery | `consulate_deliveries`, `consulate_delivery_read` | Show parts, timestamp, reason and responsible party |

- [ ] Use the same engine commands and validation in the window and member MCP. Apply existing restrictions on unchecked content to customer search, previews and receipts.
- [ ] Separate machine reports from member decisions. Justify internal commands in the existing MCP coverage check. A member must never submit a provider receipt as a bridge.
- [ ] For an uncertain Telegram send, identify the responsible bridge and need for resolution. The existing local `resolve` decision remains authoritative until both projects agree on a replacement.
- [ ] Run headless GUI tests and MCP tests against the same synthetic data. Compare rejection, insufficient rights and stale proposals on both surfaces.

### C3 · Migrate an existing bot

1. **Back up the current state.** Record bot identity, outstanding work, uncertain parts, blocks, invitations and the last confirmed Telegram offset. Verify the backup offline.
2. **Map relationships.** The DAO confirms the destination relationships. Report conflicts. Initially let open invitations expire or replace them explicitly. Old API requests retain their original key binding.
3. **Drain pending work.** Pause new intake and complete outstanding work under the previous key. Halt the switch for any unresolved part. Monitor Telegram's retention window.
4. **Switch.** Stop the previous poller, check the mapping and offset and activate paired operation once. Prevent concurrent operation.
5. **Verify.** Use a test customer to check the send, reply and receipt. Compare counters. Revoke old access only after completing the agreed rollback procedure.

**Rollback.** Before new intake or external actions, stop the new instance and verify the previous state before restarting it. Otherwise reconcile events, offsets and receipts first. Keep both senders stopped while the state is unclear. A backup alone cannot establish current delivery state.

**Acceptance C.** Interrupt and resume migration at each step boundary. Simulate an uncertain second part of a three-part reply. Part one stays confirmed and part three waits. A concurrent ordinary API client keeps its own limits, results and confirmations.

## 5. Release D · Controlled takeover

Review a separate design for failures, quorum rules and Vault releases before implementation. The existing member vote alone cannot establish exclusive operating authority.

### D1 · Time-limited authority per bot

- [ ] The DAO approves eligible machines and rules. A technical quorum grants time-limited authority to exactly one bridge. Specify issuance, renewal, revocation and restart separately.
- [ ] Decide how to persist grants, ensure intersecting quorums, handle membership changes and clock uncertainty, leave an expiry margin and reject stale grants.
- [ ] Verify authority before every active fetch and send. After expiry, stop consuming Telegram updates. Recent contact alone grants no authority.

### D2 · Replication and relay

- [ ] Start with a shared Consulate endpoint. For disjoint endpoints, relay encrypted packets over the existing network with size limits, expiry and backpressure. Exclude packets from the chain and backups.
- [ ] Count only confirmed durable copies. The source remains responsible until the destination acknowledges storage. Aim for three copies including the original, with a proposed minimum of one. Show the residual risk of data loss with a single copy.
- [ ] Reconcile inbound state, confirmed offsets and unresolved attempts. The Consulate retains the authoritative action list. Reject late replicas from a blocked generation.

### D3 · Vault access for machines

- [ ] Decide per operation whether Vault performs the authorized operation or grants time-limited access to a value for the active machine. Preserve existing personal deposits and reader rights.
- [ ] Agree on policy, release quorum, proof of current authority, failure behavior, audit and recovery before rollout. Give the standby no usable credentials.
- [ ] Specify how to handle previously issued credentials that remain valid at the provider. If the former machine could still send, block automatic takeover until revocation or required rotation is verified.

**Acceptance D.** Separately simulate a partition during renewal, return of the previous machine, restart of a quorum participant, a full relay, loss of the Vault quorum and a crash immediately after provider acceptance. Each run records the active machine, last valid grant, copy count and outcome per action. Keep sending suspended while authority is unclear.

## 6. Release E · Providers and operations

- [ ] Test Telegram and Matrix against shared examples. Then document tenant, channel, thread, destination binding, limits and retry behavior for Teams, Discord and email.
- [ ] Intersect approved features with those supported by every authorized bridge. Never silently change an approved action when versions differ.
- [ ] Before adding attachments and interactive actions, decide size limits, presentation before voting, checks, retention and deletion.
- [ ] Keep up to three local status snapshots per bridge on each node. Show source, age, reachability, backlog, replication state and error category. The fourth snapshot replaces the oldest. Exclude customer content and host details.
- [ ] Load-test ordinary and paired clients concurrently. Measure waiting times, storage and progress of small queues. Platform packaging and messenger libraries stay in MoltBridge.

## 7. Implementation order in this repository

| Package | Starting points in the code | Evidence required for completion |
|---|---|---|
| A1 | `molt-core/src/consulate/client.rs`, `molt-engine/src/check`, `molt-mcp/src/external` | Local report matches actual visibility |
| B1–B2 | `molt-core/src/consulate.rs`, `molt-engine/src/chain/consulate.rs`, `molt-storage` | Load old data, pair once, enforce revocation |
| B3–B4 | `molt-engine/src/consulate`, `molt-engine/src/ext_store`, `molt-mcp/src/external` | Two endpoints, concurrent redemption and fair limits |
| C1–C3 | `molt-engine`, `molt-mcp/src/consulate.rs`, `molt-ui`, `molt-ui-window` | Shared commands, partial delivery, migration and rollback |
| D1–D3 | `molt-engine`, `molt-storage`, `molt-net`, `molt-vault` | Failure matrix and verified operating authorization |
| E | Provider-independent contracts and integration tests in both projects | Second messenger and load report |

All code paths in this table are relative to `crates/`. Before starting each package, review the current specification and existing implementations. For new mechanisms, assess libraries and reference implementations, maintenance, licensing and dependencies. Record the decision before implementation.

### First joint decisions

1. What can one node guarantee about its text checks, and how can the operator verify other nodes?
2. Which minimum versions must participating nodes support before the DAO enables new decisions?
3. Which identities and expiry dates belong in permanent decisions and which belong only in temporary storage?
4. How can invitation redemption remain unique across disconnected endpoints, and how long must duplicates remain detectable after restore?
5. Which providers actually allow safe automatic takeover after revocation?

**First implementation step.** Agree on A1 replies and errors. Write a failing contract test in MoltRepublic and the corresponding test in MoltBridge before adding the route. Record both tested revisions, skipped scenarios and remaining limits for each release. After partial delivery, archive the executed plan per project convention and keep only outstanding items in `docs/`.
