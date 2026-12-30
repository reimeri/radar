use super::*;
use LimitWindow::{FiveHour, Weekly};
use iced::{
    Point, Rectangle, Renderer,
    widget::{canvas, column},
};
use radar_core::store::activity::{
    LimitEvent, LimitEventKind as Kind, LimitForecast, LimitHistory, LimitPoint, LimitSeries,
};

fn label(window: LimitWindow) -> &'static str {
    match window {
        FiveHour => "5-hour",
        Weekly => "Weekly",
    }
}

fn marker(kind: Kind, c: &theme::Colors) -> (&'static str, &'static str, Color) {
    match kind {
        Kind::Automatic => ("●", "Automatic reset", c.success),
        Kind::Manual => ("◆", "Manual reset", c.accent),
        Kind::LikelyManual => ("◇", "Likely manual reset", c.accent),
        Kind::Exhausted => ("▲", "Exhausted", c.danger),
        Kind::Restored => ("■", "Restored", c.success),
        Kind::PlanChanged => ("┊", "Plan changed", c.muted),
    }
}

pub(super) fn view<'a>(
    app: &App,
    history: &'a LimitHistory,
    filter: &Filter,
) -> Option<Element<'a, Message>> {
    let c = &app.preset().colors;
    let (window, controls): (_, Element<_>) = match (
        history.five_hour.points.is_empty(),
        history.weekly.points.is_empty(),
    ) {
        (true, true) => return None,
        (true, false) => (Weekly, muted(label(Weekly)).into()),
        (false, true) => (FiveHour, muted(label(FiveHour)).into()),
        (false, false) => {
            let selected = app.activity_panel.limit_window;
            let button = |w| {
                theme::button(text(label(w)).size(12))
                    .style(if selected == w {
                        theme::primary
                    } else {
                        theme::panel_secondary
                    })
                    .padding([4, 8])
                    .on_press(msg(Action::LimitWindow(w)))
            };
            (
                selected,
                row![button(FiveHour), button(Weekly)].spacing(2).into(),
            )
        }
    };
    let (series, color) = match window {
        FiveHour => (&history.five_hour, c.accent),
        Weekly => (&history.weekly, c.warning),
    };
    let filtered =
        filter.project.is_some() || filter.agents != Agents::All || filter.model.is_some();
    let title = column![
        theme::primary_label("Usage limits").size(14),
        filtered.then(|| muted("Account-wide").size(11))
    ]
    .width(Fill);
    let hover = app.activity_panel.limit_hover;
    let now = Local::now().timestamp_millis();
    let forecast = match &app.account_limits {
        Some(Ok(live)) if !app.resets.busy() => history.forecast(window, live, now),
        _ => None,
    };
    let chart = widget::canvas(Plot {
        start_ms: history.start_ms,
        end_ms: forecast.map_or(history.end_ms, |f| f.observed_ms),
        series,
        period: app.activity_panel.period,
        window,
        color,
        forecast,
        hover,
    })
    .width(Fill)
    .height(146);
    let chart = match hover {
        Some(Hover::Event(index)) => match series.events.get(index) {
            Some(event) => {
                panel_tip_with_content(chart, event_tip(event, c), tooltip::Position::Top)
            }
            None => chart.into(),
        },
        Some(Hover::Reading {
            from,
            to,
            remaining,
        }) => {
            let stamp = if from == to {
                time(from)
            } else {
                format!("{} –\n{}", time(from), time(to))
            };
            tip(chart, format!("{stamp}\n{}  {remaining}%", label(window)))
        }
        Some(Hover::Forecast { at, remaining }) if forecast.is_some() => tip(
            chart,
            format!("{}\n{} {remaining}% (Estimate)", time(at), label(window)),
        ),
        _ => chart.into(),
    };
    let mut body = column![
        row![title, controls].align_y(Center),
        chart,
        container(forecast.map(|f| {
            let (summary, reset, ink) = if let Some(at) = f.exhausted_ms() {
                let summary = if f.remaining == 0 {
                    "0% remaining".to_owned()
                } else if at <= now {
                    "Est. 0% now".to_owned()
                } else {
                    let eta = account_limits::countdown(((at - now) as u64).div_ceil(1000));
                    format!("Est. 0% in {eta}")
                };
                (summary, format!("Reset {}", time(f.reset_ms)), c.danger)
            } else {
                (
                    format!("Est. {}% left at reset", f.remaining_at(f.reset_ms)),
                    time(f.reset_ms),
                    color,
                )
            };
            row![
                tip(ellipsized_text(&summary, 12., Some(ink)), summary),
                muted(reset).size(11)
            ]
            .align_y(Center)
            .spacing(6)
        }))
        .height(16)
    ]
    .spacing(6);
    if !series.events.is_empty() {
        let mut legend = row![].spacing(12);
        for kind in [
            Kind::Automatic,
            Kind::Manual,
            Kind::LikelyManual,
            Kind::Exhausted,
            Kind::Restored,
            Kind::PlanChanged,
        ] {
            if series.events.iter().any(|e| e.kind == kind) {
                let (symbol, name, color) = marker(kind, c);
                legend = legend.push(
                    row![text(symbol).size(12).color(color), muted(name).size(11)]
                        .align_y(Center)
                        .spacing(4),
                );
            }
        }
        body = body.push(legend.wrap().vertical_spacing(4));
    }
    Some(body.into())
}

