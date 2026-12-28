# Bots, customers and delivery

**Status: CURRENT SPECIFICATION, built 2026-12-27 for v0.2.2, marked work in progress like the
[Consulate](consulate.md) it belongs to.** What is not built is in
[the remainder](../../docs/01_consulate_remainder.md).
It replaces sections 3 and 4 of [the integration plan](bridge_integration_plan.md).
Decided by the owner: invitations and blocks need a vote, one member may hold a customer at once;
API clients stay as they are; members see everything the messenger tells about a customer; an
uncertain Telegram send is never repeated by itself; agents over MCP and the window have the same rights.

## Ideas reused instead of built

| Need | Taken from |
|---|---|
| Access, renewal, revocation, overlap | API keys: secret shown once on the proposer's seat, `not_synced` rule. **A bridge is an API key a bot names.** No pairing handshake |
| One winner for an invitation redeemed twice | the chain: the second admission is void |
| Admission without a vote per customer | recovery auto-approval: seats sign by themselves what an earlier vote allowed and they can check |
| Content, retention, catch-up, fair order, pre-check | the external store and its gate |
| Mixed builds | an optional feature with a capability of every seat |

**Machine key.** Every door sees the API key, so it proves access, not who reported. The bridge makes an
Ed25519 key that never leaves it; `molt-bridge identity` prints the public half as 64 hex digits, the vote on the bot names it.
Redemptions, contacts, events and reports carry its signature; no member and no door can make one up.

## On the chain

New feature `consulate-bots`, needs `consulate`, voted, refused until every seat declares
`molt-consulate-bots-v1`; a restore checks it like the others. A chain without it folds and hashes as today. No existing
layout changes.
Over MCP it goes in the value of `set_features`, in the window in the feature list under Organization; it may be in one
vote with `consulate`. The list names what holds it back (`StatusView.consulate_bots_wait`, a seat that is too old).

| Operation | Fields | Rule |
|---|---|---|
| `bot_set` | bot (16 hex), rev, provider, account, context commitment, name, state `on`, `paused`, `ended`, machine: key id and public key, or none | Provider, account (Telegram: the numeric bot id) and commitment never change. One machine per bot. The record keeps every machine key it had, at most 32 with the present one, and the group when each was replaced. Another machine needs another API key. `ended` is final. A key with open requests or queue entries of its own cannot be named; a named one serves only the bridge calls |
| `invite_set`, `invite_end` | invite (16 hex), bot, SHA-256 of a 256-bit code, until, second vote yes or no, limits | One use per invitation id. A code hash still known is void in another |
| `customer_set` | customer, bot, rev, gen, state `active`, `blocked`, `ended`, limits, invite that let them in last | Rules below. Every set ends the holds of older revs. Leaving `active` ends the generation |
| `import_set`, `import_admit` | import, bot, digest and count of a list; then import, bot, part and its 64 entries with state `active` or `blocked` | For migration to a new bot, for mail contacts and for colleagues; 1,024 customers are 16 blocks, but one vote: seats sign the parts by themselves. A part naming anybody the DAO knows, of whatever bot, is void |
| `reply` | customer, gen, version, `closes` (0 to 32 events, each with its content digest), until (at most 30 days), `after` (deliveries it knows of) | Void if the generation is over or an event has its end, as far as the chain still knows it: the newest closings. A generation not begun is "not now", not "never". For a conflicting event the first valid reply decides which content counts |

- **Context id** = `HMAC-SHA-256(context secret, provider ‖ account ‖ chat id)`, length-prefixed. The secret is 32 random
  bytes, drawn by the proposer, matching the commitment. **Customer id** = the first 16 hex of
  `SHA-256(tag, bot, context id)`. So one chat is one customer for good: a second invitation does not pass a block.
- Admission sets rev 1, gen 1, `active`; for a customer that `ended` the next rev and gen; for a blocked one it is void.
- Telegram ids, names, codes and texts are never on the chain.
- Caps: 16 bots, 64 open invites, 1,024 customers not ended. The newest 256 replies are kept. A new one is neither proposed
  nor signed while it would push out one that has not reached its end, or while 32 of its customer have not.

### As built (`molt-core/src/consulate/bots.rs`, `engine/chain/consulate.rs`)

**New entries in the Consulate's group, no new surface.** The rules cross: a bot names an API key, `off` stops everything,
an event is closed by a `discard` or a reply. One group keeps that one fold over one list. A new surface would leave the
checkpoint layout alone just as well, but would need a fold over two groups, a row in every list of surfaces and a
second gate. The entries are the voted payloads, unchanged, so a cut needs no format of its own. The readers of the
group pick entries by `op` and pass over the new ones. Without the feature no block can carry them: the walk refuses it.

- **What stays:** the bots, of the ended ones the newest 32; open invitations, and of the used and ended ones together the
  newest 64 with id and code hash; each customer's last record, of the ended ones the newest 2,048; an open import and the
  numbers of its parts; the newest 256 replies. With the end of a bot its customers, invitations and imports end.
- **Whoever was dropped comes back as new:** rev 1, gen 1. Event ids of that generation are the same as before, and only the
  stores still know them, within their retention.
- **Entries no member signs:** a used or ended invitation stays as `invite_closed`, a part of an open import as `import_part`,
  and its 64 entries become one `customer_set` each. The first two in a block are refused as unknown operations.
- **Size:** the largest group is about two thirds of what a served cut may carry (`the_largest_group_fits_a_served_cut`); with
  512 replies it would not have fitted. No seat proposes, signs or accepts under the lock a cut that nobody could serve. One it
  has accepted already, or that the lock forces because others may have chosen it, stays: refusing it would hold the height for good.
- **A `machine_left` entry** (bot, machine key, API key) is made by the fold, not voted, each time a bot's machine changes. It stands before the `bot_set` that
  changed it, so what stands behind it was decided later. It goes through a cut as it is and goes with the end of the bot. **Its bound is the 32
  machines:** at most 31 changes in the life of a bot, a further one is refused (`too many machines`); pausing and ending still work.
- **An API key serves one machine of a bot for good,** also after a time without a machine (`another machine had this API key`): whoever ran the machine before
  has the key. The same pair may come back. The members revoke the old key as well.
- **An admission** is a `customer_set` naming another invitation than the record before. Later sets carry the
  invitation on, so a used one is known as used for as long as the customer is.
