use super::*;
use iced::widget::column;
use std::time::Instant;

#[derive(PartialEq, Eq)]
pub(super) enum RightPanel {
    Activity,
    Preview,
    Agents,
    Browser,
    Changes,
    Forks(forks::Panel),
    Notes,
    Settings,
    Worktrees,
}

pub(super) struct ClosingPanel {
    pub panel: RightPanel,
    pub browser: Option<Box<browser::State>>,
    pub note: Option<PathBuf>,
}

pub(super) struct Motion {
    width: f32,
    velocity: f32,
    pub last: Instant,
    closing: Option<ClosingPanel>,
}

impl Motion {
    fn new(width: f32, velocity: f32, closing: Option<RightPanel>) -> Self {
        Self {
            width,
            velocity,
            last: Instant::now(),
            closing: closing.map(|panel| ClosingPanel {
                panel,
                browser: None,
                note: None,
            }),
        }
    }

    fn advance(&mut self, now: Instant, target: f32) -> bool {
        const RATE: f32 = 30.;
        let t = now.saturating_duration_since(self.last).as_secs_f32();
        self.last = self.last.max(now);
        let offset = self.width - target;
        let slope = self.velocity + RATE * offset;
        let decay = (-RATE * t).exp();
        self.width = target + (offset + slope * t) * decay;
        self.velocity = (self.velocity - RATE * slope * t) * decay;
        (self.width - target).abs() < 0.3 && self.velocity.abs() < 8.
    }
}

pub(super) struct PanelButton {
    pub kind: PanelShortcut,
    pub label: &'static str,
    pub icon: Icon,
    pub open: bool,
    pub toggle: Message,
}

pub(super) fn tabs<T: Copy + Eq>(
    current: T,
    items: impl IntoIterator<Item = (T, &'static str)>,
    size: u32,
    select: impl Fn(T) -> Message,
) -> Element<'static, Message> {
    let mut tabs = row![].spacing(4);
    for (tab, label) in items {
        let selected = current == tab;
        let button = theme::button(text(label).size(size).width(Fill).align_x(iced::Center))
            .width(Fill)
            .padding([8, 0])
            .on_press(select(tab))
            .style(move |theme, status| {
                let mut style = theme::text_button(theme, status);
                if selected {
                    style.text_color = theme::colors(theme).accent;
                }
                style
            });
        let underline = container(space().width(Fill).height(2)).style(move |theme| {
            let colors = theme::colors(theme);
            container::background(if selected {
                colors.accent
            } else {
                colors.border
            })
        });
        tabs = tabs.push(column![button, underline].width(Fill));
    }

    container(tabs)
        .padding(iced::Padding::ZERO.right(crate::scrollbar::GUTTER))
        .into()
}

pub(super) fn caption<'a>(label: impl text::IntoFragment<'a>) -> widget::Text<'a> {
    text(label)
        .size(10)
        .style(theme::muted)
        .font(iced::Font::MONOSPACE)
}

pub(super) fn feedback_bar<'a>(
    content: impl Into<Element<'a, Message>>,
    tint: Color,
) -> Element<'a, Message> {
    container(content)
        .padding(iced::Padding::from([5, 8]).left(11))
        .style(move |t| {
            let background = iced::theme::palette::mix(theme::colors(t).panel, tint, 0.065);
            container::background(background)
                .color(theme::contrasting_ink(tint, background))
                .border(iced::border::rounded(theme::RADIUS_CONTROL))
        })
        .into()
}

pub(super) fn feedback_action(
    icon: Icon,
    hint: &'static str,
    message: impl Into<Option<Message>>,
) -> Element<'static, Message> {
    panel_tip(
        theme::button(icon.view(15.))
            .padding(5)
            .style(theme::text_button)
            .on_press_maybe(message.into()),
        hint,
        tooltip::Position::Top,
    )
}

pub(super) const SECTION_INSET: u16 = 10;

pub(super) fn section_bar<'a>(content: impl Into<Element<'a, Message>>) -> Element<'a, Message> {
    container(content)
        .width(Fill)
        .padding([6, SECTION_INSET])
        .style(|t| {
            container::background(theme::colors(t).secondary)
                .border(iced::border::rounded(theme::RADIUS_SMALL))
        })
        .into()
}

