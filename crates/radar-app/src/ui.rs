mod account_limits;
mod activity_panel;
mod add_project;
pub(crate) mod audio;
mod browser;
mod capture;
mod changes;
mod chat_scrollbar;
mod composer;
pub(crate) mod copy;
pub(crate) mod dictation;
mod events;
pub(crate) mod find;
mod footer;
mod forks;
mod imports;
#[cfg(any(test, feature = "staged-capture"))]
mod marketing;
mod modals;
mod new_session;
mod notes;
mod panel_slide;
mod panels;
mod preview;
pub(crate) mod text_menu;
mod transcript;
use panels::RightPanel;
mod prompt_rail;
mod settings;
mod sidebar;
#[cfg(any(test, feature = "staged-capture"))]
mod smoke;
mod streaming;
mod theme_picker;
mod welcome;
mod worktrees;

use account_limits::{ResetCheck, ResetState};
use sidebar::{CollapsedList, CollapsedSection, SidebarRow};

use crate::activity::{self, Role as ActivityRole, Row as ActivityRow};
use crate::editor_history::{Direction, Draft as DraftKey, DraftHistories};
use crate::io_worker::Lane;
use crate::scrollbar::scroll;
use crate::session_wave::Status as SessionStatus;
use crate::theme::{self, card, footer_surface, panel, secondary};
use crate::transcript_viewport::Geometry as ChatViewport;
use crate::{
    chat_selection::{self, Position},
    chevron_icon::chevron_icon,
    ellipsized_text::ellipsized_text,
    icons::{Icon, tip as icon_tip},
    pointer_input::{Press, ProjectSource, dismiss_layer, pointer_input},
    spellcheck, tool_output,
};
use anyhow::Context as _;
use iced::Theme;
use iced::futures::SinkExt;
use iced::{
    Color, Element, Fill, Size, Subscription, Task, keyboard, mouse,
    widget::{
        self, column, container, markdown, mouse_area, opaque, row, scrollable, space, stack, text,
        text_editor, text_input, tooltip,
    },
    window,
};
use radar_core::CancellationToken;
use radar_core::{
    agent::{
        Activity, ConversationSnapshot, ConversationStatus, FilingAction, FilingOutcome, Harness,
        subagents::{ChildStatus, Profile, RunInfo, RunKey},
    },
    auth::{
        Login,
        limits::{AccountLimits, ResetCredit, ResetCredits, ResetOutcome},
    },
    code_mode::ToolStop,
    models::{MODELS, PERSISTENT, model},
    shell::CommandStatus,
    store::{
        Catalog, Entry, EntryKind, FilingKind, NewSessionDraft, PanelShortcut, Project, Session,
        SessionSummary, Settings, Store, UserMessage,
    },
    stream_trace::Trace,
};
use std::{
    collections::{HashMap, HashSet},
    ffi::OsString,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use crate::questionnaire;
#[cfg(test)]
use radar_core::store::Filing;
use unicode_segmentation::UnicodeSegmentation;

#[derive(Clone, PartialEq, Eq, Hash)]
enum TranscriptKey {
    ForkPoint,
    Compacting,
    Top,
    Entry {
        session: String,
        entry: String,
        role: ActivityRole,
    },
    Bottom,
}

#[derive(Default, PartialEq)]
struct Disclosures {
    prompts: HashSet<String>,
    galleries: HashSet<String>,
    groups: HashSet<String>,
    execution: HashSet<String>,
    expanded: HashSet<String>,
    raw_tool_inputs: HashSet<String>,
}

struct ChatPosition {
    row: ActivityRow,
    inside: f32,
    height: f32,
    message: Option<(String, crate::message_window::Heights)>,
}

struct PendingSettings {
    submitted: Settings,
    close_on_success: bool,
}

struct DraftSave {
    generation: u64,
    cancel: Arc<AtomicBool>,
}

struct Eviction {
    recheck: bool,
    cancel: Arc<AtomicBool>,
}

#[derive(Clone, Debug)]
pub enum SettingsSave {
    Saved,
    NotSaved(String),
    PublishedButNotSynced(String),
}

fn storage_error(message: &str, error: radar_core::Error) -> String {
    if let Some(hint) = error.downcast_ref::<radar_core::agent::RecoveryHint>() {
        eprintln!("{error:#}");
        return hint.to_string();
    }
    eprintln!("{message} {error:#}");
    message.to_owned()
}

type PendingLogin = Arc<tokio::sync::Mutex<Option<Login>>>;

const RAIL_WIDTH: f32 = 50.;
const RAIL_BUTTON_SIZE: f32 = 34.;
const RAIL_PADDING: f32 = 14.;
const DIVIDER_HIT_WIDTH: f32 = 5.;
const DIVIDER_LINE_WIDTH: f32 = 1.;
const DIVIDER_OVERLAP: f32 = (DIVIDER_HIT_WIDTH - DIVIDER_LINE_WIDTH) / 2.;
const RIGHT_PANEL_PADDING: f32 = 18.;
const TOOLBAR_BUTTON_HEIGHT: f32 = 26.;
const TOOLBAR_INSET: f32 = 6.;
const FOOTER_HEIGHT: f32 = 36.;
const FOOTER_MENU_TEXT_SIZE: f32 = 12.;
const FOOTER_MENU_ROW_HEIGHT: f32 = 30.;
const FOOTER_MENU_ROW_GAP: f32 = 2.;
const CHAT_VERTICAL_PADDING: f32 = 20.;
const ATTACHMENT_GAP: f32 = 10.;
const CHAT_FOLLOW_DISTANCE: f32 = 40.;
const CHAT_OVERSCAN: f32 = 120.;
const COMPOSER_LINE_HEIGHT_FACTOR: f32 = 1.3;
const COMPOSER_MIN_LINES: usize = 1;
const COMPOSER_MAX_LINES: usize = 10;
const NOTICE_DURATION: Duration = Duration::from_secs(8);
const ACTIVE_GIT_POLL_INTERVAL: Duration = Duration::from_secs(5);
const GIT_POLL_INTERVAL: Duration = Duration::from_secs(15);
const BACKGROUND_GIT_POLL_INTERVAL: Duration = Duration::from_secs(30);
const ACTIVITY_INTERVAL: Duration = Duration::from_millis(100);

struct Markdown {
    source: Arc<Entry>,
    content: markdown::Content,
    fences: crate::code_highlight::Fences,
    images: HashMap<String, (usize, usize)>,
    window: Option<crate::message_window::Window>,
    eager_heights: std::cell::RefCell<Vec<f32>>,
    draw_trace: Option<DrawTrace>,
}

struct DrawTrace {
    trace: Trace,
    row: usize,
    refreshed: std::cell::Cell<Option<Instant>>,
}

impl Markdown {
    fn sync_window(&mut self, font_size: f32, from: usize) {
        let size = if matches!(self.source.kind, EntryKind::Reasoning) {
            12.
        } else {
            font_size
        };
        self.fences.invalidate(from);
        crate::message_window::Window::sync(&mut self.window, self.content.items(), from, size);
    }

    fn refresh_images(&mut self) {
        self.images.clear();
        if !self.content.images().is_empty() {
            let items = self.content.items();
            let range = self.window.as_ref().map_or(0..items.len(), |w| w.visible());
            self.images = crate::markdown_images::urls(&items[range.clone()], range.start);
        }
    }
    fn view<'a>(
        &'a self,
        settings: markdown::Settings,
        viewer: &chat_selection::Viewer<'a>,
    ) -> Element<'a, Message> {
        let content = if let Some(window) = &self.window {
            window.view(self.content.items(), settings, viewer)
        } else {
            crate::transcript_viewport::observe_layout(
                markdown::view_with(self.content.items(), settings, viewer),
                move |layout, _| {
                    let mut heights = self.eager_heights.borrow_mut();
                    heights.clear();
                    heights.extend(
                        layout
                            .children()
                            .map(|child| child.bounds().height + settings.spacing.0),
                    );
                    None
                },
            )
        };
        let Some(draw) = &self.draw_trace else {
            return content;
        };
        crate::transcript_viewport::observe_draw(content, move || {
            if let Some(refreshed) = draw.refreshed.take() {
                let now = Instant::now();
                draw.trace.log(
                    now,
                    format_args!(
                        "row_draw row={} total={} since_refresh={:?}",
                        draw.row,
                        self.source.text.len(),
                        now - refreshed
                    ),
                );
            }
        })
    }
}

fn transcript_run_key(entry: &Entry) -> Option<RunKey<'_>> {
    if let Some(id) = activity::subagent_notice(entry) {
        Some(RunKey::Id(id))
    } else if matches!(&entry.kind, EntryKind::Tool { name, .. } if name == "spawn_subagent") {
        Some(RunKey::Request(&entry.id))
    } else {
        None
    }
}

