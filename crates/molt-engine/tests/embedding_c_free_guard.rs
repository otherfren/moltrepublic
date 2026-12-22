// SPDX-License-Identifier: GPL-3.0-or-later
#![allow(missing_docs)]

//! No C, no C++ and no network client from the wiki meaning search's
//! embedding crates (`docs_archive/wiki/wiki_search.md` §4, owner condition
//! of 2026-12-12). Three layers, all on cargo's RESOLVED graph per feature
//! set: the rules (forbidden features and packages, `-sys`, build deps),
//! the PIN of the whole closure by name, version and source (the Cargo.lock
//! checksums tie each pin to content), and a scan of every pinned crate's
//! packaged sources for native code and sockets.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;

use serde_json::Value;

const ROOTS: [&str; 2] = ["model2vec-rs", "tokenizers"];

/// Workspace feature sets whose unification differs; `true` where the
/// `Tor` pins resolve.
const FEATURE_SETS: &[(&[&str], bool)] = &[
    (&[], false),
    (&["--features", "molt-app/embedded-tor"], true),
    (&["--features", "molt-app/ui-testing"], false),
    (&["--features", "molt-app/live-preview"], false),
    (&["--all-features"], true),
];

/// A crate absent from all of these is pinned off-host (`N`).
const NATIVE_TARGETS: [&str; 7] = [
    "x86_64-unknown-linux-gnu",
    "aarch64-unknown-linux-gnu",
    "aarch64-apple-darwin",
    "x86_64-apple-darwin",
    "x86_64-pc-windows-msvc",
    "aarch64-pc-windows-msvc",
    "x86_64-unknown-freebsd",
];

const FORBIDDEN_FEATURES: &[(&str, &[&str])] = &[
    ("esaxx-rs", &["default", "cpp", "cc"]),
    ("tokenizers", &["default", "onig", "esaxx_fast", "http", "hf-hub", "rustls-tls"]),
    ("model2vec-rs", &["default", "onig", "fancy-regex", "hf-hub", "ureq"]),
];

const REQUIRED_FEATURES: &[(&str, &str)] = &[("model2vec-rs", "local-only"), ("tokenizers", "fancy-regex")];

/// Native toolchains, C/C++ libraries and anything that can open a socket.
const FORBIDDEN_PACKAGES: &[&str] = &[
    "cc", "cmake", "cxx", "cxx-build", "bindgen", "pkg-config", "autocfg", "vcpkg", "system-deps",
    "onig", "onig_sys", "esaxx-sys", "openssl", "openssl-sys", "native-tls", "ring", "rustls", "curl",
    "hf-hub", "ureq", "reqwest", "hyper", "h2", "http", "tokio", "mio", "socket2", "attohttpc",
];

const WASM_SYS: [&str; 2] = ["js-sys", "web-sys"];

const IO: &str = "registry+https://github.com/rust-lang/crates.io-index";

/// Has a build script.
const B: u8 = 1;
/// Has a `links` key.
const L: u8 = 2;
/// Is a proc-macro.
const P: u8 = 4;
/// Reached on none of `NATIVE_TARGETS`.
const N: u8 = 8;

#[derive(Clone, Copy, PartialEq, Debug)]
enum In {
    /// Every feature set.
    All,
    /// Only the feature sets marked `true` in `FEATURE_SETS`.
    Tor,
}
use In::{All, Tor};

/// (name, version, source, flags, feature sets, reason for B/L/P).
type Pin = (&'static str, &'static str, &'static str, u8, In, &'static str);

