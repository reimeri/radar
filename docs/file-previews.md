# File previews

Click a local Markdown link in chat to open the file in the right-hand panel.
Relative links resolve against the conversation's workspace, including its Git
worktree. Absolute paths and local `file://` URLs work too. For example,
`[implementation](src/main.rs#L12)` opens the source at line 12 if that line
is in the preview. Web links still ask for confirmation before opening externally.

Right-click a local link in chat and choose **Open in file manager** to open
the linked folder or a file’s containing folder in your default folder app.
If Radar can’t find or launch that app, it asks the desktop’s file manager
to open the folder or select the linked file.

Hover over the filename in the header to see the full path and file size. Click
the filename to copy the path. **↗** opens the file in its default app; **⋯**
opens **Reload** and the source/preview switch for Markdown, SVG, and tables.

If a preview fails, choose **Show details** for the diagnostic. For a missing
file, use **Copy path** to check where Radar looked, then **Reload** after
restoring it. If the file is readable but can’t be previewed, open it externally
or use **Show source** for an SVG.

- **Text and code:** scroll, select, and copy UTF-8 source. The gutter numbers
  source lines, not wrapped rows; copied text excludes the numbers. Right-click
  for **Copy**, **Quote in prompt**, **Select all** or **Copy file path**. Recognized code
  extensions open as plain text first. The visible lines and a small scroll
  buffer receive color first; the rest of the sample is highlighted in the background.
- **Markdown:** read the formatted document or choose **⋯ → Show source** to select
  and copy the original text. Links resolve relative to the document. Choose
  **Show image** to expand local images independently and **Hide image** to
  collapse one. Remote image links ask for confirmation; opening the document
  does not fetch them.
- **PNG, JPEG, WebP, GIF:** images fit the panel. Multi-frame GIFs play
  automatically; other raster formats show a still image. Inline chat thumbnails
  stay still. Click one to open the full-size viewer.
- **Audio:** click a local link such as `[Rain](rain.wav)` or an audio tile
  in the composer. The preview opens paused with the full controls and
  duration visible. Press **Play** or seek to a starting point first.
  Closing or replacing the preview stops that clip.
  WAV, MP3, M4A, Ogg, Opus, WebM, FLAC and AAC use FFmpeg and PipeWire.
  For playback directly in chat, use `![Play rain](rain.wav)`.
- **PDF:** use **←** and **→** in the header to move between pages. Radar fits
  the selected page to the panel and renders only that page. Links such as
  `[chart](report.pdf#page=3)` open a specific page. **Reload** refreshes the
  current page, or the last page if the document has become shorter. For text
  selection, search, or password entry, use **Open in default app**. The Nix
  build includes Poppler. For the AppImage, install `poppler-utils` (Ubuntu,
  Debian, Fedora) or `poppler` (Arch) if prompted, then choose **Reload**.
- **SVG:** view the static diagram or its source. If rendering fails, readable
  source is still available. External image references and scripts are not run.
- **CSV and TSV:** scroll a table or switch to its raw source. Quoted delimiters,
  escaped quotes and multiline fields are supported. Tables show at most
  100 rows and 24 columns from the source sample.

Text, code, Markdown, table source and SVG source previews show at most the
first 64 KiB. **Show source** doesn't bypass this limit. Radar labels partial
previews and leaves the file on disk unchanged.

Click a sent attachment's file row to preview its captured snapshot, even if
the original has moved. **Open in default app** opens the whole file, including
unsupported formats. For captured attachments, Radar opens a separate temporary
copy so edits in another app cannot change the conversation.

Use **⋯ → Reload** after changing or restoring a file. Reload keeps the current
source/preview mode without repeating an earlier line jump. Click another link to
replace the preview, or use the right rail's **×** to close it. While a replacement
loads, the current file stays visible and its controls still apply to it. Hover
over the spinner in the header to see which file is opening.
