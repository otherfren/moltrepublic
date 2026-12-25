// SPDX-License-Identifier: GPL-3.0-or-later
//! Every command about a republic goes through `crate::node`.

use std::path::{Path, PathBuf};

fn sources(dir: &Path, out: &mut Vec<PathBuf>) {
    for e in std::fs::read_dir(dir).expect("the sources").map(|e| e.expect("an entry").path()) {
        if e.is_dir() {
            if e.file_name().is_some_and(|n| n != "tests") {
                sources(&e, out);
            }
        } else if e.extension().is_some_and(|x| x == "rs") {
            out.push(e);
        }
    }
}

/// `Ctx.wallet` is a `Node`, which has no other way out than these: bound to
/// a republic, a node command, or unbound where listed.
#[test]
fn only_the_mirror_and_the_settings_hold_an_unbound_handle() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut files = Vec::new();
    sources(&root, &mut files);
    assert!(files.len() > 30, "the scan found {}", files.len());
    let mut found = Vec::new();
    for f in &files {
        let name = f.strip_prefix(&root).expect("under src").display().to_string();
        let text = std::fs::read_to_string(f).expect("readable");
        // the handle's own type is taken apart in node.rs alone
        assert!(name == "node.rs" || !text.contains("Node("), "{name}");
        let n = text.matches(".unbound()").count();
        if n > 0 {
            found.push((name, n));
        }
    }
    found.sort();
    let allowed = [("actions/settings.rs", 2), ("app.rs", 4), ("mcp_log_view.rs", 1), ("mirror.rs", 2)];
    assert_eq!(found, allowed.map(|(f, n)| (f.to_string(), n)));
}
