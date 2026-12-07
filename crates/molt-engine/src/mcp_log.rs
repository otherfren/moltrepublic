// SPDX-License-Identifier: GPL-3.0-or-later

//! The MCP log (`docs_archive/wiki/wiki_search.md` §11): the tool calls that
//! reached this node, in memory only. The MCP layer records an entry it has
//! already redacted; this side only bounds it.

use std::collections::VecDeque;

use molt_core::{McpGroup, McpLogEntry};

/// Lines kept per key group.
pub const LINES_PER_GROUP: usize = 500;
/// The longest answer kept per line.
pub const ANSWER_CAP: usize = 64 * 1024;
/// All kept answers together.
pub const ANSWERS_TOTAL: usize = 16 * 1024 * 1024;

/// Two rings, one per key group, so seat traffic cannot push the read-only
/// lines out.
#[derive(Debug, Default)]
pub struct McpLog {
    seq: u64,
    read: VecDeque<McpLogEntry>,
    seat: VecDeque<McpLogEntry>,
    kept: usize,
}

fn body_len(e: &McpLogEntry) -> usize {
    e.answer.as_ref().map_or(0, String::len)
}

impl McpLog {
    /// Append one line; its `seq` is assigned here.
    pub fn record(&mut self, mut e: McpLogEntry) {
        self.seq += 1;
        e.seq = self.seq;
        if let Some(a) = e.answer.as_mut() {
            if a.len() > ANSWER_CAP {
                let mut end = ANSWER_CAP;
                while !a.is_char_boundary(end) {
                    end -= 1;
                }
                let rest = a.len() - end;
                a.truncate(end);
                a.push_str(&format!("\n[cut: {rest} more bytes]"));
                e.cut = true;
            }
        }
        self.kept += body_len(&e);
        let ring = match e.group {
            McpGroup::Read => &mut self.read,
            McpGroup::Seat => &mut self.seat,
        };
        ring.push_back(e);
        if ring.len() > LINES_PER_GROUP {
            if let Some(old) = ring.pop_front() {
                self.kept -= body_len(&old);
            }
        }
        while self.kept > ANSWERS_TOTAL {
            let oldest = self
                .read
                .iter_mut()
                .chain(self.seat.iter_mut())
                .filter(|e| e.answer.is_some())
                .min_by_key(|e| e.seq);
            let Some(e) = oldest else { break };
            self.kept -= body_len(e);
            e.answer = None;
        }
    }

    /// Newest first, narrowed to a group and a tool, at most `limit` lines.
    pub fn entries(&self, group: Option<McpGroup>, tool: Option<&str>, limit: usize) -> Vec<McpLogEntry> {
        let mut out: Vec<&McpLogEntry> = self
            .read
            .iter()
            .chain(self.seat.iter())
            .filter(|e| group.map_or(true, |g| e.group == g))
            .filter(|e| tool.map_or(true, |t| e.tool == t))
            .collect();
        out.sort_by_key(|e| std::cmp::Reverse(e.seq));
        out.into_iter().take(limit).cloned().collect()
    }

    /// Bytes of all kept answers.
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
        for _ in 0..LINES_PER_GROUP + 10 {
            log.record(line(McpGroup::Seat, "status", 1));
        }
        assert_eq!(log.entries(Some(McpGroup::Seat), None, usize::MAX).len(), LINES_PER_GROUP);
        assert_eq!(log.entries(Some(McpGroup::Read), None, usize::MAX).len(), 1, "seat traffic pushed a read line out");
        assert_eq!(log.entries(None, Some("wiki_get"), usize::MAX).len(), 1);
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
        let n = ANSWERS_TOTAL / ANSWER_CAP + 3;
        for i in 0..n {
            let group = if i % 2 == 0 { McpGroup::Read } else { McpGroup::Seat };
            log.record(line(group, "wiki_get", ANSWER_CAP));
        }
        assert!(log.kept_bytes() <= ANSWERS_TOTAL);
        let all = log.entries(None, None, usize::MAX);
        assert_eq!(all.len(), n, "a line went with its answer");
        let dropped: Vec<u64> = all.iter().filter(|e| e.answer.is_none()).map(|e| e.seq).collect();
        assert_eq!(dropped, vec![3, 2, 1], "not the oldest answers");
    }
}
