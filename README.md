# Kaggle Studio

A fast, native **macOS** multi-account **Kaggle Menu Bar Monitor**, **Desktop Studio App**, and **CLI (`kag`)** written in **Rust** (`objc2` + `AppKit` + `WebKit` + `tokio`).

Manage multiple Kaggle accounts, track weekly GPU/TPU quotas and live running kernels, switch between isolated logged-in Kaggle web sessions in one window, launch runs on competition-exclusive accelerators (e.g. **RTX PRO 6000**, **H100**, **L4x4**) with automatic secondary-competition data bridging, share/stop notebooks invisibly in the background, and auto-capture artifacts before auto-deleting runs.

---

## Features

### Menu Bar Monitor (`Kaggle Studio --background`)
- Live GPU/TPU remaining & reserved quota bars and 1-second running kernel timers across all configured accounts.
- **3 live themes** (instant switch, no restart): `Kaggle Dark`, `Obsidian`, and `Light`.
- **Drag-and-drop** account cards to reorder accounts (synced immediately across Monitor, Studio, `⌘1`–`⌘9`, and `kag`).
- Built-in credential vault: imported `kaggle.json` files are copied to `~/.config/kaggle-bar/credentials/` (`0600`), so macOS never prompts for `Downloads` access again.
- Optional LaunchAgent autostart (`Launch at Login`).

### Kaggle Studio Desktop Window
- Native macOS WebKit workspace with **isolated `WKWebsiteDataStore` profiles per account** and automatic cookie vault backup/restore (`~/.config/kaggle-bar/cookies/`).
- **2 Kaggle-matched themes**: `Kaggle Dark` and `Light` with 1-click toggle.
- Collapsible sidebar (`⌘B`), keyboard account switching (`⌘1`–`⌘9`), standard browser navigation (`⌘[`, `⌘]`, `⌘R`), and deep links (`kagglestudio://open?account=...&url=...`).

### Multi-Account Rust CLI (`kag` / `kaggle-studio`)
- **Monitoring:** `kag status [--json]`, `kag running`, `kag quota`, `kag accounts list|add|remove|default`, `kag theme`.
- **Competition-Exclusive Accelerators:**
  - `kag competitions accelerators <comp-slug>` — auto-detects exclusive accelerators (e.g. `NvidiaRtxPro6000`) from recent competition kernels.
  - `kag -a <acc> kernels run <script.py|nb.ipynb> -c <comp> --accelerator auto` — one-shot push & run (automatically sets `enableInternet: false` for exclusive accelerators).
- **Automatic Secondary Competition Data Bridge:**
  - Kaggle disables competition-exclusive accelerators when `>1` competition dataset is attached.
  - Passing `--data-competition <comp2>` (or multiple `-c` flags) automatically launches/reuses a private **CPU bridge notebook** (`<owner>/comp-data-<comp2>`) that copies `<comp2>` files into `/kaggle/working/` and mounts it as a `kernel_sources` input (`/kaggle/input/comp-data-<comp2>/`), keeping `competitionDataSources` strictly to the ONE accelerator competition.
  - Standalone command: `kag -a <acc> competitions bridge <comp-slug> [--rebuild]`.
- **Auto-Delete & Artifact Capture ("Leave No Traces"):**
  - `--auto-delete after-finish` or `--auto-delete 5m` (plus `--save-dir <dir>`): captures `status.json`, `logs.txt`, and `output/*` locally before deleting the kernel via Kaggle's `DeleteKernel` API.
  - Manual: `kag -a <acc> kernels delete <owner>/<slug> [--save-dir <dir>]`.
- **Invisible Headless Automation (via `~/.config/kaggle-bar/studio.sock`):**
  - `kag kernels share <owner>/<slug> --group <slug> --role writer`
  - `kag kernels stop <owner>/<slug>` (native `CancelKernelSession` + headless WebKit fallback)
- **Dataset & Group Sharing:** `kag datasets share|unshare`, `kag groups <slug>`.
- **Full Kaggle CLI Pass-Through:** any other `competitions|datasets|kernels|models` subcommand falls back to Python Kaggle CLI with isolated per-account credentials.

---

## Architecture

```text
kaggle-studio-rs/
├── Cargo.toml
├── build.sh                     # Builds release binaries, generates AppIcon.icns, bundles & codesigns .app
├── install.sh                   # Installs /Applications/Kaggle Studio.app and ~/.local/bin/{kag,kaggle-studio}
├── assets/
│   ├── Info.plist
│   └── make_icon.swift
├── skills/
│   └── kaggle-studio/
│       └── SKILL.md             # Agent skill for Antigravity / Claude Code / Codex / Cursor
└── crates/
    ├── kaggle-core/             # Shared config, credential vault, themes, pooled async Kaggle API client
    ├── kag-cli/                 # Native Rust CLI (`kag`) + cleanup worker + Python CLI pass-through
    └── kaggle-studio-app/       # Native macOS AppKit/WebKit app (`KaggleStudio`) + IPC daemon
```

---

## Requirements

- macOS 14.0+ (Apple Silicon / Intel) with Xcode Command Line Tools (`swift`, `codesign`)
- Rust toolchain (`rustc` / `cargo` 1.80+)
- *(Optional)* Python `kaggle` CLI (e.g. `uv tool install kaggle`) for pass-through subcommands not natively implemented in Rust. Set `KAG_PYTHON` to override the Python binary path.

---

## Build & Install

```bash
git clone https://github.com/aristophanivan/kaggle-studio-app.git
cd kaggle-studio-app
./install.sh
```

Make sure `~/.local/bin` is in your `PATH`, then add your first account:

```bash
kag accounts add ~/Downloads/kaggle.json
kag status
```

To start the menu bar monitor in the background:

```bash
open -g -a "/Applications/Kaggle Studio.app" --args --background
```

---

## Quick CLI Examples

```bash
# Check quotas and running kernels across all accounts
kag status
kag status --json

# Detect competition-exclusive accelerators
kag competitions accelerators generalist-gaming-agent

# Run a script on the competition's exclusive GPU with a 2nd competition bridged via CPU output
# and auto-delete with full local artifact capture once finished
kag -a 1 kernels run train.py \
  --competition generalist-gaming-agent \
  --data-competition name-that-llm \
  --accelerator auto \
  --auto-delete after-finish \
  --save-dir ./runs/exp1

# Share a notebook or dataset with a Kaggle group
kag kernels share owner/my-notebook --group my-team --role writer
kag datasets share owner/my-dataset --group my-team --role reader

# Stop or delete a notebook
kag kernels stop owner/my-notebook
kag kernels delete owner/my-notebook --save-dir ./saved_run

# Switch UI themes live
kag theme monitor obsidian
kag theme studio light
```

---

## Agent Skill

An AI agent skill is included at [`skills/kaggle-studio/SKILL.md`](skills/kaggle-studio/SKILL.md) so coding agents (Antigravity, Claude Code, Codex, etc.) can automatically check quotas, pick free accounts, launch competition-accelerator runs with CPU data bridging, share/stop notebooks, and auto-delete with artifact capture.

```bash
# Example: install globally for Antigravity
mkdir -p ~/.gemini/config/skills/kaggle-studio
cp skills/kaggle-studio/SKILL.md ~/.gemini/config/skills/kaggle-studio/SKILL.md
```

---

## License

MIT — see [LICENSE](LICENSE).
