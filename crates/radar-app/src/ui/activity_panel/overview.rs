use super::*;
use charts::{axis, block, meter, metric_strip};
use iced::theme::palette::mix;
use iced::widget::column;
use radar_core::store::activity::Generation;

pub(super) fn view<'a>(app: &App, report: &'a Report, filter: &Filter) -> Element<'a, Message> {
    let c = &app.preset().colors;
    let state = &app.activity_panel;
    let metric = state.overview;
    let totals = &report.totals;
    let total = metric.value(totals);
    let previous = metric.value(&report.previous);
    let comparison = (state.period != 365 && previous > 0).then(|| {
        muted(format!(
            "{:+.0}% vs prior {} days",
            100. * (total as f64 / previous as f64 - 1.),
            state.period
        ))
    });
    let title = row![
        column![muted(metric.label()), text(metric.format(total)).size(26)].width(Fill),
        comparison
    ]
    .align_y(Center);
    let mut periods = Vec::new();
    let mut from = *filter.dates.start();
    let end = *filter.dates.end();
    while from <= end {
        let to = match state.period {
            365 => from.with_day(1).unwrap() + Months::new(1) - Days::new(1),
            90 => from + Days::new(6),
            _ => from,
        }
        .min(end);
        periods.push((from, to));
        from = to + Days::new(1);
    }
    let mut body = column![
        title,
        trend(app, report, &periods),
        rule::horizontal(1),
        metric_strip(
            [
                (
                    Icon::MessagesSquare,
                    report.sessions.len().to_string(),
                    "Sessions"
                ),
                (
                    Icon::MessageSquare,
                    compact_tokens(totals.prompts),
                    "Prompts"
                ),
                (
                    Icon::CalendarDays,
                    format!("{}/{}", report.calendar.len(), state.period),
                    "Active days"
                ),
            ],
            c.accent
        ),
    ]
    .spacing(15);
    if let Some(chart) = limits::view(app, &report.limits, filter) {
        body = body.push(rule::horizontal(1)).push(chart);
    }
    if report.calendar.is_empty() {
        return body.push(muted("No activity for these filters.")).into();
    }
    let mut projects: Vec<_> = report
        .projects
        .iter()
        .map(|(path, t)| (path, metric.value(t)))
        .filter(|(_, count)| *count > 0)
        .collect();
    projects.sort_by_key(|(_, value)| std::cmp::Reverse(*value));
    if let Some(&(_, peak)) = projects.first() {
        let mut list = column![heading("Projects", metric.label())].spacing(6);
        for &(path, value) in projects.iter().take(state.shown) {
            let (name, badge) = app.session_project_label(path, 16.);
            let portion = (1000. * value as f32 / peak as f32)
                .round()
                .clamp(1., 1000.) as u16;
            let bar = row![
                container(block(c.accent, 6.)).width(iced::Length::FillPortion(portion)),
                (portion < 1000).then(|| space().width(iced::Length::FillPortion(1000 - portion)))
            ]
            .width(Fill);
            let line = row![
                badge,
                ellipsized_text(&name, 13., None),
                bar,
                text(metric.format(value)).size(12).align_x(Right).width(66)
            ]
            .spacing(7)
            .align_y(Center);
            list = list.push(tip(
                theme::button(line)
                    .style(|t, s| theme::menu_button(t, s, false))
                    .width(Fill)
                    .padding([4, 2])
                    .on_press(msg(Action::Project(Some(path.clone())))),
                path.display().to_string(),
            ));
        }
        if projects.len() > state.shown {
            list = list.push(more());
        }
        body = body.push(rule::horizontal(1)).push(list);
    }
    if !report.generation.is_empty() {
        body = body
            .push(rule::horizontal(1))
            .push(generation(&report.generation, c));
    }
    body.push(rule::horizontal(1))
        .push(tokens(totals, c))
        .push(rule::horizontal(1))
        .push(interactions(app, report, &periods))
        .into()
}

