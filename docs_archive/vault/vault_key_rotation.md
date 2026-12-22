# Vault V6 · Long-term key rotation

Implemented for v0.1.15, 2026-12-19. This extends the
[legacy specification](vault_threshold_disclosure.md). V6 is the
roadmap stage. Activation raises the workspace storage version to 7.

### Operator guide

1. Upgrade every seat. Enable Vault and block-v2 first. Wait until all
   seats advertise `molt-vault-rotation-v1`. The client checks the maximum
   certificate size before enrollment.
2. Use the charter vote for `vault-rotation`. The organization proposal
   payload is `{"op":"set_features","value":"vault-rotation"}`. Activation
   is irreversible. Existing deposits keep their old format and risks.
   A depositor can replace a legacy entry by sealing new text under the
   same name. The replacement needs its own grants.
3. For each protected deposit, keep at least m current holder shares.
   A lost seat must recover its identity and approved device binding.
   Bring all n seats back online to redistribute. Below m the text can
   be permanently lost, including after a complete restore from backups.
   A deleted workspace takes its local shares along when the trash is
   emptied after 30 days, unless another copy of it is still there.
   Keep the device directories private. Local encryption uses software
   keys and cannot prevent a privileged host from copying them.
4. Check the warning above the Vault tabs or inspect
   `read_state(vault).vault.rotation`. The engine retries on a ten-second
   cadence while eligible. The depositor can request an early round with
   `vault_reseal`. A suspended or absent seat can block rotation indefinitely.
5. For suspected exposure, propose a freeze in the Vault with
   `{"op":"freeze","secret_id":"…","frozen":true}`. This immediately
   pauses the proposer's responses locally and requests an early round.
   The local pause persists even if the vote fails. A majority applies
   the freeze across the DAO. A successful vote with `frozen` set to
   `false` resumes responses. The proposer's own pause ends only with a
   resume card newer than its freeze card. Rotation can proceed during a
   freeze.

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
| Round encryption keys | Fresh OS randomness on each participating device per rotation round. Bind public keys to republic, seat, device incarnation and round. Retire private keys after all dependent operations finish. |
| Share and verification commitments | Fresh distribution per deposit and epoch. Preserve the secret and its constant commitment. |
| Reader response key | Fresh per read session. Bind to the authorized device, grant, epoch and request. Erase after completion or cancellation. |
| Payload key and ciphertext | Stable across redistribution. A replacement gets a new random secret, payload key, nonce, ciphertext and secret_id. |
| Password or API token inside the text | Change at the issuing service if exposure is suspected. Deposit the replacement and revoke the old credential. |

### Schedule and DAO health

Schedule each protected deposit every 90 days from initial activation or
the last completed rotation. Give notice 14 days ahead. A failed attempt,
restart or replacement of a device never resets the clock. Start early
on missing custody or a changed epoch device roster. Request an early round after suspected exposure or share disclosure.
No seat votes for a deposit dated more than five minutes ahead of its
clock: a rotation can never be dated before its deposit.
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

The availability bound assumes responsive devices. A single seat can
block progress by withholding a message. The review assumptions below
apply throughout staging, activation and retirement.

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
   to the group. Abort on unresolved disputes. Two readiness signatures
   of one seat are a dispute, and so is a share that reached its holder
   after it joined a round with too few shares. The legacy complaint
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
Anchor its digest in the checkpoint. Bound transcript sizes and verify
the entire certificate before accepting an activation. Reject missing or inconsistent state.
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

## 6. Verification

The regression checklist covers the protocol, storage and operator
experience. The review record below describes the release checks.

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
path. Do not silently reinterpret
a legacy deposit, a re-seal, a beacon or a cut as a rotation.


### Readiness and authentication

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

**The first distribution outlives a round (2026-12-22).** Its journal (the
dealer's undelivered shares, a holder's delivery key) shares the local slot
with the round, so a round that starts over it carries it along (`Round`
field `initial`, optional and additive) in the same atomic write, across
every new attempt and device table. Delivery continues beside the round.
The dealer drops the journal once all n - 1 receipts are in, a holder once
its share is active, both once a covering epoch replaced the first one. A
receipt only reports: it decides when a seat may join, never what is
erased. A holder stages by the share it holds then, not by its hello.

