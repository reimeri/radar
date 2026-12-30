mod analysis;
mod limits;
pub use analysis::*;
pub use limits::*;

use super::{Connection, EntryKind, Session, Store};
use crate::provider::Response;
use anyhow::Result;
use chrono::{DateTime, Months, Utc};
use rusqlite::params;
use std::{collections::BTreeMap, os::unix::ffi::OsStrExt};

pub(super) fn initialize(db: &Connection, at: DateTime<Utc>) -> Result<()> {
    let tx = db.unchecked_transaction()?;
    tx.execute_batch(
        "CREATE TABLE IF NOT EXISTS activity_limits (
            account TEXT NOT NULL, observed INTEGER NOT NULL, last_seen INTEGER NOT NULL,
            limits TEXT
        );
        CREATE INDEX IF NOT EXISTS limits_time ON activity_limits(account, observed);
        CREATE TABLE IF NOT EXISTS activity_reset (
            account TEXT NOT NULL, at INTEGER NOT NULL, likely INTEGER NOT NULL,
            PRIMARY KEY(account, at)
        );
        CREATE TABLE IF NOT EXISTS activity_session (
            id TEXT PRIMARY KEY, project BLOB NOT NULL, child TEXT
        );
        CREATE TABLE IF NOT EXISTS activity_prompt (
            session TEXT NOT NULL, sent INTEGER NOT NULL, model TEXT NOT NULL,
            kind TEXT NOT NULL, characters INTEGER NOT NULL, attachments INTEGER NOT NULL
        );
        CREATE INDEX IF NOT EXISTS prompt_time ON activity_prompt(sent);
        CREATE INDEX IF NOT EXISTS prompt_session ON activity_prompt(session);
        CREATE TABLE IF NOT EXISTS activity_turn (
            id TEXT PRIMARY KEY, session TEXT NOT NULL, anchor TEXT, started INTEGER NOT NULL,
            finished INTEGER, outcome TEXT NOT NULL, model TEXT NOT NULL, effort TEXT NOT NULL, fast INTEGER NOT NULL
        );
        CREATE INDEX IF NOT EXISTS turn_time ON activity_turn(started);
        CREATE INDEX IF NOT EXISTS turn_finish ON activity_turn(finished);
        CREATE TABLE IF NOT EXISTS activity_tool (
            session TEXT NOT NULL, call TEXT NOT NULL, turn TEXT, parent TEXT, name TEXT NOT NULL,
            started INTEGER NOT NULL, finished INTEGER, outcome TEXT NOT NULL
        );
        CREATE INDEX IF NOT EXISTS tool_call ON activity_tool(session,call);
        CREATE INDEX IF NOT EXISTS tool_time ON activity_tool(started);
        CREATE TABLE IF NOT EXISTS activity_response (
            completed INTEGER NOT NULL, session TEXT, turn TEXT, model TEXT NOT NULL, effort TEXT,
            fast INTEGER NOT NULL, compaction INTEGER NOT NULL, input INTEGER NOT NULL,
            output INTEGER NOT NULL, cached INTEGER NOT NULL, reasoning INTEGER,
            seconds REAL NOT NULL, latency REAL
        );
        CREATE INDEX IF NOT EXISTS response_time ON activity_response(completed);
        CREATE INDEX IF NOT EXISTS response_session ON activity_response(session);
        CREATE INDEX IF NOT EXISTS response_turn ON activity_response(turn);
        CREATE INDEX IF NOT EXISTS tool_turn ON activity_tool(turn);
        CREATE INDEX IF NOT EXISTS turn_session ON activity_turn(session);
        CREATE INDEX IF NOT EXISTS running_turns ON activity_turn(outcome) WHERE outcome='running';
        CREATE INDEX IF NOT EXISTS running_tools ON activity_tool(outcome) WHERE outcome='running';
        UPDATE activity_turn SET outcome='interrupted' WHERE outcome='running';
        UPDATE activity_tool SET outcome='interrupted' WHERE outcome='running';",
    )?;
    prune(&tx, at)?;
    tx.commit()?;
    Ok(())
}

