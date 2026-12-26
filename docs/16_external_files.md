# Files in Consulate and Diplomacy, and the DAO logo

**Status: PLAN, 2026-12-25, for v0.2.2. F1 and F2 are built ("As built" at the end); F3 to F6 are not.** Open entries "Files" of
[Consulate](11_consulate_remainder.md) and "Files", "logo" of
[Diplomacy](12_diplomacy_remainder.md).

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
   `molt-ext-files-v1`; the refusal names the seats that lack it. A restore checks it like the
   other capabilities. What was taken in before goes on being distributed, voted on and delivered.
3. **Size.** The limit in force (per API key, per partner) covers text, JSON and files
   together; text and JSON stay within 64 KiB. At most 8 files. Hard maximum 50 MB.
   The Consulate's limit stays 64 KiB until a vote raises it, because the default is part of
   the folded state; the window suggests 5 MB.
4. **Space.** Each seat keeps at most `external_files_bytes` (default 2 GiB), of it
   one key or partner at most a quarter. Full means refused at the door and for a partner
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

## Between the seats (one DAO)

- Record key `R = HKDF-SHA256(salt of the record, "molt-ext-files-v1")`, content key of a file
  `K = HKDF-SHA256(R, sha256)`, series id derived from the same.
- The seat that took a file in publishes the series; any seat that holds it whole may
  answer a `PieceWanted`, elected like a mirror. Priority over mirrors, behind chat and
  governance. 5 MB take about 29 minutes at the default pace; the window shows progress.
- A record with files travels first and shows "files under way".

## Consulate door

| Call | |
|---|---|
| `POST /v1/files` (raw body, `Content-Length` required) | `{"sha256", "size"}`; kept one hour for this key until a request names it |
| `POST /v1/requests` with `files: [{"name", "mime", "size", "sha256"}]` | an accepted identical request is recognised first, from its stored metadata; only a new one needs its uploads, made at this same door |
| `GET /v1/answers/{answer_id}/files/{sha256}`, `GET /v1/messages/{id}/files/{sha256}` | the bytes, as attachment; only of the answer or message released now, never of a draft or a displaced one |
| MCP `file_upload`, `file_download` | base64, at most 1 MiB of file; larger ones over REST |

Body cap: the key's limit, applied after the key check. Streams to disk, hashes on the
way. Staged bytes count against the space rule and are bound to the key. An
identical retry uploads nothing twice. Answers without files stay byte-identical.

## Between DAOs

- The signed statement stays as it is: its content digest covers name, type, size and hash. **A new
  envelope kind** carries text, JSON, the file list and `R` (never the salt itself); `Inbound` gains both
  as additive fields, and the digest is checked over all parts. With files the statement's content value is
  `SHA-256("molt-dip-files-v1", content digest, SHA-256(R))`, so nobody can hand two receivers different keys. Messages without files go out
  byte for byte as today.
- Pieces travel in the mailbox lane as envelope kind `file piece` (message id, file index, piece
  index, payload under `K`), under the same tags and proof, unsigned. A build that does not know a kind drops it.
- **Ability of the partner.** An unsigned envelope `abilities`, bound to connection and card revision,
  goes with every repeat of card and confirmation, also to say "none"; a counter in it lets an older one
  never replace a newer; asked for again when older than 7
  days, not trusted after 30. Without it no file can be proposed to that partner: "partner cannot take files yet".
  It decides nothing else.
- The seat whose turn it is sends message, then pieces, within the partner's reading rate and
  our relays' budget. The partner asks for what is missing by `file want` (message id, ranges) at most every
  10 minutes; unasked repeats after a day, until the receipt.
- The two listening seats stay two. Each piece they took in and checked against the key can be asked for by the other
  seats at once, so two halves make a whole; what is whole goes out as the
  internal series of the section above, with the handler that serves mandatory vault payloads as
  the model.
- The receipt follows rule 1: each seat signs only for files on its own disk.

