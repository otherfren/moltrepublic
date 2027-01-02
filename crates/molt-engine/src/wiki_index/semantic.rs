// SPDX-License-Identifier: GPL-3.0-or-later

//! Meaning search (`docs_archive/wiki/wiki_search.md` §4): a model folder
//! the operator brings, checked against hashes pinned here, vectors per
//! header section as a RAM cache over the fold, brute-force cosine and
//! reciprocal rank fusion with the word search.

// similarity and rank fusion are floats by definition
#![allow(clippy::float_arithmetic)]

use std::collections::{BTreeMap, BTreeSet};
use std::io::Read;
use std::ops::Range;
use std::path::Path;

use model2vec_rs::model::StaticModel;
use sha2::{Digest, Sha256};

use super::{analysis, front_matter};

/// The tokenizer's file name in a model folder.
pub(crate) const TOKENIZER: &str = "tokenizer.json";
/// The embedding matrix's file name in a model folder.
pub(crate) const MATRIX: &str = "model.safetensors";
/// RRF's k (Cormack et al.); the spike measured 10..60 equal.
pub(crate) const RRF_K: f64 = 60.0;
/// How deep each list goes into the fusion.
pub(crate) const DEPTH: usize = 100;

/// One pinned file: every published `(bytes, sha256)` it may have.
#[derive(Debug)]
pub(crate) struct PinnedFile {
    pub(crate) name: &'static str,
    pub(crate) versions: &'static [(u64, &'static str)],
}

/// A model this build accepts.
#[derive(Debug)]
pub(crate) struct PinnedModel {
    pub(crate) name: &'static str,
    pub(crate) publisher: &'static str,
    pub(crate) licence: &'static str,
    pub(crate) languages: &'static str,
    pub(crate) dims: u32,
    /// Shown as text, never fetched.
    pub(crate) source: &'static str,
    pub(crate) tokenizer: PinnedFile,
    pub(crate) matrix: PinnedFile,
    /// The model's `config.json`, pinned too so a folder needs only the two files.
    pub(crate) config: &'static str,
}

/// The gate measured exactly these bytes (`docs_archive/wiki/wiki_search.md` §13.2).
pub(crate) const MODELS: &[PinnedModel] = &[PinnedModel {
    name: "blink-multilingual-64M",
    publisher: "Minish",
    licence: "MIT",
    languages: "100+",
    dims: 256,
    source: "huggingface.co/minishlab/blink-multilingual-64M",
    tokenizer: PinnedFile {
        name: TOKENIZER,
        versions: &[
            (8_277_389, "169193dd66d750ee493719971bb325ecd35347fe2145d1e7eb4b863f7b5a19c0"),
            // the 2026-11-28 re-issue: same vocabulary, `truncation` added
            (11_647_800, "ef35c27d219591f17dede1e0c14f4c5b9ccf5240faad4b1bb24bcbf51470b97d"),
        ],
    },
    matrix: PinnedFile {
        name: MATRIX,
        versions: &[(256_000_088, "e5709f744dde2ccdff6799e608308765cb55f7ca9287f33f38bfe2d4a965b3d0")],
    },
    config: r#"{"max_length": 8192, "normalize": true, "embedding_dtype": "float32"}"#,
}];

#[cfg(any(test, feature = "wiki-test-model"))]
static TEST_PINS: std::sync::Mutex<Vec<&'static PinnedModel>> = std::sync::Mutex::new(Vec::new());

/// Admit a fixture model; exists only in this crate's unit-test build.
#[cfg(any(test, feature = "wiki-test-model"))]
pub(crate) fn allow_for_test(pin: &'static PinnedModel) {
    if let Ok(mut pins) = TEST_PINS.lock() {
        if !pins.iter().any(|p| std::ptr::eq(*p, pin)) {
            pins.push(pin);
        }
    }
}

/// The models a folder is checked against.
pub(crate) fn pins() -> Vec<&'static PinnedModel> {
    #[allow(unused_mut)]
    let mut out: Vec<&'static PinnedModel> = MODELS.iter().collect();
    #[cfg(any(test, feature = "wiki-test-model"))]
    if let Ok(extra) = TEST_PINS.lock() {
        out.extend(extra.iter().copied());
    }
    out
}

