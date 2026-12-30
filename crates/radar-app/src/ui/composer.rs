use super::*;
use std::borrow::Cow;

pub(super) struct Draft {
    message: UserMessage,
    pastes: Vec<std::ops::Range<usize>>,
}

impl Draft {
    pub(super) fn save(self, session: &mut Session) {
        session.set_draft(self.message);
        Arc::make_mut(&mut session.draft).collapsed_pastes = self.pastes;
    }
}

impl App {
    pub(super) fn sending_message(&self) -> bool {
        self.current()
            .is_some_and(|s| self.sending.contains_key(&s.id))
    }

    pub(super) fn sending_new(&self) -> bool {
        self.sending.values().any(|key| *key == DraftKey::New)
    }

    pub(super) fn take_draft(&mut self) -> Option<(String, Draft)> {
        if !self.draft_dirty {
            return None;
        }
        let id = self.selected.clone()?;
        self.draft_dirty = false;
        Some((id, self.composer_draft()))
    }
    pub(super) fn queue_new_draft_save(&mut self, draft: NewSessionDraft) {
        let Some(h) = &self.harness else {
            return;
        };
        if let Some(previous) = &self.saving_new_draft {
            previous.cancel.store(true, Ordering::Release);
        }
        self.draft_save_serial += 1;
        let generation = self.draft_save_serial;
        let cancel = Arc::new(AtomicBool::new(false));
        self.saving_new_draft = Some(DraftSave {
            generation,
            cancel: cancel.clone(),
        });
        let h = h.clone();
        self.tasks.push(self.io.run_in([Lane::NewDraft], move || {
            if cancel.load(Ordering::Acquire) {
                return Message::NewDraftSaved(generation, Ok(()));
            }
            Message::NewDraftSaved(
                generation,
                h.store.save_new_draft_background(&draft).map_err(|e| {
                    format!("Could not save new-session draft: {e:#}. Keep Radar open and retry after fixing storage.")
                }),
            )
        }));
    }
    pub(super) fn queue_session_draft_save(&mut self, id: String, draft: Draft) {
        let Some(h) = &self.harness else {
            return;
        };
        if let Some(previous) = self.saving_session_drafts.get(&id) {
            previous.cancel.store(true, Ordering::Release);
        }
        self.draft_save_serial += 1;
        let generation = self.draft_save_serial;
        let cancel = Arc::new(AtomicBool::new(false));
        self.saving_session_drafts.insert(
            id.clone(),
            DraftSave {
                generation,
                cancel: cancel.clone(),
            },
        );
        let h = h.clone();
        let task = self.io.run_in([Lane::Family(h.family_id(&id))], move || {
            if cancel.load(Ordering::Acquire) {
                return Message::DraftSaved(id, generation, Ok(()));
            }
            let result = h.edit_background(&id, |s| draft.save(s)).map_err(|e| {
                format!(
                    "Could not save draft: {e:#}. Keep Radar open and retry after fixing storage."
                )
            });
            Message::DraftSaved(id, generation, result)
        });
        self.tasks.push(task);
    }
    pub(super) fn save_draft(&mut self) {
        if self.io_busy {
            return;
        }
        if self.new_draft_dirty && self.saving_new_draft.is_none() && !self.sending_new() {
            let draft = self.new_draft.clone();
            self.new_draft_dirty = false;
            self.queue_new_draft_save(draft);
        }
        if self
            .selected
            .as_ref()
            .is_some_and(|id| !self.saving_session_drafts.contains_key(id))
            && let Some((id, draft)) = self.take_draft()
        {
            self.queue_session_draft_save(id, draft);
        }
    }
    pub(super) fn restore_draft(&mut self) {
        let workspace = self
            .current()
            .filter(|s| s.child.is_none())
            .map(|s| (s.id.clone(), s.project.clone()));
        let cache = if let Some(dir) = &self.smoke_dir {
            dir.join("file-cache")
        } else {
            radar_core::file_index::cache_dir()
        };
        if let Err(error) = self.file_completion.workspace(workspace, cache) {
            self.error = Some(format!("Could not start file search: {error:#}"));
        }
        let (text, ranges, attachments): (&str, &[_], &[_]) = if self.draft_session.is_some() {
            let draft = &self.new_draft;
            (&draft.message, &draft.collapsed_pastes, &draft.attachments)
        } else if let Some(session) = &self.current_session {
            let draft = &session.draft;
            (&draft.text, &draft.collapsed_pastes, &draft.attachments)
        } else {
            ("", &[], &[])
        };
        let (mut editor, pastes) = crate::pastes::Pastes::restore(text, ranges);
        self.imports.last_paste = None;
        let owner = self.draft_key();
        self.histories
            .switch(&self.editor, owner, &mut editor, pastes);
        self.editor = editor;
        self.file_completion.scan_skills(&self.editor);
        self.attachment_epoch += 1;
        self.attachments = attachments.to_vec();
        self.draft_dirty = false;
        if self.active_questionnaire.is_none() {
            self.spellcheck.draft.clear();
        }
        self.prepare_visible();
    }
    pub(super) fn spelling_editor(
        &self,
        field: spellcheck::Field,
    ) -> Option<&text_editor::Content> {
        if field == spellcheck::Field::Notes {
            return self.editable_note();
        }
        if let Some(id) = &self.active_questionnaire {
            let draft = &self.questionnaires[id];
            (self.editor_available() && !self.dictating_answer() && draft.can_edit_text())
                .then(|| draft.editor())
        } else {
            (self.composer_available() && !self.imports.text_paste_pending())
                .then_some(&self.editor)
        }
    }
    pub(super) fn apply_composer_change(&mut self, change: EditorChange) {
        self.imports.last_paste = None;
        let recheck = self.histories.active.apply(&mut self.editor, change);
        if let Some(change) = recheck {
            self.file_completion.edited(&self.editor);
            self.composer_edited(change);
        } else {
            self.file_completion.cursor_moved(&self.editor);
            if self.active_questionnaire.is_none() {
                self.spellcheck.draft.update(&self.editor, None);
            }
        }
    }
    pub(super) fn composer_edited(&mut self, change: spellcheck::Recheck) {
        self.dismiss_prediction();
        self.imports.last_paste = None;
        if self.active_questionnaire.is_none() {
            self.spellcheck.draft.update(&self.editor, Some(change));
        }
        if self.draft_session.is_some() {
            (self.new_draft.message, self.new_draft.collapsed_pastes) =
                self.histories.active.pastes.expanded(&self.editor);
            self.new_draft_dirty = true;
        } else {
            self.draft_dirty = true;
        }
        self.draft_retry_secs = 1;
    }
    pub(super) fn composer_message(&self) -> UserMessage {
        self.composer_draft().message
    }
    pub(super) fn composer_draft(&self) -> Draft {
        let (text, pastes) = self.histories.active.pastes.expanded(&self.editor);
        Draft {
            message: UserMessage {
                text,
                attachments: self.attachments.clone(),
                ..Default::default()
            },
            pastes,
        }
    }
    pub(super) fn attachment_changed(&mut self) {
        self.dismiss_prediction();
        self.imports.last_paste = None;
        self.attachment_epoch += 1;
        if self.draft_session.is_some() {
            self.new_draft.attachments = self.attachments.clone();
            self.new_draft_dirty = true;
        } else {
            self.draft_dirty = true;
        }
        self.draft_retry_secs = 1;
        self.prepare_visible();
    }
    pub(super) fn editor_available(&self) -> bool {
        !self.closing
            && !self.close_requested
            && !self.io_busy
            && self.modal.is_none()
            && self.context_menu.is_none()
            && !self.footer_menu_open
            && self.worktrees.popup.is_none()
    }
    pub(super) fn composer_available(&self) -> bool {
        self.editor_available() && self.draft_editable()
    }
    pub(super) fn draft_editable(&self) -> bool {
        !self.io_busy
            && self.composer_dictation().is_none()
            && self.current().is_some_and(|s| s.child.is_none())
            && self.active_questionnaire.is_none()
    }
    pub(super) fn send(&mut self, owner: String) {
        if self.current().is_none_or(|s| s.id != owner) {
            self.notice = Some((
                "Not sent: the active draft changed.".into(),
                std::time::Instant::now(),
            ));
            return;
        };
        if self.io_busy {
            if !self.sending_message() {
                let reason = if self.switching_session {
                    "the session is changing"
                } else {
                    "another operation is in progress"
                };
                self.notice = Some((
                    format!("Not sent: {reason}. Press Enter again when ready."),
                    std::time::Instant::now(),
                ));
            }
            return;
        }
        if !self.composer_available() {
            self.notice = Some((
                "Not sent: return to the composer and press Enter again.".into(),
                std::time::Instant::now(),
            ));
            return;
        }
        if self.composer_importing() {
            self.send_after_import = Some(owner);
            self.file_completion.dismiss();
            return;
        }
        let Draft { message, pastes } = self.composer_draft();
        if message.is_empty() {
            self.notice = Some((
                "Not sent: type a message or attach a file first.".into(),
                std::time::Instant::now(),
            ));
            return;
        }
        let Some(h) = self.harness.clone() else {
            return;
        };
        let id = owner;
        let draft = self.draft_session.clone();
        self.file_completion.dismiss();
        let settings = self.catalog.settings.clone();
        self.io_busy = true;
        if message.text == crate::file_completion::COMPACT {
            if draft.is_some() || !message.attachments.is_empty() {
                self.io_busy = false;
                self.error = Some(
                    if !message.attachments.is_empty() {
                        "Remove the attachments before running /compact."
                    } else {
                        "There is no conversation context to compact yet."
                    }
                    .into(),
                );
                return;
            }
            self.tasks
                .push(self.io.run_in([Lane::Family(h.family_id(&id))], move || {
                    let result = h.compact(&id, &settings).map_err(|e| format!("{e:#}"));
                    Message::Sent(id, message, result)
                }));
            return;
        }
        self.sending
            .insert(id.clone(), self.draft_key().expect("composer owner"));
        let submission = self
            .submissions
            .entry(id.clone())
            .or_insert_with(|| (message.clone(), radar_core::store::id()));
        if submission.0 != message {
            *submission = (message.clone(), radar_core::store::id());
        }
        let submission = submission.1.clone();
        let queued = radar_core::send_trace::queued();
        if let Some(save) = self.saving_session_drafts.remove(&id) {
            save.cancel.store(true, Ordering::Release);
        }
        let mut lanes = vec![Lane::Family(h.family_id(&id))];
        if draft.is_some() {
            if let Some(save) = self.saving_new_draft.take() {
                save.cancel.store(true, Ordering::Release);
            }
            lanes.push(Lane::NewDraft);
        }
        self.tasks.push(self.io.run_in(lanes, move || {
            let new = draft.is_some();
            let result = radar_core::send_trace::run(queued, || {
                if let Some(draft) = draft {
                    h.send_new(draft, &submission, message.clone(), settings)
                } else {
                    h.send(&id, &submission, message.clone(), settings)
                }
            }).map_err(|e| {
                if !new && let Err(save) = h.edit(&id, |s| Draft { message: message.clone(), pastes }.save(s)) {
                    return format!("Could not send message: {e:#}. Could not save the draft: {save:#}. Keep Radar open and retry in the original session.");
                }
                format!("Could not send message: {e:#}. Your message is preserved; fix the problem and retry in the original draft.")
            });
            Message::Sent(id, message, result)
        }));
    }
    pub(super) fn file_completion_enabled(&self) -> bool {
        self.composer_available() && !self.imports.text_paste_pending()
    }
    pub(super) fn dismiss_prediction(&self) {
        if let (Some(h), Some(id)) = (&self.harness, &self.selected) {
            h.dismiss_prediction(id);
        }
    }

