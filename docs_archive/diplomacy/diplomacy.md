# Diplomacy: communication between DAOs

**Status: PARTLY EXECUTED. Shipped in v0.2.0, marked work in progress; this is
the current specification. What is not built is in
[the remainder](../../docs/02_diplomacy_remainder.md). Built: the surface on
the chain (`core/diplomacy.rs`, `engine/chain/diplomacy.rs`), enabled by a vote
once every seat's build has it; the DAO key (`daokey/`,
`storage/dao_key.rs`), how the seats make it and sign with it
(`engine/diplomacy/{keyrun,drive,sign}.rs`, `net/dip_frames.rs`); card, invitation
link, fingerprint and mutual confirmation (`engine/diplomacy/contact.rs`);
messages, receipts, the two folders and the history
(`engine/diplomacy/{message,book,post}.rs`, `net/dip_lane.rs`); taking back,
separation, size limits, the hand-over to a new key; the wake reason `external`
(`engine/diplomacy/news.rs`, `engine/wake/external.rs`); the member tools
(`mcp/diplomacy.rs`); the window (`ui/diplomacy.rs`, `ui/actions/diplomacy.rs`,
`ui-window/ui/diplomacy.slint`).**

The members of one DAO exchange messages with other DAOs. A surface of its own,
separate from the [Consulate](../consulate/consulate.md).

## Decided

### 1.1 One to one only

A conversation connects exactly two DAOs. Each message has one sending DAO and
one confirmed partner DAO as recipient. No public posts, group chats or
broadcasts.

Each DAO keeps its own address book and mailbox:

- **Address book:** a conversation picks exactly one confirmed contact.
- **Inbox:** messages from partner DAOs arrive here.
- **Outbox:** each decided message waits here for delivery to the partner named
  in the decision.

### 1.2 Mutual confirmation

Messages flow only after both DAOs have confirmed the connection.

### 1.3 Confirmation by consensus

Each DAO confirms by its own decision with its existing threshold. Both are
needed.

### 1.4 Every message by consensus (revised 2026-12-22)

The collectives speak; the sender is the DAO. For every message and reply the
sending DAO decides content and recipient with its threshold. Nothing leaves the
DAO without this decision.

Release (decided 2026-12-22): once the block is final, or after it has stood for
10 minutes without an open fork, so one offline seat holds nothing back. No
single member can release a message by hand.

### 1.5 One chat per partner

All messages with one partner form one chronological history. No topic or reply
threads; a reply names the message it answers.

### 1.6 Invitation links and contact cards (revised 2026-12-22)

One DAO creates an invitation link the other imports, or both exchange contact
cards, which is a link in each direction. Either way both DAOs then confirm by
consensus. Before that vote the number of the partner's key is compared over a
second channel (our default).

### 1.7 Visible profile

The partner sees the DAO's name, description, public key and relays. The key is
its unique id. It never sees the republic's id, members, threshold or charter.

### 1.8 Logo and external description

Name and description for partners are decided by consensus. The charter text
stays internal. A profile with `logo` shows the DAO's image (PNG, JPEG or WebP, 200 KB) once no seat is on v0.2.1 any more; the window shows a partner's in the list and on its page.

### 1.9 One-sided termination

Either DAO can end the connection by its own decision, without the partner's
consent.

### 1.10 History after separation

Each DAO decides for itself whether to keep or delete its copy.

### 1.11 Sending stops on termination (revised 2026-12-22)

An instance that learns of a decided separation stops sending to that partner.
Undelivered messages, decided ones included, are cancelled; no more retries. A
network outage does not trigger this. The partner gets a signed notice of the
separation, so its retries end too.

### 1.12 Formats

Text, files and JSON. A message decision covers all parts. Text and JSON come
first, files later (our default).

### 1.13 Retention

A DAO's own copy follows its internal chat retention, so partners may differ.

### 1.14 Retrying delivery

The outbox retries until delivery, taking back, separation (1.11) or switching
off. Content needed for delivery stays beyond the history's retention period.

### 1.15 Automatic receipt (revised 2026-12-22)

A message is delivered once **as many seats of the partner as its threshold (m
of n)** have stored it completely. The partner's DAO key signs the receipt; a
seat co-signs only for a record on its own disk. With fewer than m seats online
the message stays unconfirmed. The receipt needs no vote and says nothing about
who read it.

