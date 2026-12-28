use super::*;
use crate::priority_mutex::PriorityGuard;
use crate::store::activity::{Outcome, Sample};
use chrono::Utc;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Activity {
    #[default]
    Idle,
    Running,
    ManualCompaction,
    Finishing,
}

impl Activity {
    pub fn is_running(self) -> bool {
        matches!(self, Self::Running | Self::ManualCompaction)
    }
}

#[derive(Clone)]
pub struct ConversationSnapshot {
    pub session: Arc<Session>,
    pub revision: u64,
    pub status: ConversationStatus,
    pub activity: Activity,
    pub turn_usage: TurnUsage,
}

impl std::ops::Deref for ConversationSnapshot {
    type Target = Session;
    fn deref(&self) -> &Session {
        &self.session
    }
}

enum Phase {
    Idle(ConversationStatus),
    Running {
        cancel: CancellationToken,
        progress: ConversationStatus,
    },
    Stopping {
        restart: Option<Box<Settings>>,
    },
    Finishing {
        outcome: ConversationStatus,
        restart: Option<Box<Settings>>,
    },
    Compacting(CancellationToken),
    SavingCompaction,
}

impl Phase {
    fn activity(&self) -> Activity {
        match self {
            Self::Idle(_) => Activity::Idle,
            Self::Running { .. } | Self::Stopping { .. } => Activity::Running,
            Self::Finishing { .. } | Self::SavingCompaction => Activity::Finishing,
            Self::Compacting(_) => Activity::ManualCompaction,
        }
    }

    fn status(&self) -> ConversationStatus {
        match self {
            Self::Idle(status)
            | Self::Finishing {
                outcome: status, ..
            } => status.clone(),
            Self::Running { progress, .. } => progress.clone(),
            Self::SavingCompaction => ConversationStatus::CompactingContext,
            Self::Compacting(cancel) if !cancel.is_cancelled() => {
                ConversationStatus::CompactingContext
            }
            Self::Stopping { .. } | Self::Compacting(_) => ConversationStatus::Stopping,
        }
    }
}

#[derive(PartialEq, Eq)]
enum Residency {
    Loaded,
    Evicted,
    Deleted,
}

pub struct Conversation {
    pub id: String,
    notifications: Arc<notifications::Notifications>,
    pub(super) changes: tokio::sync::watch::Sender<()>,
    live: Mutex<State>,
    catalog_revision: Arc<AtomicU64>,
    persistence: PriorityMutex<Persistence>,
    pub(super) naming_cancel: CancellationToken,
    pub(super) code: CodeMode,
    pub(super) live_calls: Arc<Calls>,
    attention_pin: Arc<()>,
    store: Store,
}

pub(super) struct State {
    session: Arc<Session>,
    phase: Phase,
    revision: u64,
    checkpoint_revision: u64,
    generation: u64,
    submissions: u64,
    usage: TurnUsage,
    turn_id: Option<String>,
    samples: Vec<Sample>,
    naming: bool,
    residency: Residency,
}

impl State {
    fn new(session: Arc<Session>) -> Self {
        Self {
            session,
            phase: Phase::Idle(ConversationStatus::Ready),
            revision: 0,
            checkpoint_revision: 0,
            generation: 0,
            submissions: 0,
            usage: TurnUsage::default(),
            turn_id: None,
            samples: Vec::new(),
            naming: false,
            residency: Residency::Loaded,
        }
    }

    pub(super) fn session(&mut self) -> &mut Session {
        self.checkpoint_revision += 1;
        Arc::make_mut(&mut self.session)
    }

    pub(super) fn stream_text(&mut self, wire: &str, text: String, reasoning: bool) {
        let session = Arc::make_mut(&mut self.session);
        let id = response_row(session, wire);
        if let Some(entry) = session.entries.by_id_mut(&id) {
            entry.text.push_str(&text);
        } else {
            self.session().entries.push(Entry {
                id: id.clone(),
                text,
                kind: if reasoning {
                    EntryKind::Reasoning
                } else {
                    EntryKind::Reply { final_at: None }
                },
            });
        }
        self.progress(if reasoning {
            ConversationStatus::Thinking
        } else {
            ConversationStatus::Writing(id)
        });
    }

    pub(super) fn progress(&mut self, status: ConversationStatus) {
        if let Phase::Running { progress, .. } = &mut self.phase {
            *progress = status;
        }
    }

