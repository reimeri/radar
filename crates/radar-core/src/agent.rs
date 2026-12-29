pub mod attention;
mod conversation;
pub use conversation::{Activity, Conversation, ConversationSnapshot};
mod execution;
mod lifecycle;
pub use lifecycle::DeletionCommitted;
mod naming;
pub mod notifications;
pub(crate) mod persistent;
mod prediction;
pub use prediction::Prediction;
pub mod subagents;
mod turn;
use crate::{
    auth::Auth,
    code_mode::{Calls, CodeMode, Event as CodeEvent},
    priority_mutex::{Priority, PriorityMutex},
    provider::{Provider, is_tool_call},
    questionnaire::Pending,
    shell::Shell,
    store::{
        Checkpoint, Entry, EntryKind, Filing, FilingKind, Session, SessionSummary, Settings, Store,
    },
};
use anyhow::{Context, Result, bail};
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet},
    sync::{
        Arc, Mutex, RwLock, RwLockReadGuard, Weak,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::Duration,
};
use tokio_util::sync::CancellationToken;

#[derive(Debug)]
pub struct RecoveryHint(&'static str);

impl std::fmt::Display for RecoveryHint {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.0)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum ConversationStatus {
    #[default]
    Ready,
    Connecting,
    Thinking,
    Writing(String),
    RunningTool(String),
    Retrying(crate::provider::RetryStatus),
    CompactingContext,
    RecoveringContext,
    Stopping,
    Stopped,
    Completed,
    NeedsAttention,
}
impl std::fmt::Display for ConversationStatus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Ready => "Ready",
            Self::Connecting => "Connecting…",
            Self::Thinking => "Thinking…",
            Self::Writing(_) => "Writing…",
            Self::RunningTool(name) => return write!(f, "Running {name}…"),
            Self::Retrying(status) => return status.fmt(f),
            Self::CompactingContext => "Compacting context…",
            Self::RecoveringContext => "Recovering context capacity…",
            Self::Stopping => "Stopping…",
            Self::Stopped => "Stopped",
            Self::Completed => "Completed",
            Self::NeedsAttention => "Needs attention",
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FilingAction {
    File(FilingKind),
    StopCommandsAndFile(FilingKind),
    Undo,
}

#[must_use]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FilingOutcome {
    Applied,
    RunningCommands(FilingKind),
}

fn error_notice(error: &anyhow::Error, text: String) -> Entry {
    let kind = match crate::provider::error_code(error) {
        Some(code) => EntryKind::ProviderError {
            code: code.to_owned(),
        },
        None => EntryKind::Notice,
    };
    Entry::new(kind, text)
}

#[derive(Clone, Copy, Default)]
pub struct TurnUsage {
    pub output: u64,
    pub request_time: Duration,
}
impl TurnUsage {
    fn record_response(&mut self, response: &crate::provider::Response) {
        self.output += response.usage.output;
        self.request_time += response.request_time;
    }
}

#[derive(Default)]
struct FamilyRegistry {
    gates: HashMap<String, Arc<Mutex<subagents::Coordinator>>>,
    stopped_by_default: bool,
}

enum Submission<'a> {
    Composer(crate::store::UserMessage),
    Answer {
        request: &'a str,
        answers: Vec<crate::questionnaire::Answer>,
    },
}

pub struct Harness {
    pub browser: Arc<crate::browser::Browser>,
    home: Option<std::path::PathBuf>,
    notifications: Arc<notifications::Notifications>,
    predictions: Mutex<prediction::Predictions>,
    changes: tokio::sync::watch::Sender<()>,
    run_changes: tokio::sync::watch::Sender<()>,
    pub store: Store,
    pub auth: Arc<Auth>,
    provider: Provider,
    image_client: reqwest::Client,
    web_client: reqwest::Client,
    runtime: Option<tokio::runtime::Runtime>,
    conversations: Mutex<HashMap<String, Arc<Conversation>>>,
    recent: Mutex<indexmap::IndexMap<String, (usize, crate::store::Histories)>>,
    unresumed_sessions: Mutex<HashSet<String>>,
    summaries: Mutex<indexmap::IndexMap<String, Arc<SessionSummary>>>,
    catalog_revision: Arc<AtomicU64>,
    library: RwLock<()>,
    families: Mutex<FamilyRegistry>,
    loading: Mutex<HashMap<String, Weak<Mutex<()>>>>,
    run_index: Mutex<subagents::RunIndex>,
    pub startup_warnings: Vec<String>,
    weak: std::sync::Weak<Self>,
}
impl Harness {
    pub fn prewarm(&self, session: Option<&Session>) {
        let runtime = self.runtime.as_ref().expect("live runtime");
        self.provider.prewarm(session, runtime.handle());
    }