/// The whole closure. A change here is a dependency decision: read the
/// crate's build script, shipped non-Rust files and new features first.
const PIN: &[Pin] = &[
    ("ahash", "0.8.12", IO, B, All, "prints target cfgs"),
    ("aho-corasick", "1.1.4", IO, 0, All, ""),
    ("anyhow", "1.0.103", IO, B, All, "rustc probe"),
    ("base64", "0.13.1", IO, 0, All, ""),
    ("bit-set", "0.8.0", IO, 0, All, ""),
    ("bit-vec", "0.8.0", IO, 0, All, ""),
    ("castaway", "0.2.4", IO, 0, All, ""),
    ("cfg-if", "1.0.4", IO, 0, All, ""),
    ("compact_str", "0.9.1", IO, 0, All, ""),
    ("critical-section", "1.2.0", IO, 0, All, ""),
    ("crossbeam-deque", "0.8.6", IO, 0, All, ""),
    ("crossbeam-epoch", "0.9.21", IO, B, All, "prints target cfgs"),
    ("crossbeam-utils", "0.8.21", IO, B, All, "prints target cfgs"),
    ("crunchy", "0.2.4", IO, B | N, All, "writes generated Rust"),
    ("darling", "0.20.11", IO, 0, All, ""),
    ("darling_core", "0.20.11", IO, 0, All, ""),
    ("darling_macro", "0.20.11", IO, P, All, "derive"),
    ("dary_heap", "0.3.9", IO, 0, All, ""),
    ("derive_builder", "0.20.2", IO, 0, All, ""),
    ("derive_builder_core", "0.20.2", IO, 0, All, ""),
    ("derive_builder_macro", "0.20.2", IO, P, All, "derive"),
    ("either", "1.16.0", IO, 0, All, ""),
    ("esaxx-rs", "0.1.10", IO, B, All, "empty unless forbidden `cpp`"),
    ("fancy-regex", "0.14.0", IO, 0, All, ""),
    ("fnv", "1.0.7", IO, 0, All, ""),
    ("getrandom", "0.3.4", IO, B, All, "rustc probe"),
    ("half", "2.7.1", IO, 0, All, ""),
    ("ident_case", "1.0.1", IO, 0, All, ""),
    ("itertools", "0.14.0", IO, 0, All, ""),
    ("itoa", "1.0.18", IO, 0, All, ""),
    ("libc", "0.2.192", IO, B, All, "rustc probe"),
    ("log", "0.4.33", IO, 0, All, ""),
    ("macro_rules_attribute", "0.2.3", IO, 0, All, ""),
    ("macro_rules_attribute-proc_macro", "0.2.3", IO, P, All, "attribute macro"),
    ("memchr", "2.8.2", IO, 0, All, ""),
    ("minimal-lexical", "0.2.1", IO, 0, All, ""),
    ("model2vec-rs", "0.6.0", IO, 0, All, ""),
    ("monostate", "0.1.18", IO, 0, All, ""),
    ("monostate-impl", "0.1.18", IO, P, All, "derive"),
    ("nom", "7.1.3", IO, 0, All, ""),
    ("once_cell", "1.21.4", IO, 0, All, ""),
    ("paste", "1.0.15", IO, B | P, All, "rustc probe; token macro"),
    ("pastey", "0.2.3", IO, P, All, "token macro"),
    ("portable-atomic", "1.13.1", IO, B, All, "rustc probe, target cfgs"),
    ("ppv-lite86", "0.2.21", IO, 0, All, ""),
    ("proc-macro2", "1.0.106", IO, B, All, "rustc probe"),
    ("quote", "1.0.46", IO, B, All, "rustc probe"),
    ("r-efi", "5.3.0", IO, N, All, ""),
    ("rand", "0.9.4", IO, 0, All, ""),
    ("rand_chacha", "0.9.0", IO, 0, All, ""),
    ("rand_core", "0.9.5", IO, 0, All, ""),
    ("rayon", "1.12.0", IO, 0, All, ""),
    ("rayon-cond", "0.4.0", IO, 0, All, ""),
    ("rayon-core", "1.13.0", IO, B | L, All, "one-copy `links` marker, links nothing"),
    ("regex", "1.12.4", IO, 0, All, ""),
    ("regex-automata", "0.4.14", IO, 0, All, ""),
    ("regex-syntax", "0.8.11", IO, 0, All, ""),
    ("rustversion", "1.0.22", IO, B | P, All, "rustc probe; attribute macro"),
    ("ryu", "1.0.23", IO, 0, All, ""),
    ("safetensors", "0.5.3", IO, 0, All, ""),
    ("serde", "1.0.228", IO, B, All, "rustc probe"),
    ("serde_core", "1.0.228", IO, B, All, "rustc probe"),
    ("serde_derive", "1.0.228", IO, P, All, "derive"),
    ("serde_json", "1.0.157", IO, B, All, "prints target cfgs, writes a re-export module"),
    ("smallvec", "1.15.2", IO, 0, All, ""),
    ("spm_precompiled", "0.1.4", IO, 0, All, ""),
    ("static_assertions", "1.1.0", IO, 0, All, ""),
    ("strsim", "0.11.1", IO, 0, All, ""),
    ("syn", "2.0.118", IO, 0, All, ""),
    ("thiserror", "2.0.18", IO, B, All, "rustc probe"),
    ("thiserror-impl", "2.0.18", IO, P, All, "derive"),
    ("tokenizers", "0.21.4", IO, 0, All, ""),
    ("unicode-ident", "1.0.24", IO, 0, All, ""),
    ("unicode-normalization-alignments", "0.1.12", IO, 0, All, ""),
    ("unicode-segmentation", "1.13.3", IO, 0, All, ""),
    ("unicode_categories", "0.1.1", IO, 0, All, ""),
    ("version_check", "0.9.5", IO, 0, All, ""),
    ("wasip2", "1.0.4+wasi-0.2.12", IO, N, All, ""),
    ("wit-bindgen", "0.57.1", IO, B | N, All, "static-links its prebuilt wasm `.a`"),
    ("zerocopy", "0.8.52", IO, B, All, "rustc probe"),
    ("zerocopy-derive", "0.8.52", IO, P, All, "derive"),
    ("zmij", "1.0.21", IO, B, All, "rustc probe"),
    ("bumpalo", "3.20.3", IO, N, Tor, ""),
    ("futures-channel", "0.3.32", IO, N, Tor, ""),
    ("futures-core", "0.3.32", IO, N, Tor, ""),
    ("futures-io", "0.3.32", IO, N, Tor, ""),
    ("futures-macro", "0.3.32", IO, P | N, Tor, "async macros"),
    ("futures-sink", "0.3.32", IO, N, Tor, ""),
    ("futures-task", "0.3.32", IO, N, Tor, ""),
    ("futures-util", "0.3.32", IO, N, Tor, ""),
    ("js-sys", "0.3.103", IO, N, Tor, ""),
    ("pin-project-lite", "0.2.19", IO, N, Tor, ""),
    ("slab", "0.4.12", IO, N, Tor, ""),
    ("wasm-bindgen", "0.2.126", IO, B | N, Tor, "wasm link args"),
    ("wasm-bindgen-macro", "0.2.126", IO, P | N, Tor, "attribute macro"),
    ("wasm-bindgen-macro-support", "0.2.126", IO, N, Tor, ""),
    ("wasm-bindgen-shared", "0.2.126", IO, B | L | N, Tor, "`links` marker; git rev probe"),
];

/// Code-pattern hits in packaged sources, each read by hand.
const SCAN_ALLOW: &[(&str, &str, &str)] = &[
    ("anyhow", "command", "rustc probe"),
    ("compact_str", "asm", "empty optimization barrier"),
    ("esaxx-rs", "extern", "behind forbidden `cc`"),
    ("getrandom", "asm", "raw getrandom syscall, rndr"),
    ("getrandom", "command", "rustc probe"),
    ("getrandom", "extern", "platform RNG calls of the C runtime std links"),
    ("getrandom", "link", "system RNG libraries, wasm imports"),
    ("half", "asm", "aarch64 fp16 conversions"),
    ("js-sys", "extern", "wasm imports"),
    ("libc", "command", "rustc probe"),
    ("libc", "extern", "the platform C runtime std links"),
    ("libc", "link", "the platform C runtime std links"),
    ("log", "net", "address types in kv values"),
    ("minimal-lexical", "asm", "x87 control word"),
    ("paste", "command", "rustc probe"),
    ("portable-atomic", "asm", "atomics"),
    ("portable-atomic", "command", "rustc probe"),
    ("portable-atomic", "extern", "OS cpu-feature queries"),
    ("portable-atomic", "link", "fuchsia zircon"),
    ("proc-macro2", "command", "rustc probe"),
    ("quote", "command", "rustc probe"),
    ("rustversion", "command", "rustc probe"),
    ("serde", "command", "rustc probe"),
    ("serde", "net", "address type impls"),
    ("serde_core", "command", "rustc probe"),
    ("serde_core", "net", "address type impls"),
    ("thiserror", "command", "rustc probe"),
    ("version_check", "command", "rustc probe"),
    ("wasip2", "extern", "WASI imports"),
    ("wasip2", "link", "WASI imports"),
    ("wasip2", "net", "WASI socket bindings, off-host"),
    ("wasm-bindgen", "extern", "wasm imports"),
    ("wasm-bindgen", "link", "wasm imports"),
    ("wasm-bindgen", "linkflag", "wasm export arg"),
    ("wasm-bindgen-macro-support", "extern", "generates wasm imports"),
    ("wasm-bindgen-macro-support", "link", "generates wasm imports"),
    ("wasm-bindgen-shared", "command", "git rev probe"),
    ("wit-bindgen", "extern", "wasm cabi"),
    ("wit-bindgen", "link", "wasm imports"),
    ("wit-bindgen", "linkflag", "its prebuilt wasm `.a`, off-host"),
    ("zerocopy", "command", "rustc probe"),
    ("zmij", "asm", "empty optimization barriers"),
    ("zmij", "command", "rustc probe"),
];

