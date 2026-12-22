# Wallet UX for a shared Monero purse

**Status: EXECUTED, 2026-12-22.** Stage 1 UI changes following review of
v0.1.15. The findings below describe the previous interface. Spending
remains unavailable. The participant walkthrough remains open in
[known debt](../../docs/10_known_debt.md).

## Starting point

MoltRepublic members govern a shared purse. They vote on setup, then
everyone must participate. Each device watches independently. A member
opening Wallet needs to know what the group can do, what this device
can see and whether anyone is waiting for them.

[The shipping spec](../chain/wallet_treasury_design.md)
§§0, 3, 6 and 7 governs these flows. Keep founding opt-in, the single
progress bar, explicit consent where requested, localized XMR, grouped
dust, node warnings and the permanent loss warning beside every address.
Reuse `PurseStage`, `PurseAddress`, `PurseNotes`, `NodeChooser` and the
existing proposal cards. No new dependency or command is needed.

The review used source and headless tests. The examples below show the
information hierarchy. The status line sits above the balance in the
implementation so stale figures always have context.

| Task | Finding in v0.1.15 | Consequence |
| --- | --- | --- |
| Understand the balance | `WalletPane` leads with a large amount. Send appears before Receive and opens a locked message. The strongest warning appears at the address. | Members can mistake the figure for money they can spend. |
| Check for a deposit | History uses an empty list as proof of no receipts. `wallet_view` also returns an empty list without viewing access. A missing scan can produce zero. | Someone checking a payment can draw a false conclusion. |
| Start or review setup | While a vote is open the phase can still be `NoPurse`. Balance offers setup again and `wallet_init_ready` refuses it. Status puts votes below node data and every member's key status. | The needed action is hard to find just when the group is waiting. |
| Resume setup | `PurseStage` hides the progress line and abort reason without a node. Readiness timeouts can say “offline” even when consent or node readiness is missing. | Members may chase the wrong problem. |
| Choose a node | `apply_run` prefills an ordinary input with a suggestion from another member. The workspace reset clears the panel state but leaves that draft intact. | A member can mistake an old suggestion for the current group's choice. |
| Reconcile History | A check appears at 20 confirmations. `ScanState::balance` also checks the time lock. The transaction ID action requires a right-click. | A checked payment can still be pending, with no obvious way to inspect it. |

## Layout

Keep the existing navigation keys for GUI and MCP. In the GUI, use
**Balance · History · Receive · Votes & details · Node · Send (unavailable)**.
Keep the locked Send explanation reachable. Match the last three page
headings to their navigation labels. Scope the labels to Wallet.
Move the existing Status count with Votes & details. Distinguish votes
that still need my answer using the existing navigation alert style.

Example Balance once a scan has caught up, with invented amounts and
no open vote. The shared purse's limitation stays above the figure.
The second line is smaller. Omit a zero pending amount.

```text
Balance                               Receive and watch only

1.25 XMR
0.5 XMR pending                         [View history]

Caught up with node
```

Before the purse exists, lead with the next decision. Here is what a
member who has yet to vote would see in a 2-of-3 republic.

```text
Wallet setup
1 of 2 approvals                         [Review vote]

All 3 members must be online for setup.
```

Show only counts present in the current proposal and roster. If the
member approved and the vote is still open, change “Review vote” to
“View vote” and show “Waiting for approvals”. Keep the actual vote and
consent text on the existing card. Keep the address and QR on Receive
and the existing setup surfaces.

## Changes

### 1. Make amounts and receipt status trustworthy

- [x] Put “Receive and watch only” on Balance and History. Distinguish
  the local “View only” key status after recovery from the spending
  restriction that applies to everyone. Use the local member's reported
  status separately from `can_watch`. A member without a key part may
  still see the balance.
- [x] Share one display decision across Balance and History. Before setup,
  point to the current setup step. Without viewing access show “Balance
  not visible yet” or “History not visible yet”. Without scan results
  withhold the figure. With partial or stale data keep known receipts and
  label the amount “Last known balance”. Put the reason above the list.