    pub fn new(store: Store, sessions: Vec<SessionSummary>) -> Result<Arc<Self>> {
        let auth = Auth::new(store.clone())?;
        let provider = Provider::new(auth)?;
        Self::with_environment(store, sessions, provider, std::env::home_dir())
    }
    #[cfg(test)]
    fn with_provider(
        store: Store,
        sessions: Vec<SessionSummary>,
        provider: Provider,
    ) -> Result<Arc<Self>> {
        Self::with_environment(store, sessions, provider, None)
    }
    fn with_environment(
        store: Store,
        sessions: Vec<SessionSummary>,
        provider: Provider,
        home: Option<std::path::PathBuf>,
    ) -> Result<Arc<Self>> {
        let auth = provider.auth.clone();
        let (run_index, startup_warnings) = subagents::RunIndex::load(&store)?;
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()?;
        let image_client = crate::image_tools::ImageTools::client()?;
        let web_client = crate::web_search::WebSearch::client()?;
        let browser = crate::browser::Browser::new(store.clone())?;
        Ok(Arc::new_cyclic(|weak| Self {
            notifications: Arc::new(notifications::Notifications::default()),
            predictions: Mutex::default(),
            browser,
            home,
            image_client,
            web_client,
            weak: weak.clone(),
            library: RwLock::default(),
            families: Mutex::default(),
            loading: Mutex::default(),
            run_index: Mutex::new(run_index),
            startup_warnings,
            changes: tokio::sync::watch::channel(()).0,
            run_changes: tokio::sync::watch::channel(()).0,
            store,
            auth,
            provider,
            runtime: Some(runtime),
            conversations: Mutex::new(HashMap::new()),
            recent: Mutex::default(),
            unresumed_sessions: Mutex::new(
                sessions.iter().map(|session| session.id.clone()).collect(),
            ),
            catalog_revision: Arc::default(),
            summaries: Mutex::new(
                sessions
                    .into_iter()
                    .map(|s| (s.id.clone(), Arc::new(s)))
                    .collect(),
            ),
        }))
    }
    pub fn subscribe(&self) -> tokio::sync::watch::Receiver<()> {
        self.changes.subscribe()
    }
    pub fn insert(&self, session: Session) -> Arc<Conversation> {
        self.make_conversation(session, false)
    }
    fn make_conversation(&self, session: Session, persisted: bool) -> Arc<Conversation> {
        let summary = SessionSummary::from(&session);
        let id = session.id.clone();
        let conversation = Arc::new_cyclic(|weak: &std::sync::Weak<Conversation>| {
            let target = weak.clone();
            let harness = self.weak.clone();
            let observer = Arc::new(move |event: CodeEvent| -> Result<()> {
                let conversation = target.upgrade().context("Conversation closed")?;
                let mut writer = conversation.writer(Priority::Background);
                if conversation.deleted() {
                    bail!("Session deleted");
                }
                match event {
                    CodeEvent::PostQuestion {
                        id,
                        parent,
                        input,
                        cancel,
                    } => {
                        conversation.update(|state| state.start_tool(&id, "ask_user_async", Some(&parent)));
                        let entry = |error: Option<String>| Entry {
                            id: id.clone(),
                            text: String::new(),
                            kind: EntryKind::Tool {
                                name: "ask_user_async".into(),
                                input: input.clone(),
                                failed: error.is_some(),
                                output: error.unwrap_or_else(|| Pending::ACCEPTED.into()),
                                complete: true,
                                parent: Some(parent.clone()),
                                command_status: None,
                                cell_id: None,
                                media: vec![],
                                web: None,
                            },
                        };
                        let result = (|| {
                            anyhow::ensure!(
                                !cancel.is_cancelled(),
                                "Questionnaire cancelled before posting"
                            );
                            let q = Pending {
                                id: id.clone(),
                                request: Arc::new(crate::questionnaire::Request::parse(&input)?),
                            };
                            conversation.update(|state| state.finish_tool(&id, false, false));
                            writer
                                .commit(Checkpoint::Save, |s| {
                                    s.entries.push(entry(None));
                                    s.async_questions.push(q.clone());
                                })
                                .context("Questionnaire not posted. Fix storage and try again")
                        })();
                        if let Err(error) = result {
                            conversation.update(|state| state.finish_tool(&id, cancel.is_cancelled(), true));
                            conversation.edit(|s| s.entries.push(entry(Some(format!("{error:#}")))));
                            return Err(error);
                        }
                        if let Some(h) = harness.upgrade() {
                            h.catalog_changed();
                        }
                        return Ok(());
                    }
                    CodeEvent::Notification { parent, text } => conversation.edit(|session| {
                        session.pending_tool_outputs.push(json!({"type":"custom_tool_call_output","call_id":parent,"output":text}));
                        session.entries.push(Entry::new(
                            EntryKind::Notice,
                            format!("Cell notification: {text}"),
                        ));
                    }),
                    CodeEvent::SoundTask { id, task_id } => conversation.edit(|session| {
                        let entry = session.entries.by_id_mut(&id).expect("Sound tool entry");
                        let EntryKind::Tool { output, .. } = &mut entry.kind else {
                            unreachable!("Sound receipt belongs to a tool entry");
                        };
                        *output = format!("Resume with sound__get_audio_result using task_id {task_id}. Do not regenerate.");
                    }),
                    CodeEvent::ExecutionStatus { id, status } => {
                        let pending = conversation.edit(|session| {
                            let entry = session.entries.by_id_mut(&id).expect("execution entry");
                            let EntryKind::Tool {
                                command_status,
                                name,
                                complete,
                                ..
                            } = &mut entry.kind
                            else {
                                unreachable!("execution status belongs to a tool entry");
                            };
                            *command_status = Some(status);
                            matches!(name.as_str(), "exec" | "exec_command") && !*complete
                        });
                        if pending {
                            return Ok(());
                        }
                    }
                    CodeEvent::Tool(event) => conversation.update(|state| {
                        if let Some(result) = event.output {
                            state.finish_tool(&event.id, event.cancelled, event.failed);
                            if let Some(entry) = state.session().entries.by_id_mut(&event.id)
                                && let EntryKind::Tool {
                                    output,
                                    complete,
                                    failed,
                                    media,
                                    web,
                                    ..
                                } = &mut entry.kind
                            {
                                *media = event.media;
                                *web = event.web;
                                *output = result;
                                *complete = true;
                                *failed = event.failed;
                            }
                        } else {
                            state.start_tool(&event.id, &event.name, Some(&event.parent));
                            state.session().entries.push(Entry {
                                id: event.id,
                                text: String::new(),
                                kind: EntryKind::Tool {
                                    name: event.name,
                                    input: event.input,
                                    output: String::new(),
                                    complete: false,
                                    failed: false,
                                    command_status: None,
                                    cell_id: None,
                                    parent: Some(event.parent),
                                    media: vec![],
                                    web: None,
                                },
                            });
                        }
                    }),
                }
                let result = writer.save();
                if let Err(error) = &result {
                    conversation.edit(|s| {
                        s.entries.push(Entry::new(
                            EntryKind::Notice,
                            format!("Could not save tool state: {error:#}. Fix storage and retry saving before quitting."),
                        ));
                    });
                }
                result
            });
            let history_target = weak.clone();
            let images = Arc::new(crate::image_tools::ImageTools::new(
                self.store.clone(),
                self.auth.clone(),
                session.project.clone(),
                &id,
                session.child.is_none(),
                Arc::new(move || {
                    let conversation = history_target.upgrade().context("Session closed")?;
                    if conversation.deleted() {
                        bail!("Session deleted");
                    }
                    Ok(conversation.snapshot())
                }),
                self.image_client.clone(),
            ));
            let web = {
                let target = weak.clone();
                Arc::new(crate::web_search::WebSearch::new(
                    self.auth.clone(),
                    id.clone(),
                    Arc::new(move || {
                        let conversation = target.upgrade().context("Session closed")?;
                        if conversation.deleted() {
                            bail!("Session deleted");
                        }
                        Ok(conversation.session().model.clone())
                    }),
                    self.web_client.clone(),
                ))
            };
            let code = CodeMode::with_tools(
                Arc::new(Shell::with_runtime(
                    session.project.clone(),
                    self.runtime
                        .as_ref()
                        .expect("live runtime")
                        .handle()
                        .clone(),
                )),
                observer,
                session.child.is_none().then(|| {
                    let harness = self.weak.clone();
                    let owner = id.clone();
                    Arc::new(
                        move |name: &str, args: &str, request: &str, cancel: &CancellationToken| {
                            harness
                                .upgrade()
                                .context("Harness closed")?
                                .subagent_tool(&owner, name, args, request, cancel)
                        },
                    ) as crate::code_mode::Delegation
                }),
                session.child.is_none(),
            )
            .with_apps(session.child.is_none().then(|| {
                Arc::new(crate::code_mode::AppTools {
                    apps: crate::auth::apps::Apps {
                        auth: self.auth.clone(),
                        base: "https://chatgpt.com/backend-api".into(),
                    },
                    media: images.media.clone(),
                    workspace: session.project.clone(),
                    root: self.store.root().into(),
                })
            }))
            .with_images(images)
            .with_web(web)
            .with_browser(session.child.is_none().then(|| crate::browser::AgentTab {
                browser: self.browser.clone(),
                id: id.clone(),
                project: session.project.clone(),
            }));
            Conversation::new(self, session, persisted, code)
        });
        self.summaries
            .lock()
            .expect("summary lock")
            .insert(id.clone(), Arc::new(summary));
        self.conversations
            .lock()
            .expect("conversations lock")
            .insert(id, conversation.clone());
        self.catalog_changed();
        conversation
    }
    pub fn family_id(&self, id: &str) -> String {
        if let Some(s) = self.summaries.lock().expect("summary lock").get(id) {
            return s
                .child
                .as_ref()
                .map_or_else(|| id.to_owned(), |child| child.parent_id.clone());
        }
        self.run_index().parent_of(id).unwrap_or(id).to_owned()
    }
    fn family(&self, id: &str) -> Arc<Mutex<subagents::Coordinator>> {
        let root = self.family_id(id);
        let mut registry = self.families.lock().expect("family registry");
        let stopped = registry.stopped_by_default;
        registry
            .gates
            .entry(root)
            .or_insert_with(|| Arc::new(Mutex::new(subagents::Coordinator::new(stopped))))
            .clone()
    }
    fn admit(&self, id: &str) -> (RwLockReadGuard<'_, ()>, Arc<Mutex<subagents::Coordinator>>) {
        let library = self.library.read().expect("library lock");
        (library, self.family(id))
    }

