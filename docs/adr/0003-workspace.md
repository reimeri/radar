# 3. Separate discovery from user data

Neither a search result nor a clean Git status proves what is on disk. A
file can change between typing, selecting a suggestion and sending a message.
Ignored files, symlinks and paths outside the checkout can be intentional
inputs.

## Suggestions and submissions

Radar resolves explicit [file tags](../file-tags.md) independently of the
index. Checking just the ranked suggestions can miss an exact match.
Watching just the indexed files can miss the first file added to an empty
directory, a replaced directory or an external Git ignore rule change.
Stale suggestions are tolerable; silently attaching different bytes on a
retry is not. Accepted messages therefore keep snapshots. An explicitly
selected [skill](../skills.md) similarly contributes captured user content,
not new developer policy.

[Chat attachments](../images.md#attach-files-to-chat), generated media,
project notes and file previews have different owners. For example, deleting
a session can release unshared tool media, but not a generated file published
to the user's workspace or an image pasted into project notes.

## Git status and worktrees

[Changes](../../crates/radar-app/src/git.rs) uses Git's membership and diff
rules. A staged deletion and its untracked replacement can both contribute
to the totals. Repeated unstaged edits can share the same raw diff IDs, and
attributes or external filters can change the reported line count. Those
are reasons to invalidate or bypass cached counts, not reasons to treat a
failed scan as a clean repository.

In **Panels → Worktrees**, use **⋯ → Remove worktree** on any linked checkout,
including the current one. The primary checkout isn't removable. Move or
remove nested checkouts first. Removal permanently deletes the folder but
keeps branches, chat history and drafts. **Forget worktree** removes a
missing checkout's Git registration, not files on disk.

Radar offers to stop sessions using the checkout before reviewing files.
This includes commands launched with a working directory inside it, not
arbitrary external processes. Stopping never confirms removal. Review the
scrollable list, copy out anything valuable and, for detached commits, choose
whether to save them on a branch. A failed or incomplete scan warns that
changes may be missing. Radar checks the worktree again before removal.

**Before removing a worktree**, back up any edits to files marked
`assume-unchanged` or `skip-worktree`. [Radar](../../crates/radar-app/src/worktrees.rs)
checks `git status` for changes, including untracked and ignored files, but
doesn't check those index flags. Git can report a clean worktree and remove
it **along with those edits**.

A failed checkout can leave real files behind. Radar doesn't adopt an existing
directory or recursively undo a partial checkout. A checkout failure after
branch creation isn't necessarily a name collision.
