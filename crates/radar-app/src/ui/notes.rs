pub(super) mod images;
use super::*;
use crate::editor_history::History;
use crate::growing_editor::{ScrollTo, Spelling, growing_editor};
use iced::widget::column;
use radar_core::store::NoteImage;
use std::time::Instant;

#[derive(Clone, Debug)]
pub enum Input {
    Editor(text_editor::Action),
    Scroll(ScrollTo),
    Correct(spellcheck::Mark, Arc<String>),
    History(Direction),
    DeletePreviousWord,
    Paste,
}

#[derive(Clone, Debug)]
pub enum Action {
    Toggle,
    Autosave(Instant),
    Edit(PathBuf, Input),
    Loaded(PathBuf, u64, Result<String, String>),
    Images(PathBuf, images::Action),
    Saved(PathBuf, u64, Result<(), String>),
    Retry(PathBuf),
}

enum Status {
    Loading,
    LoadFailed(String),
    Clean,
    Dirty(Instant),
    SaveFailed(String),
}

struct Note {
    generation: u64,
    content: text_editor::Content,
    history: History,
    images: images::Strip,
    status: Status,
    saving: bool,
}

#[derive(Default)]
pub(super) struct State {
    active: Option<PathBuf>,
    generation: u64,
    paste_id: u64,
    pub(super) copied_images: HashMap<NoteImage, Instant>,
    notes: HashMap<PathBuf, Note>,
}

impl State {
    pub(super) fn active_note(&self) -> Option<(&Path, u64)> {
        let path = self.active.as_deref()?;
        Some((path, self.notes[path].generation))
    }

    pub(super) fn image_io_pending(&self) -> bool {
        self.notes.values().any(|n| n.images.writing())
    }

    pub(super) fn reading_clipboard(&self) -> bool {
        self.notes.values().any(|note| note.images.reading())
    }

    pub(super) fn text_paste_pending(&self) -> bool {
        self.active
            .as_ref()
            .is_some_and(|path| self.notes[path].images.text_paste_pending())
    }

    pub(super) fn cancel_image_confirmation(&mut self) -> bool {
        self.active
            .as_ref()
            .and_then(|p| self.notes.get_mut(p))
            .and_then(|note| note.images.confirm.take())
            .is_some()
    }

    pub(super) fn needs_autosave(&self) -> bool {
        self.notes
            .values()
            .any(|n| !n.saving && matches!(n.status, Status::Dirty(_)))
    }

    pub(super) fn unsaved(&self) -> Vec<(PathBuf, String)> {
        self.notes
            .iter()
            .filter(|(_, n)| {
                n.saving || matches!(n.status, Status::Dirty(_) | Status::SaveFailed(_))
            })
            .map(|(p, n)| (p.clone(), n.content.text()))
            .collect()
    }
}

impl App {
    pub(super) fn cancel_note_reads(&mut self, project: Option<&Path>) {
        let pending: Vec<_> = self
            .notes
            .notes
            .iter_mut()
            .filter(|(path, note)| project.is_none_or(|p| p == *path) && note.images.reading())
            .map(|(path, note)| (path.clone(), note.images.cancel_reads()))
            .collect();
        for (path, edits) in pending {
            for edit in edits {
                self.edit_note(&path, edit);
            }
        }
    }

    pub(super) fn forget_note(&mut self, project: &Path) {
        self.notes.notes.remove(project);
        if self.notes.active.as_deref() == Some(project) {
            self.notes.active = None;
            self.spellcheck.notes.clear();
        }
    }

