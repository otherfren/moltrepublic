# Files in Consulate and Diplomacy, and the DAO logo

**Status: CURRENT SPECIFICATION, built 2026-12-26 for v0.2.2.** Part of
[Consulate](consulate.md) and [Diplomacy](../diplomacy/diplomacy.md).

## What exists

- Signed layouts already carry files: `ExtFile {name, mime, size, sha256}` in
  request, answer, message and `DipContent`, inside the content digest a vote
  binds. The card carries `logo` (SHA-256),
  the profile `logo: bool`. **No signed layout changes.**
- Bytes between seats: series v2 (`net/file_plane.rs`), the paced publisher, the
  resumable fetch, `PieceWanted`. The vault already derives key and series of a
  payload from its record instead of sending them.
- Bytes between DAOs: the mailbox lane (`net/dip_lane.rs`), sealed events of at
  most 41,009 bytes, 14 days on the relay.

**Library verdict.** No new dependency: both transports are built and tested. An
external blob server is ruled out as in `file_transfer_nostr.md` §1.

## Rules

1. **All or nothing.** A record with files counts as held by a seat only once every
   file is on its disk and matches its hash. "Replicated", the vote on an answer,
   the release and a receipt all need that.
2. **Gate.** A file is taken in or proposed only while every seat's build declares
   `molt-ext-files-v1`; a member's refusal names the seats that lack it, a client only reads `files_unavailable`. A restore checks it like the
   other capabilities. What was taken in before goes on being distributed, voted on and delivered.
3. **Size.** The limit in force (per API key, per partner) covers text, JSON and files
   together; text and JSON stay within 64 KiB. At most 8 files. Hard maximum 50 MB.
   The Consulate's limit stays 64 KiB until a vote raises it, because the default is part of
   the folded state; the window suggests 5 MB.
4. **Space.** Each seat keeps at most `external_files_bytes` (default 2 GiB), of it
   one key or partner at most a quarter, and what members attach for it as much again.
   What no record names yet gets a quarter in all, and per key an eighth of its own quarter, but
   always one file. It goes with its key. Full means refused at the door and for a partner
   not acknowledged; nothing older is evicted.
5. **At rest** encrypted like the store's records; gone with the record they belong to
   (retention, purge, switch-off). Not in backups: a restored seat fetches them.
6. **Nothing is opened by itself.** A member saves a file or looks at a bounded
   preview (PNG, JPEG, WebP, plain text). SVG and everything else: name, type, size.
   Names lose path parts, control and direction characters before they reach a disk.
7. **Agents** (decided 2026-12-25). Names and types are outside text and go through the pre-check with
   the message. An agent gets the bytes of a file once the message passed **and** the file itself was let
   through, by one of two ways:
   - the seat's checker said OK to the file. It gets text files (plain, Markdown, CSV, JSON, HTML source) up
     to 256 KiB as text; any other type or size reads `not_checkable` and passes only the second way;
   - a release on this seat, in the window or by the MCP tool of the seat key: window and agents have the same
     rights. It holds for this seat, this file, and is logged with who did it. The read-only and the checker
     key cannot release.
   The refusal names both ways. The verdict is bound to the file's hash.
   A member who switches the check off opens files like texts, rejected ones too.
   While a file is rejected, agents do not get what members wrote about its request or message either, until
   it is released or passes a new check.

## Between the seats (one DAO)

- Record key `R = HKDF-SHA256(salt of the record, "molt-ext-files-v1")`, content key of a file
  `K = HKDF-SHA256(R, sha256)`, series id derived from the same.
- The seat that took a file in publishes the series; any seat that holds it whole may
  answer a `PieceWanted`, elected like a mirror. Priority over mirrors, behind chat and
  governance. 5 MB take about 29 minutes at the default pace; the window shows progress.
- A record with files travels first and shows "files under way".

## Consulate door

Built: [Consulate](../docs_archive/consulate/consulate.md), "MCP and REST" and the client guide.

## Between DAOs

- The signed statement stays as it is: its content digest covers name, type, size and hash. **A new
  envelope kind** carries text, JSON, the file list and `R` (never the salt itself); `Inbound` gains both
  as additive fields, and the digest is checked over all parts. With files the statement's content value is
  `SHA-256("molt-dip-files-v1", content digest, SHA-256(R))`, so nobody can hand two receivers different keys. Messages without files go out
  byte for byte as today.
- Pieces travel in the mailbox lane as envelope kind `pieces`, under the same tags and proof, unsigned. A build
  that does not know a kind drops it.
