# Vault V6 · Long-term key rotation

Status PARTLY EXECUTED, 2026-12-19. The local readiness view ships for
existing deposits. Schedule arithmetic, the participation verifier
and the device-local share journal are tested library components only.
The engine does not yet initiate a round. No protected wire format, key
redistribution or automatic timer is active. Open work is tracked in
[known debt](../../docs/10_known_debt.md#vault-share-refresh-v6).
The following sections describe the target design. It builds on the
[shipping specification](vault_threshold_disclosure.md). V6 names the
roadmap stage. It is independent of roster-v6.

## 1. Decision

**Rotation requires all n seats, including the depositor.** This is a
deliberate periodic health check of the DAO. A missing seat can delay
rotation indefinitely. Expose that delay to everyone in the Vault.
Never shrink the roster, lower the threshold or skip a seat to catch up.

| Operation | Requirement |
| --- | --- |
| Deposit or grant to one reader | Existing m-of-n vote |
| Read | Valid grant and m usable shares of the active epoch |
| Rotation | n-of-n participation and confirmation, with durable receipts from all n - 1 holders |

Each seat's client can participate automatically. Require authenticated
round-specific confirmations. A presence beacon alone is insufficient.
Participation shows that the seats function, without establishing human
presence or exclusive control of their keys.

Redistribute the same payload secret without opening the text. Give
devices fresh, independently generated keys. Keep the founding phrase
for identity recovery. Recover a lost share with current holders.

This changes a product guarantee. **Restoring every device from phrases
and ordinary backups alone will no longer recover a rotated vault.**
Offer this as an explicit, irreversible opt-in for new deposits after a
capability vote. Keep existing deposits readable under their original
rules until individually replaced. Explain the trade-off before the vote
and before the first protected deposit.

Example with threshold three and depositor A absent at the due date.

```text
epoch 7 active       A absent   B7   C7   D7   E7
                          |
              4/5 ready, waiting for A
              show warning, keep epoch 7 usable
                          |
                 A returns and confirms
                          |
                 5/5 ready to rotate
                          |
              B8   C8   D8   E8 stored
                          |
             5/5 confirm + finalized cut
                          |
             activate epoch 8, retire epoch 7
```

A confirms the round without receiving a share. The same wait applies
when a holder is absent. With three usable shares and a valid grant,
the reader can still open the text while rotation waits.

## 2. Security and availability contract

* Protect against compromise of different devices over time, subject to
  the reviewed protocol's corruption bound, private channels, independent
  randomness, recovery of clean devices and effective erasure. Count
  exposure during transitions and retained copies. A calendar boundary
  alone does not reset exposure.
* Any m holders of one generation can still cooperate outside the vote.
  A majority can still elect a reader. Previously learned plaintext,
  complete old quorums and recorded disclosures cannot be revoked.
* A stolen founding phrase still threatens identity and voting authority.
  Device replacement requires a separately approved binding to a fresh
  device key. If identity compromise is suspected, suspend the affected
  device locally and require identity remediation before readmission.
  Vault rotation cannot repair governance compromise.
* With h usable holders the read tolerates h - m unavailable holders,
  assuming a payload copy, an available reader and a valid grant. At
  founding h is at most n - 1. In a 3-of-5 group, A plus B and C can
  vote while B and C alone cannot reconstruct. Show governance quorum,
  confirmed shares and currently reachable holders separately. Receipts
  attest to past storage only.

## 3. What changes and when

| Material | Lifecycle |
| --- | --- |
| Identity and founding vault seed | Preserve for identity and legacy records. Never derive new generation secrets from them. |
| Holder encryption and device signing keys | Fresh OS randomness on each participating device per rotation round. Bind public keys to republic, seat, device incarnation and round. Retire private keys after all dependent operations finish. |
| Share and verification commitments | Fresh distribution per deposit and epoch. Preserve the secret and its constant commitment. |
| Reader response key | Fresh per read session. Bind to the authorized device, grant, epoch and request. Erase after completion or cancellation. |
| Payload key and ciphertext | Stable across redistribution. A replacement gets a new random secret, payload key, nonce, ciphertext and secret_id. |
| Password or API token inside the text | Change at the issuing service if exposure is suspected. Deposit the replacement and revoke the old credential. |

### Schedule and DAO health

Schedule each protected deposit every 90 days from initial activation or
the last completed rotation. Give notice 14 days ahead. A failed attempt,
restart or replacement of a device never resets the clock. Start early
after a device replacement, suspected exposure or share disclosure.
Coalesce requests for the same parent epoch. Local time drives display
and scheduling only. Never expire working shares on a timer.

| Completed days since activation or last rotation | Vault status |
| --- | --- |
| 0–90 | Healthy by age, due on day 90 |
| 91–120 | Overdue |
| 121–180 | Degraded |
| 181 or more | Critical |

An active wait takes precedence over a healthy label, even on day 90
or in an early round. Escalation changes visibility only. Prolonged
absence extends key exposure indefinitely. For suspected compromise,
pause automatic replies on affected devices and seek a separate
majority-approved freeze. Absence alone never triggers a freeze.

### Required Vault warning

Show a persistent text banner above all Vault tabs for every member
as soon as a due or explicitly requested round is waiting on an absent
seat. Show it even when the member has no deposits. Keep it visible
across navigation and restart. Include an icon and a text severity.
Never rely on color, a transient toast or a log entry alone.

```text
[!] Schlüsselrotation wartet auf Mitglieder                 4/5
    Seit 12 Tagen überfällig. Anna ist nicht erreichbar.
    Letzter Kontakt vor 2 Tagen. 3 Einlagen betroffen.
    Die bisherigen Schlüssel bleiben aktiv.
    Die Rotation wird automatisch fortgesetzt.    [Details]
```

Use the engine's existing reachability signal and missing confirmation
for the current phase. Show all missing names, last local contact or
“unbekannt”, phase, due date, wait duration and affected deposits in
Details. Label the count by phase (ready seats, holder receipts or
confirming seats). Distinguish an unreachable member from an online
member awaiting confirmation, a local connection outage, unknown
presence, missing storage receipts or a pending checkpoint. Never
infer intentional refusal. Show “Bestätigung ausstehend” if a member
is reachable again but has yet to confirm.

Aggregate multiple waits by affected seat and deposit, showing the
highest severity and oldest due date. Expose the same structured
state in the Vault read model for UI and MCP. Recompute on startup,
presence changes, round events and date boundaries. Resume automatically
once prerequisites return. Replace the absence warning with the current
phase when the absence clears. Keep overdue status until completion.
Track pending cleanup separately. Show insufficient shares for reading
as a separate warning.

## 4. Protocol boundaries

### New deposits

Use a versioned deposit format. The depositor samples an independent
random secret and dealing randomness. Retain neither in the founding
seed, ordinary backups nor a permanent recovery envelope. Wipe transient
material after the protocol completes or aborts. The depositor has no
share. An absent depositor delays rotation while existing grants remain usable.

The signed initial deposit fixes the payload, initial commitments, roster
and policy. Define a new domain-separated content identifier once at
creation. Keep the initial record immutable. Today's
[`secret_id_bytes`](../../crates/molt-core/src/vault.rs) includes commitments.
Editing those in place would change the version and invalidate grants.
Store subsequent commitments in a separate authenticated epoch record.

### Redistribution

Use reviewed verifiable redistribution with authenticated private
delivery and public consistency checks. Require at least m distinct valid
source holders. The recipients are always all n - 1 non-depositors.
Preserve founding seat coordinates. A restored device can participate
as a recipient after its new binding is approved even if it lost its
previous share. Every seat must participate in this recovery round.

No coordinator, elected reader or depositor reconstructs the secret
during rotation. Adding random zero polynomials alone assumes recipients
already have their old shares. That assumption excludes a restored device
with no surviving local share. Use full redistribution for both paths
to avoid maintaining two recovery protocols.

Before implementation, select and independently review the exact protocol
for asynchronous delivery, malicious participants, aborts, transition
exposure and the project's threshold range. State its actual privacy and
progress bounds. A voting majority alone does not establish Byzantine
liveness. If a configuration misses those bounds, refuse activation for
it. This document specifies the integration contract, not a proof.

### State machine per deposit

1. **Prepare.** A proposal names the republic, secret_id, current epoch
   hash, next counter, unique round nonce, threshold, source and target
   sets, device key bindings and protocol version. Collect signed readiness
   from all n seats over the same proposal before sharing. Wait for any missing
   seat and show the banner from §3 when absence is the cause.
   Authenticate device continuity with the existing device key or a separately approved replacement. Require possession
   proofs. Lock one attempt per parent on the adopted branch.
2. **Stage.** Sources send encrypted contributions privately. Sign and
   bind every message to the full round context, sender, recipient and
   message type. Verify contributions and the unchanged constant
   commitment. Keep candidate shares separate from active shares. Never
   publish plaintext shares, randomness or decryptable complaint evidence
   to the group. Abort on unresolved disputes. The legacy complaint
   reveal mechanism does not carry over.
3. **Confirm.** Each target verifies its resulting share, persists it
   under local device protection, reads it back and signs the same
   transcript digest. Require all n - 1 holder receipts. All n seats,
   including the depositor, sign the resulting activation record. Wait
   if a seat disappears before its required confirmation. Keep serving
   the active epoch. A changed device binding invalidates the attempt.
4. **Activate.** Verify every seat signature and every holder receipt
   against the parent, counter, round digest, resulting commitments and
   device bindings. Reject a stale parent or replaced deposit. Enforce
   these checks during proposal, chain verification and replay even if
   the ordinary block already has m signatures. Keep serving the old
   epoch until the verified finalized cut covers the activation record.
   Switch the active pointer atomically. No timeout or manual override
   can substitute for participation or checkpoint finality.
5. **Retire.** Journal the new active pointer before deleting obsolete
   shares, transient keys, pending responses and staging files. Track
   missing erasure acknowledgments separately. Offline devices may retain
   copies. Report incomplete retirement until resolved. Never claim
   remote erasure from a checkpoint alone.
6. **Abort or recover.** Before activation, a committed abort discards
   staging and keeps the old epoch. Retry with fresh keys and nonce.
   After activation, recover forward through another round. On ambiguous
   finality or conflicting checkpoints, stop answering and reconcile.
   A crash resumes from the durable journal and verified chain.

The [cut path](../../crates/molt-engine/src/chain/lock_wire.rs) requires
every seat's promise. This fits the participation rule. Keep round
signatures distinct from cut promises. If a seat goes offline after
confirming but before the cut, report the pending checkpoint and its
missing seats. Keep the current epoch usable until the switch. No new
partial-roster finality mechanism is required.

### Grants, reads and checkpoints

A grant still names one version and reader. It survives rotation of that
version. Bind each response to the republic, secret_id, active epoch hash,
grant_id, reader device, fresh session public key, request nonce and
holder. Verify the session binding against the active authorized device.
Apply the [existing grant answer rules](vault_threshold_disclosure.md#8-grant-and-read),
including the observed 24-hour wait and explicit release safeguards.
Neither path can activate a rotation or erase keys. A pending rotation
adds no extra condition to a grant. Answer only from a synchronized
active epoch. A reader changing epochs discards partial answers and
requests again. Replacement invalidates outstanding work and requires
new grants.

Include the current epoch certificate, authorized devices, commitments,
freeze state and live grants in the authenticated folded vault base.
Anchor its digest in the checkpoint. Bound transcript sizes and fetch
bulk proofs by authenticated hash. Reject missing or inconsistent state.
A restored node must synchronize with current peers and verify the
checkpoint before signing or answering. An old backup cannot establish
freshness by itself.

## 5. Storage, recovery and migration

* Separate the device-local share store from exported state, transport
  logs, crash reports, MCP logs, S3 and normal backups. Protect it with
  a non-exported wrapping key where supported. Include journals, database
  snapshots and temporary files in the erasure review. If the platform
  cannot meet the stated protection level, report the limitation before
  enrollment.
* One lost device restores identity, obtains a new approved device
  binding and joins the next full-roster round with at least m surviving
  holders.
  Below m, stop and report loss of quorum. Do not recover through a
  founding-seed fallback. A simultaneous total loss requires an
  independently designed offline custody scheme if that product
  requirement is retained. Such copies would count toward exposure.
* Activate a new feature only after every seat advertises support.
  Preserve legacy verification, backup import and reads. Prevent older
  clients from participating after activation. Display the protection
  mode per deposit, including in MCP.
* Legacy deposits remain recoverable from historical key material.
  Offer depositor-authorized replacement with a new protected deposit
  through the existing vote. With an absent depositor, leave the entry
  legacy. Never open it automatically to migrate. Re-encrypting unchanged
  text cannot protect copies in old backups. Rotate live credentials at
  the source whenever historical secrecy matters.
* A protected depositor cannot invoke seed-based re-seal. Offer
  redistribution for maintenance or explicit replacement with new text.
  Neither operation silently grants a reader access.

## 6. Delivery and acceptance gates

1. Confirm the recovery trade-off and validate the all-seat cut
   and handover. Review the chosen
   redistribution protocol and storage guarantees before freezing bytes.
2. Add versioned records in `molt-core`, reviewed primitives and vectors
   in `molt-vault`, then durable staging, checkpoint validation and
   recovery in `molt-engine` and storage. Keep the feature disabled.
3. Exercise mixed legacy and protected deposits in the relay lab. Show
   epoch, last completed rotation, next due date, confirmed and reachable
   holder counts, stalled reason and retirement status in UI and MCP.
4. Require independent security review and restore drills before opt-in.

Acceptance tests must cover the following cases.

- In 3-of-5, separately remove the depositor and one holder. Verify
  that four ready seats cannot rotate, while grants and reads still
  work under existing rules with enough shares. Test permanent absence.
- Disconnect a seat during preparation, confirmation and the cut. Check
  automatic resumption, revalidation after device replacement, four
  holder receipts, five signatures and successful reads after the switch.
- Check the persistent banner on every tab, after restart and in MCP.
  Cover multiple missing members, unknown contact time, local outage,
  online but unconfirmed, early rotation and days 90/91, 120/121 and
  180/181. Verify that reconnection clears only the absence reason and
  that completion clears overdue status for the affected deposit.
- Wrong parent, repeated counter, duplicate seat, mixed epochs, invalid
  binding, divergent transcript and stale response all fail closed.
- An interrupted round, concurrent replacement, fork and restart at
  each journal boundary preserve one unambiguous active generation or
  suspend replies. No timeout or manual override retires a key.
- Restore a stale backup, restore one lost device, lose quorum and
  restore all devices. Verify the documented difference between legacy
  and protected recovery. Inspect exports and logs for test canaries.
- Verify unchanged payload hash across refresh, a new hash and fresh
  authorization on replacement, no plaintext during redistribution and
  no group disclosure on complaint. Test both minimum and maximum
  supported rosters. Tests do not establish cryptographic security.

## References

The proactive security model follows [Herzberg et al., Proactive Secret
Sharing](https://www.cs.cornell.edu/courses/cs754/2001fa/339.PDF).
[HPKE security considerations, RFC 9180 §9.7.4](https://www.rfc-editor.org/rfc/rfc9180.html#section-9.7.4)
explain why static receiver keys do not provide forward secrecy.
[NIST SP 800-57 Part 1 Rev. 5](https://csrc.nist.gov/pubs/sp/800/57/pt1/r5/final)
provides key lifecycle guidance. The proposed 90-day interval is a
project choice.

## Implementation sequence and library review

The existing engine already computes member presence, local link health
and timestamps. Use those signals for display. Keep the 76/90/91/121/181
day schedule pure in core. Derive participation from the full verified
roster and signed round evidence separately. A device going quiet after
signing cannot invalidate that signature. Never count reachability as a
vote. Start with tests for the clock, participation and projection. Use the
existing VaultView for MCP and the shared surface layout for all tabs.

The project's vsss-rs 5.1 Feldman API in molt-vault supplies scalar
dealing and verification. It has no authenticated distributed round.
[FROST refresh](https://docs.rs/frost-core/latest/src/frost_core/keys/refresh.rs.html)
adds contributions to existing signing shares and verifying shares.
It assumes surviving key packages and does not restore a lost holder.
[dkg-core RDKG](https://docs.rs/dkg-core/latest/src/dkg_core/primitives/resharing.rs.html)
supports distinct dealers and recipients. Its complaint path includes
bundled justifications and its phase transitions need a separate review
against the no-disclosure and full-roster rules. Neither API can be
plugged into the current immutable deposit and phrase-derived recovery
path. Keep the activation gate closed until protocol selection, device
storage and independent review are complete. Do not silently reinterpret
a legacy deposit, a re-seal, a beacon or a cut as a rotation.


### First implementation boundary

The existing Vault displays the count of current deposits with fixed
keys. A local outage takes precedence over member absence. Otherwise
the shared presence policy supplies unreachable names and last contact.
A seat with neither contact nor an explicit link failure is unknown.
The warning describes a missing prerequisite only. No legacy deposit
has an activation timestamp or a due date. Closing a workspace clears
the details. MCP exposes the same data in `read_state(vault).vault.rotation`.

The isolated Ed25519 verifier checks arrays in founding order for n
readiness signatures, n - 1 storage receipts and n confirmations. Its
message uses the NUL-terminated domain `molt-vault-rotation-v1`, a
length-prefixed republic id, fixed 32-byte deposit and parent digests,
a little-endian u64 counter, 32-byte nonce and proposal digest, then
length-prefixed depositor and signer names. A one-byte stage is 0 for
readiness, 1 for storage and 2 for confirmation. Stages 1 and 2 append
the same 32-byte transcript digest. The caller must independently verify
the actual proposal and transcript, the anchored roster, the current
parent and the finalized cut. Signature verification alone never
authorizes activation.

### Device storage transaction (storage layer implemented, 2026-12-19)

Use the existing storage crate's sealed blobs, HKDF, bounded reads,
workspace lock and atomic rename with fsync. No additional keychain or
database dependency. A local file per deposit holds at most the active
and one staged generation. Bind the encryption to the workspace,
device key and deposit. Derive a dedicated wrapping key with both the
workspace key and the non-exported host key. This software protection
cannot prevent an administrator from copying both. File replacement
also cannot guarantee physical erasure on SSDs or snapshots.

Only the storage writer may mutate this state. Stage against an expected
active digest, read back and compare the durable candidate before issuing
a receipt. A retry of the identical candidate is harmless. Reject a
conflicting candidate until the matching abort. The chain verifier owns
the authorization decision. After a finalized cut, replace the whole
record atomically with the candidate as sole active generation. A fresh
read needs the exact independently verified epoch digest. Never return
a candidate as active, including after a crash. Keep this local record
out of exports and require restoration through current peers.


### Protocol candidate for independent review

Evaluate the dealer-to-recipient redistribution used by
[dkg-core RDKG](https://docs.rs/dkg-core/latest/src/dkg_core/primitives/resharing.rs.html#421-524)
with an all-seat abort policy. Reuse the pinned
[vsss-rs Feldman interface](https://docs.rs/vsss-rs/5.1.0/vsss_rs/feldman/index.html)
for verifiable dealing over the existing Ristretto group. The reference
implementation permits partial qualification and public justifications.
Those transitions are excluded here. This change to the protocol requires
its own review before coding the cryptographic round.

1. Select the same ordered set of m verified sources on every device
   from authenticated readiness declarations. Recipient coordinates
   remain the original n - 1 non-depositor positions. A restored holder
   with no share is eligible as a recipient only. Bind the exact sets,
   current epoch certificate, device incarnations and ephemeral keys to
   the proposal. Each seat signs at most one live proposal per parent.
2. Each source privately re-shares its own current share with fresh
   randomness at threshold m. Commit to the contribution before revealing
   its commitment vector. Verify its constant term against the public
   evaluation of the old commitments at that source's coordinate.
   Require a unique signed vector per source and a common transcript
   digest before accepting encrypted contributions.
3. Deliver one HPKE ciphertext per source and recipient under fresh
   round keys. Include the transcript digest and both coordinates in
   authenticated data. Verify each contribution locally. Discard and
   abort on any unresolved inconsistency. Reveal no disputed values.
4. Use the same source-set interpolation at zero for each recipient's
   contributions and for each coefficient of the public commitments.
   Verify the unchanged secret commitment, group encodings, polynomial
   degree and each resulting local share before staging. Keep the payload
   byte-identical. No participant combines the original source shares.
5. Collect all storage receipts and confirmations over one digest. Only
   a finalized activation can switch the epoch. An abort needs fresh
   randomness, keys and a distinct round id on retry. Carry durable
   intent across crashes. Exclude private contributions and ephemeral
   keys from the application log, backups, diagnostics and public proofs.

The reviewer must determine the corruption bound during overlapping
rounds, the assumptions for erasure and device recovery, whether the
private complaint policy preserves safety, and whether transcript
agreement survives equivocation, replay, fork choice and interrupted
delivery. Validate the selected protocol against the minimum threshold
and largest supported roster, including proof and frame budgets. Record
review findings, resolutions, exact revision and restore drill results
before changing activation or tagging a release.