    pub(super) fn edit_note(&mut self, path: &Path, action: Input) {
        let note = self.notes.notes.get_mut(path).expect("note to edit");
        note.images.confirm = None;
        let change = match action {
            Input::Editor(action) => note.history.perform(&mut note.content, action),
            Input::Scroll(scroll) => {
                scroll.apply(&mut note.content);
                None
            }
            Input::Correct(mark, word) => {
                Some(note.history.correct(&mut note.content, &mark, word))
            }
            Input::DeletePreviousWord => note.history.delete_word(&mut note.content),
            Input::Paste => unreachable!("handled as a clipboard request"),
            Input::History(dir) => note
                .history
                .replay(&mut note.content, dir)
                .then(spellcheck::Recheck::default),
        };
        if change.is_some() {
            note.status = Status::Dirty(Instant::now() + Duration::from_millis(500));
        }
        if self.notes.active.as_deref() == Some(path) {
            self.spellcheck.notes.update(&note.content, change);
        }
    }

    pub(super) fn note_editor(&self) -> Option<(&Path, &text_editor::Content, &History)> {
        let path = self.notes.active.as_deref()?;
        let note = &self.notes.notes[path];
        (!matches!(note.status, Status::Loading | Status::LoadFailed(_))).then_some((
            path,
            &note.content,
            &note.history,
        ))
    }

    pub(super) fn editable_note(&self) -> Option<&text_editor::Content> {
        let (_, content, _) = self.note_editor()?;
        (!self.io_busy && self.notes_editable() && !self.notes.text_paste_pending())
            .then_some(content)
    }

    pub(super) fn correct_note(
        &mut self,
        mark: spellcheck::Mark,
        word: Arc<String>,
    ) -> Task<Message> {
        let path = self.notes.active.clone().expect("marked note");
        self.edit_note(&path, Input::Correct(mark, word));
        widget::operation::focus("project-note")
    }

    pub(super) fn sync_notes(&mut self) {
        let project = self
            .current()
            .filter(|_| self.right_panel == Some(RightPanel::Notes))
            .map(|s| self.catalog.project_origin(&s.project));
        if self.notes.active.as_deref() == project {
            return;
        }
        let next = project.map(Path::to_owned);
        if let Some(old) = std::mem::replace(&mut self.notes.active, next.clone()) {
            self.notes
                .notes
                .get_mut(&old)
                .expect("mounted note")
                .images
                .confirm = None;
            if let Some(closing) = self.closing_panel_mut()
                && closing.panel == RightPanel::Notes
            {
                closing.note = Some(old.clone());
            }
            self.finish_inactive_note(&old);
        }
        if let Some(path) = next
            && !self.notes.notes.contains_key(&path)
        {
            self.load_note(path);
        }
        self.spellcheck.notes.clear();
    }

    fn load_note(&mut self, path: PathBuf) {
        let store = self
            .harness
            .as_ref()
            .expect("selected project")
            .store
            .clone();
        self.notes.generation += 1;
        let generation = self.notes.generation;
        self.notes.notes.insert(
            path.clone(),
            Note {
                generation,
                content: text_editor::Content::new(),
                history: History::default(),
                images: Default::default(),
                status: Status::Loading,
                saving: false,
            },
        );
        let gallery = self.load_note_images(path.clone(), generation);
        self.tasks.push(gallery);
        self.tasks.push(self.io.run_in([Lane::Notes], move || {
            let text = store
                .load_project_note(&path)
                .map_err(|e| format!("Could not load notes: {e:#}"));
            Message::Notes(Action::Loaded(path, generation, text))
        }));
    }

    pub(super) fn release_closed_note(&mut self, path: &Path) {
        if self.notes.active.as_deref() != Some(path)
            && self.notes.notes.get(path).is_some_and(|note| {
                !note.saving
                    && !note.images.busy()
                    && matches!(
                        note.status,
                        Status::Loading | Status::Clean | Status::LoadFailed(_)
                    )
            })
        {
            self.notes.notes.remove(path);
        }
    }

    fn finish_inactive_note(&mut self, path: &Path) {
        let note = &self.notes.notes[path];
        if !note.saving && matches!(note.status, Status::Dirty(_)) {
            self.save_note(path);
        } else if self.closing_panel().and_then(|p| p.note.as_deref()) != Some(path) {
            self.release_closed_note(path);
        }
    }

