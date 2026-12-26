use crate::editor_history::{Direction, History};
use crate::icons::{Icon, tip};
use crate::scrollbar::scroll;
use crate::ui::dictation;
use crate::{
    spellcheck::{self, Recheck},
    theme,
};
use iced::{
    Element, Event, Fill, Length, Rectangle, Size, Task, Theme, Vector,
    advanced::{
        Clipboard, Layout, Shell, Widget, layout, overlay, renderer,
        widget::{Operation, Tree, operation, tree},
    },
    keyboard::{self, key::Named},
    mouse,
    widget::{self, column, container, row, scrollable, text, text_editor},
};
use radar_core::{
    chat_attachment::ChatAttachment,
    questionnaire::{Answer as SubmittedAnswer, Pending, QuestionKind},
};
use std::{cell::Cell, rc::Rc};

#[derive(Clone, Debug)]
pub enum Action {
    Dictate,
    FinishDictation,
    Toggle,
    Dismiss,
    Select(usize),
    Move(bool),
    Edit(usize),
    EditSelected,
    Replace(bool),
    SwitchConfirmation,
    Confirm,
    Next,
    Paste { editor: bool },
    RemoveAttachment(usize, u64),
    Back,
    Editor(text_editor::Action),
    ContextClick(iced::Point),
    Scroll(crate::growing_editor::ScrollTo),
    Spelling(spellcheck::Request),
    DeleteWord,
    History(Direction),
}
#[derive(Clone, Debug)]
pub struct Message {
    pub question: usize,
    pub action: Action,
}
enum EditorChange {
    Separate,
    Native(text_editor::Action),
    DeleteWord,
    History(Direction),
}

struct Answer {
    recheck: Option<Recheck>,
    after_paste: std::collections::VecDeque<Vec<EditorChange>>,
    attachment_epoch: u64,
    attachments: Vec<ChatAttachment>,
    selected: Option<usize>,
    editor: text_editor::Content,
    history: History,
    replace: Option<usize>,
    replace_focused: bool,
}
impl Answer {
    fn edit(&mut self, change: EditorChange) {
        if let Some(deferred) = self.after_paste.back_mut() {
            deferred.push(change);
        } else {
            self.apply(change);
        }
    }
    fn apply(&mut self, change: EditorChange) {
        let cursor = self.editor.cursor();
        let change = match change {
            EditorChange::Separate => return self.history.separate(),
            EditorChange::Native(action) => self.history.perform(&mut self.editor, action),
            EditorChange::DeleteWord => self.history.delete_word(&mut self.editor),
            EditorChange::History(direction) => self
                .history
                .replay(&mut self.editor, direction)
                .then(Recheck::default),
        };
        if change.is_some() {
            self.recheck = change;
        } else if let Some(pending) = &mut self.recheck {
            pending.typing &= cursor == self.editor.cursor();
        }
    }
    fn replace_text(&mut self, text: String) {
        self.recheck = Some(Recheck::default());
        self.history.transaction(&mut self.editor, |editor| {
            editor.perform(text_editor::Action::SelectAll);
            editor.perform(text_editor::Action::Edit(text_editor::Edit::Paste(
                text.into(),
            )));
        });
    }
}

pub struct Draft {
    pub pending: Pending,
    pub owner: Option<String>,
    answers: Vec<Answer>,
    pub current: usize,
    pub importing: usize,
    pub collapsed: bool,
    pub error: Option<String>,
}
#[derive(Debug, PartialEq)]
pub enum Resolution {
    Answer(Vec<SubmittedAnswer>),
    Dismiss,
}
pub struct Update {
    pub resolution: Option<Resolution>,
    pub task: Task<Message>,
}
impl Draft {
    pub fn new(pending: Pending, owner: Option<String>) -> Self {
        let answers = pending
            .request
            .questions()
            .iter()
            .map(|_| Answer {
                recheck: None,
                after_paste: Default::default(),
                attachment_epoch: 0,
                attachments: vec![],
                selected: None,
                editor: text_editor::Content::new(),
                history: History::default(),
                replace: None,
                replace_focused: false,
            })
            .collect();
        Self {
            pending,
            owner,
            answers,
            current: 0,
            importing: 0,
            collapsed: false,
            error: None,
        }
    }
    pub fn attachments(&self) -> &[ChatAttachment] {
        &self.answers[self.current].attachments
    }

    pub fn attachment_epoch(&self) -> u64 {
        self.answers[self.current].attachment_epoch
    }

    pub fn start_text_paste(&mut self, question: usize) {
        self.answers[question].after_paste.push_back(Vec::new());
    }

    pub fn finish_text_paste(&mut self, question: usize) {
        let answer = &mut self.answers[question];
        for change in answer.after_paste.pop_front().expect("pending text paste") {
            answer.apply(change);
        }
        if let Some(recheck) = &mut answer.recheck {
            recheck.local = None;
        }
    }

    pub fn imported(&mut self, question: usize, input: crate::attachments::Input) {
        let answer = &mut self.answers[question];
        match input {
            crate::attachments::Input::Attachment(media) => {
                answer.attachments.push(media);
                answer.attachment_epoch += 1;
            }
            crate::attachments::Input::Text(text) => {
                if !text.is_empty()
                    && let QuestionKind::Select(options) =
                        &self.pending.request.questions()[question].kind
                {
                    answer.selected = Some(options.len());
                }
                answer.apply(EditorChange::Native(text_editor::Action::Edit(
                    text_editor::Edit::Paste(text.into()),
                )));
            }
            crate::attachments::Input::Empty => {}
        }
    }

    pub fn editor(&self) -> &text_editor::Content {
        &self.answers[self.current].editor
    }

    pub fn history(&self) -> &History {
        &self.answers[self.current].history
    }

    pub fn can_edit_text(&self) -> bool {
        let answer = &self.answers[self.current];
        !self.collapsed && answer.replace.is_none() && answer.after_paste.is_empty()
    }

    pub fn correct(&mut self, mark: &spellcheck::Mark, word: std::sync::Arc<String>) {
        let count = self.options().len();
        let answer = &mut self.answers[self.current];
        answer.selected = Some(count);
        answer.recheck = Some(answer.history.correct(&mut answer.editor, mark, word));
    }

