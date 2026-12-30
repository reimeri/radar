use super::*;
use crate::{session_action::PADDING as ROW_PADDING, session_wave};
use iced::widget::column;

pub(super) enum SidebarRow {
    Heading(Section, usize),
    Session(usize, SessionStatus),
}

#[derive(Clone, Copy)]
pub(super) enum Section {
    Working,
    Attention,
    Sessions,
}

impl Section {
    pub(super) const ALL: [Self; 3] = [Self::Attention, Self::Working, Self::Sessions];

    fn for_status(status: SessionStatus) -> Self {
        match status {
            SessionStatus::Question | SessionStatus::Error => Self::Attention,
            SessionStatus::Working => Self::Working,
            SessionStatus::Unchecked | SessionStatus::Idle => Self::Sessions,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Attention => "NEEDS ATTENTION",
            Self::Working => "WORKING",
            Self::Sessions => "SESSIONS",
        }
    }
}

#[derive(Default)]
pub(super) struct Index {
    main: [Vec<(usize, SessionStatus)>; 3],
    collapsed: [Vec<usize>; 3],
    keys: Vec<usize>,
    pub(super) checkouts: HashSet<PathBuf>,
    search: Vec<Option<SearchRow>>,
}

struct SearchRow {
    session: Arc<SessionSummary>,
    title: String,
    project: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CollapsedSection {
    Working,
    Deferred,
    Settled,
}

impl CollapsedSection {
    pub(super) const ALL: [Self; 3] = [Self::Working, Self::Deferred, Self::Settled];
    pub(super) const FILED: [Self; 2] = [Self::Deferred, Self::Settled];

    pub(super) fn from_filing(kind: FilingKind) -> Self {
        match kind {
            FilingKind::Deferred => Self::Deferred,
            FilingKind::Settled => Self::Settled,
        }
    }

    pub(super) fn scroll_id(self) -> &'static str {
        match self {
            Self::Working => "working-sessions",
            Self::Deferred => "deferred-sessions",
            Self::Settled => "settled-sessions",
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Working => "Working",
            Self::Deferred => "Deferred",
            Self::Settled => "Settled",
        }
    }
}

pub(super) struct CollapsedList {
    pub(super) rows: Vec<usize>,
    pub(super) list: crate::virtual_list::List,
    pub(super) open: bool,
    pub(super) search_open: bool,
}

impl CollapsedList {
    pub(super) fn new() -> Self {
        Self {
            rows: vec![],
            list: crate::virtual_list::List::with_overscan(COLLAPSED_ROW_HEIGHT),
            open: false,
            search_open: true,
        }
    }
}

const SETTLE_FONT_SIZE: f32 = 12.;
pub(super) const SESSION_METADATA_GAP: f32 = 6.;
const SIDEBAR_VERTICAL_INSET: f32 = 4.;
const SIDEBAR_HORIZONTAL_INSET: f32 = 8.;
const HEADER_PADDING: iced::Padding = iced::Padding {
    left: ROW_PADDING,
    right: ROW_PADDING + crate::scrollbar::GUTTER,
    ..iced::Padding::ZERO
};
pub(super) const COLLAPSED_ROW_HEIGHT: f32 = crate::session_action::HEIGHT + 2. * ROW_PADDING;
pub(super) const COLLAPSED_ROW_GAP: f32 = 3.;
pub(super) const COLLAPSED_VISIBLE_ROWS: usize = 10;

impl App {
    fn with_branch(&self, mut project: String, path: &Path) -> String {
        if let Some(branch) = self.sidebar_branches.get(path) {
            project.push_str(" · ");
            project.push_str(branch);
        }
        project
    }

    pub(super) fn sidebar_project_label(
        &self,
        path: &Path,
        size: f32,
    ) -> (String, Element<'static, Message>) {
        let (project, badge) = self.session_project_label(path, size);
        (self.with_branch(project, path), badge)
    }

