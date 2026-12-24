// SPDX-License-Identifier: GPL-3.0-or-later

//! The MCP log (`docs_archive/wiki/wiki_search.md` §11): the tool calls that
//! reached this node, in memory only. The MCP layer records an entry it has
//! already redacted; this side only bounds it.

use std::collections::VecDeque;

use molt_core::{McpGroup, McpLogEntry};

/// Seat-key lines kept.
pub const SEAT_LINES: usize = 100;
/// Lines of the checker's key kept.
pub const CHECKER_LINES: usize = 100;
/// Read-only-key lines kept.
pub const READ_LINES: usize = 1000;
/// The longest answer, and the longest arguments, kept per line.
pub const ANSWER_CAP: usize = 64 * 1024;
/// All kept arguments and answers together.
pub const BODIES_TOTAL: usize = 16 * 1024 * 1024;
/// The longest tool name kept, in characters.
pub const TOOL_CHARS: usize = 64;
/// The longest short form kept, in characters.
pub const SHORT_CHARS: usize = 120;

/// One ring per key group, so seat traffic cannot push the read-only
/// lines out.
#[derive(Debug, Default)]
pub struct McpLog {
    seq: u64,
    read: VecDeque<McpLogEntry>,
    seat: VecDeque<McpLogEntry>,
    checker: VecDeque<McpLogEntry>,
    kept: usize,
}

fn body_len(e: &McpLogEntry) -> usize {
    e.args.len() + e.answer.as_ref().map_or(0, String::len)
}

/// Cut `text` past `cap` bytes on a character boundary, with a visible mark.
fn cut(text: &mut String, cap: usize) -> bool {
    if text.len() <= cap {
        return false;
    }
    let mut end = cap;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    let rest = text.len() - end;
    text.truncate(end);
    text.push_str(&format!("\n[cut: {rest} more bytes]"));
    true
}

fn chars(text: &mut String, max: usize) {
    if let Some((at, _)) = text.char_indices().nth(max) {
        text.truncate(at);
        text.push('…');
    }
}

/// What one read returns.
#[derive(Debug, Default)]
pub struct Read {
    /// Newest first.
    pub entries: Vec<McpLogEntry>,
    /// Lines at or before `since` whose bodies are gone.
    pub dropped: Vec<u64>,
    /// The oldest line the read group keeps (0 = none).
    pub oldest_read: u64,
    /// The oldest line the seat group keeps (0 = none).
    pub oldest_seat: u64,
    /// The oldest line the checker's group keeps (0 = none).
    pub oldest_checker: u64,
}

impl McpLog {
    /// Append one line; its `seq` is assigned here.
    pub fn record(&mut self, mut e: McpLogEntry) {
        self.seq += 1;
        e.seq = self.seq;
        chars(&mut e.tool, TOOL_CHARS);
        chars(&mut e.short, SHORT_CHARS);
        let args_cut = cut(&mut e.args, ANSWER_CAP);
        let answer_cut = e.answer.as_mut().is_some_and(|a| cut(a, ANSWER_CAP));
        e.cut = e.cut || args_cut || answer_cut;
        self.kept += body_len(&e);
        let (ring, cap) = match e.group {
            McpGroup::Read => (&mut self.read, READ_LINES),
            McpGroup::Seat => (&mut self.seat, SEAT_LINES),
            McpGroup::Checker => (&mut self.checker, CHECKER_LINES),
        };
        ring.push_back(e);
        if ring.len() > cap {
            if let Some(old) = ring.pop_front() {
                self.kept -= body_len(&old);
            }
        }
        while self.kept > BODIES_TOTAL {
            let oldest = self
                .read
                .iter_mut()
                .chain(self.seat.iter_mut())
                .chain(self.checker.iter_mut())
                .filter(|e| body_len(e) > 0)
                .min_by_key(|e| e.seq);
            let Some(e) = oldest else { break };
            self.kept -= body_len(e);
            e.answer = None;
            e.args.clear();
        }
    }

