//! TEST ONLY: the act application of `8d405c11`, before the fold's
//! checks moved into `Work::check` - the oracle the differential test
//! compares the fold against.

use super::*;

/// [`board_fold_one`] with the old act application.
pub(super) fn fold_one(st: &mut BoardsState, payload: &Value) -> FoldStep {
    if payload.get("op").and_then(Value::as_str) != Some(OP) {
        return FoldStep::Skipped;
    }
    let result = parse_package(payload, Door::Canonical).map_err(Fault::from).and_then(|p| {
        let mut w = Work::new(st);
        for act in p.acts {
            apply(&mut w, act)?;
        }
        w.check_after()?;
        w.st.rev = st.rev.saturating_add(1);
        Ok(w.st)
    });
    match result {
        Ok(next) => {
            *st = next;
            FoldStep::Applied
        }
        Err(e) => {
            st.rev = st.rev.saturating_add(1);
            FoldStep::Void(VoidReason(e.reason))
        }
    }
}

fn open_story<'w>(w: &'w mut Work, id: &str) -> Result<&'w mut Story, Fault> {
    let s = w
        .st
        .stories
        .get_mut(id)
        .ok_or_else(|| Fault::at(id, "unknown story"))?;
    if s.is_terminal() {
        return Err(Fault::at(id, "story closed"));
    }
    Ok(s)
}

fn open_task<'w>(w: &'w mut Work, id: &str) -> Result<&'w mut Task, Fault> {
    let story = w
        .st
        .tasks
        .get(id)
        .ok_or_else(|| Fault::at(id, "unknown task"))?
        .story
        .clone();
    if w.st.stories.get(&story).map_or(true, Story::is_terminal) {
        return Err(Fault::at(id, "story closed"));
    }
    w.st
        .tasks
        .get_mut(id)
        .ok_or_else(|| Fault::at(id, "unknown task"))
}

fn add_task(w: &mut Work, t: NewTask, story: &str) -> Result<(), Fault> {
    let id = t.id.ok_or_else(|| Fault::from("task: id missing".to_string()))?;
    w.free(&id)?;
    w.st.tasks.insert(
        id,
        Task {
            story: story.to_string(),
            title: t.title,
            details: t.details,
            human: t.human,
        },
    );
    Ok(())
}

