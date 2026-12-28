use super::*;

pub(super) const INTERVAL: Duration = Duration::from_millis(32);
pub(super) const DRAIN: Duration = Duration::from_millis(300);
const FOLLOW_SECONDS: f64 = 0.13;
const BURST_SECONDS: f64 = 0.35;
const RAMP_SECONDS: f64 = 0.08;
const INITIAL_SPEED: f64 = 120.;

pub(super) struct Playback {
    last: Instant,
    speed: f64,
    fraction: f64,
    finish: Option<Instant>,
}

impl Playback {
    pub(super) fn advance(
        active: Option<Self>,
        previous: Option<&ConversationSnapshot>,
        next: &mut ConversationSnapshot,
        now: Instant,
    ) -> Option<Self> {
        let previous = previous?;
        let row = next.entries.len().checked_sub(1)?;
        let entry = &next.entries[row];
        let EntryKind::Reply { final_at } = entry.kind else {
            return None;
        };
        let writing = match &next.status {
            ConversationStatus::Writing(id) if *id == entry.id => true,
            ConversationStatus::Completed if final_at.is_some() => false,
            ConversationStatus::Thinking if final_at.is_none() => false,
            _ => return None,
        };
        let prior = previous.entries.by_id(&entry.id);
        let shown = prior.map_or("", |e| e.text.as_str());
        if entry.text.len() <= shown.len() {
            return None;
        }
        let pending = entry.text.strip_prefix(shown)?;
        let mut playback = active.filter(|_| prior.is_some()).unwrap_or(Self {
            last: now - INTERVAL,
            speed: INITIAL_SPEED,
            fraction: 0.,
            finish: None,
        });
        if !writing {
            playback.finish.get_or_insert(now + DRAIN);
        }
        let count = playback.step(now, pending.chars().count() as f64)?;
        let (offset, _) = pending.char_indices().nth(count)?;
        let visible = &mut Arc::make_mut(&mut next.session).entries[row];
        visible.text.truncate(shown.len() + offset);
        visible.kind = EntryKind::Reply { final_at: None };
        Some(playback)
    }

    fn step(&mut self, now: Instant, backlog: f64) -> Option<usize> {
        let elapsed = now - self.last;
        if elapsed > Duration::from_millis(500) {
            return None;
        }
        let dt = elapsed.as_secs_f64().min(RAMP_SECONDS);
        let lag = (FOLLOW_SECONDS + backlog * 0.0004).min(BURST_SECONDS);
        self.speed += (backlog / lag - self.speed) * (1. - (-dt / RAMP_SECONDS).exp());
        if let Some(end) = self.finish {
            if now >= end {
                return None;
            }
            self.speed = self.speed.max(backlog / (end - self.last).as_secs_f64());
        }
        let step = self.speed * dt + self.fraction;
        self.fraction = step.fract();
        self.last = now;
        Some((step as usize).max(1))
    }
}
