use crate::{
    image_tools::ImageTools,
    media::{Output, Part},
    output::{OutputBuffer, character_budget},
    shell::{CommandStatus, Shell},
    store::id,
};
use anyhow::{Context as _, Result, bail};
use rquickjs::{Context, Function, Module, Runtime, Value as JsValue};
use serde::Deserialize;
use serde_json::{Value, json};
use std::sync::atomic::{AtomicBool, Ordering};
use std::{
    collections::HashMap,
    sync::{Arc, LazyLock, Mutex},
    thread,
    time::Duration,
};
use tokio::sync::Semaphore;
use tokio_util::sync::CancellationToken;

const CELL_LIMIT: u32 = 32;
const WORKER_LIMIT: u32 = 64;
const OUTPUT_LIMIT: usize = 4 * 1024 * 1024;

pub const GRAMMAR: &str = "\nstart: pragma_source | plain_source\npragma_source: PRAGMA_LINE NEWLINE SOURCE\nplain_source: SOURCE\n\nPRAGMA_LINE: /[ \\t]*\\/\\/ @exec:[^\\r\\n]*/\nNEWLINE: /\\r?\\n/\nSOURCE: /[\\s\\S]+/\n";
mod apply_patch;
mod catalog;
mod live;
mod video;
pub(crate) use live::Calls;
#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub enum ToolStop {
    Available,
    Stopping,
}
use catalog::Capabilities;

pub fn tools(child: bool, workspace: &std::path::Path, model: &str) -> Value {
    tool_catalog(Capabilities::conversation(child, model), workspace)
        .request
        .clone()
}

struct ToolCatalog {
    shell: String,
    request: Value,
    definitions: String,
    names: Vec<&'static str>,
}

fn tool_catalog(capabilities: Capabilities, workspace: &std::path::Path) -> Arc<ToolCatalog> {
    static CACHE: LazyLock<Mutex<HashMap<Capabilities, Arc<ToolCatalog>>>> =
        LazyLock::new(Mutex::default);
    let shell = catalog::cached_shell_description(workspace);
    let mut cache = CACHE.lock().expect("tool catalog cache");
    if let Some(catalog) = cache.get(&capabilities)
        && catalog.shell == shell
    {
        return catalog.clone();
    }
    let definitions = catalog::definitions(capabilities, shell.clone());
    let description = catalog::description(DESCRIPTION, &definitions);
    let request = json!([
        {"type":"custom","name":"exec","description":description,"format":{"type":"grammar","syntax":"lark","definition":GRAMMAR}},
        {"type":"function","name":"wait","description":"Retrieve new output from a running exec cell or terminate it.","strict":false,"parameters":{"type":"object","properties":{"cell_id":{"type":"string","description":"Identifier of the running exec cell."},"yield_time_ms":{"type":"number","description":"Wait before yielding more output. Defaults to 10000 ms."},"max_tokens":{"type":"number","description":"Output token budget for this wait call. Defaults to 10000 tokens."},"terminate":{"type":"boolean","description":"True stops the running exec cell; false or omitted waits for output."}},"required":["cell_id"],"additionalProperties":false}}
    ]);
    let catalog = Arc::new(ToolCatalog {
        shell,
        request,
        definitions: serde_json::to_string(&definitions).expect("serializable tool schemas"),
        names: definitions.iter().map(|tool| tool.name).collect(),
    });
    cache.insert(capabilities, catalog.clone());
    catalog
}
const DESCRIPTION: &str = r#"Run JavaScript tool calls in a fresh async QuickJS module; no Node, filesystem, network or console APIs.
Only emitted output is returned. Await tool calls; unawaited work ends with the cell. Independent calls can use Promise.all.
Optional first line: // @exec: {"yield_time_ms": 10000, "max_output_tokens": 10000}
Shell calls return buffered text to JavaScript by default. Set shell max_output_tokens to limit it. Filter large results before text(); @exec max_output_tokens separately limits what the cell emits inline.
Saved output: previews are partial; read selected lines or search the complete file under /tmp. Shell output_file, output_bytes and output_reason identify spills. For non_utf8 inspect raw bytes or decode explicitly; raising the budget will not help. wait does not replay output.
Shell calls resolve with output and exit_code (even nonzero) or a running session_id. Poll with write_stdin; use wait for a running cell_id.
Globals:
- text(value): emit text or JSON.
- image(value), audio(value): emit a base64 data URL, URL object or MCP media block. For local audio on audio-capable models use audio({path:"clip.wav"}) (WAV, MP3, M4A, audio WebM or Ogg, up to 20 min and 50 MiB encoded).
- generatedImage(result): emit an image tool result and its output hint.
- content(blockOrIterable): emit MCP text/image/audio/resource/resource_link blocks.
- notify(value): emit an immediate notification.
- yield_control(): yield current output without ending the cell.
- store(key, value), load(key): share serializable values across cells until app exit.
- setTimeout(callback, delayMs), clearTimeout(id): schedule/cancel callbacks; timers alone do not keep cells alive.
- exit(): end the cell.
- ALL_TOOLS: available nested tool definitions.
Use media helpers, not text, for image/audio results. Reply images use ![description](path)."#;

#[derive(Clone, Debug)]
pub struct ToolEvent {
    pub cancelled: bool,
    pub id: String,
    pub parent: String,
    pub name: String,
    pub input: String,
    pub output: Option<String>,
    pub failed: bool,
    pub media: Vec<crate::media::Media>,
    pub web: Option<crate::web_search::Metadata>,
}
#[derive(Clone, Debug)]
pub enum Event {
    Tool(ToolEvent),
    SoundTask {
        id: String,
        task_id: String,
    },
    PostQuestion {
        id: String,
        parent: String,
        input: String,
        cancel: CancellationToken,
    },
    ExecutionStatus {
        id: String,
        status: crate::shell::CommandStatus,
    },
    Notification {
        parent: String,
        text: String,
    },
}
impl Event {
    fn tool_started(id: &str, parent: &str, name: &str, input: &str) -> Self {
        Self::Tool(ToolEvent {
            id: id.into(),
            parent: parent.into(),
            name: name.into(),
            input: input.into(),
            output: None,
            cancelled: false,
            failed: false,
            media: vec![],
            web: None,
        })
    }
}
pub type Delegation =
    Arc<dyn Fn(&str, &str, &str, &CancellationToken) -> Result<String> + Send + Sync>;
pub type Observer = Arc<dyn Fn(Event) -> Result<()> + Send + Sync>;
#[derive(Default)]
struct State {
    output: OutputBuffer,
    parts: Vec<BufferedPart>,
    done: bool,
    collected: bool,
    error: Option<String>,
    yielded: bool,
}
enum BufferedPart {
    Text(OutputBuffer),
    Media(crate::media::Media),
}
struct Cell {
    calls: Option<Arc<Calls>>,
    state: Arc<(Mutex<State>, tokio::sync::Notify)>,
    cancel: CancellationToken,
    observing: AtomicBool,
}
#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct Pragma {
    yield_time_ms: Option<u64>,
    max_output_tokens: Option<usize>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Wait {
    cell_id: String,
    yield_time_ms: Option<u64>,
    max_tokens: Option<usize>,
    terminate: Option<bool>,
}
#[derive(Default)]
struct Stored {
    values: HashMap<String, String>,
    bytes: usize,
}
pub(crate) struct AppTools {
    pub apps: crate::auth::apps::Apps,
    pub media: Arc<crate::media::MediaStore>,
    pub workspace: std::path::PathBuf,
    pub root: std::path::PathBuf,
}