- **`gen`** rises with each return to `active`. Out of `ended` only an invitation leads back.
- **An import** takes its parts in any order, each once and whole; a part with anybody the DAO knows is void. A new
  import replaces an open one of the bot. The chain cannot compare a part with the digest: seats do before they sign.
- **One bot per messenger account** among those not ended. One key may run several bots.
- **Discarding an event** is the existing `discard` with the event id and the bridge's key. It names no digest, as nothing is
  answered. `approach`, `answer` and `message` for a bridge's key are void.
- **The version id is the reply's id.** `after` holds such ids.
- **Not on the chain, for lack of a clock or a store:** `until`, "second vote", the bot being `on`, a key without open
  requests, the replies that have not reached their end (`next_pushed_out` names the one at risk).
- **A build before this one** cannot open the folder of a DAO with the feature (storage version 11).

`omitted` is one of the 26 words of `OMITTED`: the kinds the messengers' parsers know, `deleted`, and `other`. It may stand beside a text: a caption
whose file could not be brought. `omitted_why` (`too_large`, `gone`, `refused`) says why, only beside `omitted`; it is the bridge's word, signed and in the
digest only where it stands, so an event without it keeps its bytes. Members and agents see both also while the text is withheld. `deleted` is an edit
without content: the customer deleted the message. What they wrote before stays with the DAO, and what was withheld of it stays withheld.

Accounts, chat ids and event ids have one spelling, as another would be another context, and the shape check holds `edits` against the provider event id:

| Provider | Account | Chat id | Event id |
|---|---|---|---|
| `telegram` | numeric bot id | plain decimal | `m:<message>`, `e:<message>:<date>:<update>`, 32 bits each |
| `teams` | `<tenant id>/<app id>`, lowercase GUIDs | `<tenant id>/<user object id>` | `m:<message>`, `e:<message>:<time in ms>`, 64 bits each |
| `email` | one mail address: printable ASCII, lowercase, one `@`, at most 254 bytes | the same | `m:<64 hex>`, a hash of the mail; no edits |

Of any other provider they are printable ASCII of at most 256 bytes.

What the bridge derives and signs: `molt-core/src/consulate/bridge.rs`, vectors in
`crates/molt-core/tests/bridge_vectors_v1.json`; the export's digest: `consulate/export.rs`.

## In the external store (deletable)

| Record | Signed by | Holds | Kept |
|---|---|---|---|
| `secret` | member | the context secret | as long as the bot, then one retention period |
| `contact` | machine key | customer, context, name, username, `home` (the organisation, only where the messenger proves it), reachable yes or no; newest wins | while `active` or `blocked`, then one retention period |
| `note` | member | description of a customer | with the contact |
| `redemption` | machine key | operation id, invite, code, context, the generation it asks for | 30 days |
| `event` | machine key | a message or edit; stands where a request stands: lists, votes, pre-check | as a request |
| `report` | machine key | see Delivery | with the reply, whose period begins at its end |
| `hold` | member | customer, rev, begin, end, state; "off" is final | as long as that rev |
| `memory` | member | the id of the list of what this seat named, and a number; highest number wins | as long as the store |

- **Event id** = `SHA-256(tag, bot, context id, gen, provider event id)`, the same at every door and after a change of the
  machine. Telegram: `m:<message id>`, `e:<message id>:<edit date>:<update id>`. **An event says only what the
  messenger says**, so every machine builds the same bytes: `edits` always names `m:<message id>`, `reply_to` that or the messenger's
  reference of a bot message, known to the bridge or not. The DAO finds the part by its `accepted` report and shows an
  unknown target as "not known here". What is left out has a fixed word; a file without a name gets one from the message id.
- **An event is closed once, within bounds, as with answers today.** The chain knows the closings of the newest 256 replies
  and 128 other decisions. Beyond that no seat signs anything for an event its store holds as closed or holds no longer.
- **Newest contact:** its time must rise. The door refuses one more than 10 minutes ahead and answers an outdated one with the
  stored time. Repeated reports are compared without their time, the first stays.
- **Two contents under one id** are both kept; the event reads `conflict` until a reply names one by its digest or a discard closes it.
- Seats accept a record by any machine key the bot had. A **door** takes events, contacts and redemptions only from the present one,
  and reports also from an earlier one if that machine had begun the action or told of a part of it.
- **On a reply decided after the block that replaced it a former machine says nothing,** at the door and from a peer. While either block may still
  go, such a report is put aside.
- **The context id is what keeps a digest on the chain from telling a text.** Whoever once had a customer's context id (a member, the machine, whoever got at
  their stores) can test guesses of that customer's texts against the digests in the chain, also after the store deleted them.

### As built (`molt-core/src/ext_store/bots.rs`, `engine/ext_store/bots.rs`)

- **A book of its own beside the Consulate's and Diplomacy's**, with its own files, summaries and room. So a bot takes no
  room from the API clients, and no list of requests has to pass over these records. The books take turns frame by frame.
- **What a seat shows, signs, keeps and drops follows from its records and the chain,** never from the order they came in
  (`tests/bots/order.rs`: random records, blocks, side branches and restarts, delivered to three seats differently).
- **What the chain does not vouch for now** (a machine, customer, invitation or `off` of a branch that went) is put aside: unseen,
  not offered to peers, back with the block, gone after a retention period. What it never will vouch for goes at once.
  **Its bound** is the one of everything else: it stays on the account it came in on, and one bot's account is at most half of
  the store (12,000 roots, 512 MiB of records, 24 MiB of index). It needs a block that was once signed and applied here. What
  no block ever vouched for is not stored but waits in memory: 64 records, 4 MiB, 5 minutes.
- **Of a closing the seat keeps the evidence:** which proposal, and until when its reply may begin. It counts while its block
  stands or lies below the last cut, also when the chain's group has long dropped the reply.
- **What a bridge brings in is charged to its bot**, by the rule that holds between seats: none has more than it leaves free.
  Per customer a seat follows a peer up to twice the limit of open events.
- **Two records more than the table:** `reply`, the text of a reply (its id is the version id), and the `intake` and `mark` a
  request has too. An event needs an intake: `off` goes by its epoch.
