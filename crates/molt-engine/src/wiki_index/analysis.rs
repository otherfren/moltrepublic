// SPDX-License-Identifier: GPL-3.0-or-later

//! Text analysis for the wiki index (`docs_archive/wiki/wiki_search.md` §3): a German
//! and an English analyzer, per-section language detection, and character
//! n-grams for the short fields.

use std::ops::Range;
use std::sync::LazyLock;

use pulldown_cmark::{Event, Options, Parser, Tag, TagEnd};
use tantivy::tokenizer::{
    Language, LowerCaser, RemoveLongFilter, SimpleTokenizer, Stemmer, StopWordFilter,
    TextAnalyzer, Token, TokenFilter, TokenStream, Tokenizer,
};
use tantivy::Index;
use whatlang::{Detector, Lang as WLang};

pub(crate) const DE: &str = "molt_de";
pub(crate) const EN: &str = "molt_en";
pub(crate) const GRAM: &str = "molt_gram";

const MAX_TOKEN: usize = 40;
/// Shorter text is not detected: trigram statistics need some letters.
const MIN_DETECT_CHARS: usize = 40;
/// A shorter section takes its page's language: detection is most of the
/// build's cost.
pub(crate) const SECTION_DETECT_BYTES: usize = 400;
const DETECT_SAMPLE: usize = 240;
const GRAM_MIN_WORD: usize = 4;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Lang {
    De,
    En,
}

fn build(lang: Lang) -> tantivy::Result<TextAnalyzer> {
    let stop = |l: Language| {
        StopWordFilter::new(l)
            .ok_or_else(|| tantivy::TantivyError::InvalidArgument(format!("stopwords={l:?}")))
    };
    Ok(match lang {
        Lang::De => TextAnalyzer::builder(SimpleTokenizer::default())
            .filter(RemoveLongFilter::limit(MAX_TOKEN))
            .filter(LowerCaser)
            .filter(GermanVariants)
            .filter(stop(Language::German)?)
            .filter(Stemmer::new(Language::German))
            .build(),
        Lang::En => TextAnalyzer::builder(SimpleTokenizer::default())
            .filter(RemoveLongFilter::limit(MAX_TOKEN))
            .filter(LowerCaser)
            .filter(stop(Language::English)?)
            .filter(Stemmer::new(Language::English))
            .build(),
    })
}

pub(crate) fn register(index: &Index) -> tantivy::Result<()> {
    index.tokenizers().register(DE, build(Lang::De)?);
    index.tokenizers().register(EN, build(Lang::En)?);
    index.tokenizers().register(GRAM, GramTokenizer::default());
    Ok(())
}

/// The analyzer the index runs for `lang`; without its stop words only if
/// tantivy lost the list (it ships both).
pub(crate) fn analyzer(lang: Lang) -> TextAnalyzer {
    build(lang).unwrap_or_else(|_| {
        TextAnalyzer::builder(SimpleTokenizer::default())
            .filter(RemoveLongFilter::limit(MAX_TOKEN))
            .filter(LowerCaser)
            .build()
    })
}

/// The language of markdown, told from its prose: `lead` (a title) and
/// the text outside code, tables, HTML and bare URLs.
pub(crate) fn detect_markdown(lead: &str, markdown: &str) -> Option<Lang> {
    detect(&prose(lead, markdown))
}

fn prose(lead: &str, markdown: &str) -> String {
    let mut out = lead.trim().to_string();
    let mut skip = 0usize;
    for event in Parser::new_ext(markdown, Options::ENABLE_TABLES) {
        if out.len() >= DETECT_SAMPLE {
            break;
        }
        match event {
            Event::Start(Tag::CodeBlock(_) | Tag::Table(_) | Tag::HtmlBlock) => skip += 1,
            Event::End(TagEnd::CodeBlock | TagEnd::Table | TagEnd::HtmlBlock) => {
                skip = skip.saturating_sub(1);
            }
            Event::Text(t) if skip == 0 => {
                let words: Vec<&str> = t
                    .split_whitespace()
                    .filter(|w| !w.contains("://") && !w.starts_with("www."))
                    .collect();
                if !words.is_empty() {
                    out.push(' ');
                    out.push_str(&words.join(" "));
                }
            }
            _ => {}
        }
    }
    out
}