pub struct CodeMode {
    services: Services,
    cells: Mutex<HashMap<String, Arc<Cell>>>,
    stored: Arc<Mutex<Stored>>,
    observer: Observer,
    workers: Arc<Semaphore>,
    active_cells: Arc<Semaphore>,
}
impl CodeMode {
    pub fn new(shell: Arc<Shell>, observer: Observer) -> Self {
        Self::with_tools(shell, observer, None, true)
    }
    pub fn with_tools(
        shell: Arc<Shell>,
        observer: Observer,
        delegation: Option<Delegation>,
        editing: bool,
    ) -> Self {
        Self {
            services: Services {
                shell,
                delegation,
                editing,
                images: None,
                apps: None,
                web: None,
                browser: None,
            },
            cells: Mutex::new(HashMap::new()),
            stored: Arc::new(Mutex::new(Stored::default())),
            observer,
            workers: Arc::new(Semaphore::new(WORKER_LIMIT as usize)),
            active_cells: Arc::new(Semaphore::new(CELL_LIMIT as usize)),
        }
    }
    pub fn with_images(mut self, images: Arc<ImageTools>) -> Self {
        self.services.images = Some(images);
        self
    }
    pub(crate) fn with_apps(mut self, apps: Option<Arc<AppTools>>) -> Self {
        self.services.apps = apps;
        self
    }
    pub(crate) fn with_browser(mut self, browser: Option<crate::browser::AgentTab>) -> Self {
        self.services.browser = browser;
        self
    }
    pub(crate) fn with_web(mut self, web: Arc<crate::web_search::WebSearch>) -> Self {
        self.services.web = Some(web);
        self
    }
    pub(crate) fn media_lifecycle(&self) -> Option<std::sync::MutexGuard<'_, bool>> {
        self.services.images.as_ref().map(|i| i.media.lifecycle())
    }
    #[cfg(test)]
    pub fn exec(&self, source: &str, parent: &str, cancel: &CancellationToken) -> Result<String> {
        self.exec_output(source, parent, cancel)
            .map(|o| o.summary())
    }
    pub fn exec_output(
        &self,
        source: &str,
        parent: &str,
        cancel: &CancellationToken,
    ) -> Result<Output> {
        self.exec_cell(source, parent, cancel, None)
    }
    pub(crate) fn invoke(
        &self,
        name: &str,
        input: &str,
        id: &str,
        cancel: &CancellationToken,
        calls: &Arc<Calls>,
    ) -> Result<Output> {
        match name {
            "exec" => self.exec_cell(input, id, cancel, Some(calls)),
            "wait" => {
                let stop = CancellationToken::new();
                let _live = calls.register(id.to_owned(), &stop);
                self.wait_cell(input, cancel, &stop)
            }
            _ => bail!("Unknown code-mode tool {name}; use exec or wait"),
        }
    }
    fn exec_cell(
        &self,
        source: &str,
        parent: &str,
        cancel: &CancellationToken,
        calls: Option<&Arc<Calls>>,
    ) -> Result<Output> {
        if cancel.is_cancelled() {
            bail!("Execution cancelled");
        }
        let (pragma, code) = parse(source)?;
        let mut cells = self.cells.lock().expect("cell lock");
        if cancel.is_cancelled() {
            bail!("Execution cancelled");
        }
        if cells.len() >= CELL_LIMIT as usize {
            bail!("Too many open cells. Wait for or terminate existing cells.");
        }
        let active = self
            .active_cells
            .clone()
            .try_acquire_owned()
            .context("Previous cells are still finishing; retry shortly")?;
        let cell_id = id();
        let cell = Arc::new(Cell {
            calls: calls.cloned(),
            state: Arc::new((Mutex::new(State::default()), tokio::sync::Notify::new())),
            cancel: cancel.child_token(),
            observing: AtomicBool::new(false),
        });
        cells.insert(cell_id.clone(), cell.clone());
        drop(cells);
        let live = if let Some(calls) = calls {
            if let Err(error) = (self.observer)(Event::ExecutionStatus {
                id: parent.to_owned(),
                status: CommandStatus::Running,
            }) {
                self.cells.lock().expect("cell lock").remove(&cell_id);
                return Err(error);
            }
            Some(calls.register(parent.to_owned(), &cell.cancel))
        } else {
            None
        };
        let services = self.services.clone();
        let stored = self.stored.clone();
        let observer = self.observer.clone();
        let parent_id = parent.to_owned();
        let worker = cell.clone();
        let workers = self.workers.clone();
        let tracked = live.is_some();
        if let Err(error) = thread::Builder::new().spawn(move || {
            let _active = active;
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                run_cell(
                    code,
                    services,
                    stored,
                    observer.clone(),
                    parent_id.clone(),
                    workers,
                    &worker,
                )
            }))
            .unwrap_or_else(|_| Err(anyhow::anyhow!("Code cell panicked")));
            let status = if result.is_ok() {
                CommandStatus::Succeeded
            } else if worker.cancel.is_cancelled() {
                CommandStatus::Interrupted
            } else {
                CommandStatus::Failed
            };
            drop(live);
            let mut state = worker.state.0.lock().expect("cell state");
            if let Err(error) = result {
                state.error = Some(format!("{error:#}"));
            }
            state.done = true;
            worker.state.1.notify_waiters();
            drop(state);
            if tracked
                && let Err(error) = observer(Event::ExecutionStatus {
                    id: parent_id,
                    status,
                })
            {
                eprintln!("Could not record code cell exit: {error:#}");
            }
        }) {
            self.cells.lock().expect("cell lock").remove(&cell_id);
            if tracked {
                let _ = (self.observer)(Event::ExecutionStatus {
                    id: parent.to_owned(),
                    status: CommandStatus::Failed,
                });
            }
            return Err(error).context("Start code cell worker thread");
        }
        self.observe(
            &cell_id,
            cell,
            pragma.yield_time_ms.unwrap_or(10_000),
            pragma
                .max_output_tokens
                .unwrap_or(crate::output::DEFAULT_OUTPUT_TOKENS),
            cancel,
            &CancellationToken::new(),
        )
    }
    #[cfg(test)]
    pub fn wait(&self, args: &str, cancel: &CancellationToken) -> Result<String> {
        self.wait_output(args, cancel).map(|o| o.summary())
    }
    pub fn wait_output(&self, args: &str, cancel: &CancellationToken) -> Result<Output> {
        self.wait_cell(args, cancel, &CancellationToken::new())
    }
    fn wait_cell(
        &self,
        args: &str,
        cancel: &CancellationToken,
        stop: &CancellationToken,
    ) -> Result<Output> {
        let args: Wait = serde_json::from_str(args)?;
        let cell = self
            .cells
            .lock()
            .expect("cell lock")
            .get(&args.cell_id)
            .cloned()
            .context("Unknown or already closed cell")?;
        if args.terminate.unwrap_or(false) {
            cell.cancel.cancel();
        }
        self.observe(
            &args.cell_id,
            cell,
            args.yield_time_ms.unwrap_or(10_000),
            args.max_tokens
                .unwrap_or(crate::output::DEFAULT_OUTPUT_TOKENS),
            cancel,
            stop,
        )
    }
    fn observe(
        &self,
        id: &str,
        cell: Arc<Cell>,
        ms: u64,
        tokens: usize,
        cancel: &CancellationToken,
        stop_wait: &CancellationToken,
    ) -> Result<Output> {
        anyhow::ensure!(
            !cell.observing.swap(true, Ordering::AcqRel),
            "Cell {id} is already being waited on"
        );
        let _observing = scopeguard::guard(&cell.observing, |flag| {
            flag.store(false, Ordering::Release);
        });
        let interrupted = self.services.shell.runtime().block_on(async {
            let mut deadline = tokio::time::Instant::now() + Duration::from_millis(ms.min(300_000));
            let mut interrupted = false;
            loop {
                let notified = cell.state.1.notified();
                {
                    let state = cell.state.0.lock().expect("cell state");
                    if state.done || (!interrupted && state.yielded) {
                        break;
                    }
                }
                tokio::select! {
                    biased;
                    _ = cancel.cancelled(), if !interrupted => {
                        cell.cancel.cancel();
                        interrupted = true;
                        deadline = tokio::time::Instant::now() + Duration::from_secs(2);
                    }
                    _ = stop_wait.cancelled(), if !interrupted => break,
                    _ = tokio::time::sleep_until(deadline) => break,
                    _ = notified => {}
                }
            }
            interrupted
        });
        let mut state = cell.state.0.lock().expect("cell state");
        if stop_wait.is_cancelled() && !interrupted {
            bail!("Wait stopped. Use wait with cell_id {id} to collect remaining output.");
        }
        anyhow::ensure!(!state.collected, "Cell result was already collected");
        let mut budget = character_budget(tokens);
        let mut pending = Vec::new();
        for part in &mut state.parts {
            pending.push(match part {
                BufferedPart::Text(buffer) => {
                    let text = buffer.prepare_read(budget).with_context(|| {
                        format!("Could not return cell output; retry wait with cell_id {id}")
                    })?;
                    budget = budget.saturating_sub(text.chars().count());
                    Part::InputText { text }
                }
                BufferedPart::Media(media) => Part::RadarMedia {
                    media: media.clone(),
                },
            });
        }
        let output = state.output.prepare_read(budget).with_context(|| {
            format!("Could not return cell output; retry wait with cell_id {id}")
        })?;
        if !output.is_empty() {
            pending.push(Part::InputText { text: output });
        }
        state.yielded = false;
        state.parts.clear();
        state.output = OutputBuffer::default();
        let done = state.done;
        let failed = interrupted || state.error.is_some();
        let status = if done {
            state.collected = true;
            match &state.error {
                Some(e) => format!(
                    "Script failed: {}",
                    crate::output::preserve_text(e, character_budget(tokens))
                ),
                None if interrupted => "Script cancelled".into(),
                None => "Script completed".into(),
            }
        } else {
            format!("Script running with cell ID {id}")
        };
        drop(state);
        if done {
            self.cells.lock().expect("cell lock").remove(id);
        }
        let mut parts = vec![Part::InputText {
            text: format!("{status}\nOutput:"),
        }];
        parts.extend(pending);
        Ok(Output {
            parts,
            failed,
            cell_id: Some(id.to_owned()),
        })
    }

    pub(crate) fn shell(&self) -> &Shell {
        &self.services.shell
    }
    pub(crate) fn cells_executing(&self) -> bool {
        self.active_cells.available_permits() < CELL_LIMIT as usize
            || self.workers.available_permits() < WORKER_LIMIT as usize
    }
    pub(crate) async fn settle_stopped_calls(&self) {
        let _cells = self
            .active_cells
            .acquire_many(CELL_LIMIT)
            .await
            .expect("cell slots");
        let _workers = self
            .workers
            .acquire_many(WORKER_LIMIT)
            .await
            .expect("worker slots");
    }
    pub fn is_executing(&self) -> bool {
        self.cells_executing() || self.shell().is_executing()
    }
    pub fn has_work(&self) -> bool {
        !self.cells.lock().expect("cell lock").is_empty()
            || self.services.shell.has_work()
            || !self.stored.lock().expect("store lock").values.is_empty()
    }
    pub fn stop_all(&self) {
        for cell in self.cells.lock().expect("cell lock").values() {
            cell.cancel.cancel();
        }
        self.services.shell.stop_all();
    }
}
impl Drop for CodeMode {
    fn drop(&mut self) {
        self.stop_all();
    }
}
fn parse(source: &str) -> Result<(Pragma, String)> {
    if source.trim().is_empty() {
        bail!("exec expects non-empty raw JavaScript, not JSON or Markdown fences");
    }
    let (first, rest) = source.split_once('\n').unwrap_or((source, ""));
    if let Some(pragma) = first.trim_start().strip_prefix("// @exec:") {
        if rest.trim().is_empty() {
            bail!("Execution pragma must be followed by JavaScript");
        }
        Ok((serde_json::from_str(pragma)?, rest.into()))
    } else {
        Ok((Pragma::default(), source.into()))
    }
}
#[derive(Clone)]
struct Services {
    browser: Option<crate::browser::AgentTab>,
    shell: Arc<Shell>,
    delegation: Option<Delegation>,
    editing: bool,
    images: Option<Arc<ImageTools>>,
    apps: Option<Arc<AppTools>>,
    web: Option<Arc<crate::web_search::WebSearch>>,
}
struct Completion {
    id: String,
    output: String,
    failed: bool,
    on_stop: Option<(CancellationToken, Observer, String)>,
}
impl Drop for Completion {
    fn drop(&mut self) {
        if let Some((stop, notify, parent)) = self.on_stop.take()
            && stop.is_cancelled()
            && let Err(error) = notify(Event::Notification {
                parent,
                text: format!(
                    "Shell result retained from stopped cell (call {}):\n{}",
                    self.id, self.output
                ),
            })
        {
            eprintln!("Could not checkpoint recovered shell result: {error:#}");
        }
    }
}

