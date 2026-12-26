mod calendar;
mod charts;
mod limits;
mod overview;
mod performance;
#[cfg(test)]
mod tests;

use super::*;
use charts::Timeline;
use chrono::{Datelike, Days, Local, Months, NaiveDate};
use iced::{
    Center, Right,
    widget::{column, rule},
};
use radar_core::store::activity::{Agents, Filter, LimitWindow, Report, Totals};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Tab {
    #[default]
    Overview,
    Calendar,
    Performance,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Metric {
    Tokens,
    Output,
    Prompts,
    Turns,
    Tools,
    Time,
}

impl Metric {
    fn value(self, totals: &Totals) -> u64 {
        match self {
            Self::Tokens => totals.tokens.total(),
            Self::Output => totals.tokens.output,
            Self::Prompts => totals.prompts,
            Self::Turns => totals.turns,
            Self::Tools => totals.tools,
            Self::Time => totals.working_time.as_millis() as u64,
        }
    }

    fn format(self, value: u64) -> String {
        match self {
            Self::Time => elapsed(Duration::from_millis(value)),
            _ => compact_tokens(value),
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Tokens => "Tokens",
            Self::Output => "Output tokens",
            Self::Prompts => "Prompts",
            Self::Turns => "Turns",
            Self::Tools => "Tool calls",
            Self::Time => "Work time",
        }
    }

    fn describe(self, value: u64) -> String {
        let label = self.label().to_lowercase();
        let unit = if value == 1 {
            label.trim_end_matches('s')
        } else {
            &label
        };
        format!("{} {unit}", self.format(value))
    }
}

type Loaded<T> = Result<Arc<T>, String>;

#[derive(Clone, Debug)]
pub enum Action {
    Toggle,
    Tab(Tab),
    Period(u64),
    Filters,
    Reset,
    Projects,
    Project(Option<PathBuf>),
    Agents(Agents),
    Model(Option<String>),
    Metric(Metric),
    LimitWindow(LimitWindow),
    LimitHover(Option<limits::Hover>),
    Month(NaiveDate),
    Day(NaiveDate),
    Expand(String),
    More,
    Report(Filter, Loaded<Report>),
    Timeline(String, Loaded<Timeline>),
}

use Message::Activity as msg;

pub(super) struct State {
    tab: Tab,
    period: u64,
    project: Option<PathBuf>,
    agents: Agents,
    model: Option<String>,
    overview: Metric,
    pub(super) limit_account: Option<String>,
    limit_window: LimitWindow,
    limit_hover: Option<limits::Hover>,
    calendar: Metric,
    scope: calendar::Scope,
    report: Option<(Filter, Loaded<Report>)>,
    detail: Option<(String, Option<Loaded<Timeline>>)>,
    shown: usize,
}

const PAGE: usize = 5;

impl Default for State {
    fn default() -> Self {
        Self {
            tab: Tab::Overview,
            period: 30,
            project: None,
            agents: Agents::All,
            model: None,
            overview: Metric::Tokens,
            limit_account: None,
            limit_window: LimitWindow::Weekly,
            limit_hover: None,
            calendar: Metric::Prompts,
            scope: calendar::Scope::CurrentMonth,
            report: None,
            detail: None,
            shown: PAGE,
        }
    }
}

impl State {
    pub(super) fn clear_report(&mut self) {
        self.limit_hover = None;
        self.report = None;
        self.detail = None;
        self.shown = PAGE;
    }

    fn filter(&self, today: NaiveDate) -> Filter {
        let dates = if self.tab == Tab::Calendar {
            let start = self.scope.first(today);
            start..=start + Months::new(1) - Days::new(1)
        } else {
            today - Days::new(self.period - 1)..=today
        };
        Filter {
            dates,
            limit_account: if self.tab == Tab::Overview {
                self.limit_account.clone()
            } else {
                None
            },
            project: self.project.clone(),
            agents: self.agents,
            model: self.model.clone(),
        }
    }
}

#[derive(Clone, Hash)]
enum Query {
    Report(Filter),
    Timeline(String),
}

async fn load<T: Send + 'static>(
    read: impl FnOnce() -> anyhow::Result<T> + Send + 'static,
) -> Loaded<T> {
    tokio::task::spawn_blocking(read)
        .await
        .map_err(radar_core::Error::from)
        .and_then(|r| r)
        .map(Arc::new)
        .map_err(|e| format!("Could not load activity: {e:#}"))
}

