# Consulate: requests from external clients

**Status: PARTLY EXECUTED. Shipped in v0.2.0, marked work in progress; this is
the current specification. What is not built is in
[the remainder](../../docs/11_consulate_remainder.md). Built: the surface on the chain
(`core/consulate.rs`, `engine/chain/consulate.rs`), enabled by a vote
once every seat's build has it; API keys, settings and the switch as votes
(`engine/consulate/`, `mcp/consulate.rs`); ids and record types, key
derivation, files at rest, frames (`core/ext_store.rs`,
`storage/consulate_key.rs`, `storage/ext_files.rs`, `net/ext_frames.rs`); the
replicated store (`engine/ext_store/`); the life of requests and messages from
the client's call to the released result, with the members' commands and tools
(`engine/consulate/`); threads that live and go with their request
(`engine/consulate/thread.rs`) and the wake reason `external`
(`engine/wake/external.rs`); the clients' listener with REST and MCP
(`mcp/external/`, `[consulate]` in the config); the pane (`ui/consulate.rs`,
`ui/actions/consulate.rs`, `ui-window/ui/consulate.slint`, shared parts in
`ui-window/ui/communication.slint`). Bots and customers: the chain part is built and
switched off (`core/consulate/bots.rs`), see
[the plan](../../docs/17_bots_and_customers.md).**

External clients send requests to a DAO over MCP or REST. Members discuss and
decide. The client reads status and result with its API key at any
participating instance.

**Scope:** requests from clients, and messages the DAO sends to a client on its
own. Messages between DAOs are
[Diplomacy](../diplomacy/diplomacy.md); commissioning other DAOs is out of scope.

## Decided

### Access and distribution

- **API key.** Clients need a key issued by the DAO. A plain key is enough; no
  client signatures. The operator of the instance receiving a request sees the
  key and could act as that client. Every request shows the seat it came in
  through. *(revised 2026-12-22)*
- **Keys by consensus.** The DAO holds several keys, each with a multi-line
  internal description. No fixed customer or service model. Creating, editing
  the description, renewing and revoking are DAO decisions.
- **Entry at any instance.** A `moltd` instance may open MCP and REST for
  clients; it distributes incoming requests to the whole DAO.
- **Localhost only.** The client listener is separate from the member MCP port,
  off by default and bound to localhost. No built-in TLS, public bind or onion
  service: reaching it from elsewhere is the operator's own proxy or onion
  service, outside `moltd`. *(revised 2026-12-22)*
- **Both loopbacks.** The listener takes its port on `127.0.0.1` and on `::1`,
  so `localhost` reaches it either way. Where another program holds one of the
  two, it stays closed and tries again; a machine without IPv6 serves one.
- **Retrieval at any instance.** Status and released result are distributed;
  a client may poll any active endpoint of the DAO, whichever it submitted to.
- **Own surface** for queue, discussions and votes.
- **Optional charter feature**, enabled by charter consensus. Each instance then
  decides locally which external interfaces it opens.
- **On top of the Vault.** Where a Vault is possible (`status.vault_enable` =
  `offer`) a new `set_features` with `consulate` is refused with "needs the
  Vault", unless `vault` is on or in the same vote. Where none is possible the
  Consulate goes without. The rule holds on proposing, in the window and over
  MCP; the chain takes either, and a Consulate enabled without the Vault stays.
  *(decided 2026-12-26)*
- **Pause and switch off.** A vote can pause the surface or switch it off again.
  This departs from the enable-only rule in
  [charter features](../ritual/charter_features.md), for the
  Consulate and Diplomacy only. *(revised 2026-12-22)* Switching off discards
  every open request. A pause also holds back decided answers not yet released.
- **Revoked key.** Its open requests close, and it no longer reads old results.

### Requests and consensus

- **Any kind of request:** questions, analyses, work products, actions with
  outside effect. No closed list and no service catalogue in v1; the DAO may
  offer different services later.
- **Payments** are outside the protocol.
- **Formats:** text, arbitrary JSON and files, alone or combined.
- **Flow per request.** The DAO decides whether acceptance, approach and result
  are voted separately or together. One decision on the answer can suffice.
- **Threshold:** the DAO's m-of-n for every decision here.
- **Nothing leaves without consensus:** every answer needs the m-of-n decision.
- **Release:** once the block is final, or about 10 minutes after the releasing
  seat applied it, so one offline seat holds nothing back. Accepted risk: the
  block can rarely still be displaced after release. *(decided 2026-12-22)*
- **Proposals.** Any member may propose an answer.
- **Open requests never expire.** Without consensus or withdrawal a request
  stays open for new proposals. The DAO can discard it by its own decision.
- **Independent of Robo-Scrum;** no link to boards or tasks.
- **Wakes.** A member's setting for external wakes is always respected, also for
  votes on external content: they do not wake a seat with external wakes off.
  External content is its own wake reason, off by default, with its own interval
  and budget. *(revised 2026-12-22)*

### External clients

- **What they see:** status and released result of their own requests. Never
  tallies, votes, reasons, discussion or drafts.
- **Withdrawal** of an own open request needs no DAO vote.
- **Immutable requests.** To correct one, withdraw it and submit again.
- **No rework** on an answered request; submit a new one.

### Messages from the DAO

- **The DAO can start.** It may put a message into a client's result queue
  without a request before it. *(decided 2026-12-22)*
- Same rules as an answer: any member proposes, m-of-n decides, same release
  rule, pause and switch-off, same formats and retention.
- An entry nobody fetched is deleted after the DAO's retention period, 3 days
  unless changed by vote. *(decided 2026-12-22)*
- One queue per API key holds released answers and messages. The client polls it
  at any instance; nothing is pushed.

### Queue, limits, retention

- **Free choice:** members pick what they work on; sorting implies no order.
- **Open requests per key**, set by the DAO, counted across all instances.
  Answered, discarded and withdrawn ones do not count. The limit may be exceeded
  briefly while instances are out of contact and then shows as "6 of 5".
  *(revised 2026-12-22)*
- **Request size** (text, JSON, files) is set per key. The DAO changes the
  defaults by consensus: **5 open requests per key**, **5 MB per request**.
  The default is 64 KiB, the most 50 MB; text and JSON stay within 64 KiB.