    fn wave_offset(&self, _status: SessionStatus) -> f32 {
        #[cfg(any(test, feature = "staged-capture"))]
        if matches!(self.launch, crate::Launch::Marketing(_)) {
            return match _status {
                SessionStatus::Working => 0.125,
                SessionStatus::Question => 0.4,
                _ => 0.,
            };
        }
        0.
    }

    fn session_status(&self, s: &SessionSummary) -> SessionStatus {
        let children = self.child_statuses.get(&s.id).copied().unwrap_or_default();
        if s.has_async_question {
            SessionStatus::Question
        } else if self.active_turns.contains(&s.id) || children.running > 0 {
            SessionStatus::Working
        } else if children.needs_attention || s.interrupted || s.needs_attention {
            SessionStatus::Error
        } else if s.unchecked_completion {
            SessionStatus::Unchecked
        } else {
            SessionStatus::Idle
        }
    }

    pub(super) fn prepare_sidebar(&mut self) {
        let mut index = Index::default();
        index.keys.resize(self.sessions.len(), 0);
        for (i, s) in self.sessions.iter().enumerate() {
            if s.child.is_some() {
                continue;
            }
            if !index.checkouts.contains(&s.project) {
                index.checkouts.insert(s.project.clone());
            }
            index.keys[i] = match self.sidebar_keys.get(&s.id) {
                Some(&key) => key,
                None => {
                    let key = self.next_sidebar_key;
                    self.next_sidebar_key += 1;
                    self.sidebar_keys.insert(s.id.clone(), key);
                    key
                }
            };
            if let Some(filing) = s.filing {
                index.collapsed[CollapsedSection::from_filing(filing.kind) as usize].push(i);
                continue;
            }
            let status = self.session_status(s);
            if status == SessionStatus::Working && self.catalog.settings.hide_working_sessions {
                index.collapsed[CollapsedSection::Working as usize].push(i);
            } else {
                index.main[Section::for_status(status) as usize].push((i, status));
            }
        }
        for kind in CollapsedSection::FILED {
            index.collapsed[kind as usize].sort_unstable_by_key(|&i| {
                let s = &self.sessions[i];
                (std::cmp::Reverse(s.filing.expect("filed row").at), &s.id)
            });
        }
        index.search = std::mem::take(&mut self.sidebar_index.search);
        for (row, session) in index.search.iter_mut().zip(&self.sessions) {
            row.take_if(|cached| !Arc::ptr_eq(&cached.session, session));
        }
        self.sidebar_index = index;
        self.filter_sidebar();
    }

    pub(super) fn filter_sidebar(&mut self) {
        let needle = self.search.to_lowercase();
        let mut projects = HashSet::new();
        if !needle.is_empty() {
            for path in &self.sidebar_index.checkouts {
                let name = self.project_name(self.catalog.project_origin(path));
                if self
                    .with_branch(name, path)
                    .to_lowercase()
                    .contains(&needle)
                {
                    projects.insert(path.clone());
                }
            }
        }
        let index = &mut self.sidebar_index;
        if needle.is_empty() {
            index.search = Vec::new();
        } else {
            index.search.resize_with(self.sessions.len(), || None);
        }
        let mut matches = |i: usize| {
            if needle.is_empty() {
                return true;
            }
            let session = &self.sessions[i];
            let row = index.search[i].get_or_insert_with(|| SearchRow {
                session: session.clone(),
                title: session.title.to_lowercase(),
                project: session.project.to_string_lossy().to_lowercase(),
            });
            row.title.contains(&needle)
                || row.project.contains(&needle)
                || projects.contains(&session.project)
        };

        self.sidebar_rows.clear();
        for kind in Section::ALL {
            let start = self.sidebar_rows.len();
            self.sidebar_rows.extend(
                index.main[kind as usize]
                    .iter()
                    .filter(|&&(i, _)| matches(i))
                    .map(|&(i, status)| SidebarRow::Session(i, status)),
            );
            let count = self.sidebar_rows.len() - start;
            if count > 0 {
                self.sidebar_rows
                    .insert(start, SidebarRow::Heading(kind, count));
            }
        }
        for kind in CollapsedSection::ALL {
            let section = &mut self.collapsed[kind as usize];
            section.rows.clear();
            section.rows.extend(
                index.collapsed[kind as usize]
                    .iter()
                    .copied()
                    .filter(|&i| matches(i)),
            );
            let follow_top = section.list.offset <= 1.;
            section.list.reset(
                section
                    .rows
                    .iter()
                    .map(|&i| (index.keys[i], COLLAPSED_ROW_HEIGHT + COLLAPSED_ROW_GAP)),
            );
            if follow_top {
                section.list.offset = 0.;
            }
            if kind != CollapsedSection::Working || self.catalog.settings.hide_working_sessions {
                self.tasks.push(widget::operation::scroll_to(
                    kind.scroll_id(),
                    scrollable::AbsoluteOffset {
                        x: 0.,
                        y: section.list.offset,
                    },
                ));
            }
        }
        self.sidebar_epoch = self.sidebar_epoch.wrapping_add(1);
        self.sidebar_list
            .reset(self.sidebar_rows.iter().map(|row| match row {
                SidebarRow::Heading(kind, _) => (*kind as usize, 36.),
                SidebarRow::Session(i, _) => (index.keys[*i], 53.),
            }));
        if self.sidebar_follow_top {
            self.sidebar_list.offset = 0.;
        }
        self.tasks.push(widget::operation::scroll_to(
            "sessions",
            scrollable::AbsoluteOffset {
                x: 0.,
                y: self.sidebar_list.offset,
            },
        ));
    }