/// Shipped native sources and objects.
const SHIPPED_ALLOW: &[(&str, &str, &str)] = &[
    ("esaxx-rs", "src/esaxx.cpp", "compiled only under forbidden `cpp`"),
    ("fancy-regex", "tests/oniguruma/test_utf8.c", "test data"),
    ("fancy-regex", "tests/oniguruma/test_utf8_ignore.c", "test data"),
    ("wit-bindgen", "src/rt/libwit_bindgen_cabi.a", "wasm object, off-host"),
    ("wit-bindgen", "src/rt/wit_bindgen_cabi_realloc.c", "source of that object"),
    ("wit-bindgen", "src/rt/wit_bindgen_cabi_realloc.o", "wasm object, off-host"),
    ("wit-bindgen", "src/rt/wit_bindgen_cabi_wasip3.c", "source of that object"),
    ("wit-bindgen", "src/rt/wit_bindgen_cabi_wasip3.o", "wasm object, off-host"),
];

const SHIPPED_EXT: &[&str] = &["c", "cc", "cpp", "cxx", "h", "hpp", "s", "asm", "a", "o", "obj", "lib", "so", "dylib", "dll"];

struct Decl {
    name: String,
    extern_name: String,
    kind: String,
    features: Vec<String>,
    uses_default: bool,
}

struct Pkg {
    name: String,
    version: String,
    /// `None` for a path source.
    source: Option<String>,
    links: Option<String>,
    build_script: bool,
    proc_macro: bool,
    dir: PathBuf,
    features: BTreeMap<String, Vec<String>>,
    decls: Vec<Decl>,
}

impl Pkg {
    fn flags(&self) -> u8 {
        (if self.build_script { B } else { 0 }) | (if self.links.is_some() { L } else { 0 }) | (if self.proc_macro { P } else { 0 })
    }

    fn source(&self) -> &str {
        self.source.as_deref().unwrap_or("(path)")
    }
}

struct Edge {
    to: String,
    extern_name: String,
    kinds: Vec<(String, Option<String>)>,
}

struct Graph {
    label: String,
    pkgs: BTreeMap<String, Pkg>,
    deps: BTreeMap<String, Vec<Edge>>,
    features: BTreeMap<String, BTreeSet<String>>,
}

fn s(v: &Value) -> String {
    v.as_str().unwrap_or_default().to_string()
}

fn strs(v: &Value) -> Vec<String> {
    v.as_array().map(|a| a.iter().map(s).collect()).unwrap_or_default()
}

fn flag_names(f: u8) -> String {
    let names: Vec<&str> = [(B, "build script"), (L, "links"), (P, "proc-macro"), (N, "off-host")]
        .iter()
        .filter(|(b, _)| f & b != 0)
        .map(|(_, n)| *n)
        .collect();
    if names.is_empty() { "none".into() } else { names.join(" + ") }
}

impl Graph {
    fn parse(label: &str, m: &Value) -> Graph {
        let mut pkgs = BTreeMap::new();
        for p in m["packages"].as_array().expect("packages") {
            let features = p["features"]
                .as_object()
                .map(|o| o.iter().map(|(k, v)| (k.clone(), strs(v))).collect())
                .unwrap_or_default();
            let decls = p["dependencies"]
                .as_array()
                .map(|a| {
                    a.iter()
                        .map(|d| {
                            let name = s(&d["name"]);
                            let extern_name = d["rename"].as_str().unwrap_or(&name).replace('-', "_");
                            Decl {
                                name,
                                extern_name,
                                kind: d["kind"].as_str().unwrap_or("normal").to_string(),
                                features: strs(&d["features"]),
                                uses_default: d["uses_default_features"].as_bool().unwrap_or(true),
                            }
                        })
                        .collect()
                })
                .unwrap_or_default();
            let kinds: Vec<String> =
                p["targets"].as_array().map(|t| t.iter().flat_map(|t| strs(&t["kind"])).collect()).unwrap_or_default();
            let dir = Path::new(p["manifest_path"].as_str().unwrap_or_default()).parent().map(Path::to_path_buf).unwrap_or_default();
            pkgs.insert(
                s(&p["id"]),
                Pkg {
                    name: s(&p["name"]),
                    version: s(&p["version"]),
                    source: p["source"].as_str().map(str::to_string),
                    links: p["links"].as_str().map(str::to_string),
                    build_script: kinds.iter().any(|k| k == "custom-build"),
                    proc_macro: kinds.iter().any(|k| k == "proc-macro"),
                    dir,
                    features,
                    decls,
                },
            );
        }
        let mut deps = BTreeMap::new();
        let mut features = BTreeMap::new();
        for n in m["resolve"]["nodes"].as_array().expect("resolve nodes") {
            let id = s(&n["id"]);
            let edges = n["deps"]
                .as_array()
                .map(|a| {
                    a.iter()
                        .map(|d| Edge {
                            to: s(&d["pkg"]),
                            extern_name: s(&d["name"]),
                            kinds: d["dep_kinds"]
                                .as_array()
                                .map(|k| {
                                    k.iter()
                                        .map(|k| {
                                            (
                                                k["kind"].as_str().unwrap_or("normal").to_string(),
                                                k["target"].as_str().map(str::to_string),
                                            )
                                        })
                                        .collect()
                                })
                                .unwrap_or_default(),
                        })
                        .collect()
                })
                .unwrap_or_default();
            deps.insert(id.clone(), edges);
            features.insert(id, strs(&n["features"]).into_iter().collect());
        }
        Graph { label: label.to_string(), pkgs, deps, features }
    }

    fn name(&self, id: &str) -> String {
        self.pkgs.get(id).map(|p| p.name.clone()).unwrap_or_else(|| id.to_string())
    }

    fn ids_named(&self, name: &str) -> Vec<String> {
        self.deps.keys().filter(|id| self.name(id) == name).cloned().collect()
    }

    /// Normal and build edges from the roots (an edge without kinds is
    /// followed); each package maps to the one that first reached it.
    fn closure(&self) -> BTreeMap<String, Option<String>> {
        let mut seen: BTreeMap<String, Option<String>> = BTreeMap::new();
        let mut queue: VecDeque<String> = VecDeque::new();
        for r in ROOTS {
            for id in self.ids_named(r) {
                seen.insert(id.clone(), None);
                queue.push_back(id);
            }
        }
        while let Some(id) = queue.pop_front() {
            for e in self.deps.get(&id).into_iter().flatten() {
                let dev_only = !e.kinds.is_empty() && e.kinds.iter().all(|(k, _)| k == "dev");
                if dev_only || seen.contains_key(&e.to) {
                    continue;
                }
                seen.insert(e.to.clone(), Some(id.clone()));
                queue.push_back(e.to.clone());
            }
        }
        seen
    }

    fn closure_names(&self) -> BTreeSet<String> {
        self.closure().into_keys().map(|id| self.name(&id)).collect()
    }

