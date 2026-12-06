//! TEST ONLY: a second act application, checks and writes interleaved per
//! act and the order kept by plain list surgery - the oracle the
//! differential test compares `Work::check` + `Work::write` against.

use super::*;

/// [`board_fold_one`] with the oracle's act application.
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

fn task_mut<'w>(w: &'w mut Work, id: &str) -> Result<&'w mut Task, Fault> {
    w.st.tasks.get_mut(id).ok_or_else(|| Fault::at(id, "unknown task"))
}

fn open_task_mut<'w>(w: &'w mut Work, id: &str) -> Result<&'w mut Task, Fault> {
    let t = task_mut(w, id)?;
    if t.verdict.is_some() {
        return Err(Fault::at(id, "task closed"));
    }
    Ok(t)
}

fn finished(w: &Work, board: &str) -> Result<(), Fault> {
    match w.st.boards.get(board) {
        None => Err(Fault::at(board, "unknown board")),
        Some(b) if b.state == Phase::Finished => Err(Fault::at(board, "board finished")),
        Some(_) => Ok(()),
    }
}

/// Where `id` goes in `board`'s order: before `before`, or at the end.
fn slot(w: &Work, id: &str, board: &str, before: Option<&str>) -> Result<usize, Fault> {
    let order = &w.st.boards.get(board).ok_or_else(|| Fault::at(board, "unknown board"))?.order;
    let Some(b) = before else { return Ok(order.len()) };
    match w.st.tasks.get(b) {
        None => Err(Fault::at(id, "before: unknown task")),
        Some(t) if t.board != board => Err(Fault::at(id, "before: another board")),
        Some(_) => Ok(order.iter().position(|x| x == b).unwrap_or(order.len())),
    }
}

fn unlist(w: &mut Work, id: &str, board: &str) {
    if let Some(b) = w.st.boards.get_mut(board) {
        b.order = b.order.iter().filter(|x| *x != id).cloned().collect();
    }
}

fn list(w: &mut Work, id: &str, board: &str, at: usize) {
    if let Some(b) = w.st.boards.get_mut(board) {
        b.order.insert(at, id.to_string());
    }
}

fn forget(w: &mut Work, id: &str) {
    if let Some(t) = w.st.tasks.remove(id) {
        unlist(w, id, &t.board);
    }
    w.removed.insert(id.to_string());
}

pub(super) fn apply(w: &mut Work, act: Act) -> Result<(), Fault> {
    match act {
        Act::BoardAdd { id, title, details, state, waits_for, .. } => {
            let id = id.ok_or_else(|| Fault::from("board_add: id missing".to_string()))?;
            w.free(&id)?;
            w.st.boards.insert(id, Board { title, details, state, waits_for, order: Vec::new() });
        }
        Act::BoardSet { id, fields } => {
            finished(w, &id)?;
            let from = w.st.boards.get(&id).map_or(Phase::Planning, |b| b.state);
            if let Some(to) = fields.state {
                if from != to && !from.may_step(to) {
                    return Err(Fault::at(&id, &format!("{} to {} not allowed", from.as_str(), to.as_str())));
                }
                let open = w.st.tasks.iter().find(|(_, t)| t.board == id && t.verdict.is_none());
                if let (Phase::Finished, Some((tid, _))) = (to, open) {
                    return Err(Fault::at(&id, &format!("cannot finish: open task {}", short_id(tid))));
                }
            }
            let Some(b) = w.st.boards.get_mut(&id) else { return Err(Fault::at(&id, "unknown board")) };
            b.title = fields.title.unwrap_or_else(|| b.title.clone());
            b.details = fields.details.unwrap_or_else(|| b.details.clone());
            b.state = fields.state.unwrap_or(b.state);
            b.waits_for = fields.waits_for.unwrap_or_else(|| b.waits_for.clone());
        }
        Act::BoardRemove { id } => {
            let state = w.st.boards.get(&id).ok_or_else(|| Fault::at(&id, "unknown board"))?.state;
            if state == Phase::Finished {
                w.removed_finished.insert(id.clone());
            }
            let on: Vec<Id> = w.st.tasks.iter().filter(|(_, t)| t.board == id).map(|(t, _)| t.clone()).collect();
            for t in on {
                forget(w, &t);
            }
            w.st.boards.remove(&id);
            w.removed.insert(id);
        }
        Act::TaskAdd { id, board, title, waits_for, before, kind, .. } => {
            let id = id.ok_or_else(|| Fault::from("task_add: id missing".to_string()))?;
            w.free(&id)?;
            finished(w, &board)?;
            let at = slot(w, &id, &board, before.as_deref())?;
            list(w, &id, &board, at);
            w.st.tasks.insert(id, Task { board, title, waits_for, verdict: None, kind });
        }
        Act::TaskSet { id, fields } => {
            let t = open_task_mut(w, &id)?;
            if let Some(v) = fields.title {
                t.title = v;
            }
            if let Some(v) = fields.waits_for {
                t.waits_for = v;
            }
            match &mut t.kind {
                TaskKind::Work { details, acceptance, out_of_scope, preconditions, human } => {
                    if fields.at.is_some() {
                        return Err(Fault::at(&id, "at: time conditional only"));
                    }
                    *details = fields.details.unwrap_or_else(|| details.clone());
                    *acceptance = fields.acceptance.unwrap_or_else(|| acceptance.clone());
                    *out_of_scope = fields.out_of_scope.unwrap_or_else(|| out_of_scope.clone());
                    *preconditions = fields.preconditions.unwrap_or_else(|| preconditions.clone());
                    *human = fields.human.unwrap_or(*human);
                }
                TaskKind::Time { at } => {
                    if fields.details.is_some()
                        || fields.acceptance.is_some()
                        || fields.out_of_scope.is_some()
                        || fields.preconditions.is_some()
                        || fields.human.is_some()
                    {
                        return Err(Fault::at(&id, TIME_ONLY));
                    }
                    *at = fields.at.unwrap_or(*at);
                }
            }
        }
        Act::TaskPlace { id, before } => {
            let board = open_task_mut(w, &id)?.board.clone();
            slot(w, &id, &board, before.as_deref())?;
            unlist(w, &id, &board);
            let at = slot(w, &id, &board, before.as_deref())?;
            list(w, &id, &board, at);
        }
        Act::TaskMove { id, board } => {
            finished(w, &board)?;
            let from = open_task_mut(w, &id)?.board.clone();
            if w.not_waiting.contains(&id) {
                return Err(Fault::at(&id, "task not waiting"));
            }
            if from == board {
                return Err(Fault::at(&id, "task_move: same board"));
            }
            unlist(w, &id, &from);
            let end = w.st.boards.get(&board).map_or(0, |b| b.order.len());
            list(w, &id, &board, end);
            open_task_mut(w, &id)?.board = board;
        }
        Act::TaskClose { id, verdict } => {
            let t = open_task_mut(w, &id)?;
            if t.is_time() && verdict != Verdict::Done {
                return Err(Fault::at(&id, "time conditional: done only"));
            }
            t.verdict = Some(verdict);
        }
        Act::TaskRemove { id } => {
            if task_mut(w, &id)?.verdict == Some(Verdict::Done) {
                return Err(Fault::at(&id, "task done"));
            }
            forget(w, &id);
        }
    }
    Ok(())
}
