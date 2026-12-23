// SPDX-License-Identifier: GPL-3.0-or-later

//! Shared fixtures of the chain tests: the [`Builder`] that seals real
//! threshold-signed chains from seeded identities, and the peer / signer /
//! wire helpers every sibling test file uses.

use super::*;
use molt_core::{ChainChange, MembershipOp, Surface};
use molt_storage::{derive_identity_key, identity_sign, SigningKey};
use serde_json::json;

/// A minimal chain builder: derives each member's identity key from a seed,
/// seals the genesis with everyone (n-of-n) and appends later blocks signed
/// by a chosen subset — exactly what the real founding + threshold path
/// will produce.
#[derive(Clone)]
pub(crate) struct Builder {
    pub(crate) republic_id: String,
    pub(crate) keys: Vec<(String, SigningKey)>,
    pub(crate) blocks: Vec<ChainBlock>,
    pub(crate) head_hash: String,
    /// The v2 activation of the chain built so far.
    pub(crate) v2_from: Option<u64>,
}

impl Builder {
    pub(crate) fn new(members: &[&str], rule_m: u8) -> Builder {
        Builder::new_on_relays(members, rule_m, Vec::new())
    }

    /// A founding whose genesis ratifies `relays` (R3b ledger tests).
    pub(crate) fn new_on_relays(members: &[&str], rule_m: u8, relays: Vec<String>) -> Builder {
        Builder::new_full(members, rule_m, relays, None, false)
    }

    /// A founding with a feature set; `keyed` gives every seat its vault
    /// key (a roster-v6 genesis).
    pub(crate) fn new_with_features(
        members: &[&str],
        rule_m: u8,
        features: &[&str],
        keyed: bool,
    ) -> Builder {
        let features = features.iter().map(|f| (*f).to_string()).collect();
        Builder::new_full(members, rule_m, Vec::new(), Some(features), keyed)
    }

    /// A keyed genesis with NO feature set - the shape a chain shipper
    /// could forge, since its bytes equal those of `Some([])`.
    pub(crate) fn keyed_without_features(members: &[&str], rule_m: u8) -> Builder {
        Builder::new_full(members, rule_m, Vec::new(), None, true)
    }

    /// A 2-of-4 roster-v6 vault founding of `a`, `b`, `c`, `d`.
    pub(crate) fn vault() -> Builder {
        Builder::new_with_features(&["a", "b", "c", "d"], 2, &["vault"], true)
    }

    /// A seat's vault key as its phrase derives it: `(seed entropy, nostr_pk,
    /// vault_pk)` for member index `i`.
    pub(crate) fn seat_keys(i: usize) -> ([u8; 32], String, String) {
        let entropy = [u8::try_from(i + 1).unwrap_or(1); 32];
        let npk = molt_net::nostr_identity(&entropy, "t").1;
        let (_, vpk) = crate::vault::seat_vault_key(&entropy, &npk, "id");
        (entropy, npk, vpk)
    }

    /// Re-seal the genesis over `identities` (every seat signs again), so
    /// a test can build a SELF-CONSISTENT table that breaks a roster rule.
    pub(crate) fn reseal_genesis(&mut self, identities: Vec<MemberIdentity>) {
        let ChainChange::Genesis { name, rule_m, rule_n, agenda, relays, features, .. } =
            self.blocks[0].change.clone()
        else {
            panic!("block 0 is not a genesis");
        };
        let republic_id = molt_storage::republic_id(&name, rule_m, rule_n, &identities);
        self.republic_id = republic_id.clone();
        let change = ChainChange::Genesis {
            name,
            republic_id,
            rule_m,
            rule_n,
            identities,
            agenda,
            relays,
            features,
        };
        let all: Vec<String> = self.keys.iter().map(|(m, _)| m.clone()).collect();
        let all: Vec<&str> = all.iter().map(String::as_str).collect();
        self.blocks.clear();
        self.head_hash = GENESIS_PREV.to_string();
        self.v2_from = None;
        let block = self.seal(0, change, &all);
        self.push(block);
    }