pub struct App {
    harness: Option<Arc<Harness>>,
    catalog: Catalog,
    sessions: Vec<Arc<SessionSummary>>,
    current_session: Option<ConversationSnapshot>,
    playback: Option<streaming::Playback>,
    playback_wake: PlaybackWake,
    draft_session: Option<Session>,
    new_draft: NewSessionDraft,
    new_draft_dirty: bool,
    draft_save_serial: u64,
    saving_new_draft: Option<DraftSave>,
    saving_session_drafts: HashMap<String, DraftSave>,
    acknowledging_completion: HashSet<String>,
    checkpoint_pending: bool,
    transcript_migration: CancellationToken,
    activity_panel: activity_panel::State,
    transcript: crate::virtual_list::List<ActivityRow>,
    activity: activity::Projection,
    details: Disclosures,
    parked_details: HashMap<String, Disclosures>,
    session_list_focus: crate::session_list_focus::SessionListFocus,
    sidebar_index: sidebar::Index,
    sidebar_rows: Vec<SidebarRow>,
    child_statuses: HashMap<String, ChildStatus>,
    sidebar_list: crate::virtual_list::List,
    collapsed: [CollapsedList; 3],
    catalog_revision: u64,
    view_epoch: u64,
    chat_scroll: Option<(u64, ChatViewport)>,
    sidebar_epoch: u64,
    sidebar_keys: HashMap<String, usize>,
    next_sidebar_key: usize,
    io: crate::io_worker::Worker,
    evictions: HashMap<String, Eviction>,
    catalog_save_after_delete: Option<bool>,
    catalog_save_serial: Arc<std::sync::atomic::AtomicU64>,
    draft_retry_secs: u64,
    tasks: Vec<Task<Message>>,
    io_busy: bool,
    pending_selection: Option<Selection>,
    switching_session: bool,
    sending: HashMap<String, DraftKey>,
    send_after_import: Option<String>,
    closing: bool,
    close_requested: bool,
    submissions: HashMap<String, (UserMessage, String)>,
    active_turns: HashSet<String>,
    outputs: HashMap<String, tool_output::Output>,
    tool_previews: HashMap<String, (Arc<Entry>, String)>,
    historical_runs: HashMap<String, Option<RunInfo>>,
    historical_read_pending: bool,
    recent_previews: crate::recent_previews::RecentPreviews,
    image_view: crate::image_view::Viewer,
    markdown_images: crate::markdown_images::Cache,
    audio: audio::Player,
    equations: crate::equations::Cache,
    code_highlights: crate::code_highlight::Cache,
    transcript_copy: copy::Feedback,
    api_key_draft: String,
    api_key_configured: bool,
    forks: forks::Index,
    right_panel: Option<RightPanel>,
    preview: Option<preview::State>,
    preview_request: u64,
    panel_mount: u64,
    panel_motion: Option<panels::Motion>,
    project_motion: Option<new_session::Motion>,
    notes: notes::State,
    jump_after_select: Option<(String, String)>,
    context_menu: Option<ContextMenu>,
    stashed_open: bool,
    footer_menu_open: bool,
    selected: Option<String>,
    search: String,
    search_active: bool,
    find: Option<find::Find>,
    find_serial: u64,
    editor: text_editor::Content,
    dictation: Option<dictation::State>,
    histories: DraftHistories,
    spellcheck: spellcheck::State,
    file_completion: crate::file_completion::Completion,
    attachments: Vec<radar_core::chat_attachment::ChatAttachment>,
    attachment_epoch: u64,
    imports: imports::Imports,
    questionnaires: HashMap<String, questionnaire::Draft>,
    active_questionnaire: Option<String>,
    chat_selection: chat_selection::Shared,
    markdown: HashMap<String, Markdown>,
    prompt_windows: HashMap<String, crate::message_window::Prompt>,
    message_heights: HashMap<String, crate::message_window::Heights>,
    browser: browser::State,
    changes: changes::State,
    worktrees: worktrees::State,
    chat_positions: HashMap<String, ChatPosition>,
    settings_tab: SettingsTab,
    notice: Option<(String, std::time::Instant)>,
    settings: Settings,
    pending_settings: Option<PendingSettings>,
    context_limits: HashMap<&'static str, String>,
    threshold_text: String,
    show_settings_errors: bool,
    modal: Option<Modal>,
    modal_input: String,
    project_request: u64,
    add_project: add_project::Picker,
    error: Option<String>,
    account: Option<String>,
    account_generation: u64,
    account_limits: Option<Result<AccountLimits, String>>,
    show_usage_details: bool,
    resets: account_limits::Resets,
    login_cancel: Option<CancellationToken>,
    login_url: Option<String>,
    tick: u64,
    footer_widths: std::cell::RefCell<lru::LruCache<String, f32>>,
    window_width: f32,
    window_height: f32,
    drag: Option<(bool, f32, f32)>,
    auto_scroll: bool,
    hold_prompt_at_bottom: bool,
    collapsing_gallery: Option<(u64, ActivityRow)>,
    sidebar_follow_top: bool,
    sidebar_branches: HashMap<PathBuf, String>,
    git: HashMap<PathBuf, crate::git::Info>,
    git_pending: HashSet<PathBuf>,
    last_git_poll: tokio::time::Instant,
    git_counts: Arc<crate::git::LineCounts>,
    draft_dirty: bool,
    launch: crate::Launch,
    #[cfg(any(test, feature = "staged-capture"))]
    smoke_stage: usize,
    #[cfg(any(test, feature = "staged-capture"))]
    staged_questionnaire: Option<String>,
    #[cfg(any(test, feature = "staged-capture"))]
    screenshot_check: Option<crate::screenshot_check::Check>,
    smoke_passed: Arc<AtomicBool>,
    smoke_dir: Option<PathBuf>,
    window_id: Option<window::Id>,
    focus: WindowFocus,
    notifications: crate::notifications::Client,
    notification_selection: Option<String>,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SettingsTab {
    Account,
    Images,
    General,
    Models,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FooterControl {
    Model,
    Effort,
}
#[derive(Clone, Debug)]
enum ContextMenu {
    Themes(Option<usize>),
    Preview,
    ActivityFilters { projects: bool },
    At(MenuTarget, iced::Point),
    Panels(Option<usize>),
}
#[derive(Clone, Debug)]
enum MenuTarget {
    Text(Arc<text_menu::Target>),
    Spelling(spellcheck::Target, Option<Vec<String>>),
    Session(String),
    Project(PathBuf),
}
#[derive(Clone, Debug)]
enum Modal {
    NoteImage(PathBuf),
    Image(radar_core::media::Media),
    MarkdownImage(Arc<crate::markdown_images::Loaded>),
    AddProject,
    RenameProject(PathBuf),
    DeleteProject(PathBuf),
    Rename(String),
    Delete {
        session: Arc<SessionSummary>,
        error: Option<String>,
    },
    StopCommandsAndFile(String, FilingKind),
    Logout,
    UseReset(String),
    Quit,
    Link(String),
}
#[derive(Clone, Debug)]
pub enum Selection {
    Picker,
    Session(String),
    Draft(PathBuf, Option<ProjectSource>),
}
#[derive(Clone, Debug)]
pub enum ImageTarget {
    Saved(radar_core::media::Media),
    Markdown(String),
}

#[derive(Clone, Debug)]
pub enum Message {
    Preview(u64, preview::Action),
    PreviewAttachment(PathBuf, OsString),
    OpenExternalFile(PathBuf),
    Browser(browser::Action),
    Find(find::Action),
    FileCompletion(crate::file_completion::Message),
    Notification(crate::notifications::Message),
    Image(crate::image_view::Message),
    OpenImage(ImageTarget, Option<crate::image_transition::Source>),
    MarkdownImage(crate::markdown_images::Message),
    Audio(audio::Action),
    RequestEquation(String),
    CodeHighlight(crate::code_highlight::Event),
    CopyTranscript {
        entry_id: String,
        part: copy::Part,
        source: String,
    },
    ClearCopyFeedback(std::time::Instant),
    EquationRendered(crate::equations::Rendered),
    RetryMarkdownImage(String),
    ImageBackend(radar_core::image_tools::Backend),
    Spellcheck(spellcheck::Message),
    CheckSpelling(spellcheck::Revision, String),
    SpellingMenu(spellcheck::Target, iced::Point),
    CorrectSpelling(spellcheck::Target, usize),
    SpellcheckEnabled(bool),
    SpellcheckLanguage(String),
    ImageModel(String),
    ImageQuality(String),
    ResetImageModel,
    CancelSettings,
    ApiKey(String),
    SaveApiKey,
    RemoveApiKey,
    ApiKeySaved(Result<bool, String>),
    ApiKeyStatus(Result<bool, String>),
    Selected(Result<(Selection, Option<String>), String>),
    NewDraftSaved(u64, Result<(), String>),
    Sent(String, UserMessage, Result<(), String>),
    DraftSaved(String, u64, Result<(), String>),
    CompletionAcknowledged(String, Result<(), String>),
    Paste,
    AttachmentPaths(Vec<PathBuf>),
    AttachmentLoaded(Result<crate::attachments::Input, String>),
    AttachmentPublished(Result<(), String>),
    AttachmentSaveFailed(String, Option<crate::attachments::Input>),
    RemoveAttachment(usize, u64),
    Deleted(String, Result<(), String>),
    Edited(Result<(), String>),
    Tick,
    Changed,
    GitTick,
    SaveDraft,
    Activity(activity_panel::Action),
    Press(Press),
    SessionMenu(String, iced::Point),
    ProjectMenu(PathBuf, iced::Point),
    RenameProject(PathBuf),
    StashProject(PathBuf),
    DeleteProject(PathBuf),
    ProjectDeleted {
        path: PathBuf,
        library_deleted: bool,
        result: Result<(), String>,
    },
    ToggleStashed,
    CopySessionId(String),
    CloseMenu,
    Fork(String, String),
    ShowForks(Option<String>),
    ViewOriginal(String, String),
    ToggleFooterMenu,
    CloseFooterMenu,
    ToolOutput(String, tool_output::Event),
    CopySelection,
    TextMenu(text_menu::Target, iced::Point),
    TextAction(text_menu::Action),
    New,
    Select(String),
    FileSession(String, FilingAction),
    RunningCommandsAtFile(String, FilingKind),
    ToggleCollapsed(CollapsedSection),
    CollapsedScroll(CollapsedSection, u64, f32, f32),
    Create(PathBuf),
    PickedProject(PathBuf, ProjectSource),
    Search(String),
    ToggleSearch,
    Favorite(PathBuf),
    FocusComposer,
    Dictate(dictation::Target),
    FinishDictation,
    DiscardDictation,
    Dictated(String, Result<String, dictation::Failure>),
    Editor(text_editor::Action),
    ExpandPaste(text_editor::Position),
    EditorScroll(crate::growing_editor::ScrollTo),
    DeletePreviousWord,
    ComposerHistory(Direction),
    Questionnaire(String, questionnaire::Message),
    QuestionResolved(String, Result<(), String>),
    ComposerEnter(String),
    Send(String),
    ToggleSettings,
    ShowPanelMenu,
    TogglePanelPin(PanelShortcut),
    CloseRightPanel,
    AnimationFrame(std::time::Instant),
    ToggleAgents,
    Notes(notes::Action),
    Changes(changes::Action),
    Worktree(worktrees::Action),
    StopAgent(String),
    StopTool {
        session: String,
        entry: String,
    },
    ApplySettings,
    CatalogSaved(Result<(), String>),
    SettingsSaved(SettingsSave),
    SettingsTab(SettingsTab),
    Model(String),
    WelcomeModel(&'static str),
    ModelEffort(String, String),
    ModelFast(String, bool),
    ModelContext(&'static str, String),
    SubagentModel(Profile, radar_core::models::Model),
    SubagentEffort(Profile, String),
    SubagentFast(Profile, bool),
    SessionFast(bool),
    SessionSettingsEdited(Result<(), String>),
    NoticeDismiss,
    NoticeTick,
    SessionModel(String),
    SessionEffort(String),
    Threshold(String),
    ShowThemes,
    Ignore,
    PreviewTheme(Option<usize>),
    Theme(&'static str),
    Font(f32),
    ChatWidth(f32),
    Resume(bool),
    HideWorking(bool),
    AddProject,
    Browse,
    ProjectPicker(add_project::Action),
    Folder(u64, Option<PathBuf>),
    ProjectResolved(u64, Result<PathBuf, String>),
    ModalInput(String),
    Confirm,
    Dismiss,
    Rename(String),
    Delete(String),
    ToggleEntry(String),
    TogglePrompt(String),
    ToggleGallery(String),
    HistoricalRun(String, String, Result<Option<RunInfo>, String>),
    ToggleToolRaw(String),
    ToggleGroup(String),
    ToggleExecution(String),
    Scroll(u64, ChatViewport),
    ChatRail(u64, chat_scrollbar::Action),
    JumpToLatest,
    JumpToPrompt(String),
    RowSize(u64, ActivityRow, f32),
    RowGeometry(
        u64,
        ActivityRow,
        Arc<Entry>,
        f32,
        Option<crate::message_window::Geometry>,
    ),
    SidebarScroll(u64, f32, f32),
    SidebarSize(u64, usize, f32),
    Link(String),
    Copy(String),
    Login,
    LoginStarted(Result<(PendingLogin, String), String>),
    LoggedIn(Result<String, String>),
    LoggedOut(Result<(), String>),
    Account(Option<String>),
    AccountLimits(u64, Result<AccountLimits, String>),
    ResetCredits(u64, Result<ResetCredits, String>),
    UseReset(u64, String),
    ResetUsed(u64, Result<ResetOutcome, String>),
    CheckReset(u64),
    ResetCheckElapsed(u64),
    ToggleUsageDetails,
    CancelLogin,
    Logout,
    SidebarBranch(PathBuf, Option<String>),
    Git(PathBuf, Option<crate::git::Info>),
    External(Result<(), String>),
    Evicted(String, Result<(), String>),
    AgeTick,
    PruneActivity,
    WalCheckpointed(Result<(), String>),
    ErrorDismiss,
    ResizeStart(bool, iced::Point),
    Event(iced::Event),
    WindowOpened(window::Id),
    Screenshot(window::Screenshot),
    #[cfg(any(test, feature = "staged-capture"))]
    CheckScreenshot(window::Screenshot),
    #[cfg(any(test, feature = "staged-capture"))]
    SmokeOpenTool(String),
    #[cfg(any(test, feature = "staged-capture"))]
    Capture,
    Exit(Result<(), String>),
}

impl From<spellcheck::Request> for Message {
    fn from(request: spellcheck::Request) -> Self {
        match request {
            spellcheck::Request::Check(revision, text) => Self::CheckSpelling(revision, text),
            spellcheck::Request::Menu(target) => Self::Press(Press::SpellingMenu(target)),
            spellcheck::Request::Edit(field) => {
                Self::Press(Press::TextMenu(text_menu::Target::Editor(field)))
            }
        }
    }
}

impl App {
    fn preset(&self) -> &'static theme::Preset {
        if let Some(ContextMenu::Themes(Some(index))) = self.context_menu {
            return &theme::PRESETS[index];
        }
        theme::preset(&self.catalog.settings.theme)
    }

    pub fn theme(&self) -> Theme {
        self.preset().theme.clone()
    }

    pub fn new(launch: crate::Launch, smoke_passed: Arc<AtomicBool>) -> (Self, Task<Message>) {
        let smoke_dir = (!matches!(launch, crate::Launch::Normal))
            .then(|| std::env::temp_dir().join(format!("radar-smoke-{}", radar_core::store::id())));
        let loaded = (|| -> Result<_, String> {
            let store = if let Some(path) = &smoke_dir {
                Store::open(path.clone())
            } else {
                Store::from_env()
            }
            .map_err(|e| format!("{e:#}"))?;
            let (catalog, sessions, mut warnings) = store.load().map_err(|e| format!("{e:#}"))?;
            let draft = store.load_new_draft().map_err(|e| format!("{e:#}"))?;
            let harness = Harness::new(store, sessions).map_err(|e| format!("{e:#}"))?;
            warnings.extend_from_slice(&harness.startup_warnings);
            Ok::<_, String>((harness, catalog, draft, warnings))
        })();
        let (harness, catalog, new_draft, error) = match loaded {
            Ok((h, c, d, w)) => (Some(h), c, d, (!w.is_empty()).then(|| w.join("\n"))),
            Err(error) => (
                None,
                Catalog::default(),
                NewSessionDraft::default(),
                Some(format!(
                    "Cannot open Radar storage: {error}. Fix the indicated file/permissions and restart. Nothing has been reset."
                )),
            ),
        };
        let selected = if catalog.settings.resume_last {
            catalog.selected.clone()
        } else {
            None
        };
        let settings = catalog.settings.clone();
        let io = crate::io_worker::Worker::new(catalog.clone());
        let mut app = Self {
            harness,
            catalog,
            sessions: vec![],
            current_session: None,
            playback: None,
            playback_wake: PlaybackWake::default(),
            draft_session: None,
            new_draft,
            new_draft_dirty: false,
            draft_save_serial: 0,
            saving_new_draft: None,
            saving_session_drafts: HashMap::new(),
            acknowledging_completion: HashSet::new(),
            checkpoint_pending: false,
            transcript_migration: CancellationToken::new(),
            activity_panel: activity_panel::State::default(),
            transcript: crate::virtual_list::List::with_overscan(CHAT_OVERSCAN),
            activity: activity::Projection::default(),
            details: Default::default(),
            parked_details: Default::default(),
            session_list_focus: Default::default(),
            sidebar_index: sidebar::Index::default(),
            sidebar_rows: vec![],
            child_statuses: HashMap::new(),
            sidebar_list: crate::virtual_list::List::default(),
            collapsed: std::array::from_fn(|_| CollapsedList::new()),
            catalog_revision: u64::MAX,
            view_epoch: 0,
            chat_scroll: None,
            sidebar_epoch: 0,
            sidebar_keys: HashMap::new(),
            next_sidebar_key: sidebar::Section::ALL.len(),
            io,
            evictions: HashMap::new(),
            catalog_save_after_delete: None,
            catalog_save_serial: Arc::new(std::sync::atomic::AtomicU64::new(0)),
            draft_retry_secs: 1,
            tasks: vec![],
            io_busy: false,
            pending_selection: None,
            switching_session: false,
            sending: HashMap::new(),
            send_after_import: None,
            closing: false,
            close_requested: false,
            submissions: HashMap::new(),
            attachments: vec![],
            attachment_epoch: 0,
            imports: Default::default(),
            active_turns: HashSet::new(),
            outputs: HashMap::new(),
            tool_previews: Default::default(),
            historical_runs: HashMap::new(),
            historical_read_pending: false,
            recent_previews: Default::default(),
            image_view: Default::default(),
            markdown_images: Default::default(),
            audio: Default::default(),
            equations: Default::default(),
            code_highlights: Default::default(),
            transcript_copy: Default::default(),
            api_key_draft: String::new(),
            api_key_configured: false,
            forks: Default::default(),
            right_panel: None,
            preview: None,
            preview_request: 0,
            panel_mount: 0,
            panel_motion: None,
            project_motion: None,
            notes: notes::State::default(),
            jump_after_select: None,
            context_menu: None,
            stashed_open: false,
            footer_menu_open: false,
            selected,
            search: String::new(),
            search_active: false,
            find: None,
            find_serial: 0,
            editor: text_editor::Content::new(),
            dictation: None,
            histories: DraftHistories::default(),
            spellcheck: spellcheck::State::new(),
            file_completion: Default::default(),
            questionnaires: HashMap::new(),
            active_questionnaire: None,
            chat_selection: Default::default(),
            markdown: HashMap::new(),
            message_heights: HashMap::new(),
            prompt_windows: HashMap::new(),
            browser: Default::default(),
            pending_settings: None,
            changes: Default::default(),
            worktrees: Default::default(),
            chat_positions: HashMap::new(),
            settings_tab: SettingsTab::Account,
            notice: None,
            context_limits: settings::context_limits(&settings),
            threshold_text: settings.compact_percent.to_string(),
            show_settings_errors: false,
            settings,
            modal: None,
            modal_input: String::new(),
            project_request: 0,
            add_project: Default::default(),
            error,
            account: None,
            account_generation: 0,
            account_limits: None,
            show_usage_details: false,
            resets: Default::default(),
            login_cancel: None,
            login_url: None,
            tick: 0,
            footer_widths: std::cell::RefCell::new(lru::LruCache::new(32.try_into().unwrap())),
            window_width: 1200.,
            window_height: 800.,
            drag: None,
            auto_scroll: true,
            hold_prompt_at_bottom: false,
            collapsing_gallery: None,
            sidebar_follow_top: true,
            sidebar_branches: HashMap::new(),
            git: HashMap::new(),
            git_pending: HashSet::new(),
            last_git_poll: tokio::time::Instant::now(),
            git_counts: Arc::default(),
            draft_dirty: false,
            launch,
            #[cfg(any(test, feature = "staged-capture"))]
            smoke_stage: 0,
            #[cfg(any(test, feature = "staged-capture"))]
            staged_questionnaire: None,
            #[cfg(any(test, feature = "staged-capture"))]
            screenshot_check: None,
            smoke_passed,
            smoke_dir,
            window_id: None,
            focus: WindowFocus(Arc::new(tokio::sync::watch::Sender::new(false))),
            notifications: Default::default(),
            notification_selection: None,
        };
        if let Some(h) = &app.harness {
            let store = h.store.clone();
            let cancel = app.transcript_migration.clone();
            app.tasks.push(app.io.run_in([Lane::TranscriptMigration], move || {
                Message::External(store.migrate_transcripts(&cancel).map_err(|e| {
                    storage_error("Could not finish compressing transcripts. Sessions are preserved. Check disk space and restart Radar to resume.", e)
                }))
            }));
            let h = h.clone();
            app.tasks.push(app.io.run_in([Lane::ApiKey], move || {
                Message::ApiKeyStatus(
                    h.store
                        .api_key()
                        .map(|k| k.is_some())
                        .map_err(|e| format!("{e:#}")),
                )
            }));
        }
        app.refresh();
        let initial = app.selected.take();
        if let Some(id) = initial {
            app.select(Selection::Session(id));
        } else if app.catalog.settings.resume_last
            && let Some(path) = app.new_draft.project.clone()
        {
            app.select(Selection::Draft(path, None));
        }
        let task = if let Some(h) = &app.harness {
            let auth = h.auth.clone();
            Task::perform(async move { auth.status().await }, Message::Account)
        } else {
            Task::none()
        };
        let task = Task::batch(std::iter::once(task).chain(app.tasks.drain(..)));
        (app, task)
    }
    fn current(&self) -> Option<&Session> {
        self.current_session
            .as_deref()
            .or(self.draft_session.as_ref())
    }
    fn git_info(&self) -> Option<&crate::git::Info> {
        self.git.get(&self.current()?.project)
    }
    fn prune_deleted_views(&mut self) {
        let ids: HashSet<_> = self.sessions.iter().map(|s| &s.id).collect();
        self.sidebar_keys.retain(|id, _| ids.contains(id));
        self.chat_positions.retain(|id, _| ids.contains(id));
        self.parked_details.retain(|id, _| ids.contains(id));
        self.submissions.retain(|id, _| {
            ids.contains(id) || self.draft_session.as_ref().is_some_and(|s| s.id == *id)
        });
        self.histories
            .retain(|key| !matches!(key, DraftKey::Session(id) if !ids.contains(id)));
        let paths: HashSet<_> = self
            .sessions
            .iter()
            .map(|s| &s.project)
            .chain(self.catalog.projects.iter().map(|p| &p.path))
            .chain(self.new_draft.project.iter())
            .collect();
        self.sidebar_branches.retain(|p, _| paths.contains(p));
        self.git.retain(|p, _| paths.contains(p));
        self.git_pending.retain(|p| paths.contains(p));
    }
    fn refresh_git(&mut self) -> Task<Message> {
        let Some(session) = self.current() else {
            return Task::none();
        };
        let path = session.project.clone();
        if !self.git_pending.insert(path.clone()) {
            return Task::none();
        }
        self.last_git_poll = tokio::time::Instant::now();
        let counts = self.git_counts.clone();
        let detailed = self.right_panel == Some(RightPanel::Changes);
        Task::future(async move {
            let (info, files) = crate::git::capture(path.clone(), counts, detailed).await;
            if detailed {
                Message::Changes(changes::Action::Snapshot(path, info, files))
            } else {
                Message::Git(path, info)
            }
        })
    }
    fn running(&self) -> bool {
        self.current_session
            .as_ref()
            .is_some_and(|view| view.activity.is_running())
    }
    fn sync_questionnaires(&mut self) {
        if self.composer_dictation().is_some() {
            return;
        }
        let mut active: Option<String> = {
            #[cfg(any(test, feature = "staged-capture"))]
            {
                self.staged_questionnaire.clone()
            }
            #[cfg(not(any(test, feature = "staged-capture")))]
            {
                None
            }
        };
        self.questionnaires
            .retain(|id, draft| draft.owner.is_some() || Some(id) == active.as_ref());
        if active.is_none()
            && let Some(c) = &self.current_session
            && let Some(pending) = c.async_questions.first().cloned()
        {
            active = Some(pending.id.clone());
            self.questionnaires
                .entry(pending.id.clone())
                .or_insert_with(|| questionnaire::Draft::new(pending, Some(c.id.clone())));
        }
        if active != self.active_questionnaire {
            self.dismiss_text_menu();
            if let Some(previous) = self
                .active_questionnaire
                .as_ref()
                .and_then(|id| self.questionnaires.get_mut(id))
            {
                previous.separate_edits();
            }
            if let Some(id) = &active
                && !matches!(
                    self.right_panel,
                    Some(RightPanel::Settings | RightPanel::Notes)
                )
                && !self.search_active
                && self.find.is_none()
                && self.modal.is_none()
                && !self.footer_menu_open
                && self.worktrees.popup.is_none()
                && self.context_menu.is_none()
            {
                let id = id.clone();
                self.tasks.push(
                    self.questionnaires[&id]
                        .focus()
                        .map(move |m| Message::Questionnaire(id.clone(), m)),
                );
            }
            self.active_questionnaire = active;
            self.spellcheck.draft.clear();
        }
    }
    fn sync_notifications(&self) {
        if self.smoke_dir.is_none()
            && let Some(h) = &self.harness
        {
            self.notifications
                .sync(h, self.focus.get(), self.selected.as_deref());
        }
    }
    fn refresh_catalog(&mut self, h: &Harness) {
        let revision = h.catalog_revision();
        if self.catalog_revision == revision {
            return;
        }
        self.catalog_revision = revision;
        let child_statuses = h.child_statuses();
        let (mut sessions, active_turns) = h.session_list();
        sessions.sort_by(|a, b| b.updated.cmp(&a.updated).then_with(|| a.id.cmp(&b.id)));
        if child_statuses == self.child_statuses
            && active_turns == self.active_turns
            && sessions == self.sessions
        {
            return;
        }
        self.child_statuses = child_statuses;
        self.active_turns = active_turns;
        self.sessions = sessions;
        if !self.questionnaires.is_empty() {
            let owners: HashSet<_> = self
                .sessions
                .iter()
                .filter(|s| s.has_async_question)
                .map(|s| &s.id)
                .collect();
            self.questionnaires.retain(|_, draft| {
                draft
                    .owner
                    .as_ref()
                    .is_none_or(|owner| owners.contains(owner))
            });
        }
        self.forks = forks::Index::build(&self.sessions);
        self.prepare_sidebar();
    }

    fn refresh(&mut self) -> bool {
        self.sync_notifications();
        let Some(h) = self.harness.clone() else {
            return false;
        };
        self.refresh_catalog(&h);
        if self.switching_session {
            return false;
        }
        let Some(conversation) = self.selected.as_ref().and_then(|id| h.get(id)) else {
            self.playback = None;
            if self.current_session.take().is_some() {
                self.details = Default::default();
                self.equations.leave_session();
                self.audio.clear();
                self.transcript_copy = Default::default();
                self.sync_questionnaires();
                self.find = None;
                self.transcript = crate::virtual_list::List::with_overscan(CHAT_OVERSCAN);
                self.activity = activity::Projection::default();
                self.view_epoch = self.view_epoch.wrapping_add(1);
            }
            self.outputs.clear();
            self.historical_runs.clear();
            self.markdown.clear();
            self.prompt_windows.clear();
            self.message_heights.clear();
            self.chat_selection.borrow_mut().clear();
            self.prepare_visible();
            return false;
        };
        self.refresh_snapshot(conversation.view(), Instant::now())
    }

    fn refresh_snapshot(&mut self, mut snapshot: ConversationSnapshot, now: Instant) -> bool {
        let previous = self
            .current_session
            .as_ref()
            .filter(|s| s.id == snapshot.id);
        if self.playback.is_none() && previous.is_some_and(|s| s.revision == snapshot.revision) {
            return false;
        }
        let timing =
            Trace::for_session(&snapshot.id).map(|trace| (trace, snapshot.session.clone()));
        self.playback =
            streaming::Playback::advance(self.playback.take(), previous, &mut snapshot, now);
        if self.playback.is_some() {
            self.playback_wake.0.notify_one();
        }
        let mut refreshed = Vec::new();
        if let Some(previous) = previous {
            let old = &previous.entries;
            for (index, entry) in old.changes(&snapshot.entries) {
                self.chat_selection.borrow_mut().invalidate_entry(index);
                let Some(entry) = entry else {
                    continue;
                };
                if let Some((trace, raw)) = &timing
                    && matches!(entry.kind, EntryKind::Reply { .. })
                    && (index >= old.len() || old[index].text != entry.text)
                {
                    let total = entry.text.len();
                    let received = raw.entries[index].text.len();
                    trace.log(
                        now,
                        format_args!("refresh row={index} available={received} total={total}"),
                    );
                    refreshed.push((
                        entry.id.clone(),
                        DrawTrace {
                            trace: *trace,
                            row: index,
                            refreshed: std::cell::Cell::new(Some(now)),
                        },
                    ));
                }
                if index < old.len()
                    && matches!(entry.kind, EntryKind::User { .. })
                    && old[index].text != entry.text
                {
                    self.prompt_windows.remove(&entry.id);
                    self.message_heights.remove(&entry.id);
                }
                if let EntryKind::Tool { input, output, .. } = &entry.kind
                    && let Some(view) = self.outputs.get_mut(&entry.id)
                {
                    view.set(input, output);
                }
                if let Some(markdown) = self.markdown.get_mut(&entry.id) {
                    let was_eager = markdown.window.is_none();
                    let from = if let Some(suffix) = entry.text.strip_prefix(&markdown.source.text)
                    {
                        markdown.content.push_str(suffix)
                    } else {
                        markdown.content = markdown::Content::parse(&entry.text);
                        markdown.window = None;
                        markdown.eager_heights.get_mut().clear();
                        0
                    };
                    markdown.source = snapshot.entries.shared(index);
                    markdown.sync_window(self.catalog.settings.font_size, from);
                    if was_eager
                        && let Some(window) = &mut markdown.window
                        && let Some(pos) = self.transcript.position(ActivityRole::Entry.at(index))
                    {
                        window.restore(
                            markdown
                                .eager_heights
                                .take()
                                .into_iter()
                                .enumerate()
                                .collect(),
                            &self.transcript,
                            pos,
                            self.auto_scroll,
                        );
                    }
                    markdown.refresh_images();
                }
            }
        } else {
            self.equations.leave_session();
            self.audio.clear();
            self.transcript_copy = Default::default();
            self.hold_prompt_at_bottom = false;
            self.outputs.clear();
            self.historical_runs.clear();
            self.markdown.clear();
            self.prompt_windows.clear();
            self.message_heights.clear();
            self.chat_selection.borrow_mut().clear();
            self.view_epoch = self.view_epoch.wrapping_add(1);
            let viewport = self.transcript.viewport;
            self.transcript = crate::virtual_list::List::with_overscan(CHAT_OVERSCAN);
            self.transcript.viewport = viewport;
            self.activity = activity::Projection::default();
        }
        let bookmark = self.chat_positions.remove(&snapshot.id);
        self.current_session = Some(snapshot);
        self.sync_questionnaires();
        self.find_sync();
        self.acknowledge_focused_completion();
        self.append_transcript();
        if let Some(bookmark) = bookmark
            && let Some(pos) = self.transcript.position(bookmark.row)
        {
            self.transcript.measure(bookmark.row, bookmark.height);
            self.transcript.offset = self.transcript.prefix(pos) + bookmark.inside;
            if let Some((id, heights)) = bookmark.message {
                self.message_heights.insert(id, heights);
            }
            self.auto_scroll = false;
        } else if self.auto_scroll {
            self.transcript.end();
        }
        self.prepare_visible();
        for (id, draw) in refreshed {
            if let Some(markdown) = self.markdown.get_mut(&id) {
                markdown.draw_trace = Some(draw);
            }
        }
        true
    }
    fn edit_session_settings(&mut self, edit: impl FnOnce(&mut Session) + Send + 'static) {
        if self.io_busy || self.running() || self.active_questionnaire.is_some() {
            return;
        }
        if let Some(draft) = &mut self.draft_session {
            edit(draft);
        } else if let (Some(h), Some(id)) = (&self.harness, &self.selected) {
            let h = h.clone();
            let id = id.clone();
            self.io_busy = true;
            self.tasks
                .push(self.io.run_in([Lane::Family(h.family_id(&id))], move || {
                    Message::SessionSettingsEdited(
                        h.edit_session_settings(&id, edit)
                            .map_err(|e| format!("{e:#}")),
                    )
                }));
        }
    }
    fn save_catalog(&mut self) {
        if self.closing {
            return;
        }
        if let Some(deferred) = &mut self.catalog_save_after_delete {
            *deferred = true;
            return;
        }
        self.catalog.selected = self.selected.clone();
        if let Some(h) = &self.harness {
            let store = h.store.clone();
            let catalog = self.catalog.clone();
            let serial = self.catalog_save_serial.clone();
            let generation = serial.fetch_add(1, Ordering::AcqRel) + 1;
            self.tasks.push(self.io.run_catalog(move |writer| {
                if serial.load(Ordering::Acquire) != generation {
                    return Message::CatalogSaved(Ok(()));
                }
                Message::CatalogSaved(writer.save_state(&store, catalog).map_err(|e| {
                    format!(
                        "Could not save settings: {e:#}. Fix storage and retry before quitting."
                    )
                }))
            }));
        }
    }
    fn reset_settings_editor(&mut self, settings: Settings) {
        self.show_settings_errors = false;
        self.context_limits = settings::context_limits(&settings);
        self.threshold_text = settings.compact_percent.to_string();
        self.settings = settings;
    }
    fn remember_chat_position(&mut self) {
        if self.auto_scroll {
            return;
        }
        let pos = self.transcript.at(self.transcript.offset);
        if let Some(&row) = self.transcript.order.get(pos) {
            let session = self.current_session.as_ref().expect("mounted transcript");
            let message = match row.entry() {
                Some(i) => {
                    let id = &session.entries[i].id;
                    self.markdown
                        .get_mut(id)
                        .and_then(|md| md.window.as_mut())
                        .or_else(|| self.prompt_windows.get_mut(id).map(|p| &mut p.window))
                        .map(|window| (id.clone(), std::mem::take(&mut window.known)))
                }
                _ => None,
            };
            self.chat_positions.insert(
                session.id.clone(),
                ChatPosition {
                    row,
                    inside: self.transcript.offset - self.transcript.prefix(pos),
                    height: self.transcript.height(pos),
                    message,
                },
            );
        }
    }
    fn select(&mut self, selection: Selection) {
        self.select_with_fork(selection, None);
    }
    fn select_with_fork(&mut self, selection: Selection, fork_entry: Option<String>) {
        self.dismiss_text_menu();
        self.chat_selection.borrow_mut().clear();
        self.footer_menu_open = false;
        self.worktrees.popup = None;
        if (self.io_busy && (self.switching_session || !self.sending_message()))
            || (!matches!(selection, Selection::Session(_)) && self.sending_new())
        {
            if fork_entry.is_none() {
                self.pending_selection = Some(selection);
            }
            return;
        }
        if self.block_dictation_navigation() {
            self.jump_after_select = None;
            return;
        }
        if self.dictation.take().is_some() {
            self.notice = Some((
                "Dictation cancelled because the draft changed.".into(),
                std::time::Instant::now(),
            ));
        }
        self.pending_selection = None;
        self.find = None;
        self.file_completion.dismiss();
        let settings = self.catalog.settings.clone();
        let draft = self
            .selected
            .as_ref()
            .filter(|id| {
                !self.sending.contains_key(*id)
                    && (self.draft_dirty || self.saving_session_drafts.contains_key(*id))
            })
            .map(|id| (id.clone(), self.composer_draft()));
        let project = match &selection {
            Selection::Picker => None,
            Selection::Draft(path, _) => Some(path),
            Selection::Session(_) => self.new_draft.project.as_ref(),
        };
        let new_draft = (!self.sending_new()
            && (self.new_draft_dirty
                || self.saving_new_draft.is_some()
                || project != self.new_draft.project.as_ref()))
        .then(|| NewSessionDraft {
            project: project.cloned(),
            ..self.new_draft.clone()
        });
        if let Some(h) = &self.harness {
            let h = h.clone();
            self.io_busy = true;
            self.switching_session = true;
            let mut timer =
                std::env::var_os("RADAR_TRACE_SESSION_SWITCH").map(|_| std::time::Instant::now());
            let mut lanes = Vec::new();
            if new_draft.is_some() {
                if let Some(save) = &self.saving_new_draft {
                    save.cancel.store(true, Ordering::Release);
                }
                lanes.push(Lane::NewDraft);
            }
            if let Some((id, _)) = &draft {
                if let Some(save) = self.saving_session_drafts.get(id) {
                    save.cancel.store(true, Ordering::Release);
                }
                lanes.push(Lane::Family(h.family_id(id)));
            }
            if let Selection::Session(id) = &selection {
                if let Some(eviction) = self.evictions.get(id) {
                    eviction.cancel.store(true, Ordering::Release);
                }
                lanes.push(Lane::Family(h.family_id(id)));
            }
            self.tasks.push(self.io.run_in(lanes, move || {
                let mut mark = |phase: &str| {
                    if let Some(last) = &mut timer {
                        let now = std::time::Instant::now();
                        eprintln!("radar session switch: {phase}: {:?}", now - *last);
                        *last = now;
                    }
                };
                mark("storage queue");
                Message::Selected(
                    (|| {
                        if let Some((old, draft)) = draft {
                            h.edit(&old, |s| draft.save(s))?;
                        }
                        mark("outgoing draft");
                        let id = if let Selection::Session(id) = &selection {
                            if fork_entry.is_none() {
                                let _ = h.load(id)?;
                                mark("load");
                            }
                            Some(id.as_str())
                        } else {
                            None
                        };
                        if let Some(draft) = new_draft {
                            h.store.save_new_draft(&draft)?;
                        }
                        mark("shared draft");
                        if let (Some(source), Some(entry)) = (id, fork_entry) {
                            let fork = h.fork(source, &entry, &settings)?;
                            return Ok((Selection::Session(fork), None));
                        }
                        let replaced = match id {
                            Some(id) => h.reconcile_model(id, &settings)?,
                            None => None,
                        };
                        mark("model reconciliation");
                        let notice =
                            replaced.map(|m| format!("Model settings updated for {}.", m.name));
                        Ok::<_, radar_core::Error>((selection, notice))
                    })()
                    .map_err(|e| {
                        format!("Could not switch sessions: {e:#}. Fix storage and retry.")
                    }),
                )
            }));
        }
    }
    fn release_inactive_sessions(&mut self) {
        if let Some(h) = self.harness.clone() {
            for c in h.all() {
                self.release_idle_session(&h, &c);
            }
        }
    }
    fn release_idle_session(&mut self, h: &Arc<Harness>, c: &radar_core::agent::Conversation) {
        if self.selected.as_ref() == Some(&c.id)
            || !c.idle_body()
            || self.sending.contains_key(&c.id)
            || self.saving_session_drafts.contains_key(&c.id)
        {
            return;
        }
        if let Some(eviction) = self.evictions.get_mut(&c.id) {
            eviction.recheck = true;
            return;
        }
        let cancel = Arc::new(AtomicBool::new(false));
        self.evictions.insert(
            c.id.clone(),
            Eviction {
                recheck: false,
                cancel: cancel.clone(),
            },
        );
        let h = h.clone();
        let id = c.id.clone();
        self.tasks
            .push(self.io.run_in([Lane::Maintenance], move || {
                let result = h
                    .park_idle(&id, &cancel)
                    .map_err(|e| format!("Could not release inactive session: {e:#}"));
                Message::Evicted(id, result)
            }));
    }
    fn acknowledge_completion(&mut self, id: String) {
        if self.closing || !self.acknowledging_completion.insert(id.clone()) {
            return;
        }
        if let Some(h) = &self.harness {
            let h = h.clone();
            self.tasks.push(self.io.run_in([Lane::Family(h.family_id(&id))], move || {
                let result = h.edit_background(&id, |s| s.unchecked_completion = false).map_err(|e| {
                    storage_error("Could not mark this session as read. Check disk space and reopen the session.", e)
                });
                Message::CompletionAcknowledged(id, result)
            }));
        }
    }
    fn acknowledge_selected_completion(&mut self) {
        if let Some(session) = &self.current_session
            && session.unchecked_completion
        {
            self.acknowledge_completion(session.id.clone());
        }
    }
    fn acknowledge_focused_completion(&mut self) {
        if self.focus.get() {
            self.acknowledge_selected_completion();
        }
    }
    fn stop_agent(&mut self, id: String) {
        if let Some(h) = self.harness.clone() {
            self.tasks
                .push(self.io.run_in([Lane::Family(h.family_id(&id))], move || {
                    h.stop(&id);
                    Message::Changed
                }));
        }
    }
    fn acknowledge_selected_attention(&mut self) {
        if let (Some(h), Some(id)) = (&self.harness, &self.selected)
            && let Some(attention) = h.attention(id)
        {
            let h = h.clone();
            self.tasks.push(self.io.run_in([Lane::Family(h.family_id(id))], move || {
                Message::Edited(h.acknowledge_attention(attention).map_err(|e| {
                    storage_error("Could not clear the session alert. Check disk space and reopen the session.", e)
                }))
            }));
        }
    }
    fn fail(&mut self, result: Result<(), String>) {
        if let Err(error) = result {
            self.error = Some(error);
        }
    }
    pub fn update(&mut self, message: Message) -> Task<Message> {
        if matches!(
            message,
            Message::Tick
                | Message::Audio(audio::Action::Tick)
                | Message::AnimationFrame(_)
                | Message::Image(
                    crate::image_view::Message::Tick(_) | crate::image_view::Message::Frame(..)
                )
                | Message::Preview(_, preview::Action::GifFrame(_))
                | Message::Browser(browser::Action::Data(..))
        ) {
            return self.update_inner(message);
        }
        let apply_timer = (matches!(message, Message::Selected(_))
            && std::env::var_os("RADAR_TRACE_SESSION_SWITCH").is_some())
        .then(std::time::Instant::now);
        let geometry = (
            self.view_epoch,
            self.transcript.offset,
            self.transcript.viewport,
            self.transcript.total(),
        );
        let adding = matches!(self.modal, Some(Modal::AddProject));
        let answer_input = matches!(
            message,
            Message::Questionnaire(..)
                | Message::TextAction(_)
                | Message::CorrectSpelling(..)
                | Message::AttachmentLoaded(_)
                | Message::AttachmentPaths(_)
        );
        let dictating = self.dictation.is_some();
        let account_open = self.account_tab_open();
        let previous_theme = self.preset();
        let task = self.update_inner(message);
        if !account_open && self.account_tab_open() && self.resets.checking_since().is_none() {
            self.resets.list = None;
        }
        if adding && !matches!(self.modal, Some(Modal::AddProject)) {
            self.add_project = Default::default();
        }
        self.sync_browser();
        self.sync_notes();
        if self
            .dictation_target()
            .is_some_and(|target| !target.current(self))
        {
            self.dictation = None;
        }
        if dictating && self.dictation.is_none() {
            self.sync_questionnaires();
        }
        if self.right_panel == Some(RightPanel::Preview)
            && self.preview.as_ref().expect("mounted preview").owner != self.selected
        {
            self.set_right_panel(None);
        }
        self.advance_imports();
        if answer_input && let Some(id) = &self.active_questionnaire {
            self.questionnaires
                .get_mut(id)
                .expect("active questionnaire")
                .sync_spelling(&mut self.spellcheck.draft);
        }
        if let Some(RightPanel::Forks(panel)) = &self.right_panel
            && self.fork_family() != Some(panel.family.as_str())
        {
            self.set_right_panel(None);
        }
        if geometry
            != (
                self.view_epoch,
                self.transcript.offset,
                self.transcript.viewport,
                self.transcript.total(),
            )
        {
            self.image_view.invalidate_return();
        }
        if !self.io_busy && !self.closing && !self.close_requested {
            if let Some(selection) = self.pending_selection.take() {
                if !matches!(&selection, Selection::Session(id) if !self.sessions.iter().any(|s| s.id == *id))
                {
                    self.select(selection);
                }
            } else if let Some(id) = self.notification_selection.take()
                && self.sessions.iter().any(|s| s.id == id)
            {
                self.select(Selection::Session(id));
            }
        }
        if !matches!(
            self.modal,
            Some(Modal::Image(_) | Modal::MarkdownImage(_) | Modal::NoteImage(_))
        ) {
            self.image_view.close();
        }
        if let Some(ContextMenu::At(MenuTarget::Spelling(target, _), _)) = &self.context_menu
            && (!self.spellcheck.still_marked(target) || self.io_busy || self.modal.is_some())
        {
            self.context_menu = None;
        }
        if let Some(ContextMenu::At(MenuTarget::Text(target), _)) = &self.context_menu
            && !self.text_target_active(target)
        {
            self.context_menu = None;
        }
        if self.modal.is_some() && self.panel_popup_open() {
            self.context_menu = None;
        }
        if self.modal.is_some() || self.context_menu.is_some() {
            self.browser.menu = None;
        }
        if self.modal.is_some()
            || self.context_menu.is_some()
            || self.active_questionnaire.is_some()
        {
            self.histories.active.separate();
            self.footer_menu_open = false;
            self.worktrees.popup = None;
        }
        if let Some(owner) = &self.send_after_import
            && !self.text_menu_open()
        {
            if !self.composer_available() || self.current().is_none_or(|s| &s.id != owner) {
                self.cancel_import_send(
                    "Pending send cancelled. Review the draft and press Enter to send.",
                );
            } else if !self.composer_importing() {
                let owner = self.send_after_import.take().expect("waiting send");
                self.send(owner);
            }
        }
        let close = if self.close_requested
            && self.imports.is_empty()
            && !self.notes.image_io_pending()
            && !self.io_busy
            && self.sending.is_empty()
            && self.pending_settings.is_none()
            && !self.closing
        {
            self.close_requested = false;
            self.quit()
        } else {
            Task::none()
        };
        if let Some(start) = apply_timer {
            eprintln!("radar session switch: UI update: {:?}", start.elapsed());
        }
        if previous_theme.theme != self.preset().theme {
            let highlight = self.prepare_code_highlights();
            self.tasks.push(highlight);
        }
        Task::batch([task, close].into_iter().chain(self.tasks.drain(..)))
    }
    fn update_inner(&mut self, message: Message) -> Task<Message> {
        if self.closing && matches!(message, Message::Event(_)) {
            return Task::none();
        }
        if self.io_busy && matches!(message, Message::Favorite(_) | Message::StashProject(_)) {
            return Task::none();
        }
        if (self.closing || self.close_requested)
            && matches!(
                message,
                Message::SaveApiKey
                    | Message::RemoveApiKey
                    | Message::StopAgent(_)
                    | Message::StopTool { .. }
                    | Message::FileSession(..)
                    | Message::Worktree(
                        worktrees::Action::Panel
                            | worktrees::Action::Popup(_)
                            | worktrees::Action::ClosePopup
                            | worktrees::Action::RetryLoad
                            | worktrees::Action::Bases
                            | worktrees::Action::Row(_)
                            | worktrees::Action::Copy(_)
                            | worktrees::Action::AskRemove(_)
                            | worktrees::Action::CancelRemove
                            | worktrees::Action::Run(_)
                    )
                    | Message::ViewOriginal(..)
                    | Message::Editor(_)
                    | Message::EditorScroll(_)
                    | Message::Questionnaire(_, _)
                    | Message::ComposerHistory(_)
                    | Message::DeletePreviousWord
                    | Message::ComposerEnter(_)
                    | Message::Send(_)
                    | Message::Select(_)
                    | Message::New
                    | Message::Create(_)
                    | Message::PickedProject(..)
                    | Message::Confirm
                    | Message::SaveDraft
                    | Message::SessionModel(_)
                    | Message::SessionEffort(_)
                    | Message::SessionFast(_)
                    | Message::Favorite(_)
                    | Message::StashProject(_)
                    | Message::TogglePanelPin(_)
                    | Message::ApplySettings
                    | Message::WelcomeModel(_)
                    | Message::Theme(_)
                    | Message::Font(_)
                    | Message::ChatWidth(_)
                    | Message::Resume(_)
                    | Message::HideWorking(_)
            )
        {
            return Task::none();
        }
        if let Some(pending) = &mut self.pending_settings
            && matches!(
                message,
                Message::Model(_)
                    | Message::ModelEffort(_, _)
                    | Message::ModelFast(_, _)
                    | Message::SubagentModel(_, _)
                    | Message::SubagentEffort(_, _)
                    | Message::SubagentFast(_, _)
                    | Message::ModelContext(_, _)
                    | Message::Threshold(_)
                    | Message::SpellcheckEnabled(_)
                    | Message::SpellcheckLanguage(_)
                    | Message::ImageBackend(_)
                    | Message::ImageModel(_)
                    | Message::ImageQuality(_)
                    | Message::ResetImageModel
                    | Message::SettingsTab(_)
                    | Message::ApiKey(_)
                    | Message::Theme(_)
                    | Message::Font(_)
                    | Message::ChatWidth(_)
                    | Message::Resume(_)
                    | Message::HideWorking(_)
            )
        {
            pending.close_on_success = false;
        }
        if self.current().is_some_and(|s| s.child.is_some())
            && matches!(
                message,
                Message::Editor(_)
                    | Message::EditorScroll(_)
                    | Message::Questionnaire(_, _)
                    | Message::ComposerHistory(_)
                    | Message::DeletePreviousWord
                    | Message::ComposerEnter(_)
                    | Message::Send(_)
                    | Message::SessionModel(_)
                    | Message::SessionEffort(_)
                    | Message::SessionFast(_)
                    | Message::ToggleFooterMenu
            )
        {
            return Task::none();
        }
        match message {
            Message::Notification(crate::notifications::Message::Open(open)) => {
                let crate::notifications::Open { event, token } = open;
                if !self.closing
                    && !self.close_requested
                    && self.notifications.contains(&event)
                    && self
                        .harness
                        .as_ref()
                        .is_some_and(|h| h.notification_is_current(&event))
                {
                    self.notification_selection = Some(event.session_id);
                    if let Some(id) = self.window_id {
                        if let Some(token) = token {
                            return window::activate_with_token(id, token);
                        }
                        return window::request_user_attention(
                            id,
                            Some(window::UserAttention::Informational),
                        );
                    }
                }
            }
            Message::Notification(crate::notifications::Message::Unavailable) => {
                self.notice = Some((
                    "Desktop notifications unavailable. Retrying automatically.".into(),
                    std::time::Instant::now(),
                ));
            }
            Message::Dictate(owner) => return self.dictate(owner),
            Message::FinishDictation => return self.finish_dictation(),
            Message::DiscardDictation => return self.leave_dictation(),
            Message::Dictated(id, result) => return self.dictated(id, result),
            Message::ExpandPaste(at) => {
                if self.composer_available() && self.histories.active.pastes.get(at).is_some() {
                    self.cancel_import_send("Pending send cancelled because you edited the draft.");
                    self.expand_paste(at);
                    return widget::operation::focus("composer");
                }
            }
            Message::Paste => self.import(None),
            Message::AttachmentPaths(paths) => self.import_paths(paths),
            Message::AttachmentLoaded(result) => self.import_loaded(result),
            Message::AttachmentPublished(released) => self.import_published(released),
            Message::AttachmentSaveFailed(error, pending) => {
                self.import_save_failed(error, pending)
            }
            Message::RemoveAttachment(index, epoch) => {
                if !self.composer_available()
                    || epoch != self.attachment_epoch
                    || index >= self.attachments.len()
                {
                    return Task::none();
                }
                self.cancel_import_send("Pending send cancelled because the attachments changed.");
                self.attachments.remove(index);
                self.attachment_changed();
            }
            Message::Image(message) => {
                let skipped = matches!(message, crate::image_view::Message::Thumbnail(_, None));
                let task = self.image_view.update(message);
                if self.image_view.finished_closing() {
                    self.modal = None;
                    self.image_view.close();
                }
                if skipped {
                    self.prepare_visible();
                }
                return task.map(Message::Image);
            }
            Message::CodeHighlight(event) => {
                self.code_highlights.update(event);
                return self.prepare_code_highlights();
            }
            Message::RequestEquation(source) => {
                return self
                    .equations
                    .request(source)
                    .map(Message::EquationRendered);
            }
            Message::EquationRendered(result) => {
                return self.equations.update(result).map(Message::EquationRendered);
            }
            Message::MarkdownImage(message) => self.markdown_images.update(message),
            Message::Audio(action) => return self.audio.update(action, &mut self.error),
            Message::RetryMarkdownImage(url) => {
                self.markdown_images.retry(&url);
                self.prepare_visible();
            }
            Message::OpenImage(target, source) => {
                let (task, modal, size, gif) = match target {
                    ImageTarget::Saved(media) => {
                        let size = Size::new(media.width as f32, media.height as f32);
                        let gif = media.mime == "image/gif";
                        let task = self.image_view.open(media.path.clone());
                        (task, Modal::Image(media), size, gif)
                    }
                    ImageTarget::Markdown(url) => {
                        let Some(image) = self.markdown_images.loaded(&url) else {
                            return Task::none();
                        };
                        let size = Size::new(image.width as f32, image.height as f32);
                        let gif = image.bytes.starts_with(b"GIF8");
                        let task = self.image_view.open_bytes(image.bytes.clone());
                        (task, Modal::MarkdownImage(image), size, gif)
                    }
                };
                if let Some(source) = source {
                    self.image_view.animate_from(source, size, gif);
                }
                self.modal = Some(modal);
                return task.map(Message::Image);
            }
            Message::SpellingMenu(target, position) => {
                if self.spellcheck.still_marked(&target)
                    && let Some(editor) = self.spelling_editor(target.revision.field)
                {
                    let task = self.spellcheck.suggest(target.clone(), editor);
                    self.file_completion.dismiss();
                    self.context_menu = Some(ContextMenu::At(
                        MenuTarget::Spelling(target.clone(), None),
                        position,
                    ));
                    self.chat_selection.borrow_mut().clear();
                    return Task::batch([
                        task.map(Message::Spellcheck),
                        self.focus_editor(target.revision.field),
                    ]);
                }
            }
            Message::Spellcheck(spellcheck::Message::Suggested(target, result)) => {
                if let Some(ContextMenu::At(MenuTarget::Spelling(active, choices), position)) =
                    &mut self.context_menu
                    && *active == target
                {
                    match result {
                        Ok(words) => *choices = Some(words),
                        Err(error) => {
                            self.context_menu = Some(ContextMenu::At(
                                MenuTarget::Text(Arc::new(text_menu::Target::Editor(
                                    active.revision.field,
                                ))),
                                *position,
                            ));
                            self.error = Some(error);
                        }
                    }
                }
            }
            Message::CorrectSpelling(target, index) => {
                if let Some(ContextMenu::At(MenuTarget::Spelling(active, Some(choices)), _)) =
                    &self.context_menu
                    && *active == target
                {
                    let replacement = Arc::new(choices[index].clone());
                    self.context_menu = None;
                    if self.spelling_editor(target.revision.field).is_some() {
                        if target.revision.field == spellcheck::Field::Notes {
                            return self.correct_note(target.mark, replacement);
                        }
                        if let Some(id) = self.active_questionnaire.clone() {
                            let draft = self
                                .questionnaires
                                .get_mut(&id)
                                .expect("active questionnaire");
                            draft.correct(&target.mark, replacement);
                            return draft
                                .focus()
                                .map(move |m| Message::Questionnaire(id.clone(), m));
                        }
                        self.cancel_import_send(
                            "Pending send cancelled because you edited the draft.",
                        );
                        let change = self.histories.active.correct(
                            &mut self.editor,
                            &target.mark,
                            replacement,
                        );
                        self.file_completion.edited(&self.editor);
                        self.composer_edited(change);
                        return widget::operation::focus("composer");
                    }
                }
            }
            Message::SpellcheckEnabled(enabled) => self.settings.spellcheck.enabled = enabled,
            Message::SpellcheckLanguage(language) => self.settings.spellcheck.language = language,
            Message::CheckSpelling(revision, text) => {
                let language = self.catalog.settings.spellcheck.language.clone();
                return self
                    .spellcheck
                    .check(Some((revision, text)), Some(language))
                    .map(Message::Spellcheck);
            }
            Message::Spellcheck(spellcheck::Message::Checked(revision, report)) => {
                self.spellcheck.complete(revision, report);
            }
            Message::ImageBackend(backend) => self.settings.images.backend = backend,
            Message::ImageModel(model) => self.settings.images.model = model,
            Message::ImageQuality(quality) => self.settings.images.quality = quality,
            Message::ResetImageModel => {
                self.settings.images.model = radar_core::image_tools::DEFAULT_API_MODEL.into()
            }
            Message::CancelSettings => {
                if self.right_panel == Some(RightPanel::Settings) {
                    self.set_right_panel(None);
                } else {
                    self.discard_settings_edits();
                }
            }
            Message::ApiKey(key) => self.api_key_draft = key,
            Message::SaveApiKey | Message::RemoveApiKey => {
                if let Some(h) = &self.harness {
                    let h = h.clone();
                    let key = if matches!(message, Message::RemoveApiKey) {
                        String::new()
                    } else {
                        self.api_key_draft.clone()
                    };
                    self.tasks.push(self.io.run_in([Lane::ApiKey], move || {
                        Message::ApiKeySaved(
                            h.store
                                .save_api_key(&key)
                                .map(|()| !key.trim().is_empty())
                                .map_err(|e| {
                                    format!("Could not save API key: {e:#}. Fix storage and retry.")
                                }),
                        )
                    }));
                }
            }
            Message::ApiKeySaved(result) => match result {
                Ok(configured) => {
                    self.api_key_configured = configured;
                    self.api_key_draft.clear();
                    if self
                        .input_menu()
                        .is_some_and(|selection| selection.field == text_menu::Input::Key)
                    {
                        self.context_menu = None;
                    }
                }
                Err(e) => self.error = Some(e),
            },
            Message::ApiKeyStatus(result) => match result {
                Ok(configured) => self.api_key_configured = configured,
                Err(e) => self.error = Some(e),
            },
            Message::Press(_) => unreachable!("press requests are resolved by the root widget"),
            Message::Selected(result) => {
                self.switching_session = false;
                self.io_busy = false;
                match result {
                    Ok((selection, notice)) => {
                        if self.worktrees.retry.as_ref().is_some_and(|(_, target)| matches!(&selection, Selection::Draft(path, _) if path == target)) {
                            self.worktrees.retry = None;
                            if self.right_panel == Some(RightPanel::Worktrees) {
                                self.set_right_panel(None);
                            }
                        }
                        self.worktrees.popup = None;
                        self.worktrees.bases = false;
                        if let Some(notice) = notice {
                            self.notice = Some((notice, std::time::Instant::now()));
                        }
                        self.imports.left_composer();
                        self.project_motion = match &selection {
                            Selection::Draft(_, Some(source)) if self.current().is_none() => {
                                Some(new_session::Motion::new(*source))
                            }
                            _ => None,
                        };
                        self.draft_session = None;
                        self.selected = None;
                        match selection {
                            Selection::Session(id) => self.selected = Some(id),
                            Selection::Picker => self.new_draft.project = None,
                            Selection::Draft(path, _) => {
                                self.new_draft.project = Some(path.clone());
                                self.draft_session =
                                    Some(Session::new(path, &self.catalog.settings));
                            }
                        }
                        self.new_draft_dirty = false;
                        self.io_busy = self
                            .selected
                            .as_ref()
                            .is_some_and(|id| self.sending.contains_key(id));
                        self.release_inactive_sessions();
                        #[cfg(any(test, feature = "staged-capture"))]
                        {
                            self.staged_questionnaire = None;
                        }
                        self.view_epoch = self.view_epoch.wrapping_add(1);
                        self.context_menu = None;
                        if self.current_session.as_ref().map(|s| &s.id) != self.selected.as_ref() {
                            self.remember_chat_position();
                            let outgoing = std::mem::take(&mut self.details);
                            if outgoing != Disclosures::default()
                                && let Some(previous) = &self.current_session
                            {
                                self.parked_details.insert(previous.id.clone(), outgoing);
                            }
                            if let Some(saved) = self
                                .selected
                                .as_ref()
                                .and_then(|id| self.parked_details.remove(id))
                            {
                                self.details = saved;
                            }
                            self.auto_scroll = true;
                        }
                        self.refresh();
                        if self.smoke_dir.is_none()
                            && let Some(h) = &self.harness
                        {
                            h.prewarm(
                                self.current().filter(|s| {
                                    s.child.is_none() && !self.running() && !self.io_busy
                                }),
                            );
                        }
                        self.acknowledge_selected_attention();
                        self.acknowledge_selected_completion();
                        self.restore_draft();
                        if self
                            .current()
                            .is_some_and(|session| session.child.is_none())
                            && self.active_questionnaire.is_none()
                            && self.modal.is_none()
                            && self.right_panel != Some(RightPanel::Notes)
                        {
                            self.tasks.push(widget::operation::focus("composer"));
                        }
                        if self.changes.project.as_deref()
                            != self.current().map(|s| s.project.as_path())
                        {
                            self.changes.clear();
                        }
                        let git = self.refresh_git();
                        self.tasks.push(git);
                        if self.right_panel == Some(RightPanel::Worktrees) {
                            let task = self.load_worktrees();
                            self.tasks.push(task);
                        }
                        self.save_catalog();
                        if let Some((source, entry)) = self.jump_after_select.take()
                            && Some(&source) == self.selected.as_ref()
                        {
                            return self.jump_to_prompt(&entry);
                        }
                        if !self.auto_scroll {
                            return widget::operation::scroll_to(
                                "chat",
                                scrollable::AbsoluteOffset {
                                    x: 0.,
                                    y: if self.transcript.offset == 0. {
                                        0.
                                    } else {
                                        self.transcript.offset + CHAT_VERTICAL_PADDING
                                    },
                                },
                            );
                        }
                        return bottom();
                    }
                    Err(error) => {
                        self.jump_after_select = None;
                        self.io_busy = self.sending_message();
                        self.refresh();
                        if self.worktrees.retry.as_ref().is_some_and(|(origin, _)| {
                            self.current().is_some_and(|s| &s.project == origin)
                        }) {
                            if self.right_panel != Some(RightPanel::Worktrees) {
                                let task = self.worktree_action(worktrees::Action::Panel);
                                self.tasks.push(task);
                            }
                            self.worktrees.bases = false;
                        }
                        self.error = Some(error);
                    }
                }
            }
            Message::NewDraftSaved(generation, result) => {
                if self
                    .saving_new_draft
                    .as_ref()
                    .is_some_and(|save| save.generation == generation)
                {
                    self.saving_new_draft = None;
                }
                if let Err(error) = result {
                    self.error = Some(error);
                    self.new_draft_dirty = true;
                    self.draft_retry_secs = (self.draft_retry_secs * 2).clamp(2, 60);
                } else {
                    self.draft_retry_secs = 1;
                }
            }
            Message::DraftSaved(id, generation, result) => {
                if self
                    .saving_session_drafts
                    .get(&id)
                    .is_some_and(|save| save.generation == generation)
                {
                    self.saving_session_drafts.remove(&id);
                }
                if let Err(error) = result {
                    self.error = Some(error);
                    if self.selected.as_ref() == Some(&id) {
                        self.draft_dirty = true;
                    }
                    self.draft_retry_secs = (self.draft_retry_secs * 2).clamp(2, 60);
                } else {
                    self.draft_retry_secs = 1;
                    if self.selected.as_ref() != Some(&id) && !self.io_busy && !self.closing {
                        self.release_inactive_sessions();
                    }
                }
            }
            Message::CompletionAcknowledged(id, result) => {
                self.acknowledging_completion.remove(&id);
                self.fail(result);
                self.refresh();
            }
            Message::Sent(id, text, result) => {
                let new = self.sending.remove(&id) == Some(DraftKey::New);
                let current = self.current().is_some_and(|s| s.id == id);
                if current && !self.switching_session {
                    self.io_busy = false;
                }
                if !current && !self.io_busy && !self.closing {
                    self.release_inactive_sessions();
                }
                match result {
                    Ok(()) => {
                        if new {
                            self.new_draft = NewSessionDraft::default();
                            self.new_draft_dirty = false;
                        }
                        self.submissions.remove(&id);
                        if !current {
                            self.refresh();
                            return Task::none();
                        }
                        if self.draft_session.as_ref().is_some_and(|s| s.id == id) {
                            self.draft_session = None;
                            self.project_motion = None;
                            self.selected = Some(id.clone());
                            self.save_catalog();
                        }
                        if self.selected.as_ref() == Some(&id) && self.composer_message() == text {
                            self.imports.last_paste = None;
                            self.histories.reset(Some(DraftKey::Session(id.clone())));
                            self.editor = text_editor::Content::new();
                            if self.active_questionnaire.is_none() {
                                self.spellcheck.draft.clear();
                            }
                            self.file_completion.edited(&self.editor);
                            self.attachments.clear();
                            self.draft_dirty = text.text == crate::file_completion::COMPACT;
                            if self.draft_dirty {
                                self.save_draft();
                            }
                        }
                        if self.switching_session {
                            return Task::none();
                        }
                        self.auto_scroll = true;
                        self.refresh();
                        return bottom();
                    }
                    Err(error) => {
                        self.error = Some(if new {
                            format!("New session: {error}")
                        } else if let Some(session) = self.sessions.iter().find(|s| s.id == id) {
                            format!("{}: {error}", session.title)
                        } else {
                            error
                        });
                        if new {
                            self.new_draft_dirty = false;
                            self.queue_new_draft_save(self.new_draft.clone());
                        } else if current {
                            self.draft_dirty = true;
                        }
                    }
                }
            }
            Message::Deleted(id, result) => {
                self.io_busy = false;
                let deleted = result.is_ok()
                    || self
                        .harness
                        .as_ref()
                        .is_some_and(|h| !h.contains_session(&id));
                if deleted {
                    let selected = self.parent_id() == Some(id.as_str());
                    if selected {
                        self.draft_dirty = false;
                        self.selected = None;
                    }
                    self.refresh();
                    self.prune_deleted_views();
                    if selected {
                        self.restore_draft();
                    }
                }
                if let Some(Modal::Delete { session, error }) = &mut self.modal
                    && session.id == id
                {
                    if !deleted {
                        *error = result.err();
                        return Task::none();
                    }
                    self.modal = None;
                }
                self.fail(result);
            }
            Message::Edited(result) => {
                self.fail(result);
                self.refresh();
            }
            Message::Exit(result) => match result {
                Ok(()) => return iced::exit(),
                Err(error) => {
                    self.closing = false;
                    self.draft_dirty = self.selected.is_some();
                    self.new_draft_dirty = true;
                    self.modal = None;
                    self.error = Some(error);
                }
            },
            Message::Activity(action) => return self.activity_action(action),
            Message::SaveDraft => {
                self.imports.retry_on_save = false;
                self.save_draft();
            }
            Message::Changed => {
                let before = self.catalog_revision;
                let changed = self.refresh();
                if changed {
                    self.image_view.invalidate_return();
                }
                if before != self.catalog_revision && !self.io_busy && !self.closing {
                    self.release_inactive_sessions();
                }
                if changed && self.auto_scroll {
                    return bottom();
                }
            }
            Message::GitTick => return self.refresh_git(),
            Message::Fork(s, e) => {
                if self.selected.as_ref() == Some(&s) && !self.closing && !self.close_requested {
                    self.select_with_fork(Selection::Session(s), Some(e));
                }
            }
            Message::ShowForks(entry) => return self.show_forks(entry),
            Message::ViewOriginal(s, e) => {
                if !self.io_busy {
                    self.jump_after_select = Some((s.clone(), e));
                    self.select(Selection::Session(s));
                }
            }
            Message::SessionMenu(id, position) => {
                self.context_menu = Some(ContextMenu::At(MenuTarget::Session(id), position));
            }
            Message::ProjectMenu(path, position) => {
                self.context_menu = Some(ContextMenu::At(MenuTarget::Project(path), position));
            }
            Message::ToggleStashed => self.stashed_open = !self.stashed_open,
            Message::RenameProject(path) => {
                self.context_menu = None;
                if let Some(project) = self.catalog.projects.iter().find(|p| p.path == path) {
                    self.modal_input = project.name();
                    self.modal = Some(Modal::RenameProject(path));
                    return widget::operation::focus("modal-input");
                }
            }
            Message::StashProject(path) => {
                self.context_menu = None;
                if let Some(project) = self.catalog.projects.iter_mut().find(|p| p.path == path) {
                    project.stashed = !project.stashed;
                    self.save_catalog();
                }
            }
            Message::DeleteProject(path) => {
                self.context_menu = None;
                self.modal = Some(Modal::DeleteProject(path));
            }
            Message::ProjectDeleted {
                path,
                library_deleted,
                result,
            } => {
                self.io_busy = false;
                let selected_deleted = self
                    .selected
                    .as_ref()
                    .is_some_and(|id| self.harness.as_ref().is_some_and(|h| h.get(id).is_none()));
                if selected_deleted {
                    self.draft_dirty = false;
                    self.selected = None;
                }
                let detach = self
                    .new_draft
                    .project
                    .as_ref()
                    .is_some_and(|p| self.catalog.project_origin(p) == path);
                let draft_deleted = library_deleted && self.draft_session.is_some() && detach;
                if draft_deleted && let Some(h) = &self.harness {
                    h.prewarm(None);
                }
                if library_deleted {
                    self.forget_note(&path);
                    if detach {
                        self.new_draft.project = None;
                        self.draft_session = None;
                        self.project_motion = None;
                    }
                }
                if result.is_err() {
                    self.close_requested = false;
                }
                if result.is_ok() {
                    self.catalog.projects.retain(|p| p.path != path);
                    self.modal = None;
                }
                self.refresh();
                self.prune_deleted_views();
                if selected_deleted || draft_deleted {
                    self.restore_draft();
                }
                if self.catalog_save_after_delete.take() == Some(true) {
                    self.save_catalog();
                }
                self.fail(result);
            }
            Message::CopySessionId(id) => {
                self.context_menu = None;
                return iced::clipboard::write(id);
            }
            Message::CloseMenu => self.context_menu = None,
            Message::CloseFooterMenu => self.footer_menu_open = false,
            Message::ToggleFooterMenu => {
                self.worktrees.popup = None;
                if self.footer_menu_open {
                    self.footer_menu_open = false;
                } else if !self.running()
                    && self.active_questionnaire.is_none()
                    && self.current().is_some()
                {
                    self.footer_menu_open = true;
                }
            }
            Message::ToolOutput(id, event) => {
                if let Some(view) = self.outputs.get_mut(&id) {
                    view.update(event);
                }
            }
            Message::New => self.select(Selection::Picker),
            Message::Select(id) => self.select(Selection::Session(id)),
            Message::FileSession(id, action) => self.change_filing(id, action),
            Message::RunningCommandsAtFile(id, kind) => {
                if self.modal.is_none() && !self.closing && !self.close_requested {
                    self.modal = Some(Modal::StopCommandsAndFile(id, kind));
                }
            }
            Message::ToggleCollapsed(kind) => {
                let section = &mut self.collapsed[kind as usize];
                if self.search.is_empty() {
                    section.open = !section.open;
                } else {
                    section.search_open = !section.search_open;
                }
                section.list.offset = 0.;
            }
            Message::CollapsedScroll(kind, epoch, offset, height) => {
                if epoch == self.sidebar_epoch {
                    let list = &mut self.collapsed[kind as usize].list;
                    list.offset = offset;
                    list.viewport = height;
                }
            }
            Message::PickedProject(path, source) => {
                self.select(Selection::Draft(path, Some(source)))
            }
            Message::Create(path) => self.select(Selection::Draft(path, None)),
            Message::Search(search) => {
                self.search = search;
                for section in &mut self.collapsed {
                    section.search_open = true;
                    section.list.offset = 0.;
                }
                self.sidebar_follow_top = true;
                self.sidebar_list.offset = 0.;
                self.filter_sidebar();
                return widget::operation::snap_to("sessions", scrollable::RelativeOffset::START);
            }
            Message::Find(action) => return self.find_action(action),
            Message::ToggleSearch => {
                if self.find.take().is_some() {
                    self.prepare_visible();
                }
                self.histories.active.separate();
                self.search_active = !self.search_active;
                if self.search_active {
                    return widget::operation::focus("session-search");
                }
                return self.update_inner(Message::Search(String::new()));
            }
            Message::Favorite(path) => {
                if let Some(p) = self.catalog.projects.iter_mut().find(|p| p.path == path) {
                    p.favorite = !p.favorite;
                }
                self.save_catalog();
            }
            Message::Questionnaire(id, message) => {
                if self.dictating_answer()
                    || self.io_busy
                    || self.modal.is_some()
                    || self.context_menu.is_some()
                    || self.footer_menu_open
                    || self.active_questionnaire.as_ref() != Some(&id)
                {
                    return Task::none();
                }
                if let Some(draft) = self.questionnaires.get_mut(&id) {
                    if let questionnaire::Action::Paste { editor } = message.action {
                        if message.question == draft.current {
                            self.answer_import(None, editor);
                        }
                        return Task::none();
                    }
                    let previous = (draft.current, draft.collapsed, draft.attachments().len());
                    let update = draft.update(message);
                    if previous.0 != draft.current {
                        self.spellcheck.draft.clear();
                    }
                    if let Some(resolution) = update.resolution {
                        let Some(session) = draft.owner.clone() else {
                            #[cfg(any(test, feature = "staged-capture"))]
                            {
                                self.staged_questionnaire = None;
                            }
                            self.sync_questionnaires();
                            return Task::none();
                        };
                        let h = self.harness.clone().expect("questionnaire harness");
                        let settings = self.catalog.settings.clone();
                        self.io_busy = true;
                        self.pending_selection = None;
                        return self
                            .io
                            .run_in([Lane::Family(h.family_id(&session))], move || {
                                let result = match resolution {
                                    questionnaire::Resolution::Answer(answers) => {
                                        h.answer_question(&session, &id, answers, settings)
                                    }
                                    questionnaire::Resolution::Dismiss => {
                                        h.dismiss_question(&session, &id)
                                    }
                                };
                                Message::QuestionResolved(id, result.map_err(|e| format!("{e:#}")))
                            });
                    }
                    if previous != (draft.current, draft.collapsed, draft.attachments().len()) {
                        self.prepare_visible();
                    }
                    return update
                        .task
                        .map(move |message| Message::Questionnaire(id.clone(), message));
                }
            }
            Message::QuestionResolved(id, result) => {
                self.io_busy = false;
                match result {
                    Ok(()) => {
                        self.questionnaires.remove(&id);
                    }
                    Err(error) => {
                        if let Some(draft) = self.questionnaires.get_mut(&id) {
                            draft.error = Some(format!(
                                "{error}. Check storage or session status and retry."
                            ));
                        } else {
                            self.error = Some(error);
                        }
                    }
                }
                self.refresh();
            }
            Message::FileCompletion(crate::file_completion::Message::PendingEnter) => {
                self.notice = Some((
                    "File search in progress. Press Enter again when ready.".into(),
                    std::time::Instant::now(),
                ));
            }
            Message::FileCompletion(message) => {
                let result = matches!(
                    &message,
                    crate::file_completion::Message::Results(_)
                        | crate::file_completion::Message::Skills(..)
                );
                if !result && !self.file_completion_enabled() {
                    return Task::none();
                }
                let refocus = matches!(
                    &message,
                    crate::file_completion::Message::Accept { .. }
                        | crate::file_completion::Message::Refresh
                );
                let before = spellcheck::BeforeEdit::capture(&self.editor);
                let accepting = matches!(message, crate::file_completion::Message::Accept { .. });
                let edited = if accepting {
                    self.histories
                        .active
                        .transaction(&mut self.editor, |editor| {
                            self.file_completion.update(message, editor)
                        })
                } else {
                    self.file_completion.update(message, &mut self.editor)
                };
                if edited {
                    self.cancel_import_send("Pending send cancelled because the draft changed.");
                    self.composer_edited(spellcheck::Recheck::local(before));
                } else if accepting {
                    self.notice = Some((
                        "Suggestion changed. Review the draft and try again.".into(),
                        std::time::Instant::now(),
                    ));
                }
                if refocus {
                    return widget::operation::focus("composer");
                }
            }
            Message::FocusComposer => return widget::operation::focus("composer"),
            Message::Editor(_)
            | Message::EditorScroll(_)
            | Message::DeletePreviousWord
            | Message::ComposerHistory(_) => {
                if matches!(
                    message,
                    Message::Editor(text_editor::Action::Edit(_))
                        | Message::DeletePreviousWord
                        | Message::ComposerHistory(_)
                ) {
                    self.cancel_import_send("Pending send cancelled because you edited the draft.");
                }
                let scrolling = matches!(
                    message,
                    Message::Editor(text_editor::Action::Scroll { .. }) | Message::EditorScroll(_)
                );
                if (self.composer_dictation().is_some() && !scrolling)
                    || self.active_questionnaire.is_some()
                    || self.io_busy
                    || self.modal.is_some()
                    || self.context_menu.is_some()
                {
                    return Task::none();
                }
                let recheck = match message {
                    Message::Editor(action) => {
                        self.imports.last_paste = None;
                        let cursor = self.editor.cursor();
                        let recheck = self.histories.active.perform(&mut self.editor, action);
                        if recheck.is_none() && self.editor.cursor() != cursor {
                            self.imports.selection_epoch += 1;
                        }
                        recheck
                    }
                    Message::EditorScroll(scroll) => {
                        scroll.apply(&mut self.editor);
                        None
                    }
                    Message::DeletePreviousWord => {
                        self.histories.active.delete_word(&mut self.editor)
                    }
                    Message::ComposerHistory(direction) => {
                        if !self.histories.active.replay(&mut self.editor, direction) {
                            return Task::none();
                        }
                        Some(spellcheck::Recheck::default())
                    }
                    _ => unreachable!("editor message"),
                };
                if recheck.is_some() {
                    self.file_completion.scan_skills(&self.editor);
                }
                self.file_completion.cursor_moved(&self.editor);
                if let Some(change) = recheck {
                    self.composer_edited(change);
                } else {
                    self.spellcheck.draft.update(&self.editor, None);
                }
            }
            Message::ComposerEnter(owner) => {
                if self.current().is_some_and(|s| s.id == owner)
                    && self.composer_available()
                    && let Some(action) = self.file_completion.enter()
                {
                    if self.imports.text_paste_pending()
                        && !matches!(action, crate::file_completion::Message::PendingEnter)
                    {
                        self.notice = Some((
                            "Not sent: wait for the paste to finish before accepting a suggestion."
                                .into(),
                            std::time::Instant::now(),
                        ));
                    } else {
                        return self.update_inner(Message::FileCompletion(action));
                    }
                } else {
                    self.send(owner);
                }
            }
            Message::Send(owner) => self.send(owner),
            Message::StopAgent(id) => self.stop_agent(id),
            Message::StopTool { session, entry } => {
                if let Some(conversation) = self.harness.as_ref().and_then(|h| h.get(&session)) {
                    conversation.stop_tool(&entry);
                }
            }
            Message::Worktree(action) => return self.worktree_action(action),
            Message::Changes(action) => return self.changes_action(action),
            Message::Browser(a) => return self.browser_action(a),
            Message::ShowPanelMenu => {
                self.file_completion.dismiss();
                self.context_menu = Some(ContextMenu::Panels(None));
            }
            Message::TogglePanelPin(panel) => {
                if !self.catalog.pinned_panels.remove(&panel) {
                    self.catalog.pinned_panels.insert(panel);
                }
                self.save_catalog();
            }
            Message::Tick => self.tick = self.tick.wrapping_add(1),
            Message::AnimationFrame(now) => {
                self.advance_panel(now);
                if let Some(motion) = &mut self.project_motion
                    && motion.advance(now)
                {
                    self.project_motion = None;
                }
            }
            Message::CloseRightPanel => self.set_right_panel(None),
            Message::Notes(action) => return self.note_action(action),
            Message::ToggleAgents => self.toggle_right_panel(RightPanel::Agents),
            Message::ToggleSettings => {
                self.toggle_right_panel(RightPanel::Settings);
                if self.right_panel == Some(RightPanel::Settings)
                    && self.settings_tab == SettingsTab::General
                {
                    self.discover_dictionaries();
                }
            }
            Message::ApplySettings => {
                if self.pending_settings.is_some() {
                    return Task::none();
                }
                let submitted = match self.settings_to_save() {
                    Ok(settings) => settings,
                    Err((tab, field)) => {
                        self.show_settings_errors = true;
                        let switch = self.update_inner(Message::SettingsTab(tab));
                        return Task::batch([
                            switch,
                            widget::operation::focus(field.id()),
                            crate::scrollbar::reveal("settings", format!("row-{}", field.id())),
                        ]);
                    }
                };
                if let Err(e) = submitted.validate() {
                    self.error = Some(e.to_string());
                } else if let Some(h) = &self.harness {
                    let store = h.store.clone();
                    self.pending_settings = Some(PendingSettings {
                        submitted: submitted.clone(),
                        close_on_success: self.right_panel == Some(RightPanel::Settings),
                    });
                    self.tasks.push(self.io.run_catalog(move |writer| {
                        Message::SettingsSaved(match writer.apply(&store, submitted) {
                            Ok(()) => SettingsSave::Saved,
                            Err(e) if e.is::<radar_core::store::PublishedButNotSynced>() =>
                                SettingsSave::PublishedButNotSynced(storage_error("Settings applied but may not survive a crash. Check disk space and save again.", e)),
                            Err(e) => SettingsSave::NotSaved(storage_error("Could not save settings. Check disk space and permissions, then save again.", e)),
                        })
                    }));
                }
            }
            Message::CatalogSaved(result) => self.fail(result),
            Message::SettingsSaved(result) => {
                let pending = self
                    .pending_settings
                    .take()
                    .expect("one Settings save in flight");
                if !matches!(result, SettingsSave::NotSaved(_)) {
                    let spellcheck_changed =
                        pending.submitted.spellcheck != self.catalog.settings.spellcheck;
                    self.catalog.settings = crate::io_worker::with_live_controls(
                        &pending.submitted,
                        &self.catalog.settings,
                    );
                    if spellcheck_changed {
                        self.spellcheck.settings_changed();
                        self.discover_dictionaries();
                    }
                }
                match result {
                    SettingsSave::Saved
                        if pending.close_on_success
                            && self.right_panel == Some(RightPanel::Settings) =>
                    {
                        self.set_right_panel(None);
                    }
                    SettingsSave::Saved => {}
                    SettingsSave::NotSaved(error) | SettingsSave::PublishedButNotSynced(error) => {
                        if self.close_requested && matches!(self.modal, Some(Modal::Quit)) {
                            self.modal = None;
                        }
                        self.close_requested = false;
                        self.error = Some(error);
                    }
                }
            }
            Message::Model(value) => self.settings.model = value,
            Message::WelcomeModel(id) => {
                self.settings.model = id.into();
                self.catalog.settings.model = id.into();
                if let Some(h) = &self.harness {
                    let store = h.store.clone();
                    let settings = self.catalog.settings.clone();
                    self.tasks.push(self.io.run_catalog(move |writer| {
                        Message::CatalogSaved(writer.apply(&store, settings).map_err(|e| {
                            format!(
                                "Could not save the default model: {e:#}. Select it again to retry."
                            )
                        }))
                    }));
                }
            }
            Message::SettingsTab(tab) => {
                if tab == SettingsTab::General && self.settings_tab != tab {
                    self.discover_dictionaries();
                }
                self.settings_tab = tab;
            }
            Message::ModelEffort(id, effort) => {
                self.settings
                    .models
                    .get_mut(&id)
                    .expect("catalog model")
                    .effort = effort
            }
            Message::ModelFast(id, fast) => {
                self.settings
                    .models
                    .get_mut(&id)
                    .expect("catalog model")
                    .fast = fast
            }
            Message::SubagentModel(profile, model) => {
                let config = self
                    .settings
                    .subagents
                    .get_mut(&profile)
                    .expect("built-in profile");
                config.model = model.id.into();
                model.reconcile_options(
                    &mut config.effort,
                    &mut config.fast,
                    &self.settings.models[model.family].effort,
                );
            }
            Message::SubagentEffort(profile, effort) => {
                self.settings
                    .subagents
                    .get_mut(&profile)
                    .expect("built-in profile")
                    .effort = effort;
            }
            Message::SubagentFast(profile, fast) => {
                self.settings
                    .subagents
                    .get_mut(&profile)
                    .expect("built-in profile")
                    .fast = fast;
            }
            Message::NoticeDismiss => self.notice = None,
            Message::NoticeTick => {
                if self
                    .notice
                    .as_ref()
                    .is_some_and(|(_, since)| since.elapsed() >= NOTICE_DURATION)
                {
                    self.notice = None;
                }
            }
            Message::ModelContext(id, value) => {
                self.context_limits.insert(id, value);
            }
            Message::Threshold(value) => self.threshold_text = value,
            Message::Ignore => {}
            Message::ShowThemes => {
                self.context_menu = Some(ContextMenu::Themes(None));
                return theme_picker::reveal(theme::preset_index(&self.catalog.settings.theme));
            }
            Message::PreviewTheme(index) => {
                if let Some(ContextMenu::Themes(cursor)) = &mut self.context_menu {
                    *cursor = index;
                }
            }
            Message::Theme(name) => {
                self.context_menu = None;
                self.settings.theme = name.to_owned();
                self.catalog.settings.theme = name.to_owned();
                self.save_catalog();
            }
            Message::Font(value) => {
                if (self.catalog.settings.font_size - value).abs() < f32::EPSILON {
                    return Task::none();
                }
                self.view_epoch = self.view_epoch.wrapping_add(1);
                self.message_heights.clear();
                self.settings.font_size = value;
                self.catalog.settings.font_size = value;
                self.save_catalog();
            }
            Message::ChatWidth(value) => {
                if (self.catalog.settings.chat_width - value).abs() < f32::EPSILON {
                    return Task::none();
                }
                self.view_epoch = self.view_epoch.wrapping_add(1);
                self.message_heights.clear();
                self.settings.chat_width = value;
                self.catalog.settings.chat_width = value;
                self.save_catalog();
            }
            Message::Resume(value) => {
                self.settings.resume_last = value;
                self.catalog.settings.resume_last = value;
                self.save_catalog();
            }
            Message::HideWorking(value) => {
                self.settings.hide_working_sessions = value;
                self.catalog.settings.hide_working_sessions = value;
                self.collapsed[CollapsedSection::Working as usize].open = false;
                self.prepare_sidebar();
                self.save_catalog();
            }
            Message::SessionSettingsEdited(result) => {
                self.io_busy = false;
                self.fail(result);
                self.refresh();
            }
            Message::SessionModel(value) => {
                let settings = self.catalog.settings.clone();
                self.edit_session_settings(move |s| s.select_model(&value, &settings));
            }
            Message::SessionEffort(value) => self.edit_session_settings(move |s| s.effort = value),
            Message::SessionFast(value) => self.edit_session_settings(move |s| s.fast = value),
            Message::AddProject => return self.open_add_project(std::env::home_dir()),
            Message::ProjectPicker(action) => return self.project_picker_action(action),
            Message::Browse => {
                self.add_project.after_load.clear();
                self.project_request += 1;
                let request = self.project_request;
                return Task::perform(
                    async {
                        rfd::AsyncFileDialog::new()
                            .set_title("Add project to Radar")
                            .pick_folder()
                            .await
                            .map(|f| f.path().to_owned())
                    },
                    move |path| Message::Folder(request, path),
                );
            }
            Message::Folder(request, Some(path))
                if request == self.project_request
                    && matches!(self.modal, Some(Modal::AddProject)) =>
            {
                return self.choose_project_folder(path);
            }
            Message::Folder(..) => {}
            Message::ProjectResolved(request, result) => {
                if !self.closing
                    && !self.close_requested
                    && request == self.project_request
                    && matches!(self.modal, Some(Modal::AddProject))
                {
                    match result {
                        Ok(path) => {
                            if !self.catalog.projects.iter().any(|p| p.path == path) {
                                self.catalog.projects.push(Project {
                                    path,
                                    favorite: false,
                                    display_name: None,
                                    stashed: false,
                                });
                                self.save_catalog();
                            }
                            self.modal = None;
                        }
                        Err(error) => self.add_project.validation_error = Some(error),
                    }
                }
            }
            Message::ModalInput(value) => {
                self.project_request += 1;
                self.modal_input = value;
                if matches!(self.modal, Some(Modal::AddProject)) {
                    self.add_project.validation_error = None;
                    return self.update_project_folders();
                }
            }
            Message::Dismiss => {
                if matches!(self.modal, Some(Modal::Quit)) {
                    self.close_requested = false;
                }
                if !self.image_view.request_close(std::time::Instant::now()) {
                    self.modal = None;
                }
            }
            Message::Confirm => return self.confirm(),
            Message::Rename(id) => {
                self.context_menu = None;
                if let Some(s) = self.sessions.iter().find(|s| s.id == id) {
                    self.modal_input = s.title.clone();
                    self.modal = Some(Modal::Rename(id));
                    return widget::operation::focus("modal-input");
                }
            }
            Message::Delete(id) => {
                self.context_menu = None;
                if let Some(session) = self.sessions.iter().find(|s| s.id == id) {
                    self.modal = Some(Modal::Delete {
                        session: session.clone(),
                        error: None,
                    });
                }
            }
            Message::ToggleToolRaw(id) => {
                if !self.details.raw_tool_inputs.remove(&id) {
                    self.details.raw_tool_inputs.insert(id.clone());
                }
                if let Some(view) = self.outputs.get_mut(&id) {
                    view.set_raw(self.details.raw_tool_inputs.contains(&id));
                }
                if let Some(index) = self.current().and_then(|s| s.entries.index_of(&id)) {
                    self.chat_selection.borrow_mut().invalidate_entry(index);
                }
                self.view_epoch = self.view_epoch.wrapping_add(1);
                return widget::operation::snap_to(
                    format!("tool-output-{id}"),
                    scrollable::RelativeOffset::START,
                );
            }
            Message::HistoricalRun(parent, id, result) => {
                self.historical_read_pending = false;
                if self.current().is_some_and(|s| s.id == parent) {
                    let run = match result {
                        Ok(run) => run,
                        Err(error) => {
                            self.error = Some(error);
                            None
                        }
                    };
                    self.historical_runs.insert(id, run);
                    self.view_epoch = self.view_epoch.wrapping_add(1);
                }
                self.prepare_visible();
            }
            Message::TogglePrompt(ref id) | Message::ToggleGallery(ref id) => {
                let viewport = self.chat_viewport();
                self.view_epoch = self.view_epoch.wrapping_add(1);
                if let Some(find) = &mut self.find {
                    find.reveal = None;
                }
                let gallery = matches!(message, Message::ToggleGallery(_));
                let open = if gallery {
                    &mut self.details.galleries
                } else {
                    &mut self.details.prompts
                };
                if open.remove(id) {
                    if let Some(index) = self.current().and_then(|s| s.entries.index_of(id))
                        && let Some(pos) = self.transcript.position(ActivityRole::Entry.at(index))
                        && self.transcript.prefix(pos) < self.transcript.offset
                    {
                        if !gallery {
                            return self.jump_to_prompt(id);
                        }
                        self.collapsing_gallery =
                            Some((self.view_epoch, ActivityRole::Entry.at(index)));
                    }
                } else {
                    self.auto_scroll = false;
                    open.insert(id.clone());
                    if let Some(view) = viewport {
                        self.tasks
                            .push(chat_scrollbar::Action::Seek(view.offset).apply());
                    }
                }
                self.prepare_visible();
            }
            Message::ToggleEntry(id) => {
                self.view_epoch = self.view_epoch.wrapping_add(1);
                if self.details.expanded.remove(&id) {
                    self.outputs.remove(&id);
                } else {
                    if let Some(Entry {
                        kind:
                            EntryKind::Tool {
                                name,
                                input,
                                output,
                                ..
                            },
                        ..
                    }) = self.current().and_then(|s| s.entries.by_id(&id))
                    {
                        self.outputs.insert(
                            id.clone(),
                            tool_output::Output::new(
                                name,
                                input,
                                output,
                                self.details.raw_tool_inputs.contains(&id),
                            ),
                        );
                    }
                    self.details.expanded.insert(id.clone());
                }
                if let Some(session) = &self.current_session
                    && let Some(index) = session.entries.index_of(&id)
                    && let Some(block) = self.activity.block(index)
                {
                    let head = block.range.start;
                    self.details.groups.insert(session.entries[head].id.clone());
                }
                self.rebuild_transcript();
                self.prepare_visible();
            }
            Message::ToggleExecution(id) => {
                self.view_epoch = self.view_epoch.wrapping_add(1);
                if !self.details.execution.remove(&id) {
                    self.details.execution.insert(id);
                }
                self.rebuild_transcript();
                self.prepare_visible();
            }
            Message::ToggleGroup(id) => {
                self.view_epoch = self.view_epoch.wrapping_add(1);
                if !self.details.groups.remove(&id) {
                    self.details.groups.insert(id);
                }
                self.rebuild_transcript();
                self.prepare_visible();
            }
            Message::JumpToPrompt(entry) => return self.jump_to_prompt(&entry),
            Message::JumpToLatest => {
                if let Some(find) = &mut self.find {
                    find.reveal = None;
                }
                self.auto_scroll = true;
                self.transcript.end();
                self.prepare_visible();
                return bottom();
            }
            Message::ChatRail(epoch, action) => {
                if epoch == self.view_epoch {
                    return action.apply();
                }
            }
            Message::Scroll(epoch, view) => {
                if epoch != self.view_epoch {
                    return Task::none();
                }
                let offset = (view.offset - CHAT_VERTICAL_PADDING).max(0.);
                let toward_tail = self.chat_scroll.is_none_or(|(last_epoch, old)| {
                    last_epoch == epoch
                        && view.offset > old.offset
                        && (self.transcript.offset == 0. || offset > self.transcript.offset)
                });
                let grew_below = self.chat_scroll.is_some_and(|(last_epoch, old)| {
                    last_epoch == epoch
                        && old.offset == view.offset
                        && view.content_height > old.content_height
                });
                self.chat_scroll = Some((epoch, view));
                let at_bottom =
                    view.offset + view.height >= view.content_height - CHAT_FOLLOW_DISTANCE;
                let follow_resize =
                    self.auto_scroll && (view.height < self.transcript.viewport || grew_below);
                self.hold_prompt_at_bottom &= at_bottom && !self.auto_scroll;
                self.auto_scroll = follow_resize
                    || (at_bottom
                        && !self.hold_prompt_at_bottom
                        && (self.auto_scroll || toward_tail));
                self.transcript.offset = offset;
                self.transcript.viewport = view.height;
                self.prepare_visible();
                if follow_resize {
                    return bottom();
                }
            }
            Message::RowGeometry(epoch, index, source, height, geometry) => {
                if epoch != self.view_epoch
                    || !self
                        .current()
                        .and_then(|s| s.entries.by_id(&source.id))
                        .is_some_and(|e| std::ptr::eq(e, source.as_ref()))
                {
                    return Task::none();
                }
                let inner = if let Some(markdown) = self.markdown.get_mut(&source.id)
                    && let Some(window) = &mut markdown.window
                {
                    let delta = geometry.map(|g| window.update(g));
                    if delta.is_some() {
                        markdown.refresh_images();
                    }
                    delta
                } else if let Some(prompt) = self.prompt_windows.get_mut(&source.id) {
                    geometry.map(|g| prompt.window.update(g))
                } else {
                    if let Some(g) = geometry {
                        g.save_heights(self.message_heights.entry(source.id.clone()).or_default());
                    }
                    None
                };
                return self.measure_row(index, height, inner);
            }
            Message::RowSize(epoch, index, height) => {
                if epoch == self.view_epoch {
                    return self.measure_row(index, height, None);
                }
            }
            Message::SidebarScroll(epoch, offset, height) => {
                if epoch != self.sidebar_epoch {
                    return Task::none();
                }
                self.sidebar_follow_top = offset <= 1.;
                self.sidebar_list.offset = offset;
                self.sidebar_list.viewport = height;
            }
            Message::SidebarSize(epoch, index, height) => {
                if epoch != self.sidebar_epoch {
                    return Task::none();
                }
                let corrected = self.sidebar_list.measure(index, height + 5.);
                if self.sidebar_follow_top {
                    self.sidebar_list.offset = 0.;
                    return widget::operation::snap_to(
                        "sessions",
                        scrollable::RelativeOffset::START,
                    );
                }
                if corrected {
                    return widget::operation::scroll_to(
                        "sessions",
                        scrollable::AbsoluteOffset {
                            x: 0.,
                            y: self.sidebar_list.offset,
                        },
                    );
                }
            }

            Message::Link(url) if url.starts_with('#') => {
                self.notice = Some((
                    "This link points inside the conversation, not to a file.".into(),
                    std::time::Instant::now(),
                ));
            }
            Message::Link(url) => {
                let base = self.current().map(|s| s.project.as_path());
                return self.follow_link(link_destination(&url, base));
            }
            Message::OpenExternalFile(path) => return external(path),
            Message::Preview(id, action) => return self.preview_action(id, action),
            Message::PreviewAttachment(path, name) => {
                return self.open_preview(path, Some(name), preview::Mode::Rendered);
            }
            Message::CopySelection => {
                return self
                    .chat_text()
                    .map_or_else(Task::none, iced::clipboard::write);
            }
            Message::TextMenu(target, position) => return self.open_text_menu(target, position),
            Message::TextAction(action) => return self.text_action(action),
            Message::CopyTranscript {
                entry_id,
                part,
                source,
            } => {
                let (until, timeout) = copy_feedback_timer();
                self.transcript_copy.mark(entry_id, part, until);
                return Task::batch([iced::clipboard::write(source), timeout]);
            }
            Message::ClearCopyFeedback(until) => {
                if let Some(preview) = &mut self.preview {
                    preview
                        .current
                        .copied_until
                        .take_if(|expiry| *expiry <= until);
                }
                self.transcript_copy.expire(until);
                self.notes.copied_images.retain(|_, expiry| *expiry > until);
            }
            Message::Copy(value) => return iced::clipboard::write(value),
            Message::Login => {
                if self.login_cancel.is_none()
                    && let Some(h) = &self.harness
                {
                    let auth = h.auth.clone();
                    self.login_cancel = Some(CancellationToken::new());
                    return Task::perform(
                        async move {
                            auth.begin()
                                .await
                                .map(|login| {
                                    let url = login.url.clone();
                                    (Arc::new(tokio::sync::Mutex::new(Some(login))), url)
                                })
                                .map_err(|e| format!("{e:#}"))
                        },
                        Message::LoginStarted,
                    );
                }
            }
            Message::LoginStarted(_)
                if self.login_cancel.as_ref().is_some_and(|c| c.is_cancelled()) =>
            {
                self.login_cancel = None;
            }
            Message::LoginStarted(result) => match result {
                Ok((login, url)) => {
                    let auth = self.harness.as_ref().expect("auth harness").auth.clone();
                    let cancel = self.login_cancel.as_ref().expect("pending login").clone();
                    self.login_url = Some(url.clone());
                    return Task::batch([
                        external(url),
                        Task::perform(
                            async move {
                                let login = login.lock().await.take().expect("one login consumer");
                                auth.finish(login, cancel)
                                    .await
                                    .map_err(|e| format!("{e:#}"))
                            },
                            Message::LoggedIn,
                        ),
                    ]);
                }
                Err(e) => {
                    self.login_cancel = None;
                    self.error = Some(e);
                }
            },
            Message::LoggedIn(result) => {
                self.login_cancel = None;
                self.login_url = None;
                match result {
                    Ok(account) => {
                        return self.update_inner(Message::Account(Some(account)));
                    }
                    Err(e) => self.error = Some(e),
                }
            }
            Message::LoggedOut(result) => {
                if let Some(h) = &self.harness {
                    h.prewarm(None);
                }
                self.io_busy = false;
                self.fail(result);
                return self.update_inner(Message::Account(None));
            }
            Message::Account(account) => {
                self.dictation = None;
                self.activity_panel.limit_account = account
                    .as_ref()
                    .and_then(|_| self.harness.as_ref()?.auth.activity_account());
                self.account = account;
                self.refresh_usage();
                self.resets = Default::default();
                if matches!(self.modal, Some(Modal::UseReset(_))) {
                    self.modal = None;
                }
            }
            Message::AccountLimits(generation, limits) => {
                if generation == self.account_generation {
                    let at = chrono::Utc::now().timestamp_millis();
                    let sample = limits.as_ref().ok().cloned();
                    self.save_limits(move |store, account| {
                        store.record_limits(account, at, sample.as_ref())
                    });
                    self.account_limits = Some(limits);
                    self.reconcile_reset(false);
                }
            }
            Message::ResetCredits(generation, credits) => {
                if generation == self.account_generation {
                    if let Some(at) = self.resets.update_credits(credits) {
                        self.save_limits(move |store, account| {
                            store.record_limit_reset(account, at, false)
                        });
                    }
                    self.reconcile_reset(false);
                }
            }
            Message::UseReset(generation, id) => {
                if generation == self.account_generation && !self.resets.busy() {
                    self.modal = Some(Modal::UseReset(id));
                }
            }
            Message::ResetUsed(generation, result) => {
                if generation == self.account_generation {
                    self.reset_used(result);
                }
            }
            Message::CheckReset(generation) => {
                if generation == self.account_generation
                    && let ResetState::Unconfirmed(attempt) = &mut self.resets.state
                    && attempt.can_recheck()
                {
                    attempt.status = ResetCheck::Checking(tokio::time::Instant::now());
                    self.refresh_usage();
                }
            }
            Message::ResetCheckElapsed(generation) => {
                if generation == self.account_generation && self.resets.checking_since().is_some() {
                    self.reconcile_reset(true);
                }
            }
            Message::ToggleUsageDetails => self.show_usage_details = !self.show_usage_details,
            Message::CancelLogin => {
                if let Some(cancel) = &self.login_cancel {
                    cancel.cancel();
                }
                self.login_url = None;
            }
            Message::Logout => self.modal = Some(Modal::Logout),
            Message::SidebarBranch(path, branch) => {
                if let Some(branch) = branch
                    && self.sessions.iter().any(|s| s.project == path)
                {
                    self.sidebar_branches.insert(path, branch);
                } else {
                    self.sidebar_branches.remove(&path);
                }
            }
            Message::Git(path, info) => {
                let needs_details = self.right_panel == Some(RightPanel::Changes)
                    && self.current().is_some_and(|s| s.project == path);
                self.store_git(path, info);
                if needs_details {
                    return self.refresh_git();
                }
            }
            Message::PruneActivity => {
                if !self.closing
                    && let Some(h) = &self.harness
                {
                    let store = h.store.clone();
                    return self.io.run_in([Lane::Maintenance], move || {
                        Message::External(store.prune_activity().map_err(|e| {
                            storage_error("Could not clear old usage data. Radar will retry.", e)
                        }))
                    });
                }
            }
            Message::AgeTick => {
                if !self.closing
                    && !self.checkpoint_pending
                    && let Some(h) = &self.harness
                {
                    self.checkpoint_pending = true;
                    let store = h.store.clone();
                    return self.io.run_in([Lane::Maintenance], move || {
                        Message::WalCheckpointed(store.checkpoint_wal().map_err(|e| {
                            storage_error("Session storage needs attention. Check disk space and permissions. Radar will retry.", e)
                        }))
                    });
                }
            }
            Message::WalCheckpointed(result) => {
                self.checkpoint_pending = false;
                self.fail(result);
            }
            Message::Evicted(id, result) => {
                let recheck = self.evictions.remove(&id).is_some_and(|e| e.recheck);
                if recheck
                    && result.is_ok()
                    && !self.io_busy
                    && !self.closing
                    && let Some(h) = self.harness.clone()
                    && let Some(c) = h.get(&id)
                {
                    self.release_idle_session(&h, &c);
                }
                self.fail(result);
            }
            Message::External(result) => self.fail(result),
            Message::ErrorDismiss => self.error = None,
            Message::ResizeStart(right, position) => {
                self.drag = Some((
                    right,
                    position.x,
                    if right {
                        self.panel_width()
                    } else {
                        self.catalog.settings.sidebar_width
                    },
                ));
            }
            Message::Event(event) => return self.handle_event(event),
            Message::WindowOpened(id) => {
                self.window_id = Some(id);
                return Task::batch([
                    self.start_capture(id),
                    window::scale_factor(id).map(|s| Message::Browser(browser::Action::Scale(s))),
                ]);
            }
            #[cfg(any(test, feature = "staged-capture"))]
            Message::CheckScreenshot(screenshot) => return self.check_screenshot(screenshot),
            #[cfg(any(test, feature = "staged-capture"))]
            Message::SmokeOpenTool(session_id) => return self.smoke_open_tool(&session_id),
            #[cfg(any(test, feature = "staged-capture"))]
            Message::Capture => return self.capture_frame(),
            Message::Screenshot(screenshot) => return self.smoke_frame(screenshot),
        }
        Task::none()
    }
    fn change_filing(&mut self, id: String, action: FilingAction) {
        if let Some(h) = self.harness.clone() {
            self.tasks
                .push(self.io.run_in([Lane::Family(h.family_id(&id))], move || {
                    match h.file_session(&id, action) {
                        Ok(FilingOutcome::RunningCommands(kind)) => {
                            Message::RunningCommandsAtFile(id, kind)
                        }
                        Ok(FilingOutcome::Applied) => Message::Edited(Ok(())),
                        Err(error) => Message::Edited(Err(format!("{error:#}"))),
                    }
                }));
        }
    }
    fn confirm(&mut self) -> Task<Message> {
        if self.io_busy
            || self.closing
            || (!self.sending.is_empty()
                && matches!(self.modal, Some(Modal::DeleteProject(_) | Modal::Logout)))
        {
            return Task::none();
        }
        if matches!(
            self.modal,
            Some(Modal::Delete { .. } | Modal::DeleteProject(_) | Modal::Logout)
        ) && self.block_dictation_navigation()
        {
            self.modal = None;
            return Task::none();
        }
        match self.modal.clone() {
            Some(Modal::AddProject) => {
                let Some(path) = self.project_to_add() else {
                    return Task::none();
                };
                self.project_request += 1;
                let request = self.project_request;
                return Task::perform(
                    async move {
                        let path = tokio::fs::canonicalize(path).await.map_err(|e| {
                            format!(
                                "Cannot open that project: {e}. Check the path or choose Browse."
                            )
                        })?;
                        if !tokio::fs::metadata(&path)
                            .await
                            .map_err(|e| format!("Cannot inspect project: {e}"))?
                            .is_dir()
                        {
                            return Err("Select a directory, not a file.".into());
                        }
                        Ok(path)
                    },
                    move |r| Message::ProjectResolved(request, r),
                );
            }
            Some(Modal::RenameProject(path)) => {
                let name = self.modal_input.trim().to_owned();
                if name.is_empty() {
                    self.error = Some("Enter a project name.".into());
                } else if let Some(project) =
                    self.catalog.projects.iter_mut().find(|p| p.path == path)
                {
                    project.display_name = Some(name);
                    self.save_catalog();
                    self.modal = None;
                }
            }
            Some(Modal::DeleteProject(path)) => {
                if let Some(h) = &self.harness {
                    let h = h.clone();
                    let mut catalog = self.catalog.clone();
                    let mut draft = self.new_draft.clone();
                    if draft
                        .project
                        .as_ref()
                        .is_some_and(|p| catalog.project_origin(p) == path)
                    {
                        draft.project = None;
                    }
                    self.io_busy = true;
                    self.pending_selection = None;
                    self.notes.cancel_reads(Some(&path));
                    self.catalog_save_after_delete = Some(false);
                    self.tasks.push(self.io.barrier_catalog(move |writer| {
                        let deleted = h.remove_project(&path, &catalog);
                        let library_deleted = deleted.is_ok()
                            || deleted
                                .as_ref()
                                .is_err_and(|e| e.is::<radar_core::agent::DeletionCommitted>());
                        let result = (|| {
                            if library_deleted {
                                h.store.save_new_draft(&draft)?;
                            }
                            deleted?;
                            catalog.projects.retain(|p| p.path != path);
                            if catalog
                                .selected
                                .as_ref()
                                .is_some_and(|id| h.get(id).is_none())
                            {
                                catalog.selected = None;
                            }
                            writer.save_state(&h.store, catalog)
                        })()
                        .map_err(|e| {
                            let message = if e.is::<radar_core::agent::DeletionCommitted>() {
                                "Project chats and notes deleted, but some media remains. Check the log for affected files, then retry deletion."
                            } else if library_deleted {
                                "Project chats and notes deleted. Check disk space and retry to finish removing the project."
                            } else {
                                "Could not delete the project. Check disk space and permissions, then retry."
                            };
                            storage_error(message, e)
                        });
                        Message::ProjectDeleted {
                            path,
                            library_deleted,
                            result,
                        }
                    }));
                }
            }
            Some(Modal::Rename(id)) => {
                let title = self.modal_input.trim().to_owned();
                if !title.is_empty()
                    && let Some(h) = &self.harness
                {
                    let h = h.clone();
                    self.tasks
                        .push(self.io.run_in([Lane::Family(h.family_id(&id))], move || {
                            Message::Edited(
                                h.edit(&id, |s| s.rename(title))
                                    .map_err(|e| format!("{e:#}")),
                            )
                        }));
                    self.modal = None;
                }
            }
            Some(Modal::Delete { session, .. }) => {
                if let Some(h) = &self.harness {
                    let id = session.id.clone();
                    let h = h.clone();
                    self.io_busy = true;
                    self.pending_selection = None;
                    self.tasks
                        .push(self.io.run_in([Lane::Family(h.family_id(&id))], move || {
                            let result = h.remove(&id).map_err(|e| {
                                let message = if e.is::<radar_core::agent::DeletionCommitted>() {
                                    "Session deleted, but some media remains. Check the log for files to remove."
                                } else {
                                    "Could not delete the session. Check disk space and permissions, then retry."
                                };
                                storage_error(message, e)
                            });
                            Message::Deleted(id, result)
                        }));
                }
            }
            Some(Modal::UseReset(id)) => return self.use_reset(id),
            Some(Modal::Logout) => {
                if self
                    .harness
                    .as_ref()
                    .is_some_and(|h| h.all().iter().any(|s| s.is_executing()))
                {
                    self.error = Some("Stop running turns before signing out.".into());
                } else if let Some(h) = &self.harness {
                    let auth = h.auth.clone();
                    self.modal = None;
                    self.io_busy = true;
                    return Task::perform(
                        async move { auth.logout().await.map_err(|e| e.to_string()) },
                        Message::LoggedOut,
                    );
                }
            }
            Some(Modal::Image(_) | Modal::MarkdownImage(_) | Modal::NoteImage(_)) => {}
            Some(Modal::StopCommandsAndFile(id, kind)) => {
                self.modal = None;
                self.change_filing(id, FilingAction::StopCommandsAndFile(kind));
            }
            Some(Modal::Quit) => return self.quit(),
            Some(Modal::Link(url)) => {
                self.modal = None;
                return external(url);
            }
            None => {}
        }
        Task::none()
    }
    fn quit(&mut self) -> Task<Message> {
        if self.closing {
            return Task::none();
        }
        self.transcript_migration.cancel();
        self.dictation = None;
        self.imports.retry_on_save = false;
        self.pending_selection = None;
        self.notes.cancel_reads(None);
        if self.io_busy
            || !self.sending.is_empty()
            || !self.imports.is_empty()
            || self.notes.image_io_pending()
            || self.pending_settings.is_some()
        {
            self.close_requested = true;
            return Task::none();
        }
        self.closing = true;
        let notes = self.notes.unsaved();
        let draft = self.take_draft();
        let new_draft = self.new_draft.clone();
        let mut catalog = self.catalog.clone();
        catalog.selected = self.selected.clone();
        if let Some(cancel) = &self.login_cancel {
            cancel.cancel();
        }
        if let Some(h) = &self.harness {
            let h = h.clone();
            return self.io.barrier_catalog(move |writer| {
                h.stop_all();
                let result = (|| {
                    let rt = tokio::runtime::Handle::current();
                    let mut changes = h.subscribe();
                    changes.borrow_and_update();
                    if h.all().iter().any(|s| s.is_executing()) {
                        let (tx, rx) = std::sync::mpsc::channel();
                        let waiter = rt.spawn(async move {
                            while changes.changed().await.is_ok() {
                                if tx.send(()).is_err() {
                                    break;
                                }
                            }
                        });
                        let deadline = std::time::Instant::now() + Duration::from_secs(20);
                        let mut stopped = false;
                        loop {
                            if !h.all().iter().any(|s| s.is_executing()) {
                                stopped = true;
                                break;
                            }
                            let Some(remaining) =
                                deadline.checked_duration_since(std::time::Instant::now())
                            else {
                                break;
                            };
                            match rx.recv_timeout(remaining.min(Duration::from_millis(50))) {
                                Ok(()) | Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                                    continue;
                                }
                                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
                            }
                        }
                        waiter.abort();
                        if !stopped && h.all().iter().any(|s| s.is_executing()) {
                            anyhow::bail!(
                                "Agent work has not stopped yet; wait for it to finish and retry closing"
                            );
                        }
                    }
                    for (project, text) in notes {
                        h.store
                            .save_project_note(&project, &text)
                            .with_context(|| format!("Save notes for {}", project.display()))?;
                    }
                    if let Some((id, draft)) = draft {
                        h.edit(&id, |s| draft.save(s))?;
                    }
                    h.store.save_new_draft(&new_draft)?;
                    writer.save_state(&h.store, catalog)?;
                    h.flush()?;
                    h.browser.shutdown()?;
                    rt.block_on(h.auth.flush())
                })();
                Message::Exit(result.map_err(|e|format!("Could not finish saving or closing: {e:#}. Radar remains open; resolve the issue and retry.")))
            });
        }
        iced::exit()
    }
    pub fn subscription(&self) -> Subscription<Message> {
        let mut subscriptions = vec![
            window_events(),
            window::open_events().map(Message::WindowOpened),
            self.activity_subscription(),
        ];
        if self.panel_motion.is_some() || self.project_motion.is_some() {
            subscriptions.push(window::frames().map(Message::AnimationFrame));
        }
        let mounted_rows = &self.sidebar_rows[self.sidebar_list.visible()];
        let running = self.running();
        if let Some(harness) = &self.harness {
            subscriptions.push(Subscription::run_with(
                (Updates(harness.clone()), self.playback_wake.clone()),
                updates,
            ));
            if self.account.is_some() {
                subscriptions.push(self.usage_subscription(harness));
            }
            if let Some(id) = &self.browser.mounted {
                subscriptions.push(Subscription::run_with(
                    (Updates(harness.clone()), id.clone()),
                    browser::subscription,
                ));
            }
            subscriptions
                .push(iced::time::every(Duration::from_secs(60)).map(|_| Message::AgeTick));
            subscriptions
                .push(iced::time::every(Duration::from_secs(3600)).map(|_| Message::PruneActivity));
            if running
                || mounted_rows
                    .iter()
                    .any(|row| matches!(row, SidebarRow::Session(_, SessionStatus::Working)))
                || self.collapsed_list_visible(CollapsedSection::Working)
            {
                subscriptions.push(iced::time::every(ACTIVITY_INTERVAL).map(|_| Message::Tick));
            }
        }
        let mut checkouts = HashSet::new();
        for row in mounted_rows {
            if let SidebarRow::Session(index, _) = row {
                let path = &self.sessions[*index].project;
                if checkouts.insert(path) {
                    subscriptions.push(sidebar::branch_subscription(path, self.focus.clone()));
                }
            }
        }
        if let Some(current) = self.current()
            && !self.git_pending.contains(&current.project)
        {
            let interval = if !self.focus.get() {
                BACKGROUND_GIT_POLL_INTERVAL
            } else if running || self.right_panel == Some(RightPanel::Changes) {
                ACTIVE_GIT_POLL_INTERVAL
            } else {
                GIT_POLL_INTERVAL
            };
            subscriptions.push(Subscription::run_with(
                self.last_git_poll + interval,
                |&due| {
                    iced::futures::stream::once(async move {
                        tokio::time::sleep_until(due).await;
                        Message::GitTick
                    })
                },
            ));
        }
        if self
            .dictation
            .as_ref()
            .is_some_and(dictation::State::needs_timer)
        {
            subscriptions.push(iced::time::every(Duration::from_secs(1)).map(|_| Message::Tick));
        }
        if self.notice.is_some() {
            subscriptions
                .push(iced::time::every(Duration::from_secs(1)).map(|_| Message::NoticeTick));
        }
        if self.notes.needs_autosave() {
            subscriptions.push(
                iced::time::every(Duration::from_secs(1))
                    .map(|now| Message::Notes(notes::Action::Autosave(now))),
            );
        }
        if self.draft_dirty || self.new_draft_dirty || self.imports.retry_on_save {
            subscriptions.push(
                iced::time::every(Duration::from_secs(self.draft_retry_secs.max(1)))
                    .map(|_| Message::SaveDraft),
            );
        }
        if self.smoke_dir.is_none() {
            subscriptions.push(self.notifications.subscription().map(Message::Notification));
        }
        subscriptions.push(
            self.file_completion
                .subscription()
                .map(Message::FileCompletion),
        );
        subscriptions.push(self.image_view.subscription().map(Message::Image));
        if self.audio.active() {
            subscriptions.push(
                iced::time::every(Duration::from_millis(100))
                    .map(|_| Message::Audio(audio::Action::Tick)),
            );
        }
        Subscription::batch(subscriptions)
    }
    pub fn view(&self) -> Element<'_, Message> {
        let content = pointer_input(
            self.content(),
            self.footer_menu_open
                || self.browser.menu.is_some()
                || self.worktrees.popup.is_some()
                || self.text_menu_open()
                || self.panel_popup_open(),
            self.chat_selection.clone(),
        );
        let layers = stack![content];
        if let Some(ContextMenu::At(target, position)) = &self.context_menu {
            use text_menu::{ROW_GAP, ROW_HEIGHT, spelling_item};
            let dismiss = dismiss_layer(Message::CloseMenu);
            let actions = match target {
                MenuTarget::Text(target) => self.text_actions(target),
                MenuTarget::Spelling(target, choices) => {
                    const VISIBLE_SUGGESTIONS: usize = 5;
                    let suggestions = match choices.as_deref() {
                        None => spelling_item("Looking up suggestions…", None),
                        Some([]) => spelling_item("No spelling suggestions", None),
                        Some(words) => {
                            let list = column(words.iter().enumerate().map(|(index, word)| {
                                spelling_item(
                                    word,
                                    Some(Message::CorrectSpelling(target.clone(), index)),
                                )
                            }))
                            .spacing(ROW_GAP);
                            if words.len() > VISIBLE_SUGGESTIONS {
                                scroll(list)
                                    .height(
                                        VISIBLE_SUGGESTIONS as f32 * (ROW_HEIGHT + ROW_GAP)
                                            - ROW_GAP,
                                    )
                                    .into()
                            } else {
                                list.into()
                            }
                        }
                    };
                    column![
                        suggestions,
                        widget::rule::horizontal(1),
                        self.edit_actions(target.revision.field).spacing(ROW_GAP)
                    ]
                }
                MenuTarget::Session(id) => column![
                    theme::button(Icon::Pencil.label("Rename", 16.))
                        .width(Fill)
                        .on_press(Message::Rename(id.clone()))
                        .style(theme::text_button),
                    theme::button(Icon::Copy.label("Copy session ID", 16.))
                        .width(Fill)
                        .on_press(Message::CopySessionId(id.clone()))
                        .style(theme::text_button),
                    widget::rule::horizontal(1),
                    theme::button(Icon::Trash2.label("Delete", 16.))
                        .width(Fill)
                        .on_press(Message::Delete(id.clone()))
                        .style(theme::danger_text),
                ],
                MenuTarget::Project(path) => {
                    let stashed = self
                        .catalog
                        .projects
                        .iter()
                        .any(|p| p.path == *path && p.stashed);
                    column![
                        theme::button(Icon::Pencil.label("Rename", 16.))
                            .width(Fill)
                            .on_press(Message::RenameProject(path.clone()))
                            .style(theme::text_button),
                        theme::button(
                            (if stashed {
                                Icon::ArchiveRestore
                            } else {
                                Icon::Archive
                            })
                            .label(if stashed { "Restore" } else { "Stash" }, 16.)
                        )
                        .width(Fill)
                        .on_press(Message::StashProject(path.clone()))
                        .style(theme::text_button),
                        widget::rule::horizontal(1),
                        theme::button(Icon::Trash2.label("Delete", 16.))
                            .width(Fill)
                            .on_press(Message::DeleteProject(path.clone()))
                            .style(theme::danger_text),
                    ]
                }
            };
            let width: f32 = if matches!(target, MenuTarget::Text(_) | MenuTarget::Spelling(..)) {
                248.
            } else {
                200.
            };
            let menu_width = width.min(self.window_width);
            let menu = container(scroll(actions.spacing(ROW_GAP)))
                .padding(6)
                .width(menu_width)
                .style(card);
            let x = position.x.min(self.window_width - menu_width - 10.).max(0.);
            let y = position.y.clamp(0., self.window_height);
            let anchored = if y > self.window_height / 2. {
                container(opaque(menu)).align_bottom(y)
            } else {
                container(column![space().height(y), opaque(menu)])
            };
            let positioned = row![space().width(x), anchored];
            layers.push(dismiss).push(positioned).into()
        } else {
            layers.into()
        }
    }
    fn content(&self) -> Element<'_, Message> {
        let colors = &self.preset().colors;
        #[cfg(any(test, feature = "staged-capture"))]
        if let Some(check) = &self.screenshot_check {
            return check.view();
        }
        let mut notices = column![];
        if let Some((notice, _)) = &self.notice {
            notices = notices.push(
                container(
                    row![
                        Icon::Info.colored(16., colors.accent),
                        text(notice).size(13).width(Fill),
                        icon_tip(
                            theme::button(container(Icon::X.view(16.)).center_x(20).center_y(22))
                                .on_press(Message::NoticeDismiss)
                                .style(theme::text_button),
                            "Dismiss notice"
                        )
                    ]
                    .spacing(12)
                    .align_y(iced::Center),
                )
                .padding(12)
                .style(card),
            );
        }
        if let Some(error) = &self.error {
            notices = notices.push(
                container(
                    row![
                        container(Icon::CircleAlert.colored(16., colors.danger)).center_y(24),
                        container(
                            text(error)
                                .size(14)
                                .line_height(text::LineHeight::Absolute(20.into()))
                                .wrapping(text::Wrapping::WordOrGlyph)
                        )
                        .padding([2, 0])
                        .width(Fill),
                        icon_tip(
                            theme::button(Icon::X.view(16.))
                                .padding(4)
                                .style(theme::text_button)
                                .on_press(Message::ErrorDismiss),
                            "Dismiss error"
                        )
                    ]
                    .spacing(8),
                )
                .padding([8, 12])
                .style(move |_| container::Style {
                    background: Some(colors.error_surface.into()),
                    ..Default::default()
                }),
            );
        }
        let geometry = self.chat_viewport();
        let mut center = stack![column![notices, self.center()].width(Fill).height(Fill)];
        if let Some(session) = self.current()
            && !self.activity.prompts.is_empty()
        {
            center = center.push(prompt_rail::rail(
                session,
                &self.activity.prompts,
                self.catalog.settings.chat_width,
                geometry.map_or(0., |view| view.top),
            ));
        }
        if let Some(view) = geometry
            && view.content_height > view.height
        {
            let inset = if self.right_panel.is_some() {
                DIVIDER_OVERLAP
            } else {
                0.
            };
            center = center.push(chat_scrollbar::rail(self.view_epoch, view, inset));
        }
        let mut body = row![
            self.sidebar(),
            widget::rule::vertical(DIVIDER_LINE_WIDTH),
            center,
        ]
        .height(Fill);
        let mut controls = column![];
        let full = self.panel_width() + DIVIDER_LINE_WIDTH;
        let visible = self.revealed_panel_width();
        let reveal = visible / full;
        let surface = move |_: &Theme| container::background(colors.panel.scale_alpha(reveal));
        if let Some(panel) = self.presented_panel() {
            let panel = match panel {
                RightPanel::Preview => self.preview_panel(),
                RightPanel::Browser => self.browser_panel(),
                RightPanel::Settings => self.settings_panel(),
                RightPanel::Changes => self.changes_panel(),
                RightPanel::Worktrees => self.worktrees_panel(),
                RightPanel::Agents => self.agents_panel(),
                RightPanel::Activity => self.activity_panel(),
                RightPanel::Notes => self.notes_panel(),
                RightPanel::Forks(panel) => self.forks_panel(panel),
            };
            let divider = widget::rule::vertical(DIVIDER_LINE_WIDTH).style(move |theme| {
                let style = widget::rule::default(theme);
                widget::rule::Style {
                    color: style.color.scale_alpha(reveal),
                    ..style
                }
            });
            body = body.push(Element::new(panel_slide::Slide {
                mount: self.panel_mount,
                content: row![divider, container(panel).style(surface)].into(),
                full,
                visible,
                open: self.right_panel.is_some(),
            }));
        }
        if self.right_panel.is_some() {
            controls = controls.push(rail_button(
                Icon::X.view(22.),
                "Close panel",
                false,
                Message::CloseRightPanel,
            ));
        }
        controls = controls.push(space().height(Fill));
        for panel in self
            .panel_buttons()
            .filter(|p| self.catalog.pinned_panels.contains(&p.kind))
        {
            let button = match panel.kind {
                PanelShortcut::Settings => self.settings_control(),
                PanelShortcut::Agents => rail_button(
                    crate::agent_icon::agent_icon(self.agent_count() > 0),
                    panel.label,
                    panel.open,
                    panel.toggle,
                ),
                _ => rail_button(panel.icon.view(22.), panel.label, panel.open, panel.toggle),
            };
            controls = controls.push(button);
        }
        let menu_open = matches!(self.context_menu, Some(ContextMenu::Panels(_)));
        let rail = container(
            controls
                .push(rail_button(
                    Icon::Panels.view(22.),
                    "Panels (F4)",
                    menu_open,
                    (!menu_open).then_some(Message::ShowPanelMenu),
                ))
                .align_x(iced::Center)
                .spacing(12)
                .width(Fill),
        )
        .padding([RAIL_PADDING, 4.])
        .height(Fill)
        .width(RAIL_WIDTH)
        .style(surface);
        let layers = stack![row![body, rail], self.resize_handles()];
        if let Some(modal) = &self.modal {
            let shade = mouse_area(container(space().width(Fill).height(Fill)).style(move |_| {
                container::Style {
                    background: Some(
                        iced::Color {
                            a: theme::SCRIM.a * self.image_view.backdrop_opacity(),
                            ..theme::SCRIM
                        }
                        .into(),
                    ),
                    ..Default::default()
                }
            }));
            let shade = if self.context_menu.is_none() {
                shade.on_press(Message::Dismiss)
            } else {
                shade
            };
            layers
                .push(opaque(shade))
                .push(
                    container(opaque(self.modal_view(modal)))
                        .center_x(Fill)
                        .center_y(Fill),
                )
                .into()
        } else if let Some(ContextMenu::Themes(cursor)) = self.context_menu {
            layers
                .push(opaque(dismiss_layer(Message::CloseMenu)))
                .push(self.theme_picker(cursor))
                .into()
        } else if let Some(ContextMenu::Panels(cursor)) = self.context_menu {
            let positioned = container(opaque(self.panel_menu(cursor)))
                .align_right(Fill)
                .align_bottom(Fill)
                .padding(iced::Padding::ZERO.right(RAIL_WIDTH + 6.).bottom(14));
            layers
                .push(dismiss_layer(Message::CloseMenu))
                .push(positioned)
                .into()
        } else if let Some(ContextMenu::ActivityFilters { projects }) = self.context_menu {
            layers
                .push(opaque(dismiss_layer(Message::CloseMenu)))
                .push(self.activity_filters(projects))
                .into()
        } else if let Some(ContextMenu::Preview) = self.context_menu {
            layers
                .push(opaque(dismiss_layer(Message::CloseMenu)))
                .push(self.preview_popup())
                .into()
        } else if let Some(menu) = self.browser.menu {
            layers
                .push(opaque(dismiss_layer(Message::Browser(
                    browser::Action::Menu(None),
                ))))
                .push(self.browser_popup(menu))
                .into()
        } else if let Some(offset) = self.worktrees.popup {
            let layers = layers.push(dismiss_layer(Message::Worktree(
                worktrees::Action::ClosePopup,
            )));
            let popup_width = 235_f32.min(self.window_width);
            let Some(popup) = self.worktree_popup(popup_width) else {
                return layers.into();
            };
            let (left, center) = self.center_dimensions();
            let width = (center - 2. * self.chat_inset()).min(self.catalog.settings.chat_width);
            let x =
                (left + (center - width) / 2. + offset).clamp(0., self.window_width - popup_width);
            let positioned = column![
                space().height(Fill),
                row![space().width(x), popup],
                space().height(FOOTER_HEIGHT)
            ];
            layers.push(positioned).into()
        } else if self.footer_menu_open {
            let dismiss = dismiss_layer(Message::CloseFooterMenu);
            let (left, center) = self.center_dimensions();
            let inset = self.chat_inset();
            let width = (center - 2. * inset).min(self.catalog.settings.chat_width);
            let menu_width = 480_f32.min(self.window_width - 16.);
            let x = (left + (center - width) / 2. + TOOLBAR_INSET)
                .min(self.window_width - menu_width - 8.);
            let positioned = column![
                space().height(Fill),
                row![space().width(x), self.footer_popup(menu_width)],
                space().height(FOOTER_HEIGHT + TOOLBAR_INSET + TOOLBAR_BUTTON_HEIGHT + 4.),
            ];
            layers.push(dismiss).push(positioned).into()
        } else {
            layers.into()
        }
    }

    fn session_view<'a>(&'a self, session: &'a Session) -> Element<'a, Message> {
        let colors = &self.preset().colors;
        let compacting = matches!(
            self.current_session.as_ref().map(|s| &s.status),
            Some(ConversationStatus::CompactingContext | ConversationStatus::RecoveringContext)
        );
        let questionnaire = self
            .active_questionnaire
            .as_ref()
            .and_then(|id| self.questionnaires.get(id).map(|draft| (id, draft)));
        let strip = if session.child.is_some() {
            None
        } else if let Some((id, draft)) = questionnaire {
            if draft.collapsed {
                None
            } else {
                self.attachment_strip(
                    draft.attachments(),
                    Some(imports::Owner::Answer(id.clone(), draft.current)),
                    |index| {
                        Message::Questionnaire(
                            id.clone(),
                            questionnaire::Message {
                                question: draft.current,
                                action: questionnaire::Action::RemoveAttachment(
                                    index,
                                    draft.attachment_epoch(),
                                ),
                            },
                        )
                    },
                )
                .map(|strip| {
                    crate::keyed_column::keyed_column(vec![((id.clone(), draft.current), strip)])
                })
            }
        } else {
            self.attachment_strip(
                &self.attachments,
                self.draft_key().map(imports::Owner::Composer),
                |index| Message::RemoveAttachment(index, self.attachment_epoch),
            )
        };
        let clearance = if strip.is_some() {
            crate::image_view::ATTACHMENT_SIDE + ATTACHMENT_GAP
        } else {
            0.
        };
        let chat: Element<'_, Message> = if !compacting
            && session.entries.is_empty()
            && session.child.is_none()
            && session.origin.is_none()
        {
            container(
                column![
                    text("What are we building?").size(36).align_x(iced::Center),
                    self.project_title(&session.project),
                ]
                .spacing(18)
                .align_x(iced::Center),
            )
            .padding(24)
            .center_x(Fill)
            .center_y(Fill)
            .into()
        } else {
            let epoch = self.view_epoch;
            let range = self.chat_range();
            let mut children: Vec<(TranscriptKey, Element<'_, Message>)> = vec![(
                TranscriptKey::Top,
                space().height(self.transcript.prefix(range.start)).into(),
            )];
            let boundary = session.origin.as_ref().map(|o| {
                self.transcript
                    .order
                    .partition_point(|&row| row.source() < o.inherited)
            });
            if self.transcript.order.is_empty()
                && let Some(o) = &session.origin
            {
                children.push((TranscriptKey::ForkPoint, self.fork_separator(o)));
            }
            for (position, &projected) in range.clone().zip(&self.transcript.order[range.clone()]) {
                let entry = &session.entries[projected.source()];
                let content = self.message_row(session, entry, projected);
                let content: Element<'_, Message> = match (&session.origin, boundary) {
                    (Some(o), Some(0)) if position == 0 => {
                        column![self.fork_separator(o), content].into()
                    }
                    (Some(o), Some(n)) if position + 1 == n => {
                        column![content, self.fork_separator(o)].into()
                    }
                    _ => content,
                };
                let row = if projected.role() == ActivityRole::Entry
                    && let Some(window) = self
                        .markdown
                        .get(&entry.id)
                        .and_then(|md| md.window.as_ref())
                        .or_else(|| self.prompt_windows.get(&entry.id).map(|p| &p.window))
                {
                    let expected =
                        self.transcript.height(position) - projected.spacing(&session.entries);
                    window.observe_row(content, expected, move |height, geometry| {
                        Message::RowGeometry(
                            epoch,
                            projected,
                            session.entries.shared(projected.source()),
                            height,
                            geometry,
                        )
                    })
                } else {
                    widget::sensor(content)
                        .on_resize(move |size| Message::RowSize(epoch, projected, size.height))
                        .into()
                };
                children.push((
                    TranscriptKey::Entry {
                        session: session.id.clone(),
                        entry: entry.id.clone(),
                        role: projected.role(),
                    },
                    column![row, space().height(projected.spacing(&session.entries))].into(),
                ));
            }
            children.push((
                TranscriptKey::Bottom,
                space()
                    .height((self.transcript.total() - self.transcript.prefix(range.end)).max(0.))
                    .into(),
            ));
            if compacting {
                let bubble = transcript::message_bubble(
                    row![
                        crate::status_circle::status_circle(true, self.tick),
                        text(ConversationStatus::CompactingContext.to_string()).size(12),
                    ]
                    .spacing(8)
                    .align_y(iced::Center),
                );
                children.push((
                    TranscriptKey::Compacting,
                    column![bubble, space().height(activity::ENTRY_SPACING)].into(),
                ));
            }
            let transcript = crate::keyed_column::keyed_column(children);
            let content = crate::transcript_viewport::observe(
                self.chat_lane(
                    container(transcript).padding(
                        iced::Padding::ZERO
                            .top(CHAT_VERTICAL_PADDING)
                            .bottom(CHAT_VERTICAL_PADDING + clearance),
                    ),
                    crate::scrollbar::GUTTER,
                ),
                epoch,
                self.find.as_ref().map(|f| (f.frame.clone(), clearance)),
                move |view| Message::Scroll(epoch, view),
            );
            scroll(content)
                .direction(scrollable::Direction::Vertical(
                    scrollable::Scrollbar::hidden(),
                ))
                .id("chat")
                .height(Fill)
                .into()
        };
        let attachments = container(self.chat_lane(column(strip), 0.)).align_bottom(Fill);
        let mut chat = stack![chat, attachments].width(Fill).height(Fill);
        if let Some(find) = &self.find {
            chat = chat.push(find.popup());
        }
        if !self.auto_scroll {
            let diameter = 32.;
            let jump = theme::button(container(Icon::ArrowDown.view(16.)).center(diameter))
                .padding(0)
                .style(move |theme, status| {
                    let mut style = secondary(theme, status);
                    style.border.radius = (diameter / 2.).into();
                    style
                })
                .on_press(Message::JumpToLatest);
            chat = chat.push(
                container(footer_tip(jump, "Jump to latest".into()))
                    .padding(iced::Padding::new(8.).bottom(8. + clearance))
                    .center_x(Fill)
                    .align_bottom(Fill),
            );
        }
        let running = self.running();
        if let Some(child) = &session.child {
            use radar_core::agent::subagents::RunStatus;
            let status = self
                .harness
                .as_ref()
                .and_then(|h| {
                    h.subagent_runs(&child.parent_id)
                        .into_iter()
                        .find(|r| r.session_id == session.id)
                })
                .map(|r| r.status);
            let status_color = match status {
                Some(RunStatus::Running) => colors.accent,
                Some(RunStatus::Completed) => colors.success,
                Some(RunStatus::Failed | RunStatus::Interrupted) => colors.danger,
                Some(RunStatus::Cancelled) => colors.warning,
                None => colors.muted,
            };
            let header = widget::responsive(move |size| {
                let compact = size.width < 640.;
                let mut back = row![Icon::ArrowLeft.view(12.)]
                    .spacing(8)
                    .align_y(iced::Center);
                if !compact {
                    back = back.push(text("Back to main agent").size(12));
                }
                let back = theme::button(container(back).center_y(32))
                    .padding([0, 8])
                    .on_press(Message::Select(child.parent_id.clone()))
                    .style(theme::text_button);
                let title: Element<'_, Message> = if compact {
                    space().width(Fill).into()
                } else {
                    let title = format!("{} · {}", child.profile.label(), session.title);
                    container(crate::ellipsized_text::shrinking_ellipsized_text(
                        &title, 13., None,
                    ))
                    .center_x(Fill)
                    .into()
                };
                let status = tooltip(
                    container(text("●").size(12).color(status_color))
                        .center_x(24)
                        .center_y(32),
                    text(status.map_or("Ready", RunStatus::label)).size(12),
                    tooltip::Position::Bottom,
                )
                .style(card);
                let mut controls = row![status].spacing(4).align_y(iced::Center);
                if running {
                    let stop =
                        theme::button(container(Icon::Square.view(16.)).center_x(32).center_y(32))
                            .padding(0)
                            .on_press(Message::StopAgent(session.id.clone()))
                            .style(theme::text_button);
                    controls = controls.push(
                        tooltip(stop, text("Stop").size(12), tooltip::Position::Bottom).style(card),
                    );
                }
                let side_width = if compact { 60. } else { 170. };
                row![
                    container(back).width(side_width),
                    title,
                    container(controls).align_right(side_width),
                ]
                .spacing(8)
                .align_y(iced::Center)
                .into()
            })
            .height(32);
            return column![container(header).padding(12).style(panel), chat]
                .width(Fill)
                .height(Fill)
                .into();
        }
        if let Some((id, draft)) = questionnaire {
            let id = id.clone();
            let panel = draft
                .view(
                    self.catalog
                        .settings
                        .spellcheck
                        .enabled
                        .then_some(&self.spellcheck.draft),
                    self.catalog.settings.font_size,
                    self.window_height * 0.65,
                    self.dictation_control(self.dictating_answer()),
                    self.editor_available(),
                    !matches!(
                        self.right_panel,
                        Some(RightPanel::Settings | RightPanel::Notes)
                    ) && !self.search_active
                        && self.find.is_none()
                        && self.modal.is_none()
                        && !self.footer_menu_open
                        && self.worktrees.popup.is_none()
                        && self.context_menu.is_none(),
                )
                .map(move |message| match message.action {
                    questionnaire::Action::Spelling(request) => Message::from(request),
                    questionnaire::Action::Dictate => {
                        Message::Dictate(dictation::Target::Answer(id.clone(), message.question))
                    }
                    questionnaire::Action::FinishDictation => Message::FinishDictation,
                    _ => Message::Questionnaire(id.clone(), message),
                });
            return column![
                chat,
                container(
                    container(panel)
                        .max_width(self.catalog.settings.chat_width)
                        .width(Fill)
                )
                .center_x(Fill)
                .padding([14, 24])
            ]
            .width(Fill)
            .height(Fill)
            .into();
        }
        let mut above_editor = column![];
        if self.file_completion.is_open() && self.file_completion_enabled() {
            above_editor = above_editor
                .push(
                    self.file_completion
                        .view(colors)
                        .map(Message::FileCompletion),
                )
                .push(space().height(10));
        }
        let manual_compaction = self
            .current_session
            .as_ref()
            .is_some_and(|s| s.activity == Activity::ManualCompaction);
        let importing = self.composer_importing();
        let has_input = !self.editor.is_empty() || !self.attachments.is_empty() || importing;
        let control = |icon: Icon, hint: &str, on_press: Option<Message>| {
            let glyph = match icon {
                Icon::LoaderCircle => icon.spinning(16., true),
                _ => icon.view(16.),
            };
            let button = theme::button(glyph)
                .width(TOOLBAR_BUTTON_HEIGHT)
                .height(TOOLBAR_BUTTON_HEIGHT)
                .padding(5)
                .style(if (running || has_input) && matches!(icon, Icon::Mic) {
                    theme::text_button
                } else {
                    theme::composer_action
                })
                .on_press_maybe(on_press.filter(|_| !self.io_busy));
            opaque(footer_tip(button, hint.into()))
        };
        let mut actions = row![].spacing(4);
        let dictation = self.composer_dictation();
        let narrow = dictation.is_some() && self.center_dimensions().1 < 120.;
        let inset = if narrow { 0. } else { TOOLBAR_INSET };
        let toolbar = if let Some(state) = dictation {
            let controls =
                state.controls(Message::FinishDictation, Some(Message::DiscardDictation));
            row![container(controls).padding(iced::Padding::ZERO.left(inset))].spacing(4)
        } else {
            let mut toolbar =
                row![container(opaque(self.model_selector(session, running))).width(Fill)];
            if self.send_after_import.is_some() {
                toolbar = toolbar.push(text("Sending after import…").size(12));
            }
            if !self.sending_message() && self.send_after_import.is_none() && !importing {
                let (hint, message) = match self.dictation_target() {
                    Some(target) => (target.busy_hint(), None),
                    None => (
                        "Dictate",
                        Some(Message::Dictate(dictation::Target::Composer(
                            session.id.clone(),
                        ))),
                    ),
                };
                actions = actions.push(control(Icon::Mic, hint, message));
            }
            toolbar
        };
        let submit = if self.sending_message() {
            Some((Icon::LoaderCircle, "Sending message…", None))
        } else if self.send_after_import.is_some() {
            Some((Icon::LoaderCircle, "Waiting for attachments…", None))
        } else if has_input && dictation.is_none() {
            let (icon, hint) = if manual_compaction {
                (Icon::ArrowUp, "Wait for compaction to finish")
            } else if running {
                (Icon::ArrowRight, "Steer agent")
            } else {
                (Icon::ArrowUp, "Send message")
            };
            let send = (!manual_compaction).then(|| Message::Send(session.id.clone()));
            Some((icon, hint, send))
        } else if running && !has_input && !narrow {
            Some((
                Icon::Square,
                "Stop agent",
                Some(Message::StopAgent(session.id.clone())),
            ))
        } else {
            None
        };
        if let Some((icon, hint, message)) = submit {
            actions = actions.push(control(icon, hint, message));
        }
        let toolbar = toolbar
            .push(actions)
            .align_y(iced::Center)
            .padding(iced::Padding::new(inset).top(0.).bottom(TOOLBAR_INSET));
        let toolbar = mouse_area(toolbar)
            .on_press(Message::FocusComposer)
            .interaction(mouse::Interaction::Text);
        let input = self.composer_editor(&session.id, running && !manual_compaction);
        let editor = container(column![input, toolbar]).style(card);
        let compose = column![above_editor, editor];
        column![chat, self.chat_lane(compose, 0.)]
            .width(Fill)
            .height(Fill)
            .into()
    }
}
impl Drop for App {
    fn drop(&mut self) {
        if let Some(h) = &self.harness {
            h.stop_all();
        }
        if let Some(cancel) = &self.login_cancel {
            cancel.cancel();
        }
        if let Some(path) = &self.smoke_dir {
            let _ = std::fs::remove_dir_all(path);
        }
    }
}
fn compact_tokens(tokens: u64) -> String {
    const SUFFIXES: [&str; 7] = ["", "k", "M", "B", "T", "Q", "Qi"];
    if tokens < 1000 {
        return tokens.to_string();
    }

    let mut unit = 1;
    let mut scale = 1000;
    while tokens / scale >= 1000 {
        unit += 1;
        scale *= 1000;
    }
    let mut decimals = match tokens / scale {
        0..=9 => 2,
        10..=99 => 1,
        _ => 0,
    };
    let step = scale / 10_u64.pow(decimals);
    let mut rounded = tokens / step + u64::from(tokens % step >= step / 2);
    if rounded == 1000 {
        if decimals == 0 {
            return format!("1.00{}", SUFFIXES[unit + 1]);
        }
        rounded /= 10;
        decimals -= 1;
    }
    let suffix = SUFFIXES[unit];
    if decimals == 0 {
        format!("{rounded}{suffix}")
    } else {
        let factor = 10_u64.pow(decimals);
        format!(
            "{}.{:0width$}{suffix}",
            rounded / factor,
            rounded % factor,
            width = decimals as usize,
        )
    }
}
fn text_width(value: &str, size: f32) -> f32 {
    use iced::advanced::text::{Paragraph, Renderer};
    <iced::Renderer as Renderer>::Paragraph::with_text(iced::advanced::Text {
        content: value,
        bounds: iced::Size::INFINITE,
        size: size.into(),
        line_height: text::LineHeight::Absolute((size * 1.3).round().into()),
        font: iced::Font::DEFAULT,
        align_x: Default::default(),
        align_y: iced::alignment::Vertical::Top,
        shaping: text::Shaping::default(),
        wrapping: text::Wrapping::None,
    })
    .min_width()
}
fn footer_separator() -> Element<'static, Message> {
    text("·")
        .size(11)
        .style(theme::muted)
        .width(16)
        .center()
        .into()
}
fn copy_feedback_timer() -> (std::time::Instant, Task<Message>) {
    let until = std::time::Instant::now() + Duration::from_secs(2);
    let timeout = Task::future(async move {
        tokio::time::sleep_until(until.into()).await;
        Message::ClearCopyFeedback(until)
    });
    (until, timeout)
}

