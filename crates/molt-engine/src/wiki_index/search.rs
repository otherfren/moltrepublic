// SPDX-License-Identifier: GPL-3.0-or-later

//! Full-text search over the folded base
//! (`docs_archive/memory/knowledge_base_scale.md` §4.6).
//!
//! A RAM index, rebuilt from the fold and never written to disk: like the
//! link graph it is a pure derivation, so losing it costs a rebuild and
//! nothing else. The at-rest posture is what keeps it in RAM - an index of
//! the wiki IS the wiki, so it must not lie beside the sealed workspace.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::Value;
use tantivy::collector::TopDocs;
use tantivy::columnar::StrColumn;
use tantivy::query::{BooleanQuery, BoostQuery, Occur, Query, QueryParser, TermQuery};
use tantivy::query_grammar::{
    self, Delimiter, Occur as UOccur, UserInputAst, UserInputLeaf,
};
use tantivy::schema::{
    Facet, FacetOptions, Field, IndexRecordOption, Schema, TextFieldIndexing, TextOptions,
    Value as _, FAST, STORED, STRING, TEXT,
};
use tantivy::snippet::SnippetGenerator;
use tantivy::{
    doc, DocAddress, Index, IndexReader, IndexWriter, ReloadPolicy, Searcher, TantivyDocument,
    Term,
};

use super::analysis::{self, Lang};
use super::{front_matter, graph};

/// The longest property value that becomes a facet.
const MAX_FACET_VALUE: usize = 64;

/// One hit.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Hit {
    /// The document's path.
    pub(crate) path: String,
    /// Its first heading, when it has one.
    pub(crate) title: Option<String>,
    /// tantivy's score.
    pub(crate) score: f32,
    /// A fragment of the body around the match.
    pub(crate) snippet: String,
}

/// What a query narrows on beside its text.
#[derive(Debug, Clone, Default)]
pub(crate) struct Filters {
    /// Every tag must be present.
    pub(crate) tags: Vec<String>,
    /// The header's `type`.
    pub(crate) kind: Option<String>,
    /// A folder prefix.
    pub(crate) folder: Option<String>,
    /// Header `(key, value)` pairs; every one must match, and the value
    /// reads exactly as the inventory reports it.
    pub(crate) props: Vec<(String, String)>,
    /// Only these documents.
    pub(crate) paths: Option<BTreeSet<String>>,
    /// The query text reads only these fields ([`FIELD_NAMES`]); empty = all.
    pub(crate) fields: Vec<String>,
    /// The query text reads only this analysis.
    pub(crate) lang: Option<Lang>,
}

/// The fields a query may be narrowed to.
pub(crate) const FIELD_NAMES: [&str; 7] = ["title", "alias", "tags", "header", "headings", "body", "files"];

/// One text in its German and its English analysis.
#[derive(Clone, Copy)]
struct Lf {
    de: Field,
    en: Field,
}

struct Fields {
    path: Field,
    title: Field,
    body: Field,
    folder: Field,
    facet: Field,
    files: Field,
    title_l: Lf,
    alias_l: Lf,
    tags_l: Lf,
    header_l: Lf,
    headings_l: Lf,
    body_l: Lf,
    gram: Field,
}

/// BM25F field weights (§2); tantivy has no native BM25F, so they are
/// boosts in one query.
const W_TITLE: f32 = 3.0;
const W_ALIAS: f32 = 3.0;
const W_TAGS: f32 = 2.0;
const W_HEADER: f32 = 2.0;
const W_HEADINGS: f32 = 1.5;
const W_BODY: f32 = 1.0;
const W_FILES: f32 = 1.0;
const W_GRAM: f32 = 0.5;

/// The index and everything needed to query it.
pub(crate) struct WikiSearch {
    index: Index,
    writer: IndexWriter<TantivyDocument>,
    reader: IndexReader,
    f: Fields,
    /// `(pages, ram bytes)` at the last commit.
    stats: (u64, u64),
}

impl WikiSearch {
    /// A fresh empty index.
    pub(crate) fn new() -> tantivy::Result<Self> {
        let mut sb = Schema::builder();
        let path = sb.add_text_field("path", STRING | STORED | FAST);
        // display and snippet text only; the analysed `<f>_de` / `<f>_en`
        // fields are what a query reads
        let title = sb.add_text_field("title", STORED);
        let body = sb.add_text_field("body", STORED);
        let folder = sb.add_text_field("folder", STRING);
        let facet = sb.add_facet_field("facet", FacetOptions::default());
        // R22: the `upload:` destinations, so "which pages reference this
        // file" is a search and not a sweep over every page
        let files = sb.add_text_field("files", TEXT);
        let analyzed = |name: &str| {
            TextOptions::default().set_indexing_options(
                TextFieldIndexing::default()
                    .set_tokenizer(name)
                    .set_index_option(IndexRecordOption::WithFreqsAndPositions),
            )
        };
        let mut lf = |f: &str| Lf {
            de: sb.add_text_field(&format!("{f}_de"), analyzed(analysis::DE)),
            en: sb.add_text_field(&format!("{f}_en"), analyzed(analysis::EN)),
        };
        let title_l = lf("title");
        let alias_l = lf("alias");
        let tags_l = lf("tags");
        let header_l = lf("header");
        let headings_l = lf("headings");
        let body_l = lf("body");
        let gram = sb.add_text_field("gram", analyzed(analysis::GRAM));
        let index = Index::create_in_ram(sb.build());
        analysis::register(&index)?;
        // one worker: the index is small and the actor is not waiting on
        // throughput, it is waiting on latency
        let writer = index.writer_with_num_threads(1, 15_000_000)?;
        let reader = index
            .reader_builder()
            .reload_policy(ReloadPolicy::Manual)
            .try_into()?;
        Ok(WikiSearch {
            index,
            writer,
            reader,
            f: Fields {
                path,
                title,
                body,
                folder,
                facet,
                files,
                title_l,
                alias_l,
                tags_l,
                header_l,
                headings_l,
                body_l,
                gram,
            },
            stats: (0, 0),
        })
    }

