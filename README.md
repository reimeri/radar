![Radar coding agent with a staged session open](assets/marketing/radar-banner.png)

Radar is a Linux only coding agent harness made for OpenAI models. It was created because the
codex CLI is limited by the terminal and the ChatGPT desktop app is slow garbage.

## Features

Radar generally aims to support all the features of codex and generally follows similar implementation approach.

- Native rust executable (uses [iced](https://github.com/iced-rs/iced) under the hood)
  - Extremely fast
  - Light on system resources
- Short base instructions
- Code mode with essential tools
  - [Shell and file editing](docs/code-mode.md)
  - [Async questionnaires](docs/questionnaires.md)
  - Image viewing and generation
  - [Video analysis](docs/images.md#video-analysis) with Astra
  - [Sound generation and playback](docs/images.md#sound-generation)
  - Web search
  - [Integrated web browser](docs/browser.md)
  - [Subagents](docs/subagents.md)
- [File tags](docs/file-tags.md) and [pasted or dropped attachments](docs/images.md#attach-files-to-chat)
- Voice dictation
- [Next-message predictions](docs/responses-websocket.md#next-message-predictions) (Tab to accept, Esc to dismiss)
- Spell checking
- Markdown and LaTeX rendering, with syntax highlighting for language-tagged code blocks
- [File previews](docs/file-previews.md) for audio, PDF, text/code, Markdown, images, SVG, and CSV
- Image rendering from local and remote files
- [Git worktrees](docs/adr/0003-workspace.md#git-status-and-worktrees) for parallel sessions
- Skill support
- Durable sessions which allow resuming even after a crash

## Install

Radar requires x86_64 Linux and a Wayland desktop.

### AppImage

Download the `.AppImage` from [GitHub Releases](https://github.com/reimeri/radar/releases).
In the download directory, run following to launch the app:

```sh
chmod +x Radar-*-x86_64.AppImage
./Radar-*-x86_64.AppImage
```

Install FFmpeg (`ffprobe`, `ffmpeg`) for media analysis and playback, coreutils
(`timeout`) for analysis, and PipeWire tools (`pw-play`, `pw-record`) for playback and dictation.
For PDF previews, the AppImage uses the system’s Poppler utilities
(`poppler-utils` on Debian/Ubuntu/Fedora, `poppler` on Arch).

### Nix

With [Nix](https://nixos.org/download/) installed, run this command to install
Radar from GitHub into your user profile (no clone needed):

```sh
nix --extra-experimental-features 'nix-command flakes' profile add github:reimeri/radar
```

Launch **Radar** from the desktop menu or run `radar` in a terminal.

<details>
<summary>Declaratively in the NixOS configuration</summary>

For a declarative NixOS install, add Radar as an input and package in your system flake (replace `hostname` with your configuration name):

```nix
{
  inputs.radar = {
     url = "github:reimeri/radar";
     inputs.nixpkgs.follows = "nixpkgs";
  };

  outputs = { nixpkgs, radar, ... }: {
    nixosConfigurations.hostname = nixpkgs.lib.nixosSystem {
      system = "x86_64-linux";
      modules = [
        ./configuration.nix
        ({ pkgs, ... }: {
          environment.systemPackages = [
            radar.packages.${pkgs.system}.default
          ];
        })
      ];
    };
  };
}
```

</details>

## Directories & Configuration

Radar stores state under `$XDG_CONFIG_HOME/radar` (default `~/.config/radar`):

| Path                              | Contents                                                                                   |
| --------------------------------- | ------------------------------------------------------------------------------------------ |
| `settings.json`                   | Projects, favorites, layout and defaults                                                   |
| `browser/`                        | CEF state and per-project browser profiles (cookies and site storage)                      |
| `worktrees/`                      | Radar-managed Git worktrees, grouped by repository; not a disposable cache                 |
| `sessions.sqlite3`                | Project notes, sessions, drafts, transcripts, provider context, forks and subagent results |
| `note-images/`                    | Project-owned pasted originals and thumbnails, independent of chat attachments             |
| `media/`, `attachments/`          | Saved tool media and snapshots of files attached to prompts                                |
| `auth.json`, `image-api-key.json` | OAuth credentials and the optional image API key                                           |
| `instance.lock`                   | Prevents concurrent writes by two app instances                                            |