/// The language of `text`, `None` when it is too short to tell.
pub(crate) fn detect(text: &str) -> Option<Lang> {
    // a sample decides as well as the whole and bounds the build
    let mut end = text.len().min(DETECT_SAMPLE);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    let text = &text[..end];
    if text.chars().filter(|c| c.is_alphabetic()).count() < MIN_DETECT_CHARS {
        return None;
    }
    static DETECTOR: LazyLock<Detector> =
        LazyLock::new(|| Detector::with_allowlist(vec![WLang::Deu, WLang::Eng]));
    let info = DETECTOR.detect(text)?;
    match info.lang() {
        WLang::Deu => Some(Lang::De),
        WLang::Eng => Some(Lang::En),
        _ => None,
    }
}

/// A body's headings in order: level, text and byte start.
fn heads(body: &str) -> Vec<(u8, String, usize)> {
    let mut out = Vec::new();
    let mut current: Option<(u8, String, usize)> = None;
    for (event, range) in Parser::new(body).into_offset_iter() {
        match event {
            Event::Start(Tag::Heading { level, .. }) => {
                use pulldown_cmark::HeadingLevel as H;
                let level = match level {
                    H::H1 => 1,
                    H::H2 => 2,
                    H::H3 => 3,
                    H::H4 => 4,
                    H::H5 => 5,
                    H::H6 => 6,
                };
                current = Some((level, String::new(), range.start));
            }
            Event::End(TagEnd::Heading(_)) => {
                if let Some((level, h, start)) = current.take() {
                    out.push((level, h.trim().to_string(), start));
                }
            }
            Event::Text(t) | Event::Code(t) => {
                if let Some((_, h, _)) = current.as_mut() {
                    h.push_str(&t);
                }
            }
            _ => {}
        }
    }
    out
}

/// A body's headings and its sections: each section starts at a heading
/// (the first one at 0) and runs to the next.
pub(crate) fn outline(body: &str) -> (Vec<String>, Vec<Range<usize>>) {
    let heads = heads(body);
    let headings = heads.iter().filter(|h| !h.1.is_empty()).map(|h| h.1.clone()).collect();
    let mut starts = vec![0];
    starts.extend(heads.iter().map(|h| h.2).filter(|s| *s > 0));
    let mut sections = Vec::with_capacity(starts.len());
    for (i, s) in starts.iter().enumerate() {
        let end = starts.get(i + 1).copied().unwrap_or(body.len());
        if end > *s {
            sections.push(*s..end);
        }
    }
    (headings, sections)
}

/// The heading path (outermost first) of every heading.
fn paths(heads: &[(u8, String, usize)]) -> Vec<Vec<String>> {
    let mut stack: Vec<(u8, String)> = Vec::new();
    heads
        .iter()
        .map(|(level, text, _)| {
            while stack.last().is_some_and(|(l, _)| l >= level) {
                stack.pop();
            }
            stack.push((*level, text.clone()));
            stack.iter().map(|(_, t)| t.clone()).collect()
        })
        .collect()
}

/// [`outline`]'s sections, each with its heading path; text before the
/// first heading has an empty path.
pub(crate) fn sections(body: &str) -> Vec<(Vec<String>, Range<usize>)> {
    let heads = heads(body);
    let paths = paths(&heads);
    // both run in document order: one walk pairs them
    let mut at = heads.iter().zip(paths).peekable();
    outline(body)
        .1
        .into_iter()
        .map(|r| {
            while at.next_if(|(h, _)| h.2 < r.start).is_some() {}
            let path = at.next_if(|(h, _)| h.2 == r.start).map(|(_, p)| p).unwrap_or_default();
            (path, r)
        })
        .collect()
}

/// Every heading's whole section, its subsections included: to the next
/// heading of the same or a higher level.
pub(crate) fn spans(body: &str) -> Vec<(Vec<String>, Range<usize>)> {
    let heads = heads(body);
    let paths = paths(&heads);
    heads
        .iter()
        .enumerate()
        .map(|(i, (level, _, start))| {
            let end = heads[i + 1..].iter().find(|h| h.0 <= *level).map_or(body.len(), |h| h.2);
            (paths[i].clone(), *start..end)
        })
        .collect()
}

