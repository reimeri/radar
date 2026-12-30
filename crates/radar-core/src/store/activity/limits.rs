use super::Store;
use crate::auth::limits::{AccountLimits, FIVE_HOUR_SECONDS, WEEKLY_SECONDS, Window};
use anyhow::Result;
use rusqlite::{Connection, params};

const POLL_GAP_MS: i64 = 6 * 60 * 1000;
const SOLID_LINE_INTERVAL_MS: i64 = 3 * 60 * 60 * 1000;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum LimitWindow {
    FiveHour,
    #[default]
    Weekly,
}

impl LimitWindow {
    pub fn get(self, limits: &AccountLimits) -> Option<Window> {
        match self {
            Self::FiveHour => limits.five_hour,
            Self::Weekly => limits.weekly,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LimitEventKind {
    Automatic,
    Manual,
    LikelyManual,
    Exhausted,
    Restored,
    PlanChanged,
}

#[derive(Debug)]
pub struct LimitEvent {
    pub at_ms: i64,
    pub kind: LimitEventKind,
    pub before: Option<AccountLimits>,
    pub after: Option<AccountLimits>,
}

#[derive(Debug)]
pub struct LimitPoint {
    pub start_ms: i64,
    pub end_ms: i64,
    pub remaining: u8,
    pub connected: bool,
}

#[derive(Debug, Default)]
pub struct LimitSeries {
    pub points: Vec<LimitPoint>,
    pub events: Vec<LimitEvent>,
}

#[derive(Debug, Default)]
pub struct LimitHistory {
    pub start_ms: i64,
    pub end_ms: i64,
    pub five_hour: LimitSeries,
    pub weekly: LimitSeries,
    latest: Option<(i64, AccountLimits)>,
}

#[derive(Debug, Clone, Copy)]
pub struct LimitForecast {
    pub observed_ms: i64,
    pub remaining: u8,
    pub reset_ms: i64,
    pub elapsed_ms: i64,
}

impl LimitForecast {
    pub fn remaining_at(self, at_ms: i64) -> u8 {
        let remaining = i64::from(self.remaining);
        let left = remaining * self.elapsed_ms - (100 - remaining) * (at_ms - self.observed_ms);
        if left <= 0 {
            0
        } else {
            ((left + self.elapsed_ms / 2) / self.elapsed_ms).max(1) as u8
        }
    }

    pub fn exhausted_ms(self) -> Option<i64> {
        if self.remaining_at(self.reset_ms) > 0 {
            return None;
        }
        let remaining = u64::from(self.remaining);
        let until_empty = (remaining * self.elapsed_ms as u64).div_ceil(100 - remaining);
        Some(self.observed_ms + until_empty as i64)
    }
}

impl LimitHistory {
    pub fn forecast(
        &self,
        window: LimitWindow,
        live: &AccountLimits,
        now_ms: i64,
    ) -> Option<LimitForecast> {
        let (observed_ms, limits) = self.latest.as_ref()?;
        let observed_ms = *observed_ms;
        let reading = window.get(limits)?;
        if window.get(live)?.resets_at != reading.resets_at
            || !(0..=POLL_GAP_MS).contains(&(now_ms - observed_ms))
        {
            return None;
        }
        let reset_ms = i64::try_from(reading.resets_at?.checked_mul(1000)?).ok()?;
        let seconds = match window {
            LimitWindow::FiveHour => FIVE_HOUR_SECONDS,
            LimitWindow::Weekly => WEEKLY_SECONDS,
        };
        let duration_ms = seconds as i64 * 1000;
        let elapsed_ms = duration_ms - (reset_ms - observed_ms);
        if reset_ms <= now_ms || elapsed_ms <= 0 {
            return None;
        }
        Some(LimitForecast {
            observed_ms,
            remaining: reading.remaining,
            reset_ms,
            elapsed_ms,
        })
    }
}

impl Store {
    pub fn record_limits(
        &self,
        account: &str,
        at: i64,
        limits: Option<&AccountLimits>,
    ) -> Result<()> {
        let data = limits.map(serde_json::to_string).transpose()?;
        let db = self.writer(crate::store::Priority::Background);
        let extended = db.execute(
            "UPDATE activity_limits SET last_seen=?2
             WHERE rowid=(SELECT rowid FROM activity_limits WHERE account=?1
                          ORDER BY observed DESC,rowid DESC LIMIT 1)
               AND limits IS ?3 AND last_seen BETWEEN ?4 AND ?2
               AND NOT EXISTS (SELECT 1 FROM activity_reset WHERE account=?1 AND at>last_seen)",
            params![account, at, data, at - POLL_GAP_MS],
        )?;
        if extended == 0 {
            db.execute(
                "INSERT INTO activity_limits VALUES (?1,?2,?2,?3)",
                params![account, at, data],
            )?;
        }
        self.activity_changes.send_replace(());
        Ok(())
    }

    pub fn record_limit_reset(&self, account: &str, at: i64, likely: bool) -> Result<()> {
        self.writer(crate::store::Priority::Background).execute(
            "INSERT INTO activity_reset VALUES (?1,?2,?3)
             ON CONFLICT(account,at) DO UPDATE SET likely=excluded.likely",
            params![account, at, likely],
        )?;
        self.activity_changes.send_replace(());
        Ok(())
    }
}

pub(super) fn read(
    db: &Connection,
    account: &str,
    start_ms: i64,
    end_ms: i64,
) -> Result<LimitHistory> {
    let mut history = LimitHistory {
        start_ms,
        end_ms,
        ..Default::default()
    };
    let mut query = db.prepare(
        "SELECT observed,last_seen,limits FROM activity_limits
         WHERE account=?1 AND observed < ?3 AND observed >= COALESCE(
           (SELECT max(observed) FROM activity_limits
            WHERE account=?1 AND observed < ?2 AND limits IS NOT NULL),?2)
         ORDER BY observed,rowid",
    )?;
    let mut samples = query.query(params![account, start_ms, end_ms])?;
    let mut resets = db.prepare(
        "SELECT at,likely FROM activity_reset WHERE account=?1 AND at>=?2 AND at<?3 ORDER BY at",
    )?;
    let mut actions = resets
        .query_map(params![account, start_ms - POLL_GAP_MS, end_ms], |r| {
            let likely: bool = r.get(1)?;
            Ok(ManualReset {
                at: r.get(0)?,
                kind: if likely {
                    LimitEventKind::LikelyManual
                } else {
                    LimitEventKind::Manual
                },
                windows: Vec::new(),
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut previous: Option<AccountLimits> = None;
    let mut last_seen = None;
    while let Some(row) = samples.next()? {
        let Some(data) = row.get::<_, Option<String>>(2)? else {
            last_seen = None;
            continue;
        };
        let at: i64 = row.get(0)?;
        let until: i64 = row.get(1)?;
        let current: AccountLimits = serde_json::from_str(&data)?;
        let connected = last_seen.is_some_and(|last: i64| at - last <= SOLID_LINE_INTERVAL_MS);
        let plan_changed = previous
            .as_ref()
            .and_then(|p| p.plan_type.as_ref())
            .zip(current.plan_type.as_ref())
            .is_some_and(|(a, b)| a != b);
        for (window, series) in [
            (LimitWindow::FiveHour, &mut history.five_hour),
            (LimitWindow::Weekly, &mut history.weekly),
        ] {
            let Some(next) = window.get(&current) else {
                continue;
            };
            let old = previous.as_ref().and_then(|p| window.get(p));
            if until >= start_ms {
                series.points.push(LimitPoint {
                    start_ms: at.max(start_ms),
                    end_ms: until.min(end_ms),
                    remaining: next.remaining,
                    connected: connected && old.is_some() && !series.points.is_empty(),
                });
            }
            let mut event = |time, kind| {
                if (start_ms..end_ms).contains(&time) {
                    series.events.push(LimitEvent {
                        at_ms: time,
                        kind,
                        before: previous.clone(),
                        after: Some(current.clone()),
                    });
                }
            };
            if plan_changed {
                event(at, LimitEventKind::PlanChanged);
            }
            let Some(old) = old else { continue };
            if next.remaining == 0 && old.remaining > 0 {
                event(at, LimitEventKind::Exhausted);
            }
            let increased = next.remaining > old.remaining;
            let deadline = old.resets_at.filter(|&t| {
                t <= (at / 1000) as u64 && (increased || next.resets_at.is_some_and(|new| new > t))
            });
            if !increased && deadline.is_none() {
                continue;
            }
            if let Some(reset) = actions.iter_mut().rev().find(|r| r.at <= at)
                && at - reset.at <= POLL_GAP_MS
                && !reset.windows.contains(&window)
            {
                reset.windows.push(window);
                event(reset.at, reset.kind);
            } else if let Some(t) = deadline {
                event(t as i64 * 1000, LimitEventKind::Automatic);
            } else {
                event(at, LimitEventKind::Restored);
            }
        }
        last_seen = Some(until);
        previous = Some(current);
    }
    if let Some(at) = last_seen
        && (start_ms..end_ms).contains(&at)
        && actions.last().is_none_or(|reset| reset.at <= at)
    {
        history.latest = previous.map(|limits| (at, limits));
    }
    for reset in actions {
        if reset.at >= start_ms && reset.windows.is_empty() {
            for series in [&mut history.five_hour, &mut history.weekly] {
                series.events.push(LimitEvent {
                    at_ms: reset.at,
                    kind: reset.kind,
                    before: None,
                    after: None,
                });
            }
        }
    }
    Ok(history)
}

struct ManualReset {
    at: i64,
    kind: LimitEventKind,
    windows: Vec<LimitWindow>,
}