    pub(super) fn installed_compaction(&mut self) {
        match self.phase {
            Phase::Compacting(_) => self.phase = Phase::SavingCompaction,
            Phase::Running { .. } => self.progress(ConversationStatus::Thinking),
            _ => unreachable!("compaction installation checks cancellation"),
        }
    }

    pub(super) fn commentary_done(&mut self, wire: Option<&str>) {
        if let Phase::Running {
            progress: ConversationStatus::Writing(id),
            ..
        } = &self.phase
            && wire.and_then(|key| {
                self.session
                    .in_progress_response
                    .as_ref()?
                    .text_rows
                    .get(key)
            }) == Some(id)
        {
            self.progress(ConversationStatus::Thinking);
        }
    }

    pub(super) fn record_response(
        &mut self,
        snapshot: &Session,
        response: &crate::provider::Response,
    ) {
        self.usage.record_response(response);
        self.samples.push(Sample::response(
            self.turn_id.clone(),
            snapshot,
            response,
            false,
        ));
        self.session().usage.record_response(response.usage.clone());
    }

    pub(super) fn record_compaction(
        &mut self,
        snapshot: &Session,
        response: &crate::provider::Response,
    ) {
        self.samples.push(Sample::response(
            self.turn_id.clone(),
            snapshot,
            response,
            true,
        ));
        if !matches!(self.phase, Phase::Compacting(_)) {
            self.usage.record_response(response);
        }
        let session = self.session();
        session.usage.total_input += response.usage.input;
        session.usage.total_cached += response.usage.cached;
        session.usage.total_output += response.usage.output;
    }

    pub(super) fn start_tool(&mut self, call: &str, name: &str, parent: Option<&str>) {
        self.samples.push(Sample::Tool {
            call: call.into(),
            name: name.into(),
            parent: parent.map(str::to_owned),
            turn: self.turn_id.clone(),
            started: Utc::now().timestamp_millis(),
        });
    }

    pub(super) fn finish_tool(&mut self, call: &str, stopped: bool, failed: bool) {
        self.samples.push(Sample::EndTool {
            call: call.into(),
            finished: Utc::now().timestamp_millis(),
            outcome: Outcome::finished(stopped, failed),
        });
    }

    fn end_turn(&mut self, outcome: Outcome) {
        self.samples.push(Sample::EndTurn {
            id: self.turn_id.take().expect("active turn"),
            finished: Utc::now().timestamp_millis(),
            outcome,
        });
    }

    fn begin(&mut self, settings: Settings) -> Turn {
        let after_stop = matches!(self.phase, Phase::Idle(ConversationStatus::Stopped));
        self.generation += 1;
        self.usage = TurnUsage::default();
        let cancel = CancellationToken::new();
        self.phase = Phase::Running {
            cancel: cancel.clone(),
            progress: ConversationStatus::Connecting,
        };
        let session = self.session();
        session.reconcile_model(&settings);
        session.start_budget(chrono::Utc::now());
        session.unchecked_completion = false;
        session.filing = None;
        let child = session.child.is_some();
        let id = crate::store::id();
        let sample = Sample::Turn {
            id: id.clone(),
            started: Utc::now().timestamp_millis(),
            anchor: session.pending_submissions.first().cloned(),
            model: session.model.clone(),
            effort: session.effort.clone(),
            fast: session.fast,
        };
        self.turn_id = Some(id);
        self.samples.push(sample);
        Turn {
            child,
            generation: self.generation,
            cancel,
            after_stop,
            settings,
        }
    }
}

pub(super) struct Turn {
    pub generation: u64,
    pub cancel: CancellationToken,
    pub settings: Settings,
    pub after_stop: bool,
    pub child: bool,
}