struct Plot<'a> {
    start_ms: i64,
    end_ms: i64,
    series: &'a LimitSeries,
    period: u64,
    window: LimitWindow,
    color: Color,
    forecast: Option<LimitForecast>,
    hover: Option<Hover>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Hover {
    Event(usize),
    Reading { from: i64, to: i64, remaining: u8 },
    Forecast { at: i64, remaining: u8 },
}

fn local(ms: i64) -> chrono::DateTime<Local> {
    chrono::DateTime::from_timestamp_millis(ms)
        .unwrap()
        .with_timezone(&Local)
}

fn time(ms: i64) -> String {
    local(ms).format("%b %-d, %H:%M").to_string()
}

fn event_tip(event: &LimitEvent, c: &theme::Colors) -> Element<'static, Message> {
    let mut value = format!("{}\n{}", time(event.at_ms), marker(event.kind, c).1);
    if event.kind == Kind::Automatic {
        value.push_str(" (inferred)");
    } else if event.after.is_none() {
        value.push_str("\nAccount action only");
    }
    let change = |before: String, after: String| {
        row![
            text(before).size(12),
            container(Icon::ArrowRight.view(16.)).clip(true),
            text(after).size(12)
        ]
        .align_y(Center)
        .spacing(4)
    };
    let mut content = column![text(value).size(12)];
    if let (Some(before), Some(after)) = (&event.before, &event.after) {
        if event.kind == Kind::PlanChanged {
            if let (Some(a), Some(b)) = (&before.plan_type, &after.plan_type) {
                content = content.push(change(a.clone(), b.clone()));
            }
        } else {
            for w in [FiveHour, Weekly] {
                if let (Some(a), Some(b)) = (w.get(before), w.get(after)) {
                    content = content.push(change(
                        format!("{}  {}%", label(w), a.remaining),
                        format!("{}%", b.remaining),
                    ));
                }
            }
        }
    }
    content.into()
}