    fn save_note(&mut self, path: &Path) {
        if self.catalog_save_after_delete.is_some() || self.closing || self.close_requested {
            return;
        }
        let note = self.notes.notes.get_mut(path).expect("note to save");
        let store = self
            .harness
            .as_ref()
            .expect("selected project")
            .store
            .clone();
        let value = note.content.text();
        let generation = note.generation;
        let path = path.to_owned();
        note.saving = true;
        note.status = Status::Clean;
        self.tasks.push(self.io.run_in([Lane::Notes], move || {
            let result = store.save_project_note(&path, &value)
                .map_err(|e| format!("Could not save notes for {}: {e:#}. Your edits are still in Radar; fix storage and retry in Notes.", path.display()));
            Message::Notes(Action::Saved(path, generation, result))
        }));
    }

    fn notes_editable(&self) -> bool {
        self.note_editor_enabled() && self.context_menu.is_none()
    }

    fn note_editor_enabled(&self) -> bool {
        !self.dictating_note()
            && self.modal.is_none()
            && !self.close_requested
            && !self.closing
            && self.catalog_save_after_delete.is_none()
    }

    pub(super) fn note_action(&mut self, action: Action) -> Task<Message> {
        match action {
            Action::Toggle => {
                self.toggle_right_panel(RightPanel::Notes);
                if self.right_panel == Some(RightPanel::Notes) {
                    self.file_completion.dismiss();
                    self.chat_selection.borrow_mut().clear();
                    return widget::operation::focus("project-note");
                }
            }
            Action::Autosave(now) => {
                let due: Vec<_> = self
                    .notes
                    .notes
                    .iter()
                    .filter(|(_, n)| {
                        !n.saving && matches!(n.status, Status::Dirty(deadline) if now >= deadline)
                    })
                    .map(|(p, _)| p.clone())
                    .collect();
                for path in due {
                    self.save_note(&path);
                }
            }
            Action::Edit(path, Input::Paste) => {
                return self.note_image_action(path, images::Action::Paste);
            }
            Action::Images(path, action) => return self.note_image_action(path, action),
            Action::Edit(path, action) => {
                if self.notes_editable()
                    && self
                        .note_editor()
                        .is_some_and(|(active, ..)| active == path)
                {
                    if !matches!(
                        action,
                        Input::Scroll(_) | Input::Editor(text_editor::Action::Scroll { .. })
                    ) && let Some(deferred) = self
                        .notes
                        .notes
                        .get_mut(&path)
                        .unwrap()
                        .images
                        .after_paste()
                    {
                        deferred.push(action);
                    } else {
                        self.edit_note(&path, action);
                    }
                }
            }
            Action::Loaded(path, generation, text) => {
                if let Some(note) = self.notes.notes.get_mut(&path)
                    && note.generation == generation
                {
                    match text {
                        Ok(value) => {
                            note.content = text_editor::Content::with_text(&value);
                            note.status = Status::Clean;
                        }
                        Err(error) => note.status = Status::LoadFailed(error),
                    }
                }
            }
            Action::Saved(path, generation, result) => {
                if let Some(note) = self.notes.notes.get_mut(&path)
                    && note.generation == generation
                {
                    note.saving = false;
                    if let Err(error) = result {
                        if self.notes.active.as_ref() != Some(&path) {
                            self.error = Some(error.clone());
                        }
                        note.status = Status::SaveFailed(error);
                    }
                    if self.notes.active.as_ref() != Some(&path) {
                        self.finish_inactive_note(&path);
                    }
                }
            }
            Action::Retry(path) => {
                if self.notes.active.as_ref() == Some(&path) {
                    match self.notes.notes[&path].status {
                        Status::LoadFailed(_) => self.load_note(path),
                        Status::SaveFailed(_) => self.save_note(&path),
                        _ => {}
                    }
                }
            }
        }
        Task::none()
    }