impl Conversation {
    pub(super) fn new(
        harness: &Harness,
        session: Session,
        persisted: bool,
        code: CodeMode,
    ) -> Self {
        let session = Arc::new(session);
        Self {
            id: session.id.clone(),
            notifications: harness.notifications.clone(),
            changes: harness.changes.clone(),
            live: Mutex::new(State::new(session.clone())),
            catalog_revision: harness.catalog_revision.clone(),
            persistence: PriorityMutex::new(Persistence {
                saved: persisted.then_some(session),
                completion: None,
            }),
            naming_cancel: CancellationToken::new(),
            code,
            live_calls: Arc::new(Calls::new(harness.changes.clone())),
            attention_pin: Arc::new(()),
            store: harness.store.clone(),
        }
    }

    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.live.lock().expect("conversation state")
    }

    pub(super) fn update<R>(&self, change: impl FnOnce(&mut State) -> R) -> R {
        let mut state = self.state();
        let idle = matches!(state.phase, Phase::Idle(_));
        let result = change(&mut state);
        if idle != matches!(state.phase, Phase::Idle(_)) {
            self.catalog_revision.fetch_add(1, Ordering::Release);
        }
        state.revision += 1;
        drop(state);
        self.changes.send_replace(());
        result
    }

    pub(super) fn edit<R>(&self, change: impl FnOnce(&mut Session) -> R) -> R {
        self.update(|s| change(s.session()))
    }

    pub fn view(&self) -> ConversationSnapshot {
        let state = self.state();
        ConversationSnapshot {
            session: state.session.clone(),
            revision: state.revision,
            activity: state.phase.activity(),
            status: state.phase.status(),
            turn_usage: state.usage,
        }
    }

    pub fn snapshot(&self) -> Session {
        self.session().as_ref().clone()
    }

    pub(super) fn session(&self) -> Arc<Session> {
        self.state().session.clone()
    }

    pub fn status(&self) -> ConversationStatus {
        self.state().phase.status()
    }

    pub fn is_running(&self) -> bool {
        self.state().phase.activity().is_running()
    }

    pub fn is_turn_active(&self) -> bool {
        !matches!(self.state().phase, Phase::Idle(_))
    }

    pub fn is_executing(&self) -> bool {
        self.is_turn_active() || self.code.is_executing()
    }

    pub fn idle_body(&self) -> bool {
        let state = self.state();
        state.residency != Residency::Evicted
            && !state.naming
            && matches!(state.phase, Phase::Idle(_))
    }

    pub(super) fn deleted(&self) -> bool {
        self.state().residency == Residency::Deleted
    }

    pub(super) fn evicted(&self) -> bool {
        self.state().residency == Residency::Evicted
    }

    pub(super) fn set_naming(&self, naming: bool) {
        self.update(|state| state.naming = naming);
    }

    pub(super) fn submissions(&self) -> u64 {
        self.state().submissions
    }

    pub(super) fn activity_guard(
        self: &Arc<Self>,
        generation: u64,
    ) -> scopeguard::ScopeGuard<Arc<Self>, impl FnOnce(Arc<Self>) + use<>> {
        scopeguard::guard(self.clone(), move |c| {
            let Ok(mut state) = c.live.lock() else {
                eprintln!(
                    "Session {} panicked under its state lock; restart for recovery",
                    c.id
                );
                return;
            };
            if state.generation == generation && !matches!(state.phase, Phase::Idle(_)) {
                if state.turn_id.is_some() {
                    state.end_turn(Outcome::Interrupted);
                }
                state.session().needs_attention = true;
                state.session().entries.push(Entry::new(
                    EntryKind::Notice,
                    "Session worker stopped unexpectedly. Inspect completed work before resuming.",
                ));
                state.phase = Phase::Idle(ConversationStatus::NeedsAttention);
                state.revision += 1;
                c.catalog_revision.fetch_add(1, Ordering::Release);
                drop(state);
                c.changes.send_replace(());
            }
        })
    }

    pub(super) fn start(&self, settings: Settings) -> Result<Option<Turn>> {
        self.update(|state| match &mut state.phase {
            Phase::Idle(_) => {
                self.notifications.clear_terminal(&self.id);
                Ok(Some(state.begin(settings)))
            }
            Phase::Running { .. } => Ok(None),
            Phase::Stopping { restart } | Phase::Finishing { restart, .. } => {
                *restart = Some(Box::new(settings));
                Ok(None)
            }
            Phase::Compacting(_) | Phase::SavingCompaction => {
                bail!("Wait for compaction to finish before starting a turn")
            }
        })
    }

    pub(super) fn begin_compaction(&self, settings: &Settings) -> Result<(u64, CancellationToken)> {
        self.update(|state| {
            let session = state.session();
            anyhow::ensure!(session.child.is_none(), "Child sessions are read-only");
            anyhow::ensure!(
                !session.input.is_empty(),
                "There is no conversation context to compact yet"
            );
            anyhow::ensure!(
                session.pending_submissions.is_empty() && session.subagent_notices.is_empty(),
                "Resume the pending work before compacting"
            );
            session.reconcile_model(settings);
            state.generation += 1;
            let cancel = CancellationToken::new();
            state.phase = Phase::Compacting(cancel.clone());
            Ok((state.generation, cancel))
        })
    }

    pub(super) fn manually_compacting(&self) -> bool {
        matches!(
            self.state().phase,
            Phase::Compacting(_) | Phase::SavingCompaction
        )
    }

    pub(super) fn compaction_failed(&self, error: &anyhow::Error) -> ConversationStatus {
        self.update(|state| {
            let cancelled =
                matches!(&state.phase, Phase::Compacting(cancel) if cancel.is_cancelled());
            state.phase = Phase::SavingCompaction;
            let session = state.session();
            session.needs_attention |= !cancelled;
            session.entries.push(error_notice(
                error,
                format!(
                    "Could not finish manual compaction: {error:#}. The transcript is preserved."
                ),
            ));
            if cancelled {
                ConversationStatus::Stopped
            } else {
                ConversationStatus::NeedsAttention
            }
        })
    }

    pub(super) fn end_compaction(&self, outcome: ConversationStatus) {
        self.update(|state| state.phase = Phase::Idle(outcome));
    }

    pub(super) fn cancel(&self) {
        self.update(|state| {
            match &mut state.phase {
                Phase::Running { cancel, .. } => {
                    cancel.cancel();
                    state.phase = Phase::Stopping { restart: None };
                }
                Phase::Stopping { restart } => *restart = None,
                Phase::Finishing { outcome, restart } => {
                    if state.session.child.is_none() {
                        *outcome = ConversationStatus::Stopped;
                    }
                    *restart = None;
                }
                Phase::Compacting(cancel) => cancel.cancel(),
                Phase::SavingCompaction => {}
                Phase::Idle(status) => *status = ConversationStatus::Stopped,
            }
            self.notifications.clear_terminal(&self.id);
        });
        self.code.stop_all();
    }

    pub(super) fn prepare_finish(
        &self,
        result: Result<(String, Option<String>)>,
        submission: u64,
    ) -> Option<(Result<String>, bool)> {
        self.update(|state| {
            let cancelled = matches!(state.phase, Phase::Stopping { .. });
            let submitted = state.submissions != submission;
            let session = state.session();
            if let Err(error) = &result {
                let notice = if cancelled {
                    "Turn stopped. Completed commands are not undone. Send a new message to continue.".into()
                } else {
                    format!("{error:#}")
                };
                session.entries.push(error_notice(error, notice));
                repair_calls(session);
            }
            if !cancelled && session.has_pending_input() && (submitted || result.is_ok()) {
                return None;
            }
            session.interrupted = false;
            session.needs_attention = result.is_err() && !cancelled;
            let text = result.map(|(text, last_answer)| {
                if !cancelled && let Some(id) = last_answer {
                    session.entries.by_id_mut(&id).expect("reconciled answer").kind =
                        EntryKind::Reply { final_at: Some(crate::store::now()) };
                }
                text
            });
            let (outcome, restart) = match &mut state.phase {
                Phase::Stopping { restart } => (ConversationStatus::Stopped, restart.take()),
                Phase::Running { .. } if text.is_ok() => (ConversationStatus::Completed, None),
                Phase::Running { .. } => (ConversationStatus::NeedsAttention, None),
                _ => unreachable!("only a running or stopping turn can finish"),
            };
            state.end_turn(Outcome::finished(cancelled, text.is_err()));
            state.phase = Phase::Finishing { outcome, restart };
            Some((text, cancelled))
        })
    }

    pub(super) fn checkpoint_failed(&self, error: &anyhow::Error) {
        self.update(|state| {
            if let Phase::Finishing { outcome, .. } = &mut state.phase
                && *outcome != ConversationStatus::Stopped
            {
                *outcome = ConversationStatus::NeedsAttention;
                state.session().needs_attention = true;
            }
            state.session().entries.push(Entry::new(
                EntryKind::Notice,
                format!("Could not save session: {error:#}. Keep Radar open, free disk space or fix permissions, then retry saving."),
            ));
        });
    }

    pub(super) fn finish_parent(&self, has_children: bool) -> Option<Turn> {
        self.update(|state| {
            let Phase::Finishing { outcome, restart } = &mut state.phase else {
                unreachable!("parent checkpoint completed");
            };
            let next = restart.take();
            state.phase = Phase::Idle(outcome.clone());
            if let Some(settings) = next {
                self.notifications.clear_terminal(&self.id);
                return Some(state.begin(*settings));
            }
            match state.phase {
                Phase::Idle(ConversationStatus::NeedsAttention) => {
                    self.notifications
                        .publish(&state.session, notifications::Kind::Failed);
                }
                Phase::Idle(ConversationStatus::Completed)
                    if state.session.async_questions.is_empty() && !has_children =>
                {
                    let session = state.session();
                    session.unchecked_completion = true;
                    session.updated = crate::store::now();
                    self.notifications
                        .publish(session, notifications::Kind::Finished);
                }
                _ => {}
            }
            None
        })
    }

    pub(super) fn finish_child(&self, delivery: Result<()>) {
        self.update(|state| {
            let Phase::Finishing { outcome, .. } = &state.phase else {
                unreachable!("child checkpoint completed");
            };
            state.phase = Phase::Idle(outcome.clone());
            if let Err(error) = &delivery {
                state.phase = Phase::Idle(ConversationStatus::NeedsAttention);
                state.session().needs_attention = true;
                state.session().entries.push(Entry::new(
                    EntryKind::Notice,
                    format!("Could not save/deliver subagent completion: {error:#}. Result retained in memory; fix storage and retry saving before quitting."),
                ));
            }
        });
    }

    pub(super) fn attention(&self) -> Option<(u64, Arc<()>)> {
        if self.code.is_executing() {
            return None;
        }
        let state = self.state();
        (state.residency == Residency::Loaded
            && matches!(state.phase, Phase::Idle(_))
            && (state.session.needs_attention
                || state.session.interrupted
                || matches!(state.phase, Phase::Idle(ConversationStatus::NeedsAttention))))
        .then(|| (state.generation, self.attention_pin.clone()))
    }

    pub(super) fn acknowledge(&self, generation: u64) -> bool {
        if self.code.is_executing() {
            return false;
        }
        self.update(|state| {
            if state.generation != generation
                || state.residency == Residency::Deleted
                || !matches!(state.phase, Phase::Idle(_))
            {
                return false;
            }
            self.notifications.clear_terminal(&self.id);
            let session = state.session();
            session.needs_attention = false;
            session.interrupted = false;
            state.phase = Phase::Idle(ConversationStatus::Ready);
            true
        })
    }

    pub fn tool_stop_state(&self, entry: &str) -> Option<crate::code_mode::ToolStop> {
        self.live_calls.state(entry)
    }

    pub fn stop_tool(&self, entry: &str) {
        let mut state = self.state();
        if self.live_calls.stop(entry) {
            state.finish_tool(entry, true, false);
        }
    }

    pub(super) fn mark_deleted(&self) {
        self.update(|state| state.residency = Residency::Deleted);
        self.naming_cancel.cancel();
        self.cancel();
    }

    pub(super) fn writer(&self, priority: Priority) -> Writer<'_> {
        Writer {
            owner: self,
            persistence: self.persistence.lock(priority),
            priority,
        }
    }

    pub fn save(&self) -> Result<()> {
        self.writer(Priority::Background).save()
    }

    pub(super) async fn save_async(self: &Arc<Self>) -> Result<()> {
        let timing = crate::stream_trace::Trace::for_session(&self.id)
            .map(|trace| (trace, std::time::Instant::now()));
        let conversation = self.clone();
        let result = tokio::task::spawn_blocking(move || conversation.save()).await;
        if let Some((trace, start)) = timing {
            let end = std::time::Instant::now();
            let ok = matches!(result, Ok(Ok(())));
            trace.log(end, format_args!("save wait={:?} ok={ok}", end - start));
        }
        result?
    }
}