    fn path(&self, closure: &BTreeMap<String, Option<String>>, id: &str) -> String {
        let mut chain = vec![self.name(id)];
        let mut at = id.to_string();
        while let Some(Some(up)) = closure.get(&at) {
            chain.push(self.name(up));
            at = up.clone();
        }
        chain.reverse();
        chain.join(" -> ")
    }

    /// Who turned `feat` on in `id`, as chains ending in `<name>/<feat>`.
    fn blame(&self, id: &str, feat: &str, depth: usize) -> Vec<String> {
        let me = self.name(id);
        let here = format!("{me}/{feat}");
        if depth > 8 {
            return vec![format!("... -> {here}")];
        }
        let mut out = Vec::new();
        let on = self.features.get(id).cloned().unwrap_or_default();
        if let Some(pkg) = self.pkgs.get(id) {
            for (g, list) in &pkg.features {
                if g != feat && on.contains(g) && list.iter().any(|x| x == feat) {
                    for up in self.blame(id, g, depth + 1) {
                        out.push(format!("{up} -> {here}"));
                    }
                }
            }
        }
        for (from, edges) in &self.deps {
            for e in edges.iter().filter(|e| e.to == id) {
                let Some(fp) = self.pkgs.get(from) else { continue };
                let mut decls: Vec<&Decl> = fp.decls.iter().filter(|d| d.extern_name == e.extern_name).collect();
                if decls.is_empty() {
                    decls = fp.decls.iter().filter(|d| d.name == me).collect();
                }
                for d in decls {
                    if d.features.iter().any(|x| x == feat) || (feat == "default" && d.uses_default) {
                        out.push(format!("{} ({} dependency on {me}) -> {here}", fp.name, d.kind));
                    }
                }
                let from_on = self.features.get(from).cloned().unwrap_or_default();
                for (g, list) in &fp.features {
                    let hit = list.iter().any(|x| {
                        x == &format!("{}/{feat}", e.extern_name.replace('_', "-"))
                            || x == &format!("{}?/{feat}", e.extern_name.replace('_', "-"))
                            || x == &format!("{me}/{feat}")
                            || x == &format!("{me}?/{feat}")
                    });
                    if hit && from_on.contains(g) {
                        for up in self.blame(from, g, depth + 1) {
                            out.push(format!("{up} -> {here}"));
                        }
                    }
                }
            }
        }
        if out.is_empty() {
            out.push(format!("(command line or workspace) -> {here}"));
        }
        out.sort();
        out.dedup();
        out
    }
}

fn workspace() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn metadata(args: &[&str]) -> Value {
    let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".into());
    let out = Command::new(cargo)
        .args(["metadata", "--offline", "--locked", "--format-version", "1"])
        .args(args)
        .current_dir(workspace())
        .output()
        .expect("cargo metadata runs");
    assert!(
        out.status.success(),
        "cargo metadata {args:?} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout).expect("cargo metadata emits JSON")
}

/// One feature set: its full graph and the closure names each sampled host
/// triple reaches.
struct SetView {
    tor: bool,
    graph: Graph,
    native: BTreeSet<String>,
}

fn resolved() -> &'static [SetView] {
    static SETS: OnceLock<Vec<SetView>> = OnceLock::new();
    SETS.get_or_init(|| {
        std::thread::scope(|scope| {
            let full: Vec<_> = FEATURE_SETS.iter().map(|(set, tor)| (set, *tor, scope.spawn(move || metadata(set)))).collect();
            // features only add edges, so `--all-features` reaches a superset of every set on each host
            let natives: Vec<_> = NATIVE_TARGETS
                .iter()
                .map(|t| scope.spawn(move || Graph::parse(t, &metadata(&["--all-features", "--filter-platform", t])).closure_names()))
                .collect();
            let native: BTreeSet<String> = natives.into_iter().flat_map(|n| n.join().expect("metadata thread")).collect();
            full.into_iter()
                .map(|(set, tor, m)| {
                    let label = if set.is_empty() { "default".to_string() } else { set.join(" ") };
                    SetView { tor, graph: Graph::parse(&label, &m.join().expect("metadata thread")), native: native.clone() }
                })
                .collect()
        })
    })
}

/// (name, version) -> (source, checksum) from a Cargo.lock.
type Lock = BTreeMap<(String, String), (String, Option<String>)>;

fn parse_lock(text: &str) -> Lock {
    let mut lock = Lock::new();
    for block in text.split("[[package]]").skip(1) {
        let field = |key: &str| {
            block.lines().find_map(|l| l.strip_prefix(&format!("{key} = \"")).and_then(|v| v.strip_suffix('"')).map(str::to_string))
        };
        if let (Some(name), Some(version)) = (field("name"), field("version")) {
            lock.insert((name, version), (field("source").unwrap_or_else(|| "(path)".into()), field("checksum")));
        }
    }
    lock
}

/// The rules over one feature set; `native` is what the sampled host
/// triples reach.
fn violations(all: &Graph, native: &BTreeSet<String>) -> Vec<String> {
    let mut v = Vec::new();
    let tag = &all.label;
    let closure = all.closure();
    for r in ROOTS {
        if all.ids_named(r).is_empty() {
            v.push(format!("[{tag}] `{r}` is not in the resolved graph: this guard is blind"));
        }
    }
    let off_host = |name: &str| !native.contains(name);
    for (pkg, feats) in FORBIDDEN_FEATURES {
        for id in all.ids_named(pkg) {
            let on = all.features.get(&id).cloned().unwrap_or_default();
            for f in feats.iter().filter(|f| on.contains(**f)) {
                v.push(format!(
                    "[{tag}] forbidden feature `{pkg}/{f}` is ON, enabled via:\n    {}",
                    all.blame(&id, f, 0).join("\n    ")
                ));
            }
        }
    }
    for (pkg, f) in REQUIRED_FEATURES {
        for id in all.ids_named(pkg) {
            if !all.features.get(&id).is_some_and(|on| on.contains(*f)) {
                v.push(format!("[{tag}] `{pkg}/{f}` is OFF"));
            }
        }
    }
    for id in closure.keys() {
        let Some(p) = all.pkgs.get(id) else { continue };
        let name = p.name.as_str();
        let at = || format!("{} {} (via {})", name, p.version, all.path(&closure, id));
        if FORBIDDEN_PACKAGES.contains(&name) {
            v.push(format!("[{tag}] forbidden package {}", at()));
        }
        if (name.ends_with("-sys") || name.ends_with("_sys")) && !(WASM_SYS.contains(&name) && off_host(name)) {
            v.push(format!("[{tag}] native library binding {}", at()));
        }
        for e in all.deps.get(id).into_iter().flatten() {
            let dep = all.name(&e.to);
            if e.kinds.is_empty() {
                v.push(format!("[{tag}] edge {name} -> {dep} has no dep_kinds: unclassifiable"));
            }
            if e.kinds.iter().any(|(k, _)| k == "build") && FORBIDDEN_PACKAGES.contains(&dep.as_str()) {
                v.push(format!("[{tag}] build-dependency `{dep}` of {}", at()));
            }
        }
    }
    v
}