    /// Newest first, narrowed to a group, a tool and the lines after
    /// `since` and before `before` (0 = open), at most `limit` lines.
    pub fn read(&self, group: Option<McpGroup>, tool: Option<&str>, since: u64, before: u64, limit: usize) -> Read {
        let wanted = |e: &&McpLogEntry| group.map_or(true, |g| e.group == g) && tool.map_or(true, |t| e.tool == t);
        let mut out: Vec<&McpLogEntry> = self
            .read
            .iter()
            .chain(self.seat.iter())
            .chain(self.checker.iter())
            .filter(wanted)
            .filter(|e| e.seq > since && (before == 0 || e.seq < before))
            .collect();
        out.sort_by_key(|e| std::cmp::Reverse(e.seq));
        let dropped = if since == 0 {
            Vec::new()
        } else {
            self.read
                .iter()
                .chain(self.seat.iter())
                .chain(self.checker.iter())
                .filter(wanted)
                .filter(|e| e.seq <= since && e.answer.is_none() && e.args.is_empty())
                .map(|e| e.seq)
                .collect()
        };
        Read {
            entries: out.into_iter().take(limit).cloned().collect(),
            dropped,
            oldest_read: self.read.front().map_or(0, |e| e.seq),
            oldest_seat: self.seat.front().map_or(0, |e| e.seq),
            oldest_checker: self.checker.front().map_or(0, |e| e.seq),
        }
    }

    /// Newest first, narrowed to a group and a tool, at most `limit` lines.
    pub fn entries(&self, group: Option<McpGroup>, tool: Option<&str>, limit: usize) -> Vec<McpLogEntry> {
        self.read(group, tool, 0, 0, limit).entries
    }