- **An event** closes by a reply, a `discard`, `off`, or the end of its generation. A displaced block opens it again; once the
  block is final nothing does, as somebody new may later count from generation 1 again. It stays as long as the reply that closed it; if that
  text never came here, until the reply's `until` and a retention period more. `off` closes it only if every intake is from before.
- **A reply's text** names the events it answers, so the link to them outlives a displaced block, as long as the record does.
- **A reply** ends with its delivery: a result for every part declared in `begun`, a reported end, or `until` past with nothing
  begun. A result for an undeclared part does not count. A refusal settles a doubt, `accepted` wins over everything; an end over
  a doubtful part ends the delivery, the part still reads uncertain. Once begun, only its end or the end of its bot closes it,
  even where `begun` is heard after the block or after the reply was deleted. A draft without a card is deleted after a day.
- **Up to 4 contents** are kept under one event id, and 4 reports that contradict each other on one step: the one the chain names,
  or a report of the present machine, then the lowest digests. A report the mark of a seat of the roster names is never pushed out.
- **A contact** from more than a day ahead is refused by every seat, else it would stay for good. The door's bound is 10 minutes.
- **A note** is one per member, 4 KiB. **A redemption** is kept only if its code is the invitation's.
- **A context secret** is taken as soon as a card names its commitment, so the members can hold it before they vote.
  Several may be kept; the one the applied bot names holds. It goes a retention period after the bot, as contacts are checked with it.