fn updates(
    data: &(Updates, WindowFocus, Query),
) -> iced::futures::stream::BoxStream<'static, Message> {
    let (harness, focus, query) = data.clone();
    let store = harness.0.store.clone();
    let mut changes = store.subscribe_activity();
    Box::pin(iced::stream::channel(1, async move |mut output| {
        loop {
            changes.borrow_and_update();
            let reader = store.clone();
            let action = match query.clone() {
                Query::Report(filter) => {
                    let key = filter.clone();
                    Action::Report(filter, load(move || reader.activity_report(&key)).await)
                }
                Query::Timeline(id) => {
                    let key = id.clone();
                    Action::Timeline(
                        id,
                        load(move || reader.turn_timeline(&key).map(Timeline::new)).await,
                    )
                }
            };
            let failed = matches!(
                action,
                Action::Report(_, Err(_)) | Action::Timeline(_, Err(_))
            );
            if output.send(msg(action)).await.is_err() {
                break;
            }
            focus
                .wait(Duration::from_secs(5), Duration::from_secs(60))
                .await;
            if !failed {
                tokio::select! {
                    result = changes.changed() => if result.is_err() { break },
                    _ = tokio::time::sleep(Duration::from_secs(300)) => {}
                }
            }
        }
    }))
}

impl App {
    pub(super) fn activity_subscription(&self) -> Subscription<Message> {
        let Some(harness) = &self.harness else {
            return Subscription::none();
        };
        if self.right_panel != Some(RightPanel::Activity) || self.closing {
            return Subscription::none();
        }
        let subscribe = |query| {
            Subscription::run_with(
                (Updates(harness.clone()), self.focus.clone(), query),
                updates,
            )
        };
        let state = &self.activity_panel;
        let reports = subscribe(Query::Report(state.filter(Local::now().date_naive())));
        if let Some((id, _)) = &state.detail {
            Subscription::batch([reports, subscribe(Query::Timeline(id.clone()))])
        } else {
            reports
        }
    }