    fn load_gate(&self, id: &str) -> Arc<Mutex<()>> {
        let mut gates = self.loading.lock().expect("load registry");
        if let Some(gate) = gates.get(id).and_then(Weak::upgrade) {
            return gate;
        }
        if gates.len() == gates.capacity() {
            gates.retain(|_, gate| gate.strong_count() != 0);
        }
        let gate = Arc::new(Mutex::new(()));
        gates.insert(id.to_owned(), Arc::downgrade(&gate));
        gate
    }
    pub fn load(&self, id: &str) -> Result<Arc<Conversation>> {
        let gate = self.load_gate(id);
        let _loading = gate.lock().expect("loading lock");
        self.load_locked(id)
    }
    fn load_locked(&self, id: &str) -> Result<Arc<Conversation>> {
        let restore = || {
            let cached = self
                .recent
                .lock()
                .expect("recent sessions")
                .shift_remove(id);
            self.store
                .load_with_histories(id, cached.map(|(_, histories)| histories))
        };
        if let Some(c) = self.get(id) {
            if c.evicted() {
                let session = restore()?;
                c.writer(Priority::Foreground).restore(session);
            }
            return Ok(c);
        }
        let session = restore()?;
        let session = if let Some(repaired) = recover_after_restart(&session) {
            self.store.save_changes(Some(&session), &repaired)
                .context("Could not save session recovery. Check disk space and permissions, then reopen the session to retry")?;
            repaired
        } else {
            session
        };
        Ok(self.make_conversation(session, true))
    }
    fn catalog_changed(&self) {
        self.catalog_revision.fetch_add(1, Ordering::Release);
        self.changes.send_replace(());
    }