/// Snowball's `german2` prelude: `ae`/`oe`/`ue` read as the umlaut (not
/// after `q`), so `schluessel` and `Schlüssel` stem alike.
#[derive(Clone)]
struct GermanVariants;

impl TokenFilter for GermanVariants {
    type Tokenizer<T: Tokenizer> = GermanVariantsFilter<T>;

    fn transform<T: Tokenizer>(self, tokenizer: T) -> GermanVariantsFilter<T> {
        GermanVariantsFilter { inner: tokenizer }
    }
}

#[derive(Clone)]
struct GermanVariantsFilter<T> {
    inner: T,
}

impl<T: Tokenizer> Tokenizer for GermanVariantsFilter<T> {
    type TokenStream<'a> = GermanVariantsStream<T::TokenStream<'a>>;

    fn token_stream<'a>(&'a mut self, text: &'a str) -> Self::TokenStream<'a> {
        GermanVariantsStream {
            tail: self.inner.token_stream(text),
        }
    }
}

struct GermanVariantsStream<T> {
    tail: T,
}

impl<T: TokenStream> TokenStream for GermanVariantsStream<T> {
    fn advance(&mut self) -> bool {
        if !self.tail.advance() {
            return false;
        }
        let text = &mut self.tail.token_mut().text;
        if text.contains("ae") || text.contains("oe") || text.contains("ue") {
            *text = fold_variants(text);
        }
        true
    }

    fn token(&self) -> &Token {
        self.tail.token()
    }

    fn token_mut(&mut self) -> &mut Token {
        self.tail.token_mut()
    }
}

fn fold_variants(word: &str) -> String {
    let mut out = String::with_capacity(word.len());
    let mut prev: Option<char> = None;
    let mut chars = word.chars().peekable();
    while let Some(c) = chars.next() {
        let umlaut = match (c, chars.peek()) {
            ('a', Some('e')) => Some('ä'),
            ('o', Some('e')) => Some('ö'),
            ('u', Some('e')) if prev != Some('q') => Some('ü'),
            _ => None,
        };
        match umlaut {
            Some(u) => {
                chars.next();
                out.push(u);
                prev = Some(u);
            }
            None => {
                out.push(c);
                prev = Some(c);
            }
        }
    }
    out
}

/// Character 3- and 4-grams of every word of at least four letters, all at
/// the word's position: a query word's grams then form a phrase that only
/// a word containing them matches, so `format` finds `Blockformat`.
#[derive(Clone)]
pub(crate) struct GramTokenizer {
    words: TextAnalyzer,
    tokens: Vec<Token>,
}

impl Default for GramTokenizer {
    fn default() -> Self {
        GramTokenizer {
            words: TextAnalyzer::builder(SimpleTokenizer::default())
                .filter(RemoveLongFilter::limit(MAX_TOKEN))
                .filter(LowerCaser)
                .build(),
            tokens: Vec::new(),
        }
    }
}

pub(crate) struct GramStream<'a> {
    tokens: &'a mut Vec<Token>,
    at: usize,
}

impl Tokenizer for GramTokenizer {
    type TokenStream<'a> = GramStream<'a>;

    fn token_stream<'a>(&'a mut self, text: &'a str) -> GramStream<'a> {
        self.tokens.clear();
        let mut stream = self.words.token_stream(text);
        while stream.advance() {
            let w = stream.token();
            let folded: Vec<char> = fold_plain(&w.text).chars().collect();
            if folded.len() < GRAM_MIN_WORD {
                continue;
            }
            for n in [3usize, 4] {
                for win in folded.windows(n) {
                    self.tokens.push(Token {
                        offset_from: w.offset_from,
                        offset_to: w.offset_to,
                        position: w.position,
                        text: win.iter().collect(),
                        position_length: 1,
                    });
                }
            }
        }
        GramStream {
            tokens: &mut self.tokens,
            at: 0,
        }
    }
}