    pub fn sync_spelling(&mut self, state: &mut spellcheck::Document) {
        let answer = &mut self.answers[self.current];
        state.update(&answer.editor, answer.recheck.take());
    }

    pub fn separate_edits(&mut self) {
        self.answers[self.current].edit(EditorChange::Separate);
    }

    fn options(&self) -> &[String] {
        match &self.pending.request.questions()[self.current].kind {
            QuestionKind::Select(options) => options,
            QuestionKind::Text => &[],
        }
    }
    fn uses_editor(&self) -> bool {
        self.options().is_empty()
            || self.answers[self.current].selected == Some(self.options().len())
    }
    fn answered(&self, index: usize) -> bool {
        let answer = &self.answers[index];
        if let QuestionKind::Select(options) = &self.pending.request.questions()[index].kind {
            match answer.selected {
                None => return false,
                Some(selected) if selected < options.len() => return true,
                _ => {}
            }
        }
        answer
            .editor
            .lines()
            .any(|line| !line.text.trim().is_empty())
    }
    fn value(&self, index: usize) -> Option<String> {
        let a = &self.answers[index];
        if let QuestionKind::Select(options) = &self.pending.request.questions()[index].kind {
            let selected = a.selected?;
            if selected < options.len() {
                return Some(options[selected].clone());
            }
        }
        let text = a.editor.text();
        (!text.trim().is_empty()).then_some(text)
    }
    pub fn editor_id(&self) -> String {
        format!("questionnaire-editor-{}-{}", self.pending.id, self.current)
    }
    fn scroll_id(&self) -> String {
        format!("questionnaire-body-{}", self.pending.id)
    }
    pub(crate) fn focus_target(&self) -> Option<widget::Id> {
        if self.collapsed {
            None
        } else if self.uses_editor() && self.answers[self.current].replace.is_none() {
            Some(self.editor_id().into())
        } else {
            Some("questionnaire-panel".into())
        }
    }
    pub fn focus(&self) -> Task<Message> {
        self.focus_target()
            .map_or_else(Task::none, widget::operation::focus)
    }
    pub fn update(&mut self, message: Message) -> Update {
        let mut result = Update {
            resolution: None,
            task: Task::none(),
        };
        if message.question != self.current {
            return result;
        }
        if matches!(message.action, Action::Dismiss) {
            self.error = None;
            result.resolution = Some(Resolution::Dismiss);
            return result;
        }
        if self.collapsed && !matches!(message.action, Action::Toggle) {
            return result;
        }
        if self.answers[self.current].replace.is_some()
            && !matches!(
                message.action,
                Action::RemoveAttachment(..)
                    | Action::Toggle
                    | Action::Replace(_)
                    | Action::SwitchConfirmation
                    | Action::Confirm
            )
        {
            return result;
        }
        self.error = None;
        let count = self.options().len();
        let old_current = self.current;
        let mut focus = false;
        let mut reveal = false;
        match message.action {
            Action::Toggle => {
                self.collapsed = !self.collapsed;
                focus = true;
            }
            Action::Select(index) if index <= count => {
                self.answers[self.current].selected = Some(index);
                focus = true;
                reveal = true;
            }
            Action::Move(down) if count > 0 => {
                let a = &mut self.answers[self.current];
                a.selected = Some(match a.selected {
                    None => {
                        if down {
                            0
                        } else {
                            count
                        }
                    }
                    Some(index) => {
                        if down {
                            (index + 1) % (count + 1)
                        } else {
                            (index + count) % (count + 1)
                        }
                    }
                });
                focus = true;
                reveal = true;
            }
            Action::EditSelected => {
                if let Some(index) = self.answers[self.current].selected.filter(|i| *i < count) {
                    return self.update(Message {
                        question: self.current,
                        action: Action::Edit(index),
                    });
                }
            }
            Action::Edit(index)
                if index < count && self.answers[self.current].after_paste.is_empty() =>
            {
                let option = self.options()[index].clone();
                let a = &mut self.answers[self.current];
                let draft = a.editor.text();
                if !draft.is_empty() && draft != option {
                    a.replace = Some(index);
                    a.replace_focused = false;
                } else {
                    if draft == option {
                        a.editor
                            .perform(text_editor::Action::Move(text_editor::Motion::DocumentEnd));
                    } else {
                        a.replace_text(option);
                    }
                    a.selected = Some(count);
                    focus = true;
                    reveal = true;
                }
            }
            Action::SwitchConfirmation => {
                let a = &mut self.answers[self.current];
                a.replace_focused = !a.replace_focused;
            }
            Action::Confirm => {
                return self.update(Message {
                    question: self.current,
                    action: Action::Replace(self.answers[self.current].replace_focused),
                });
            }
            Action::Replace(replace) => {
                if let Some(index) = self.answers[self.current].replace.take() {
                    if replace {
                        let option = self.options()[index].clone();
                        self.answers[self.current].replace_text(option);
                    }
                    self.answers[self.current].selected = Some(count);
                    focus = true;
                    reveal = true;
                }
            }
            Action::RemoveAttachment(index, epoch) => {
                let answer = &mut self.answers[self.current];
                if epoch == answer.attachment_epoch {
                    answer.attachments.remove(index);
                    answer.attachment_epoch += 1;
                    focus = true;
                }
            }
            Action::Next if self.answers[self.current].after_paste.is_empty() => {
                if !self.answered(self.current) {
                    self.error = Some("An answer is required before continuing.".into());
                } else if self.current + 1 < self.answers.len() {
                    self.current += 1;
                    focus = true;
                } else if self.importing == 0 {
                    result.resolution = self
                        .answers
                        .iter()
                        .enumerate()
                        .map(|(i, answer)| {
                            self.value(i).map(|text| SubmittedAnswer {
                                text,
                                attachments: answer.attachments.clone(),
                            })
                        })
                        .collect::<Option<Vec<_>>>()
                        .map(Resolution::Answer);
                    if result.resolution.is_none() {
                        self.error = Some("Answer every question before submitting.".into());
                    }
                }
            }
            Action::Back => {
                self.current = self.current.saturating_sub(1);
                focus = true;
            }
            Action::ContextClick(point) => self.answers[self.current]
                .edit(EditorChange::Native(text_editor::Action::Click(point))),
            Action::Editor(action) => {
                let a = &mut self.answers[self.current];
                if !matches!(
                    action,
                    text_editor::Action::Scroll { .. } | text_editor::Action::SelectAll
                ) {
                    a.selected = Some(count);
                }
                a.edit(EditorChange::Native(action));
            }
            Action::Scroll(scroll) => scroll.apply(&mut self.answers[self.current].editor),
            Action::DeleteWord if self.uses_editor() => {
                let a = &mut self.answers[self.current];
                a.edit(EditorChange::DeleteWord);
            }
            Action::History(direction) if self.uses_editor() => {
                let a = &mut self.answers[self.current];
                a.edit(EditorChange::History(direction));
            }
            _ => {}
        }
        if focus || self.answers[old_current].replace.is_some() {
            self.answers[old_current].edit(EditorChange::Separate);
        }
        let scroll = if old_current != self.current {
            self.answers[self.current].recheck = None;
            widget::operation::snap_to(self.scroll_id(), scrollable::RelativeOffset::START)
        } else if reveal && !self.uses_editor() {
            crate::scrollbar::reveal(
                self.scroll_id(),
                format!(
                    "questionnaire-option-{}-{}",
                    self.pending.id,
                    self.answers[self.current]
                        .selected
                        .expect("selected option")
                ),
            )
        } else {
            Task::none()
        };
        result.task = Task::batch([scroll, if focus { self.focus() } else { Task::none() }]);
        result
    }
    pub fn view<'a>(
        &'a self,
        spelling: Option<&'a spellcheck::Document>,
        font_size: f32,
        max_height: f32,
        dictation: dictation::Control<'a>,
        enabled: bool,
        take_focus: bool,
    ) -> Element<'a, Message> {
        let message = |action| Message {
            question: self.current,
            action,
        };
        let a = &self.answers[self.current];
        let editor_focused = Rc::new(Cell::new(false));
        let last = self.current + 1 == self.answers.len();
        let dictating = matches!(dictation, dictation::Control::Active(_));
        let navigating = !dictating && !self.collapsed && a.replace.is_none();
        let can_advance = navigating
            && a.after_paste.is_empty()
            && self.answered(self.current)
            && (!last || self.importing == 0);
        let header_button = |icon: Icon, action: Option<Action>, hint| {
            tip(
                theme::button(icon.view(14.))
                    .style(theme::text_button)
                    .on_press_maybe(action.map(message)),
                hint,
            )
        };
        let hint = if dictating {
            "Esc discards dictation without dismissing the question"
        } else {
            "↑/↓ or digits select · E edits · Enter/Tab continues
Shift+Tab goes back · Shift+Enter adds a line · Esc dismisses"
        };
        let header = row![
            container(tip(Icon::Info.label("Question", 12.), hint))
                .width(Fill)
                .style(|t| container::Style::default().color(theme::colors(t).muted)),
            header_button(
                Icon::ArrowLeft,
                (navigating && self.current > 0).then_some(Action::Back),
                "Previous question"
            ),
            text(format!("{} of {}", self.current + 1, self.answers.len()))
                .size(12)
                .style(theme::muted),
            header_button(
                Icon::ArrowRight,
                (can_advance && !last).then_some(Action::Next),
                "Next question"
            ),
            header_button(
                if self.collapsed {
                    Icon::ChevronUp
                } else {
                    Icon::ChevronDown
                },
                (!dictating).then_some(Action::Toggle),
                if self.collapsed {
                    "Resume questionnaire"
                } else {
                    "Collapse questionnaire"
                }
            ),
        ]
        .align_y(iced::Center)
        .spacing(4);
        let mut panel = column![header].spacing(10);
        if !self.collapsed {
            let mut body = column![
                text(&self.pending.request.questions()[self.current].question).size(font_size)
            ]
            .spacing(8)
            .width(Fill);
            if let Some(index) = a.replace {
                body = body
                    .push(
                        text("Replace your existing custom answer with this option?")
                            .size(font_size),
                    )
                    .push(
                        text(&self.options()[index])
                            .size(font_size)
                            .style(theme::muted),
                    )
                    .push(
                        text("Tab or Left/Right switches actions · Enter confirms")
                            .size(12)
                            .style(theme::muted),
                    );
            } else {
                for (index, option) in self.options().iter().enumerate() {
                    let selected = a.selected == Some(index);
                    let label = container(
                        row![
                            text((index + 1).to_string())
                                .size(12)
                                .style(theme::muted)
                                .width(20),
                            text(option.as_str()).size(font_size)
                        ]
                        .align_y(iced::Center)
                        .spacing(10),
                    )
                    .width(Fill)
                    .padding([7, 10]);
                    let option_row = row![
                        label,
                        theme::button(Icon::Pencil.label("Edit", 12.))
                            .padding([7, 10])
                            .on_press_maybe(
                                (!dictating && a.after_paste.is_empty())
                                    .then(|| message(Action::Edit(index)))
                            )
                            .style(theme::text_button),
                    ]
                    .align_y(iced::Center);
                    body = body.push(
                        container(
                            theme::button(option_row)
                                .width(Fill)
                                .padding(0)
                                .on_press_maybe(
                                    (!dictating).then(|| message(Action::Select(index))),
                                )
                                .style(move |theme, status| {
                                    theme::option_button(theme, status, selected)
                                }),
                        )
                        .id(format!("questionnaire-option-{}-{index}", self.pending.id)),
                    );
                }
            }
            let max_height = if dictating {
                max_height - 36.
            } else {
                max_height
            };
            let editor_height = (max_height * 0.3).clamp(80., 160.);
            panel = panel.push(
                container(scroll(body).id(self.scroll_id()).height(Length::Shrink))
                    .max_height((max_height - editor_height - 90.).max(60.)),
            );
            if a.replace.is_some() {
                panel = panel.push(
                    row![
                        theme::button("Keep draft")
                            .on_press(message(Action::Replace(false)))
                            .style(move |theme, status| theme::option_button(
                                theme,
                                status,
                                !a.replace_focused
                            )),
                        theme::button("Replace")
                            .on_press(message(Action::Replace(true)))
                            .style(move |theme, status| theme::option_button(
                                theme,
                                status,
                                a.replace_focused
                            ))
                    ]
                    .spacing(8),
                );
            } else {
                let editor = text_editor(&a.editor)
                    .on_context_menu(move |point| {
                        message(Action::Spelling(crate::growing_editor::editor_menu(
                            spellcheck::Field::Draft,
                            &a.editor,
                            spelling,
                            point,
                        )))
                    })
                    .max_height(editor_height)
                    .style(theme::transparent_editor)
                    .id(self.editor_id())
                    .placeholder(if self.options().is_empty() {
                        "Your answer…"
                    } else {
                        "Or write your own response"
                    })
                    .size(font_size)
                    .key_binding(move |event| {
                        if let Some(direction) = Direction::from_key_press(&event) {
                            Some(text_editor::Binding::Custom(message(Action::History(
                                direction,
                            ))))
                        } else if word_delete(&event) {
                            Some(text_editor::Binding::Custom(message(Action::DeleteWord)))
                        } else {
                            let binding = text_editor::Binding::from_key_press(event);
                            if !a.after_paste.is_empty()
                                && matches!(
                                    binding,
                                    Some(text_editor::Binding::Copy | text_editor::Binding::Cut)
                                )
                            {
                                Some(text_editor::Binding::Sequence(Vec::new()))
                            } else {
                                binding
                            }
                        }
                    });
                let editor = if dictating {
                    editor
                } else {
                    editor.on_action(move |action| message(Action::Editor(action)))
                };
                let editor = crate::growing_editor::growing_editor(
                    editor,
                    &a.editor,
                    spelling.map(|state| {
                        crate::growing_editor::Spelling::new(state, move |target| {
                            message(Action::Spelling(target))
                        })
                    }),
                    None,
                    move |scroll| message(Action::Scroll(scroll)),
                    |message| match &message.action {
                        Action::Editor(text_editor::Action::Scroll { lines }) => Some(*lines),
                        _ => None,
                    },
                );
                let controls = dictation.view(
                    "Dictate answer",
                    (enabled && self.can_edit_text()).then(|| message(Action::Dictate)),
                    message(Action::FinishDictation),
                );
                let field = row![
                    tip(
                        theme::button(Icon::Pencil.view(14.))
                            .style(theme::text_button)
                            .on_press_maybe(
                                (!dictating).then(|| message(Action::Select(self.options().len())))
                            ),
                        "Write your own response"
                    ),
                    editor,
                ]
                .align_y(iced::Center);
                let advance = theme::button(if last {
                    Icon::Check.label("Submit", 16.)
                } else {
                    Icon::ArrowRight.label("Next", 16.)
                })
                .on_press_maybe(can_advance.then(|| message(Action::Next)))
                .style(theme::text_button);
                let answer_row = if let dictation::Control::Active(state) = dictation {
                    let inset = if state.needs_timer() { 4 } else { 46 };
                    column![
                        field,
                        row![controls, advance]
                            .padding(iced::Padding::ZERO.left(inset).bottom(6))
                            .align_y(iced::Center)
                    ]
                } else {
                    column![field.push(controls).push(advance)]
                };
                let focused = editor_focused.clone();
                panel = panel.push(
                    container(answer_row)
                        .width(Fill)
                        .padding([0, 4])
                        .style(move |theme| theme::answer_row(theme, focused.get())),
                );
            }
        }
        if !self.collapsed && !a.after_paste.is_empty() {
            panel = panel.push(text("Pasting text…").size(12).style(theme::muted));
        } else if last && !self.collapsed && self.importing > 0 {
            panel = panel.push(
                text("Waiting for attachments…")
                    .size(12)
                    .style(theme::muted),
            );
        }
        if let Some(error) = &self.error {
            panel = panel.push(text(error).size(12).style(|t| text::Style {
                color: Some(theme::colors(t).danger),
            }));
        }
        let content = container(panel)
            .padding(12)
            .width(Fill)
            .style(theme::questionnaire)
            .into();
        Element::new(Input {
            content,
            enabled,
            dictating,
            take_focus,
            collapsed: self.collapsed,
            editor_focused,
            editor_id: self.editor_id().into(),
            confirmation: a.replace.is_some(),
            question: self.current,
            id: &self.pending.id,
        })
    }
}
pub fn word_delete(event: &text_editor::KeyPress) -> bool {
    matches!(event.status, text_editor::Status::Focused { .. })
        && match event.key {
            keyboard::Key::Named(Named::Backspace) => {
                event.modifiers.control() && !event.modifiers.alt() && !event.modifiers.logo()
            }
            _ => {
                event.modifiers == keyboard::Modifiers::CTRL
                    && event.key.to_latin(event.physical_key) == Some('w')
            }
        }
}

