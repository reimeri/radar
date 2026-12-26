use super::*;
use chrono::TimeZone;
use iced::theme::palette::mix;
use iced::widget::column;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Scope {
    CurrentMonth,
    Month(NaiveDate),
    Day(NaiveDate),
}

impl Scope {
    pub(super) fn first(self, today: NaiveDate) -> NaiveDate {
        match self {
            Self::CurrentMonth => today,
            Self::Month(date) | Self::Day(date) => date,
        }
        .with_day(1)
        .unwrap()
    }

    pub(super) fn month(date: NaiveDate, today: NaiveDate) -> Self {
        if date.with_day(1) == today.with_day(1) {
            Self::CurrentMonth
        } else {
            Self::Month(date.with_day(1).unwrap())
        }
    }
}

fn arrow(icon: Icon, action: Option<Action>) -> Element<'static, Message> {
    theme::button(icon.view(14.))
        .padding(4)
        .style(theme::text_button)
        .on_press_maybe(action.map(msg))
        .into()
}

pub(super) fn month_controls(start: NaiveDate, today: NaiveDate) -> Element<'static, Message> {
    let earliest = today - Months::new(12);
    row![
        arrow(
            Icon::ArrowLeft,
            (start > earliest).then_some(Action::Month(start - Months::new(1)))
        ),
        panel_tip(
            theme::button(
                text(start.format("%b %Y").to_string())
                    .size(12)
                    .width(Fill)
                    .center()
            )
            .width(Fill)
            .padding([6, 0])
            .on_press(msg(Action::Month(today)))
            .style(theme::text_button),
            "Current month",
            tooltip::Position::Bottom
        ),
        arrow(
            Icon::ArrowRight,
            (start + Months::new(1) <= today).then_some(Action::Month(start + Months::new(1)))
        )
    ]
    .align_y(Center)
    .into()
}

pub(super) fn top_sessions(report: &Report, metric: Metric) -> Vec<(&String, u64)> {
    let mut ranked: Vec<_> = report
        .sessions
        .iter()
        .map(|(id, session)| (id, metric.value(&session.totals)))
        .filter(|(_, count)| *count > 0)
        .collect();
    ranked.sort_by_key(|(_, count)| std::cmp::Reverse(*count));
    ranked
}