fn footer_tip<'a, M: 'a>(content: impl Into<Element<'a, M>>, details: String) -> Element<'a, M> {
    tooltip(
        content,
        container(text(details).size(12)).max_width(440),
        tooltip::Position::Top,
    )
    .gap(6)
    .padding(8)
    .style(footer_surface)
    .into()
}
fn panel_tip<'a>(
    control: impl Into<Element<'a, Message>>,
    label: impl text::IntoFragment<'a>,
    position: tooltip::Position,
) -> Element<'a, Message> {
    panel_tip_with_content(control, text(label).size(12), position)
}

fn panel_tip_with_content<'a>(
    control: impl Into<Element<'a, Message>>,
    content: impl Into<Element<'a, Message>>,
    position: tooltip::Position,
) -> Element<'a, Message> {
    tooltip(control, content, position)
        .gap(6)
        .padding(8)
        .style(|theme| {
            let c = theme::colors(theme);
            container::background(c.background).color(c.text).border(
                iced::border::rounded(theme::RADIUS_CONTROL)
                    .width(theme::BORDER_WIDTH)
                    .color(iced::theme::palette::mix(c.border, c.text, 0.25)),
            )
        })
        .into()
}

fn rail_button<'a>(
    icon: Element<'a, Message>,
    label: &'static str,
    open: bool,
    on_press: impl Into<Option<Message>>,
) -> Element<'a, Message> {
    tooltip(
        theme::button(container(icon).center_x(Fill).center_y(RAIL_BUTTON_SIZE))
            .width(RAIL_BUTTON_SIZE)
            .padding(0)
            .style(if open { secondary } else { theme::text_button })
            .on_press_maybe(on_press.into()),
        text(label).size(12),
        tooltip::Position::Left,
    )
    .style(card)
    .into()
}