- **Rate limits** are configured by consensus: a DAO default, overridable per key.
- **Retention:** one DAO-wide period for closed requests and results, default
  **3 days** from answer, discard or withdrawal. Open requests are unaffected.
- Discussion and votes stay visible as long as their request and expire with it.

### Interfaces

- **Member view:** a statistics bar (waiting, in discussion or vote, done,
  discarded) above a sortable, filterable, paged request list, with request and
  answer of the selected entry below. Discussion and vote are one click away,
  and so is the way back.
- **External access is headless.** MCP and REST offer the same functions; each
  instance switches them independently. The GUI is for members only.
- **Everything over the member MCP:** keys, limits, queue, statistics, details,
  files, discussion, proposals, votes, preview, settings, with the same rights
  and consensus rules as the GUI. External keys give no access to it.
- **Live updates** as soon as the local instance has new data. No activity feed.

## Defaults set by us (not owner decisions)

- The block holds only a salted hash and ids; content lives in a deletable,
  replicated store with its own catch-up.
- Text and JSON first, files later (5 MB takes about 29 minutes per hop at the
  default pace).
- External status words: `open`, `cancel_requested`, `answered`, `discarded`,
  `withdrawn`.
- Competing answers close when one is approved.
- A message goes to one API key. It may refer to an earlier request; a client
  replies with a new request that names the message.
- A client may confirm an entry of its queue. It then leaves the queue, stays
  readable until the retention period ends, and members see it as fetched.

## Design

### State

A block is permanent: an applied entry outside a last-write slot survives every
checkpoint (`applied_lww_slot`, `crates/molt-core/src/chain.rs:702`). Gossip is
not backfilled to a rejoiner, and a chat thread expires on its own inactivity.
Requests therefore need a third class of state, shared with Diplomacy.

| Data | Where |
|---|---|
| Key records, limits, retention period, pause | block |
| Answer or discard decision | block: request id, salted content hash |
| Request, answer content, withdrawal | consulate store (deletable, own catch-up) |
| Files | sealed beside the store, up to `external_files_bytes` (2 GiB); every seat holds them; clients bring and take them at the door, members over MCP; the window cannot yet ([plan](../../docs/16_external_files.md)) |
| Discussion | chat, expiry tied to the request |
| Usage counters | local |

- The hash is salted because a short answer such as "yes" can be guessed from a
  plain one.
- **What deletion means:** after the period, content leaves the seats' stores
  and views. Hash and ids stay in the chain; backups and members' own copies
  are not reached. Tell clients so.
- The chain has no clock: each seat persists its own close time, so expiry is
  not simultaneous.
- Key descriptions in blocks stay readable until superseded and cut.
- Dropping closed entries at a checkpoint needs a new versioned fold rule,
  designed with the core because it changes signed bytes.
- The first block of a new surface strands older builds: require every seat's
  capability before enabling.
- Requests get a short id derived from content, not a running number, which
  would need a coordinator.

### Flow

The DAO may combine the votes.

1. **Submit** with key, content and idempotency key. The request id derives from
   key id and idempotency key, so two instances produce the same one. A repeat
   returns it; a different body returns a conflict.
2. **Intake.** The instance stores and distributes the request. The
   acknowledgement means "stored here", not accepted by the DAO; "replicated"
   once another seat holds everything.
   On the way to the other seats the API keys take turns, a request with its
   intake at a time; what the DAO itself has to say, and a withdrawal, gets every
   second turn, or leaves with the request if that still waits
   (`engine/ext_store/outbox.rs`).
3. **Discuss** in the request thread and propose an approach or an answer.
4. **Work** on the answer.
5. **Decide** on a fixed version including JSON and files; a change makes a new
   version. A rejected proposal leaves the request open. The first terminal
   block per request wins, later ones are void. Votes and releases require the
   complete content.
6. **Retrieve.** Instances converge on the released answer. One that has not
   synchronised says so. Repeatable until the retention period ends.

### API keys

- The proposer's instance draws 256 random bits. The proposal carries key id,
  SHA-256, limits and description. No slow password hash at that entropy.
- The key is shown once, on that instance, after the block applies; until then
  it is sealed locally. If lost, renew.
- Proposer and client hold it; every endpoint the client uses sees it. Other
  instances store the hash.
- Renewal keeps the key id, with an optional overlap of about 24 h. Revocation
  has none and applies at once, without waiting for finality.
- An instance serves a key only if it recently matched heads with n-m other
  seats, otherwise `not_synced`. With itself that set overlaps the m signers of
  a revocation. An isolated instance therefore serves nobody. Right after a
  block only the others' reports on it are missing, hence a shorter
  `Retry-After`.
- A synchronised instance says `not_synced` for a single request when the DAO
  has released its decision and the instance itself has not: after a rejoin, or
  when enough others released it a minute ago. A decision that still waits for
  finality reads `open` everywhere. An answer whose text no instance holds any
  more reads as answered and expired after the retention period.
- The **API keys** view is a table: name, short id, state, open requests,
  limits, last change. It sorts at the header
  (in a narrow window also in a list with every column), searches description and key id,
  filters by state above that column and pages by 25, over the keys the engine lists; a key whose
  new secret waits comes first. A click opens a key's details, actions and way
  to its requests. A slim line with the number of keys (32 at most), the DAO's
  limits, pause and off stays put; in a narrow window the count stands beside
  the title and the defaults behind "Limits". The secret never appears in queue or vote
  history.
- "Last change" and "last renewal" are read from the decided cards; once those
  are gone there is no date.
- **Into the Vault**, of one's own accord and per key: beside "Copy" the new
  secret can be proposed as a Vault deposit "API key <name> · <first 12
  characters of the key id>", kind `key`. It goes only while it is the key's
  current secret; after a vote without a deposit it can be proposed again. That is a vote of its own, and whoever reads it can act as the client.
  The slot is depositor and name, so a renewed secret replaces the old version
  only where the same member deposits it. Over MCP: `consulate_key_reveal`, then
  `vault_seal`.
- Whether an entry holds the current secret nobody but a reader can know. A
  key's details therefore list every entry of kind `key` whose name ends
  with these 12 characters, with member and date or "vote open", and mark one from before the last renewal.

