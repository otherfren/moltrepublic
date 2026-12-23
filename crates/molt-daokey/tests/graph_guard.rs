// SPDX-License-Identifier: GPL-3.0-or-later
#![allow(missing_docs)]

//! molt-daokey's whole no-dev closure, pinned: pure Rust, no `ring`, no C,
//! and no serializer for nonces.

use std::collections::{BTreeMap, BTreeSet};
use std::process::Command;

use serde_json::Value;

const IO: &str = "registry+https://github.com/rust-lang/crates.io-index";
const PATH: &str = "(path)";

/// (name, version, source, has a build script). Before changing a row read
/// the new version's build script, shipped non-Rust files and features.
const PIN: &[(&str, &str, &str, bool)] = &[
    ("aead", "0.5.2", IO, false),
    ("aes", "0.8.4", IO, false),
    ("aes-gcm", "0.10.3", IO, false),
    ("autocfg", "1.5.1", IO, false),
    ("bitflags", "2.13.0", IO, false),
    ("block-buffer", "0.10.4", IO, false),
    ("byteorder", "1.5.0", IO, false),
    ("cfg-if", "1.0.4", IO, false),
    ("chacha20", "0.9.1", IO, false),
    ("chacha20poly1305", "0.10.1", IO, false),
    ("chrono", "0.4.45", IO, false),
    ("cipher", "0.4.4", IO, false),
    ("const-crc32-nostd", "1.3.1", IO, false),
    ("cpufeatures", "0.2.17", IO, false),
    ("crypto-common", "0.1.7", IO, false),
    ("ctr", "0.9.2", IO, false),
    ("curve25519-dalek", "4.1.3", IO, true),
    ("curve25519-dalek-derive", "0.1.1", IO, false),
    ("derive-getters", "0.5.0", IO, false),
    ("digest", "0.10.7", IO, false),
    ("displaydoc", "0.2.6", IO, false),
    ("document-features", "0.2.12", IO, false),
    ("ed25519", "2.2.3", IO, false),
    ("ed25519-dalek", "2.2.0", IO, false),
    ("either", "1.16.0", IO, false),
    ("fiat-crypto", "0.2.9", IO, false),
    ("form_urlencoded", "1.2.3", IO, false),
    ("frost-core", "3.0.0", IO, false),
    ("frost-ed25519", "3.0.0", IO, false),
    ("frost-rerandomized", "3.0.0", IO, false),
    ("generic-array", "0.14.7", IO, true),
    ("getrandom", "0.2.17", IO, false),
    ("ghash", "0.5.1", IO, false),
    ("heck", "0.5.0", IO, false),
    ("hex", "0.4.3", IO, false),
    ("hkdf", "0.12.4", IO, false),
    ("hmac", "0.12.1", IO, false),
    ("hpke", "0.13.0", IO, false),
    ("icu_collections", "2.2.0", IO, false),
    ("icu_locale_core", "2.2.0", IO, false),
    ("icu_normalizer", "2.2.0", IO, false),
    ("icu_normalizer_data", "2.2.0", IO, true),
    ("icu_properties", "2.2.0", IO, false),
    ("icu_properties_data", "2.2.0", IO, true),
    ("icu_provider", "2.2.0", IO, false),
    ("idna", "1.1.0", IO, false),
    ("idna_adapter", "1.2.2", IO, false),
    ("inout", "0.1.4", IO, false),
    ("itertools", "0.14.0", IO, false),
    ("itoa", "1.0.18", IO, false),
    ("libc", "0.2.192", IO, true),
    ("litemap", "0.8.2", IO, false),
    ("litrs", "1.1.0", IO, false),
    ("memchr", "2.8.2", IO, false),
    ("molt-core", "workspace", PATH, false),
    ("molt-daokey", "workspace", PATH, false),
    ("num-traits", "0.2.19", IO, true),
    ("opaque-debug", "0.3.1", IO, false),
    ("percent-encoding", "2.3.2", IO, false),
    ("poly1305", "0.8.0", IO, false),
    ("polyval", "0.6.2", IO, false),
    ("potential_utf", "0.1.5", IO, false),
    ("proc-macro2", "1.0.106", IO, true),
    ("pulldown-cmark", "0.13.6", IO, true),
    ("quote", "1.0.46", IO, true),
    ("rand_core", "0.6.4", IO, false),
    ("rand_core", "0.9.5", IO, false),
    ("rustc_version", "0.4.1", IO, false),
    ("semver", "1.0.28", IO, false),
    ("serde", "1.0.228", IO, true),
    ("serde_core", "1.0.228", IO, true),
    ("serde_derive", "1.0.228", IO, false),
    ("serde_json", "1.0.157", IO, true),
    ("sha2", "0.10.9", IO, false),
    ("signature", "2.2.0", IO, false),
    ("similar", "2.7.0", IO, false),
    ("smallvec", "1.15.2", IO, false),
    ("stable_deref_trait", "1.2.1", IO, false),
    ("strum", "0.27.2", IO, false),
    ("strum_macros", "0.27.2", IO, false),
    ("subtle", "2.6.1", IO, false),
    ("syn", "2.0.118", IO, false),
    ("synstructure", "0.13.2", IO, false),
    ("thiserror", "1.0.69", IO, true),
    ("thiserror", "2.0.18", IO, true),
    ("thiserror-impl", "1.0.69", IO, false),
    ("thiserror-impl", "2.0.18", IO, false),
    ("tinystr", "0.8.3", IO, false),
    ("typenum", "1.20.1", IO, false),
    ("unicase", "2.9.0", IO, false),
    ("unicode-ident", "1.0.24", IO, false),
    ("universal-hash", "0.5.1", IO, false),
    ("url", "2.5.9", IO, false),
    ("utf8_iter", "1.0.4", IO, false),
    ("version_check", "0.9.5", IO, false),
    ("visibility", "0.1.1", IO, false),
    ("wasi", "0.11.1+wasi-snapshot-preview1", IO, false),
    ("writeable", "0.6.3", IO, false),
    ("x25519-dalek", "2.0.1", IO, false),
    ("yoke", "0.8.3", IO, false),
    ("yoke-derive", "0.8.2", IO, false),
    ("zerofrom", "0.1.8", IO, false),
    ("zerofrom-derive", "0.1.7", IO, false),
    ("zeroize", "1.9.0", IO, false),
    ("zeroize_derive", "1.5.0", IO, false),
    ("zerotrie", "0.2.4", IO, false),
    ("zerovec", "0.11.6", IO, false),
    ("zerovec-derive", "0.11.3", IO, false),
    ("zmij", "1.0.21", IO, true),
];