/// Why a folder did not become a model. The text is the state's reason.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum CheckError {
    Relative,
    Unreadable,
    Missing(&'static str),
    WrongHash { file: &'static str, hash12: String },
    Load,
}

impl std::fmt::Display for CheckError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            CheckError::Relative => write!(f, "not an absolute path"),
            CheckError::Unreadable => write!(f, "cannot read the folder"),
            CheckError::Missing(file) => write!(f, "{file} missing"),
            CheckError::WrongHash { file, hash12 } => write!(f, "not a supported model: {file} {hash12}"),
            CheckError::Load => write!(f, "cannot load the model"),
        }
    }
}

/// A folder whose two files matched one pin, with the bytes that matched.
pub(crate) struct Verified {
    pub(crate) pin: &'static PinnedModel,
    tokenizer: Vec<u8>,
    matrix: Vec<u8>,
}

/// A loaded, quantised model.
pub(crate) struct Loaded {
    pub(crate) pin: &'static PinnedModel,
    pub(crate) model: StaticModel,
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// The file's bytes when its size is a pinned one, else only its hash
/// (streamed, so a stray huge file is never held in RAM). Never more than
/// the size it had when opened, plus one byte to notice growth.
fn read_file(dir: &Path, name: &'static str, sizes: &[u64]) -> Result<(String, Option<Vec<u8>>), CheckError> {
    let mut open = std::fs::OpenOptions::new();
    open.read(true);
    // a FIFO swapped in must not block the open
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::custom_flags(&mut open, i32::try_from(rustix::fs::OFlags::NONBLOCK.bits()).unwrap_or(0));
    let file = match open.open(dir.join(name)) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Err(CheckError::Missing(name)),
        Err(_) => return Err(CheckError::Unreadable),
    };
    let meta = file.metadata().map_err(|_| CheckError::Unreadable)?;
    if !meta.is_file() {
        return Err(CheckError::Missing(name));
    }
    let len = meta.len();
    let mut file = file.take(len.saturating_add(1));
    if sizes.contains(&len) {
        let mut bytes = Vec::with_capacity(usize::try_from(len).unwrap_or(0));
        file.read_to_end(&mut bytes).map_err(|_| CheckError::Unreadable)?;
        if u64::try_from(bytes.len()).ok() != Some(len) {
            return Err(CheckError::Unreadable);
        }
        Ok((hex(&Sha256::digest(&bytes)), Some(bytes)))
    } else {
        let mut h = Sha256::new();
        std::io::copy(&mut file, &mut h).map_err(|_| CheckError::Unreadable)?;
        Ok((hex(&h.finalize()), None))
    }
}