    /// The whole tree, from scratch.
    pub(crate) fn build(tree: &BTreeMap<String, String>) -> tantivy::Result<Self> {
        let mut s = WikiSearch::new()?;
        for (path, content) in tree {
            s.write(path, content);
        }
        s.commit()?;
        Ok(s)
    }

    /// Re-index the touched documents (a missing one is a deletion).
    pub(crate) fn update(
        &mut self,
        tree: &BTreeMap<String, String>,
        touched: &BTreeSet<String>,
    ) -> tantivy::Result<()> {
        for path in touched {
            self.writer
                .delete_term(Term::from_field_text(self.f.path, path));
            if let Some(content) = tree.get(path) {
                self.write(path, content);
            }
        }
        self.commit()
    }

    /// One document into the writer. A delete for the same path must have
    /// been issued first: tantivy has no update, only delete + add.
    fn write(&mut self, path: &str, content: &str) {
        if path == super::ontology::PATH {
            return;
        }
        let (props, _) = front_matter::properties(content);
        let props = props.unwrap_or_default();
        let (_, body) = front_matter::split(content);
        let aliases = props.get("aliases").map(graph::scalar_strings).unwrap_or_default();
        let tags = props.get("tags").map(graph::scalar_strings).unwrap_or_default();
        let mut rest = Vec::new();
        for (key, value) in &props {
            if key != "aliases" && key != "tags" {
                rest.extend(graph::scalar_strings(value));
            }
        }
        let title = front_matter::title_of(&props, content).unwrap_or_default();
        let (headings, sections) = analysis::outline(body);
        let mut d = doc!(
            self.f.path => path,
            self.f.title => title.as_str(),
            self.f.body => body,
            self.f.folder => folder_of(path),
            self.f.files => file_hexes(content),
        );
        // each text goes into its own language's analysis; a short section
        // takes the page's, a page whose prose cannot tell goes into both
        let page = analysis::detect_markdown(&title, body);
        let put = |d: &mut TantivyDocument, lf: Lf, lang: Option<Lang>, text: &str| {
            if text.trim().is_empty() {
                return;
            }
            if lang != Some(Lang::En) {
                d.add_text(lf.de, text);
            }
            if lang != Some(Lang::De) {
                d.add_text(lf.en, text);
            }
        };
        put(&mut d, self.f.title_l, page, &title);
        put(&mut d, self.f.alias_l, page, &aliases.join("\n"));
        put(&mut d, self.f.tags_l, page, &tags.join("\n"));
        put(&mut d, self.f.header_l, page, &rest.join("\n"));
        put(&mut d, self.f.headings_l, page, &headings.join("\n"));
        for range in sections {
            let text = &body[range];
            let own = if text.len() >= analysis::SECTION_DETECT_BYTES {
                analysis::detect_markdown("", text)
            } else {
                None
            };
            put(&mut d, self.f.body_l, own.or(page), text);
        }
        let short = [title.as_str(), &aliases.join(" "), &tags.join(" "), &headings.join(" ")].join(" ");
        d.add_text(self.f.gram, short);
        for facet in facets_of(&props) {
            d.add_facet(self.f.facet, facet);
        }
        // the writer only fails when its worker died, and then the next
        // commit says so - a lost document is a stale hit, never a wrong
        // answer about the republic
        let _ = self.writer.add_document(d);
    }

    /// The committed index's size in RAM, 0 when it cannot be read.
    pub(crate) fn ram_bytes(&self) -> u64 {
        self.reader
            .searcher()
            .space_usage()
            .map(|u| u.total().get_bytes())
            .unwrap_or(0)
    }

    /// `(pages, ram bytes)` of the committed index.
    pub(crate) fn stats(&self) -> (u64, u64) {
        self.stats
    }

    fn commit(&mut self) -> tantivy::Result<()> {
        self.writer.commit()?;
        // ReloadPolicy::Manual: without this the searcher never sees it
        self.reader.reload()?;
        self.stats = (self.reader.searcher().num_docs(), self.ram_bytes());
        Ok(())
    }

