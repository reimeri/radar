use super::*;
use iced::widget::column;

impl App {
    pub(super) fn side_panel_budget(&self) -> f32 {
        self.window_width - RAIL_WIDTH - 2. * DIVIDER_LINE_WIDTH - MIN_CHAT_WIDTH
    }

    pub(super) fn max_sidebar_width(&self) -> f32 {
        let mut limit = self.window_width * 0.4;
        if self.presented_panel().is_some() {
            limit = limit.min(self.side_panel_budget() - MIN_PANEL_WIDTH);
        }
        limit.clamp(MIN_SIDEBAR_WIDTH, 600.)
    }

    pub(super) fn sidebar_width(&self) -> f32 {
        self.catalog
            .settings
            .sidebar_width
            .min(self.max_sidebar_width())
    }

    pub(super) fn center_dimensions(&self) -> (f32, f32) {
        let left = self.sidebar_width() + DIVIDER_LINE_WIDTH;
        let right = RAIL_WIDTH + self.revealed_panel_width();
        (left, self.window_width - left - right)
    }

    pub(super) fn chat_inset(&self) -> f32 {
        if self.center_dimensions().1 < 240. {
            crate::scrollbar::GUTTER
        } else {
            24.
        }
    }

    pub(super) fn chat_lane<'a>(
        &self,
        content: impl Into<Element<'a, Message>>,
        reserved_right: f32,
    ) -> Element<'a, Message> {
        let inset = self.chat_inset();
        container(
            container(content)
                .max_width(self.catalog.settings.chat_width)
                .width(Fill),
        )
        .center_x(Fill)
        .padding(
            iced::Padding::ZERO
                .left(inset)
                .right(inset - reserved_right),
        )
        .into()
    }

    pub(super) fn model_selector(&self, session: &Session, running: bool) -> Element<'_, Message> {
        let name = model(&session.model).expect("catalog model").name;
        let persistent = session.effort == PERSISTENT;
        let label = if persistent {
            name.to_owned()
        } else {
            format!("{name} {}", effort_name(&session.effort))
        };
        let gap = 4.;
        let mut width = text_width(&label, 12.).ceil() + 28.;
        let mut contents = row![ellipsized_text(&label, 12., None)]
            .spacing(gap)
            .height(Fill)
            .align_y(iced::Center);
        if persistent {
            let size = 16.;
            width += gap + text_width("∞", size).ceil();
            contents = contents.push(text("∞").size(size).line_height(1.));
        }
        if session.fast {
            width += gap + 12.;
            contents = contents.push(Icon::Zap.view(12.));
        }
        let chevron = if self.footer_menu_open {
            Icon::ChevronUp
        } else {
            Icon::ChevronDown
        };
        theme::button(contents.push(chevron.view(12.)))
            .width(width)
            .height(TOOLBAR_BUTTON_HEIGHT)
            .padding([4, 6])
            .style(|theme, status| {
                if self.footer_menu_open {
                    return secondary(theme, widget::button::Status::Pressed);
                }
                let mut style = secondary(theme, status);
                if status != widget::button::Status::Pressed {
                    style.background = None;
                }
                style
            })
            .on_press_maybe(
                (!self.footer_menu_open && !running).then_some(Message::ToggleFooterMenu),
            )
            .into()
    }

    pub(super) fn session_project_label(
        &self,
        checkout: &Path,
        size: f32,
    ) -> (String, Element<'static, Message>) {
        let path = self.catalog.project_origin(checkout);
        let name = self.project_name(path);
        let badge = project_badge_sized(path, &name, size);
        (name, badge)
    }

    pub(super) fn project_name(&self, path: &Path) -> String {
        self.catalog
            .projects
            .iter()
            .find(|p| p.path == path)
            .map(Project::name)
            .unwrap_or_else(|| {
                path.file_name()
                    .unwrap_or(path.as_os_str())
                    .to_string_lossy()
                    .into_owned()
            })
    }

    pub(super) fn picker_footer(&self) -> Element<'_, Message> {
        let status = if self.account.is_some() {
            "ChatGPT connected"
        } else {
            "Not signed in"
        };
        container(
            text(status)
                .size(11)
                .style(theme::muted)
                .wrapping(text::Wrapping::None),
        )
        .padding(iced::Padding::ZERO.right(14).bottom(4))
        .align_right(Fill)
        .center_y(FOOTER_HEIGHT)
        .into()
    }

    pub(super) fn session_footer<'a>(&'a self, session: &'a Session) -> Element<'a, Message> {
        let footer = widget::responsive(move |size| self.footer_content(session, size.width))
            .height(FOOTER_HEIGHT);
        self.chat_lane(footer, 0.)
    }

    pub(super) fn footer_content<'a>(
        &'a self,
        session: &'a Session,
        width: f32,
    ) -> Element<'a, Message> {
        let colors = &self.preset().colors;
        let turn_usage = self
            .current_session
            .as_ref()
            .map(|view| view.turn_usage)
            .unwrap_or_default();
        let seconds = turn_usage.request_time.as_secs_f64();
        let output = turn_usage.output;
        let rate = if seconds > 0. {
            output as f64 / seconds
        } else {
            0.
        };
        let used = session.usage.last_response_tokens();
        let limit = self.catalog.settings.context_limit(&session.model);
        let tokens = format!(
            "{} / {} tokens",
            compact_tokens(used),
            compact_tokens(limit)
        );
        let token_details = format!(
            "Last response: {used} / {limit} tokens\nInput: {} · Output: {}\nSession input: {}\nSession output: {}",
            session.usage.input,
            session.usage.output,
            session.usage.total_input,
            session.usage.total_output,
        );
        let rate_details = format!(
            "Latest turn: {} output tokens\nModel request time: {seconds:.1}s",
            compact_tokens(output),
        );
        let cache_details = format!(
            "Session cached input: {}\nSession total input: {}",
            compact_tokens(session.usage.total_cached),
            compact_tokens(session.usage.total_input),
        );
        let (name, badge) = self.session_project_label(&session.project, 16.);
        let label_width = |label: &str| {
            let mut widths = self.footer_widths.borrow_mut();
            if let Some(width) = widths.get(label) {
                return *width;
            }
            let width = text_width(label, 11.).ceil();
            widths.put(label.to_owned(), width);
            width
        };
        let name_width = label_width(&name).min(160.);
        let rate_label = format!("TPS: {rate:.0}");
        let cache =
            session.usage.total_cached as f64 * 100. / session.usage.total_input.max(1) as f64;
        let cache_label = if cache > 99. {
            let tenths = (cache * 10.).round() as u64;
            format!("{}.{}% cache", tenths / 10, tenths % 10)
        } else {
            format!("{}% cache", cache.round())
        };
        let draft = self.draft_session.is_some();
        let branch_icon_size = 12.;
        let chevron_size = 10.;
        let icon_gap = 3.;
        let pill_inset = 6.;
        let git = self.git_info().map(|git| {
            let (label, counts) = match git {
                crate::git::Info::Changes {
                    branch,
                    added,
                    removed,
                    unreadable,
                } => (
                    branch,
                    (*added != 0 || *removed != 0 || *unreadable != 0).then(|| {
                        (
                            if *unreadable == 0 {
                                format!("+{added}")
                            } else {
                                format!("≥+{added}")
                            },
                            format!("−{removed}"),
                        )
                    }),
                ),
                crate::git::Info::Unavailable(message) => (message, None),
            };
            let measured_label = label_width(label).min(126.);
            let pill = matches!(git, crate::git::Info::Changes { .. });
            let mut width = measured_label;
            if pill {
                width += 2. * pill_inset + branch_icon_size + icon_gap;
                if draft {
                    width += chevron_size + icon_gap;
                }
            }
            if let Some((added, removed)) = &counts {
                width += 8. + 2. * pill_inset + label_width(added) + label_width(removed);
            }
            (width, measured_label, label, counts, pill, git)
        });

        let mut remaining = width;
        let mut reserve = |cost| {
            remaining -= cost;
            remaining >= 0.
        };
        let context = reserve(label_width(&tokens));
        let show_git = git.as_ref().is_none_or(|(width, ..)| reserve(10. + width));
        let project = reserve(10. + 16. + 4. + name_width);
        let cache = reserve(16. + label_width(&cache_label));
        let tps = reserve(16. + label_width(&rate_label));

        let mut info = row![].align_y(iced::Center);
        if project {
            let badge = row![
                badge,
                container(ellipsized_text(&name, 11., Some(colors.muted))).width(name_width),
            ]
            .spacing(4)
            .align_y(iced::Center);
            info = info
                .push(footer_tip(badge, session.project.display().to_string()))
                .push(space().width(10));
        }
        if show_git && let Some((width, label_width, label, counts, pill, git)) = git {
            let label = container(ellipsized_text(label, 11., (!pill).then_some(colors.muted)))
                .width(label_width);
            let control: Element<_> = if pill {
                let open = self.worktrees.popup.is_some();
                let icon = if open && self.worktrees.slow_popup_load {
                    Icon::LoaderCircle.spinning(branch_icon_size, true)
                } else {
                    Icon::GitFork.view(branch_icon_size)
                };
                let content = row![icon, label].spacing(icon_gap).align_y(iced::Center);
                if draft {
                    let offset = if project { 30. + name_width } else { 0. };
                    theme::button(content.push(Icon::ChevronDown.view(chevron_size)))
                        .padding([2., pill_inset])
                        .style(if open { secondary } else { theme::text_button })
                        .on_press_maybe(
                            (!self.io_busy && !open)
                                .then_some(Message::Worktree(worktrees::Action::Popup(offset))),
                        )
                        .into()
                } else {
                    footer_tip(
                        container(content)
                            .padding([2., pill_inset])
                            .style(move |_| container::Style::default().color(colors.muted)),
                        format!("This chat stays on its original worktree · {git}"),
                    )
                }
            } else {
                footer_tip(label, git.to_string())
            };
            let mut group = row![control].align_y(iced::Center).spacing(4.);
            if let Some((added, removed)) = counts {
                group = group.push(
                    theme::button(
                        row![
                            text(added).size(11).color(colors.success),
                            text(removed).size(11).color(colors.danger)
                        ]
                        .spacing(4.),
                    )
                    .padding([2., pill_inset])
                    .style(if self.right_panel == Some(RightPanel::Changes) {
                        secondary
                    } else {
                        theme::text_button
                    })
                    .on_press(Message::Changes(changes::Action::Toggle)),
                );
            }
            info = info.push(group.width(width)).push(space().width(10));
        }
        info = info.push(space().width(Fill));
        if context {
            info = info.push(footer_tip(
                text(tokens).size(11).style(theme::muted),
                token_details,
            ));
        }
        for (visible, label, details) in [
            (tps, rate_label, rate_details),
            (cache, cache_label, cache_details),
        ] {
            if visible {
                info = info.push(footer_separator()).push(footer_tip(
                    text(label).size(11).style(theme::muted),
                    details,
                ));
            }
        }
        container(info)
            .center_y(FOOTER_HEIGHT)
            .padding(iced::Padding::ZERO.bottom(4))
            .width(Fill)
            .into()
    }

    fn footer_options(&self, control: FooterControl) -> Vec<String> {
        match control {
            FooterControl::Model => MODELS.iter().map(|m| m.id.to_owned()).collect(),
            FooterControl::Effort => model(&self.current().expect("footer session").model)
                .expect("catalog model")
                .efforts
                .iter()
                .map(|value| (*value).into())
                .collect(),
        }
    }

    pub(super) fn footer_menu_choice(
        &self,
        label: &str,
        checked: bool,
        highlighted: bool,
        message: Option<Message>,
    ) -> Element<'static, Message> {
        theme::button(
            row![
                ellipsized_text(label, FOOTER_MENU_TEXT_SIZE, None),
                if checked {
                    Icon::Check.colored(16., self.preset().colors.accent)
                } else {
                    space().width(16).height(16).into()
                },
            ]
            .spacing(8)
            .align_y(iced::Center),
        )
        .width(Fill)
        .height(FOOTER_MENU_ROW_HEIGHT)
        .padding([6, 8])
        .on_press_maybe(message)
        .style(move |theme, status| theme::menu_button(theme, status, highlighted))
        .into()
    }

    pub(super) fn footer_popup(&self, available_width: f32) -> Element<'_, Message> {
        let session = self.current().expect("footer menu has a session");
        let enabled = !self.io_busy && !self.running();
        let list_height = (self.window_height - 170.).clamp(60., 240.);
        let heading_height = 28.;
        let column_spacing = 6.;
        let choices = |control, title| {
            let mut options = column![].spacing(FOOTER_MENU_ROW_GAP);
            for option in self.footer_options(control) {
                let (label, chosen, message) = match control {
                    FooterControl::Model => (
                        model(&option).expect("catalog model").name,
                        option == session.model,
                        Message::SessionModel(option.clone()),
                    ),
                    FooterControl::Effort => (
                        effort_name(&option),
                        option == session.effort,
                        Message::SessionEffort(option.clone()),
                    ),
                };
                options = options.push(self.footer_menu_choice(
                    label,
                    chosen,
                    chosen,
                    enabled.then_some(message),
                ));
            }
            column![
                container(text(title).size(12).style(theme::muted))
                    .height(heading_height)
                    .padding([6, 8]),
                scroll(options).height(list_height),
            ]
            .spacing(column_spacing)
        };
        let mut speed = row![].spacing(2);
        for (label, fast) in [("Standard", false), ("Fast", true)] {
            let chosen = session.fast == fast;
            let label = if fast {
                Icon::Zap.label(label, 12.)
            } else {
                text(label).size(12).into()
            };
            speed = speed.push(
                theme::button(label)
                    .padding([5, 8])
                    .on_press_maybe(
                        (enabled
                            && (!fast
                                || model(&session.model).expect("catalog model").supports_fast))
                            .then_some(Message::SessionFast(fast)),
                    )
                    .style(move |theme, status| theme::menu_button(theme, status, chosen)),
            );
        }
        opaque(
            container(
                column![
                    row![
                        choices(FooterControl::Model, "Model").width(iced::Length::FillPortion(3)),
                        widget::rule::vertical(1),
                        choices(FooterControl::Effort, "Reasoning")
                            .width(iced::Length::FillPortion(2)),
                    ]
                    .height(heading_height + column_spacing + list_height)
                    .spacing(6),
                    widget::rule::horizontal(1),
                    speed,
                ]
                .spacing(8),
            )
            .padding(6)
            .width(available_width.min(480.))
            .style(card),
        )
    }
}
