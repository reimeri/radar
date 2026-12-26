pub mod changes;
mod tracked;
use std::{
    ffi::OsStr,
    fmt,
    io::{BufRead, Read},
    num::NonZeroUsize,
    os::unix::{ffi::OsStrExt, fs::MetadataExt},
    path::{Path, PathBuf},
    process::{Output, Stdio},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

#[derive(Clone, Debug)]
pub enum Info {
    Changes {
        branch: String,
        unreadable: usize,
        added: u64,
        removed: u64,
    },
    Unavailable(String),
}
impl fmt::Display for Info {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Changes {
                branch,
                added,
                removed,
                unreadable,
            } => {
                f.write_str(branch)?;
                if *added != 0 || *removed != 0 {
                    write!(f, "  +{added} −{removed}")?;
                }
                if *unreadable != 0 {
                    write!(f, " (partial: {unreadable} unreadable)")?;
                }
                Ok(())
            }
            Self::Unavailable(message) => f.write_str(message),
        }
    }
}

#[derive(Debug, Clone, Copy, Hash, PartialEq, Eq)]
struct FileVersion {
    dev: u64,
    ino: u64,
    len: u64,
    mtime: (i64, i64),
    ctime: (i64, i64),
}

impl From<&std::fs::Metadata> for FileVersion {
    fn from(m: &std::fs::Metadata) -> Self {
        Self {
            dev: m.dev(),
            ino: m.ino(),
            len: m.len(),
            mtime: (m.mtime(), m.mtime_nsec()),
            ctime: (m.ctime(), m.ctime_nsec()),
        }
    }
}

impl FileVersion {
    fn at(path: &Path) -> std::io::Result<Option<Self>> {
        match path.symlink_metadata() {
            Ok(m) => Ok(Some(Self::from(&m))),
            Err(e)
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
                ) =>
            {
                Ok(None)
            }
            Err(e) => Err(e),
        }
    }
}

struct CachedCount {
    lines: u64,
    last_used: Instant,
}

pub struct LineCounts {
    untracked: Mutex<lru::LruCache<FileVersion, CachedCount>>,
    tracked: tracked::Cache,
}

impl Default for LineCounts {
    fn default() -> Self {
        Self {
            untracked: Mutex::new(lru::LruCache::new(NonZeroUsize::new(8192).unwrap())),
            tracked: tracked::Cache::default(),
        }
    }
}

#[cfg(test)]
pub async fn info(path: PathBuf, counts: Arc<LineCounts>) -> Option<Info> {
    capture(path, counts, false).await.0
}

type Capture = (Option<Info>, Option<Arc<changes::Files>>);

pub async fn capture(path: PathBuf, counts: Arc<LineCounts>, detailed: bool) -> Capture {
    let deadline = Instant::now() + Duration::from_secs(15);
    match tokio::time::timeout_at(
        deadline.into(),
        read_info(&path, deadline, counts, detailed),
    )
    .await
    {
        Ok(Ok(snapshot)) => snapshot,
        Ok(Err(error)) => (Some(Info::Unavailable(error)), None),
        Err(_) => (
            Some(Info::Unavailable(
                "Git status timed out; will retry automatically".into(),
            )),
            None,
        ),
    }
}

