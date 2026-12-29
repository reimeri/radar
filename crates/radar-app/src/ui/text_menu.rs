use super::*;
use iced::widget::column;
use radar_core::browser::{PageContext, UserCommand as Cmd};
use spellcheck::Field;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Input {
    Modal,
    Key,
    Context(&'static str),
    Threshold,
    Model,
    Search,
    Find,
    Address,
    PageFind,
}

#[derive(Clone, Debug)]
pub struct InputSelection {
    pub(super) field: Input,
    start: usize,
    end: usize,
}

impl Input {
    pub(super) fn target(self, start: usize, end: usize) -> Target {
        Target::Input(InputSelection {
            field: self,
            start,
            end,
        })
    }

    pub(super) fn id(self) -> &'static str {
        match self {
            Self::Modal => "modal-input",
            Self::Key => "api-key",
            Self::Context(id) => id,
            Self::Threshold => "auto-compact",
            Self::Model => "image-model",
            Self::Search => "session-search",
            Self::Find => find::INPUT,
            Self::Address => "browser-location",
            Self::PageFind => "browser-find",
        }
    }

    fn value(self, app: &App) -> Option<&str> {
        match self {
            Self::Modal => Some(&app.modal_input),
            Self::Key => Some(&app.api_key_draft),
            Self::Context(id) => Some(&app.context_limits[id]),
            Self::Threshold => Some(&app.threshold_text),
            Self::Model => Some(&app.settings.images.model),
            Self::Search => app.search_active.then_some(&app.search),
            Self::Find => Some(&app.find.as_ref()?.query),
            Self::Address => Some(&app.browser.location),
            Self::PageFind => app.browser.find.as_deref(),
        }
    }

    fn changed(self, value: String) -> Message {
        match self {
            Self::Modal => Message::ModalInput(value),
            Self::Key => Message::ApiKey(value),
            Self::Context(id) => Message::ModelContext(id, value),
            Self::Threshold => Message::Threshold(value),
            Self::Model => Message::ImageModel(value),
            Self::Search => Message::Search(value),
            Self::Find => Message::Find(find::Action::Query(value)),
            Self::Address => Message::Browser(browser::Action::Location(value)),
            Self::PageFind => Message::Browser(browser::Action::Query(value)),
        }
    }

    pub(super) fn view<'a>(self, placeholder: &str, value: &str) -> widget::TextInput<'a, Message> {
        text_input(placeholder, value)
            .id(self.id())
            .secure(self == Self::Key)
            .on_input(move |value| self.changed(value))
            .on_context_menu(move |start, end| {
                Message::Press(Press::TextMenu(self.target(start, end)))
            })
    }
}

#[derive(Clone, Debug)]
pub enum Target {
    Chat {
        entry: usize,
        selected: bool,
        link: Option<String>,
        part: Option<(copy::Part, Arc<str>)>,
    },
    Editor(Field),
    Input(InputSelection),
    Preview(u64),
    Page(Arc<PageContext>),
}

#[derive(Clone, Debug)]
pub enum Action {
    Copy,
    Cut,
    Paste,
    Pasted(Arc<Target>, Option<String>),
    SelectAll,
    History(Direction),
    Quote,
    Find,
    CopyMessage,
    CopyPart,
    CopyOutput,
    OpenLink,
    OpenInFileManager,
    CopyLink,
    CopyPath,
}

impl Action {
    pub(super) fn shortcut(
        key: &keyboard::Key,
        physical: keyboard::key::Physical,
        modifiers: keyboard::Modifiers,
    ) -> Option<Self> {
        let latin = key.to_latin(physical);
        match (latin, modifiers) {
            (Some('c'), keyboard::Modifiers::CTRL) => Some(Self::Copy),
            (Some('x'), keyboard::Modifiers::CTRL) => Some(Self::Cut),
            (Some('a'), keyboard::Modifiers::CTRL) => Some(Self::SelectAll),
            _ if paste_shortcut(key, physical, modifiers) => Some(Self::Paste),
            _ => Direction::shortcut(latin, modifiers).map(Self::History),
        }
    }
}

type Items = widget::Column<'static, Message>;

