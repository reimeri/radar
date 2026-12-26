use crate::CancellationToken;
use anyhow::{Context, Result, anyhow, bail, ensure};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    fs,
    io::{BufRead, BufReader, Write},
    os::unix::{
        ffi::OsStrExt,
        fs::{DirBuilderExt, FileExt, PermissionsExt},
        process::CommandExt,
    },
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        Arc, Mutex, Weak,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::Duration,
};
use tempfile::NamedTempFile;
use tokio::sync::{oneshot, watch};

pub const MAX_SIDE: u32 = 4096;
pub const RIGHT_BUTTON: i32 = 64;
const MAX_FRAME_BYTES: usize = (MAX_SIDE as usize) * (MAX_SIDE as usize) * 4;
#[derive(Debug, Deserialize)]
pub struct PageContext {
    request: u64,
    pub editable: bool,
    pub selection: Arc<str>,
    pub link: String,
    pub undo: bool,
    pub redo: bool,
    pub cut: bool,
    pub paste: bool,
    pub select_all: bool,
}

#[derive(Default, Clone, Debug)]
pub struct Status {
    pub surface_id: Option<u64>,
    pub viewport: Option<(u32, u32)>,
    pub handoff_pending: bool,
    pub selection: Arc<str>,
    pub context: Option<Arc<PageContext>>,
    pub url: String,
    pub title: String,
    pub back: bool,
    pub forward: bool,
    pub loading: bool,
    pub error: Option<String>,
    pub isolated: bool,
    pub user_control: bool,
}
impl Status {
    fn reset_page(&mut self) {
        *self = Self {
            isolated: self.isolated,
            user_control: self.user_control,
            ..Self::default()
        };
    }

    pub fn has_context(&self, menu: &PageContext) -> bool {
        self.context
            .as_deref()
            .is_some_and(|active| std::ptr::eq(active, menu))
    }
}
type PixelPool = Mutex<Option<Vec<Vec<u8>>>>;

#[derive(Debug)]
pub struct FramePixels {
    data: Vec<u8>,
    pool: Weak<PixelPool>,
}
impl std::ops::Deref for FramePixels {
    type Target = [u8];
    fn deref(&self) -> &[u8] {
        &self.data
    }
}
impl Drop for FramePixels {
    fn drop(&mut self) {
        if let Some(pool) = self.pool.upgrade()
            && self.data.capacity() <= MAX_FRAME_BYTES
            && let Ok(mut state) = pool.lock()
            && let Some(buffers) = state.as_mut()
            && buffers.len() < 2
        {
            buffers.push(std::mem::take(&mut self.data));
        }
    }
}
#[derive(Clone, Debug)]
pub struct Frame {
    pub key: (u64, u32),
    pub width: u32,
    pub height: u32,
    pub bgra: Arc<FramePixels>,
    pub dirty: Option<(u32, u32, u32, u32)>,
    pub view: (u32, u32),
    pub scale: f32,
}
#[derive(Clone, Debug, serde::Serialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum UserCommand {
    Navigate {
        url: String,
    },
    Back,
    Forward,
    Stop,
    Reload,
    Size {
        width: u32,
        height: u32,
        scale: f32,
    },
    Viewport {
        fixed: Option<(u32, u32)>,
    },
    Focus {
        focus: bool,
    },
    Find {
        text: String,
        next: bool,
    },
    EndFind,
    CaptureLost,
    Down {
        button: i32,
        x: i32,
        y: i32,
        count: i32,
        mods: i32,
    },
    Up {
        button: i32,
        x: i32,
        y: i32,
        count: i32,
        mods: i32,
    },
    Move {
        leave: bool,
        x: i32,
        y: i32,
        mods: i32,
    },
    Scroll {
        x: i32,
        y: i32,
        dx: i32,
        dy: i32,
        mods: i32,
    },
    Keydown {
        code: i32,
        native: i32,
        mods: i32,
        text: String,
    },
    Keyup {
        code: i32,
        native: i32,
        mods: i32,
    },
    Text {
        text: String,
    },
    Preedit {
        text: String,
    },
    Undo,
    Redo,
    Copy,
    Cut,
    SelectAll,
}

struct Surface {
    id: u64,
    file: NamedTempFile,
    pool: Arc<PixelPool>,
}
#[derive(Default)]
struct Tab {
    surface: Option<Arc<Surface>>,
    status: Status,
    epoch: u32,
    menu_request: Option<u64>,
}