pub(super) fn view(app: &App, report: &Report, today: NaiveDate) -> Element<'static, Message> {
    let metric = app.activity_panel.calendar;
    let scope = app.activity_panel.scope;
    let first = scope.first(today);
    let last = first + Months::new(1) - Days::new(1);
    let earliest = today - Months::new(12);
    let value = |date| {
        report
            .calendar
            .get(&date)
            .map_or(0, |day| metric.value(&day.totals))
    };
    let peak = report
        .calendar
        .values()
        .map(|d| metric.value(&d.totals))
        .max()
        .unwrap_or(0)
        .max(1);
    let active = report
        .calendar
        .values()
        .filter(|d| metric.value(&d.totals) > 0)
        .count();
    let title = row![
        text(metric.describe(metric.value(&report.totals)))
            .size(15)
            .width(Fill),
        muted(format!("{active} active days"))
    ]
    .align_y(Center);
    let weekdays =
        row(["M", "T", "W", "T", "F", "S", "S"].map(|d| muted(d).center().width(Fill).into()))
            .spacing(4);
    let mut grid = column![weekdays].spacing(4);
    let mut date = first - Days::new(first.weekday().num_days_from_monday() as u64);
    let c = &app.preset().colors;
    let heat = |ratio: f32| {
        if ratio == 0. {
            c.secondary
        } else {
            mix(c.panel, c.accent, 0.18 + 0.82 * ratio)
        }
    };
    while date <= last {
        let mut week = row![].spacing(4);
        for _ in 0..7 {
            if date < first || date > last {
                week = week.push(space().width(Fill));
            } else {
                let v = value(date);
                let background = heat(v as f32 / peak as f32);
                let enabled = (earliest..=today).contains(&date);
                let color =
                    theme::contrasting_ink(if v == 0 { c.muted } else { c.text }, background);
                let selected = scope == Scope::Day(date);
                let day = if selected {
                    text(date.day()).font(iced::Font {
                        weight: iced::font::Weight::Bold,
                        ..iced::Font::DEFAULT
                    })
                } else {
                    text(date.day())
                };
                let button = theme::button(day.size(12).width(Fill).center())
                    .width(Fill)
                    .padding([7, 0])
                    .on_press_maybe(enabled.then_some(msg(Action::Day(date))))
                    .style(move |theme, status| {
                        let mut style = theme::text_button(theme, status);
                        style.background = Some(background.into());
                        style.text_color = if enabled {
                            color
                        } else {
                            color.scale_alpha(0.45)
                        };
                        style.border = iced::border::rounded(theme::RADIUS_SMALL);
                        if selected || matches!(status, widget::button::Status::Hovered) {
                            style.border = style
                                .border
                                .width(if selected { 2. } else { 1. })
                                .color(if selected {
                                    theme::colors(theme).text
                                } else {
                                    color
                                });
                        }
                        style
                    });
                week = week.push(tip(button, metric.describe(v)));
            }
            date = date.succ_opt().unwrap();
        }
        grid = grid.push(week);
    }
    let mut scale = row![muted("Less")].spacing(4).align_y(Center);
    for level in 0..=4 {
        let color = heat(level as f32 / 4.);
        scale = scale.push(
            container(space())
                .width(11)
                .height(11)
                .style(move |_| container::background(color).border(iced::border::rounded(2))),
        );
    }
    scale = scale.push(muted("More"));
    let mut body = column![title, grid, scale, rule::horizontal(1)].spacing(12);
    let selected = if let Scope::Day(date) = scope {
        let nav = row![
            text(date.format("%A, %b %-d").to_string())
                .size(15)
                .width(Fill),
            arrow(
                Icon::ArrowLeft,
                (date > earliest).then_some(Action::Day(date - Days::new(1)))
            ),
            arrow(
                Icon::ArrowRight,
                (date < today).then_some(Action::Day(date + Days::new(1)))
            ),
            panel_tip(
                arrow(Icon::X, Some(Action::Month(date))),
                "Show full month",
                tooltip::Position::Top
            )
        ]
        .spacing(4)
        .align_y(Center);
        body = body.push(nav);
        let Some(day) = report.calendar.get(&date) else {
            return body.push(muted("No activity on this day.")).into();
        };
        let totals = &day.totals;
        body = body.push(muted(format!(
            "{} · {} · {}",
            Metric::Prompts.describe(totals.prompts),
            Metric::Turns.describe(totals.turns),
            Metric::Tokens.describe(totals.tokens.total())
        )));
        Some(day)
    } else if report.calendar.is_empty() {
        return body.push(muted("No activity this month.")).into();
    } else {
        None
    };
    let (hours, unknown, sessions) = if let Some(day) = selected {
        let mut rows: Vec<_> = day
            .sessions
            .iter()
            .map(|(id, usage)| (id, metric.value(&usage.totals)))
            .collect();
        rows.sort_by_cached_key(|(id, _)| day.sessions[*id].first_ms);
        (&day.hourly_prompts, &day.unattributed, rows)
    } else {
        (
            &report.hourly_prompts,
            &report.unattributed,
            top_sessions(report, metric),
        )
    };
    if hours.iter().any(|&count| count > 0) {
        body = body
            .push(heading("Prompts by hour", "Local time"))
            .push(charts::hourly(app, hours));
    }
    if sessions.is_empty() && unknown.responses == 0 {
        body = body.push(muted("No sessions for this metric."));
    } else if !sessions.is_empty() {
        let label = if selected.is_some() {
            "Sessions"
        } else {
            "Top sessions"
        };
        body = body.push(heading(label, metric.label()));
    }
    let mut list = column![].spacing(2);
    let shown = app.activity_panel.shown;
    let more_sessions = sessions.len() > shown;
    for (id, count) in sessions.into_iter().take(shown) {
        let session = &report.sessions[id];
        let time = selected.map(|day| {
            let at = day.sessions[id].first_ms;
            muted(
                Local
                    .timestamp_millis_opt(at)
                    .unwrap()
                    .format("%H:%M")
                    .to_string(),
            )
        });
        let (project, badge) = app.session_project_label(&session.project, 16.);
        let title = session.title.as_deref().unwrap_or("Deleted session");
        let line = row![
            time,
            badge,
            session.child.as_ref().map(|_| Icon::Bot.view(14.)),
            ellipsized_text(title, 12., None),
            muted(metric.format(count)),
            session.title.as_ref().map(|_| Icon::ArrowUpRight.view(14.))
        ]
        .spacing(6)
        .align_y(Center);
        list = list.push(tip(
            theme::button(line)
                .style(|t, s| theme::menu_button(t, s, false))
                .on_press_maybe(session.title.as_ref().map(|_| Message::Select(id.clone())))
                .width(Fill)
                .padding([6, 1]),
            format!("{project} · {title}"),
        ));
    }
    if more_sessions {
        list = list.push(more());
    }
    if unknown.responses > 0 {
        list = list.push(muted(format!(
            "{} tokens without session data",
            compact_tokens(unknown.tokens.total())
        )));
    }
    body.push(list).into()
}
