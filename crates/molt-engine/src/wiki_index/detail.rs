// SPDX-License-Identifier: GPL-3.0-or-later

//! Where and why a document matched (`docs_archive/wiki/wiki_search.md` §7):
//! the best header section, the matched terms per field and snippets with
//! the match offsets. Recomputed per hit from the document, never stored.

use std::collections::{BTreeMap, BTreeSet};
use std::ops::Range;

use tantivy::query_grammar::{self, Occur as UOccur, UserInputAst, UserInputLeaf};
use tantivy::tokenizer::TokenStream;

use super::analysis::{self, Lang};
use super::{front_matter, graph};

/// The longest snippet, in bytes (so also in chars).
pub(crate) const SNIPPET_BYTES: usize = 300;
const SNIPPETS_PER_HIT: usize = 3;
/// How much text a snippet keeps before its first match.
const LEAD_BYTES: usize = 80;

/// The query's analysed terms, per analysis.
#[derive(Debug, Default)]
pub(crate) struct Terms {
    de: BTreeSet<String>,
    en: BTreeSet<String>,
}

impl Terms {
    /// Every word the query asks for (a negated one is not a reason to match).
    pub(crate) fn of(query: &str) -> Terms {
        let mut words = Vec::new();
        if let Ok(ast) = query_grammar::parse_query(query) {
            literals(&ast, false, &mut words);
        }
        let mut t = Terms::default();
        for w in &words {
            t.de.extend(tokens(Lang::De, w).into_iter().map(|(s, _)| s));
            t.en.extend(tokens(Lang::En, w).into_iter().map(|(s, _)| s));
        }
        t
    }

    fn set(&self, lang: Lang) -> &BTreeSet<String> {
        match lang {
            Lang::De => &self.de,
            Lang::En => &self.en,
        }
    }
}

fn literals(ast: &UserInputAst, negated: bool, out: &mut Vec<String>) {
    match ast {
        UserInputAst::Clause(parts) => {
            for (occur, sub) in parts {
                literals(sub, negated || *occur == Some(UOccur::MustNot), out);
            }
        }
        UserInputAst::Boost(sub, _) => literals(sub, negated, out),
        UserInputAst::Leaf(leaf) => {
            if let UserInputLeaf::Literal(l) = &**leaf {
                if !negated && !l.phrase.is_empty() {
                    out.push(l.phrase.clone());
                }
            }
        }
    }
}

fn tokens(lang: Lang, text: &str) -> Vec<(String, Range<usize>)> {
    let mut a = analysis::analyzer(lang);
    let mut s = a.token_stream(text);
    let mut out = Vec::new();
    while s.advance() {
        let t = s.token();
        out.push((t.text.clone(), t.offset_from..t.offset_to));
    }
    out
}

/// The language code a reply names.
pub(crate) fn code(lang: Lang) -> &'static str {
    match lang {
        Lang::De => "de",
        Lang::En => "en",
    }
}

/// One snippet: its text and the matches in it, relative to the text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Snippet {
    pub(crate) text: String,
    pub(crate) offsets: Vec<Range<usize>>,
}

/// A hit's detail.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Detail {
    /// The best section's heading path, outermost first.
    pub(crate) heading: Vec<String>,
    /// Its byte range in the whole document (front matter included).
    pub(crate) bytes: Range<usize>,
    /// The page's language, when it could be told.
    pub(crate) lang: Option<Lang>,
    /// Matched terms by `<field>_<lang>`.
    pub(crate) why: BTreeMap<String, Vec<String>>,
    /// From the best section.
    pub(crate) snippets: Vec<Snippet>,
}

/// The richest section so far: match count, heading path, range, matches.
type Best = (usize, Vec<String>, Range<usize>, Vec<Range<usize>>);

/// Where `content` matches `terms`; `only` narrows to one analysis.
pub(crate) fn detail(content: &str, terms: &Terms, only: Option<Lang>) -> Detail {
    let props = front_matter::properties(content).0.unwrap_or_default();
    let (_, body) = front_matter::split(content);
    let base = content.len() - body.len();
    let strings = |key: &str| props.get(key).map(graph::scalar_strings).unwrap_or_default();
    let mut rest = Vec::new();
    for (key, value) in &props {
        if key != "aliases" && key != "tags" {
            rest.extend(graph::scalar_strings(value));
        }
    }
    let title = front_matter::title_of(&props, content).unwrap_or_default();
    let (headings, _) = analysis::outline(body);
    let page = analysis::detect_markdown(&title, body);
    let langs = |lang: Option<Lang>| -> Vec<Lang> {
        [Lang::De, Lang::En]
            .into_iter()
            .filter(|l| lang.map_or(true, |x| x == *l) && only.map_or(true, |o| o == *l))
            .collect()
    };
    let matches = |lang: Option<Lang>, text: &str| -> Vec<(Lang, String, Range<usize>)> {
        let mut out = Vec::new();
        for l in langs(lang) {
            for (t, r) in tokens(l, text) {
                if terms.set(l).contains(&t) {
                    out.push((l, t, r));
                }
            }
        }
        out
    };
    let mut why: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let mut note = |field: &str, found: &[(Lang, String, Range<usize>)]| {
        for (l, t, _) in found {
            why.entry(format!("{field}_{}", code(*l))).or_default().insert(t.clone());
        }
    };
    note("title", &matches(page, &title));
    note("alias", &matches(page, &strings("aliases").join("\n")));
    note("tags", &matches(page, &strings("tags").join("\n")));
    note("header", &matches(page, &rest.join("\n")));
    note("headings", &matches(page, &headings.join("\n")));
    let mut best: Option<Best> = None;
    for (path, range) in analysis::sections(body) {
        let text = &body[range.clone()];
        let own = if text.len() >= analysis::SECTION_DETECT_BYTES {
            analysis::detect_markdown("", text)
        } else {
            None
        };
        let found = matches(own.or(page), text);
        note("body", &found);
        let mut at: Vec<Range<usize>> = found.into_iter().map(|(_, _, r)| r).collect();
        at.sort_by_key(|r| (r.start, r.end));
        at.dedup();
        if best.as_ref().map_or(true, |b| at.len() > b.0) {
            best = Some((at.len(), path, range, at));
        }
    }
    let (heading, range, at) = match best {
        Some((_, path, range, at)) => (path, range, at),
        None => (Vec::new(), 0..body.len(), Vec::new()),
    };
    Detail {
        heading,
        bytes: base + range.start..base + range.end,
        lang: page,
        why: why.into_iter().map(|(k, v)| (k, v.into_iter().collect())).collect(),
        snippets: snippets(&body[range], &at),
    }
}

