// SPDX-License-Identifier: GPL-3.0-or-later

//! The ranking harness of `docs_archive/wiki/wiki_search.md` §8: an invented corpus
//! (`tests/fixtures/wiki_eval/`) with graded judgments, scored by
//! recall@10, nDCG@10 and MRR per query language.

// ranking metrics are floats by definition; test-only code
#![allow(clippy::float_arithmetic)]

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Instant;

use super::search::{Filters, WikiSearch};

const K: usize = 10;

pub(crate) struct Query {
    pub(crate) id: String,
    pub(crate) lang: String,
    pub(crate) text: String,
    pub(crate) grades: BTreeMap<String, u8>,
}

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/wiki_eval")
}

/// `path -> markdown`, paths relative to `pages/`.
pub(crate) fn corpus() -> BTreeMap<String, String> {
    fn walk(dir: &Path, base: &Path, out: &mut BTreeMap<String, String>) {
        let mut entries: Vec<_> = std::fs::read_dir(dir)
            .expect("corpus dir")
            .map(|e| e.expect("entry").path())
            .collect();
        entries.sort();
        for p in entries {
            if p.is_dir() {
                walk(&p, base, out);
            } else if p.extension().is_some_and(|e| e == "md") {
                let rel = p.strip_prefix(base).expect("under base");
                out.insert(
                    rel.to_string_lossy().replace('\\', "/"),
                    std::fs::read_to_string(&p).expect("page"),
                );
            }
        }
    }
    let base = root().join("pages");
    let mut out = BTreeMap::new();
    walk(&base, &base, &mut out);
    out
}

pub(crate) fn queries() -> Vec<Query> {
    let text = std::fs::read_to_string(root().join("queries.tsv")).expect("queries");
    text.lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| {
            let cols: Vec<&str> = l.split('\t').collect();
            assert_eq!(cols.len(), 4, "malformed line: {l}");
            let grades = cols[3]
                .split(',')
                .map(|j| {
                    let (p, g) = j.trim().rsplit_once('=').expect("path=grade");
                    (p.to_string(), g.parse().expect("grade"))
                })
                .collect();
            Query {
                id: cols[0].to_string(),
                lang: cols[1].to_string(),
                text: cols[2].to_string(),
                grades,
            }
        })
        .collect()
}

#[derive(Debug, Default, Clone, Copy)]
pub(crate) struct Scores {
    pub(crate) recall: f64,
    pub(crate) ndcg: f64,
    pub(crate) mrr: f64,
    pub(crate) n: usize,
}

fn fl(n: usize) -> f64 {
    f64::from(u32::try_from(n).expect("small count"))
}

fn ratio(a: u64, b: u64) -> f64 {
    let f = |n: u64| f64::from(u32::try_from(n).expect("fits"));
    f(a) / f(b)
}

fn gain(g: u8) -> f64 {
    f64::from((1u32 << g) - 1)
}

fn discount(rank: usize) -> f64 {
    let r = u32::try_from(rank).expect("small rank");
    (f64::from(r) + 2.0).log2()
}

/// One query's (recall@10, nDCG@10, reciprocal rank).
pub(crate) fn score(ranked: &[String], grades: &BTreeMap<String, u8>) -> (f64, f64, f64) {
    let top = &ranked[..ranked.len().min(K)];
    let found = top.iter().filter(|p| grades.contains_key(*p)).count();
    let recall = fl(found) / fl(grades.len());
    let dcg: f64 = top
        .iter()
        .enumerate()
        .map(|(i, p)| grades.get(p).map_or(0.0, |g| gain(*g) / discount(i)))
        .sum();
    let mut ideal: Vec<u8> = grades.values().copied().collect();
    ideal.sort_unstable_by(|a, b| b.cmp(a));
    let idcg: f64 = ideal
        .iter()
        .take(K)
        .enumerate()
        .map(|(i, g)| gain(*g) / discount(i))
        .sum();
    let rr = top
        .iter()
        .position(|p| grades.contains_key(p))
        .map_or(0.0, |i| 1.0 / (fl(i) + 1.0));
    (recall, dcg / idcg, rr)
}