const FORBIDDEN: &[&str] = &[
    "ring", "aws-lc-rs", "openssl", "cc", "cmake", "bindgen", "pkg-config", "vcpkg", "cxx", "heapless", "postcard",
];

fn cargo(args: &[&str]) -> String {
    let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".into());
    let out = Command::new(cargo)
        .args(args)
        .current_dir(concat!(env!("CARGO_MANIFEST_DIR"), "/../.."))
        .output()
        .expect("cargo runs");
    assert!(out.status.success(), "{args:?}: {}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8(out.stdout).expect("utf-8")
}

/// `(name, version) -> features`, any target.
fn closure() -> BTreeMap<(String, String), BTreeSet<String>> {
    let tree = cargo(&[
        "tree", "--locked", "-p", "molt-daokey", "-e", "no-dev", "--target", "all", "--prefix", "none", "-f", "{p}|{f}",
    ]);
    let mut all: BTreeMap<_, BTreeSet<_>> = BTreeMap::new();
    for line in tree.lines() {
        let (package, features) = line.split_once('|').expect("format");
        let mut words = package.split_whitespace();
        let (Some(name), Some(version)) = (words.next(), words.next()) else { continue };
        let features = features.trim_end_matches(" (*)");
        all.entry((name.to_owned(), version.trim_start_matches('v').to_owned()))
            .or_default()
            .extend(features.split(',').filter(|f| !f.is_empty()).map(str::to_owned));
    }
    all
}

/// `(name, version) -> (source, links, has a build script)`.
fn packages() -> BTreeMap<(String, String), (String, bool, bool)> {
    let meta: Value = serde_json::from_str(&cargo(&["metadata", "--locked", "--format-version", "1"])).expect("json");
    let text = |v: &Value| v.as_str().unwrap_or_default().to_owned();
    meta["packages"]
        .as_array()
        .expect("packages")
        .iter()
        .map(|p| {
            let build = p["targets"]
                .as_array()
                .expect("targets")
                .iter()
                .any(|t| t["kind"].as_array().is_some_and(|k| k.iter().any(|k| k == "custom-build")));
            let source = p["source"].as_str().unwrap_or(PATH).to_owned();
            ((text(&p["name"]), text(&p["version"])), (source, p["links"].is_string(), build))
        })
        .collect()
}

#[test]
fn the_closure_is_exactly_the_pin() {
    let known = packages();
    let own = env!("CARGO_PKG_VERSION");
    let got: BTreeSet<_> = closure()
        .into_keys()
        .map(|key| {
            let (source, _, build) = &known[&key];
            // our own crates carry the release version
            let version = if source == PATH && key.1 == own { "workspace".to_owned() } else { key.1 };
            (key.0, version, source.clone(), *build)
        })
        .collect();
    let want: BTreeSet<_> =
        PIN.iter().map(|(n, v, s, b)| ((*n).to_owned(), (*v).to_owned(), (*s).to_owned(), *b)).collect();
    let new: Vec<_> = got.difference(&want).collect();
    let gone: Vec<_> = want.difference(&got).collect();
    assert!(new.is_empty() && gone.is_empty(), "not pinned: {new:#?}\npinned but absent: {gone:#?}");
}

#[test]
fn the_graph_has_no_ring_c_or_heapless() {
    let closure = closure();
    assert!(closure.keys().any(|(n, _)| n == "frost-core"), "the guard does not see the graph");
    let known = packages();
    let bad: Vec<_> = closure
        .keys()
        .filter(|key| FORBIDDEN.contains(&key.0.as_str()) || key.0.ends_with("-sys") || known[*key].1)
        .collect();
    assert!(bad.is_empty(), "native code or a nonce serializer: {bad:?}");
}

/// By this crate's own manifest: here no other crate's features count.
#[test]
fn x25519_wipes_its_secrets() {
    let on: Vec<_> = closure().into_iter().filter(|((n, _), _)| n == "x25519-dalek").collect();
    assert!(on.len() == 1 && on[0].1.contains("zeroize"), "{on:?}");
}

#[test]
fn frost_has_no_serializer_and_one_curve() {
    let closure = closure();
    for (name, want) in [("frost-core", &["internals"][..]), ("frost-ed25519", &[]), ("frost-rerandomized", &[])] {
        let on: Vec<_> = closure.iter().filter(|((n, _), _)| n == name).map(|(_, f)| f.clone()).collect();
        assert_eq!(on, [want.iter().map(|f| (*f).to_owned()).collect::<BTreeSet<_>>()], "{name}");
    }
    assert_eq!(closure.keys().filter(|(n, _)| n == "curve25519-dalek").count(), 1);
}
