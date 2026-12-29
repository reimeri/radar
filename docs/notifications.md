# Desktop notifications

Radar sends native Linux desktop notifications for **main conversations**:

- **Answer needed** when a questionnaire reaches the front of its queue.
  Answering or dismissing it withdraws its alert; stopping the turn leaves it pending.
  A questionnaire with multiple questions produces one notification, not one per field.
- **Agent finished** when the main turn finishes successfully, with no pending
  questionnaire or running subagent assignments. Intermediate tool yields and
  automatic parent wake-ups are not completions.
- **Agent needs attention — an error occurred** for a terminal agent failure or
  failure to save the final session state.

Subagents never notify directly. User-requested Stop, recoverable tool failures,
code-mode `notify()` output, historical transcript loading and startup recovery
are not desktop-notification events. Completion describes the main agent turn;
independently launched background commands are not a separate notification source.

Notifications are suppressed **only when Radar has keyboard focus and that exact
conversation is selected**. Other conversations notify even while Radar is focused;
all conversations can notify while it is unfocused. Suppressed events are not
replayed when focus changes. Viewing a child is not viewing its parent.

The summary contains the session title; the body contains only the generic reason
above. No question, response, tool output, filesystem path or error detail is
copied into the notification body. Desktop Do Not Disturb, expiration, history and
sound policy remain under the notification server's control. Radar adds no settings,
notification history or notification controls to its GUI.

Clicking a notification selects its conversation, preserving drafts through the
normal serialized navigation path. When the server sends an
[`ActivationToken`](https://specifications.freedesktop.org/notification/latest/protocol.html)
before the matching `ActionInvoked` signal, Radar submits it to the compositor for its existing Wayland
surface. **The compositor decides whether to raise or focus the window.** If
there is no token or `xdg_activation_v1` is unavailable, Radar requests
informational attention instead. It does not force focus or open another window.
Clicks on superseded alerts, resolved questions or deleted sessions are ignored.
Desktops without notification action support still display the notification.

## Lifecycle and delivery

Radar uses `org.freedesktop.Notifications` on the session bus. Each
conversation has at most one current notification. A new reason replaces
the previous one. Stopping or resuming a turn clears completion and error
alerts, not a pending question. Where supported, Radar withdraws cleared
alerts and those for resolved questions, deleted sessions and conversations
brought into focus.

If delivery fails, Radar reports the problem and retries still-actionable
events without stopping the agent. Check the desktop notification service
and session bus; there's no need to restart Radar. Dismissed, expired or
successfully delivered notifications aren't replayed on reconnection.
Radar doesn't replay desktop alerts on restart. Sidebar attention is separate.

### Native window activation

Upstream winit 0.30.13 can consume startup tokens when creating a window, but
not after creation. Three checksum-pinned native-layer patches bridge the gap:
[iced runtime](../patches/iced-runtime/notification-activation.patch) carries
the token and window ID in a task; [iced-winit](../patches/iced-winit/notification-activation.patch)
resolves that ID to a live window; [winit](../patches/winit/notification-activation.patch)
uses its already-bound `xdg_activation_v1` and `wl_surface`. Closing the window
before dispatch cancels the request. No raw handle, second Wayland connection or
process-wide startup environment variable is needed.

## Sidebar status and unchecked completion

The sidebar lists **Needs attention** (pending questions and errors) first, then
**Working**, then **Sessions** (including unchecked completions). Enable
**Hide working sessions** in General settings to
move Working into a collapsible section above Deferred and Settled. Search expands
matching sections without changing their normal expansion state.

The wave on a working session also covers work by its children. A pending
question turns it yellow. Otherwise, when work stops, unacknowledged
errors or interruptions turn it red. See [acknowledging errors](chat-activity.md#session-attention).

Successful main-turn completion replaces the row's age label with a blue circle
until that conversation is viewed. The selected conversation's flag clears and
is saved when the window gains keyboard focus, or immediately on completion if
the window is already focused. Opening a conversation also clears and saves its
flag regardless of keyboard focus. Background conversations retain their dots;
opening or focusing a child does not check its parent. New work also clears it.
Stop, errors, pending questions and turns waiting on children do not create
completion circles.

Radar saves this indicator with the session, independently of desktop
delivery, dismissal and Do Not Disturb. It can survive a restart, but a
crash before the next save can lose the latest change.

## Verification

Run inside `nix develop`:

```sh
cargo test --locked -p radar-core agent::notifications
cargo test --locked -p radar-core agent::subagents
just test notifications
```

The protocol test starts its own private `dbus-daemon` and fake notification
server. It checks payload privacy, desktop identity, replacement IDs, action
routing with interleaved tokens, late signals for replaced or dismissed IDs,
withdrawal and dismissal deduplication without touching the real desktop
bus or user data. Nix provides `dbus-daemon` for development and package tests;
it is **not** an installed runtime dependency or an app-launched service.

To check desktop integration, use isolated state. Finish a turn outside the
focused session, focus another application, then click **Open conversation**:
Radar should select the right session without losing its draft and, where the
compositor permits activation, bring its existing window forward. To distinguish
activation from an attention request, run the isolated instance with
`WAYLAND_DEBUG=client` and look for `xdg_activation_v1.activate` carrying the
server's token for its existing surface. An `activate` request alone is not
proof: winit's attention fallback requests its own token. Treat traces as
private. Repeat with DND enabled to check desktop policy. The private-bus test
does not verify compositor behavior or window raising.