    pub(super) fn can_show_prediction(&self) -> bool {
        self.current_session
            .as_ref()
            .is_some_and(|s| s.activity == Activity::Idle)
            && self.playback.is_none()
            && self.composer_available()
            && self.editor.is_empty()
            && self.attachments.is_empty()
            && !self.composer_importing()
            && !self.file_completion.is_open()
    }

    pub(super) fn visible_prediction(&self) -> Option<Prediction> {
        if !self.can_show_prediction() {
            return None;
        }
        self.harness.as_ref()?.prediction(self.selected.as_deref()?)
    }

    pub(super) fn composer_editor<'a>(
        &'a self,
        owner: &'a str,
        running: bool,
    ) -> Element<'a, Message> {
        let tags = &self.histories.active.pastes.0;
        let size = self.catalog.settings.font_size;
        let line_height = size
            * if tags.is_empty() {
                COMPOSER_LINE_HEIGHT_FACTOR
            } else {
                1.75
            };
        let spelling = self
            .catalog
            .settings
            .spellcheck
            .enabled
            .then_some(&self.spellcheck.draft);
        let prediction = self.visible_prediction();
        let mut min_height = COMPOSER_MIN_LINES as f32 * line_height;
        let mut wrapping = text::Wrapping::default();
        let placeholder = match &prediction {
            Some(p) => {
                let hint = format!("{}    ⇥ Tab", p.text);
                let lane = (self.center_dimensions().1 - 2. * self.chat_inset())
                    .min(self.catalog.settings.chat_width);
                let width = (lane - crate::growing_editor::editor_padding().x()).max(1.);
                wrapping = text::Wrapping::WordOrGlyph;
                min_height =
                    min_height.max(text_bounds(&hint, size, line_height, width, wrapping).height);
                Cow::Owned(hint)
            }
            None if running => Cow::Borrowed("Steer the agent…"),
            None => Cow::Borrowed("Message Radar…"),
        };
        let editor = text_editor(&self.editor)
            .on_context_menu(move |point| {
                crate::growing_editor::editor_menu(
                    spellcheck::Field::Draft,
                    &self.editor,
                    spelling,
                    point,
                )
                .into()
            })
            .id("composer")
            .highlight_with::<crate::file_completion::SkillHighlight>(
                self.file_completion.skill_spans.clone(),
                |matched, theme| iced::advanced::text::highlighter::Format {
                    color: matched.then(|| theme::colors(theme).accent),
                    font: None,
                },
            )
            .style(theme::transparent_editor)
            .placeholder(placeholder)
            .wrapping(wrapping)
            .on_action(Message::Editor)
            .key_binding(move |event| {
                if self.composer_dictation().is_some() {
                    return None;
                }
                if self.file_completion_enabled()
                    && self.file_completion.is_open()
                    && event.key == keyboard::Key::Named(keyboard::key::Named::Escape)
                {
                    return None;
                }
                self.file_completion_enabled()
                    .then(|| self.file_completion.binding(&event))
                    .flatten()
                    .map(|message| text_editor::Binding::Custom(Message::FileCompletion(message)))
                    .or_else(|| {
                        crate::editor_history::clipboard_binding(
                            composer_key_binding(owner, prediction.as_ref(), event),
                            self.imports.text_paste_pending(),
                        )
                    })
            })
            .line_height(iced::widget::text::LineHeight::Absolute(line_height.into()))
            .min_height(min_height)
            .max_height(
                COMPOSER_MAX_LINES as f32 * line_height + 2. * crate::growing_editor::PADDING,
            )
            .size(self.catalog.settings.font_size);
        let editor = crate::growing_editor::growing_editor(
            editor,
            &self.editor,
            spelling.map(|document| crate::growing_editor::Spelling::new(document, Message::from)),
            (!tags.is_empty()).then(|| widget::responsive(move |_| self.paste_tags(size)).into()),
            Message::EditorScroll,
            |message| match message {
                Message::Editor(text_editor::Action::Scroll { lines }) => Some(*lines),
                _ => None,
            },
        );
        self.session_list_focus.composer(editor)
    }

    fn paste_tags(&self, size: f32) -> Element<'_, Message> {
        use crate::growing_editor::PADDING;
        let mut layer = stack![space().width(Fill).height(Fill)];
        for (paste, bounds) in self.histories.active.pastes.visible(&self.editor) {
            let tag = theme::button(
                container(
                    row![
                        Icon::Paste.view(size * 0.94),
                        text(format!("Pasted text · {} lines", paste.lines))
                            .size(size * 0.86)
                            .wrapping(text::Wrapping::None),
                        Icon::ChevronDown.view(size * 0.9),
                    ]
                    .align_y(iced::Center)
                    .spacing(size * 0.4),
                )
                .center(Fill),
            )
            .padding([0., size * 0.4])
            .width(bounds.width - 4.)
            .height(bounds.height - 2.)
            .style(theme::primary)
            .on_press(Message::ExpandPaste(paste.at));
            let hint = if self.imports.last_paste == Some(paste.at) {
                "Click or paste again to expand"
            } else {
                "Click to expand"
            };
            let tag = tooltip(tag, text(hint).size(12), tooltip::Position::Top)
                .gap(6)
                .style(card);
            layer = layer.push(
                widget::pin(crate::keyed_column::keyed_column(vec![(
                    (paste.at.line, paste.at.column),
                    tag.into(),
                )]))
                .x(PADDING + bounds.x + 2.)
                .y(PADDING + bounds.y + 1.),
            );
        }
        layer.into()
    }
}
