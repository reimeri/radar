use super::*;

impl App {
    pub(super) fn handle_event(&mut self, event: iced::Event) -> Task<Message> {
        match event {
            iced::Event::Window(window::Event::Rescaled(s)) => {
                return self.browser_action(browser::Action::Scale(s));
            }
            iced::Event::Window(window::Event::Focused) => {
                let was_focused = self.focus.0.send_replace(true);
                self.sync_notifications();
                self.acknowledge_focused_completion();
                if !was_focused {
                    return self.refresh_git();
                }
            }
            iced::Event::Window(window::Event::Unfocused) => {
                self.focus.0.send_replace(false);
                self.sync_notifications();
                if self.drag.take().is_some() {
                    self.save_catalog();
                }
                self.browser.menu = None;
                if self.panel_popup_open() || self.text_menu_open() {
                    self.context_menu = None;
                }
                self.cancel_import_send("Pending send cancelled because the window lost focus.");
                self.histories.active.separate();
                if let Some(draft) = self
                    .active_questionnaire
                    .as_ref()
                    .and_then(|id| self.questionnaires.get_mut(id))
                {
                    draft.separate_edits();
                }
            }
            iced::Event::Window(window::Event::FileDropped(path)) => {
                if self.active_questionnaire.is_some() {
                    self.answer_import(Some(path), false);
                } else {
                    self.import(Some(path));
                }
            }
            iced::Event::Mouse(mouse::Event::CursorMoved { position })
            | iced::Event::Touch(iced::touch::Event::FingerMoved { position, .. }) => {
                if let Some((right, start, width)) = self.drag {
                    self.view_epoch = self.view_epoch.wrapping_add(1);
                    self.sidebar_epoch = self.sidebar_epoch.wrapping_add(1);
                    let delta = position.x - start;
                    if right {
                        let value = (width - delta).clamp(260., self.max_panel_width().max(260.));
                        if self.right_panel == Some(RightPanel::Browser) {
                            self.browser.expanded = false;
                        }
                        self.catalog.settings.settings_width = value;
                        self.settings.settings_width = value;
                    } else {
                        let limit = (self.window_width * 0.4).clamp(160., 600.);
                        let value = (width + delta).clamp(160., limit);
                        self.catalog.settings.sidebar_width = value;
                        self.settings.sidebar_width = value;
                    }
                }
            }
            iced::Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left))
            | iced::Event::Touch(
                iced::touch::Event::FingerLifted { .. } | iced::touch::Event::FingerLost { .. },
            ) => {
                if self.drag.take().is_some() {
                    self.save_catalog();
                }
            }
            iced::Event::Window(window::Event::Resized(size)) => {
                self.view_epoch = self.view_epoch.wrapping_add(1);
                self.sidebar_epoch = self.sidebar_epoch.wrapping_add(1);
                if (self.window_width - size.width).abs() >= 0.5 {
                    self.message_heights.clear();
                }
                self.window_width = size.width;
                self.window_height = size.height;
            }
            iced::Event::Window(window::Event::CloseRequested) => {
                if self.block_dictation_navigation() {
                    return Task::none();
                }
                if self.notes.reading_clipboard()
                    || self
                        .harness
                        .as_ref()
                        .is_some_and(|h| h.all().iter().any(|c| c.is_executing()))
                {
                    self.modal = Some(Modal::Quit);
                } else {
                    return self.quit();
                }
            }
            iced::Event::Keyboard(keyboard::Event::KeyPressed {
                key,
                physical_key,
                modifiers,
                repeat,
                ..
            }) => {
                if self.close_requested {
                    return Task::none();
                }
                if repeat && key == keyboard::Key::Named(keyboard::key::Named::Escape) {
                    return Task::none();
                }
                if key == keyboard::Key::Named(keyboard::key::Named::Escape)
                    && self.dictation.is_some()
                    && self.browser.menu.is_none()
                    && self.modal.is_none()
                    && self.context_menu.is_none()
                    && !self.footer_menu_open
                    && self.worktrees.popup.is_none()
                {
                    return self.update_inner(Message::DiscardDictation);
                }
                if let Some(ContextMenu::Panels(cursor)) = self.context_menu {
                    return self.panel_menu_key(cursor, key, modifiers, repeat);
                }
                if let Some(ContextMenu::Themes(cursor)) = self.context_menu {
                    return self.theme_picker_key(cursor, key, modifiers, repeat);
                }
                if self.text_menu_open()
                    || matches!(
                        self.context_menu,
                        Some(ContextMenu::Preview | ContextMenu::ActivityFilters { .. })
                    )
                {
                    if key == keyboard::Key::Named(keyboard::key::Named::Escape) {
                        self.context_menu = None;
                    } else if !repeat
                        && self.text_menu_open()
                        && let Some(action) =
                            text_menu::Action::shortcut(&key, physical_key, modifiers)
                    {
                        return Task::done(Message::TextAction(action));
                    }
                    return Task::none();
                }
                if self.browser.menu.is_some() {
                    if key == keyboard::Key::Named(keyboard::key::Named::Escape) {
                        self.browser.menu = None;
                    }
                    return Task::none();
                }
                if self.browser.page_focused()
                    && self.modal.is_none()
                    && self.context_menu.is_none()
                {
                    return Task::none();
                }
                if matches!(self.modal, Some(Modal::AddProject))
                    && modifiers.is_empty()
                    && let keyboard::Key::Named(key) = &key
                {
                    use keyboard::key::Named;
                    match key {
                        Named::Enter => return self.update_inner(Message::Confirm),
                        Named::ArrowUp | Named::ArrowDown | Named::Tab => {
                            return self.project_picker_key(*key);
                        }
                        _ => {}
                    }
                }
                if self.worktrees.popup.is_some() {
                    return self.worktree_key(key);
                }
                if self.footer_menu_open {
                    if key == keyboard::Key::Named(keyboard::key::Named::Escape) {
                        self.footer_menu_open = false;
                    }
                    return Task::none();
                }
                if key == keyboard::Key::Named(keyboard::key::Named::Escape) {
                    self.histories.active.separate();
                    let close_search = if self.find.is_some() {
                        Some(Message::Find(find::Action::Close))
                    } else {
                        self.search_active.then_some(Message::ToggleSearch)
                    };
                    if self.file_completion_enabled() && self.file_completion.is_open() {
                        if let Some(close_search) = close_search {
                            return widget::operation::is_focused("composer").map(move |focused| {
                                if focused {
                                    Message::FileCompletion(
                                        crate::file_completion::Message::Dismiss,
                                    )
                                } else {
                                    close_search.clone()
                                }
                            });
                        }
                        self.file_completion.dismiss();
                        return Task::none();
                    }
                    if self.context_menu.take().is_some() {
                    } else if self.modal.is_some() {
                        return self.update_inner(Message::Dismiss);
                    } else if self.browser.find_open() {
                        return self.browser_action(browser::Action::EndFind);
                    } else if let Some(close_search) = close_search {
                        return self.update_inner(close_search);
                    } else if self.right_panel == Some(RightPanel::Worktrees) {
                        let action = if self.worktrees.bases {
                            worktrees::Action::Bases
                        } else if self.worktrees.confirm.is_some() {
                            worktrees::Action::CancelRemove
                        } else {
                            worktrees::Action::Panel
                        };
                        return self.worktree_action(action);
                    } else if self.right_panel == Some(RightPanel::Notes)
                        && self.notes.cancel_image_confirmation()
                    {
                        return Task::none();
                    } else if self.right_panel.is_some() {
                        self.set_right_panel(None);
                    } else if let Some(id) = &self.active_questionnaire {
                        return self.update_inner(Message::Questionnaire(
                            id.clone(),
                            questionnaire::Message {
                                question: self.questionnaires[id].current,
                                action: questionnaire::Action::Dismiss,
                            },
                        ));
                    } else {
                        if let (Some(h), Some(id)) = (&self.harness, &self.selected)
                            && (h.get(id).is_some_and(|s| s.is_executing())
                                || h.active_children(id) > 0)
                        {
                            self.stop_agent(id.clone());
                        }
                        self.acknowledge_selected_attention();
                    }
                } else if key == keyboard::Key::Named(keyboard::key::Named::F4)
                    && modifiers.is_empty()
                    && !repeat
                    && self.modal.is_none()
                    && self.context_menu.is_none()
                {
                    self.file_completion.dismiss();
                    self.context_menu = Some(ContextMenu::Panels(Some(0)));
                } else if key.as_ref() == keyboard::Key::Character(",")
                    && modifiers == keyboard::Modifiers::CTRL
                    && self.modal.is_none()
                    && self.context_menu.is_none()
                    && self.active_questionnaire.is_none()
                {
                    if self.right_panel != Some(RightPanel::Settings) {
                        self.set_right_panel(Some(RightPanel::Settings));
                    }
                    return self.update_inner(Message::SettingsTab(SettingsTab::Account));
                } else if key.to_latin(physical_key).map(|c| c.to_ascii_lowercase()) == Some('f')
                    && modifiers == keyboard::Modifiers::CTRL
                {
                    return self.find_action(find::Action::Open);
                } else if self.find.is_some()
                    && self.modal.is_none()
                    && self.context_menu.is_none()
                    && key == keyboard::Key::Named(keyboard::key::Named::Enter)
                    && matches!(
                        modifiers,
                        keyboard::Modifiers::NONE | keyboard::Modifiers::SHIFT
                    )
                {
                    return widget::operation::is_focused("conversation-find").then(
                        move |focused| {
                            if focused {
                                Task::done(Message::Find(find::Action::Step(modifiers.shift())))
                            } else {
                                Task::none()
                            }
                        },
                    );
                } else if self.modal.is_none()
                    && self.context_menu.is_none()
                    && modifiers == keyboard::Modifiers::CTRL
                    && key.to_latin(physical_key).map(|c| c.to_ascii_lowercase()) == Some('n')
                {
                    self.select(Selection::Picker);
                }
            }
            _ => {}
        }
        Task::none()
    }
}