- **A hold** of an older rev goes once the newer record is final. Of two by one member the earlier counts.
- **A deleted contact** leaves a tombstone, or a peer would bring it back; it is lifted when the customer returns.
- **Not signed,** by the store and the chain of now: a reply or `discard` on an event that is closed, deleted, not here or of an
  earlier generation; a `discard` with a key that does not run the event's bot; a reply whose text is not here or names other
  events; a reply that does not name this seat's present list, or the present lists of fewer than a majority as this seat knows them (`waiting for the other members' data`); one that leaves out of `after` an earlier reply to the same event that had begun; one that would push out a reply before
  its end, or the 33rd of a customer. A reply more than a retention period past its `until` counts as ended there.

## Admission

1. The bridge sends a redemption; the door stores, distributes and answers `pending`.
2. A seat drafts the admission. **There is exactly one admissible operation**: everything in it follows from invite, redemption and
   chain. **A redemption asks for one generation** (`gen`: 1 for a chat the DAO does not know, else the last plus 1), so one left over
   from before an end brings nobody back. Seats sign by themselves only that, if the invite is applied, unused, not ended and not past `until` on their
   clock, the code and the machine key fit and the bot is on. With "second vote" members vote. m seats have to be online.
3. The block counts as released by the rule for answers: final, or stood 10 minutes without an open fork. Until then the customer
   is in no list, its events are not taken and every redemption concerned reads `pending`.

One list of states, for the first call and every repeat with the same operation id: `pending`, then `admitted`, `used`, `ended`,
`expired`, `wrong_code`, `blocked`, `declined`. A wrong `gen` is refused as `wrong_gen` with the number to use next: nothing is stored,
no invitation used up, and it counts as a call, not as a wrong code. Two contents under one operation id read `op_reused`, let nobody in and
are both kept for the members. The bridge gets the hashes of open invitations and drops other codes
itself. Of a person whose code fits it keeps up to 10 messages or 64 KiB while `pending`: submitted on admission, deleted
otherwise. It shows nothing to the customer.

## Hold, block, end

- **Hold:** any member, at once, as far as the seats hear of it: doors answer `held`, nothing is begun. At most 3
  days, begin and end stand in the record. It ends then, by the member who set it, or with the next `customer_set`. One per member and
  rev, so a lasting stop needs the vote.
- **Block:** a vote. Closes the open events, cancels what was not begun, ends the generation. Coming back is a vote and a new
  generation. What the messenger took cannot be recalled.
- **End:** a vote; the same, and the contact goes after the retention period. A new invitation lets the person in again.

## Calls of a bridge

Present listener, loopback only, the bridge's API key. An ordinary key gets `403` here, a bridge key at `/v1/requests`.

| Call | |
|---|---|
| `GET /v1/bridge/bots` | the republic id, as everything the machine key signs contains it; the call budgets; its bots: state, account, machine key, context secret, hashes of open invitations |
| `GET /v1/bridge/customers?bot=&after=` | `{"customers", "next"}`: released customers: id, context id, the chat id from the stored contact, else, for mail, from a list that names them, or `null`, `generation`, state, hold; the ended ones too that the chain still knows; pages, a full list after a gap |
| `POST /v1/bridge/contacts` | names, "left the bot", the bot's own username for invitation links |
| `POST /v1/bridge/redemptions` | see Admission |
| `POST /v1/bridge/events` | `{"events"}`, up to 32; `{"results"}`, one each in their order: `stored`, `duplicate`, `conflict`, `limit` with a delay, `held`, `paused`, `unknown_customer`, `stale_generation`, `file_missing`, `after_earlier` (an earlier one of this customer was not stored) |
| `GET /v1/bridge/actions?bot=&after=` | `{"actions", "next"}`: released replies before their end, by customer and sequence, each with its `stop` and, in `answers`, the messenger's ids of the messages it closes, without texts, at most 100 a page |
| `GET /v1/bridge/actions/{id}` | one with text, every report, and state, generation, hold and `until` of now; the call before each part, on a poll budget of its own |
| `GET /v1/bridge/actions/{id}/files/{sha256}` | a file of a released reply; uploads for events by `POST /v1/files`. Each file is a part in `begun` |
| `POST /v1/bridge/receipts` | the reports; a repeat is accepted, a contradiction kept and shown |

`capabilities.bridge_protocols` names the versions; without a common one the call ends. Limits count per customer (open, per
minute, per hour, size). Without one of their own the DAO's hold, for the size the one of the bot's key
(`limits_of_key`, which the capabilities and `POST /v1/files` go by too); a text has at most 65,536 bytes whatever is voted. A bound per bot keeps one bot from filling the store. Customers take turns like keys, API
clients keep their share.

## Delivery

- A reply is released by the rule for answers. Replies of one customer go out in the order of their blocks; one that is
  `uncertain` holds the later ones.
- **Reports:** `begun` with number and digests of the parts, fixed for good; per part `accepted`, `refused` or `uncertain`; at the
  end `done`, or `cancelled`, `expired`, `customer_left`. Without a stored `begun` nothing is sent, and a
  part only once the DAO stored a result for every part before it. So after the loss of a machine at most one part is in
  doubt: the first without a result.
- **Before the messenger is called** the attempt is on the bridge's disk, and so is a refusal that is only temporary. An attempt
  without any result after a restart is `uncertain`.
- `uncertain` stops it. The operator resolves it at the bot's present bridge, also for parts an earlier machine began; a
  restored or new bridge takes every part's state from the action. A late `accepted` wins over `uncertain` and `expired`; nothing
  undoes `accepted`.
- `until` past and nothing begun: every seat shows it as expired without the bridge.
- **A displaced reply** not begun leaves its events open as before. Begun, it keeps its reports, its events read "already
  sent" or "perhaps sent", and seats sign a new reply only if `after` names it; the card shows what went out.

### As built (`engine/ext_store/bots/{release,admit,door,deliver,desk}.rs`, answers in `molt-core/src/consulate/door.rs`)

All on the engine's `State`; `key` is an API key whose secret was checked, signed bodies come as `ByMachine<_>`:

| Call | Function |
|---|---|
| `GET /v1/bridge/bots` | `bridge_bots(key)` |
| `GET /v1/bridge/customers` | `bridge_customers(key, bot, after)`, by id, 100 a page |
| `POST /v1/bridge/contacts` | `bridge_contact(key, contact)` |
| `POST /v1/bridge/redemptions` | `bridge_redeem(key, redemption)` |
| `POST /v1/bridge/events` | `bridge_events(key, events)` |
| `GET /v1/bridge/actions`, `/{id}` | `bridge_actions(key, bot, after)`, `bridge_action(key, id)` |
| `POST /v1/bridge/receipts` | `bridge_report(key, report)` |

An import by a list a member typed begins with `consulate_customers_add`, one by a bridge's exported file with `consulate_customers_import`.
The simulated bridge of the tests: `tests/bots/bridge.rs`; its calls stand together at the end of the file.

- **The JSON** of every call, answer and refusal with its status: `crates/molt-core/tests/bridge_calls_v1.json`, the same file in both
  repositories, made from `BridgeAnswer::body` and `BridgeRefusal::body`. The signature is in the body, no header is signed. `GET .../bots`
  names the budgets. `next` of a list is the `after` of the page that follows, `null` on the last. Counted: a look at one action and a receipt count under `checks_per_min`, the rest under the key's `polls_per_min`.
- **The listener** (`crates/molt-mcp/src/external/bridge.rs`) knows the paths and body sizes, the engine everything else. A bridge's key opens
  these calls, `POST /v1/files` and `capabilities`, whose `bridge_protocols` names `molt-bridge-v1`; any other reads `forbidden`. While the DAO rests the calls are answered too, uploads are not.
- **Files:** an upload names no bot, so it counts against its API key, and the event that names it takes it over for the machine that
  signed it, whichever bot of the key that machine runs. Where the key's bots have several machines it stays with the key too, until its hour is over. The bytes stay where the upload put them: in this book a file's name on disk does not depend on who pays, each machine that names it pays for its own claim, and it goes with the last one. An event is taken in once its files are here whole and every seat's build reads files, else `file_missing`; no seat signs a reply
  before it has the files of both. `GET .../files/{sha256}` gives a reply's file while the action has no `stop`; one under way goes on while seats are waited for. A key has `polls_per_min` files a minute beside its calls.
- **Members** see a begun reply without its majority in `read_actions` as `waiting_for_seats {reply, have, need, since, why_here?}`. It wakes nobody.
- **The pre-check** covers customers' messages, files and names ([Consulate](consulate.md), "Pre-check").
- **Members' files:** `external_file_add` with store `bots` takes one in for a `customer`, whose bot pays for it, and
  `consulate_reply` names it in `files`, with or without a text; an action of files alone has `text` null and no `stop`. The parts of `begun` are the text's first, then one per file in the order of `files`, with its `sha256`.
  A messenger that sends a reply as one message names one part for all of it, files included, with the digest `whole_part` of the shared vectors.
  What the bridge or the messenger cannot send it reports as `refused` for that part with a reason, then `done`; the members read the reason in `results`. `external_file_save` writes one of a message or a reply to disk (`id`: the event or the reply).
- **The door answers only** while this seat is up to date and compared its bots' store since it started, was away, or had no fresh head of enough others for 30 s, with as many seats as
  the rule for `not_synced` asks for: what the disk says of being synced is not enough. Until then it asks for the others' lists once a minute, so with others online its doors open within minutes. The same for admissions, drafted or signed. A call refused as a whole has a code
  (`BridgeRefusal`); one event of another bridge or with a wrong field refuses all of the call.
- **An event** is told first whether it is here already. Then: customer, generation, bot, hold, size, files, limits. After `limit`,
  `held`, `paused` or `file_missing` the later ones of that customer read `after_earlier`; after `too_large` they do not, as it never passes.
- **The ten minutes** are counted per block of a reply, of a closed invitation and of one that began a customer's generation, saved with the store, and stand still
  while the release of answers does. What the DAO did to a customer after that, a block too, holds at once.
- **The chat id** goes only to a key that runs the bot, in `bridge_customers`, and into no log: a bridge that lost its store could not
  deliver otherwise, as a context id cannot be turned back.
- **Admission:** the door that took the redemption drafts at once, every other seat a minute later than the one before it, in
  an order each redemption gives anew. No seat drafts while half of its open cards are used. With a second vote the draft carries no signature, not
  even its author's. A card voted down is not drafted again. An admission that asks nobody wakes nobody.
- **An admission needs the word of the machine that runs the bot now.** The store keeps an earlier one's too; the present one repeats it.
- **An invitation past its time may read open again** after a clock was set right. Nobody stores that it was past.
- **A redemption is stored only while `pending`**, and only if nothing but its own admission is waited for: while another admission of the
  person or the end of the invitation waits for its ten minutes it reads `pending` and is not kept, so it undoes no later end.
  Whoever is a customer already reads `admitted` with their `generation` and uses up no invitation.
- **Known limit:** an old redemption could count again once the chain forgot the ended customer. That takes 2,048 other customers ended within
  its 30 days.
- **Two accounts with one code:** once a seat has the redemptions of both it signs neither by itself, and the members decide.
- **Known limit:** two such redemptions, or one operation id with two bodies, at two doors at once can let in one of them before the seats hear of the other,
  or with two bodies both. Only a faulty or dishonest machine of the bot signs that, and the DAO trusts it for admissions anyway.
- **Before each part the bridge asks for the action.** A block, hold, pause or a displaced reply stops it between two parts too; what
  was sent can always be reported.
- **`machine` in an action is the bot's present machine key,** as the chain names it at that moment, `null` where it has none. A bridge that sees
  another key than its own there sends no part and begins nothing.
- **`next` is empty while any part is in doubt,** also one the same machine reported so: nothing goes on before its operator settled it.
  A part reads `uncertain` too where the seats never agree on the result before it. It need not have left; only a person can tell.
- **Reports:** every part before must have some result, for `done` a firm one. A reply has at most 63 parts, as many as a mark can name;
  a `begun` with more is malformed. The longest text, 64 KiB, makes 16 full Telegram messages. An earlier machine reports only what it
  began or went on with, under whatever key.
- **Which result holds follows from the contents,** in whatever order they come: `accepted` over everything, a refusal over a doubt.
- **What a former machine tells counts only where a majority of the seats names it.** From the block that replaces it on a seat names no `begun` and no result
  of its anew, except one a majority names already; what was named before stays. A `begun` without a majority was no leave to send: it is
  left out, and the present machine begins. A result without one is a doubt on its part, never the end of the delivery; on a reply that did not begin the
  whole reply reads `uncertain`. Without a place in the group (a draft nobody decided, a block that went) its report counts only if a majority names
  that or its `begun`.
- **A delivery another machine went on with:** the first part without a result reads `uncertain`, `next` is empty and no text is handed out, until the
  present machine reports what its operator found. The earlier one's late report is kept and leaves the doubt. Who may have sent it follows from what comes before
  it, as a majority names it: the machine that told that, `begun` or the result of the part before. If it is the present one, nothing is in doubt.
- **An end told by a former machine** (`done`, `cancelled`, `customer_left`) ends no reply, whoever began it. Where the `begun` a majority names is the present
  machine's, it changes nothing. Else, unless every part has its result, the reply is `uncertain`: `next` is null, nothing is sent, `begun` is refused. The
  members read `said_ended` with the end it told. The present machine's operator ends it, or `until` does if it never began. Its `expired` never counts.
- **Known limit:** whoever has a former machine's key and one seat can bring in a result or an end on a reply decided before the machine was
  replaced: a part, or a reply not begun yet, is in doubt until a person settles it or `until` passes. Nothing is closed or sent by that. Events and contacts a former machine signs still come in
  through one seat's `intake`.
- **A new machine leaves the context secret as it is:** whoever ran the bot before can still compute the ids of its customers.
- **One machine is one writer,** and fixes the parts on its disk before `begun`. Of two `begun` for one reply the one a majority names counts, see below.
- **`until` limits the beginning alone, by the time in the report.** A `begun` from before `until` of a released reply is stored however late a
  door hears of it, also after a block, hold or pause; one from after it, or once a later reply has begun, reads `stopped: ended`, one more than 10 minutes ahead `ahead`. Results
  after a stored `begun` count whatever their time.
- **A stop hinders sending, never the storing of what is told.** Every answer to a report names the `stop` of now beside its result, so a bridge
  that stored `begun` and has not sent yet does not begin. One order stays: `begun` waits (`stopped: earlier`) while an earlier reply of the
  customer is open here, as its beginning would end that one; the bridge tells of the earlier one first.
- **What is a duplicate or a contradiction**, which replies come before one and which messages it answers is judged among the records
  the chain vouches for now.
- **Once a later reply has begun, an earlier one of that customer never does:** it is expired by the records, whatever the clock says.
- **A reply** is signed only while its `until` is ahead, by at most 30 days.
- **An import's list** is a record of its own (`list`, in pieces of 64 KiB, signed by the member who gave it). Seats sign the import and each part only
  against it. It goes a day after no import and no card names it: a displaced block may need it again. The list of an `email` bot stays also while it names a
  customer who has not ended and of whom the bridge has not told, as nobody else could tell the address. So does that of a `teams` bot
  from v0.2.5 on: the customers' list shows its name (`listed_name`) until they write.
- **A list is read once** and what came of it kept while its pieces are the same, also that it is none. For the customers' addresses only lists of `email` bots
  are read, for their names those of `teams` bots too. One seat has room for 4 MiB and 1,024 lists for one bot at its own door, and twice that at the others; a list an import or an open card names does
  not count and always has room (the general bounds of the store stay). One refused for want of room is asked for again once it is named; until it is here the seat does not sign (`content awaited`).
- **The card says who comes in**, how many and to which bot, who of them blocked and whom the DAO knows already. A mail list shows its addresses, any other
  its `people` by name, of a `teams` bot with the user object id beside it. A name is the word of the list's author or of the customer: no proof.
  Names a bridge exported are `withheld` from a seat's key while the check is on; a Teams list is a member's own words. No Telegram chat id is shown.
- **A context of another organisation** than the bot's makes a `teams` list wrong as a whole; the line is named.
- **A list for a `teams` bot is read from v0.2.3 on.** An older seat passes it on and does not sign (`content awaited`), so the vote and each part need m
  seats that read it. It follows the blocks and reads such lists after its update. `too_old_for_lists` names the seats that declared an older build.
- **An import is one vote.** It binds the list by its digest, so its parts hold nothing new: seats draft and sign them by themselves, one missing part at a time,
  and no member is asked or woken for it. The seat that gave the list drafts at once, the others by turns, counted from when the part was due here.
  Of two cards on the same part every seat signs the one with the lowest number. A part voted down is not drafted again.
- **No seat signs an import** that names somebody the DAO has, ended ones included (its part would be void), or while another of the bot can still let
  somebody in (`vote still open`): it would replace that one. One with nothing left that may come in holds up nobody; one whose list never came does so for a day.
- **A new machine key** is not signed for a bot while a client works with it.
- **The list for the members** (`read_actions`) has each customer's events in the messenger's order and the customers by turns.
- **Cards** on a reply, an event or an admission close with what they are about, and open again when that end was displaced.

### A part leaves only after what a majority knows

**Why.** If `begun` counted once the door's own seat has it and bridge and door were lost together right then, a newly named machine would find
nothing begun and send the same part again.

**Rule.** Before a part leaves, more than half of the seats, `floor(n/2) + 1` with the door, hold on disk what comes before it:
`begun` before the first part, the result of the part before (`accepted` or `refused`) before each further one. Two majorities share a seat, so what
one bridge got leave for, the other hears of or gets no leave. The last result, `done` and an end need no majority: nothing leaves after them.
`begun` alone is not enough: a bridge that sent two parts and got only the door to hear of the first would leave a doubt about part 1 where it is
about part 2, and the operator's word on part 1 would send part 2 twice.

**Records: one new (`memory`), and the version id of a reply covers three more fields.** A seat's `mark` on a reply has a signed list of up to 64 ids, always empty in this book so far.
It now names the reports the seat vouches for: the `begun`, then part by part the results. Seats of a build before this
ignore the list, and no such build runs bots.
- For `begun` and for each part's result a seat names **the first it holds, for good**, also when a block goes or another report comes.
- **A list of its own** (`bots/named.rs`) keeps what this seat named of each reply, apart from the reply's records. It is written in the same write as
  the report that caused a choice, and the marks are made from it alone; a mark leaves once it is on disk. A reply set aside, deleted or brought back changes nothing in it.
- **A mark names only reports that lie in the store as it is signed.** What the list names and the store lacks stays in the list until it is back. A
  chosen report makes no way for others, marked or not. No mark says less than the one before: a seat that has its own mark back and not the
  reports it names keeps that mark as it is, and signs the next one once they are here.
- **A named report that is not here is waited for:** the door counts the names, hands nothing out before the report came, and says `seats`. Only
  one that is here from a machine the chain does not have is a contradiction.
- **Each list has an id**, 16 random bytes drawn when the list is made: with the store, or after that was lost, damaged or deleted. Each draft carries the
  ids its writer knew, one per seat of the roster (`lists`), and they go into the version id (`molt-ext-reply-v2`) with the reply's epoch, so the vote fixes them.
- **Of a reply that is not in its list a seat names something only if the draft carries the id of its present list.** Nobody can write down an id before it
  is drawn. So such a draft is younger than the list, and the seat forgot nothing of it. No clock and no order of arrival is asked.
- **A seat tells its id in a record of its own** (`memory`: the seat, the id, a number `n`). The highest `n` counts, of two alike the higher id: that
  is the same one at every seat. Where an older list of its own wins by that, a seat puts the present one above it with the next number; one that loses is dropped.
  The record is kept as long as the store. Nobody pays for it, and a full store takes it.
- **`bots_answer` refuses** (`waiting for the other members' data`) while the writer knows the ids of fewer than a majority: such a reply could never go out.
- **A draft that names a seat's older list, or none of it,** is not named by that seat. The others can still make a majority; where they
  cannot, a person ends the reply and it is written anew.