impl canvas::Program<Message> for Plot<'_> {
    type State = Option<Point>;

    fn update(
        &self,
        position: &mut Self::State,
        event: &canvas::Event,
        bounds: Rectangle,
        cursor: mouse::Cursor,
    ) -> Option<canvas::Action<Message>> {
        if !matches!(
            event,
            canvas::Event::Mouse(_) | canvas::Event::Window(window::Event::RedrawRequested(_))
        ) {
            return None;
        }
        let selection = cursor
            .position_in(bounds)
            .and_then(|cursor| self.selection(bounds, cursor));
        let (point, hover) = selection.unzip();
        let moved = *position != point;
        *position = point;
        if hover != self.hover {
            Some(canvas::Action::publish(msg(Action::LimitHover(hover))))
        } else {
            moved.then(canvas::Action::request_redraw)
        }
    }

    fn draw(
        &self,
        position: &Self::State,
        renderer: &Renderer,
        theme: &Theme,
        bounds: Rectangle,
        _: mouse::Cursor,
    ) -> Vec<canvas::Geometry> {
        let mut frame = canvas::Frame::new(renderer, bounds.size());
        let c = theme::colors(theme);
        let (x, y, Size { width, height }) = self.axes(bounds);
        for n in [0, 25, 50, 75, 100] {
            frame.fill_rectangle(Point::new(38., y(n)), Size::new(width, 1.), c.border);
            frame.fill_text(canvas::Text {
                content: format!("{n}%"),
                position: Point::new(32., y(n)),
                align_x: text::Alignment::Right,
                align_y: iced::alignment::Vertical::Center,
                size: 11.into(),
                color: c.muted,
                ..Default::default()
            });
        }
        self.draw_dates(&mut frame, &x, height, c);
        if let Some(f) = self.forecast {
            let start = Point::new(x(f.observed_ms), y(f.remaining));
            let right = x(f.reset_ms);
            let span = right - start.x;
            let exhausted = f.exhausted_ms();
            let ink = if exhausted.is_some() {
                c.danger
            } else {
                self.color
            };
            frame.fill_rectangle(
                Point::new(start.x, 9.),
                Size::new(span, height),
                ink.scale_alpha(0.04),
            );
            frame.fill_rectangle(
                Point::new(start.x, 9.),
                Size::new(1., height),
                ink.scale_alpha(0.45),
            );
            let end_ms = exhausted.unwrap_or(f.reset_ms);
            let end = Point::new(x(end_ms), y(f.remaining_at(end_ms)));
            let mut stroke = canvas::Stroke::default().with_width(1.7).with_color(ink);
            stroke.line_dash.segments = &[5., 3.];
            let line = canvas::Path::new(|p| {
                p.move_to(start);
                p.line_to(end);
                p.line_to(Point::new(right, end.y));
            });
            frame.stroke(&line, stroke);
            frame.fill(&canvas::Path::circle(start, 3.), self.color);
            let endpoint = canvas::Path::circle(end, 3.5);
            frame.fill(&endpoint, c.panel);
            frame.stroke(
                &endpoint,
                canvas::Stroke::default().with_color(ink).with_width(1.7),
            );
        }
        if let Some(pos) = position {
            frame.fill_rectangle(Point::new(pos.x, 9.), Size::new(1., height), c.muted);
        }
        self.trace(&mut frame, &x, &y);
        for event in &self.series.events {
            let pos = self.marker_position(event, &x, &y);
            draw_marker(&mut frame, event.kind, pos, height, c);
        }
        if let Some(pos) = position {
            frame.fill(&canvas::Path::circle(*pos, 3.), c.text);
        }
        vec![frame.into_geometry()]
    }
}