    /// Run one query. `cursor` is an offset into the ranked hits.
    pub(crate) fn search(
        &self,
        text: &str,
        filters: &Filters,
        limit: usize,
        cursor: usize,
    ) -> tantivy::Result<(Vec<Hit>, bool)> {
        let searcher = self.reader.searcher();
        // tantivy's collector reserves offset+limit slots up front
        if u64::try_from(cursor).unwrap_or(u64::MAX) >= searcher.num_docs() {
            return Ok((Vec::new(), false));
        }
        let mut clauses: Vec<(Occur, Box<dyn Query>)> = Vec::new();
        let text = text.trim();
        if !text.is_empty() {
            check_query_shape(text)?;
            clauses.extend(self.text_clauses(text, filters)?);
        }
        match self.filter_clauses(filters) {
            Some(f) => clauses.extend(f),
            None => return Ok((Vec::new(), false)),
        }
        if clauses.is_empty() {
            return Ok((Vec::new(), false));
        }
        let query: Box<dyn Query> = Box::new(BooleanQuery::new(clauses));
        let ranked = self.ranked(&searcher, &*query, cursor, limit)?;
        // one past the page, so "is there more" needs no second search
        let more = ranked.len() > cursor.saturating_add(limit);
        let generators: Vec<SnippetGenerator> =
            [self.f.body_l.de, self.f.body_l.en]
                .into_iter()
                .filter_map(|field| {
                    let mut g = SnippetGenerator::create(&searcher, &*query, field).ok()?;
                    g.set_max_num_chars(160);
                    Some(g)
                })
                .collect();
        let mut hits = Vec::new();
        for (score, path, addr) in ranked.into_iter().skip(cursor).take(limit) {
            let d: TantivyDocument = searcher.doc(addr)?;
            let text_of = |field: Field| {
                d.get_first(field)
                    .and_then(|v| v.as_str())
                    .map(str::to_string)
            };
            let body = text_of(self.f.body).unwrap_or_default();
            let snippet = generators
                .iter()
                .map(|g| g.snippet(&body))
                .max_by_key(|s| s.highlighted().len())
                .filter(|s| !s.highlighted().is_empty())
                .map(|s| s.fragment().to_string())
                .unwrap_or_default();
            hits.push(Hit {
                path,
                title: text_of(self.f.title).filter(|t| !t.is_empty()),
                score,
                snippet,
            });
        }
        Ok((hits, more))
    }

    /// The filters as required clauses; `None` when they match nothing.
    fn filter_clauses(&self, filters: &Filters) -> Option<Vec<(Occur, Box<dyn Query>)>> {
        let mut out: Vec<(Occur, Box<dyn Query>)> = Vec::new();
        for tag in &filters.tags {
            out.push((Occur::Must, facet_clause(self.f.facet, &facet_path("tags", tag))));
        }
        if let Some(kind) = &filters.kind {
            out.push((Occur::Must, facet_clause(self.f.facet, &facet_path("type", kind))));
        }
        for (key, value) in &filters.props {
            out.push((Occur::Must, facet_clause(self.f.facet, &facet_path(key, value))));
        }
        if let Some(paths) = &filters.paths {
            if paths.is_empty() {
                return None;
            }
            let any: Vec<(Occur, Box<dyn Query>)> = paths
                .iter()
                .map(|p| {
                    let q: Box<dyn Query> = Box::new(TermQuery::new(
                        Term::from_field_text(self.f.path, p),
                        IndexRecordOption::Basic,
                    ));
                    (Occur::Should, q)
                })
                .collect();
            out.push((Occur::Must, Box::new(BooleanQuery::new(any))));
        }
        if let Some(folder) = &filters.folder {
            out.push((
                Occur::Must,
                Box::new(TermQuery::new(
                    Term::from_field_text(self.f.folder, folder),
                    IndexRecordOption::Basic,
                )),
            ));
        }
        Some(out)
    }

    /// The documents the filters let through; `None` when nothing filters.
    pub(crate) fn paths_matching(&self, filters: &Filters) -> tantivy::Result<Option<BTreeSet<String>>> {
        let Some(clauses) = self.filter_clauses(filters) else {
            return Ok(Some(BTreeSet::new()));
        };
        if clauses.is_empty() {
            return Ok(None);
        }
        let searcher = self.reader.searcher();
        let docs = usize::try_from(searcher.num_docs()).unwrap_or(usize::MAX);
        if docs == 0 {
            return Ok(Some(BTreeSet::new()));
        }
        let query = BooleanQuery::new(clauses);
        Ok(Some(self.ranked(&searcher, &query, 0, docs)?.into_iter().map(|(_, p, _)| p).collect()))
    }

    /// The query text as clauses: the parsed query over the weighted
    /// fields, and the grams of its bare words as an alternative that only
    /// widens (never a phrase, never a negated word). A query with a `+`
    /// part keeps the parsed query required and the grams only score.
    fn text_clauses(&self, text: &str, filters: &Filters) -> tantivy::Result<Vec<(Occur, Box<dyn Query>)>> {
        let invalid = |e: &dyn std::fmt::Display| tantivy::TantivyError::InvalidArgument(e.to_string());
        let ast = query_grammar::parse_query(text)
            .map_err(|_| tantivy::TantivyError::InvalidArgument(format!("syntax: {text}")))?;
        let f = &self.f;
        let wants = |name: &str| filters.fields.is_empty() || filters.fields.iter().any(|f| f == name);
        let weighted: Vec<(Lf, f32)> = [
            ("title", f.title_l, W_TITLE),
            ("alias", f.alias_l, W_ALIAS),
            ("tags", f.tags_l, W_TAGS),
            ("header", f.header_l, W_HEADER),
            ("headings", f.headings_l, W_HEADINGS),
            ("body", f.body_l, W_BODY),
        ]
        .into_iter()
        .filter(|(name, _, _)| wants(name))
        .map(|(_, lf, w)| (lf, w))
        .collect();
        let langs = |lf: Lf| -> Vec<Field> {
            match filters.lang {
                Some(Lang::De) => vec![lf.de],
                Some(Lang::En) => vec![lf.en],
                None => vec![lf.de, lf.en],
            }
        };
        let mut defaults = Vec::new();
        if wants("files") {
            defaults.push(f.files);
        }
        for (lf, _) in &weighted {
            defaults.extend(langs(*lf));
        }
        if defaults.is_empty() {
            return Err(invalid(&"fields: none to search"));
        }
        let mut parser = QueryParser::for_index(&self.index, defaults);
        for (lf, w) in &weighted {
            for field in langs(*lf) {
                parser.set_field_boost(field, *w);
            }
        }
        parser.set_field_boost(f.files, W_FILES);
        let short_fields = ["title", "alias", "tags", "headings"].iter().any(|n| wants(n));
        let main = parser
            .build_query_from_user_input_ast(with_field_aliases(ast.clone()))
            .map_err(|e| invalid(&e))?;

        let mut words = Vec::new();
        if short_fields {
            bare_words(&ast, false, &mut words);
        }
        let mut out: Vec<(Occur, Box<dyn Query>)> = Vec::new();
        if words.is_empty() {
            out.push((Occur::Must, main));
            return Ok(out);
        }
        let grams = QueryParser::for_index(&self.index, vec![f.gram])
            .build_query_from_user_input_ast(UserInputAst::Clause(
                words
                    .into_iter()
                    .map(|w| (Some(UOccur::Should), UserInputAst::Leaf(Box::new(w))))
                    .collect(),
            ))
            .map_err(|e| invalid(&e))?;
        let grams: Box<dyn Query> = Box::new(BoostQuery::new(grams, W_GRAM));
        if has_required(&ast) {
            out.push((Occur::Must, main));
            out.push((Occur::Should, grams));
        } else {
            let either: Box<dyn Query> =
                Box::new(BooleanQuery::new(vec![(Occur::Should, main), (Occur::Should, grams)]));
            out.push((Occur::Must, either));
            // a negated part holds against the gram alternative as well
            for neg in negated(&ast) {
                let q = parser
                    .build_query_from_user_input_ast(with_field_aliases(neg))
                    .map_err(|e| invalid(&e))?;
                out.push((Occur::MustNot, q));
            }
        }
        Ok(out)
    }

