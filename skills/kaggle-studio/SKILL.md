---
name: kaggle-studio
description: >-
  Operate Kaggle across multiple accounts using the native Rust `kag` / `kaggle-studio` CLI
  and background Kaggle Studio app (`/Applications/Kaggle Studio.app`). Use whenever the user
  asks to check Kaggle GPU/TPU quotas or running kernels, pick an account with free quota,
  launch notebooks on competition-exclusive accelerators (e.g. RTX PRO 6000 / H100 / L4x4) with
  optional secondary competition data bridging, schedule auto-delete with artifact capture,
  push/pull/stop/delete/share notebooks, share datasets with a group, download competition
  data, submit predictions, switch app themes, or manage Kaggle accounts.
---

# Kaggle Studio Multi-Account CLI (`kag`)

Use `kag` (native Rust binary, alias `kaggle-studio`, installed at `~/.local/bin/kag`) instead of raw `kaggle` for **all** Kaggle operations. Raw `kaggle` reads `~/.kaggle/access_token` first and silently ignores `KAGGLE_USERNAME`/`KAGGLE_KEY` env vars; `kag` isolates credentials per account using `~/.config/kaggle-bar/accounts.json` and copies every imported `kaggle.json` into `~/.config/kaggle-bar/credentials/` (`0600`) shared with `/Applications/Kaggle Studio.app` (zero `~/Downloads` access after import).

> **Sandbox note:** Commands hitting `api.kaggle.com` or `~/.config/kaggle-bar/studio.sock` require network/local-socket access.

---

## 1. Check Quotas, Running Kernels & Manage Accounts

Always check `kag status` first before launching GPU jobs so you pick an account with remaining GPU quota:

```bash
kag status --json          # Full JSON: quota (gpu/tpu remaining, refresh_time) + active_kernels
kag status                 # Human-readable summary across all accounts
kag running [--json]       # Only currently RUNNING / QUEUED kernels
kag quota [--json]         # Only GPU/TPU quota stats
```

Account selector `-a` / `--account` accepts:
- **1-based index**: `-a 1`, `-a 2`, `-a 3` (matches Studio/Monitor drag-and-drop order)
- **Username or prefix**: `-a alice`, `-a bob`
- **Filename / label**: `-a kaggle.json`, `-a work.json`

Manage configured accounts & app themes (synced live with `/Applications/Kaggle Studio.app`):
```bash
kag accounts list [--json]
kag accounts add /path/to/kaggle.json [--label custom-name]  # Copies into ~/.config/kaggle-bar/credentials/
kag accounts remove <name_or_index>                           # Works even for the last account; deletes vault copy
kag accounts default <name_or_index>
kag which                                                     # Show current default account
kag theme                                                     # Show current Monitor & Studio themes
kag theme monitor <obsidian|kaggle|light>                     # 3 themes in Monitor (live, no restart)
kag theme studio <kaggle|light>                               # 2 themes in Studio (live, no restart)
```

---

## 2. Competition-Exclusive Accelerators & Automatic Data Bridge

Some Kaggle competitions grant exclusive high-end accelerators (e.g. `NvidiaRtxPro6000`, `NvidiaH100`, `NvidiaL4x4`) when a notebook attaches that competition's dataset.

> **CRITICAL RULE & AUTOMATIC DATA BRIDGE:** **NEVER attach two competition datasets directly at the same time** (`competition_sources.len() > 1`), because Kaggle disables competition-exclusive accelerators when >1 competition is attached.
> Whenever you need data from a **second competition** while running on the **first competition's accelerator**, pass `--data-competition <data-comp>` (or list the accelerator competition first): `kag` automatically launches or reuses a private **CPU bridge notebook** (`<owner>/comp-data-<data-comp>`) that copies the 2nd competition's files into `/kaggle/working`, waits for `COMPLETE`, and mounts that bridge notebook as a `kernel_sources` input (`/kaggle/input/comp-data-<data-comp>/`) while keeping `competitionDataSources` strictly to the ONE accelerator competition.
> Note: Competition-exclusive accelerators automatically disable internet (`enableInternet: false`) unless `--internet` is explicitly passed.

```bash
# 1. Inspect available accelerators for a competition (fast parallel API probe)
kag competitions accelerators <competition-slug> [--json]
# Example: kag competitions accelerators generalist-gaming-agent  -> detects NvidiaRtxPro6000

# 2. One-shot push & run on competition A's accelerator (+ optional 2nd competition via CPU bridge)
kag -a <acc> kernels run <script.py|notebook.ipynb> \
  --competition <accel-comp> \
  --data-competition <data-comp> \
  --accelerator auto \
  --dataset <owner/extra-ds> \
  --share-group <group-slug> \
  --auto-delete after-finish \
  --save-dir ./run_artifacts

# Accelerator aliases: auto, pro6000, h100, l4x4, l4, a100, t4, t4x2, tpu (or exact shape e.g. NvidiaRtxPro6000)

# 3. Build/reuse a CPU competition data-bridge notebook standalone:
kag -a <acc> competitions bridge <data-comp> [--rebuild] [--share-group <group-slug>] [--dry-run]

# 4. Override competition/accelerator on an existing kernel-metadata.json directory:
kag -a <acc> kernels push -p <dir> -c <accel-comp> [--data-competition <data-comp>] --accelerator auto [--auto-delete 5m|after-finish] [--dry-run]
```

Use `--dry-run` first whenever verifying the resolved `machineShape`, `competitionDataSources`, `kernelDataSources`, and `datasetDataSources` before launching a run.

---

## 3. Clean-Up / Auto-Delete ("Leave No Traces")