    /// Bytes of all kept arguments and answers.
    pub fn kept_bytes(&self) -> usize {
        self.kept
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use molt_core::McpOutcome;

    fn line(group: McpGroup, tool: &str, answer: usize) -> McpLogEntry {
        McpLogEntry {
            seq: 0,
            at_ms: 1,
            group,
            tool: tool.to_string(),
            short: String::new(),
            args: "{}".to_string(),
            outcome: McpOutcome::Ok,
            count: None,
            bytes: u64::try_from(answer).expect("small"),
            answer: Some("a".repeat(answer)),
            cut: false,
        }
    }

    #[test]
    fn each_group_keeps_its_own_last_lines() {
        let mut log = McpLog::default();
        log.record(line(McpGroup::Read, "wiki_get", 1));
        for _ in 0..SEAT_LINES + 10 {
            log.record(line(McpGroup::Seat, "status", 1));
        }
        assert_eq!(log.entries(Some(McpGroup::Seat), None, usize::MAX).len(), SEAT_LINES);
        assert_eq!(log.entries(Some(McpGroup::Read), None, usize::MAX).len(), 1, "seat traffic pushed a read line out");
        for _ in 0..CHECKER_LINES + 10 {
            log.record(line(McpGroup::Checker, "check_next", 1));
        }
        assert_eq!(log.entries(Some(McpGroup::Checker), None, usize::MAX).len(), CHECKER_LINES);
        assert_eq!(log.entries(Some(McpGroup::Seat), None, usize::MAX).len(), SEAT_LINES, "the checker pushed a seat line out");
        for _ in 0..READ_LINES + 10 {
            log.record(line(McpGroup::Read, "wiki_search", 1));
        }
        assert_eq!((SEAT_LINES, READ_LINES), (100, 1000));
        assert_eq!(log.entries(Some(McpGroup::Read), None, usize::MAX).len(), READ_LINES);
        assert_eq!(log.entries(Some(McpGroup::Seat), None, usize::MAX).len(), SEAT_LINES, "read traffic pushed a seat line out");
        assert_eq!(log.entries(None, Some("wiki_get"), usize::MAX).len(), 0, "the oldest read line went");
        let all = log.entries(None, None, 3);
        assert!(all[0].seq > all[1].seq, "newest first");
    }

    #[test]
    fn a_long_answer_is_cut_with_a_mark() {
        let mut log = McpLog::default();
        log.record(line(McpGroup::Seat, "wiki_get", ANSWER_CAP + 5));
        let e = &log.entries(None, None, 1)[0];
        let a = e.answer.as_deref().expect("kept");
        assert!(e.cut && a.ends_with("[cut: 5 more bytes]"), "{}", &a[a.len() - 30..]);
        assert_eq!(e.bytes, u64::try_from(ANSWER_CAP + 5).expect("small"));
    }

    #[test]
    fn past_the_total_the_oldest_answers_go_and_their_lines_stay() {
        let mut log = McpLog::default();
        let n = BODIES_TOTAL / ANSWER_CAP + 3;
        for _ in 0..n {
            log.record(line(McpGroup::Read, "wiki_get", ANSWER_CAP));
        }
        assert!(log.kept_bytes() <= BODIES_TOTAL);
        let all = log.entries(None, None, usize::MAX);
        assert_eq!(all.len(), n, "a line went with its answer");
        let dropped: Vec<u64> = all.iter().filter(|e| e.answer.is_none()).map(|e| e.seq).collect();
        let k = u64::try_from(dropped.len()).expect("small");
        assert!(k >= 3 && dropped == (1..=k).rev().collect::<Vec<u64>>(), "not the oldest answers: {dropped:?}");
    }

    #[test]
    fn long_arguments_and_names_count_into_the_total() {
        let mut log = McpLog::default();
        let n = BODIES_TOTAL / ANSWER_CAP + 3;
        for _ in 0..n {
            let mut e = line(McpGroup::Read, &"t".repeat(1 << 20), 0);
            e.answer = None;
            e.args = "x".repeat(1 << 20);
            e.short = "s".repeat(1 << 20);
            log.record(e);
        }
        assert!(log.kept_bytes() <= BODIES_TOTAL, "{}", log.kept_bytes());
        let all = log.entries(None, None, usize::MAX);
        assert_eq!(all.len(), n, "the lines stay");
        let held: usize = all.iter().map(|e| e.args.len() + e.tool.len() + e.short.len()).sum();
        assert!(held <= BODIES_TOTAL + all.len() * 4 * (TOOL_CHARS + SHORT_CHARS), "{held}");
        let newest = &all[0];
        assert!(newest.cut && newest.args.ends_with("more bytes]") && newest.tool.chars().count() == TOOL_CHARS + 1);
        assert!(all.last().is_some_and(|e| e.args.is_empty()), "the oldest arguments went first");
    }

    #[test]
    fn a_read_since_a_line_returns_newer_lines_and_lost_bodies() {
        let mut log = McpLog::default();
        log.record(line(McpGroup::Read, "a", 1));
        log.record(line(McpGroup::Seat, "b", 1));
        let first = log.read(None, None, 0, 0, usize::MAX);
        assert_eq!((first.oldest_read, first.oldest_seat), (1, 2));
        for _ in 0..BODIES_TOTAL / ANSWER_CAP + 1 {
            log.record(line(McpGroup::Read, "c", ANSWER_CAP));
        }
        let next = log.read(None, None, 2, 0, usize::MAX);
        assert!(next.entries.iter().all(|e| e.seq > 2));
        assert_eq!(next.dropped, vec![1, 2]);
    }

    #[test]
    fn a_read_before_a_line_pages_backwards() {
        let mut log = McpLog::default();
        for _ in 0..5 {
            log.record(line(McpGroup::Read, "a", 1));
        }
        let seqs = |before| log.read(None, None, 0, before, 2).entries.iter().map(|e| e.seq).collect::<Vec<u64>>();
        assert_eq!(seqs(0), vec![5, 4]);
        assert_eq!(seqs(4), vec![3, 2]);
        assert_eq!(seqs(2), vec![1]);
    }
}