**An ended card keeps the journal until it can no longer seal
(2026-12-22, owner decision).** Withdrawn, declined, superseded or gone, a
card can still seal with the signatures collected for it. This seat's own
signature names no height above its head + 1: below `block-v2` it covers
that height and not `prev`, so only a final block there ends it; from
`block-v2` on it covers `prev` too, but a reorg can bring that `prev`
back, so the same height decides. Dealer and holder note head + 1 in the
journal (`ends_at`, survives a reopen) when the 30 s beat first sees the
end, and erase once that height is final (`persistent_chain.md` §7.5) and
the deposit is not on the chain. A quiet republic therefore keeps the
journal until its next block. If the card seals or reopens, the mark goes
and delivery continues. Residual: a lagging seat may re-sign at a later
height until the end reaches it; m such signatures without this seat's
can still seal, and each honest one comes from a seat holding its share.

**A cut keeps a replaced version until the new one is held.** Its share
and payload retire once m holders reported their share of the new version
or a certified epoch covers it; each verified receipt asks again. Grants
on the old version still end when the replacement applies (§8 of the
legacy specification): the material is kept, not served.


### Redistribution protocol

The redistribution follows the dealer-to-recipient approach in
[dkg-core RDKG](https://docs.rs/dkg-core/latest/src/dkg_core/primitives/resharing.rs.html#421-524)
with an all-seat abort policy. Reuse the pinned
[vsss-rs Feldman interface](https://docs.rs/vsss-rs/5.1.0/vsss_rs/feldman/index.html)
for verifiable dealing over the existing Ristretto group. The reference
implementation permits partial qualification and public justifications.
Those transitions are excluded here.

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

### Accepted recovery and integration rules (2026-12-19)

The owner accepted the m surviving shares requirement for protected
deposits and independent agent reviews. Source vector hashes are committed before
opening any vector. Every seat signs the identical ordered public transcript
before private delivery. A seat first announces its device and possession
status over the authenticated group. That declaration is distinct from
signing one proposal listing all device keys and source positions.
Count all exposed positions over the whole generation including staging,
failed attempts, surviving copies and both sides of any overlap. Assume
fewer than m compromised holder positions per generation, at least one
honest source contributing fresh randomness, honest initial distribution
and trusted authorized readers. Missing seats can halt progress indefinitely.

Keep the depositor's signed initial commitments immutable. Bind the mode
and initial time to new versioned identifier and signature domains. The
fold carries the latest certificate separately from the initial signature.
A candidate in the suffix cannot answer reads. The covering all-seat cut
selects the new commitments. Responses to a protected grant are encrypted
only to a fresh session key requested over the current authenticated MLS
channel. Use separate wire tags and reject protected traffic before opt-in.


### Release review and restore drill

Separate agents reviewed protocol, storage and chain integration.
These were software reviews. They provide no independent cryptographic
proof or assurance of physical deletion.

- Protocol review required the approved transport key and priority for
  rotation traffic ahead of retirement reports under backpressure.
- Storage review required preserving the signed activation time when
  restoring custody. A missing journal cannot reset the 90-day clock.
  A disputed round needs a unanimous abort and covering checkpoint.
  Retry advances the attempt and generates fresh keys.
- Chain review addressed stale votes after replacement or device change.
  While a cut is due, seats finish existing votes for other deposits and
  defer new proposals. A five-seat test covers two concurrent rotations
  in one unanimous cut with three surviving shares. Two shares fail
  to open the result. Three recover the original text.
- The four-seat relay drill kept a legacy entry readable, enabled
  rotation by vote, sealed a new entry and read it before and after a
  requested rotation. One holder restored on a clean device. Exactly two
  surviving shares met m = 2. All four seats reached epoch two and the
  existing reader opened the original text again.

The integrated code reviewed and tested for v0.1.15 is revision
`51822b852bc5a771a0e82ab152374a911d390de6`. The relay drill also passed without the lab feature.