fn prune(db: &Connection, at: DateTime<Utc>) -> Result<bool> {
    let cutoff = (at - Months::new(12)).timestamp_millis();
    let mut removed = db.execute("DELETE FROM activity_prompt WHERE sent < ?1", [cutoff])?;
    removed += db.execute(
        "DELETE FROM activity_response WHERE completed < ?1",
        [cutoff],
    )?;
    removed += db.execute(
        "DELETE FROM activity_tool WHERE started < ?1 AND outcome != 'running'
            AND (finished IS NULL OR finished < ?1)",
        [cutoff],
    )?;
    removed += db.execute(
        "DELETE FROM activity_turn WHERE started < ?1 AND outcome != 'running'
            AND (finished IS NULL OR finished < ?1)
            AND NOT EXISTS (SELECT 1 FROM activity_tool WHERE turn=activity_turn.id)
            AND NOT EXISTS (SELECT 1 FROM activity_response WHERE turn=activity_turn.id)",
        [cutoff],
    )?;
    if removed > 0 {
        db.execute_batch(
            "DELETE FROM activity_session
             WHERE NOT EXISTS (SELECT 1 FROM activity_prompt WHERE session=activity_session.id)
               AND NOT EXISTS (SELECT 1 FROM activity_response WHERE session=activity_session.id)
               AND NOT EXISTS (SELECT 1 FROM activity_turn WHERE session=activity_session.id)
               AND NOT EXISTS (SELECT 1 FROM activity_tool WHERE session=activity_session.id);",
        )?;
    }
    removed += db.execute("DELETE FROM activity_limits WHERE last_seen < ?1", [cutoff])?;
    removed += db.execute("DELETE FROM activity_reset WHERE at < ?1", [cutoff])?;
    Ok(removed > 0)
}

