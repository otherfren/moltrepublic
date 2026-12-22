// SPDX-License-Identifier: GPL-3.0-or-later
#![no_main]
//! A voted patch over a small tree, and the folded base's round trip.
use libfuzzer_sys::fuzz_target;
use molt_core::wiki_fold::*;

fuzz_target!(|data: &[u8]| {
    if let Ok(tree) = wiki_base_from_canonical_bytes(data) {
        assert_eq!(wiki_base_canonical_bytes(&tree), data);
    }
    let text = String::from_utf8_lossy(data);
    let votable = votable_patch(&parse_patch(&text)).is_ok();
    let add = "diff --git a/a.md b/a.md\nnew file mode 100644\n--- /dev/null\n+++ b/a.md\n@@ -0,0 +1,2 @@\n+one\n+two\n";
    let patches = [add, &text].map(|p| serde_json::json!({ "op": "wiki_patch", "value": p }));
    // a sealed patch the door would refuse still folds, onto any path
    for path in wiki_fold(&patches).keys() {
        assert!(!votable || valid_path(path));
    }
});