const UPDATE: &str = "read its build script, shipped non-Rust files and features, then update PIN";

/// Every set's closure against `pin`, and every closure package against
/// the lockfile. Messages are merged across the sets they occur in.
fn pin_violations(sets: &[SetView], pin: &[Pin], lock: &Lock) -> Vec<String> {
    let mut found: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let mut note = |msg: String, label: &str| {
        found.entry(msg).or_default().insert(label.to_string());
    };
    let mut seen_rows = BTreeSet::new();
    for (name, version, source, flags, _, why) in pin {
        if why.is_empty() == (flags & (B | L | P) != 0) {
            note(format!("PIN `{name}`: a reason exactly for a build script, `links` or proc-macro"), "PIN");
        }
        if *source != IO {
            note(format!("PIN `{name}`: source {source} is not crates.io"), "PIN");
        }
        if !seen_rows.insert((name, version)) {
            note(format!("PIN `{name}` {version} twice"), "PIN");
        }
    }
    let mut native = BTreeSet::new();
    let mut present = BTreeSet::new();
    for set in sets {
        let g = &set.graph;
        let label = g.label.as_str();
        native.extend(set.native.iter().cloned());
        let closure = g.closure();
        let mut got: BTreeMap<&str, BTreeMap<&str, (&str, &Pkg)>> = BTreeMap::new();
        for id in closure.keys() {
            if let Some(p) = g.pkgs.get(id) {
                got.entry(&p.name).or_default().insert(&p.version, (id, p));
                present.insert(p.name.clone());
            }
        }
        let mut want: BTreeMap<&str, BTreeMap<&str, &Pin>> = BTreeMap::new();
        for row in pin.iter().filter(|r| r.4 == All || set.tor) {
            want.entry(row.0).or_default().insert(row.1, row);
        }
        let names: BTreeSet<&str> = got.keys().chain(want.keys()).copied().collect();
        for name in names {
            let gv = got.get(name).cloned().unwrap_or_default();
            let wv = want.get(name).cloned().unwrap_or_default();
            let gk: Vec<&str> = gv.keys().copied().collect();
            let wk: Vec<&str> = wv.keys().copied().collect();
            if gk == wk {
                for (ver, (_, p)) in &gv {
                    let row = wv[ver];
                    if p.source() != row.2 {
                        note(format!("`{name}` {ver} source {} -> {}: {UPDATE}", row.2, p.source()), label);
                    }
                    if p.flags() != row.3 & !N {
                        note(
                            format!("`{name}` {ver} pinned as {} but is {}: {UPDATE}", flag_names(row.3 & !N), flag_names(p.flags())),
                            label,
                        );
                    }
                }
            } else if wk.is_empty() {
                for (ver, (id, _)) in &gv {
                    note(format!("`{name}` {ver} enters the closure via {}: {UPDATE}", g.path(&closure, id)), label);
                }
            } else if gk.is_empty() {
                note(format!("`{name}` {} leaves the closure: drop its PIN row", wk.join(", ")), label);
            } else {
                note(format!("`{name}` {} -> {}: {UPDATE}", wk.join(", "), gk.join(", ")), label);
            }
        }
        for (name, vers) in &got {
            for (ver, (_, p)) in vers {
                match lock.get(&(name.to_string(), ver.to_string())) {
                    None => note(format!("`{name}` {ver} is not in Cargo.lock"), label),
                    Some((src, sum)) => {
                        if src != p.source() {
                            note(format!("`{name}` {ver} is {src} in Cargo.lock but {} resolved", p.source()), label);
                        }
                        if !sum.as_deref().is_some_and(|c| c.len() == 64 && c.bytes().all(|b| b.is_ascii_hexdigit())) {
                            note(format!("`{name}` {ver} has no checksum in Cargo.lock: a path or git source"), label);
                        }
                    }
                }
            }
        }
    }
    for (name, _, _, flags, ..) in pin.iter().filter(|r| present.contains(r.0)) {
        let off = !native.contains(*name);
        if off != (flags & N != 0) {
            let is = if off { "reached on no sampled host triple" } else { "reached on a host triple" };
            note(format!("`{name}` pinned {} but {is}", if flags & N != 0 { "off-host" } else { "on-host" }), "hosts");
        }
    }
    found.into_iter().map(|(m, sets)| format!("{m} [{}]", sets.into_iter().collect::<Vec<_>>().join(", "))).collect()
}

/// A finding in a package tree: (kind, path relative to its root, line or 0, text).
type Hit = (&'static str, String, usize, String);

fn code_kinds(line: &str) -> Vec<&'static str> {
    // each pattern holds one of these unbroken, so most lines skip the copy
    if !["net", "Tcp", "Udp", "Unix", "link", "extern", "asm", "Command", "rustc-", "socket", "connect"].iter().any(|k| line.contains(k)) {
        return Vec::new();
    }
    let c: String = line.chars().filter(|ch| !ch.is_whitespace()).collect();
    let any = |pats: &[&str]| pats.iter().any(|p| c.contains(p));
    let mut kinds = Vec::new();
    if any(&["std::net", "unix::net", "TcpStream", "TcpListener", "UdpSocket", "UnixStream", "UnixListener", "UnixDatagram", "libc::socket(", "libc::connect("]) {
        kinds.push("net");
    }
    if any(&["#[link(", "#![link(", "#[link_name", "link_name="]) {
        kinds.push("link");
    }
    let foreign = c.contains("extern{")
        || c.match_indices("extern\"").any(|(i, m)| {
            c[i + m.len()..].split_once('"').is_some_and(|(abi, rest)| abi != "Rust" && rest.starts_with('{'))
        });
    if foreign {
        kinds.push("extern");
    }
    let asm = c.match_indices("asm!").any(|(i, _)| {
        let before = &c[..i];
        before.ends_with("global_") || before.ends_with("naked_") || !before.ends_with(|ch: char| ch.is_alphanumeric() || ch == '_')
    });
    if asm {
        kinds.push("asm");
    }
    if any(&["Command::new", "process::Command"]) {
        kinds.push("command");
    }
    if any(&["rustc-link-lib", "rustc-link-search", "rustc-flags", "rustc-link-arg"]) {
        kinds.push("linkflag");
    }
    kinds
}

