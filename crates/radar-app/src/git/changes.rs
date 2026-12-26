use super::{FileVersion, local_command};
use std::{
    collections::BTreeMap,
    ffi::OsStr,
    fs,
    io::{Read, Seek},
    os::unix::ffi::OsStrExt,
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct File {
    pub status: Status,
    pub added: u64,
    pub removed: u64,
    pub gitlink: bool,
    stamp: Option<FileVersion>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    Added,
    Untracked,
    Unreadable,
    Modified,
    Deleted,
    TypeChanged,
    Unmerged,
    Recreated,
}
impl Status {
    pub fn label(self) -> &'static str {
        match self {
            Self::Added => "Added",
            Self::Untracked => "Added (untracked)",
            Self::Unreadable => "Unreadable · line count unknown",
            Self::Modified => "Modified",
            Self::Deleted => "Removed",
            Self::TypeChanged => "Type changed",
            Self::Unmerged => "Unmerged",
            Self::Recreated => "Recreated",
        }
    }
}
#[derive(Debug)]
pub struct Files {
    pub root: PathBuf,
    pub base: String,
    pub entries: BTreeMap<PathBuf, File>,
}
impl Files {
    pub(super) fn new(root: PathBuf, base: String) -> Self {
        Self {
            root,
            base,
            entries: BTreeMap::new(),
        }
    }
    fn insert_tracked(&mut self, path: &Path, status: Status, gitlink: bool) -> Result<(), String> {
        let stamp = FileVersion::at(&self.root.join(path))
            .map_err(|e| format!("Could not inspect {}: {e}", path.display()))?;
        self.entries.insert(
            path.to_owned(),
            File {
                status,
                added: 0,
                removed: 0,
                gitlink,
                stamp,
            },
        );
        Ok(())
    }
    pub(super) fn read_status<'a>(&mut self, mut bytes: &'a [u8]) -> Result<&'a [u8], String> {
        while bytes.starts_with(b":") {
            let (header, rest) = cut(bytes)?;
            let (path, rest) = cut(rest)?;
            bytes = rest;
            let status = match header.last() {
                Some(b'A') => Status::Added,
                Some(b'D') => Status::Deleted,
                Some(b'M') => Status::Modified,
                Some(b'T') => Status::TypeChanged,
                Some(b'U') => Status::Unmerged,
                _ => return Err("Unknown Git file status".into()),
            };
            let path = Path::new(OsStr::from_bytes(path));
            self.insert_tracked(path, status, header.get(8..14) == Some(b"160000"))?;
        }
        Ok(bytes)
    }
    pub(super) fn mark_unmerged(&mut self, bytes: &[u8]) -> Result<(), String> {
        for record in bytes.split(|&b| b == 0).filter(|r| !r.is_empty()) {
            let Some(sep) = record.iter().position(|&b| b == b'\t') else {
                continue;
            };
            let path = Path::new(OsStr::from_bytes(&record[sep + 1..]));
            if let Some(file) = self.entries.get_mut(path) {
                file.status = Status::Unmerged;
            } else {
                self.insert_tracked(path, Status::Unmerged, false)?;
            }
        }
        Ok(())
    }

    pub(super) fn add_untracked(&mut self, path: &Path, count: u64, stamp: Option<FileVersion>) {
        self.entries
            .entry(path.to_owned())
            .and_modify(|f| {
                f.added += count;
                f.status = if stamp.is_some() {
                    Status::Recreated
                } else {
                    Status::Unreadable
                };
                f.gitlink = false;
                f.stamp = stamp;
            })
            .or_insert(File {
                status: if stamp.is_some() {
                    Status::Untracked
                } else {
                    Status::Unreadable
                },
                added: count,
                removed: 0,
                gitlink: false,
                stamp,
            });
    }
    pub(super) fn set_counts(&mut self, path: &Path, a: u64, d: u64) -> Result<(), String> {
        let file = self
            .entries
            .get_mut(path)
            .ok_or("Git numstat path missing from raw diff")?;
        file.added = a;
        file.removed = d;
        Ok(())
    }
}

fn cut(bytes: &[u8]) -> Result<(&[u8], &[u8]), String> {
    let n = bytes
        .iter()
        .position(|b| *b == 0)
        .ok_or("Incomplete Git status record")?;
    Ok((&bytes[..n], &bytes[n + 1..]))
}