### Limits

| Setting | DAO default |
|---|---:|
| Open requests per key | 5 |
| Request size | 64 KiB |
| New requests per 60 seconds | 5 |
| New requests per 60 minutes | 20 |
| Status and result polls per 60 seconds | 60 |

- Each field shows the effective value: "DAO default" or "own value".
- An exact global limit cannot hold in a partition: two isolated instances
  cannot both accept and never exceed it together. Each checks its local view;
  rate limits are per instance with best-effort sharing.
- Both submission windows are sliding. Closing a request frees a queue slot but
  does not reset the windows. An identical retry uses no slot and wakes nobody.
- Limits are checked at intake, before distribution and wakes. Each instance
  also bounds invalid, repeated and oversized calls locally.
- Open requests can fill a key's quota, but not permanently: the client can
  withdraw them and the DAO can discard them.

### Withdrawal

A withdrawal can race a decision, so it cannot close a request at once. A sealed
answer wins. On receiving a withdrawal, honest seats stop signing; the client
sees `cancel_requested`, then `withdrawn` once n-m+1 seats that have not signed
an answer confirm it. With fewer seats online it stays pending.

### MCP and REST

Both adapters call the same engine operations, on their own listener, router and
tool catalogue with their own connection pool.

- One set of keys, ids, idempotency keys, statuses, errors and counters.
- The id alone grants no access: withdrawal, status and result need the matching
  key.
- **Files** come in one by one before the request that names them and go out one
  by one: over REST as raw bytes, over MCP as base64 up to 1 MiB. An upload knows
  nothing of requests, so whatever else a client sends can name it too.
  - The key and the size are checked before a byte is read. The bytes go piece by
    piece between socket and disk, beside the engine (`engine/consulate/files.rs`,
    `mcp/external/files.rs`); the engine gives the room and, once all is in, asks
    the key again. A broken upload leaves nothing.
  - A client gets the files of the answer or message released now. A draft's, a
    displaced answer's, a request's own and another key's all read `not_found`.
  - A transfer is closed when nothing moved for 30 s, or when it is behind 32 KiB a
    second after its first 30 s, in both directions. Four per key and 16 in all move
    at once, counted apart from calls, over REST and MCP together; from the ninth on
    a key gets two at most. A file keeps its place until its last byte left.
  - Other bodies that keep the door waiting for more than 50 ms: two per key, eight in
    all. So a quarter of the connections always stays for short calls, and as files and
    such bodies of one key are five at most, one of its own six.
  - MCP is for small files: a call of up to 512 KiB counts as a call while its body comes
    in, and as a file from then on. Its answer has the time of a file anew.
  - What a key may leave unnamed is a limit on admission: when a request goes before its
    file's promised hour is over, the key can be over it for that long. One upload per key
    is taken in beyond it, as only the end shows whether its file is here already.
  - Every 4 MB of a download the key and the answer are looked at again.
  - The room and what the seats do with a file: [files](../../docs/16_external_files.md).
- The member port is not reused: it operates the machine
  ([ADR-0007](../adr/0007-agent-operates-the-machine.md)), and its
  request line is capped at 1 MiB (`crates/molt-mcp/src/lib.rs:610`), while 5 MB
  in base64 is about 6.7 MB. The cap of a file is the key's limit and applies
  after authentication; a JSON body has a fixed one.
- Libraries: reuse `rmcp`, `hyper`, `subtle`. `axum` and `governor` would be new
  and need the ring and C-code checks.

#### Client guide

Everything a client needs. `<…>` is a placeholder.

**Connect.** The base URL is `http://127.0.0.1:<port>`; the operator names the
port, 4050 by default. Use the literal address, not `localhost`. A DAO can have
several such instances ("doors"), and one key works at all of them.

- Every call: `Authorization: Bearer <API key>`. The key never goes in the URL.
- `POST /v1/requests` and `POST /mcp` take a body as
  `Content-Type: application/json` in UTF-8, `POST /v1/files` the bytes of a file;
  the others refuse one. No call takes a query string.
- Times are Unix seconds. Ids are 64 lowercase hex digits.

| MCP tool | REST | Id to pass | Gives |
|---|---|---|---|
| `request_submit` | `POST /v1/requests` | - | the request's status |
| `request_status` | `GET /v1/requests/{id}/status` | request `id` | the request's status |
| `request_result` | `GET /v1/requests/{id}/result` | request `id` | the status, with the answer once released |
| `request_cancel` | `POST /v1/requests/{id}/cancel` | request `id` | the request's status |
| `queue_list` | `GET /v1/queue` | - | answers and messages not confirmed yet |
| `message_read` | `GET /v1/messages/{id}` | message `id` | one message |
| `queue_confirm` | `POST /v1/queue/{id}/confirm` | `answer_id`, or message `id` | the id you passed |
| `file_upload` | `POST /v1/files` | - | hash and size of the file |
| `file_download` | `GET /v1/answers/{answer_id}/files/{sha256}`, `GET /v1/messages/{id}/files/{sha256}` | `answer_id` or message `id`, and `sha256` | the bytes of a file |
| `capabilities_read` | `GET /v1/capabilities` | - | how this one instance checks what clients write, and whether it takes files |

**Submit.** Fields of the body; any other is refused, and `null` counts as absent:

