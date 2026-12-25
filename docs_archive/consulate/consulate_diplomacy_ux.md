# Consulate and Diplomacy windows: implementation plan

**Status: EXECUTED (2026-12-25).** Planned on baseline `bbb46134`. The windows as
they ship are described in [Consulate](consulate.md), "Member view", and
[Diplomacy](../diplomacy/diplomacy.md), "Window". This is the plan they were built
from; where the build differs, see "Differences from the plan".

Consulate shows members which requests need their participation. Diplomacy shows
the exchange with a partner in context. Both views distinguish what I can do
myself, what the DAO has to decide and what the system is waiting for.

Basis: the two specs, the [pre-check](client_text_precheck.md) and the analysis of
the window code and GUI tests.

## Order and dependencies

S mainly concerns presentation, M covers several states or layers, L covers new
data queries or navigation.

| Done | Package | Prerequisite | Size | Acceptance goal |
|---|---|---|---|---|
| [x] | P1 Connections after restore | - | M | No premature advice to disconnect |
| [x] | P2 Origin and local check | - | S | Unambiguous visibility for agents |
| [x] | P3 Orientation and actions | P2 | M | Empty lists and blocked actions explain the next step |
| [x] | P4 Personal work list | P3 | L | All relevant requests reachable across all pages |
| [x] | P5 Setup and partner verification | P1, P3 | M | First contact from an empty DAO is comprehensible |
| [x] | P6 Progress and waiting notices | P1, P3 | M | Resolution, release and delivery distinguishable |
| [x] | P7 Clients and requests | P3 | S | Switching between key and requests without losing context |
| [x] | P8 Versions and votes | P4 | M | Versions comparable, vote unambiguously assigned |
| [x] | P9 Conversations | P5, P6 | L | One partner history for both directions |
| [x] | P10 Wide work view | P8 | M | List, request and answer usable at the same time |

## Phase 1 - Avoid wrong operation

### P1 - Connection status after restore

After a planned key renewal a restored seat could show `Relink` for a while, and
the window highlighted "End connection".

1. Tests for restore, preliminary `Relink` and subsequent active connection
   ([restored_tests.rs](../../crates/molt-engine/src/diplomacy/restored_tests.rs)).
2. [ContactsView](../../crates/molt-core/src/diplomacy/view.rs) says how far a
   state was compared. Missing data counts as unknown. No fixed waiting time.
3. Contact row, details, message state and notices derive from one result.
   While unsure: "Connection is being checked", no end offered.
4. On a confirmed `Relink`: "Check connection", the consequences in the dialog,
   disconnection labelled as a proposal, partner and state checked again on
   confirmation, then the new invitation.

**Acceptance** - A restored seat changes to "Active" without intervention. On a
real `Relink` reconnection is reachable. An outdated dialog proposes nothing.

### P2 - Origin, check result and visibility

1. Origin "External content" is separate from the assessment, also in
   accessible labels.
2. Check state, stopped retrying and visibility stand together. `Ok`: "Automatic
   check passed"; `Released`: "Released for this seat's agent".
3. "Release for my agent" with a confirmation. Re-check only for open, rejected
   or failed requests. Closed requests keep the local release.
4. Diplomacy shows only origin and character warnings until
   [S9](../../docs/13_client_text_precheck_remainder.md).

**Acceptance** - All check results including none, pending and third failure in
German and English. Never "unverified" beside "OK". A local release changes
neither the answer nor other seats.

### P3 - Empty views, blocked actions and shared components

Shared parts live in
[communication.slint](../../crates/molt-ui-window/ui/communication.slint), with an
empty view that has an optional action.

| Condition | Display or action |
|---|---|
| Loading or failed read | Loading notice, or error with retry |
| Filters without hits | "No matches" and "Reset filters" |
| Personal list without tasks | "Nothing needs you right now" |
| No requests and no usable key | "No usable API key - no client can write", "Manage API keys" |
| Key present, no requests | "No requests have come in yet" |
| No active partner | Lead to setup or to the existing contact |
| Empty outbox with active partner | "Propose message" |
| No selection | Prompt to select |

Missing data is never shown as empty. A blocked action names its reason beside
it. Local actions, drafts and DAO proposals are worded apart.

**Acceptance** - Reset removes search and filters, jumps to page one and keeps the
sorting. A rejected proposal leaves the draft. No prompt to select below an empty
list.

## Phase 2 - Daily work

### P4 - Consulate as a personal work list

"All" is preselected and keeps the status tiles. "For me" and "Closed" stand
beside it.

| Category | Inclusion |
|---|---|
| My vote missing | `my_vote_missing` |
| Check needed | Incoming, open, check rejected or failed |
| No answer proposed | Incoming, open, no open answer proposal; an approach alone does not count |
| Closed | `Done`, `Discarded`, `Ended` |

The engine counts categories before paging, in one list read. "For me" counts
unique requests. Existing callers and `my_vote` stay compatible. Each view keeps
its own status filter. After a vote the opened request stays, with a note.