impl Tab {
    fn dismiss_menu(&mut self) {
        self.menu_request = None;
        self.status.context = None;
    }
}
enum Reply {
    Host(Value),
    Retired(String),
}
#[derive(Deserialize)]
struct TabEvent {
    tab: u64,
    #[serde(flatten)]
    kind: EventKind,
}
#[derive(Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
enum EventKind {
    State {
        url: String,
        title: String,
        back: bool,
        forward: bool,
        loading: bool,
    },
    Viewport {
        fixed: Option<(u32, u32)>,
    },
    Control {
        epoch: u32,
    },
    Selection {
        text: String,
    },
    ContextMenu {
        context: PageContext,
    },
    MenuClosed {
        request: u64,
    },
    Document,
    Error {
        error: String,
    },
    OpenFailed {
        error: String,
    },
    Closed,
    Paint,
}
struct Pending {
    id: String,
    reply: oneshot::Sender<Reply>,
    cancel: CancellationToken,
}
struct Job {
    msg: Value,
    project: Option<PathBuf>,
    paste: Option<Box<dyn FnOnce() -> Option<String> + Send>>,
}
struct Host {
    surfaces: tempfile::TempDir,
    id: u64,
    tx: Option<mpsc::Sender<Job>>,
    stopping: Arc<AtomicBool>,
    child: Arc<Mutex<std::process::Child>>,
}
#[derive(Default)]
struct State {
    host: Option<Host>,
    serial: u64,
    tabs: HashMap<String, Tab>,
    pending: HashMap<u64, Pending>,
}
impl State {
    fn serial(&mut self) -> u64 {
        self.serial += 1;
        self.serial
    }
    fn send(&self, msg: Value) -> Result<()> {
        self.enqueue(Job {
            msg,
            project: None,
            paste: None,
        })
    }
    fn enqueue(&self, job: Job) -> Result<()> {
        self.host
            .as_ref()
            .context("Browser is not running")?
            .tx
            .as_ref()
            .context("Browser is shutting down")?
            .send(job)
            .map_err(|_| anyhow!("Browser host stopped; reopen the tab"))
    }
    fn revoke(&mut self, id: &str) {
        self.pending.retain(|_, p| p.id != id);
        if let Some(t) = self.tabs.get_mut(id) {
            t.dismiss_menu();
            t.epoch += 1;
        }
    }
}