    pub(super) fn activity_action(&mut self, action: Action) -> Task<Message> {
        if self.right_panel != Some(RightPanel::Activity) && !matches!(action, Action::Toggle) {
            return Task::none();
        }
        let state = &mut self.activity_panel;
        let today = Local::now().date_naive();
        let before = state.filter(today);
        let tab = state.tab;
        match action {
            Action::Toggle => {
                self.toggle_right_panel(RightPanel::Activity);
                return Task::none();
            }
            Action::Tab(next) => {
                if next == Tab::Calendar && tab != next {
                    state.scope = calendar::Scope::CurrentMonth;
                }
                state.tab = next;
            }
            Action::Filters => {
                self.context_menu = Some(ContextMenu::ActivityFilters { projects: false })
            }
            Action::Reset => {
                state.shown = PAGE;
                state.detail = None;
                state.project = None;
                state.agents = Agents::All;
                state.model = None;
                match tab {
                    Tab::Overview => state.overview = Metric::Tokens,
                    Tab::Calendar => state.calendar = Metric::Prompts,
                    Tab::Performance => {}
                }
                self.context_menu = None;
            }
            Action::Period(period) => state.period = period,
            Action::LimitWindow(window) => {
                state.limit_window = window;
                state.limit_hover = None;
            }
            Action::LimitHover(hover) => state.limit_hover = hover,
            Action::Projects => {
                if let Some(ContextMenu::ActivityFilters { projects }) = &mut self.context_menu {
                    *projects = !*projects;
                }
            }
            Action::Project(project) => {
                state.project = project;
                if let Some(ContextMenu::ActivityFilters { projects }) = &mut self.context_menu {
                    *projects = false;
                }
            }
            Action::Agents(agents) => state.agents = agents,
            Action::Model(model) => state.model = model,
            Action::Metric(metric) => {
                state.shown = PAGE;
                if tab == Tab::Calendar {
                    state.calendar = metric;
                } else {
                    state.overview = metric;
                }
            }
            Action::Month(day) | Action::Day(day) => {
                if tab == Tab::Overview {
                    state.calendar = state.overview;
                }
                state.tab = Tab::Calendar;
                state.shown = PAGE;
                state.scope = if matches!(action, Action::Month(_))
                    || (tab == Tab::Calendar && state.scope == calendar::Scope::Day(day))
                {
                    calendar::Scope::month(day, today)
                } else {
                    calendar::Scope::Day(day)
                };
            }
            Action::More => state.shown += PAGE,
            Action::Expand(id) => {
                state.detail = state
                    .detail
                    .as_ref()
                    .is_none_or(|(current, _)| current != &id)
                    .then_some((id, None));
            }
            Action::Report(filter, result) => {
                if before == filter {
                    if let Some((id, _)) = &state.detail
                        && !result.as_ref().is_ok_and(|r| {
                            r.performance
                                .turns
                                .iter()
                                .take(state.shown)
                                .any(|turn| turn.id == *id)
                        })
                    {
                        state.detail = None;
                    }
                    state.report = Some((filter, result));
                }
            }
            Action::Timeline(id, result) => {
                if let Some((current, timeline)) = &mut state.detail
                    && id == *current
                {
                    *timeline = Some(result);
                }
            }
        }
        let changed = before != state.filter(today);
        if changed {
            state.report = None;
        }
        if tab != state.tab || changed {
            state.limit_hover = None;
            state.detail = None;
            state.shown = PAGE;
            return widget::operation::snap_to("activity", scrollable::RelativeOffset::START);
        }
        Task::none()
    }

