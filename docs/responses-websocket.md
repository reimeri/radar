# Responses transport

Radar sends Responses requests over TLS WebSockets to
`wss://chatgpt.com/backend-api/codex/responses` with `store: false`. There is no
HTTP POST/SSE fallback. If the upgrade is blocked, check the connection and
proxy. OAuth and web search use separate endpoints.

Opening a draft or an idle conversation starts a background WebSocket
handshake if there is no parked connection and the login is current. Only
the selected chat can have a speculative connection. Unless the first
regular request has already claimed it, Radar sends a
[`generate: false` warmup](https://developers.openai.com/api/docs/guides/websocket-mode)
with the model settings, tools and an empty `input`. No developer or project
instructions, conversation history, attachments or draft text are uploaded.

The first regular request can reuse the warmup response ID and routing token,
but still sends the developer message and full input. A failed or timed-out
warmup, changed credentials or incompatible settings or tools cause a normal
request on a fresh socket. Idle sockets expire after five minutes.

Each active conversation has its own socket with one request in flight.
After a validated completion, the client keeps the response ID, logical input,
output and request properties in memory. If the next input extends that input
**and output**, and the properties still match, the next `response.create`
includes `previous_response_id` and only the new items. Full requests start
with Radar’s developer message; continuations of generated responses inherit
it rather than resending it. Tools and settings still travel with each request.
Radar chooses the suffix before reading
and encoding media, so unchanged images are not uploaded again.

For sticky routing, Radar takes the first `x-codex-turn-state` value from
`response.metadata` headers and echoes it in `client_metadata` on subsequent
agent requests in the same turn, including tool results and retries. The
token lives only in memory. A new turn starts without it, even on the same
socket, and a change of account clears it. Titles and compaction do not
participate in the agent's routing state.

At turn start Radar reads `AGENTS.md` directly from the selected project directory.
It sends the file as user-role project guidance, separate from Radar’s own
instructions. If the file changes, Radar appends the new guidance; if removed or
emptied, it appends a removal notice. Unchanged guidance is not appended again.
After compaction, only the latest guidance item is carried forward explicitly.
Compaction keeps user messages from the active task, including their attachments
and steering, until a final reply. A tool call alone doesn't finish the task.
Already processed messages precede the summary; unanswered submissions follow it
in order. Radar also keeps the most recent completed instructions before the
summary (up to eight messages and 16 KiB of text, without old attachments).
If the server still rejects the compacted request for length, Radar can retry
with saved file paths instead of inline files and media from before the summary.
New submissions and the original transcript are unchanged.

A changed prefix, compaction, socket loss, cancellation, restart or account
change invalidates continuation. The next request sends full current input.
An explicit stale-ID rejection before output permits one full-input retry. Likewise, if a reused
connection is already dead or hits its lifetime limit before output, Radar opens a fresh
socket and sends the full input once, without spending a turn recovery attempt.
Titles, predictions and compaction use separate full-input requests and cannot advance the
agent's chain. For a drop *during* generation see
[tool execution and recovery](code-mode.md#early-execution-and-recovery);
the provider does not simply resend a request that may have caused side effects.

## Context limits

**Settings → Models** sets each model's context limit (8,000–2,000,000 tokens).
Clear a field and save to use its [catalog default](../crates/radar-core/src/models.rs).
Defaults follow the [Codex catalog](https://github.com/openai/codex/blob/df2b8094829c2417ceefeff4a79f193d9be1d5d0/codex-rs/models-manager/models.json):
500,000 for Sol and Terra, 272,000 for Astra and Luna. Subagents use their own
selected model's limit. These settings control Radar, not the server's capacity.

The footer and automatic compaction use the last completed response's reported
input plus output tokens. Cached input is already included. Radar doesn't estimate
new messages, tool results or media. It checks before the next request and compacts
at or above the shared percentage in **Settings → General** (90% by default).
Compaction resets the reading until the next response, without clearing session totals.

Manual and automatic compaction both send the full provider history with a
`compaction_trigger`. Only a server context-limit error triggers a shorter
request: Radar keeps the newest 90%, 80%, and so on by **input item count**, not
estimated tokens. Cuts keep tool calls with their results and never send empty
history. If even the smallest usable suffix fails, the original context stays in
place. Successful compaction replaces only provider context; the transcript stays
on disk, and its compaction notice records whether older items were omitted.

Local WebSocket fixtures cover these paths. To check live payload savings with
an authorized subscription, compare frame sizes for an image prompt, its tool
result and a later user message without logging content. Only the first frame
should upload the original image; a new image must still be uploaded when added.

## Transient provider failures

Before any generated output, Radar retries transient failures on a fresh
socket. Connection errors, upgrade timeouts, HTTP 429 and 5xx responses,
server errors and overloads share a budget of five retries. Delays double
from one second unless a numeric `Retry-After` specifies a delay in seconds,
capped at 30 seconds. Radar skips HTTP retries for `insufficient_quota`,
`invalid_request_error` and `audio_too_large`.

Radar recognizes `server_error`, `internal_server_error`,
`server_overloaded`, `server_is_overloaded` and
`overloaded`. With no code, it also recognizes ChatGPT's standard overload and
retryable processing-error messages.
An incomplete response alone is not a reason to retry.

Once generation begins, even a reasoning summary counts as output. A transient
failure then follows [stream recovery](code-mode.md#early-execution-and-recovery)
instead of replaying the request. Stop cancels either kind of retry.

## Provider error diagnostics

When a turn or compaction ends with a structured provider error code, Radar
stores the code with the failure in the transcript. Chat and copy show
only the message. The code isn't sent back to the model.

## Reasoning drop notices

If OpenAI reports removing reasoning items from a normal request, Radar adds a
warning to that chat when the response completes. **Details** shows the reported
item IDs and reasons. Nothing is deleted from the transcript, and the notice
does not interrupt the turn or go back to the model. Routine `turn_boundary`
removals are not shown.

Replaying a context after reconnecting or reopening a session won't repeat a
notice for the same item IDs. For items without IDs, Radar reports increases in
the count for each reason. Compaction and account changes start a new context;
forks inherit what was already reported at their branch point.

## Reasoning effort

The first turn sets the request-level effort for the model. Changing effort on a
later turn appends a `configuration_update` before the next user message; it
does not change the request-level effort or force a fresh WebSocket. A full
replay sends the updates in their original positions. Compaction carries the
latest update into the new window. Switching models starts a new baseline so
model-specific efforts (such as Luna's None) do not leak into the next model.

Check effort changes, WebSocket continuation, replay and compaction with
`nix develop --command cargo test --locked -p radar-core effort_changes_chain`.
This uses local fixtures, not a live subscription.

The [reasoning guide](https://developers.openai.com/api/docs/guides/reasoning#change-reasoning-mid-conversation)
specifies that the response echoes the request-level effort, not the effective
effort. The fixture checks the request sequence, not live model acceptance or speed.

## Next-message predictions

After a chat finishes, Radar can suggest a follow-up in the empty composer.
Press **Tab** to insert it as an editable draft, or **Esc** to dismiss it.
Radar never sends a suggestion automatically. Suggestions stay in memory
across chat switches, not across restarts.

This uses an extra model request for each completed chat, including background
chats, and may count toward usage limits. Turn it off under **Settings →
General → Predict next message** to cancel pending requests and clear suggestions.

Radar replays the conversation on a separate socket with the same model, tools,
instructions and prompt cache key. It appends a lower effort update where
supported and asks for a JSON suggestion or null. It never runs tools from
this response or adds the prediction exchange to the conversation.

## Persistent mode

Astra’s **Persistent** selection is saved as `persistent`. Radar follows the
[Codex inference mapping](https://github.com/openai/codex/blob/main/codex-rs/protocol/src/openai_models/reasoning_effort.rs):
the corresponding wire effort is `disabled`, whether in the initial request or
an ordered `configuration_update`. Switching modes changes the available tools
and instructions, so Radar sends a full request with the updated history.
Radar does not request the [public API beta](https://developers.openai.com/api/docs/guides/persistent-reasoning)
or its hosted clock.

Like [Codex](https://github.com/openai/codex/blob/main/codex-rs/core/src/session/time_reminder.rs),
Radar provides UTC reminders and a local clock. The `clock` namespace exposes
`curr_time()` and `sleep({duration_ms})`. New input (including steering and child
results) interrupts sleep. You can also stop the sleep tool or the whole turn.

A new user turn or child assignment gets a 24-hour budget. Steering, automatic
child wakeups, reconnects and compaction do not extend it. After compaction
Radar sends the current time and the same cutoff again. This is a limit on
starting new steps, not a timer that kills running commands. When the budget
expires, send a message to continue from saved progress. Closing Radar stops
the work; it does not run remotely in the background.

Run `nix develop --command cargo test --locked -p radar-core persistent` for
local checks. For an authorized live check, select Astra → Persistent, ask it
to read the clock and wait, then send another message while it sleeps. Check
that it responds to the new input and that switching back to a fixed effort
works in the same conversation.
