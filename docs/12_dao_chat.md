# Diplomacy: communication between DAOs

**Status: planning draft, 2026-12-22. Built: the surface on the chain
(`crates/molt-core/src/diplomacy.rs`, `crates/molt-engine/src/chain/diplomacy.rs`),
which no republic can enable until `DIPLOMACY_READY` is set, once key, contact,
messages, agents and window work end to end; statement bytes, store records and the DAO key's crypto
(`crates/molt-daokey`); how seats make the key, from the vote to each seat's
share (`crates/molt-engine/src/diplomacy/`, frames in
`crates/molt-net/src/dip_frames.rs`), and sign with it; card, invitation link,
fingerprint and mutual confirmation over relays; messages with outbox, inbox and
receipts; taking a message back and ending a connection; size limits; handing
a renewed key over to partners; the wake reason `external` for partners' news;
the history with a partner; their MCP tools. Open: fixes from a review, the
window.**

A surface of its own, separate from the [Consulate](11_consulate.md) and built
after it.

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
sending DAO decides content and recipient with its threshold. Only then may the
outbox send it. Nothing leaves the DAO without this decision.

Release (decided 2026-12-22): once the block is final, or about 10 minutes after
the sending seat applied it, so one offline seat holds nothing back.

### 1.5 One chat per partner

All messages with one partner form one chronological history. No topic or reply
threads.

### 1.6 Invitation links and contact cards (revised 2026-12-22)

One DAO creates an invitation link the other imports, or both exchange contact
cards. Either way both DAOs then confirm by consensus. Before that vote the
fingerprint is compared over a second channel (our default).

### 1.7 Visible profile

The partner sees the collective's name, unique id, logo and description.

### 1.8 Logo and external description

The profile uses the existing DAO logo. A separate description for partners is
decided by consensus. The charter text stays internal.

### 1.9 One-sided termination

Either DAO can end the connection by its own decision, without the partner's
consent.

### 1.10 History after separation

Each DAO decides for itself whether to keep or delete its copy.

### 1.11 Sending stops on termination (revised 2026-12-22)

An instance that learns of a decided separation stops sending to that partner.
Unsent messages, decided ones included, are marked cancelled; no more retries. A
network outage does not trigger this. The partner gets a signed notice of the
separation, so its retries end too.

### 1.12 Formats

Text, files and JSON. A message decision covers all parts. Text and JSON come
first, files later (our default).

### 1.13 Retention

A DAO's own copy follows its internal chat retention, so partners may differ.

### 1.14 Retrying delivery

The outbox retries until delivery or separation (1.11). Content and files needed
for delivery stay in the outbox beyond the history's retention period.

### 1.15 Automatic receipt (revised 2026-12-22)

A message is delivered once **as many seats of the partner as its threshold (m
of n)** have stored it with its attachments. The partner's DAO key signs the
receipt; a seat co-signs only for a record on its own disk. With fewer than m
seats online the message stays unconfirmed. The receipt needs no vote and says
nothing about who read it.

### 1.16 Wakes (revised 2026-12-22)

A member's setting for external wakes is always respected, also for votes on
external content: a partner message or a reply vote does not wake a seat with
external wakes off. It is its own wake reason, off by default, with its own
interval and budget. Repeated delivery of one message wakes only once.

### 1.17 Optional charter feature (revised 2026-12-22)

Each DAO enables Diplomacy by charter consensus. A vote can pause it or switch
it off again, a departure from the enable-only rule in
[charter features](../docs_archive/ritual/charter_features.md) for this surface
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

Laid out like a mail client: **Inbox** and **Outbox** on the left, each opening
a message table above the selected message. **Propose reply** in the detail pane
opens a view with internal chat and vote.

### 1.21 No subject lines

The table shows a preview of the content.

### 1.22 Proof that the DAO decided (revised 2026-12-22)

Every message carries a **multi-signature of the DAO that reveals no member
identities**: a threshold signature. Each seat holds a share, m of n shares
sign, and the result looks like one signature. It covers this content, JSON and
attachments included, and this recipient. No seat and no machine ever holds the
whole DAO signing key. All seats take part in key generation.

**Lost share (decided 2026-12-22):** shares never go into backups. A lost share
means a new DAO key: every seat takes part again and every partner confirms it
again.

### 1.23 What the proof discloses (revised 2026-12-22)

The partner learns that the DAO signed, not how it voted: no names, vote count
or threshold. It cannot itself verify that m members agreed, or how the DAO
generated its key.

### 1.24 Invalid proof

The receiver drops such a message: not in inbox or history, no wake, no positive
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

The maximum message size (text, JSON, attachments) is set per partner.

### 1.29 Default size

New contacts start at **5 MB per message** including attachments.