**Acceptance** - Page size two with at least five items: overlaps, outgoing
messages, closed cases, filters, last page. No content or search hits for agents
through the new fields.

### P5 - Set up Diplomacy and verify identity

1. Four steps derived from the DAO's state: key, profile, signed contact card,
   first active partner. A running vote leads to its card, missing seats to the
   progress. No local progress file.
2. The same next step in the empty inbox and in the address book. Creating and
   importing a link are alternatives. A waiting partner shows its status. After
   setup the list is gone; a later disconnection leads to the address book.
3. Partner details in overview, identity and connection, administration.
   Comparison with the independently received number; own, previous and new
   numbers labelled; changed candidates restart the comparison; nothing is taken
   over automatically.

**Acceptance** - Empty DAO to first active contact; restart during setup, missing
shared relay, wrong number, several new numbers, a still valid old link. No
invented information about missing signers.

### P6 - Progress and waiting notices

| View | Steps | Data |
|---|---|---|
| Consulate, incoming | Received, decision, release, pickup | `ItemState`, `release`, `client_sees`, `fetched` |
| Diplomacy, outgoing | Vote, final, signed, sent, delivered | `MessageState`, `waits`, `unconfirmed_since` |

A short status in the list, details and next action in the opened item. "2 seats
online, 3 needed" is availability, not a signature count. The external preview is
reachable at the release step. The most urgent notice stays visible, the others
open on demand.

**Acceptance** - One mapping per state. On regressions old success messages
disappear. An unconfirmed message never appears as delivered. Colour always comes
with text or symbol.

### P7 - From the client to the request and back

The key card shows description, short id, validity and the used limit. "Show
requests" filters by the full key id from page one. The detail view links the key.
Filters, selection and scroll position are restored per republic.

**Acceptance** - Two keys with the same name, a revoked key, an expired overlap,
a change of republic. The jump reveals no secret. Daily statistics stay open until
there is a reliable source.

### P8 - Compare versions and vote

1. A selection by version id with kind, author, state and missing vote.
   Versionless cards apart. A manual choice survives a refresh.
2. The current vote first. Without an open answer proposal "Propose answer" is
   highlighted; follow-up and discard under "More actions".
3. "Compare" shows two versions, text and JSON apart, line by line with
   `similar`. Full texts stay reachable, character warnings stay, missing content
   is loading, long comparisons are cut.

**Acceptance** - Three versions with different votes, one versionless card, a live
update. A click never confirms the previous card. The comparison is read-only.

## Phase 3 - Layout and navigation

### P9 - Conversations with partners

1. One read gives last message, time, state and unread count per connection.
2. "Conversations": partners by last activity on the left, the history in time
   order on the right. Inbox, outbox, address book and "Our DAO" stay.
3. Replies are bound to partner and original. The history follows new messages
   only at its end, else "New messages". Previews mark nothing as read. Selection,
   page and draft per connection and republic. Narrow: one after the other.

**Acceptance** - Two partners with the same name, several pages, a new message
while reading, jump to the original and back, deleted history, renewed
connection. A draft never reaches the wrong partner. No growing number of reads.

### P10 - Consulate on wide windows

Three columns for list, request, and answer with vote, by minimum widths, font
size and UI scaling; else the split. Selection, version, draft, focus and scroll
survive the change. Outgoing messages have no answer column.

**Acceptance** - Vote and external preview stay reachable when resizing. Long
German labels, JSON and a large font push no primary action out. Dividers work by
keyboard.

## Differences from the plan

| Package | Difference |
|---|---|
| P1 | The wording is "Connection is being checked". A seat that cannot know (`unknown`) says "Connection uncertain" and offers the end as an ordinary action. |
| P1 | A waiting partner that was not compared yet offers no end either. |
| P2 | With the check switched off the line reads "Check is off - agents see it". |
| P3 | Final wording: "Nothing needs you right now", "No requests have come in yet". |
| P5 | No "Check key" button for an active partner. The comparison opens from "Propose contact" (draft) and "Verify new key". |
| P5 | Once a connection exists, only a missing prerequisite is listed, not the partner step. |
| P5 | The first-contact path is tested state by state with invented data, not as one run over a real engine. Restart during setup has no test of its own; the steps hold no local state. |
| P7 | No test of its own says that the jump reveals no secret; it carries the key id. The expired overlap is tested on the card, not on the jump. |
| P9 | Partners with equal time sort by name, then id. |
| P9 | Conversations are a view of their own; the inbox stays the first one. P10 is on by default where its columns fit. |
| All | Pictures are drawn by [ui-pictures.sh](../../scripts/ui-pictures.sh) at 1440 x 900 and 990 x 600, 100 % and 150 %. They are not in the repo. |

**Scope boundary** - Files and answer proofs
([Consulate remainder](../../docs/11_consulate_remainder.md)), renaming and relay
editing ([Diplomacy remainder](../../docs/12_diplomacy_remainder.md)) and the
Diplomacy pre-check ([pre-check remainder](../../docs/13_client_text_precheck_remainder.md))
stay separate work. Voting thresholds, the meaning of delivery confirmations and
the permissions of agents are unchanged.
