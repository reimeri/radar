use super::*;
use iced::{
    Rectangle, Vector,
    advanced::{Layout, Widget, layout, renderer, widget::Tree},
    widget::column,
};
use std::time::Instant;

const PICKER_BADGE: f32 = 26.;
const PICKER_NAME: f32 = 14.;
const TITLE_BADGE: f32 = 32.;
const TITLE_NAME: f32 = 24.;

const PICKER_ICON_MIN_WIDTH: f32 = 224.;
const PICKER_INSET: u16 = 4;

impl App {
    pub(super) fn new_session(&self) -> Element<'_, Message> {
        if self.account.is_none() {
            return self.welcome_card();
        }
        widget::responsive(|size| {
            const MAX_PICKER: f32 = 500.;
            let gutter = crate::scrollbar::GUTTER;
            let picker_width = (size.width - 28. - gutter).clamp(0., MAX_PICKER);
            container(
                scroll(self.project_picker(picker_width))
                    .id(crate::pointer_input::PROJECT_PICKER)
                    .width(picker_width + gutter),
            )
            .padding(iced::Padding::from([24, 0]).left(gutter))
            .center(Fill)
            .into()
        })
        .into()
    }

    fn welcome_card(&self) -> Element<'_, Message> {
        use super::settings::SignIn;

        let width = self.center_dimensions().1;
        if width < 200. {
            return container(self.sign_in_controls(SignIn::Compact))
                .center(Fill)
                .into();
        }

        static LOGO: std::sync::LazyLock<widget::svg::Handle> =
            std::sync::LazyLock::new(|| widget::svg::Handle::from_memory(radar_core::APP_ICON));
        let setup = width >= 320. && self.catalog.projects.is_empty() && self.sessions.is_empty();
        let (logo_size, title_size) = if setup { (60, 26) } else { (56, 24) };
        let intro = column![
            widget::svg(LOGO.clone()).width(logo_size).height(logo_size),
            theme::primary_label("Welcome to Radar")
                .size(title_size)
                .center(),
        ]
        .spacing(16)
        .align_x(iced::Center);
        let content = column![intro].align_x(iced::Center).width(Fill);
        let inset = if setup || width < 320. { 8. } else { 16. };
        let welcome = if setup {
            let content = content
                .push(self.appearance_choices())
                .push(self.model_choices())
                .push(self.sign_in_controls(SignIn::Welcome));
            container(content.spacing(28))
                .padding([32, if width < 420. { 16 } else { 34 }])
                .max_width(428)
                .style(super::welcome::card)
        } else {
            container(
                content
                    .push(self.sign_in_controls(SignIn::Standard))
                    .spacing(24),
            )
            .padding([32., 2. * inset])
            .max_width(392)
            .style(card)
        };
        container(scroll(container(welcome).center_x(Fill)))
            .padding(iced::Padding::new(inset).left(inset + crate::scrollbar::GUTTER))
            .center(Fill)
            .into()
    }

    fn project_picker(&self, width: f32) -> Element<'_, Message> {
        let home = std::env::home_dir();
        let mut ordered: Vec<_> = self.catalog.projects.iter().collect();
        ordered.sort_by_key(|p| (p.stashed, !p.favorite));
        let (active, stashed) = ordered.split_at(ordered.partition_point(|p| !p.stashed));
        let divider = || container(widget::rule::horizontal(1)).padding([PICKER_INSET, 12]);
        let rows = |projects: &[&Project]| {
            let mut list = column![];
            for (i, project) in projects.iter().enumerate() {
                if i > 0 {
                    list = list.push(divider());
                }
                list = list.push(self.project_row(project, home.as_deref(), width));
            }
            list
        };
        let mut group = rows(active);
        if !active.is_empty() {
            group = group.push(divider());
        }
        let tight = width < PICKER_ICON_MIN_WIDTH;
        let add: Element<'_, Message> = if active.is_empty() && !tight {
            let icon =
                container(Icon::FolderPlus.view(22.))
                    .center(40)
                    .style(|t| container::Style {
                        background: Some(theme::colors(t).secondary.into()),
                        border: iced::border::rounded(theme::RADIUS_CONTROL),
                        ..Default::default()
                    });
            row![
                icon,
                column![
                    theme::primary_label("Add project").size(15),
                    text("Choose a folder on this computer").size(13),
                ]
                .width(Fill)
                .spacing(2),
                container(Icon::ArrowRight.view(19.)).center_x(26),
            ]
            .spacing(16)
            .align_y(iced::Center)
            .into()
        } else {
            row![
                (!tight).then(|| container(Icon::FolderPlus.view(19.)).center(26)),
                text("Add project").size(14).width(Fill),
                (!tight).then(|| container(Icon::ArrowRight.view(17.)).center_x(26)),
            ]
            .spacing(12)
            .align_y(iced::Center)
            .into()
        };
        let add_padding = if active.is_empty() || tight { 13 } else { 9 };
        group = group.push(
            theme::button(add)
                .on_press_maybe(self.harness.as_ref().map(|_| Message::AddProject))
                .padding([add_padding, if tight { 4 } else { 12 }])
                .width(Fill)
                .style(|t, s| theme::menu_button(t, s, false)),
        );
        let mut content = column![container(group).padding(PICKER_INSET).style(card)]
            .spacing(18)
            .width(Fill);
        if !stashed.is_empty() {
            content = content.push(
                theme::button(
                    row![
                        chevron_icon(self.stashed_open),
                        text("Stashed projects").size(13),
                        text(stashed.len()).size(12),
                    ]
                    .spacing(8)
                    .align_y(iced::Center),
                )
                .on_press(Message::ToggleStashed)
                .padding([6, 0])
                .style(theme::text_button),
            );
            if self.stashed_open {
                content = content.push(container(rows(stashed)).padding(PICKER_INSET).style(card));
            }
        }
        content.into()
    }

    fn project_row(
        &self,
        project: &Project,
        home: Option<&Path>,
        width: f32,
    ) -> Element<'_, Message> {
        let colors = &self.preset().colors;
        let tight = width < PICKER_ICON_MIN_WIDTH;
        let name = project.name();
        let (hide_badge, hide_name) = match &self.project_motion {
            Some(Motion {
                source: ProjectSource::Picker { badge, name },
                ..
            }) if self.new_draft.project.as_ref() == Some(&project.path) => {
                (badge.is_some(), name.is_some())
            }
            _ => (false, false),
        };
        let badge_id = widget::Id::unique();
        let name_id = widget::Id::unique();
        let color = if hide_name {
            Color::TRANSPARENT
        } else {
            colors.text
        };
        let label: Element<'_, Message> =
            container(ellipsized_text(&name, PICKER_NAME, Some(color)))
                .id(name_id.clone())
                .into();
        let labels: Element<'_, Message> = if let Some(parent) = project.path.parent() {
            let path = match home.and_then(|home| parent.strip_prefix(home).ok()) {
                Some(relative) => Path::new("~").join(relative),
                None => parent.to_owned(),
            };
            let folder = ellipsized_text(&path.to_string_lossy(), 13., Some(colors.muted));
            if width < 360. {
                column![label, folder].spacing(2).into()
            } else {
                row![
                    container(label).width(iced::Length::FillPortion(4)),
                    container(folder).width(iced::Length::FillPortion(5)),
                ]
                .spacing(12)
                .align_y(iced::Center)
                .into()
            }
        } else {
            label
        };
        let badge = (!tight).then(|| {
            let badge = if hide_badge {
                space().width(PICKER_BADGE).height(PICKER_BADGE).into()
            } else {
                project_badge_sized(&project.path, &name, PICKER_BADGE)
            };
            container(badge).id(badge_id.clone())
        });
        let content = row![badge, labels].spacing(12).align_y(iced::Center);
        let content = container(content)
            .padding([0, if tight { 4 } else { 12 }])
            .width(Fill);
        let star = if project.favorite {
            Icon::StarFilled
        } else {
            Icon::Star
        };
        let star = container(star.view(16.))
            .center_y(44)
            .center_x(if tight { 32 } else { 52 });
        let favorite = theme::button(star)
            .on_press(Message::Favorite(project.path.clone()))
            .padding(0)
            .style(|t, status| {
                use widget::button::Status;
                let mut style = theme::text_button(t, status);
                if matches!(status, Status::Hovered | Status::Pressed) {
                    style.text_color = theme::colors(t).warning;
                }
                style
            });
        let open = theme::button(row![content, favorite].align_y(iced::Center))
            .on_press(Message::Press(Press::PickProject(
                project.path.clone(),
                badge_id,
                Some(name_id),
            )))
            .padding(0)
            .width(Fill)
            .style(|t, s| theme::menu_button(t, s, false));
        mouse_area(open)
            .on_right_press(Message::Press(Press::ProjectMenu(project.path.clone())))
            .into()
    }
}