impl Plot<'_> {
    fn axes(&self, bounds: Rectangle) -> (impl Fn(i64) -> f32, impl Fn(u8) -> f32, Size) {
        let width = (bounds.width - 44.).max(0.);
        let height = bounds.height - 38.;
        let (scale, extra) = match self.forecast {
            Some(f) => {
                let hover_room = width.min(12.);
                (
                    (width - hover_room) / (f.reset_ms - self.start_ms) as f32,
                    hover_room / (f.reset_ms - f.observed_ms) as f32,
                )
            }
            None => (width / (self.end_ms - self.start_ms) as f32, 0.),
        };
        let x = move |ms: i64| {
            38. + (ms - self.start_ms) as f32 * scale + (ms - self.end_ms).max(0) as f32 * extra
        };
        let y = move |v: u8| 9. + height * (1. - f32::from(v) / 100.);
        (x, y, Size::new(width, height))
    }

    fn draw_dates(
        &self,
        frame: &mut canvas::Frame,
        x: impl Fn(i64) -> f32,
        height: f32,
        c: &theme::Colors,
    ) {
        let start = self.start_ms;
        let end = self.end_ms;
        let mut tick = |at, content, align_x| {
            frame.fill_rectangle(Point::new(at, 9. + height), Size::new(1., 4.), c.muted);
            frame.fill_text(canvas::Text {
                content,
                position: Point::new(at, height + 27.),
                align_x,
                align_y: iced::alignment::Vertical::Center,
                size: 11.into(),
                color: c.muted,
                ..Default::default()
            });
        };
        let format = if self.period == 365 {
            "%b %-d, %Y"
        } else {
            "%b %-d"
        };
        tick(
            x(start),
            local(start).format(format).to_string(),
            text::Alignment::Center,
        );
        let spacing = if self.forecast.is_some() {
            62.
        } else if self.period == 365 {
            94.
        } else {
            66.
        };
        let steps = (((x(end) - x(start)) / spacing) as i64).clamp(1, self.period as i64 - 1);
        for i in 1..steps {
            let ms = start + (end - start) * i / steps;
            tick(
                x(ms),
                local(ms).format("%b %-d").to_string(),
                text::Alignment::Center,
            );
        }
        if let Some(f) = self.forecast {
            tick(x(end), "Now".into(), text::Alignment::Center);
            if x(f.reset_ms) - x(end) >= 50. {
                tick(x(f.reset_ms), "Reset".into(), text::Alignment::Right);
            }
        } else {
            tick(
                x(end),
                local(end - 1).format(format).to_string(),
                text::Alignment::Right,
            );
        }
    }

    fn marker_position(
        &self,
        event: &LimitEvent,
        x: impl Fn(i64) -> f32,
        y: impl Fn(u8) -> f32,
    ) -> Point {
        let value = event.after.as_ref().and_then(|v| self.window.get(v));
        Point::new(x(event.at_ms), value.map_or(9., |v| y(v.remaining)))
    }

    fn trace(&self, frame: &mut canvas::Frame, x: impl Fn(i64) -> f32, y: impl Fn(u8) -> f32) {
        let points: Vec<_> = self
            .series
            .points
            .chunk_by(|a, b| b.connected && a.remaining == b.remaining)
            .map(|run| LimitPoint {
                end_ms: run.last().unwrap().end_ms,
                ..run[0]
            })
            .collect();
        let path = canvas::Path::new(|p| {
            let mut groups = points
                .chunk_by(|a, b| {
                    b.connected
                        && b.remaining <= a.remaining
                        && x(a.start_ms).floor() == x(b.start_ms).floor()
                })
                .peekable();
            while let Some(group) = groups.next() {
                let first = &group[0];
                let last = group.last().unwrap();
                let start = Point::new(x(first.start_ms), y(first.remaining));
                if first.connected {
                    p.line_to(start)
                } else {
                    p.move_to(start)
                }
                if group.len() > 1 {
                    p.line_to(Point::new(x(last.start_ms), y(last.remaining)));
                }
                let end = x(last.end_ms);
                let next = groups.peek().map(|g| &g[0]).filter(|n| n.connected);
                match next {
                    Some(n) if n.remaining > last.remaining => {
                        p.line_to(Point::new(x(n.start_ms), y(last.remaining)));
                    }
                    Some(_) if end - x(last.start_ms) < 4. => {}
                    _ => p.line_to(Point::new(end.max(start.x + 0.5), y(last.remaining))),
                }
            }
        });
        let stroke = canvas::Stroke::default()
            .with_line_join(canvas::LineJoin::Round)
            .with_line_cap(canvas::LineCap::Round);
        for (previous, next) in points.iter().zip(points.iter().skip(1)) {
            if next.connected {
                continue;
            }
            let from = Point::new(x(previous.end_ms), y(previous.remaining));
            let to = Point::new(x(next.start_ms), y(next.remaining));
            let mut gap = stroke
                .with_width(1.3)
                .with_color(self.color.scale_alpha(0.7));
            if from.distance(to) > 4. {
                gap.line_dash.segments = &[4., 4.];
            }
            frame.stroke(&canvas::Path::line(from, to), gap);
        }
        for (width, alpha) in [(2.4, 0.18), (1.8, 0.45), (1.2, 1.)] {
            frame.stroke(
                &path,
                stroke
                    .with_width(width)
                    .with_color(self.color.scale_alpha(alpha)),
            );
        }
    }

    fn selection(&self, bounds: Rectangle, cursor: Point) -> Option<(Point, Hover)> {
        let (x, y, _) = self.axes(bounds);
        if cursor.y > y(0) + 9. {
            return None;
        }
        if let Some(f) = self.forecast
            && cursor.x > x(f.observed_ms)
        {
            let start = x(f.observed_ms);
            let right = x(f.reset_ms);
            let px = cursor.x.min(right);
            let fraction = (px - start) / (right - start);
            let at = f.observed_ms
                + ((f.reset_ms - f.observed_ms) as f64 * f64::from(fraction)).round() as i64;
            let remaining = f.remaining_at(at);
            return Some((
                Point::new(px, y(remaining)),
                Hover::Forecast { at, remaining },
            ));
        }
        let mut closest = None;
        let mut distance = 9.;
        for (index, event) in self.series.events.iter().enumerate() {
            let pos = self.marker_position(event, &x, &y);
            let d = if event.kind == Kind::PlanChanged {
                (cursor.x - pos.x).abs() + 4.
            } else {
                cursor.distance(pos)
            };
            if d < distance {
                closest = Some((pos, Hover::Event(index)));
                distance = d;
            }
        }
        if closest.is_some() {
            return closest;
        }
        let points = &self.series.points;
        let index = points.partition_point(|p| x(p.end_ms) < cursor.x);
        let distance =
            |p: &LimitPoint| (cursor.x - cursor.x.clamp(x(p.start_ms), x(p.end_ms))).abs();
        let point = points[index.saturating_sub(1)..(index + 1).min(points.len())]
            .iter()
            .min_by(|a, b| distance(a).total_cmp(&distance(b)))?;
        let left = x(point.start_ms);
        let right = x(point.end_ms);
        let at = cursor.x.clamp(left, right);
        if (at - cursor.x).abs() > 4. {
            return None;
        }
        let (from, to) = if right - left > 8. {
            (point.start_ms, point.end_ms)
        } else {
            let time = if cursor.x - left < right - cursor.x {
                point.start_ms
            } else {
                point.end_ms
            };
            (time, time)
        };
        Some((
            Point::new(at, y(point.remaining)),
            Hover::Reading {
                from,
                to,
                remaining: point.remaining,
            },
        ))
    }
}