### 1.30 Common limit

Both DAOs agree one limit for both directions. A change takes effect only when
both have approved it.

### 1.31 Everything over the member MCP

Profile, address book, links and cards, connection decisions, size limits, inbox,
outbox, history, attachments, proposals, discussion, votes, delivery state and
wake settings work without a GUI, with the same rights and consensus rules.

## Defaults set by us (not owner decisions)

- The block holds only a salted hash, ids and the partner; content lives in a
  deletable, replicated store with its own catch-up.
- Text and JSON first, files later.
- Fingerprint comparison over a second channel before the contact vote.
- A message's size limit is fixed when it is proposed: a lower limit applies to
  later proposals, and receivers accept messages decided under the older one.

## Proposed design

Technical proposals for review.

### State

The [internal chat](../docs_archive/chat/chat_bus.md) reaches every member of
one republic and its channel names only filter; an external message must be
readable by the two DAOs only. A block cannot hold content: applied entries
outside a last-write slot survive every cut
(`crates/molt-core/src/chain.rs:702`), which would break 1.13 and 1.10.

| Data | Where |
|---|---|
| Contacts (pinned partner key), connection, separation, size limit, profile description, pause | block |
| Message decision | block: salted hash, message id, partner |
| Message content, delivery state | diplomacy store (deletable, own catch-up; same core as the Consulate) |
| Files (later) | file plane, holding mandatory |
| Internal discussion | chat, expiry tied to the proposal |

Hash, ids and partner remain after content expires.

### Key and signature