fn generation(rows: &[Generation], c: &theme::Colors) -> Element<'static, Message> {
    let latency = rows
        .iter()
        .filter_map(|g| g.latency_seconds)
        .fold(0., f64::max);
    let speed = rows
        .iter()
        .filter_map(|g| g.tokens_per_second)
        .fold(0., f64::max);
    let mut list = column![
        heading("Generation", "Median"),
        row![
            muted("Model").width(Fill),
            muted("First token").align_x(Right).width(Fill),
            muted("Speed").align_x(Right).width(Fill)
        ]
        .spacing(10)
    ]
    .spacing(10);
    for g in rows {
        let name = model(&g.model).map_or(g.model.as_str(), |m| m.name);
        let value = |number: Option<f64>, peak, color, format: fn(f64) -> String| {
            column![
                text(number.map_or_else(|| "—".into(), format))
                    .size(12)
                    .align_x(Right)
                    .width(Fill),
                meter(number.unwrap_or(0.), peak, color)
            ]
            .width(Fill)
            .spacing(4)
        };
        let row = row![
            row![
                crate::ellipsized_text::shrinking_ellipsized_text(name, 13., None),
                g.fast.then(|| Icon::Zap.colored(12., c.warning))
            ]
            .width(Fill)
            .spacing(4)
            .align_y(Center),
            value(g.latency_seconds, latency, c.warning, |n| format!(
                "{n:.1}s"
            )),
            value(g.tokens_per_second, speed, c.accent, |n| format!(
                "{n:.0} tok/s"
            ))
        ]
        .spacing(10)
        .align_y(Center);
        let tier = if g.fast { "Fast" } else { "Standard" };
        list = list.push(tip(
            row,
            format!(
                "{} · {tier}\n{} generated tokens",
                g.model,
                compact_tokens(g.generated_tokens)
            ),
        ));
    }
    list.into()
}

fn tokens(totals: &Totals, c: &theme::Colors) -> Element<'static, Message> {
    let tokens = totals.tokens;
    let total = tokens.total();
    let compaction = totals.compactions;
    let cached = tokens.cached - compaction.cached;
    let reasoning = tokens
        .reasoning
        .map(|n| n - compaction.reasoning.unwrap_or(0));
    let input = tokens.input - compaction.input - cached;
    let output = tokens.output - compaction.output - reasoning.unwrap_or(0);
    let share = |label: &'static str, value: u64, color| {
        let percent = if total == 0 {
            "—".to_owned()
        } else {
            format!("{:.1}%", 100. * value as f64 / total as f64)
        };
        column![
            row![
                muted(label).width(Fill),
                text(compact_tokens(value)).size(12),
                muted(percent).width(56).align_x(Right)
            ]
            .align_y(Center),
            meter(value as f64, total as f64, color)
        ]
        .spacing(5)
    };
    let mut list = column![
        heading("Tokens", compact_tokens(total)),
        share("Input", input, c.accent),
    ]
    .spacing(11);
    if tokens.input > 0 {
        list = list.push(share("Cached input", cached, c.accent));
    }
    list = list.push(share("Output", output, c.success));
    if let Some(reasoning) = reasoning {
        list = list.push(share("Reasoning", reasoning, c.success));
    }
    if compaction.total() > 0 {
        list = list.push(share("Compaction", compaction.total(), c.warning));
    }
    list.into()
}

fn interactions(
    app: &App,
    report: &Report,
    periods: &[(NaiveDate, NaiveDate)],
) -> Element<'static, Message> {
    let c = &app.preset().colors;
    let interval = match app.activity_panel.period {
        365 => "Monthly",
        90 => "Weekly",
        _ => "Daily",
    };
    let mut list = column![heading("Interactions", interval)].spacing(9);
    let line = |label: &'static str, value: fn(&Totals) -> u64, format: fn(u64) -> String| {
        let values: Vec<u64> = periods
            .iter()
            .map(|&(from, to)| {
                report
                    .calendar
                    .range(from..=to)
                    .map(|(_, d)| value(&d.totals))
                    .sum()
            })
            .collect();
        let peak = values.iter().copied().max().unwrap_or(0).max(1);
        let mut bars = row![].spacing(1).align_y(iced::Bottom).width(Fill);
        for (&count, &(from, to)) in values.iter().zip(periods) {
            let date = period_label(from, to);
            let bar = if count == 0 {
                block(c.border, 2.)
            } else {
                block(c.accent, (18. * count as f32 / peak as f32).max(2.))
            };
            bars = bars.push(tip(
                container(bar).width(Fill).align_bottom(18),
                format!("{date}\n{label}: {}", format(count)),
            ));
        }
        row![
            muted(label).width(if app.panel_width() >= 340. {
                iced::Length::Fixed(134.)
            } else {
                iced::Length::FillPortion(2)
            }),
            bars,
            text(format(value(&report.totals)))
                .size(12)
                .width(62)
                .align_x(Right)
        ]
        .spacing(8)
        .align_y(Center)
    };
    list = list
        .push(line("Steering messages", |t| t.steering, compact_tokens))
        .push(line("Questionnaire replies", |t| t.answers, compact_tokens))
        .push(line("Attachments", |t| t.attachments, compact_tokens))
        .push(line("Model responses", |t| t.responses, compact_tokens))
        .push(line("Tool calls", |t| t.tools, compact_tokens))
        .push(line(
            "Total agent time",
            |t| Metric::Time.value(t),
            |v| Metric::Time.format(v),
        ));
    list.into()
}