/// Check a folder against `pins`: the matrix picks the model, the
/// tokenizer must be one of that model's.
pub(crate) fn verify(dir: &Path, pins: &[&'static PinnedModel]) -> Result<Verified, CheckError> {
    // a relative folder would resolve against moltd's working directory
    if !dir.is_absolute() {
        return Err(CheckError::Relative);
    }
    if !std::fs::metadata(dir).is_ok_and(|m| m.is_dir()) || std::fs::read_dir(dir).is_err() {
        return Err(CheckError::Unreadable);
    }
    let wrong = |file: &'static str, hash: &str| CheckError::WrongHash { file, hash12: hash.chars().take(12).collect() };
    let tok_sizes: Vec<u64> = pins.iter().flat_map(|p| p.tokenizer.versions.iter().map(|v| v.0)).collect();
    let (tok_hash, tokenizer) = read_file(dir, TOKENIZER, &tok_sizes)?;
    let mat_sizes: Vec<u64> = pins.iter().flat_map(|p| p.matrix.versions.iter().map(|v| v.0)).collect();
    let (mat_hash, matrix) = read_file(dir, MATRIX, &mat_sizes)?;
    let pin = pins
        .iter()
        .find(|p| p.matrix.versions.iter().any(|v| v.1 == mat_hash))
        .ok_or_else(|| wrong(MATRIX, &mat_hash))?;
    if !pin.tokenizer.versions.iter().any(|v| v.1 == tok_hash) {
        return Err(wrong(TOKENIZER, &tok_hash));
    }
    match (tokenizer, matrix) {
        (Some(tokenizer), Some(matrix)) => Ok(Verified { pin, tokenizer, matrix }),
        _ => Err(CheckError::Unreadable),
    }
}

/// Load what [`verify`] read, from the very bytes it hashed, and quantise
/// to 8 bit (126 MB instead of 314 MB for blink, same metrics).
pub(crate) fn load(v: Verified) -> Result<Loaded, CheckError> {
    let model = StaticModel::from_bytes(&v.tokenizer, &v.matrix, v.pin.config.as_bytes(), None).map_err(|e| {
        tracing::warn!(model = v.pin.name, error = %e, "wiki model load failed");
        CheckError::Load
    })?;
    Ok(Loaded { pin: v.pin, model: model.quantize_int8() })
}

/// [`load`] without the quantisation: the f32 reference it is measured against.
#[cfg(test)]
pub(crate) fn load_unquantised(v: Verified) -> Result<StaticModel, CheckError> {
    StaticModel::from_bytes(&v.tokenizer, &v.matrix, v.pin.config.as_bytes(), None).map_err(|_| CheckError::Load)
}

/// One header section's place in its document.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Chunk {
    pub(crate) heading: Vec<String>,
    /// In the whole document, front matter included.
    pub(crate) bytes: Range<usize>,
}

/// The lexical side's sections of a document, empty ones skipped.
pub(crate) fn chunks(content: &str) -> Vec<(Chunk, &str)> {
    let (_, body) = front_matter::split(content);
    let base = content.len() - body.len();
    analysis::sections(body)
        .into_iter()
        .filter(|(_, r)| !body[r.clone()].trim().is_empty())
        .map(|(heading, r)| {
            let text = &body[r.clone()];
            (Chunk { heading, bytes: base + r.start..base + r.end }, text)
        })
        .collect()
}

struct PageVecs {
    chunks: Vec<Chunk>,
    vecs: Vec<f32>,
}

/// Section vectors over the folded wiki. A cache: rebuilt from the fold,
/// never persisted, never sent.
pub(crate) struct Vectors {
    dim: usize,
    pages: BTreeMap<String, PageVecs>,
}

/// A page on the meaning side: its best section and that section's cosine.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct SemHit {
    pub(crate) path: String,
    pub(crate) score: f32,
    pub(crate) chunk: Chunk,
}

fn embed_page(model: &StaticModel, content: &str) -> PageVecs {
    let mut chunks_out = Vec::new();
    let mut vecs = Vec::new();
    for (chunk, text) in chunks(content) {
        vecs.extend(model.encode_single(text));
        chunks_out.push(chunk);
    }
    PageVecs { chunks: chunks_out, vecs }
}

impl Vectors {
    pub(crate) fn build(model: &StaticModel, tree: &BTreeMap<String, String>) -> Vectors {
        let pages = tree
            .iter()
            .filter(|(p, _)| p.as_str() != super::ontology::PATH)
            .map(|(p, c)| (p.clone(), embed_page(model, c)))
            .collect();
        Vectors { dim: model.dim(), pages }
    }

    /// Re-embed the named paths; a path no longer in `tree` is dropped.
    pub(crate) fn update(&mut self, model: &StaticModel, tree: &BTreeMap<String, String>, dirty: &BTreeSet<String>) {
        for path in dirty {
            match tree.get(path).filter(|_| path != super::ontology::PATH) {
                Some(content) => {
                    self.pages.insert(path.clone(), embed_page(model, content));
                }
                None => {
                    self.pages.remove(path);
                }
            }
        }
    }

    /// The vectors' size in RAM.
    pub(crate) fn ram_bytes(&self) -> u64 {
        let floats: usize = self.pages.values().map(|p| p.vecs.len()).sum();
        u64::try_from(floats * std::mem::size_of::<f32>()).unwrap_or(u64::MAX)
    }

