use crate::output::{OutputBuffer, character_budget};
use anyhow::{Context, Result, bail};
use async_io::Async;
use filedescriptor::FileDescriptor;
use nix::{
    sys::signal::{Signal, killpg},
    unistd::Pid,
};
use portable_pty::{CommandBuilder, PtySize, native_pty_system};
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    os::unix::process::ExitStatusExt,
    path::{Path, PathBuf},
    process::{ExitStatus, Stdio},
    sync::{
        Arc, Mutex, Weak,
        atomic::{AtomicI32, AtomicUsize, Ordering},
    },
    thread,
    time::{Duration, Instant},
};
use tokio_util::sync::CancellationToken;

const BUFFER_LIMIT: usize = 1024 * 1024;
const COMMAND_LIMIT: usize = 64;
fn exit_code(status: ExitStatus) -> i32 {
    status
        .code()
        .unwrap_or_else(|| 128 + status.signal().expect("terminated by signal"))
}

fn exec_yield() -> u64 {
    10_000
}
fn stdin_yield() -> u64 {
    250
}
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExecArgs {
    pub cmd: String,
    pub workdir: Option<PathBuf>,
    pub shell: Option<String>,
    pub login: Option<bool>,
    #[serde(default)]
    pub tty: bool,
    #[serde(default = "exec_yield")]
    pub yield_time_ms: u64,
    pub max_output_tokens: Option<usize>,
    pub timeout_ms: Option<u64>,
}
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StdinArgs {
    pub session_id: i32,
    #[serde(default)]
    pub chars: String,
    #[serde(default = "stdin_yield")]
    pub yield_time_ms: u64,
    pub max_output_tokens: Option<usize>,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum CommandStatus {
    Running,
    Succeeded,
    Failed,
    Interrupted,
}
pub type CommandObserver = Arc<dyn Fn(CommandStatus) -> Result<()> + Send + Sync>;

#[derive(Serialize)]
pub struct CommandOutput {
    pub chunk_id: String,
    pub wall_time_seconds: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session_id: Option<i32>,
    pub original_token_count: u64,
    pub output: String,
    #[serde(flatten)]
    pub(crate) saved: Option<crate::output::SavedOutput>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub notice: Option<String>,
    #[serde(skip)]
    pub failed: bool,
}

impl std::fmt::Display for CommandOutput {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        writeln!(f, "Wall time: {:.3} seconds", self.wall_time_seconds)?;
        if let Some(id) = self.session_id {
            writeln!(f, "Process running with session ID {id}")?;
        } else if let Some(code) = self.exit_code {
            writeln!(f, "Process exited with code {code}")?;
        }
        if let Some(notice) = &self.notice {
            writeln!(f, "{notice}")?;
        }
        write!(f, "Output:\n{}", self.output)
    }
}