fn right_panel_header(title: &str) -> Element<'_, Message> {
    text(title).size(22).width(Fill).into()
}

fn bottom() -> Task<Message> {
    widget::operation::snap_to("chat", scrollable::RelativeOffset::END)
}

fn project_badge_named(path: &Path, name: &str) -> Element<'static, Message> {
    project_badge_sized(path, name, 16.)
}

fn project_badge_sized(path: &Path, name: &str, size: f32) -> Element<'static, Message> {
    let hash = path
        .as_os_str()
        .as_encoded_bytes()
        .iter()
        .fold(0xcbf29ce484222325_u64, |hash, byte| {
            (hash ^ u64::from(*byte)).wrapping_mul(0x100000001b3)
        });
    container(
        text(project_initials(name))
            .size(size / 2.)
            .line_height(text::LineHeight::Absolute((size * 0.625).into())),
    )
    .center_x(size)
    .center_y(size)
    .style(theme::project_badge(hash))
    .into()
}

fn project_initials(name: &str) -> String {
    let mut words = name
        .split(|ch: char| ch.is_whitespace() || ch == '-' || ch == '_')
        .filter(|word| !word.is_empty());
    let Some(first) = words.next() else {
        return String::new();
    };
    let mut letters = first.graphemes(true);
    let start = letters.next().expect("nonempty word");
    let end = words
        .next()
        .map(|word| word.graphemes(true).next().expect("nonempty word"))
        .or_else(|| letters.next_back());
    std::iter::once(start)
        .chain(end)
        .map(str::to_uppercase)
        .collect()
}

