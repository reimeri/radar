# Development and compilation

## Environment

Use `nix develop` for Rust, Cargo, rust-analyzer and native libraries. Launch
your editor from the shell or configure it to use the flake. The supported
toolchain is pinned by `flake.lock`. Keep iced out of `radar-core`; the app uses
wgpu on native Wayland, without an X11 backend or software-renderer fallback.

The flake has a source allowlist. New build inputs must be known to Git
(`git add <files>`) as well as included by the allowlist. The shell prepares
`.build-deps/` links to checksum-pinned patched dependencies in the Nix store;
package and formatting checks prepare their own links. Do not edit the links or
Cargo's registry. Re-enter the shell after changing a patch. Nix normalizes
mtimes: if Cargo reuses a stale artifact, clean only the affected crate and
profile. See the patch notes for the pin, rationale and regression checks:

- [notification activation: iced runtime, iced-winit and winit](notifications.md#native-window-activation)
- [winit: clipboard and file drops](../patches/winit/README.md)
- [iced-winit: capture, clipboard and activation](../patches/iced-winit/README.md)
- [iced-wgpu: image, quad and scissor snapping](../patches/iced-wgpu/README.md)
- [iced-widget: editor, menus and Markdown](../patches/iced-widget/README.md)
  and [pulldown-cmark: block math](../patches/pulldown-cmark/README.md)
- [cryoglyph: retaining glyphs when the GPU atlas grows](../patches/cryoglyph/README.md)
- [cosmic-text: shaping](../patches/cosmic-text/README.md) and
  [iced-graphics: layer merging, caret and selection](../patches/iced-graphics/README.md)
- [QuickJS: pending-module lifetime](../patches/quickjs/README.md)

## Comment policy

`just lint-comments` rejects new source comments, including doc, inline
and block comments. It's part of `just lint` and `just verify`. The
[checker](../scripts/lint_comments.py) covers tracked and non-ignored new
source files, including tests and standalone scripts. It doesn't restrict
comments in build recipes or configuration such as the `justfile`, Nix,
TOML and YAML workflows.

Use names and structure to express intent. For a non-obvious trade-off,
explain the problem and consequences in the relevant [decision record](adr/README.md)
or dependency patch notes. Link workarounds to their tracking issues.

For dependency patches, the parser sees only the resulting text of each hunk
and reports additions. Include both delimiters when editing a multiline literal
or block comment so the parser can distinguish them.

Upstream context, literal data, interpreter directives, generated locks,
assets and prose aren't code comments.

[The baseline](../scripts/comment-baseline.txt) preserves public API docs
in iced patches whose crates deny missing docs.
Each entry covers one occurrence in one path, independent of line number.
When removing an exception, delete its baseline entry in the same change.
After initial seeding, the baseline can only shrink. Local lint compares with
HEAD; the pull request check compares with the base commit. Reproduce it with
`nix develop .#lint --command just lint-comments <base-sha>`. This smaller
shell needs neither Cargo nor CEF.

## Choose the cheapest useful check

Run these from the repository root inside `nix develop`:

| Situation                       | Command                                            |
| ------------------------------- | -------------------------------------------------- |
| Most edits                      | `cargo check --locked -p radar` or `just check` |
| Core logic                      | `cargo test --locked -p radar-core`                 |
| One test                        | `cargo test --locked -p radar-core <test-name>`     |
| Integrated CEF browser (sandboxed Linux user) | `just browser-smoke` |
| Need to see the UI              | `just run`                                         |
| Renderer/Wayland changes        | `just smoke` and `just smoke-gpu`                  |
| Before handing off a change     | `just verify`                                      |
| Packaging or Nix changes        | `nix flake check`                                  |
| Nix sandbox troubleshooting     | `nix build --no-link .#test-check`                 |
| Release CI or release-only bugs | `nix build .#release-check`                        |
| Actual performance measurements | `cargo run --locked --release`                     |

`just test` selects the pinned Mesa Lavapipe CPU Vulkan driver. For a focused UI
test use `just test <test-name>` or
`./scripts/test-renderer.sh cargo test --locked -p radar <test-name>`.
`just verify` checks formatting, Clippy, workspace tests, QuickJS under
Valgrind, and rendered frames on a private headless Weston compositor.
Tests use temporary state and local fixtures; they do not verify login or live
model access. The smoke and marketing recipes enable the `staged-capture`
feature for screenshot ordering and representative scenes. The default binary
uses a smaller startup and rendering check. `just smoke-gpu` checks your
desktop driver, which Lavapipe cannot validate.

- `nix flake check` checks formatting, builds the release package and captures
  a real frame from the wrapped installed binary. It does not run workspace
  tests. Use `nix run` to try the package interactively.
- `nix build --no-link .#test-check` runs the sandboxed workspace tests and
  QuickJS memory checks. Only the two Radar crates use optimization level 0;
  dependencies retain release optimization.
- `nix build .#release-check` requires the same package and formatting checks
  as `nix flake check`, plus workspace tests at full release optimization and
  both QuickJS memory checks. Leave it to release CI unless explicitly
  requested or investigating a release-only failure. A local build makes
  the checked package available at `result/bin/radar`.

Wait for events in tests, not elapsed time. Subscribe before checking a condition;
use the notification for the state being asserted (for example, *commit* for
durable state, not the earlier UI change). Gate concurrent work with channels
or FIFOs. Advance a fixture clock when the behavior under test depends on time.
Keep deadlock detection outside the test, e.g. `timeout 10m just test`; do not
make successful assertions depend on a busy machine meeting a deadline.

Keep `target/` and the same toolchain, linker (mold), profile and compiler flags
between builds. Dev/test profiles are incremental and retain line tables, not
full dependency debug info. Nix builds do not use the local `target/` tree.
They cache compiled dependencies and then `radar-core` separately for the app
and tests. UI edits reuse the core build; core edits also rebuild the app.
Changes to manifests, the lockfile, Cargo configuration, patched dependencies
or the toolchain can trigger a cold build. The `rust-deps` package uses a fixed
version for its placeholder crates so a release version bump alone doesn't
invalidate compiled dependencies. The real crates still build with the release
version. Add `-L` to see what compiles.

Use `just timings` for a Cargo timing report, a temporary `CARGO_TARGET_DIR`
for cold measurements, or `CARGO_BUILD_JOBS=4` if memory is constrained.

## Publish a Linux AppImage

On `master`, commit the code you want to ship, then run the following with a
new version in place of `VERSION`:

```sh
./scripts/release.sh VERSION
```

An optional leading `v` is accepted. The script
updates the workspace version and lockfile together, shows the diff, and runs
`just verify` before committing **only** `Cargo.toml` and `Cargo.lock`.
Keep unrelated edits out of those two files. It creates an annotated tag and
pushes `master` and that tag to `origin` atomically, triggering the release.
If verification fails, the edits stay in the checkout; fix the failure and
rerun the same command. If the push fails, retry the printed push command.

The [release workflow](../.github/workflows/appimage.yml) only builds new
version tags; the tag must be exactly `v` plus the Cargo version. It runs
`nix build --no-link -L .#release-check` in parallel with the AppImage build.
Publishing requires both the Nix check and the AppImage smoke test to pass.

The Nix job looks for the exact `rust-deps` store path among artifacts from
recent successful release runs whose commits match their tags. On a hit it
restores the compiled Cargo dependencies, not the Radar binaries or check
results. On a miss or restore failure it builds normally and uploads a
zstd-compressed dependency artifact after verification. This artifact stays in
GitHub Actions for 30 days, not in the published release. Cache access uses
the job's read-only `GITHUB_TOKEN`.

The workflow builds the AppImage on x86_64 Ubuntu 26.04, then tests the
resulting image on a fresh runner without Nix. It checks the embedded update
feed, reconstructs the image from its zsync control file and a local seed,
verifies the checksum, captures a window under Weston/Lavapipe, and tests
the sandboxed CEF helper with a loopback site.
Only then does it attach the AppImage, SHA-256 file and `.AppImage.zsync` to
the tag's GitHub Release. The embedded feed tracks GitHub's latest stable
release in the publishing repository (`reimeri/radar` for local builds);
prereleases still get all three assets but are not advertised by that feed.

No release credentials beyond the workflow's `GITHUB_TOKEN` are needed; the repository
must allow Actions to write release assets. To retry a failed build or upload,
rerun the failed jobs for the same tag. Publication skips identical assets and
refuses to overwrite different bytes. Protect release tags and do not move them.

For a local packaging build, install the Ubuntu build dependencies listed in the
workflow, plus Nix and rustup. From the checkout on that system:

```sh
nix build .#appimage-inputs --out-link result-inputs
export RUSTUP_TOOLCHAIN="$(cat result-inputs/rust-version)"
rustup toolchain install "$RUSTUP_TOOLCHAIN" --profile minimal
packaging/appimage/build.sh result-inputs target/dist
```

Build **outside** `nix develop` for this target. Nix supplies the same patched
crate sources and dictionary as the Nix package, the unmodified upstream CEF
archive matching the pinned headers, and a checksum-pinned Type 2 AppImage
runtime. The AppImage ships a 512 px desktop icon, strips the staged CEF binaries,
and keeps only the US English locale pack for Chromium’s built-in strings. ICU
and rendering resources are retained for multilingual web content. Ubuntu
supplies the ELF interpreter and system ABI. The launcher
finds bundled resources relative to itself; it doesn't change the library
search path or tools available to agent shell commands. The [build script](../packaging/appimage/build.sh)
writes update metadata in place because rewriting the runtime ELF can move
or discard the appended SquashFS payload.

## Capture a marketing screenshot

From the repository root, run:

```sh
nix develop --command just marketing-shot
```

This writes **`target/radar-marketing.png`**, a 2560 × 1600 capture of the
window contents (1280 × 800 at 2× scale). To choose a different output file,
pass its path, for example `just marketing-shot "/tmp/Radar demo.png"`
inside the dev shell. The parent directory must exist.

The recipe uses the smoke test’s private headless Weston display and pinned
CPU Vulkan driver. It doesn’t need a desktop or login, use your Radar state,
or execute the commands shown in the chat. Edit the [staged sessions and
transcript](../crates/radar-app/src/ui/marketing.rs) to change the scene.

To rebuild the banner at the top of the README from that capture, run:

```sh
nix develop --command just marketing-banner
```

This combines the full window with the [app icon](../assets/icon/radar.svg),
the Radar wordmark and the background in [`assets/marketing/`](../assets/marketing/)
and writes `radar-banner.png` there.
It does not retake the screenshot. To preview an alternate capture without
changing the README image, use `just marketing-banner "/tmp/Radar demo.png" "/tmp/banner.png"`
inside the dev shell.

## Runtime troubleshooting

- **No Wayland session:** verify `WAYLAND_DISPLAY` and `XDG_RUNTIME_DIR` from a
  terminal in your Wayland desktop. Xwayland is intentionally unsupported.
  For SSH/CI use `just smoke` instead of inventing a display value.
- **GPU startup trouble:** verify the host's Vulkan/graphics driver installation
  and Wayland session, then retry. On NixOS keep `hardware.graphics.enable` and
  the appropriate vendor driver enabled. On other distributions, `nix develop`
  adds the pinned Mesa hardware drivers to Vulkan discovery unless you set
  `VK_DRIVER_FILES`, `VK_ICD_FILENAMES` or `VK_ADD_DRIVER_FILES`. Clear stale
  overrides (including `ICED_BACKEND` and `WGPU_BACKEND`) before re-entering the
  shell and run `just smoke-gpu` to check the GPU. Proprietary drivers still need
  a working host setup. The installed wrapper supplies loaders, not a
  machine-specific graphics driver. There is no application software fallback.
- **No Vulkan adapter for tests:** run `just test` inside `nix develop` to select
  the pinned CPU driver, or use `scripts/test-renderer.sh` for a focused Cargo
  command. Do not export its ICD selection in your normal desktop environment.
- **Missing native library or linker:** re-enter `nix develop`. A raw
  `target/debug/radar` is intended to run inside the dev environment. Use the
  wrapped `nix run` / `result/bin/radar` outside it.
- **Fonts:** the shell and package provide a fontconfig fallback containing
  DejaVu and normal system/user font directories. The package preserves an
  explicitly supplied `FONTCONFIG_FILE`.
- **Unexpected rebuild:** check changes to the compiler, features, profile,
  `RUSTFLAGS`, target triple, linker configuration and environment before cleaning.
  Reopening the same pinned shell alone should not require recompilation.
- **Smoke timeout:** rerun `just smoke` and inspect its printed app/Weston logs.
  Test `just smoke-gpu` separately to distinguish CPU-driver/window plumbing from
  the host GPU stack. A Lavapipe check passing does not certify the host GPU.

## Where to look

- [`radar-core`](../crates/radar-core/src/) handles persistence, OAuth, the
  [Responses transport](responses-websocket.md), the agent loop and
  [code mode](code-mode.md). [`radar-app`](../crates/radar-app/src/) handles the
  iced UI and desktop integration. [`browser/host.cc`](../browser/host.cc) runs
  CEF in a separate process; see [browser setup and checks](browser.md#packaging-and-checks).
- [Architecture decisions](adr/README.md) explain failure modes that span
  components. See [performance diagnostics](performance.md) for send and
  switch tracing, rendering workloads and offline benchmarks.
- For UI changes, see the shared controls in [theme.rs](../crates/radar-app/src/theme.rs)
  and [scrollbar.rs](../crates/radar-app/src/scrollbar.rs). The vertical
  scrollbar reserves a gutter even when content fits, so row hit targets and
  backgrounds can stay aligned as the content grows.
- To update the browser engine for Nix and AppImage, follow the
  [CEF update skill](../.agents/skills/update-cef/SKILL.md).
- To update the model catalog, follow the
  [model-update skill](../.agents/skills/update-openai-models/SKILL.md).

## Runtime dependencies

Audio and video inspection runs FFmpeg’s `ffprobe` under `timeout` from `RADAR_MEDIA_TOOLS` (Nix shell
and package) or `PATH` (install FFmpeg and coreutils on the AppImage host).
Dictation uses PipeWire’s `pw-record`; playback pipes `ffmpeg` into `pw-play`.
MP3 export uses FFmpeg's `libmp3lame` encoder. These use the same directory or
`PATH`. The Nix shell and package supply the executables; AppImage users need
them on the host.
PDF previews run Poppler’s `pdfinfo` and `pdftoppm` from `RADAR_PDF_TOOLS`
(the packaged tool directory; otherwise resolved on `PATH`). The Nix package and dev shell supply both tools.
The AppImage uses the host’s Poppler installation, including its matching fonts
and CMap data, and does not change the agent shell’s tool or library paths.

Radar opens external links and files with the desktop’s `gio open`, falling back
to `xdg-open`. **Open in file manager** instead queries `xdg-mime` for the
`inode/directory` default and passes that desktop ID to `gtk-launch` or
`gtk4-launch`. If unavailable or unsuccessful, it uses the session bus’s
`org.freedesktop.FileManager1` service. The Nix wrapper provides Git,
`gtk-launch`, and `xdg-utils` (including `xdg-open` and `xdg-mime`). The desktop provides
the portal for the optional folder chooser. Manual path entry needs no portal.

The Wayland app ID, desktop entry and icon name are all `radar`.
[`assets/icon/radar.svg`](../assets/icon/radar.svg) is the source for the welcome
screen, sign-in page, README banner and desktop icons. Nix installs the SVG
and renders PNG sizes with librsvg, including the 512 px AppImage icon.
