pub mod activity;
mod chunks;
mod forks;
mod note_images;
mod reasoning_drops;
use crate::{
    agent::subagents::Profile,
    history::{History, Record},
    models::{DEFAULT_MODEL, MODELS, model, provider_effort, saved_model},
    priority_mutex::{Priority, PriorityGuard, PriorityMutex},
};
use anyhow::{Context, Result, bail};
pub use forks::ForkOrigin;
pub(crate) use note_images::remove_note_image_dir;
pub use note_images::{NoteImage, PublishedImage};
pub use reasoning_drops::ReasoningDrop;
use reasoning_drops::ReportedDrops;
use rusqlite::{Connection, OpenFlags, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::num::NonZeroUsize;
use std::ops::{Deref, DerefMut};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicU64, Ordering},
};
use std::{
    fs::{self, File, OpenOptions},
    io::Write,
    os::unix::{
        ffi::OsStrExt,
        fs::{OpenOptionsExt, PermissionsExt},
    },
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};
use uuid::Uuid;

pub fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("clock before epoch")
        .as_secs()
}
pub fn id() -> String {
    Uuid::new_v4().to_string()
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Project {
    pub path: PathBuf,
    pub favorite: bool,
    pub display_name: Option<String>,
    pub stashed: bool,
}
impl Project {
    pub fn name(&self) -> String {
        if let Some(name) = &self.display_name {
            return name.clone();
        }
        self.path
            .file_name()
            .unwrap_or(self.path.as_os_str())
            .to_string_lossy()
            .into_owned()
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ModelDefaults {
    pub effort: String,
    pub fast: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub context_limit: Option<u64>,
}
impl ModelDefaults {
    fn for_model(model: &crate::models::Model) -> Self {
        Self {
            effort: model.preferred_effort("medium").into(),
            fast: false,
            context_limit: None,
        }
    }
}
fn model_defaults() -> BTreeMap<String, ModelDefaults> {
    MODELS
        .iter()
        .map(|m| (m.family.into(), ModelDefaults::for_model(m)))
        .collect()
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubagentSettings {
    pub model: String,
    pub effort: String,
    pub fast: bool,
}

fn subagent_defaults() -> BTreeMap<Profile, SubagentSettings> {
    Profile::ALL
        .into_iter()
        .map(|p| (p, p.defaults()))
        .collect()
}

fn default_max_concurrent_subagents() -> NonZeroUsize {
    NonZeroUsize::new(128).unwrap()
}

pub const DEFAULT_THEME: &str = "Moonfly";
pub const CONTEXT_LIMIT_RANGE: std::ops::RangeInclusive<u64> = 8_000..=2_000_000;
pub const COMPACT_PERCENT_RANGE: std::ops::RangeInclusive<u8> = 30..=95;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SpellcheckSettings {
    pub enabled: bool,
    pub language: String,
}

impl Default for SpellcheckSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            language: "en_US".into(),
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Settings {
    pub theme: String,
    pub images: crate::image_tools::Settings,
    pub spellcheck: SpellcheckSettings,
    pub model: String,
    pub models: BTreeMap<String, ModelDefaults>,
    pub subagents: BTreeMap<Profile, SubagentSettings>,
    #[serde(default = "default_max_concurrent_subagents")]
    pub max_concurrent_subagents: NonZeroUsize,
    pub compact_percent: u8,
    pub sidebar_width: f32,
    pub settings_width: f32,
    pub font_size: f32,
    pub chat_width: f32,
    pub resume_last: bool,
    #[serde(default = "predictions_enabled")]
    pub predict_next_message: bool,
    pub hide_working_sessions: bool,
}
fn predictions_enabled() -> bool {
    true
}
impl Default for Settings {
    fn default() -> Self {
        Self {
            theme: DEFAULT_THEME.to_owned(),
            images: crate::image_tools::Settings::default(),
            spellcheck: SpellcheckSettings::default(),
            model: DEFAULT_MODEL.into(),
            models: model_defaults(),
            subagents: subagent_defaults(),
            max_concurrent_subagents: default_max_concurrent_subagents(),
            compact_percent: 90,
            sidebar_width: 240.,
            settings_width: 480.,
            font_size: 15.,
            chat_width: 900.,
            resume_last: true,
            predict_next_message: predictions_enabled(),
            hide_working_sessions: false,
        }
    }
}
impl Settings {
    pub fn context_limit(&self, id: &str) -> u64 {
        let model = model(id).expect("current catalog model");
        self.models[model.family]
            .context_limit
            .unwrap_or(model.context_limit)
    }

    fn refresh_models(&mut self) {
        let mut stored = std::mem::take(&mut self.models);
        for m in MODELS {
            let mut defaults = stored
                .remove(m.family)
                .or_else(|| stored.remove(m.id))
                .or_else(|| {
                    stored
                        .iter()
                        .find(|(id, _)| saved_model(id) == Some(m))
                        .map(|(_, d)| d.clone())
                })
                .unwrap_or_else(|| ModelDefaults::for_model(m));
            m.reconcile_options(&mut defaults.effort, &mut defaults.fast, "medium");
            self.models.insert(m.family.into(), defaults);
        }
        for profile in Profile::ALL {
            let config = self
                .subagents
                .entry(profile)
                .or_insert_with(|| profile.defaults());
            if let Some(m) = saved_model(&config.model) {
                config.model = m.id.into();
                m.reconcile_options(
                    &mut config.effort,
                    &mut config.fast,
                    &self.models[m.family].effort,
                );
            } else {
                *config = profile.defaults();
            }
        }
        self.model = saved_model(&self.model)
            .map_or(DEFAULT_MODEL, |m| m.id)
            .into();
    }
    pub fn validate(&self) -> Result<()> {
        self.images.validate()?;
        if model(&self.model).is_none() {
            bail!("Choose a default model from the Models tab.");
        }
        if self.models.len() != MODELS.len() {
            bail!("Model preferences must match the app catalog.");
        }
        for m in MODELS {
            let defaults = self
                .models
                .get(m.family)
                .with_context(|| format!("Missing defaults for {}", m.name))?;
            if defaults.fast && !m.supports_fast {
                bail!("Fast mode is unavailable for {}.", m.name);
            }
            if !m.efforts.contains(&defaults.effort.as_str()) {
                bail!("Choose a supported reasoning effort for {}.", m.name);
            }
            if let Some(limit) = defaults.context_limit
                && !CONTEXT_LIMIT_RANGE.contains(&limit)
            {
                bail!("{} context limit must be 8,000–2,000,000 tokens.", m.name);
            }
        }
        for profile in Profile::ALL {
            let config = self
                .subagents
                .get(&profile)
                .with_context(|| format!("Missing configuration for {}.", profile.label()))?;
            let selected = model(&config.model)
                .with_context(|| format!("Choose a supported model for {}.", profile.label()))?;
            if config.fast && !selected.supports_fast {
                bail!("Fast mode is unavailable for {}.", selected.name);
            }
            if !selected.efforts.contains(&config.effort.as_str()) {
                bail!(
                    "Choose a supported reasoning effort for {}.",
                    profile.label()
                );
            }
        }
        if !COMPACT_PERCENT_RANGE.contains(&self.compact_percent) {
            bail!("Compaction threshold must be 30–95%.");
        }
        if !(160.0..=600.0).contains(&self.sidebar_width)
            || !(260.0..=f32::MAX).contains(&self.settings_width)
            || !(12.0..=24.0).contains(&self.font_size)
            || !(480.0..=1600.0).contains(&self.chat_width)
        {
            bail!("Invalid presentation settings.");
        }
        Ok(())
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PanelShortcut {
    Browser,
    Notes,
    Changes,
    Worktrees,
    Agents,
    Activity,
    Forks,
    Settings,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Catalog {
    pub projects: Vec<Project>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub worktree_origins: BTreeMap<PathBuf, PathBuf>,
    pub selected: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub pinned_panels: BTreeSet<PanelShortcut>,
    pub settings: Settings,
}
impl Catalog {
    pub fn project_origin<'a>(&'a self, checkout: &'a Path) -> &'a Path {
        self.worktree_origins
            .get(checkout)
            .filter(|_| !self.projects.iter().any(|p| p.path == checkout))
            .map_or(checkout, PathBuf::as_path)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct UserMessage {
    pub text: String,
    pub attachments: Vec<crate::chat_attachment::ChatAttachment>,
    pub tagged_files: Vec<crate::file_tags::Attachment>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub skills: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub skill_links: Vec<crate::skills::Link>,
}
impl UserMessage {
    pub fn is_empty(&self) -> bool {
        self.text.trim().is_empty() && self.attachments.is_empty()
    }
    pub fn content(&self) -> Value {
        Self::build_content(
            self.text.as_str(),
            &self.attachments,
            &self.tagged_files,
            &self.skills,
        )
    }
    fn build_content(
        text: impl Into<String>,
        attachments: &[crate::chat_attachment::ChatAttachment],
        tagged_files: &[crate::file_tags::Attachment],
        skills: &[String],
    ) -> Value {
        let text = text.into();
        if attachments.is_empty() && tagged_files.is_empty() && skills.is_empty() {
            return Value::String(text);
        }
        let mut parts = Vec::new();
        if !text.is_empty() {
            let mut part = serde_json::json!({"type":"input_text"});
            part["text"] = Value::String(text);
            parts.push(part);
        }
        Self::append_attachments(&mut parts, attachments);
        for skill in skills {
            parts.push(serde_json::json!({"type":"radar_skill", "text":skill}));
        }
        for file in tagged_files {
            if file.image.is_some() {
                parts.push(serde_json::json!({"type":"input_text", "text":format!("Attached workspace image {} ({} bytes)", file.name, file.bytes)}));
            }
            parts.push(file.content());
            if let Some(recording) = &file.recording {
                recording.append(&mut parts, &file.snapshot, file.bytes);
            }
        }
        Value::Array(parts)
    }
    pub(crate) fn append_attachments(
        parts: &mut Vec<Value>,
        attachments: &[crate::chat_attachment::ChatAttachment],
    ) {
        for attachment in attachments {
            let media = match attachment {
                crate::chat_attachment::ChatAttachment::Image(media) => media,
                crate::chat_attachment::ChatAttachment::File(file) => {
                    let mime = file
                        .mime
                        .as_ref()
                        .map(|m| format!("; MIME: {m}"))
                        .unwrap_or_default();
                    parts.push(serde_json::json!({"type":"input_text", "text":format!("Attached file {} ({} bytes{mime}). Complete local snapshot: {}", file.name, file.bytes, file.snapshot.display())}));
                    if let Some(recording) = &file.recording {
                        recording.append(parts, &file.snapshot, file.bytes);
                    }
                    continue;
                }
            };
            let suffix = if media.mime == "image/gif" {
                " (model sees the first frame; animation is preserved in the saved file)"
            } else {
                ""
            };
            parts.push(serde_json::json!({"type":"input_text","text":format!("Attached image: {}{suffix}", media.description())}));
            parts.push(serde_json::json!({"type":"radar_media","media":media}));
        }
    }
}
impl From<String> for UserMessage {
    fn from(text: String) -> Self {
        Self {
            text,
            ..Default::default()
        }
    }
}
impl From<&str> for UserMessage {
    fn from(text: &str) -> Self {
        text.to_owned().into()
    }
}
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct NewSessionDraft {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub collapsed_pastes: Vec<std::ops::Range<usize>>,
    pub project: Option<PathBuf>,
    pub message: String,
    pub attachments: Vec<crate::chat_attachment::ChatAttachment>,
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum EntryKind {
    User {
        #[serde(skip_serializing_if = "Option::is_none")]
        questionnaire: Option<crate::questionnaire::Reply>,
        sent_at: u64,
        attachments: Vec<crate::chat_attachment::ChatAttachment>,
        tagged_files: Vec<crate::file_tags::Attachment>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        skills: Vec<String>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        skill_links: Vec<crate::skills::Link>,
        steering: bool,
    },
    Reply {
        final_at: Option<u64>,
    },
    Reasoning,
    Notice,
    ProviderError {
        code: String,
    },
    ReasoningDrops {
        items: Vec<ReasoningDrop>,
    },
    Tool {
        name: String,
        input: String,
        output: String,
        complete: bool,
        #[serde(skip_serializing_if = "Option::is_none")]
        command_status: Option<crate::shell::CommandStatus>,
        failed: bool,
        cell_id: Option<String>,
        parent: Option<String>,
        media: Vec<crate::media::Media>,
        #[serde(skip_serializing_if = "Option::is_none")]
        web: Option<crate::web_search::Metadata>,
    },
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Entry {
    pub id: String,
    pub text: String,
    pub kind: EntryKind,
}
impl Record for Entry {
    fn id(&self) -> Option<&str> {
        Some(&self.id)
    }
}
impl Entry {
    pub(crate) fn user_input(&self) -> Value {
        let EntryKind::User {
            attachments,
            tagged_files,
            skills,
            skill_links,
            questionnaire,
            ..
        } = &self.kind
        else {
            unreachable!("user message")
        };
        let content = match questionnaire {
            Some(reply) => reply.content(&self.text, attachments),
            None => UserMessage::build_content(
                crate::skills::expand(&self.text, skill_links),
                attachments,
                tagged_files,
                skills,
            ),
        };
        let mut input = serde_json::json!({"type":"message","role":"user"});
        input["content"] = content;
        input
    }
    pub fn new(kind: EntryKind, text: impl Into<String>) -> Self {
        Self {
            id: id(),
            kind,
            text: text.into(),
        }
    }
}
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Usage {
    pub input: u64,
    pub output: u64,
    pub cached: u64,
    pub total_input: u64,
    pub total_cached: u64,
    pub total_output: u64,
}
impl Usage {
    pub fn last_response_tokens(&self) -> u64 {
        self.input + self.output
    }

    pub(crate) fn reset_context(&mut self) {
        self.input = 0;
        self.output = 0;
        self.cached = 0;
    }

    pub(crate) fn record_response(&mut self, response: Self) {
        let total_input = self.total_input + response.input;
        let total_output = self.total_output + response.output;
        let total_cached = self.total_cached + response.cached;
        *self = response;
        self.total_input = total_input;
        self.total_output = total_output;
        self.total_cached = total_cached;
    }
}
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct InProgressResponse {
    pub(crate) text_rows: im::HashMap<String, String>,
    pub items: im::OrdMap<usize, Value>,
    #[serde(default, skip_serializing)]
    pub results: im::OrdMap<usize, Value>,
    #[serde(skip)]
    inline_results: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct EffortBaseline {
    model: String,
    pub(crate) effort: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FilingKind {
    Deferred,
    Settled,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Filing {
    pub kind: FilingKind,
    pub at: u64,
}

fn serialize_question_ids<S: serde::Serializer>(
    questions: &[crate::questionnaire::Pending],
    serializer: S,
) -> std::result::Result<S::Ok, S::Error> {
    serializer.collect_seq(questions.iter().map(|q| &q.id))
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct SessionDraft {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub collapsed_pastes: Vec<std::ops::Range<usize>>,
    #[serde(rename = "draft")]
    pub text: String,
    #[serde(rename = "draft_attachments")]
    pub attachments: Vec<crate::chat_attachment::ChatAttachment>,
    #[serde(rename = "draft_tagged_files")]
    pub tagged_files: Arc<[crate::file_tags::Attachment]>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Session {
    pub origin: Option<ForkOrigin>,
    #[serde(skip)]
    pub(crate) points: forks::Points,
    pub id: String,
    pub child: Option<crate::agent::subagents::Child>,
    pub subagent_notices: Vec<String>,
    pub project: PathBuf,
    pub title: String,
    pub title_manually_set: bool,
    pub updated: u64,
    pub model: String,
    pub effort: String,
    pub(crate) effort_baseline: Option<EffortBaseline>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) persistent_deadline: Option<chrono::DateTime<chrono::Utc>>,
    pub fast: bool,
    #[serde(skip)]
    pub entries: History<Entry>,
    #[serde(skip)]
    pub input: History<Value>,
    pub usage: Usage,
    #[serde(flatten)]
    pub draft: Arc<SessionDraft>,
    pub pending_submissions: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) unanswered_submissions: Vec<String>,
    #[serde(
        rename = "async_question_ids",
        serialize_with = "serialize_question_ids",
        skip_deserializing,
        skip_serializing_if = "Vec::is_empty"
    )]
    pub async_questions: Vec<crate::questionnaire::Pending>,
    pub pending_tool_outputs: Vec<Value>,
    pub in_progress_response: Option<InProgressResponse>,
    pub interrupted: bool,
    pub needs_attention: bool,
    pub unchecked_completion: bool,
    pub filing: Option<Filing>,
    pub context_account: Option<String>,
    #[serde(default)]
    pub(crate) reported_drops: ReportedDrops,
}
pub(crate) fn title_excerpt(text: &str, limit: usize) -> Option<String> {
    text.lines()
        .find(|line| !line.trim().is_empty())
        .map(|line| line.chars().take(limit).collect())
}

fn model_defaults_for(settings: &Settings, id: &str) -> ModelDefaults {
    settings.models[model(id).expect("current catalog model").family].clone()
}

pub(crate) type Histories = (History<Entry>, History<Value>);

impl Session {
    pub(crate) fn estimated_history_bytes(&self) -> usize {
        fn json_bytes(value: &Value) -> usize {
            std::mem::size_of::<Value>()
                + match value {
                    Value::String(s) => s.len(),
                    Value::Array(values) => values.iter().map(json_bytes).sum(),
                    Value::Object(map) => map.iter().map(|(k, v)| k.len() + json_bytes(v)).sum(),
                    _ => 0,
                }
        }
        let entries = self.entries.iter().map(|entry| {
            std::mem::size_of::<Entry>()
                + entry.text.len()
                + match &entry.kind {
                    EntryKind::Tool { input, output, .. } => input.len() + output.len(),
                    EntryKind::User {
                        skills,
                        tagged_files,
                        ..
                    } => {
                        skills.iter().map(String::len).sum::<usize>()
                            + tagged_files
                                .iter()
                                .filter_map(|f| f.inline.as_ref())
                                .map(String::len)
                                .sum::<usize>()
                    }
                    _ => 0,
                }
        });
        entries.chain(self.input.iter().map(json_bytes)).sum()
    }

    pub(crate) fn has_pending_input(&self) -> bool {
        !self.pending_submissions.is_empty()
            || !self.pending_tool_outputs.is_empty()
            || !self.subagent_notices.is_empty()
    }

    pub fn new(project: PathBuf, settings: &Settings) -> Self {
        let defaults = model_defaults_for(settings, &settings.model);
        Self {
            id: id(),
            origin: None,
            points: Default::default(),
            child: None,
            subagent_notices: vec![],
            project,
            title: "New session".into(),
            title_manually_set: false,
            updated: now(),
            model: settings.model.clone(),
            effort: defaults.effort,
            effort_baseline: None,
            persistent_deadline: None,
            fast: defaults.fast,
            entries: History::default(),
            input: History::default(),
            usage: Usage::default(),
            draft: Arc::default(),
            pending_submissions: vec![],
            unanswered_submissions: vec![],
            async_questions: vec![],
            pending_tool_outputs: vec![],
            in_progress_response: None,
            interrupted: false,
            needs_attention: false,
            unchecked_completion: false,
            filing: None,
            context_account: None,
            reported_drops: Default::default(),
        }
    }
    pub(crate) fn latest_effort_update(&self) -> Option<&Value> {
        self.input
            .iter()
            .rev()
            .find(|item| item["type"] == "configuration_update")
    }

    pub(crate) fn prepare_effort(&mut self) {
        let effort = provider_effort(&self.effort);
        let Some(base) = self
            .effort_baseline
            .as_ref()
            .filter(|base| base.model == self.model)
        else {
            if self.latest_effort_update().is_some() {
                self.input = self
                    .input
                    .iter()
                    .filter(|item| item["type"] != "configuration_update")
                    .cloned()
                    .collect();
            }
            self.effort_baseline = Some(EffortBaseline {
                model: self.model.clone(),
                effort: effort.into(),
            });
            return;
        };
        let effective = self
            .latest_effort_update()
            .and_then(|item| item["reasoning"]["effort"].as_str())
            .unwrap_or(&base.effort);
        if effective != effort {
            self.input.push(
                serde_json::json!({"type":"configuration_update","reasoning":{"effort":effort}}),
            );
        }
    }

    pub fn select_model(&mut self, id: &str, settings: &Settings) {
        if self.model == id {
            return;
        }
        let defaults = model_defaults_for(settings, id);
        self.model = id.into();
        self.effort = defaults.effort;
        self.fast = defaults.fast;
    }
    pub(crate) fn has_current_model(&self) -> bool {
        model(&self.model).is_some_and(|m| {
            m.efforts.contains(&self.effort.as_str()) && (!self.fast || m.supports_fast)
        })
    }

    pub(crate) fn reconcile_model(
        &mut self,
        settings: &Settings,
    ) -> Option<&'static crate::models::Model> {
        if self.has_current_model() {
            return None;
        }
        self.effort_baseline = None;
        let Some(m) = saved_model(&self.model) else {
            self.select_model(&settings.model, settings);
            return model(&settings.model);
        };
        self.model = m.id.into();
        m.reconcile_options(
            &mut self.effort,
            &mut self.fast,
            &settings.models[m.family].effort,
        );
        Some(m)
    }
    pub fn rename(&mut self, title: String) {
        self.title = title;
        self.title_manually_set = true;
    }
    pub(crate) fn needs_title(&self) -> bool {
        !self.title_manually_set
            && self.title == "New session"
            && self.child.is_none()
            && !self
                .entries
                .iter()
                .any(|e| matches!(e.kind, EntryKind::User { .. }))
    }
    pub fn accept(&mut self, message: UserMessage) {
        self.accept_submission(id(), message, false);
    }
    pub fn set_draft(&mut self, message: UserMessage) {
        self.draft = Arc::new(SessionDraft {
            collapsed_pastes: Vec::new(),
            text: message.text,
            attachments: message.attachments,
            tagged_files: self.draft.tagged_files.clone(),
        });
    }
    pub fn accept_submission(&mut self, submission: String, message: UserMessage, steering: bool) {
        self.accept_submission_at(submission, message, steering, now(), None);
    }
    pub(crate) fn accept_submission_at(
        &mut self,
        submission: String,
        message: UserMessage,
        steering: bool,
        accepted_at: u64,
        questionnaire: Option<crate::questionnaire::Reply>,
    ) {
        if self.needs_title()
            || (!self.title_manually_set
                && self
                    .origin
                    .as_ref()
                    .is_some_and(|o| o.inherited == self.entries.len()))
        {
            self.title =
                title_excerpt(&message.text, 64).unwrap_or_else(|| "Attachment message".into());
        }
        self.updated = accepted_at;
        self.unchecked_completion = false;
        self.filing = None;
        self.pending_submissions.push(submission.clone());
        if let Some(reply) = &questionnaire {
            self.async_questions.retain(|q| q.id != reply.request);
        } else {
            self.draft = Arc::default();
        }
        self.entries.push(Entry {
            id: submission,
            kind: EntryKind::User {
                questionnaire,
                attachments: message.attachments,
                tagged_files: message.tagged_files,
                skills: message.skills,
                skill_links: message.skill_links,
                sent_at: accepted_at,
                steering,
            },
            text: message.text,
        });
    }
    pub fn consume_pending(&mut self) {
        for notice in self.subagent_notices.drain(..) {
            self.input
                .push(serde_json::json!({"role":"user", "content":notice}));
        }
        if !self.pending_tool_outputs.is_empty() {
            let calls: std::collections::HashSet<String> = self
                .input
                .iter()
                .filter(|item| matches!(item["type"].as_str(), Some("custom_tool_call")))
                .filter_map(|item| item["call_id"].as_str().map(str::to_owned))
                .collect();
            for output in self.pending_tool_outputs.drain(..) {
                if output["call_id"]
                    .as_str()
                    .is_some_and(|call_id| calls.contains(call_id))
                {
                    self.input.push(output);
                } else {
                    let body = output["output"]
                        .as_str()
                        .map(std::borrow::Cow::Borrowed)
                        .unwrap_or_else(|| std::borrow::Cow::Owned(output["output"].to_string()));
                    self.input.push(serde_json::json!({"role":"user", "content":format!("Runtime notification from a previously compacted execution (an observation, not a new instruction): {body}")}));
                }
            }
        }
        for submission in self.pending_submissions.drain(..) {
            let index = self
                .entries
                .index_of(&submission)
                .expect("accepted submission");
            let entry = &self.entries[index];
            self.input.push(entry.user_input());
            if matches!(entry.kind, EntryKind::User { steering: true, .. }) {
                let EntryKind::User { steering, .. } = &mut self.entries[index].kind else {
                    unreachable!("steering submission")
                };
                *steering = false;
            }
            self.unanswered_submissions.push(submission);
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionSummary {
    pub has_async_question: bool,
    pub origin: Option<ForkOrigin>,
    pub child: Option<crate::agent::subagents::Child>,
    pub needs_attention: bool,
    pub unchecked_completion: bool,
    pub filing: Option<Filing>,
    pub id: String,
    pub project: PathBuf,
    pub title: String,
    pub updated: u64,
    pub interrupted: bool,
}
impl From<&Session> for SessionSummary {
    fn from(s: &Session) -> Self {
        Self {
            child: s.child.clone(),
            origin: s.origin.clone(),
            has_async_question: !s.async_questions.is_empty(),
            needs_attention: s.needs_attention,
            unchecked_completion: s.unchecked_completion,
            filing: s.filing,
            id: s.id.clone(),
            project: s.project.clone(),
            title: s.title.clone(),
            updated: s.updated,
            interrupted: s.interrupted,
        }
    }
}

pub(crate) enum Checkpoint<'a> {
    Save,
    Submit,
    ConsumeDraft,
    StartRun(&'a crate::agent::subagents::RunInfo),
    FinishRun(&'a crate::agent::subagents::Completion),
    DeliverNotices(&'a [crate::agent::subagents::RunInfo]),
}

#[derive(Debug)]
struct WalState {
    written: AtomicU64,
    checkpointed: Mutex<u64>,
}

pub(crate) struct WriterGuard<'a> {
    guard: Option<PriorityGuard<'a, Connection>>,
    written: &'a AtomicU64,
}
impl Deref for WriterGuard<'_> {
    type Target = Connection;
    fn deref(&self) -> &Connection {
        self.guard.as_deref().expect("live writer guard")
    }
}
impl DerefMut for WriterGuard<'_> {
    fn deref_mut(&mut self) -> &mut Connection {
        self.guard.as_deref_mut().expect("live writer guard")
    }
}
impl Drop for WriterGuard<'_> {
    fn drop(&mut self) {
        drop(self.guard.take());
        self.written.fetch_add(1, Ordering::Release);
    }
}

#[derive(Clone, Debug)]
pub struct Store {
    root: PathBuf,
    pub(crate) db: Arc<PriorityMutex<Connection>>,
    wal: Arc<WalState>,
    activity_changes: tokio::sync::watch::Sender<()>,
    _lock: Arc<nix::fcntl::Flock<File>>,
}
impl Store {
    pub fn open(root: PathBuf) -> Result<Self> {
        Self::open_at(root, chrono::Utc::now())
    }

    fn open_at(root: PathBuf, at: chrono::DateTime<chrono::Utc>) -> Result<Self> {
        fs::create_dir_all(&root).context("Create Radar storage")?;
        fs::set_permissions(&root, fs::Permissions::from_mode(0o700))?;
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .open(root.join("instance.lock"))?;
        let lock = nix::fcntl::Flock::lock(file, nix::fcntl::FlockArg::LockExclusiveNonblock)
            .map_err(|(_, error)| anyhow::anyhow!("Another Radar instance is using {} ({error}). Close it before starting another instance.", root.display()))?;
        crate::chat_attachment::AttachedFile::initialize(&root.join("attachments"))
            .context("Initialize the attachment store")?;
        let path = root.join("sessions.sqlite3");
        let db = Connection::open(&path)?;
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600))?;
        db.execute_batch("PRAGMA busy_timeout=5000; PRAGMA journal_mode=WAL; PRAGMA synchronous=NORMAL; PRAGMA wal_autocheckpoint=0; PRAGMA journal_size_limit=67108864; PRAGMA foreign_keys=ON;
            CREATE TABLE IF NOT EXISTS project_notes (project BLOB PRIMARY KEY NOT NULL, note TEXT NOT NULL);
            CREATE TABLE IF NOT EXISTS new_session_draft (singleton INTEGER PRIMARY KEY CHECK(singleton=1), data TEXT NOT NULL);
            CREATE TABLE IF NOT EXISTS sessions (id TEXT PRIMARY KEY, updated INTEGER NOT NULL, summary TEXT NOT NULL, metadata TEXT NOT NULL);
            CREATE TABLE IF NOT EXISTS browser_policy (session TEXT PRIMARY KEY REFERENCES sessions(id) ON DELETE CASCADE, isolated INTEGER NOT NULL, user_control INTEGER NOT NULL);
            CREATE INDEX IF NOT EXISTS session_order ON sessions(updated DESC, id);
            CREATE TABLE IF NOT EXISTS entries (session TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE, position INTEGER NOT NULL, data TEXT NOT NULL, PRIMARY KEY(session,position));
            CREATE TABLE IF NOT EXISTS entry_chunks (session TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE, position INTEGER NOT NULL, end_position INTEGER NOT NULL, data BLOB NOT NULL, PRIMARY KEY(session,position));
            CREATE TABLE IF NOT EXISTS response_results (session TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE, position INTEGER NOT NULL, data TEXT NOT NULL, PRIMARY KEY(session,position));
            CREATE TABLE IF NOT EXISTS subagent_runs (id TEXT PRIMARY KEY, parent TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE, session TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE, request TEXT NOT NULL, metadata TEXT NOT NULL, result TEXT, error TEXT, UNIQUE(parent,request));
            CREATE INDEX IF NOT EXISTS subagent_parent ON subagent_runs(parent);
            CREATE TABLE IF NOT EXISTS fork_media (session TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE, owner TEXT NOT NULL, PRIMARY KEY(session,owner));
            CREATE INDEX IF NOT EXISTS fork_media_owner ON fork_media(owner);
            CREATE TABLE IF NOT EXISTS fork_changes (session TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE, history TEXT NOT NULL, position INTEGER NOT NULL, PRIMARY KEY(session,history,position)) WITHOUT ROWID;
            CREATE TABLE IF NOT EXISTS fork_points (session TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE, position INTEGER NOT NULL, state TEXT NOT NULL, entries TEXT NOT NULL, input TEXT NOT NULL, PRIMARY KEY(session,position));
            CREATE TABLE IF NOT EXISTS context (session TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE, position INTEGER NOT NULL, data TEXT NOT NULL, PRIMARY KEY(session,position));")?;
        activity::initialize(&db, at)?;
        use crate::agent::subagents::{ORDINAL, PENDING, UNACKNOWLEDGED};
        db.execute_batch(&format!("
            CREATE INDEX IF NOT EXISTS subagent_child_assignment ON subagent_runs(session, {ORDINAL} DESC);
            CREATE INDEX IF NOT EXISTS subagent_pending ON subagent_runs(session) WHERE {PENDING};
            CREATE INDEX IF NOT EXISTS subagent_attention ON subagent_runs(session, {ORDINAL}) WHERE {UNACKNOWLEDGED};
        "))?;
        Ok(Self {
            root,
            db: Arc::new(PriorityMutex::new(db)),
            wal: Arc::new(WalState {
                written: AtomicU64::new(1),
                checkpointed: Mutex::new(0),
            }),
            activity_changes: tokio::sync::watch::channel(()).0,
            _lock: Arc::new(lock),
        })
    }
    pub fn from_env() -> Result<Self> {
        let xdg = std::env::var_os("XDG_CONFIG_HOME");
        let home = std::env::var_os("HOME");
        Self::open(
            crate::config_dir(
                xdg.as_deref().map(Path::new),
                home.as_deref().map(Path::new),
            )
            .context("Set HOME or an absolute XDG_CONFIG_HOME")?,
        )
    }
    pub fn root(&self) -> &Path {
        &self.root
    }
    pub(crate) fn load_catalog(&self) -> Result<Catalog> {
        let mut catalog: Catalog = self.read_optional("settings.json")?.unwrap_or_default();
        catalog.settings.refresh_models();
        catalog.settings.validate()?;
        Ok(catalog)
    }
    pub fn load(&self) -> Result<(Catalog, Vec<SessionSummary>, Vec<String>)> {
        let catalog = self.load_catalog()?;
        let db = self.db.foreground();
        let mut query = db.prepare("SELECT id,summary FROM sessions ORDER BY updated DESC,id")?;
        let rows = query.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
        let mut summaries = vec![];
        let mut warnings = vec![];
        for row in rows {
            let (id, json) = row?;
            let parsed = (|| {
                let summary: SessionSummary = serde_json::from_str(&json)?;
                Uuid::parse_str(&id)?;
                if summary.id != id {
                    bail!("Session identity mismatch");
                }
                Ok::<_, anyhow::Error>(summary)
            })();
            match parsed {Ok(summary)=>summaries.push(summary),Err(error)=>warnings.push(format!("Could not load session {id}: {error:#}. Database row preserved; restore it from a backup or repair it before retrying."))}
        }
        Ok((catalog, summaries, warnings))
    }
    pub(crate) fn read_connection(&self) -> Result<Connection> {
        Self::open_reader(&self.root)
    }
    fn open_reader(root: &Path) -> Result<Connection> {
        let conn = Connection::open_with_flags(
            root.join("sessions.sqlite3"),
            OpenFlags::SQLITE_OPEN_READ_ONLY,
        )?;
        conn.busy_timeout(std::time::Duration::from_secs(5))?;
        Ok(conn)
    }
    pub(crate) fn contains_session(&self, id: &str) -> Result<bool> {
        crate::send_trace::phase("session existence query");
        Ok(self.read_connection()?.query_row(
            "SELECT EXISTS(SELECT 1 FROM sessions WHERE id=?1)",
            [id],
            |row| row.get(0),
        )?)
    }
    pub fn load_session(&self, id: &str) -> Result<Session> {
        self.load_with_histories(id, None)
    }
    pub(crate) fn load_with_histories(
        &self,
        id: &str,
        cached: Option<Histories>,
    ) -> Result<Session> {
        #[derive(Deserialize)]
        struct QuestionIds {
            #[serde(default)]
            async_question_ids: Vec<String>,
        }
        let mut reader = self.read_connection()?;
        let db = reader.transaction()?;
        let metadata: String = db
            .query_row("SELECT metadata FROM sessions WHERE id=?1", [id], |r| {
                r.get(0)
            })
            .optional()?
            .context("Session no longer exists")?;
        let mut session: Session = serde_json::from_str(&metadata).with_context(|| {
            format!("Cannot read stored session {id}; its database record is unchanged")
        })?;
        if session.id != id {
            bail!("Session metadata identity mismatch; database preserved");
        }
        if session.usage.input == 0 {
            session.usage.reset_context();
        }
        if let Some(progress) = &mut session.in_progress_response {
            progress.inline_results = !progress.results.is_empty();
            if !progress.inline_results {
                let mut query =
                    db.prepare("SELECT position,data FROM response_results WHERE session=?1")?;
                let mut rows = query.query([id])?;
                while let Some(row) = rows.next()? {
                    progress.results.insert(
                        row.get(0)?,
                        serde_json::from_str(row.get_ref(1)?.as_str()?)?,
                    );
                }
            }
        }
        (session.entries, session.input) = match cached {
            Some(histories) => histories,
            None => (
                read_history(&db, "entries", id)?,
                read_history(&db, "context", id)?,
            ),
        };
        let async_question_ids = if metadata.contains("\"async_question_ids\"") {
            serde_json::from_str::<QuestionIds>(&metadata)?.async_question_ids
        } else {
            Vec::new()
        };
        for request in async_question_ids {
            let entry = session
                .entries
                .by_id(&request)
                .context("Missing async questionnaire tool entry")?;
            let EntryKind::Tool {
                name,
                input,
                complete: true,
                failed: false,
                ..
            } = &entry.kind
            else {
                bail!("Invalid async questionnaire tool entry: {request}")
            };
            anyhow::ensure!(
                name == "ask_user_async",
                "Unexpected tool for async questionnaire: {request}"
            );
            session.async_questions.push(crate::questionnaire::Pending {
                id: request,
                request: Arc::new(crate::questionnaire::Request::parse(input)?),
            });
        }
        forks::load(&db, &self.root, &mut session)?;
        db.commit()?;
        Ok(session)
    }
    pub fn read_optional<T: serde::de::DeserializeOwned>(&self, name: &str) -> Result<Option<T>> {
        match fs::read(self.root.join(name)) {
            Ok(bytes) => Ok(Some(serde_json::from_slice(&bytes).with_context(|| {
                format!("Invalid {name}; repair or move the file before restarting")
            })?)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e.into()),
        }
    }
    pub fn save_catalog(&self, catalog: &Catalog) -> Result<()> {
        catalog.settings.validate()?;
        self.write("settings.json", catalog)
    }
    pub fn load_project_note(&self, project: &Path) -> Result<String> {
        let db = self.read_connection()?;
        let note = db
            .query_row(
                "SELECT note FROM project_notes WHERE project=?1",
                [project.as_os_str().as_bytes()],
                |row| row.get(0),
            )
            .optional()?;
        Ok(note.unwrap_or_default())
    }

    pub(crate) fn writer(&self, priority: Priority) -> WriterGuard<'_> {
        WriterGuard {
            guard: Some(self.db.lock(priority)),
            written: &self.wal.written,
        }
    }

    pub fn save_project_note(&self, project: &Path, note: &str) -> Result<()> {
        let db = self.writer(Priority::Background);
        let key = project.as_os_str().as_bytes();
        if note.is_empty() {
            db.execute("DELETE FROM project_notes WHERE project=?1", [key])?;
        } else {
            db.execute(
                "INSERT INTO project_notes VALUES (?1,?2) ON CONFLICT(project) DO UPDATE SET note=excluded.note",
                params![key, note],
            )?;
        }
        Ok(())
    }

    pub fn load_new_draft(&self) -> Result<NewSessionDraft> {
        let db = self.read_connection()?;
        let json: Option<String> = db
            .query_row(
                "SELECT data FROM new_session_draft WHERE singleton=1",
                [],
                |row| row.get(0),
            )
            .optional()?;
        match json {
            Some(json) => serde_json::from_str(&json)
                .context("Cannot read the stored new-session draft; the draft is unchanged"),
            None => Ok(NewSessionDraft::default()),
        }
    }
    pub fn save_new_draft(&self, draft: &NewSessionDraft) -> Result<()> {
        self.save_new_draft_with_priority(draft, Priority::Foreground)
    }
    pub fn save_new_draft_background(&self, draft: &NewSessionDraft) -> Result<()> {
        self.save_new_draft_with_priority(draft, Priority::Background)
    }
    fn save_new_draft_with_priority(
        &self,
        draft: &NewSessionDraft,
        priority: Priority,
    ) -> Result<()> {
        let json = serde_json::to_string(draft)?;
        self.writer(priority).execute(
            "INSERT INTO new_session_draft VALUES (1,?1) ON CONFLICT(singleton) DO UPDATE SET data=excluded.data",
            [json],
        )?;
        Ok(())
    }
    pub fn checkpoint_wal(&self) -> Result<()> {
        let mut checkpointed = self.wal.checkpointed.lock().expect("wal checkpoint lock");
        let target = self.wal.written.load(Ordering::Acquire);
        if *checkpointed == target {
            return Ok(());
        }
        let wal = self.root.join("sessions.sqlite3-wal");
        match fs::metadata(&wal) {
            Ok(metadata) if metadata.len() == 0 => {
                *checkpointed = target;
                return Ok(());
            }
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                *checkpointed = target;
                return Ok(());
            }
            Err(error) => return Err(error.into()),
        }
        let conn = Connection::open_with_flags(
            self.root.join("sessions.sqlite3"),
            OpenFlags::SQLITE_OPEN_READ_WRITE,
        )?;
        conn.execute_batch(
            "PRAGMA busy_timeout=5000; PRAGMA synchronous=NORMAL; PRAGMA wal_autocheckpoint=0; PRAGMA journal_size_limit=67108864;",
        )?;
        let (busy, log, done): (i64, i64, i64) =
            conn.query_row("PRAGMA wal_checkpoint(PASSIVE)", [], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?))
            })?;
        if busy == 0 && done >= log {
            *checkpointed = target;
        }
        Ok(())
    }
    pub fn commit_new_session(&self, session: &Session) -> Result<()> {
        self.save_session_transaction(
            None,
            session,
            Checkpoint::ConsumeDraft,
            &[],
            Priority::Foreground,
        )
    }
    pub fn save_session(&self, session: &Session) -> Result<()> {
        self.save_changes(None, session)
    }
    pub fn save_changes(&self, before: Option<&Session>, session: &Session) -> Result<()> {
        self.save_session_transaction(before, session, Checkpoint::Save, &[], Priority::Foreground)
    }
    pub(crate) fn save_session_transaction(
        &self,
        before: Option<&Session>,
        session: &Session,
        checkpoint: Checkpoint<'_>,
        samples: &[activity::Sample],
        priority: Priority,
    ) -> Result<()> {
        Uuid::parse_str(&session.id)?;
        let summary_json = serde_json::to_string(&SessionSummary::from(session))?;
        let metadata_json = serde_json::to_string(session)?;
        let previous = before.map(|s| &s.entries);
        let entries = prepare_history(
            previous.filter(|old| old.len() <= session.entries.len()),
            &session.entries,
        )?;
        let context = prepare_history(before.map(|s| &s.input), &session.input)?;
        let results = prepare_results(before, session)?;
        let forks = forks::prepare(self, before, session, &entries, &context)?;
        let start_run = match checkpoint {
            Checkpoint::StartRun(run) => Some((run, serde_json::to_string(run)?)),
            _ => None,
        };
        let finish_run = match checkpoint {
            Checkpoint::FinishRun(completion) => {
                Some((completion, serde_json::to_string(&completion.run)?))
            }
            _ => None,
        };
        let delivered_runs: Vec<(&str, String)> = match checkpoint {
            Checkpoint::DeliverNotices(runs) => runs
                .iter()
                .map(|run| Ok((run.run_id.as_str(), serde_json::to_string(run)?)))
                .collect::<Result<_>>()?,
            _ => Vec::new(),
        };
        crate::send_trace::phase("database mutex");
        let mut db = self.writer(priority);
        crate::send_trace::phase("SQLite transaction body");
        let tx = db.transaction()?;
        tx.execute("INSERT INTO sessions VALUES (?1,?2,?3,?4) ON CONFLICT(id) DO UPDATE SET updated=excluded.updated,summary=excluded.summary,metadata=excluded.metadata",
            params![session.id,session.updated as i64,summary_json,metadata_json])?;
        chunks::write(&tx, session, previous.map_or(0, History::len), entries)?;
        write_prepared_history(&tx, "context", &session.id, &context)?;
        write_prepared_history(&tx, "response_results", &session.id, &results)?;
        forks::write(&tx, &session.id, &forks)?;
        if let Some((run, metadata)) = &start_run {
            tx.execute("INSERT INTO subagent_runs (id,parent,session,request,metadata) VALUES (?1,?2,?3,?4,?5)", params![run.run_id,run.parent_id,run.session_id,run.request_id,metadata])?;
        }
        if let Some((completion, metadata)) = finish_run {
            tx.execute(
                "UPDATE subagent_runs SET metadata=?2,result=?3,error=?4 WHERE id=?1",
                params![
                    completion.run.run_id,
                    metadata,
                    completion.text,
                    completion.error
                ],
            )?;
        }
        let submitted = matches!(checkpoint, Checkpoint::Submit | Checkpoint::ConsumeDraft);
        if submitted || !samples.is_empty() {
            activity::write(self, &tx, session, submitted, samples)?;
        }
        if !delivered_runs.is_empty() {
            let mut update =
                tx.prepare_cached("UPDATE subagent_runs SET metadata=?2 WHERE id=?1")?;
            for (run_id, metadata) in &delivered_runs {
                update.execute(params![run_id, metadata])?;
            }
        }
        if matches!(checkpoint, Checkpoint::ConsumeDraft) {
            tx.execute("DELETE FROM new_session_draft", [])?;
        }
        crate::send_trace::phase("SQLite commit");
        tx.commit()?;
        crate::send_trace::phase("after commit");
        if submitted || !samples.is_empty() {
            self.activity_changes.send_replace(());
        }
        Ok(())
    }
    pub(crate) fn delete_sessions(
        &self,
        ids: &std::collections::HashSet<String>,
        deleted_project: Option<&Path>,
    ) -> Result<Vec<String>> {
        let mut db = self.writer(Priority::Foreground);
        let tx = db.transaction()?;
        let mut candidates = ids.clone();
        for id in ids {
            let mut stmt = tx.prepare_cached("SELECT owner FROM fork_media WHERE session=?1")?;
            for row in stmt.query_map([id], |r| r.get::<_, String>(0))? {
                candidates.insert(row?);
            }
            tx.execute("DELETE FROM sessions WHERE id=?1", [id])?;
            tx.execute(
                "UPDATE activity_tool SET outcome='stopped', finished=?2 WHERE session=?1 AND outcome='running'",
                params![id, chrono::Utc::now().timestamp_millis()],
            )?;
        }
        if let Some(path) = deleted_project {
            tx.execute(
                "DELETE FROM project_notes WHERE project=?1",
                [path.as_os_str().as_bytes()],
            )?;
        }
        let mut unused = Vec::new();
        for owner in candidates {
            Uuid::parse_str(&owner)?;
            if !tx.query_row("SELECT EXISTS(SELECT 1 FROM sessions WHERE id=?1 UNION ALL SELECT 1 FROM fork_media WHERE owner=?1)", [&owner], |r| r.get::<_,bool>(0))? {
                unused.push(owner);
            }
        }
        tx.commit()?;
        self.activity_changes.send_replace(());
        Ok(unused)
    }
    pub fn api_key(&self) -> Result<Option<String>> {
        self.read_optional::<String>("image-api-key.json")
            .map(|v| v.filter(|s| !s.is_empty()))
    }
    pub fn validate_api_key(key: &str) -> Result<&str, &'static str> {
        let key = key.trim();
        if key.chars().any(char::is_whitespace) {
            return Err("Remove whitespace from the API key.");
        }
        Ok(key)
    }
    pub fn save_api_key(&self, key: &str) -> Result<()> {
        let key = Self::validate_api_key(key).map_err(anyhow::Error::msg)?;
        self.write("image-api-key.json", &key)
    }
    pub fn write(&self, name: &str, value: &impl Serialize) -> Result<()> {
        atomic_write(&self.root.join(name), &serde_json::to_vec(value)?)
    }
}
fn read_history<T: Record + serde::de::DeserializeOwned + Send>(
    db: &Connection,
    table: &str,
    id: &str,
) -> Result<History<T>> {
    const BATCH: usize = 4 * 1024 * 1024;
    const BYTES_PER_WORKER: usize = 256 * 1024;
    const MAX_ROWS: usize = 4096;
    enum Row {
        Json(String),
        Chunk { count: usize, data: Vec<u8> },
    }
    let mut query;
    let mut rows = match table {
        "entries" => {
            query = db.prepare(
                "SELECT position,end_position,data FROM entry_chunks WHERE session=?1
                 UNION ALL SELECT position,NULL,data FROM entries WHERE session=?1 AND position>=?2
                 ORDER BY position",
            )?;
            query.query(params![id, chunks::tail_start(db, id)?])?
        }
        "context" => {
            query = db.prepare(
                "SELECT position,NULL,data FROM context WHERE session=?1 ORDER BY position",
            )?;
            query.query([id])?
        }
        _ => unreachable!(),
    };
    let mut history = History::default();
    let mut batch = Vec::new();
    loop {
        let mut bytes = 0;
        let mut position = history.len();
        let mut at_end = false;
        while bytes < BATCH && batch.len() < MAX_ROWS {
            let Some(row) = rows.next()? else {
                at_end = true;
                break;
            };
            anyhow::ensure!(
                row.get::<_, usize>(0)? == position,
                "Invalid {table} position in session {id}; database preserved"
            );
            if let Some(end) = row.get::<_, Option<usize>>(1)? {
                anyhow::ensure!(end > position, "Invalid transcript chunk in session {id}");
                batch.push(Row::Chunk {
                    count: end - position,
                    data: row.get(2)?,
                });
                position = end;
                bytes += chunks::TARGET;
            } else {
                let json: String = row.get(2)?;
                bytes += json.len();
                batch.push(Row::Json(json));
                position += 1;
            }
        }
        let workers = if bytes > BYTES_PER_WORKER && batch.len() > 1 {
            std::thread::available_parallelism()
                .map_or(1, |n| n.get())
                .min(bytes.div_ceil(BYTES_PER_WORKER))
                .min(6)
        } else {
            1
        };
        let decode = |rows: &[Row]| -> Result<Vec<T>> {
            let mut values = Vec::with_capacity(rows.len());
            for row in rows {
                match row {
                    Row::Json(json) => values.push(serde_json::from_str(json)?),
                    Row::Chunk { count, data } => {
                        let raw = zstd::decode_all(data.as_slice())?;
                        let entries: Vec<T> = serde_json::from_str(std::str::from_utf8(&raw)?)?;
                        anyhow::ensure!(
                            entries.len() == *count,
                            "Invalid transcript chunk in session {id}"
                        );
                        values.extend(entries);
                    }
                }
            }
            Ok(values)
        };
        if workers > 1 {
            std::thread::scope(|scope| -> Result<()> {
                let (first, rest) = batch.split_at(batch.len().div_ceil(workers));
                let chunks = rest.chunks(first.len());
                let handles: Vec<_> = chunks
                    .clone()
                    .map(|chunk| {
                        std::thread::Builder::new().spawn_scoped(scope, move || decode(chunk))
                    })
                    .collect();
                history.extend(decode(first)?);
                for (chunk, handle) in chunks.zip(handles) {
                    let values = match handle {
                        Ok(worker) => worker.join().expect("history decoder"),
                        Err(_) => decode(chunk),
                    };
                    history.extend(values?);
                }
                Ok(())
            })?;
        } else {
            history.extend(decode(&batch)?);
        }
        if at_end {
            return Ok(history);
        }
        batch.clear();
    }
}

struct PreparedHistory {
    replace: bool,
    changes: Vec<(usize, Option<String>)>,
}

fn prepare_results(before: Option<&Session>, next: &Session) -> Result<PreparedHistory> {
    use im::ordmap::DiffItem;

    let empty = im::OrdMap::new();
    let previous = before.and_then(|s| s.in_progress_response.as_ref());
    let replace = before.is_none() || previous.is_some_and(|p| p.inline_results);
    let saved = previous.filter(|_| !replace).map_or(&empty, |p| &p.results);
    let current = next
        .in_progress_response
        .as_ref()
        .map_or(&empty, |p| &p.results);
    let mut changes = Vec::new();
    if !current.is_empty() {
        for change in saved.diff(current) {
            changes.push(match change {
                DiffItem::Add(&i, value)
                | DiffItem::Update {
                    new: (&i, value), ..
                } => (i, Some(serde_json::to_string(value)?)),
                DiffItem::Remove(&i, _) => (i, None),
            });
        }
    }
    Ok(PreparedHistory {
        replace: replace || (current.is_empty() && !saved.is_empty()),
        changes,
    })
}

fn prepare_history<T: Record + Serialize>(
    before: Option<&History<T>>,
    next: &History<T>,
) -> Result<PreparedHistory> {
    let empty = History::default();
    let mut changes = Vec::new();
    for (index, value) in before.unwrap_or(&empty).changes(next) {
        let json = value.map(serde_json::to_string).transpose()?;
        changes.push((index, json));
    }
    Ok(PreparedHistory {
        replace: before.is_none(),
        changes,
    })
}

fn write_prepared_history(
    db: &Connection,
    table: &str,
    id: &str,
    prepared: &PreparedHistory,
) -> Result<()> {
    if prepared.replace {
        db.execute(&format!("DELETE FROM {table} WHERE session=?1"), [id])?;
    }
    if prepared.changes.is_empty() {
        return Ok(());
    }
    let mut upsert = db.prepare_cached(&format!("INSERT INTO {table} VALUES (?1,?2,?3) ON CONFLICT(session,position) DO UPDATE SET data=excluded.data"))?;
    let mut delete = db.prepare_cached(&format!(
        "DELETE FROM {table} WHERE session=?1 AND position=?2"
    ))?;
    for (index, value) in &prepared.changes {
        if let Some(json) = value {
            upsert.execute(params![id, index, json])?;
        } else {
            delete.execute(params![id, index])?;
        }
    }
    Ok(())
}
#[derive(Debug)]
pub struct PublishedButNotSynced;
impl std::fmt::Display for PublishedButNotSynced {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("File was replaced, but syncing its directory failed")
    }
}
pub fn atomic_write(path: &Path, bytes: &[u8]) -> Result<()> {
    let parent = path.parent().context("Missing storage parent")?;
    let temporary = parent.join(format!(".{}.tmp", id()));
    let result = (|| {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&temporary)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        fs::rename(&temporary, path)?;
        File::open(parent)
            .and_then(|dir| dir.sync_all())
            .context(PublishedButNotSynced)?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(temporary);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn large_history_reopens_in_order_after_late_updates_and_appends() -> Result<()> {
        let root = tempfile::tempdir()?;
        let store = Store::open(root.path().into())?;
        let mut session = Session::new(root.path().into(), &Settings::default());
        for i in 1..=32 {
            session.entries.push(Entry::new(
                EntryKind::Notice,
                format!("row {i}: {}", "海".repeat(chunks::TARGET / 24 + i)),
            ));
        }
        session.input.extend((0..32).map(serde_json::Value::from));
        store.save_session(&session)?;
        drop(store);
        let store = Store::open(root.path().into())?;
        let loaded = store.load_session(&session.id)?;
        assert_eq!(loaded.entries, session.entries);
        assert_eq!(loaded.input, session.input);
        let mut next = loaded.clone();
        next.entries[0].text = "command finished".into();
        next.entries[1].text.push_str("\nlate output");
        next.entries[12].text = "interrupted".into();
        next.entries.last_mut().unwrap().text.push_str(" complete");
        next.entries
            .push(Entry::new(EntryKind::Notice, "continued"));
        store.save_changes(Some(&loaded), &next)?;
        drop(store);
        let store = Store::open(root.path().into())?;
        assert_eq!(store.load_session(&session.id)?.entries, next.entries);
        Ok(())
    }

    #[test]
    fn cold_load_sees_committed_history_while_store_writer_is_busy() {
        let root = tempfile::tempdir().unwrap();
        let store = Store::open(root.path().into()).unwrap();
        let mut session = Session::new(root.path().into(), &Settings::default());
        session.accept("committed".into());
        store.save_session(&session).unwrap();
        store.save_project_note(root.path(), "saved note").unwrap();
        store
            .save_new_draft(&NewSessionDraft {
                project: Some(root.path().into()),
                message: "saved draft".into(),
                ..Default::default()
            })
            .unwrap();

        std::thread::scope(|scope| {
            let mut db = store.db.foreground();
            let writer = db.transaction().unwrap();
            writer
                .execute("DELETE FROM entries WHERE session=?1", [&session.id])
                .unwrap();
            let (read, result) = std::sync::mpsc::channel();
            let (store, id, project) = (&store, &session.id, root.path());
            scope.spawn(move || {
                let snapshot = (|| -> Result<Session> {
                    assert!(store.contains_session(id)?);
                    assert_eq!(
                        crate::test_support::activity(store).totals.tokens.total(),
                        0
                    );
                    assert_eq!(store.load_project_note(project)?, "saved note");
                    assert_eq!(store.load_new_draft()?.message, "saved draft");
                    store.load_session(id)
                })();
                let _ = read.send(snapshot);
            });
            let snapshot = result.recv();
            writer.rollback().unwrap();
            drop(db);
            assert_eq!(
                snapshot
                    .expect("read before writer release")
                    .unwrap()
                    .entries[0]
                    .text,
                "committed"
            );
        });
    }

    #[test]
    fn wal_checkpoint_runs_without_writer_lock_and_retries_after_reader_pin() {
        let root = tempfile::tempdir().unwrap();
        let store = Store::open(root.path().into()).unwrap();
        let mut first = Session::new(root.path().into(), &Settings::default());
        first.accept("first".into());
        store.save_session(&first).unwrap();

        let main_db_contains = |id: &str| {
            let copy = tempfile::tempdir().unwrap();
            let path = copy.path().join("sessions.sqlite3");
            fs::copy(root.path().join("sessions.sqlite3"), &path).unwrap();
            Store::open(copy.path().into())
                .unwrap()
                .contains_session(id)
                .unwrap()
        };

        let autocheckpoint: i64 = store
            .db
            .foreground()
            .query_row("PRAGMA wal_autocheckpoint", [], |row| row.get(0))
            .unwrap();
        assert_eq!(autocheckpoint, 0);
        assert!(!main_db_contains(&first.id));

        std::thread::scope(|scope| {
            let mut db = store.db.foreground();
            let writer = db.transaction().unwrap();
            writer
                .execute("DELETE FROM entries WHERE session=?1", [&first.id])
                .unwrap();
            let (done, result) = std::sync::mpsc::channel();
            let store = &store;
            scope.spawn(move || {
                let _ = done.send(store.checkpoint_wal());
            });
            let checkpoint = result.recv();
            writer.rollback().unwrap();
            drop(db);
            checkpoint
                .expect("checkpoint before writer release")
                .unwrap();
        });
        assert!(main_db_contains(&first.id));

        let mut reader = store.read_connection().unwrap();
        let read_tx = reader.transaction().unwrap();
        let count: i64 = read_tx
            .query_row("SELECT count(*) FROM sessions", [], |row| row.get(0))
            .unwrap();
        assert_eq!(count, 1);

        let mut second = Session::new(root.path().into(), &Settings::default());
        second.accept("second".into());
        store.save_session(&second).unwrap();
        store.checkpoint_wal().unwrap();
        assert!(!main_db_contains(&second.id));

        read_tx.commit().unwrap();
        drop(reader);
        store.checkpoint_wal().unwrap();
        assert!(main_db_contains(&second.id));
    }

    #[test]
    fn image_submissions_and_steering_survive_reopen() {
        let dir = tempfile::tempdir().unwrap();
        let image = crate::media::MediaStore::new(dir.path().join("attachments"))
            .image(&crate::media::tests::png())
            .unwrap();
        let message = UserMessage {
            attachments: vec![crate::chat_attachment::ChatAttachment::Image(image)],
            ..Default::default()
        };
        assert!(!message.is_empty());
        let mut session = Session::new(dir.path().into(), &Settings::default());
        session.set_draft(message.clone());
        session.accept_submission_at(
            "image-only".into(),
            message.clone(),
            false,
            1_750_000_123,
            None,
        );
        assert!(session.draft.attachments.is_empty());
        session.accept_submission(
            "steering".into(),
            UserMessage {
                text: "Compare this image".into(),
                ..message.clone()
            },
            true,
        );
        let id = session.id.clone();
        {
            let store = Store::open(dir.path().join("state")).unwrap();
            store.save_session(&session).unwrap();
        }
        let store = Store::open(dir.path().join("state")).unwrap();
        let mut saved = store.load_session(&id).unwrap();
        assert_eq!(saved.pending_submissions, ["image-only", "steering"]);
        assert!(
            matches!(&saved.entries[0].kind, EntryKind::User { attachments, steering: false, sent_at: 1_750_000_123, .. } if attachments == &message.attachments)
        );
        assert!(matches!(
            saved.entries[1].kind,
            EntryKind::User { steering: true, .. }
        ));
        saved.consume_pending();
        assert!(saved.pending_submissions.is_empty());
        assert!(matches!(
            saved.entries[1].kind,
            EntryKind::User {
                steering: false,
                ..
            }
        ));
        store.save_changes(Some(&session), &saved).unwrap();
        let reloaded = store.load_session(&id).unwrap();
        assert!(reloaded.pending_submissions.is_empty());
        assert!(matches!(
            reloaded.entries[1].kind,
            EntryKind::User {
                steering: false,
                ..
            }
        ));
        assert_eq!(reloaded.input.len(), 2);
    }

    #[test]
    fn model_preferences_reject_unsupported_efforts_and_survive_reopen() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path().into()).unwrap();
        let mut catalog = Catalog::default();
        for (index, model) in MODELS.iter().enumerate() {
            let preferences = catalog.settings.models.get_mut(model.family).unwrap();
            preferences.effort = model.efforts.last().unwrap().to_string();
            preferences.fast = model.supports_fast && index % 2 == 0;
        }
        store.save_catalog(&catalog).unwrap();
        drop(store);
        let reopened = Store::open(dir.path().into())
            .unwrap()
            .load_catalog()
            .unwrap();
        assert_eq!(reopened.settings.models, catalog.settings.models);

        for model in MODELS {
            let mut settings = catalog.settings.clone();
            let unsupported = MODELS
                .iter()
                .flat_map(|other| other.efforts.iter().copied())
                .find(|effort| !model.efforts.contains(effort))
                .unwrap_or("unsupported");
            settings.models.get_mut(model.family).unwrap().effort = unsupported.into();
            assert!(settings.validate().is_err());
        }
    }

    #[test]
    fn shared_draft_survives_reopen_and_is_consumed_with_first_message() {
        let dir = tempfile::tempdir().unwrap();
        let draft = NewSessionDraft {
            project: Some(dir.path().join("second-project")),
            message: "First message λ\nWith another line".into(),
            ..Default::default()
        };
        {
            let store = Store::open(dir.path().into()).unwrap();
            store.save_new_draft(&draft).unwrap();
            assert!(store.load().unwrap().1.is_empty());
        }
        let store = Store::open(dir.path().into()).unwrap();
        assert_eq!(store.load_new_draft().unwrap(), draft);
        let mut session = Session::new(draft.project.clone().unwrap(), &Settings::default());
        session.accept_submission(
            "first-submission".into(),
            draft.message.clone().into(),
            false,
        );
        store.commit_new_session(&session).unwrap();
        drop(store);
        let store = Store::open(dir.path().into()).unwrap();
        assert_eq!(store.load_new_draft().unwrap(), NewSessionDraft::default());
        let saved = store.load_session(&session.id).unwrap();
        assert_eq!(saved.entries.len(), 1);
        assert_eq!(saved.entries[0].id, "first-submission");
        assert_eq!(saved.entries[0].text, draft.message);
    }

    #[test]
    fn late_notification_remains_valid_after_originating_call_is_compacted() {
        let mut session = Session::new(std::env::temp_dir(), &Settings::default());
        session.input =
            vec![serde_json::json!({"type":"compaction","encrypted_content":"opaque"})].into();
        session.pending_tool_outputs.push(serde_json::json!({"type":"custom_tool_call_output","call_id":"old-cell","output":"build finished"}));
        session.consume_pending();
        assert_eq!(session.input[1]["role"], "user");
        assert!(
            session.input[1]["content"]
                .as_str()
                .unwrap()
                .contains("build finished")
        );
        assert!(session.pending_tool_outputs.is_empty());
    }

    #[test]
    fn second_writer_is_rejected_until_the_first_store_closes() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path().into()).unwrap();
        assert!(Store::open(dir.path().into()).is_err());
        let clone = store.clone();
        drop(store);
        assert!(Store::open(dir.path().into()).is_err());
        drop(clone);
        assert!(Store::open(dir.path().into()).is_ok());
    }
}