pub struct Browser {
    store: crate::store::Store,
    state: Mutex<State>,
    changes: watch::Sender<()>,
}
impl Browser {
    pub fn new(store: crate::store::Store) -> Result<Arc<Self>> {
        let mut state = State::default();
        {
            let db = store.db.foreground();
            let mut query =
                db.prepare("SELECT session, isolated, user_control FROM browser_policy")?;
            for row in
                query.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get(1)?, r.get(2)?)))?
            {
                let (id, isolated, user_control) = row?;
                state.tabs.insert(
                    id,
                    Tab {
                        status: Status {
                            isolated,
                            user_control,
                            ..Default::default()
                        },
                        ..Default::default()
                    },
                );
            }
        }
        Ok(Arc::new(Self {
            store,
            state: Mutex::new(state),
            changes: watch::channel(()).0,
        }))
    }
    fn save_policy(&self, id: &str, isolated: bool, user: bool) -> Result<()> {
        self.store.writer(crate::priority_mutex::Priority::Foreground).execute("INSERT INTO browser_policy(session,isolated,user_control) VALUES (?1,?2,?3) ON CONFLICT(session) DO UPDATE SET isolated=excluded.isolated,user_control=excluded.user_control",rusqlite::params![id,isolated,user])?;
        Ok(())
    }
    pub fn subscribe(&self) -> watch::Receiver<()> {
        self.changes.subscribe()
    }
    fn changed(&self) {
        self.changes.send_replace(());
    }
    pub fn status(&self, id: &str) -> Status {
        self.state
            .lock()
            .unwrap()
            .tabs
            .get(id)
            .map(|t| t.status.clone())
            .unwrap_or_default()
    }

    fn start(self: &Arc<Self>, state: &mut State) -> Result<()> {
        let executable = std::env::var_os("RADAR_BROWSER_HOST").context(
            "CEF helper is unavailable. Use the installed Radar package or re-enter nix develop.",
        )?;
        let store = self.store.clone();
        let root = store.root().join("browser");
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&root)?;
        let root = root.canonicalize()?;
        let surfaces = tempfile::Builder::new()
            .permissions(fs::Permissions::from_mode(0o700))
            .tempdir()?;
        root.to_str().context("CEF requires a UTF-8 state path")?;
        let mut child = Command::new(executable)
            .process_group(0)
            .env("RADAR_BROWSER_ROOT", &root)
            .env_remove("DISPLAY")
            .args([
                "--ozone-platform=headless",
                "--disable-background-networking",
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .context("Starting sandboxed CEF")?;
        let mut input = child.stdin.take().unwrap();
        let output = child.stdout.take().unwrap();
        let (tx, rx) = mpsc::channel::<Job>();
        let stopping = Arc::new(AtomicBool::new(false));
        let writer_stopping = stopping.clone();
        let child = Arc::new(Mutex::new(child));
        let reap = child.clone();
        let host_id = state.serial();
        let weak = Arc::downgrade(self);
        let reader = weak.clone();
        thread::spawn(move || {
            let mut error = None;
            for line in BufReader::new(output).lines() {
                let Some(browser) = reader.upgrade() else {
                    break;
                };
                match line {
                    Ok(line) => match serde_json::from_str(&line) {
                        Ok(msg) => browser.event(host_id, msg),
                        Err(_) => eprintln!("Ignoring non-protocol browser output"),
                    },
                    Err(e) => {
                        error = Some(format!("Browser connection failed: {e}"));
                        break;
                    }
                }
            }
            if let Some(browser) = reader.upgrade() {
                let mut s = browser.state.lock().unwrap();
                if s.host.as_ref().is_some_and(|h| h.id == host_id) {
                    if s.host.as_ref().unwrap().tx.is_none() {
                        return;
                    }
                    s.host = None;
                    for tab in s.tabs.values_mut() {
                        if tab.surface.take().is_some() {
                            tab.dismiss_menu();
                            tab.status.loading = false;
                            tab.status.handoff_pending = false;
                            tab.status.surface_id = None;
                            tab.status.error =
                                Some(error.clone().unwrap_or_else(|| {
                                    "Browser host exited. Reopen to retry.".into()
                                }));
                        }
                    }
                    s.pending.clear();
                    browser.changed();
                }
            }
            let mut child = reap.lock().unwrap();
            let _ = nix::sys::signal::killpg(
                nix::unistd::Pid::from_raw(child.id() as i32),
                nix::sys::signal::Signal::SIGKILL,
            );
            if let Err(error) = child.wait() {
                eprintln!("Waiting for browser helper: {error}");
            }
        });
        thread::spawn(move || {
            let mut wire = Vec::with_capacity(512);
            for mut job in rx {
                if writer_stopping.load(Ordering::Acquire) {
                    break;
                }
                if let Some(read) = job.paste {
                    let Some(text) = read() else { continue };
                    job.msg["text"] = Value::String(text);
                }
                if let Some(project) = job.project {
                    match store
                        .load_catalog()
                        .and_then(|c| profile_key(c.project_origin(&project)))
                    {
                        Ok(key) => job.msg["profile"] = json!(root.join(key)),
                        Err(e) => {
                            if let Some(b) = weak.upgrade() {
                                b.event(host_id,json!({"tab":job.msg["tab"],"event":"open_failed","error":e.to_string()}));
                            }
                            continue;
                        }
                    }
                }
                if let Some(req) = job.msg.get("req").and_then(Value::as_u64)
                    && !weak.upgrade().is_some_and(|b| {
                        b.state
                            .lock()
                            .unwrap()
                            .pending
                            .get(&req)
                            .is_some_and(|p| !p.cancel.is_cancelled() && !p.reply.is_closed())
                    })
                {
                    continue;
                }
                wire.clear();
                serde_json::to_writer(&mut wire, &job.msg).expect("JSON value to byte vector");
                wire.push(b'\n');
                if input.write_all(&wire).is_err() {
                    break;
                }
            }
        });
        state.host = Some(Host {
            surfaces,
            id: host_id,
            tx: Some(tx),
            stopping,
            child,
        });
        Ok(())
    }
    fn ensure(self: &Arc<Self>, s: &mut State, id: &str, project: &Path) -> Result<u64> {
        if let Some(surface) = s.tabs.get(id).and_then(|t| t.surface.as_ref()) {
            return Ok(surface.id);
        }
        if let Some(host) = s.host.as_ref()
            && host.tx.is_none()
            && host.child.lock().unwrap().try_wait()?.is_some()
        {
            s.host = None;
        }
        if s.host.is_none() {
            self.start(s)?
        }
        let file = NamedTempFile::new_in(s.host.as_ref().unwrap().surfaces.path())?;
        file.as_file()
            .set_len(64 + u64::from(MAX_SIDE).pow(2) * 4)?;
        let key = s.serial();
        let t = s.tabs.entry(id.to_owned()).or_default();
        file.as_file().write_all_at(&t.epoch.to_ne_bytes(), 12)?;
        let epoch = t.epoch;
        let isolated = t.status.isolated;
        let deny = t.status.user_control;
        s.enqueue(Job {
            paste: None,
            project: (!isolated).then(|| project.to_owned()),
            msg: json!({"op":"open","tab":key,"file":file.path().to_str().context("CEF requires a UTF-8 temporary path")?,"profile":""}),
        })?;
        let t = s.tabs.get_mut(id).unwrap();
        t.status = Status {
            isolated: t.status.isolated,
            user_control: t.status.user_control,
            loading: true,
            ..Status::default()
        };
        t.status.surface_id = Some(key);
        t.surface = Some(Arc::new(Surface {
            id: key,
            file,
            pool: Arc::default(),
        }));
        if deny {
            s.send(json!({"op":"control","tab":key,"allow":false,"epoch":epoch}))?
        }
        Ok(key)
    }
    pub fn show(self: &Arc<Self>, id: &str, project: &Path) -> Result<()> {
        let mut s = self.state.lock().unwrap();
        let key = self.ensure(&mut s, id, project)?;
        s.send(json!({"op":"visible","tab":key,"show":true}))?;
        let surface = s.tabs[id].surface.as_ref().unwrap();
        surface.pool.lock().unwrap().get_or_insert_with(Vec::new);
        Ok(())
    }
    pub fn hide(&self, id: &str) {
        let mut s = self.state.lock().unwrap();
        if let Some(tab) = s.tabs.get_mut(id) {
            tab.dismiss_menu();
            if let Some(surface) = &tab.surface {
                let key = surface.id;
                *surface.pool.lock().unwrap() = None;
                let _ = s.send(json!({"op":"visible","tab":key,"show":false}));
            }
        }
    }
    pub fn user(&self, id: &str, command: UserCommand) -> Result<()> {
        self.user_input(id, command, None).map(drop)
    }

    pub fn paste(
        &self,
        id: &str,
        read: impl FnOnce() -> Option<String> + Send + 'static,
    ) -> Result<()> {
        let mut s = self.state.lock().unwrap();
        let tab = s.tabs.get_mut(id).context("Open the browser first")?;
        let key = tab.status.surface_id.context("Open the browser first")?;
        tab.dismiss_menu();
        s.send(json!({"tab":key,"op":"begin_paste"}))?;
        s.enqueue(Job {
            msg: json!({"tab":key,"op":"paste"}),
            project: None,
            paste: Some(Box::new(read)),
        })
    }

    pub fn user_input(
        &self,
        id: &str,
        command: UserCommand,
        menu: Option<&PageContext>,
    ) -> Result<Option<Arc<str>>> {
        let mut msg = serde_json::to_value(&command)?;
        let mut s = self.state.lock().unwrap();
        let request = matches!(
            command,
            UserCommand::Down {
                button: RIGHT_BUTTON,
                ..
            }
        )
        .then(|| s.serial());
        let tab = s.tabs.get_mut(id).context("Open the browser first")?;
        msg["tab"] = json!(tab.status.surface_id.context("Open the browser first")?);
        if let Some(menu) = menu {
            ensure!(
                tab.status.has_context(menu),
                "Page changed. Right-click again."
            );
            msg["menu"] = json!(menu.request);
        }
        if !matches!(
            command,
            UserCommand::Move { .. }
                | UserCommand::Up { .. }
                | UserCommand::Keyup { .. }
                | UserCommand::Focus { focus: true }
        ) {
            tab.dismiss_menu();
        }
        if let Some(request) = request {
            tab.menu_request = Some(request);
            msg["menu_request"] = json!(request);
        }
        let copy = matches!(command, UserCommand::Cut | UserCommand::Copy)
            .then(|| {
                menu.map_or_else(
                    || tab.status.selection.clone(),
                    |menu| menu.selection.clone(),
                )
            })
            .filter(|text| !text.is_empty());
        s.send(msg)?;
        Ok(copy)
    }
    pub fn control(&self, id: &str, user: bool) -> Result<()> {
        let mut s = self.state.lock().unwrap();
        let isolated = s.tabs.entry(id.into()).or_default().status.isolated;
        if !user {
            self.save_policy(id, isolated, false)?;
        }
        s.revoke(id);
        let t = s.tabs.get_mut(id).unwrap();
        t.status.user_control = user;
        t.status.handoff_pending = false;
        let handoff = if let Some(ref f) = t.surface {
            let key = f.id;
            let epoch = t.epoch;
            f.file
                .as_file()
                .write_all_at(&epoch.to_ne_bytes(), 12)
                .map_err(anyhow::Error::from)
                .and_then(|()| {
                    s.send(json!({"tab":key,"op":"control","allow":!user,"epoch":epoch}))
                })
                .map(|()| s.tabs.get_mut(id).unwrap().status.handoff_pending = true)
        } else {
            Ok(())
        };
        self.changed();
        if user {
            self.save_policy(id, isolated, true)
                .context("Agent blocked now, but could not save takeover for restart")?;
        }
        handoff
    }
    fn close_locked(s: &mut State, id: &str) {
        s.revoke(id);
        if let Some(t) = s.tabs.get_mut(id)
            && let Some(f) = t.surface.take()
        {
            t.status.reset_page();
            let _ = f.file.as_file().write_all_at(&t.epoch.to_ne_bytes(), 12);
            let _ = s.send(json!({"tab":f.id,"op":"close"}));
        }
    }
    pub fn close(&self, id: &str) {
        Self::close_locked(&mut self.state.lock().unwrap(), id);
        self.changed();
    }
    pub fn forget(&self, id: &str) {
        let mut s = self.state.lock().unwrap();
        Self::close_locked(&mut s, id);
        s.tabs.remove(id);
        self.changed();
    }
    pub fn set_isolated(&self, id: &str, isolated: bool) -> Result<()> {
        let mut s = self.state.lock().unwrap();
        self.save_policy(
            id,
            isolated,
            s.tabs.get(id).is_some_and(|t| t.status.user_control),
        )?;
        Self::close_locked(&mut s, id);
        s.tabs.entry(id.into()).or_default().status.isolated = isolated;
        self.changed();
        Ok(())
    }
    pub fn shutdown(&self) -> Result<()> {
        let mut lease_error = None;
        let (generation, child) = {
            let mut s = self.state.lock().unwrap();
            for t in s.tabs.values_mut() {
                t.epoch += 1;
                if let Some(surface) = t.surface.take()
                    && let Err(error) = surface
                        .file
                        .as_file()
                        .write_all_at(&t.epoch.to_ne_bytes(), 12)
                {
                    lease_error = Some(error);
                }
                t.status.reset_page();
            }
            s.pending.clear();
            let Some(host) = &mut s.host else {
                return Ok(());
            };
            host.stopping.store(true, Ordering::Release);
            host.tx.take();
            (host.id, host.child.clone())
        };
        let mut deadline = std::time::Instant::now() + Duration::from_secs(20);
        let mut killed = false;
        let status = loop {
            {
                let mut child = child.lock().unwrap();
                if let Some(status) = child.try_wait()? {
                    break status;
                }
                if std::time::Instant::now() >= deadline {
                    ensure!(!killed, "Browser is still shutting down; retry closing");
                    match nix::sys::signal::killpg(
                        nix::unistd::Pid::from_raw(child.id() as i32),
                        nix::sys::signal::Signal::SIGKILL,
                    ) {
                        Ok(()) | Err(nix::errno::Errno::ESRCH) => {}
                        Err(e) => return Err(e).context("Stopping unresponsive browser"),
                    }
                    killed = true;
                    deadline = std::time::Instant::now() + Duration::from_secs(2);
                }
            }
            thread::sleep(Duration::from_millis(20));
        };
        let mut s = self.state.lock().unwrap();
        if s.host.as_ref().is_some_and(|h| h.id == generation) {
            s.host = None;
        }
        ensure!(
            status.success(),
            "Browser host exited with {status}; site data may not have finished saving"
        );
        if let Some(error) = lease_error {
            return Err(error).context("Retiring browser frame lease during shutdown");
        }
        Ok(())
    }
    fn event(&self, host: u64, v: Value) {
        let mut s = self.state.lock().unwrap();
        if !s.host.as_ref().is_some_and(|h| h.id == host) {
            return;
        }
        if let Some(req) = v["req"].as_u64().filter(|r| *r != 0) {
            if let Some(p) = s.pending.remove(&req) {
                let _ = p.reply.send(Reply::Host(v));
            }
            return;
        }
        let Ok(event) = serde_json::from_value::<TabEvent>(v) else {
            eprintln!("Ignoring malformed browser tab event");
            return;
        };
        let Some((session, t)) = s
            .tabs
            .iter_mut()
            .find(|(_, t)| t.surface.as_ref().is_some_and(|f| f.id == event.tab))
        else {
            return;
        };
        match event.kind {
            EventKind::State {
                url,
                title,
                back,
                forward,
                loading,
            } => {
                if t.status.url != url {
                    t.dismiss_menu();
                }
                let a = &mut t.status;
                a.url = url;
                a.title = title;
                a.back = back;
                a.forward = forward;
                a.loading = loading;
                if loading {
                    a.error = None;
                }
            }
            EventKind::Viewport { fixed } => {
                t.dismiss_menu();
                t.status.viewport = fixed;
            }
            EventKind::Control { epoch } => {
                if epoch == t.epoch {
                    t.status.handoff_pending = false;
                }
            }
            EventKind::Selection { text } => {
                t.status.selection = Arc::from(text);
            }
            EventKind::MenuClosed { request } => {
                if t.status
                    .context
                    .as_ref()
                    .is_some_and(|c| c.request == request)
                {
                    t.dismiss_menu();
                }
            }
            EventKind::ContextMenu { context } => {
                if t.menu_request != Some(context.request) {
                    return;
                }
                t.menu_request = None;
                t.status.context = Some(Arc::new(context));
            }
            EventKind::Document => {
                t.dismiss_menu();
                t.status.selection = Arc::default();
            }
            EventKind::Error { error } => {
                t.dismiss_menu();
                t.status.error = Some(error);
            }
            EventKind::OpenFailed { .. } | EventKind::Closed => {
                t.dismiss_menu();
                let reason = if let EventKind::OpenFailed { error } = event.kind {
                    t.status.error = Some(error.clone());
                    error
                } else {
                    "Browser tab closed".to_owned()
                };
                t.surface = None;
                t.status.surface_id = None;
                t.status.loading = false;
                t.status.handoff_pending = false;
                let session = session.clone();
                for (_, p) in s.pending.extract_if(|_, p| p.id == session) {
                    let _ = p.reply.send(Reply::Retired(reason.clone()));
                }
            }
            EventKind::Paint => {}
        }
        self.changed()
    }
    pub fn frame(&self, id: &str, last: Option<(u64, u32)>) -> Result<Option<Frame>> {
        let Some(f) = self
            .state
            .lock()
            .unwrap()
            .tabs
            .get(id)
            .and_then(|t| t.surface.clone())
        else {
            return Ok(None);
        };
        let mut header = [0u8; 44];
        let file = f.file.as_file();
        file.read_exact_at(&mut header, 0)?;
        let seq = u32::from_ne_bytes(header[0..4].try_into()?);
        let key = (f.id, seq);
        if seq == 0 || seq % 2 == 1 || Some(key) == last {
            return Ok(None);
        }
        let w = u32::from_ne_bytes(header[4..8].try_into()?);
        let h = u32::from_ne_bytes(header[8..12].try_into()?);
        if !(1..=MAX_SIDE).contains(&w) || !(1..=MAX_SIDE).contains(&h) {
            let mut end = [0; 4];
            file.read_exact_at(&mut end, 0)?;
            if u32::from_ne_bytes(end) != seq {
                return Ok(None);
            }
            bail!("Invalid CEF frame dimensions");
        }
        let byte_len = (w as usize) * (h as usize) * 4;
        let mut pixels = FramePixels {
            data: f
                .pool
                .lock()
                .unwrap()
                .as_mut()
                .and_then(Vec::pop)
                .unwrap_or_default(),
            pool: Arc::downgrade(&f.pool),
        };
        pixels.data.resize(byte_len, 0);
        file.read_exact_at(&mut pixels.data, 64)?;
        let mut end = [0; 4];
        file.read_exact_at(&mut end, 0)?;
        if u32::from_ne_bytes(end) != seq {
            return Ok(None);
        }
        let dx = u32::from_ne_bytes(header[28..32].try_into()?);
        let dy = u32::from_ne_bytes(header[32..36].try_into()?);
        let dw = u32::from_ne_bytes(header[36..40].try_into()?);
        let dh = u32::from_ne_bytes(header[40..44].try_into()?);
        let dirty = (dw > 0 && dh > 0 && dx.saturating_add(dw) <= w && dy.saturating_add(dh) <= h)
            .then_some((dx, dy, dw, dh));
        Ok(Some(Frame {
            key,
            width: w,
            height: h,
            bgra: Arc::new(pixels),
            dirty,
            view: (
                u32::from_ne_bytes(header[16..20].try_into()?),
                u32::from_ne_bytes(header[20..24].try_into()?),
            ),
            scale: f32::from_ne_bytes(header[24..28].try_into()?),
        }))
    }
}
impl Drop for Browser {
    fn drop(&mut self) {
        let Some(child) = self.state.get_mut().ok().and_then(|s| {
            s.pending.clear();
            let host = s.host.as_mut()?;
            host.stopping.store(true, Ordering::Release);
            host.tx.take();
            Some(host.child.clone())
        }) else {
            return;
        };
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        let mut child = child.lock().unwrap();
        loop {
            match child.try_wait() {
                Ok(Some(_)) | Err(_) => return,
                Ok(None) if std::time::Instant::now() >= deadline => {
                    let _ = nix::sys::signal::killpg(
                        nix::unistd::Pid::from_raw(child.id() as i32),
                        nix::sys::signal::Signal::SIGKILL,
                    );
                    let _ = child.wait();
                    return;
                }
                Ok(None) => thread::sleep(Duration::from_millis(10)),
            }
        }
    }
}