- **Ability of the partner.** An unsigned envelope `abilities`, bound to connection and card revision,
  is said by one seat every 3 days, and at once when our builds, our card or what we know of the partner changes, also
  to say "none"; the time in it lets an older one never replace a newer; nobody has to ask; not trusted after 30 days. Without it no file can be proposed to that partner: "partner cannot take files yet".
  It decides nothing else. A DAO that is paused or off names that here too
  ([Diplomacy, Switch](../diplomacy/diplomacy.md#switch)); that counts under any card.
- The seat whose turn it is sends message, then pieces, within the partner's reading rate and
  our relays' budget. The partner asks for what is missing by `file want` (message id, ranges) at most every
  10 minutes; unasked repeats after a day, until the receipt.
- The two listening seats stay two. Each piece they took in and checked against the key can be asked for by the other
  seats at once, so two halves make a whole; what is whole goes out as the
  internal series of the section above, with the handler that serves mandatory vault payloads as
  the model.
- The receipt follows rule 1: each seat signs only for files on its own disk.

- **A bridge** ([bots](bots_and_customers.md)) uses `/v1/files` too, and its events carry files like requests. An event that
  names a file no longer staged gets `file_missing` and the bridge uploads again. Each file is a delivery part of its own.

### Layouts (F4)

`L("molt-dip-encl-v1") L(kind)` and then the fields (`daokey/seal/enclosure.rs`). A signed envelope has 64 bytes in its second
field, the kind has one: v0.2.1 reads none of these and drops them.

| Kind | Fields |
|---|---|
| letter | statement, signature, text, JSON, file list, `R` |
| pieces | digest of the message's statement, file number, 1 to 7 pieces sealed under `K` (each names its own index). Seven fill the eight events of one sending; one alone takes two, as every part is padded to 40 KB |
| want | the same digest, up to 64 ranges of (file, first, end) |
| abilities | connection, card number, the partner's clock, names |
| logo | the image, at most 200 KB |

### In the store (F4)

- **Two new records**, abilities and logo of a partner: only the two listening seats hear them, every seat needs them.
  Abilities once per partner, the logo once per seat and partner; gone with the contact, signed by the seat. They count nothing in a vote and
  give an agent no right. Written and sent only while every seat declares `molt-ext-files-v1`.
- **The newest wins by what the partner signed, never by arrival.** Neither envelope is signed, the card is: abilities go
  by the card's number (its time), then the time they name themselves, then their bytes; one that names a time
  more than 10 minutes ahead of ours is refused and not kept, so the next one gets through; one about a card we do not
  have yet waits for it in memory; a logo stands only while the newest card names its hash.
- **The logo's size is one seat's word:** the partner signs the hash alone. So no seat's record takes the place of
  another's, and every seat that has the image makes its own. A seat fetches what any of them names; once the image is
  whole, files of the same hash and another size are not fetched. All seats keep the same records in whatever order they
  come, wrong ones included: a seat that refused one would differ from the rest and be offered it for ever.
- **The logo's bytes are a file** of its record and travel like one: in the record 200 KB would not fit. Its keys come from the
  digest of the partner's card, so every seat makes the same.
- **Going back to v0.2.1.** That build reads the index in one go, starts an empty store at the first record it does
  not know and removes every record its index does not list. Every root that holds one therefore lies in a folder of its own,
  `<store>/later/`, with an index of its own; that build looks into no folder there, however long it runs. The next newer build joins the two by
  root and record before it sweeps or counts anything. Seats that stay lose nothing either way. Our own messages with files
  lie there too: v0.2.1 knows their file list, though not the key that the digest of such a message covers, and would sign a
  statement that no partner accepts. It never sees them, so one that is not signed yet waits for the next upgrade,
  and a seat on v0.2.1 does not list them. The statement and the receipt of one that is signed lie in both parts: without
  them that build counts the message as undelivered, and it deletes them once the chain names the message no more. The copy
  beside the content brings them back; a receipt that came meanwhile is joined to it.
- **A seat on v0.2.1 among newer ones** is offered records it cannot read. It must not ask for ever nor hold the others
  up. While a seat does not read them, summaries name such roots for a day after they came, and later once a day, or
  when a seat that reads them catches up.

## Logo

- `card.logo` = SHA-256 of the DAO's logo as the chain holds it, when the profile says
  `logo: true`. Checked for every card, not only at switching on: the block of the image has to be final
  like the profile's, format and size have to fit, otherwise the card goes out without a logo.
- The image travels in an unsigned envelope `logo` beside the card, at most 200 KB, and is
  used only if it matches the hash of a card we verified. Over that the profile says
  "logo over 200 KB". A build that does not know the kind drops it. In the store it passes the same limits and the
  same decoding again: a seat does not trust the one that took it in.
- Shown re-encoded from a bounded decode (PNG, JPEG, WebP), never SVG, always beside the name
  and never instead of the number. A changed logo needs a new card, no vote of the partner.

## As built (F1, F2)

- **Records.** `FILES_MAX = 8`, 50 MB in all; records without files keep their bytes (pinned).
- **Shelf** (`storage/ext_blobs.rs`): one sealed file per key or partner, direction, hash and size,
  in pieces of 44,000 bytes. What a member attached and what came from outside are kept apart, so a
  client that names a hash learns nothing. Not in backups or exports.
- **Room** (`engine/ext_store/files.rs`). Both stores share it. An upload may fill nine tenths, so that the other seats have
  room for what one took in. A record gets room for all its files or for none; without room it is
  kept, reads "no room" and is not reported as held. A file costs at least 4 KiB.
- **On the disk.** Names and lengths are looked at every minute; every file is read whole after a start and then once
  a day, 64 MB at a time. One that is gone, cut short or changed counts as missing and is fetched again; until it was
  read after a start, its length alone vouches for it.
- **Uploads** wait an hour for their record, four at once per key or partner and direction, whatever names them. A restart drops them. Once an upload is
  over its writer gets `TimedOut`, and its room is taken until the writer let go.
- **Between seats** (`engine/ext_store/carry.rs`). The seat that took a record in queues one publish job per
  file, and none for a file another record here already named: who misses it asks. The job outlives a restart and ends
  with its record. The others fetch two files per store at once, oldest record first, from the time the record was
  taken in. A fetch begins anew after 10 minutes without a piece, and when its record or the relays change; what is
  on the disk stays. After 90 s without a piece of this file a seat asks; whole holders answer, the first by name at
  the first want, the next at the second. Only the whole file with the right hash counts.
  Other seats' lists of pieces (top records) get a turn each in the order they were first seen, over all attempts of a
  run of the program, and every fourth turn goes to one that had its turn: no number of later ones holds the right one up.
  A seat keeps 4,096 of them or 1 MiB a file.
- **Turns** (`net/trickle.rs`): the wiki or vault base a seat waits for; vault payloads and pieces somebody asked for;
  whole files from outside; other whole series. Every fourth turn goes to the ones behind, so nothing starves. Within
  each, and when fetching, keys and partners take turns first, then the files of each. A request its client took back
  goes out no more and is not fetched; who asks still gets it.
- **Memory:** a fetch or publish holds one piece and the manifest (32 bytes per piece), whatever the file's size. Hostile
  members add at most 64 manifests (2.8 MB), 2 MB of pieces and 1 MB of top records per fetch. 50 MB from one seat to another in one
  process: 28 MB more at the peak (2026-12-26).
- **Door** (`engine/consulate/files.rs`, `mcp/external/files.rs`). `WalletHandle::consulate_call` gives an
  `Upload` or a `Download` beside the answer, both plain channels of bytes. An upload is bound to the key and
  to nothing else, so a bridge's events can name it like a request does.
- **Names** and contents before the check: [pre-check](../docs_archive/consulate/consulate.md#pre-check).

## As built (F4)

- **Sending** (`engine/diplomacy/beside.rs`). The seat that sent the letter sends the pieces after it, seven every 8 s,
  read from the disk one enclosure at a time, and asks before each whether the message is still due. One message per
  partner at a time, the next one after it; cards, letters and receipts do not wait for it. Without a receipt all of it
  goes again after a day.
- **Landing** (`engine/ext_store/landing.rs`). The listening seat writes the pieces down as they come and keeps its fetch
  off the file until 5 minutes pass without one. Four enclosures of all files wait for the disk at most, the rest is
  asked for again. What it has whole goes out within the DAO, from the first of the two listening seats; the second does it
  after 5 minutes and 15 s a piece, unless the DAO's receipt shows by then that another seat has it. A restart forgets whose turn it was; the others then ask for the file. What the last look at the
  disk found is all that counts as here, and after a fault of the disk at the last step nothing does until the next look; of another content nothing does. A file whose pieces made up another one three times rests for 15 minutes, then
  for 1, 4 and 6 hours, and is asked for again after each; the count is on the disk, so a restart shortens nothing. The other seats'
  copy is fetched meanwhile.
- **Known limit:** any seat of ours knows the keys and can post wrong pieces as the partner's. It can delay a file that
  no other seat has yet, not end it. The hashes of the pieces in the letter would let a seat refuse each wrong one: a
  later step.
- **Want.** A listening seat asks after 10 minutes without progress, then half as often each time, down to every 6 hours. It is
  answered by the first listening seat of the partner, at the second want by the other as well. Questions about one message
  add up while files go out and for 5 minutes after an answer; what is still to come, or was just sent, is not sent twice. A
  file whose pieces no fetch has looked at since the start is left out of the question.
- **The daily limit** is one of each answering seat: of a message it sends at most four times the bytes a day, counted as
  they travel, every piece padded to 44,000. At most two seats answer, so a partner can get twice that. It counts in
  memory: a restart begins anew, which no partner can bring about. It protects a seat's own traffic, not a total.
- **Seats on v0.2.1** count for what a DAO says it can take, and are never the ones expected to send a word, an answer or
  the files on. Where one of them is a listening seat, the next one that knows these envelopes listens as well.
- **Between seats** a file nobody has whole goes out piece by piece without its manifest. The hash of the whole decides.
- **Logo:** at most 2048 pixels a side and 200 KB, PNG, JPEG or WebP, 64 MB while decoding. It goes along with the
  abilities when the card is new, and every 15 days. The image the newest card names goes to the disk
  first; of those no card names yet the last one waits in memory. The record names the card; when the next card names the same
  image, the seats that have it write their records anew, and it goes out no second time. An image the disk or the store fails
  on is tried four times more, after 1, 5, 30 and 120 minutes.
- **A new logo takes up to 10 minutes to go out:** a card's number is its slot of 10 minutes, so there is no second card in
  the same slot. Before that the image's block has to be final; after it the logo needs seconds.
- **Abilities and logo that no relay took** count as not said: the seat says them again after 1 minute, then twice as
  long each time, up to 6 hours.
- **The logo waits for every seat.** v0.2.1 signs cards without one, so a card names it only once every seat reads such
  records, or two texts would be signed in turn. One that is out stays while the profile shows it. `logo_waits` in
  `diplomacy_contacts` names the seats it waits for; the window shows them as it does for files.

## As built (F5)

- `external_file_add`, `external_file_save` and `files` in `consulate_answer`, `consulate_send` and `diplomacy_message`,
  one pair for both stores (`engine/ext_store/member_files.rs`). Copies run off the actor and end like a client's upload.
- A text file for the checker (256 KiB at most) is read on the actor when it is handed out, one a turn.
- A member's file is opened off the actor and copied from what was opened.
- Saving deletes nothing in the member's folder.

All generic over the store (`Consulate`, `Diplomacy`):

| Function | For |
|---|---|
| `ext_file_begin(group, ours, size)` | room and a ticket; then `ExtBlobs::stage(size)`, `push`, `finish` off the actor |
| `ext_file_place(ticket, blob)`, `StagedBlob::keep`, `ext_file_kept(ticket)` | ends the upload; `keep` runs off the actor |
| `ext_file_staged(ticket, blob)` | the three at once; `None` gives the room back |
| `ext_put(records)` | takes the record; refuses without the ability of every seat or a file it names |
| `ext_file_at(store, root, record, sha256)` | a whole file, to open off the actor; who may have it is the caller's to decide |
| `ext_files_unready()` | the seats that cannot take files |
| `ext_files_publish(store, record)` | hands on what became whole here another way, each file once |
| `dip_message_with(peer, text, json, files, reply_to)` | a message with files, staged under the partner with `ours` |
| `dip_takes_files(store, contact, now)` | whether that partner's builds take files |
| `dip_logo_at(peer)`, `read_logo(at, file)` | the partner's logo; read and checked again off the actor |
| `dip_logo_unfit()` | our image fits no card |
| `file_plane::ext_files_key`, `ext_file_key`, `ext_file_series` | `R`, `K` and the series |

## As built (F6), the window

- One list (`ui/files.slint`, `molt-ui/src/ext_files.rs`) for a request, a version, what the client
  sees, a message and its vote card. A line says name, type, size, state, check, and for one under
  way how much is here and about how long it still takes (`FileView::secs_left`).
- **Nothing opens by itself.** Bytes are read on Preview only, after a question that names the check's
  state unless the check let the file through. PNG, JPEG and WebP up to 10 MB by
  `molt_engine::outside_image`, plain text up to 64 KiB with hidden characters as `[U+...]`. The one
  exception is a partner's logo, through the same decoder.
- `ReadExternalFile` and `ReadPartnerLogo` are the window's alone: the check does not read what they
  hand out as an image. An agent saves with `external_file_save` and reads `logo` of a contact as a flag.
- Release and Check again act on the one file, for this seat. The window's published state and its
  toasts name no file.
- Saving offers the cleaned name, replaces nothing and opens nothing.
- Attached files belong to the API key or partner they were taken in for. The engine keeps an upload
  for an hour; after that the dialog asks to attach it again and keeps the text. Files alone may be sent.
- A vote on a version or message stays shut until all its files are here, and says so.
- The logo stands beside a partner's name, in the address book and its details. The profile says why
  ours is not shown yet.