fn run_cell(
    code: String,
    Services {
        browser,
        shell,
        delegation,
        editing,
        images,
        apps,
        web,
    }: Services,
    stored: Arc<Mutex<Stored>>,
    observer: Observer,
    parent: String,
    workers: Arc<Semaphore>,
    cell: &Cell,
) -> Result<()> {
    let executor = shell.runtime().clone();
    let runtime = Runtime::new().map_err(|e| anyhow::anyhow!("{e}"))?;
    runtime.set_memory_limit(256 * 1024 * 1024);
    runtime.set_max_stack_size(1024 * 1024);
    let cancel = cell.cancel.clone();
    let exited = Arc::new(AtomicBool::new(false));
    let interrupt_exit = exited.clone();
    runtime.set_interrupt_handler(Some(Box::new(move || {
        cancel.is_cancelled() || interrupt_exit.load(Ordering::Relaxed)
    })));
    let context = Context::full(&runtime).map_err(|e| anyhow::anyhow!("{e}"))?;
    let result = context.with(|ctx| -> Result<()> {
        let exit = exited.clone();
        ctx.globals()
            .set(
                "__exit",
                Function::new(ctx.clone(), move || {
                    exit.store(true, Ordering::Relaxed);
                }),
            )
            .map_err(js_error)?;
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<Completion>();
        let notify_observer = observer.clone();
        let notify_parent = parent.clone();
        ctx.globals()
            .set(
                "__notify",
                Function::new(ctx.clone(), move |text: String| -> rquickjs::Result<()> {
                    notify_observer(Event::Notification {
                        parent: notify_parent.clone(),
                        text,
                    }).map_err(|e| rquickjs::Error::new_from_js_message("notify","storage",e.to_string()))
                }),
            )
            .map_err(js_error)?;
        let state = cell.state.clone();
        ctx.globals()
            .set(
                "__text",
                Function::new(ctx.clone(), move |value: String, immediate: bool| {
                    let mut s = state.0.lock().expect("cell state");
                    if !value.is_empty() {
                        if !s.output.is_empty() {
                            s.output.append(b"\n", OUTPUT_LIMIT);
                        }
                        s.output.append(value.as_bytes(), OUTPUT_LIMIT);
                    }
                    if immediate {
                        s.yielded = true;
                    }
                    state.1.notify_waiters();
                }),
            )
            .map_err(js_error)?;
        let media_state=cell.state.clone();
        let media_tools=images.clone();
        let workspace = shell.cwd().to_owned();
        ctx.globals().set("__media", Function::new(ctx.clone(), move |value:String,audio:bool,local:bool|->rquickjs::Result<()> {
            let result=(||->Result<()> {
                if media_state.0.lock().expect("cell state").parts.iter().filter(|p|matches!(p,BufferedPart::Media(_))).count()>=64 {bail!("64 media items already emitted; yield or complete this cell before emitting more");}
                let tools=media_tools.as_ref().context("Media storage is unavailable in this runtime")?;
                let media=if local {
                    tools.media.audio(&crate::media::read(&workspace.join(value))?, None)?
                } else {
                    tools.media.from_url(&value,audio)?
                };
                if audio && !tools.audio_supported()? {bail!("This chat model does not support audio input. Audio was preserved at {}; use text or select a model that supports audio.",media.path.display());}
                let mut state=media_state.0.lock().expect("cell state");
                if !state.output.is_empty() {let buffer=std::mem::take(&mut state.output);state.parts.push(BufferedPart::Text(buffer));}
                let note=crate::image_tools::animation_notice(&media);
                state.parts.push(BufferedPart::Media(media));
                if !note.is_empty() {state.output.append(note.as_bytes(),OUTPUT_LIMIT);}
                media_state.1.notify_waiters();
                Ok(())
            })();
            result.map_err(|e|rquickjs::Error::new_from_js_message("media","output",format!("{e:#}")))
        })).map_err(js_error)?;
        let save = stored.clone();
        ctx.globals()
            .set(
                "__store",
                Function::new(
                    ctx.clone(),
                    move |key: String, value: String| -> rquickjs::Result<()> {
                        let mut stored = save.lock().expect("store lock");
                        let existing = stored.values.get(&key).map_or(0, |value| key.len()+value.len());
                        let size=stored.bytes-existing+key.len()+value.len();
                        if size > 16 * 1024 * 1024 {
                            return Err(rquickjs::Error::new_from_js_message(
                                "value",
                                "store",
                                "Session store exceeds 16 MiB; store smaller values",
                            ));
                        }
                        stored.bytes=size;
                        stored.values.insert(key, value);
                        Ok(())
                    },
                ),
            )
            .map_err(js_error)?;
        ctx.globals()
            .set(
                "__load",
                Function::new(ctx.clone(), move |key: String| -> Option<String> {
                    stored.lock().expect("store lock").values.get(&key).cloned()
                }),
            )
            .map_err(js_error)?;
        let catalog = tool_catalog(Capabilities {
            browser: browser.is_some() && images.is_some(),
            editing,
            delegation: delegation.is_some(),
            web: web.is_some(),
            questionnaires: delegation.is_some(),
            images: images.is_some(),
            image_generation: images.as_ref().is_some_and(|i| i.generation),
            sound: apps.is_some(),
            video: apps.is_some() && images.as_ref().expect("app media").audio_supported()?,
        }, shell.cwd());
        ctx.globals().set("__tools", catalog.definitions.as_str()).map_err(js_error)?;
        let stop = cell.cancel.clone();
        let cancellation = stop.child_token();
        let _end_native = cancellation.clone().drop_guard();
        let calls = cell.calls.clone();
        ctx.globals()
            .set(
                "__call",
                Function::new(
                    ctx.clone(),
                    move |name: String, args: String| -> rquickjs::Result<String> {
                        if !catalog.names.contains(&name.as_str()) {
                            return Err(rquickjs::Error::new_from_js_message(
                                "name",
                                "tool",
                                "Unknown nested tool",
                            ));
                        }
                        let permit = workers.clone().try_acquire_owned().map_err(|_| rquickjs::Error::new_from_js_message(
                                "call",
                                "tool",
                                "64 nested calls already active; await them before starting more",
                            ))?;
                        let id = id();
                        let request = id.clone();
                        let shell = shell.clone();
                        let delegation = delegation.clone();
                        let images = images.clone();
                        let apps = apps.clone();
                        let browser = browser.clone();
                        let web = web.clone();
                        let tx = tx.clone();
                        let observer = observer.clone();
                        let token = if name == "exec_command" {
                            CancellationToken::new()
                        } else {
                            cancellation.child_token()
                        };
                        let mut live = calls.as_ref().map(|calls| calls.register(request.clone(), &token));
                        let cancellation = cancellation.clone();
                        let parent = parent.clone();
                        let on_stop = matches!(name.as_str(), "exec_command" | "write_stdin")
                            .then(|| (stop.clone(), observer.clone(), parent.clone()));
                        if name == "ask_user_async" {
                            shell.runtime().spawn_blocking(move || {
                                let _permit = permit;
                                let _live = live;
                                let result = observer(Event::PostQuestion {
                                    id: request.clone(),
                                    parent,
                                    input: args,
                                    cancel: token,
                                });
                                let failed = result.is_err();
                                let output = match result {
                                    Ok(()) => crate::questionnaire::Pending::ACCEPTED.to_owned(),
                                    Err(error) => format!("{error:#}"),
                                };
                                let _ = tx.send(Completion {
                                    id: request,
                                    output,
                                    failed,
                                    on_stop: None,
                                });
                            });
                            return Ok(id);
                        }
                        if matches!(
                            name.as_str(),
                            "browser" | "web__run" | "view_image" | "image_gen__imagegen"
                        ) || name.starts_with("sound__") || name.starts_with("video_understanding__") {
                            let runtime = shell.runtime().clone();
                            runtime.spawn(async move {
                                let _permit = permit;
                                let start_event = Event::tool_started(&request, &parent, &name, &args);
                                let start_observer = observer.clone();
                                let started = tokio::task::spawn_blocking(move || start_observer(start_event))
                                    .await
                                    .map_err(anyhow::Error::from)
                                    .and_then(|r| r);
                                let mut attachments = Vec::new();
                                let mut web_metadata = None;
                                let mut display = None;
                                let result = match started {
                                    Err(error) => Err(error),
                                    Ok(()) if token.is_cancelled() || cancellation.is_cancelled() => {
                                        Err(anyhow::anyhow!("Tool call cancelled before dispatch"))
                                    }
                                    Ok(()) => match name.as_str() {
                                        "browser" => {
                                            match browser
                                                .as_ref()
                                                .expect("validated browser")
                                                .call(&args, &token)
                                                .await
                                            {
                                                Ok((mut value, png)) => {
                                                    if value.get("nodes").is_some() {
                                                        crate::browser::externalize_snapshot(
                                                            &mut value,
                                                        );
                                                    }
                                                    if let Some(png) = png {
                                                        display = Some(value.to_string());
                                                        let media_tools = images
                                                            .as_ref()
                                                            .expect("browser media")
                                                            .clone();
                                                        match tokio::task::spawn_blocking(
                                                            move || -> Result<_> {
                                                                let media =
                                                                    media_tools.media.image(&png)?;
                                                                let url = media.data_url()?;
                                                                Ok((media, url))
                                                            },
                                                        )
                                                        .await
                                                        .map_err(anyhow::Error::from)
                                                        .and_then(|r| r)
                                                        {
                                                            Ok((media, url)) => {
                                                                value["image_url"] = Value::String(url);
                                                                attachments.push(media);
                                                                Ok(value.to_string())
                                                            }
                                                            Err(error) => Err(error),
                                                        }
                                                    } else {
                                                        Ok(value.to_string())
                                                    }
                                                }
                                                Err(error) => Err(error),
                                            }
                                        }
                                        "web__run" => web
                                            .as_ref()
                                            .expect("validated web tool")
                                            .call(&args, &token)
                                            .await
                                            .map(|result| {
                                                web_metadata = Some(result.metadata);
                                                result.text
                                            })
                                            .inspect_err(|error| {
                                                if let Some(failure) =
                                                    error.downcast_ref::<crate::web_search::Failure>()
                                                {
                                                    web_metadata = Some(failure.metadata.clone());
                                                }
                                            }),
                                        name if name.starts_with("video_understanding__") => apps
                                            .as_ref()
                                            .expect("validated video tool")
                                            .video(name, &args, &token)
                                            .await
                                            .map(|(value, summary)| {
                                                display = Some(summary);
                                                value.to_string()
                                            }),
                                        name if name.starts_with("sound__") => apps
                                            .as_ref()
                                            .expect("validated Sound tool")
                                            .sound(name, &args, &token, &request, &observer)
                                            .await
                                            .map(|(value, media)| {
                                                attachments.extend(media);
                                                value.to_string()
                                            }),
                                        "view_image" | "image_gen__imagegen" => images
                                            .as_ref()
                                            .expect("validated image tool")
                                            .call(&name, &args, &request, &token)
                                            .await
                                            .map(|result| {
                                                attachments.push(result.media);
                                                display = Some(result.text);
                                                result.value.to_string()
                                            }),
                                        _ => unreachable!(),
                                    },
                                };
                                drop(live);
                                let failed = result.is_err();
                                let output = result.unwrap_or_else(|e| format!("{e:#}"));
                                let finish_event = Event::Tool(ToolEvent {
                                    cancelled: token.is_cancelled() || cancellation.is_cancelled(),
                                    id: request.clone(),
                                    parent,
                                    name,
                                    input: args,
                                    output: Some(display.clone().unwrap_or_else(|| output.clone())),
                                    failed,
                                    media: attachments,
                                    web: web_metadata,
                                });
                                let saved = tokio::task::spawn_blocking(move || observer(finish_event))
                                    .await
                                    .map_err(anyhow::Error::from)
                                    .and_then(|r| r);
                                let (output, failed) = match saved {
                                    Ok(()) => (output, failed),
                                    Err(e) => (
                                        format!(
                                            "{}\nCould not save tool result: {e:#}. Side effects may have occurred; do not blindly repeat the command.",
                                            display.unwrap_or_else(|| output.clone())
                                        ),
                                        true,
                                    ),
                                };
                                let _ = tx.send(Completion {
                                    id: request,
                                    output,
                                    failed,
                                    on_stop: None,
                                });
                            });
                            return Ok(id);
                        }
                        thread::Builder::new()
                            .spawn(move || {
                                let _permit = permit;
                                let started = observer(Event::tool_started(&request, &parent, &name, &args));
                                let mut display = None;
                                let mut command_failed = false;
                                let result = started.and_then(|()| {
                                    if token.is_cancelled() || cancellation.is_cancelled() {
                                        bail!("Tool call cancelled before dispatch");
                                    }
                                    let command = match name.as_str() {
                                        "exec_command" => {
                                            let observer = observer.clone();
                                            let id = request.clone();
                                            let command = live.take();
                                            shell.exec_observed(
                                                serde_json::from_str(&args)?,
                                                &cancellation,
                                                Some((
                                                    &token,
                                                    Arc::new(move |status| {
                                                        let _keep_alive = &command;
                                                        observer(Event::ExecutionStatus {
                                                            id: id.clone(),
                                                            status,
                                                        })
                                                    }),
                                                )),
                                            )?
                                        }
                                        "write_stdin" => shell.write(serde_json::from_str(&args)?, &token)?,
                                        "apply_patch" => {
                                            display = Some(apply_patch::apply(shell.cwd(), &args, &token)?);
                                            return Ok("{}".into());
                                        }
                                        _ => return delegation
                                            .as_ref()
                                            .expect("validated delegation tool")(
                                            &name, &args, &request, &token,
                                        ),
                                    };
                                    command_failed = command.failed;
                                    display = Some(command.to_string());
                                    Ok(serde_json::to_string(&command)?)
                                });
                                drop(live);
                                let failed = result.is_err();
                                let output = result.unwrap_or_else(|e| format!("{e:#}"));
                                let saved = observer(Event::Tool(ToolEvent {
                                    cancelled: token.is_cancelled() || cancellation.is_cancelled(),
                                    id: request.clone(),
                                    parent,
                                    name,
                                    input: args,
                                    output: Some(display.unwrap_or_else(|| output.clone())),
                                    failed: failed || command_failed,
                                    media: vec![],
                                    web: None,
                                }));
                                let (output, failed) = match saved {
                                    Ok(()) => (output, failed),
                                    Err(e) => (
                                        format!(
                                            "{output}\nCould not save tool result: {e:#}. Side effects may have occurred; do not blindly repeat the command."
                                        ),
                                        true,
                                    ),
                                };
                                let _ = tx.send(Completion {
                                    id: request,
                                    output,
                                    failed,
                                    on_stop,
                                });
                            })
                            .map_err(|e| {
                                rquickjs::Error::new_from_js_message("call", "tool", e.to_string())
                            })?;
                        Ok(id)
                    },
                ),
            )
            .map_err(js_error)?;
        let scheduler: rquickjs::Object = ctx.eval(include_str!("code_mode.js"))
            .map_err(|e| exception(&ctx, e))?;
        let next_timer: Function = scheduler.get("nextTimer").map_err(js_error)?;
        let tick: Function = scheduler.get("tick").map_err(js_error)?;
        let deliver: Function = scheduler.get("deliver").map_err(js_error)?;
        let promise =
            Module::evaluate(ctx.clone(), "cell", code).map_err(|e| exception(&ctx, e))?;
        let mut delivering: Option<Completion> = None;
        loop {
            if cell.cancel.is_cancelled() {
                bail!("Cell terminated");
            }
            while promise.state() == rquickjs::promise::PromiseState::Pending
                && ctx.execute_pending_job()
            {
                if exited.load(Ordering::Relaxed) {
                    return Ok(());
                }
                if cell.cancel.is_cancelled() {
                    bail!("Cell terminated");
                }
            }
            if exited.load(Ordering::Relaxed) {
                return Ok(());
            }
            if let Some(mut reply) = delivering.take() {
                reply.on_stop = None;
            }
            if let Some(result) = promise.result::<JsValue>() {
                return result.map(|_| ()).map_err(|e| exception(&ctx, e));
            }
            let delay: Option<f64>=next_timer.call(()).map_err(js_error)?;
            let completion=executor.block_on(async {
                tokio::select! {
                    biased;
                    _=cell.cancel.cancelled()=>None,
                    result=rx.recv()=>result,
                    _=async {match delay {Some(0.)=>(),Some(ms)=>tokio::time::sleep(Duration::from_secs_f64((ms/1000.).clamp(0.,86400.))).await,None=>std::future::pending().await}}=>None,
                }
            });
            if let Some(reply) = completion {
                deliver.call::<_,()>((reply.id.as_str(),reply.output.as_str(),reply.failed)).map_err(|e|exception(&ctx,e))?;
                delivering = Some(reply);
            }
            tick.call::<_,()>(()).map_err(|e|exception(&ctx,e))?;
        }
    });
    if exited.load(Ordering::Relaxed) && !cell.cancel.is_cancelled() {
        Ok(())
    } else {
        result
    }
}
fn js_error(error: rquickjs::Error) -> anyhow::Error {
    anyhow::anyhow!("JavaScript runtime: {error}")
}
fn exception(ctx: &rquickjs::Ctx<'_>, error: rquickjs::Error) -> anyhow::Error {
    if error.is_exception() {
        let value = ctx.catch();
        if let Some(ex) = value.as_exception() {
            return anyhow::anyhow!(
                "{}",
                ex.message()
                    .unwrap_or_else(|| "JavaScript exception".into())
            );
        }
        return anyhow::anyhow!("JavaScript exception: {value:?}");
    }
    js_error(error)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn transcript_outcomes_distinguish_native_command_and_script_failures() {
        let events = Arc::new(Mutex::new(Vec::new()));
        let observed = events.clone();
        let mode = CodeMode::new(
            Arc::new(Shell::new(std::env::temp_dir())),
            Arc::new(move |event| {
                observed.lock().unwrap().push(event);
                Ok(())
            }),
        );
        let cancel = CancellationToken::new();
        let result = mode
            .exec_output(
                r#"let rejected = false;
                   try { await tools.exec_command({bad:true}); } catch { rejected = true; }
                   if (!rejected) throw new Error('Malformed command resolved');
                   text(await tools.exec_command({cmd:'printf payload; exit 7',login:false}));"#,
                "outer",
                &cancel,
            )
            .unwrap();
        assert!(
            !result.failed,
            "caught native failure and nonzero shell exit do not change JS semantics"
        );
        let Part::InputText { text } = result.parts.last().unwrap() else {
            panic!()
        };
        let command: Value = serde_json::from_str(text).unwrap();
        assert_eq!(command["output"], "payload");
        assert_eq!(command["exit_code"], 7);
        assert!(command["wall_time_seconds"].is_number());
        assert!(command.get("session_id").is_none());
        let observed = events.lock().unwrap();
        let finished: Vec<_> = observed
            .iter()
            .filter_map(|e| match e {
                Event::Tool(e) if e.output.is_some() => Some(e),
                _ => None,
            })
            .collect();
        assert_eq!(finished.len(), 2);
        assert!(finished.iter().all(|e| e.failed));
        drop(observed);
        assert!(
            mode.exec_output("throw new Error('before any tool');", "pure", &cancel)
                .unwrap()
                .failed
        );
        let result = mode
            .exec_output(
                "await yield_control(); await new Promise(() => {});",
                "yield",
                &cancel,
            )
            .unwrap();
        assert!(!result.failed);
        assert!(result.cell_id.is_some());
        mode.stop_all();
    }

    fn mode() -> CodeMode {
        CodeMode::new(
            Arc::new(Shell::new(std::env::temp_dir())),
            Arc::new(|_| Ok(())),
        )
    }
    #[test]
    fn media_helpers_preserve_order_yield_and_reject_bad_content_without_losing_prior_items() {
        let dir = tempfile::tempdir().unwrap();
        let store = crate::store::Store::open(dir.path().join("state")).unwrap();
        let session =
            crate::store::Session::new(dir.path().into(), &crate::store::Settings::default());
        let session_id = session.id.clone();
        let tools = Arc::new(ImageTools::new(
            store.clone(),
            crate::auth::Auth::new(store).unwrap(),
            dir.path().into(),
            &session_id,
            false,
            Arc::new(move || Ok(session.clone())),
            ImageTools::client().unwrap(),
        ));
        let events = Arc::new(Mutex::new(Vec::new()));
        let captured = events.clone();
        let mode = CodeMode::new(
            Arc::new(Shell::new(dir.path().into())),
            Arc::new(move |event| {
                captured.lock().unwrap().push(event);
                Ok(())
            }),
        )
        .with_images(tools.clone());
        std::fs::write(dir.path().join("source.png"), crate::media::tests::png()).unwrap();
        let cancel = CancellationToken::new();
        let source = r#"text('before'); const result=await tools.view_image({path:'source.png'}); store('viewed',result); image(result); text('after'); text(typeof tools.image_gen__imagegen);"#;
        let out = mode.exec_output(source, "parent", &cancel).unwrap();
        assert_eq!(out.media().len(), 1);
        let image_index = out
            .parts
            .iter()
            .position(|part| matches!(part, Part::RadarMedia { .. }))
            .unwrap();
        let text = |parts: &[Part]| {
            parts
                .iter()
                .filter_map(|part| match part {
                    Part::InputText { text } => Some(text.as_str()),
                    _ => None,
                })
                .collect::<Vec<_>>()
                .join("\n")
        };
        assert!(text(&out.parts[..image_index]).ends_with("before"));
        assert_eq!(text(&out.parts[image_index + 1..]), "after\nundefined");
        let events = events.lock().unwrap();
        let finished = events
            .iter()
            .find_map(|e| match e {
                Event::Tool(t) if t.output.is_some() => Some(t),
                _ => None,
            })
            .unwrap();
        assert_eq!(finished.media.len(), 1);
        assert!(!finished.output.as_ref().unwrap().contains("base64"));
        drop(events);
        let out = mode
            .exec_output(
                "content([{type:'text',text:'retained'}, {type:'image',data:'not-base64'}]);",
                "bad",
                &cancel,
            )
            .unwrap();
        assert!(out.failed);
        assert!(out.summary().contains("retained"));
        let out = mode
            .exec_output(
                "generatedImage({...load('viewed'),output_hint:'saved hint'});",
                "generated",
                &cancel,
            )
            .unwrap();
        assert!(!out.failed);
        assert_eq!(out.media().len(), 1);
        assert!(out.summary().ends_with("saved hint"));
        let out=mode.exec_output("// @exec: {\"max_output_tokens\": 0}\nimage(load('viewed'));text('first text');await yield_control();while (!load('resume-media')) await new Promise(r => setTimeout(r, 1));image(load('viewed'));text('second text');","yield",&cancel).unwrap();
        let id = out.cell_id.as_deref().unwrap();
        mode.exec("store('resume-media', true);", "resume", &cancel)
            .unwrap();
        let next = mode
            .wait_output(
                &json!({"cell_id": id, "max_tokens": 0}).to_string(),
                &cancel,
            )
            .unwrap();
        assert!(!next.failed);
        assert_eq!(out.media().len(), 1);
        assert_eq!(next.media().len(), 1);
        assert!(
            mode.wait_output(&json!({"cell_id": id}).to_string(), &cancel)
                .is_err()
        );
        let out = mode
            .exec_output("image('https://example.com/x.png');", "remote", &cancel)
            .unwrap();
        assert!(out.failed);
        let out = mode
            .exec_output(
                &format!("audio('{}');", crate::media::tests::wav_url()),
                "audio",
                &cancel,
            )
            .unwrap();
        assert!(out.failed);
        assert!(out.media().is_empty());
    }
    #[test]
    fn session_stop_preserves_unread_cell_output_even_if_a_wait_was_stopped() {
        let mode = mode();
        let cancel = CancellationToken::new();
        let id = mode
            .exec_output(
                "await yield_control(); while (!load('go')) await new Promise(r => setTimeout(r, 1)); text('unread'); store('buffered',true); await new Promise(() => {});",
                "outer",
                &cancel,
            )
            .unwrap()
            .cell_id
            .unwrap();
        mode.exec(
            "store('go', true); while (!load('buffered')) await new Promise(r => setTimeout(r, 1));",
            "release",
            &cancel,
        )
        .unwrap();
        let stop = CancellationToken::new();
        stop.cancel();
        mode.stop_all();
        assert!(
            mode.wait_cell(
                &json!({"cell_id": id, "yield_time_ms": 0}).to_string(),
                &cancel,
                &stop,
            )
            .is_err()
        );
        let next = mode
            .wait_output(&json!({"cell_id": id}).to_string(), &cancel)
            .unwrap();
        assert!(next.summary().contains("unread"));
        assert!(
            mode.wait_output(&json!({"cell_id": id}).to_string(), &cancel)
                .is_err()
        );
    }

    #[test]
    fn stopped_cell_notifies_a_terminal_shell_poll_that_js_never_received() {
        use std::sync::mpsc;
        let dir = tempfile::tempdir().unwrap();
        let release = dir.path().join("release");
        crate::test_support::fifo(&release);
        let (terminal, read) = mpsc::channel();
        let (resume, gate) = mpsc::channel();
        let gate = Mutex::new(gate);
        let (notice, recovered) = mpsc::channel();
        let mode = CodeMode::new(
            Arc::new(Shell::new(dir.path().into())),
            Arc::new(move |event| {
                match event {
                    Event::Tool(e) if e.name == "write_stdin" => match e.output {
                        None => std::fs::write(&release, "")?,
                        Some(output) => {
                            terminal.send(output).unwrap();
                            gate.lock().unwrap().recv().unwrap();
                        }
                    },
                    Event::Notification { text, .. } => notice.send(text).unwrap(),
                    _ => {}
                }
                Ok(())
            }),
        );
        let cancel = CancellationToken::new();
        let cell = mode.exec_output(r#"await yield_control();
const start = await tools.exec_command({cmd:"cat release >/dev/null; printf handoff",login:false,yield_time_ms:0});
text(await tools.write_stdin({session_id:start.session_id,yield_time_ms:300000}));
"#, "outer", &cancel).unwrap().cell_id.unwrap();
        let result = read.recv().unwrap();
        assert!(result.ends_with("handoff"));
        mode.stop_all();
        let stopped = mode
            .wait_output(&json!({"cell_id":cell}).to_string(), &cancel)
            .unwrap();
        assert!(stopped.failed);
        mode.shell().runtime().block_on(async {
            let settled = mode.settle_stopped_calls();
            tokio::pin!(settled);
            assert!(futures_util::poll!(&mut settled).is_pending());
            resume.send(()).unwrap();
            settled.await;
            let notification = recovered.try_recv().unwrap();
            let command: Value =
                serde_json::from_str(notification.lines().last().unwrap()).unwrap();
            assert_eq!(command["output"], "handoff");
            assert_eq!(command["exit_code"], 0);
        });
    }

    fn blocked_observer() -> (
        CodeMode,
        std::sync::mpsc::Receiver<()>,
        std::sync::mpsc::Sender<()>,
    ) {
        let (entered_tx, entered_rx) = std::sync::mpsc::channel();
        let (release, gate) = std::sync::mpsc::channel();
        let gate = Mutex::new(gate);
        let mode = CodeMode::new(
            Arc::new(Shell::new(std::env::temp_dir())),
            Arc::new(move |_| {
                entered_tx.send(()).unwrap();
                gate.lock().unwrap().recv().unwrap();
                Ok(())
            }),
        );
        (mode, entered_rx, release)
    }

    #[test]
    fn cancelled_cell_remains_active_until_native_callback_exits() {
        let (mode, entered_rx, release) = blocked_observer();
        let result = mode
            .exec(
                "await yield_control(); notify('blocked');",
                "parent",
                &CancellationToken::new(),
            )
            .unwrap();
        assert!(result.contains("Script running"));
        entered_rx.recv().unwrap();
        mode.stop_all();
        assert!(mode.is_executing(), "Stop must not hide live callbacks");
        release.send(()).unwrap();
        mode.shell().runtime().block_on(mode.settle_stopped_calls());
        assert!(!mode.is_executing());
    }

    fn assert_completed(mode: &CodeMode, out: &Output, expected: &str, cancel: &CancellationToken) {
        assert!(!out.failed, "{}", out.summary());
        let Part::InputText { text } = out.parts.last().unwrap() else {
            panic!()
        };
        assert_eq!(text, expected);
        let id = out.cell_id.as_deref().unwrap();
        assert!(
            mode.wait_output(
                &json!({"cell_id": id, "yield_time_ms": 0}).to_string(),
                cancel,
            )
            .is_err()
        );
    }

    #[test]
    fn timer_callbacks_yield_to_resolved_module_and_storage_failure_blocks_commands() {
        let mode = mode();
        let cancel = CancellationToken::new();
        let result = mode
            .exec_output(
                r#"function again(){setTimeout(again,0);}
                   await new Promise(resolve=>setTimeout(()=>{resolve();again();},0));
                   text('finished');"#,
                "timer",
                &cancel,
            )
            .unwrap();
        assert_completed(&mode, &result, "finished", &cancel);
        let dir = tempfile::tempdir().unwrap();
        let blocked = CodeMode::new(
            Arc::new(Shell::new(dir.path().into())),
            Arc::new(|_| bail!("fixture persistence failure")),
        );
        let result = blocked
            .exec(
                "text(await tools.exec_command({cmd:'touch marker',login:false}));",
                "blocked",
                &CancellationToken::new(),
            )
            .unwrap();
        assert!(result.contains("fixture persistence failure"));
        assert!(!dir.path().join("marker").exists());
    }
    #[test]
    fn shell_json_can_be_filtered_before_the_cell_output_budget_applies() {
        let dir = tempfile::tempdir().unwrap();
        let data = json!({
            "log": "a".repeat(character_budget(crate::output::DEFAULT_OUTPUT_TOKENS)),
            "result": "failure at end"
        })
        .to_string();
        std::fs::write(dir.path().join("report.json"), &data).unwrap();
        let mode = CodeMode::new(
            Arc::new(Shell::new(dir.path().into())),
            Arc::new(|_| Ok(())),
        );
        let cancel = CancellationToken::new();
        let result = mode
            .exec_output(
                r#"const {output} = await tools.exec_command({cmd:"cat report.json", login:false});
               store("report", output);
               text(JSON.parse(output).result);"#,
                "filter",
                &cancel,
            )
            .unwrap();
        assert!(!result.failed);
        assert!(result.summary().ends_with("failure at end"));
        let notice = mode.exec("text(load('report'));", "emit", &cancel).unwrap();
        assert!(notice.contains("failure at end"));
        assert_eq!(crate::test_support::saved_output(&notice), data.as_bytes());
    }

    #[test]
    fn outer_exec_and_wait_budgets_spill_instead_of_hiding_text() {
        let mode = mode();
        let cancel = CancellationToken::new();
        let result = mode
            .exec_output(
                "// @exec: {\"max_output_tokens\": 0}\ntext('important middle λ');",
                "zero",
                &cancel,
            )
            .unwrap();
        assert!(!result.failed);
        assert_eq!(
            crate::test_support::saved_output(&result.summary()),
            "important middle λ".as_bytes()
        );
        let failed = mode
            .exec_output(
                "// @exec: {\"max_output_tokens\": 0}\nthrow new Error('start λ crucial end');",
                "error",
                &cancel,
            )
            .unwrap();
        assert!(failed.failed);
        assert_eq!(
            crate::test_support::saved_output(&failed.summary()),
            "start λ crucial end".as_bytes()
        );

        let (waiting, entered_rx, release) = blocked_observer();
        let initial = waiting
            .exec_output(
                "// @exec: {\"yield_time_ms\": 0}\nnotify('ready');text('start λ middle 界 end');",
                "wait",
                &cancel,
            )
            .unwrap();
        let id = initial.cell_id.unwrap();
        entered_rx.recv().unwrap();
        release.send(()).unwrap();
        let result = waiting
            .wait_output(
                &json!({"cell_id": id, "max_tokens": 1}).to_string(),
                &cancel,
            )
            .unwrap();
        assert!(!result.failed);
        drop(waiting);
        assert_eq!(
            crate::test_support::saved_output(&result.summary()),
            "start λ middle 界 end".as_bytes()
        );
    }

    #[test]
    fn notifications_are_separate_from_direct_cell_output() {
        let events = Arc::new(Mutex::new(vec![]));
        let recorded = events.clone();
        let mode = CodeMode::new(
            Arc::new(Shell::new(std::env::temp_dir())),
            Arc::new(move |event| {
                recorded.lock().unwrap().push(event);
                Ok(())
            }),
        );
        let out = mode
            .exec(
                "notify('progress'); text('final');",
                "origin",
                &CancellationToken::new(),
            )
            .unwrap();
        assert!(out.contains("final"));
        assert!(!out.contains("progress"));
        assert!(
            matches!(&events.lock().unwrap()[0],Event::Notification{parent,text} if parent=="origin" && text=="progress")
        );
    }
    #[test]
    fn completed_module_discards_unawaited_microtasks_and_exit_is_successful() {
        let mode = mode();
        let cancel = CancellationToken::new();
        let out = mode
            .exec_output(
                "(async()=>{while(true) await Promise.resolve()})(); text('finished');",
                "p",
                &cancel,
            )
            .unwrap();
        assert_completed(&mode, &out, "finished", &cancel);
        let out = mode
            .exec_output("text('before'); exit(); text('unreachable');", "p", &cancel)
            .unwrap();
        assert_completed(&mode, &out, "before", &cancel);
        assert!(!out.summary().contains("unreachable"));
    }
    #[test]
    fn pre_cancelled_calls_do_not_run_or_exhaust_cell_slots() {
        let mode = mode();
        let cancelled = CancellationToken::new();
        cancelled.cancel();
        for _ in 0..=CELL_LIMIT {
            assert!(mode.exec("store('ran', true);", "p", &cancelled).is_err());
        }
        let result = mode
            .exec(
                "text(load('ran') === true ? 'ran' : 'skipped');",
                "p",
                &CancellationToken::new(),
            )
            .unwrap();
        assert!(result.contains("skipped"));
    }
    #[test]
    fn fresh_cells_store_values_and_await_parallel_tools() {
        let mode = mode();
        let cancel = CancellationToken::new();
        let out = mode.exec("const x=7; store('saved', {n:x}); text(await Promise.all([tools.exec_command({cmd:'printf left',login:false}), tools.exec_command({cmd:'printf right',login:false})]));", "parent", &cancel).unwrap();
        assert!(out.contains("left"));
        assert!(out.contains("right"));
        let out = mode
            .exec("text(typeof x); text(load('saved'));", "p", &cancel)
            .unwrap();
        assert!(out.contains("undefined"));
        assert!(out.contains("\"n\":7"));
    }
    #[test]
    fn yielding_and_waiting_consume_output_once() {
        let mode = mode();
        let cancel = CancellationToken::new();
        let out = mode
            .exec_output(
                "text('first'); await yield_control(); while (!load('resume')) await new Promise(r => setTimeout(r, 1)); text('last');",
                "p",
                &cancel,
            )
            .unwrap();
        assert!(!out.failed);
        assert!(out.summary().contains("first"));
        assert!(!out.summary().contains("last"));
        let id = out.cell_id.unwrap();
        mode.exec("store('resume', true);", "resume", &cancel)
            .unwrap();
        let last = mode
            .wait_output(
                &json!({"cell_id": id, "yield_time_ms": 2000}).to_string(),
                &cancel,
            )
            .unwrap();
        assert!(!last.failed);
        assert!(last.summary().contains("last"));
        assert!(!last.summary().contains("first"));
        assert!(
            mode.wait_output(&json!({"cell_id": id}).to_string(), &cancel)
                .is_err()
        );
    }
    #[test]
    fn infinite_loop_can_be_terminated() {
        let mode = mode();
        let cancel = CancellationToken::new();
        let out = mode
            .exec_output("yield_control(); while(true) {}", "p", &cancel)
            .unwrap();
        let id = out.cell_id.unwrap();
        let out = mode
            .wait_output(
                &json!({"cell_id": id, "terminate": true, "yield_time_ms": 2000}).to_string(),
                &cancel,
            )
            .unwrap();
        assert!(out.failed);
    }
}
