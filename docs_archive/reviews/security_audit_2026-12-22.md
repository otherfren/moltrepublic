# Security audit 2026-12-22

Status: EXECUTED - audit log, 2026-12-22. Audit base `535ff53b` (v0.1.15),
fixes `20af599a`..`19474e13`, released as v0.2.0. Nothing here is open
work on its own.

## Scope

The chain (approval, verification, fork handling, cuts), MLS, delivery and
relay buffers, recovery, the vault, the wiki, storage and sealing at rest,
support dumps, the MCP endpoint, dependencies.

Threats: a hostile member seat, a relay, the holder of a restore link,
hostile content, a stolen disk.

## Method

One finding, one rule. Fixes were built test-first, reviewed and landed on
master. Commit messages name the rule.

Severity: HIGH = one insider or outsider breaks a security promise or the
shared state · MEDIUM = a concrete denial, leak or authority gap · LOW =
bounded nuisance, latent or local-only.

## Findings

The table lists fixed findings only.

| # | Lane | Sev | Rule that was missing | Rule that holds now | Fix |
|---|---|---|---|---|---|
| 1 | supply chain | HIGH | Nested input from a peer must not end the process | Parser updated; the nesting depth is pinned by a test | `20af599a` |
| 2 | chain | HIGH | An approval belongs to the content it was given for | It stands only while the card names that change; the automatic signature of a cut is no approval | `fce90b46` |
| 3 | chain | HIGH | A final block is never replaced | With `final-hold` on, a block final on a seat stays | `81c2dbb2`, `2abbbd78`, `4982dacb`, `fd8db831`, `3d7f9e5d`, `d41bf1a4`, `67fc6e5d`, `0b02141a` |
| 4 | chain | HIGH | A withheld or old rival must not undo decisions every seat has seen | Same hold, judged before every other fork rule | `4982dacb` |
| 5 | chain | HIGH | What was sealed must verify after a restart | Payloads carry whole numbers only; floats parse exactly | `71947c93` |
| 6 | chain | HIGH | A seat vouches only for what it actually signed | A displaced card is re-approved only on a verified own signature over the same change | `c31836ed` |
| 7 | chain | HIGH | An old block, attested again, must not displace final history | Covered by the final hold | `4982dacb` |
| 8 | mls | HIGH | A received frame must not leave a seat unable to send | A bare proposal is never stored; a stored one is dropped at open | `015577e0` |
| 9 | mls | HIGH | A commit holds exactly what was asked | Own commits take nothing from the proposal store and are compared before merge | `a53c0614` |
| 10 | delivery | HIGH | A number named by a peer is bounded | Stream positions are refused outside their range; arithmetic saturates | `dd6e622b` |
| 11 | vault | MED | Shares are erased only once they arrived | The unfinished first distribution travels with a rotation round; a receipt erases nothing | `9e458f50` |
| 12 | vault | MED | A card that can still seal keeps its material | An ended deposit keeps its journal until its card cannot seal | `e6534019` |
| 13 | chain | MED | Only a block with the threshold's signatures is evidence | A block below the threshold is treated as if it had not arrived | `25d36370`, `17430427` |
| 14 | chain | MED | One sender cannot occupy what others need | One served checkpoint blob per sender; a failing one is dropped alone | `630a70b0` |
| 15 | mls | MED | A re-key concerns one seat and a fresh key | One seat per commit, never a used KeyPackage | `bcc94993` |
| 16 | recovery | MED | A refused consent stays refused | Never signed automatically again, under any card | `46fe561e` |
| 17 | recovery | MED | Only a proven request takes a place in a bounded list | Only a run with a verified seat proof is remembered | `2461d654` |
| 18 | recovery | MED | A declared size is bounded before anything is kept | The anchor's piece count has a limit | `3abbf147` |
| 19 | mls | MED | A frame that fails authentication changes nothing | The receive ratchet is rolled back | `2a399061` |
| 20 | mls | MED | Old key state does not accumulate | A snapshot holds one prior state; older nesting is pruned | `f12b5419` |
| 21 | transport | MED | Buffers are bounded in bytes | Byte budgets; unrequested events are dropped before queueing | `d3dde208` |
| 22 | support dump | MED | A shared dump shows only the open republic | Built from listed fields; the local dump stays complete | `7d74d3f9` |
| 23 | wiki | MED | Display cost is bounded, whatever the content | Table cells per document and diff time are bounded | `ccf2e3e6` |
| 24 | storage | MED | Everything that carries content is sealed | Prefs are sorted field by field into content or local switch | `1cd71501` |
| 25 | wiki | MED | A page name is a plain visible file name | Asked at proposal and export, never by the fold | `3a6d69db`, `24787462` |
| 26 | vault | LOW | Rounds, pauses and local shares follow one consistent rule | Any valid signatures count; conflicts dispute a round; future-dated deposits get no vote; a resume lifts only an older pause; emptied trash takes local shares; secret buffers are wiped | `ad18597c` |
| 27 | chain | LOW | A cut is final for everyone, so everyone signs | Under `final-hold` a cut needs every seat | `e7cc8983` |
| 28 | transport | LOW | A lost commit race costs one contest | Copies cost nothing more; an echo stays in the current window | `6dc891fc` |
| 29 | files | LOW | Repeated requests are rate-limited | One seat's want for one series rests 30 s | `0a511347` |
| 30 | log | LOW | One event is one line | Control characters in values are escaped | `8117f631` |
| 31 | wiki | LOW | Indexing cost grows with the size of a page, not faster | Sections are paired with headings in one walk | `9efd8395` |
| 32 | mcp | LOW | An unauthenticated request does not reach the engine | Credentials are checked outside it | `b6319411` |
| 33 | storage | LOW | A temporary file is new and owner-only | Branch bundles are staged that way | `b53e0c4a` |
| 34 | storage | LOW | A plaintext draft is sealed with its workspace | Done | `95f4a986` |
| 35 | ui | LOW | Board layout has a work budget | The search for joins stops at a fixed budget | `497493e3` |
| 36 | tests | LOW | The dial route and lab scripts are pinned by tests | One circuit identity per purpose and host; private files and loopback listeners | `0126f051` |
| 37 | recovery | LOW | Refusals and served anchors are bounded per sender | Refusals write at most once a minute; anchors are judged per sender | `5ae1c496` |
| 38 | wiki | LOW | A file put to a vote states one change on one path (found by fuzzing) | Checked at proposal and on open cards; sealed patches fold as before | `3d751492` |
| 39 | storage | LOW | A released workspace lock is free | Unlocked explicitly | `5a1ed191` |