/// Shipped native files anywhere; code patterns in `.rs` outside the
/// top-level `tests`, `benches` and `examples` and outside comments.
fn scan(root: &Path) -> Vec<Hit> {
    let mut hits = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            hits.push(("unreadable", dir.display().to_string(), 0, String::new()));
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
                continue;
            }
            let rel = path.strip_prefix(root).unwrap_or(&path).to_string_lossy().replace('\\', "/");
            let file = path.file_name().map(|f| f.to_string_lossy().to_lowercase()).unwrap_or_default();
            let ext = file.rsplit_once('.').map(|(_, e)| e).unwrap_or_default();
            if SHIPPED_EXT.contains(&ext) || file.contains(".so.") {
                hits.push(("shipped", rel.clone(), 0, String::new()));
            }
            let top = rel.split('/').next().unwrap_or_default();
            if ext != "rs" || (rel.contains('/') && ["tests", "benches", "examples"].contains(&top)) {
                continue;
            }
            let Ok(bytes) = std::fs::read(&path) else { continue };
            for (i, line) in String::from_utf8_lossy(&bytes).lines().enumerate() {
                let t = line.trim_start();
                if t.starts_with("//") || t.starts_with("/*") || t.starts_with('*') {
                    continue;
                }
                for kind in code_kinds(line) {
                    hits.push((kind, rel.clone(), i + 1, t.chars().take(100).collect()));
                }
            }
        }
    }
    hits.sort();
    hits
}

/// Every hit of every crate must be allowed; every allow must still hit.
fn scan_violations(
    crates: &BTreeMap<String, Vec<Hit>>,
    code_allow: &[(&str, &str, &str)],
    shipped_allow: &[(&str, &str, &str)],
) -> Vec<String> {
    let mut v = Vec::new();
    let mut used = BTreeSet::new();
    for (name, hits) in crates {
        let mut unlisted: BTreeMap<&str, Vec<&Hit>> = BTreeMap::new();
        for h in hits {
            if h.0 == "shipped" {
                if shipped_allow.iter().any(|(c, p, _)| c == name && *p == h.1) {
                    used.insert(("shipped", name.clone(), h.1.clone()));
                } else {
                    v.push(format!("`{name}` ships {}: read it, then list it in SHIPPED_ALLOW", h.1));
                }
            } else if code_allow.iter().any(|(c, k, _)| c == name && *k == h.0) {
                used.insert(("code", name.clone(), h.0.to_string()));
            } else {
                unlisted.entry(h.0).or_default().push(h);
            }
        }
        for (kind, hs) in unlisted {
            let more = if hs.len() > 1 { format!(" (+{} more)", hs.len() - 1) } else { String::new() };
            v.push(format!("`{name}` {kind} at {}:{}: `{}`{more}: read it, then list it in SCAN_ALLOW", hs[0].1, hs[0].2, hs[0].3));
        }
    }
    for (c, k, _) in code_allow {
        if !used.contains(&("code", c.to_string(), k.to_string())) {
            v.push(format!("stale SCAN_ALLOW `{c}` {k}: no such hit"));
        }
    }
    for (c, p, _) in shipped_allow {
        if !used.contains(&("shipped", c.to_string(), p.to_string())) {
            v.push(format!("stale SHIPPED_ALLOW `{c}` {p}: no such file"));
        }
    }
    v
}

/// KEYSTONE - no feature set's resolved graph brings C, C++ or a network
/// client in through the embedding crates.
#[test]
fn the_embedding_closure_is_free_of_c_cpp_and_network() {
    let all: Vec<String> = resolved().iter().flat_map(|s| violations(&s.graph, &s.native)).collect();
    assert!(all.is_empty(), "embedding closure:\n{}", all.join("\n"));
}

/// KEYSTONE - the closure is exactly PIN in every feature set, from
/// crates.io, with a Cargo.lock checksum.
#[test]
fn the_embedding_closure_is_exactly_the_pin() {
    let lock = parse_lock(&std::fs::read_to_string(workspace().join("Cargo.lock")).expect("Cargo.lock"));
    let v = pin_violations(resolved(), PIN, &lock);
    assert!(v.is_empty(), "embedding pin:\n{}", v.join("\n"));
}

/// KEYSTONE - no pinned crate ships native code or opens a socket beyond
/// what the allowlists name.
#[test]
fn the_embedding_sources_carry_no_native_code_or_sockets() {
    let mut dirs: BTreeMap<PathBuf, String> = BTreeMap::new();
    for set in resolved() {
        for id in set.graph.closure().keys() {
            if let Some(p) = set.graph.pkgs.get(id) {
                dirs.insert(p.dir.clone(), p.name.clone());
            }
        }
    }
    let mut crates: BTreeMap<String, Vec<Hit>> = BTreeMap::new();
    for (dir, name) in &dirs {
        assert!(dir.join("Cargo.toml").is_file(), "`{name}` sources not on disk at {}", dir.display());
        crates.entry(name.clone()).or_default().extend(scan(dir));
    }
    let v = scan_violations(&crates, SCAN_ALLOW, SHIPPED_ALLOW);
    assert!(v.is_empty(), "embedding sources:\n{}", v.join("\n"));
}

mod rules_bite {
    use super::*;
    use serde_json::json;

    fn pkg(name: &str, links: Option<&str>, build: bool, features: Value, deps: Value) -> Value {
        let kinds = if build { json!([["lib"], ["custom-build"]]) } else { json!([["lib"]]) };
        let targets: Vec<Value> = kinds.as_array().expect("kinds").iter().map(|k| json!({ "kind": k })).collect();
        json!({ "id": name, "name": name, "version": "1.0.0", "source": IO, "links": links, "targets": targets,
                "features": features, "dependencies": deps, "manifest_path": format!("/x/{name}/Cargo.toml") })
    }

    fn decl(name: &str, features: &[&str], default: bool) -> Value {
        json!({ "name": name, "rename": null, "kind": null, "features": features, "uses_default_features": default })
    }

    fn node(id: &str, deps: &[(&str, &str, Option<&str>)], features: &[&str]) -> Value {
        let deps: Vec<Value> = deps
            .iter()
            .map(|(to, kind, target)| {
                let kind = if *kind == "normal" { Value::Null } else { json!(kind) };
                json!({ "name": to.replace('-', "_"), "pkg": to, "dep_kinds": [{ "kind": kind, "target": target }] })
            })
            .collect();
        json!({ "id": id, "deps": deps, "features": features })
    }

    fn graph(label: &str, packages: Vec<Value>, nodes: Vec<Value>) -> Graph {
        Graph::parse(label, &json!({ "packages": packages, "resolve": { "nodes": nodes } }))
    }

