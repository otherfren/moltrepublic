// SPDX-License-Identifier: GPL-3.0-or-later
//! The wake's UI pieces: the coalesced notifications and the skill file.

use molt_core::wake::WakeAction;

use crate::i18n::Lexicon;
use crate::notices::*;

fn id(n: u32) -> String {
    format!("{n:032x}")
}

/// §8: notifications follow `wake_on` and a burst is one toast.
#[test]
fn notices_coalesce_and_follow_wake_on() {
    let l = Lexicon::en();
    let all: Vec<String> = molt_core::wake::WAKE_REASONS.iter().map(|r| (*r).to_string()).collect();
    let mut n = Notices::default();
    assert!(n.note("kanban", &all), "the first trigger arms");
    assert!(!n.note("vote_pending", &all), "the rest ride along");
    assert!(!n.note_poke("walter", &all));
    assert_eq!(n.take(&l, "poked you").as_deref(), Some("walter poked you · Vote waiting · Kanban changed"));
    assert_eq!(n.take(&l, "x"), None);
    let only_votes = vec!["vote_pending".to_string()];
    assert!(!n.note("kanban", &only_votes), "switched off");
    let at = |begins: &str| WakeAction::TaskStart {
        task: id(4),
        occurrence: None,
        begins: begins.to_string(),
        late: false,
    };
    let starts = [at("2026-10-12T09:00")];
    assert!(n.note_starts(&starts, &all));
    n.take(&l, "x");
    assert!(!n.note_starts(&starts, &all), "a start toasts once");
    assert!(n.note_starts(&[at("2026-10-12T15:00")], &all), "a moved start is a new appointment");
}

/// An engine event raises the notification its `wake_on` reason names.
#[test]
fn engine_events_map_to_notice_reasons() {
    use molt_core::{Event, ProposalId, Surface};
    let proposed = |by: &str| Event::Proposed { id: ProposalId(1), surface: Surface::Memory, by: by.into() };
    assert_eq!(notice_reason(&proposed("walter"), "mara"), Some(("vote_pending", String::new())));
    assert_eq!(notice_reason(&proposed("mara"), "mara"), None, "an own proposal");
    let applied = |surface| Event::Applied { id: ProposalId(1), surface };
    assert_eq!(notice_reason(&applied(Surface::Quests), "mara"), Some(("kanban", String::new())));
    assert_eq!(notice_reason(&applied(Surface::Memory), "mara"), None);
    let poke = |by: &str, to: &str| Event::Poked { by: by.into(), to: to.into() };
    assert_eq!(notice_reason(&poke("walter", "mara"), "mara"), Some(("poked", "walter".to_string())));
    assert_eq!(notice_reason(&poke("mara", "walter"), "mara"), None, "the sender's echo");
}

/// "Save as file..." writes the shown text under the name the dialog
/// returned and never follows a link there.
#[cfg(unix)]
#[test]
fn the_skill_file_carries_the_shown_text_and_follows_no_link() {
    use crate::actions::wake::write_skill;
    assert_eq!(molt_mcp::WAKE_SKILL_FILE, "moltrepublic-wake-skill.md");
    let tmp = tempfile::tempdir().expect("tmp");
    let path = tmp.path().join(molt_mcp::WAKE_SKILL_FILE);
    write_skill(&path, "shown").expect("a fresh file");
    assert_eq!(std::fs::read_to_string(&path).expect("read"), "shown");
    write_skill(&path, "again").expect("the dialog asked before replacing");
    assert_eq!(std::fs::read_to_string(&path).expect("read"), "again");
    let target = tmp.path().join("target.txt");
    let link = tmp.path().join("link");
    std::os::unix::fs::symlink(&target, &link).expect("link");
    assert!(write_skill(&link, "shown").is_err());
    assert!(!target.exists(), "the link was not followed");
}
