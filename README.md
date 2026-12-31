<div align="center">

# Find Files

**Instant, Spotlight-style file and folder search for Windows 11.**

[![Download v2.11.4](https://img.shields.io/badge/Download-v2.11.4-0A6B5C?style=for-the-badge&logo=windows11&logoColor=white)](https://github.com/adiboioioi/find-files/releases/tag/v2.11.4)
[![CI Status](https://img.shields.io/github/actions/workflow/status/adiboioioi/find-files/ci.yml?branch=main&style=for-the-badge&label=CI&logo=githubactions&logoColor=white&color=141A16)](https://github.com/adiboioioi/find-files/actions/workflows/ci.yml)
![Portable 1.06 MiB](https://img.shields.io/badge/Portable-1.06%20MiB-0A6B5C?style=for-the-badge)
![License MIT](https://img.shields.io/badge/License-MIT-24292F?style=for-the-badge)

**[Download v2.11.4](https://github.com/adiboioioi/find-files/releases/tag/v2.11.4)** · [Screenshots](#screenshots) · [Highlights](#highlights) · [Performance](#performance--memory-usage) · [Shortcuts](#keyboard-shortcuts) · [Report a bug](https://github.com/adiboioioi/find-files/issues/new?template=bug_report.yml)

*Lightweight single executable with zero extra runtime dependencies. No sign-in, telemetry, or internet required.*

</div>

---

## Screenshots

<p align="center">
  <img src="docs/screenshots/search.png" alt="Find Files search popup with grouped results and file preview" width="680">
</p>

<p align="center">
  <img src="docs/screenshots/search-empty.png" alt="Compact floating search bar" width="680">
</p>

<p align="center">
  <img src="docs/screenshots/settings.png" alt="Find Files settings page" width="680">
</p>

---

## Highlights

- **Instant results:** Finds files and folders across your local drives in milliseconds, even with over a million indexed items.
- **Typo tolerant:** Still finds what you meant when you mistype — for example, `tax inovice` matches `Taxes\invoice.pdf`.
- **Clean Spotlight layout:** Compact floating bar that expands downward as you type, grouped into **Top Hit**, **Folders**, and **Files** with a live preview pane.
- **Always up to date:** Watches local fixed and removable drives for changes and saves a local index so restarts are ready in under 2 seconds.
- **Keyboard-first:** Navigate, preview, open, or jump straight to File Explorer without touching the mouse.
- **Stays out of your way:** Lives quietly in the system tray and dismisses automatically when you press `Esc`, click outside, or switch to another app.
- **100% local & private:** No cloud sync, no accounts, no telemetry, and no internet connection required.
- **Portable single file:** Download and run — no installer, no background service, and no separate runtime needed.

---

## Performance & Memory Usage

Benchmarked on one Windows 11 laptop (Core i7-13650HX, 32 GB RAM, two NTFS drives) across **all three laptop zones** (`C:\Users`, `C:\` outside `Users`, and `D:\`). **Find Files v2.11.4 beat Windows Search on median latency in every query category — and delivered `33×` to `>301×` faster keystroke-to-result latency than File Explorer across `C:\Users`, `C:\`, and `D:\`.**

*Note: Find Files searches a pre-built in-memory index of filenames and parent paths (with typo tolerance). File Explorer starting at `C:\` or `D:\` also crawls unindexed folders live and inspects file contents.*

### 1. Keyboard input to visible results (UI — `C:\Users`, `C:\`, and `D:\`)

Real `SendInput` typing into a focused search box (`15 s` timeout per trial; 3 rotated rounds × 3 real filenames per scope = 9 trials per engine per scope). Find Files always searched its full **`1,176,925`-entry `C:\`+`D:\` index**.

| Scope | App | Hits | Final-key median | Final-key P95 | First-key median |
|---|---|---:|---:|---:|---:|
| **`C:\Users`** *(WS-indexed)* | **Find Files v2.11.4** | **9/9** | **39.73 ms** | **75.23 ms** | **48.79 ms** |
| **`C:\Users`** *(WS-indexed)* | File Explorer | 9/9 | 1,312.43 ms | 3,359.11 ms | 1,315.25 ms |
| **`C:\`** *(whole drive)* | **Find Files v2.11.4** | **9/9** | **49.69 ms** | **62.46 ms** | **61.11 ms** |
| **`C:\`** *(whole drive)* | File Explorer | **0/9** | **> 15,000 ms** *(all timed out)* | > 15,000 ms | > 15,000 ms |
| **`D:\`** *(second drive, unindexed)* | **Find Files v2.11.4** | 6/9\* | **51.10 ms** | — | **63.57 ms** |
| **`D:\`** *(second drive, unindexed)* | File Explorer | 9/9 | 3,766.22 ms | 3,796.19 ms | 3,770.00 ms |

*\*On `D:\`, Find Files hit `6/6` for the two unique `D:\` filenames; the third (`telemetry.db`, used to replace a hidden temp dir) had a higher-ranked duplicate elsewhere on the laptop at row 0.*

### 2. Whole-laptop native engine (`C:\` + `D:\`, same Rust process & clock)

One optimized Rust process timed Find Files Full (`1,176,925` entries: `C:\Users` `741,475`, `C:\` other `344,391`, `D:\` `91,059`) vs. Windows Search native OLE DB (`1` warm-up + `4` rotated/alternating passes).

| Category | Find Files Full (`C:\`+`D:\`) | Windows Search (Native OLE DB) |
|---|---:|---:|
| **Exact · `C:\Users`** (`60` calls) | **9.89 ms** p50 / **12.46** p95 (**60/60**) | 13.74 ms p50 / 15.64 p95 (`=`, 60/60) |
| **Exact · `C:\` outside `Users`** (`120` calls) | **9.49 ms** p50 / **12.70** p95 (**120/120**) | 12.16 ms p50 / 14.31 p95 (`=`, **0/120**) |
| **Exact · `D:\`** (`120` calls) | **8.30 ms** p50 / **11.67** p95 (**120/120**) | 11.91 ms p50 / 13.86 p95 (`=`, **0/120**) |
| **Partial / substring** (`32` calls) | **6.10 ms** p50 / **9.62** p95 (**32/32**) | Prefix: 22.41 / 99.67 ms · Substr: 282.74 / 3,746.42 ms (32/32) |
| **Typo (1-edit)** (`24` calls) | **12.68 ms** p50 / **17.91** p95 (**24/24**) | Prefix: 13.74 ms (**0/24**) · Substr: 241.91 ms (**0/24**) |

### 3. Real-world stress test (~1.175M entries)

| Stress test | Result | Memory / handles |
|---|---|---|
| **Cold start / load / save / rescan** | Load **1.52 s** · Save **0.69 s** (`273.6 MiB`) · Full scan **23.34 s** (`1,175,351` entries, `98` denied) | Peak **158.02 MiB** WS |
| **Search storm (1,000 queries)** | **8.22 s** (**121.7 q/s**) · p50 **7.75 ms** · p95 **16.76 ms** · p99 **18.31 ms** · max **20.44 ms** | WS `+1.07 MiB`, PM `+0.95 MiB` (flat after #400), peak `207.44 MiB` |
| **Live churn (2,000 files, 20 dirs)** | Create **2,000/2,000** (**42.7 ms** catch-up after `808.9 ms` I/O, 75 concurrent searches) · Rename **500/500** (`0` old left, **111.9 ms**) · Delete **0** left (**167.4 ms**) | PM **`+0.00 MiB`** (`174.60 → 174.60 MiB`) |
| **60 s tray idle soak (`v2.11.4.exe`)** | CPU **`0.016 s` (0.03%)**, **`475K cycles/s`** · Read **`0` ops** · Write **`0` ops / `0 B`** | WS `−0.01 MiB`, PM `−0.03 MiB`, GDI **`28 (+0)`**, USER **`29 (+0)`** |

### What changed in v2.11.4

The 60-second tray idle soak exposed an issue in `v2.11.3`: ordinary background Windows file activity marked the index dirty and triggered a full rewrite of the `273.6 MiB` `index.bin` every 30 seconds (**`547.6 MiB/min`**, `~32 GiB/hr` of background SSD writes, `44.7M cycles/s`). `v2.11.4` raises the background dirty-save interval to **15 minutes** (reset on the first dirty change using fresh `Instant::now()`), guards shutdown flushes with `!rescan`, and flushes cleanly on tray exit and Windows sign-out/restart (`WM_ENDSESSION`):

| 60 s tray idle soak metric | v2.11.3 (30 s save) | v2.11.4 (15 min save) | Change |
|---|---:|---:|---:|
| Disk writes | +547.6 MiB (`2,192` ops) | **0 B (`0` ops)** | **−100%** |
| CPU time | +0.906 s (`1.51%` of 1 core) | **0.016 s (`0.03%`)** | **−98%** |
| CPU cycles / s | 44,663,208 | **474,679** | **94× lower** |

<details>
<summary>Methodology, scope notes, and limitations</summary>

- **Hardware & OS:** Windows 11 Home x64 build 26300, Intel Core i7-13650HX, 32 GB RAM, `C:\` and `D:\` NTFS.
- **Whole-laptop scope:** `WSearch` was enabled (`Running`) and crawling `C:\Users` (`queued=0/191816/0`; default Windows rules exclude `C:\` outside `Users` and all of `D:\`, so `0/120` hits on both). Find Files indexed `1,176,925` entries across both `C:\` and `D:\` in `9.11 s`.
- **Previous matched-scope test (`C:\Users` only):** In a separate `741,277`-entry matched-scope run, Find Files scored `4.26 ms` p50 vs. `7.91 ms` Windows Search on exact filenames, `3.53 ms` vs. `14.06/239.45 ms` on partial, `6.39 ms` vs. `1,813.80 ms` on multi-word path+name (`30/36` target hits; one dense query returned 100 matches past page 1), and `6.55 ms` (`36/36`) vs. `0/36` on typos.
- **Previous `49/50` miss resolved:** An audit of the top 2,000 Windows Search `C:` rows (`599` eligible) found **`0` rows hidden by `.git` / `CMakeFiles` / `$Recycle.Bin` filters** in that snapshot and **`1` missing entry** consistent with Find Files' safety skip on reparse-point directories. All `50/50` sampled visible `C:\Users` paths appeared on page 1 (`max_page = 1`).
- **UI benchmark notes:** Find Files measured real `SendInput` keystrokes until exact target path appeared at `LB_GETTEXT` row 0; File Explorer measured real `SendInput` keystrokes + `Enter` until the target filename matched calibrated screen pixels (`≥90%` text-mask overlap) and verified via `Shell.Application`. All 6 Explorer templates calibrated cleanly (`ink 218–417`). Explorer timed out on all `9/9` whole-drive `C:\` trials (`>15 s`).
- **Stress notes:** Parts 1–3 ran on `v2.11.3` (identical search, scan, and watcher core); Part 4 was re-verified on the final rebuilt `v2.11.4.exe --tray` after 25 s settle. Cold scan time varies with disk cache state (`9.1 s` warm vs. `23.3 s` fresh-process stress run).
- **Limits:** Single-machine test. File Explorer also searches unindexed folders and file contents, which Find Files intentionally does not index. Raw paths and usernames are excluded from all published CSVs and reports.

</details>

---

## Keyboard Shortcuts

| Shortcut | Action |
|---|---|
| `Ctrl+Alt+Space` | Show or hide Find Files (customizable in **Settings**) |
| `↑` / `↓` | Move through results |
| `Enter` | Open the selected file or folder |
| `F3` / `Shift+F3` | Next / previous page of 100 results (v2.11.3) |
| `Ctrl+Enter` | Show the selected item in File Explorer |
| `Ctrl+,` | Open **Settings** |
| `Ctrl+S` | Save **Settings** |
| `Esc` | Hide the popup (or return from **Settings**) |

---

## Getting Started

1. Download **`FindFiles-v2.11.4.exe`** from the [Releases](https://github.com/adiboioioi/find-files/releases) page.
2. Run it — Find Files opens immediately and starts building your local index.
3. Click outside or press `Esc` to tuck it into the system tray. Use **Exit** from the tray icon menu to close it completely.

> **Windows SmartScreen note:** This build is currently unsigned, so Windows may show *"Windows protected your PC"* on first launch. Click **More info → Run anyway** if you trust the download, and verify the file using the published SHA-256 checksum.

### Updating & Managing Settings

- Exit the old version from the system tray before running a newer executable.
- Open **Settings** (`Ctrl+,` or tray menu) to record a custom shortcut, exclude folders or drives, or opt in to **Start at sign-in**.
- Need to search protected system folders? Choose **Administrator search** in the tray menu for a temporary elevated scan (extra results stay in memory only and clear when the session ends).
- Your index and settings live locally in `%LOCALAPPDATA%\Find Files`. Delete `index.bin` while closed to force a fresh scan, or delete `settings.json` to reset preferences.

---

## Current Status & Notes

Find Files **v2.11.4** targets Windows 11 x64.

- The executable is **unsigned** at this time.
- Primary testing has been performed on Windows 11 x64 on a single PC; feedback from multi-monitor mixed-DPI setups, removable drives, and screen readers (Narrator) is welcome in Issues.
- Generated build mirror folders under `CMakeFiles\<target>.dir` are hidden from ordinary searches (include `CMakeFiles` in your query to search them).

---

## Build from Source

Requires Windows with a stable Rust toolchain (`x86_64-pc-windows-msvc`) and Visual Studio C++ Build Tools (with Windows SDK). From an **x64 Native Tools Command Prompt**:

```powershell
cargo test --locked
cargo build --release --locked
```

The standalone executable will be generated at `target\release\find-files.exe`.

---

## License

Released under the [MIT License](LICENSE). Third-party notices are embedded in the binary and included in [`assets/third-party-notices.txt`](assets/third-party-notices.txt).