pub(crate) fn local_command(dir: &Path) -> tokio::process::Command {
    let mut cmd = tokio::process::Command::new("git");
    for key in [
        "GIT_DIR",
        "GIT_WORK_TREE",
        "GIT_COMMON_DIR",
        "GIT_INDEX_FILE",
        "GIT_OBJECT_DIRECTORY",
        "GIT_ALTERNATE_OBJECT_DIRECTORIES",
        "GIT_NAMESPACE",
        "GIT_CONFIG",
        "GIT_CONFIG_PARAMETERS",
        "GIT_CONFIG_COUNT",
        "GIT_SHALLOW_FILE",
        "GIT_GRAFT_FILE",
        "GIT_PREFIX",
        "GIT_IMPLICIT_WORK_TREE",
        "GIT_REPLACE_REF_BASE",
    ] {
        cmd.env_remove(key);
    }
    cmd.kill_on_drop(true)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_NO_LAZY_FETCH", "1")
        .current_dir(dir)
        .args(["--no-optional-locks", "-c", "core.hooksPath=/dev/null"])
        .env("LC_ALL", "C")
        .stdin(Stdio::null());
    cmd
}
async fn git(path: &Path, args: &[&str]) -> Result<Output, String> {
    local_command(path).args(args).output().await.map_err(|e| {
        format!("Could not run Git: {e}. Check that Git is installed; will retry automatically.")
    })
}
pub async fn sidebar_branch(path: &Path) -> Result<Option<String>, String> {
    let head = git(path, &["symbolic-ref", "--quiet", "HEAD"]).await?;
    if head.status.code() == Some(1) || head.stderr.starts_with(b"fatal: not a git repository") {
        return Ok(None);
    }
    let head = successful(head)?;
    let branch = head
        .strip_suffix(b"\n")
        .and_then(|s| s.strip_prefix(b"refs/heads/"))
        .ok_or("Invalid Git branch")?;
    let origin = git(
        path,
        &["symbolic-ref", "--quiet", "refs/remotes/origin/HEAD"],
    )
    .await?;
    let is_default = if origin.status.success() {
        let default = origin
            .stdout
            .strip_suffix(b"\n")
            .and_then(|r| r.strip_prefix(b"refs/remotes/origin/"))
            .ok_or("Invalid Git origin HEAD")?;
        branch == default
    } else if origin.status.code() == Some(1) {
        match branch {
            b"main" => true,
            b"master" => {
                let main = git(
                    path,
                    &["show-ref", "--verify", "--quiet", "refs/heads/main"],
                )
                .await?;
                match main.status.code() {
                    Some(0) => false,
                    Some(1) => true,
                    _ => return Err(String::from_utf8_lossy(&main.stderr).into_owned()),
                }
            }
            _ => false,
        }
    } else {
        return Err(String::from_utf8_lossy(&origin.stderr).into_owned());
    };
    Ok((!is_default).then(|| String::from_utf8_lossy(branch).into_owned()))
}

fn successful(output: Output) -> Result<Vec<u8>, String> {
    if output.status.success() {
        Ok(output.stdout)
    } else {
        Err(format!(
            "Could not read Git changes: {}. Will retry automatically.",
            String::from_utf8_lossy(&output.stderr).trim()
        ))
    }
}
async fn read_info(
    path: &Path,
    deadline: Instant,
    counts: Arc<LineCounts>,
    detailed: bool,
) -> Result<Capture, String> {
    let root = git(path, &["rev-parse", "--show-toplevel"]).await?;
    if !root.status.success()
        && root
            .stderr
            .starts_with(b"fatal: not a git repository (or any")
    {
        return Ok((None, None));
    }
    let root = successful(root)?;
    let root = Path::new(OsStr::from_bytes(root.strip_suffix(b"\n").unwrap_or(&root)));
    let (head, branch, untracked, unmerged) = tokio::join!(
        git(root, &["rev-parse", "--verify", "--quiet", "HEAD"]),
        git(root, &["symbolic-ref", "--quiet", "--short", "HEAD"]),
        git(root, &["ls-files", "--others", "--exclude-standard", "-z"]),
        async {
            if detailed {
                Some(git(root, &["ls-files", "--unmerged", "-z"]).await)
            } else {
                None
            }
        }
    );
    let head = head?;
    let branch = branch?;
    let untracked = successful(untracked?)?;
    let unmerged = match unmerged {
        Some(result) => successful(result?)?,
        None => Vec::new(),
    };
    let branch = if branch.status.success() {
        String::from_utf8_lossy(&branch.stdout)
            .trim_end()
            .to_owned()
    } else {
        let head = successful(git(root, &["rev-parse", "--short", "HEAD"]).await?)?;
        format!("{} (detached)", String::from_utf8_lossy(&head).trim_end())
    };
    let base = if head.status.success() {
        head.stdout
    } else {
        successful(git(root, &["hash-object", "-t", "tree", "--stdin"]).await?)?
    };
    let base = String::from_utf8(base)
        .map_err(|e| e.to_string())?
        .trim_end()
        .to_owned();
    let diff = counts.tracked.diff(root, &base, detailed).await?;
    let root = root.to_owned();
    let (added, removed, unreadable, files) = tokio::task::spawn_blocking(move || {
        let mut files = detailed.then(|| changes::Files::new(root.clone(), base));
        let stats = if let Some(files) = files.as_mut() {
            files.read_status(&diff)?
        } else {
            &diff[..]
        };
        let (mut added, removed) = numstat(stats, files.as_mut())?;
        if let Some(files) = files.as_mut() {
            files.mark_unmerged(&unmerged)?;
        }
        let (untracked_added, unreadable) = untracked_lines(
            &root,
            &untracked,
            || Instant::now() >= deadline,
            &counts,
            files.as_mut(),
        )?;
        added += untracked_added;
        Ok::<_, String>((added, removed, unreadable, files.map(Arc::new)))
    })
    .await
    .map_err(|e| format!("Could not read changed files: {e}; will retry automatically"))??;
    Ok((
        Some(Info::Changes {
            branch,
            unreadable,
            added,
            removed,
        }),
        files,
    ))
}

