use anyhow::Result;
use notify::{RecursiveMode, Watcher};
use sha2::{Digest, Sha256};
use std::{
    cmp::Ordering as Cmp,
    collections::{HashMap, HashSet},
    fs::{self, File},
    hash::{DefaultHasher, Hash, Hasher},
    io::{BufRead, BufReader, BufWriter, Read, Write},
    os::fd::AsRawFd,
    os::unix::{
        ffi::OsStrExt,
        fs::{DirBuilderExt, MetadataExt, OpenOptionsExt},
        process::CommandExt,
    },
    path::{Component, Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::{Duration, Instant, SystemTime},
};

pub const RESULTS: usize = 24;
const SNAPSHOT_BYTES: usize = 512 * 1024 * 1024;
const RECONCILE: Duration = Duration::from_secs(30);
const DEBOUNCE: Duration = Duration::from_millis(250);
const CACHE_MAGIC: &[u8] = b"radar-files-2\0";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SearchPhase {
    Pending,
    Partial,
    #[default]
    Complete,
}

#[derive(Clone, Debug, Default)]
pub struct Response {
    pub request: u64,
    pub generation: u64,
    pub exact_path: bool,
    pub paths: Vec<String>,
    pub phase: SearchPhase,
    pub status: String,
}
#[derive(Clone)]
struct Request {
    id: u64,
    query: Vec<u8>,
    full_path: Option<Vec<u8>>,
}
#[derive(Clone, Copy)]
struct Entry {
    start: u32,
    end: u32,
    basename: u32,
}
#[derive(Default)]
struct Snapshot {
    arena: Vec<u8>,
    entries: Vec<Entry>,
    paths: Vec<u32>,
    names: Vec<u32>,
}
fn fold_cmp(a: &[u8], b: &[u8]) -> Cmp {
    a.iter()
        .map(u8::to_ascii_lowercase)
        .cmp(b.iter().map(u8::to_ascii_lowercase))
}
fn starts(a: &[u8], b: &[u8]) -> bool {
    a.len() >= b.len() && a[..b.len()].eq_ignore_ascii_case(b)
}
fn internal(path: &Path) -> bool {
    path.components()
        .any(|c| matches!(c, Component::Normal(n) if n == ".git" || n == ".radar"))
}
fn safe(path: &Path) -> bool {
    !path.as_os_str().is_empty() && path.components().all(|c| matches!(c, Component::Normal(_)))
}
impl Snapshot {
    fn append(&mut self, path: &[u8]) -> Result<()> {
        let p = Path::new(std::ffi::OsStr::from_bytes(path));
        anyhow::ensure!(safe(p), "Enumerator returned an unsafe relative path");
        if internal(p) {
            return Ok(());
        }
        let bytes = self.arena.len()
            + path.len()
            + 1
            + (self.entries.len() + 1)
                * (std::mem::size_of::<Entry>() + 3 * std::mem::size_of::<u32>());
        anyhow::ensure!(
            bytes <= SNAPSHOT_BYTES,
            "Workspace file index exceeds its memory budget; narrow the workspace or ignore generated trees. No partial index was published"
        );
        let fixed = (self.entries.len() + 1) * 3 * std::mem::size_of::<u32>();
        let arena_min = self.arena.len() + path.len() + 1;
        let entry_min = self.entries.len() + 1;
        let max_entries_cap =
            SNAPSHOT_BYTES.saturating_sub(fixed + arena_min) / std::mem::size_of::<Entry>();
        let entry_capacity = if self.entries.len() == self.entries.capacity() {
            (self.entries.capacity() * 2)
                .max(entry_min)
                .min(max_entries_cap)
        } else {
            self.entries.capacity()
        };
        let max_arena_cap =
            SNAPSHOT_BYTES.saturating_sub(fixed + entry_capacity * std::mem::size_of::<Entry>());
        let arena_capacity = if arena_min > self.arena.capacity() {
            (self.arena.capacity() * 2)
                .max(arena_min)
                .min(max_arena_cap)
        } else {
            self.arena.capacity()
        };
        anyhow::ensure!(
            arena_capacity >= arena_min
                && entry_capacity >= entry_min
                && arena_capacity + entry_capacity * std::mem::size_of::<Entry>() + fixed
                    <= SNAPSHOT_BYTES,
            "Workspace index allocation budget exceeded; narrow the workspace or ignore generated trees"
        );
        self.arena.reserve_exact(arena_capacity - self.arena.len());
        self.entries
            .reserve_exact(entry_capacity - self.entries.len());
        let start = self.arena.len();
        self.arena.extend_from_slice(path);
        self.arena.push(0);
        self.entries.push(Entry {
            start: start as u32,
            end: (start + path.len()) as u32,
            basename: (start + path.iter().rposition(|b| *b == b'/').map_or(0, |i| i + 1)) as u32,
        });
        Ok(())
    }
    fn path(&self, id: u32) -> &[u8] {
        let e = self.entries[id as usize];
        &self.arena[e.start as usize..e.end as usize]
    }
    fn name(&self, id: u32) -> &[u8] {
        let e = self.entries[id as usize];
        &self.arena[e.basename as usize..e.end as usize]
    }
    fn finish(mut self, cancelled: &impl Fn() -> bool) -> Result<Self> {
        self.arena.shrink_to_fit();
        self.entries.shrink_to_fit();
        let mut paths: Vec<_> = (0..self.entries.len() as u32).collect();
        sort_ids(
            &mut paths,
            |a, b| {
                fold_cmp(self.path(*a), self.path(*b))
                    .then_with(|| self.path(*a).cmp(self.path(*b)))
            },
            cancelled,
        )?;
        paths.dedup_by(|a, b| self.path(*a) == self.path(*b));
        let mut names = paths.clone();
        let depths: Vec<u16> = (0..self.entries.len() as u32)
            .map(|id| {
                memchr::memchr_iter(b'/', self.path(id))
                    .count()
                    .min(u16::MAX as usize) as u16
            })
            .collect();
        sort_ids(
            &mut names,
            |a, b| {
                fold_cmp(self.name(*a), self.name(*b))
                    .then_with(|| depths[*a as usize].cmp(&depths[*b as usize]))
                    .then_with(|| fold_cmp(self.path(*a), self.path(*b)))
                    .then_with(|| self.path(*a).cmp(self.path(*b)))
            },
            cancelled,
        )?;
        self.paths = paths;
        self.names = names;
        Ok(self)
    }
    fn search(
        &self,
        query: &[u8],
        cancelled: impl Fn() -> bool,
        mut progress: impl FnMut(&[String]),
    ) -> Option<Vec<String>> {
        let mut out = Vec::new();
        let mut seen = HashSet::new();
        for rank in 0..4 {
            if rank == 3 && !out.is_empty() && !cancelled() {
                progress(&out);
            }
            let names = rank < 2;
            let index = if names { &self.names } else { &self.paths };
            let key = |id| if names { self.name(id) } else { self.path(id) };
            let start = if rank < 3 && !query.is_empty() {
                index.partition_point(|id| fold_cmp(key(*id), query).is_lt())
            } else {
                0
            };
            for (step, id) in index[start..].iter().enumerate() {
                if step % 128 == 0 && cancelled() {
                    return None;
                }
                let path = self.path(*id);
                let matched = if query.is_empty() {
                    rank == 3
                } else {
                    match rank {
                        0 => key(*id).eq_ignore_ascii_case(query),
                        1 | 2 => starts(key(*id), query),
                        _ => memchr::memchr2_iter(
                            query[0].to_ascii_lowercase(),
                            query[0].to_ascii_uppercase(),
                            path,
                        )
                        .take_while(|at| path.len() - at >= query.len())
                        .any(|at| path[at..at + query.len()].eq_ignore_ascii_case(query)),
                    }
                };
                if rank < 3 && !matched && !query.is_empty() {
                    break;
                }
                if matched && seen.insert(*id) {
                    out.push(crate::file_tags::encode(Path::new(
                        std::ffi::OsStr::from_bytes(path),
                    )));
                    if out.len() == RESULTS {
                        return Some(out);
                    }
                }
                if query.is_empty() && rank < 3 {
                    break;
                }
            }
        }
        Some(out)
    }
}
fn sort_ids(
    ids: &mut [u32],
    compare: impl Fn(&u32, &u32) -> Cmp,
    cancelled: &impl Fn() -> bool,
) -> Result<()> {
    const CHUNK: usize = 1024;
    for chunk in ids.chunks_mut(CHUNK) {
        anyhow::ensure!(!cancelled(), "File index sorting cancelled");
        chunk.sort_unstable_by(&compare);
    }
    if ids.len() <= CHUNK {
        return Ok(());
    }
    let mut scratch = vec![0; ids.len()];
    let mut width = CHUNK;
    while width < ids.len() {
        for start in (0..ids.len()).step_by(width * 2) {
            let middle = (start + width).min(ids.len());
            let end = (start + width * 2).min(ids.len());
            let (mut left, mut right) = (start, middle);
            for (out, target) in scratch.iter_mut().enumerate().take(end).skip(start) {
                if out % CHUNK == 0 {
                    anyhow::ensure!(!cancelled(), "File index sorting cancelled");
                }
                if right == end || (left < middle && !compare(&ids[left], &ids[right]).is_gt()) {
                    *target = ids[left];
                    left += 1;
                } else {
                    *target = ids[right];
                    right += 1;
                }
            }
        }
        ids.copy_from_slice(&scratch);
        width *= 2;
    }
    Ok(())
}
struct State {
    snapshot: Option<Arc<Snapshot>>,
    generation: u64,
    revision: u64,
    request: Option<Request>,
    status: String,
    refreshing: bool,
    dirty: Option<Instant>,
    force: bool,
}
struct Shared {
    state: Mutex<State>,
    wake: Condvar,
    stop: AtomicBool,
    serial: AtomicU64,
    responses: tokio::sync::watch::Sender<Response>,
}
pub struct Service {
    shared: Arc<Shared>,
    pub root: PathBuf,
}
impl Service {
    pub fn open(root: PathBuf, cache: PathBuf) -> Result<Arc<Self>> {
        Self::start(root, cache, RECONCILE)
    }
    fn start(root: PathBuf, cache: PathBuf, reconcile: Duration) -> Result<Arc<Self>> {
        let (responses, _) = tokio::sync::watch::channel(Response::default());
        let shared = Arc::new(Shared {
            state: Mutex::new(State {
                snapshot: None,
                generation: 0,
                revision: 0,
                request: None,
                status: String::new(),
                refreshing: true,
                dirty: None,
                force: false,
            }),
            wake: Condvar::new(),
            stop: AtomicBool::new(false),
            serial: AtomicU64::new(0),
            responses,
        });
        let service = Arc::new(Self {
            shared: shared.clone(),
            root: root.clone(),
        });
        let worker = shared.clone();
        std::thread::Builder::new()
            .name("radar-file-search".into())
            .spawn(move || search_worker(worker))?;
        std::thread::Builder::new()
            .name("radar-file-discovery".into())
            .spawn(move || discovery_worker(shared, root, cache, reconcile))?;
        Ok(service)
    }
    pub fn subscribe(&self) -> tokio::sync::watch::Receiver<Response> {
        self.shared.responses.subscribe()
    }
    pub fn query(&self, request: u64, query: Vec<u8>, full_path: Option<Vec<u8>>) {
        self.shared.serial.store(request, Ordering::Relaxed);
        let mut state = self.shared.state.lock().expect("file index");
        state.request = Some(Request {
            id: request,
            query,
            full_path,
        });
        state.revision += 1;
        self.shared.wake.notify_all();
    }
    pub fn cancel_query(&self) {
        self.shared.serial.fetch_add(1, Ordering::Relaxed);
        let mut state = self.shared.state.lock().expect("file index");
        state.request = None;
        state.revision += 1;
        self.shared.wake.notify_all();
    }
    pub fn refresh(&self) {
        let mut state = self.shared.state.lock().expect("file index");
        state.force = true;
        self.shared.wake.notify_all();
    }
}
impl Drop for Service {
    fn drop(&mut self) {
        let _state = self.shared.state.lock().expect("file index");
        self.shared.stop.store(true, Ordering::Relaxed);
        self.shared.wake.notify_all();
    }
}
fn stopped(shared: &Shared) -> bool {
    shared.stop.load(Ordering::Relaxed)
}
fn search_worker(shared: Arc<Shared>) {
    let mut done = u64::MAX;
    loop {
        let (request, snapshot, generation, revision, status, refreshing) = {
            let mut state = shared.state.lock().expect("file index");
            while !stopped(&shared) && (state.request.is_none() || state.revision == done) {
                state = shared.wake.wait(state).expect("file index");
            }
            if stopped(&shared) {
                return;
            }
            (
                state.request.clone().expect("request"),
                state.snapshot.clone(),
                state.generation,
                state.revision,
                state.status.clone(),
                state.refreshing || state.force,
            )
        };
        let cancelled = || stopped(&shared) || shared.serial.load(Ordering::Relaxed) != request.id;
        let mut response = Response {
            request: request.id,
            generation,
            paths: vec![],
            exact_path: false,
            phase: if refreshing {
                SearchPhase::Pending
            } else {
                SearchPhase::Complete
            },
            status,
        };
        if let Some(snapshot) = snapshot {
            response.exact_path = request.full_path.as_ref().is_some_and(|full| {
                snapshot
                    .paths
                    .binary_search_by(|id| {
                        let path = snapshot.path(*id);
                        fold_cmp(path, full).then_with(|| path.cmp(full))
                    })
                    .is_ok()
            });
            if !response.exact_path {
                shared.responses.send_replace(Response {
                    phase: SearchPhase::Pending,
                    ..response.clone()
                });
                let Some(paths) = snapshot.search(&request.query, cancelled, |paths| {
                    shared.responses.send_replace(Response {
                        paths: paths.to_vec(),
                        phase: SearchPhase::Partial,
                        ..response.clone()
                    });
                }) else {
                    continue;
                };
                response.paths = paths;
            }
            response.phase = if refreshing {
                SearchPhase::Partial
            } else {
                SearchPhase::Complete
            };
        }
        if !cancelled() {
            shared.responses.send_replace(response);
            done = revision;
        }
    }
}
fn cache_paths(cache: &Path) -> Vec<PathBuf> {
    let mut paths = vec![cache.to_owned()];
    if let Ok(resolved) = cache.canonicalize()
        && resolved != cache
    {
        paths.push(resolved);
    }
    paths
}
fn discovery_walk(root: &Path, cache: &Path) -> ignore::Walk {
    ignore::WalkBuilder::new(root)
        .hidden(false)
        .follow_links(false)
        .require_git(false)
        .add_custom_ignore_filename(".rgignore")
        .filter_entry({
            let excluded = cache_paths(cache);
            move |entry| {
                !excluded.iter().any(|path| entry.path().starts_with(path))
                    && !internal(entry.path())
            }
        })
        .build()
}
struct Discovery {
    index: Snapshot,
    status: String,
    watches: WatchPaths,
}

fn discover(root: &Path, shared: &Shared, cache: &Path, watching: bool) -> Result<Discovery> {
    let child = Command::new("git")
        .arg("-C")
        .arg(root)
        .args([
            "ls-files",
            "--cached",
            "--others",
            "--exclude-standard",
            "--deduplicate",
            "-z",
            "--",
            ".",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .process_group(0)
        .spawn();
    let (tracked, status) = match child {
        Ok(child) => match enumerate_git(child, root, shared, cache)? {
            Some(index) => (Some(index), ""),
            None => (None, "Ignore-aware filesystem discovery"),
        },
        Err(_) => (
            None,
            "Git unavailable; using ignore-aware filesystem discovery",
        ),
    };
    let mut watches = WatchPaths::default();
    if watching {
        watches.add_policy_paths(root);
        if let Some(index) = &tracked {
            for id in &index.paths {
                anyhow::ensure!(!stopped(shared), "File discovery cancelled");
                let path = Path::new(std::ffi::OsStr::from_bytes(index.path(*id)));
                for parent in path.ancestors().skip(1) {
                    watches.add(root.join(parent));
                }
                if watches.incomplete {
                    break;
                }
            }
        }
    }
    let index = scan_workspace(
        root,
        cache,
        tracked,
        watching.then_some(&mut watches),
        &|| stopped(shared),
    )?;
    Ok(Discovery {
        index,
        status: status.into(),
        watches,
    })
}

fn scan_workspace(
    root: &Path,
    cache: &Path,
    tracked: Option<Snapshot>,
    mut watches: Option<&mut WatchPaths>,
    cancelled: &impl Fn() -> bool,
) -> Result<Snapshot> {
    let collect_files = tracked.is_none();
    let mut index = tracked.unwrap_or_default();
    if collect_files || watches.as_ref().is_some_and(|w| !w.incomplete) {
        for entry in discovery_walk(root, cache) {
            anyhow::ensure!(!cancelled(), "File discovery cancelled");
            match entry {
                Ok(entry) if entry.file_type().is_some_and(|kind| kind.is_dir()) => {
                    if let Some(watches) = watches.as_mut() {
                        watches.add(entry.into_path());
                        if watches.incomplete && !collect_files {
                            break;
                        }
                    }
                }
                Ok(entry) if entry.file_type().is_some_and(|kind| kind.is_file()) => {
                    if collect_files {
                        index.append(entry.path().strip_prefix(root)?.as_os_str().as_bytes())?;
                    }
                }
                Ok(_) => {}
                Err(error) if collect_files => return Err(error.into()),
                Err(_) => {
                    watches.as_mut().expect("directory scan").incomplete = true;
                    break;
                }
            }
        }
    }
    if collect_files {
        index.finish(cancelled)
    } else {
        Ok(index)
    }
}

fn enumerate_git(
    child: std::process::Child,
    root: &Path,
    shared: &Shared,
    cache: &Path,
) -> Result<Option<Snapshot>> {
    let excluded = cache_paths(cache);
    let (status, snapshot) = read_git(child, shared, |output| {
        let mut snapshot = Snapshot::default();
        let mut reader = BufReader::new(output);
        let mut path = Vec::new();
        loop {
            path.clear();
            let n = (&mut reader)
                .take((SNAPSHOT_BYTES + 1) as u64)
                .read_until(0, &mut path)?;
            if n == 0 {
                break;
            }
            anyhow::ensure!(!stopped(shared), "File discovery cancelled");
            anyhow::ensure!(path.pop() == Some(0), "Invalid git filename stream");
            let full = root.join(Path::new(std::ffi::OsStr::from_bytes(&path)));
            if excluded.iter().any(|path| full.starts_with(path)) {
                continue;
            }
            match fs::symlink_metadata(&full) {
                Ok(metadata) if metadata.is_file() => snapshot.append(&path)?,
                Ok(_) => {}
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => return Err(error.into()),
            }
        }
        snapshot.finish(&|| stopped(shared))
    })?;
    Ok(status.success().then_some(snapshot))
}

fn read_git<T>(
    mut child: std::process::Child,
    shared: &Shared,
    read: impl FnOnce(std::process::ChildStdout) -> Result<T>,
) -> Result<(std::process::ExitStatus, T)> {
    let output = child.stdout.take().expect("piped git output");
    let process_group = nix::unistd::Pid::from_raw(child.id() as i32);
    let stop = AtomicBool::new(false);
    std::thread::scope(|scope| {
        let guard = scope.spawn(|| {
            let deadline = Instant::now() + Duration::from_secs(120);
            while !stop.load(Ordering::Relaxed) {
                if stopped(shared) || Instant::now() >= deadline {
                    let _ =
                        nix::sys::signal::killpg(process_group, nix::sys::signal::Signal::SIGKILL);
                    break;
                }
                std::thread::park_timeout(Duration::from_millis(50));
            }
        });
        let result = read(output);
        if result.is_err() {
            let _ = nix::sys::signal::killpg(process_group, nix::sys::signal::Signal::SIGKILL);
        }
        let status = loop {
            let status = child.try_wait();
            match status {
                Ok(Some(status)) => break Ok(status),
                Ok(None) => std::thread::sleep(Duration::from_millis(10)),
                Err(error) => break Err(error),
            }
        };
        stop.store(true, Ordering::Relaxed);
        guard.thread().unpark();
        Ok((status?, result?))
    })
}
fn cache_path(root: &Path, cache: &Path) -> PathBuf {
    cache.join(format!(
        "{:x}.index",
        Sha256::digest(root.as_os_str().as_bytes())
    ))
}
fn identity(root: &Path) -> Result<Vec<u8>> {
    let metadata = fs::metadata(root)?;
    let mut header = CACHE_MAGIC.to_vec();
    header.extend(metadata.dev().to_le_bytes());
    header.extend(metadata.ino().to_le_bytes());
    header.extend(root.as_os_str().as_bytes());
    header.push(0);
    Ok(header)
}
fn private_cache(cache: &Path) -> Result<File> {
    let directory = fs::OpenOptions::new()
        .read(true)
        .custom_flags(nix::libc::O_DIRECTORY | nix::libc::O_NOFOLLOW)
        .open(cache)?;
    let metadata = directory.metadata()?;
    anyhow::ensure!(
        metadata.uid() == rustix::process::geteuid().as_raw() && metadata.mode() & 0o077 == 0,
        "Filename cache directory is not private"
    );
    Ok(directory)
}
fn load_cache(root: &Path, cache: &Path, cancelled: &impl Fn() -> bool) -> Result<Snapshot> {
    let directory = private_cache(cache)?;
    let cache = PathBuf::from(format!("/proc/self/fd/{}", directory.as_raw_fd()));
    let mut file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(nix::libc::O_NOFOLLOW | nix::libc::O_NONBLOCK)
        .open(cache_path(root, &cache))?;
    let metadata = file.metadata()?;
    anyhow::ensure!(
        metadata.is_file()
            && metadata.uid() == rustix::process::geteuid().as_raw()
            && metadata.mode() & 0o077 == 0,
        "Filename cache is not private to this user"
    );
    let expected = identity(root)?;
    let mut header = vec![0; expected.len()];
    file.read_exact(&mut header)?;
    anyhow::ensure!(header == expected, "Workspace cache identity changed");
    let mut snapshot = Snapshot::default();
    let mut reader = BufReader::new(file);
    let mut path = Vec::new();
    loop {
        anyhow::ensure!(!cancelled(), "Cache loading cancelled");
        path.clear();
        let n = (&mut reader)
            .take((SNAPSHOT_BYTES + 1) as u64)
            .read_until(0, &mut path)?;
        if n == 0 {
            break;
        }
        anyhow::ensure!(path.pop() == Some(0), "Invalid filename cache");
        snapshot.append(&path)?;
    }
    snapshot.finish(cancelled)
}
const MAX_CACHED_INDEXES: usize = 16;

fn save_cache(root: &Path, cache: &Path, snapshot: &Snapshot) -> Result<()> {
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(cache)?;
    let directory = private_cache(cache)?;
    let cache_dir = PathBuf::from(format!("/proc/self/fd/{}", directory.as_raw_fd()));
    let header = identity(root)?;
    let target = cache_path(root, &cache_dir);
    let mut temp = tempfile::Builder::new()
        .prefix(".index-")
        .tempfile_in(&cache_dir)?;
    {
        let mut writer = BufWriter::new(temp.as_file_mut());
        writer.write_all(&header)?;
        writer.write_all(&snapshot.arena)?;
        writer.flush()?;
    }
    temp.persist(&target).map_err(|e| e.error)?;
    prune_cache_files(cache);
    Ok(())
}
fn prune_cache_files(cache: &Path) {
    let Ok(entries) = fs::read_dir(cache) else {
        return;
    };
    let mut files: Vec<(SystemTime, PathBuf)> = entries
        .flatten()
        .filter_map(|entry| {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some("index") {
                return None;
            }
            let modified = entry.metadata().ok()?.modified().ok()?;
            Some((modified, path))
        })
        .collect();
    if files.len() <= MAX_CACHED_INDEXES {
        return;
    }
    files.sort_by_key(|a| std::cmp::Reverse(a.0));
    for (_, path) in files.into_iter().skip(MAX_CACHED_INDEXES) {
        let _ = fs::remove_file(path);
    }
}
const MAX_WATCHES: usize = 8192;
const WATCH_BYTES: usize = 8 * 1024 * 1024;
fn global_policies() -> impl Iterator<Item = PathBuf> {
    std::env::var_os("HOME").into_iter().flat_map(|home| {
        let home = PathBuf::from(home);
        [home.join(".gitconfig"), home.join(".config/git/ignore")]
    })
}
fn git_dir(root: &Path) -> Option<PathBuf> {
    let git = root.join(".git");
    if git.is_dir() {
        return Some(git);
    }
    let text = fs::read_to_string(git).ok()?;
    Some(root.join(text.trim().strip_prefix("gitdir: ")?))
}

#[derive(Default)]
struct WatchPaths {
    paths: HashSet<PathBuf>,
    bytes: usize,
    incomplete: bool,
}
impl WatchPaths {
    fn add(&mut self, path: PathBuf) {
        if self.incomplete || self.paths.contains(&path) {
            return;
        }
        let size = path.as_os_str().len() + std::mem::size_of::<PathBuf>() * 2;
        if self.paths.len() == MAX_WATCHES || self.bytes + size > WATCH_BYTES {
            self.incomplete = true;
            return;
        }
        self.bytes += size;
        self.paths.insert(path);
    }
    fn add_policy_paths(&mut self, root: &Path) {
        self.add(root.to_path_buf());
        if let Some(dir) = git_dir(root) {
            self.add(dir.clone());
            if let Ok(common) = fs::read_to_string(dir.join("commondir")) {
                let common = dir.join(common.trim());
                self.add(common.clone());
                self.add(common.join("info"));
            } else {
                self.add(dir.join("info"));
            }
        }
        for parent in root.ancestors().skip(1) {
            for name in [".gitignore", ".ignore", ".rgignore"] {
                let path = parent.join(name);
                if path.is_file() {
                    self.add(path);
                }
            }
        }
        for path in global_policies() {
            if path.is_file() {
                self.add(path);
            }
        }
    }
}
fn policy_stamp(root: &Path, shared: &Shared) -> Result<u64> {
    let mut hash = DefaultHasher::new();
    let mut stat = |path: &Path| -> std::io::Result<()> {
        let stamp = match fs::metadata(path) {
            Ok(m) => Some((m.dev(), m.ino(), m.ctime(), m.ctime_nsec())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(e) => return Err(e),
        };
        (path, stamp).hash(&mut hash);
        Ok(())
    };
    stat(root)?;
    let mut repository = std::env::var_os("GIT_DIR").is_some();
    for ancestor in root.ancestors() {
        for name in [".ignore", ".rgignore", ".gitignore"] {
            stat(&ancestor.join(name))?;
        }
        repository |= ancestor.join(".git").try_exists()?;
    }
    if let Some(path) = ignore::gitignore::gitconfig_excludes_path() {
        stat(&path)?;
    }
    if repository {
        let probe = |args: &[&str]| -> Result<_> {
            let child = Command::new("git")
                .arg("-C")
                .arg(root)
                .args(args)
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .process_group(0)
                .spawn()?;
            read_git(child, shared, |output| {
                let mut bytes = Vec::new();
                output.take(32 * 1024 + 1).read_to_end(&mut bytes)?;
                anyhow::ensure!(
                    bytes.len() <= 32 * 1024,
                    "Git policy paths exceeded probe budget"
                );
                Ok(bytes)
            })
        };
        let locations = probe(&[
            "rev-parse",
            "--path-format=absolute",
            "--show-toplevel",
            "--git-path",
            "index",
            "--git-path",
            "config",
            "--git-path",
            "config.worktree",
            "--git-path",
            "info/exclude",
        ]);
        let (status, bytes) = match locations {
            Ok(output) => output,
            Err(e)
                if e.downcast_ref::<std::io::Error>()
                    .is_some_and(|e| e.kind() == std::io::ErrorKind::NotFound) =>
            {
                return Ok(hash.finish());
            }
            Err(e) => return Err(e),
        };
        anyhow::ensure!(status.success(), "Could not locate Git policy files");
        let paths: Vec<_> = bytes
            .strip_suffix(b"\n")
            .unwrap_or(&bytes)
            .split(|&b| b == b'\n')
            .map(|b| Path::new(std::ffi::OsStr::from_bytes(b)))
            .collect();
        let [worktree, index, config, worktree_config, exclude] = paths[..] else {
            anyhow::bail!("Ambiguous Git policy paths");
        };
        for path in [index, config, worktree_config, exclude] {
            stat(path)?;
        }
        let (status, bytes) = probe(&[
            "config",
            "--includes",
            "--null",
            "--path",
            "--get",
            "core.excludesFile",
        ])?;
        if status.success() {
            let path = bytes
                .strip_suffix(&[0])
                .ok_or_else(|| anyhow::anyhow!("Invalid Git exclude path"))?;
            stat(&worktree.join(std::ffi::OsStr::from_bytes(path)))?;
        } else {
            anyhow::ensure!(
                status.code() == Some(1),
                "Could not read Git ignore configuration"
            );
        }
    }
    Ok(hash.finish())
}

fn watches_unchanged(
    watched: &HashMap<PathBuf, (u64, u64)>,
    started: SystemTime,
    shared: &Shared,
) -> bool {
    let Ok(since) = started.duration_since(SystemTime::UNIX_EPOCH) else {
        return false;
    };
    let before_scan = |m: &fs::Metadata| {
        (m.ctime(), m.ctime_nsec()) < (since.as_secs() as i64, i64::from(since.subsec_nanos()))
    };
    watched.iter().all(|(path, id)| {
        if stopped(shared) {
            return false;
        }
        let Ok(meta) = fs::metadata(path) else {
            return false;
        };
        (meta.dev(), meta.ino()) == *id
            && before_scan(&meta)
            && (!meta.is_dir()
                || [".gitignore", ".ignore", ".rgignore"].iter().all(|name| {
                    match fs::metadata(path.join(name)) {
                        Ok(m) => before_scan(&m),
                        Err(e) => e.kind() == std::io::ErrorKind::NotFound,
                    }
                }))
    })
}

fn relevant_event(event: &notify::Event, root: &Path, policies: &[PathBuf]) -> bool {
    use notify::{EventKind, event::ModifyKind};
    if event.need_rescan() {
        return true;
    }
    match (event.kind, event.paths.as_slice()) {
        (EventKind::Access(_), _) => false,
        (EventKind::Create(_) | EventKind::Remove(_), [path]) if path.ends_with("index.lock") => {
            git_dir(root).as_deref() != path.parent()
        }
        (EventKind::Modify(ModifyKind::Data(_) | ModifyKind::Metadata(_)), paths) => {
            paths.iter().any(|p| {
                policies.contains(p)
                    || p.file_name().is_some_and(|n| {
                        [
                            ".gitignore",
                            ".ignore",
                            ".rgignore",
                            "index",
                            "exclude",
                            "config",
                            "commondir",
                        ]
                        .iter()
                        .any(|s| n == *s)
                    })
            })
        }
        _ => true,
    }
}

fn discovery_worker(shared: Arc<Shared>, root: PathBuf, cache: PathBuf, reconcile: Duration) {
    let weak = Arc::downgrade(&shared);
    let policies: Vec<_> = global_policies().collect();
    let workspace = root.clone();
    let watcher = notify::recommended_watcher(move |event: notify::Result<notify::Event>| {
        let relevant = match event {
            Ok(event) => relevant_event(&event, &workspace, &policies),
            Err(_) => true,
        };
        if relevant && let Some(shared) = weak.upgrade() {
            let mut state = shared.state.lock().expect("file index");
            state.dirty = Some(Instant::now());
            shared.wake.notify_all();
        }
    });
    let mut watch_error = watcher
        .as_ref()
        .err()
        .map(|e| format!("Filesystem watching unavailable ({e}); reconciling periodically."));
    let mut watcher = watcher.ok();
    let mut watched: HashMap<PathBuf, (u64, u64)> = HashMap::new();
    if let Ok(index) = load_cache(&root, &cache, &|| stopped(&shared)) {
        let mut state = shared.state.lock().expect("file index");
        state.snapshot = Some(Arc::new(index));
        state.generation += 1;
        state.revision += 1;
        state.status = "Cached filenames".into();
        shared.wake.notify_all();
    }
    loop {
        {
            let mut state = shared.state.lock().expect("file index");
            if stopped(&shared) {
                return;
            }
            state.refreshing = true;
            state.force = false;
            state.dirty = None;
        }
        let started = SystemTime::now();
        let policy = policy_stamp(&root, &shared).ok();
        let mut baseline = None;
        let (replacement, mut status) = match discover(&root, &shared, &cache, watcher.is_some()) {
            Ok(Discovery {
                index,
                mut status,
                watches,
            }) => {
                if stopped(&shared) {
                    return;
                }
                if let Err(error) = save_cache(&root, &cache, &index) {
                    status.push_str(&format!(
                        " Cache unavailable: {error:#}; live search remains available."
                    ));
                }
                if let Some(watcher) = &mut watcher {
                    watch_error =
                        update_watches(watcher, &mut watched, watches.paths, watch_error.is_some());
                    if watches.incomplete {
                        watch_error = Some("Directory-watch budget/availability exceeded; unwatched directories reconcile periodically.".into());
                    }
                }
                baseline = policy;
                (Some(index), status)
            }
            Err(error) => (
                None,
                format!(
                    "File refresh failed: {error:#}. Retaining previous results; retrying automatically."
                ),
            ),
        };
        if let Some(error) = &watch_error {
            status.push_str(error);
        }
        let mut next = Instant::now() + reconcile;
        let mut state = shared.state.lock().expect("file index");
        if let Some(index) = replacement {
            state.snapshot = Some(Arc::new(index));
            state.generation += 1;
        }
        state.revision += 1;
        state.refreshing = false;
        state.status = status;
        shared.wake.notify_all();
        loop {
            if stopped(&shared) {
                return;
            }
            let now = Instant::now();
            if state.force
                || state
                    .dirty
                    .is_some_and(|last| now.duration_since(last) >= DEBOUNCE || now >= next)
            {
                break;
            }
            if now >= next {
                drop(state);
                if watch_error.is_some()
                    || !baseline.is_some_and(|original| {
                        watches_unchanged(&watched, started, &shared)
                            && policy_stamp(&root, &shared).is_ok_and(|current| current == original)
                    })
                {
                    break;
                }
                state = shared.state.lock().expect("file index");
                next = Instant::now() + reconcile;
                continue;
            }
            let deadline = state.dirty.map_or(next, |last| (last + DEBOUNCE).min(next));
            state = shared
                .wake
                .wait_timeout(state, deadline.saturating_duration_since(now))
                .expect("file index")
                .0;
        }
    }
}
fn update_watches(
    watcher: &mut impl Watcher,
    watched: &mut HashMap<PathBuf, (u64, u64)>,
    desired: HashSet<PathBuf>,
    reinstall: bool,
) -> Option<String> {
    let obsolete: Vec<_> = watched
        .keys()
        .filter(|path| !desired.contains(*path))
        .cloned()
        .collect();
    for path in obsolete {
        let _ = watcher.unwatch(&path);
        watched.remove(&path);
    }
    let mut error = None;
    for path in desired {
        let current_id = fs::metadata(&path).ok().map(|m| (m.dev(), m.ino()));
        if let Some(&old_id) = watched.get(&path) {
            if !reinstall && current_id == Some(old_id) {
                continue;
            }
            watched.remove(&path);
            let _ = watcher.unwatch(&path);
        }
        let Some(id) = current_id else {
            continue;
        };
        match watcher.watch(&path, RecursiveMode::NonRecursive) {
            Ok(()) => {
                watched.insert(path, id);
            }
            Err(e) if path.exists() => {
                error = Some(format!(
                    "Some directory watches failed ({e}); retrying during periodic reconciliation."
                ));
            }
            Err(_) => {}
        }
    }
    error
}
pub fn cache_dir() -> PathBuf {
    std::env::var_os("XDG_CACHE_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| {
            std::env::var_os("HOME")
                .map(PathBuf::from)
                .filter(|p| p.is_absolute())
                .map(|p| p.join(".cache"))
        })
        .map(|p| p.join("radar/files"))
        .unwrap_or_else(|| {
            PathBuf::from(format!(
                "/tmp/radar-file-cache-{}",
                rustix::process::geteuid().as_raw()
            ))
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    fn private_cache_dir() -> tempfile::TempDir {
        tempfile::Builder::new()
            .permissions(std::os::unix::fs::PermissionsExt::from_mode(0o700))
            .tempdir()
            .unwrap()
    }
    async fn until(
        rx: &mut tokio::sync::watch::Receiver<Response>,
        check: impl Fn(&Response) -> bool,
    ) -> Response {
        rx.wait_for(check).await.unwrap().clone()
    }

    #[test]
    fn git_index_lock_churn_is_not_an_index_change() {
        use notify::{
            Event, EventKind,
            event::{CreateKind, Flag, ModifyKind, RemoveKind, RenameMode},
        };

        let project = tempfile::tempdir().unwrap();
        let root = project.path();
        let git = root.join(".git");
        fs::create_dir(&git).unwrap();
        let linked = root.join("linked");
        fs::create_dir(&linked).unwrap();
        fs::write(linked.join(".git"), "gitdir: ../.git/worktrees/linked\n").unwrap();

        for (root, dir) in [
            (root, git),
            (linked.as_path(), linked.join("../.git/worktrees/linked")),
        ] {
            let lock = dir.join("index.lock");
            let relevant = |event| relevant_event(&event, root, &[]);
            for kind in [
                EventKind::Create(CreateKind::File),
                EventKind::Remove(RemoveKind::File),
            ] {
                let event = Event::new(kind).add_path(lock.clone());
                assert!(!relevant(event.clone()));
                assert!(relevant(event.set_flag(Flag::Rescan)));
                assert!(relevant(Event::new(kind).add_path(root.join("index.lock"))));
            }
            assert!(relevant(
                Event::new(EventKind::Modify(ModifyKind::Name(RenameMode::Both)))
                    .add_path(lock)
                    .add_path(dir.join("index"))
            ));
        }
    }

    #[test]
    fn ranking_long_paths_bytes_and_cancellation() {
        let long = format!("{}/main.rs", "deep/".repeat(100));
        let mut index = Snapshot::default();
        for path in [
            b"z/main.rs".as_slice(),
            b"a/main.rs.old",
            b"main.rs/final",
            b"q/remain.rs",
            b"a/MAIN.rs",
            long.as_bytes(),
            b"raw\xff",
        ] {
            index.append(path).unwrap();
        }
        let index = index.finish(&|| false).unwrap();
        let hits = index.search(b"main.rs", || false, |_| {}).unwrap();
        let pos = |target: &str| hits.iter().position(|h| h == target).expect(target);
        assert!(pos("@a/MAIN.rs") < pos("@a/main.rs.old"));
        assert!(pos("@z/main.rs") < pos("@a/main.rs.old"));
        assert!(pos("@a/main.rs.old") < pos("@q/remain.rs"));
        assert!(hits.iter().any(|s| s == "@main.rs/final"));
        assert!(hits.contains(&format!("@{long}")));
        assert_eq!(
            index.search(b"absent", || false, |_| {}).unwrap(),
            Vec::<String>::new()
        );
        assert!(index.search(b"x", || true, |_| {}).is_none());
        assert_eq!(
            crate::file_tags::mentions(&index.search(b"raw", || false, |_| {}).unwrap()[0])[0]
                .as_os_str()
                .as_bytes(),
            b"raw\xff"
        );
    }

    #[test]
    fn equal_filenames_rank_by_depth_before_the_result_limit() {
        let mut index = Snapshot::default();
        for i in 0..RESULTS {
            index.append(format!("a/{i}/README.md").as_bytes()).unwrap();
        }
        for path in ["z/README.md", "README.md", "benchmarks/readme.md"] {
            index.append(path.as_bytes()).unwrap();
        }
        let index = index.finish(&|| false).unwrap();
        for query in ["README.md", "read"] {
            let hits = index.search(query.as_bytes(), || false, |_| {}).unwrap();
            assert_eq!(hits[0], "@README.md");
            assert!(hits[1..3].iter().any(|h| h == "@benchmarks/readme.md"));
            assert!(hits[1..3].iter().any(|h| h == "@z/README.md"));
        }
    }

    #[tokio::test]
    async fn ignore_aware_discovery_cache_and_manual_tags() {
        let root = tempfile::tempdir().unwrap();
        let cache = private_cache_dir();
        fs::write(root.path().join(".gitignore"), "generated/\n").unwrap();
        fs::create_dir(root.path().join("generated")).unwrap();
        fs::write(root.path().join("generated/hidden"), "x").unwrap();
        fs::write(root.path().join("visible"), "x").unwrap();

        let service = Service::open(root.path().into(), cache.path().into()).unwrap();
        let mut rx = service.subscribe();
        service.query(1, b"visible".to_vec(), None);
        let visible = until(&mut rx, |r| {
            r.request == 1 && r.phase == SearchPhase::Complete
        })
        .await;
        assert_eq!(visible.paths, ["@visible"]);
        for (request, query) in [(2, "hidden"), (3, "generated/hid")] {
            service.query(request, query.as_bytes().to_vec(), None);
            let result = until(&mut rx, |r| {
                r.request == request && r.phase == SearchPhase::Complete
            })
            .await;
            assert!(
                result.paths.is_empty(),
                "unexpected matches for {query}: {:?}",
                result.paths
            );
        }

        let storage = tempfile::tempdir().unwrap();
        let files =
            crate::file_tags::capture(root.path(), storage.path(), "@generated/hidden").unwrap();
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].inline.as_deref(), Some("x"));
        drop(service);
        while rx.changed().await.is_ok() {}

        let cached_hits = || {
            load_cache(root.path(), cache.path(), &|| false)
                .unwrap()
                .search(b"vis", || false, |_| {})
                .unwrap()
        };
        assert_eq!(cached_hits(), ["@visible"]);
        fs::write(cache_path(root.path(), cache.path()), "broken").unwrap();
        let recovered = Service::open(root.path().into(), cache.path().into()).unwrap();
        let mut rx = recovered.subscribe();
        recovered.query(1, b"vis".to_vec(), None);
        let result = until(&mut rx, |r| {
            r.request == 1 && r.phase == SearchPhase::Complete
        })
        .await;
        assert_eq!(result.paths, ["@visible"]);
        assert_eq!(cached_hits(), ["@visible"]);
    }

    #[tokio::test]
    async fn latest_request_refresh_and_shutdown() {
        let root = tempfile::tempdir().unwrap();
        let cache = private_cache_dir();
        fs::write(root.path().join("first"), "body").unwrap();
        fs::create_dir(root.path().join("empty")).unwrap();
        let service = Service::open(root.path().into(), cache.path().into()).unwrap();
        let mut rx = service.subscribe();
        service.query(1, b"wrong".to_vec(), None);
        service.query(2, b"first".to_vec(), None);
        {
            let first = until(&mut rx, |r| {
                r.request == 2 && r.phase != SearchPhase::Pending && !r.paths.is_empty()
            })
            .await;
            assert_eq!(first.paths, ["@first"]);
            fs::write(root.path().join("empty/second"), "body").unwrap();
            service.query(3, b"second".to_vec(), None);
            let found_second = until(&mut rx, |r| {
                r.request == 3
                    && r.phase != SearchPhase::Pending
                    && r.paths == vec!["@empty/second"]
            })
            .await;
            let replacement = root.path().join("replacement");
            fs::create_dir(&replacement).unwrap();
            fs::remove_dir_all(root.path().join("empty")).unwrap();
            fs::rename(&replacement, root.path().join("empty")).unwrap();
            until(&mut rx, |r| {
                r.request == 3
                    && r.phase == SearchPhase::Complete
                    && r.generation > found_second.generation
                    && r.paths.is_empty()
            })
            .await;
            fs::write(root.path().join("empty/third"), "body").unwrap();
            service.query(4, b"third".to_vec(), None);
            until(&mut rx, |r| {
                r.request == 4 && r.phase != SearchPhase::Pending && r.paths == vec!["@empty/third"]
            })
            .await;
        };
        drop(service);
        while rx.changed().await.is_ok() {}
    }

    #[tokio::test]
    async fn tracks_deletion_inside_git_ignored_directories_without_reconciliation() {
        let root = tempfile::tempdir().unwrap();
        let cache = private_cache_dir();
        fs::write(root.path().join(".gitignore"), "build/\n").unwrap();
        let nested = root.path().join("build/nested");
        fs::create_dir_all(&nested).unwrap();
        let file = nested.join("tracked");
        fs::write(&file, "tracked despite the ignore rule").unwrap();
        for args in [
            vec!["init", "-q"],
            vec!["add", "-f", "build/nested/tracked"],
        ] {
            assert!(
                Command::new("git")
                    .current_dir(root.path())
                    .args(args)
                    .status()
                    .unwrap()
                    .success()
            );
        }
        let service = Service::start(
            root.path().into(),
            cache.path().into(),
            Duration::from_secs(3600),
        )
        .unwrap();
        let mut rx = service.subscribe();
        service.query(1, b"tracked".to_vec(), None);
        let found = until(&mut rx, |r| {
            r.request == 1
                && r.phase == SearchPhase::Complete
                && r.paths == ["@build/nested/tracked"]
        })
        .await;
        fs::remove_file(file).unwrap();
        until(&mut rx, |r| {
            r.request == 1
                && r.phase == SearchPhase::Complete
                && r.generation > found.generation
                && r.paths.is_empty()
        })
        .await;
    }
}