    pub(super) fn notes_panel(&self) -> Element<'_, Message> {
        let path = self
            .notes
            .active
            .as_ref()
            .or_else(|| self.closing_panel()?.note.as_ref());
        let Some((path, note)) = path.and_then(|path| Some((path, self.notes.notes.get(path)?)))
        else {
            return self
                .panel_container(column![text("Select a project to write notes.").size(13)]);
        };
        let edit = move |input| Message::Notes(Action::Edit(path.clone(), input));
        let spelling = (self.catalog.settings.spellcheck.enabled && self.notes.active.is_some())
            .then_some(&self.spellcheck.notes);
        let mut editor = text_editor(&note.content)
            .on_context_menu(move |point| {
                crate::growing_editor::editor_menu(
                    spellcheck::Field::Notes,
                    &note.content,
                    spelling,
                    point,
                )
                .into()
            })
            .id("project-note")
            .style(|t, status| text_editor::Style {
                placeholder: theme::colors(t).muted,
                ..theme::transparent_editor(t, status)
            })
            .placeholder("Write project notes…")
            .size(self.catalog.settings.font_size)
            .height(Fill);
        let loaded = !matches!(note.status, Status::Loading | Status::LoadFailed(_));
        if loaded && self.note_editor_enabled() {
            editor = editor
                .on_action(move |a| edit(Input::Editor(a)))
                .key_binding(move |event| {
                    if super::paste_key(&event) {
                        Some(text_editor::Binding::Custom(edit(Input::Paste)))
                    } else if questionnaire::word_delete(&event) {
                        Some(text_editor::Binding::Custom(edit(
                            Input::DeletePreviousWord,
                        )))
                    } else if let Some(dir) = Direction::from_key_press(&event) {
                        Some(text_editor::Binding::Custom(edit(Input::History(dir))))
                    } else {
                        crate::editor_history::clipboard_binding(
                            text_editor::Binding::from_key_press(event),
                            note.images.text_paste_pending(),
                        )
                    }
                });
        }
        let editor = growing_editor(
            editor,
            &note.content,
            spelling
                .filter(|_| loaded)
                .map(|document| Spelling::new(document, Message::from)),
            None,
            move |scroll| edit(Input::Scroll(scroll)),
            |message| match message {
                Message::Notes(Action::Edit(
                    _,
                    Input::Editor(text_editor::Action::Scroll { lines }),
                )) => Some(*lines),
                _ => None,
            },
        );
        let mut body = column![editor];
        if loaded {
            if let Some(strip) = note.images.view(path, &self.notes.copied_images) {
                body = body.push(strip);
            }
            if let Some(warning) =
                note.images
                    .warning(path, self.preset().colors.warning, self.panel_width())
            {
                body = body.push(warning);
            }
        }
        match &note.status {
            Status::LoadFailed(e) | Status::SaveFailed(e) => {
                body = body.push(
                    column![
                        text(e).size(13),
                        theme::button("Retry")
                            .on_press(Message::Notes(Action::Retry(path.clone())))
                            .style(secondary)
                    ]
                    .spacing(12)
                    .padding(RIGHT_PANEL_PADDING),
                );
            }
            Status::Loading => {
                body = body.push(
                    container(text("Loading notes…").style(theme::muted).size(12))
                        .padding(RIGHT_PANEL_PADDING),
                );
            }
            _ => {}
        }
        if loaded {
            let control = self.dictation_control(self.dictating_note()).view(
                "Dictate note",
                self.editable_note().map(|_| {
                    Message::Dictate(dictation::Target::Note(path.clone(), note.generation))
                }),
                Message::FinishDictation,
            );
            body = body.push(widget::rule::horizontal(1)).push(
                container(
                    row![]
                        .push(
                            note.images
                                .text_paste_pending()
                                .then(|| text("Pasting…").size(12).style(theme::muted)),
                        )
                        .push(control)
                        .spacing(8)
                        .align_y(iced::Center),
                )
                .padding([0, 10])
                .align_right(Fill)
                .center_y(RAIL_BUTTON_SIZE + 2. * RAIL_PADDING),
            );
        }
        container(body)
            .width(self.panel_width())
            .height(Fill)
            .into()
    }
}