pub(crate) enum Sample {
    Turn {
        id: String,
        started: i64,
        anchor: Option<String>,
        model: String,
        effort: String,
        fast: bool,
    },
    EndTurn {
        id: String,
        finished: i64,
        outcome: Outcome,
    },
    Response {
        turn: Option<String>,
        completed: i64,
        model: String,
        effort: String,
        fast: bool,
        compaction: bool,
        tokens: Tokens,
        seconds: f64,
        latency: Option<f64>,
    },
    Tool {
        call: String,
        parent: Option<String>,
        turn: Option<String>,
        name: String,
        started: i64,
    },
    EndTool {
        call: String,
        finished: i64,
        outcome: Outcome,
    },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Outcome {
    Running,
    Completed,
    Failed,
    Stopped,
    Interrupted,
}

impl Outcome {
    pub(crate) fn finished(stopped: bool, failed: bool) -> Self {
        if stopped {
            Self::Stopped
        } else if failed {
            Self::Failed
        } else {
            Self::Completed
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Stopped => "stopped",
            Self::Interrupted => "interrupted",
        }
    }
}

impl rusqlite::types::FromSql for Outcome {
    fn column_result(value: rusqlite::types::ValueRef<'_>) -> rusqlite::types::FromSqlResult<Self> {
        match value.as_str()? {
            "running" => Ok(Self::Running),
            "completed" => Ok(Self::Completed),
            "failed" => Ok(Self::Failed),
            "stopped" => Ok(Self::Stopped),
            "interrupted" => Ok(Self::Interrupted),
            _ => Err(rusqlite::types::FromSqlError::InvalidType),
        }
    }
}

impl Sample {
    pub(crate) fn response(
        turn: Option<String>,
        session: &Session,
        response: &Response,
        compaction: bool,
    ) -> Self {
        Self::Response {
            turn,
            completed: Utc::now().timestamp_millis(),
            model: session.model.clone(),
            effort: session.effort.clone(),
            fast: session.fast,
            compaction,
            tokens: Tokens {
                input: response.usage.input,
                output: response.usage.output,
                cached: response.usage.cached,
                reasoning: response.reasoning_tokens,
            },
            seconds: response.request_time.as_secs_f64(),
            latency: response.first_output_latency.map(|d| d.as_secs_f64()),
        }
    }
}

pub(super) fn write(
    store: &Store,
    db: &Connection,
    session: &Session,
    submitted: bool,
    samples: &[Sample],
) -> Result<()> {
    let sid = &session.id;
    if !db
        .prepare_cached("SELECT 1 FROM activity_session WHERE id=?1")?
        .exists([sid])?
    {
        let catalog = store.load_catalog()?;
        let project = catalog.project_origin(&session.project);
        db.execute(
            "INSERT INTO activity_session VALUES (?1,?2,?3)",
            params![
                sid,
                project.as_os_str().as_bytes(),
                session
                    .child
                    .as_ref()
                    .map(serde_json::to_string)
                    .transpose()?
            ],
        )?;
    }
    if submitted {
        let prompt = session
            .entries
            .iter()
            .next_back()
            .expect("submitted message");
        let EntryKind::User {
            sent_at,
            steering,
            questionnaire,
            attachments,
            ..
        } = &prompt.kind
        else {
            unreachable!("submission appends a user entry");
        };
        let (kind, characters) = if let Some(reply) = questionnaire {
            (
                "answer",
                reply
                    .pairs
                    .iter()
                    .map(|p| prompt.text[p.answer.clone()].chars().count())
                    .sum(),
            )
        } else if *steering {
            ("steering", prompt.text.chars().count())
        } else {
            ("prompt", prompt.text.chars().count())
        };
        db.execute(
            "INSERT INTO activity_prompt VALUES (?1,?2,?3,?4,?5,?6)",
            params![
                sid,
                sent_at * 1000,
                session.model,
                kind,
                characters,
                attachments.len()
            ],
        )?;
    }
    for sample in samples {
        match sample {
            Sample::Turn {
                id,
                started,
                anchor,
                model,
                effort,
                fast,
            } => {
                db.execute(
                    "INSERT INTO activity_turn VALUES (?1,?2,?3,?4,NULL,'running',?5,?6,?7)",
                    params![id, sid, anchor, started, model, effort, fast],
                )?;
            }
            Sample::EndTurn {
                id,
                finished,
                outcome,
            } => {
                db.execute(
                    "UPDATE activity_turn SET finished=?1,outcome=?2 WHERE id=?3",
                    params![finished, outcome.label(), id],
                )?;
            }
            Sample::Response {
                completed,
                turn,
                model,
                effort,
                fast,
                compaction,
                tokens,
                seconds,
                latency,
            } => {
                db.prepare_cached(
                    "INSERT INTO activity_response
                        (completed, session, turn, model, effort, fast, compaction, input, output,
                         cached, reasoning, seconds, latency)
                     VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13)",
                )?
                .execute(params![
                    completed,
                    sid,
                    turn,
                    model,
                    effort,
                    fast,
                    compaction,
                    tokens.input,
                    tokens.output,
                    tokens.cached,
                    tokens.reasoning,
                    seconds,
                    latency
                ])?;
            }
            Sample::Tool {
                call,
                parent,
                turn,
                name,
                started,
            } => {
                db.prepare_cached("INSERT INTO activity_tool VALUES (?1,?2,
                    COALESCE((SELECT turn FROM activity_tool WHERE session=?1 AND call=?3 ORDER BY rowid DESC LIMIT 1),?4),
                    ?3,?5,?6,NULL,'running')")?
                    .execute(params![sid,call,parent,turn,name,started])?;
            }
            Sample::EndTool {
                call,
                finished,
                outcome,
            } => {
                db.prepare_cached("UPDATE activity_tool SET finished=?1,outcome=?2 WHERE session=?3 AND call=?4 AND outcome='running'")?
                    .execute(params![finished,outcome.label(),sid,call])?;
            }
        }
    }
    Ok(())
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Tokens {
    pub input: u64,
    pub output: u64,
    pub cached: u64,
    pub reasoning: Option<u64>,
}

impl std::ops::AddAssign for Tokens {
    fn add_assign(&mut self, rhs: Self) {
        self.input += rhs.input;
        self.output += rhs.output;
        self.cached += rhs.cached;
        if let Some(reasoning) = rhs.reasoning {
            *self.reasoning.get_or_insert(0) += reasoning;
        }
    }
}

impl Tokens {
    fn read(row: &rusqlite::Row) -> rusqlite::Result<Self> {
        Ok(Self {
            input: row.get("input")?,
            output: row.get("output")?,
            cached: row.get("cached")?,
            reasoning: row.get("reasoning")?,
        })
    }