/// Mean scores per query language plus `all`.
pub(crate) fn evaluate(index: &WikiSearch, qs: &[Query]) -> BTreeMap<String, Scores> {
    let ranked: Vec<Vec<String>> = qs
        .iter()
        .map(|q| {
            let (hits, _) = index
                .search(&q.text, &Filters::default(), K, 0)
                .unwrap_or_else(|e| panic!("{}: {e}", q.id));
            hits.into_iter().map(|h| h.path).collect()
        })
        .collect();
    tally(qs, &ranked)
}

/// [`evaluate`] over rankings made elsewhere, one per query.
pub(crate) fn tally(qs: &[Query], ranked: &[Vec<String>]) -> BTreeMap<String, Scores> {
    let mut out: BTreeMap<String, Scores> = BTreeMap::new();
    for (q, ranked) in qs.iter().zip(ranked) {
        let (r, n, m) = score(ranked, &q.grades);
        if std::env::var_os("WIKI_EVAL_VERBOSE").is_some() && n < 0.999 {
            eprintln!("{} {} ndcg={n:.2} {:?} top={:?}", q.id, q.text, q.grades, &ranked[..ranked.len().min(4)]);
        }
        for key in [q.lang.as_str(), "all"] {
            let s = out.entry(key.to_string()).or_default();
            s.recall += r;
            s.ndcg += n;
            s.mrr += m;
            s.n += 1;
        }
    }
    for s in out.values_mut() {
        let n = fl(s.n);
        s.recall /= n;
        s.ndcg /= n;
        s.mrr /= n;
    }
    out
}

fn report(scores: &BTreeMap<String, Scores>) -> String {
    let mut out = String::from("lang  n   recall@10 nDCG@10 MRR\n");
    for (lang, s) in scores {
        out.push_str(&format!(
            "{lang:<5} {:<3} {:.3}     {:.3}   {:.3}\n",
            s.n, s.recall, s.ndcg, s.mrr
        ));
    }
    out
}

/// The pre-B2 index (default tokenizer, unboosted fields) on the same
/// pages: the yardstick of the "≤ 3× today's RAM and build time" budget.
fn legacy_index(pages: &BTreeMap<String, String>) -> (u64, std::time::Duration) {
    use tantivy::doc;
    use tantivy::schema::{Schema, STORED, STRING, TEXT};
    let started = Instant::now();
    let mut sb = Schema::builder();
    let path = sb.add_text_field("path", STRING | STORED);
    let title = sb.add_text_field("title", TEXT | STORED);
    let body = sb.add_text_field("body", TEXT | STORED);
    let header = sb.add_text_field("header", TEXT);
    let index = tantivy::Index::create_in_ram(sb.build());
    let mut w: tantivy::IndexWriter<tantivy::TantivyDocument> =
        index.writer_with_num_threads(1, 15_000_000).expect("writer");
    for (p, content) in pages {
        let (head, text) = super::front_matter::split(content);
        w.add_document(doc!(
            path => p.as_str(),
            title => super::front_matter::first_heading(content).unwrap_or_default(),
            body => text,
            header => head.unwrap_or_default(),
        ))
        .expect("add");
    }
    w.commit().expect("commit");
    let reader = index.reader().expect("reader");
    let bytes = reader
        .searcher()
        .space_usage()
        .map(|u| u.total().get_bytes())
        .unwrap_or(0);
    (bytes, started.elapsed())
}

/// `n` pages from the corpus, each copy under its own folder with one
/// distinct word, so the statistics are not 60 pages repeated verbatim.
fn scaled(pages: &BTreeMap<String, String>, n: usize) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    let mut copy = 0usize;
    while out.len() < n {
        for (p, c) in pages {
            if out.len() >= n {
                break;
            }
            out.insert(format!("c{copy}/{p}"), format!("{c}\nkopie{copy}\n"));
        }
        copy += 1;
    }
    out
}

fn p95(mut v: Vec<std::time::Duration>) -> std::time::Duration {
    v.sort();
    v[(v.len() * 95 / 100).min(v.len() - 1)]
}

#[cfg(test)]
mod tests {
    use super::*;