impl App {
    pub(super) fn panel_buttons(&self) -> impl Iterator<Item = PanelButton> {
        use PanelShortcut as P;
        [
            (
                P::Browser,
                "Browser",
                Icon::Globe,
                self.right_panel == Some(RightPanel::Browser),
                Message::Browser(browser::Action::Toggle),
            ),
            (
                P::Notes,
                "Notes",
                Icon::Pencil,
                self.right_panel == Some(RightPanel::Notes),
                Message::Notes(notes::Action::Toggle),
            ),
            (
                P::Changes,
                "Changes",
                Icon::Diff,
                self.right_panel == Some(RightPanel::Changes),
                Message::Changes(changes::Action::Toggle),
            ),
            (
                P::Worktrees,
                "Worktrees",
                Icon::FolderOpen,
                self.right_panel == Some(RightPanel::Worktrees),
                Message::Worktree(worktrees::Action::Panel),
            ),
            (
                P::Agents,
                "Agents",
                Icon::Bot,
                self.right_panel == Some(RightPanel::Agents),
                Message::ToggleAgents,
            ),
            (
                P::Activity,
                "Activity",
                Icon::Activity,
                self.right_panel == Some(RightPanel::Activity),
                Message::Activity(activity_panel::Action::Toggle),
            ),
            (
                P::Forks,
                "Forks",
                Icon::GitFork,
                matches!(self.right_panel, Some(RightPanel::Forks(_))),
                Message::ShowForks(None),
            ),
            (
                P::Settings,
                "Settings",
                Icon::Settings,
                self.right_panel == Some(RightPanel::Settings),
                Message::ToggleSettings,
            ),
        ]
        .into_iter()
        .filter(|(kind, ..)| match kind {
            P::Browser => self.current_session.is_some(),
            P::Forks => self.fork_family().is_some(),
            _ => true,
        })
        .map(|(kind, label, icon, open, toggle)| PanelButton {
            kind,
            label,
            icon,
            open,
            toggle,
        })
    }

    pub(super) fn panel_popup_open(&self) -> bool {
        matches!(
            self.context_menu,
            Some(
                ContextMenu::Panels(_)
                    | ContextMenu::Themes(_)
                    | ContextMenu::Preview
                    | ContextMenu::ActivityFilters { .. }
            )
        )
    }

    pub(super) fn panel_menu_key(
        &mut self,
        cursor: Option<usize>,
        key: keyboard::Key,
        modifiers: keyboard::Modifiers,
        repeat: bool,
    ) -> Task<Message> {
        use keyboard::{
            Key::Named,
            key::Named::{ArrowDown, ArrowUp, Enter, Escape, Space},
        };
        if key == Named(Escape) {
            self.context_menu = None;
        } else if modifiers.is_empty() {
            match key {
                Named(ArrowDown | ArrowUp) => {
                    let last = self.panel_buttons().count() - 1;
                    let next = if key == Named(ArrowDown) {
                        cursor.map_or(0, |i| (i + 1).min(last))
                    } else {
                        cursor.map_or(last, |i| i.saturating_sub(1).min(last))
                    };
                    self.context_menu = Some(ContextMenu::Panels(Some(next)));
                }
                Named(Enter | Space) if !repeat => {
                    if let Some(panel) = cursor.and_then(|i| self.panel_buttons().nth(i)) {
                        let action = if key == Named(Space) {
                            Message::TogglePanelPin(panel.kind)
                        } else if panel.open {
                            Message::CloseMenu
                        } else {
                            panel.toggle
                        };
                        return self.update_inner(action);
                    }
                }
                _ => {}
            }
        }
        Task::none()
    }

