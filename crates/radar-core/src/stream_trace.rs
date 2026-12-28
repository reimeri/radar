use serde_json::Value;
use std::{
    collections::HashMap,
    fmt,
    hash::{BuildHasher, RandomState},
    io::{self, Write},
    sync::LazyLock,
    time::Instant,
};

static CLOCK: LazyLock<Option<(Instant, RandomState)>> = LazyLock::new(|| {
    std::env::var_os("RADAR_TRACE_STREAM").map(|_| (Instant::now(), RandomState::new()))
});

#[derive(Clone, Copy)]
pub struct Trace {
    start: Instant,
    key: u64,
}

impl Trace {
    pub fn for_session(id: &str) -> Option<Self> {
        CLOCK.as_ref().map(|(start, keys)| Self {
            start: *start,
            key: keys.hash_one(id),
        })
    }

    pub fn log(self, at: Instant, event: fmt::Arguments<'_>) {
        let _ = writeln!(
            io::stderr().lock(),
            "radar stream {:016x} +{:.3}ms {event}",
            self.key,
            (at - self.start).as_secs_f64() * 1000.
        );
    }
}

pub(crate) struct Stream {
    trace: Trace,
    previous: Instant,
    items: HashMap<String, (usize, usize)>,
}

impl Stream {
    pub(crate) fn sent(session: &str) -> Option<Self> {
        let trace = Trace::for_session(session)?;
        let previous = Instant::now();
        trace.log(previous, format_args!("ws sent"));
        Some(Self {
            trace,
            previous,
            items: HashMap::new(),
        })
    }

    pub(crate) fn received(&mut self, at: Instant, event: &Value) {
        let gap = at - self.previous;
        match event["type"].as_str() {
            Some("response.output_text.delta" | "response.refusal.delta") => {
                let (Some(id), Some(text)) = (event["item_id"].as_str(), event["delta"].as_str())
                else {
                    return;
                };
                let next = self.items.len() + 1;
                let (item, total) = self.items.entry(id.to_owned()).or_insert((next, 0));
                *total += text.len();
                self.trace.log(
                    at,
                    format_args!(
                        "ws delta item={item} bytes={} total={total} gap={gap:?}",
                        text.len()
                    ),
                );
            }
            Some("response.output_item.added" | "response.output_item.done") => {
                let kind = match event["item"]["type"].as_str() {
                    Some("reasoning") => "reasoning",
                    Some("message") => "message",
                    _ => return,
                };
                let phase = if event["type"] == "response.output_item.added" {
                    "added"
                } else {
                    "done"
                };
                self.trace
                    .log(at, format_args!("ws {kind} {phase} gap={gap:?}"));
            }
            Some("response.completed") => {
                self.trace.log(at, format_args!("ws completed gap={gap:?}"))
            }
            _ => return,
        }
        self.previous = at;
    }
}