fn has_git_ancestor(dir: &Path) -> bool {
    dir.ancestors().any(|p| p.join(".git").exists())
}

fn profile_key(project: &Path) -> Result<String> {
    let checkout = project
        .canonicalize()
        .context("Cannot resolve browser project directory")?;
    let mut hash = Sha256::new();
    let out = if has_git_ancestor(&checkout) {
        match Command::new("git")
            .current_dir(&checkout)
            .args(["worktree", "list", "--porcelain", "-z"])
            .output()
        {
            Ok(out) => Some(out),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(e) => return Err(e.into()),
        }
    } else {
        None
    };
    let registered = out.as_ref().filter(|o| o.status.success()).and_then(|out| {
        out.stdout
            .split(|b| *b == 0)
            .filter_map(|field| field.strip_prefix(b"worktree "))
            .map(|path| Path::new(std::ffi::OsStr::from_bytes(path)))
            .filter(|path| checkout.starts_with(path))
            .max_by_key(|path| path.components().count())
    });
    if let Some(path) = registered {
        let common = Command::new("git")
            .current_dir(&checkout)
            .args(["rev-parse", "--path-format=absolute", "--git-common-dir"])
            .output()?;
        ensure!(
            common.status.success(),
            "Cannot resolve Git repository for browser profile"
        );
        let dir = Path::new(std::ffi::OsStr::from_bytes(
            common.stdout.strip_suffix(b"\n").unwrap_or(&common.stdout),
        ))
        .canonicalize()?;
        hash.update(b"git\0");
        hash.update(dir.as_os_str().as_bytes());
        hash.update(b"\0");
        hash.update(checkout.strip_prefix(path)?.as_os_str().as_bytes());
    } else {
        hash.update(b"path\0");
        hash.update(checkout.as_os_str().as_bytes());
    }
    Ok(format!("{:x}", hash.finalize()))
}