#[derive(Default)]
struct Output {
    buffer: OutputBuffer,
    exit: Option<std::io::Result<i32>>,
    stopped: bool,
    readers: usize,
}
type SharedOutput = Arc<(Mutex<Output>, tokio::sync::Notify)>;
enum Read<'a> {
    Start(&'a CancellationToken),
    Poll,
    AfterWrite,
}
struct Process {
    cwd: PathBuf,
    output: SharedOutput,
    stdin: Option<tokio::sync::Mutex<Weak<Async<FileDescriptor>>>>,
    runtime: tokio::runtime::Handle,
    pid: u32,
}
impl Process {
    fn is_running(&self) -> bool {
        self.output.0.lock().expect("output lock").exit.is_none()
    }
    async fn wait_for_exit(&self) {
        loop {
            let notified = self.output.1.notified();
            if !self.is_running() {
                return;
            }
            notified.await;
        }
    }
    fn stop(&self) -> bool {
        let mut state = self.output.0.lock().expect("output lock");
        if state.stopped || state.exit.is_some() {
            return false;
        }
        state.stopped = true;
        let _ = killpg(Pid::from_raw(self.pid as i32), Signal::SIGKILL);
        true
    }
    fn read(
        &self,
        id: i32,
        wait: u64,
        max_output_tokens: Option<usize>,
        cancel: &CancellationToken,
        read: Read<'_>,
    ) -> Result<CommandOutput> {
        let started = Instant::now();
        self.runtime.block_on(async {
            let deadline = tokio::time::sleep(Duration::from_millis(wait.min(300_000)));
            if let Read::Start(panel_stop) = read {
                tokio::select! {
                    biased;
                    _ = self.wait_for_exit() => return,
                    _ = cancel.cancelled() => { self.stop(); }
                    _ = panel_stop.cancelled() => {}
                    _ = deadline => return,
                }
                let _ = tokio::time::timeout(Duration::from_secs(3), self.wait_for_exit()).await;
            } else {
                tokio::select! {
                    _ = cancel.cancelled() => {}
                    _ = self.wait_for_exit() => {}
                    _ = deadline => {}
                }
            }
        });
        let mut output = self.output.0.lock().expect("process output lock");
        if !matches!(read, Read::Start(_)) && cancel.is_cancelled() {
            bail!(
                "Wait stopped. Use write_stdin with session_id {id} to collect remaining output."
            );
        }
        let complete = output.exit.is_some();
        let buffered = output.buffer.byte_len();
        let body = output
            .buffer
            .read(
                max_output_tokens.map_or(usize::MAX, character_budget),
                complete,
            )
            .with_context(|| {
                format!("Could not return command output. Retry write_stdin with session_id {id}")
            })?;
        let exit_code = output
            .exit
            .as_ref()
            .and_then(|exit| exit.as_ref().ok())
            .copied();
        let notice = match &output.exit {
            Some(Err(error)) => Some(format!("Could not determine command exit status: {error}")),
            Some(_) if output.stopped => Some("Command stopped. Side effects already performed are not undone.".into()),
            None if output.stopped => Some("Stop requested. Poll this session for remaining output.".into()),
            None if matches!(read, Read::Poll) && body.text.is_empty() => Some("No new output. Do independent work before polling again. If you only need the exit result, set yield_time_ms to 300000 on both write_stdin and the enclosing @exec cell; the wait returns early on exit. Use shorter polls for intermediate output.".into()),
            _ => None,
        };
        Ok(CommandOutput {
            chunk_id: crate::store::id(),
            wall_time_seconds: started.elapsed().as_secs_f64(),
            exit_code,
            session_id: (!complete).then_some(id),
            original_token_count: (buffered - output.buffer.byte_len()).div_ceil(4),
            output: body.text,
            saved: body.saved,
            notice,
            failed: complete && (output.stopped || exit_code != Some(0)),
        })
    }
}
async fn append(output: &SharedOutput, bytes: &[u8]) {
    {
        let mut state = output.0.lock().expect("output lock");
        if !state.buffer.would_spill(bytes.len(), BUFFER_LIMIT) {
            state.buffer.append(bytes, BUFFER_LIMIT);
            return;
        }
    }
    let output = output.clone();
    let chunk = bytes.to_vec();
    tokio::task::spawn_blocking(move || {
        output
            .0
            .lock()
            .expect("output lock")
            .buffer
            .append(&chunk, BUFFER_LIMIT)
    })
    .await
    .expect("output spool worker");
}
async fn finish_reader(output: &SharedOutput, error: Option<std::io::Error>) {
    if let Some(e) = error
        && e.raw_os_error() != Some(5)
    {
        append(output, format!("\n[Output read failed: {e}]").as_bytes()).await;
    }
    output.0.lock().expect("output lock").readers -= 1;
    output.1.notify_waiters();
}
async fn wait_for_readers(output: &SharedOutput) {
    loop {
        let notified = output.1.notified();
        if output.0.lock().expect("output lock").readers == 0 {
            return;
        }
        notified.await;
    }
}
async fn pipe_reader(mut source: impl tokio::io::AsyncRead + Unpin, output: SharedOutput) {
    use tokio::io::AsyncReadExt;
    let mut buffer = [0; 8192];
    let error = loop {
        match source.read(&mut buffer).await {
            Ok(0) => break None,
            Ok(n) => append(&output, &buffer[..n]).await,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => break Some(e),
        }
    };
    finish_reader(&output, error).await;
}
async fn pty_reader(source: Arc<Async<FileDescriptor>>, output: SharedOutput) {
    let mut buffer = [0; 8192];
    let error = loop {
        tokio::task::consume_budget().await;
        match source
            .read_with(|fd| Ok(rustix::io::read(fd, &mut buffer[..])?))
            .await
        {
            Ok(0) => break None,
            Ok(n) => append(&output, &buffer[..n]).await,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => break Some(e),
        }
    };
    drop(source);
    finish_reader(&output, error).await;
}
#[cfg(test)]
fn shared_runtime() -> tokio::runtime::Handle {
    static RUNTIME: std::sync::OnceLock<tokio::runtime::Runtime> = std::sync::OnceLock::new();
    RUNTIME
        .get_or_init(|| {
            tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .build()
                .expect("execution runtime")
        })
        .handle()
        .clone()
}