    /// Pages by their best section's cosine to `query` (both unit length),
    /// equal scores by path, `allowed` first, at most `depth`.
    pub(crate) fn rank(&self, query: &[f32], allowed: Option<&BTreeSet<String>>, depth: usize) -> Vec<SemHit> {
        if query.len() != self.dim || query.iter().all(|x| *x == 0.0) {
            return Vec::new();
        }
        let mut out: Vec<SemHit> = Vec::new();
        for (path, page) in &self.pages {
            if allowed.is_some_and(|a| !a.contains(path)) {
                continue;
            }
            let best = page
                .vecs
                .chunks_exact(self.dim)
                .zip(&page.chunks)
                .map(|(v, c)| (v.iter().zip(query).map(|(a, b)| a * b).sum::<f32>(), c))
                .max_by(|a, b| a.0.total_cmp(&b.0));
            if let Some((score, chunk)) = best {
                out.push(SemHit { path: path.clone(), score, chunk: chunk.clone() });
            }
        }
        out.sort_by(|a, b| b.score.total_cmp(&a.score).then_with(|| a.path.cmp(&b.path)));
        out.truncate(depth);
        out
    }
}

/// Reciprocal rank fusion, equal scores by path.
pub(crate) fn rrf(lists: &[Vec<String>], k: f64) -> Vec<(String, f64)> {
    let mut score: BTreeMap<&str, f64> = BTreeMap::new();
    for list in lists {
        for (rank, path) in list.iter().enumerate() {
            let r = f64::from(u32::try_from(rank).unwrap_or(u32::MAX));
            *score.entry(path.as_str()).or_default() += 1.0 / (k + r + 1.0);
        }
    }
    let mut out: Vec<(String, f64)> = score.into_iter().map(|(p, s)| (p.to_string(), s)).collect();
    out.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    out
}

/// `mode` of a meaning search.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Mode {
    Semantic,
    Hybrid,
}

/// One fused hit.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Fused {
    pub(crate) path: String,
    pub(crate) score: f64,
    /// 1-based place on the meaning side.
    pub(crate) semantic_rank: Option<u32>,
    pub(crate) chunk: Option<Chunk>,
}

/// The meaning-side order (`Semantic`), or RRF over the word side's
/// `lexical` paths and it (`Hybrid`).
pub(crate) fn fuse(mode: Mode, lexical: &[String], semantic: &[SemHit]) -> Vec<Fused> {
    let rank_of = |path: &str| {
        semantic
            .iter()
            .position(|h| h.path == path)
            .map(|i| (u32::try_from(i + 1).unwrap_or(u32::MAX), semantic[i].chunk.clone()))
    };
    match mode {
        Mode::Semantic => semantic
            .iter()
            .enumerate()
            .map(|(i, h)| Fused {
                path: h.path.clone(),
                score: f64::from(h.score),
                semantic_rank: Some(u32::try_from(i + 1).unwrap_or(u32::MAX)),
                chunk: Some(h.chunk.clone()),
            })
            .collect(),
        Mode::Hybrid => {
            let sem: Vec<String> = semantic.iter().map(|h| h.path.clone()).collect();
            rrf(&[lexical.to_vec(), sem], RRF_K)
                .into_iter()
                .map(|(path, score)| {
                    let found = rank_of(&path);
                    Fused {
                        semantic_rank: found.as_ref().map(|f| f.0),
                        chunk: found.map(|f| f.1),
                        path,
                        score,
                    }
                })
                .collect()
        }
    }
}

/// A tiny model written by code, invented words only: `glim` and `vosh`
/// mean the same, `tarn` and `quell` are close, `brix` and `zond` stand
/// alone.
#[cfg(any(test, feature = "wiki-test-model"))]
pub(crate) mod fixture {
    use super::*;