pub(super) const ROW_HEIGHT: f32 = 28.;
pub(super) const ROW_GAP: f32 = 4.;

fn menu_button(
    icon: Option<Icon>,
    label: Element<'static, Message>,
    shortcut: &'static str,
) -> widget::Button<'static, Message> {
    let leading = icon.map_or_else(
        || space().width(16).height(16).into(),
        |icon| icon.view(16.),
    );
    theme::button(
        row![leading, label]
            .push((!shortcut.is_empty()).then(|| text(shortcut).size(12)))
            .spacing(8)
            .align_y(iced::Center),
    )
    .width(Fill)
    .height(ROW_HEIGHT)
    .style(theme::text_button)
}

pub(super) fn spelling_item(label: &str, action: Option<Message>) -> Element<'static, Message> {
    menu_button(None, ellipsized_text(label, 14., None), "")
        .on_press_maybe(action)
        .into()
}

fn item(label: &'static str, action: Action, enabled: bool) -> Element<'static, Message> {
    let (icon, shortcut) = match action {
        Action::History(Direction::Undo) => (Icon::Undo2, "Ctrl+Z"),
        Action::History(Direction::Redo) => (Icon::Redo2, "Ctrl+Shift+Z"),
        Action::Cut => (Icon::Scissors, "Ctrl+X"),
        Action::Copy => (Icon::Copy, "Ctrl+C"),
        Action::Paste => (Icon::Paste, "Ctrl+V"),
        Action::SelectAll => (Icon::SelectAll, "Ctrl+A"),
        Action::Quote => (Icon::Quote, ""),
        Action::Find => (Icon::Search, ""),
        Action::OpenLink => (Icon::ArrowUpRight, ""),
        Action::OpenInFileManager => (Icon::FolderOpen, ""),
        Action::CopyMessage
        | Action::CopyPart
        | Action::CopyOutput
        | Action::CopyLink
        | Action::CopyPath => (Icon::Copy, ""),
        Action::Pasted(..) => unreachable!("clipboard response"),
    };
    menu_button(
        Some(icon),
        text(label).size(14).width(Fill).into(),
        shortcut,
    )
    .on_press_maybe(enabled.then_some(Message::TextAction(action)))
    .into()
}

fn history_actions(undo: bool, redo: bool) -> Items {
    column![
        item("Undo", Action::History(Direction::Undo), undo),
        item("Redo", Action::History(Direction::Redo), redo),
        widget::rule::horizontal(1),
    ]
}

fn clipboard_actions(
    mut items: Items,
    cut: bool,
    copy: bool,
    paste: bool,
    select_all: bool,
) -> Items {
    items = items
        .push(item("Cut", Action::Cut, cut))
        .push(item("Copy", Action::Copy, copy));
    paste_actions(items, paste, select_all)
}

fn paste_actions(items: Items, paste: bool, select_all: bool) -> Items {
    items
        .push(item("Paste", Action::Paste, paste))
        .push(widget::rule::horizontal(1))
        .push(item("Select all", Action::SelectAll, select_all))
}

fn file_link(url: &str, project: &Path) -> Option<PathBuf> {
    if url.starts_with('#') {
        return None;
    }
    match link_destination(url, Some(project)) {
        Ok(LinkDestination::File(path, _)) => Some(path),
        _ => None,
    }
}

fn link_actions(items: Items, file: bool, open: bool) -> Items {
    items
        .push(item(
            if file { "Open file" } else { "Open link" },
            Action::OpenLink,
            open,
        ))
        .push(file.then(|| item("Open in file manager", Action::OpenInFileManager, true)))
        .push(item(
            if file {
                "Copy file path"
            } else {
                "Copy link address"
            },
            Action::CopyLink,
            true,
        ))
}

fn page_url(link: &str) -> Option<String> {
    if !link.starts_with("https://") && !link.starts_with("http://") {
        return None;
    }
    radar_core::browser::address(link).ok()
}

impl App {
    pub(super) fn text_target(&self) -> Option<&Arc<Target>> {
        match &self.context_menu {
            Some(ContextMenu::At(MenuTarget::Text(target), _)) => Some(target),
            _ => None,
        }
    }

    pub(super) fn input_menu(&self) -> Option<&InputSelection> {
        match self.text_target()?.as_ref() {
            Target::Input(selection) => Some(selection),
            _ => None,
        }
    }

    pub(super) fn text_menu_open(&self) -> bool {
        matches!(
            self.context_menu,
            Some(ContextMenu::At(
                MenuTarget::Text(_) | MenuTarget::Spelling(..),
                _
            ))
        )
    }

    pub(super) fn dismiss_text_menu(&mut self) {
        if self.text_menu_open() {
            self.context_menu = None;
        }
    }

    pub(super) fn text_target_active(&self, target: &Target) -> bool {
        if self.modal.is_some() {
            return matches!(target, Target::Input(selection) if selection.field == Input::Modal)
                && matches!(
                    self.modal,
                    Some(
                        Modal::Rename(_)
                            | Modal::RenameProject(_)
                            | Modal::AddProject
                            | Modal::Worktree(worktree_removal::Dialog::Remove {
                                backup: true,
                                ..
                            })
                    )
                );
        }
        match target {
            Target::Chat { entry, .. } => self.current().is_some_and(|s| *entry < s.entries.len()),
            Target::Editor(Field::Draft) => {
                !self.io_busy
                    && self.composer_dictation().is_none()
                    && !self.dictating_answer()
                    && self.current().is_some_and(|s| s.child.is_none())
            }
            Target::Editor(Field::Notes) => !self.dictating_note() && self.note_editor().is_some(),
            Target::Input(input) => {
                input.field != Input::Modal && input.field.value(self).is_some()
            }
            Target::Preview(id) => self.preview.as_ref().is_some_and(|p| p.current.id == *id),
            Target::Page(context) => self.page_context_active(context),
        }
    }

    pub(super) fn focus_editor(&self, field: Field) -> Task<Message> {
        match field {
            Field::Notes => widget::operation::focus("project-note"),
            Field::Draft => match &self.active_questionnaire {
                Some(id) => widget::operation::focus(self.questionnaires[id].editor_id()),
                None => widget::operation::focus("composer"),
            },
        }
    }

    pub(super) fn open_text_menu(
        &mut self,
        target: Target,
        position: iced::Point,
    ) -> Task<Message> {
        if !self.text_target_active(&target) {
            return Task::none();
        }
        self.file_completion.dismiss();
        if !matches!(target, Target::Chat { selected: true, .. }) {
            self.chat_selection.borrow_mut().clear();
        }
        let focus = match target {
            Target::Editor(field) => self.focus_editor(field),
            Target::Preview(_) => widget::operation::focus("preview-source"),
            Target::Input(ref selection) => {
                let id = selection.field.id();
                widget::operation::focus(id).chain(widget::operation::select_range(
                    id,
                    selection.start,
                    selection.end,
                ))
            }
            Target::Chat { .. } | Target::Page(_) => Task::none(),
        };
        self.context_menu = Some(ContextMenu::At(
            MenuTarget::Text(Arc::new(target)),
            position,
        ));
        focus
    }

    fn editor_state(
        &self,
        field: Field,
    ) -> (&text_editor::Content, &crate::editor_history::History) {
        match field {
            Field::Notes => {
                let (_, content, history) = self.note_editor().expect("active note");
                (content, history)
            }
            Field::Draft => match &self.active_questionnaire {
                Some(id) => {
                    let draft = &self.questionnaires[id];
                    (draft.editor(), draft.history())
                }
                None => (&self.editor, &self.histories.active),
            },
        }
    }

    pub(super) fn edit_actions(&self, field: Field) -> Items {
        let (content, history) = self.editor_state(field);
        let selected = content.cursor().selection.is_some()
            && (field != Field::Draft
                || self
                    .active_questionnaire
                    .as_ref()
                    .is_none_or(|id| self.questionnaires[id].can_edit_text()));
        let items = history_actions(
            history.available(Direction::Undo),
            history.available(Direction::Redo),
        );
        clipboard_actions(items, selected, selected, true, !content.is_empty())
    }

    pub(super) fn text_actions(&self, target: &Target) -> Items {
        let quote = || {
            item(
                "Quote in prompt",
                Action::Quote,
                self.draft_editable() && !self.imports.text_paste_pending(),
            )
        };
        match target {
            Target::Input(input) => {
                let nonempty = !input.field.value(self).expect("active input").is_empty();
                let selected = input.start != input.end;
                if input.field == Input::Key {
                    paste_actions(column![], true, nonempty)
                } else {
                    clipboard_actions(column![], selected, selected, true, nonempty)
                }
            }
            Target::Page(context) => {
                let selected = !context.selection.is_empty();
                let mut actions = if context.editable {
                    clipboard_actions(
                        history_actions(context.undo, context.redo),
                        context.cut && selected,
                        selected,
                        context.paste,
                        context.select_all,
                    )
                } else if selected {
                    column![
                        item("Copy", Action::Copy, true),
                        quote(),
                        item("Find in page", Action::Find, true),
                        item("Select all", Action::SelectAll, context.select_all),
                    ]
                } else if context.link.is_empty() {
                    column![item("Select all", Action::SelectAll, context.select_all)]
                } else {
                    column![]
                };
                if !context.link.is_empty() {
                    if selected || context.editable {
                        actions = actions.push(widget::rule::horizontal(1));
                    }
                    actions = link_actions(actions, false, page_url(&context.link).is_some());
                }
                actions
            }
            Target::Editor(field) => self.edit_actions(*field),
            Target::Preview(_) => {
                let editor = &self
                    .preview
                    .as_ref()
                    .expect("active preview")
                    .current
                    .editor;
                let selected = editor.cursor().selection.is_some();
                column![
                    item("Copy", Action::Copy, selected),
                    selected.then(quote),
                    item("Select all", Action::SelectAll, !editor.is_empty()),
                    widget::rule::horizontal(1),
                    item("Copy file path", Action::CopyPath, true),
                ]
            }
            Target::Chat {
                entry, link, part, ..
            } => {
                let session = self.current().expect("active conversation");
                let entry = &session.entries[*entry];
                let mut actions = column![];
                if let Some((start, end)) = self.chat_selection.borrow().range() {
                    let searchable = start.entry == end.entry
                        && start.block == end.block
                        && matches!(entry.kind, EntryKind::User { .. } | EntryKind::Reply { .. });
                    actions = column![
                        item("Copy", Action::Copy, true),
                        quote(),
                        searchable.then(|| item("Find in conversation", Action::Find, true)),
                        widget::rule::horizontal(1),
                    ];
                }
                if let Some(url) = link {
                    let file = file_link(url, &session.project).is_some();
                    actions = link_actions(actions, file, true);
                }
                if let Some((part, _)) = part {
                    actions = actions.push(item(part.label(), Action::CopyPart, true));
                }
                if let EntryKind::Tool { output, .. } = &entry.kind {
                    actions.push(item("Copy output", Action::CopyOutput, !output.is_empty()))
                } else {
                    actions.push(item(copy::Part::Message.label(), Action::CopyMessage, true))
                }
            }
        }
    }

    pub(super) fn text_action(&mut self, action: Action) -> Task<Message> {
        if let Action::Pasted(request, _) = &action
            && !self
                .text_target()
                .is_some_and(|active| Arc::ptr_eq(active, request))
        {
            return Task::none();
        }
        if matches!(action, Action::Paste)
            && let Some(target) = self.text_target()
            && (matches!(target.as_ref(), Target::Input(_))
                || matches!(target.as_ref(), Target::Page(ctx) if ctx.editable && ctx.paste))
        {
            let request = target.clone();
            return iced::clipboard::read()
                .map(move |value| Message::TextAction(Action::Pasted(request.clone(), value)));
        }
        let Some(ContextMenu::At(target, _)) = self.context_menu.take() else {
            return Task::none();
        };
        let target = match target {
            MenuTarget::Text(target) if self.text_target_active(&target) => {
                Arc::unwrap_or_clone(target)
            }
            MenuTarget::Spelling(target, _) => Target::Editor(target.revision.field),
            _ => return Task::none(),
        };
        match target {
            Target::Input(selection) => self.input_action(&selection, action),
            Target::Editor(field) => self.editor_action(field, action),
            Target::Page(context) => self.page_action(context, action),
            Target::Preview(id) => {
                let editor = &self
                    .preview
                    .as_ref()
                    .expect("active preview")
                    .current
                    .editor;
                match action {
                    Action::Copy => editor
                        .selection()
                        .map_or_else(Task::none, iced::clipboard::write),
                    Action::Quote => editor
                        .selection()
                        .map_or_else(Task::none, |text| self.quote(text)),
                    Action::SelectAll => self.preview_action(
                        id,
                        preview::Action::Editor(text_editor::Action::SelectAll),
                    ),
                    Action::CopyPath => self.preview_action(id, preview::Action::CopyPath),
                    _ => Task::none(),
                }
            }
            Target::Chat {
                entry, link, part, ..
            } => {
                let session = self.current().expect("active conversation");
                let entry = &session.entries[entry];
                match action {
                    Action::Copy => self.update_inner(Message::CopySelection),
                    Action::Quote => self
                        .chat_text()
                        .map_or_else(Task::none, |text| self.quote(text)),
                    Action::Find => {
                        let Some(query) = self.chat_text() else {
                            return Task::none();
                        };
                        let focus = self.find_action(find::Action::Open);
                        Task::batch([focus, self.find_action(find::Action::Query(query))])
                    }
                    Action::CopyPart | Action::CopyMessage => {
                        let (part, source) = if matches!(action, Action::CopyPart) {
                            let (part, source) = part.expect("targeted transcript part");
                            (part, source.to_string())
                        } else {
                            (copy::Part::Message, entry.text.clone())
                        };
                        self.update_inner(Message::CopyTranscript {
                            entry_id: entry.id.clone(),
                            part,
                            source,
                        })
                    }
                    Action::CopyOutput => {
                        let EntryKind::Tool { output, .. } = &entry.kind else {
                            return Task::none();
                        };
                        iced::clipboard::write(output.clone())
                    }
                    Action::OpenLink => {
                        self.update_inner(Message::Link(link.expect("targeted link")))
                    }
                    Action::OpenInFileManager => {
                        let url = link.expect("targeted link");
                        let path = file_link(&url, &session.project).expect("targeted file link");
                        Task::perform(open_in_file_manager(path), Message::External)
                    }
                    Action::CopyLink => {
                        let url = link.expect("targeted link");
                        let text = file_link(&url, &session.project)
                            .map_or(url, |path| path.display().to_string());
                        iced::clipboard::write(text)
                    }
                    _ => Task::none(),
                }
            }
        }
    }

    fn page_action(&mut self, context: Arc<PageContext>, action: Action) -> Task<Message> {
        use browser::Action as Page;
        let selected = !context.selection.is_empty();
        let command = match action {
            Action::Copy if selected => Cmd::Copy,
            Action::Cut if context.editable && context.cut && selected => Cmd::Cut,
            Action::History(Direction::Undo) if context.editable && context.undo => Cmd::Undo,
            Action::History(Direction::Redo) if context.editable && context.redo => Cmd::Redo,
            Action::SelectAll if context.select_all => Cmd::SelectAll,
            Action::Pasted(_, Some(text)) if context.editable && context.paste => {
                Cmd::Text { text }
            }
            Action::Quote if selected && !context.editable => {
                return self.quote(context.selection.to_string());
            }
            Action::Find if selected && !context.editable => {
                let focus = self.browser_action(Page::FindFocus);
                let search = self.browser_action(Page::Query(context.selection.to_string()));
                return Task::batch([
                    focus.chain(widget::operation::select_all("browser-find")),
                    search,
                ]);
            }
            Action::CopyLink => return iced::clipboard::write(context.link.clone()),
            Action::OpenLink => {
                let Some(url) = page_url(&context.link) else {
                    return Task::none();
                };
                return self.browser_action(Page::Nav(Cmd::Navigate { url }));
            }
            _ => return Task::none(),
        };
        self.browser_action(Page::Edit(command, context))
    }

    fn input_action(&mut self, selection: &InputSelection, action: Action) -> Task<Message> {
        let InputSelection {
            field: input,
            start,
            end,
        } = *selection;
        if matches!(action, Action::SelectAll) {
            return widget::operation::select_all(input.id());
        }
        let mut value = text_input::Value::new(input.value(self).expect("active input"));
        let (start, end) = (start.min(end), start.max(end));
        let clipboard = match &action {
            Action::Copy | Action::Cut if input != Input::Key && start < end => {
                let write = iced::clipboard::write(value.select(start, end).to_string());
                if matches!(action, Action::Copy) {
                    return write;
                }
                write
            }
            Action::Pasted(.., Some(_)) => Task::none(),
            _ => return Task::none(),
        };
        value.remove_many(start, end);
        let mut cursor = start;
        if let Action::Pasted(.., Some(text)) = action {
            let text = text_input::Value::new(
                &text.chars().filter(|c| !c.is_control()).collect::<String>(),
            );
            cursor += text.len();
            value.insert_many(start, text);
        }
        Task::batch([
            clipboard,
            self.update_inner(input.changed(value.to_string())),
            widget::operation::move_cursor_to(input.id(), cursor),
        ])
    }

    fn editor_action(&mut self, field: Field, action: Action) -> Task<Message> {
        use text_editor::{Action as Edit, Edit::Delete};
        let mut clipboard = Task::none();
        let edit = match action {
            Action::Copy | Action::Cut => {
                if field == Field::Draft
                    && self
                        .active_questionnaire
                        .as_ref()
                        .is_some_and(|id| !self.questionnaires[id].can_edit_text())
                {
                    return Task::none();
                }
                let Some(text) = self.editor_state(field).0.selection() else {
                    return Task::none();
                };
                clipboard = iced::clipboard::write(text);
                if matches!(action, Action::Copy) {
                    return clipboard;
                }
                Some(Edit::Edit(Delete))
            }
            Action::SelectAll => Some(Edit::SelectAll),
            Action::Paste | Action::History(_) => None,
            _ => return Task::none(),
        };
        let message = if field == Field::Notes {
            let path = self.note_editor().expect("active note").0.to_owned();
            let input = match action {
                Action::History(dir) => notes::Input::History(dir),
                Action::Paste => notes::Input::Paste,
                _ => notes::Input::Editor(edit.expect("editor action")),
            };
            Message::Notes(notes::Action::Edit(path, input))
        } else if let Some(id) = &self.active_questionnaire {
            let action = match action {
                Action::History(dir) => questionnaire::Action::History(dir),
                Action::Paste => questionnaire::Action::Paste { editor: true },
                _ => questionnaire::Action::Editor(edit.expect("editor action")),
            };
            Message::Questionnaire(
                id.clone(),
                questionnaire::Message {
                    question: self.questionnaires[id].current,
                    action,
                },
            )
        } else {
            match action {
                Action::History(dir) => Message::ComposerHistory(dir),
                Action::Paste => Message::Paste,
                _ => Message::Editor(edit.expect("editor action")),
            }
        };
        Task::batch([clipboard, self.update_inner(message)])
    }

    fn quote(&mut self, text: String) -> Task<Message> {
        if !self.composer_available() || self.imports.text_paste_pending() {
            return Task::none();
        }
        let mut quote = String::new();
        if !self.editor.is_empty() {
            let trailing = self.editor.with_editor(|editor| {
                editor
                    .buffer()
                    .lines
                    .iter()
                    .rev()
                    .take(2)
                    .take_while(|line| line.text().is_empty())
                    .count()
            });
            quote.push_str(&"\n".repeat(2 - trailing));
        }
        for line in text.lines() {
            quote.push_str("> ");
            quote.push_str(line);
            quote.push('\n');
        }
        quote.push('\n');
        self.cancel_import_send("Pending send cancelled because you edited the draft.");
        self.histories
            .active
            .transaction(&mut self.editor, |editor| {
                editor.perform(text_editor::Action::Move(text_editor::Motion::DocumentEnd));
                editor.perform(text_editor::Action::Edit(text_editor::Edit::Paste(
                    quote.into(),
                )));
            });
        self.file_completion.edited(&self.editor);
        self.composer_edited(spellcheck::Recheck::default());
        self.chat_selection.borrow_mut().clear();
        widget::operation::focus("composer")
    }
}