    pub(super) fn panel_menu(&self, cursor: Option<usize>) -> Element<'_, Message> {
        let rows = self.panel_buttons().enumerate().map(|(index, panel)| {
            let pinned = self.catalog.pinned_panels.contains(&panel.kind);
            let open = theme::button(container(panel.icon.label(panel.label, 14.)).center_y(34))
                .padding([0, 8])
                .width(Fill)
                .style(if cursor == Some(index) {
                    secondary
                } else {
                    theme::text_button
                })
                .on_press(if panel.open {
                    Message::CloseMenu
                } else {
                    panel.toggle
                });
            let pin = theme::button(
                container((if pinned { Icon::PinFilled } else { Icon::Pin }).view(16.)).center(32),
            )
            .padding(0)
            .style(theme::text_button)
            .on_press(Message::TogglePanelPin(panel.kind));
            row![open, pin].align_y(iced::Center).into()
        });
        container(column(rows))
            .width(192)
            .padding(6)
            .style(card)
            .into()
    }

    pub(super) fn discard_settings_edits(&mut self) {
        let draft = if let Some(pending) = &mut self.pending_settings {
            pending.close_on_success = false;
            crate::io_worker::with_live_controls(&pending.submitted, &self.catalog.settings)
        } else {
            self.catalog.settings.clone()
        };
        self.reset_settings_editor(draft);
        self.api_key_draft.clear();
    }

    pub(super) fn toggle_right_panel(&mut self, panel: RightPanel) {
        let next = (self.right_panel.as_ref() != Some(&panel)).then_some(panel);
        self.set_right_panel(next);
    }

    pub(super) fn set_right_panel(&mut self, next: Option<RightPanel>) {
        if self.dictating_note() && self.block_dictation_navigation() {
            self.context_menu = None;
            return;
        }
        self.dismiss_text_menu();
        let width = self.revealed_panel_width();
        let velocity = self.panel_motion.as_ref().map_or(0., |m| m.velocity);
        let previous = std::mem::replace(&mut self.right_panel, next);
        if previous == Some(RightPanel::Preview) {
            self.audio
                .clear_for(&self.preview.as_ref().expect("mounted preview").current.path);
        }
        if previous == Some(RightPanel::Settings) {
            self.discard_settings_edits();
        }
        if self.right_panel.is_some() {
            let moving = previous.is_none() || self.panel_motion.is_some();
            self.finish_panel_motion(previous);
            self.panel_mount = self.panel_mount.wrapping_add(1);
            if moving && width < self.panel_width() + DIVIDER_LINE_WIDTH {
                self.panel_motion = Some(Motion::new(width, velocity, None));
            }
        } else if let Some(panel) = previous {
            if panel == RightPanel::Preview {
                self.preview
                    .as_mut()
                    .expect("mounted preview")
                    .stop_loading();
            }
            if panel == RightPanel::Changes {
                self.changes.stop_loading();
            }
            self.panel_motion = Some(Motion::new(width, velocity, Some(panel)));
        }
        if self.panel_popup_open() {
            self.context_menu = None;
        }
        self.worktrees.popup = None;
        self.view_epoch = self.view_epoch.wrapping_add(1);
    }

    pub(super) fn presented_panel(&self) -> Option<&RightPanel> {
        self.right_panel
            .as_ref()
            .or_else(|| self.closing_panel().map(|p| &p.panel))
    }

    pub(super) fn closing_panel(&self) -> Option<&ClosingPanel> {
        self.panel_motion.as_ref()?.closing.as_ref()
    }

    pub(super) fn closing_panel_mut(&mut self) -> Option<&mut ClosingPanel> {
        self.panel_motion.as_mut()?.closing.as_mut()
    }

    pub(super) fn revealed_panel_width(&self) -> f32 {
        let full = self.panel_width() + DIVIDER_LINE_WIDTH;
        self.panel_motion.as_ref().map_or_else(
            || if self.right_panel.is_some() { full } else { 0. },
            |m| m.width.clamp(0., full),
        )
    }

    fn finish_panel_motion(&mut self, replaced: Option<RightPanel>) {
        let outgoing =
            if let Some(closing) = self.panel_motion.take().and_then(|motion| motion.closing) {
                if let Some(path) = closing.note {
                    self.release_closed_note(&path);
                }
                Some(closing.panel)
            } else {
                replaced
            };
        match outgoing {
            Some(RightPanel::Preview) => self.preview = None,
            Some(RightPanel::Changes) => self.changes.clear(),
            Some(RightPanel::Activity) => self.activity_panel.clear_report(),
            _ => {}
        }
    }

    pub(super) fn advance_panel(&mut self, now: Instant) {
        let target = if self.right_panel.is_some() {
            self.panel_width() + DIVIDER_LINE_WIDTH
        } else {
            0.
        };
        if let Some(motion) = &mut self.panel_motion
            && motion.advance(now, target)
        {
            self.finish_panel_motion(None);
        }
    }
}