- **An entry goes** once the reply is gone here and its writing time `at` + 30 days + the retention period have passed. `floor`, one number of the list, rises to
  that `at`, and nothing written up to it is taken in anew. `at` is part of the version too, so a wrong clock can delay a reply and never opens a second choice.
  Seats that are away hold nothing up. Of a delivered reply that is gone only the bare entry stays until then.
- **Before a new choice** the seat compared its store in this run with as many others as the door asks for (`n - m`): its folder may be an older copy, whose
  list has the same id. It need not have caught up for good (`synced`), which one seat away for good can prevent. Until it has, its marks say nothing of an end.
- **Before that comparison a seat signs on a reply only what its list already names and its mark does not:** that holds whatever the others have. A mark
  that says less, or tells an end, would take the place of a later one of its own.
- **Writing, voting, admitting customers and what the members see as open** need no more than either of the two: caught up once, or compared in this run. An
  admission needs the comparison in every case. Only the door for a bridge asks for both.
- **Why a seat names nothing** (`bots_why_here`, for its member as `why_here` in `read_actions`): `memory_lost` (it may have named something before), `full`.
- **The list has room** for 3 MB, some thousand replies. When it is full it drops nothing: replies not in it are named by this seat no more (the log says
  `bots_choices=full`), and those in it go on. Its own mark a seat always hears.
