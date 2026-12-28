# Performance diagnostics

Start with the operation that feels slow. Sending a prompt, loading a session
and drawing its first frame exercise different parts of Radar. The traces
below report local phases on stderr without including paths, message text or
raw session IDs. Only the streaming trace observes provider traffic.

## Streaming a reply

If several lines appear at once, quit Radar and launch it from a terminal
with `RADAR_TRACE_STREAM=1 radar`. To capture a development run to a private
file rather than printing every delta to the terminal:

```sh
log=$(mktemp /tmp/radar-stream.XXXXXXXX)
echo "$log"
RADAR_TRACE_STREAM=1 nix develop --command just run 2>"$log"
grep '^radar stream ' "$log"
```

Keep the chat selected and scrolled to the bottom. Group lines by the hex
key (unique to a session within this run) and compare the `+…ms` timestamps
on the shared monotonic clock. Use timestamps rather than line order across
threads. Only share the `radar stream` lines; other stderr may include paths.

- **`ws sent` → `ws delta`**: Each agent request starts a new sequence.
  `bytes` is the UTF-8 size of one text delta, `total` accumulates per text
  item, and `gap` is time since the previous logged WebSocket event.
  One large first delta differs from many small ones read back-to-back.
  Timestamps mark when Radar read each frame, not server generation or
  network arrival. Reasoning and message boundaries are logged, not their content.
  At `ws completed`, Radar reconciles the reply with the provider's final
  message. A jump beyond the delta total at that point can be text that
  was never streamed, rather than a delayed UI update.
- **`save`**: The timestamp marks the end of an async session save. Subtract
  `wait` to see whether it overlapped a gap before a burst. This includes
  scheduling and lock waits, not just SQLite commit time.
- **`refresh` → `row_draw`**: At refresh, `available` is the session's reply
  size and `total` is the prefix released to Markdown. The difference is
  queued for display. Radar smooths bursts on the same roughly 32 ms cadence
  as session updates, so `total` can advance without a new WebSocket event.
  If `available` lags steady deltas, check UI scheduling. If `total` grows
  steadily but the first draw is large or late, check layout and rendering.
  `row_draw` marks the first draw of the
  Markdown row intersecting the viewport, not GPU presentation. Its `total`
  counts the entire released prefix, even if the latest lines are below the viewport.
  Superseded or offscreen updates may have no draw.

## Sending a message

Launch `RADAR_TRACE_SEND=1 radar` from a terminal. In a development checkout
use `RADAR_TRACE_SEND=1 just run` inside `nix develop`. Each submission prints
a timing breakdown when the worker returns, including on failure.

- **No trace:** the send may not have reached the worker. Check pending
  [attachment imports](images.md#attach-files-to-chat) or [file completion](file-tags.md)
  before investigating SQLite.
- **Storage queue or lifecycle wait:** look for an earlier operation on the
  same session, its children or a shared draft. Compare with sending in an
  unrelated session.
- **Preparation:** compare a plain message with one that captures files or
  skills. On an existing session, checkpoint preparation is separate from
  capturing the new submission.
- **Database mutex, transaction body or commit:** these are different waits.
  Radar serializes writers, but contention with an external SQLite writer
  can appear in the transaction body, not the Rust mutex.

## Switching sessions

Use `RADAR_TRACE_SESSION_SWITCH=1 radar` (or set the variable on `just run`).
Compare the storage queue, draft saves, session load, model reconciliation
and UI update. The UI time excludes layout, drawing and presentation.

Try a clean switch first, then one with an unsaved draft. Clean navigation
can read a committed snapshot without waiting for a writer. Saving the old
draft, repairing interrupted work or applying settings can add writes.
Compare the first open after restart with a return to a resident conversation:
the sidebar loads summaries, not every transcript. Opening a conversation
loads its history but not every historical [fork](session-forks.md) payload.

For ordering regressions, run `just test clean_cold_switch`,
`just test send_bypasses_another` and `just test stop_bypasses_a_blocked`
in the development shell. These check which actions can proceed while
another is blocked, not how many milliseconds a switch should take.

## Rendering

If the switch trace is short but the window still stalls, compare workloads
with similar byte counts and different structure:

- Many short replies, one reply with many Markdown blocks, a long code
  fence and one unbroken paragraph stress different layout paths. Chat can
  skip offscreen rows and blocks, but shaping one very long visible line
  can still be expensive. Compare collapsed and expanded tool activity.
- In the editor, compare pasting before and after the first layout. Compare
  many lines with a single wrapped paragraph, and edits at the start with
  edits at the end. Use distinct words as well as repetitions: a warm glyph
  or word cache can hide the cost of new text. Include mixed scripts when
  measuring font fallback. See the [shaping notes](../patches/cosmic-text/README.md).
- For idle CPU, record focus, visible working sessions, open panels and
  checkout state. Include child processes when measuring Git polling.
  For file tags, time the first selectable result separately from completion
  of the whole search, with and without a warm filename cache.

`just test long_reply::` checks navigation, selection and scrolling across
offscreen content. `just test growing_editor::` checks editor behavior.
Neither is a timing benchmark.

## Offline benchmarks

Run these from the repository root inside [`nix develop`](development.md#environment)
when measuring performance, not as part of routine verification:

```sh
cargo run --locked --release -p radar-core --example performance
cargo run --locked --release -p radar-core --example runtime_performance
```

- [`performance`](../crates/radar-core/examples/performance.rs) measures
  snapshots, incremental saves, summary and transcript loads, child status
  lookups, viewport indexing and a waiting JS timer. It uses a synthetic
  library with 10,000 main sessions, a 20,000-entry conversation and 50,000
  child assignments. The deep-copy and full-JSON comparisons run on the
  same fixture; they are not timings of an older Radar binary.
- [`runtime_performance`](../crates/radar-core/examples/runtime_performance.rs)
  reports samples for a local JS cell, a cell with a shell command, JPEG
  import and request serialization. It does not time an upload or service.

For launch and memory measurements, build the default binary and the
storage example in the standard target directory, then run the
[launch probe](../scripts/benchmark-launch.py):

```sh
cargo build --locked --release -p radar
cargo build --locked --release -p radar-core --example performance
python3 scripts/benchmark-launch.py
```

The probe uses a private headless Weston display. It compares empty state,
saved sessions and sessions with child assignments. All three cases start
signed out with no project or transcript selected. It measures time to the
first Wayland buffer commit, not presentation, then samples idle CPU, RSS
and PSS for the app process. It prints the temporary fixture and trace
directory under `/tmp`.

The default uses Lavapipe with Mesa shader caching disabled. To measure a
hardware driver, pass `--hardware-icd` with the absolute path to its Vulkan
ICD JSON file. Hardware launches share a new shader cache for that probe
run. Report initial and warmed launches separately, and compare runs with
the same driver, build profile, fonts and storage medium.