pub(super) struct Motion {
    source: ProjectSource,
    leaving_picker: bool,
    started: Instant,
    progress: f32,
}

impl Motion {
    pub(super) fn new(source: ProjectSource, leaving_picker: bool) -> Self {
        Self {
            source,
            leaving_picker,
            started: Instant::now(),
            progress: 0.,
        }
    }

    pub(super) fn advance(&mut self, now: Instant) -> bool {
        let duration = match self.source {
            ProjectSource::Picker { .. } => Duration::from_millis(270),
            ProjectSource::Shortcut(_) => Duration::from_millis(380),
        };
        self.progress =
            now.saturating_duration_since(self.started).as_secs_f32() / duration.as_secs_f32();
        self.progress >= 1.
    }
}

fn fly_shortcut(
    badge: Element<'static, Message>,
    from: Rectangle,
    progress: f32,
) -> Element<'static, Message> {
    let remaining = (1. - progress).powi(3) * (1. + 2.35 * progress);
    let arc = 4. * remaining * (1. - remaining);
    let scale = 1. - (1. - from.width / TITLE_BADGE) * remaining.powi(2) + 0.04 * arc;
    widget::float(badge)
        .scale(scale)
        .translate(move |to, _| {
            let delta = from.center() - to.center();
            let lift = 54_f32.min(-delta.y / 4.);
            delta * remaining - Vector::new(0., lift * arc)
        })
        .into()
}