struct PendingStatus(Arc<AtomicUsize>);
impl Drop for PendingStatus {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Release);
    }
}

pub struct Shell {
    pending_status: Arc<AtomicUsize>,
    cwd: PathBuf,
    slots: Arc<tokio::sync::Semaphore>,
    processes: Mutex<HashMap<i32, Arc<Process>>>,
    next: AtomicI32,
    runtime: tokio::runtime::Handle,
}
impl Shell {
    #[cfg(test)]
    pub(crate) fn new(cwd: PathBuf) -> Self {
        Self::with_runtime(cwd, shared_runtime())
    }
    pub fn with_runtime(cwd: PathBuf, runtime: tokio::runtime::Handle) -> Self {
        Self {
            pending_status: Arc::new(AtomicUsize::new(0)),
            runtime,
            cwd,
            slots: Arc::new(tokio::sync::Semaphore::new(COMMAND_LIMIT)),
            processes: Mutex::new(HashMap::new()),
            next: AtomicI32::new(rand::random_range(1_000..i32::MAX / 2)),
        }
    }
    pub(crate) fn cwd(&self) -> &Path {
        &self.cwd
    }
    pub fn runtime(&self) -> &tokio::runtime::Handle {
        &self.runtime
    }
    pub fn exec(&self, args: ExecArgs, cancel: &CancellationToken) -> Result<CommandOutput> {
        self.exec_observed(args, cancel, None)
    }
    pub(crate) fn exec_observed(
        &self,
        args: ExecArgs,
        cancel: &CancellationToken,
        tracking: Option<(&CancellationToken, CommandObserver)>,
    ) -> Result<CommandOutput> {
        let stop = tracking.as_ref().map_or(cancel, |(stop, _)| *stop);
        if cancel.is_cancelled() || stop.is_cancelled() {
            bail!("Execution cancelled");
        }
        let slot = self.slots.clone().try_acquire_owned().map_err(|_| {
            anyhow::anyhow!(
                "{COMMAND_LIMIT} commands are running. Wait for a command to finish before starting another."
            )
        })?;
        let cwd = args
            .workdir
            .map(|p| self.cwd.join(p))
            .unwrap_or_else(|| self.cwd.clone());
        let cwd = cwd
            .canonicalize()
            .with_context(|| format!("Cannot open command directory {}", cwd.display()))?;
        let shell = args
            .shell
            .unwrap_or_else(|| std::env::var("SHELL").unwrap_or_else(|_| "/bin/sh".into()));
        let flag = if args.login.unwrap_or(true) {
            "-lc"
        } else {
            "-c"
        };
        let output = Arc::new((
            Mutex::new(Output {
                readers: if args.tty { 1 } else { 2 },
                ..Output::default()
            }),
            tokio::sync::Notify::new(),
        ));
        let process = if args.tty {
            let pair = native_pty_system().openpty(PtySize {
                rows: 24,
                cols: 100,
                pixel_width: 0,
                pixel_height: 0,
            })?;
            let mut cmd = CommandBuilder::new(shell);
            cmd.args([flag, &args.cmd]);
            cmd.cwd(&cwd);
            cmd.env("TERM", "xterm-256color");
            let master_fd = pair
                .master
                .as_raw_fd()
                .context("PTY has no Unix descriptor")?;
            let pty = Arc::new(Async::new(FileDescriptor::dup(&master_fd)?)?);
            let mut child = pair.slave.spawn_command(cmd).context("Start PTY command")?;
            let pid = match child.process_id() {
                Some(pid) => pid,
                None => {
                    let _ = child.kill();
                    let _ = child.wait();
                    bail!("Missing PTY process id");
                }
            };
            self.runtime.spawn(pty_reader(pty.clone(), output.clone()));
            drop(pair.slave);
            let state = output.clone();
            let runtime = self.runtime.clone();
            thread::spawn(move || {
                runtime.block_on(wait_for_readers(&state));
                let status = rustix::io::retry_on_intr(|| {
                    rustix::process::waitpid(
                        rustix::process::Pid::from_raw(pid as i32),
                        rustix::process::WaitOptions::empty(),
                    )
                })
                .map(|result| {
                    let (_, status) = result.expect("blocking waitpid");
                    exit_code(ExitStatus::from_raw(status.as_raw()))
                })
                .map_err(std::io::Error::from);
                drop(child);
                drop(pair.master);
                drop(slot);
                state.0.lock().expect("output lock").exit = Some(status);
                state.1.notify_waiters();
            });
            Arc::new(Process {
                cwd,
                output,
                stdin: Some(tokio::sync::Mutex::new(Arc::downgrade(&pty))),
                runtime: self.runtime.clone(),
                pid,
            })
        } else {
            let _runtime = self.runtime.enter();
            let mut child = tokio::process::Command::new(shell)
                .args([flag, &args.cmd])
                .current_dir(&cwd)
                .process_group(0)
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .context("Start shell command")?;
            let pid = child.id().expect("spawned child");
            self.runtime.spawn(pipe_reader(
                child.stdout.take().expect("piped stdout"),
                output.clone(),
            ));
            self.runtime.spawn(pipe_reader(
                child.stderr.take().expect("piped stderr"),
                output.clone(),
            ));
            let state = output.clone();
            self.runtime.spawn(async move {
                wait_for_readers(&state).await;
                let status = child.wait().await.map(exit_code);
                drop(slot);
                state.0.lock().expect("output lock").exit = Some(status);
                state.1.notify_waiters();
            });
            Arc::new(Process {
                cwd,
                output,
                stdin: None,
                runtime: self.runtime.clone(),
                pid,
            })
        };
        if let Some(timeout) = args.timeout_ms {
            let process = process.clone();
            self.runtime.spawn(async move {
                let delay = Duration::from_millis(timeout.min(86_400_000));
                tokio::select! {
                    _ = process.wait_for_exit() => (),
                    _ = tokio::time::sleep(delay) => { process.stop(); }
                }
            });
        }
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        self.processes
            .lock()
            .expect("process lock")
            .insert(id, process.clone());
        if let Some((_, observer)) = tracking {
            self.pending_status.fetch_add(1, Ordering::AcqRel);
            let pending = PendingStatus(self.pending_status.clone());
            if let Err(error) = observer(CommandStatus::Running) {
                process.stop();
                self.processes.lock().expect("process lock").remove(&id);
                return Err(error);
            }
            let watched = process.clone();
            let stop = stop.clone();
            self.runtime.spawn(async move {
                let _pending = pending;
                let interrupted = tokio::select! {
                    biased;
                    _ = watched.wait_for_exit() => false,
                    _ = stop.cancelled() => {
                        let interrupted = watched.stop();
                        watched.wait_for_exit().await;
                        interrupted
                    }
                };
                let status = {
                    let state = watched.output.0.lock().expect("output lock");
                    if interrupted {
                        CommandStatus::Interrupted
                    } else if state.stopped || !matches!(state.exit, Some(Ok(0))) {
                        CommandStatus::Failed
                    } else {
                        CommandStatus::Succeeded
                    }
                };
                match tokio::task::spawn_blocking(move || observer(status)).await {
                    Ok(Ok(())) => {}
                    Ok(Err(error)) => eprintln!("Could not record command exit: {error:#}"),
                    Err(error) => eprintln!("Command exit recorder failed: {error}"),
                }
            });
        }
        let result = process.read(
            id,
            args.yield_time_ms,
            args.max_output_tokens,
            cancel,
            Read::Start(stop),
        );
        let cancelled = cancel.is_cancelled();
        if cancelled {
            process.stop();
        }
        let output = result?;
        if output.session_id.is_none() {
            self.processes.lock().expect("process lock").remove(&id);
        }
        if cancelled && (output.session_id.is_some() || output.failed) {
            bail!("Command cancelled. {output}");
        }
        Ok(output)
    }
    pub fn write(&self, args: StdinArgs, cancel: &CancellationToken) -> Result<CommandOutput> {
        let process = self
            .processes
            .lock()
            .expect("process lock")
            .get(&args.session_id)
            .cloned()
            .context("Unknown or already closed command session; start a new command")?;
        if !args.chars.is_empty() {
            let stdin = process.stdin.as_ref().context(
                "stdin is closed for this session; rerun exec_command with tty=true for interactive input",
            )?;
            self.runtime.block_on(async {
                let writer = tokio::select! {
                    biased;
                    _ = cancel.cancelled() => bail!("Input cancelled before writing"),
                    lock = stdin.lock() => lock,
                };
                let stdin = writer.upgrade().context("PTY stdin closed; poll the session for remaining output")?;
                let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
                let mut remaining = args.chars.as_bytes();
                while !remaining.is_empty() {
                    let written = tokio::select! {
                        biased;
                        _ = cancel.cancelled() => bail!("Input cancelled; some bytes may already have been sent. Poll session {} before sending more.", args.session_id),
                        _ = tokio::time::sleep_until(deadline) => bail!("PTY input stalled; {} bytes were not sent. Poll the session before sending more.", remaining.len()),
                        result = stdin.write_with(|fd| Ok(rustix::io::write(fd, remaining)?)) => result,
                    };
                    match written {
                        Ok(0) => bail!("PTY stdin closed"),
                        Ok(n) => remaining = &remaining[n..],
                        Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                        Err(e) => return Err(e.into()),
                    }
                }
                Ok(())
            })?;
        }
        let output = process.read(
            args.session_id,
            args.yield_time_ms,
            args.max_output_tokens,
            cancel,
            if args.chars.is_empty() {
                Read::Poll
            } else {
                Read::AfterWrite
            },
        )?;
        if output.session_id.is_none() {
            self.processes
                .lock()
                .expect("process lock")
                .remove(&args.session_id);
        }
        Ok(output)
    }
    #[cfg(test)]
    pub(crate) async fn settled(&self) {
        let processes: Vec<_> = self.processes.lock().unwrap().values().cloned().collect();
        for process in processes {
            process.wait_for_exit().await;
        }
        tokio::time::timeout(Duration::from_secs(10), async {
            while self.pending_status.load(Ordering::Acquire) != 0 {
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        })
        .await
        .expect("command statuses settle");
    }

    pub fn is_executing(&self) -> bool {
        self.pending_status.load(Ordering::Acquire) > 0 || self.has_running_commands()
    }
    pub(crate) fn has_running_commands(&self) -> bool {
        self.processes
            .lock()
            .expect("process lock")
            .values()
            .any(|p| p.is_running())
    }
    pub(crate) fn running_in(&self, path: &Path) -> bool {
        self.processes
            .lock()
            .expect("process lock")
            .values()
            .any(|p| p.cwd.starts_with(path) && p.is_running())
    }
    pub(crate) fn stop_running_commands(&self) -> impl Future<Output = Result<()>> + use<> {
        let running: Vec<_> = self
            .processes
            .lock()
            .expect("process lock")
            .values()
            .filter(|p| p.is_running())
            .cloned()
            .collect();
        for process in &running {
            process.stop();
        }
        async move {
            tokio::time::timeout(Duration::from_secs(3), async {
                for process in running {
                    process.wait_for_exit().await;
                }
            })
            .await
            .context("Commands have not finished stopping.")
        }
    }
    pub fn has_work(&self) -> bool {
        !self.processes.lock().expect("process lock").is_empty()
    }
    pub fn stop_all(&self) {
        for process in self.processes.lock().expect("process lock").values() {
            process.stop();
        }
    }
}
impl Drop for Shell {
    fn drop(&mut self) {
        self.stop_all();
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rejected_running_checkpoint_does_not_leave_a_handle_or_publish_exit() {
        let shell = Shell::new(std::env::temp_dir());
        let (tx, rx) = std::sync::mpsc::channel();
        let args =
            serde_json::from_value(serde_json::json!({"cmd":"exit 0","login":false})).unwrap();
        let result = shell.exec_observed(
            args,
            &CancellationToken::new(),
            Some((
                &CancellationToken::new(),
                Arc::new(move |status| {
                    tx.send(status).unwrap();
                    anyhow::bail!("cannot publish")
                }),
            )),
        );
        assert!(result.is_err());
        assert!(!shell.has_work());
        assert_eq!(rx.into_iter().collect::<Vec<_>>(), [CommandStatus::Running]);
    }
    #[test]
    fn command_status_includes_children_retaining_output_after_shell_exit() {
        let dir = tempfile::tempdir().unwrap();
        let mut shell = Shell::new(dir.path().into());
        shell.slots = Arc::new(tokio::sync::Semaphore::new(1));
        let next = || {
            shell.exec(
                serde_json::from_value(serde_json::json!({"cmd":"printf next", "login":false}))
                    .unwrap(),
                &CancellationToken::new(),
            )
        };
        for name in ["release", "emitted", "hold"] {
            crate::test_support::fifo(&dir.path().join(name));
        }
        let (events, received) = std::sync::mpsc::channel();
        let result = shell
            .exec_observed(
                serde_json::from_value(serde_json::json!({
                    "cmd": "(cat release >/dev/null; printf unread; printf x >emitted; cat hold >/dev/null) &",
                    "login": false, "yield_time_ms": 0
                }))
                .unwrap(),
                &CancellationToken::new(),
                Some((
                    &CancellationToken::new(),
                    Arc::new(move |status| {
                        events.send(status).unwrap();
                        Ok(())
                    }),
                )),
            )
            .unwrap();
        let id = result.session_id.unwrap();
        assert_eq!(received.recv().unwrap(), CommandStatus::Running);
        std::fs::write(dir.path().join("release"), "").unwrap();
        assert_eq!(std::fs::read(dir.path().join("emitted")).unwrap(), b"x");
        assert!(matches!(
            received.try_recv(),
            Err(std::sync::mpsc::TryRecvError::Empty)
        ));
        assert!(next().is_err());
        shell.stop_all();
        assert_eq!(received.recv().unwrap(), CommandStatus::Failed);
        assert_eq!(next().unwrap().output, "next");
        let poll = || {
            shell.write(
                StdinArgs {
                    session_id: id,
                    chars: String::new(),
                    yield_time_ms: 0,
                    max_output_tokens: None,
                },
                &CancellationToken::new(),
            )
        };
        assert!(poll().unwrap().output.ends_with("unread"));
        assert!(poll().is_err(), "consumed results release their handle");
    }

    #[test]
    fn command_status_publication_keeps_execution_live_after_result_is_consumed() {
        let shell = Shell::new(std::env::temp_dir());
        let (events, received) = std::sync::mpsc::channel();
        let (release, gate) = std::sync::mpsc::channel();
        let gate = Mutex::new(gate);
        let output = shell
            .exec_observed(
                serde_json::from_value(serde_json::json!({"cmd": "exit 7", "login": false}))
                    .unwrap(),
                &CancellationToken::new(),
                Some((
                    &CancellationToken::new(),
                    Arc::new(move |status| {
                        events.send(status).unwrap();
                        if status != CommandStatus::Running {
                            gate.lock().unwrap().recv().unwrap();
                        }
                        Ok(())
                    }),
                )),
            )
            .unwrap();
        assert!(output.failed);
        assert_eq!(received.recv().unwrap(), CommandStatus::Running);
        assert_eq!(received.recv().unwrap(), CommandStatus::Failed);
        assert!(
            !shell.has_work(),
            "the completed result was already consumed"
        );
        assert!(
            shell.is_executing(),
            "do not evict a transcript before the exit event is saved"
        );
        release.send(()).unwrap();
        shell.runtime.block_on(shell.settled());
    }

    #[test]
    fn command_and_poll_preserve_oversized_output_after_session_closes() {
        let dir = tempfile::tempdir().unwrap();
        let cancel = CancellationToken::new();
        let text = "αβ start\nλ中λ中λ中\nend 界Ω";
        std::fs::write(dir.path().join("text"), text).unwrap();
        let shell = Shell::new(dir.path().into());
        let first = shell
            .exec(
                serde_json::from_value(serde_json::json!({
                    "cmd": "cat text", "login": false, "max_output_tokens": 1
                }))
                .unwrap(),
                &cancel,
            )
            .unwrap();
        assert!(!first.failed);
        assert_eq!(first.original_token_count, text.len().div_ceil(4) as u64);
        let saved = serde_json::to_value(&first).unwrap();
        assert_eq!(saved["output_bytes"], text.len());
        assert_eq!(saved["output_reason"], "budget");
        assert_eq!(
            std::fs::read(saved["output_file"].as_str().unwrap()).unwrap(),
            text.as_bytes()
        );
        assert!(first.output.contains("αβ"));
        assert!(first.output.ends_with("界Ω"));
        assert!(!first.output.contains("λ中"));

        let bytes: Vec<_> = (0..1137).map(|i| ((i * 17 + i / 29) % 251) as u8).collect();
        std::fs::write(dir.path().join("binary"), &bytes).unwrap();
        crate::test_support::fifo(&dir.path().join("release"));
        let initial = shell
            .exec(
                serde_json::from_value(serde_json::json!({
                    "cmd": "cat release >/dev/null; cat binary >&2; exit 7",
                    "login": false, "yield_time_ms": 0
                }))
                .unwrap(),
                &cancel,
            )
            .unwrap();
        let session_id = initial.session_id.unwrap();
        std::fs::write(dir.path().join("release"), "").unwrap();
        shell.runtime.block_on(shell.settled());
        let result = shell
            .write(
                StdinArgs {
                    session_id,
                    chars: String::new(),
                    yield_time_ms: 3000,
                    max_output_tokens: Some(1),
                },
                &cancel,
            )
            .unwrap();
        assert!(result.failed);
        assert!(!shell.has_work());
        drop(shell);
        assert_eq!(crate::test_support::saved_output(&result.output), bytes);
        let saved = serde_json::to_value(&result).unwrap();
        assert_eq!(saved["output_reason"], "non_utf8");
        assert_eq!(saved["invalid_utf8_offset"], 8);
        assert_eq!(saved["output_bytes"], bytes.len());
        assert_eq!(
            crate::test_support::saved_output(&first.output),
            text.as_bytes()
        );
    }

    #[test]
    fn stopping_before_first_yield_preserves_output_for_the_invocation() {
        for stop_cell in [true, false] {
            let dir = tempfile::tempdir().unwrap();
            let shell = Shell::new(dir.path().into());
            let cell = CancellationToken::new();
            let panel = CancellationToken::new();
            for name in ["ready", "hold"] {
                crate::test_support::fifo(&dir.path().join(name));
            }
            let args = serde_json::from_value(serde_json::json!({
                "cmd": "printf 'before stop'; printf x >ready; cat hold >/dev/null",
                "login": false, "yield_time_ms": 300000,
            }))
            .unwrap();
            let result = thread::scope(|scope| {
                let job = scope.spawn(|| {
                    shell.exec_observed(args, &cell, Some((&panel, Arc::new(|_| Ok(())))))
                });
                assert_eq!(std::fs::read(dir.path().join("ready")).unwrap(), b"x");
                if stop_cell {
                    cell.cancel()
                } else {
                    panel.cancel()
                }
                job.join().unwrap()
            });
            if stop_cell {
                assert!(result.err().unwrap().to_string().contains("before stop"));
            } else {
                let output = result.unwrap();
                assert!(output.failed && output.output.contains("before stop"));
            }
            assert!(
                !shell.has_work(),
                "the initial read collected the stopped process"
            );
        }
    }

    #[test]
    fn timeout_terminates_descendants_after_shell_leader_exits() {
        let dir = tempfile::tempdir().unwrap();
        crate::test_support::fifo(&dir.path().join("hold"));
        let shell = Shell::new(dir.path().into());
        let out = shell
            .exec(
                serde_json::from_value(serde_json::json!({
                    "cmd": "cat hold >/dev/null &",
                    "login": false, "yield_time_ms": 5000, "timeout_ms": 100
                }))
                .unwrap(),
                &CancellationToken::new(),
            )
            .unwrap();
        assert!(out.failed);
        assert!(!shell.has_work());
    }

    #[test]
    fn yielded_output_is_consumed_once_and_stderr_is_kept() {
        let dir = tempfile::tempdir().unwrap();
        let shell = Shell::new(dir.path().into());
        let cancel = CancellationToken::new();
        for name in ["ready", "release"] {
            crate::test_support::fifo(&dir.path().join(name));
        }
        let first = shell
            .exec(
                serde_json::from_value(serde_json::json!({
                    "cmd": r"printf 'before\347' >&2; printf x >ready; cat release >/dev/null; printf '\225\214after' >&2; exit 7",
                    "login": false, "yield_time_ms": 0
                }))
                .unwrap(),
                &cancel,
            )
            .unwrap();
        let session_id = first.session_id.unwrap();
        assert_eq!(std::fs::read(dir.path().join("ready")).unwrap(), b"x");
        let mut before = first.output;
        let deadline = Instant::now() + Duration::from_secs(5);
        while before.len() < "before".len() {
            assert!(
                Instant::now() < deadline,
                "timed out waiting for stderr: {before:?}"
            );
            let next = shell
                .write(
                    StdinArgs {
                        session_id,
                        chars: String::new(),
                        yield_time_ms: 20,
                        max_output_tokens: None,
                    },
                    &cancel,
                )
                .unwrap();
            assert!(!next.failed);
            before.push_str(&next.output);
        }
        assert_eq!(before, "before");
        let empty = shell
            .write(
                StdinArgs {
                    session_id,
                    chars: String::new(),
                    yield_time_ms: 0,
                    max_output_tokens: None,
                },
                &cancel,
            )
            .unwrap();
        assert_eq!(empty.output, "");
        assert_eq!(empty.session_id, Some(session_id));
        assert!(empty.exit_code.is_none());

        std::fs::write(dir.path().join("release"), "").unwrap();
        shell.runtime.block_on(shell.settled());
        let second = shell
            .write(
                StdinArgs {
                    session_id,
                    chars: String::new(),
                    yield_time_ms: 2000,
                    max_output_tokens: None,
                },
                &cancel,
            )
            .unwrap();
        assert!(second.failed);
        assert_eq!(second.exit_code, Some(7));
        assert!(second.session_id.is_none());
        assert!(!first.failed);
        assert_eq!(second.output, "界after", "the first marker must not replay");
    }

    #[test]
    fn signal_exit_codes_agree_for_pipe_and_pty_commands() {
        let shell = Shell::new(std::env::temp_dir());
        for tty in [false, true] {
            let args = serde_json::from_value(serde_json::json!({
                "cmd":"kill -KILL $$", "shell":"/bin/sh", "login":false, "tty":tty
            }))
            .unwrap();
            let result = shell.exec(args, &CancellationToken::new()).unwrap();
            assert_eq!(result.exit_code, Some(137));
            assert!(result.failed);
        }
    }

    #[test]
    fn pty_accepts_input() {
        let dir = tempfile::tempdir().unwrap();
        let shell = Shell::new(dir.path().into());
        let cancel = CancellationToken::new();
        let first = shell
            .exec(
                serde_json::from_value(serde_json::json!({
                    "cmd": "read value; printf 'received:%s' \"$value\"",
                    "tty": true, "login": false, "yield_time_ms": 10
                }))
                .unwrap(),
                &cancel,
            )
            .unwrap();
        let session_id = first.session_id.unwrap();
        let out = shell
            .write(
                StdinArgs {
                    session_id,
                    chars: "asymmetric\n".into(),
                    yield_time_ms: 2000,
                    max_output_tokens: None,
                },
                &cancel,
            )
            .unwrap();
        assert!(out.output.contains("received:asymmetric"));
        assert!(!out.failed);
        assert!(out.session_id.is_none());
        assert!(!shell.has_work());
    }
}