    /// The clean shape: an app takes tokenizers without defaults.
    fn base(extra_pkgs: Vec<Value>, extra_nodes: Vec<Value>, tok_feats: &[&str], esaxx_feats: &[&str]) -> Graph {
        let mut packages = vec![
            pkg("app", None, false, json!({}), json!([decl("tokenizers", &["fancy-regex"], false), decl("model2vec-rs", &["local-only"], false)])),
            pkg("model2vec-rs", None, false, json!({ "local-only": [], "default": ["hf-hub"], "hf-hub": [] }), json!([decl("tokenizers", &[], false)])),
            pkg("tokenizers", None, false, json!({ "esaxx_fast": ["esaxx-rs/cpp"], "fancy-regex": [], "onig": ["dep:onig"] }), json!([decl("esaxx-rs", &[], false)])),
            pkg("esaxx-rs", None, true, json!({ "default": ["cpp"], "cpp": ["cc"], "cc": ["dep:cc"] }), json!([])),
        ];
        packages.extend(extra_pkgs);
        let mut esaxx_deps = vec![];
        if esaxx_feats.contains(&"cpp") {
            esaxx_deps.push(("cc", "build", None));
        }
        let mut nodes = vec![
            node("app", &[("tokenizers", "normal", None), ("model2vec-rs", "normal", None)], &[]),
            node("model2vec-rs", &[("tokenizers", "normal", None)], &["local-only"]),
            node("tokenizers", &[("esaxx-rs", "normal", None)], tok_feats),
            node("esaxx-rs", &esaxx_deps, esaxx_feats),
            node("cc", &[], &[]),
        ];
        nodes.extend(extra_nodes);
        graph("t", packages, nodes)
    }

    /// Every package reachable natively.
    fn native_of(g: &Graph) -> BTreeSet<String> {
        g.closure_names()
    }

    fn clean() -> Graph {
        base(vec![pkg("cc", None, false, json!({}), json!([]))], vec![], &["fancy-regex"], &[])
    }

    #[test]
    fn the_clean_shape_passes() {
        let g = clean();
        assert_eq!(violations(&g, &native_of(&g)), Vec::<String>::new());
    }

    #[test]
    fn esaxx_cpp_is_named_with_its_enabler_and_cc() {
        let g = base(vec![pkg("cc", None, false, json!({}), json!([]))], vec![], &["fancy-regex", "esaxx_fast"], &["cpp", "cc"]);
        let v = violations(&g, &native_of(&g)).join("\n");
        assert!(v.contains("forbidden feature `esaxx-rs/cpp`"), "{v}");
        assert!(v.contains("tokenizers/esaxx_fast -> esaxx-rs/cpp"), "{v}");
        assert!(v.contains("forbidden feature `tokenizers/esaxx_fast`"), "{v}");
        assert!(v.contains("forbidden package cc 1.0.0 (via tokenizers -> esaxx-rs -> cc)"), "{v}");
        assert!(v.contains("build-dependency `cc` of esaxx-rs"), "{v}");
    }

    #[test]
    fn a_default_feature_names_the_declaring_crate() {
        let mut g = clean();
        g.features.insert("model2vec-rs".into(), ["local-only", "default", "hf-hub"].map(String::from).into());
        if let Some(app) = g.pkgs.get_mut("app") {
            app.decls[1].uses_default = true;
        }
        let v = violations(&g, &native_of(&g)).join("\n");
        assert!(v.contains("app (normal dependency on model2vec-rs) -> model2vec-rs/default"), "{v}");
        assert!(v.contains("model2vec-rs/default -> model2vec-rs/hf-hub"), "{v}");
    }

    #[test]
    fn a_sys_crate_and_a_network_crate_fail() {
        let extra = vec![
            pkg("cc", None, false, json!({}), json!([])),
            pkg("onig", None, false, json!({}), json!([])),
            pkg("onig_sys", Some("onig"), true, json!({}), json!([])),
            pkg("ureq", None, false, json!({}), json!([])),
        ];
        let nodes = vec![node("onig", &[("onig_sys", "normal", None)], &[]), node("onig_sys", &[], &[]), node("ureq", &[], &[])];
        let mut g = base(extra, nodes, &["fancy-regex", "onig"], &[]);
        if let Some(es) = g.deps.get_mut("tokenizers") {
            for to in ["onig", "ureq"] {
                es.push(Edge { to: to.into(), extern_name: to.into(), kinds: vec![("normal".into(), None)] });
            }
        }
        let v = violations(&g, &native_of(&g)).join("\n");
        assert!(v.contains("forbidden feature `tokenizers/onig`"), "{v}");
        assert!(v.contains("forbidden package onig 1.0.0 (via tokenizers -> onig)"), "{v}");
        assert!(v.contains("native library binding onig_sys"), "{v}");
        assert!(v.contains("forbidden package ureq"), "{v}");
    }

    #[test]
    fn js_sys_passes_only_when_no_native_target_reaches_it() {
        let extra = vec![pkg("cc", None, false, json!({}), json!([])), pkg("js-sys", None, false, json!({}), json!([]))];
        let mut g = base(extra, vec![node("js-sys", &[], &[])], &["fancy-regex"], &[]);
        if let Some(es) = g.deps.get_mut("tokenizers") {
            es.push(Edge {
                to: "js-sys".into(),
                extern_name: "js_sys".into(),
                kinds: vec![("normal".into(), Some("cfg(target_arch = \"wasm32\")".into()))],
            });
        }
        let reached = violations(&g, &native_of(&g)).join("\n");
        assert!(reached.contains("native library binding js-sys"), "{reached}");
        let mut native = native_of(&g);
        native.remove("js-sys");
        assert_eq!(violations(&g, &native), Vec::<String>::new());
    }

    #[test]
    fn an_edge_without_kinds_is_followed_and_named() {
        let mut g = base(vec![pkg("cc", None, false, json!({}), json!([])), pkg("ureq", None, false, json!({}), json!([]))], vec![node("ureq", &[], &[])], &["fancy-regex"], &[]);
        if let Some(es) = g.deps.get_mut("tokenizers") {
            es.push(Edge { to: "ureq".into(), extern_name: "ureq".into(), kinds: vec![] });
        }
        let v = violations(&g, &native_of(&g)).join("\n");
        assert!(v.contains("edge tokenizers -> ureq has no dep_kinds"), "{v}");
        assert!(v.contains("forbidden package ureq 1.0.0 (via tokenizers -> ureq)"), "{v}");
    }

    #[test]
    fn a_missing_root_is_blind_not_clean() {
        let g = graph("t", vec![], vec![]);
        let v = violations(&g, &BTreeSet::new()).join("\n");
        assert!(v.contains("this guard is blind"), "{v}");
    }

    const T: &str = IO;

    /// The clean graph's pin, every package from crates.io with a checksum.
    fn clean_pin() -> Vec<Pin> {
        vec![
            ("esaxx-rs", "1.0.0", T, B, All, "x"),
            ("model2vec-rs", "1.0.0", T, 0, All, ""),
            ("tokenizers", "1.0.0", T, 0, All, ""),
        ]
    }

    fn lock_of(g: &Graph) -> Lock {
        g.pkgs.values().map(|p| ((p.name.clone(), p.version.clone()), (p.source().to_string(), Some("ab".repeat(32))))).collect()
    }