impl App {
    pub(super) fn project_title(&self, path: &Path) -> Element<'_, Message> {
        let colors = &self.preset().colors;
        let mut heading = text("What are we building?").size(36).align_x(iced::Center);
        let (name, badge) = self.session_project_label(path, TITLE_BADGE);
        let label = |color| {
            crate::ellipsized_text::shrinking_ellipsized_text(&name, TITLE_NAME, Some(color))
        };
        let (badge, name) = match self.project_motion.as_ref().map(|m| (m.source, m.progress)) {
            Some((ProjectSource::Shortcut(from), t)) => {
                let fade = |start: f32, end: f32| {
                    let p = ((t - start) / (end - start)).clamp(0., 1.);
                    p * p * (3. - 2. * p)
                };
                heading = heading.color(colors.text.scale_alpha(fade(0.68, 1.)));
                (
                    fly_shortcut(badge, from, t),
                    label(colors.muted.scale_alpha(fade(0.54, 0.97))),
                )
            }
            Some((
                ProjectSource::Picker {
                    badge: from_badge,
                    name: from_name,
                },
                t,
            )) => {
                let remaining = (1. - t).powi(3);
                let fly = |element: Element<'static, Message>, from: Rectangle, ratio: f32| {
                    let scale = 1. - (1. - ratio) * remaining;
                    widget::float(element)
                        .scale(scale)
                        .translate(move |to, _| {
                            Vector::new(
                                (from.x - to.x) * remaining - to.width * (1. - scale) / 2.,
                                (from.center_y() - to.center_y()) * remaining,
                            )
                        })
                        .into()
                };
                let badge = match from_badge {
                    Some(from) => fly(badge, from, PICKER_BADGE / TITLE_BADGE),
                    None => badge,
                };
                let name = match from_name {
                    Some(from) => {
                        let color = iced::theme::palette::mix(colors.muted, colors.text, remaining);
                        let name_limit = from.width * TITLE_NAME / PICKER_NAME;
                        let width = name_limit
                            + (self.center_dimensions().1 - name_limit) * (1. - remaining);
                        fly(
                            container(label(color)).max_width(width).into(),
                            from,
                            PICKER_NAME / TITLE_NAME,
                        )
                    }
                    None => label(colors.muted),
                };
                (badge, name)
            }
            None => (badge, label(colors.muted)),
        };
        column![heading, row![badge, name].spacing(12).align_y(iced::Center)]
            .spacing(18)
            .align_x(iced::Center)
            .into()
    }

    pub(super) fn center(&self) -> Element<'_, Message> {
        let picker = || column![self.new_session(), self.picker_footer()];
        let Some(session) = self.current() else {
            return stack![space().width(Fill).height(Fill), picker()].into();
        };
        let mut layers = stack![column![
            self.session_view(session),
            self.session_footer(session)
        ]];
        if let Some(motion) = self.project_motion.as_ref().filter(|m| m.leaving_picker) {
            let background = self.preset().colors.background;
            const CROSSOVER: f32 = 1. / 3.;
            let opacity = if motion.progress < CROSSOVER {
                layers = layers.push(
                    container(Element::new(Outgoing(picker().into())))
                        .style(move |_| container::background(background)),
                );
                1. - (1. - motion.progress / CROSSOVER).powi(2)
            } else {
                ((1. - motion.progress) / (1. - CROSSOVER)).powi(2)
            };
            layers = layers.push(
                container(space().width(Fill).height(Fill))
                    .style(move |_| container::background(background.scale_alpha(opacity))),
            );
        }
        layers.into()
    }
}

struct Outgoing<'a>(Element<'a, Message>);

impl Widget<Message, Theme, iced::Renderer> for Outgoing<'_> {
    fn size(&self) -> Size<iced::Length> {
        self.0.as_widget().size()
    }

    fn children(&self) -> Vec<Tree> {
        self.0.as_widget().children()
    }

    fn diff(&self, tree: &mut Tree) {
        self.0.as_widget().diff(tree);
    }

    fn layout(
        &mut self,
        tree: &mut Tree,
        renderer: &iced::Renderer,
        limits: &layout::Limits,
    ) -> layout::Node {
        self.0.as_widget_mut().layout(tree, renderer, limits)
    }

    fn update(
        &mut self,
        _: &mut Tree,
        event: &iced::Event,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        _: &iced::Renderer,
        _: &mut dyn iced::advanced::Clipboard,
        shell: &mut iced::advanced::Shell<'_, Message>,
        _: &Rectangle,
    ) {
        if cursor.is_over(layout.bounds())
            && matches!(event, iced::Event::Mouse(_) | iced::Event::Touch(_))
        {
            shell.capture_event();
        }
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
        self.0
            .as_widget()
            .draw(tree, renderer, theme, style, layout, cursor, viewport);
    }
}