impl TokenStream for GramStream<'_> {
    fn advance(&mut self) -> bool {
        if self.at < self.tokens.len() {
            self.at += 1;
            true
        } else {
            false
        }
    }

    fn token(&self) -> &Token {
        &self.tokens[self.at - 1]
    }

    fn token_mut(&mut self) -> &mut Token {
        &mut self.tokens[self.at - 1]
    }
}

/// Umlauts to their base letter, `ß` to `ss`: the gram field is
/// language-neutral.
fn fold_plain(word: &str) -> String {
    let mut out = String::with_capacity(word.len());
    for c in word.chars() {
        match c {
            'ä' => out.push('a'),
            'ö' => out.push('o'),
            'ü' => out.push('u'),
            'ß' => out.push_str("ss"),
            _ => out.push(c),
        }
    }
    fold_variants_plain(&out)
}

/// `ae`/`oe`/`ue` to the base letter, as [`fold_variants`] does to the umlaut.
fn fold_variants_plain(word: &str) -> String {
    fold_variants(word)
        .chars()
        .map(|c| match c {
            'ä' => 'a',
            'ö' => 'o',
            'ü' => 'u',
            _ => c,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tokens(name: &str, text: &str) -> Vec<String> {
        let index = Index::create_in_ram(tantivy::schema::Schema::builder().build());
        register(&index).expect("register");
        let mut a = index.tokenizers().get(name).expect("registered");
        let mut s = a.token_stream(text);
        let mut out = Vec::new();
        while s.advance() {
            out.push(s.token().text.clone());
        }
        out
    }

    #[test]
    fn german_folds_spelling_variants_and_inflection_together() {
        for (a, b) in [
            ("Schlüssel", "schluessel"),
            ("Straße", "strasse"),
            ("Abstimmung", "Abstimmungen"),
            ("Müller", "Mueller"),
        ] {
            assert_eq!(tokens(DE, a), tokens(DE, b), "{a} / {b}");
        }
        assert_eq!(tokens(DE, "Quelle"), tokens(DE, "quelle"));
        assert_eq!(tokens(DE, "und die Abstimmung"), tokens(DE, "Abstimmung"), "stop words go");
        assert_eq!(
            tokens(DE, "fuer ueber Abstimmung"),
            tokens(DE, "Abstimmung"),
            "a spelled-out umlaut stop word goes too"
        );
    }

    #[test]
    fn english_stems_inflection_together() {
        assert_eq!(tokens(EN, "voting"), tokens(EN, "votes"));
        assert_eq!(tokens(EN, "meetings"), tokens(EN, "meeting"));
        assert_eq!(tokens(EN, "the vote of the group"), tokens(EN, "vote group"), "stop words go");
    }

    #[test]
    fn grams_cover_words_of_four_letters_or_more() {
        let g = tokens(GRAM, "Das Blockformat");
        assert!(g.contains(&"form".to_string()) && g.contains(&"mat".to_string()));
        assert!(!g.iter().any(|t| t == "das"), "short words give none");
        assert!(tokens(GRAM, "Straße").contains(&"asse".to_string()));
    }

    #[test]
    fn detection_tells_german_from_english_and_declines_short_text() {
        assert_eq!(
            detect("Die Mitgliederversammlung stimmt einmal im Jahr über den Haushalt ab."),
            Some(Lang::De)
        );
        assert_eq!(
            detect("The members vote once a year on the budget and the treasury report."),
            Some(Lang::En)
        );
        assert_eq!(detect("Kurz."), None);
    }

    #[test]
    fn sections_of_a_page_full_of_headings_come_in_linear_time() {
        let body = "# a\n".repeat(100_000);
        let t = std::time::Instant::now();
        let got = sections(&body);
        assert_eq!(got.len(), 100_000);
        assert_eq!(got[99_999], (vec!["a".to_string()], 399_996..400_000));
        assert!(t.elapsed() < std::time::Duration::from_secs(10), "{:?}", t.elapsed());
    }

    #[test]
    fn the_outline_splits_at_headings() {
        let body = "# A\nintro\n## B\nmore\n";
        let (h, s) = outline(body);
        assert_eq!(h, vec!["A".to_string(), "B".to_string()]);
        assert_eq!(s.len(), 2);
        assert!(body[s[1].clone()].starts_with("## B"));
    }
}