pub fn address(input: &str) -> Result<String> {
    let input = input.trim();
    ensure!(!input.is_empty(), "Enter an HTTP(S) address");
    let addr = if input.contains("://") {
        input.to_owned()
    } else if input == "localhost"
        || input.starts_with("localhost/")
        || input.starts_with("localhost:")
        || input.starts_with("127.")
        || input.starts_with("[::1]")
    {
        format!("http://{input}")
    } else {
        format!("https://{input}")
    };
    let u = url::Url::parse(&addr)?;
    ensure!(
        matches!(u.scheme(), "http" | "https")
            && u.host().is_some()
            && u.username().is_empty()
            && u.password().is_none(),
        "Only HTTP(S) addresses without embedded credentials are supported"
    );
    Ok(u.to_string())
}

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
enum AgentAction {
    Navigate {
        url: String,
    },
    Screenshot,
    Back,
    Forward,
    Reload,
    Stop,
    Click {
        x: Option<i32>,
        y: Option<i32>,
        r#ref: Option<String>,
    },
    Fill {
        r#ref: String,
        text: String,
    },
    Inspect,
    Evaluate {
        expression: String,
        timeout_ms: Option<u64>,
    },
    Viewport {
        width: Option<u32>,
        height: Option<u32>,
        mode: Option<String>,
    },
    Wait {
        role: Option<String>,
        name: Option<String>,
        state: Option<WaitState>,
        url: Option<String>,
        timeout_ms: Option<u64>,
    },
    Type {
        text: String,
    },
    Scroll {
        x: i32,
        y: i32,
        dy: i32,
    },
    Key {
        key: String,
    },
}
#[derive(Deserialize, serde::Serialize)]
#[serde(rename_all = "snake_case")]
enum WaitState {
    Appeared,
    Disappeared,
    Enabled,
}