fn age(updated: u64) -> String {
    let seconds = radar_core::store::now().saturating_sub(updated);
    if seconds < 60 {
        "now".into()
    } else if seconds < 3600 {
        format!("{}m", seconds / 60)
    } else if seconds < 86400 {
        format!("{}h", seconds / 3600)
    } else {
        format!("{}d", seconds / 86400)
    }
}
#[derive(Debug, PartialEq, Eq)]
enum LinkDestination {
    Web(String),
    File(PathBuf, preview::Mode),
}

fn link_destination(
    destination: &str,
    workspace: Option<&Path>,
) -> Result<LinkDestination, String> {
    if destination.is_empty() {
        return Err("The link destination is empty.".into());
    }
    let url = match url::Url::parse(destination) {
        Ok(url) => url,
        Err(url::ParseError::RelativeUrlWithoutBase) => {
            let base = if Path::new(destination).is_absolute() {
                Path::new("/")
            } else {
                workspace.ok_or("Select a conversation to open project-relative links.")?
            };
            url::Url::from_directory_path(base)
                .map_err(|()| "The conversation project must be an absolute path.")?
                .join(destination)
                .map_err(|error| format!("Invalid link destination: {error}"))?
        }
        Err(error) => return Err(format!("Invalid link destination: {error}")),
    };
    match url.scheme() {
        "http" | "https" => Ok(LinkDestination::Web(url.into())),
        "file" => url
            .to_file_path()
            .map(|path| {
                let mode = url
                    .fragment()
                    .and_then(|f| {
                        if let Some(page) = f.strip_prefix("page=") {
                            page.parse()
                                .ok()
                                .filter(|&n| n > 0)
                                .map(preview::Mode::Page)
                        } else {
                            line_anchor(f).map(preview::Mode::Line)
                        }
                    })
                    .unwrap_or(preview::Mode::Rendered);
                LinkDestination::File(path, mode)
            })
            .map_err(|()| "Only local file:// URLs can be opened.".into()),
        _ => Err("Use a local path, file:// URL, or http/https link.".into()),
    }
}

