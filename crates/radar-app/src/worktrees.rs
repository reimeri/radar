use anyhow::{Context, Result, bail, ensure};
use sha2::{Digest, Sha256};
use std::{
    cmp::Reverse,
    ffi::{OsStr, OsString},
    io::ErrorKind,
    os::unix::ffi::OsStrExt,
    path::{Path, PathBuf},
    time::Duration,
};

const MARKER: &str = "radar-created";

async fn git_output(
    dir: &Path,
    args: impl IntoIterator<Item = impl AsRef<OsStr>>,
) -> Result<std::process::Output> {
    let out = tokio::time::timeout(
        Duration::from_secs(60),
        crate::git::local_command(dir).args(args).output(),
    )
    .await
    .context("Git timed out. Inspect the refreshed worktree list before retrying.")?
    .with_context(|| format!("Cannot run Git in {}", dir.display()))?;
    ensure!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr).trim()
    );
    Ok(out)
}

async fn git(dir: &Path, args: impl IntoIterator<Item = impl AsRef<OsStr>>) -> Result<Vec<u8>> {
    Ok(git_output(dir, args).await?.stdout)
}

async fn git_path(dir: &Path, flag: &str) -> Result<PathBuf> {
    let bytes = git(dir, ["rev-parse", "--path-format=absolute", flag]).await?;
    Ok(PathBuf::from(OsStr::from_bytes(
        bytes.strip_suffix(b"\n").unwrap_or(&bytes),
    )))
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Checkout {
    pub path: PathBuf,
    pub branch: Option<OsString>,
    pub head: String,
    pub label: String,
    pub primary: bool,
    pub managed: bool,
    pub lock: Option<String>,
    pub available: bool,
    created: Option<u64>,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Removal {
    pub tree: Checkout,
    pub changes: Vec<Change>,
    pub warning: Option<String>,
    pub unreferenced: u64,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Change {
    pub path: PathBuf,
    pub status: [u8; 2],
    pub bytes: Option<u64>,
}

fn file_bytes(path: &Path) -> std::io::Result<u64> {
    let metadata = path.symlink_metadata()?;
    if !metadata.is_dir() {
        return Ok(metadata.len());
    }
    std::fs::read_dir(path)?.try_fold(0, |sum, entry| Ok(sum + file_bytes(&entry?.path())?))
}

async fn changes(path: &Path) -> Result<(Vec<Change>, Option<String>)> {
    let status = git_output(
        path,
        [
            "status",
            "--porcelain=v1",
            "-z",
            "--no-renames",
            "--ignored=matching",
            "--untracked-files=all",
            "--ignore-submodules=none",
        ],
    )
    .await?;
    let root = path.to_owned();
    tokio::task::spawn_blocking(move || {
        let mut files = Vec::new();
        for record in status.stdout.split(|b| *b == 0).filter(|r| !r.is_empty()) {
            let [x, y, b' ', name @ ..] = record else {
                bail!("Invalid Git status record");
            };
            files.push(Change {
                path: OsStr::from_bytes(name).into(),
                status: [*x, *y],
                bytes: None,
            });
        }
        if files.iter().all(|f| f.status == *b"!!") {
            for file in &mut files {
                file.bytes = file_bytes(&root.join(&file.path)).ok();
            }
        }
        let warning = (!status.stderr.is_empty())
            .then(|| String::from_utf8_lossy(&status.stderr).trim().to_owned());
        Ok((files, warning))
    })
    .await?
}

#[derive(Clone, Debug)]
pub struct Repo {
    pub current: PathBuf,
    common: PathBuf,
    managed: PathBuf,
    pub trees: Vec<Checkout>,
    pub branches: Vec<OsString>,
    pub base: Option<OsString>,
}

async fn reflog_birth(dir: &Path, loose_logs: Option<&Path>, branch: &OsStr) -> Option<u64> {
    let creation = |subject: &[u8]| {
        subject.starts_with(b"branch: Created")
            || subject.starts_with(b"commit (initial):")
            || subject.starts_with(b"clone:")
    };
    if let Some(logs) = loose_logs {
        use tokio::io::AsyncBufReadExt;
        let file = tokio::fs::File::open(logs.join(branch)).await.ok()?;
        let mut first = Vec::new();
        tokio::io::BufReader::new(file)
            .read_until(b'\n', &mut first)
            .await
            .ok()?;
        let identity_end = first.iter().position(|&b| b == b'>')?;
        let mut record = first[identity_end + 1..].splitn(2, |&b| b == b'\t');
        let header = record.next()?;
        if !creation(record.next()?) {
            return None;
        }
        let timestamp = header.rsplit(|&b| b == b' ').nth(1)?;
        return std::str::from_utf8(timestamp).ok()?.parse().ok();
    }
    let mut reference = OsString::from("refs/heads/");
    reference.push(branch);
    let out = crate::git::local_command(dir)
        .args([
            "log".as_ref(),
            "-g".as_ref(),
            "--date=unix".as_ref(),
            "--format=%gd%x00%gs".as_ref(),
            reference.as_os_str(),
        ])
        .output()
        .await
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let last = out
        .stdout
        .rsplit(|&b| b == b'\n')
        .find(|line| !line.is_empty())?;
    let (selector, subject) = std::str::from_utf8(last).ok()?.split_once('\0')?;
    if !creation(subject.as_bytes()) {
        return None;
    }
    let (_, rest) = selector.rsplit_once("@{")?;
    rest.strip_suffix('}')?.parse().ok()
}

impl Repo {
    pub async fn read(project: &Path, state: &Path) -> Result<Self> {
        let current = git_path(project, "--show-toplevel").await?;
        let info = git(
            project,
            [
                "rev-parse",
                "--show-ref-format",
                "--path-format=absolute",
                "--git-common-dir",
            ],
        )
        .await?;
        let mut fields = info.splitn(2, |&b| b == b'\n');
        let files_backend = fields.next() == Some(b"files".as_slice());
        let path = fields.next().context("Missing common Git directory")?;
        let common =
            tokio::fs::canonicalize(OsStr::from_bytes(path.strip_suffix(b"\n").unwrap_or(path)))
                .await?;
        let loose_logs = files_backend.then(|| common.join("logs/refs/heads"));
        let key = format!("{:x}", Sha256::digest(common.as_os_str().as_bytes()));
        let managed = tokio::fs::canonicalize(state)
            .await?
            .join("worktrees")
            .join(key);
        let refs = git(
            project,
            ["for-each-ref", "--format=%(refname)", "refs/heads/"],
        )
        .await?;
        let branches: Vec<_> = refs
            .split(|&b| b == b'\n')
            .filter_map(|line| line.strip_prefix(b"refs/heads/"))
            .map(|v| OsStr::from_bytes(v).to_owned())
            .collect();
        let origin = git(
            project,
            [
                "for-each-ref",
                "--format=%(symref)",
                "refs/remotes/origin/HEAD",
            ],
        )
        .await?;
        let remote = origin
            .strip_suffix(b"\n")
            .and_then(|v| v.strip_prefix(b"refs/remotes/origin/"))
            .map(OsStr::from_bytes);
        let base = remote
            .into_iter()
            .chain([OsStr::new("main"), OsStr::new("master")])
            .find(|candidate| branches.iter().any(|b| b == candidate))
            .map(OsStr::to_owned);
        let listing = git(project, ["worktree", "list", "--porcelain", "-z"]).await?;
        let mut fields = listing.split(|&b| b == 0);
        let mut trees = Vec::new();
        let mut primary = true;
        while let Some(record) = fields.next().filter(|s| !s.is_empty()) {
            let path = PathBuf::from(OsStr::from_bytes(
                record
                    .strip_prefix(b"worktree ")
                    .context("Invalid worktree record")?,
            ));
            let mut branch = None;
            let mut head = String::new();
            let mut lock = None;
            let mut missing = false;
            let mut bare = false;
            for field in fields.by_ref().take_while(|s| !s.is_empty()) {
                if let Some(name) = field.strip_prefix(b"branch refs/heads/") {
                    branch = Some(OsStr::from_bytes(name).to_owned());
                } else if let Some(hash) = field.strip_prefix(b"HEAD ") {
                    head = std::str::from_utf8(hash)?.to_owned();
                } else if field == b"locked" {
                    lock = Some(String::new());
                } else if let Some(reason) = field.strip_prefix(b"locked ") {
                    lock = Some(String::from_utf8_lossy(reason).into_owned());
                } else {
                    missing |= field == b"prunable" || field.starts_with(b"prunable ");
                    bare |= field == b"bare";
                }
            }
            let is_primary = std::mem::replace(&mut primary, false);
            if bare {
                continue;
            }
            let available = !missing && tokio::fs::metadata(&path).await.is_ok_and(|m| m.is_dir());
            let canonical_path = if available {
                tokio::fs::canonicalize(&path).await.ok()
            } else {
                None
            };
            let mut created = None;
            let mut owned = false;
            if available
                && (path.parent() == Some(&managed)
                    || canonical_path.as_deref().and_then(Path::parent) == Some(managed.as_path()))
            {
                let marker = git_path(&path, "--absolute-git-dir").await?.join(MARKER);
                match tokio::fs::read_to_string(marker).await {
                    Ok(stamp) => {
                        owned = true;
                        if branch.as_deref() == path.file_name() {
                            created = Some(
                                stamp
                                    .trim_end()
                                    .parse()
                                    .context("Invalid Radar worktree creation date")?,
                            );
                        }
                    }
                    Err(e) if e.kind() == ErrorKind::NotFound => {}
                    Err(e) => return Err(e.into()),
                }
            }
            if created.is_none()
                && let Some(branch) = &branch
            {
                created = reflog_birth(&current, loose_logs.as_deref(), branch).await;
            }
            let label = branch.as_ref().map_or_else(
                || format!("{:.7} (detached)", head),
                |b| b.to_string_lossy().into_owned(),
            );
            trees.push(Checkout {
                path,
                branch,
                head,
                label,
                primary: is_primary,
                managed: owned,
                lock,
                available,
                created,
            });
        }
        trees.sort_by(|a, b| {
            let key = |c: &Checkout| (base.is_none() || c.branch != base, Reverse(c.created));
            key(a)
                .cmp(&key(b))
                .then_with(|| a.label.cmp(&b.label))
                .then_with(|| a.path.cmp(&b.path))
        });
        Ok(Self {
            current,
            common,
            managed,
            trees,
            branches,
            base,
        })
    }

    pub async fn open(&self, path: &Path) -> Result<PathBuf> {
        let toplevel = git_path(path, "--show-toplevel").await?;
        let same_root = toplevel == path
            || tokio::fs::canonicalize(&toplevel).await.ok()
                == tokio::fs::canonicalize(path).await.ok();
        ensure!(
            same_root
                && tokio::fs::canonicalize(git_path(path, "--git-common-dir").await?).await?
                    == self.common,
            "{} is no longer this repository’s checkout. Refresh the list.",
            path.display()
        );
        Ok(path.to_owned())
    }

    pub async fn create(&self, base: &OsStr) -> Result<PathBuf> {
        let candidates = (0..16).map(|n| {
            let id = radar_core::store::id();
            let index =
                |offset| usize::from_str_radix(&id[offset..offset + 2], 16).expect("UUID hex");
            let adjectives = [
                "amber", "brisk", "coral", "dawn", "frost", "quiet", "silver", "swift", "umber",
                "wild", "misty", "lunar",
            ];
            let nouns = [
                "cedar", "comet", "finch", "fox", "heron", "lark", "otter", "pine", "raven",
                "river", "spruce", "wren",
            ];
            let mut name = format!(
                "{}-{}",
                adjectives[index(0) % adjectives.len()],
                nouns[index(2) % nouns.len()]
            );
            if n > 0 {
                name.push('-');
                name.push_str(&id[4..8]);
            }
            name
        });
        self.create_from_candidates(base, candidates).await
    }

    async fn create_from_candidates(
        &self,
        base: &OsStr,
        candidates: impl IntoIterator<Item = String>,
    ) -> Result<PathBuf> {
        self.open(&self.current).await?;
        let mut base_commit = OsString::from("refs/heads/");
        base_commit.push(base);
        base_commit.push("^{commit}");
        let oid = String::from_utf8(
            git(
                &self.current,
                [
                    "rev-parse".as_ref(),
                    "--verify".as_ref(),
                    base_commit.as_os_str(),
                ],
            )
            .await?,
        )
        .context("Base commit OID is not valid UTF-8")?;
        let oid = oid.trim().to_owned();
        tokio::fs::create_dir_all(&self.managed).await?;
        for name in candidates {
            let path = self.managed.join(&name);
            match tokio::fs::create_dir(&path).await {
                Ok(()) => (),
                Err(e) if e.kind() == ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(e.into()),
            }
            let mut candidate_ref = OsString::from("refs/heads/");
            candidate_ref.push(&name);
            if let Err(error) = git(
                &self.current,
                [
                    "update-ref".as_ref(),
                    "--create-reflog".as_ref(),
                    "-m".as_ref(),
                    "branch: Created".as_ref(),
                    candidate_ref.as_os_str(),
                    oid.as_ref(),
                    "".as_ref(),
                ],
            )
            .await
            {
                let _ = tokio::fs::remove_dir(&path).await;
                if crate::git::local_command(&self.current)
                    .args([
                        "show-ref".as_ref(),
                        "--verify".as_ref(),
                        "--quiet".as_ref(),
                        candidate_ref.as_os_str(),
                    ])
                    .status()
                    .await
                    .is_ok_and(|s| s.success())
                {
                    continue;
                }
                return Err(error);
            }
            if let Err(error) = git(
                &self.current,
                [
                    "worktree".as_ref(),
                    "add".as_ref(),
                    "--".as_ref(),
                    path.as_os_str(),
                    name.as_ref(),
                ],
            )
            .await
            {
                let removed = if tokio::fs::try_exists(&path).await? {
                    tokio::fs::remove_dir(&path).await.with_context(|| {
                        format!(
                            "{error}. Inspect the preserved directory {}",
                            path.display()
                        )
                    })?;
                    true
                } else {
                    true
                };
                if removed {
                    let _ = git(
                        &self.current,
                        [
                            "update-ref".as_ref(),
                            "-d".as_ref(),
                            candidate_ref.as_os_str(),
                            oid.as_ref(),
                        ],
                    )
                    .await;
                }
                return Err(error);
            }
            let mark = async {
                tokio::fs::write(
                    git_path(&path, "--absolute-git-dir").await?.join(MARKER),
                    radar_core::store::now().to_string(),
                )
                .await?;
                Ok::<_, anyhow::Error>(())
            }
            .await;
            mark.with_context(|| format!("Worktree created at {} but not marked as managed. Refresh and open it from the list.", path.display()))?;
            return Ok(path);
        }
        bail!("Could not reserve a unique worktree name. Try again.")
    }

    pub async fn review_removal(&self, path: &Path, state: &Path) -> Result<Removal> {
        let fresh = Self::read(&self.current, state).await?;
        ensure!(
            fresh.common == self.common,
            "Repository changed. Refresh the worktree list."
        );
        if let Some(nested) = fresh
            .trees
            .iter()
            .find(|t| t.path != path && t.path.starts_with(path) && t.available)
        {
            bail!(
                "This folder contains another checkout at {}. Move or remove that checkout first.",
                nested.path.display()
            );
        }
        let tree = fresh
            .trees
            .into_iter()
            .find(|t| t.path == path && !t.primary)
            .context("Not a linked worktree of this repository. Refresh the list.")?;
        let (changes, warning) = if tree.available {
            self.open(path).await?;
            match changes(path).await {
                Ok(result) => result,
                Err(e) => (Vec::new(), Some(format!("{e:#}"))),
            }
        } else {
            ensure!(
                !tokio::fs::try_exists(path).await?,
                "{} exists but isn't a valid checkout. Check the folder before removing it.",
                path.display()
            );
            (Vec::new(), None)
        };
        let unreferenced = if tree.branch.is_none() && !tree.head.is_empty() {
            let count = git(
                &self.common,
                [
                    "rev-list",
                    "--count",
                    &tree.head,
                    "--not",
                    "--branches",
                    "--tags",
                    "--remotes",
                ],
            )
            .await?;
            std::str::from_utf8(&count)?.trim().parse()?
        } else {
            0
        };
        Ok(Removal {
            tree,
            changes,
            warning,
            unreferenced,
        })
    }

    pub async fn remove(&self, review: &Removal, state: &Path, backup: Option<&str>) -> Result<()> {
        let tree = &review.tree;
        ensure!(
            self.review_removal(&tree.path, state).await? == *review,
            "The worktree changed. Nothing was removed. Review it again before removing it."
        );
        if let Some(name) = backup {
            git(&self.common, ["branch", "--", name, &tree.head])
                .await
                .context("Couldn't create the backup branch. The worktree was not removed")?;
        }
        let mut args = vec![
            OsStr::new("worktree"),
            OsStr::new("remove"),
            OsStr::new("--force"),
        ];
        if tree.lock.is_some() {
            args.push(OsStr::new("--force"));
        }
        args.extend([OsStr::new("--"), tree.path.as_os_str()]);
        let result = git(&self.common, args).await;
        if let Some(name) = backup {
            result.with_context(|| {
                format!("Created branch {name}, but Git couldn't remove the worktree")
            })?;
        } else {
            result?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn command<S: AsRef<OsStr>>(dir: &Path, args: &[S]) {
        use std::process::Command;
        let out = Command::new("git")
            .current_dir(dir)
            .env("GIT_COMMITTER_DATE", "1700000000 +0000")
            .args([
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@localhost",
                "-c",
                "core.hooksPath=/dev/null",
            ])
            .args(args)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    #[tokio::test]
    async fn select_is_read_only_create_uses_the_chosen_ref_and_remove_keeps_the_branch() {
        let dir = tempfile::tempdir().unwrap();
        let main = dir.path().join("atlas");
        let state = dir.path().join("radar");
        let external = dir.path().join("tab\tand\nspace checkout");
        fs::create_dir(&main).unwrap();
        fs::create_dir(&state).unwrap();
        command(&main, &["init", "--template=", "-b", "main"]);
        command(&main, &["commit", "--allow-empty", "-m", "first"]);
        command(
            &main,
            &[
                "worktree".as_ref(),
                "add".as_ref(),
                "-b".as_ref(),
                "topic/trails".as_ref(),
                external.as_os_str(),
            ],
        );
        command(&external, &["commit", "--allow-empty", "-m", "second"]);
        fs::write(external.join("unsaved"), b"keep this").unwrap();

        let subdir = external.join("nested");
        fs::create_dir(&subdir).unwrap();
        let repo = Repo::read(&subdir, &state).await.unwrap();
        assert_eq!(repo.current, external);
        assert_eq!(repo.base.as_deref(), Some(OsStr::new("main")));
        assert_eq!(repo.trees[0].path, main);
        assert_eq!(repo.open(&external).await.unwrap(), external);
        assert!(
            !state.join("worktrees").exists(),
            "discovery/selection must not allocate a worktree"
        );
        assert!(repo.review_removal(&main, &state).await.is_err());
        command(&main, &["branch", "reserved-name"]);
        fs::create_dir_all(repo.managed.join("occupied")).unwrap();
        let from_default = repo
            .create_from_candidates(
                repo.base.as_deref().unwrap(),
                ["reserved-name", "occupied", "fresh"].map(str::to_owned),
            )
            .await
            .unwrap();
        assert_eq!(from_default.file_name(), Some(OsStr::new("fresh")));
        assert!(
            repo.managed
                .join("occupied")
                .read_dir()
                .unwrap()
                .next()
                .is_none()
        );
        let from_topic = repo.create("topic/trails".as_ref()).await.unwrap();
        let head = async |dir: &Path| git(dir, ["rev-parse", "HEAD"]).await.unwrap();
        assert_ne!(head(&main).await, head(&external).await);
        assert_eq!(head(&from_default).await, head(&main).await);
        assert_eq!(head(&from_topic).await, head(&external).await);
        assert!(!from_topic.join("unsaved").exists());
        fs::remove_file(external.join("unsaved")).unwrap();
        let repo = Repo::read(&from_default, &state).await.unwrap();
        assert_eq!(repo.trees.len(), 4);
        assert_eq!(repo.branches.len(), 5);
        assert_eq!(repo.trees.iter().filter(|t| t.managed).count(), 2);
        let clean = repo.review_removal(&from_topic, &state).await.unwrap();
        assert!(clean.changes.is_empty() && clean.warning.is_none());
        command(&main, &["config", "status.showUntrackedFiles", "no"]);
        fs::create_dir_all(main.join(".git/info")).unwrap();
        fs::write(main.join(".git/info/exclude"), "*.secret\ntarget/\n").unwrap();
        fs::write(from_topic.join("local.secret"), b"ignored but valuable").unwrap();
        fs::create_dir(from_topic.join("target")).unwrap();
        fs::write(from_topic.join("target/output"), b"123").unwrap();
        assert!(repo.remove(&clean, &state, None).await.is_err());
        let ignored = repo.review_removal(&from_topic, &state).await.unwrap();
        let files = &ignored.changes;
        assert_eq!(files.len(), 2);
        assert!(
            files
                .iter()
                .any(|f| f.path == Path::new("target") && f.bytes == Some(3))
        );
        fs::write(from_topic.join("dirty"), "important").unwrap();
        assert!(repo.remove(&ignored, &state, None).await.is_err());
        assert_eq!(fs::read(from_topic.join("dirty")).unwrap(), b"important");
        let review = repo.review_removal(&from_topic, &state).await.unwrap();
        assert!(
            review
                .changes
                .iter()
                .any(|f| f.status == *b"??" && f.path == Path::new("dirty"))
        );
        repo.remove(&review, &state, None).await.unwrap();
        assert!(!from_topic.exists());
        assert!(
            Repo::read(&main, &state)
                .await
                .unwrap()
                .branches
                .iter()
                .any(|b| Some(b.as_os_str()) == from_topic.file_name())
        );
    }

    #[tokio::test]
    async fn review_protects_nested_checkouts_and_flags_incomplete_status() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let parent = root.join("parent");
        let nested = parent.join("nested");
        command(root, &["init", "--template=", "-b", "main"]);
        command(root, &["commit", "--allow-empty", "-m", "initial"]);
        command(root, &["worktree", "add", "parent"]);
        let repo = Repo::read(root, root).await.unwrap();
        command(&parent, &["worktree", "add", "nested"]);
        assert!(repo.review_removal(&parent, root).await.is_err());
        std::os::unix::fs::symlink("missing", nested.join(".gitignore")).unwrap();
        let review = repo.review_removal(&nested, root).await.unwrap();
        assert!(review.warning.is_some());
        assert!(
            review
                .changes
                .iter()
                .any(|f| f.path == Path::new(".gitignore"))
        );
        repo.remove(&review, root, None).await.unwrap();
        assert!(!nested.exists());
        assert!(parent.exists());
    }

    #[tokio::test]
    async fn default_base_is_a_committed_local_branch_and_respects_origin_head() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path();
        command(path, &["init", "--template=", "-b", "trunk"]);
        let read = async || Repo::read(path, path).await.unwrap();
        assert!(read().await.branches.is_empty());
        command(path, &["commit", "--allow-empty", "-m", "initial"]);
        assert!(read().await.base.is_none());
        for name in ["master", "main"] {
            command(path, &["branch", name]);
            assert_eq!(read().await.base.as_deref(), Some(OsStr::new(name)));
        }
        command(path, &["update-ref", "refs/remotes/origin/master", "HEAD"]);
        command(
            path,
            &[
                "symbolic-ref",
                "refs/remotes/origin/HEAD",
                "refs/remotes/origin/master",
            ],
        );
        assert_eq!(read().await.base.as_deref(), Some(OsStr::new("master")));
        command(path, &["update-ref", "refs/remotes/origin/trunk", "HEAD"]);
        command(
            path,
            &[
                "symbolic-ref",
                "refs/remotes/origin/HEAD",
                "refs/remotes/origin/trunk",
            ],
        );
        let repo = read().await;
        assert_eq!(repo.base.as_deref(), Some(OsStr::new("trunk")));
        assert_eq!(
            repo.trees.len(),
            1,
            "branches without a checkout are base choices only"
        );
    }

    #[tokio::test]
    async fn checkout_failure_does_not_retry_extra_branches() {
        let dir = tempfile::tempdir().unwrap();
        let main = dir.path().join("repo");
        let state = dir.path().join("state");
        fs::create_dir_all(&main).unwrap();
        fs::create_dir_all(&state).unwrap();
        command(&main, &["init", "--template=", "-b", "main"]);
        fs::write(main.join(".gitattributes"), "data.txt filter=failer\n").unwrap();
        fs::write(main.join("data.txt"), "hello\n").unwrap();
        command(&main, &["add", "."]);
        command(&main, &["commit", "-m", "initial"]);

        command(&main, &["config", "filter.failer.smudge", "false"]);
        command(&main, &["config", "filter.failer.required", "true"]);
        let repo = Repo::read(&main, &state).await.unwrap();
        let branches_before = repo.branches.clone();
        let candidates =
            std::iter::once("first-try".to_owned()).chain(std::iter::once_with(|| {
                panic!("retried after checkout failure")
            }));
        assert!(
            repo.create_from_candidates(OsStr::new("main"), candidates)
                .await
                .is_err()
        );
        let after = Repo::read(&main, &state).await.unwrap();
        assert_eq!(after.branches, branches_before);
    }
}