fn draw_marker(frame: &mut canvas::Frame, kind: Kind, pos: Point, height: f32, c: &theme::Colors) {
    let Point { x, y } = pos;
    let color = marker(kind, c).2;
    match kind {
        Kind::PlanChanged => {
            for i in (0..height as i32).step_by(7) {
                frame.fill_rectangle(Point::new(x, 9. + i as f32), Size::new(1.5, 4.), color);
            }
        }
        Kind::Automatic => frame.fill(&canvas::Path::circle(pos, 3.5), color),
        Kind::Restored => {
            frame.fill_rectangle(Point::new(x - 3., y - 3.), Size::new(6., 6.), color)
        }
        Kind::Exhausted => frame.fill(
            &canvas::Path::new(|p| {
                p.move_to(Point::new(x, y - 5.));
                p.line_to(Point::new(x + 5., y + 3.));
                p.line_to(Point::new(x - 5., y + 3.));
                p.close();
            }),
            color,
        ),
        Kind::Manual | Kind::LikelyManual => {
            let diamond = canvas::Path::new(|p| {
                p.move_to(Point::new(x, y - 5.));
                p.line_to(Point::new(x + 5., y));
                p.line_to(Point::new(x, y + 5.));
                p.line_to(Point::new(x - 5., y));
                p.close();
            });
            frame.fill(&diamond, if kind == Kind::Manual { color } else { c.panel });
            frame.stroke(
                &diamond,
                canvas::Stroke::default().with_color(color).with_width(1.5),
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hover_tracks_the_forecast_through_exhaustion() {
        let day = 86_400_000;
        let plot = Plot {
            start_ms: 0,
            end_ms: 6 * day,
            series: &LimitSeries::default(),
            period: 7,
            window: Weekly,
            color: Color::WHITE,
            forecast: Some(LimitForecast {
                observed_ms: 6 * day,
                remaining: 75,
                reset_ms: 12 * day,
                elapsed_ms: day,
            }),
            hover: None,
        };
        let bounds = Rectangle::with_size(Size::new(600., 146.));
        let hover = |x| plot.selection(bounds, Point::new(x, 60.)).unwrap().1;
        assert!(
            matches!(hover(360.), Hover::Forecast { at, remaining: 1..=74 } if (6 * day..9 * day).contains(&at))
        );
        assert!(
            matches!(hover(540.), Hover::Forecast { at, remaining: 0 } if (9 * day..12 * day).contains(&at))
        );
    }
}