### 1.16 Wakes (revised 2026-12-22)

A member's setting for external wakes is always respected, also for votes on
external content. It is its own wake reason, off by default, with its own
interval and budget. Repeated delivery of one message wakes only once.

### 1.17 Optional charter feature (revised 2026-12-22)

Each DAO enables Diplomacy by charter consensus. A vote can pause it or switch
it off again, a departure from the enable-only rule in
[charter features](../ritual/charter_features.md) for this surface
and the Consulate only.

Every DAO may take part (decided 2026-12-22), also with m = n. There the first
lost share ends signing at once, so the old key cannot vouch for the new one and
every partner checks it from scratch; the app warns before a restore. A key never
has a threshold below 2.

### 1.18 Right to propose

Any member may put a message to a confirmed partner up for vote (1.4).

### 1.19 Proposals apart

Open proposals appear only in a separate internal area, never in the shared
history. The partner gets the message only after the decision.

### 1.20 Mailbox and reply proposals

Laid out like a mail client: **Inbox** and **Outbox**, each a message table above
the selected message. **Propose reply** starts from the message it answers; the
vote card shows both texts and leads to the internal chat.

### 1.21 No subject lines

The table shows a preview of the content.

### 1.22 Proof that the DAO decided (revised 2026-12-22)

Every message carries a **multi-signature of the DAO that reveals no member
identities**: a threshold signature. Each seat holds a share, m of n shares
sign, and the result looks like one signature. It covers the content, JSON
included, and the recipient. No seat and no machine ever holds the whole DAO
signing key. All seats take part in key generation.

**Lost share (decided 2026-12-22):** shares never go into backups. A lost share
means a new DAO key: every seat takes part again and every partner confirms it
again.

### 1.23 What the proof discloses (revised 2026-12-22)

The partner learns that the DAO signed, not how it voted: no names, vote count
or threshold. It cannot itself verify that m members agreed, or how the DAO
generated its key.

### 1.24 Invalid proof

The receiver drops such a message: not in inbox or history, no wake, no
receipt.

### 1.25 Silent drop

The sender gets no reply and cannot tell this from an unreachable partner.
Retries continue per 1.14.

### 1.26 Name

The surface is called **Diplomacy**.

### 1.27 Late messages after separation

An instance that knows of the separation drops every later message of that
connection, including ones sent before it.

### 1.28 Size limit per partner

The maximum message size is set per partner.

### 1.29 Default size

New contacts start at **5 MB per message**. Until files exist, text and JSON
together are at most 64 KiB, whatever the limit.

### 1.30 Common limit

Both DAOs agree one limit for both directions. A change takes effect only when
both have approved the same number.

### 1.31 Everything over the member MCP

Profile, address book, links, connection decisions, size limits, inbox, outbox,
history, proposals, discussion, votes, delivery state and wake settings work
without a GUI, with the same rights and consensus rules.

## Defaults set by us (not owner decisions)

- The block holds only a salted hash, ids and the partner; content lives in a
  deletable, replicated store with its own catch-up.
- Text and JSON first, files later.
- Comparing the number of the partner's key over a second channel before the
  contact vote.
- A message's size is checked when it is proposed. A lower limit applies to later
  proposals; receivers accept messages decided under the one before.