- A seat's newest mark replaces the one before, so a reply keeps one per seat; an older one replaces none, set aside or not.
- `begun` is the same only with the same machine, parts **and time** (`report_name`). So two copies of one bridge are told apart,
  and one that lost its disk does not take the old `begun` for its own.
- The `begun` a majority names is the one. Another beside it is kept, shown, and changes nothing. While none has a majority, two of them read
  `contradicts`; seats that split evenly never agree, and the reply is ended by a report and voted on anew.
- Where the seats that named another leave no majority, the stop is `contradicts` for a `begun` and `uncertain` for a result: only a reported end
  settles it, and it frees the customer's later replies. So it is where a branch takes the machine away whose word on a part they named.
- **A seat set back to an older copy** names nothing new before it compared its store in this run. After that it names nothing of a reply that a
  seat's first listing had in another state, as long as that is still being fetched. Once it was asked for in vain, it goes on; how often that is is the same
  for the comparison and for this.
- **A mark of its own that names what the list does not know** says the seat lost its memory of this reply. Each one that arrives is heard, also one with a
  lower number than the present mark, and one on a reply that is not here. It keeps what the mark says and names nothing more of
  it, neither a beginning nor a result. If a majority needs that seat, the reply waits until a person ends it.
- **Which block decided a reply** is read from the group and, once 256 newer ones pushed it out there, from the block itself. When a checkpoint took
  that too, every door says `displaced`, also one that saw the decision: a person ends the reply. It is long past its `until` by then.
- **A seat that deleted a reply without knowing of its beginning** asks for it again while a peer still lists it. Until then it holds nothing up.

**Limits, by design:**
- **`m` below a majority** (2-of-5): a door asks for `n - m` others before it serves. With three of five seats up each has two, so no door opens although a
  majority is up. A fourth seat ends that.
- **A rebuilt seat beside one that is away for good** (2-of-3): it names what is new, so replies go out, but it never catches up. Its own door stays
  shut (`not_synced`) until the seat that is away comes back.