    pub fn total(&self) -> u64 {
        self.input + self.output
    }
}

#[derive(Debug)]
pub struct Generation {
    pub model: String,
    pub fast: bool,
    pub generated_tokens: u64,
    pub tokens_per_second: Option<f64>,
    pub latency_seconds: Option<f64>,
}

#[derive(Default)]
struct Rates(BTreeMap<(String, bool), RateSamples>);

#[derive(Default)]
struct RateSamples {
    rates: Vec<f64>,
    latencies: Vec<f64>,
    generated_tokens: u64,
}

impl Rates {
    fn record(
        &mut self,
        model: String,
        fast: bool,
        output: u64,
        seconds: f64,
        latency: Option<f64>,
    ) {
        let samples = self.0.entry((model, fast)).or_default();
        if seconds > 0. && output > 0 {
            samples.generated_tokens += output;
            samples.rates.push(output as f64 / seconds);
        }
        samples.latencies.extend(latency);
    }

    fn finish(self) -> Vec<Generation> {
        self.0
            .into_iter()
            .map(|((model, fast), s)| Generation {
                model,
                fast,
                generated_tokens: s.generated_tokens,
                tokens_per_second: median(s.rates),
                latency_seconds: median(s.latencies),
            })
            .collect()
    }
}

fn median(mut values: Vec<f64>) -> Option<f64> {
    values.sort_unstable_by(f64::total_cmp);
    median_sorted(&values)
}

fn median_sorted(values: &[f64]) -> Option<f64> {
    if values.is_empty() {
        return None;
    }
    let mid = values.len() / 2;
    Some(if values.len().is_multiple_of(2) {
        values[mid - 1].midpoint(values[mid])
    } else {
        values[mid]
    })
}

impl Store {
    pub fn prune_activity(&self) -> Result<()> {
        let mut db = self.writer(super::Priority::Background);
        let tx = db.transaction()?;
        let changed = prune(&tx, Utc::now())?;
        tx.commit()?;
        if changed {
            self.activity_changes.send_replace(());
        }
        Ok(())
    }

