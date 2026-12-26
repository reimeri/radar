use super::*;
use iced::widget::column;
use iced::{Point, Rectangle, Renderer, widget::canvas};
use radar_core::store::activity::{Outcome, Span, SpanKind, Turn};

pub(super) fn block(color: Color, height: f32) -> Element<'static, Message> {
    container(space())
        .width(Fill)
        .height(height)
        .style(move |_| container::background(color))
        .into()
}

pub(super) fn stat(value: String, label: &'static str) -> widget::Column<'static, Message> {
    column![text(value).size(19), muted(label)]
        .spacing(2)
        .width(Fill)
}

pub(super) fn metric_strip(
    items: [(Icon, String, &'static str); 3],
    accent: Color,
) -> Element<'static, Message> {
    let mut strip = row![].align_y(Center);
    for (i, (icon, value, label)) in items.into_iter().enumerate() {
        if i > 0 {
            strip = strip.push(container(rule::vertical(1)).height(32));
        }
        let value = row![icon.colored(15., accent), text(value).size(16)]
            .spacing(5)
            .align_y(Center);
        strip = strip.push(
            column![value, muted(label).size(11)]
                .align_x(Center)
                .spacing(3)
                .width(Fill),
        );
    }
    strip.into()
}

pub(super) fn meter(value: f64, peak: f64, color: Color) -> Element<'static, Message> {
    let ratio = if peak > 0. { (value / peak) as f32 } else { 0. };
    widget::progress_bar(0.0..=1., ratio)
        .girth(4)
        .style(move |theme| widget::progress_bar::Style {
            background: theme::colors(theme).border.into(),
            bar: color.into(),
            border: iced::border::rounded(2),
        })
        .into()
}

pub(super) fn axis(period: u64, left: NaiveDate, right: NaiveDate) -> Element<'static, Message> {
    let date_format = if period == 365 {
        "%b %-d, %Y"
    } else {
        "%b %-d"
    };
    row![
        muted(left.format(date_format).to_string()).width(Fill),
        space().width(Fill),
        muted(right.format(date_format).to_string())
            .width(Fill)
            .align_x(Right)
    ]
    .into()
}

pub(super) fn hourly(app: &App, hours: &[u64; 24]) -> Element<'static, Message> {
    let c = &app.preset().colors;
    let peak = *hours.iter().max().unwrap();
    let mut bars = row![].spacing(2);
    for (hour, &count) in hours.iter().enumerate() {
        let bar = if count == 0 {
            block(c.border, 2.)
        } else {
            block(c.accent, 48. * count as f32 / peak as f32)
        };
        bars = bars.push(tip(
            container(bar).align_bottom(48.).width(Fill),
            format!("{hour:02}:00 – {:02}:00 · {count} prompts", hour + 1),
        ));
    }
    column![
        bars,
        row![
            muted("00"),
            space().width(Fill),
            muted("06"),
            space().width(Fill),
            muted("12"),
            space().width(Fill),
            muted("18"),
            space().width(Fill),
            muted("24")
        ]
    ]
    .spacing(6)
    .into()
}

#[derive(Debug)]
pub struct Timeline {
    spans: Vec<Span>,
    pub(super) calls: usize,
    pub(super) tokens: u64,
    last_ms: i64,
}

impl Timeline {
    pub(super) fn new(spans: Vec<Span>) -> Self {
        let mut tokens = 0;
        let mut calls = 0;
        let mut last_ms = 0;
        for span in &spans {
            match &span.kind {
                SpanKind::Response { tokens: t, .. } => tokens += t.total(),
                SpanKind::Tool { .. } => calls += 1,
                SpanKind::Subagent { .. } => {}
            }
            last_ms =
                last_ms.max(span.started_ms + span.duration.map_or(0, |d| d.as_millis() as i64));
        }
        Self {
            spans,
            tokens,
            calls,
            last_ms,
        }
    }
}

pub(super) fn timeline<'a>(turn: &Turn, timeline: &'a Timeline) -> Element<'a, Message> {
    let spans = &timeline.spans;
    if spans.is_empty() {
        return muted("No timing samples for this turn.").into();
    }
    let scale = turn
        .duration
        .map_or_else(
            || {
                let end = if turn.outcome == Outcome::Running {
                    Local::now().timestamp_millis()
                } else {
                    timeline.last_ms
                };
                (end - turn.started_ms) as f32 / 1000.
            },
            |d| d.as_secs_f32(),
        )
        .max(0.001);
    row![
        column![muted("Model"), muted("Tools"), muted("Subagents")].spacing(8),
        widget::canvas(Tracks {
            start: turn.started_ms,
            scale,
            spans
        })
        .width(Fill)
        .height(63)
    ]
    .spacing(8)
    .align_y(Center)
    .into()
}

struct Tracks<'a> {
    start: i64,
    scale: f32,
    spans: &'a [Span],
}

impl canvas::Program<Message> for Tracks<'_> {
    type State = ();
    fn draw(
        &self,
        _: &(),
        renderer: &Renderer,
        theme: &Theme,
        bounds: Rectangle,
        _: mouse::Cursor,
    ) -> Vec<canvas::Geometry> {
        let mut frame = canvas::Frame::new(renderer, bounds.size());
        let c = theme::colors(theme);
        for y in [4., 28., 52.] {
            frame.fill_rectangle(Point::new(0., y), Size::new(bounds.width, 7.), c.border);
        }
        let x = |s: f32| bounds.width * (s / self.scale).clamp(0., 1.);
        for span in self.spans {
            let (y, color) = match &span.kind {
                SpanKind::Response { .. } => (4., c.accent),
                SpanKind::Tool { name, .. } if matches!(name.as_str(), "exec" | "wait") => {
                    (28., c.warning.scale_alpha(0.6))
                }
                SpanKind::Tool { .. } => (28., c.warning),
                SpanKind::Subagent { .. } => (52., c.success),
            };
            let start = (span.started_ms - self.start) as f32 / 1000.;
            let end = match span.duration {
                Some(d) => start + d.as_secs_f32(),
                None if matches!(
                    span.kind,
                    SpanKind::Tool {
                        outcome: Outcome::Interrupted,
                        ..
                    }
                ) =>
                {
                    start
                }
                None => self.scale,
            };
            if end < 0. || start > self.scale {
                continue;
            }
            frame.fill_rectangle(
                Point::new(x(start).min(bounds.width - 1.), y),
                Size::new((x(end) - x(start)).max(1.), 7.),
                color,
            );
        }
        vec![frame.into_geometry()]
    }
}