    fn new_full(
        members: &[&str],
        rule_m: u8,
        relays: Vec<String>,
        features: Option<Vec<String>>,
        keyed: bool,
    ) -> Builder {
        let mut keys: Vec<(String, SigningKey)> = Vec::new();
        let mut identities: Vec<MemberIdentity> = Vec::new();
        for (i, m) in members.iter().enumerate() {
            let seed = [u8::try_from(i + 1).unwrap_or(1); 32];
            let (sk, pk) = derive_identity_key(&seed, m);
            let (nostr_pk, vault_pk) = if keyed {
                let (_, npk, vpk) = Builder::seat_keys(i);
                (npk, vpk)
            } else {
                ("cc".repeat(32), String::new())
            };
            identities.push(MemberIdentity {
                member: (*m).to_string(),
                identity_pk: pk,
                nostr_pk,
                vault_pk,
            });
            keys.push(((*m).to_string(), sk));
        }
        let rule_n = u8::try_from(members.len()).expect("small roster");
        let republic_id = molt_storage::republic_id("Chess Club", rule_m, rule_n, &identities);
        let change = ChainChange::Genesis {
            name: "Chess Club".to_string(),
            republic_id: republic_id.clone(),
            rule_m,
            rule_n,
            identities: identities.clone(),
            agenda: "play chess".to_string(),
            features,
            relays,
        };
        let mut b = Builder {
            republic_id: republic_id.clone(),
            keys,
            blocks: Vec::new(),
            head_hash: GENESIS_PREV.to_string(),
            v2_from: None,
        };
        // genesis is unanimous
        let all: Vec<&str> = members.to_vec();
        let block = b.seal(0, change, &all);
        b.push(block);
        b
    }

    /// Sign `change` at `height` with each named member and return the block.
    pub(crate) fn seal(&self, height: u64, change: ChainChange, signers: &[&str]) -> ChainBlock {
        self.seal_on(height, &self.head_hash, change, signers)
    }

    /// [`Self::seal`] on the predecessor `prev`.
    pub(crate) fn seal_on(&self, height: u64, prev: &str, change: ChainChange, signers: &[&str]) -> ChainBlock {
        let bytes = signing_bytes(&self.republic_id, height, prev, &change, self.v2_from);
        let sigs = signers
            .iter()
            .map(|name| {
                let (_, sk) = self
                    .keys
                    .iter()
                    .find(|(m, _)| m == name)
                    .expect("known signer");
                RosterAttestation {
                    member: (*name).to_string(),
                    sig: identity_sign(sk, &bytes),
                }
            })
            .collect();
        ChainBlock {
            height,
            prev: prev.to_string(),
            change,
            sigs,
        }
    }

    pub(crate) fn push(&mut self, block: ChainBlock) {
        self.head_hash = block_id(&self.republic_id, &block, self.v2_from);
        self.v2_from = block_v2_after(self.v2_from, &block);
        self.blocks.push(block);
    }

    /// Seal `change` at the next height with `signers`, append it, and hand
    /// the block back for a peer to receive.
    pub(crate) fn commit(&mut self, change: ChainChange, signers: &[&str]) -> ChainBlock {
        let height = u64::try_from(self.blocks.len()).expect("small chain");
        let block = self.seal(height, change, signers);
        self.push(block.clone());
        block
    }

    /// Commit a gated Applied change signed by `signers` at the next height.
    pub(crate) fn commit_applied(&mut self, proposal_id: u64, signers: &[&str]) {
        self.commit(
            ChainChange::Applied {
                proposal_id,
                surface: Surface::Memory,
                payload: json!({ "op": "add_note", "id": proposal_id }),
            },
            signers,
        );
    }

    /// Commit the wiki patch a registered card carries - the block a peer
    /// seals for one of `st`'s own proposals.
    pub(crate) fn commit_card(&mut self, st: &crate::State, id: u64, signers: &[&str]) -> ChainBlock {
        let payload = st.proposals.get(&id).expect("a registered card").payload.clone();
        self.commit(
            ChainChange::Applied {
                proposal_id: id,
                surface: Surface::Memory,
                payload,
            },
            signers,
        )
    }

