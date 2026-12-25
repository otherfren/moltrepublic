# Bots, customers and delivery: design for releases B and C

**Status: DESIGN, 2026-12-25, for v0.2.2. Not built.** Fills sections 3 and 4 of
[the integration plan](15_consulate_bridge_integration.md); where the two differ, this one holds.
Decided by the owner: invitations and blocks need a vote, one member may hold a customer at once;
API clients stay as they are; members see everything the messenger tells about a customer; an
uncertain Telegram send is never repeated by itself.

## Ideas reused instead of built

| Need | Taken from |
|---|---|
| Access, renewal, revocation, overlap | API keys: secret shown once on the proposer's seat, `not_synced` rule. **A bridge is an API key a bot names.** No pairing handshake |
| One winner for an invitation redeemed twice | the chain: one block per admission, the second is void |
| Admission without a vote per customer | recovery auto-approval: seats sign by themselves what an earlier vote allowed and they can check |
| Content, retention, catch-up, fair order, pre-check | the external store and its gate |
| Mixed builds | an optional feature with a capability of every seat |

**Machine key.** Every door sees the API key, so it proves access, not who reported. The bridge makes an
Ed25519 key of its own that never leaves it; `molt-bridge identity` prints the public half, the vote on the bot
names it. Redemptions, events, contacts and outcomes carry its signature. No member and no door can make one up.

## On the chain

New feature `consulate-bots`, voted like `consulate`, refused until every seat declares
`molt-consulate-bots-v1`. The new operations count only while it is enabled; a chain without it folds
and hashes as today. No existing layout changes. It needs `consulate`; a restore checks the capability like the
others.

| Operation | Fields | Rule |
|---|---|---|
| `bot_set` | bot (16 hex), rev, provider, account, name, state `on`, `paused`, `ended`, bridge (key id and machine public key, or empty), commitment to the bot's context secret | At most one bridge per bot, so a change of the machine is one vote. The record keeps the last 16 machine keys with the revision they ended at: reports made before are still verified, new ones refused. `ended` is final. A key named by a bot serves only the bridge calls |
| `invite_set` | invite (16 hex), bot, SHA-256 of a 256-bit code, until, second vote yes/no, limits | One use. `invite_end` revokes it |
| `customer_set` | customer (16 hex), rev, gen, bot, context id, state `active`, `blocked`, limits, invite or import | One customer per bot and context id for good, so a block cannot be passed by a second invitation; one admission per invite. A block raises `gen`. A vote on it ends every hold of an older `rev` |
| `import_set` | import, bot, digest of the list, count | For migration: admits exactly the listed contexts |
| `reply` | customer, gen, version, `closes`: up to 32 events, each with its content digest, until (at most 30 days), `after`: an earlier delivery it knows of | Void if the generation is over or one of the events has an end. Seats sign none for an event they hold as closed, as with answers today |

The context id is `HMAC-SHA-256(context secret of the bot, provider ‖ account ‖ chat id)`, length-prefixed. The secret, 32
random bytes, is drawn by the proposer and lives in the external store as long as the bot; without it an id could be
found by trying all Telegram ids. Telegram ids, names, codes and texts are never on the chain. Caps: 16 bots, 64 open
invites, 1,024 customers, 512 replies kept.

## In the external store (deletable)

| Record | Signed by | Holds |
|---|---|---|
| `bot_secret` | member | the context secret, matching the commitment |
| `contact` | machine key | customer, gen, context, name, username as the messenger gives them; newest wins; members' description beside it is a member's record |
| `redemption` | machine key | operation id, invite, code, context |
| `event` | machine key | one message or edit of a customer; takes the place of a request in lists, votes, pre-check, retention |
| `outcome` | machine key | action, attempt, see Delivery |
| `hold` | member | customer, gen, rev of the customer, begin, end, state; a member's "off" is final |

- **Event id** = `SHA-256(tag, bot, context id, gen, provider event id)`: the same at every door and after a
  change of the machine. An edit is an event of its own that names the first.
- **Two contents under one id:** both are kept, the event reads `conflict` and takes no vote until a member picks
  one; votes bind the digest. The bridge gets `conflict` as its result.
- `contact` stays while the customer is active and one retention period after; the rest follows the
  request it belongs to.

## Admission

1. The bridge sends a redemption. The door stores and distributes it and answers `pending`.
2. A seat drafts `customer_set`. Bot, limits and invite follow from the invite, customer id and context id from
   the redemption, `gen` and `rev` from what the chain holds: **there is exactly one admissible operation**, and seats sign
   by themselves only that, if the invite is applied, neither used nor ended, not past `until` on their clock, the code
   fits, the machine key is the bot's and the bot is on. With "second vote" members vote on it instead.
   m seats have to be online.
3. The first block wins. Winner and loser read `pending` until that block is released by the rule for answers
   (final, or stood 10 minutes without an open fork); only then `admitted` or `refused` with its reason.
4. Repeating the redemption with the same operation id gives the present state: `pending`, `admitted`, `used`,
   `ended`, `expired`, `wrong_code`, `blocked`. Kept for 30 days.

A code tried in vain counts against the bridge's limits. The bridge shows nothing to the customer.