    pub fn subscribe_activity(&self) -> tokio::sync::watch::Receiver<()> {
        self.activity_changes.subscribe()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{Days, Local, NaiveDate, TimeZone};
    use std::time::Duration;

    #[test]
    fn limit_forecasts_use_the_latest_poll_and_each_windows_own_reset() -> Result<()> {
        use crate::auth::limits::{AccountLimits, Window};
        use LimitWindow::{FiveHour, Weekly};
        let dir = tempfile::tempdir()?;
        let noon = Local.with_ymd_and_hms(2026, 2, 10, 12, 0, 0).unwrap();
        let store = Store::open_at(dir.path().into(), noon.to_utc())?;
        let mut filter = Filter::new(noon.date_naive()..=noon.date_naive());
        filter.limit_account = Some("a".into());
        let at = |minutes: i64| noon.timestamp_millis() + minutes * 60_000;
        let window = |remaining, reset| {
            Some(Window {
                remaining,
                resets_at: Some((at(reset) / 1000) as u64),
            })
        };
        let limits = AccountLimits {
            five_hour: window(25, 180),
            weekly: window(75, 4 * 24 * 60),
            ..Default::default()
        };
        store.record_limits("a", at(-3), Some(&limits))?;
        store.record_limits("a", at(0), Some(&limits))?;
        let history = store.activity_report(&filter)?.limits;
        let short = history.forecast(FiveHour, &limits, at(1)).unwrap();
        assert_eq!(short.exhausted_ms(), Some(at(40)));
        assert_eq!(short.remaining_at(at(20)), 13);
        assert_eq!(short.remaining_at(at(40)), 0);
        assert_eq!(short.remaining_at(at(180)), 0);
        let week = history.forecast(Weekly, &limits, at(1)).unwrap();
        assert_eq!(week.remaining_at(at(2 * 24 * 60)), 58);
        assert_eq!(week.remaining_at(at(4 * 24 * 60)), 42);
        assert_eq!(week.exhausted_ms(), None);
        assert!(history.forecast(Weekly, &limits, at(60)).is_none());
        let next = AccountLimits {
            five_hour: window(24, 180),
            ..limits.clone()
        };
        let pending = history.forecast(FiveHour, &next, at(1)).unwrap();
        assert_eq!((pending.observed_ms, pending.remaining), (at(0), 25));
        store.record_limits("a", at(1), Some(&next))?;
        let history = store.activity_report(&filter)?.limits;
        let refreshed = history.forecast(FiveHour, &next, at(1)).unwrap();
        assert_eq!((refreshed.observed_ms, refreshed.remaining), (at(1), 24));

        let reset = AccountLimits {
            five_hour: window(100, 301),
            ..limits.clone()
        };
        assert!(history.forecast(FiveHour, &reset, at(1)).is_none());
        assert!(history.forecast(Weekly, &reset, at(1)).is_some());

        store.record_limits("a", at(2), None)?;
        let history = store.activity_report(&filter)?.limits;
        assert!(history.forecast(FiveHour, &limits, at(2)).is_none());
        store.record_limits("a", at(179), Some(&limits))?;
        let history = store.activity_report(&filter)?.limits;
        assert!(history.forecast(FiveHour, &limits, at(180)).is_none());
        assert!(history.forecast(Weekly, &limits, at(180)).is_some());
        Ok(())
    }

    #[test]
    fn account_limits_survive_restart_and_distinguish_resets_from_restorations() -> Result<()> {
        use crate::auth::limits::{AccountLimits, Window};
        use LimitEventKind::*;
        let dir = tempfile::tempdir()?;
        let day = NaiveDate::from_ymd_opt(2026, 2, 10).unwrap();
        let midnight = Local
            .from_local_datetime(&day.and_hms_opt(0, 0, 0).unwrap())
            .unwrap();
        let store = Store::open_at(dir.path().into(), midnight.to_utc())?;
        let at = |minute: i64| midnight.timestamp_millis() + minute * 60_000;
        let window = |remaining, reset| {
            Some(Window {
                remaining,
                resets_at: Some((at(reset) / 1000) as u64),
            })
        };
        let sample = |minute, short, weekly, plan: &str| {
            store.record_limits(
                "a",
                at(minute),
                Some(&AccountLimits {
                    five_hour: short,
                    weekly: window(weekly, 8000),
                    plan_type: Some(plan.to_owned()),
                }),
            )
        };
        sample(-1, window(7, 1), 45, "basic")?;
        sample(0, window(0, 1), 44, "basic")?;
        store.record_limits("a", at(1), None)?;
        sample(2, window(99, 301), 44, "basic")?;
        sample(3, window(99, 301), 44, "basic")?;
        store.record_limit_reset("a", at(4), true)?;
        sample(4, window(99, 301), 44, "basic")?;
        sample(5, window(100, 304), 100, "basic")?;
        store.record_limit_reset("a", at(4), false)?;
        store.record_limits("a", at(6), None)?;
        sample(7, None, 84, "basic")?;
        sample(8, None, 97, "basic")?;
        sample(9, None, 96, "plus")?;
        sample(90, None, 75, "plus")?;
        store.record_limit_reset("a", at(91), true)?;
        store.record_limits("a", at(92), None)?;
        sample(93, None, 100, "plus")?;
        sample(94, window(94, 480), 99, "plus")?;
        sample(274, window(83, 480), 78, "plus")?;
        sample(455, window(56, 480), 63, "plus")?;
        drop(store);

        let store = Store::open_at(dir.path().into(), midnight.to_utc())?;
        let mut filter = Filter::new(day..=day);
        filter.agents = Agents::Subagents;
        filter.limit_account = Some("a".into());
        let limits = store.activity_report(&filter)?.limits;
        let events = |series: &LimitSeries| {
            series
                .events
                .iter()
                .map(|e| (e.at_ms, e.kind))
                .collect::<Vec<_>>()
        };
        assert_eq!(
            events(&limits.five_hour),
            [(at(0), Exhausted), (at(1), Automatic), (at(4), Manual)]
        );
        assert_eq!(
            events(&limits.weekly),
            [
                (at(4), Manual),
                (at(8), Restored),
                (at(9), PlanChanged),
                (at(91), LikelyManual)
            ]
        );
        let reset = &limits.weekly.events[0];
        assert_eq!(reset.before.as_ref().unwrap().weekly.unwrap().remaining, 44);
        assert_eq!(reset.after.as_ref().unwrap().weekly.unwrap().remaining, 100);
        let gaps: Vec<_> = limits
            .weekly
            .points
            .iter()
            .filter(|p| !p.connected)
            .map(|p| p.start_ms)
            .collect();
        assert_eq!(gaps, [at(0), at(2), at(7), at(93), at(455)]);
        let resumed = limits
            .five_hour
            .points
            .iter()
            .find(|p| p.start_ms == at(94))
            .unwrap();
        assert!(!resumed.connected);
        filter.limit_account = Some("b".into());
        assert!(
            store
                .activity_report(&filter)?
                .limits
                .weekly
                .points
                .is_empty()
        );
        drop(store);
        let expired = Store::open_at(dir.path().into(), midnight.to_utc() + Months::new(13))?;
        filter.limit_account = Some("a".into());
        let history = expired.activity_report(&filter)?.limits;
        assert!(history.weekly.points.is_empty() && history.weekly.events.is_empty());
        Ok(())
    }

    #[test]
    fn calendar_filters_and_completed_turn_statistics_survive_restart() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let store = Store::open(dir.path().into())?;
        let noon = Local.with_ymd_and_hms(2025, 6, 18, 12, 0, 0).unwrap();
        let date = noon.date_naive();
        let mut catalog = crate::store::Catalog::default();
        let checkout = dir.path().join("worktrees/feature");
        catalog
            .worktree_origins
            .insert(checkout.clone(), dir.path().to_owned());
        store.save_catalog(&catalog)?;
        let mut session = Session::new(checkout, &Default::default());
        session.accept_submission_at(
            "first".into(),
            "Δx".into(),
            false,
            noon.timestamp() as u64,
            None,
        );
        store.commit_new_session(&session)?;
        let mut earlier = Session::new(session.project.clone(), &Default::default());
        earlier.accept_submission_at(
            "previous".into(),
            "Check the queue".into(),
            false,
            (noon - Days::new(1)).timestamp() as u64,
            None,
        );
        store.commit_new_session(&earlier)?;
        let midnight = date
            .and_hms_opt(0, 0, 0)
            .unwrap()
            .and_local_timezone(Local)
            .unwrap()
            .timestamp_millis();
        let mut samples = vec![
            Sample::Turn {
                id: "overnight".into(),
                started: midnight - 300_000,
                anchor: None,
                model: session.model.clone(),
                effort: session.effort.clone(),
                fast: false,
            },
            Sample::EndTurn {
                id: "overnight".into(),
                finished: midnight + 1_500_000,
                outcome: Outcome::Completed,
            },
            Sample::Tool {
                call: "command".into(),
                parent: None,
                turn: Some("overnight".into()),
                name: "exec_command".into(),
                started: midnight + 30_000,
            },
            Sample::EndTool {
                call: "command".into(),
                finished: midnight + 90_000,
                outcome: Outcome::Completed,
            },
        ];
        for (i, seconds) in [17, 44, 361, 58, 0].into_iter().enumerate() {
            let started = noon.timestamp_millis() + i as i64 * 600_000;
            samples.push(Sample::Turn {
                id: i.to_string(),
                started,
                anchor: None,
                model: session.model.clone(),
                effort: session.effort.clone(),
                fast: false,
            });
            if seconds != 0 {
                samples.push(Sample::EndTurn {
                    id: i.to_string(),
                    finished: started + seconds * 1000,
                    outcome: Outcome::Completed,
                });
            }
        }
        write(&store, &store.db.foreground(), &session, false, &samples)?;
        store.save_catalog(&crate::store::Catalog::default())?;
        drop(store);
        let store = Store::open_at(dir.path().into(), noon.to_utc() + Days::new(1))?;
        let mut filter = Filter::new(date..=date);
        filter.project = Some(dir.path().to_owned());
        filter.agents = Agents::Main;
        let report = store.activity_report(&filter)?;
        let day = &report.calendar[&date];
        assert_eq!(report.previous.working_time, Duration::from_secs(300));
        assert_eq!(
            day.totals.working_time,
            Duration::from_secs(1500 + 17 + 44 + 361 + 58)
        );
        assert_eq!(day.hourly_prompts[12], 1);
        assert_eq!(report.hourly_prompts[12], 1);
        assert_eq!(day.sessions[&session.id].totals.characters, 2);
        let perf = report.performance;
        assert_eq!(perf.turns[0].duration, Some(Duration::from_secs(361)));
        assert_eq!(perf.turns[4].outcome, Outcome::Interrupted);
        assert!(perf.turns[4].duration.is_none());
        assert_eq!(perf.median, Some(Duration::from_secs(51)));
        assert_eq!(perf.p90, Some(Duration::from_secs(361)));
        assert_eq!(perf.histogram.iter().sum::<u64>(), 4);
        filter.agents = Agents::Subagents;
        assert!(store.activity_report(&filter)?.calendar.is_empty());
        filter.agents = Agents::All;
        filter.dates = date.pred_opt().unwrap()..=date;
        let both = store.activity_report(&filter)?;
        assert_eq!(both.hourly_prompts[12], 2);
        assert_eq!(both.sessions[&session.id].totals.prompts, 1);
        assert_eq!(
            both.sessions[&session.id].totals.working_time,
            Duration::from_secs(1800 + 17 + 44 + 361 + 58)
        );
        filter.project = Some(dir.path().join("another"));
        assert!(store.activity_report(&filter)?.calendar.is_empty());
        assert_eq!(store.turn_timeline("overnight")?.len(), 1);
        drop(store);

        let next_year = noon.to_utc() + Months::new(12) + Days::new(1);
        let store = Store::open_at(dir.path().into(), next_year)?;
        let expired = store.activity_report(&Filter::new(date.pred_opt().unwrap()..=date))?;
        assert!(expired.calendar.is_empty());
        assert!(store.turn_timeline("overnight")?.is_empty());
        assert_eq!(store.load_session(&session.id)?.entries[0].text, "Δx");
        Ok(())
    }