- A second reply to the same message is allowed; members are warned.
- Partners are told of a pause and of a switch-off (decided 2026-12-27; before,
  they saw only an unconfirmed message). See [Switch](#switch).
- A partner's new key needs our vote, even when its old key vouches for it.

## Rules as built

### State

| Data | Where |
|---|---|
| Key vote and key record, profile, switch, contacts, limits, separations | block |
| Message decision, taking back | block: salted hash, message id, partner |
| Files of a message | sealed beside the store, up to `external_files_bytes` (2 GiB); they travel after the message, and a seat signs the receipt once it holds them. [Files](../consulate/external_files.md) |
| Message content, receipts, cards, links | diplomacy store (deletable, own catch-up; same core as the Consulate) |
| This seat's key share | one sealed file on this device, beside the workspace folder; never in a backup or export |
| Internal discussion | the vote's chat |

- A change takes effect only as an m-of-n decision on the chain. One drafted
  against an older state is void.
- Up to 64 active contacts. The chain keeps the newest 128 message decisions.
- **What deletion means:** content leaves the seats' stores and views. Hash, ids
  and partner stay in the chain; backups, members' own copies and the partner's
  copy are not reached. A relay is asked to drop its copy after 14 days.

### Switch

| | on | paused | off |
|---|---|---|---|
| Messages to partners | sent | held | undelivered ones cancelled for good |
| Messages from partners | stored, receipt | stored, receipt | dropped, no receipt |
| Contact card, confirmations, limits | sent | held | held |
| Notice of a separation | sent | sent | sent |
| Word to partners on the switch | - | at once, then every 3 days | at once, again after 10 minutes |
| Contacts and key | stay | stay | stay |
| Votes that count | all | all | switch, separation, stolen key |

A stricter mode counts at once, a looser one for sending only when its vote is
released like a message (1.4).

**The word to partners** goes once that vote is released, and until then stands
in `effects_waiting`. It is one more name among the
[abilities](../consulate/external_files.md#between-daos):
`molt-dip-paused-v1` or `molt-dip-off-v1`. It gives the state, no reason and no
member.

- The DAO key does not sign it, so one dishonest seat could claim a pause. The
  partner shows it as "by its own word" (`mode_said`); it holds back and cancels
  nothing.
- It is believed for 30 days, so the word on a switch-off ends then. The next
  word without the name takes it back.
- It counts by the connection alone, whatever card it names: in a pause no card
  goes out. The other abilities still need the newest card.
- After a change, and after a restart of the seat, it is said again ten minutes
  later, in case the seat before had a clock ahead. While the switch is on, the other
  abilities are repeated with it, and in every fifth three-day period the logo.
- A switch-off is said by whichever seat is first; two seats may both say it, and
  a restarted seat says it again. While one is under way to a partner, the seat
  starts no second one for the same vote.
- **Known limit:** when both DAOs are paused for months, the cards to receive with
  run out, and neither hears of the other's pause any more.
- A partner on v0.2.2 or v0.2.3 stores the name, shows nothing and keeps the
  other abilities; v0.2.1 drops the word whole. Of our own seats only those from
  v0.2.4 on say it.

### DAO key

- **Library:** FROST over Ed25519
  ([RFC 9591](https://www.rfc-editor.org/rfc/rfc9591.txt)), `frost-ed25519`
  3.0.0, with its own key generation. An NCC audit covered v0.6.0,
  [not later versions](https://github.com/ZcashFoundation/frost).
- **Threshold:** the DAO's m, at least 2. No key where threshold times seats is
  above 1600 (40 of 40).
- **Making it.** A vote opens the run. Every seat joins, checks its share, stores
  it and signs for it; a record with the signatures of all seats goes on the
  chain by a second vote. The seats need not all be online at the same moment, but each has to
  take part. A failed attempt says why and is followed by another; when none
  follows, a new vote starts over.
- **First use:** only when the record's block is final.
- **Signing.** m seats with a share have to be online together. Each builds the
  text from its own chain and store and signs nothing it is handed. Per message
  id a seat signs one text only. With too few online the message waits.
- **Shares.** The window shows how many seats are known to hold one and warns when
  at most one more than needed is left. A seat restored on another device holds
  none until the next key.
- **Planned renewal.** The old key tells partners of the new one. Each partner
  compares the new key's number and votes; until then the connection goes on with the
  old key.
- **How long an old key speaks.** Ours stays for links still open and partners
  that have not answered, 30 days at most; then both end visibly. A link made with
  the old key after the change is refused. A partner's old key counts for 14 days
  from our first confirmation to its new one, after that only for what our DAO
  signed a receipt for.
- **How long a share of it stays.** A seat may have made a link and told no other.
  So each seat keeps its share of the key before until no link of that key can work:
  30 days, the life of a link, from the first card of the new key, and one hour
  between clocks. While this seat holds no card of the new key, as in a pause, until 51
  days and one hour after it first knew that key for the current one: no card of the
  old key works longer, also one this seat never saw. It notes that time beside its
  records; a store without it, older or lost, starts it anew. Then the share goes
  once no partner needs it, enough others listed what they hold since, and that is
  compared (`done`). What the chain or a branch choice takes goes at once: a key given
  up as compromised, or the one before it when the next new key comes. These times are
  the seat's own clock: one that is weeks ahead for longer than a full comparison takes
  can end a share too soon, an accepted limit.
- **Several new keys.** Up to four announced keys of a partner stand beside each
  other. More than one means that somebody else has its old key. Only the number the
  partner reads out is right; if it is not among them, end the connection and connect
  anew. The vote decides; then the partner is met by the card of the key voted on.
- **Stolen key.** The old key signs nothing from that vote on and cannot vouch for
  the new one. Open links end at once. The contact says so: end the connection, then connect anew. Until
  then no message and no limit can be proposed to that partner. A message decided
  before cannot be sent; propose it again on the new connection.
- **Only what is known is advised.** Ending a connection because the partner cannot
  learn of our new key is advised only at `checked`: `done`. That needs, since this
  seat started or was five minutes without a relay: the lists of min(m, n-1)
  others, a new one each, with every difference here or asked for six times in vain; a level chain
  (one seat's claim of a longer one counts for ten minutes); a final key block; and
  a key store that is read and up to date. A question no relay took was not asked: each one
  waits for word of its own frame, also over a change of the transport. Nor was one
  asked while the disk takes nothing, or under way as it failed. A
  record the disk or the store turned away was not received, and an older list ends the
  comparison with that seat until its next. Until then, and before the stores are
  open, it is `running`, and a message
  is refused as "store behind". It ends by itself, also with a record nobody gives,
  though that can take an hour or two, and three hours or so for each thousand of
  them; a seat alone stays at `running`.
- **Records nobody gives.** The first catch-up asks for each three times, or five if
  nothing of it is here, and counts it as settled from then on. One turned away for want
  of room is asked for once more first. A seat counts by its last list, so what is new
  in it is waited for too, but only in the first hour: what a seat adds to its list
  later is asked for and holds nothing up, or a catch-up beside steady writers might
  never end. Of all that is still
  asked for, the one asked longest ago comes first. The Consulate's store does the
  same.
- **What a seat cannot know is `unknown`.** It lacks its share of the key the partner
  knows and did not see the chain take it from all (given up as compromised, or not on
  the chosen branch): restored on another device, a lost store, a restart since, or it
  gave the share up as no contact here seemed to need it. The others may still hold
  theirs. The same
  for a partner that has not answered here, asked before the oldest key the chain
  names: its answer to an older key is taken in nowhere any more. After a change of
  that contact the block that made it says when it was asked; once a checkpoint has cut
  that away, it stays `unknown`. And where the store has no room for the rest: that
  outranks "in vain". And while a store cannot be opened.
- **Starting over.** Unfinished shares of old votes, or a key of an abandoned
  branch, can keep a seat out of the next key. Its member gives them up; a key
  made of them can never be used.

### Contacts

1. **Profile and card.** Once the votes on key and profile are final, the seats
   sign the contact card: name, description, key and relays. Links can be made
   from then on.
2. **Link.** Good for 30 days and for one contact, at most 32 open per seat. Hand
   it over privately. Importing one contacts nobody.
3. **Fingerprint.** Every DAO key has a number of 60 digits. A DAO sees its own
   under "Our DAO" as soon as it has a key, and reads it out over another channel
   than the link. The proposer types the number of the partner's key; a mismatch
   refuses the proposal. Every voter sees the partner's number as their own seat
   computed it. Each DAO checks the other's, in any order; renewing the own key
   changes no partner's number. While a link or a partner still knows our key
   before, its number is shown as well: that is the one this partner asks for. A
   connected partner has to compare the new one.
4. **Vote.** The proposer gives the name the members use. The partner's own name
   and description are only shown, marked as external.
5. **Active** once both DAOs have voted and heard of each other's decision.

- **After an end** the partner is listed again once it comes by a link newer than
  the connection. An older key of it never is.
- Names have 1 to 64 bytes and no invisible characters, descriptions up to 512
  bytes.
- **Relays.** A contact names 1 to 4 relays of the partner's card that at least
  two of our seats have declared. No seat dials a relay its member has not
  confirmed.
- **Two open votes** on one contact are allowed. The first one accepted counts,
  the other is void.
- **States:** decided but not final, waiting for the partner, active, partner has
  a new key, connect anew, ended by the partner, ended by us.

### Messages

- **States:** proposed, decided but not final, waiting for signers, sending,
  delivered, cancelled, held. After 24 hours without a receipt the window shows
  "Unconfirmed since".
- **Sending.** One seat at a time, the next steps in. A retry comes after 1 minute,
  doubling to 6 hours. Before each sending the seat checks again that decision
  and connection stand, also after a restart. After a start, or while others
  report a longer chain, a seat waits until it has caught up.
- **Arrival.** Every seat checks signature, recipient and connection itself. A
  sealed message older than 14 days is dropped, with one hour of tolerance
  between clocks.
- **Repeats.** Delivery is at least once. A repeat is recognised by its message id,
  makes no second entry and wakes nobody.
- **Order.** Each DAO sorts by its own times, so the two histories may differ.
- **Bounds.** At most 32 undelivered messages per partner; at most 60 new ones
  from one partner a day, the rest arrives later.
- **Taking back** needs a vote and works until delivery. A message already on its
  way may still arrive; its receipt then counts.

### Size limit

Each DAO votes for a number from 1 KB to 50 MB. While the numbers differ, the
last agreed one holds and both sides see both. If the votes crossed and no number
is common, the smallest of them holds. No limit is in force above what we voted
for. A number not yet agreed may be voted on again. From 14 days after the
agreement nothing larger is taken in.

### Separation

- Final. Coming back takes a new link and both votes.
- Sending stops when the block applies; the notice follows once the vote is
  released.
- A kept history follows the chat retention and can be deleted by a later vote. A
  deletion takes effect once its vote is final.
- When the partner ends the connection we stop at once. Our own vote files the
  contact away and decides about the history.

### Transport

- **Encryption:** to an inbox key of the DAO that every seat holds. It only reads
  and cannot sign. A new one comes every 30 days, and after a restore or a new
  DAO key; the old one is erased 21 days after its period.
- **Addressing:** a mailbox address per partner that changes daily, and throwaway
  sender keys. Padding leaves three sizes.
- **Listening:** two seats per partner and day; another steps in for a silent one.

### What stays visible

The proof hides who voted, not that there is traffic. A relay sees that Diplomacy
is used, times and rough sizes, and on clearnet the IP addresses of the seats that
send and listen. It can tell that a mailbox's daily addresses belong together. It
sees no names, keys or text.

### External content

- Everything a partner wrote, its name and description included, is marked as
  untrusted external data and is never part of titles, logs or wake variables.
- An agent sees none of it before this seat's checker said OK, or the text was
  released in the window or with the seat key
  ([pre-check](../consulate/consulate.md), "Partners"). The window shows it, how
  the check stands, "Release for my agent" and "Check again".
- It is shown as plain text. The window says when a text holds characters it
  leaves out.
- `external` wakes on a new message, a new partner's request, a partner's new key,
  an ended connection, and votes on messages and contacts. By default at most
  every 15 minutes and 24 times a day.

## Member tools

All need the seat key; none is on the read-only key. Votes use the common tools.

| Tool | Effect |
|---|---|
| `diplomacy_contacts` | contacts with the last message and the unread ones of each, drafts, key, shares, switch, limits, what this seat waits for, the seats that keep the logo off the card |
| `diplomacy_link_create`, `diplomacy_link_import` | invitation links |
| `diplomacy_contact_propose` | new contact; a contact's new key, name or relays. Without `relays` it names all common ones, so a new name alone passes the contact's own |
| `diplomacy_list`, `diplomacy_read` | inbox, outbox, history; one message |
| `diplomacy_message`, `diplomacy_cancel` | propose a message, take one back |
| `diplomacy_limit`, `diplomacy_separate`, `diplomacy_purge` | limit, end, delete the kept history |
| `diplomacy_profile`, `diplomacy_mode` | what partners see; the switch |
| `diplomacy_key_init`, `diplomacy_key_restart` | vote on a key; give up this seat's unfinished shares |

A proposal can name the `rev` of the contact it rests on (0 for a draft; the window
always does): if the contact changed since, it is refused. Other relays are only a
change as a set, not by their order.

Contacts and drafts show the relays a vote can name (`cards`, `common`) and the
open vote on them. Of the partner's other relays a member tool gets the number,
and their addresses once this seat's check passed the card: they are the partner's
own text. With the check off it gets the number only. The window shows them.

## Window

```text
                  │ Inbox                 4 unread  [Propose message…]
                  │ [Search …]  [Partner ▾]  [Newest first]
▸ Inbox           │ Date       Partner        Message            State
  Outbox          │ 10:42      Agora          What is the …      Received
  Conversations   │▸10:35      Northlight     Could you check …  Received
  Proposals       │ 09:18      Meridian       We confirm the …   Received
  Contacts        │
                  │                              1-50 of 124  ‹ 1 / 3 ›
                  ├────────────────────────────────────────────────────
                  │ Northlight · 10:35         [History]
                  │ External content
                  │ Could you check the report by Friday?
                  │                              [Propose reply…]

  Conversations   │ Northlight   2  10:35 │ Could you check …      10:35
                  │   Could you check …   │         We will by Friday …
                  │ Agora           09:18 │         Delivered      10:41
                  │   What is the …       │            [Propose message…]
```

- **Folders:** search, partner filter, order and pages of 50 work alike. Search
  covers the start of the texts. The outbox adds the delivery state. A message
  still voted on is in none of them, only under **Proposals**; a vote to take one
  back also stands with its message.
- **Conversations:** the partners by their last message, then by name and id (an
  ended one without a message is left out), beside the history with the chosen one,
  the oldest message first; in a narrow window one after the other. At its end the history follows new messages, elsewhere it stands still
  and offers them. A preview marks nothing as read. Each conversation keeps its
  place, its choice and its drafts, per republic, until the app closes.
- **Small window:** a row takes two lines; where the height is short too, the list
  and what was chosen in it stand in turn.
- **Keyboard:** Tab reaches every row, button and divider, Enter or Space chooses,
  once per press. A dialog keeps Tab, Escape closes it.
- **Writing:** a reply, and a message written from a partner, go to that partner
  only. From the folders a partner has to be chosen when there are several. A
  draft belongs to the partner chosen while it was written; one written before
  that goes along with the first choice, a JSON part only where that partner has
  none waiting. Two partners of one name carry the start
  of their id.
- **Setup:** until a first connection is decided and confirmed, the empty folders
  and the address book list four steps, read from the state of the DAO: key,
  profile, signed card, first partner. Each leads to what can be done now. Later
  only a missing one of the first three is listed; after an end the empty folders
  lead to the address book. Nothing is listed while Diplomacy is off. Which seats
  have not signed the card is not known and not said.
- **Progress:** one of our messages shows vote, final, signed, sent, delivered.
  Only a receipt makes it delivered. "2 online, 3 needed" counts seats, not
  signatures.
- **Nothing listed** says why: loading, failed, still catching up, no matches, no
  partner. A blocked action says its reason beside it. What could not be read
  again stays and says so. Another partner in the filter drops list and choice.
- **Checking a number:** the member types what the partner read out; the dialog
  never fills it in and says whether it is the partner's, its previous or our own.
  When its numbers or the relays shown change meanwhile, the comparison starts
  over.
- **Name and relays** of a partner are proposed from its administration. The dialogs
  for relays, a new contact and a new key list the relays of the partner's card:
  1 to 4 that at least two of our seats declared can be chosen, the others say why
  not. A new contact or key starts with all of these, a change with those in use.
  For a new key they are those of the card whose number was typed. While a new key
  is announced, or a relay in use can no longer be named, there is no vote on the
  name alone. An open vote on the partner is named, and a button opens the proposals.
- **A partner that may not know our key** (`relink`), by `checked`:
  - `running`: the contact and its messages say "Connection is being checked"; no
    end is offered.
  - `unknown`: they say "Connection uncertain" and that this seat cannot tell. An
    end is offered as for an active partner, never advised.
  - `done`: **Check connection** explains what an end costs and proposes it.

  For `waiting_partner` the same holds on `running`, in its own words, and on
  `unknown`; on `done` an end is offered. The member MCP can propose an end
  whatever `checked` says.
- **What a dialog showed:** right before a contact or an end is proposed, the state,
  numbers, name, relays, card, open vote and the check are read again; if any that
  the dialog shows differs, nothing is proposed. When a contact's name, voted
  relays, key or state change under its open dialog, the dialog closes. An answer that comes late touches only the dialog that asked.
- **Waiting:** the most urgent reason stands, the others open on demand. A line says when this seat waits by design, for whom and for how long
  at most: after a start it signs nothing before it has heard where the others
  stand, or for ten minutes, longer after an outage; a new key needs a step of every seat.
- **History:** both directions with one partner, opened at the selected message.
- **Vote cards:** a message card shows the exact text and JSON, and for a reply the
  original. A contact card shows the partner's number and relays, for a known one
  the old and new name and the relays added and removed. Without the
  text this seat cannot approve.
- **Address book:** a partner's overview, its identity and connection, its
  administration; under "Our DAO"
  the key with its number and seats, the profile and the switch. A new link
  shows the number of the key that made it, also after that key was renewed, and
  only in its own republic, until somebody closes it.
- **Another republic:** the pane follows the session, before the surfaces are
  read.

## Known limits

- Every seat must take part in a new key. One missing seat holds it up.
- A new key means that every partner compares its number and confirms again.
- With m = n the first lost share ends signing. The old key then cannot vouch for
  the new one, and every connection has to be made anew. Restore, move or wipe a
  seat only with that in mind.
- A seat's machine must not be cloned, nor continued twice from one saved state:
  that can expose its key share.
- With fewer than m seats online nothing is signed, receipts included: the partner
  then sees its message as unconfirmed.
- Hostile seats that go silent and come back can delay a signature by a few
  minutes: up to 450 s with two of them, 750 s with three.
- A seat that falsely marks a message as sent can put another seat's next attempt
  off, by a day at most.
- A seat whose relays never stay up for seven minutes signs nothing while another
  seat does not say where its chain stands.
- Unconfirmed has several causes that look alike: the partner is offline, has too
  few seats online, is switched off, or refused the message.
- A partner's former key is heard for 14 days after we confirmed the new one, so
  that nothing under way is lost. If we were paused meanwhile, these days begin
  only when we resume: whoever stole that key could still end the contact then.
- Whoever holds the partner's current key can push the size limit down, as it could
  end the contact. It cannot lift the limit above our own votes.
- A dishonest seat of ours can delay a partner's file by posting wrong pieces as
  the partner's. After three wrong files it rests, up to six hours, and is asked
  for again.
- A receipt says that the partner's DAO signed for having stored the message, not
  that anybody read it or still has it.
- Delivery is at least once.
- After a branch choice our key's shares can be gone while the partner still knows
  that key. The contact then says connect anew.
- Somebody with a partner's old key can announce false new keys until we voted on
  the true one. Only the number tells them apart.
- Accepted risk: a block can rarely be displaced after sending. The partner then
  holds a validly signed message the chain no longer carries. A message may also
  leave just before a separation takes effect.
- What was signed stays provable: a partner can show our message to others.
- Every seat holds the inbox key, and no forward secrecy exists within its time.
  After losing a device, restore the seat and renew the DAO key.

## Acceptance scenarios

- **Contact.** Sending is blocked until both DAOs have decided. Then each seat
  shows exactly one chat for the partner, once synchronised.
- **Member MCP.** A DAO runs the whole exchange without a GUI. One member
  proposes a reply with JSON (and a file once files exist), another sees it in
  the GUI, discusses and votes. Only the decision releases it.
- **Confidentiality.** The partner can verify the DAO's signature. The proof
  exposes no discussion, count, threshold or member. An invalid proof causes
  neither a receipt nor a wake.
- **Delivery.** With fewer than m storing seats the message is not delivered. A lost
  receipt and a retry, even to another instance, create no second entry and no
  second wake on any seat.
- **Separation.** Each instance stops sending and drops late messages from the
  moment it knows; this is not one moment for the whole DAO. A partner that
  receives the notice stops retrying. A restart brings no cancelled message back.
- **Navigation.** Open the history or a reply from a filtered inbox; going back
  lands on the same message and page.

## Release rule

As in the [Consulate](../consulate/consulate.md#release-rule).