    /// §8 budgets at 2,000 pages: RAM and build ≤ 3x the pre-B2 index,
    /// build ≤ 10 s, p95 ≤ 50 ms. Debug builds run analysis code far
    /// slower than tantivy, so this runs `--release --include-ignored`.
    #[test]
    #[ignore = "release-only measurement"]
    fn budget_at_two_thousand_pages() {
        let pages = scaled(&corpus(), 2_000);
        let mut legacy_build = std::time::Duration::MAX;
        let mut legacy_bytes = 0;
        let mut build = std::time::Duration::MAX;
        let mut index = None;
        // best of three: one run at this size is mostly scheduler noise
        for _ in 0..3 {
            let (bytes, took) = legacy_index(&pages);
            legacy_bytes = bytes;
            legacy_build = legacy_build.min(took);
            let started = Instant::now();
            let built = WikiSearch::build(&pages).expect("index");
            build = build.min(started.elapsed());
            index = Some(built);
        }
        let index = index.expect("built");
        let mut times = Vec::new();
        for _ in 0..5 {
            for q in queries() {
                let t = Instant::now();
                index.search(&q.text, &Filters::default(), K, 0).expect("q");
                times.push(t.elapsed());
            }
        }
        let ram = ratio(index.ram_bytes(), legacy_bytes);
        let build_ratio = build.as_secs_f64() / legacy_build.as_secs_f64();
        let p95 = p95(times);
        eprintln!(
            "pages=2000 build_ms={} legacy_build_ms={} index_bytes={} legacy_bytes={legacy_bytes} ram_ratio={ram:.2} build_ratio={build_ratio:.2} p95_us={}",
            build.as_millis(),
            legacy_build.as_millis(),
            index.ram_bytes(),
            p95.as_micros()
        );
        assert!(ram <= 3.0, "ram_ratio={ram:.2}");
        assert!(build_ratio <= 3.0, "build_ratio={build_ratio:.2}");
        assert!(build.as_secs() < 10, "build_ms={}", build.as_millis());
        assert!(p95.as_millis() <= 50, "p95_us={}", p95.as_micros());
    }

    #[test]
    fn the_corpus_is_well_formed() {
        let pages = corpus();
        let qs = queries();
        assert_eq!(pages.len(), 60);
        assert_eq!(qs.len(), 50);
        for q in &qs {
            assert!(["de", "en", "x"].contains(&q.lang.as_str()), "{}", q.id);
            for (p, g) in &q.grades {
                assert!(pages.contains_key(p), "{}: unknown page {p}", q.id);
                assert!((1..=3).contains(g), "{}: grade {g}", q.id);
            }
        }
    }

    #[test]
    fn metrics_follow_their_definitions() {
        let grades: BTreeMap<String, u8> =
            [("a".to_string(), 3), ("b".to_string(), 1)].into_iter().collect();
        let (r, n, m) = score(&["a".to_string(), "b".to_string()], &grades);
        assert!((r - 1.0).abs() < 1e-9 && (n - 1.0).abs() < 1e-9 && (m - 1.0).abs() < 1e-9);
        let (r, n, m) = score(&["x".to_string(), "b".to_string()], &grades);
        assert!((r - 0.5).abs() < 1e-9);
        assert!((m - 0.5).abs() < 1e-9);
        assert!(n > 0.0 && n < 0.2, "{n}");
    }

    /// §8 floors, set just under the B2 result. The pre-B2 index scored
    /// nDCG@10 0.773 all, 0.811 de, 0.981 en, 0.279 x (recall@10 0.757).
    #[test]
    fn ranking_meets_its_floors() {
        let pages = corpus();
        let started = Instant::now();
        let index = WikiSearch::build(&pages).expect("index");
        let built = started.elapsed();
        let scores = evaluate(&index, &queries());
        let bytes = index.ram_bytes();
        let (legacy_bytes, _) = legacy_index(&pages);
        eprintln!(
            "wiki_eval build_ms={} index_bytes={bytes} legacy_bytes={legacy_bytes}\n{}",
            built.as_millis(),
            report(&scores)
        );
        // (lang, nDCG@10, recall@10, MRR), each just under its measured value
        for (lang, ndcg, recall, mrr) in [
            ("all", 0.82, 0.865, 0.95),
            ("de", 0.92, 0.955, 0.935),
            ("en", 0.985, 0.995, 0.995),
            ("x", 0.295, 0.43, 0.895),
        ] {
            let s = scores[lang];
            assert!(
                s.ndcg >= ndcg && s.recall >= recall && s.mrr >= mrr,
                "{lang}: {s:?}"
            );
        }
        assert!(bytes <= 3 * legacy_bytes, "RAM budget: {bytes} > 3 x {legacy_bytes}");
    }