Both `kag kernels run` and `kag kernels push` support automatic artifact capture followed by kernel deletion via Kaggle's native `DeleteKernel` API:

```bash
# Delete immediately (optionally downloading logs, status, and output files first)
kag -a <acc> kernels delete <owner>/<slug> [--save-dir ./saved_run]

# Auto-delete after kernel finishes (waits for COMPLETE/ERROR/CANCELLED,
# downloads status.json + logs.txt + output/* into --save-dir, then deletes the kernel on Kaggle)
kag -a <acc> kernels run train.py -c <comp> --accelerator auto --auto-delete after-finish --save-dir ./runs/exp1

# Auto-delete after a fixed timer (e.g. 5m, 300s, 1h):
# captures artifacts as soon as the run finishes (or stops the run if still active at deadline), then deletes it
kag -a <acc> kernels run test.py -c <comp> --accelerator auto --auto-delete 5m --save-dir ./runs/test1
```

Default `--save-dir` when `--auto-delete` is enabled is `~/.config/kaggle-bar/runs/<slug>/` (also stores `cleanup.log`). Pass `--no-save` to skip artifact download before deletion.

---

## 4. Run, Monitor, Share & Stop Notebooks

```bash
# List your own kernels / shared notebooks
kag -a <acc> kernels list --mine --sort-by dateRun
kag kernels shared [-a <acc>] [--json]

# Standard kernel operations
kag -a <acc> kernels init -p <dir>
kag -a <acc> kernels status <owner>/<slug> [--json]
kag -a <acc> kernels logs <owner>/<slug>
kag -a <acc> kernels output <owner>/<slug> -p <out_dir>
kag -a <acc> kernels pull <owner>/<slug> -p <dir> -m
```

### Invisible Background Automation (Share & Stop)

Kaggle's public v1 API does not support notebook sharing or stopping batch runs by slug alone. `kag` delegates these actions to an invisible offscreen `WKWebView` inside `Kaggle Studio --background` over `~/.config/kaggle-bar/studio.sock` (auto-starts silently if not running; shows no window and moves no cursor):

```bash
# Share a notebook with a group, all configured accounts, or a specific user
kag kernels share <owner>/<slug> --group <group-slug> --role writer
kag kernels share <owner>/<slug> --all-accounts --role reader
kag kernels share <owner>/<slug> --user <username> --role writer
kag kernels share <owner>/<slug> --group <group-slug> --dry-run

# Stop / cancel a queued (not-yet-started) or running kernel session
kag kernels cancel <owner>/<slug>                 # Alias: kag kernels stop <owner>/<slug>
kag kernels cancel <owner>/<slug> --dry-run       # Resolve session IDs without cancelling
kag kernels cancel <owner>/<slug> --session-id <id>

# Bulk cancel all active + queued kernels on one account or across all accounts
kag -a <acc> kernels cancel --all [--dry-run] [--json]
kag kernels cancel --all-accounts [--dry-run] [--json]

# Cancel only QUEUED / not-yet-started kernels
kag -a <acc> kernels cancel --queued [--dry-run]
kag kernels cancel --queued --all-accounts [--dry-run]
```

**Requirement for invisible web actions:** The owner account must have been signed into `Kaggle Studio` once (cookies live in `~/Library/WebKit/com.ivan.kagglestudio/WebsiteDataStore/` with automatic backup in `~/.config/kaggle-bar/cookies/`). If `kag` reports that the web session is not signed in, open the account tab via `kag open <acc>`.

---

## 5. Share Datasets, Groups & Pass-Through CLI

```bash
# Share / unshare datasets via native API (auto-resolves owner account from <owner>/<slug>)
kag datasets share <owner>/<dataset-slug> --group <group-slug> --role writer
kag datasets share <owner>/<dataset-slug> --all-accounts --role writer
kag datasets unshare <owner>/<dataset-slug> --group <group-slug>

# Inspect group members
kag -a <acc> groups <group-slug> [--json]

# Competitions, datasets, models (native fast commands + full Kaggle CLI pass-through)
kag -a <acc> competitions list
kag -a <acc> competitions files -c <comp>
kag -a <acc> competitions download -c <comp> -p <dir>
kag -a <acc> competitions submit -c <comp> -f <submission.csv> -m "description"
kag -a <acc> competitions submissions -c <comp>
kag -a <acc> competitions leaderboard -c <comp>

# Autonomous public-kernel scanner & auto-submitter (pure CLI, no agent needed)
# Scans public kernels on entered competitions; if a public kernel beats the account's best LB score,
# clones it to the account, runs it, waits for completion, and submits the output automatically.
kag -a <acc> autosubmit -c <comp> [-c <comp2>] [--watch 30m] [--dry-run] [--json]
kag -a <acc> autosubmit --all-entered [--watch 30m] [--min-delta 0.001] [--no-submit]

# Open visible Kaggle Studio window directly on an account / URL
kag open <acc>
kag open <acc> https://www.kaggle.com/code/<owner>/<slug>
```

---

## 6. Cross-Account Training Pattern

1. Run `kag status --json` and pick an account with sufficient `remaining_seconds` and no conflicting active run.
2. Share required input datasets with your team group (`kag datasets share <owner>/<ds> --group <group-slug> --role reader`).
3. If using a competition-exclusive accelerator (e.g. `NvidiaRtxPro6000`), verify with `kag competitions accelerators <comp>` and launch via `kag -a <chosen> kernels run <script> -c <accel-comp> [--data-competition <data-comp>] --accelerator auto --dataset ... [--auto-delete after-finish --save-dir <dir>]`.
4. Optionally share the notebook with your group (`--share-group <group-slug>` or `kag kernels share ...`) and monitor with `kag status` / `kag kernels logs`.