    /// The hits up to one past the page, best first, equal scores by path.
    /// A tie across the page's edge widens the fetch until it is whole.
    fn ranked(
        &self,
        searcher: &Searcher,
        query: &dyn Query,
        cursor: usize,
        limit: usize,
    ) -> tantivy::Result<Vec<(f32, String, DocAddress)>> {
        let edge = cursor.saturating_add(limit);
        // tantivy's collector reserves its limit up front: never past the index
        let docs = usize::try_from(searcher.num_docs()).unwrap_or(usize::MAX).max(1);
        // past the page's one-past slot by one more, so a tie there shows
        let mut want = edge.saturating_add(2).min(docs);
        let found = loop {
            let found = searcher.search(query, &TopDocs::with_limit(want).order_by_score())?;
            let cut = want < docs
                && found.len() == want
                && found.get(edge).map(|h| h.0) == found.last().map(|h| h.0);
            if !cut {
                break found;
            }
            want = want.saturating_mul(2).min(docs);
        };
        // the path from its fast column: no stored document is read for
        // the hits before the page
        let mut columns: BTreeMap<u32, Option<StrColumn>> = BTreeMap::new();
        let mut out = Vec::with_capacity(found.len());
        for (score, addr) in found {
            let column = match columns.entry(addr.segment_ord) {
                std::collections::btree_map::Entry::Occupied(e) => e.into_mut(),
                std::collections::btree_map::Entry::Vacant(e) => e.insert(
                    searcher
                        .segment_reader(addr.segment_ord)
                        .fast_fields()
                        .str("path")?,
                ),
            };
            let mut path = String::new();
            if let Some(c) = column {
                if let Some(ord) = c.term_ords(addr.doc_id).next() {
                    c.ord_to_str(ord, &mut path)?;
                }
            }
            out.push((score, path, addr));
        }
        out.sort_by(|a, b| b.0.total_cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
        Ok(out)
    }
}

/// `field:` names the query syntax promises, mapped to the analysed
/// fields that now hold the text (`header` held the tags too).
fn alias_targets(name: &str) -> Option<&'static [&'static str]> {
    Some(match name {
        "title" => &["title_de", "title_en"],
        "body" => &["body_de", "body_en"],
        "alias" => &["alias_de", "alias_en"],
        "tags" => &["tags_de", "tags_en"],
        "headings" => &["headings_de", "headings_en"],
        "header" => &["header_de", "header_en", "tags_de", "tags_en"],
        _ => return None,
    })
}

fn leaf_field(leaf: &mut UserInputLeaf) -> Option<&mut Option<String>> {
    match leaf {
        UserInputLeaf::Literal(l) => Some(&mut l.field_name),
        UserInputLeaf::Range { field, .. }
        | UserInputLeaf::Set { field, .. }
        | UserInputLeaf::Regex { field, .. } => Some(field),
        UserInputLeaf::All | UserInputLeaf::Exists { .. } => None,
    }
}

fn with_field_aliases(ast: UserInputAst) -> UserInputAst {
    match ast {
        UserInputAst::Clause(parts) => UserInputAst::Clause(
            parts
                .into_iter()
                .map(|(occur, sub)| (occur, with_field_aliases(sub)))
                .collect(),
        ),
        UserInputAst::Boost(sub, by) => UserInputAst::Boost(Box::new(with_field_aliases(*sub)), by),
        UserInputAst::Leaf(mut leaf) => {
            let targets = leaf_field(&mut leaf)
                .and_then(|f| f.as_deref())
                .and_then(alias_targets);
            match targets {
                None => UserInputAst::Leaf(leaf),
                Some(targets) => UserInputAst::Clause(
                    targets
                        .iter()
                        .map(|t| {
                            let mut one = leaf.clone();
                            if let Some(f) = leaf_field(&mut one) {
                                *f = Some((*t).to_string());
                            }
                            (Some(UOccur::Should), UserInputAst::Leaf(one))
                        })
                        .collect(),
                ),
            }
        }
    }
}