    /// The meaning side of the gate (`docs_archive/wiki/wiki_search.md` §13.2), run
    /// through the shipping check, load, vectors and fusion.
    mod meaning {
        use super::*;
        use crate::wiki_index::semantic::{self, Mode, Vectors};
        use model2vec_rs::model::StaticModel;

        fn real_model(quantise: bool) -> StaticModel {
            let dir = std::env::var("MOLT_WIKI_MODEL_DIR").expect("MOLT_WIKI_MODEL_DIR");
            let v = semantic::verify(Path::new(&dir), &semantic::pins()).expect("a pinned model folder");
            if quantise {
                semantic::load(v).expect("loads").model
            } else {
                semantic::load_unquantised(v).expect("loads")
            }
        }

        fn ranked(index: &WikiSearch, model: &StaticModel, qs: &[Query], mode: Mode) -> Vec<Vec<String>> {
            let vectors = Vectors::build(model, &corpus());
            qs.iter()
                .map(|q| {
                    let lexical: Vec<String> = match mode {
                        Mode::Hybrid => index
                            .search(&q.text, &Filters::default(), semantic::DEPTH, 0)
                            .expect("search")
                            .0
                            .into_iter()
                            .map(|h| h.path)
                            .collect(),
                        Mode::Semantic => Vec::new(),
                    };
                    let sem = vectors.rank(&model.encode_single(&q.text), None, semantic::DEPTH);
                    semantic::fuse(mode, &lexical, &sem).into_iter().map(|f| f.path).collect()
                })
                .collect()
        }

        // MOLT_WIKI_MODEL_DIR=<folder with blink's two files> cargo test -p molt-engine --lib meaning -- --ignored
        #[test]
        #[ignore = "needs the real model folder in MOLT_WIKI_MODEL_DIR"]
        fn hybrid_passes_the_gate() {
            let (pages, qs) = (corpus(), queries());
            let index = WikiSearch::build(&pages).expect("index");
            let lexical = evaluate(&index, &qs);
            let model = real_model(true);
            let semantic = tally(&qs, &ranked(&index, &model, &qs, Mode::Semantic));
            let hybrid = tally(&qs, &ranked(&index, &model, &qs, Mode::Hybrid));
            eprintln!("lexical\n{}semantic\n{}hybrid\n{}", report(&lexical), report(&semantic), report(&hybrid));
            let three = |x: f64| format!("{x:.3}");
            assert_eq!((three(lexical["all"].ndcg), three(lexical["x"].ndcg)), ("0.825".into(), "0.297".into()));
            assert!(hybrid["all"].ndcg - lexical["all"].ndcg >= 0.03, "all: {:?}", hybrid["all"]);
            assert!(hybrid["x"].ndcg - lexical["x"].ndcg >= 0.10, "x: {:?}", hybrid["x"]);
        }

        // MOLT_WIKI_MODEL_DIR as above
        #[test]
        #[ignore = "needs the real model folder in MOLT_WIKI_MODEL_DIR"]
        fn int8_ranks_like_f32() {
            let qs = queries();
            let index = WikiSearch::build(&corpus()).expect("index");
            let three = |m: &BTreeMap<String, Scores>| -> Vec<String> {
                m.values().map(|s| format!("{:.3} {:.3} {:.3}", s.ndcg, s.recall, s.mrr)).collect()
            };
            for mode in [Mode::Semantic, Mode::Hybrid] {
                let i8 = tally(&qs, &ranked(&index, &real_model(true), &qs, mode));
                let f32 = tally(&qs, &ranked(&index, &real_model(false), &qs, mode));
                assert_eq!(three(&i8), three(&f32), "{mode:?}");
            }
        }
    }
}