    #[test]
    fn report_windows_model_breakdowns_and_per_response_medians() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path().into()).unwrap();
        const DAY: u64 = 86_400;
        let noon = Local.with_ymd_and_hms(2025, 1, 16, 12, 0, 0).unwrap();
        let date = noon.date_naive();
        let at = noon.timestamp() as u64;
        let session = Session::new(dir.path().into(), &super::super::Settings::default());
        let add = |age, model: &str, fast, input, output, cached, stream, latency: Option<f64>| {
            write(
                &store,
                &store.db.foreground(),
                &session,
                false,
                &[Sample::Response {
                    completed: ((at - age) * 1000) as i64,
                    turn: None,
                    model: model.into(),
                    effort: "high".into(),
                    fast,
                    compaction: false,
                    tokens: Tokens {
                        input,
                        output,
                        cached,
                        reasoning: None,
                    },
                    seconds: stream + latency.unwrap_or(0.),
                    latency,
                }],
            )
            .unwrap();
        };
        add(0, "alpha", false, 90, 18, 45, 2., Some(1.));
        add(1, "beta", false, 5, 7, 0, 0., None);
        add(DAY, "alpha", true, 71, 20, 40, 0.5, Some(0.125));
        add(6 * DAY, "alpha", false, 8, 30, 1, 1., Some(2.));
        add(7 * DAY, "alpha", false, 9, 10, 4, 0.1, Some(0.01));
        add(29 * DAY, "beta", false, 24, 2, 0, 0., None);
        add(30 * DAY, "outside", true, 55, 55, 0, 1., None);
        add(31 * DAY, "older", true, 1000, 999, 100, 1., None);
        let report = |days: u64| {
            store
                .activity_report(&Filter::new(date - Days::new(days - 1)..=date))
                .unwrap()
        };
        assert_eq!(
            [1, 7, 30].map(|days| {
                let t = report(days).totals.tokens;
                (t.input, t.output, t.cached)
            }),
            [(95, 25, 45), (174, 75, 86), (207, 87, 90)]
        );
        let s = report(7);
        assert_eq!(
            s.calendar[&date.pred_opt().unwrap()].totals.tokens.total(),
            91
        );
        assert_eq!(s.calendar[&date].totals.tokens.total(), 108 + 12);
        let month = report(30);
        assert_eq!(
            month.calendar[&NaiveDate::from_ymd_opt(2024, 12, 18).unwrap()]
                .totals
                .tokens
                .total(),
            26
        );
        assert_eq!(
            month
                .calendar
                .values()
                .map(|d| d.totals.tokens.total())
                .sum::<u64>(),
            294
        );
        assert_eq!(
            s.generation
                .iter()
                .map(|g| (
                    g.model.as_str(),
                    g.fast,
                    g.generated_tokens,
                    g.tokens_per_second,
                    g.latency_seconds
                ))
                .collect::<Vec<_>>(),
            [
                ("alpha", false, 48, Some(8.), Some(1.5)),
                ("alpha", true, 20, Some(32.), Some(0.125)),
                ("beta", false, 0, None, None),
            ]
        );
        drop(store);
        let store = Store::open_at(dir.path().into(), noon.to_utc()).unwrap();
        let mut filter = Filter::new(date..=date);
        filter.model = Some("alpha".into());
        let report = store.activity_report(&filter).unwrap();
        assert_eq!(report.totals.tokens.total(), 108);
        assert_eq!(report.previous.tokens.total(), 91);
        assert_eq!(report.projects[dir.path()].tokens.cached, 45);
        let all = Filter::new(date - Days::new(32)..=date);
        assert_eq!(
            store.activity_report(&all).unwrap().models["older"]
                .tokens
                .total(),
            1999
        );
        let anniversary = noon.to_utc() + Months::new(12);
        prune(&store.db.foreground(), anniversary).unwrap();
        let report = store.activity_report(&all).unwrap();
        assert_eq!(report.totals.responses, 1);
        assert_eq!(report.totals.tokens.total(), 108);
    }
}