    const WORDS: [(&str, [f32; 4]); 10] = [
        ("[PAD]", [0.0, 0.0, 0.0, 0.0]),
        ("[UNK]", [0.0, 0.0, 0.0, 0.0]),
        ("[CLS]", [0.0, 0.0, 0.0, 0.0]),
        ("[SEP]", [0.0, 0.0, 0.0, 0.0]),
        ("glim", [1.0, 0.0, 0.0, 0.0]),
        ("vosh", [0.98, 0.02, 0.0, 0.0]),
        ("tarn", [0.0, 1.0, 0.0, 0.0]),
        ("quell", [0.0, 0.9, 0.1, 0.0]),
        ("brix", [0.0, 0.0, 1.0, 0.0]),
        ("zond", [0.0, 0.0, 0.0, 1.0]),
    ];

    fn tokenizer_json() -> String {
        let vocab: serde_json::Map<String, serde_json::Value> =
            WORDS.iter().enumerate().map(|(i, (w, _))| ((*w).to_string(), serde_json::json!(i))).collect();
        let added: Vec<serde_json::Value> = WORDS[..4]
            .iter()
            .enumerate()
            .map(|(i, (w, _))| {
                serde_json::json!({ "id": i, "content": w, "single_word": false, "lstrip": false,
                    "rstrip": false, "normalized": false, "special": true })
            })
            .collect();
        serde_json::json!({
            "version": "1.0", "truncation": null, "padding": null, "added_tokens": added,
            "normalizer": { "type": "BertNormalizer", "clean_text": true, "handle_chinese_chars": true,
                "strip_accents": null, "lowercase": true },
            "pre_tokenizer": { "type": "BertPreTokenizer" },
            "post_processor": null, "decoder": null,
            "model": { "type": "WordPiece", "unk_token": "[UNK]", "continuing_subword_prefix": "##",
                "max_input_chars_per_word": 100, "vocab": vocab }
        })
        .to_string()
    }

    fn matrix() -> Vec<u8> {
        let data: Vec<u8> = WORDS.iter().flat_map(|(_, v)| v.iter().flat_map(|x| x.to_le_bytes())).collect();
        let view = safetensors::tensor::TensorView::new(safetensors::Dtype::F32, vec![WORDS.len(), 4], &data)
            .expect("tensor view");
        safetensors::serialize([("embeddings", view)], &None).expect("safetensors")
    }

