# Workspace file tags

Type `@` at the start of text or after whitespace in the composer to search
the current workspace. Use Up/Down and Tab/Enter, or click a suggestion.
Escape closes the picker. You can choose an early match while the search
is still running. Selecting a shortened label inserts the full tag.

If the search finishes with no matches, Enter sends the message.
Shift+Enter inserts a newline.

Tags are ordinary editable text, not rich-text chips. They persist with drafts,
copy/paste normally, and can be edited in their middle. Clicking inside a tag or
backspacing over the space after it keeps the picker closed if the full path matches
an indexed file. Shortening the filename to a partial match shows suggestions again. Examples:

```text
Compare @src/main.rs with @"docs/design notes.md"
A literal \@not-a-tag and an email@example.com are not attachments.
```

End a tag with whitespace or the end of the message. In `@src/main.rs,` the
comma is part of the filename; in `@"design notes.md".` the period makes the
quoted tag invalid.

Quoted names support `\"`, `\\`, `\n`, `\r`, `\t`, and `\xHH`. Unicode can be entered
directly. Byte escapes preserve non-UTF-8 Unix filenames without replacing bytes.
Autocomplete writes the appropriate representation. A standalone `@` is not an
attachment. Malformed quoted tags stay plain text: they do not attach a prefix or
interpret embedded `@` characters as separate tags.

## What gets attached

**Tags capture file contents at send time, not when selected and not when replayed.**
A fork draft is the exception: original file tags reuse their captured snapshots; new tags capture from the workspace.
This applies to first messages, ordinary messages and steering. The authored text
is unchanged in the transcript; a small manifest records each captured file's name
and exact byte size, with thumbnails for supported images. A tag that does not resolve
to a readable regular file (for example, `@missing` or a Git diff’s `@@`) stays plain
text without blocking the message or its other attachments.

- Explicit tags resolve directly, independently of autocomplete. You can type an
  ignored file’s path (e.g. `@target/build.log`), follow symlinks, or use absolute
  or parent-relative paths. Relative paths start at the workspace root.
- Repeated references to the same file version attach once, in first-mention order.
  A fork can include both saved and newer bytes when the original file has changed.
- Radar inlines at most **64 KiB per text file**
  and **256 KiB of file text per message**. These are inline budgets, not read limits.
- Larger files, non-UTF-8 data, and binary files remain complete. Private `/tmp`
  snapshots are identified to the model by absolute path and exact byte size.
  Accepted attachments also retain durable copies under the `radar` store's
  `media/<session>/files/` directory, shared with forks until the last owner is deleted;
  OS temporary-file cleanup does not destroy replay data.
  Radar recreates missing temporary copies from those durable bytes when
  preparing the model request. If both copies are missing, the model receives
  a request to ask you to reattach the file. Radar does not substitute the
  current workspace contents.
- PNG/JPEG/WebP/GIF data uses the [image attachment limits](images.md#attach-files-to-chat).
  If decoding fails, Radar attaches the complete original as a file instead.
  Image-generation billing is not involved.
- With Astra, [supported recordings](images.md#native-audio) are sent as native audio
  from the captured snapshot. Other models receive file references, as for other binary files.
- File size/mtime/ctime are checked across capture. Once a file is opened for
  attachment, a concurrent modification or failure to read or preserve its bytes
  still blocks acceptance and keeps the draft.

Retrying an accepted submission uses the captured bytes even if the original
has since changed or disappeared. Automatic titles use the message you wrote,
not the attached file contents.

## Which files appear in the picker?

Radar searches the active workspace, including when you type a directory
prefix. Exact filenames and prefixes appear before substring matches.
Search ignores ASCII case but preserves the original filename.

- In a Git workspace, suggestions include tracked files and non-ignored
  untracked files. Outside Git or without Git installed, Radar includes
  hidden files and respects `.gitignore`, `.ignore` and `.rgignore`.
- Discovery skips `.git`, `.radar` and Radar's own filename cache. It
  doesn't descend through directory symlinks. You can still type an
  [explicit tag](#what-gets-attached) for a file the picker doesn't list.
- Sessions in the same workspace share suggestions. On return, cached
  filenames may appear while Radar refreshes them. The cache under
  `$XDG_CACHE_HOME/radar/files` (normally `~/.cache/radar/files`) contains
  paths, not file contents. A missing or invalid cache can be rebuilt.

If a newly created file is missing, choose **Refresh**. When directory
watches are unavailable, automatic updates can take longer. If discovery
fails, Radar keeps the last successful index and retries. If the workspace
is too large to index, ignore generated trees or open a smaller directory;
Radar won't silently replace the index with a partial one.

## Verification

Run the current discovery and completion tests from the repository root:

```sh
nix develop --command cargo test --locked -p radar-core file_index::tests
nix develop --command just test file_completion::tests
```
