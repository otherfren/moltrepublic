// SPDX-License-Identifier: GPL-3.0-or-later
//! Which opening of a dialog an answer belongs to. A late answer must not
//! touch a dialog opened since, nor what was typed after sending.

/// One pane's dialogs, of which one is open at a time.
#[derive(Debug, Default)]
pub(crate) struct Dialogs {
    count: u64,
    /// 0 = none.
    open: u64,
    restored: Option<u64>,
    out: Vec<u64>,
}

/// What was sent from one opening.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Sent<T = Vec<String>> {
    opening: u64,
    pub(crate) draft: T,
}

impl Dialogs {
    pub(crate) fn open(&mut self) {
        self.count += 1;
        self.open = self.count;
        self.restored = None;
    }

    /// What is out stays out; its answer finds no dialog.
    pub(crate) fn close(&mut self) {
        self.open = 0;
        self.restored = None;
    }

    /// Keep counting across a switch so no old answer can find a new dialog.
    pub(crate) fn leave(&mut self) {
        self.close();
        self.out.clear();
    }

    pub(crate) fn pending<T>(&self, sent: &Sent<T>) -> bool {
        self.out.contains(&sent.opening)
    }

    /// The dialog on screen waits for its answer.
    pub(crate) fn busy(&self) -> bool {
        self.out.contains(&self.open)
    }

    /// A restored draft keeps its identity until a new send, without reviving the wait.
    pub(crate) fn restore<T>(&mut self, saved: &Sent<T>) {
        self.restored = Some(saved.opening);
    }

    pub(crate) fn restored(&self) -> bool {
        self.restored.is_some()
    }

    /// A success while away may retire only this exact draft and opening.
    pub(crate) fn snapshot<T>(&self, draft: T) -> Sent<T> {
        Sent { opening: self.restored.unwrap_or(self.open), draft }
    }

    /// `None` while the last one sent from here is still out. `draft`: every
    /// field of the dialog.
    pub(crate) fn send<T>(&mut self, draft: T) -> Option<Sent<T>> {
        if self.busy() {
            return None;
        }
        self.restored = None;
        self.out.push(self.open);
        Some(self.snapshot(draft))
    }

    /// Whether what sent it is still the dialog on screen.
    pub(crate) fn shows<T>(&self, sent: &Sent<T>) -> bool {
        sent.opening != 0 && sent.opening == self.open
    }

    /// The answer is here. Whether the dialog that asked is still open and
    /// holds what was sent: only then may a success close it.
    pub(crate) fn answered<T: PartialEq>(&mut self, sent: &Sent<T>, draft: &T) -> bool {
        self.out.retain(|n| *n != sent.opening);
        self.shows(sent) && &sent.draft == draft
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(t: &str) -> Vec<String> {
        vec![t.to_string()]
    }

    #[test]
    fn a_late_answer_touches_only_its_own_opening() {
        let mut d = Dialogs::default();
        d.open();
        let a = d.send(text("a")).expect("sent");
        assert!(d.busy() && d.send(text("a")).is_none(), "one at a time");
        d.close();
        d.open();
        assert!(!d.busy(), "the new one waits for nothing");
        let b = d.send(text("a")).expect("sent");
        assert!(!d.answered(&a, &text("a")));
        assert!(d.busy(), "its own is still out");
        assert!(d.answered(&b, &text("a")));
    }

    #[test]
    fn what_was_typed_after_sending_stays() {
        let mut d = Dialogs::default();
        d.open();
        let a = d.send(text("a")).expect("sent");
        assert!(!d.answered(&a, &text("ab")));
        assert!(!d.busy());
    }

    /// A button without a dialog.
    #[test]
    fn what_no_dialog_sent_closes_none() {
        let mut d = Dialogs::default();
        let a = d.send(Vec::<String>::new()).expect("sent");
        assert!(d.send(Vec::<String>::new()).is_none());
        assert!(!d.answered(&a, &Vec::new()) && !d.busy());
    }
}