    /// Commit a ratified wiki patch (a new document) — the Memory entries
    /// a folded cut collapses into one commitment (K6).
    pub(crate) fn commit_wiki(&mut self, proposal_id: u64, path: &str, body: &str, signers: &[&str]) {
        let patch = wiki_add_lines(path, body);
        self.commit(
            ChainChange::Applied {
                proposal_id,
                surface: Surface::Memory,
                payload: json!({ "op": "wiki_patch", "value": patch }),
            },
            signers,
        );
    }

    /// Commit an Organization edit — the surface whose ops occupy
    /// last-write-wins slots (§B.6a), so a checkpoint summarizes them.
    pub(crate) fn commit_org(&mut self, proposal_id: u64, op: &str, value: &str, signers: &[&str]) {
        self.commit(
            ChainChange::Applied {
                proposal_id,
                surface: Surface::Organization,
                payload: json!({ "op": op, "value": value }),
            },
            signers,
        );
    }

    /// [`Self::commit_org`], handing the block back.
    pub(crate) fn commit_org_block(&mut self, id: u64, op: &str, value: &str, signers: &[&str]) -> ChainBlock {
        self.commit_org(id, op, value, signers);
        self.blocks.last().expect("just pushed").clone()
    }

    /// Commit a `Restored` membership block — the seat keeps its anchored
    /// identity key and re-anchors its transport key.
    pub(crate) fn commit_restored(&mut self, member: &str, nostr_pk: &str, signers: &[&str]) {
        let change = ChainChange::Membership {
            op: MembershipOp::Restored,
            member: member.to_string(),
            identity_pk: self.pk(member),
            nostr_pk: Some(nostr_pk.to_string()),
            relays: Vec::new(),
            consent: None,
        };
        self.commit(change, signers);
    }

    /// A member's signing key.
    pub(crate) fn key(&self, member: &str) -> &SigningKey {
        &self
            .keys
            .iter()
            .find(|(m, _)| m == member)
            .expect("known member")
            .1
    }

    /// A member's anchored identity pk (from the genesis roster).
    pub(crate) fn pk(&self, member: &str) -> String {
        let ChainChange::Genesis { identities, .. } = &self.blocks[0].change else {
            panic!("block 0 is not a genesis");
        };
        identities
            .iter()
            .find(|i| i.member == member)
            .expect("anchored member")
            .identity_pk
            .clone()
    }
}

/// A 2-member chain-governed peer holding only the genesis `b` roots.
pub(crate) fn chain_peer(member: &str, b: &Builder, chain: Vec<ChainBlock>) -> crate::State {
    let mut peer = crate::tests::plain_state();
    peer.replica = Some(crate::ReplicaState {
        name: "Chess Club".to_string(),
        member: member.to_string(),
        roster: vec!["petra".to_string(), "walter".to_string()],
        rule_m: 2,
        identities: Vec::new(),
        agenda: "play chess".to_string(),
        features: None,
        republic_id: b.republic_id.clone(),
        founded_ts: 0,
    });
    peer.adopt_chain(chain);
    peer
}

/// A 2-of-3 chain peer holding the FULL three-member roster (the shared
/// `chain_peer` pins the founding pair).
pub(crate) fn chain_peer_3(member: &str, b: &Builder) -> crate::State {
    let mut peer = crate::tests::plain_state();
    peer.replica = Some(crate::ReplicaState {
        name: "Chess Club".to_string(),
        member: member.to_string(),
        roster: vec!["petra".to_string(), "walter".to_string(), "dora".to_string()],
        rule_m: 2,
        identities: Vec::new(),
        agenda: "play chess".to_string(),
        features: None,
        republic_id: b.republic_id.clone(),
        founded_ts: 0,
    });
    peer.adopt_chain(b.blocks.clone());
    peer
}