struct Persistence {
    saved: Option<Arc<Session>>,
    completion: Option<Arc<subagents::Completion>>,
}

pub(super) struct Writer<'a> {
    owner: &'a Conversation,
    persistence: PriorityGuard<'a, Persistence>,
    priority: Priority,
}

impl Writer<'_> {
    pub(super) fn restore(&mut self, session: Session) {
        let session = Arc::new(session);
        self.persistence.saved = Some(session.clone());
        self.owner.update(|state| {
            state.session = session;
            state.residency = Residency::Loaded;
        });
    }

    pub(super) fn evict(&mut self) -> Option<Arc<Session>> {
        let mut state = self.owner.state();
        if Arc::strong_count(&self.owner.attention_pin) > 1 {
            return None;
        }
        let session = state.session();
        session.points = Default::default();
        session.entries = Default::default();
        session.input = Default::default();
        state.residency = Residency::Evicted;
        state.revision += 1;
        drop(state);
        Some(
            self.persistence
                .saved
                .take()
                .expect("saved before eviction"),
        )
    }

    fn write(
        &mut self,
        session: Arc<Session>,
        checkpoint: Checkpoint<'_>,
        samples: Vec<Sample>,
    ) -> Result<()> {
        if let Err(error) = self.owner.store.save_session_transaction(
            self.persistence.saved.as_deref(),
            &session,
            checkpoint,
            &samples,
            self.priority,
        ) {
            self.owner.state().samples.splice(..0, samples);
            return Err(error);
        }
        self.persistence.saved = Some(session);
        Ok(())
    }

    pub(super) fn finish_run(&mut self, completion: Arc<subagents::Completion>) -> Result<()> {
        self.persistence.completion = Some(completion);
        self.save()
    }

    pub(super) fn finish_parent(&mut self) -> Result<()> {
        self.save()?;
        let saved = self.persistence.saved.as_ref().expect("saved parent");
        if let Err(error) = self.owner.store.stage_fork(saved) {
            eprintln!(
                "Could not prepare the next fork checkpoint; will retry on submission: {error:#}"
            );
        }
        Ok(())
    }

    pub(super) fn save(&mut self) -> Result<()> {
        let (snapshot, samples) = {
            let mut state = self.owner.state();
            if state.residency != Residency::Loaded {
                return Ok(());
            }
            (state.session.clone(), std::mem::take(&mut state.samples))
        };
        if self.persistence.completion.is_none()
            && samples.is_empty()
            && self.persistence.saved.as_ref() == Some(&snapshot)
        {
            return Ok(());
        }
        let completion = self.persistence.completion.clone();
        let checkpoint = completion
            .as_deref()
            .map_or(Checkpoint::Save, Checkpoint::FinishRun);
        self.write(snapshot, checkpoint, samples)?;
        self.persistence.completion = None;
        Ok(())
    }

    pub(super) fn retry_completion(&mut self) -> Result<()> {
        if self.persistence.completion.is_some() {
            self.save()?;
        }
        Ok(())
    }

    pub(super) fn commit<R>(
        &mut self,
        checkpoint: Checkpoint<'_>,
        change: impl Fn(&mut Session) -> R,
    ) -> Result<R> {
        self.retry_completion()?;
        let (before, checkpoint_revision, samples) = {
            let mut state = self.owner.state();
            (
                state.session.clone(),
                state.checkpoint_revision,
                std::mem::take(&mut state.samples),
            )
        };
        let mut candidate = before.as_ref().clone();
        let result = change(&mut candidate);
        let candidate = Arc::new(candidate);
        self.write(candidate.clone(), checkpoint, samples)?;
        crate::send_trace::phase("publish acceptance");
        let needs_checkpoint = self.owner.update(|state| {
            if candidate.pending_submissions.len() > before.pending_submissions.len()
                || candidate.subagent_notices.len() > before.subagent_notices.len()
            {
                state.submissions += 1;
            }
            let needs_checkpoint = state.checkpoint_revision != checkpoint_revision;
            if Arc::ptr_eq(&state.session, &before) {
                state.session = candidate;
            } else {
                change(state.session());
            }
            let front = state.session.async_questions.first();
            if front.map(|q| &q.id) != before.async_questions.first().map(|q| &q.id) {
                if let Some(q) = front {
                    self.owner
                        .notifications
                        .publish(&state.session, notifications::Kind::Question(q.id.clone()));
                } else {
                    self.owner.notifications.clear_question(&self.owner.id);
                }
            }
            needs_checkpoint
        });
        if needs_checkpoint && let Err(error) = self.save() {
            self.owner.edit(|s| s.entries.push(Entry::new(
                EntryKind::Notice,
                format!("The change was saved, but newer output could not be saved: {error:#}. Keep Radar open, fix storage and retry saving."),
            )));
        }
        Ok(result)
    }
}
