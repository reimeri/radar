# 1. Publish committed changes without replacing live state

A conversation can keep streaming while its last snapshot is being saved.
Replacing the conversation with that snapshot on success would lose newer
edits. Publishing a submission before saving it would let the agent act on
a message that might disappear on restart.

Radar commits a first message and consumes the shared draft together. It
applies the accepted change to the live conversation, not the entire saved
snapshot. A retry of the same submission cannot start a second turn. The
same distinction matters for Settings: valid changes autosave together with
the current layout. Invalid text stays in its field and doesn't overwrite the
last valid value or prevent other preferences from saving.

## What can overlap

- A turn can still be saving after its visible activity ends. Cleanup belongs
  to the run that started it, not to whichever run is current when it finishes.
  Steering and child results arriving at that boundary must reach either the
  current turn or the next one.
- [Subagents](../subagents.md) stop and are deleted with their parent,
  including children whose transcripts aren't loaded. Project deletion also
  has to exclude new sessions during discovery. A late load or notification
  must not resurrect a deleted session.
- A [fork](../session-forks.md) is independent. A transcript length alone
  cannot recreate its context: tools can update earlier rows and compaction
  can replace provider history. Forks preserve both histories as of the
  saved pre-prompt boundary. Media can be shared until its last owner is gone.
- Switching away from a conversation is not a restart. Unread command
  results, cell IDs and JS store values can outlive an in-memory transcript.
  A delayed import still belongs to the draft that requested it.

## One owner per conversation

The [conversation](../../crates/radar-core/src/agent/conversation.rs) owns
the session, turn phase, cancellation and usage together. The UI reads a
revision, transcript and execution status from one immutable snapshot.
Streaming can continue while an older snapshot is displayed or saved.

A turn can be stopping or finishing without being idle. A start requested
during either phase waits for the previous checkpoint and bookkeeping;
another Stop cancels the queued restart. The worker doesn't wait for a
save while holding the live state, and a queued start doesn't block its
caller. Manual compaction is exclusive rather than a new agent turn.

The per-conversation writer orders saves and remembers the last successful
snapshot. For changes that require durable acceptance, it writes a candidate
first. If the live session advanced during the write, it applies just the
accepted edit to the newer session. A new transcript row or other checkpoint
change during acceptance requires another save to preserve ordering. Extra
text on an existing streaming row belongs to the next normal checkpoint,
just like text arriving immediately after acceptance. The writer keeps the
actual saved snapshot as its baseline so those deltas are not lost.

Transcript storage has a compressed prefix and an individually writable
tail. On append, older rows reaching 256 KiB of JSON are packed in order
into an array compressed with Zstandard level 1. The newest entry stays
writable for streaming. Late tool results can still update earlier entries:
the same save rewrites only the affected chunks from the candidate snapshot.
Fork change tracking uses the original positions, independent of chunks.

Existing transcripts start as all tail. A background upgrade writes one
chunk per transaction, yielding the writer between chunks. It delays
deleting the original rows until all sessions have been packed so SQLite
doesn't immediately reuse their scattered pages for the next chunk.
Readers start the tail after the last chunk in the same snapshot, so a
session can open during conversion and an interrupted upgrade can resume
on restart.

While a response is in progress, completed tool results are stored by
output index, separately from the response metadata. Later checkpoints
don't rewrite earlier tool output. Moving results into provider history
and clearing the temporary rows happen in one transaction. Older sessions
can still supply inline results; these aren't a baseline of saved rows.

The draft is shared separately from the live session. A streaming update
can copy the session without copying unsent text or attachments. Draft
edits can appear before their save completes and remain available for retry
on failure. A pending send owns its draft until acceptance or recovery.
Opening another chat skips saving that outgoing draft: a late draft write
could otherwise put a sent message back into the composer. The original
session's storage lane orders a return visit after the send. A first send
also owns the shared new-session draft, but not other sessions' composers.

On navigation, the harness can retain a few recently saved pairs of
transcript and provider histories under an estimated memory budget. Loading
removes the pair from the cache under the session load gate. Metadata and
fork boundaries still come from storage. This keeps only one editable owner
and lets inactive runtimes and decoded historical fork payloads be released.

After saving a parent turn, the writer can stage the next fork delta at
the end of the transcript. A point at that position is not yet a fork:
there is no user entry there. History edits invalidate it in the same
transaction as the edit. The next submission can reuse it only for the
same saved histories and context state. Committing the user entry makes the
point visible and advances change tracking atomically. If staging fails,
submission still computes the delta normally.

A child’s final transcript and assignment result commit together. Otherwise
a crash could leave a completed answer in the transcript but report an
interrupted assignment to its parent. Delivering the notice to the parent
is a separate step that can be retried without running the child again.

## Activity belongs to the work, not the transcript

Record prompts at acceptance and save turn, response and tool events with
the conversation checkpoint. Replaying a transcript, retrying a submission
or inheriting entries in a fork must not count the same work again. A tool
started by a yielded code cell belongs to the original invocation, even if a
new turn is running when the tool starts or finishes. On restart, unfinished
work is interrupted; time spent offline isn't an execution duration.

[Activity reports](../../crates/radar-core/src/store/activity/analysis.rs)
group events by local date, using submission time for prompts, start time
for turn and tool counts, and completion time for responses. Working time
is split at local midnight and summed across overlapping agents. Duration percentiles
use completed turns only. Compactions contribute tokens but not generation
speed samples.

Activity history outlives sessions but expires after one year. Startup and
hourly maintenance remove old records, keeping active work and any turn
still needed by a retained tool or response. This doesn't delete transcripts.
Activity stores project and agent attribution,
counts and timings, not prompt bodies, tool arguments or results. Titles
and navigation come from surviving sessions. Responses recorded before
attribution was available contribute only to unfiltered project and agent
totals.

## Concurrency in the current implementation

When nested, locks in [the agent](../../crates/radar-core/src/agent.rs) follow
this order: library, family lifecycle, session load, persistence, then live
state. Holding live state across I/O blocks UI reads. Waiting for a turn to
finish while holding family admission can deadlock: the finishing task may
need admission itself. The safe sequence is to signal, release, wait and
recheck.

[UI storage jobs](../../crates/radar-app/src/io_worker.rs) order conflicting
operations without making a blocked session delay unrelated actions. SQLite
still has one writer. [Send and switch traces](../performance.md) distinguish
queue contention from time spent in the database.

A long-running reader can prevent a passive WAL checkpoint from copying
all committed pages back into the database. [The store](../../crates/radar-core/src/store.rs)
tracks completed checkpoints separately from writes so it can retry even
if no more writes arrive.