fn line_anchor(fragment: &str) -> Option<usize> {
    fragment
        .strip_prefix('L')?
        .split('-')
        .next()?
        .parse()
        .ok()
        .filter(|&n| n > 0)
}

fn external(destination: impl Into<OsString>) -> Task<Message> {
    Task::perform(open_external(destination.into()), Message::External)
}

async fn file_manager_request(path: &Path) -> Result<(&Path, &'static str, url::Url), String> {
    let metadata = tokio::fs::metadata(path).await.map_err(|error| {
        format!(
            "Could not access {}: {error}. Check the path.",
            path.display()
        )
    })?;
    let (folder, method) = if metadata.is_dir() {
        (path, "ShowFolders")
    } else {
        (path.parent().expect("absolute file path"), "ShowItems")
    };
    let uri = url::Url::from_file_path(path).expect("absolute file link");
    Ok((folder, method, uri))
}

async fn open_default_folder_app(folder: &Path) -> bool {
    use tokio::process::Command;
    let Ok(output) = Command::new("xdg-mime")
        .args(["query", "default", "inode/directory"])
        .output()
        .await
    else {
        return false;
    };
    let Ok(id) = std::str::from_utf8(&output.stdout) else {
        return false;
    };
    let id = id.trim();
    if !output.status.success() || !id.ends_with(".desktop") {
        return false;
    }
    let uri = url::Url::from_file_path(folder).expect("absolute folder path");
    for launcher in ["gtk-launch", "gtk4-launch"] {
        match Command::new(launcher)
            .args([id, uri.as_str()])
            .status()
            .await
        {
            Ok(status) => return status.success(),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(_) => return false,
        }
    }
    false
}