pub(super) fn apply(w: &mut Work, act: Act) -> Result<(), Fault> {
    match act {
        Act::BoardAdd {
            id,
            title,
            details,
            state,
            waits_for,
            ..
        } => {
            let id = id.ok_or_else(|| Fault::from("board_add: id missing".to_string()))?;
            w.free(&id)?;
            w.st.boards.insert(
                id,
                Board {
                    title,
                    details,
                    state,
                    waits_for,
                },
            );
        }
        Act::BoardSet { id, fields } => {
            w.open_board(&id)?;
            if let Some(to) = fields.state {
                let from = w.board(&id)?.state;
                if from != to && !from.may_step(to) {
                    return Err(Fault::at(
                        &id,
                        &format!("{} to {} not allowed", from.as_str(), to.as_str()),
                    ));
                }
                if to == Phase::Finished {
                    if let Some((sid, _)) = w
                        .st
                        .stories
                        .iter()
                        .find(|(_, s)| s.board == id && !s.is_terminal())
                    {
                        return Err(Fault::at(
                            &id,
                            &format!("cannot finish: open story {}", short_id(sid)),
                        ));
                    }
                }
            }
            let b = w
                .st
                .boards
                .get_mut(&id)
                .ok_or_else(|| Fault::at(&id, "unknown board"))?;
            if let Some(v) = fields.title {
                b.title = v;
            }
            if let Some(v) = fields.details {
                b.details = v;
            }
            if let Some(v) = fields.state {
                b.state = v;
            }
            if let Some(v) = fields.waits_for {
                b.waits_for = v;
            }
        }
        Act::StoryAdd {
            id,
            board,
            title,
            acceptance,
            out_of_scope,
            preconditions,
            waits_for,
            tasks,
            ..
        } => {
            let id = id.ok_or_else(|| Fault::from("story_add: id missing".to_string()))?;
            w.free(&id)?;
            w.open_board(&board)?;
            w.st.stories.insert(
                id.clone(),
                Story {
                    board,
                    title,
                    verdict: None,
                    kind: StoryKind::Work {
                        acceptance,
                        out_of_scope,
                        preconditions,
                        waits_for,
                    },
                },
            );
            for t in tasks {
                add_task(w, t, &id)?;
            }
        }
        Act::WaitAdd {
            id,
            board,
            title,
            at,
            ..
        } => {
            let id = id.ok_or_else(|| Fault::from("wait_add: id missing".to_string()))?;
            w.free(&id)?;
            w.open_board(&board)?;
            w.st.stories.insert(
                id,
                Story {
                    board,
                    title,
                    verdict: None,
                    kind: StoryKind::Wait { at },
                },
            );
        }
        Act::StorySet { id, fields } => {
            let s = open_story(w, &id)?;
            if let Some(v) = fields.title {
                s.title = v;
            }
            match &mut s.kind {
                StoryKind::Work {
                    acceptance,
                    out_of_scope,
                    preconditions,
                    waits_for,
                } => {
                    if fields.at.is_some() {
                        return Err(Fault::at(&id, "at: wait story only"));
                    }
                    if let Some(v) = fields.acceptance {
                        *acceptance = v;
                    }
                    if let Some(v) = fields.out_of_scope {
                        *out_of_scope = v;
                    }
                    if let Some(v) = fields.preconditions {
                        *preconditions = v;
                    }
                    if let Some(v) = fields.waits_for {
                        *waits_for = v;
                    }
                }
                StoryKind::Wait { at } => {
                    if fields.acceptance.is_some()
                        || fields.out_of_scope.is_some()
                        || fields.preconditions.is_some()
                        || fields.waits_for.is_some()
                    {
                        return Err(Fault::at(&id, "wait story: title and at only"));
                    }
                    if let Some(v) = fields.at {
                        *at = v;
                    }
                }
            }
        }
        Act::StoryMove { id, board } => {
            w.open_board(&board)?;
            let s = w.story(&id)?;
            if s.is_terminal() {
                return Err(Fault::at(&id, "story closed"));
            }
            if w.not_waiting.contains(&id) {
                return Err(Fault::at(&id, "story not waiting"));
            }
            open_story(w, &id)?.board = board;
        }
        Act::StoryClose { id, verdict } => {
            let s = open_story(w, &id)?;
            if matches!(s.kind, StoryKind::Wait { .. }) && verdict != Verdict::Done {
                return Err(Fault::at(&id, "wait story: done only"));
            }
            s.verdict = Some(verdict);
        }
        Act::TaskAdd { task, story } => {
            let s = open_story(w, &story)?;
            if matches!(s.kind, StoryKind::Wait { .. }) {
                return Err(Fault::at(&story, "wait story: no tasks"));
            }
            add_task(w, task, &story)?;
        }
        Act::TaskSet { id, fields } => {
            let t = open_task(w, &id)?;
            if let Some(v) = fields.title {
                t.title = v;
            }
            if let Some(v) = fields.details {
                t.details = v;
            }
            if let Some(v) = fields.human {
                t.human = v;
            }
        }
        Act::TaskRemove { id } => {
            open_task(w, &id)?;
            w.drop_task(&id);
        }
        Act::StoryRemove { id } => {
            if w.story(&id)?.verdict == Some(Verdict::Done) {
                return Err(Fault::at(&id, "story done"));
            }
            w.drop_story(&id);
        }
        Act::BoardRemove { id } => {
            if w.board(&id)?.state == Phase::Finished {
                w.removed_finished.insert(id.clone());
            }
            let on: Vec<Id> = w
                .st
                .stories
                .iter()
                .filter(|(_, s)| s.board == id)
                .map(|(sid, _)| sid.clone())
                .collect();
            for sid in on {
                w.drop_story(&sid);
            }
            w.st.boards.remove(&id);
            w.removed.insert(id);
        }
    }
    Ok(())
}