/// The unquoted, unfielded, unnegated words: what grams may widen.
fn bare_words(ast: &UserInputAst, negated: bool, out: &mut Vec<UserInputLeaf>) {
    match ast {
        UserInputAst::Clause(parts) => {
            for (occur, sub) in parts {
                bare_words(sub, negated || *occur == Some(UOccur::MustNot), out);
            }
        }
        UserInputAst::Boost(sub, _) => bare_words(sub, negated, out),
        UserInputAst::Leaf(leaf) => {
            if let UserInputLeaf::Literal(l) = &**leaf {
                if !negated && l.field_name.is_none() && l.delimiter == Delimiter::None && !l.prefix {
                    out.push(UserInputLeaf::Literal(l.clone()));
                }
            }
        }
    }
}

fn has_required(ast: &UserInputAst) -> bool {
    matches!(ast, UserInputAst::Clause(parts) if parts.iter().any(|(o, _)| *o == Some(UOccur::Must)))
}

fn negated(ast: &UserInputAst) -> Vec<UserInputAst> {
    match ast {
        UserInputAst::Clause(parts) => parts
            .iter()
            .filter(|(o, _)| *o == Some(UOccur::MustNot))
            .map(|(_, sub)| sub.clone())
            .collect(),
        _ => Vec::new(),
    }
}

const MAX_QUERY_BYTES: usize = 1024;
/// tantivy's grammar recurses per `(` unbounded and re-parses each group
/// twice, so the cost doubles per level.
const MAX_QUERY_DEPTH: usize = 8;

pub(crate) fn check_query_shape(text: &str) -> tantivy::Result<()> {
    let invalid = |m: &str| Err(tantivy::TantivyError::InvalidArgument(m.to_string()));
    if text.len() > MAX_QUERY_BYTES {
        return invalid("too long");
    }
    let (mut depth, mut max) = (0usize, 0usize);
    for b in text.bytes() {
        match b {
            b'(' => {
                depth += 1;
                max = max.max(depth);
            }
            b')' => depth = depth.saturating_sub(1),
            _ => {}
        }
    }
    if max > MAX_QUERY_DEPTH {
        return invalid("nested too deep");
    }
    Ok(())
}

/// The page's `upload:` destinations as search tokens: each reference as
/// written AND its 12-digit prefix, so a search by the short form finds a
/// page that spelled the hex out. Malformed destinations index too - a
/// dangling reference must stay findable.
fn file_hexes(content: &str) -> String {
    let mut out: BTreeSet<String> = BTreeSet::new();
    for r in molt_core::wiki_refs::file_refs(content) {
        if r.hex.len() > molt_core::wiki_refs::PREFIX_MIN {
            out.insert(r.hex[..molt_core::wiki_refs::PREFIX_MIN].to_string());
        }
        out.insert(r.hex);
    }
    out.into_iter().collect::<Vec<_>>().join(" ")
}

/// A facet segment cannot carry the separator.
fn facet_seg(s: &str) -> String {
    s.replace('/', "-")
}

fn facet_clause(field: Field, path: &str) -> Box<dyn Query> {
    Box::new(TermQuery::new(
        Term::from_facet(field, &Facet::from(path)),
        IndexRecordOption::Basic,
    ))
}

/// The document's folder, "" at the root.
fn folder_of(path: &str) -> &str {
    match path.rfind('/') {
        Some(at) => &path[..at],
        None => "",
    }
}

/// Where one header pair is faceted. ONE rule, used by the index and by
/// the filter - the two reserved keys keep their own roots, so `wiki_props`
/// vocabulary stays queryable under the names it reports.
fn facet_path(key: &str, value: &str) -> String {
    match key {
        "tags" => format!("/tag/{}", facet_seg(value)),
        "type" => format!("/type/{}", facet_seg(value)),
        _ => format!("/prop/{}/{}", facet_seg(key), facet_seg(value)),
    }
}