fn period_label(from: NaiveDate, to: NaiveDate) -> String {
    if from == to {
        from.format("%a, %b %-d").to_string()
    } else {
        format!("{} – {}", from.format("%b %-d"), to.format("%b %-d"))
    }
}

fn trend(
    app: &App,
    report: &Report,
    periods: &[(NaiveDate, NaiveDate)],
) -> Element<'static, Message> {
    let metric = app.activity_panel.overview;
    let c = &app.preset().colors;
    let sub = mix(c.panel, c.accent, 0.55);
    let mut bins = Vec::new();
    for &(from, to) in periods {
        let (mut value, mut child, mut unknown) = (0, 0, 0);
        for (_, day) in report.calendar.range(from..=to) {
            value += metric.value(&day.totals);
            child += metric.value(&day.subagents);
            unknown += metric.value(&day.unattributed);
        }
        bins.push((from, to, value, child, unknown));
    }
    let peak = bins.iter().map(|b| b.2).max().unwrap().max(1);
    let height = |n: u64| 78. * n as f32 / peak as f32;
    let mut bars = row![].spacing(2);
    for (from, to, value, child, unknown) in bins {
        let date = period_label(from, to);
        let mut stack = column![].width(Fill);
        if value == 0 {
            stack = stack.push(block(c.border, 2.));
        }
        for (n, color) in [
            (unknown, c.muted),
            (child, sub),
            (value - child - unknown, c.accent),
        ] {
            if n > 0 {
                stack = stack.push(block(color, height(n).max(1.)));
            }
        }
        let bar = theme::button(container(stack).align_bottom(82).width(Fill))
            .width(Fill)
            .padding(0)
            .style(|t, s| theme::menu_button(t, s, false))
            .on_press(msg(if app.activity_panel.period == 365 {
                Action::Month(to)
            } else {
                Action::Day(to)
            }));
        bars = bars.push(tip(
            bar,
            format!(
                "{date}\n{}: {}\nSubagents: {}",
                metric.label(),
                metric.format(value),
                metric.format(child)
            ),
        ));
    }
    let child = metric.value(&report.subagents);
    let unknown = metric.value(&report.unattributed);
    let main = metric.value(&report.totals) - child - unknown;
    let compact = unknown > 0 && app.panel_width() < 380.;
    let size = if compact && app.panel_width() < 310. {
        10
    } else {
        12
    };
    let item = |name: &str, short: &str, value, color| {
        let label = if compact { short } else { name };
        let count = metric.format(value);
        tip(
            row![
                container(block(color, 7.)).width(7),
                muted(format!("{label} {count}")).size(size)
            ]
            .spacing(4)
            .align_y(Center),
            format!("{name}: {}", metric.describe(value)),
        )
    };
    let labels = row![
        item("Main", "Main", main, c.accent),
        item("Subagents", "Subs", child, sub),
        (unknown > 0).then(|| item("Unattributed", "Other", unknown, c.muted))
    ]
    .spacing(if compact { 6 } else { 18 })
    .align_y(Center)
    .wrap()
    .vertical_spacing(6);
    column![
        bars,
        axis(
            app.activity_panel.period,
            periods[0].0,
            periods.last().unwrap().1
        ),
        labels,
    ]
    .spacing(7)
    .into()
}