fn floor(text: &str, mut i: usize) -> usize {
    i = i.min(text.len());
    while !text.is_char_boundary(i) {
        i -= 1;
    }
    i
}

/// Up to three windows of at most [`SNIPPET_BYTES`] around the matches.
fn snippets(text: &str, at: &[Range<usize>]) -> Vec<Snippet> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < at.len() && out.len() < SNIPPETS_PER_HIT {
        let start = floor(text, at[i].start.saturating_sub(LEAD_BYTES));
        let end = floor(text, start + SNIPPET_BYTES);
        let mut offsets = Vec::new();
        while i < at.len() && at[i].end <= end {
            offsets.push(at[i].start - start..at[i].end - start);
            i += 1;
        }
        if offsets.is_empty() {
            // a match longer than the window: skip it rather than loop
            i += 1;
            continue;
        }
        out.push(Snippet { text: text[start..end].to_string(), offsets });
    }
    out
}

/// One read: the text, where it sits and whether the cap cut it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Read {
    pub(crate) heading: Vec<String>,
    pub(crate) bytes: Range<usize>,
    pub(crate) text: String,
    pub(crate) truncated: bool,
}

/// A section by heading path (its tail suffices), a byte range, or the
/// whole document, cut at `cap` bytes.
pub(crate) fn read(content: &str, heading: &[String], bytes: Option<[u64; 2]>, cap: usize) -> Result<Read, String> {
    let (path, range) = if !heading.is_empty() {
        let (_, body) = front_matter::split(content);
        let base = content.len() - body.len();
        let (path, r) = analysis::spans(body)
            .into_iter()
            .find(|(p, _)| p.ends_with(heading))
            .ok_or_else(|| format!("no such heading: {}", heading.join(" > ")))?;
        (path, base + r.start..base + r.end)
    } else if let Some([a, b]) = bytes {
        let at = |x: u64| floor(content, usize::try_from(x).unwrap_or(usize::MAX));
        let (a, b) = (at(a), at(b));
        if a > b {
            return Err("bytes: start after end".to_string());
        }
        (Vec::new(), a..b)
    } else {
        (Vec::new(), 0..content.len())
    };
    let end = floor(content, range.start.saturating_add(cap)).min(range.end);
    Ok(Read {
        heading: path,
        bytes: range.start..end,
        text: content[range.start..end].to_string(),
        truncated: end < range.end,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const DOC: &str = "---\ntags: [eins]\n---\n# A\nintro\n## One\nzwei eins drei\n## Two\nvier\n";

    #[test]
    fn the_best_section_is_where_the_matches_are() {
        let d = detail(DOC, &Terms::of("eins"), None);
        assert_eq!(d.heading, vec!["A".to_string(), "One".to_string()]);
        assert_eq!(&DOC[d.bytes.clone()], "## One\nzwei eins drei\n");
        let s = &d.snippets[0];
        assert_eq!(&s.text[s.offsets[0].clone()], "eins");
        assert!(d.why.keys().any(|k| k.starts_with("tags_")), "{:?}", d.why);
        assert!(d.why.keys().any(|k| k.starts_with("body_")), "{:?}", d.why);
    }

    #[test]
    fn a_negated_word_is_no_reason() {
        let d = detail(DOC, &Terms::of("vier -eins"), None);
        assert_eq!(d.heading, vec!["A".to_string(), "Two".to_string()]);
        assert!(!d.why.keys().any(|k| k.starts_with("tags_")), "{:?}", d.why);
    }

    #[test]
    fn a_snippet_stays_within_its_cap() {
        let text = format!("{} eins {}", "x ".repeat(400), "y ".repeat(400));
        let at: Vec<Range<usize>> = text.match_indices("eins").map(|(i, m)| i..i + m.len()).collect();
        let s = snippets(&text, &at);
        assert_eq!(s.len(), 1);
        assert!(s[0].text.len() <= SNIPPET_BYTES);
        assert_eq!(&s[0].text[s[0].offsets[0].clone()], "eins");
    }
}
