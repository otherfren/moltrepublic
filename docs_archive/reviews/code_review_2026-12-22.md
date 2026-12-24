# Code review 2026-12-22 (receive-only wallet, dependency update)

Status: EXECUTED - review of 2026-12-22. The four findings are fixed:
`a4151395`, `e5c788ae`, `11f00b38`, `20af599a`. Nothing here is open work
on its own.

## Scope

Changes since 2026-12-21 00:00 Europe/Berlin: the commits `12054617`,
`1338e9d9` and `f7538d75`, and the then uncommitted changes to
`Cargo.lock`, `embedding_c_free_guard.rs` and `json_depth.rs`. Base
`535ff53b`.

The wallet supports receiving and watching only. Both P2 findings should be
fixed and covered by regression tests before the multisig release.

## P2 - Copying can change the transaction ID

Fixed in `a4151395`: selection and context menu hold the transaction ID
they were made on; a row that now shows another receipt loses the
selection.

The engine sorts [new receipts first](../../crates/molt-engine/src/wallet_scan.rs).
The [wallet view](../../crates/molt-ui/src/wallet.rs) updates the
[row model by index](../../crates/molt-ui/src/models.rs#L20). Focus stays
on the row. The [copy action](../../crates/molt-ui-window/ui/surfaces.slint)
reads the transaction ID shown there at the time it fires.

Selecting transaction A and pressing Enter after a new receipt B arrived
can therefore copy B's ID. The context menu also reads the ID only when it
fires.

**Recommendation.** Bind the selection to republic and transaction ID. On a
reorder the focus should follow the transaction or be cleared. An open
context menu should keep its original target or close.

**Regression test.** Select A, insert B first and check the copy action by
keyboard and by context menu. In both cases at most A's ID may reach the
clipboard.

## P2 - An open node confirmation can survive a republic switch

Fixed in `e5c788ae`: a republic switch closes the dialog and clears its
URL and error; a late answer to a node chosen in another republic is
ignored.

On a [republic switch](../../crates/molt-ui/src/wallet.rs) an untouched
node suggestion is removed from the input field. The
[confirmation logic](../../crates/molt-ui/src/actions/wallet.rs) stores the
URL separately, and the [dialog](../../crates/molt-ui-window/ui/app.slint)
keeps the state of its acknowledgement checkbox.

If an MCP agent switches from republic A to B while the dialog is open, the
user can still confirm A's suggestion. The stored node setting applies to
all republics.

**Recommendation.** On a republic switch close the dialog and reset
`confirm-kind`, `confirm-url`, `wl-node-ack` and the related error state.

**Regression test.** In A, open the confirmation for a suggested node, tick
the box and switch to B before saving. The dialog must be closed, the
stored URL unchanged and the next confirmation must start unticked.

## P3 - An error shows while the connection is being set up

Fixed in `11f00b38`: the wallet view carries `connecting` until the node
answered or failed once, and the GUI shows that state.

On a [node change](../../crates/molt-engine/src/wallet.rs) the
[scanner](../../crates/molt-engine/src/wallet_scan.rs) sets `connected` to
`false` at once. The [status line](../../crates/molt-ui/src/wallet.rs) then
reports "node unreachable" although the first answer is still pending. Over
a slow Tor connection the message can stay visible for a while.

**Recommendation.** The engine should tell a pending attempt from a failed
one. Balance and history should show the same states.

| State | Display |
| --- | --- |
| First answer pending | Connecting ... |
| Connection attempt failed | Node unreachable |
| Scan running | Syncing |
| Scan done | Synced with node |

**Regression test.** After a node change delay the first answer, then check
success and failure separately. No "unreachable" message may appear before
an actual failure.

## P3 - The local rmcp update raises three compiler warnings

Fixed in `20af599a`: the three uses moved to `ServerConfig` in the commit
that landed the update.

The then uncommitted [update of rmcp to 3.9.0](../../Cargo.lock#L7748)
deprecates `ServerInfo`: the
[import](../../crates/molt-mcp/src/http.rs), the return type and the
constructor.

**Recommendation.** Move the three uses to `ServerConfig` together with the
update and check the MCP build for warnings again.

## Verification and limits

| Check | Result |
| --- | --- |
| Wallet scanner | 12 of 12 tests passed |
| Dependencies and native code | 19 of 19 tests passed |
| JSON nesting | 1 of 1 test passed |
| `git diff --check 535ff53b` | clean |

The UI findings rest on static analysis. The described interactions were
not reproduced in the running GUI during the review. The proposed
regression tests were outstanding at review time.