fn numstat(bytes: &[u8], mut files: Option<&mut changes::Files>) -> Result<(u64, u64), String> {
    let mut added = 0;
    let mut removed = 0;
    for record in bytes.split(|b| *b == 0).filter(|r| !r.is_empty()) {
        let mut fields = record.splitn(3, |b| *b == b'\t');
        let mut count = || -> Result<u64, String> {
            let value = fields.next().ok_or("Missing Git diff count")?;
            if value == b"-" {
                return Ok(0);
            }
            std::str::from_utf8(value)
                .ok()
                .and_then(|v| v.parse().ok())
                .ok_or_else(|| "Invalid Git diff count; will retry automatically".into())
        };
        let (a, d) = (count()?, count()?);
        added += a;
        removed += d;
        if let Some(files) = files.as_mut() {
            let name = fields.next().ok_or("Missing Git diff path")?;
            files.set_counts(Path::new(OsStr::from_bytes(name)), a, d)?;
        }
    }
    Ok((added, removed))
}

fn untracked_lines(
    root: &Path,
    paths: &[u8],
    expired: impl Fn() -> bool,
    counts: &LineCounts,
    mut files: Option<&mut changes::Files>,
) -> Result<(u64, usize), String> {
    let mut unreadable = 0;
    let scan_start = Instant::now();
    let mut total = 0;
    for name in paths.split(|b| *b == 0).filter(|name| !name.is_empty()) {
        if expired() {
            return Err("Git status timed out; will retry automatically".into());
        }
        let path = root.join(OsStr::from_bytes(name));
        let relative = Path::new(OsStr::from_bytes(name));
        let count = || -> std::io::Result<(u64, FileVersion)> {
            let metadata = std::fs::symlink_metadata(&path)?;
            let version = FileVersion::from(&metadata);
            if metadata.file_type().is_symlink() {
                return Ok((1, version));
            }
            if !metadata.is_file() {
                return Ok((0, version));
            }
            if let Some(hit) = counts
                .untracked
                .lock()
                .expect("line counts")
                .get_mut(&version)
            {
                hit.last_used = Instant::now();
                return Ok((hit.lines, version));
            }
            let file = std::fs::File::open(&path)?;
            let lines = count_lines(&file, &expired)?;
            if FileVersion::from(&file.metadata()?) == version {
                let mut cache = counts.untracked.lock().expect("line counts");
                if cache.len() < cache.cap().get()
                    || cache
                        .peek_lru()
                        .is_some_and(|(_, oldest)| oldest.last_used < scan_start)
                {
                    cache.put(
                        version,
                        CachedCount {
                            lines,
                            last_used: Instant::now(),
                        },
                    );
                }
            }
            Ok((lines, version))
        };
        match count() {
            Ok((lines, stamp)) => {
                total += lines;
                if let Some(files) = files.as_mut() {
                    files.add_untracked(relative, lines, Some(stamp));
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => {
                unreadable += 1;
                if let Some(files) = files.as_mut() {
                    files.add_untracked(relative, 0, None);
                }
            }
            Err(e) => {
                return Err(format!(
                    "Could not count {}: {e}; will retry automatically",
                    path.display()
                ));
            }
        }
    }
    Ok((total, unreadable))
}

fn count_lines(file: &std::fs::File, expired: impl Fn() -> bool) -> std::io::Result<u64> {
    let mut reader = std::io::BufReader::new(file);
    let first = reader.fill_buf()?;
    if first[..first.len().min(8000)].contains(&0) {
        return Ok(0);
    }
    let mut lines = 0;
    let mut last = None;
    let mut buffer = [0; 8192];
    loop {
        if expired() {
            return Err(std::io::ErrorKind::TimedOut.into());
        }
        let n = reader.read(&mut buffer)?;
        if n == 0 {
            break;
        }
        lines += buffer[..n].iter().filter(|b| **b == b'\n').count() as u64;
        last = Some(buffer[n - 1]);
    }
    Ok(lines + u64::from(last.is_some_and(|b| b != b'\n')))
}

#[cfg(test)]
mod tests {
    use super::*;

    pub(super) fn git_output(path: &Path, args: &[&str]) -> Output {
        std::process::Command::new("git")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .args([
                "-c",
                "user.name=Fixture",
                "-c",
                "user.email=fixture@example.invalid",
                "-c",
                "core.hooksPath=/dev/null",
            ])
            .args(args)
            .current_dir(path)
            .output()
            .unwrap()
    }

    pub(super) fn command(path: &Path, args: &[&str]) {
        let output = git_output(path, args);
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    #[tokio::test]
    async fn sidebar_branch_falls_back_to_main_then_master_without_origin() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path();
        assert_eq!(sidebar_branch(path).await.unwrap(), None);
        command(path, &["init", "--template=", "-b", "master"]);
        command(path, &["commit", "--allow-empty", "-m", "base"]);
        assert_eq!(sidebar_branch(path).await.unwrap(), None);
        command(path, &["branch", "main"]);
        assert_eq!(
            sidebar_branch(path).await.unwrap().as_deref(),
            Some("master")
        );
        command(path, &["switch", "main"]);
        assert_eq!(sidebar_branch(path).await.unwrap(), None);
        command(path, &["checkout", "--detach"]);
        assert_eq!(sidebar_branch(path).await.unwrap(), None);
    }

    #[tokio::test]
    async fn diff_counts_net_lines_and_untracked_text_from_the_repository_root() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        command(root, &["init", "--template=", "--initial-branch=main"]);
        std::fs::write(root.join("tracked"), "one\ntwo\nthree\n").unwrap();
        std::fs::write(root.join("deleted"), "a\nb\n").unwrap();
        std::fs::write(root.join("odd\tname\n.txt"), "old\n").unwrap();
        std::fs::write(root.join(".gitignore"), "ignored\n").unwrap();
        command(root, &["add", "."]);
        command(root, &["commit", "-m", "initial"]);
        std::fs::write(root.join("tracked"), "ONE\ntwo\nthree\n").unwrap();
        command(root, &["add", "tracked"]);
        std::fs::write(root.join("tracked"), "one\ntwo\nthree\nfour\n").unwrap();
        std::fs::remove_file(root.join("deleted")).unwrap();
        std::fs::write(root.join("odd\tname\n.txt"), "new\nextra\n").unwrap();
        std::fs::write(root.join("staged"), "new\nfile\n").unwrap();
        command(root, &["add", "staged"]);
        std::fs::create_dir(root.join("subdir")).unwrap();
        std::fs::write(root.join("subdir/new\tfile\n.txt"), "first\nlast").unwrap();
        std::fs::write(root.join("binary"), b"\0a\nb\n").unwrap();
        std::fs::write(root.join("empty"), b"").unwrap();
        std::fs::write(root.join("ignored"), "not\ncounted\n").unwrap();
        let result = info(root.join("subdir"), Arc::default()).await;
        match result {
            Some(Info::Changes {
                branch,
                added,
                removed,
                unreadable: 0,
            }) => {
                assert_eq!(branch, "main");
                assert_eq!(added, 7);
                assert_eq!(removed, 3);
            }
            other => panic!("Expected Git changes, got {other:?}"),
        }
        command(root, &["checkout", "--detach", "-f", "HEAD"]);
        let head = successful(git(root, &["log", "-1", "--format=%h"]).await.unwrap()).unwrap();
        let head = std::str::from_utf8(&head).unwrap().trim();
        assert!(!head.is_empty());
        let Some(Info::Changes { branch, .. }) = info(root.to_owned(), Arc::default()).await else {
            panic!("expected detached Git changes")
        };
        assert!(branch.split_whitespace().any(|token| token == head));
    }

    #[tokio::test]
    async fn tracked_totals_reuse_unchanged_files_and_follow_worktree_index_and_head() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        command(root, &["init", "--template=", "-b", "main"]);
        let file = root.join("tracked");
        std::fs::write(&file, "old\n").unwrap();
        command(root, &["add", "."]);
        command(root, &["commit", "-m", "base"]);
        let counts = Arc::default();
        let refresh = || async {
            let (info, files) = capture(root.into(), Arc::clone(&counts), true).await;
            let Some(Info::Changes { added, removed, .. }) = info else {
                panic!("{info:?}")
            };
            let files = files.unwrap();
            let row = files.entries.get(Path::new("tracked"));
            if let Some(row) = row {
                assert_eq!((row.added, row.removed), (added, removed));
            }
            (added, removed, row.map(|row| row.status))
        };
        std::fs::write(&file, "one\ntwo\n").unwrap();
        use changes::Status::{Modified, Recreated};
        assert_eq!(refresh().await, (2, 1, Some(Modified)));
        let mut watcher = inotify::Inotify::init().unwrap();
        watcher
            .watches()
            .add(&file, inotify::WatchMask::ACCESS)
            .unwrap();
        assert_eq!(refresh().await, (2, 1, Some(Modified)));
        assert!(
            matches!(watcher.read_events(&mut [0; 1024]), Err(e) if e.kind() == std::io::ErrorKind::WouldBlock),
            "unchanged dirty content was reread"
        );

        std::fs::create_dir_all(root.join(".git/info")).unwrap();
        let attributes = root.join(".git/info/attributes");
        std::fs::write(&attributes, "tracked -diff\n").unwrap();
        assert_eq!(refresh().await, (0, 0, Some(Modified)));
        std::fs::remove_file(attributes).unwrap();
        assert_eq!(refresh().await, (2, 1, Some(Modified)));

        let modified = file.metadata().unwrap().modified().unwrap();
        std::fs::write(&file, "1234567\n").unwrap();
        std::fs::File::open(&file)
            .unwrap()
            .set_modified(modified)
            .unwrap();
        assert_eq!(refresh().await, (1, 1, Some(Modified)));
        command(root, &["add", "tracked"]);
        command(root, &["commit", "-m", "edited"]);
        assert_eq!(refresh().await, (0, 0, None));
        command(root, &["switch", "-c", "older", "HEAD~"]);
        assert_eq!(refresh().await, (0, 0, None));
        command(root, &["rm", "--cached", "tracked"]);
        assert_eq!(refresh().await, (1, 1, Some(Recreated)));
    }

    #[tokio::test]
    async fn unchanged_untracked_files_are_not_read_and_edits_update_the_total() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        command(root, &["init", "--template=", "--initial-branch=main"]);
        let text = root.join("untracked.txt");
        let binary = root.join("blob");
        std::fs::write(&text, "a\nb\nc").unwrap();
        std::fs::write(&binary, b"abc\0").unwrap();
        let modified = text.metadata().unwrap().modified().unwrap();

        let mut watcher = inotify::Inotify::init().unwrap();
        let text_watch = watcher
            .watches()
            .add(&text, inotify::WatchMask::ACCESS)
            .unwrap();
        let binary_watch = watcher
            .watches()
            .add(&binary, inotify::WatchMask::ACCESS)
            .unwrap();
        let mut read_files = || {
            let mut buffer = [0; 4096];
            match watcher.read_events(&mut buffer) {
                Ok(events) => events
                    .map(|e| e.wd)
                    .collect::<std::collections::HashSet<_>>(),
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => Default::default(),
                Err(e) => panic!("Could not observe fixture reads: {e}"),
            }
        };
        let counts = Arc::default();
        let refresh = || info(root.to_owned(), Arc::clone(&counts));
        assert!(matches!(
            refresh().await,
            Some(Info::Changes { added: 3, .. })
        ));
        assert_eq!(
            read_files(),
            [text_watch.clone(), binary_watch.clone()].into()
        );
        assert!(matches!(
            refresh().await,
            Some(Info::Changes { added: 3, .. })
        ));
        assert!(
            read_files().is_empty(),
            "a warm refresh should read neither file"
        );

        std::fs::write(&text, "abcde").unwrap();
        std::fs::File::open(&text)
            .unwrap()
            .set_modified(modified)
            .unwrap();
        assert!(matches!(
            refresh().await,
            Some(Info::Changes { added: 1, .. })
        ));
        assert_eq!(read_files(), [text_watch].into());

        let replacement = root.join("replacement");
        std::fs::write(&replacement, "x\ny\n").unwrap();
        std::fs::rename(&replacement, &binary).unwrap();
        std::fs::remove_file(text).unwrap();
        assert!(matches!(
            refresh().await,
            Some(Info::Changes { added: 2, .. })
        ));
    }

    #[tokio::test]
    async fn non_repository_is_absent_but_real_errors_remain_visible() {
        let dir = tempfile::tempdir().unwrap();
        assert!(info(dir.path().to_owned(), Arc::default()).await.is_none());

        command(
            dir.path(),
            &["init", "--template=", "--initial-branch=main"],
        );
        command(dir.path(), &["commit", "--allow-empty", "-m", "initial"]);
        let status = info(dir.path().to_owned(), Arc::default()).await.unwrap();
        assert!(matches!(
            &status,
            Info::Changes { branch, added: 0, removed: 0, unreadable: 0 } if branch == "main"
        ));

        assert!(matches!(
            info(dir.path().join("missing"), Arc::default()).await,
            Some(Info::Unavailable(_))
        ));
    }

    #[tokio::test]
    async fn unborn_branch_counts_staged_and_untracked_lines() {
        let dir = tempfile::tempdir().unwrap();
        command(dir.path(), &["init", "--template=", "--initial-branch=new"]);
        std::fs::write(dir.path().join("staged"), "a\nb\n").unwrap();
        command(dir.path(), &["add", "staged"]);
        std::fs::write(dir.path().join("untracked"), "c").unwrap();
        match info(dir.path().to_owned(), Arc::default()).await {
            Some(Info::Changes {
                branch,
                added,
                removed,
                unreadable: 0,
            }) => {
                assert_eq!(branch, "new");
                assert_eq!((added, removed), (3, 0));
            }
            other => panic!("Expected Git changes, got {other:?}"),
        }
    }
}