- [x] Prioritize a paused scan over connectivity. Distinguish “Update
  needed”, “Choose a node”, “Connecting ...”, “Node not reachable” and
  “Catching up”. “Connecting ...” stands until the node's first answer,
  “Node not reachable” only after a failed round.
  Link to Node only where choosing or changing it can help. Reserve
  “Nothing received yet” and an unqualified zero for a completed scan
  with no corresponding data. Keep heights under details.
- [x] Verify the engine can support each label. A successful probe can
  supply `connected`, heights can be zero and a syncing node can answer.
  Do not infer completion from equal heights. Expose scan availability
  and the last scan outcome through the shared read model where missing.
  Clear stale status on node or workspace changes. Unknown stays unknown.

**Pass when** a restored device waiting for access, first scan, offline
device with saved receipts, paused scan and caught-up empty purse each
give distinct, consistent answers on both pages.

### 2. Lead members to the next setup action

- [x] Reuse the three consent lines before proposing from Balance.
  Label the action “Propose setup”. While submitting, prevent repeat
  clicks and clear the busy state on refusal. With an open setup vote,
  replace the action in Balance and Organization with a route to the
  vote. Use the full pending proposal data before pagination. Keep
  pending votes above collapsible technical details and the member list.
- [x] Separate the vote threshold from everyone's participation. After
  approval show the bar and available counts and names even when
  this device needs a node. Keep Agree and Decline usable without one.
  Keep “Enter republic” available throughout the founding stage.
- [x] Label a prefilled node “Suggested by a member” until edited.
  Explain once that the configured node applies across republics.
  Discard an unaccepted suggestion and an open node confirmation on
  workspace change. Keep the saved
  setting and all exposure confirmations. Never treat a saved URL as a
  successful connection.
- [x] Use “Not ready” for missing readiness and name a decline only when
  reported. Keep the reason after dismissal on Balance. Show one route
  back from History or Receive while setup needs attention. Distinguish
  a restartable run from an address waiting for finality.

**Pass when** a member can find the pending vote in one action from
Balance, dismiss and resume setup, decline without configuring a node
and retry an aborted run without proposing another vote.

### 3. Make receiving and checking a payment unambiguous

- [x] Keep the exact, prominent warning “Spending does not work yet.
  Money sent here is gone.” above the address. Group QR, address and
  “Copy address” beneath it. Stack at narrow widths. Test the wizard,
  completion dialog and Receive on all networks. Keep the warning in
  view when scrolling to Copy or the QR. Give the QR a descriptive
  accessible label. While the address is pending expose none of those
  controls. Keep the existing copy feedback.
- [x] Use “Pending 3/20”, “Waiting for unlock” or “Confirmed” in History
  with state, amount and date in the accessible name. Derive locked amounts
  per transaction in the engine using the balance rules, including a
  transaction with mixed outputs. Show the pending portion separately
  on a mixed row. Never infer unlock from the count.
  Keep dust separate, marked “Excluded from balance”, with no copy action.
- [x] Offer a visible keyboard-accessible “Copy transaction ID” action on
  row selection. The selection and the open context menu belong to the
  transaction they were made on: a row that comes to show another one is
  no longer selected. Keep the context menu. Let the date and state wrap below
  the amount when space is tight.

**Pass when** someone can explain why a receipt is pending and copy its
ID with the keyboard. No view exposes a QR or address without the warning.

## Verification

The display state lives in `crates/molt-ui/src/wallet.rs`. The two wallet
suites in `crates/molt-ui/src/tests/wallet.rs` and
`crates/molt-ui/src/tests/gui/wallet.rs` exercise it through the Slint
live-preview backend. Coverage includes the anchored warning in English
and German, a narrow window, larger type, three themes, long member lists,
keyboard copying, setup navigation and changing workspaces.

The core JSON tests cover older read models. The scanner tests check
stale status and the pending portion of a mixed transaction. The local
three-seat test in `crates/molt-engine/tests/wallet_regtest.rs` checks
locked amounts, unlock and reopening on an isolated test chain.