    fn pin_check(g: Graph, pin: &[Pin]) -> String {
        let lock = lock_of(&g);
        let native = native_of(&g);
        pin_violations(&[SetView { tor: false, graph: g, native }], pin, &lock).join("\n")
    }

    #[test]
    fn the_clean_pin_passes() {
        assert_eq!(pin_check(clean(), &clean_pin()), "");
    }

    #[test]
    fn a_version_change_names_old_and_new() {
        let mut g = clean();
        if let Some(p) = g.pkgs.get_mut("tokenizers") {
            p.version = "1.0.1".into();
        }
        let v = pin_check(g, &clean_pin());
        assert!(v.contains("`tokenizers` 1.0.0 -> 1.0.1: read its build script, shipped non-Rust files and features, then update PIN [t]"), "{v}");
    }

    #[test]
    fn a_new_crate_entering_and_a_pin_leaving_fail() {
        let mut g = base(vec![pkg("zz-new", None, false, json!({}), json!([]))], vec![node("zz-new", &[], &[])], &["fancy-regex"], &[]);
        if let Some(es) = g.deps.get_mut("esaxx-rs") {
            es.push(Edge { to: "zz-new".into(), extern_name: "zz_new".into(), kinds: vec![("normal".into(), None)] });
        }
        let mut pin = clean_pin();
        pin.push(("gone", "2.0.0", T, 0, All, ""));
        let v = pin_check(g, &pin);
        assert!(v.contains("`zz-new` 1.0.0 enters the closure via tokenizers -> esaxx-rs -> zz-new"), "{v}");
        assert!(v.contains("`gone` 2.0.0 leaves the closure"), "{v}");
    }

    #[test]
    fn a_path_source_without_checksum_fails() {
        let mut g = clean();
        if let Some(p) = g.pkgs.get_mut("esaxx-rs") {
            p.source = None;
        }
        let mut lock = lock_of(&g);
        lock.insert(("esaxx-rs".into(), "1.0.0".into()), ("(path)".into(), None));
        let native = native_of(&g);
        let v = pin_violations(&[SetView { tor: false, graph: g, native }], &clean_pin(), &lock).join("\n");
        assert!(v.contains("`esaxx-rs` 1.0.0 source registry+https://github.com/rust-lang/crates.io-index -> (path)"), "{v}");
        assert!(v.contains("`esaxx-rs` 1.0.0 has no checksum in Cargo.lock"), "{v}");
    }

    #[test]
    fn an_unmarked_proc_macro_build_script_or_links_fails() {
        let mut g = clean();
        if let Some(p) = g.pkgs.get_mut("tokenizers") {
            p.proc_macro = true;
            p.links = Some("x".into());
        }
        if let Some(p) = g.pkgs.get_mut("model2vec-rs") {
            p.build_script = true;
        }
        let v = pin_check(g, &clean_pin());
        assert!(v.contains("`tokenizers` 1.0.0 pinned as none but is links + proc-macro"), "{v}");
        assert!(v.contains("`model2vec-rs` 1.0.0 pinned as none but is build script"), "{v}");
    }

    #[test]
    fn a_reason_is_required_exactly_for_a_mark() {
        let mut pin = clean_pin();
        pin[0].5 = "";
        pin[1].5 = "chatter";
        let v = pin_check(clean(), &pin);
        assert!(v.contains("PIN `esaxx-rs`: a reason"), "{v}");
        assert!(v.contains("PIN `model2vec-rs`: a reason"), "{v}");
    }

    #[test]
    fn the_off_host_mark_must_match_reachability() {
        let mut pin = clean_pin();
        pin[2].3 = N;
        let v = pin_check(clean(), &pin);
        assert!(v.contains("`tokenizers` pinned off-host but reached on a host triple"), "{v}");
    }

    #[test]
    fn tor_pins_resolve_only_in_tor_sets() {
        let mut pin = clean_pin();
        pin.push(("tokenizers", "1.0.0", T, 0, Tor, ""));
        pin.remove(2);
        let v = pin_check(clean(), &pin);
        assert!(v.contains("`tokenizers` 1.0.0 enters the closure"), "{v}");
    }

    /// The scan over a planted tree, every run.
    #[test]
    fn the_source_scan_finds_sockets_native_links_and_shipped_objects() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path();
        let write = |rel: &str, text: &str| {
            let p = root.join(rel);
            std::fs::create_dir_all(p.parent().expect("parent")).expect("mkdir");
            std::fs::write(p, text).expect("write");
        };
        write("Cargo.toml", "[package]\nname = \"planted\"\n");
        write(
            "src/lib.rs",
            "use std::io;\nfn f() { let _ = std::net::TcpStream::connect(\"a:1\"); }\n#[link(name = \"z\")]\nunsafe extern \"C\" { fn z(); }\n// TcpStream in a comment\nextern \"C\" fn exported() {}\nfn g() { unsafe { core::arch::asm!(\"nop\") } }\nextern \"Rust\" { fn r(); }\nextern_wasm! { x }\n",
        );
        write("build.rs", "fn main() { println!(\"cargo:rustc-link-lib=static=z\"); std::process::Command::new(\"cc\"); }\n");
        write("src/libz.a", "!<arch>\n");
        write("tests/t.rs", "use std::net::UdpSocket;\n");
        write("tests/data/x.c", "int main(){}\n");
        let hits = scan(root);
        let got: Vec<(&str, &str, usize)> = hits.iter().map(|h| (h.0, h.1.as_str(), h.2)).collect();
        assert_eq!(
            got,
            vec![
                ("asm", "src/lib.rs", 7),
                ("command", "build.rs", 1),
                ("extern", "src/lib.rs", 4),
                ("link", "src/lib.rs", 3),
                ("linkflag", "build.rs", 1),
                ("net", "src/lib.rs", 2),
                ("shipped", "src/libz.a", 0),
                ("shipped", "tests/data/x.c", 0),
            ]
        );
        let crates: BTreeMap<String, Vec<Hit>> = [("planted".to_string(), hits)].into();
        let v = scan_violations(&crates, &[("planted", "asm", "x"), ("other", "net", "x")], &[("planted", "src/libz.a", "x")]).join("\n");
        assert!(v.contains("`planted` net at src/lib.rs:2: `fn f() { let _ = std::net::TcpStream::connect(\"a:1\"); }`: read it"), "{v}");
        assert!(v.contains("`planted` link at src/lib.rs:3"), "{v}");
        assert!(v.contains("`planted` extern at src/lib.rs:4"), "{v}");
        assert!(v.contains("`planted` linkflag at build.rs:1"), "{v}");
        assert!(v.contains("`planted` ships tests/data/x.c"), "{v}");
        assert!(!v.contains("libz.a") && !v.contains("`planted` asm"), "{v}");
        assert!(v.contains("stale SCAN_ALLOW `other` net"), "{v}");
    }
}
