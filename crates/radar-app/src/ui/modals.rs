use super::*;
use iced::widget::column;

impl App {
    pub(super) fn resize_handles(&self) -> Element<'_, Message> {
        let handle = |right| {
            mouse_area(space().width(DIVIDER_HIT_WIDTH).height(Fill))
                .on_press(Message::Press(Press::Resize(right)))
                .interaction(mouse::Interaction::ResizingHorizontally)
        };
        let mut handles = row![
            space().width(self.sidebar_width() - DIVIDER_OVERLAP),
            handle(false),
            space().width(Fill)
        ];
        if self.right_panel.is_some() && self.panel_motion.is_none() {
            handles = handles
                .push(handle(true))
                .push(space().width(RAIL_WIDTH + self.panel_width() - DIVIDER_OVERLAP));
        }
        handles.into()
    }

    pub(super) fn parent_id(&self) -> Option<&str> {
        self.current().map(|s| {
            s.child
                .as_ref()
                .map_or(s.id.as_str(), |c| c.parent_id.as_str())
        })
    }

    pub(super) fn agent_count(&self) -> usize {
        self.parent_id()
            .and_then(|id| self.harness.as_ref().map(|h| h.active_children(id)))
            .unwrap_or(0)
    }

    pub(super) fn max_panel_width(&self) -> f32 {
        (self.window_width / 2.)
            .min(self.side_panel_budget() - self.sidebar_width())
            .max(MIN_PANEL_WIDTH)
    }

    pub(super) fn panel_width(&self) -> f32 {
        if self.presented_panel() == Some(&RightPanel::Browser) && self.presented_browser().expanded
        {
            self.max_panel_width()
        } else {
            self.catalog
                .settings
                .settings_width
                .min(self.max_panel_width())
        }
    }

    pub(super) fn panel_container<'a>(
        &self,
        content: widget::Column<'a, Message>,
    ) -> Element<'a, Message> {
        container(content)
            .padding(iced::Padding::new(RIGHT_PANEL_PADDING).right(theme::SCROLLBAR_EDGE_INSET))
            .width(self.panel_width())
            .height(Fill)
            .into()
    }

    pub(super) fn agents_panel(&self) -> Element<'_, Message> {
        let colors = &self.preset().colors;
        let mut content = column![
            right_panel_header("Agents"),
            text(format!("{} running", self.agent_count()))
                .size(12)
                .style(theme::muted)
        ]
        .spacing(14);
        let runs = self
            .parent_id()
            .and_then(|id| self.harness.as_ref().map(|h| h.subagent_runs(id)))
            .unwrap_or_default();
        let mut cards = column![].spacing(10);
        for run in runs {
            let elapsed = run
                .finished
                .unwrap_or_else(radar_core::store::now)
                .saturating_sub(run.started);
            let activity = self
                .harness
                .as_ref()
                .and_then(|h| h.get(&run.session_id))
                .filter(|_| run.status == radar_core::agent::subagents::RunStatus::Running)
                .map(|c| c.status().to_string());
            let status_color = if run.status.needs_attention() {
                colors.danger
            } else if activity.is_some() {
                colors.accent
            } else {
                colors.muted
            };
            let status = activity.as_deref().unwrap_or(run.status.label());
            let config = &run.configuration;
            let name = model(&config.model).map_or(config.model.as_str(), |m| m.name);
            let metadata = format!("{name} · {} · {elapsed}s", config.effort);
            let card_content = column![
                row![
                    text(run.profile.label()).size(13),
                    container(crate::ellipsized_text::shrinking_ellipsized_text(
                        status,
                        11.,
                        Some(status_color)
                    ))
                    .align_right(Fill),
                ]
                .spacing(10)
                .align_y(iced::Center),
                row![
                    ellipsized_text(&run.title, 13., None),
                    text(metadata)
                        .size(10)
                        .style(theme::muted)
                        .wrapping(text::Wrapping::None),
                ]
                .spacing(10)
                .align_y(iced::Center),
            ]
            .spacing(7);
            cards = cards.push(
                theme::button(card_content)
                    .on_press(Message::Select(run.session_id))
                    .padding(12)
                    .width(Fill)
                    .style(theme::panel_card_button),
            );
        }
        content = content.push(scroll(cards).height(Fill));
        self.panel_container(content)
    }

    pub(super) fn attachment_strip<'a>(
        &'a self,
        media: &[radar_core::chat_attachment::ChatAttachment],
        owner: Option<imports::Owner>,
        remove: impl Fn(usize) -> Message,
    ) -> Option<Element<'a, Message>> {
        let mut pending = self.imports.tiles(owner).peekable();
        if media.is_empty() && pending.peek().is_none() {
            return None;
        }
        let tiles = media
            .iter()
            .enumerate()
            .map(|(i, m)| self.image_view.attachment(m, remove(i)))
            .chain(pending.map(crate::image_view::PendingAttachment::view));
        Some(
            column![
                opaque(crate::scrollbar::horizontal(row(tiles).spacing(8))),
                space().height(ATTACHMENT_GAP)
            ]
            .into(),
        )
    }

    pub(super) fn modal_view<'a>(&'a self, modal: &'a Modal) -> Element<'a, Message> {
        let colors = &self.preset().colors;
        let (title, body, confirm) = match modal {
            Modal::Worktree(dialog) => return self.worktree_removal_view(dialog),
            Modal::NoteImage(path) => {
                return self.image_view.view(
                    path.display().to_string(),
                    "Project note image".into(),
                    self.window_width,
                    self.window_height,
                );
            }
            Modal::Image(media) => {
                return self.image_view.view(
                    media.path.display().to_string(),
                    format!("{} × {} · {} bytes", media.width, media.height, media.bytes),
                    self.window_width,
                    self.window_height,
                );
            }
            Modal::MarkdownImage(image) => {
                return self.image_view.view(
                    image.url.clone(),
                    format!(
                        "{} × {} · {} bytes",
                        image.width,
                        image.height,
                        image.bytes.len()
                    ),
                    self.window_width,
                    self.window_height,
                );
            }
            Modal::AddProject => return self.add_project_view(),
            Modal::RenameProject(_) => (
                "Rename project",
                Some("Only changes the name in Radar."),
                "Rename",
            ),
            Modal::DeleteProject(_) => (
                "Delete project?",
                Some(
                    "Permanently deletes all project chats, notes, and pasted images. Project and worktree files are unaffected.",
                ),
                "Delete project",
            ),
            Modal::Rename(_) => ("Rename session", None, "Rename"),
            Modal::Delete { .. } => (
                "Delete session?",
                Some(
                    "This permanently deletes the chat and any subagent chats.\nProject files are unaffected.",
                ),
                "Delete session",
            ),
            Modal::UseReset(_) => (
                "Use this reset?",
                Some("Resets eligible usage limits. This cannot be undone."),
                "Use reset",
            ),
            Modal::Logout => ("Sign out?", None, "Sign out"),
            Modal::StopCommandsAndFile(_, kind) => (
                match kind {
                    FilingKind::Settled => "Stop running commands and settle?",
                    FilingKind::Deferred => "Stop running commands and defer?",
                },
                Some(
                    "Stops commands in this session and its subagents. Existing changes won’t be undone.",
                ),
                match kind {
                    FilingKind::Settled => "Stop commands and settle",
                    FilingKind::Deferred => "Stop commands and defer",
                },
            ),
            Modal::Quit if self.notes.reading_clipboard() => (
                "Quit before the paste finishes?",
                Some("Quitting cancels the paste and stops running work."),
                "Cancel transfer and quit",
            ),
            Modal::Quit => (
                "Stop work and quit?",
                Some("Running agents and commands will be stopped."),
                "Stop and quit",
            ),
            Modal::Link(_) => (
                "Open link?",
                Some("Check the destination before opening."),
                "Open link",
            ),
        };
        let mut content = column![text(title).size(24)].spacing(18);
        if let Modal::Delete { session, .. } = modal {
            let (project, badge) = self.sidebar_project_label(&session.project, 34.);
            let target = column![
                text(&session.title)
                    .size(16)
                    .wrapping(text::Wrapping::WordOrGlyph),
                text(project)
                    .size(13)
                    .style(theme::muted)
                    .wrapping(text::Wrapping::WordOrGlyph),
            ]
            .spacing(4);
            content = content.push(
                container(
                    row![badge, container(scroll(target)).width(Fill).max_height(120)]
                        .spacing(12)
                        .align_y(iced::Center),
                )
                .padding(12)
                .style(theme::panel_card),
            );
        }
        if let Some(description) = body {
            content = content.push(text(description).size(14).style(theme::muted));
        }
        match modal {
            Modal::Rename(_) | Modal::RenameProject(_) => {
                content = content.push(
                    text_menu::Input::Modal
                        .view("", &self.modal_input)
                        .style(theme::input)
                        .on_submit(Message::Confirm)
                        .padding(10),
                );
            }
            Modal::DeleteProject(path) => {
                if let Some(project) = self.catalog.projects.iter().find(|p| p.path == *path) {
                    content = content.push(text(project.name()).size(16));
                }
                content = content.push(
                    text(path.display().to_string())
                        .size(13)
                        .style(theme::muted),
                );
            }
            Modal::StopCommandsAndFile(id, _) => {
                if let Some(session) = self.sessions.iter().find(|s| s.id == *id) {
                    content = content.push(text(session.title.clone()).size(16));
                }
            }
            Modal::Link(url) => content = content.push(text(url.clone()).size(13)),
            _ => {}
        }
        let error = match modal {
            Modal::Delete { error, .. } => error,
            _ => &self.error,
        };
        if let Some(error) = error {
            content = content.push(text(error).size(12).color(colors.danger));
        }
        let confirm = if matches!(modal, Modal::Delete { .. } | Modal::DeleteProject(_)) {
            theme::action(confirm).style(theme::danger)
        } else {
            theme::primary_action(confirm)
        };
        content = content.push(
            row![
                space().width(Fill),
                theme::cancel("Cancel").on_press(Message::Dismiss),
                confirm.on_press(Message::Confirm)
            ]
            .spacing(12),
        );
        container(content)
            .padding(28)
            .max_width(540)
            .style(card)
            .into()
    }
}