/// One wire envelope from `from` (per-sender seq; prev_seq 0 = unordered).
pub(crate) fn wire(peer: &mut crate::State, from: &str, seq: u64, body: WorkspaceEvent) {
    let env = molt_core::EventEnvelope {
        prev_seq: 0,
        seq,
        ts: 1_751_000_000 + seq,
        by: from.to_string(),
        body,
    };
    peer.cmd_net_delivered(from.to_string(), env, None)
        .expect("a wire delivery acks, never errors");
}

/// Grow a builder chain to exactly `len` blocks (genesis included).
pub(crate) fn grown_chain(len: usize) -> Builder {
    let mut b = Builder::new(&["petra", "walter"], 2);
    for id in 0..len.saturating_sub(1) {
        b.commit_applied(u64::try_from(id + 100).expect("small id"), &["petra", "walter"]);
    }
    assert_eq!(b.blocks.len(), len);
    b
}

/// A chain-governed member that can also SIGN (holds its identity key).
pub(crate) fn chain_signer(member: &str, b: &Builder, chain: Vec<ChainBlock>) -> crate::State {
    let mut s = chain_peer(member, b, chain);
    s.identity_sk = Some(b.key(member).clone());
    s
}

/// A signing seat whose replica mirrors `b`'s genesis (roster, rule,
/// identities, features) - what a real founding leaves behind.
pub(crate) fn genesis_seat(member: &str, b: &Builder, chain: Vec<ChainBlock>) -> crate::State {
    let ChainChange::Genesis { name, rule_m, identities, agenda, features, .. } = b.blocks[0].change.clone()
    else {
        panic!("block 0 is not a genesis");
    };
    let mut st = crate::tests::plain_state();
    st.replica = Some(crate::ReplicaState {
        name,
        member: member.to_string(),
        roster: identities.iter().map(|i| i.member.clone()).collect(),
        rule_m,
        identities,
        agenda,
        features,
        republic_id: b.republic_id.clone(),
        founded_ts: 0,
    });
    st.adopt_chain(chain);
    st.identity_sk = Some(b.key(member).clone());
    st
}

impl crate::State {
    /// This seat's approval of `id` as registered, without a signature.
    pub(crate) fn approve_unsigned(&mut self, id: u64) {
        let change = self.proposal_change(id).expect("a known change");
        self.record_own_approval(id, &change);
    }
}

/// The restored member's consent bytes, signed with its own roster key.
pub(crate) fn consent_for(b: &Builder, member: &str, nostr_pk: &str) -> String {
    molt_storage::identity_sign(
        b.key(member),
        &molt_core::chain::restore_consent_bytes(
            &b.republic_id,
            member,
            &b.pk(member),
            nostr_pk,
        ),
    )
}

// --- vault fixtures (shared by the `vault::*_tests` files) -----------------

/// The four seats of [`Builder::vault`]'s republic.
pub(crate) const SEATS: [&str; 4] = ["a", "b", "c", "d"];

/// The seat index of `member` in [`SEATS`].
pub(crate) fn idx(member: &str) -> usize {
    SEATS.iter().position(|s| *s == member).expect("a seat")
}

/// The identities and the feature selection `b`'s genesis ratified.
pub(crate) fn genesis_of(b: &Builder) -> (Vec<molt_core::MemberIdentity>, Option<Vec<String>>) {
    let ChainChange::Genesis { identities, features, .. } = &b.blocks[0].change else {
        panic!("block 0 is not a genesis");
    };
    (identities.clone(), features.clone())
}

/// The vault context of `b`'s founding (2-of-n).
pub(crate) fn ctx_of(b: &Builder) -> molt_core::vault::VaultCtx {
    crate::vault::ctx_from_founding(2, &genesis_of(b).0).expect("a v6 genesis")
}

/// A deposit as the payload of its Vault card.
pub(crate) fn op(dep: &molt_core::vault::VaultDeposit) -> serde_json::Value {
    serde_json::to_value(molt_core::vault::VaultOp::Deposit(dep.clone())).expect("json")
}

