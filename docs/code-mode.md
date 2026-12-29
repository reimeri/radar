# Code-mode contract

Radar sends `exec` and `wait` as top-level Responses tools.
[Persistent mode](responses-websocket.md#persistent-mode) also exposes the local
`clock` namespace. Shell, file editing, [browser](browser.md), web, media, questionnaire
and subagent tools are available on the JavaScript `tools` object.

The [tool catalog](../crates/radar-core/src/code_mode/catalog.rs) supplies
the descriptions and TypeScript signatures in `exec`, the JavaScript
`tools` object and `ALL_TOOLS`. When changing a handler, update its input and
output schemas there. Shell, browser and subagent calls return native
JavaScript values. Use the declared return types directly, without `JSON.parse`.

The main agent's `exec` description includes short discovery hints instead of
individual declarations for [Sound](images.md#sound-generation) and, on Astra,
[Video Understanding](images.md#video-analysis). Read the schemas with
`text(ALL_TOOLS.filter(t => t.name.startsWith("sound__")))` or use the
`video_understanding__` prefix. The tools are already callable; discovery doesn't
contact OpenAI. Subagents receive neither the hints nor the tools.

The shell entry suggests `rg`, `fd`/`fdfind`, `locate`/`plocate`, and `jq` only
when their executables are on the inherited `PATH` in the project directory.
Discovery does not run commands or shell startup files. A login profile or a
custom command environment can therefore change which tools are available.

## Running a cell

`exec` is an OpenAI **custom/freeform** tool using Codex's Lark source grammar.
It accepts raw JavaScript with an optional first-line `@exec` pragma:

```js
// @exec: {"yield_time_ms": 10000, "max_output_tokens": 2000}
const results = await Promise.all([
  tools.exec_command({cmd: "pwd", login: false}),
  tools.exec_command({cmd: "git status --short", login: false})
]);
for (const result of results) text(result.exit_code === 0 ? result.output : result);
```

`wait` is a function tool with `cell_id: string` required and optional
`yield_time_ms: number`, `max_tokens: number`, `terminate: boolean`.
`additionalProperties` is false. Wait/yield defaults are 10,000 ms; output defaults
to 10,000 approximate tokens. Wait consumes only new output and closes a completed
cell. A terminal result is not retrieved twice.

Each execution is an async module in a **fresh embedded QuickJS context**, not
Node and not a persistent JavaScript REPL. No direct filesystem, network or console
APIs are installed. The shell tools are deliberately unrestricted. Supported globals
include `text`, `exit`, `store`/`load`, timers, `ALL_TOOLS`, `notify` and `yield_control`.
`notify` injects an additional custom-tool output into the conversation;
`yield_control` yields the accumulated cell output while execution continues.
Unawaited promises do not keep a completed module alive. `store` values survive
cells/turns in the current app process, not restarts.

## Shell commands

```ts
type CommandResult = {
  chunk_id: string, wall_time_seconds: number,
  exit_code?: number, session_id?: number,
  original_token_count: number, output: string, notice?: string,
  output_file?: string, output_bytes?: number,
  output_reason?: "budget" | "non_utf8" | "spooled", invalid_utf8_offset?: number
}

exec_command({
  cmd: string,
  workdir?: string, shell?: string, login?: boolean, tty?: boolean,
  yield_time_ms?: number, max_output_tokens?: number, timeout_ms?: number
}): Promise<CommandResult>

write_stdin({
  session_id: number, chars?: string,
  yield_time_ms?: number, max_output_tokens?: number
}): Promise<CommandResult>
```

Defaults: project working directory, `$SHELL` (or `/bin/sh`), login shell enabled,
TTY disabled, exec yield 10,000 ms, stdin yield 250 ms. Each result contains
only the newly collected stdout and stderr in `output` (or the full-file notice
described below), without status headers. `chunk_id` identifies this read,
`wall_time_seconds` measures its wait, and `original_token_count` estimates
the original output size at four bytes per token. Polling hints, stop notices
and exit-status errors appear separately in `notice`.

A completed command resolves with `exit_code`, even for nonzero exits.
Signal termination uses 128 plus the signal number. A running command returns
a numeric `session_id` instead; empty `chars` polls it. TTY mode keeps input
open and accepts control characters such as `\u0003`. Non-TTY commands have
closed stdin.
An empty poll on a still-running command suggests doing other work first. If only
the exit result matters, set `yield_time_ms: 300000` on both `write_stdin` and
the enclosing `@exec` cell. The shell wait returns early on exit, not on new
output; use shorter polls for prompts or readiness messages.

## Editing files

Main conversations can call `tools.apply_patch(patch: string)` inside `exec`.
Pass the patch directly, not a JSON wrapper or shell command. Relative paths
resolve against the workspace. The call resolves to `{}` on success and rejects
on failure, so an awaited edit can gate subsequent commands.

```js
await tools.apply_patch(`*** Begin Patch
*** Update File: src/main.rs
@@ fn main() {
-    println!("Hello");
+    println!("Hello, world!");
*** Add File: notes.txt
+First line
*** End Patch`);
text(await tools.exec_command({cmd: "git diff"}));
```

Use one section per file, with multiple `@@` hunks as needed. Optional text
on the `@@` line anchors the search; prefix unchanged context lines with a
space. `*** End of File` matches the final lines. To move a file, put
`*** Move to: new/path` immediately after its update header. To delete one,
use `*** Delete File: path`. Add and move destinations must not exist.

Radar checks the patch and matches all updates before writing. Each new or
updated file is staged beside its destination before replacement. File operations
are not a single transaction: if a write fails, check the reported completed
edits and the workspace before retrying. Stopping a cell does not undo writes.

## Working within runtime limits

These are current [cell](../crates/radar-core/src/code_mode.rs) and
[shell](../crates/radar-core/src/shell.rs) limits, separate from output budgets:

- Each cell has a 256 MiB JS heap and a 1 MiB stack. The conversation's
  serialized `store` holds 16 MiB. For large data, keep paths rather than
  loading the whole file into JavaScript.
- A conversation can have 32 open cells, 64 concurrent nested calls and
  64 running commands. Collect finished cells with `wait` to free cell slots.
  Commands release their slot on exit once output has drained; unread results
  stay available through `write_stdin` with the original session ID.
- A wait of up to 300 seconds limits how long the caller blocks. Separately,
  `exec_command` caps an explicit `timeout_ms` at 24 hours (86,400,000 ms)
  and kills the process group on expiry. Omit it for no command timeout.
- A cell can buffer 64 media items at a time. `yield_control()` signals that
  output is ready but doesn't wait for the caller to collect it. For larger
  batches, finish the cell and emit the next batch in a new cell.

## Output and cancellation

By default, `exec_command` and `write_stdin` return buffered UTF-8 output to
JavaScript (up to 1 MiB per read). Filter it or parse it before calling
`text()`. Set `max_output_tokens` on a shell call to request a smaller result.
The `@exec` pragma or `max_tokens` on `wait` independently limits what the cell
emits inline. Token budgets use four Unicode characters per approximate token,
capped at 100,000 tokens.

- Oversized results, including nonempty results with a zero budget, return
  an absolute path and exact byte count for a complete private file under
  `/tmp`. Shell and cell notices can include a **partial preview** of the
  beginning and end, within the requested budget. A zero budget still returns the
  file reference, without a preview. A later `wait` won't replay that output.
- Check `output_file` before parsing a shell result. If present, `output` is
  the notice, not the command's raw text. `output_bytes` counts all original
  bytes. For `output_reason: "budget"` (inline limit) or `"spooled"` (streamed
  to disk), use a targeted search or a range such as `sed -n '10,30p'` rather
  than printing the entire file again.
- `"non_utf8"` means the file contains the exact raw bytes. The first invalid
  sequence starts at `invalid_utf8_offset` (zero-based). A larger budget cannot
  fix encoding errors. Use a binary-aware reader such as
  `od -Ax -tx1 -j OFFSET -N 64 FILE` or decode the bytes with the correct encoding.
  If a poll ends midway through a UTF-8 character, Radar holds those bytes
  for the next poll until the character completes or the process exits.
- Each file is a snapshot, not a growing log. Radar leaves cleanup to the
  OS. If saving buffered output fails, fix the storage issue and retry
  with the reported session or cell ID rather than rerunning the command.
  If one-shot diagnostics cannot be saved, Radar reports the failure and
  returns the complete data inline (hexadecimal for non-UTF-8 bytes).
- Switching sessions preserves cell and command IDs, unread results and
  `store` values while Radar stays open. These live resources don't
  survive an app restart. When a conversation that used Code Mode resumes
  after restart, Radar tells the model once to recreate helpers and check
  prior command effects before retrying. This also applies to child sessions.

Session Stop cancels cells and process groups without discarding unread output.
Use the original cell or command ID to collect it while Radar remains open. If a
shell read already consumed the output but Stop interrupted delivery to JavaScript,
Radar queues that result as a cell notification for the next turn.
Radar also cancels process groups on exit. A process that leaves its
group can escape cleanup; this is not a sandbox or process supervisor.

### Stopping a single tool

Expand a tool in the transcript and click **Stop** next to **Raw input**. A command
or code cell stays stoppable from its original panel after it yields an ID. Its
exit status updates there without rewriting the result already sent to the model.
Stopping a cell ends its JavaScript and pending nested calls; stopping a command
signals its process group. Neither action stops the conversation.

Stopping a **wait**, a **write_stdin** call, or **wait_subagent** ends that
observation, not the cell, process, or assignment being observed. Poll again to
collect unread output. Input already written, local changes, and remote work or
charges are not undone. Nested tool errors follow normal JavaScript promise
semantics: use `try/catch` or `Promise.allSettled` when other results should
survive a rejection. Escape and the session Stop still operate on the conversation.

## Early execution and recovery

Completed top-level calls start while the model response is still streaming. Radar
waits for the complete output-item event, not just parseable argument text. Calls
execute in response order with at most one `exec`/`wait` invocation active. Missing
earlier output items hold later calls until their ordering is resolved. A yielded
cell releases the invocation slot while its background work continues; nested
`Promise.all` concurrency is unchanged.

Completed response items and tool results are journaled durably until the response
is committed to context. Calls are saved before execution, and results before the
next invocation. Final response reconciliation does not rerun early calls. Images
emitted by an earlier invocation are available to subsequent image-edit requests
even before the model response finishes.

On a dropped WebSocket or a [transient provider failure](responses-websocket.md#transient-provider-failures)
during generation, no more calls from that response start. A running invocation
can finish or yield; its result is saved before reconnecting. Calls
that never started get explicit not-executed results. Radar opens a new socket
and requests a new response from repaired local history (at most three
consecutive recovery attempts, reset by a completed response). It does not
resume partial text or redispatch old calls. Stop still cancels the invocation
and reconnection.
Provider protocol errors, unaccounted-for side effects, and storage failures
are not transport retries. Restart repair never automatically starts work.

## Other built-in tools

See [subagents](subagents.md), [questionnaires](questionnaires.md),
[web access](web-search.md), [image tools](images.md), and
[Sound](images.md#sound-generation) for their schemas,
permissions and lifecycles.

## Reference provenance

The top-level grammar/schema and execution semantics were checked against the
[public OpenAI Codex source](https://github.com/openai/codex) (Apache-2.0):

- `codex-rs/core/src/tools/code_mode/execute_spec.rs`
- `codex-rs/core/src/tools/code_mode/wait_spec.rs`
- `codex-rs/code-mode-protocol/src/description.rs`
- `codex-rs/code-mode-protocol/src/json_schema_types.rs`
- `codex-rs/core/src/tools/spec_plan.rs`
- `codex-rs/core/src/tools/handlers/unified_exec.rs`

The generated exec catalog follows Codex's code-mode-only description assembly,
checked at revision `b1573f102413e96a6481087922bf425231222dee`.

Nested shell results and patch calls were checked against Codex revision
`223c75678f8ea16b2d6ddb52bdfb7aa19f4f8e1d` (`codex-rs/core/src/tools/context.rs`,
`codex-rs/core/tests/suite/code_mode.rs` and `codex-rs/apply-patch`). Radar uses
its own file editor and preserves oversized shell output rather than truncating it.
