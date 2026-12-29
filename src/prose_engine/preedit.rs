//! IME composition (preedit) staging without polluting undo history or saved snapshots.

use super::ProseEngine;
use crate::rich_editor::{
    model::{Mark, Node, Slice, utf16_len},
    state::{AllSelection, TextSelection},
};

#[derive(Clone, Debug)]
pub struct Preedit {
    pub from: usize,
    pub to: usize,
    pub text: String,
}

pub(super) struct PreeditSaved {
    anchor: usize,
    head: usize,
    is_all: bool,
    replaced: Option<Slice>,
    stored_marks: Option<Vec<Mark>>,
    pub(super) doc_before: Node,
    /// Exact `InlineRevealState::to` matching `doc_before` before preedit replaced any selection.
    pub(super) reveal_to_before: Option<usize>,
}

impl ProseEngine {
    /// Stage IME composition text without polluting undo history until committed.
    ///
    /// Returns `true` when the preedit or selection actually changed; returns `false`
    /// for duplicate no-op frames (common on Wayland `zwp_text_input_v3`).
    pub fn set_preedit(&mut self, text: &str) -> bool {
        if text.is_empty() {
            if self.preedit.is_none() {
                return false;
            }
            self.cancel_preedit();
            return true;
        }
        if let Some(prev) = self.preedit.as_ref() {
            let sel = self.state.selection();
            if prev.text == text && sel.anchor() == prev.to && sel.head() == prev.to {
                return false;
            }
        }
        if let Some(prev) = self.preedit.take() {
            let mut tr = self.state.tr();
            tr.set_add_to_history(false);
            let doc_size = tr.doc().content().size();
            let from = prev.from.min(doc_size);
            let to = prev.to.min(doc_size);
            if let Some(marks) = self
                .preedit_saved
                .as_ref()
                .and_then(|s| s.stored_marks.clone())
            {
                tr.set_stored_marks(Some(marks));
            }
            tr.insert_text(text, Some(from), Some(to));
            let new_to = (from + utf16_len(text)).min(tr.doc().content().size());
            let sel = TextSelection::create(tr.doc(), new_to, Some(new_to));
            tr.set_selection(sel);
            if self.apply_preedit(tr) {
                let delta = (new_to as isize) - (to as isize);
                self.adjust_inline_reveal_for_preedit(from, delta);
                self.preedit = Some(Preedit {
                    from,
                    to: new_to,
                    text: text.to_owned(),
                });
                return true;
            }
            self.preedit = Some(prev);
            return false;
        }
        if self.preedit.is_none() && self.should_commit_reveal_before_insert(text) {
            self.commit_inline_reveal();
        }
        let doc_before = self.state.doc().clone();
        let reveal_to_before = self.inline_reveal.as_ref().map(|r| r.to);
        let stored_marks = self.state.stored_marks().map(<[Mark]>::to_vec);
        let sel = self.state.selection();
        let anchor = sel.anchor();
        let head = sel.head();
        let sel_from = sel.from();
        let sel_to = sel.to();
        let is_all = sel_from == 0 && sel_to == doc_before.content().size() && sel_to > 0;
        let replaced = if sel_from < sel_to {
            doc_before.slice(sel_from, sel_to, false).ok()
        } else {
            None
        };
        let mut tr = self.state.tr();
        tr.set_add_to_history(false);
        if sel_from == sel_to {
            self.strip_ended_revealable_marks_at_boundary(sel_from, &mut tr);
        }
        tr.insert_text(text, None, None);
        let new_to = tr.selection().to();
        let from = new_to.saturating_sub(utf16_len(text));
        if self.apply_preedit(tr) {
            let delta = (new_to as isize) - (sel_to as isize);
            self.adjust_inline_reveal_for_preedit(from, delta);
            self.preedit = Some(Preedit {
                from,
                to: new_to,
                text: text.to_owned(),
            });
            self.preedit_saved = Some(PreeditSaved {
                anchor,
                head,
                is_all,
                replaced,
                stored_marks,
                doc_before,
                reveal_to_before,
            });
            return true;
        }
        false
    }

    /// Commit IME composition text as a single undoable input transaction.
    pub fn commit_preedit(&mut self, text: &str) -> bool {
        if self.preedit.is_some() {
            self.cancel_preedit();
            self.close_history();
        }
        if text.is_empty() {
            return true;
        }
        self.insert_text(text)
    }

    pub fn cancel_preedit(&mut self) {
        let prev = self.preedit.take();
        let saved = self.preedit_saved.take();
        let Some(prev) = prev else {
            return;
        };
        let mut tr = self.state.tr();
        tr.set_add_to_history(false);
        let doc_size = tr.doc().content().size();
        let from = prev.from.min(doc_size);
        let to = prev.to.min(doc_size);
        let pre_len = to.saturating_sub(from) as isize;
        let mut restore_len = 0isize;
        let reveal_to_before = saved.as_ref().and_then(|s| s.reveal_to_before);
        if let Some(saved) = saved {
            if let Some(slice) = saved.replaced {
                restore_len = slice.content.size() as isize;
                let same_shape = !saved.is_all
                    && slice.open_start == 0
                    && slice.open_end == 0
                    && (0..slice.content.child_count()).all(|i| slice.content.child(i).is_inline())
                    && tr.doc().child_count() == saved.doc_before.child_count();
                if !same_shape || tr.replace(from, to, slice).is_err() {
                    let _ = tr.replace_with(0, doc_size, saved.doc_before.content().clone());
                }
            } else if from < to {
                let _ = tr.delete(from, to);
            }
            let max = tr.doc().content().size();
            let sel = if saved.is_all {
                AllSelection::new(tr.doc()).into()
            } else {
                TextSelection::create(tr.doc(), saved.anchor.min(max), Some(saved.head.min(max)))
            };
            tr.set_selection(sel);
            if let Some(marks) = saved.stored_marks {
                tr.set_stored_marks(Some(marks));
            }
        } else if from < to {
            let _ = tr.delete(from, to);
        }
        if self.apply_preedit(tr) {
            if let (Some(orig_to), Some(st)) = (reveal_to_before, self.inline_reveal.as_mut()) {
                let max = self.state.doc().content().size();
                st.to = orig_to.min(max).max(st.from);
            } else {
                self.adjust_inline_reveal_for_preedit(from, restore_len - pre_len);
            }
        }
    }
}