    fn leak(s: String) -> &'static str {
        Box::leak(s.into_boxed_str())
    }

    /// Write the two files into `dir` and admit them; the pin it returns.
    pub(crate) fn write(dir: &Path) -> &'static PinnedModel {
        let tok = tokenizer_json().into_bytes();
        let mat = matrix();
        std::fs::write(dir.join(TOKENIZER), &tok).expect("tokenizer");
        std::fs::write(dir.join(MATRIX), &mat).expect("matrix");
        let len = |b: &[u8]| u64::try_from(b.len()).expect("small");
        let tok_v: &'static [(u64, &'static str)] = Box::leak(Box::new([(len(&tok), leak(hex(&Sha256::digest(&tok))))]));
        let mat_v: &'static [(u64, &'static str)] = Box::leak(Box::new([(len(&mat), leak(hex(&Sha256::digest(&mat))))]));
        let pin: &'static PinnedModel = Box::leak(Box::new(PinnedModel {
            name: "fixture-4d",
            publisher: "test",
            licence: "none",
            languages: "invented",
            dims: 4,
            source: "nowhere",
            tokenizer: PinnedFile { name: TOKENIZER, versions: tok_v },
            matrix: PinnedFile { name: MATRIX, versions: mat_v },
            config: r#"{"max_length": 512, "normalize": true}"#,
        }));
        allow_for_test(pin);
        pin
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tree(pages: &[(&str, &str)]) -> BTreeMap<String, String> {
        pages.iter().map(|(p, c)| ((*p).to_string(), (*c).to_string())).collect()
    }

    /// The figures of `wiki_search.md` §4 and §13.2, written out again.
    #[test]
    fn the_pins_are_the_files_the_gate_measured() {
        assert_eq!(MODELS.len(), 1, "potion was never measured");
        let blink = &MODELS[0];
        assert_eq!((blink.name, blink.dims), ("blink-multilingual-64M", 256));
        assert_eq!(blink.matrix.versions, &[(256_000_088, "e5709f744dde2ccdff6799e608308765cb55f7ca9287f33f38bfe2d4a965b3d0")]);
        assert_eq!(
            blink.tokenizer.versions,
            &[
                (8_277_389, "169193dd66d750ee493719971bb325ecd35347fe2145d1e7eb4b863f7b5a19c0"),
                (11_647_800, "ef35c27d219591f17dede1e0c14f4c5b9ccf5240faad4b1bb24bcbf51470b97d"),
            ]
        );
        assert_eq!(blink.config, r#"{"max_length": 8192, "normalize": true, "embedding_dtype": "float32"}"#);
    }

    #[cfg(unix)]
    #[test]
    fn a_fifo_in_place_of_a_file_is_refused_without_blocking() {
        let tmp = tempfile::tempdir().expect("tmp");
        let pin = fixture::write(tmp.path());
        std::fs::remove_file(tmp.path().join(MATRIX)).expect("rm");
        let made = std::process::Command::new("mkfifo").arg(tmp.path().join(MATRIX)).status().expect("mkfifo");
        assert!(made.success());
        assert_eq!(verify(tmp.path(), &[pin]).err(), Some(CheckError::Missing(MATRIX)));
    }

    #[test]
    fn a_folder_is_refused_naming_what_is_wrong() {
        let tmp = tempfile::tempdir().expect("tmp");
        let pin = fixture::write(tmp.path());
        let pins = [pin];
        assert_eq!(verify(&tmp.path().join("nope"), &pins).err(), Some(CheckError::Unreadable));
        let empty = tempfile::tempdir().expect("tmp");
        assert_eq!(verify(empty.path(), &pins).err(), Some(CheckError::Missing(TOKENIZER)));
        std::fs::copy(tmp.path().join(TOKENIZER), empty.path().join(TOKENIZER)).expect("copy");
        assert_eq!(verify(empty.path(), &pins).err(), Some(CheckError::Missing(MATRIX)));
        std::fs::write(empty.path().join(MATRIX), b"not a model").expect("write");
        let e = verify(empty.path(), &pins).err().expect("refused");
        let want = hex(&Sha256::digest(b"not a model"));
        assert_eq!(e, CheckError::WrongHash { file: MATRIX, hash12: want[..12].to_string() });
        assert_eq!(e.to_string(), format!("not a supported model: model.safetensors {}", &want[..12]));
        std::fs::copy(tmp.path().join(MATRIX), empty.path().join(MATRIX)).expect("copy");
        std::fs::write(empty.path().join(TOKENIZER), b"{}").expect("write");
        assert!(matches!(verify(empty.path(), &pins), Err(CheckError::WrongHash { file: TOKENIZER, .. })));
        assert_eq!(CheckError::Missing(TOKENIZER).to_string(), "tokenizer.json missing");
        assert_eq!(CheckError::Unreadable.to_string(), "cannot read the folder");
    }

    #[test]
    fn a_pinned_folder_loads_quantised_and_ranks_by_meaning() {
        let tmp = tempfile::tempdir().expect("tmp");
        let pin = fixture::write(tmp.path());
        let loaded = load(verify(tmp.path(), &[pin]).expect("verified")).expect("loaded");
        assert_eq!(loaded.model.dim(), 4);
        let t = tree(&[
            ("a.md", "# A\nglim glim\n## B\nzond\n"),
            ("b.md", "---\ntype: note\n---\n# B\nvosh\n"),
            ("c.md", "# C\nbrix\n"),
        ]);
        let v = Vectors::build(&loaded.model, &t);
        let q = loaded.model.encode_single("glim");
        let ranked = v.rank(&q, None, DEPTH);
        let paths: Vec<&str> = ranked.iter().map(|h| h.path.as_str()).collect();
        assert_eq!(paths[..2], ["a.md", "b.md"], "{ranked:?}");
        assert_eq!(ranked[0].chunk.heading, vec!["A".to_string()]);
        assert_eq!(&t["a.md"][ranked[0].chunk.bytes.clone()], "# A\nglim glim\n");
        let b = &t["b.md"];
        assert_eq!(&b[ranked[1].chunk.bytes.clone()], "# B\nvosh\n", "offsets count the front matter");
        let only: BTreeSet<String> = ["b.md".to_string()].into();
        assert_eq!(v.rank(&q, Some(&only), DEPTH).len(), 1);
        assert!(v.rank(&loaded.model.encode_single(""), None, DEPTH).is_empty(), "an empty query finds nothing");
    }

    #[test]
    fn an_update_re_embeds_only_what_moved() {
        let tmp = tempfile::tempdir().expect("tmp");
        let pin = fixture::write(tmp.path());
        let m = load(verify(tmp.path(), &[pin]).expect("verified")).expect("loaded").model;
        let mut t = tree(&[("a.md", "brix\n"), ("b.md", "zond\n")]);
        let mut v = Vectors::build(&m, &t);
        t.insert("a.md".into(), "glim\n".into());
        t.remove("b.md");
        v.update(&m, &t, &["a.md".to_string(), "b.md".to_string()].into());
        let ranked = v.rank(&m.encode_single("vosh"), None, DEPTH);
        assert_eq!(ranked.len(), 1);
        assert!(ranked[0].path == "a.md" && ranked[0].score > 0.9, "{ranked:?}");
        assert_eq!(v.ram_bytes(), 16);
    }

    /// D1: the schema file gets no vectors, at build and at update.
    #[test]
    fn the_schema_file_is_not_embedded() {
        let tmp = tempfile::tempdir().expect("tmp");
        let pin = fixture::write(tmp.path());
        let m = load(verify(tmp.path(), &[pin]).expect("verified")).expect("loaded").model;
        let mut t = tree(&[("a.md", "brix\n"), ("ontology.yaml", "glim\n")]);
        let mut v = Vectors::build(&m, &t);
        assert!(v.rank(&m.encode_single("glim"), None, DEPTH).iter().all(|h| h.path == "a.md"));
        t.insert("ontology.yaml".into(), "vosh\n".into());
        v.update(&m, &t, &["ontology.yaml".to_string()].into());
        assert!(v.rank(&m.encode_single("vosh"), None, DEPTH).iter().all(|h| h.path == "a.md"));
        assert_eq!(v.ram_bytes(), 16, "one page: one chunk of four floats");
    }

    #[test]
    fn rrf_sums_reciprocal_ranks_and_ties_by_path() {
        let l = vec!["x".to_string(), "y".to_string()];
        let s = vec!["y".to_string(), "x".to_string(), "z".to_string()];
        let fused = rrf(&[l, s], RRF_K);
        let names: Vec<&str> = fused.iter().map(|f| f.0.as_str()).collect();
        assert_eq!(names, ["x", "y", "z"], "x and y tie, x sorts first");
        assert!((fused[0].1 - (1.0 / 61.0 + 1.0 / 62.0)).abs() < 1e-12);
        assert!((fused[2].1 - 1.0 / 63.0).abs() < 1e-12);
    }

    #[test]
    fn fusion_carries_the_meaning_rank_and_section() {
        let chunk = Chunk { heading: vec!["H".into()], bytes: 0..3 };
        let sem = vec![
            SemHit { path: "b".into(), score: 0.9, chunk: chunk.clone() },
            SemHit { path: "c".into(), score: 0.5, chunk: chunk.clone() },
        ];
        let hybrid = fuse(Mode::Hybrid, &["a".to_string(), "b".to_string()], &sem);
        assert_eq!(hybrid.iter().map(|f| f.path.as_str()).collect::<Vec<_>>(), ["b", "a", "c"]);
        assert_eq!(hybrid[0].semantic_rank, Some(1));
        assert_eq!(hybrid[1].semantic_rank, None);
        assert!(hybrid[1].chunk.is_none());
        let only = fuse(Mode::Semantic, &["a".to_string()], &sem);
        assert_eq!(only.iter().map(|f| f.path.as_str()).collect::<Vec<_>>(), ["b", "c"]);
        assert_eq!(only[1].semantic_rank, Some(2));
    }
}