#[derive(Clone)]
pub(crate) struct AgentTab {
    pub browser: Arc<Browser>,
    pub id: String,
    pub project: PathBuf,
}
impl AgentTab {
    pub async fn call(
        &self,
        args: &str,
        cancel: &CancellationToken,
    ) -> Result<(Value, Option<Vec<u8>>)> {
        let a: AgentAction = serde_json::from_str(args)?;
        let evaluating = matches!(a, AgentAction::Evaluate { .. });
        let capture = matches!(a, AgentAction::Screenshot)
            .then(|| {
                tempfile::Builder::new()
                    .prefix("radar-browser-shot-")
                    .suffix(".png")
                    .tempfile_in("/tmp")
            })
            .transpose()?;
        let ms = match &a {
            AgentAction::Evaluate { timeout_ms, .. } | AgentAction::Wait { timeout_ms, .. } => {
                let ms = timeout_ms.unwrap_or(5_000);
                ensure!(
                    (1..=60_000).contains(&ms),
                    "timeout_ms must be in 1..=60000"
                );
                ms
            }
            _ => 0,
        };
        let timeout = Duration::from_millis(ms) + Duration::from_secs(20);
        let mut msg = match a {
            AgentAction::Back => json!({"op":"back"}),
            AgentAction::Forward => json!({"op":"forward"}),
            AgentAction::Reload => json!({"op":"reload"}),
            AgentAction::Stop => json!({"op":"stop"}),
            AgentAction::Navigate { url } => json!({"op":"navigate","url":address(&url)?}),
            AgentAction::Screenshot => {
                json!({"op":"screenshot","file":capture.as_ref().unwrap().path().to_str().context("CEF requires a UTF-8 screenshot path")?})
            }
            AgentAction::Click { x, y, r#ref } => match (x, y, r#ref) {
                (Some(x), Some(y), None) => json!({"op":"click","x":x,"y":y}),
                (None, None, Some(r)) => json!({"op":"activate","ref":r}),
                _ => bail!("Click requires either x and y or ref"),
            },
            AgentAction::Fill { r#ref, text } => json!({"op":"fill","ref":r#ref,"text":text}),
            AgentAction::Evaluate { expression, .. } => {
                ensure!(
                    !expression.trim().is_empty(),
                    "Expected a JavaScript expression"
                );
                json!({"op":"evaluate","expression":expression,"timeout_ms":ms})
            }
            AgentAction::Inspect => {
                json!({"op":"inspect","snapshot":uuid::Uuid::new_v4().simple().to_string()})
            }
            AgentAction::Viewport {
                width,
                height,
                mode,
            } => match (width, height, mode.as_deref()) {
                (Some(w), Some(h), None)
                    if (1..=MAX_SIDE).contains(&w) && (1..=MAX_SIDE).contains(&h) =>
                {
                    json!({"op":"viewport","fixed":[w,h]})
                }
                (None, None, Some("fit")) => json!({"op":"viewport","fixed":null}),
                _ => bail!("Specify width and height in 1..={MAX_SIDE}, or mode: fit"),
            },
            AgentAction::Wait {
                role,
                name,
                state,
                url,
                ..
            } => match (role, name, state, url) {
                (None, None, None, Some(url)) => {
                    json!({"op":"wait","url":if url=="about:blank"{url}else{address(&url)?},"timeout_ms":ms})
                }
                (Some(role), Some(name), state, None) if !role.is_empty() => {
                    json!({"op":"wait","role":role,"name":name,"state":state.unwrap_or(WaitState::Appeared),"timeout_ms":ms})
                }
                _ => bail!("Wait requires either an exact URL or an accessible role and name"),
            },
            AgentAction::Scroll { x, y, dy } => json!({"op":"scroll","x":x,"y":y,"dy":dy}),
            AgentAction::Type { text } => json!({"op":"text","text":text}),
            AgentAction::Key { key } => {
                let (code, native) = match key.as_str() {
                    "Enter" => (13, 36),
                    "Tab" => (9, 23),
                    "Escape" => (27, 9),
                    "Backspace" => (8, 22),
                    "Delete" => (46, 119),
                    "ArrowDown" => (40, 116),
                    "ArrowUp" => (38, 111),
                    "ArrowLeft" => (37, 113),
                    "ArrowRight" => (39, 114),
                    _ => bail!("Unknown browser key"),
                };
                json!({"op":"key","code":code,"native":native})
            }
        };
        let eval_file = evaluating
            .then(|| {
                tempfile::Builder::new()
                    .prefix("radar-browser-eval-")
                    .tempfile_in("/tmp")
                    .context("Preparing private result file; expression was not run")
            })
            .transpose()?;
        if let Some(file) = &eval_file {
            msg["file"] = json!(file.path());
        }
        let (id, key, epoch, rx) = {
            let mut s = self.browser.state.lock().unwrap();
            ensure!(!cancel.is_cancelled(), "Browser action cancelled");
            ensure!(
                !s.tabs.get(&self.id).is_some_and(|t| t.status.user_control),
                "User has browser control; wait for handback"
            );
            let key = self.browser.ensure(&mut s, &self.id, &self.project)?;
            let epoch = s.tabs[&self.id].epoch;
            let id = s.serial();
            let (tx, rx) = oneshot::channel();
            msg["lease"] = json!(epoch);
            msg["req"] = json!(id);
            msg["tab"] = json!(key);
            s.send(msg)?;
            s.pending.insert(
                id,
                Pending {
                    id: self.id.clone(),
                    reply: tx,
                    cancel: cancel.clone(),
                },
            );
            (id, key, epoch, rx)
        };
        enum Outcome {
            LocalErr(anyhow::Error),
            Host(Result<Value>),
        }
        let outcome = tokio::select! {
            biased;
            _ = cancel.cancelled() => Outcome::LocalErr(anyhow!("Browser action cancelled")),
            reply = tokio::time::timeout(timeout, rx) => match reply {
                Ok(Ok(Reply::Retired(reason))) => bail!("{reason}"),
                Ok(Ok(Reply::Host(v))) => Outcome::Host(match v["error"].as_str() {
                    Some(error) => Err(anyhow!("{error}")),
                    None => Ok(v),
                }),
                Ok(Err(_)) => Outcome::LocalErr(anyhow!("Browser control revoked or tab closed")),
                Err(_) => Outcome::LocalErr(anyhow!("Browser timed out; check the page before retrying")),
            }
        };
        let lease_valid = |s: &State| {
            s.tabs.get(&self.id).is_some_and(|t| {
                t.epoch == epoch
                    && !t.status.user_control
                    && t.surface.as_ref().is_some_and(|f| f.id == key)
            })
        };
        let host_result = match outcome {
            Outcome::LocalErr(error) => {
                let mut s = self.browser.state.lock().unwrap();
                s.pending.remove(&id);
                let _ = s.send(json!({"op":"cancel","tab":key,"ticket":id}));
                return Err(error);
            }
            Outcome::Host(host_result) => {
                let s = self.browser.state.lock().unwrap();
                if host_result.is_err() {
                    let _ = s.send(json!({"op":"cancel","tab":key,"ticket":id}));
                }
                ensure!(lease_valid(&s), "Browser control was revoked");
                host_result
            }
        };
        let needs_blocking = match &host_result {
            Ok(value) => {
                capture.is_some()
                    || value.get("evaluation_json").is_some()
                    || value.get("eval_spill").is_some()
            }
            Err(e) => evaluating && e.to_string().len() > INLINE_BROWSER_BYTES,
        };
        let (final_result, kept_file) = if needs_blocking {
            tokio::task::spawn_blocking(move || {
                let mut kept = None;
                let res = host_result
                    .and_then(|mut value| {
                        if let Some(raw) = value.as_object_mut().unwrap().remove("evaluation_json") {
                            evaluation_value(
                                &mut value,
                                raw.as_str().context("Invalid evaluation response")?,
                            );
                            if let Some(path) = value.get("result_file").and_then(Value::as_str) {
                                kept = Some(PathBuf::from(path));
                            }
                        }
                        if let Some(kind) = value.as_object_mut().unwrap().remove("eval_spill") {
                            let file = eval_file.context("Unexpected evaluation spool response")?;
                            match file.keep() {
                                Ok((_, path)) => {
                                    kept = Some(path.clone());
                                    if kind == "error" {
                                        bail!(
                                            "Page evaluation failed. Complete error ({} bytes): {}",
                                            value["bytes"],
                                            path.display()
                                        );
                                    }
                                    value["result_file"] = json!(path);
                                }
                                Err(e) => {
                                    let raw = fs::read_to_string(e.file.path()).context(
                                        "Reading evaluation result after preservation failed",
                                    )?;
                                    if kind == "error" {
                                        bail!("Could not preserve page error ({}): {raw}", e.error);
                                    }
                                    value["warning"] = json!(format!(
                                        "Could not preserve result ({}); returning complete JSON text inline",
                                        e.error
                                    ));
                                    value["value_json"] = json!(raw);
                                }
                            }
                        }
                        let pixels = capture.map(|file| fs::read(file.path())).transpose()?;
                        Ok((value, pixels))
                    })
                    .map_err(|e| {
                        if evaluating {
                            let reason = e.to_string();
                            if reason.len() > INLINE_BROWSER_BYTES {
                                return anyhow!(
                                    "{}",
                                    crate::output::preserve_text(&reason, INLINE_BROWSER_BYTES)
                                );
                            }
                        }
                        e
                    });
                (res, kept)
            })
            .await
            .context("Browser result worker")?
        } else {
            (host_result.map(|value| (value, None)), None)
        };
        if !lease_valid(&self.browser.state.lock().unwrap()) {
            if let Some(path) = kept_file {
                let _ = fs::remove_file(path);
            }
            bail!("Browser control was revoked");
        }
        let (mut value, pixels) = final_result?;
        value.as_object_mut().unwrap().remove("req");
        Ok((value, pixels))
    }
}

const INLINE_BROWSER_BYTES: usize = 40_000;

fn save_browser_json(prefix: &str, bytes: &[u8]) -> Result<PathBuf> {
    let mut file = tempfile::Builder::new()
        .prefix(prefix)
        .suffix(".json")
        .tempfile_in("/tmp")?;
    file.write_all(bytes)?;
    Ok(file.keep()?.1)
}

fn evaluation_value(reply: &mut Value, raw: &str) {
    if raw.len() <= INLINE_BROWSER_BYTES {
        match serde_json::from_str::<Value>(raw) {
            Ok(v) => {
                reply["value"] = v;
                return;
            }
            Err(e) => {
                reply["warning"] = json!(format!(
                    "Could not decode result inline ({e}); returning original page output"
                ))
            }
        }
    }
    match save_browser_json("radar-browser-eval-", raw.as_bytes()) {
        Ok(path) => {
            reply["result_file"] = json!(path);
            reply["bytes"] = json!(raw.len());
        }
        Err(e) => {
            reply["warning"] = json!(format!(
                "Could not save result in /tmp: {e}; returning complete JSON text inline"
            ));
            reply["value_json"] = json!(raw);
        }
    }
}

pub(crate) fn externalize_snapshot(value: &mut Value) {
    let bytes = serde_json::to_vec(value).expect("JSON snapshot");
    if bytes.len() <= INLINE_BROWSER_BYTES {
        return;
    }
    match save_browser_json("radar-browser-ax-", &bytes) {
        Ok(path) => *value = json!({"url":value["url"],"snapshot_file":path,"bytes":bytes.len()}),
        Err(e) => {
            value["warning"] = json!(format!(
                "Could not preserve snapshot in /tmp: {e}; returning complete snapshot inline"
            ))
        }
    }
}

#[cfg(test)]
mod tests;
