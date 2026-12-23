// SPDX-License-Identifier: GPL-3.0-or-later

//! Every signed and hashed byte of republics from before the Consulate, as
//! v0.1.15 made them.

use molt_core::Surface;
use serde_json::json;
use sha2::{Digest, Sha256};

use super::test_support::*;
use super::*;

/// Per chain: its blocks, its cuts at every height, one folded cut. Taken
/// from v0.1.15; a change here strands live republics.
const PINS: [[&str; 3]; 6] = [
    [
        "b21fda28ce1ddb708b4373c67bbad7a6d94813e88c457557093a0a533791414c",
        "eb87930ce4ad55e3a73448eeff72a349a6054188d367c993845574eb6b3b2c00",
        "39e97bfff94c5fa6daacc9af63e2122fa913884d87b322f37f4c52998aadd989",
    ],
    [
        "52afc88551cd519df200805253e3bccc5234cfb3c4352c8e5505973dabe1fa21",
        "fffd2c53650b62a592e0d2b79566453de06d69134aa198632674d3dddc981cd5",
        "d3e899196d78711bc069aad9168550ce9509310e9cb7e59a9893ec92728a9921",
    ],
    [
        "bb357cf83ad61fdca82b041c312fd82dd326eb645e248d183190b9974c2b5503",
        "de22eff7b4da997ef8173a1fba4945024642bcedc4e689ed7f7797fd96ce2453",
        "004d6adfe15b54b1bc4aa26fe801bb552fcad4fc4b872a41a919f9d75a968416",
    ],
    [
        "9fbf93b8d3d707d3504be5ad12b14dd4963d4cc601adabe737bcd83979748420",
        "29d224d5a1c2dcbf34d249a86e15ac7bd1281099cd31eb52583af35f8ee245b4",
        "4aee23a161cfcd53fbe989e7a59f7ba5b7ab3ff28aa921a3d171d4f1876e1289",
    ],
    [
        "c71f829fbc8953c2b3e37ff9f4d0f451c54cc2e1725bef9ec8cbed5e43f73a7e",
        "772ed9f75331e97e0fb7a92a82382f0710db1fe40df4001f78d77fde0526c393",
        "1d07eb37e3e6ab8e537366fad166efdf1f14d9f03bfb0b8e85d3ebcb424af2d2",
    ],
    [
        "d93d7b6394eb68627794ff506a9bb235d65b53cf46cd0a38ad3dae7dc80c7c2d",
        "982135228e0bb3b772368e586d2f9f1be7279692629865dad45092251c62623a",
        "106526e496217fc776fe0461cddf8b4cd0182c37a64959d4e2d4ee96ef3767f7",
    ],
];

fn chains() -> [Builder; 6] {
    let all = ["a", "b", "c"];
    let relays = vec!["wss://a.example".to_string(), "wss://b.example".to_string()];
    [
        Builder::new(&all, 2),
        Builder::new_on_relays(&all, 2, relays),
        Builder::new_with_features(&all, 2, &["memory", "quests"], false),
        Builder::new_with_features(&all, 2, &["block-v2", "height-rank"], false),
        Builder::new_with_features(&["a", "b", "c", "d"], 2, &["block-v2", "vault"], true),
        Builder::new_with_features(&all, 2, &["memory"], false),
    ]
}

fn grow(b: &mut Builder, enable: bool) {
    let two = ["a", "b"];
    b.commit_applied(1, &two);
    b.commit_org(2, "set_name", "Zürich", &two);
    b.commit_wiki(3, "a.md", "one", &["b", "c"]);
    b.commit_restored("c", &"dd".repeat(32), &two);
    if enable {
        b.commit_org(4, "set_features", "block-v2", &two);
    }
    for (id, surface) in [(5, Surface::Quests), (6, Surface::Files), (7, Surface::Organization)] {
        let payload = json!({ "op": "x", "id": id, "f": 1.5, "z": null, "a": [1, "é"] });
        b.commit(ChainChange::Applied { proposal_id: id, surface, payload }, &two);
    }
    b.commit_org(8, "set_name", "again", &two);
}

fn digests(b: &Builder) -> [String; 3] {
    let mut blocks = Sha256::new();
    let mut v2 = None;
    for x in &b.blocks {
        blocks.update(signing_bytes(&b.republic_id, x.height, &x.prev, &x.change, v2));
        blocks.update(block_id(&b.republic_id, x, v2));
        blocks.update(molt_core::block_link_bytes(&b.republic_id, x));
        blocks.update(serde_json::to_vec(x).expect("json"));
        v2 = block_v2_after(v2, x);
    }
    let mut cuts = Sha256::new();
    for x in &b.blocks {
        let st = checkpoint_state(&b.blocks, x.height).expect("folds");
        cuts.update(molt_core::checkpoint_canonical_bytes(&st));
        cuts.update(checkpoint_state_hash(&st));
        cuts.update(serde_json::to_vec(&st).expect("json"));
    }
    let mut st = checkpoint_state(&b.blocks, 8).expect("folds");
    for (_, list) in st.applied.iter_mut().filter(|(s, _)| *s == Surface::Memory) {
        *list = vec![(9, json!({ "op": "wiki_base", "tree": "aa" }))];
    }
    [hex::encode(blocks.finalize()), hex::encode(cuts.finalize()), checkpoint_state_hash(&st)]
}

#[test]
fn an_older_republic_keeps_every_byte() {
    for (i, mut b) in chains().into_iter().enumerate() {
        grow(&mut b, i == 5);
        verify_chain(&b.blocks).expect("verifies");
        assert_eq!(digests(&b), PINS[i], "chain {i}");
    }
}