async fn open_in_file_manager(path: PathBuf) -> Result<(), String> {
    let (folder, method, uri) = file_manager_request(&path).await?;
    if open_default_folder_app(folder).await {
        return Ok(());
    }
    let name = "org.freedesktop.FileManager1";
    let failed = |error| {
        format!(
            "Could not open the default folder app or reach the file manager: {error}. Open {} manually.",
            folder.display()
        )
    };
    zbus::Connection::session()
        .await
        .map_err(failed)?
        .call_method(
            Some(name),
            "/org/freedesktop/FileManager1",
            Some(name),
            method,
            &(vec![uri.as_str()], ""),
        )
        .await
        .map_err(failed)?;
    Ok(())
}

async fn open_external(destination: OsString) -> Result<(), String> {
    let mut failures = Vec::new();
    for (program, subcommand) in [("gio", Some("open")), ("xdg-open", None)] {
        match tokio::process::Command::new(program)
            .args(subcommand)
            .arg(&destination)
            .status()
            .await
        {
            Ok(status) if status.success() => return Ok(()),
            Ok(status) => failures.push(format!("{program} failed ({status})")),
            Err(error) => failures.push(format!("Could not launch {program}: {error}")),
        }
    }
    Err(format!(
        "{}. Open {} manually, or check its default application.",
        failures.join("; "),
        destination.to_string_lossy()
    ))
}