- **A bridge** ([bots](17_bots_and_customers.md)) uses `/v1/files` too, and its events carry files like requests. An event that
  names a file no longer staged gets `file_missing` and the bridge uploads again. Each file is a delivery part of its own.

## Logo

- `card.logo` = SHA-256 of the DAO's logo as the chain holds it, when the profile says
  `logo: true`. Checked for every card, not only at switching on: the block of the image has to be final
  like the profile's, format and size have to fit, otherwise the card goes out without a logo.
- The image travels in an unsigned envelope `logo` beside the card, at most 200 KB, and is
  used only if it matches the hash of a card we verified. Over that the profile says
  "logo over 200 KB". A build that does not know the kind drops it.
- Shown re-encoded from a bounded decode (PNG, JPEG, WebP), never SVG, always beside the name
  and never instead of the number. A changed logo needs a new card, no vote of the partner.

## Steps

| | | Needs |
|---|---|---|
| F3 | Consulate door REST and MCP, client guide | |
| F4 | mailbox kinds piece, want, abilities, logo; receipts | |
| F5 | member tools and pre-check of names | S9 |
| F6 | window: attach, progress, preview, save, logo | F4, F5 |

Tests first per rule. Hostile cases still open: 8 full files from one partner, a partner on an
older build, decompression bombs. End to end: two DAOs
over the test relay, one seat late, one restarted.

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
- **Uploads** wait an hour for their record, four at once per key or partner. A restart drops them. Once an upload is
  over its writer gets `TimedOut`, and its room is taken until the writer let go.
- **Between seats** (`engine/ext_store/carry.rs`). The seat that took a record in queues one publish job per
  file, and none for a file another record here already named: who misses it asks. The job outlives a restart and ends
  with its record. The others fetch two files per store at once, oldest record first, from the time the record was
  taken in. A fetch begins anew after 10 minutes without a piece, and when its record or the relays change; what is
  on the disk stays. After 90 s without a piece of this file a seat asks; whole holders answer, the first by name at
  the first want, the next at the second. Only the whole file with the right hash counts.
- **Turns** (`net/trickle.rs`): the wiki or vault base a seat waits for; vault payloads and pieces somebody asked for;
  whole files from outside; other whole series. Every fourth turn goes to the ones behind, so nothing starves.
- **Memory:** a fetch or publish holds one piece and the manifest (32 bytes per piece), whatever the file's size. Hostile
  members add at most 64 manifests (2.8 MB) and 2 MB of pieces per fetch. 50 MB from one seat to another in one
  process: 28 MB more at the peak (2026-12-26).
- **Names** from outside are not in a view while the check is on, except in the window.

For the next steps, all generic over the store (`Consulate`, `Diplomacy`):

| Function | For |
|---|---|
| `ext_file_begin(group, ours, size)` | room and a ticket; then `ExtBlobs::stage(size)`, `push`, `finish` off the actor |
| `ext_file_staged(ticket, blob)` | ends the upload; `None` gives the room back |
| `ext_put(records)` | takes the record; refuses without the ability of every seat or a file it names |
| `ext_file_read(store, root, record, sha256)` | reads a whole file; who may have it is the caller's to decide |
| `ext_files_unready()` | the seats that cannot take files |
| `ext_files_publish(store, record)` | hands on what became whole here another way, each file once |
| `FileBook::wanted()`, `landed(..)`, `ExtBlobs::resume(..)` | pieces that come over the mailbox |
| `file_plane::ext_files_key`, `ext_file_key`, `ext_file_series` | `R`, `K` and the series |

- F3 raises the text check in `consulate/client.rs`: it still caps the whole request at 64 KiB.
- F4 gives `DipRecord::attached` the files of an `Inbound` with its `R` and passes them to
  `whole_bytes` in `dip_admit`. `ext_put` wants the files whole: a message that comes ahead of them needs
  its own way in, and its listening seat must keep the internal fetch off the part it writes to.