## Hold and block

- **Hold:** any member, at once, for the whole DAO as far as the seats hear of it: doors refuse new
  events with `held`, nothing is handed out for sending. The record names begin and end, 3 days at most, so a seat that
  hears of it late knows it is over. It ends then, by the member who set it, or by a vote. A member holds one
  revision of a customer once, and the record stays as long as that revision, so a lasting stop needs the vote.
- **Block:** a vote. It closes the open requests, cancels what was not handed out and ends the generation. Coming back is a
  new vote and a new generation. What the messenger already took cannot be recalled.

## Calls of a bridge

On the present listener, loopback only, with the bridge's key. Ordinary keys get `403` here, a bridge key gets it at
`/v1/requests`.

| Call | |
|---|---|
| `GET /v1/bridge/bots` | its bots with state, limits, protocol versions |
| `GET /v1/bridge/customers?after=` | customers of its bots: context, gen, state, hold; pages in chain order, a full list after a gap |
| `POST /v1/bridge/redemptions` | operation id, bot, code, context, names |
| `POST /v1/bridge/events` | up to 32 events; a result for each: `stored`, `duplicate`, `conflict`, `limit` with a delay, `held`, `unknown_customer`, `stale_generation` |
| `GET /v1/bridge/actions?bot=` | released replies not at their end, each with what was reported on it; reading changes nothing |
| `POST /v1/bridge/receipts` | the reports of "Delivery"; a repeat is accepted, a contradiction kept and shown |

`capabilities.bridge_protocols` names the versions; a version neither knows ends the call, not a guess. Limits count per customer
(open, per minute, per hour, size), a bound per bot keeps one bot from taking the store, and API clients keep
their share in the fair order: customers take turns like keys.

## Delivery

- A reply is released by the same rule as an answer. The bridge cuts it into parts as today.
- **Reports, in this order:** `begun` (number and digests of the parts, fixed for good), then per part `accepted`,
  `refused` for good or `uncertain`. A temporary refusal is no report, only a last error in the bot's state.
- **Before the messenger is called** the bridge has the attempt on its disk; an attempt without an outcome after a
  restart is `uncertain`. Before each part it reads state, generation, hold and `until` again.
- `accepted` of all parts ends it. `uncertain` stops it: members see which part, the operator resolves
  at the bridge as today, and the result comes as an outcome. A later `accepted` closes an uncertain one; nothing
  undoes `accepted`.
- **A displaced reply** keeps its reports. Its events open again as "already sent to the customer", and a new reply
  counts only if it names that delivery in `after`; the vote card shows what went out.
- `until` past, a block or a refusal ends it with its reason; the text stays for the retention period.
- Files follow [the file plan](16_external_files.md).

## Members: window and MCP

Same commands for both; machine reports (`redemption`, `event`, `outcome`, `contact`) are only on the external door
and listed as such in the co-equality test.

| | |
|---|---|
| Bots | list with machine, state, last contact; propose bot, machine, pause, end; the invitation link shown once |
| Customers | list with search, load, open requests, last message; description; hold, block, back in; history |
| Requests | as today, plus the customer; one reply may close several of one customer; later arrivals are never included |
| Delivery | decided, released, handed out, accepted per part, uncertain, with reason |

Names, usernames and edits are outside text: withheld from agents until the check passed.

## Migration of a bot that runs with an API key

1. Back up the bridge. `molt-bridge export` writes the customers (context, names, blocked or not) without texts or codes, and
   from then on admits nobody new; open invitations expire or are replaced.
2. A member proposes bot and import; the vote binds the digest. The seats admit the listed contexts. Meanwhile the old
   way goes on.
3. The bridge drains: intake pauses, open requests of the old key end, an uncertain part stops the switch.
4. It compares its customers with `GET /v1/bridge/customers`: any difference stops the switch, and whoever was blocked
   since the export is named and stays blocked at the bridge until the DAO voted on it.
5. The bot gets its machine by vote; the bridge starts in the new mode with the same Telegram offset. Counters are compared,
   a test customer writes and is answered, then the old key is revoked.

Until step 5 going back means starting the old mode again. After it, events, offset and reports are reconciled first; while
that is unclear neither side sends.

## Not here

Takeover by a second machine (release D) needs its own security design: with Telegram a machine that
lost its authority can still send as long as its bot token is valid. Groups, buttons, reactions.

## Steps

| | |
|---|---|
| B1 | core: feature, operations, fold, checks, byte pins; random folds against a model |
| B2 | store records, retention, order, hold |
| B3 | engine: admission, limits, events, actions, receipts |
| B4 | external calls, shared examples in both repositories |
| B5 | member MCP and pre-check paths |
| C1 | window |
| C2 | bridge side in moltbridge; migration |
| C3 | real nodes with a simulated messenger; access review; Codex rounds |

**Must be red first:** two doors redeem one code; one event at two doors; a machine change between event and
reply; old generation after a block, a return and a restore; block while a part is under way; hold by a member who
is then offline; a bridge key asking for another machine's bot; a chain without the feature hashes byte for byte as in v0.2.1;
a seat on v0.2.1 keeps the feature from being enabled.