    pub(super) fn activity_panel(&self) -> Element<'_, Message> {
        let state = &self.activity_panel;
        let today = Local::now().date_naive();
        let filter = state.filter(today);
        let controls = if state.tab == Tab::Calendar {
            calendar::month_controls(*filter.dates.start(), today)
        } else {
            dropdown(
                [7, 30, 90, 365].map(|n| (n, format!("Last {n} days"))),
                state.period,
                Action::Period,
            )
        };
        let filters_label = self.activity_filter_label();
        let open = matches!(self.context_menu, Some(ContextMenu::ActivityFilters { .. }));
        let filters = panel_tip(
            theme::button(Icon::SlidersHorizontal.view(16.))
                .padding(6)
                .style(if filters_label.is_some() || open {
                    theme::primary
                } else {
                    theme::text_button
                })
                .on_press(msg(Action::Filters)),
            "Activity filters",
            tooltip::Position::Bottom,
        );
        let header = container(
            row![
                right_panel_header("Activity"),
                container(controls).width(119),
                filters
            ]
            .spacing(4)
            .align_y(Center),
        )
        .padding(iced::Padding::ZERO.right(crate::scrollbar::GUTTER));
        let tabs = panels::tabs(
            state.tab,
            [
                (Tab::Overview, "Overview"),
                (Tab::Calendar, "Calendar"),
                (Tab::Performance, "Performance"),
            ],
            12,
            |tab| msg(Action::Tab(tab)),
        );
        let result = state
            .report
            .as_ref()
            .filter(|(key, _)| *key == filter)
            .map(|(_, report)| report);
        let mut content = column![].spacing(12);
        if let Some(label) = filters_label {
            content = content.push(
                row![
                    tip(
                        ellipsized_text(&label, 12., Some(self.preset().colors.accent)),
                        label
                    ),
                    panel_tip(
                        theme::button(Icon::X.view(14.))
                            .padding(3)
                            .style(theme::text_button)
                            .on_press(msg(Action::Reset)),
                        "Reset filters",
                        tooltip::Position::Bottom
                    )
                ]
                .align_y(Center)
                .spacing(6),
            );
        }
        let body: Element<_> = match result {
            None if self.harness.is_none() => muted("Activity storage is unavailable.").into(),
            None => muted("Loading activity…").into(),
            Some(Err(error)) => muted(format!("{error} Retrying automatically.")).into(),
            Some(Ok(report)) => match state.tab {
                Tab::Overview => overview::view(self, report, &filter),
                Tab::Calendar => calendar::view(self, report, today),
                Tab::Performance => performance::view(self, report),
            },
        };
        content = content.push(body);
        self.panel_container(
            column![header, tabs, scroll(content).id("activity").height(Fill)].spacing(10),
        )
    }

    fn activity_filter_label(&self) -> Option<String> {
        let state = &self.activity_panel;
        let mut labels = Vec::new();
        if let Some(path) = &state.project {
            labels.push(self.project_name(path));
        }
        if let Some(id) = &state.model {
            labels.push(model(id).map_or(id.as_str(), |m| m.name).to_owned());
        }
        match state.agents {
            Agents::All => {}
            Agents::Main => labels.push("Main only".into()),
            Agents::Subagents => labels.push("Subagents".into()),
        }
        match state.tab {
            Tab::Overview if state.overview != Metric::Tokens => {
                labels.push(state.overview.label().into())
            }
            Tab::Calendar if state.calendar != Metric::Prompts => {
                labels.push(state.calendar.label().into())
            }
            _ => {}
        }
        (!labels.is_empty()).then(|| labels.join(" · "))
    }

    pub(super) fn activity_filters(&self, projects: bool) -> Element<'static, Message> {
        let state = &self.activity_panel;
        let report = state
            .report
            .as_ref()
            .and_then(|(_, result)| result.as_deref().ok());
        let project_name = state
            .project
            .as_ref()
            .map_or_else(|| "All projects".to_owned(), |p| self.project_name(p));
        let project = theme::button(
            row![
                ellipsized_text(&project_name, 12., None),
                chevron_icon(projects)
            ]
            .align_y(Center)
            .spacing(4),
        )
        .on_press(msg(Action::Projects))
        .width(Fill)
        .padding([5, 7])
        .style(theme::panel_secondary);
        let mut models = std::collections::BTreeSet::new();
        models.extend(state.model.iter().cloned());
        models.extend(MODELS.iter().map(|m| m.id.to_owned()));
        if let Some(report) = report {
            models.extend(report.models.keys().cloned());
        }
        let models =
            std::iter::once((None, "All models".to_owned())).chain(models.into_iter().map(|id| {
                let name = model(&id).map_or_else(|| id.clone(), |m| m.name.to_owned());
                (Some(id), name)
            }));
        let metric = if state.tab == Tab::Calendar {
            state.calendar
        } else {
            state.overview
        };
        let metric = dropdown(
            [
                Metric::Tokens,
                Metric::Output,
                Metric::Prompts,
                Metric::Turns,
                Metric::Tools,
                Metric::Time,
            ]
            .map(|m| (m, m.label())),
            metric,
            Action::Metric,
        );
        let scope = dropdown(
            [
                (Agents::All, "All agents"),
                (Agents::Main, "Main only"),
                (Agents::Subagents, "Subagents"),
            ],
            state.agents,
            Action::Agents,
        );
        let model = dropdown(models, state.model.clone(), Action::Model);
        let mut options = column![
            row![
                theme::primary_label("Filters").size(14).width(Fill),
                theme::button(text("Reset").size(12))
                    .on_press(msg(Action::Reset))
                    .style(theme::text_button),
                theme::button(Icon::X.view(15.))
                    .on_press(Message::CloseMenu)
                    .padding(4)
                    .style(theme::text_button)
            ]
            .align_y(Center)
            .spacing(6),
            muted("Project"),
            project,
            projects.then(|| self.activity_projects(report)),
            muted("Agents"),
            scope,
            muted("Model"),
            model,
        ]
        .spacing(7);
        if state.tab != Tab::Performance {
            options = options.push(muted("Metric")).push(metric);
        }
        let menu = container(scroll(options))
            .padding(12)
            .width(244)
            .style(theme::panel_card);
        container(opaque(menu))
            .align_right(Fill)
            .padding(
                iced::Padding::ZERO
                    .top(RIGHT_PANEL_PADDING + 34.)
                    .right(RAIL_WIDTH + crate::scrollbar::GUTTER)
                    .bottom(10),
            )
            .into()
    }

    fn activity_projects(&self, report: Option<&Report>) -> Element<'static, Message> {
        let mut paths: std::collections::BTreeSet<_> =
            self.catalog.projects.iter().map(|p| &p.path).collect();
        if let Some(report) = report {
            paths.extend(report.projects.keys());
        }
        let current = self.activity_panel.project.as_ref();
        let all = current.is_none();
        let mut list = column![
            theme::button(text("All projects").size(12))
                .style(move |t, s| theme::menu_button(t, s, all))
                .on_press(msg(Action::Project(None)))
                .width(Fill)
                .padding([6, 8])
        ];
        for path in paths {
            let selected = current == Some(path);
            let name = self.project_name(path);
            let label = row![
                project_badge_named(path, &name),
                ellipsized_text(&name, 12., None)
            ]
            .spacing(7)
            .align_y(Center);
            list = list.push(tip(
                theme::button(label)
                    .width(Fill)
                    .padding([6, 8])
                    .on_press(msg(Action::Project(Some(path.clone()))))
                    .style(move |t, s| theme::menu_button(t, s, selected)),
                path.display().to_string(),
            ));
        }
        container(list).style(theme::panel_card).padding(4).into()
    }
}

