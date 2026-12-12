// SPDX-License-Identifier: GPL-3.0-or-later
#![allow(missing_docs)]

//! No C, no C++ and no network client from the wiki meaning search's
//! embedding crates (`docs_archive/wiki/wiki_search.md` §4, owner condition
//! of 2026-12-12). Checked on cargo's RESOLVED graph per feature set,
//! because feature unification lets any crate flip `esaxx-rs/cpp` or
//! `tokenizers/onig` back on.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::process::Command;

use serde_json::Value;

const ROOTS: [&str; 2] = ["model2vec-rs", "tokenizers"];

/// Workspace feature sets whose unification differs.
const FEATURE_SETS: &[&[&str]] = &[
    &[],
    &["--features", "molt-app/embedded-tor"],
    &["--features", "molt-app/ui-testing"],
    &["--features", "molt-app/live-preview"],
    &["--all-features"],
];

/// A package absent from all of these is unreachable off wasm.
const NATIVE_TARGETS: [&str; 3] = ["x86_64-unknown-linux-gnu", "aarch64-apple-darwin", "x86_64-pc-windows-msvc"];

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

#[derive(Clone, Copy, PartialEq, Debug)]
enum Scope {
    Any,
    WasmOnly,
}

/// Every build script in the closure, each read by hand.
const BUILD_SCRIPTS: &[(&str, Scope, &str)] = &[
    ("ahash", Scope::Any, "prints cfgs from the target"),
    ("anyhow", Scope::Any, "rustc feature probe, no native code"),
    ("crossbeam-utils", Scope::Any, "prints cfgs from the target"),
    ("crunchy", Scope::Any, "writes generated Rust"),
    ("esaxx-rs", Scope::Any, "empty main unless `cpp`, which is forbidden"),
    ("getrandom", Scope::Any, "rustc version probe"),
    ("libc", Scope::Any, "rustc version probe"),
    ("paste", Scope::Any, "rustc version probe"),
    ("portable-atomic", Scope::Any, "prints cfgs from the target"),
    ("proc-macro2", Scope::Any, "rustc version probe"),
    ("quote", Scope::Any, "rustc version probe"),
    ("rayon-core", Scope::Any, "exists only for its `links` marker"),
    ("rustversion", Scope::Any, "rustc version probe"),
    ("serde", Scope::Any, "rustc version probe"),
    ("serde_core", Scope::Any, "rustc version probe"),
    ("serde_json", Scope::Any, "prints cfgs from the target"),
    ("thiserror", Scope::Any, "rustc feature probe, no native code"),
    ("zerocopy", Scope::Any, "rustc version probe"),
    ("zmij", Scope::Any, "rustc version probe"),
    ("wit-bindgen", Scope::WasmOnly, "links a prebuilt wasm object"),
    ("wasm-bindgen", Scope::WasmOnly, "prints cfgs"),
    ("wasm-bindgen-shared", Scope::WasmOnly, "exists only for its `links` marker"),
];

/// `links` keys that link nothing.
const LINKS: &[(&str, Scope, &str)] = &[
    ("rayon-core", Scope::Any, "a one-copy marker, its build script links nothing"),
    ("wasm-bindgen-shared", Scope::WasmOnly, "a one-copy marker"),
];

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
    links: Option<String>,
    build_script: bool,
    features: BTreeMap<String, Vec<String>>,
    decls: Vec<Decl>,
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
            let build_script = p["targets"]
                .as_array()
                .is_some_and(|t| t.iter().any(|t| strs(&t["kind"]).iter().any(|k| k == "custom-build")));
            pkgs.insert(
                s(&p["id"]),
                Pkg {
                    name: s(&p["name"]),
                    version: s(&p["version"]),
                    links: p["links"].as_str().map(str::to_string),
                    build_script,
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

    /// Normal and build edges from the roots; each package maps to the one
    /// that first reached it.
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
                if e.kinds.iter().all(|(k, _)| k == "dev") || seen.contains_key(&e.to) {
                    continue;
                }
                seen.insert(e.to.clone(), Some(id.clone()));
                queue.push_back(e.to.clone());
            }
        }
        seen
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