## Accepted risks

| Risk | Reason |
|---|---|
| A member can make a key change that some seats cannot process; they fall behind until restored (`nostr_transport_marmot.md`) | Inherent in MLS. It needs a current member, forges nothing and leaves the chain untouched |
| With `final-hold` on, seats can end up apart instead of rewriting history; one of them may need a new restore link | A final block never gives way (owner decision) |

## Residuals

- `final-hold` is off until the republic votes it in. Without it a
  final block can still be replaced, and a cut needs only the threshold.
- While one seat reports nothing, new blocks do not become final and can
  still be replaced.
- With `final-hold` on, a republic cannot shorten its chain while a seat is
  away.
- The hold trusts, for a restored device, the seat whose link it used.
- Vault: a lagging seat can re-sign an ended deposit until the end reaches
  it (`vault_key_rotation.md` §5).
- Transport: each different commit of the previous epoch still costs one
  contest (`delivery_guarantee.md` §29).

## Tools

**Advisories.** `scripts/check-advisories.sh` (cargo-deny) checks
`Cargo.lock` against RustSec; `deny.toml` names why each remaining id does
not apply. Run before a release. The lockfile had 46 advisories at the
audit base and 19 after the first update.

**Fuzzing.** `fuzz/`, nightly, 30 minutes per target, final runs without a
finding:

| Target | Reads | Executions |
|---|---|---|
| `events` | stored and wire events | 28,404,295 |
| `frames` | peer frames | 17,356,413 |
| `wiki` | wiki patches and the folded base | 9,761,171 |
| `mls` | group messages | 809,818 |

Earlier runs found finding 38. An earlier `mls` run stopped on a debug
assertion in openmls that release builds switch off.

## Not checked

- Parts of the S3 restore path in `lifecycles.rs`.
- The lock wire code (inactive).
- arti, the image decoders, parts of the GUI.
- No external cryptographer has reviewed the vault rotation.