/// The facets a filter narrows on, one per `(key, value)` pair the header
/// says - rendered exactly as the inventory renders it (link braces
/// stripped, a number as its decimal text). A value over
/// [`MAX_FACET_VALUE`] is not faceted and therefore not filterable.
fn facets_of(props: &serde_json::Map<String, Value>) -> Vec<Facet> {
    let mut out = Vec::new();
    for (key, value) in props {
        for shown in graph::scalar_strings(value) {
            if shown.is_empty() || shown.len() > MAX_FACET_VALUE {
                continue;
            }
            out.push(Facet::from(facet_path(key, &shown).as_str()));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tree(docs: &[(&str, &str)]) -> BTreeMap<String, String> {
        docs.iter()
            .map(|(p, c)| ((*p).to_string(), (*c).to_string()))
            .collect()
    }

    fn paths(hits: &[Hit]) -> Vec<&str> {
        hits.iter().map(|h| h.path.as_str()).collect()
    }

    #[test]
    fn it_finds_by_text_and_narrows_by_facet_and_folder() {
        let t = tree(&[
            (
                "people/anna.md",
                "---\ntype: person\ntags: [gruender, berlin]\n---\n# Anna\nAnna baut die Zentrale.\n",
            ),
            (
                "people/bob.md",
                "---\ntype: person\ntags: [berlin]\n---\n# Bob\nBob baut nichts.\n",
            ),
            ("orte/berlin.md", "---\ntype: place\n---\n# Berlin\nEine Zentrale.\n"),
        ]);
        let s = WikiSearch::build(&t).expect("index");

        let (hits, more) = s.search("Zentrale", &Filters::default(), 10, 0).expect("search");
        assert_eq!(hits.len(), 2, "two documents carry the word");
        assert!(!more);
        assert!(!hits[0].snippet.is_empty(), "a hit shows its fragment");

        let (hits, _) = s
            .search(
                "Zentrale",
                &Filters {
                    kind: Some("person".to_string()),
                    ..Filters::default()
                },
                10,
                0,
            )
            .expect("search");
        assert_eq!(paths(&hits), vec!["people/anna.md"]);

        let (hits, _) = s
            .search(
                "baut",
                &Filters {
                    tags: vec!["gruender".to_string()],
                    ..Filters::default()
                },
                10,
                0,
            )
            .expect("search");
        assert_eq!(paths(&hits), vec!["people/anna.md"], "the tag narrows");

        let (hits, _) = s
            .search(
                "baut",
                &Filters {
                    folder: Some("people".to_string()),
                    ..Filters::default()
                },
                10,
                0,
            )
            .expect("search");
        assert_eq!(hits.len(), 2, "the folder narrows to its own documents");
    }

    /// D1: the schema file is not body text, at build and at update.
    #[test]
    fn the_schema_file_is_not_searchable() {
        let mut t = tree(&[("a.md", "# A\nzebra\n"), ("ontology.yaml", "version: 1\nzebra: x\n")]);
        let mut s = WikiSearch::build(&t).expect("index");
        assert_eq!(paths(&s.search("zebra", &Filters::default(), 10, 0).expect("q").0), vec!["a.md"]);
        t.insert("ontology.yaml".to_string(), "version: 1\nquokka: x\n".to_string());
        s.update(&t, &["ontology.yaml".to_string()].into_iter().collect()).expect("update");
        assert!(s.search("quokka", &Filters::default(), 10, 0).expect("q").0.is_empty());
    }

    /// An edit must not leave the old text findable, and a deletion must
    /// not leave a hit at all - tantivy has no update, only delete + add.
    #[test]
    fn an_edit_replaces_the_document_and_a_deletion_removes_it() {
        let mut t = tree(&[("a.md", "# A\nvorher\n"), ("b.md", "# B\nnachbar\n")]);
        let mut s = WikiSearch::build(&t).expect("index");
        assert_eq!(s.search("vorher", &Filters::default(), 10, 0).expect("q").0.len(), 1);

        t.insert("a.md".to_string(), "# A\nnachher\n".to_string());
        s.update(&t, &["a.md".to_string()].into_iter().collect())
            .expect("update");
        assert!(
            s.search("vorher", &Filters::default(), 10, 0).expect("q").0.is_empty(),
            "the old text is gone, not duplicated"
        );
        assert_eq!(s.search("nachher", &Filters::default(), 10, 0).expect("q").0.len(), 1);

        t.remove("a.md");
        s.update(&t, &["a.md".to_string()].into_iter().collect())
            .expect("update");
        assert!(s.search("nachher", &Filters::default(), 10, 0).expect("q").0.is_empty());
        assert_eq!(s.search("nachbar", &Filters::default(), 10, 0).expect("q").0.len(), 1);
    }

    /// A hostile query is refused before tantivy's parser, which recurses
    /// per `(` with no bound (stack) and backtracks twice per level (time).
    #[test]
    fn a_deeply_nested_query_is_refused_not_parsed() {
        let s = WikiSearch::build(&tree(&[("a.md", "# A\nwort\n")])).expect("index");
        let deep = format!("{}a", "(".repeat(200_000));
        assert!(s.search(&deep, &Filters::default(), 10, 0).is_err(), "too deep");
        let nested = format!("{}a{}", "(".repeat(40), ")".repeat(40));
        assert!(s.search(&nested, &Filters::default(), 10, 0).is_err(), "too deep");
        let nots = format!("{}wort", "NOT ".repeat(255));
        let _ = s.search(&nots, &Filters::default(), 10, 0);
        let ok = format!("{}wort{}", "(".repeat(4), ")".repeat(4));
        assert_eq!(s.search(&ok, &Filters::default(), 10, 0).expect("q").0.len(), 1);
    }

    /// A cursor past the hits answers empty instead of sizing tantivy's
    /// collector by it.
    #[test]
    fn a_cursor_past_the_index_answers_empty() {
        let s = WikiSearch::build(&tree(&[("a.md", "# A\nwort\n")])).expect("index");
        let (hits, more) = s
            .search("wort", &Filters::default(), 10, usize::try_from(u32::MAX).expect("fits"))
            .expect("q");
        assert!(hits.is_empty() && !more);
    }

    /// Paging: the caller learns there is more without a second search.
    #[test]
    fn paging_reports_whether_a_next_page_exists() {
        let docs: Vec<(String, String)> = (0..5)
            .map(|i| (format!("d{i}.md"), format!("# D{i}\ngemeinsam\n")))
            .collect();
        let t: BTreeMap<String, String> = docs.into_iter().collect();
        let s = WikiSearch::build(&t).expect("index");
        let (hits, more) = s.search("gemeinsam", &Filters::default(), 2, 0).expect("q");
        assert_eq!(hits.len(), 2);
        assert!(more);
        let (hits, more) = s.search("gemeinsam", &Filters::default(), 2, 4).expect("q");
        assert_eq!(hits.len(), 1);
        assert!(!more, "the last page says so");
    }

    /// §4.6 recall: a page is findable under what its HEADER declares -
    /// its aliases and its scalar values - not only under its prose.
    #[test]
    fn the_header_is_searchable_by_alias_and_by_value() {
        let t = tree(&[
            (
                "people/mueller.md",
                "---\ntype: person\naliases: [P. Müller, Müller]\nworks_at: \"[[Acme]]\"\nborn: 1975\n---\n# P.\nSchreibt Berichte.\n",
            ),
            (
                "people/bob.md",
                "---\ntype: person\n---\n# Bob\nSchreibt nichts.\n",
            ),
        ]);
        let s = WikiSearch::build(&t).expect("index");
        for needle in ["Müller", "Acme", "1975"] {
            let (hits, _) = s
                .search(needle, &Filters::default(), 10, 0)
                .expect("search");
            assert_eq!(
                paths(&hits),
                vec!["people/mueller.md"],
                "the header's own text is not findable by {needle}"
            );
        }
        // …and a field prefix still means that ONE field
        let (hits, _) = s
            .search("title:Müller", &Filters::default(), 10, 0)
            .expect("search");
        assert!(hits.is_empty(), "an alias is not the title");
        let (hits, _) = s
            .search("title:bob", &Filters::default(), 10, 0)
            .expect("search");
        assert_eq!(paths(&hits), vec!["people/bob.md"], "the title prefix still works");
    }

    /// §4.6: the facets the index already writes become a query path, and
    /// an unknown key narrows to nothing rather than to everything.
    #[test]
    fn a_props_filter_narrows_to_a_header_value() {
        let t = tree(&[
            ("a.md", "---\nstatus: draft\n---\n# A\ngemeinsam\n"),
            ("b.md", "---\nstatus: final\n---\n# B\ngemeinsam\n"),
            ("c.md", "---\nworks_at: \"[[Acme]]\"\n---\n# C\ngemeinsam\n"),
        ]);
        let s = WikiSearch::build(&t).expect("index");
        let props = |pairs: &[(&str, &str)]| Filters {
            props: pairs
                .iter()
                .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
                .collect(),
            ..Filters::default()
        };
        let (hits, _) = s
            .search("gemeinsam", &props(&[("status", "draft")]), 10, 0)
            .expect("q");
        assert_eq!(paths(&hits), vec!["a.md"], "exactly the drafts");
        // the value reads as the INVENTORY reports it: link braces stripped
        let (hits, _) = s
            .search("gemeinsam", &props(&[("works_at", "Acme")]), 10, 0)
            .expect("q");
        assert_eq!(paths(&hits), vec!["c.md"]);
        for pairs in [[("nope", "draft")], [("status", "nope")]] {
            let (hits, _) = s.search("gemeinsam", &props(&pairs), 10, 0).expect("q");
            assert!(hits.is_empty(), "{pairs:?} must narrow to nothing");
        }
        // a filter alone is a query - it needs no text
        let (hits, _) = s.search("", &props(&[("status", "final")]), 10, 0).expect("q");
        assert_eq!(paths(&hits), vec!["b.md"]);
    }

    /// `docs_archive/wiki/wiki_search.md` §3: inflection, spelling variants and
    /// compound parts find the page, in German and English.
    #[test]
    fn inflection_variants_and_compound_parts_find_the_page() {
        let t = tree(&[
            (
                "abstimmung.md",
                "# Abstimmung\nJede Abstimmung braucht eine einfache Mehrheit der Mitglieder.\n",
            ),
            ("schluessel.md", "# Schlüssel\nDer Schlüssel hängt neben der Tür im Flur.\n"),
            ("strasse.md", "# Straße\nDie Straße wird jeden Samstag von uns gefegt.\n"),
            ("block.md", "# Blockformat\nSo schreiben wir einen Antrag im festen Aufbau.\n"),
            ("votes.md", "# Votes\nMembers cast their votes on every proposal in the group.\n"),
        ]);
        let s = WikiSearch::build(&t).expect("index");
        for (query, want) in [
            ("abstimmungen", "abstimmung.md"),
            ("schluessel", "schluessel.md"),
            ("strasse", "strasse.md"),
            ("format", "block.md"),
            ("voting", "votes.md"),
        ] {
            let (hits, _) = s.search(query, &Filters::default(), 10, 0).expect("q");
            assert_eq!(paths(&hits).first(), Some(&want), "{query}: {hits:?}");
            assert!(!hits[0].snippet.is_empty() || query == "format", "{query}: no snippet");
        }
    }

    /// Grams widen bare words only: a quoted phrase stays a phrase, and a
    /// negated word excludes no compound that merely contains it.
    #[test]
    fn grams_do_not_widen_phrases_or_negations() {
        let t = tree(&[
            ("a.md", "# A\nDer Apfel ist rot und grün gestreift.\n"),
            ("b.md", "# B\nDas Gras ist grün, die Rose rot.\n"),
            ("c.md", "# Blockformat\nSo schreiben wir einen Garten-Antrag.\n"),
            ("d.md", "# Format\nAuch hier ein Garten.\n"),
        ]);
        let s = WikiSearch::build(&t).expect("index");
        let (hits, _) = s.search("\"rot und grün\"", &Filters::default(), 10, 0).expect("q");
        assert_eq!(paths(&hits), vec!["a.md"], "the phrase, not its last word");
        let (hits, _) = s.search("garten -format", &Filters::default(), 10, 0).expect("q");
        assert_eq!(paths(&hits), vec!["c.md"], "-format excludes the word, not the compound");
        let (hits, _) = s.search("format", &Filters::default(), 10, 0).expect("q");
        assert_eq!(paths(&hits), vec!["d.md", "c.md"], "a bare word still reaches the compound");
    }

    /// The page language comes from prose: a German page that opens with
    /// a code block still gets the German analysis.
    #[test]
    fn a_page_opening_with_code_is_detected_by_its_prose() {
        let code = "```\nfn main() {\n    let value = read_the_config(\"settings.toml\");\n    \
                    println!(\"the value is {value}\");\n}\n```\n"
            .repeat(3);
        let page = format!(
            "# Abstimmung\n{code}\nJede Abstimmung braucht die Mehrheit der anwesenden Mitglieder, \
             sonst wird sie vertagt und beim nächsten Treffen wiederholt.\n"
        );
        let s = WikiSearch::build(&tree(&[("a.md", &page)])).expect("index");
        let (hits, _) = s.search("abstimmungen", &Filters::default(), 10, 0).expect("q");
        assert_eq!(paths(&hits), vec!["a.md"]);
    }

    /// A page size from the wire never sizes tantivy's collector.
    #[test]
    fn a_huge_limit_is_capped_by_the_index() {
        let s = WikiSearch::build(&tree(&[("a.md", "# A\nwort\n")])).expect("index");
        let huge = usize::try_from(u32::MAX).expect("fits");
        let (hits, more) = s.search("wort", &Filters::default(), huge, 0).expect("q");
        assert_eq!(paths(&hits), vec!["a.md"]);
        assert!(!more);
        let (hits, more) = s.search("wort", &Filters::default(), huge, huge).expect("q");
        assert!(hits.is_empty() && !more);
    }

    /// A long English section on a German page is analysed as English.
    #[test]
    fn a_section_is_analysed_in_its_own_language() {
        let de = "Die Gruppe trifft sich jeden Monat und bespricht offene Fragen, \
                  die Kasse und die Termine für den nächsten Monat in aller Ruhe. "
            .repeat(4);
        let en = "Every member casts votes on the open proposals before the deadline, \
                  and the results are written down for everyone who could not attend. "
            .repeat(4);
        let page = format!("# Treffen\n{de}\n## Summary\n{en}\n");
        let s = WikiSearch::build(&tree(&[("a.md", &page)])).expect("index");
        let (hits, _) = s.search("voting", &Filters::default(), 10, 0).expect("q");
        assert_eq!(paths(&hits), vec!["a.md"]);
    }

    /// BM25F weights: a page named after the word outranks a page that
    /// mentions it once.
    #[test]
    fn a_title_match_outranks_a_passing_mention() {
        let t = tree(&[
            (
                "a.md",
                "# Garten\nIm Garten steht ein Kompost neben den Beeten, dazu Wasser und Werkzeug.\n",
            ),
            ("b.md", "# Kompost\nWas hineingehört und wann wir umsetzen.\n"),
        ]);
        let s = WikiSearch::build(&t).expect("index");
        let (hits, _) = s.search("kompost", &Filters::default(), 10, 0).expect("q");
        assert_eq!(paths(&hits), vec!["b.md", "a.md"]);
    }

    /// Equal scores rank by path, on every page of the result.
    #[test]
    fn equal_scores_rank_by_path() {
        let t = tree(&[
            ("c.md", "# X\ngleich\n"),
            ("a.md", "# X\ngleich\n"),
            ("b.md", "# X\ngleich\n"),
        ]);
        let mut s = WikiSearch::build(&t).expect("index");
        // a re-indexed document moves to a later segment
        s.update(&t, &["a.md".to_string()].into_iter().collect()).expect("update");
        let (hits, _) = s.search("gleich", &Filters::default(), 10, 0).expect("q");
        assert_eq!(paths(&hits), vec!["a.md", "b.md", "c.md"]);
        let (hits, more) = s.search("gleich", &Filters::default(), 1, 1).expect("q");
        assert_eq!(paths(&hits), vec!["b.md"]);
        assert!(more);

        // a tie spanning every page edge still pages in path order
        let t: BTreeMap<String, String> = (0..7)
            .rev()
            .map(|i| (format!("d{i}.md"), "# X\ngleich\n".to_string()))
            .collect();
        let mut s = WikiSearch::build(&t).expect("index");
        let moved = ["d0.md", "d1.md", "d2.md"].map(str::to_string).into_iter().collect();
        s.update(&t, &moved).expect("update");
        let mut seen = Vec::new();
        for cursor in [0, 2, 4, 6] {
            let (hits, more) = s.search("gleich", &Filters::default(), 2, cursor).expect("q");
            assert_eq!(more, cursor < 6, "cursor {cursor}");
            seen.extend(hits.into_iter().map(|h| h.path));
        }
        let want: Vec<String> = (0..7).map(|i| format!("d{i}.md")).collect();
        assert_eq!(seen, want);
    }

    /// §2 [verify in B2]: a replaced document stays in the BM25 statistics
    /// until its segment merges, so scores follow the edit history.
    #[test]
    fn a_replaced_document_still_counts_in_the_statistics() {
        let t = tree(&[("a.md", "# A\nwort\n"), ("b.md", "# B\nwort\n")]);
        let mut s = WikiSearch::build(&t).expect("index");
        s.update(&t, &["a.md".to_string()].into_iter().collect()).expect("update");
        let searcher = s.reader.searcher();
        assert_eq!(searcher.num_docs(), 2);
        let df = searcher
            .doc_freq(&Term::from_field_text(s.f.body_l.de, "wort"))
            .expect("doc freq");
        assert_eq!(df, 3, "the deleted copy still counts");
    }

    /// An empty query with no filter is not "everything".
    #[test]
    fn an_empty_query_finds_nothing() {
        let s = WikiSearch::build(&tree(&[("a.md", "# A\ntext\n")])).expect("index");
        assert!(s.search("  ", &Filters::default(), 10, 0).expect("q").0.is_empty());
    }
}