struct Input<'a> {
    content: Element<'a, Message>,
    enabled: bool,
    dictating: bool,
    take_focus: bool,
    collapsed: bool,
    editor_focused: Rc<Cell<bool>>,
    editor_id: widget::Id,
    confirmation: bool,
    question: usize,
    id: &'a str,
}
struct Focus {
    id: String,
    question: usize,
    focused: bool,
}
impl operation::Focusable for Focus {
    fn is_focused(&self) -> bool {
        self.focused
    }
    fn focus(&mut self) {
        self.focused = true;
    }
    fn unfocus(&mut self) {
        self.focused = false;
    }
}

impl Input<'_> {
    fn sync_editor_focus(
        &mut self,
        tree: &mut Tree,
        layout: Layout<'_>,
        renderer: &iced::Renderer,
    ) {
        let mut query = operation::focusable::is_focused(self.editor_id.clone());
        self.content.as_widget_mut().operate(
            &mut tree.children[0],
            layout,
            renderer,
            &mut operation::black_box(&mut query),
        );
        let focused = matches!(query.finish(), operation::Outcome::Some(true));
        if focused || self.dictating {
            tree.state.downcast_mut::<Focus>().focused = false;
        }
        self.editor_focused
            .set(self.enabled && !self.dictating && focused);
    }
}
impl Widget<Message, Theme, iced::Renderer> for Input<'_> {
    fn tag(&self) -> tree::Tag {
        tree::Tag::of::<Focus>()
    }
    fn state(&self) -> tree::State {
        tree::State::new(Focus {
            id: self.id.into(),
            question: self.question,
            focused: self.take_focus,
        })
    }
    fn children(&self) -> Vec<Tree> {
        vec![Tree::new(&self.content)]
    }
    fn diff(&self, tree: &mut Tree) {
        let state = tree.state.downcast_mut::<Focus>();
        if state.id != self.id || state.question != self.question {
            tree.children[0] = Tree::new(&self.content);
            *state = Focus {
                id: self.id.into(),
                question: self.question,
                focused: if state.id == self.id {
                    state.focused
                } else {
                    self.take_focus
                },
            };
        }
        tree.diff_children(std::slice::from_ref(&self.content));
    }
    fn size(&self) -> Size<Length> {
        self.content.as_widget().size()
    }
    fn layout(
        &mut self,
        tree: &mut Tree,
        renderer: &iced::Renderer,
        limits: &layout::Limits,
    ) -> layout::Node {
        let node = self
            .content
            .as_widget_mut()
            .layout(&mut tree.children[0], renderer, limits);
        self.sync_editor_focus(tree, Layout::new(&node), renderer);
        node
    }
    fn operate(
        &mut self,
        tree: &mut Tree,
        layout: Layout<'_>,
        renderer: &iced::Renderer,
        operation: &mut dyn Operation,
    ) {
        operation.focusable(
            Some(&"questionnaire-panel".into()),
            layout.bounds(),
            tree.state.downcast_mut::<Focus>(),
        );
        self.content
            .as_widget_mut()
            .operate(&mut tree.children[0], layout, renderer, operation);
        self.sync_editor_focus(tree, layout, renderer);
    }
    fn update(
        &mut self,
        tree: &mut Tree,
        event: &Event,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        renderer: &iced::Renderer,
        clipboard: &mut dyn Clipboard,
        shell: &mut Shell<'_, Message>,
        viewport: &Rectangle,
    ) {
        let focus = tree.state.downcast_mut::<Focus>();
        if let Event::Mouse(mouse::Event::ButtonPressed(_)) = event {
            focus.focused = cursor.is_over(layout.bounds());
        }
        if matches!(event, Event::Keyboard(_) | Event::InputMethod(_)) {
            if !self.enabled
                || self.dictating
                || self.collapsed
                || !(focus.focused || self.editor_focused.get())
            {
                return;
            }
            if let Event::Keyboard(keyboard::Event::KeyPressed {
                key,
                modifiers,
                physical_key,
                ..
            }) = event
            {
                let plain = !modifiers.control() && !modifiers.alt() && !modifiers.logo();
                let action = if self.confirmation {
                    match key.as_ref() {
                        keyboard::Key::Named(Named::Tab | Named::ArrowLeft | Named::ArrowRight) => {
                            Some(Action::SwitchConfirmation)
                        }
                        keyboard::Key::Named(Named::Enter) => Some(Action::Confirm),
                        _ => None,
                    }
                } else if crate::ui::paste_shortcut(key, *physical_key, *modifiers) {
                    Some(Action::Paste {
                        editor: self.editor_focused.get(),
                    })
                } else if plain {
                    match key.as_ref() {
                        keyboard::Key::Named(Named::Tab) => Some(if modifiers.shift() {
                            Action::Back
                        } else {
                            Action::Next
                        }),
                        keyboard::Key::Named(Named::Enter) if !modifiers.shift() => {
                            Some(Action::Next)
                        }
                        keyboard::Key::Named(Named::ArrowDown) if !self.editor_focused.get() => {
                            Some(Action::Move(true))
                        }
                        keyboard::Key::Named(Named::ArrowUp) if !self.editor_focused.get() => {
                            Some(Action::Move(false))
                        }
                        keyboard::Key::Character("e" | "E") if !self.editor_focused.get() => {
                            Some(Action::EditSelected)
                        }
                        keyboard::Key::Character(digit) if !self.editor_focused.get() => digit
                            .parse::<usize>()
                            .ok()
                            .filter(|n| *n <= 9)
                            .map(|n| Action::Select(if n == 0 { 9 } else { n - 1 })),
                        _ => None,
                    }
                } else {
                    None
                };
                if let Some(action) = action {
                    shell.publish(Message {
                        question: self.question,
                        action,
                    });
                    shell.capture_event();
                    return;
                }
            }
            if self.confirmation {
                shell.capture_event();
                return;
            }
        }
        self.content.as_widget_mut().update(
            &mut tree.children[0],
            event,
            layout,
            cursor,
            renderer,
            clipboard,
            shell,
            viewport,
        );
        if matches!(
            event,
            Event::Mouse(mouse::Event::ButtonPressed(_))
                | Event::Keyboard(_)
                | Event::Window(iced::window::Event::Unfocused)
        ) {
            self.sync_editor_focus(tree, layout, renderer);
        }
    }
    fn mouse_interaction(
        &self,
        tree: &Tree,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        viewport: &Rectangle,
        renderer: &iced::Renderer,
    ) -> mouse::Interaction {
        self.content.as_widget().mouse_interaction(
            &tree.children[0],
            layout,
            cursor,
            viewport,
            renderer,
        )
    }
    fn draw(
        &self,
        tree: &Tree,
        renderer: &mut iced::Renderer,
        theme: &Theme,
        style: &renderer::Style,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        viewport: &Rectangle,
    ) {
        self.content.as_widget().draw(
            &tree.children[0],
            renderer,
            theme,
            style,
            layout,
            cursor,
            viewport,
        );
    }
    fn overlay<'a>(
        &'a mut self,
        tree: &'a mut Tree,
        layout: Layout<'a>,
        renderer: &iced::Renderer,
        viewport: &Rectangle,
        translation: Vector,
    ) -> Option<overlay::Element<'a, Message, Theme, iced::Renderer>> {
        self.content.as_widget_mut().overlay(
            &mut tree.children[0],
            layout,
            renderer,
            viewport,
            translation,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use iced::advanced::widget::operation::focusable;
    use iced_runtime::{UserInterface, user_interface};
    use std::sync::Arc;

    fn draft() -> Draft {
        Draft::new(Pending { id: "fixture".into(), request: Arc::new(radar_core::questionnaire::Request::parse(r#"{"questions":[{"id":"platform","question":"Choose a platform","kind":"select","options":["A website","A mobile app","A command-line tool"]},{"id":"constraints","question":"Describe constraints","kind":"text"}]}"#).unwrap()) }, None)
    }
    fn apply(draft: &mut Draft, action: Action) -> Update {
        draft.update(Message {
            question: draft.current,
            action,
        })
    }
    fn paste(draft: &mut Draft, text: &str) {
        apply(
            draft,
            Action::Editor(text_editor::Action::Edit(text_editor::Edit::Paste(
                Arc::new(text.into()),
            ))),
        );
    }
    fn key(key: keyboard::Key, modifiers: keyboard::Modifiers, text: Option<&str>) -> Event {
        Event::Keyboard(keyboard::Event::KeyPressed {
            modified_key: key.clone(),
            key,
            physical_key: keyboard::key::Physical::Unidentified(
                keyboard::key::NativeCode::Unidentified,
            ),
            location: keyboard::Location::Standard,
            modifiers,
            text: text.map(Into::into),
            repeat: false,
        })
    }
    fn events(draft: &mut Draft, enabled: bool, events: &[Event], outside: bool) -> Vec<Message> {
        let mut renderer = crate::test_renderer::new(14.);
        let messages = {
            let mut ui = UserInterface::build(
                draft.view(None, 14., 360., dictation::Control::Ready, enabled, true),
                Size::new(600., 500.),
                user_interface::Cache::new(),
                &mut renderer,
            );
            if let Some(target) = draft.focus_target() {
                ui.operate(&renderer, &mut focusable::focus(target));
            }
            if outside {
                ui.update(
                    &[Event::Mouse(mouse::Event::ButtonPressed(
                        mouse::Button::Left,
                    ))],
                    mouse::Cursor::Available(iced::Point::new(599., 499.)),
                    &mut renderer,
                    &mut iced::advanced::clipboard::Null,
                    &mut Vec::new(),
                );
            }
            let mut messages = vec![];
            ui.update(
                events,
                mouse::Cursor::Unavailable,
                &mut renderer,
                &mut iced::advanced::clipboard::Null,
                &mut messages,
            );
            messages
        };
        for message in &messages {
            draft.update(message.clone());
        }
        messages
    }

    #[test]
    fn questionnaire_keeps_the_caret_visible_while_typing() {
        use iced::advanced::text::{Editor as _, editor::Selection};
        use text_editor::{Action as Native, Edit, Motion};

        let mut draft = draft();
        let mut renderer = crate::test_renderer::new(14.);
        let mut cache = user_interface::Cache::new();
        paste(
            &mut draft,
            &"The answer should wrap in a narrow panel. ".repeat(6),
        );
        apply(&mut draft, Action::Editor(Native::Select(Motion::Left)));
        for edit in [Edit::Insert('!'), Edit::Enter, Edit::Insert('A')] {
            apply(&mut draft, Action::Editor(Native::Edit(edit)));
            cache = UserInterface::build(
                draft.view(None, 14., 360., dictation::Control::Ready, true, true),
                Size::new(350., 500.),
                cache,
                &mut renderer,
            )
            .into_cache();
            draft.editor().with_editor(|editor| {
                let Selection::Caret(caret) = editor.selection() else {
                    panic!("missing caret")
                };
                let middle = caret.y + editor.buffer().metrics().line_height / 2.;
                assert!((0.0..editor.bounds().height).contains(&middle));
            });
        }
    }

    #[test]
    fn questionnaire_option_hover_and_edit_share_surface_but_not_clicks() {
        struct OptionBounds(Option<Rectangle>);
        impl Operation for OptionBounds {
            fn traverse(&mut self, operate: &mut dyn FnMut(&mut dyn Operation)) {
                operate(self);
            }
            fn container(&mut self, id: Option<&widget::Id>, bounds: Rectangle) {
                if id == Some(&widget::Id::from("questionnaire-option-fixture-0")) {
                    self.0 = Some(bounds);
                }
            }
        }

        let draft = draft();
        let mut renderer = crate::test_renderer::new(14.);
        let mut ui = UserInterface::build(
            draft.view(None, 14., 360., dictation::Control::Ready, true, true),
            Size::new(600., 500.),
            user_interface::Cache::new(),
            &mut renderer,
        );
        let mut bounds = OptionBounds(None);
        ui.operate(&renderer, &mut bounds);
        let bounds = bounds.0.expect("first option is laid out");
        let label = iced::Point::new(bounds.x + 60., bounds.center_y());
        let edit = iced::Point::new(bounds.x + bounds.width - 20., bounds.center_y());

        for (point, editing) in [(label, false), (edit, true)] {
            let mut messages = vec![];
            ui.update(
                &[
                    Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left)),
                    Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left)),
                ],
                mouse::Cursor::Available(point),
                &mut renderer,
                &mut iced::advanced::clipboard::Null,
                &mut messages,
            );
            assert_eq!(messages.len(), 1, "Edit must not also select the option");
            assert_eq!(messages[0].question, 0);
            assert!(matches!(
                (&messages[0].action, editing),
                (Action::Edit(0), true) | (Action::Select(0), false)
            ));
        }
    }

    #[derive(Default)]
    struct EditorBounds {
        id: String,
        bounds: Option<iced::Rectangle>,
    }
    impl iced::advanced::widget::Operation for EditorBounds {
        fn traverse(&mut self, visit: &mut dyn FnMut(&mut dyn iced::advanced::widget::Operation)) {
            visit(self);
        }
        fn focusable(
            &mut self,
            id: Option<&iced::advanced::widget::Id>,
            bounds: iced::Rectangle,
            _: &mut dyn iced::advanced::widget::operation::Focusable,
        ) {
            if id.is_some_and(|id| id == &iced::advanced::widget::Id::from(self.id.clone())) {
                self.bounds = Some(bounds);
            }
        }
    }

    #[test]
    fn questionnaire_inline_field_focus_routes_typing_and_preserves_the_draft() {
        let mut draft = draft();
        let mut renderer = crate::test_renderer::new(14.);
        let mut cache = user_interface::Cache::new();
        let mut first_bounds = None;
        for stage in 0..3 {
            let mut ui = UserInterface::build(
                draft.view(None, 14., 360., dictation::Control::Ready, true, true),
                Size::new(340., 500.),
                cache,
                &mut renderer,
            );
            let mut editor = EditorBounds {
                id: draft.editor_id(),
                ..Default::default()
            };
            ui.operate(&renderer, &mut editor);
            let bounds = editor
                .bounds
                .expect("editor visible even before selecting an answer");
            assert_eq!(*first_bounds.get_or_insert(bounds), bounds);
            let mut messages = vec![];
            let point = if stage == 2 {
                iced::Point::new(1., bounds.center_y())
            } else {
                iced::Point::new(bounds.center_x() + stage as f32 * 24., bounds.center_y())
            };
            ui.update(
                &[
                    Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left)),
                    Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left)),
                    key(
                        keyboard::Key::Character("2".into()),
                        keyboard::Modifiers::empty(),
                        Some("2"),
                    ),
                ],
                mouse::Cursor::Available(point),
                &mut renderer,
                &mut iced::advanced::clipboard::Null,
                &mut messages,
            );
            cache = ui.into_cache();
            for message in messages {
                draft.update(message);
            }
            if stage == 0 {
                assert_eq!(draft.value(0).as_deref(), Some("2"));
                apply(&mut draft, Action::Select(0));
                assert_eq!(draft.value(0).as_deref(), Some("A website"));
            } else if stage == 1 {
                assert_eq!(draft.value(0).as_deref(), Some("22"));
            } else {
                assert_eq!(draft.value(0).as_deref(), Some("A mobile app"));
                assert_eq!(draft.answers[0].editor.text(), "22");
            }
        }
    }

    #[test]
    fn questionnaire_navigation_edit_confirmation_and_unbounded_answers() {
        let mut d = draft();
        assert!(!d.answered(0));
        apply(&mut d, Action::Next);
        assert_eq!(d.current, 0);
        assert!(d.error.is_some());
        apply(&mut d, Action::Select(1));
        apply(&mut d, Action::ContextClick(iced::Point::ORIGIN));
        apply(&mut d, Action::Editor(text_editor::Action::SelectAll));
        d.start_text_paste(0);
        d.finish_text_paste(0);
        assert_eq!(d.value(0).as_deref(), Some("A mobile app"));
        apply(&mut d, Action::EditSelected);
        assert_eq!(d.value(0).as_deref(), Some("A mobile app"));
        assert_eq!(d.current, 0, "Edit must not advance");
        paste(&mut d, " with offline mode");
        apply(&mut d, Action::Edit(0));
        assert!(d.answers[0].replace.is_some());
        events(
            &mut d,
            true,
            &[
                key(
                    keyboard::Key::Character("x".into()),
                    keyboard::Modifiers::empty(),
                    Some("x"),
                ),
                key(
                    keyboard::Key::Named(Named::Enter),
                    keyboard::Modifiers::empty(),
                    None,
                ),
            ],
            false,
        );
        assert_eq!(
            d.value(0).as_deref(),
            Some("A mobile app with offline mode"),
            "Keep draft is the default and typing must not edit it"
        );
        apply(&mut d, Action::Edit(2));
        apply(&mut d, Action::SwitchConfirmation);
        apply(&mut d, Action::Confirm);
        assert_eq!(d.value(0).as_deref(), Some("A command-line tool"));
        apply(&mut d, Action::Next);
        let long = "λ界\\n".repeat(20_000);
        paste(&mut d, &long);
        apply(&mut d, Action::Back);
        assert_eq!(d.value(0).as_deref(), Some("A command-line tool"));
        apply(&mut d, Action::Toggle);
        assert!(d.collapsed);
        assert!(
            events(
                &mut d,
                true,
                &[key(
                    keyboard::Key::Named(Named::Enter),
                    keyboard::Modifiers::empty(),
                    None
                )],
                false
            )
            .is_empty()
        );
        apply(&mut d, Action::Toggle);
        apply(&mut d, Action::Next);
        assert_eq!(
            apply(&mut d, Action::Next).resolution.unwrap(),
            Resolution::Answer(vec![
                SubmittedAnswer {
                    text: "A command-line tool".into(),
                    attachments: vec![]
                },
                SubmittedAnswer {
                    text: long,
                    attachments: vec![]
                }
            ])
        );
    }

    #[test]
    fn questionnaire_history_restores_custom_text_and_selection_after_replace() {
        let mut d = draft();
        let undo = key(
            keyboard::Key::Character("z".into()),
            keyboard::Modifiers::CTRL,
            None,
        );
        let redo = key(
            keyboard::Key::Character("y".into()),
            keyboard::Modifiers::CTRL,
            None,
        );
        apply(&mut d, Action::Edit(0));
        events(&mut d, true, std::slice::from_ref(&undo), false);
        assert!(
            !d.answered(0),
            "undoing an option seed leaves an empty custom answer"
        );
        let custom = "first line\n東京 λ";
        paste(&mut d, custom);
        apply(
            &mut d,
            Action::Editor(text_editor::Action::Select(text_editor::Motion::Left)),
        );
        let cursor = d.answers[0].editor.cursor();
        apply(&mut d, Action::Edit(1));
        assert!(events(&mut d, true, std::slice::from_ref(&undo), false).is_empty());
        apply(&mut d, Action::Replace(true));
        assert_eq!(d.value(0).as_deref(), Some("A mobile app"));
        assert!(events(&mut d, true, std::slice::from_ref(&undo), true).is_empty());
        events(&mut d, true, &[undo], false);
        assert_eq!(d.value(0).as_deref(), Some(custom));
        assert_eq!(d.answers[0].editor.cursor(), cursor);
        events(&mut d, true, &[redo], false);
        assert_eq!(d.value(0).as_deref(), Some("A mobile app"));
    }

    #[test]
    fn questionnaire_histories_follow_answers_not_panel_navigation() {
        let mut d = draft();
        paste(&mut d, "my platform");
        apply(&mut d, Action::Select(0));
        apply(&mut d, Action::History(Direction::Undo));
        assert_eq!(d.value(0).as_deref(), Some("A website"));
        apply(&mut d, Action::Select(3));
        assert_eq!(d.value(0).as_deref(), Some("my platform"));
        apply(&mut d, Action::Next);
        paste(&mut d, "offline only");
        apply(&mut d, Action::DeleteWord);
        assert_eq!(d.value(1).as_deref(), Some("offline "));
        apply(&mut d, Action::Back);
        apply(&mut d, Action::History(Direction::Undo));
        assert!(!d.answered(0));
        apply(&mut d, Action::History(Direction::Redo));
        apply(&mut d, Action::Next);
        apply(&mut d, Action::Toggle);
        apply(&mut d, Action::History(Direction::Undo));
        assert_eq!(d.value(1).as_deref(), Some("offline "));
        apply(&mut d, Action::Toggle);
        apply(&mut d, Action::History(Direction::Undo));
        assert_eq!(
            apply(&mut d, Action::Next).resolution.unwrap(),
            Resolution::Answer(vec![
                SubmittedAnswer {
                    text: "my platform".into(),
                    attachments: vec![]
                },
                SubmittedAnswer {
                    text: "offline only".into(),
                    attachments: vec![]
                }
            ])
        );
    }

    #[test]
    fn questionnaire_keyboard_routes_options_text_and_focus_without_double_advancing() {
        let d = draft();
        let mut renderer = crate::test_renderer::new(14.);
        let mut ui = UserInterface::build(
            d.view(None, 14., 360., dictation::Control::Ready, true, false),
            Size::new(600., 500.),
            user_interface::Cache::new(),
            &mut renderer,
        );
        let select = key(
            keyboard::Key::Character("2".into()),
            keyboard::Modifiers::empty(),
            Some("2"),
        );
        let mut messages = vec![];
        ui.update(
            std::slice::from_ref(&select),
            mouse::Cursor::Unavailable,
            &mut renderer,
            &mut iced::advanced::clipboard::Null,
            &mut messages,
        );
        assert!(messages.is_empty());
        ui.update(
            &[Event::Mouse(mouse::Event::ButtonPressed(
                mouse::Button::Left,
            ))],
            mouse::Cursor::Available(iced::Point::new(20., 20.)),
            &mut renderer,
            &mut iced::advanced::clipboard::Null,
            &mut messages,
        );
        ui.update(
            std::slice::from_ref(&select),
            mouse::Cursor::Unavailable,
            &mut renderer,
            &mut iced::advanced::clipboard::Null,
            &mut messages,
        );
        assert!(matches!(
            messages.as_slice(),
            [Message {
                action: Action::Select(1),
                ..
            }]
        ));
        drop(ui);
        let mut d = draft();
        let paste = key(
            keyboard::Key::Character("v".into()),
            keyboard::Modifiers::CTRL,
            None,
        );
        assert!(matches!(
            events(
                &mut d,
                true,
                &[
                    Event::Window(iced::window::Event::Unfocused),
                    Event::Window(iced::window::Event::Focused),
                    paste.clone()
                ],
                false
            )
            .as_slice(),
            [Message {
                action: Action::Paste { editor: false },
                ..
            }]
        ));
        events(&mut d, true, std::slice::from_ref(&select), false);
        assert_eq!(d.value(0).as_deref(), Some("A mobile app"));
        events(
            &mut d,
            true,
            &[key(
                keyboard::Key::Character("e".into()),
                keyboard::Modifiers::empty(),
                Some("e"),
            )],
            false,
        );
        assert!(d.uses_editor());
        assert!(matches!(
            events(&mut d, true, &[paste], false).as_slice(),
            [Message {
                action: Action::Paste { editor: true },
                ..
            }]
        ));
        events(&mut d, true, &[select], false);
        assert_eq!(d.value(0).as_deref(), Some("A mobile app2"));
        events(
            &mut d,
            true,
            &[key(
                keyboard::Key::Named(Named::Enter),
                keyboard::Modifiers::SHIFT,
                None,
            )],
            false,
        );
        assert_eq!(d.value(0).as_deref(), Some("A mobile app2\n"));
        let next = key(
            keyboard::Key::Named(Named::Enter),
            keyboard::Modifiers::empty(),
            None,
        );
        assert!(events(&mut d, false, std::slice::from_ref(&next), false).is_empty());
        assert!(events(&mut d, true, std::slice::from_ref(&next), true).is_empty());
        assert_eq!(events(&mut d, true, &[next], false).len(), 1);
        assert_eq!(d.current, 1);
        events(
            &mut d,
            true,
            &[key(
                keyboard::Key::Named(Named::Tab),
                keyboard::Modifiers::SHIFT,
                None,
            )],
            false,
        );
        assert_eq!(d.current, 0);
    }

    #[test]
    fn questionnaire_both_word_delete_shortcuts_preserve_suffix_selection_and_unicode() {
        for key_name in [
            keyboard::Key::Named(Named::Backspace),
            keyboard::Key::Character("w".into()),
        ] {
            for (value, line, column, selection, expected) in [
                ("prefix foo/bar tail", 0, 14, None, "prefix foo/ tail"),
                ("one\nsecond", 1, 0, None, "onesecond"),
                ("héllo λ界 suffix", 0, 9, Some((0, 7)), "héllo 界 suffix"),
                ("left selected right", 0, 13, Some((0, 5)), "left  right"),
                ("", 0, 0, None, ""),
            ] {
                let mut d = draft();
                apply(&mut d, Action::Select(3));
                d.answers[0].editor = text_editor::Content::with_text(value);
                d.answers[0].editor.move_to(text_editor::Cursor {
                    position: text_editor::Position { line, column },
                    selection: selection
                        .map(|(line, column)| text_editor::Position { line, column }),
                });
                let messages = events(
                    &mut d,
                    true,
                    &[key(key_name.clone(), keyboard::Modifiers::CTRL, None)],
                    false,
                );
                assert!(
                    matches!(
                        messages.as_slice(),
                        [Message {
                            action: Action::DeleteWord,
                            ..
                        }]
                    ),
                    "{messages:?}"
                );
                assert_eq!(
                    d.answers[0].editor.text(),
                    expected,
                    "{key_name:?}: {value}"
                );
            }
        }
    }
}