- **A bridge at that seat has to be moved to another** (its address in the bridge's configuration): waiting does not open the door.

**Answers of the door.** What is told is stored as before. The answer, and the action itself, name the stop
`{"why": "seats", "have": 1, "need": 2}` until enough have it; stops that ask for more than patience (`ended`, `displaced`, `generation_over`,
`contradicts`, `uncertain`) come first, `paused` and `held` after it. The bridge asks for the action again, every 2 s at first, and sends nothing;
while it asks, the door's seat compares with the others every minute, as a frame may have been lost.
The action also names the `begun` that counts, `begun: {"machine", "at"}`. A bridge sends only if that is its own by its own disk,
or if it goes on from another's with no part in doubt, and only while its own machine is the bot's present one: a door does not see which machine asks. A `begun` that is not the one that counts is answered
`contradicts` with the stop `contradicts`, each time it is told, unless the reply is over for good. One from after `until` or from ahead is refused, whatever is here
already. Results without their `begun` read `{"why": "seats", "have": 0}`: it is on its way.

**What the bridge does.**
- It writes down `begun` with its time before it tells it, and each attempt before the first byte. After a restart it repeats the same `begun`; a part
  with an attempt and no result is `uncertain`, one without an attempt may go once the door has no stop.
- **A late majority:** if the first part has no leave by `until`, the bridge does not begin and reports `cancelled`. Only it knows that nothing left.
  Results count whenever they come.

**For members and the operator** a begun reply without its majority reads `waiting for seats, 1 of 2`, in the window and in `read_actions`.
Where a person is asked although a seat that is away may still settle it, the members' view has `seats: {have, need}` beside the `stop`; the bridge's answer
has no such field.
API-key clients: no change.

| Sequence | Result |
|---|---|
| Bridge and door lost right after `begun` was stored there | No majority, so nothing left. The new machine begins, also where that `begun` turns up |
| ... after the majority, before or after the first part | A seat the new door hears has the `begun`: the part is in doubt, not sent |
| The new door has not heard of it yet | The new `begun` gets no majority: a shared seat named the first |
| Lost after part 1 of 3 was accepted, only the door knows | Part 2 never got leave. Part 1 is in doubt, the operator settles it, part 2 goes once |
| A third machine, after the second told the operator's word on part 1 and was lost with part 2 | The second one told what comes before part 2: that part is in doubt |
| Old and new bridge at once, at two sides of a split | At most one side has a majority. An even split: none, a person looks |
| Two running copies of one bridge | Two times, so two `begun`: one gets leave |
| A bridge restored from an older disk | Before `begun`: another time, not its own, nothing sent |
| Seat restored without its memory | It names nothing for replies whose writer did not know its new list yet |
| A branch comes and goes, the reply deleted meanwhile or not | Each seat names what its list says |
| A seat stops between two writes | The report and the choice are one write; the mark follows from it |
| **Still twice:** a disk copy taken between `begun` and the attempt runs again after the part left and before its result was told, or two copies begin in the same second | Only a new random id of each start in `begun` would close it: that changes what the bridge signs |
| **Still twice:** two running copies of a machine that goes on from another's `begun`, as they tell none of their own | One part at most: the seats name one of the two results. A `begun` of its own would need an order between the two in every mark |
| **Still twice:** a seat names two different ones on purpose | Two signatures prove it |
| **Still twice:** a seat's folder is copied back by hand from before it named a report (the restore through moltd takes no store with it), it compares with `n - m` others of which none hands over its later mark, and another report on the same step is there. Seats that have the mark are away then, or were asked for it in vain | The first of its own marks that arrives ends it: from then on it names nothing else of that reply |
| **Still twice:** a door that lies to its bridge | The bridge does not check the marks itself |
| **Still twice:** a person reports that a part in doubt did not arrive, and it did | In the new reply the DAO votes |
| **Still twice:** the messenger took a part, its answer was lost and the program sent it again | The bridge never repeats by itself |

**Price.** A bot sends only while more than half of the seats are up: in 2-of-2 both, in 4-of-5 three. Each part waits for one round between the
seats, seconds over relays (not measured). Per step one mark of about 0.5 to 4 KB from each seat, the last one kept.

## Members: window and MCP

Same commands for both. `redemption`, `contact`, `event` and `report` come only by the external door and are listed as such in
the co-equality test.

| | |
|---|---|
| Bots | machine, state, how large a message with files may be now; propose bot, machine, name, pause, end; the invitation code shown once |
| Mail contacts | at an email bot "Add by address" in place of an invitation, as its bridge takes no mail in yet; the bot and the vote's card show every address of a list, the known ones marked. The seats sign its parts: such a card offers members only the no |
| Customers | search, open messages, last message; notes, hold, block, end, back in, limits; the conversation. One reply closes the messages ticked, later arrivals never. Files go with a reply, and each is looked at, saved or released on its own. The dialog and the card of a reply that answers no message say what else goes to this customer |
| Requests | as today. A customer's message is no row there; "For me" leads to the customers with open messages |
| Delivery | decided, released, begun, accepted per part, uncertain, with reason. By email "handed to the mail server", never "delivered" |

Names, usernames and edits are outside text: withheld until the check passed.

A mail to a bot proves nobody. Never act on it alone: ask first by a voted reply, whose answer comes from the real address. In the first version
email bots do not verify senders: every such text begins with the bridge's fixed line `Sender: not verified`.

**Mail contacts.** Nobody checked that an address is right or that its owner wants mail, and no word of the program may suggest it: the vote on the full address
is all there is. So the first mail to a new address holds nothing private; it says who writes, why, and where to object. After an objection a contact is
`blocked`, not `ended`: an ended one is forgotten and no list brings them back while the chain knows them. An address is typed in plain letters (`a-z 0-9 . _ + - '`
before the `@`, a domain in another script as `xn--..`), so nothing that looks alike hides in a card. A first line `Subject: ` of a voted text may be
the subject; that is the bridge's work. `done` of an email bot means handed to the mail server, never delivered.

**The window** (`molt-ui/src/{bots,customers}.rs`, `molt-ui-window/ui/{bots,customers}.slint`): two views of the Consulate, there once the
feature is voted in. A test compares their commands with the MCP tools. The dialog for a bridge's API key suggests 5 MB for a message with its
files; the default stays 64 KiB.

### As built (`engine/consulate/bots.rs`, `engine/ext_store/bots/{desk,lists,view}.rs`, tools in `molt-mcp/src/bots.rs`)

| Command | |
|---|---|
| `consulate_bots` | the bots, whether this seat holds the secret, the open invitations, the lists put to the vote or being taken in with everybody on them |
| `consulate_bot_create {provider, account, name, machine?}` | vote; draws the context secret and gives it to the members with the card |
| `consulate_bot_edit {bot, name?, state?, machine?}` | vote: rename, pause, end, another bridge |
| `consulate_invite_create {bot, valid_secs?, second_vote?, limits?}` | vote; seven days if nothing is said |
| `consulate_customers_add {bot, addresses?, people?}` | vote on 1 to 64 mail contacts of an `email` bot, or on 1 to 1,024 people of a `teams` bot's organisation, one `<user object id> <name>` each |
| `consulate_customers_import {bot, path}` | vote on the list `molt-bridge export` wrote for the same messenger and account, at most 2 MiB; not for a `teams` bot, which has no way with an API key |
| `consulate_invite_reveal {invitation}` | the code, once, on the proposer's seat after the vote |
| `consulate_invite_end {invitation}` | vote |
| `consulate_customers {bot?, after?, search?}`, `consulate_customer {customer}` | the list, with the number of all messages that wait; one, by their id or that of a message, with notes, messages, replies and delivery |
| `consulate_note {customer, text}` | at once; empty removes this member's note |
| `consulate_customer_set {customer, state?, limits?}` | vote: block, back in, end, limits |
| `consulate_hold {customer, secs}` | at once; 0 ends it |
| `consulate_reply {customer, closes, text?, files?, valid_secs?}` | vote; 1 second to 30 days, seven days if nothing is said; one this seat would not sign itself is refused and leaves no draft; so is one that closes nothing and repeats text and files of another to this customer that is open, decided or sent |
| `consulate_discard {request}` | as for a request, with the event's id |
| `consulate_thread {request}` | the same: the discussion of a message, by the event's id |

- **A bot's last contact** (`last_contact` in `consulate_bots`) counts for its present bridge. The seat whose door the bridge calls knows each
  call (`here`), in memory only. The others know when it last brought a contact, an event or a report: a bridge that only asks looks old there.
- **"New bot" in the window** has fields for each messenger, for Teams the tenant and the application id, and offers the first
  `OFFERED` of `PROVIDERS` (`molt-ui/src/bots.rs`): Telegram alone, until a MoltBridge release has the next. An agent may name any.
- **A code is kept like an API key:** drawn and sealed in the keys file before its card goes out, erased when it was shown or the
  card cannot pass any more. 64 hex digits, what a `t.me` link can carry; the member puts in the bot's username.
- **A bot's secret** is written right after its card opened, as the store takes it only then. If that fails the card is withdrawn.
  `has_secret` in `consulate_bots` shows a seat that has none.
- **The chat id is shown to no member:** the views name customers by their id, name, username and organisation. For a mail contact
  the address is the person: `address` shows it, outside `external` and unchecked, as the members typed and voted it themselves.
- **While the check is on** a seat's key reads a name or message once it passed, a reply once all held of its customer did, and never the
  messenger's reason or its ids of an event or a sent part, as nothing checks them; the window reads all of it. The MCP log has neither.
- **A customer's text that went without having passed** (a rejected name replaced, a rejected message at the end of its retention) keeps the notes and
  replies written before that withheld from agents: they may quote it. Each names a `check_id`, and `check_release` with it, by a member or
  the seat's key, opens that one. What is written later is open. After a lost checks file all there were stay withheld so.
- **`read_actions`** names a customer's message as a `request` with the event id and the `customer`.
  A reply's card is listed, and wakes, once its text and the messages it answers are here; until then the seat signs nothing
  (`content still on its way`).
- **For about a minute after the vote on `consulate-bots`** the seats compare their stores and refuse what a member asks of a bot with
  `waiting for the other members' data`.
- **Search** looks through ids, names and whole notes, as far as the caller reads them. A note is withheld like a reply, as it may
  quote the customer.
- **The talk on a message** (its thread, the discussion of a vote to discard it) is shown to an agent once the message passed the check, and lives
  and goes with it.
- **The MCP log** keeps neither the account nor the machine an agent named for a bot: a token or a whole API key may have been pasted there.
- **History** is what the store still holds; what was deleted leaves no trace a member could read.

## Migration of a bot that runs with an API key

The bridge's side of steps 1, 4, 5 and 6 is in MoltBridge, whose operation guide has the commands. The whole way ran against three
real seats of v0.2.3 on 2026-12-28, also with the bridge killed at each of its steps; not the way back.

1. `molt-bridge export` writes context, name and state of the customers, no texts or codes. From then on it admits nobody new; open
   invitations expire or are replaced. The old way goes on.
2. Members vote the feature `consulate-bots`, an API key for this bridge alone, and the bot with the bridge's machine key and that key.
3. `consulate_customers_import` puts the list to the vote, which binds its digest. The seats then let the customers in by themselves.
4. `molt-bridge switch --check` with the new key says what is left: messages and answers not finished, or customers who are not
   the same on both sides. Whoever was blocked at the bridge since the export is blocked in the DAO by a vote
   (`consulate_customer_set`); a second list with customers the DAO knows is refused.
5. The bridge stops, a backup, `molt-bridge switch`. It asks the same as the check and changes nothing while something is left.
6. It starts in the new mode with the same Telegram offset: what customers wrote meanwhile comes in, nobody needs an invitation.
   Then members revoke the old key. An edit of a message from before names a target not known here.

Before the start in step 6 going back means the backup from step 5. After it never: that state would read the messenger again and
send a second time.

## Limits

- **1,024 customers that have not ended in the whole DAO**, over all bots, and as many on one list. A list beyond the room left is refused before the vote.
- **The DAO cannot write first to a colleague on a list:** the bridge has no Teams chat before they wrote. Until then a reply is refused before the vote.
  They write to the bot, and are in without a code.
- **Whoever was a customer once** comes in by no list, only by an invitation.

## Not here

Takeover by a second machine needs its own security design ([the plan](bridge_integration_plan.md), section 5): with Telegram a machine that
lost its authority can still send as long as its bot token is valid. Groups, buttons, reactions.
