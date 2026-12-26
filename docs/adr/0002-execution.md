# 2. Recover without repeating effects

A model response can fail after a command has changed the working tree.
Even a successful tool call can return while its JS cell or shell process
is still running. Neither retrying the whole turn nor discarding all work
when a socket closes is safe.

## Where a retry is safe

Before generation starts, a failed [Responses continuation](../responses-websocket.md)
can fall back to full input. Once generation starts, Radar reconciles the
completed items with local history. Parseable argument text alone does not
authorize a tool call. Completed calls run in order, with the call saved
before execution and the outcome saved before advancing. A disconnect
doesn't authorize starting more calls from that response. This trades extra
writes for a record of what ran, what didn't and where the outcome is unknown.
See [stream recovery](../code-mode.md#early-execution-and-recovery).

A rotating OAuth refresh token may be invalidated even if the caller goes
away. Concurrent requests share refresh work rather than spending the same
token twice. Refreshing after an authentication rejection is different from
retrying an uncertain [image generation](../images.md#files-and-recovery):
the latter could charge the user twice.

## Where output can be lost

- A process can exit while descendants still hold its pipes. Waiting for EOF
  before returning a command ID can block the caller. Reaping the group
  leader too early can also make the group ID unsafe to signal.
  Both pipe and PTY paths publish exit only after all readers finish.
  Shell and cell waiters create a notification before reading state. Their
  producers use Tokio's `notify_waiters`, which reaches already-created
  futures even before they are polled; `notify_one` is not interchangeable.
- Reading new output consumes it. If Stop interrupts delivery after a shell
  read but before JavaScript can observe it, a notification preserves that
  result. After delivery, repeating the notification would duplicate it.
- An inline budget limits presentation, not capture. Large or non-UTF-8
  results need complete private snapshots, not growing logs or lossy text.
  Redaction has to work across chunk boundaries. A failed write must leave
  the data available for retry or return it with an explicit warning. See
  [output and cancellation](../code-mode.md#output-and-cancellation).

The [QuickJS patch notes](../../patches/quickjs/README.md) cover a separate
lifetime problem: pending reactions can outlive the engine's module list.
