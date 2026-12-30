use crate::pastes::{MARKER, Paste, Pastes};
use crate::spellcheck::{BeforeEdit, Mark, Recheck};
use iced::{
    advanced::graphics::text::cosmic_text::{Change, ChangeItem, Cursor, Selection},
    keyboard,
    widget::text_editor::{self, Action, Content, Edit, Motion, Position},
};
use std::{
    collections::VecDeque,
    hash::{DefaultHasher, Hash, Hasher},
    time::{Duration, Instant},
};
use unicode_segmentation::UnicodeSegmentation as _;

const MAX_STEPS: usize = 128;
const MAX_BYTES: usize = 2 * 1024 * 1024;
const PARKED_DRAFTS: usize = 15;
const TYPING_PAUSE: Duration = Duration::from_millis(750);

#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub enum Direction {
    Undo,
    Redo,
}
impl Direction {
    pub fn from_key_press(event: &text_editor::KeyPress) -> Option<Self> {
        if !matches!(event.status, text_editor::Status::Focused { .. }) {
            return None;
        }
        Self::shortcut(event.key.to_latin(event.physical_key), event.modifiers)
    }
    pub fn shortcut(latin: Option<char>, modifiers: keyboard::Modifiers) -> Option<Self> {
        use keyboard::Modifiers;
        match (latin.map(|c| c.to_ascii_lowercase()), modifiers) {
            (Some('z'), Modifiers::CTRL) => Some(Self::Undo),
            (Some('y'), Modifiers::CTRL) => Some(Self::Redo),
            (Some('z'), m) if m == Modifiers::CTRL | Modifiers::SHIFT => Some(Self::Redo),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Group {
    Insert,
    Backspace,
    Delete,
}
pub enum EditorChange {
    Separate,
    Native(Action),
    DeleteWord,
    History(Direction),
}

pub fn clipboard_binding<M>(
    binding: Option<text_editor::Binding<M>>,
    paste_pending: bool,
) -> Option<text_editor::Binding<M>> {
    use text_editor::Binding;
    if paste_pending && matches!(binding, Some(Binding::Copy | Binding::Cut)) {
        Some(Binding::Sequence(Vec::new()))
    } else {
        binding
    }
}

type Caret = (Cursor, Selection);

struct Step {
    pastes: Pastes,
    change: Change,
    before: Caret,
    after: Caret,
    bytes: usize,
}

#[derive(Default)]
pub struct History {
    pub pastes: Pastes,
    undo: VecDeque<Step>,
    redo: Vec<Step>,
    undo_bytes: usize,
    group: Option<(Group, Instant)>,
}

impl History {
    pub fn apply(&mut self, editor: &mut Content, change: EditorChange) -> Option<Recheck> {
        match change {
            EditorChange::Separate => {
                self.separate();
                None
            }
            EditorChange::Native(action) => self.perform(editor, action),
            EditorChange::DeleteWord => self.delete_word(editor),
            EditorChange::History(direction) => {
                self.replay(editor, direction).then(Recheck::default)
            }
        }
    }

    pub fn available(&self, direction: Direction) -> bool {
        match direction {
            Direction::Undo => !self.undo.is_empty(),
            Direction::Redo => !self.redo.is_empty(),
        }
    }

    pub fn separate(&mut self) {
        self.group = None;
    }

    pub fn perform(&mut self, content: &mut Content, action: Action) -> Option<Recheck> {
        self.perform_at(content, action, Instant::now())
    }

    fn perform_at(
        &mut self,
        content: &mut Content,
        action: Action,
        now: Instant,
    ) -> Option<Recheck> {
        let Action::Edit(edit) = &action else {
            if !matches!(action, Action::Scroll { .. }) {
                self.separate();
            }
            content.perform(action);
            return None;
        };
        let group = match edit {
            Edit::Insert(_) => Some(Group::Insert),
            Edit::Backspace => Some(Group::Backspace),
            Edit::Delete => Some(Group::Delete),
            _ => None,
        };
        let change = Recheck::for_edit(content, edit);
        let (_, changed) = self.record_at(content, group, now, |c| c.perform(action));
        changed.then_some(change)
    }

    pub fn paste_tag(&mut self, content: &mut Content, text: String, lines: usize) -> Position {
        self.transaction(content, |c| c.perform(Action::Edit(Edit::Insert(MARKER))));
        let mut at = content.cursor().position;
        at.column -= MARKER.len_utf8();
        let index = self
            .pastes
            .0
            .partition_point(|p| (p.at.line, p.at.column) < (at.line, at.column));
        self.pastes.0.insert(
            index,
            Paste {
                at,
                text: text.into(),
                lines,
            },
        );
        self.pastes.install(content);
        at
    }

    pub fn expand(&mut self, content: &mut Content, at: Position) {
        let text = self.pastes.get(at).expect("paste tag").text.clone();
        self.transaction(content, |c| {
            c.move_to(text_editor::Cursor {
                position: at,
                selection: Some(Position {
                    column: at.column + MARKER.len_utf8(),
                    ..at
                }),
            });
            c.perform(Action::Edit(Edit::Paste(text)));
        });
    }

    pub fn delete_word(&mut self, content: &mut Content) -> Option<Recheck> {
        let before = BeforeEdit::replacement(content, 0);
        let (_, changed) = self.record_at(content, None, Instant::now(), delete_previous_word);
        changed.then_some(Recheck::local(before))
    }

    pub fn correct(
        &mut self,
        content: &mut Content,
        mark: &Mark,
        word: std::sync::Arc<String>,
    ) -> Recheck {
        Recheck::local(self.transaction(content, |editor| mark.replace(editor, word)))
    }

    pub fn transaction<T>(
        &mut self,
        content: &mut Content,
        edit: impl FnOnce(&mut Content) -> T,
    ) -> T {
        self.record_at(content, None, Instant::now(), edit).0
    }

    fn record_at<T>(
        &mut self,
        content: &mut Content,
        group: Option<Group>,
        now: Instant,
        edit: impl FnOnce(&mut Content) -> T,
    ) -> (T, bool) {
        self.pastes.detach(content);
        let before = content.with_editor_mut(|e| {
            let before = e.selection_state();
            e.start_change();
            before
        });
        let result = edit(content);
        let (mut change, after) =
            content.with_editor_mut(|e| (e.finish_change(), e.selection_state()));
        let pastes = self.pastes.clone();
        let removed = self.pastes.apply(&change);
        self.pastes.install(content);
        if change.items.is_empty() {
            return (result, false);
        }
        self.redo.clear();
        let group = group.filter(|_| before.1 == Selection::None && after.1 == Selection::None);
        let mut bytes = change
            .items
            .iter()
            .map(|item| size_of::<ChangeItem>() + item.text.capacity())
            .sum::<usize>()
            + removed;
        if removed > 0 && bytes > MAX_BYTES {
            self.undo.clear();
            self.undo_bytes = 0;
            bytes = 0;
        }
        self.undo_bytes += bytes;
        if self.group.is_some_and(|(kind, last)| {
            Some(kind) == group && now.duration_since(last) < TYPING_PAUSE
        }) && let Some(step) = self.undo.back_mut()
            && step.after == before
        {
            step.change.items.append(&mut change.items);
            step.after = after;
            step.bytes += bytes;
        } else {
            self.undo.push_back(Step {
                pastes,
                before,
                after,
                change,
                bytes,
            });
        }
        self.group = group.filter(|_| removed == 0).map(|kind| (kind, now));
        while self.undo.len() > MAX_STEPS || self.undo_bytes > MAX_BYTES {
            self.undo_bytes -= self.undo.pop_front().expect("over budget").bytes;
        }
        (result, true)
    }

    pub fn replay(&mut self, content: &mut Content, direction: Direction) -> bool {
        self.separate();
        match direction {
            Direction::Undo => {
                let Some(mut step) = self.undo.pop_back() else {
                    return false;
                };
                step.change.reverse();
                self.pastes.detach(content);
                std::mem::swap(&mut self.pastes, &mut step.pastes);
                content.with_editor_mut(|e| e.replay_change(&step.change, step.before));
                step.change.reverse();
                self.undo_bytes -= step.bytes;
                self.redo.push(step);
            }
            Direction::Redo => {
                let Some(mut step) = self.redo.pop() else {
                    return false;
                };
                self.pastes.detach(content);
                std::mem::swap(&mut self.pastes, &mut step.pastes);
                content.with_editor_mut(|e| e.replay_change(&step.change, step.after));
                self.undo_bytes += step.bytes;
                self.undo.push_back(step);
            }
        }
        self.pastes.install(content);
        true
    }
}

fn delete_previous_word(editor: &mut text_editor::Content) {
    let cursor = editor.cursor();
    if cursor.selection.is_none() {
        let mut start = cursor.position;
        if start.column > 0 {
            let line = editor.line(start.line).expect("cursor line exists");
            start.column = line.text[..start.column]
                .split_word_bound_indices()
                .rfind(|(_, word)| !word.trim_start().is_empty())
                .map_or(0, |(index, _)| index);
        } else if start.line > 0 {
            start.line -= 1;
            start.column = editor
                .line(start.line)
                .expect("previous cursor line exists")
                .text
                .len();
        } else {
            return;
        }
        editor.move_to(text_editor::Cursor {
            position: cursor.position,
            selection: Some(start),
        });
    }
    editor.perform(text_editor::Action::Edit(text_editor::Edit::Backspace));
}

#[derive(Clone, PartialEq, Eq)]
pub enum Draft {
    New,
    Session(String),
}

#[derive(Default)]
pub struct DraftHistories {
    pub active: History,
    owner: Option<Draft>,
    parked: VecDeque<ParkedDraft>,
}

struct ParkedDraft {
    owner: Draft,
    fingerprint: u64,
    position: Position,
    history: History,
}

fn fingerprint(content: &Content) -> u64 {
    content.with_editor(|e| {
        let mut hash = DefaultHasher::new();
        for line in &e.buffer().lines {
            line.text().hash(&mut hash);
            line.ending().as_str().hash(&mut hash);
        }
        hash.finish()
    })
}

impl DraftHistories {
    pub fn switch(
        &mut self,
        old: &Content,
        owner: Option<Draft>,
        new: &mut Content,
        pastes: Pastes,
    ) {
        let mut outgoing = std::mem::take(&mut self.active);
        outgoing.separate();
        if let Some(key) = self.owner.take()
            && !(old.is_empty() && outgoing.undo.is_empty() && outgoing.redo.is_empty())
        {
            self.parked.retain(|draft| draft.owner != key);
            self.parked.push_back(ParkedDraft {
                owner: key,
                fingerprint: fingerprint(old),
                position: old.cursor().position,
                history: outgoing,
            });
        }
        let parked = self
            .parked
            .iter()
            .position(|draft| Some(&draft.owner) == owner.as_ref())
            .and_then(|i| self.parked.remove(i));
        if let Some(draft) = parked
            .filter(|draft| draft.fingerprint == fingerprint(new) && draft.history.pastes == pastes)
        {
            new.move_to(text_editor::Cursor {
                position: draft.position,
                selection: None,
            });
            self.active = draft.history;
        } else {
            self.active.pastes = pastes;
            if !new.is_empty() {
                new.perform(Action::Move(Motion::DocumentEnd));
            }
        }
        self.active.pastes.install(new);
        if self.parked.len() > PARKED_DRAFTS {
            self.parked.pop_front();
        }
        self.owner = owner;
    }

    pub fn reset(&mut self, owner: Option<Draft>) {
        if let Some(key) = &owner {
            self.parked.retain(|draft| &draft.owner != key);
        }
        self.active = History::default();
        self.owner = owner;
    }

    pub fn retain(&mut self, keep: impl Fn(&Draft) -> bool) {
        self.parked.retain(|draft| keep(&draft.owner));
        if self.owner.as_ref().is_some_and(|draft| !keep(draft)) {
            self.reset(None);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use Direction::{Redo, Undo};
    use std::sync::Arc;

    #[test]
    fn grouped_edits_branch_only_after_mutation() {
        let mut c = Content::new();
        let mut h = History::default();
        let mut now = Instant::now();
        for ch in "λ界!".chars() {
            h.perform_at(&mut c, Action::Edit(Edit::Insert(ch)), now);
            now += Duration::from_millis(50);
        }
        for _ in 0..2 {
            h.perform_at(&mut c, Action::Edit(Edit::Backspace), now);
            now += Duration::from_millis(50);
        }
        assert_eq!(c.text(), "λ");
        assert!(h.replay(&mut c, Undo));
        assert_eq!(c.text(), "λ界!");
        assert!(h.replay(&mut c, Undo));
        assert_eq!(c.text(), "");
        h.perform_at(&mut c, Action::Move(Motion::DocumentStart), now);
        h.perform_at(&mut c, Action::Edit(Edit::Delete), now);
        assert!(h.replay(&mut c, Redo));
        h.perform_at(&mut c, Action::Edit(Edit::Insert('?')), now);
        assert!(!h.replay(&mut c, Redo));
        assert_eq!(c.text(), "λ界!?");

        now += TYPING_PAUSE;
        h.perform_at(&mut c, Action::Edit(Edit::Insert('!')), now);
        assert_eq!(c.text(), "λ界!?!");
        assert!(h.replay(&mut c, Undo));
        assert_eq!(c.text(), "λ界!?");
    }

    #[test]
    fn replacement_round_trips_selection_and_mixed_line_endings() {
        let mut c = Content::with_text("α\r\n東京\rfin!");
        let mut h = History::default();
        h.perform(&mut c, Action::SelectAll);
        let selection = c.cursor();
        h.perform(&mut c, Action::Edit(Edit::Paste(Arc::new("a\nb".into()))));
        let caret = c.cursor();
        h.perform(&mut c, Action::Move(Motion::DocumentStart));
        assert!(h.replay(&mut c, Undo));
        assert_eq!(c.text(), "α\r\n東京\rfin!");
        assert_eq!(c.cursor(), selection);
        assert!(h.replay(&mut c, Redo));
        assert_eq!(c.text(), "a\nb");
        assert_eq!(c.cursor(), caret);
    }

    #[test]
    fn oversized_paste_is_a_history_barrier_not_a_text_limit() {
        let mut c = Content::new();
        let mut h = History::default();
        h.perform(&mut c, Action::Edit(Edit::Insert('a')));
        h.perform(
            &mut c,
            Action::Edit(Edit::Paste(Arc::new("x".repeat(MAX_BYTES)))),
        );
        assert!(!h.replay(&mut c, Undo));
        h.perform(&mut c, Action::Edit(Edit::Insert('b')));
        assert!(h.replay(&mut c, Undo));
        let mut large = c.text();
        assert_eq!(large.len(), MAX_BYTES + 1);

        c = Content::new();
        h = History::default();
        large.push_str(&"\nλ".repeat(crate::pastes::LINE_LIMIT));
        let size = large.len();
        h.paste_tag(&mut c, large, crate::pastes::LINE_LIMIT + 1);
        h.perform(&mut c, Action::Edit(Edit::Backspace));
        h.perform(&mut c, Action::Edit(Edit::Insert('b')));
        assert!(h.replay(&mut c, Undo));
        assert!(h.replay(&mut c, Undo));
        c.perform(Action::SelectAll);
        assert_eq!(c.selection().unwrap().len(), size);
    }
}
