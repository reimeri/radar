# Images and code-mode media

Radar's built-in image tools use the calling session's workspace, never the currently
selected UI workspace.

## Attach files to chat

With the chat field focused, press **Ctrl+V** (or **Shift+Insert**) to paste.
You can also drag one or more local files onto a main conversation window.

- **Plain text** pastes into the editor. Pasting a path as text does not open it.
  In the composer, pastes longer than 10 lines appear as an inline tag with a
  line count. Click the tag or immediately paste the same text again to expand
  it for editing. Copying or sending a tag includes the full text, and saved
  drafts remember which pastes are collapsed.
  The editor stays live during transfers; delayed text goes at the current caret
  without replacing a new selection.
- **PNG, JPEG, WebP and GIF images** get a thumbnail and are sent as prepared
  images. Each image can be up to 79 MiB encoded and 10,240,000 decoded
  pixels. GIFs are limited to 512 frames and 256 MiB of decoded frame data.
  The model sees the first frame; the animation remains available locally.
- **Audio recordings** are sent to Astra as [native audio](#native-audio) in addition
  to the file reference. Other models receive just the reference.
- **Videos and other files** appear as file tiles. Hover for the full name.
  The model receives the name, exact byte size, absolute snapshot path and
  clipboard MIME type when available. Attaching a video does not upload it.
  The agent can inspect the file locally or use [Video Understanding](#video-analysis)
  on Astra, which uploads the video to OpenAI.
  For example: “Look at the attached recording around 00:08.”
- **Copying files in a file manager** imports the files in order, not the text of
  their paths. Radar accepts local URI lists (including GNOME copied-file lists).
  Recognized raw clipboard formats (including video, audio, PDF, CSV, archives
  and octet-stream) stream to disk without the image byte limit. Internal
  application tokens and HTML-only offers are not imported as files.
  Only regular files can be imported; remote URIs aren't downloaded.

The attachment strip above the editor shows pending imports. Hover a tile to
remove it with **×**; click an image preview to open the full-size viewer. You
can send attachments without typing a message, or as steering during a run.
Sending during import waits for the current batch. If you edit the draft,
change the attachments, leave the composer or an import fails, review the
draft and send again. Successfully imported files stay with their original
draft even if you switch sessions.
In an expanded [questionnaire](questionnaires.md), they attach to the current
answer instead. Read-only child conversations cannot accept attachments.

In sent messages, images appear in a thumbnail strip below the text. Image-only
messages use a larger gallery. Click **+N** to show the rest of the images
inline, then **Show fewer** to collapse them. This is separate from **Read more**
for long messages. Click any thumbnail to open the full-size viewer.

Radar keeps private snapshots in its configuration directory under `attachments/`.
Moving or deleting the source does not break a draft or sent message. Images are
content-addressed; other files are streamed to individual snapshots in `attachments/files/`.
Removing a tile or deleting a session does not delete snapshots, which may still
be referenced by another draft or fork. There is no automatic orphan collection,
so large video attachments continue to use disk space.

### Native input implementation and acceptance

Radar uses ordinary Wayland data offers for paste and Copy-only file drops
([winit patch notes](../patches/winit/README.md)). A raw binary paste times out
after ten seconds without input, not after ten seconds of continuous transfer.
The drop destination is selected when Wayland delivers the filenames.

On a Wayland desktop, paste a screenshot, plain text, and a video copied in a
file manager. Drop a mixed selection including a filename with spaces. Check
that order and sizes survive reopening the draft, and that removing or moving
the original video before sending does not break the model's snapshot path.
Smoke fixtures do not exercise transfers from another Wayland client.

## Video analysis

With **GPT-6.3 Astra**, drop, paste or [tag](file-tags.md) an MP4 or WebM and
ask about a specific event, such as “What changed just before the alert sounded?”
The main agent can also inspect a video by local path. This requires access to
OpenAI Video Understanding through your ChatGPT account.

`get_metadata` uploads the entire selected video to OpenAI. `video_view` reuses
the returned reference to request timestamped frames, audio, or both. If the
reference expires, call `get_metadata` again using the local file or snapshot.
Sampling can miss brief events; inspect a shorter interval at higher FPS for detail.

```js
const {source_ref} = await tools.video_understanding__get_metadata({path: "demo.mp4"});
content(await tools.video_understanding__video_view({
  source_ref, start: 5, end: 10, fps: 2, modalities: ["frames", "audio"]
}));
```

One call may cover only part of the interval. If the first text block's JSON
includes `next_cursor`, pass its value as `cursor` with the same reference and
settings to get the next page. Request subsequent pages in new cells to
stay within the [64-item media buffer](code-mode.md#working-within-runtime-limits)
for images and audio clips combined.

## Native audio

With **GPT-6.3 Astra**, drop, paste or [tag](file-tags.md) a WAV, MP3, M4A,
audio-only WebM or Ogg recording and ask about it. For example, “What sound
interrupts the speaker, and when?” Radar sends the original recording inline,
including any embedded metadata, not a transcription. Switching to Astra also
sends eligible recordings still in the conversation context.

Radar checks attached and tagged files for audio only if the extension is
`.wav`, `.mp3`, `.m4a`, `.ogg`, `.opus` or `.webm`. Recordings with another
extension or none at all aren't sent as native audio.
Radar uses FFmpeg's `ffprobe` to identify audio and exclude video tracks.
Nix supplies it. With the AppImage, install FFmpeg and coreutils (`timeout`) on the host.
If inspection fails, the file stays available as a snapshot; check the attachment tooltip
or transcript for the reason, then correct the problem and reattach the file.
Videos are local file references, not native audio or video inputs.

[Audio limits](https://developers.openai.com/api/docs/guides/audio-understanding#formats-and-limits):
use clips between 25 ms and 20 minutes, within 50 MiB **after** base64 encoding
(including the URL prefix). Radar checks size and any duration reported by
`ffprobe` before sending. Over-limit files remain complete local snapshots. The service also limits **decoded** audio to 64 MiB across the entire
context, including earlier turns and tool results. If you hit this limit, start
a new chat with fewer or shorter clips. Radar does not truncate recordings.

## Dictate project notes

Place the caret or select text, then click the microphone at the bottom of Notes,
beside the panel menu. **Stop** sends just the recording for transcription, not
the existing note or its images. **Esc** cancels dictation without closing Notes.
The transcript is an ordinary, undoable edit and autosaves with the project.
Nothing is sent to chat.

The note stays visible but read-only while dictating. Finish dictation or
discard it before switching sessions or closing the panel. If transcription
fails and audio is available, retry in the footer without recording again.

## Paste images into project notes

With the Notes editor focused, **Ctrl+V** or **Shift+Insert** pastes an image
into the thumbnail strip below the text. A text-only clipboard still pastes at
the caret. While a slow source is transferring, editing stays live: delayed text
is inserted at the then-current caret in the originating note, without replacing
a newly selected range. Quitting offers to cancel unfinished transfers.
Notes and their images follow the project across conversations and
Radar-managed worktrees; neither is attached to chat or sent to a model.

Click a thumbnail to open the full-resolution image viewer. **Copy image** puts the original bytes, at their original resolution and in
their original PNG, JPEG, WebP or GIF format, on the native Wayland clipboard.
**Delete image → Confirm** (click the red trash button again) removes that paste's private original
and thumbnail. Escape disarms the confirmation.

If an original or thumbnail is unreadable, you can still paste new images and
use or delete the working ones. **Show error details** lists the affected paths
and lets you copy them. After restoring files or permissions, use **Retry images**
to refresh the images without reloading your text. **×** permanently dismisses
the warning for just those images without deleting anything. Restored images
still appear the next time Notes loads. If Radar can’t read the entire image
directory, retry after fixing access before adding or deleting images.

Duplicate pastes are independent. Deleting the project also
removes its note images. Deletion does not retract copies already on the
clipboard or pasted into other apps.

Native acceptance: copy a screenshot from another app, paste twice in Notes,
replace the clipboard with text, and use **Copy image** on a thumbnail. Paste
immediately into another image-capable app and verify the full resolution. Delete one of
the two thumbnails, restart Radar, and copy the remaining one. Also paste plain
text into the middle of a note and verify that the chat draft is unchanged.

## View

```js
image(await tools.view_image({path: "assets/screenshot.png"}));
```

`view_image({path: string})` returns `{image_url: string}`. Both main and child agents
can call it. It accepts local PNG, JPEG, WebP and GIF; paths may be relative or
absolute. Non-regular files (including FIFOs) are rejected without blocking.
There is no `detail` argument: Radar uses the Codex unified image budget (original
transport detail, at most 6000 pixels per dimension and 10,000 32-pixel patches).
EXIF orientation is applied during preparation. The source file is never modified.
Radar strips metadata from ordinary JPEGs without recompressing them. Images
that need resizing or orientation correction, JPEGs that can't be safely
stripped, and other formats are sent as PNG. Animated GIF model input is a
**static first frame**, explicitly reported to the agent, not an inspection of
the animation.
On replay, Radar can rebuild a missing prepared image from the saved original.
If both are missing, the model receives a notice asking for reattachment
instead of the image. The rest of the conversation can still be sent.

## Generate and edit

```ts
tools.image_gen__imagegen({
  prompt: string,
  output_path: string,
  transparent_background?: boolean,             // false by default
  referenced_image_paths?: string[],              // up to 5 absolute paths
  num_last_images_to_include?: number,            // 1–5
  gif?: {
    frame_count?: number,                        // 2–16, default 9
    frame_duration_ms?: number                   // 20–2000, default 200
  }
}): Promise<{image_url: string; output_hint?: string}>
```

Generation is available only to the **main agent**. The schema follows Codex,
except that Radar requires `output_path` instead of automatically choosing an
artifact destination. Unknown arguments are rejected.

```js
// @exec: {"yield_time_ms": 120000}
generatedImage(await tools.image_gen__imagegen({
  prompt: "A simple blue compass icon on a transparent background",
  output_path: "assets/compass.png",
  transparent_background: true
}));
```

- Omit both reference mechanisms to generate a new image. Supply references to edit.
- Explicit `referenced_image_paths` are absolute, following Codex's contract.
- Alternatively, use `num_last_images_to_include` for images actually emitted to
  the model in this session's current history. They are selected newest-first,
  then sent oldest-first. Nested UI previews and child-session images do not count.
  Complete/yield the emitting cell before selecting those images in another call.
  Compaction can remove images from current context; use their saved paths if so.
- Never provide both mechanisms. Too few available images is an actionable error.
- For GIF editing, inspect extracted frames and create a regular-grid spritesheet.
  Reference the spritesheet and supply `gif`; direct GIF references are rejected,
  including GIFs selected through recent history.
- Omit `gif` for PNG output, or supply `gif: {}` for the default animation.
- Do not print full results with `text` or `notify`: they contain base64. Use
  `generatedImage(result)`, which emits the image and the saved-path hint.

### Files and recovery

`output_path` must have `.png` without `gif`, or `.gif` with it. Relative paths
resolve against the calling workspace; absolute paths are allowed. The parent
must already exist and pass a write preflight. Existing files and symlinks,
including dangling symlinks, are **never overwritten**. Radar checks the resolved
parent: it must not be in the config root’s `media/` (session cleanup) or
`note-images/` (note or project cleanup). This also rejects symlinks into either
directory. Other config paths, including managed worktrees, follow the normal
destination rules.

If a file appears at the destination during generation, Radar leaves it
alone. The published file belongs to you; deleting the session does not
remove it. A crash can leave an uncommitted `.radar-image-*.tmp` file in
the destination directory.

Invalid arguments explain what to correct and are rejected before requests.
Generation can consume usage even if cancelled or if a connection fails. Radar
never automatically retries uncertain image requests, HTTP 429/5xx, or API 401.
Only a definite Codex 401 gets one synchronized OAuth refresh/retry. There are
no redirects, model/quality downgrades, format fallbacks, or billing switches.

After receiving valid image bytes, Radar saves a private recovery snapshot before
publishing the caller file. If publication fails or cancellation is observed before
publication, the error identifies those bytes: copy them to a new destination,
**do not regenerate**. If Radar cannot decode a successful response or the
response exceeds the supported size, check the error for a private copy under
`/tmp` with credentials redacted. Interrupted transfers are marked partial.
Unexpected image formats are saved as the returned image bytes. If saving
fails, Radar reports the failure and returns the remaining data inline.
A successful publication is never undone because of a later persistence failure.
If the session is deleted before publication, the recovery copy is kept
outside that session's directory.
Restart marks unfinished calls interrupted; it never replays a generation request.

## Settings and credentials

**Settings → Images**:

- Codex subscription (default): ChatGPT OAuth. The pinned public Codex image
  backend model is `gpt-image-2`; this is independent of the API model field.
- OpenAI API: official `/v1/images/generations` and `/v1/images/edits`, using the
  privately saved API key. API billing is separate from ChatGPT subscription usage.
- API model ID: one editable ID for generation and editing, initially
  `gpt-image-2.6-sunburst`. Reset explicitly adopts the current built-in default.
- Shared quality: `auto` (default), `low`, `medium`, `high`, `xhigh`, `max`.
  Radar sends the selected quality unchanged. The [API image generation
  guide](https://developers.openai.com/api/docs/guides/image-generation) lists
  all six for GPT-Image-2.6 Sunburst, but only up to `high` for `gpt-image-2`.
  Sunburst can generate a GIF from text or use still images as edit references;
  frame dimensions and count must fit its pixel budget.
  API GIF output requires access to the model’s GIF preview and does not
  support streaming, partial images, masks, or custom compression. API support
  does not establish Codex subscription access.
- Size is automatic. Save applies settings; Cancel discards staged image changes.
  Each image call snapshots the saved settings; changing settings does not mutate
  a request already underway.

**Settings → Account** has a masked API-key field. Once a key is saved, use the
trash icon beside **Save key** to remove it.
Credentials are in private `image-api-key.json` alongside the application's
existing OAuth storage, not in `settings.json`, transcripts or model prompts.
There is no environment override. OAuth sign-out does not remove the API key.
Private files use mode 0600 and the application storage root uses mode 0700.

The model-update skill maintains `image_tools::DEFAULT_API_MODEL` from official
documentation. Updating that constant does **not** replace saved IDs, including
IDs that once matched the default. Subscription defaults must be checked against
Codex separately, not inferred from public API availability.

## Sound generation

Ask Radar to create sound effects, ambience, instrumental music or synthetic
speech. For example: “Save two seconds of rain as `rain.wav`.” The main agent
uses [OpenAI Sound](https://help.openai.com/en/articles/20001764-generating-sound-in-chatgpt-and-codex)
with the signed-in ChatGPT account, independently of the image backend. This
requires an eligible subscription and workspace access to Sound. No API key
or Codex installation is needed. Generation uses your Sound allowance.
ChatGPT may save prompts and recordings in your private Sound history.

```js
const clip = await tools.sound__generate_audio({
  caption: {description: "Soft rain on the roof of a tent."},
  seconds: 2,
  output_path: "rain.wav"
})
text(clip.path)
```

- Choose a **new** WAV path in an existing directory. Radar also exports
  an MP3 beside it unless `mp3: false`. It won't overwrite existing files.
  The original WAV and the signed `.dat` continuation are kept in session
  media. Use the returned `source_state` to continue a clip in this session;
  ordinary uploaded audio isn't a valid reference. The reference and new
  recording together can last up to 180 seconds, in tenths of a second.
- For speech, use `sound__list_voices` and `sound__get_voice` to select a
  `voice_id` and provide timed `transcript` rows. Radar instructs the agent
  to ask for approval before saving a new voice with `sound__create_voice`.
- On interruption, check the tool entry, local files and
  `sound__list_generations`. Recover an existing clip with
  `sound__get_audio_result({task_id, output_path})` rather than submitting
  a second generation. Stopping local work may not stop the remote task.
- Chat renders local Markdown audio such as `![Play rain](rain.wav)`
  with play/pause, seeking and an external-open button. An ordinary link
  like `[Rain](rain.mp3)` opens the [file preview](file-previews.md) with
  playback controls. You can also click an audio tile before sending it.
  Only a chat model with audio input can listen via `audio({path: clip.path})`.

The integration follows the hosted
[Codex Apps transport](https://github.com/openai/codex/blob/c38deaad741577294d6fc4769532ec6c3d07dc79/codex-rs/codex-mcp/src/mcp/mod.rs#L700-L752)
and Sound 1.0.24. This isn't a public generation API. For a live acceptance
check, use one authorized short clip, verify the WAV and continuation, then
retrieve that same task without generating again. Automated tests use fixtures.

## Helpers, persistence and UI

- `image(url | {image_url} | ImageContent)` emits an image.
- `audio(url | {audio_url} | AudioContent | {path})` emits audio for a capable chat model.
  `audio({path: "sounds/intro.ogg"})` accepts absolute or workspace-relative paths
  and snapshots the recording without passing base64 through JavaScript.
  Clips that fail inspection are preserved and the helper reports an error.
- `content(block | iterable)` emits MCP text, image, audio, resource and resource-link
  blocks in order. Invalid blocks fail without discarding preceding emissions;
  encrypted MCP text is not accepted by this helper.
- `generatedImage({image_url, output_hint?})` emits image then optional hint.

Media URLs must be inline base64 data URLs, not HTTP(S) URLs or bare paths.
`text`, `notify`, and existing text tools keep their text contracts.

All four chat models accept images. With **GPT-6.3 Astra**, `audio()` sends a
recording as native audio. Use WAV, MP3, M4A, WebM, or Ogg with its matching
MIME type; wrap raw PCM in WAV so the sample rate travels with the recording.
The [inline audio limit](https://developers.openai.com/api/docs/guides/audio-understanding#formats-and-limits)
is 50 MiB including the data URL prefix and base64 encoding.
With Sol, Terra, or Luna the helper preserves the artifact and reports a
capability error rather than emitting unsupported audio.
If you switch away from Astra after emitting a clip, subsequent requests carry
the saved path instead of audio. The original remains available if you switch back.
[Audio attachments](#native-audio) use the same model-dependent behavior.

[Code-mode output budgets](code-mode.md#output-and-cancellation) apply to
text, not to image or audio parts. A yield delivers each emitted item once.
Compaction changes model context, not the transcript or its media references.

Private originals, prepared images and thumbnails live in `media/<session-id>/`
under the existing **radar storage root**. They survive restart and source-file
changes. Deletion releases media only when no session (including a fork)
still references it; compaction and transcript eviction do not remove media.
Failed cleanup after a committed deletion is reported without recreating the session.

Click a thumbnail to view the image at natural size, scaled down if needed
to fit the window. Hover for the path, resolution and byte size. Use Play/Pause
for GIFs; click the image or backdrop, or press Escape, to close.
The viewer and file preview cache small animations. For larger GIFs they
decode frames on demand from the compressed image when that saves memory.
Pausing stops playback work, and looping doesn't reread the file. The same
frame-count and decoded-size limits apply.

Backend limits can differ from Radar's [attachment limits](#attach-files-to-chat).
For the current implementation, see [media preparation](../crates/radar-core/src/media.rs)
and [image tools](../crates/radar-core/src/image_tools.rs).

## Markdown images in chat

Chat renders standard Markdown images such as:

```md
![Screenshot](assets/screenshot.png "Click to inspect")
![Diagram](assets/diagram.svg)
![Local image](file:///home/me/Pictures/example.png)
![Remote image](https://example.com/image.webp)
```

Relative paths resolve against the **displayed conversation's workspace**, including
child conversations, not the process working directory or another selected project.
Absolute paths and local `file://` URLs are also supported. URL-encode spaces and
special characters in destinations, or use Markdown angle-bracket destinations for
paths with spaces. PNG, JPEG, WebP and GIF share the existing image validation limits.
Self-contained UTF-8 SVGs render as static images, both inline and in the viewer.
Radar does not run SVG scripts or load external images referenced by the SVG.
Data URLs and other source schemes are not supported.

HTTP(S) images load **automatically** in and near the visible part of chat.
This contacts the image host (including any tracking URL in the Markdown); Radar
sends no account credentials or browser cookies. Downloads have a 30-second timeout,
at most five redirects and the same 79 MiB input limit, including responses without a
Content-Length header. Embedded URL credentials and non-HTTP(S) redirects are rejected.

Previews fit the chat column and show the image's alt text beneath them. The optional
title appears on hover. Click a preview for the same natural-size viewer and
GIF Play/Pause control. Chat previews themselves remain static.
Loading and error states preserve the alt text. Hover over a failed preview
for the error and click to retry. If several large images exhaust preview
memory, scroll other images out of view or use smaller files and retry.
Ordinary links to image files remain links, not embedded previews.

Markdown images are **not saved with the conversation** or sent to the
model as media. Only the Markdown source persists. Radar may reuse a preview
when you scroll back. It doesn't watch the source for edits, but loading a
later occurrence of the same destination can update earlier previews too.
To preserve the original bytes with a message, [attach the file](#attach-files-to-chat).

## Reference provenance and live acceptance

Public OpenAI Codex source, Apache-2.0, checked at commit
`b1573f102413e96a6481087922bf425231222dee`:

- `ext/image-generation/src/tool.rs`, `imagegen_description.md`, `imagegen_gif_description.md`
- `core/src/tools/handlers/view_image.rs`, `view_image_spec.rs`, `core/src/image_preparation.rs`
- `code-mode-runtime/src/runtime/{content.js,value.rs,audio.rs}`
- `protocol/src/models/mcp_content.rs`, `codex-api/src/images.rs`

Repository: <https://github.com/openai/codex>. Radar independently implements the
contracts in Rust/QuickJS, not Codex/V8 or its extension/attachment machinery.
Image preparation shares its budget and validation approach, not byte-identical
encoding. Prepared images omit source metadata; originals remain unchanged.

API references: [generate](https://developers.openai.com/api/reference/resources/images/methods/generate)
and [edit](https://developers.openai.com/api/reference/resources/images/methods/edit).

Automated tests use local fixtures, never user credentials. The following live
acceptance checks consume account usage and must be authorized separately:

1. Codex sign-in: generate a PNG, edit it with an absolute reference, inspect both.
2. API key + explicit API selection: generate/edit with the configured model;
   verify separate billing and requested model/quality in the result hint.
3. Generate a 2-frame GIF if the account has access; verify animation and pause in
   the modal. If unavailable, confirm an explicit backend error with no fallback.
4. Try an invalid format, reference combination and existing destination: confirm
   actionable errors and no remote request.
5. Restart; move/delete the caller image. Open the saved tool thumbnail/modal.
6. Switch sessions and inspect a child image. Confirm children cannot call imagegen.
7. In an Astra session, attach a known WAV clip, tag a second recording and
   ask about their contents. Try `audio({path: "clip.wav"})` in code mode.
   Switch to Sol and continue with a text prompt; the earlier clip should be a path reference. Emit the clip again on Sol and
   verify the capability error identifies the saved artifact.
8. Cancel a slow generation: confirm the uncertainty/recovery message; inspect the
   destination and recovery artifacts before choosing whether to repeat anything.

Public Codex source and HTTP fixtures do not establish live subscription model
entitlement or availability. GIF is backend/account-dependent; unsupported quality
combinations are also expected service errors, not reasons for implicit fallback.