#[derive(Debug)]
pub enum Patch {
    Rows(Vec<Line>),
    Notice(String),
    Saved { path: PathBuf, bytes: u64 },
}

#[derive(Debug)]
pub enum Line {
    Code {
        old: Option<usize>,
        new: Option<usize>,
        text: String,
        highlight: Option<std::ops::Range<usize>>,
    },
    Gap(usize),
    Note(String),
}

pub async fn patch(root: &Path, base: &str, path: &Path, file: &File) -> anyhow::Result<Patch> {
    if file.status == Status::Unreadable {
        return Ok(Patch::Notice(
            "Permission denied. Restore read access to view the complete diff.".into(),
        ));
    }
    let spool = tempfile::Builder::new()
        .prefix("radar-diff-")
        .suffix(".patch")
        .tempfile_in("/tmp")?;
    let parts: &[bool] = match file.status {
        Status::Untracked => &[true],
        Status::Recreated => &[false, true],
        _ => &[false],
    };
    for &untracked in parts {
        let mut cmd = local_command(root);
        cmd.args([
            "--literal-pathspecs",
            "-c",
            "diff.suppressBlankEmpty=false",
            "diff",
            "--no-ext-diff",
            "--no-textconv",
            "--no-color",
            "--no-renames",
            "--submodule=short",
            "--unified=3",
            "--output-indicator-old=-",
            "--output-indicator-new=+",
            "--output-indicator-context= ",
        ]);
        if untracked {
            let full = root.join(path);
            let meta = fs::symlink_metadata(&full)?;
            let input = if meta.is_file() {
                fs::File::open(&full)?
            } else if meta.is_symlink() {
                use std::io::Write;
                let target = fs::read_link(&full)?;
                let mut link = tempfile::tempfile()?;
                link.write_all(target.as_os_str().as_bytes())
                    .and_then(|()| link.rewind())?;
                link
            } else {
                return Ok(Patch::Notice("Not a regular file; no text diff.".into()));
            };
            cmd.args(["--no-index", "--", "/dev/null", "-"])
                .stdin(input);
        } else {
            match file.status {
                Status::Deleted | Status::Recreated => {
                    cmd.arg("--diff-filter=D").arg(base);
                }
                Status::Added => {
                    cmd.arg("--diff-filter=A").arg(base);
                }
                Status::Unmerged => {
                    cmd.arg("--cc");
                }
                _ => {
                    cmd.arg(base);
                }
            }
            cmd.arg("--").arg(path);
        }
        let child = cmd
            .stdout(spool.as_file().try_clone()?)
            .stderr(Stdio::piped())
            .spawn()?;
        let out = tokio::time::timeout(Duration::from_secs(30), child.wait_with_output())
            .await
            .map_err(|_| anyhow::anyhow!("Diff timed out"))??;
        if !(out.status.success()
            || (untracked && out.status.code() == Some(1) && out.stderr.is_empty()))
        {
            anyhow::bail!(
                "Could not load diff: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            );
        }
    }
    tokio::task::spawn_blocking(move || -> anyhow::Result<Patch> {
        let mut spool = spool;
        let bytes = spool.as_file().metadata()?.len();
        if bytes > 1024 * 1024 {
            let (_, path) = spool.keep()?;
            return Ok(Patch::Saved { path, bytes });
        }
        spool.rewind()?;
        let mut data = Vec::with_capacity(bytes as usize);
        spool.read_to_end(&mut data)?;
        match std::str::from_utf8(&data) {
            Ok(diff) if !diff.lines().any(|line| line.len() > 16 * 1024) => parse(diff),
            _ => {
                let (_, path) = spool.keep()?;
                Ok(Patch::Saved { path, bytes })
            }
        }
    })
    .await?
}

fn parse(diff: &str) -> anyhow::Result<Patch> {
    enum Hunk {
        Unified {
            old: usize,
            new: usize,
        },
        Combined {
            parents: usize,
            old: usize,
            new: usize,
        },
    }
    let start = |s: &str| -> anyhow::Result<usize> {
        Ok(s.split([',', ' ']).next().expect("range").parse()?)
    };
    let mut rows = Vec::new();
    let mut at: Option<Hunk> = None;
    let mut meta = Vec::new();
    for line in diff.split_terminator('\n') {
        if line.starts_with("diff --git ")
            || line.starts_with("diff --cc ")
            || line.starts_with("diff --combined ")
        {
            at = None;
            continue;
        }
        if let Some(header) = line.strip_prefix("@@ -") {
            let (old, new) = header
                .split_once(" +")
                .ok_or_else(|| anyhow::anyhow!("Invalid Git hunk"))?;
            let old = start(old)?;
            let new = start(new)?;
            if let Some(Hunk::Unified { old: prev, .. }) = at
                && old > prev
            {
                rows.push(Line::Gap(old - prev));
            }
            at = Some(Hunk::Unified { old, new });
        } else if line.starts_with("@@@") {
            let markers = line.bytes().take_while(|&b| b == b'@').count();
            let parents = markers.saturating_sub(1);
            let close = format!(" {}", "@".repeat(markers));
            let (ranges, _) = line[markers..]
                .split_once(&close)
                .ok_or_else(|| anyhow::anyhow!("Invalid combined Git hunk"))?;
            let old = ranges
                .trim_start()
                .strip_prefix('-')
                .ok_or_else(|| anyhow::anyhow!("Invalid combined Git hunk"))?;
            let old = start(old)?;
            let (_, after_plus) = ranges
                .rsplit_once(" +")
                .ok_or_else(|| anyhow::anyhow!("Invalid combined Git hunk"))?;
            let new = start(after_plus)?;
            if let Some(Hunk::Combined { new: prev, .. }) = at
                && new > prev
            {
                rows.push(Line::Gap(new - prev));
            }
            at = Some(Hunk::Combined { parents, old, new });
        } else if let Some(hunk) = &mut at {
            match hunk {
                Hunk::Unified { old, new } => {
                    let (a, b) = match line.as_bytes().first() {
                        Some(b'-') => (true, false),
                        Some(b'+') => (false, true),
                        Some(b' ') => (true, true),
                        Some(b'\\') => {
                            rows.push(Line::Note(line.trim_start_matches("\\ ").into()));
                            continue;
                        }
                        _ => anyhow::bail!("Invalid line in Git hunk"),
                    };
                    rows.push(Line::Code {
                        old: a.then_some(*old),
                        new: b.then_some(*new),
                        text: line[1..].into(),
                        highlight: None,
                    });
                    *old += usize::from(a);
                    *new += usize::from(b);
                }
                Hunk::Combined { parents, old, new } => {
                    if line.starts_with('\\') {
                        rows.push(Line::Note(line.trim_start_matches("\\ ").into()));
                        continue;
                    }
                    let prefix = line
                        .as_bytes()
                        .get(..*parents)
                        .ok_or_else(|| anyhow::anyhow!("Invalid line in combined Git hunk"))?;
                    let has_plus = prefix.contains(&b'+');
                    let has_minus = prefix.contains(&b'-');
                    let from_first_parent = matches!(prefix.first(), Some(b' ' | b'-'));
                    let (old_num, new_num) = if has_plus && !has_minus {
                        (None, Some(*new))
                    } else if has_minus && !has_plus {
                        (from_first_parent.then_some(*old), None)
                    } else {
                        (from_first_parent.then_some(*old), Some(*new))
                    };
                    if from_first_parent {
                        *old += 1;
                    }
                    if new_num.is_some() {
                        *new += 1;
                    }
                    rows.push(Line::Code {
                        old: old_num,
                        new: new_num,
                        text: line[*parents..].into(),
                        highlight: None,
                    });
                }
            }
        } else if line.starts_with("old mode ") || line.starts_with("new mode ") {
            rows.push(Line::Note(line.into()));
        } else if line.starts_with("Binary files ") {
            rows.push(Line::Note("Binary file; no text diff.".into()))
        } else if line.contains(" mode ") {
            meta.push(line.to_owned())
        }
    }
    let mut i = 0;
    while i < rows.len() {
        let rem_start = i;
        while i < rows.len()
            && matches!(
                rows[i],
                Line::Code {
                    old: Some(_),
                    new: None,
                    ..
                }
            )
        {
            i += 1;
        }
        let rem_end = i;
        let add_start = i;
        while i < rows.len()
            && matches!(
                rows[i],
                Line::Code {
                    old: None,
                    new: Some(_),
                    ..
                }
            )
        {
            i += 1;
        }
        let pairs = (rem_end - rem_start).min(i - add_start);
        for k in 0..pairs {
            let (before, after) = rows.split_at_mut(add_start + k);
            if let (
                Line::Code {
                    text: a,
                    highlight: ah,
                    ..
                },
                Line::Code {
                    text: b,
                    highlight: bh,
                    ..
                },
            ) = (&mut before[rem_start + k], &mut after[0])
            {
                let prefix = a
                    .chars()
                    .zip(b.chars())
                    .take_while(|(x, y)| x == y)
                    .map(|(x, _)| x.len_utf8())
                    .sum::<usize>();
                let suffix = a[prefix..]
                    .chars()
                    .rev()
                    .zip(b[prefix..].chars().rev())
                    .take_while(|(x, y)| x == y)
                    .map(|(x, _)| x.len_utf8())
                    .sum::<usize>();
                if !a[..prefix].trim().is_empty() || !a[a.len() - suffix..].trim().is_empty() {
                    *ah = Some(prefix..a.len() - suffix);
                    *bh = Some(prefix..b.len() - suffix);
                }
            }
        }
        if rem_end == rem_start && i == add_start {
            i += 1;
        }
    }
    if rows.is_empty() {
        Ok(Patch::Notice(if meta.is_empty() {
            "No text changes.".into()
        } else {
            meta.join("\n")
        }))
    } else {
        Ok(Patch::Rows(rows))
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::{command as git, git_output};
    use super::*;

    #[test]
    fn leading_edit_highlights_the_changed_prefix_not_the_common_suffix() {
        fn edits(rows: &[Line]) -> Vec<&str> {
            rows.iter()
                .filter_map(|r| match r {
                    Line::Code {
                        text,
                        highlight: Some(h),
                        ..
                    } => Some(&text[h.clone()]),
                    _ => None,
                })
                .collect()
        }

        let Patch::Rows(rows) = parse("@@ -1 +1 @@\n-旧 tail\n+new tail\n").unwrap() else {
            panic!("rows")
        };
        assert_eq!(edits(&rows), ["旧", "new"]);

        let Patch::Rows(multi) =
            parse("@@ -1,2 +1,2 @@\n-alpha one\n-beta two\n+alpha ONE\n+beta TWO\n").unwrap()
        else {
            panic!("multi rows")
        };
        assert_eq!(edits(&multi), ["one", "two", "ONE", "TWO"]);

        let combined = "diff --cc conflict.txt\nindex 1111111,2222222..0000000\n--- a/conflict.txt\n+++ b/conflict.txt\n@@@ -10,2 -1,2 +20,5 @@@ int a + b\n  shared\n++<<<<<<< HEAD\n +ours\n++=======\n+ theirs\n++>>>>>>> branch\n";
        let Patch::Rows(conflict_rows) = parse(combined).unwrap() else {
            panic!("combined conflict diff must produce rows, not Notice")
        };
        assert!(conflict_rows.iter().any(|r| matches!(
            r,
            Line::Code {
                old: Some(10),
                new: Some(20),
                text,
                ..
            } if text == "shared"
        )));
        assert!(conflict_rows.iter().any(|r| matches!(
            r,
            Line::Code {
                old: None,
                new: Some(22),
                text,
                ..
            } if text == "ours"
        )));
        assert!(conflict_rows.iter().any(|r| matches!(
            r,
            Line::Code {
                old: None,
                new: Some(24),
                text,
                ..
            } if text == "theirs"
        )));
    }

    #[tokio::test]
    async fn literal_paths_staged_and_unstaged_edits_share_one_numbered_diff() {
        let repo = tempfile::tempdir().unwrap();
        let root = repo.path();
        git(root, &["init", "--template=", "--initial-branch=main"]);
        let path = Path::new("src/[x].txt");
        fs::create_dir(root.join("src")).unwrap();
        let original = (1..=20).map(|n| format!("line {n}\n")).collect::<String>();
        fs::write(root.join(path), &original).unwrap();
        fs::write(root.join("src/x.txt"), "different\n").unwrap();
        git(root, &["add", "src"]);
        git(root, &["commit", "-qm", "base"]);
        let staged = original.replace("line 2\n", "line two\nextra\n");
        fs::write(root.join(path), &staged).unwrap();
        git(root, &["add", "src"]);
        fs::write(root.join(path), staged.replace("line 19\n", "")).unwrap();
        fs::write(root.join("src/x.txt"), "not part of literal patch\n").unwrap();
        fs::write(root.join("src/binary"), [0, 1]).unwrap();
        let (info, files) = super::super::capture(root.join("src"), Default::default(), true).await;
        let files = files.unwrap();
        assert!(matches!(
            info,
            Some(super::super::Info::Changes {
                branch,
                added: 3,
                removed: 3,
                unreadable: 0,
            }) if branch == "main"
        ));
        let file = &files.entries[path];
        assert_eq!(
            (file.status, file.added, file.removed),
            (Status::Modified, 2, 2)
        );
        let Patch::Rows(rows) = patch(&files.root, &files.base, path, file).await.unwrap() else {
            panic!("expected text patch")
        };
        assert!(rows.iter().any(|r| matches!(r, Line::Gap(10))));
        assert!(
            rows.iter()
                .any(|r| matches!(r,Line::Code{old:None,new:Some(3),text,..} if text=="extra"))
        );
        assert!(
            rows.iter()
                .any(|r| matches!(r,Line::Code{old:Some(19),new:None,text,..} if text=="line 19"))
        );
        assert!(
            !rows
                .iter()
                .any(|r| matches!(r,Line::Code{text,..} if text.contains("literal patch")))
        );
        let path = Path::new("src/binary");
        let Patch::Rows(rows) = patch(root, &files.base, path, &files.entries[path])
            .await
            .unwrap()
        else {
            panic!("expected binary patch notes")
        };
        assert!(!rows.is_empty());
        assert!(rows.iter().all(|row| matches!(row, Line::Note(_))));
    }

    #[tokio::test]
    async fn recreated_file_keeps_deleted_and_untracked_content() {
        let repo = tempfile::tempdir().unwrap();
        let root = repo.path();
        git(root, &["init", "--template="]);
        let p = Path::new("same");
        fs::write(root.join(p), "before\n").unwrap();
        git(root, &["add", "."]);
        git(root, &["commit", "-qm", "base"]);
        git(root, &["rm", "--cached", "same"]);
        fs::write(root.join(p), "after\nagain\n").unwrap();
        let (_, files) = super::super::capture(root.into(), Default::default(), true).await;
        let files = files.unwrap();
        let entry = &files.entries[p];
        assert_eq!(
            (entry.status, entry.added, entry.removed),
            (Status::Recreated, 2, 1)
        );
        let Patch::Rows(rows) = patch(root, &files.base, p, entry).await.unwrap() else {
            panic!("expected both patches")
        };
        assert!(
            rows.iter()
                .any(|r| matches!(r,Line::Code{new:None,text,..} if text=="before"))
        );
        assert!(
            rows.iter()
                .any(|r| matches!(r,Line::Code{old:None,text,..} if text=="again"))
        );
    }

    #[tokio::test]
    async fn conflicted_checkout_renders_combined_diff_through_patch() {
        let repo = tempfile::tempdir().unwrap();
        let root = repo.path();
        git(root, &["init", "--template=", "--initial-branch=main"]);
        let p = Path::new("conflict.txt");
        fs::write(root.join(p), "header\nbase\nfooter\n").unwrap();
        git(root, &["add", "."]);
        git(root, &["commit", "-qm", "base"]);
        git(root, &["checkout", "-qb", "side"]);
        fs::write(root.join(p), "header\nside\nfooter\n").unwrap();
        git(root, &["commit", "-qam", "side"]);
        git(root, &["checkout", "-q", "main"]);
        fs::write(root.join(p), "header\nmain\nfooter\n").unwrap();
        git(root, &["commit", "-qam", "main"]);
        let merge = git_output(root, &["merge", "side"]);
        assert_eq!(merge.status.code(), Some(1), "{merge:?}");

        let (_, files) = super::super::capture(root.into(), Default::default(), true).await;
        let files = files.unwrap();
        let entry = &files.entries[p];
        assert_eq!(entry.status, Status::Unmerged);
        let Patch::Rows(rows) = patch(root, &files.base, p, entry).await.unwrap() else {
            panic!("expected combined conflict rows")
        };
        assert!(rows.iter().any(|r| matches!(
            r,
            Line::Code {
                old: Some(1),
                new: Some(1),
                text,
                ..
            } if text == "header"
        )));
        assert!(
            rows.iter()
                .any(|r| matches!(r, Line::Code { old: None, text, .. } if text == "main"))
        );
        assert!(
            rows.iter()
                .any(|r| matches!(r, Line::Code { old: None, text, .. } if text == "side"))
        );
        assert!(rows.iter().any(|r| matches!(
            r,
            Line::Code {
                old: Some(3),
                new: Some(7),
                text,
                ..
            } if text == "footer"
        )));
    }
}