fn model_icon(model: &radar_core::models::Model, colors: &theme::Colors) -> widget::Text<'static> {
    let (mark, color) = match *model {
        radar_core::models::ASTRA => ("✦", colors.accent),
        radar_core::models::SOL => ("☼", colors.warning),
        radar_core::models::TERRA => ("◎", colors.success),
        radar_core::models::LUNA => ("☾", colors.accent),
        _ => ("·", colors.muted),
    };
    text(mark).size(16).color(color)
}

fn effort_name(effort: &str) -> &'static str {
    match effort {
        "none" => "None",
        "low" => "Low",
        "medium" => "Medium",
        "high" => "High",
        "xhigh" => "Extra High",
        "max" => "Max",
        PERSISTENT => "Persistent",
        _ => unreachable!("catalog effort"),
    }
}

#[derive(Clone)]
struct WindowFocus(Arc<tokio::sync::watch::Sender<bool>>);

impl std::hash::Hash for WindowFocus {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        std::ptr::hash(Arc::as_ptr(&self.0), state);
    }
}
impl WindowFocus {
    fn get(&self) -> bool {
        *self.0.borrow()
    }

    async fn wait(&self, foreground: Duration, background: Duration) {
        let start = tokio::time::Instant::now();
        let mut focus = self.0.subscribe();
        loop {
            let delay = if *focus.borrow_and_update() {
                foreground
            } else {
                background
            };
            tokio::select! {
                _ = tokio::time::sleep_until(start + delay) => return,
                _ = focus.changed() => {}
            }
        }
    }
}

#[derive(Clone)]
struct Updates(Arc<Harness>);
impl std::hash::Hash for Updates {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        std::ptr::hash(Arc::as_ptr(&self.0), state);
    }
}
#[derive(Clone, Default)]
struct PlaybackWake(Arc<tokio::sync::Notify>);

impl std::hash::Hash for PlaybackWake {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        std::ptr::hash(Arc::as_ptr(&self.0), state);
    }
}

fn updates(data: &(Updates, PlaybackWake)) -> iced::futures::stream::BoxStream<'static, Message> {
    let (Updates(harness), PlaybackWake(wake)) = data.clone();
    let mut changes = harness.subscribe();
    changes.mark_changed();
    Box::pin(iced::stream::channel(
        1,
        async move |mut output: iced::futures::channel::mpsc::Sender<Message>| {
            loop {
                tokio::select! {
                    biased;
                    _ = wake.notified() => {}
                    result = changes.changed() => if result.is_err() { break; }
                }
                changes.borrow_and_update();
                if output.send(Message::Changed).await.is_err() {
                    break;
                }
                tokio::time::sleep(streaming::INTERVAL).await;
            }
        },
    ))
}

fn paste_key(event: &text_editor::KeyPress) -> bool {
    matches!(event.status, text_editor::Status::Focused { .. })
        && paste_shortcut(&event.key, event.physical_key, event.modifiers)
}

pub(crate) fn paste_shortcut(
    key: &keyboard::Key,
    physical: keyboard::key::Physical,
    modifiers: keyboard::Modifiers,
) -> bool {
    (modifiers.command() && !modifiers.alt() && key.to_latin(physical) == Some('v'))
        || (modifiers == keyboard::Modifiers::SHIFT
            && *key == keyboard::Key::Named(keyboard::key::Named::Insert))
}

fn composer_key_binding(
    owner: &str,
    event: text_editor::KeyPress,
) -> Option<text_editor::Binding<Message>> {
    if let Some(direction) = Direction::from_key_press(&event) {
        return Some(text_editor::Binding::Custom(Message::ComposerHistory(
            direction,
        )));
    }
    if questionnaire::word_delete(&event) {
        return Some(text_editor::Binding::Custom(Message::DeletePreviousWord));
    }
    if matches!(event.status, text_editor::Status::Focused { .. }) {
        if event.key == keyboard::Key::Named(keyboard::key::Named::Tab)
            && matches!(
                event.modifiers,
                keyboard::Modifiers::NONE | keyboard::Modifiers::SHIFT
            )
        {
            let edit = if event.modifiers.shift() {
                text_editor::Edit::Unindent
            } else {
                text_editor::Edit::Indent
            };
            return Some(text_editor::Binding::Custom(Message::Editor(
                text_editor::Action::Edit(edit),
            )));
        }
        if paste_key(&event) {
            return Some(text_editor::Binding::Custom(Message::Paste));
        }
        if event.key == keyboard::Key::Named(keyboard::key::Named::Enter)
            && !event.modifiers.shift()
        {
            return Some(text_editor::Binding::Custom(
                if event.modifiers.is_empty() {
                    Message::ComposerEnter(owner.to_owned())
                } else {
                    Message::Send(owner.to_owned())
                },
            ));
        }
    }
    text_editor::Binding::from_key_press(event)
}

fn tool_actions(
    entry: &str,
    raw: bool,
    stop: Option<(&str, ToolStop)>,
) -> Element<'static, Message> {
    let mut actions = row![
        theme::button(
            row![chevron_icon(raw), text("Raw input").size(11)]
                .spacing(6)
                .align_y(iced::Center)
        )
        .padding([2, 0])
        .style(theme::text_button)
        .on_press(Message::ToggleToolRaw(entry.to_owned()))
    ]
    .align_y(iced::Center);
    if let Some((session, state)) = stop {
        let available = state == ToolStop::Available;
        actions = actions.push(space().width(Fill)).push(
            theme::button(text(if available { "Stop" } else { "Stopping…" }).size(11))
                .padding([2, 6])
                .style(theme::text_button)
                .on_press_maybe(available.then(|| Message::StopTool {
                    session: session.to_owned(),
                    entry: entry.to_owned(),
                })),
        );
    }
    actions.into()
}

fn tool_reference(id: &str, parent: Option<&str>) -> String {
    match parent {
        Some(parent) => format!("Code execution: {parent}"),
        None => format!("Call: {id}"),
    }
}

fn window_events() -> Subscription<Message> {
    iced::event::listen_with(|event, _, _| match event {
        iced::Event::Keyboard(keyboard::Event::KeyPressed { .. })
        | iced::Event::Window(
            window::Event::Resized(_)
            | window::Event::Rescaled(_)
            | window::Event::Focused
            | window::Event::Unfocused
            | window::Event::CloseRequested
            | window::Event::FileDropped(_),
        ) => Some(Message::Event(event)),
        _ => None,
    })
}

#[cfg(test)]
mod tests;