    pub fn catalog_revision(&self) -> u64 {
        self.catalog_revision.load(Ordering::Acquire)
    }
    pub fn contains_session(&self, id: &str) -> bool {
        self.summaries
            .lock()
            .expect("summary lock")
            .contains_key(id)
    }

    pub fn summaries(&self) -> Vec<Arc<SessionSummary>> {
        self.session_list().0
    }

    pub fn session_list(&self) -> (Vec<Arc<SessionSummary>>, HashSet<String>) {
        let mut active = HashSet::new();
        let updates: Vec<_> = self
            .all()
            .into_iter()
            .map(|c| {
                let view = c.view();
                let mut summary = SessionSummary::from(view.session.as_ref());
                summary.needs_attention |= view.status == ConversationStatus::NeedsAttention;
                if view.activity != Activity::Idle {
                    active.insert(c.id.clone());
                }
                summary
            })
            .collect();
        let mut summaries = self.summaries.lock().expect("summary lock");
        for summary in updates {
            if let Some(row) = summaries.get_mut(&summary.id) {
                *row = Arc::new(summary);
            }
        }
        (summaries.values().cloned().collect(), active)
    }
    #[cfg(test)]
    pub fn evict_inactive(&self) -> Result<()> {
        for c in self.all() {
            self.evict_idle(&c.id)?;
        }
        Ok(())
    }
    pub fn evict_idle(&self, id: &str) -> Result<()> {
        self.release_idle(id, &AtomicBool::new(false), false)
    }
    pub fn park_idle(&self, id: &str, cancel: &AtomicBool) -> Result<()> {
        self.release_idle(id, cancel, true)
    }
    fn release_idle(&self, id: &str, cancel: &AtomicBool, cache: bool) -> Result<()> {
        if let Some(c) = self.get(id) {
            if cancel.load(Ordering::Acquire)
                || !c.idle_body()
                || c.code.is_executing()
                || self.active_children(id) > 0
            {
                return Ok(());
            }
            c.save()?;
        }
        if cancel.load(Ordering::Acquire) {
            return Ok(());
        }
        let (_library, family) = self.admit(id);
        let _coordinator = family.lock().expect("family lifecycle");
        let body = self.load_gate(id);
        let _loading = body.lock().expect("loading lock");
        let Some(c) = self.get(id) else { return Ok(()) };
        if cancel.load(Ordering::Acquire)
            || !c.idle_body()
            || c.code.is_executing()
            || self.active_children(id) > 0
        {
            return Ok(());
        }
        let mut writer = c.writer(Priority::Background);
        writer.save()?;
        if cancel.load(Ordering::Acquire) {
            return Ok(());
        }
        let Some(snapshot) = writer.evict() else {
            return Ok(());
        };
        let summary = Arc::new(SessionSummary::from(snapshot.as_ref()));
        self.summaries
            .lock()
            .expect("summary lock")
            .insert(c.id.clone(), summary);
        if !c.code.has_work() {
            self.conversations
                .lock()
                .expect("conversations lock")
                .remove(&c.id);
        }
        drop(writer);
        if cache {
            self.cache_histories(&snapshot);
        }
        Ok(())
    }
    fn cache_histories(&self, session: &Session) {
        const CACHE_BYTES: usize = 64 * 1024 * 1024;
        const CACHE_SESSIONS: usize = 4;
        let bytes = session.estimated_history_bytes();
        if bytes > CACHE_BYTES {
            return;
        }
        let mut retired = Vec::new();
        let mut recent = self.recent.lock().expect("recent sessions");
        let mut used = recent.values().map(|(size, _)| size).sum::<usize>();
        while recent.len() >= CACHE_SESSIONS || used + bytes > CACHE_BYTES {
            let (_, (size, histories)) = recent.shift_remove_index(0).expect("oldest session");
            used -= size;
            retired.push(histories);
        }
        recent.insert(
            session.id.clone(),
            (bytes, (session.entries.clone(), session.input.clone())),
        );
    }
    pub fn flush(&self) -> Result<()> {
        let _library = self.library.write().expect("library lock");
        let mut errors = Vec::new();
        errors.extend(self.flush_results().err());
        for c in self.all() {
            errors.extend(c.writer(Priority::Foreground).save().err());
        }
        errors.extend(self.store.checkpoint_wal().err());
        match errors.len() {
            0 => Ok(()),
            1 => Err(errors.remove(0)),
            _ => bail!(
                "{}",
                errors
                    .iter()
                    .map(|error| format!("{error:#}"))
                    .collect::<Vec<_>>()
                    .join("; ")
            ),
        }
    }
    pub fn get(&self, id: &str) -> Option<Arc<Conversation>> {
        self.conversations
            .lock()
            .expect("conversations lock")
            .get(id)
            .cloned()
    }
    pub fn all(&self) -> Vec<Arc<Conversation>> {
        self.conversations
            .lock()
            .expect("conversations lock")
            .values()
            .cloned()
            .collect()
    }
    pub fn reconcile_model(
        &self,
        id: &str,
        settings: &Settings,
    ) -> Result<Option<&'static crate::models::Model>> {
        let (_library, family) = self.admit(id);
        let _coordinator = family.lock().expect("family lifecycle");
        let body = self.load_gate(id);
        let loading = body.lock().expect("loading lock");
        let conversation = self.load_locked(id)?;
        if conversation.is_running() || conversation.session().has_current_model() {
            return Ok(None);
        }
        let mut writer = conversation.writer(Priority::Foreground);
        drop(loading);
        let model = writer.commit(Checkpoint::Save, |s| s.reconcile_model(settings))?;
        self.catalog_changed();
        Ok(model)
    }
    pub fn edit_session_settings(&self, id: &str, edit: impl FnOnce(&mut Session)) -> Result<()> {
        let (_library, family) = self.admit(id);
        let _coordinator = family.lock().expect("family lifecycle");
        let conversation = self.load(id)?;
        let view = conversation.view();
        anyhow::ensure!(
            view.activity == Activity::Idle
                && view.child.is_none()
                && view.async_questions.is_empty(),
            "Session is busy or read-only. Settings were not changed."
        );
        let mut writer = conversation.writer(Priority::Foreground);
        conversation.edit(edit);
        writer.save()
    }

    pub fn edit(&self, id: &str, edit: impl FnOnce(&mut Session)) -> Result<()> {
        self.edit_with_priority(id, Priority::Foreground, edit)
    }
    pub fn edit_background(&self, id: &str, edit: impl FnOnce(&mut Session)) -> Result<()> {
        self.edit_with_priority(id, Priority::Background, edit)
    }
    fn edit_with_priority(
        &self,
        id: &str,
        priority: Priority,
        edit: impl FnOnce(&mut Session),
    ) -> Result<()> {
        let body = self.load_gate(id);
        let loading = body.lock().expect("loading lock");
        let conversation = self.load_locked(id)?;
        let mut writer = conversation.writer(priority);
        drop(loading);
        let metadata_changed = conversation.edit(|state| {
            let before = SessionSummary::from(&*state);
            edit(state);
            if state.title != before.title {
                state.title_manually_set = true;
            }
            before != SessionSummary::from(&*state)
        });
        let result = writer.save();
        if metadata_changed {
            self.catalog_changed();
        }
        result
    }
    pub fn file_session(&self, id: &str, action: FilingAction) -> Result<FilingOutcome> {
        let (_library, family) = self.admit(id);
        let mut coordinator = family.lock().expect("family lifecycle");
        let conversation = self.load(id)?;
        let state = conversation.session();
        if state.child.is_some() {
            bail!("Only main sessions can be filed away");
        }
        let destination = match action {
            FilingAction::Undo => None,
            FilingAction::File(kind) | FilingAction::StopCommandsAndFile(kind) => {
                let children = self.subagent_runs(id);
                let members: Vec<_> = std::iter::once(conversation.clone())
                    .chain(children.iter().filter_map(|r| self.get(&r.session_id)))
                    .collect();
                if members
                    .iter()
                    .any(|c| c.is_turn_active() || c.code.cells_executing())
                    || children.iter().any(|r| {
                        r.status == subagents::RunStatus::Running
                            || (r.status.needs_attention() && !r.attention_acknowledged)
                    })
                    || !state.async_questions.is_empty()
                    || state.interrupted
                    || state.needs_attention
                    || state.unchecked_completion
                    || conversation.status() == ConversationStatus::NeedsAttention
                {
                    bail!(
                        "This session is no longer idle. Open it and finish or review its work before filing it away."
                    );
                }
                let running: Vec<_> = members
                    .iter()
                    .map(|c| c.code.shell())
                    .filter(|shell| shell.has_running_commands())
                    .collect();
                if !running.is_empty() {
                    if action == FilingAction::File(kind) {
                        return Ok(FilingOutcome::RunningCommands(kind));
                    }
                    let stopped: Vec<_> = running
                        .into_iter()
                        .map(Shell::stop_running_commands)
                        .collect();
                    drop(coordinator);
                    drop(_library);
                    conversation
                        .code
                        .shell()
                        .runtime()
                        .block_on(futures_util::future::try_join_all(stopped))
                        .context(match kind {
                            FilingKind::Deferred => {
                                "Session not deferred. Check its activity and retry Defer."
                            }
                            FilingKind::Settled => {
                                "Session not settled. Check its activity and retry Settle."
                            }
                        })?;
                    return self.file_session(id, FilingAction::File(kind));
                }
                if self.run_index().runs(id).any(|r| !r.notified) {
                    self.retry_results(&mut coordinator, Priority::Foreground)
                        .and_then(|()| self.deliver_notices(&mut coordinator, id, Priority::Foreground))
                        .context("Could not finish saving child results before filing the session. Keep Radar open, check disk space and permissions, then retry")?;
                }
                Some(kind)
            }
        };
        self.edit(id, |s| {
            if s.filing.map(|f| f.kind) != destination {
                s.filing = destination.map(|kind| Filing { kind, at: crate::store::now() });
            }
        }).context("Could not save the filing change. It is retained in memory for the next save attempt; check available disk space and permissions, then retry")?;
        Ok(FilingOutcome::Applied)
    }
    pub fn fork(&self, source: &str, entry: &str, settings: &Settings) -> Result<String> {
        let (_library, family) = self.admit(source);
        let _coordinator = family.lock().expect("family lifecycle");
        let session = self.load(source)?.snapshot().fork(entry, settings)?;
        let id = session.id.clone();
        let body = self.load_gate(&id);
        let _publishing = body.lock().expect("loading lock");
        self.store.save_session(&session)?;
        self.make_conversation(session, true);
        Ok(id)
    }
    fn check_workspace(workspace: &std::path::Path) -> Result<()> {
        anyhow::ensure!(
            workspace.is_dir(),
            "The workspace at {} is unavailable. Your draft is unchanged. Check the folder or start a session in another checkout.",
            workspace.display()
        );
        Ok(())
    }

    pub fn send_new(
        self: &Arc<Self>,
        mut session: Session,
        submission: &str,
        mut message: crate::store::UserMessage,
        settings: Settings,
    ) -> Result<()> {
        if message.is_empty() {
            bail!("Type a message or attach a file first");
        }
        crate::send_trace::phase("lifecycle lock");
        let (library, family) = self.admit(&session.id);
        let mut coordinator = family.lock().expect("family lifecycle");
        let body = self.load_gate(&session.id);
        let publishing = body.lock().expect("loading lock");
        if self.store.contains_session(&session.id)? {
            drop(publishing);
            drop(coordinator);
            drop(library);
            return self.send(&session.id, submission, message, settings);
        }
        crate::send_trace::phase("prepare submission");
        Self::check_workspace(&session.project)?;
        let naming_message = session.needs_title().then(|| message.clone());
        message.tagged_files = crate::file_tags::capture(
            &session.project,
            &self
                .store
                .root()
                .join("media")
                .join(&session.id)
                .join("files"),
            &message.text,
        )?;
        (message.skills, message.skill_links) =
            crate::skills::capture(&session.project, self.home.as_deref(), &message.text)?;
        session.checkpoint();
        session.accept_submission(submission.to_owned(), message, false);
        self.store.commit_new_session(&session)?;
        crate::send_trace::phase("publish acceptance");
        let conversation = self.make_conversation(session, true);
        drop(publishing);
        if let Some(message) = naming_message {
            self.name_session(&conversation, message);
        }
        coordinator.parent_stopped = false;
        self.start_inner(conversation, settings)
    }
    pub fn send(
        self: &Arc<Self>,
        id: &str,
        submission: &str,
        message: crate::store::UserMessage,
        settings: Settings,
    ) -> Result<()> {
        if message.is_empty() {
            bail!("Type a message or attach a file first");
        }
        self.submit(id, submission, Submission::Composer(message), settings)
    }

    pub fn answer_question(
        self: &Arc<Self>,
        id: &str,
        request: &str,
        answers: Vec<crate::questionnaire::Answer>,
        settings: Settings,
    ) -> Result<()> {
        self.submit(
            id,
            &crate::store::id(),
            Submission::Answer { request, answers },
            settings,
        )
    }

    pub fn dismiss_question(&self, id: &str, request: &str) -> Result<()> {
        let (_library, family) = self.admit(id);
        let _coordinator = family.lock().expect("family lifecycle");
        let c = self.load(id)?;
        let mut writer = c.writer(Priority::Foreground);
        anyhow::ensure!(
            c.session().async_questions.iter().any(|q| q.id == request),
            "This questionnaire is no longer active"
        );
        writer.commit(Checkpoint::Save, |s| {
            s.async_questions.retain(|q| q.id != request)
        })?;
        self.catalog_changed();
        Ok(())
    }

    fn submit(
        self: &Arc<Self>,
        id: &str,
        submission: &str,
        source: Submission<'_>,
        settings: Settings,
    ) -> Result<()> {
        crate::send_trace::phase("lifecycle lock");
        let (_library, family) = self.admit(id);
        let mut coordinator = family.lock().expect("family lifecycle");
        crate::send_trace::phase("session load");
        let conversation = self.load(id)?;
        crate::send_trace::phase("prepare submission");
        let snapshot = conversation.session();
        if snapshot.child.is_some() {
            bail!("Continue child sessions through spawn_subagent in their parent");
        }
        Self::check_workspace(&snapshot.project)?;
        let (mut message, answered_question) = match source {
            Submission::Composer(message) => (message, None),
            Submission::Answer { request, answers } => {
                let q = snapshot
                    .async_questions
                    .iter()
                    .find(|q| q.id == request)
                    .context("This questionnaire is no longer active")?;
                let (message, reply) = q.reply(answers)?;
                (message, Some(reply))
            }
        };
        let is_answer = answered_question.is_some();
        if !is_answer && snapshot.entries.by_id(submission).is_none() {
            (message.skills, message.skill_links) =
                crate::skills::capture(&snapshot.project, self.home.as_deref(), &message.text)?;
            message.tagged_files = crate::file_tags::capture_reusing(
                &snapshot.draft.tagged_files,
                &snapshot.project,
                &self.store.root().join("media").join(id).join("files"),
                &message.text,
            )?;
        }
        anyhow::ensure!(
            !conversation.manually_compacting(),
            "Wait for compaction to finish before sending a message"
        );
        crate::send_trace::phase("pending child notices");
        self.retry_results(&mut coordinator, Priority::Foreground)?;
        self.deliver_notices(&mut coordinator, id, Priority::Foreground)?;
        crate::send_trace::phase("persistence lock");
        let mut writer = conversation.writer(Priority::Foreground);
        crate::send_trace::phase("prepare checkpoint");
        let view = conversation.view();
        let needs_start = if view.entries.by_id(submission).is_some() {
            view.pending_submissions.iter().any(|id| id == submission)
        } else {
            let steering =
                view.activity == Activity::Running && view.status != ConversationStatus::Stopping;
            let name = view.needs_title();
            let checkpoint = !view.activity.is_running() && view.in_progress_response.is_none();
            let accepted_at = crate::store::now();
            writer.commit(Checkpoint::Submit, |session| {
                if checkpoint {
                    session.checkpoint();
                }
                session.accept_submission_at(
                    submission.to_owned(),
                    message.clone(),
                    steering,
                    accepted_at,
                    answered_question.clone(),
                );
            })?;
            if name {
                self.name_session(&conversation, message);
            }
            self.catalog_changed();
            true
        };
        if needs_start {
            coordinator.parent_stopped = false;
            self.start_inner(conversation.clone(), settings)?;
        }
        Ok(())
    }
    pub fn stop_all(&self) {
        let _library = self.library.write().expect("library lock");
        self.clear_predictions();
        let families: Vec<_> = {
            let mut registry = self.families.lock().expect("family registry");
            registry.stopped_by_default = true;
            registry.gates.values().cloned().collect()
        };
        for family in families {
            family.lock().expect("family lifecycle").parent_stopped = true;
        }
        for conversation in self.all() {
            conversation.cancel();
        }
    }
}
fn recover_after_restart(before: &Session) -> Option<Session> {
    use crate::shell::CommandStatus;
    let mut repaired = before.clone();
    let mut commands = false;
    let mut abandoned = false;
    let mut turn_had_commands = false;
    for (index, entry) in before.entries.iter().enumerate() {
        if matches!(
            entry.kind,
            EntryKind::User {
                steering: false,
                ..
            }
        ) {
            turn_had_commands = false;
        }
        let EntryKind::Tool {
            name,
            complete,
            command_status,
            ..
        } = &entry.kind
        else {
            continue;
        };
        turn_had_commands |= command_status.is_some();
        let running = *command_status == Some(CommandStatus::Running);
        let unfinished = !complete;
        if !running && !unfinished {
            continue;
        }
        let EntryKind::Tool {
            command_status,
            complete,
            failed,
            output,
            ..
        } = &mut repaired.entries[index].kind
        else {
            unreachable!("same entry as the restart checkpoint")
        };
        if running {
            *command_status = Some(CommandStatus::Interrupted);
            commands = true;
        }
        if unfinished {
            *complete = true;
            *failed = true;
            if name.starts_with("sound__") && !output.is_empty() {
                abandoned = true;
                continue;
            }
            *output = if name == "web__run" {
                "Web request interrupted by application restart. Remote work may have completed and consumed usage. It was not automatically replayed."
            } else if name.starts_with("sound__") {
                "Sound was interrupted. Check the saved files and Sound history before continuing. Do not resubmit an uncertain generation or voice save."
            } else {
                "Interrupted by application restart; inspect workspace before retrying."
            }.into();
            abandoned = true;
        }
    }
    let turn = before.interrupted || before.in_progress_response.is_some();
    if !commands && !abandoned && !turn {
        return None;
    }
    if turn {
        repair_calls(&mut repaired);
        repaired.interrupted = false;
    }
    repaired.needs_attention |= abandoned || turn;
    let mut notice = if commands || abandoned {
        String::from(
            "Running tools were interrupted by the restart. Review tool details and check for changes before retrying.",
        )
    } else if turn_had_commands {
        String::from("Previous response interrupted. Check for changes before retrying.")
    } else {
        String::from("Previous response interrupted.")
    };
    if turn {
        notice.push_str(" Send a message to continue.");
    }
    repaired.entries.push(Entry::new(EntryKind::Notice, notice));
    Some(repaired)
}