/// A grant of `sid` to `reader` under proposal `id`, as the payload of its card.
pub(crate) fn grant_op(sid: &str, reader: &str, id: u64) -> serde_json::Value {
    let g = molt_core::vault::VaultGrant {
        grant_id: molt_core::vault::grant_id(sid, reader, id),
        secret_id: sid.to_string(),
        reader: reader.into(),
    };
    serde_json::to_value(molt_core::vault::VaultOp::Grant(g)).expect("json")
}

/// The chain change that applies a Vault card.
pub(crate) fn applied(proposal_id: u64, payload: serde_json::Value) -> ChainChange {
    ChainChange::Applied { proposal_id, surface: Surface::Vault, payload }
}

/// A one-line page as a `wiki_patch` value: the add.
pub(crate) fn wiki_add(path: &str, body: &str) -> String {
    format!(
        "diff --git a/{path} b/{path}\nnew file mode 100644\n--- /dev/null\n+++ b/{path}\n@@ -0,0 +1,1 @@\n+{body}\n"
    )
}

/// A page of any number of lines as a `wiki_patch` value: the add.
pub(crate) fn wiki_add_lines(path: &str, body: &str) -> String {
    let lines: Vec<&str> = body.split('\n').collect();
    let mut patch = format!(
        "diff --git a/{path} b/{path}\nnew file mode 100644\n--- /dev/null\n+++ b/{path}\n@@ -0,0 +1,{} @@\n",
        lines.len()
    );
    for l in lines {
        patch.push('+');
        patch.push_str(l);
        patch.push('\n');
    }
    patch
}

/// A one-line page as a `wiki_patch` value: the edit of its line.
pub(crate) fn wiki_edit_line(path: &str, from: &str, to: &str) -> String {
    format!("diff --git a/{path} b/{path}\n--- a/{path}\n+++ b/{path}\n@@ -1,1 +1,1 @@\n-{from}\n+{to}\n")
}

/// Propose on `st` and hand back the minted id.
pub(crate) fn propose(st: &mut crate::State, surface: Surface, payload: serde_json::Value) -> u64 {
    match st.cmd_propose(surface, payload).expect("propose") {
        molt_core::Reply::Proposed { id, .. } => id.0,
        other => panic!("unexpected reply {other:?}"),
    }
}

/// Fill `st` to the open-card cap with its own cards, as records only.
pub(crate) fn fill_to_open_cap(st: &mut crate::State) {
    let me = st.member();
    for i in 0..super::governance::OPEN_CARDS_PER_PROPOSER_MAX {
        let id = st.mint_proposal_id();
        let payload = serde_json::json!({ "op": "add_note", "title": format!("cap{i}") });
        st.proposals.insert(id, molt_core::ProposalRecord::new(Surface::Memory, payload, me.clone()));
    }
}

/// A real MLS KeyPackage for `member`, signed with its roster key, as hex.
pub(crate) fn kp_hex_for(b: &Builder, member: &str) -> String {
    let mls = molt_net::MlsMember::new(b.key(member), member).expect("mls member");
    hex::encode(mls.key_package().expect("key package"))
}

/// A v2 consent string (`recovery_auto_approval.md` §7e): bound to the
/// block's relays, anchored at `anchor_height`, replacing `prev_anchor`.
pub(crate) fn consent_v2_for(
    b: &Builder,
    member: &str,
    nostr_pk: &str,
    relays: &[String],
    anchor_height: u64,
    prev_anchor: &str,
) -> String {
    let sig = molt_storage::identity_sign(
        b.key(member),
        &molt_core::chain::restore_consent_bytes_v2(
            &b.republic_id,
            member,
            &b.pk(member),
            nostr_pk,
            relays,
            anchor_height,
            prev_anchor,
        ),
    );
    molt_core::chain::render_restore_consent_v2(
        &molt_core::chain::ConsentAnchor {
            height: anchor_height,
            prev_anchor: prev_anchor.to_string(),
        },
        &sig,
    )
}

/// What `chain` from its founding amounts to, without its groups.
pub(crate) fn state_of(chain: &[ChainBlock]) -> molt_core::CheckpointState {
    super::verify::state_of(chain)
}
