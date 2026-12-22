# Security audit, December 2026

**Status: OPEN WORK, in execution since 2026-12-22.** Audit base
`535ff53b` (v0.1.15). Predecessor:
`docs_archive/reviews/security_audit_2026-10-10.md` (base `fdd8c48b`).
Its accepted residuals are not reopened without new evidence.

## 1. Goal

Every trust boundary checked against the attackers in §2, every confirmed
finding fixed behind a red test, every residual risk named. An audit finds
defects; it does not prove their absence.

The weight lies on what changed since the last audit (1083 commits) and on
assumptions no audit has tested, chiefly: the chain work since v0.0.18 was
designed for honest seats on a faulty network.

## 2. Attackers

| id | attacker | holds | must never |
|---|---|---|---|
| A1 | relay or network observer | carries, drops, delays, reorders, replays, invents events | read content, forge a member, crash a seat |
| A2 | outsider with an invite link | the ticket | take another seat, alter the charter, crash the founder |
| A3 | one hostile seat | a real identity key and MLS leaf | forge another seat, seal below m, rewrite a final block |
| A4 | up to m-1 colluding seats | their keys, everything they ever received | as A3, and open the vault without a granted read |
| A5 | read-only MCP key | the read surface | write, or see a phrase, a secret or the wallet |
| A6 | hostile content | wiki, chat, files, profiles, boards | run code, leave its directory, speak as an operator |
| A7 | stolen disk or backup | files at rest | open a phrase-sealed workspace |
| A8 | hostile local process or web page | loopback access, no token | operate the node |

**Owner decision 2026-12-22: A3 and A4 are in scope for the chain's
SAFETY.** Their power to stall (withhold a signature, stay silent) is
documented, not fixed.

Out of scope (ADR-0007): the holder of the seat token operates the machine.
A compromised host or toolchain is out of scope too.

## 3. Lanes

| # | lane | scope |
|---|---|---|
| 1 | supply chain | advisories, licences and sources, build scripts, release path |
| 2 | chain and recovery | `chain/`, `net/recovery.rs`, `sealed_restore.rs`, `owed_welcome.rs`, `seat_stop.rs`: fork choice, evidence, resync, cuts, finality |
| 3 | vault rotation | `molt-vault`, `vault/`, `vault_epoch.rs`: shares, replay, abort, erasure, restore |
| 4 | transport and MLS | `molt-net`: group runtime, frame bounds, commit rules, Tor leaks |
| 5 | local surface | `molt-mcp`, `wake`, storage, export and import, wiki, board, config, logs |
| 6 | fuzzing | every parser of foreign bytes, and `verify_chain` |
| 7 | regression | the 37 findings of 2026-10-10 still fixed and still pinned by a test |

A panic counts as a remote denial of service wherever foreign bytes reach
it: the release profile aborts.

## 4. Method

1. Read-only passes per lane, at most four at once. A finding names its
   attacker, the entry point, the path to the effect and the missing guard.
2. Each finding is re-read against the code by the main session. Rejected
   ones are recorded with the reason.
3. A red test reproduces it, then the fix, review, push to master.
4. A change to a signed layout or a consensus rule goes to the owner first.
5. Attacks run only against local test nodes and mock relays.
6. An exploitable finding without a fix goes to the owner, not into this
   repository.

Severity: HIGH = breaks a "must never" of §2 · MEDIUM = a concrete denial,
leak or authority gap · LOW = bounded nuisance, latent or local-only.

## 5. Tools

`cargo-audit`, `cargo-deny`, `cargo-fuzz` on nightly: development only, the
shipped build does not change. Fuzz targets live in `fuzz/`, outside the
workspace, so nightly and libFuzzer never enter its graph.

## 6. Done when

- every lane has run and every finding is fixed, rejected or accepted by
  the owner;
- the advisory check runs from the repository, not from memory;
- each fuzz target ran without a crash, its duration recorded;
- tests and clippy are green on master;
- the log is in `docs_archive/reviews/`, and this file has left `docs/`.

An external cryptographer's review of the vault rotation stays recommended;
this audit does not replace it.
