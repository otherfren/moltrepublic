// SPDX-License-Identifier: GPL-3.0-or-later
//! Two versions side by side: line by line, reading only.

use similar::{ChangeTag, TextDiff};

use super::{hides, plain};

/// The most rows of one comparison, and characters of one row.
const ROWS: usize = 300;
const ROW_CHARS: usize = 600;
/// Unchanged lines around a change.
const CONTEXT: usize = 3;
/// Past this `similar` settles for a coarser result.
const DEADLINE_MS: u64 = 50;

/// One line of a comparison.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Line {
    pub(crate) text: String,
    /// 0 the same · 1 only in the second · 2 only in the first · 3 a gap.
    pub(crate) tone: i32,
}

/// What two texts have apart.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Compared {
    pub(crate) lines: Vec<Line>,
    pub(crate) same: bool,
    /// Not all of it is shown.
    pub(crate) cut: bool,
    /// One of them holds characters not shown.
    pub(crate) hidden: bool,
}

pub(crate) fn compare(a: &str, b: &str) -> Compared {
    let mut out = Compared { same: a == b, hidden: hides(a) || hides(b), ..Compared::default() };
    if out.same {
        return out;
    }
    let deadline = std::time::Instant::now() + std::time::Duration::from_millis(DEADLINE_MS);
    let diff = TextDiff::configure().deadline(deadline).diff_lines(a, b);
    for (n, group) in diff.grouped_ops(CONTEXT).iter().enumerate() {
        if n > 0 {
            out.lines.push(Line { text: "⋯".to_string(), tone: 3 });
        }
        for change in group.iter().flat_map(|op| diff.iter_changes(op)) {
            if out.lines.len() >= ROWS {
                out.cut = true;
                return out;
            }
            let (sign, tone) = match change.tag() {
                ChangeTag::Equal => (' ', 0),
                ChangeTag::Insert => ('+', 1),
                ChangeTag::Delete => ('-', 2),
            };
            let shown = plain(change.value().trim_end_matches(['\r', '\n']));
            let mut text: String = shown.chars().take(ROW_CHARS).collect();
            if text.len() < shown.len() {
                (out.cut, text) = (true, format!("{text}…"));
            }
            out.lines.push(Line { text: format!("{sign} {text}"), tone });
        }
    }
    out
}

/// JSON with a line per entry. It moves blanks only: a number or an order
/// written another way stays a difference.
pub(crate) fn laid_out(json: &str) -> String {
    let (mut out, mut depth) = (String::with_capacity(json.len() * 2), 0_usize);
    let (mut quoted, mut escaped) = (false, false);
    let new_line = |out: &mut String, depth: usize| {
        out.push('\n');
        // deep nesting must not multiply the size
        out.extend(std::iter::repeat("  ").take(depth.min(20)));
    };
    for c in json.chars() {
        if quoted {
            out.push(c);
            (quoted, escaped) = (escaped || c != '"', !escaped && c == '\\');
            continue;
        }
        match c {
            ' ' | '\t' | '\r' | '\n' => {}
            '{' | '[' => {
                out.push(c);
                depth += 1;
                new_line(&mut out, depth);
            }
            '}' | ']' => {
                depth = depth.saturating_sub(1);
                new_line(&mut out, depth);
                out.push(c);
            }
            ',' => {
                out.push(c);
                new_line(&mut out, depth);
            }
            ':' => out.push_str(": "),
            _ => {
                quoted = c == '"';
                out.push(c);
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tones(c: &Compared) -> Vec<i32> {
        c.lines.iter().map(|l| l.tone).collect()
    }

    #[test]
    fn a_changed_line_reads_as_removed_and_added() {
        let c = compare("one\ntwo\nthree\n", "one\n2\nthree\n");
        assert_eq!(c.lines.iter().map(|l| l.text.as_str()).collect::<Vec<_>>(), ["  one", "- two", "+ 2", "  three"]);
        assert_eq!((tones(&c), c.same, c.cut), (vec![0, 2, 1, 0], false, false));
        assert!(compare("a", "a").same && compare("a", "a").lines.is_empty());
    }

    /// Two texts that look alike and are not.
    #[test]
    fn a_difference_in_hidden_characters_is_one() {
        let c = compare("pay bob", "pay\u{200b} bob");
        assert!(c.hidden && !c.same);
        assert_eq!(tones(&c), [2, 1]);
        assert!(c.lines.iter().all(|l| !l.text.contains('\u{200b}')));
    }

    #[test]
    fn a_long_comparison_is_cut_and_says_so() {
        let many = |c: char| (0..5_000).map(|n| format!("{c}{n}\n")).collect::<String>();
        let c = compare(&many('a'), &many('b'));
        assert!(c.cut && c.lines.len() <= ROWS + 1, "{}", c.lines.len());
        let wide = compare(&"x".repeat(60_000), "y");
        assert!(wide.cut && wide.lines[0].text.chars().count() < ROW_CHARS + 5);
        // far apart: the gap is marked
        let mut b: Vec<String> = (0..100).map(|n| n.to_string()).collect();
        let a = b.join("\n");
        (b[2], b[90]) = ("x".into(), "y".into());
        assert_eq!(tones(&compare(&a, &b.join("\n"))).iter().filter(|t| **t == 3).count(), 1);
    }

    #[test]
    fn json_keeps_every_difference() {
        assert_eq!(laid_out(r#"{"a":[1,2],"b":"x, {y} \" :"}"#), "{\n  \"a\": [\n    1,\n    2\n  ],\n  \"b\": \"x, {y} \\\" :\"\n}");
        let differ = |a: &str, b: &str| !compare(&laid_out(a), &laid_out(b)).same;
        assert!(differ("[1]", "[1.0]") && differ(r#"{"a":1,"b":2}"#, r#"{"b":2,"a":1}"#));
        assert!(!differ("[1,2]", "[ 1,\n2 ]"), "blanks are none");
        assert!(laid_out(&"[".repeat(65_536)).len() < 4_000_000);
    }
}