fn metadata(args: &[&str]) -> Value {
    let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".into());
    let out = Command::new(cargo)
        .args(["metadata", "--offline", "--locked", "--format-version", "1"])
        .args(args)
        .current_dir(concat!(env!("CARGO_MANIFEST_DIR"), "/../.."))
        .output()
        .expect("cargo metadata runs");
    assert!(
        out.status.success(),
        "cargo metadata {args:?} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout).expect("cargo metadata emits JSON")
}

/// Every rule over one feature set; `natives` are the same set filtered to
/// each native target.
fn violations(all: &Graph, natives: &[Graph]) -> Vec<String> {
    let mut v = Vec::new();
    let tag = &all.label;
    let closure = all.closure();
    for r in ROOTS {
        if all.ids_named(r).is_empty() {
            v.push(format!("[{tag}] `{r}` is not in the resolved graph: this guard is blind"));
        }
    }
    let native_names: BTreeSet<String> = natives
        .iter()
        .flat_map(|g| g.closure().into_keys().map(|id| g.name(&id)).collect::<Vec<_>>())
        .collect();
    let wasm_only = |name: &str| !native_names.contains(name);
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
        if (name.ends_with("-sys") || name.ends_with("_sys")) && !(WASM_SYS.contains(&name) && wasm_only(name)) {
            v.push(format!("[{tag}] native library binding {}", at()));
        }
        if let Some(l) = &p.links {
            match LINKS.iter().find(|(n, ..)| *n == name) {
                None => v.push(format!("[{tag}] `links = \"{l}\"` in {}: a native library", at())),
                Some((_, Scope::WasmOnly, _)) if !wasm_only(name) => {
                    v.push(format!("[{tag}] `links` of {} reaches a native target", at()))
                }
                Some(_) => {}
            }
        }
        if p.build_script {
            match BUILD_SCRIPTS.iter().find(|(n, ..)| *n == name) {
                None => v.push(format!("[{tag}] new build script in {}: read it, then list it in BUILD_SCRIPTS", at())),
                Some((_, Scope::WasmOnly, _)) if !wasm_only(name) => {
                    v.push(format!("[{tag}] the wasm-only build script of {} reaches a native target", at()))
                }
                Some(_) => {}
            }
        }
        for e in all.deps.get(id).into_iter().flatten() {
            let dep = all.name(&e.to);
            if e.kinds.iter().any(|(k, _)| k == "build") && FORBIDDEN_PACKAGES.contains(&dep.as_str()) {
                v.push(format!("[{tag}] build-dependency `{dep}` of {}", at()));
            }
        }
    }
    v
}

/// KEYSTONE - the embedding crates bring no C, C++ or network client into
/// any feature set's resolved graph. A red is a dependency decision, never
/// a side effect.
#[test]
fn the_embedding_closure_is_free_of_c_cpp_and_network() {
    let mut all = Vec::new();
    for set in FEATURE_SETS {
        let label = if set.is_empty() { "default".to_string() } else { set.join(" ") };
        let g = Graph::parse(&label, &metadata(set));
        let natives: Vec<Graph> = NATIVE_TARGETS
            .iter()
            .map(|t| {
                let mut args = set.to_vec();
                args.extend(["--filter-platform", t]);
                Graph::parse(t, &metadata(&args))
            })
            .collect();
        all.extend(violations(&g, &natives));
    }
    assert!(all.is_empty(), "embedding closure:\n{}", all.join("\n"));
}

mod rules_bite {
    use super::*;
    use serde_json::json;