**Recommended: FROST over Ed25519**
([RFC 9591](https://www.rfc-editor.org/rfc/rfc9591.txt)). Verifies like one
signer. `frost-ed25519` 3.0.0 (MIT/Apache-2.0); an NCC audit covered v0.6.0
including DKG, [not later versions](https://github.com/ZcashFoundation/frost).

**Alternative: BLS threshold signature.** One message per signer and no
simultaneous presence, but weaker libraries: `bls12_381` declares itself
unaudited, `blst` is C and assembly.

- Signing takes two rounds: m share holders must be online together after the
  vote. Any m may sign; each checks the sealed block first.
- A seat that aborts a round forces a retry with other signers (or
  [ROAST](https://eprint.iacr.org/2022/550)).
- Nonces are never reused: RAM only, never in snapshots or backups.
- Use FROST's own DKG. From the treasury take only the pattern (transcript hash,
  persist then attest, n attestations): `dkg-pedpop` is dead upstream
  (`Cargo.toml:109`) and there is no resharing. Never reuse the purse key.
- The recovery phrase does not restore a share, and there is no share repair or
  refresh: 1.22 asks for a new key.
- Signed bytes: domain tag, both DAO keys, connection id, message id, digests of
  text, JSON and each attachment.

### Identity and first contact

- `republic_id` hashes name, m, n and all member keys
  (`crates/molt-storage/src/lib.rs`): an outsider cannot recompute it, and
  showing it lets anyone who knows the keys confirm m and n. The unique id of 1.7
  is therefore a separate contact id bound to the DAO key.
- A link or card can be swapped in transit: pin the DAO key, derive a
  fingerprint from both keys, compare it before the vote.
- Relays do not federate. The card lists relays; require one common relay
  confirmed by at least two seats per side. An import never makes a node dial an
  unconfirmed relay.

### Transport

- **Encryption:** HPKE to a DAO inbox key held by every seat. It only reads,
  which every member may do anyway; it cannot sign for the DAO (1.22). Per-seat
  encryption or a shared group would reveal the seat count. No forward secrecy:
  one leaked seat exposes stored traffic until rotation; rotate after every
  restore, announced under the DAO key.
- **Addressing:** a per-pair tag changing daily, throwaway sender keys.
- **Sending:** one elected instance, fallback by seat order; duplicates are
  harmless by message id.
- **Retries:** 1 min doubling to 6 h with jitter, reset when the partner is
  heard; re-publish before relay expiry.
- **Guards:** a per-partner inbound limit (agents of two DAOs could otherwise
  answer each other without end).
- **Size:** 5 MB takes about 29 minutes per hop at the default pace, over three
  hops (to voters, across, inside the partner). Voters need the file first.

### States and errors

- A rejected proof stays silent on the wire. The receiver logs a local,
  rate-limited notice; the sender shows "unconfirmed for N days" and can cancel
  by vote.
- Show: waiting for partner's approval, ended by partner, unconfirmed since,
  cancelled, paused, threshold unreachable.
- A reply carries the id of the message it answers, since messages can cross.
- Warn before voting when another reply to the same message is already approved.
- External content is handled as in the Consulate:
  [marked untrusted](11_consulate.md#external-content).

### Known limits

- A partner's former key is heard for 14 days after we confirmed the new one, so
  that nothing under way is lost. If we were paused meanwhile, these days begin
  only when we resume: whoever stole that key could still end the contact then.
- Whoever holds the partner's current key can push the size limit down, as it could
  end the contact. It cannot lift the limit above our own votes.

### What stays visible

The privacy promise covers the proof, not traffic. Relays see subscription
counts and IP addresses, so a partner running the common relay could estimate
the seat count. Fewer listening instances would reduce this at the cost of speed.

## UX draft

### Inbox and outbox

Inbox example, modelled on the
[Consulate member view](11_consulate.md#member-view).

```text
                  │ Inbox                      [Search …] [Partner ▾]
  New message     │ Received ↓ From            Preview
                  │ 10:42      Agora           What is the timeline …
▸ Inbox         4 │▸10:35      Northlight      Could you check the …
  Outbox          │ 09:18      Meridian        We confirm the …
  Proposals     2 │                              1-3 of 24   ‹ 1 / 8 ›
  Address book    ├────────────────────────────────────────────────────
                  │ Northlight · 10:35                    [History]
                  │ Could you check the report by Friday?
                  │ [report.pdf]
                  │                              [Propose reply]
```

- **Table:** search, filter, sort and paging work alike in both folders. Without
  text the preview shows a JSON excerpt or file names. The outbox shows
  recipient and delivery state. Open proposals stay under "Proposals".
- **Details:** full message with text, JSON and attachments; movable splitter,
  independent scrolling.
- **History:** opens the 1:1 chat at the selected message; inbox and outbox are
  two views of it.
- **New message:** pick a confirmed contact and draft a proposal.

### Reply proposal view

```text
  [‹ Back to inbox]                 Reply to Northlight · proposal 9b07
 ──────────────────────────────────────────────────────────────────────
  Original message                  │ Vote · 3 needed
  Could you check the report …      │ 2 approvals · 1 missing
                                    │ [Approve] [Reject]
  Proposed reply                    ├──────────────────────────────────
  We will check the report and      │ Internal chat
  get back to you by Thursday.      │ Mira   Is that date realistic?
                                    │ Leo    Yes, the check is running.
                                    │ [Write a comment …] [Send]
```

1. **Draft.** "Propose reply" takes the partner from the message and shows the
   original beside the draft. "Put to vote" fixes the version, JSON and files.
2. **Discuss and vote.** Members see the exact content, votes and threshold; the
   chat stays internal. Once released, the reply appears in the outbox. A
   rejection sends nothing.
3. **Return.** "Back" or Esc restores folder, filter, sort, page, scroll,
   selection and focus, also if messages arrived meanwhile.

## Acceptance scenarios

- **Contact.** Sending is blocked until both DAOs have decided. Then each seat
  shows exactly one chat for the partner, once synchronised.
- **Member MCP.** A DAO runs the whole exchange without a GUI. One member
  proposes a reply with JSON (and a file once files exist), another sees it in
  the GUI, discusses and votes. Only the decision releases it.
- **Confidentiality.** The partner can verify the DAO's signature. The proof
  exposes no discussion, count, threshold or member. An invalid proof causes
  neither a positive receipt nor a wake.
- **Delivery.** With fewer than m storing seats the message is not delivered. A lost
  receipt and a retry, even to another instance, create no second entry and no
  second wake on any seat.
- **Separation.** Each instance stops sending and drops late messages from the
  moment it knows; this is not one moment for the whole DAO. A partner that
  receives the notice stops retrying.
- **Navigation.** Open a reply proposal from a filtered inbox; after the vote,
  going back lands on the same message and page.

## Build order

1. Design document for key and wire format. Shared store core comes with the
   Consulate.
2. DAO key: DKG, record, signing, renewal. Largest and riskiest part;
   outside review recommended, no condition for shipping.
3. Smallest usable version: contact cards, fingerprint, two-sided confirmation,
   pause, `external` wakes, text and JSON within one relay event, inbox, outbox,
   member MCP.
4. Later: files, invitation links, negotiated limits, logo, search.

## Release rule

As in the [Consulate](11_consulate.md#release-rule). Accepted risk: a block can
rarely be displaced after sending; the partner then holds a validly signed
message the chain no longer carries, and a message may leave just before a
separation takes effect. A stable message id keeps a re-sealed decision from
duplicating it.

## Open technical questions

- Who signs the profile, confirmation and separation notice, and what if m share
  holders are not online together?
- Should competing reply proposals close when one is approved, as in the
  Consulate, or only warn?
- What does pause or switch-off do to the outbox and to incoming messages?
- How are limit changes proposed and agreed between the two DAOs?