    pub(super) fn sidebar_header(&self) -> Element<'_, Message> {
        let icon: Element<_> = if self.search_active {
            Icon::X.view(14.)
        } else {
            Icon::Search.view(14.)
        };
        let control = theme::button(container(icon).align_left(18).center_y(24))
            .padding(0)
            .width(18)
            .height(24)
            .on_press(Message::ToggleSearch)
            .style(theme::text_button);
        let center: Element<_> = if self.search_active {
            text_menu::Input::Search
                .view("Search sessions…", &self.search)
                .size(13)
                .padding([3.5, 8.])
                .style(theme::input)
                .into()
        } else {
            let badges = row(self
                .catalog
                .projects
                .iter()
                .filter(|p| p.favorite)
                .map(|p| {
                    let id = widget::Id::unique();
                    let badge = container(project_badge_named(&p.path, &p.name())).id(id.clone());
                    theme::button(badge)
                        .padding(0)
                        .on_press(Message::Press(Press::PickProject(p.path.clone(), id, None)))
                        .style(theme::text_button)
                        .into()
                }))
            .spacing(6)
            .align_y(iced::Center);
            container(
                crate::scrollbar::horizontal(badges)
                    .id(crate::pointer_input::FAVORITE_PROJECTS)
                    .direction(scrollable::Direction::Horizontal(
                        scrollable::Scrollbar::hidden(),
                    ))
                    .height(18),
            )
            .center_x(Fill)
            .into()
        };
        row![
            tooltip(
                control,
                text(if self.search_active {
                    "Close search (Esc)"
                } else {
                    "Search sessions"
                })
                .size(12),
                tooltip::Position::Bottom,
            )
            .style(card),
            center,
            tooltip(
                theme::button(container(Icon::Plus.view(16.)).align_right(18).center_y(24))
                    .padding(0)
                    .width(18)
                    .height(24)
                    .on_press(Message::New)
                    .style(theme::text_button),
                text("New session").size(12),
                tooltip::Position::Bottom,
            )
            .style(card),
        ]
        .spacing(6)
        .align_y(iced::Center)
        .height(24)
        .into()
    }

    pub(super) fn sidebar(&self) -> Element<'_, Message> {
        let colors = &self.preset().colors;
        let mut list = column![container(self.sidebar_header()).padding(HEADER_PADDING)].spacing(8);
        let epoch = self.sidebar_epoch;
        let range = self.sidebar_list.visible();
        let mut rows: Vec<(usize, bool, Element<'_, Message>)> = vec![(
            usize::MAX,
            false,
            space().height(self.sidebar_list.prefix(range.start)).into(),
        )];
        for index in range.clone() {
            let content: Element<'_, Message> = match &self.sidebar_rows[index] {
                SidebarRow::Heading(kind, count) => container(
                    text(format!("{}  {count}", kind.label()))
                        .size(10)
                        .style(theme::muted),
                )
                .padding([10., ROW_PADDING])
                .into(),
                SidebarRow::Session(session_index, status) => {
                    let session = &self.sessions[*session_index];
                    let active = self.parent_id() == Some(session.id.as_str());
                    const BADGE_SIZE: f32 = 16.;
                    let (project, badge) = self.sidebar_project_label(&session.project, BADGE_SIZE);
                    let status = *status;
                    let project_line = |leading, trailing: Element<'static, Message>| {
                        row![
                            leading,
                            ellipsized_text(&project, 11., Some(colors.muted)),
                            trailing
                        ]
                        .spacing(SESSION_METADATA_GAP)
                        .align_y(iced::Center)
                    };
                    let metadata: Element<'_, Message> = if status == SessionStatus::Idle {
                        container(badge)
                            .center_y(crate::session_action::HEIGHT)
                            .into()
                    } else {
                        let trailing: Element<'_, Message> = if status == SessionStatus::Unchecked {
                            container(container(space().width(8).height(8)).style(move |_| {
                                container::Style::default()
                                    .background(colors.accent)
                                    .border(iced::Border {
                                        radius: 4.into(),
                                        ..Default::default()
                                    })
                            }))
                            .width(12)
                            .center_y(crate::session_action::HEIGHT)
                            .into()
                        } else {
                            crate::session_action::age(age(session.updated))
                        };
                        project_line(badge, trailing).into()
                    };
                    let content = mouse_area(
                        theme::button(session_wave::wave(
                            container(
                                column![ellipsized_text(&session.title, 13., None), metadata]
                                    .spacing(3),
                            )
                            .padding(ROW_PADDING)
                            .width(Fill),
                            status,
                            colors,
                            self.wave_offset(status),
                        ))
                        .padding(0)
                        .width(Fill)
                        .on_press(Message::Select(session.id.clone()))
                        .style(if active {
                            secondary
                        } else {
                            theme::text_button
                        }),
                    )
                    .on_right_press(Message::Press(Press::SessionMenu(session.id.clone())));
                    if status == SessionStatus::Idle {
                        let line =
                            |trailing| project_line(space().width(BADGE_SIZE).into(), trailing);
                        let actions = row![
                            crate::session_action::control(
                                container(Icon::Clock.view(SETTLE_FONT_SIZE))
                                    .center_x(crate::session_action::HEIGHT)
                                    .center_y(crate::session_action::HEIGHT),
                                Message::FileSession(
                                    session.id.clone(),
                                    FilingAction::File(FilingKind::Deferred)
                                ),
                                "Defer session",
                            ),
                            crate::session_action::control(
                                row![
                                    Icon::Check.view(SETTLE_FONT_SIZE),
                                    text("Settle").size(SETTLE_FONT_SIZE)
                                ]
                                .spacing(4)
                                .align_y(iced::Center),
                                Message::FileSession(
                                    session.id.clone(),
                                    FilingAction::File(FilingKind::Settled)
                                ),
                                "Settle session",
                            )
                        ]
                        .spacing(crate::session_action::GAP)
                        .align_y(iced::Center);
                        crate::session_action::row(
                            content,
                            line(crate::session_action::age(age(session.updated))),
                            line(actions.into()),
                        )
                    } else {
                        content.into()
                    }
                }
            };
            let key = self.sidebar_list.order[index];
            let sensor = widget::sensor(content)
                .key((epoch, key))
                .on_show(move |size| Message::SidebarSize(epoch, key, size.height))
                .on_resize(move |size| Message::SidebarSize(epoch, key, size.height));
            rows.push((
                key,
                matches!(self.sidebar_rows[index], SidebarRow::Session(..)),
                column![sensor, space().height(5.)].into(),
            ));
        }
        rows.push((
            usize::MAX - 1,
            false,
            space()
                .height((self.sidebar_list.total() - self.sidebar_list.prefix(range.end)).max(0.))
                .into(),
        ));
        let rows = crate::keyed_column::animated_column(rows);
        let sessions = scroll(rows)
            .id("sessions")
            .height(Fill)
            .on_scroll(move |v| {
                Message::SidebarScroll(epoch, v.absolute_offset().y, v.bounds().height)
            });
        list = list.push(self.session_list_focus.list(sessions));
        let sections = self.collapsed_sections();
        let collapsed_sections =
            widget::keyed_column(sections.iter().enumerate().map(|(i, &kind)| {
                (
                    kind,
                    self.collapsed_section(kind, i == 0, i + 1 == sections.len()),
                )
            }));
        container(list.push(collapsed_sections))
            .padding(iced::Padding {
                top: SIDEBAR_VERTICAL_INSET,
                right: SIDEBAR_HORIZONTAL_INSET - crate::scrollbar::GUTTER,
                bottom: SIDEBAR_VERTICAL_INSET,
                left: SIDEBAR_HORIZONTAL_INSET,
            })
            .width(self.sidebar_width())
            .height(Fill)
            .style(panel)
            .into()
    }

    pub(super) fn collapsed_sections(&self) -> &'static [CollapsedSection] {
        if self.catalog.settings.hide_working_sessions {
            &CollapsedSection::ALL
        } else {
            &CollapsedSection::FILED
        }
    }

    pub(super) fn collapsed_expanded(&self, kind: CollapsedSection) -> bool {
        if self.search.is_empty() {
            self.collapsed[kind as usize].open
        } else {
            self.collapsed[kind as usize].search_open
        }
    }

    pub(super) fn collapsed_list_visible(&self, kind: CollapsedSection) -> bool {
        self.collapsed_expanded(kind) && !self.collapsed[kind as usize].rows.is_empty()
    }

    pub(super) fn collapsed_list_height(&self, kind: CollapsedSection) -> f32 {
        let cap = self.window_height * 0.45 / self.collapsed_sections().len() as f32;
        self.collapsed[kind as usize]
            .list
            .total()
            .min((COLLAPSED_ROW_HEIGHT + COLLAPSED_ROW_GAP) * COLLAPSED_VISIBLE_ROWS as f32)
            .min(cap)
    }

    fn collapsed_section(
        &self,
        kind: CollapsedSection,
        first: bool,
        last: bool,
    ) -> Element<'_, Message> {
        let collapsed = &self.collapsed[kind as usize];
        let expanded = self.collapsed_expanded(kind);
        let visible = self.collapsed_list_visible(kind);
        let header_padding = HEADER_PADDING
            .top(if first { 8. } else { SIDEBAR_VERTICAL_INSET })
            .bottom(if last || visible {
                8.
            } else {
                SIDEBAR_VERTICAL_INSET
            });
        let header = theme::button(
            row![
                text(kind.label()).size(12).width(Fill),
                text(collapsed.rows.len().to_string()).size(11),
                crate::chevron_icon::chevron_icon(expanded),
            ]
            .spacing(10)
            .align_y(iced::Center),
        )
        .width(Fill)
        .padding(header_padding)
        .style(theme::text_button)
        .on_press(Message::ToggleCollapsed(kind));
        let mut section = column![header];
        if visible {
            let range = collapsed.list.visible();
            let mut rows = vec![(
                usize::MAX,
                space().height(collapsed.list.prefix(range.start)).into(),
            )];
            for index in range.clone() {
                let session = &self.sessions[collapsed.rows[index]];
                let active = self.parent_id() == Some(session.id.as_str());
                let (_, badge) = self.session_project_label(&session.project, 16.);
                let row: Element<'_, Message> = if kind == CollapsedSection::Working {
                    let age = age(session.updated);
                    mouse_area(
                        theme::button(session_wave::wave(
                            container(
                                row![
                                    badge,
                                    ellipsized_text(&session.title, 13., None),
                                    crate::session_action::age(age),
                                ]
                                .spacing(6)
                                .align_y(iced::Center),
                            )
                            .padding(ROW_PADDING)
                            .width(Fill)
                            .height(COLLAPSED_ROW_HEIGHT),
                            SessionStatus::Working,
                            &self.preset().colors,
                            self.wave_offset(SessionStatus::Working),
                        ))
                        .padding(0)
                        .width(Fill)
                        .style(if active {
                            secondary
                        } else {
                            theme::text_button
                        })
                        .on_press(Message::Select(session.id.clone())),
                    )
                    .on_right_press(Message::Press(Press::SessionMenu(session.id.clone())))
                    .into()
                } else {
                    let age = age(session.filing.expect("filed row").at);
                    let trailing_width = text_width(&age, crate::session_action::AGE_SIZE)
                        .ceil()
                        .max(crate::session_action::UNDO_SIZE);
                    let content = mouse_area(
                        theme::button(
                            row![
                                badge,
                                ellipsized_text(&session.title, 13., None),
                                crate::session_action::slot(trailing_width),
                            ]
                            .spacing(6)
                            .align_y(iced::Center),
                        )
                        .padding(ROW_PADDING)
                        .width(Fill)
                        .height(COLLAPSED_ROW_HEIGHT)
                        .style(if active {
                            secondary
                        } else {
                            theme::text_button
                        })
                        .on_press(Message::Select(session.id.clone())),
                    )
                    .on_right_press(Message::Press(Press::SessionMenu(session.id.clone())));
                    crate::session_action::row(
                        content,
                        crate::session_action::age(age),
                        crate::session_action::control(
                            Icon::Undo2.view(crate::session_action::UNDO_SIZE),
                            Message::FileSession(session.id.clone(), FilingAction::Undo),
                            match kind {
                                CollapsedSection::Deferred => "Undo deferral",
                                CollapsedSection::Settled => "Unsettle session",
                                CollapsedSection::Working => unreachable!(),
                            },
                        ),
                    )
                };
                rows.push((
                    collapsed.list.order[index],
                    column![row, space().height(COLLAPSED_ROW_GAP)].into(),
                ));
            }
            rows.push((
                usize::MAX - 1,
                space()
                    .height((collapsed.list.total() - collapsed.list.prefix(range.end)).max(0.))
                    .into(),
            ));
            let epoch = self.sidebar_epoch;
            let sessions = scroll(crate::keyed_column::keyed_column(rows))
                .id(kind.scroll_id())
                .height(self.collapsed_list_height(kind))
                .on_scroll(move |v| {
                    Message::CollapsedScroll(kind, epoch, v.absolute_offset().y, v.bounds().height)
                });
            section = section.push(self.session_list_focus.list(sessions));
            if !last {
                section = section.push(space().height(SIDEBAR_VERTICAL_INSET));
            }
        }
        section.into()
    }
}

pub(super) fn branch_subscription(path: &Path, focus: WindowFocus) -> Subscription<Message> {
    static READERS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(4);
    Subscription::run_with((path.to_owned(), focus), |(path, focus)| {
        let path = path.clone();
        let focus = focus.clone();
        iced::stream::channel(1, async move |mut output| {
            let mut previous = None;
            loop {
                let permit = READERS.acquire().await.expect("branch readers");
                let branch =
                    tokio::time::timeout(Duration::from_secs(5), crate::git::sidebar_branch(&path))
                        .await;
                drop(permit);
                if let Ok(Ok(branch)) = branch
                    && previous.as_ref() != Some(&branch)
                {
                    previous = Some(branch.clone());
                    if output
                        .send(Message::SidebarBranch(path.clone(), branch))
                        .await
                        .is_err()
                    {
                        break;
                    }
                }
                focus
                    .wait(Duration::from_secs(30), Duration::from_secs(120))
                    .await;
            }
        })
    })
}