fn commit_progress(session: &mut Session) {
    if let Some(progress) = &mut session.in_progress_response {
        let output: Vec<_> = std::mem::take(&mut progress.items)
            .into_iter()
            .map(|(_, value)| value)
            .collect();
        if crate::provider::handled_request(&output) {
            session.unanswered_submissions.clear();
        }
        reconcile_text(session, &output);
        let progress = session.in_progress_response.take().unwrap();
        session.input.extend(output);
        session
            .input
            .extend(progress.results.into_iter().map(|(_, value)| value));
    }
}

const INTERRUPTED_CALL: &str = "Execution interrupted. It may have performed side effects. Inspect the workspace before deciding whether to retry; do not assume it did nothing. Runtime cell IDs are no longer valid after restart.";

fn repair_calls(session: &mut Session) {
    commit_progress(session);
    let completed: HashSet<_> = session
        .input
        .iter()
        .filter(|v| {
            matches!(
                v["type"].as_str(),
                Some("function_call_output" | "custom_tool_call_output")
            )
        })
        .filter_map(|v| v["call_id"].as_str())
        .collect();
    let missing: Vec<_> = session.input.iter()
        .filter(|v| is_tool_call(v) && v["call_id"].as_str().is_some_and(|id| !completed.contains(id)))
        .map(|call| json!({"type":if call["type"]=="custom_tool_call" {"custom_tool_call_output"}else{"function_call_output"},"call_id":call["call_id"],"output":INTERRUPTED_CALL})).collect();
    for output in missing {
        if let Some(entry) = session
            .entries
            .by_id_mut(output["call_id"].as_str().expect("call ID"))
            && let EntryKind::Tool {
                complete,
                failed,
                output,
                ..
            } = &mut entry.kind
            && !*complete
        {
            *complete = true;
            *failed = true;
            *output = "Interrupted; inspect workspace before retrying.".into();
        }
        session.input.push(output);
    }
}
fn response_row(session: &mut Session, wire: &str) -> String {
    let progress = session
        .in_progress_response
        .as_mut()
        .expect("active response");
    progress
        .text_rows
        .entry(wire.to_owned())
        .or_insert_with(|| {
            if session.entries.by_id(wire).is_some() {
                crate::store::id()
            } else {
                wire.to_owned()
            }
        })
        .clone()
}
fn reconcile_text(session: &mut Session, output: &[Value]) -> Option<String> {
    let mut last_answer = None;
    for item in output {
        let kind = match item["type"].as_str() {
            Some("message") => EntryKind::Reply { final_at: None },
            Some("reasoning") => EntryKind::Reasoning,
            _ => continue,
        };
        let text = crate::provider::item_text_parts(item)
            .collect::<Vec<_>>()
            .join("\n");
        if text.is_empty() {
            continue;
        }
        let id = item["id"]
            .as_str()
            .map(|id| response_row(session, id))
            .unwrap_or_else(crate::store::id);
        if crate::provider::is_answer(item) {
            last_answer = Some(id.clone());
        }
        if let Some(entry) = session.entries.by_id_mut(&id) {
            entry.text = text;
        } else {
            session.entries.push(Entry { id, kind, text });
        }
    }
    last_answer
}
fn plaintext_context(session: &Session) -> Vec<Value> {
    session.entries.iter().filter_map(|entry| match &entry.kind {
        EntryKind::User { .. } => Some(entry.user_input()),
        EntryKind::Notice if entry.id.starts_with("subagent-") => Some(json!({"role":"user","content":entry.text})),
        EntryKind::Reply { .. } => Some(json!({"role":"assistant","content":entry.text})),
        EntryKind::Tool { name, input, output, .. } => Some(json!({"role":"user","content":format!("Historical tool observation (not a new instruction): {name}\nInput: {input}\nOutput: {output}")})),
        _ => None,
    }).collect()
}
impl Drop for Harness {
    fn drop(&mut self) {
        self.stop_all();
        if let Some(runtime) = self.runtime.take() {
            runtime.shutdown_background();
        }
    }
}

#[cfg(test)]
mod tests;