| Field | |
|---|---|
| `idempotency_key` | required; your own name for the request, 1 to 128 printable ASCII characters |
| `text` | string |
| `json` | any JSON value but `null`; no name twice in one object, no whole number beyond 64 bits |
| `about` | the id of a message this replies to |
| `files` | at most 8 files uploaded before, see [Files](#files) |

`text`, `json` or `files` is required, all of them are fine. Text and JSON
together hold at most 65,536 bytes (UTF-8, JSON without blanks); with the files
they stay within the key's size, 65,536 bytes unless the DAO set another.

```http
POST /v1/requests
Authorization: Bearer <API key>
Content-Type: application/json

{"idempotency_key":"order-17","text":"Which cartons fit?","json":{"budget_eur":100}}

201 Created
{"id":"<request id>","intake":"stored","poll_after_seconds":60,"received_at":1798092886,"status":"open"}
```

`201` is a new request, `200` one that was already there. `intake` turns from
`stored` to `replicated`: two seats hold all of it, its files included.

<a id="files"></a>**Files.** Newer than v0.2.1. `files` in [Capabilities](#capabilities) says
whether this door takes them and up to which size. Upload each file first, as raw
bytes with a `Content-Length`; the `Content-Type` is ignored.

```http
POST /v1/files
Authorization: Bearer <API key>
Content-Length: 48213

<the bytes>

201 Created
{"sha256":"<sha256>","size":48213}
```

An empty file is refused. Each upload is kept for an hour. Of files no request
names yet a key can leave 64 MB, or one file, and all keys together 512 MB. Beyond that a file
that is here already is still taken, a new one ends in `no_room`. Then name it in the
request, within the hour and **at the same door**:

```http
POST /v1/requests

{"idempotency_key":"order-18","text":"Can you print this?","files":[{"name":"plan.pdf","mime":"application/pdf","size":48213,"sha256":"<sha256>"}]}
```

- `name` (1 to 255 bytes) and `mime` (1 to 127 printable ASCII characters) are
  yours to choose, `size` and `sha256` those of the upload. All four are part of
  the content: a repeat gives the same.
- A file this door already holds for the same key, from an upload or an earlier
  request, need not be uploaded again.
- `file_missing`: this door does not hold the file for this key: the hour is over,
  the door was restarted, or the file went to another door. Upload it again, then send the same request.
- A repeat of a request that was taken needs no upload, at any door.
- A result and a message list their files the same way under `files`; without
  files the field is absent. Each is read by its hash, for as long as the answer or
  message itself. Check size and hash of what you got: a transfer that broke off is
  shorter than its `Content-Length`.

```http
GET /v1/answers/<answer id>/files/<sha256>

200 OK
Content-Type: application/octet-stream
Content-Disposition: attachment; filename="offer.pdf"; filename*=UTF-8''offer.pdf

<the bytes>
```

- Over MCP a file is base64 in `data` and at most 1 MiB. `file_upload` takes
  `data`; `file_download` takes `id` and `sha256` and gives `name`, `mime`,
  `size`, `sha256` and `data`. A call over 512 KiB needs a `Content-Length`; a smaller one
  counts as a call, not as a file, while its body comes in.
- Files are outside content on your side too: open none unchecked.

**Wait.** Members decide together, so it can take hours or days. Ask again after
`poll_after_seconds`: 60, or 10 after a withdrawal. It is absent once there is
nothing to wait for.

```http
GET /v1/requests/<request id>/status

200 OK
{"id":"<request id>","intake":"replicated","received_at":1798092886,"status":"answered"}
```

| `status` | |
|---|---|
| `open` | no decision has been released |
| `cancel_requested` | your withdrawal waits for the members |
| `answered` | read the result |
| `discarded` | there will be no answer; it does not appear in the queue |
| `withdrawn` | your withdrawal holds |

`"revised":true` on an open request: an earlier decision was taken back.
`"expired":true`: the content is deleted, only the status is left.

**Read and confirm.** Store the answer, then confirm it by its **`answer_id`**,
not by the request id. Confirming takes it off the queue at every door; it stays
readable until `available_until`. Each door keeps its own time for that, so they
can differ by seconds.

```http
GET /v1/requests/<request id>/result

200 OK
{"answer_id":"<answer id>","available_until":1798352124,"id":"<request id>","intake":"replicated","json":{"cartons":5},"received_at":1798092886,"status":"answered","text":"Five."}

POST /v1/queue/<answer id>/confirm

200 OK
{"id":"<answer id>"}
```

`replaces` in a result lists `answer_id`s you may have read that no longer hold.

**Queue.** One poll covers all requests and is the only way to learn of
messages. At most 256 entries, the oldest decision first.

```http
GET /v1/queue

200 OK
{"entries":[
  {"answer_id":"<answer id>","available_until":1798352124,"id":"<request id>","type":"answer"},
  {"available_until":1798352144,"id":"<message id>","type":"message"}
],"poll_after_seconds":60}
```

**Messages** come from the DAO unasked; `about`, if present, names the request
they follow up. The message id reads it, confirms it and goes into the `about` of
a reply, which is a new request.

```http
GET /v1/messages/<message id>

200 OK
{"available_until":1798352144,"id":"<message id>","text":"We are closed tomorrow."}

POST /v1/queue/<message id>/confirm

200 OK
{"id":"<message id>"}

POST /v1/requests
{"idempotency_key":"reply-1","text":"Thank you.","about":"<message id>"}
```

**Withdraw.** An answer already decided wins; then `status` turns to `answered`.

```http
POST /v1/requests/<request id>/cancel

200 OK
{"id":"<request id>","intake":"replicated","poll_after_seconds":10,"received_at":1798092886,"status":"cancel_requested"}
```

<a id="capabilities"></a>**Capabilities.** For whoever runs a client: whether agents at this door see a
text before the [pre-check](#pre-check) let it pass. It makes no request, confirms
nothing and asks no model. Newer than v0.2.1.

```http
GET /v1/capabilities

200 OK
{"bridge_protocols":[],"consulate":"active","files":{"accepted":true,"max_bytes":5000000,"max_files":8},"schema_version":1,"scope":"local_node","text_precheck":{"configured":true,"last_observed_run":"unavailable","supported":true,"withholding_enforced":true}}
```

| Field | |
|---|---|
| `scope` | always `local_node`: it says nothing about another door or seat |
| `consulate` | `active`, or `paused` while no new request is taken |
| `supported` | this version has the check |
| `configured` | this node can start a checker by itself: checker key, check command, seat key and an open MCP port are there, exactly when a request here does not read `not_set_up`. `false` does not mean that nothing is checked: a checker may connect on its own |
| `withholding_enforced` | this field alone says whether unchecked text is held back: agents here get no text that has not passed. `false`: a member of this seat switched the check off |
| `last_observed_run` | `ok`: the checker gave a word, whichever; `unavailable`: it ended or ran out of time without one; `unknown`: nothing seen |
| `bridge_protocols` | `molt-bridge-v1` in a republic with bots (work in progress, no build turns them on), else empty |
| `files` | absent: this version takes none. `accepted`: `false` while a seat of the DAO runs a version without files. `max_bytes`: text, JSON and files of one request together for your key. `max_files`: files per request |

- `last_observed_run` is what this node saw since it opened the DAO and since
  key, command or switch last changed. A successful "Test check" of the set
  command counts, one of another command does not. A word that comes after its
  time counts as well. No time is given: `ok` can be
  days old, as the checker runs only when a text waits.
- `withholding_enforced` covers client texts and what quotes them, for agents.
  Members read them in the window, and one of them can release a text.
- Errors are those below. Switched off by the DAO it reads `paused`, a seat that
  is catching up `not_synced`, a bad key `invalid_key`. None of them says anything
  about the check.
- A version without the call answers HTTP 404 with `not_found`; over MCP the tool
  is not in `tools/list`, and a call to it is the JSON-RPC error `-32602`, "unknown
  tool". Both mean: unknown.
- A new field keeps `schema_version`; a new word in a field raises it. Treat what
  you do not know as "not protected". Examples, shared with MoltBridge:
  `crates/molt-core/tests/capabilities.json`.

**Errors** have one body, and `Retry-After` repeats `retry_after_seconds`:

```json
{"error":"rate_limited","message":"too many calls","retry_after_seconds":37}
```

| HTTP | `error` | What to do |
|---:|---|---|
| 400 | `bad_request` | correct the call; `message` names the field or the place |
| 401 | `invalid_key` | check the key; one just issued or renewed may not be known at this door yet, try another |
| 403 | `forbidden` | send no `Origin`; `Host` is `127.0.0.1`, `localhost` or `[::1]`, with the door's port or none |
| 404 | `not_found` | wrong path or id, another key's id, or already deleted. Right after a submission at another door: it is on its way, try again in 10 s or ask the first door |
| 405 | `bad_request` | use the method in `Allow` |
| 409 | `conflict` | this `idempotency_key` already names other content; take a new one for a new request |
| 411 | `bad_request` | send the file with a `Content-Length` |
| 413 | `too_large` | shorten it |
| 422 | `file_missing` | upload the files again, then repeat the request |
| 429 | `rate_limited` | wait `Retry-After` |
| 429 | `limit_open` | too many open requests: wait for one to end, or withdraw one |
| 503 | `not_synced` | wait `Retry-After` (5 or 60 s), or go to another door |
| 503 | `paused` | the DAO takes no new requests and no files; try again after `Retry-After` (an hour). While it is only paused, everything but submitting and uploading works; switched off, every call reads `paused` |
| 503 | `busy` | wait `Retry-After` (10 s); no more than four calls and four files of a key at once |
| 503 | `files_unavailable` | not every seat takes files yet; send the request without them or try again after `Retry-After` (an hour) |
| 507 | `no_room` | the room for files is used up, or you left too many no request names; name them, or try again after `Retry-After` (an hour) |

**Retry.** No reply, or a 503? Send the same body with the same
`idempotency_key`, at any door: it gives the same request, never a second one.
Withdrawing and
confirming twice does no harm either. The one exception is a renewed API key: repeat a request with the secret it was
**first sent with**, or it can become a second request or read `conflict`. New
requests use the new secret.

**Limits** are per key; [the defaults](#limits) can be changed by the DAO. Status,
result, queue, message and capabilities reads count together as polls; confirmations and files
(uploads and downloads together) count on their own, with the same number each, and
withdrawals not at all.

**Later versions** may add to this. Ignore response fields you do not know, skip
queue entries whose `type` is neither `answer` nor `message` without confirming
them, and treat a `status` not listed above as not finished: ask again after
`poll_after_seconds`, or 60 seconds if it is absent.

**MCP.** `POST /mcp` with the same key, and with
`Accept: application/json, text/event-stream` or it answers 406. No session is
needed. Arguments and answers are those of REST, the id being the argument `id`.

```http
POST /mcp
Authorization: Bearer <API key>
Content-Type: application/json
Accept: application/json, text/event-stream

{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"request_status","arguments":{"id":"<request id>"}}}

200 OK
{"jsonrpc":"2.0","id":1,"result":{"content":[{"type":"text","text":"{\"id\":\"<request id>\",\"status\":\"open\", …}"}],"isError":false}}
```

- `result.content[0].text` is the REST body as a string: parse it again.
- **HTTP 200 is not success.** With `"isError":true` that text is the error body
  above. What is checked before the tool runs is an HTTP error with that body
  instead, such as `invalid_key`, `not_synced` or `busy`: handle both.

**Connections.** Six per key; one more closes the oldest idle one, so be ready
to connect again. One without a good key for ten seconds ends, and any ends after
five minutes, or once its file is through. A file ends when nothing moved for 30
seconds, or when it falls behind 32 KiB a second after the first 30. Of one key two
bodies may be slow to come, and four files under way, two while many others are; five of
both together, so a status call always finds a place.
There are 32 connections in all; with every place taken, one without a good key
gives way, then an idle one of a key with several.

**Keep the key safe.** While the node is not running, or its listener is closed,
the port is free and any local user can take it and see the key. A machine shared
with people you would not give the key is no place for this listener or its
clients.

### Wakes

- The new reason is called `external` and stays out of the default list: an
  absent `wake_on` means the four older reasons (`default_wake_on`).
- `vote_pending` (`maybe_wake_pending`, `crates/molt-engine/src/chat.rs:1115`)
  must skip external items for seats without `external`.
- While the pre-check is on, a request and the votes on it count only once its
  text passed.

### External content

- Request content reaches agents marked as untrusted external data, never in
  wake environment variables. The wake instructions say so for both surfaces.
- Request text grants no rights to act.
- **Members' files:** `external_file_add` takes one from this node's disk in, for a
  key or a partner that takes files, or a bot's customer, and gives what the draft then names in
  `files`; a draft names only files held here. `external_file_save` writes one to
  the disk, by the path rules of `download_file`; moltd itself never opens it.
- Voters see the full answer and its files; unopened attachments are flagged.
- Files: SVG is never decoded, images are bounded, other types show name, size
  and hash. No automatic fetching or opening.

### Pre-check

A model without tools judges a text from outside before an agent sees it
(`engine/check.rs`, `engine/check/`, `engine/diplomacy/check.rs`,
`mcp/check.rs`): a client's and a bot customer's here, a partner DAO's in Diplomacy. On by default
(`[consulate] check`), also after an update. The reference checker program is
`scripts/molt-check.py`: [setup](precheck_setup.md). One switch, key, command
and day's count serve all three stores.

- **Withheld** from every MCP key until it passed: text, JSON and idempotency
  key, the drafts and answers on it, messages that follow it up, and the
  messages in its thread and its cards' chats, which give no read receipt.
  `search` does not look into it. One function decides (`State::check_of`), by
  caller; what belongs to a request not held here is withheld too.
- **Unknown cards:** while the check is on, the chat of a card this seat does
  not hold is withheld whatever the charter says, for the vote that opens the
  Consulate may be missing too. The agent sees the row without its body and
  `withheld: true`, and it stays unread; the body comes with the card, unless
  that is on an unchecked request. Group and topic chat are not concerned. A
  topic named `request:<32 hex>` is ordinary where the Consulate never was, once
  this seat has caught up. In a DAO that ever had an API key the late chat of a
  card already retired, or summed up by a checkpoint, stays withheld: nothing
  durable here tells a consumed request card from an ordinary one. A withheld
  discussion cannot be marked read past.
- **Files** shared where a request is discussed are withheld with it: rows,
  bytes, the name in votes, the discussions of those votes, the mirror list and
  `support_dump`. To the wiki tools its checksum is as unknown as an invented
  one. The filter sits where a reply leaves the engine; mirroring does not see
  it, so `read_mirror.used` still counts its bytes. A persisted file outlives its
  message, so its origin is noted locally; one of unknown origin is withheld
  where the Consulate ever was, unless the chain kept it before the first API
  key. After a branch choice only what lies at or below the fork counts as
  before; a seat that saw a key its chain does not have counts nothing. It
  notes both for good: neither a cut nor a later key makes such a file early. The fork is on the
  disk before a cut drops the choice; where it cannot be written, the chain stays
  uncut.
- **Files of a client or partner** (`engine/ext_store/member_files.rs`). Their names and
  types stand at the end of the text the checker gets and pass with it. The
  content is judged after that, as a text of its own of the same client: plain,
  Markdown, CSV, JSON and HTML files of up to 256 KiB. Anything else, and what
  turns out not to be UTF-8, reads `not_checkable`, whatever type its sender
  names: also one whose name ends like another kind (`.pdf`, `.docx`, `.svg`),
  and one whose content begins like a PDF, ZIP, GIF, RTF or PostScript file or
  has a zero byte. A verdict or release holds
  for these bytes in this store, whoever sends them. `check` and `check_id` stand
  at each file; `external_file_save` hands a file to an agent once its text and
  the file itself passed or were released, to the window always. A file that
  passes or is released wakes the agent again, and makes a partner's message it
  has read news once more. A file whose request or contact ended before it was
  checked reads `not_checked` and can be released. Our own files need no check,
  except one with the same bytes as a file from outside in the same store: it
  needs the word on that one, also once the one from outside is gone. Where a text is withheld its files are listed
  without name, type and hash.
- **A rejected file** closes to agents what members wrote about its request or
  message, like a rejected text: the discussion, the votes' notes, drafts,
  replies and follow-ups, and what is said of its client or partner as such. The
  request's own text stays readable. It opens with a release or an OK after
  `check_again`, not by asking for one. A file that waits, failed or cannot be
  checked closes nothing. After a lost checks file each one held that can be
  checked counts as rejected until its word came anew.
- **Notice and toast:** where the Consulate ever was an MCP client gets
  `share-failed` without the file's name, and of the window's toasts only the
  fixed texts (`toast_plain`). Both go when the workspace closes.
- **Read marks:** the window marks a withheld discussion as read only where a
  member chose it or came to the chat; one a `ui_action` opened stays unread and
  gives no receipt.
- **States:** `not_set_up` (no key, command, seat key or bound MCP port),
  `waiting`, `failed` (no word came; it outlives a restart and the end of the
  request), `rejected`, `ok`, `released`, `not_checked` (closed before it was
  checked). `session.check_status` says how the checker stands: `ready`,
  `not_set_up`, `no_port`, `daily_cap`, `count_unreadable`, `count_unsaved`,
  `silent`.
- **Verdict:** kept per seat in `checks.state` beside the store
  (`engine/check/kept.rs`), for the digest `molt-check-digest-v1` over store,
  id, text, JSON and idempotency key. The checker gets another value, made of
  this one and a random one of this opening of the workspace, and echoes it: a
  word on what was handed out before, or in another DAO with the same text,
  counts for nothing. The verdict is never in the store's index, whose count
  decides what a seat accepts, nor in a block, a peer frame or an export. It is
  on the disk before it is acknowledged, shown or woken for; the engine goes on
  meanwhile, and one that is not written is refused. It counts only while the
  check is on, the store is caught up and the request is open; for a text that
  stopped after three tries only within the third one's 120 s.
- **Release:** the window or the seat key (`check_release`) lets a rejected or
  failed text through, on this seat only, a closed request too. The log says
  which (`by=window`, `by=mcp`), never the text. No later verdict replaces it.
  Only while the request is open either can have the text checked again instead
  (`check_again`). Where a contact's row leaves out two refused texts, its card
  and the name we voted on, `check_id` and `check_beside` name both. A word on
  the pair counts for exactly these two and only while they stand together;
  else neither changes. The read-only and the checker's key can do neither, and no
  `ui_action` leads to them.
- **Way out for an agent:** where a reply leaves out a rejected or failed text,
  its own key `withheld_hint` names the tool. A client's words stand only as
  strings below `external`, so they cannot put that key there. The tool answers
  without the text. A released text is still outside data.
- **Runner:** `[consulate] check_command` runs while a text is due: one run at a
  time, 120 s. After one without a word all of them pause 60 s, doubling to an
  hour while the checker asks for no text. A text that failed rests 300 s, after
  the second time an hour, or 300 s from the next verdict on another one if that
  is sooner. `check_next` keeps the same pauses. A text handed out is reserved for 120 s, whoever took it, and
  fails when they are over, not when a run ends. While the store has a failed
  write nothing goes out, a verdict is refused with `not saved, try again`, and
  the 120 s of what is out begin anew afterwards.
- **Fair use:** the API keys take turns. A text without a word three times stays
  `failed` until a member acts, or another key or command is set, also one set
  while the workspace was closed. The stores that have clients get equal parts
  of the day's 200 (two 100, three 66), and one client at most half of what its store has
  while that has several. A partner is one client, an ended one while
  a text of its waits; DAOs that are no contacts are one together.
- **Report:** `GET /v1/capabilities` tells a client's operator of it
  ([client guide](#client-guide)). It asks the same function as every read
  (`State::precheck_report`) and names no command, key, count or model output.
  It is about clients' texts alone: it says nothing of partners, and no word on
  a partner's text changes it.
- **Customers of a bot** (store `bots`, `ext_store/bots/texts.rs`). A text is one
  content of a message, known by its `digest`, or a customer's two names
  together, known by their `check_id`: another content or another name takes a
  word of its own. While any text held of a customer has not passed, the
  replies to them, their cards and those cards' chats are withheld; on a vote on
  a bot or its invitations any customer of that bot counts. Votes to end
  an invitation or on an import are withheld while the check is on. File
  names are checked with the text, and each file for itself once its text
  passed; a rejected one withholds what may quote it, like a text of that
  customer. A reply's files are the members' own and open with the reply. What the
  messenger said to a refused part is for the window only. An agent is
  woken for a message once it passed. A text leaves the disk only after
  `checks.state` noted that it was here. Texts are checked as soon as the store
  was compared in this run, for with a seat away for good it may never catch up;
  what is not here is taken for gone only once it did.
- **Votes on a client.** What is said of a vote to set or revoke an API key is
  read once every request held of that client passed. Votes on the switch, the
  settings, our own key and our own card carry nobody's text.
- **What went without having passed** (`engine/check/held.rs`): a request, a
  message, a card with or without a successor, a name voted down or replaced. The
  votes there were then on its client or partner stay withheld (`quoting`); later
  ones do not.
  - The checks file lists each held text that has not passed, and whose it is. No
    record is deleted before that is on the disk: if it cannot be written, the
    deletion waits. A listed text that is missing withholds at once, so a stop in
    between opens nothing.
  - Nothing is concluded while a store catches up.
  - A noted vote is let go of when it is decided, no message of its discussion is
    held and no file shared there, and it was noted longer ago than chat is kept
    on the disk. So there are never more than votes this seat knows of.
  - A file too large for its 12 MiB keeps every verdict: first the places of
    shared files are left out (such a file is withheld), then the list (nothing
    is deleted meanwhile). After an unreadable file every vote on a client or
    partner there was stays withheld. A missing one counts as such (a backup
    leaves it out) where the workspace has such a vote, or a discussion whose
    card is not here; so the first start after an update from a build without the
    check withholds those votes once.
- **Partners** (`engine/diplomacy/check.rs`). Their texts are each message, and
  the name, description and relays of each card (id `molt-check-partner-words-v1`
  over key, name, description and relays). The name we voted on for a partner counts as such a
  text too, for it mostly comes from its card. Until they passed:
  - a message's row has no text, no search finds it, and reading it gives the
    row alone and leaves it unread; `external.untrusted` stays;
  - a contact and a draft have no name and no description, and of the relays that
    are not ours too only the number; a contact vote has an
    empty name and `withheld: true`;
  - our replies to a message, their cards and the vote to take one back are
    withheld with it, and so is the discussion of all of these and of a contact
    vote, with the files shared there. A reply to a reply goes with all before
    it. Other messages of ours stay readable;
  - the discussion of a vote on a partner we have (its name, relays or key, limit,
    separation, deletion) is read once every text held of it passed, its cards
    under older and newer keys too;
  - `external` wakes for a message, a new partner's request or a vote on either
    only once the text passed. A message a member opened counts as
    news for the agent until an agent reads it, whichever came first.
  A message is checked while its partner is a contact and Diplomacy is not off.
  An open vote on a partner's name carries that name's own state and `check_id`,
  on the card in the window and over MCP.
  The checker gets the cards under older and newer keys too, for the same client. A DAO
  that ever had a DAO key treats unknown cards and files of unknown origin as
  one that ever had an API key does.
- **Test:** `test_check` runs a command once with an invented sample, after the
  texts that are due and at most once a minute; the outcome is
  `session.check_test`.
- **Daily cap:** 200 texts handed out a UTC day, a repeated one counting again:
  it bounds what the model reads. The count is queued for the disk before the
  text goes out; a run that takes no text costs none. What is over waits for
  the next day, and so does everything if the count does not read. After a failed
  write nothing goes out until one succeeds (`count_unsaved`).
- **Process:** a process group of its own, ended whole when the command ends,
  at the timeout, when key, command or switch change, and when the workspace or
  the node closes. What leaves the group (`setsid`) is not held, nor is
  anything after a kill or a forced stop of the node. It inherits the node's environment as
  the wake command does, without the `MOLT_WAKE_*` names; its output is closed.
- **Wake:** after OK, a release or the switch going off, for what this opened,
  once each. It stays owed until the agent's command got going (it ran 5 s, or
  ended with anything but 126 or 127, so also with the shell's own exit 2), over a
  restart too; a workspace closed
  before that was noted wakes a second time. A vote on a message that follows up a request wakes
  and is listed once that request passed.

### Member view

Sample data:

```text
  [All 48]  [For me 5]  [Closed 31]
  12 Waiting    5 Discussion / vote     28 Done     3 Discarded
  [Search …]  [Status ▾]  [API key ▾]  [Both directions ▾]
 --------------------------------------------------------------------------
  Received ↓     Request           │ Request             │ Answer
  10:42  #c41e   Data analysis     │ External content    │ ▸ Answer v2 · B
▸ 10:35  #9b07   Check report      │ Please check the    │   Answer v1 · A
  10:27  #5da2   Compare sources   │ report …            │ [Compare]
                                   │ [report.pdf]        │ We found three …
               1-3 of 48  ‹ 1/16 › │                     │ [2 of 3 needed]
```

- **Views.** "All" opens first. "For me" holds what this seat can do: its vote
  is missing, a check was rejected or failed and may be repeated or released,
  no answer is up for a vote. "Closed" holds done, discarded and ended ones.
  Each view keeps its own choice of status or category; search, key and
  direction count in all three. The counts are the engine's (`ListView.picks`).
- **Statistics.** Four clickable tiles filter "All"; a second click clears. In
  a very low window the list of states beside the search stands in for them.
  Counts cover all pages within retention. Search and key filter affect them,
  the status filter does not. A request counts once. "Discarded" counts only
  discard decisions; withdrawn ones are filterable and in no tile, their number
  is in the member MCP.
- **Categories** (`pick`, counted in `picks`). My vote is missing; check needed:
  open, its text rejected or not checkable; without an answer: open, no open vote
  on an answer (an approach alone is none, a request being withdrawn is left
  out); for me: any of these, each request once; closed: done, discarded or
  ended. Counted before paging; key, direction and search affect the counts, the
  status filter and the category do not. An MCP caller searches no withheld
  text, so no count tells of one.
- **List.** Header click sorts. Filter, search and sort apply before paging. The
  dividers move by mouse and arrow keys; the parts scroll separately. A narrow
  list has two lines per request.
- **Missing data** is never shown as nothing: loading, not readable (with a
  retry), not synchronised, no hits (with a reset that keeps the order), and
  only then the empty view and its next step. A failed refresh keeps the rows
  and says they are old; an empty view then reads as not readable. Rows and
  pages appear only with the answer to the question on screen, counts with one
  to the same search, key and direction. Details that
  could not be read anew say so, count as hidden from agents and offer neither
  release nor another check.
- **Dialogs.** An answer closes only the opening it was sent from, and only if
  nothing was typed since. A new secret has a dialog of its own, in its own
  republic; it waits there, while the program runs, until it was closed.
  What belongs to a republic leaves the screen as soon as the session changes to
  another, before that one's data is read.
- **Side by side.** Where list, request and answer each have their least width
  (310, 370 and 464 px at normal font size, growing with it) they stand in
  three columns, else the details lie below the list. Selection, version, draft
  and scroll position survive the change. A message the DAO sent has no answer
  column. `Consulate.three-columns` in `theme.slint` turns it off.
- **Keys and requests.** A key's details lead to its requests, by the whole key
  id; a request opens its key in the table, on the page it stands on. "Previous view" restores filters,
  order, page, selection and scroll. Each republic comes back as it was left,
  until the program ends.
- **Live updates** keep the selection by request id and move neither focus nor
  scroll position. A new proposal does not replace the version being voted on,
  and a version chosen by hand stays. A vote counts only on the card it was
  pressed on; cards that take another's place rest for half a second.
- **Details** show request and answer with text, JSON and files, drafts clearly
  apart from released answers. "Propose answer" is highlighted until an answer
  is up for a vote; follow-up and discard stand under "More actions".
  The external preview shows only status and the released or proposed version.
  Above them the way (received, decision, release, pickup) and what is
  waited for, the most urgent first.
- **Client text** is marked "External content". Beside that stand its check and
  whether agents see it. "Release for my agent" holds for this seat only.
- **Versions** are a list with kind, author, state and whether this seat's vote
  is missing; a choice brings its vote. Votes on no version stand apart. Two
  versions can be compared line by line, text and JSON apart, at first the shown
  one and the one before; two lists change the pair, "Show" leads to each whole
  text. No vote is offered meanwhile. Past 300 lines, or 600 characters in one,
  it is cut and says so. A version that comes in meanwhile goes to the end of
  the choice.
- **Discussion and vote** show the exact proposal, votes with reasons and the
  threshold. "Back to list" and Esc restore filter, sort, page, scroll,
  selection and focus. A short note says if the request left the filter; for a
  search only where all hits fit on one page.
- **Keyboard.** Tab reaches buttons, checks, dropdowns and dividers and shows a
  ring; Enter or Space presses, once per press. The request list is one Tab stop,
  Up and Down move the selection. A dialog keeps Tab, Escape closes it. A button
  whose row comes to stand for something else loses the focus.
- **States to show:** not synchronised (voting paused), seats online and needed,
  files pending, file not available, expired, paused.

## Acceptance scenarios

- **Member MCP.** Without a GUI a member proposes a key, checks and discusses a
  request, proposes an answer (with an attachment once files exist) and follows
  the decision. Others vote in GUI or MCP and see the same state.
- **Interface switch.** Submit over MCP at A; after synchronisation (and, for
  files, replication) read status and result over REST at B, and the reverse.
- **Confidentiality.** At an honest instance another key can neither read nor
  withdraw the request. No key shows discussion, votes, drafts or descriptions.
- **Consensus.** A rejected proposal keeps the request open. A decided answer, a
  discard or a confirmed withdrawal closes it. After synchronisation all
  instances show the same closure, also when withdrawal and decision raced.
- **Limits.** With 4 open and a limit of 5, a synchronised instance accepts one
  more. Two instances out of contact may each accept one; after synchronisation
  the key shows "6 of 5" and takes nothing more. An identical retry causes no
  second wake.
- **Wakes.** A seat with `external` off is woken neither by a request nor by a
  vote on it.
- **View.** After a vote on page three and a live update, going back lands at
  the same place in the filtered list.
- **Message from the DAO.** Without any request a member proposes a message to a
  key; after the vote and the release the client finds it in its queue at A and
  at B, confirms it at A, and B no longer lists it. Another key never sees it.
- **Retention.** Each seat drops request, result, discussion and votes from view
  and store together, 3 days after its recorded close time. Hash and ids remain.
  An equally old open request stays. Known limit: an instance that slept from
  before a decision until after its retention period releases it on waking and
  keeps it for one more period.

## Release rule

An answer leaves when its block is final, or after a bounded wait of about 10
minutes, counted only while the seat runs and no fork is open. Also governs
[Diplomacy](../diplomacy/diplomacy.md). If the block is displaced after that, the decision
returns to the vote and the client may hold an answer the chain no longer
carries. The vault bounds a comparable wait at 24 h
(`crates/molt-engine/src/vault/grant.rs:29`).