#[derive(Clone, PartialEq)]
struct Choice<T>(T, String);
impl<T> std::fmt::Display for Choice<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.1)
    }
}

fn dropdown<T: Clone + PartialEq + 'static>(
    items: impl IntoIterator<Item = (T, impl Into<String>)>,
    selected: T,
    action: fn(T) -> Action,
) -> Element<'static, Message> {
    let options = items
        .into_iter()
        .map(|(value, name)| Choice(value, name.into()))
        .collect::<Vec<_>>();
    let current = options.iter().find(|c| c.0 == selected).cloned();
    theme::dropdown(options, current, move |c| msg(action(c.0)))
        .text_size(12)
        .padding([5, 7])
        .into()
}

fn muted<'a>(value: impl text::IntoFragment<'a>) -> widget::Text<'a> {
    text(value).size(12).style(theme::muted)
}

fn heading<'a>(name: &'static str, detail: impl text::IntoFragment<'a>) -> Element<'a, Message> {
    row![
        theme::primary_label(name).size(14).width(Fill),
        muted(detail)
    ]
    .align_y(Center)
    .into()
}

fn more() -> Element<'static, Message> {
    theme::button(text("Show more").size(12))
        .on_press(msg(Action::More))
        .style(theme::text_button)
        .padding([4, 2])
        .into()
}

fn elapsed(d: Duration) -> String {
    let secs = d.as_secs();
    if secs >= 3600 {
        format!("{}h {:02}m", secs / 3600, secs % 3600 / 60)
    } else if secs >= 60 {
        format!("{}m {:02}s", secs / 60, secs % 60)
    } else if d.is_zero() {
        "0s".into()
    } else if secs == 0 {
        format!("{}ms", d.as_millis())
    } else {
        format!("{:.1}s", d.as_secs_f64())
    }
}

fn tip<'a>(content: impl Into<Element<'a, Message>>, label: String) -> Element<'a, Message> {
    panel_tip(content, label, tooltip::Position::Top)
}