    fn pkg(name: &str, links: Option<&str>, build: bool, features: Value, deps: Value) -> Value {
        let kinds = if build { json!([["lib"], ["custom-build"]]) } else { json!([["lib"]]) };
        let targets: Vec<Value> = kinds.as_array().expect("kinds").iter().map(|k| json!({ "kind": k })).collect();
        json!({ "id": name, "name": name, "version": "1.0.0", "links": links, "targets": targets,
                "features": features, "dependencies": deps })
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

    fn natives_of(g: &Graph) -> Vec<Graph> {
        // every package reachable natively unless the test says otherwise
        let pk: Vec<Value> = g.pkgs.keys().map(|id| pkg(id, None, false, json!({}), json!([]))).collect();
        let nd: Vec<Value> = g
            .deps
            .iter()
            .map(|(id, es)| {
                let d: Vec<(&str, &str, Option<&str>)> = es.iter().map(|e| (e.to.as_str(), "normal", None)).collect();
                node(id, &d, &[])
            })
            .collect();
        vec![graph("native", pk, nd)]
    }

    #[test]
    fn the_clean_shape_passes() {
        let g = base(vec![pkg("cc", None, false, json!({}), json!([]))], vec![], &["fancy-regex"], &[]);
        assert_eq!(violations(&g, &natives_of(&g)), Vec::<String>::new());
    }

    #[test]
    fn esaxx_cpp_is_named_with_its_enabler_and_cc() {
        let g = base(vec![pkg("cc", None, false, json!({}), json!([]))], vec![], &["fancy-regex", "esaxx_fast"], &["cpp", "cc"]);
        let v = violations(&g, &natives_of(&g)).join("\n");
        assert!(v.contains("forbidden feature `esaxx-rs/cpp`"), "{v}");
        assert!(v.contains("tokenizers/esaxx_fast -> esaxx-rs/cpp"), "{v}");
        assert!(v.contains("forbidden feature `tokenizers/esaxx_fast`"), "{v}");
        assert!(v.contains("forbidden package cc 1.0.0 (via tokenizers -> esaxx-rs -> cc)"), "{v}");
        assert!(v.contains("build-dependency `cc` of esaxx-rs"), "{v}");
    }

    #[test]
    fn a_default_feature_names_the_declaring_crate() {
        let mut g = base(vec![pkg("cc", None, false, json!({}), json!([]))], vec![], &["fancy-regex"], &[]);
        g.features.insert("model2vec-rs".into(), ["local-only", "default", "hf-hub"].map(String::from).into());
        if let Some(app) = g.pkgs.get_mut("app") {
            app.decls[1].uses_default = true;
        }
        let v = violations(&g, &natives_of(&g)).join("\n");
        assert!(v.contains("app (normal dependency on model2vec-rs) -> model2vec-rs/default"), "{v}");
        assert!(v.contains("model2vec-rs/default -> model2vec-rs/hf-hub"), "{v}");
    }

    #[test]
    fn a_sys_crate_a_link_and_a_new_build_script_fail() {
        let extra = vec![
            pkg("cc", None, false, json!({}), json!([])),
            pkg("onig", None, false, json!({}), json!([])),
            pkg("onig_sys", Some("onig"), true, json!({}), json!([])),
            pkg("zz-new", None, true, json!({}), json!([])),
            pkg("ureq", None, false, json!({}), json!([])),
        ];
        let nodes = vec![
            node("onig", &[("onig_sys", "normal", None)], &[]),
            node("onig_sys", &[], &[]),
            node("zz-new", &[], &[]),
            node("ureq", &[], &[]),
        ];
        let mut g = base(extra, nodes, &["fancy-regex", "onig"], &[]);
        if let Some(es) = g.deps.get_mut("tokenizers") {
            for to in ["onig", "zz-new", "ureq"] {
                es.push(Edge { to: to.into(), extern_name: to.replace('-', "_"), kinds: vec![("normal".into(), None)] });
            }
        }
        let v = violations(&g, &natives_of(&g)).join("\n");
        assert!(v.contains("forbidden feature `tokenizers/onig`"), "{v}");
        assert!(v.contains("forbidden package onig 1.0.0 (via tokenizers -> onig)"), "{v}");
        assert!(v.contains("native library binding onig_sys"), "{v}");
        assert!(v.contains("`links = \"onig\"` in onig_sys"), "{v}");
        assert!(v.contains("new build script in zz-new"), "{v}");
        assert!(v.contains("forbidden package ureq"), "{v}");
    }

    #[test]
    fn js_sys_passes_only_when_no_native_target_reaches_it() {
        let extra = vec![pkg("cc", None, false, json!({}), json!([])), pkg("js-sys", None, false, json!({}), json!([]))];
        let nodes = vec![node("js-sys", &[], &[])];
        let mut g = base(extra, nodes, &["fancy-regex"], &[]);
        if let Some(es) = g.deps.get_mut("tokenizers") {
            es.push(Edge {
                to: "js-sys".into(),
                extern_name: "js_sys".into(),
                kinds: vec![("normal".into(), Some("cfg(target_arch = \"wasm32\")".into()))],
            });
        }
        let reached = violations(&g, &natives_of(&g)).join("\n");
        assert!(reached.contains("native library binding js-sys"), "{reached}");
        let mut natives = natives_of(&g);
        if let Some(es) = natives[0].deps.get_mut("tokenizers") {
            es.retain(|e| e.to != "js-sys");
        }
        assert_eq!(violations(&g, &natives), Vec::<String>::new());
    }

    #[test]
    fn a_missing_root_is_blind_not_clean() {
        let g = graph("t", vec![], vec![]);
        let v = violations(&g, &[]).join("\n");
        assert!(v.contains("this guard is blind"), "{v}");
    }
}
