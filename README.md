<div align="center">

# Find Files

**Instant, Spotlight-style file and folder search for Windows 11.**

[![Download v2.11.3](https://img.shields.io/badge/Download-v2.11.3-0A6B5C?style=for-the-badge&logo=windows11&logoColor=white)](https://github.com/adiboioioi/find-files/releases/tag/v2.11.3)
[![CI Status](https://img.shields.io/github/actions/workflow/status/adiboioioi/find-files/ci.yml?branch=main&style=for-the-badge&label=CI&logo=githubactions&logoColor=white&color=141A16)](https://github.com/adiboioioi/find-files/actions/workflows/ci.yml)
![Portable 1.07 MiB](https://img.shields.io/badge/Portable-1.07%20MiB-0A6B5C?style=for-the-badge)
![License MIT](https://img.shields.io/badge/License-MIT-24292F?style=for-the-badge)

**[Download v2.11.3](https://github.com/adiboioioi/find-files/releases/tag/v2.11.3)** · [Screenshots](#screenshots) · [Highlights](#highlights) · [Performance](#performance--memory-usage) · [Shortcuts](#keyboard-shortcuts) · [Report a bug](https://github.com/adiboioioi/find-files/issues/new?template=bug_report.yml)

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

### Find Files vs. Windows Search and File Explorer

**Windows Search returned exact names faster in the native API test. Find Files displayed results sooner in the keyboard test.** Both tests ran on one Windows 11 laptop. They measure different parts of the search experience.

#### Keyboard input to visible results

We searched for the same 12 indexed text files six times per app. The timer stopped when the requested filename appeared in the first result row on screen. All 72 trials per app returned the correct path in the completed run.

| App | Median from final input | P95 from final input | Median from first key | P95 from first key |
|---|---:|---:|---:|---:|
| Find Files v2.11.3 | 46.15 ms | 57.65 ms | 60.79 ms | 73.05 ms |
| File Explorer | 578.13 ms | 595.82 ms | 582.50 ms | 600.58 ms |

The harness used Windows `SendInput` to type each filename rapidly into a focused search box. The final input batch contained the last character for Find Files and the last character plus Enter for Explorer. Both timers include input handling and rendering. They exclude launching the app and focusing the field.

Find Files searched its global index. Explorer searched one indexed folder containing the test files in subfolders. The screen probe sampled roughly every 6 ms, so small timing differences are within its resolution.

#### Native query to returned paths

The native test used the same 12 files and a separate sample of 50 existing paths present in both indexes. Each engine received the full filename. Times include fetching up to 100 paths and retaining exact filename matches.

| Workload | Find Files median | Find Files P95 | Windows Search median | Windows Search P95 |
|---|---:|---:|---:|---:|
| 12 test files, one identical hit each | 9.51 ms | 13.01 ms | 8.91 ms | 11.12 ms |
| 50 existing paths, all attempts | 13.66 ms | 20.31 ms | 8.54 ms | 11.24 ms |
| 33 of those 50 with identical exact-path sets at warm-up | 12.84 ms | 22.51 ms | 8.56 ms | 10.77 ms |

On the 50 existing paths, Windows Search returned 50 targets and Find Files returned 49 on the first page. Timings for the full sample include misses. The 33-query subset includes only searches where both engines returned the same exact matches during warm-up. These samples cannot establish overall search accuracy.

<details>
<summary>How we measured and what limits the comparison</summary>

- Windows 11 x64, Core i7-13650HX, 32 GB RAM, two local NTFS drives. Windows Search was temporarily enabled and catching up on indexing. Find Files scanned 1,175,071 entries for the native run. The two catalogs differ in scope.
- The UI test used the released portable executable and a dedicated Explorer window. Each round alternated which app went first and rotated the order of the 12 filenames. Both apps had a warm-up pass.
- A screen probe compared the filename pixels with a reference for each app and file. It required at least 92% text-mask overlap and checked the full path afterward. An earlier run stopped when one Explorer search exceeded five seconds. We repeated the entire run with a 30-second limit.
- One optimized Rust process timed both native calls with the same clock. Windows Search used a persistent native OLE DB session with filename equality and no drive filter. Find Files used its regular fuzzy name and parent-path ranking. The harness applied the same case-insensitive exact-name check to both sets of returned paths. The native times include query construction and materializing the results.
- The existing-path sample used 50 distinct ASCII basenames spaced across eligible entries from the first 2,000 Windows catalog rows on the C drive. Each native query ran once to warm up and six times for measurement. The harness alternated engine order and rotated queries. P95 uses nearest rank.
- These results supersede the earlier Windows Search comparison. That test included PowerShell, ADO and a two-drive filter on the Windows side. The new native test bypasses those layers. Neither API timing measures File Explorer’s interface.

</details>

### What changed in v2.11.3

| Measurement | v2.11.2 | v2.11.3 |
|---|---:|---:|
| Median search time | 9.76 ms | **6.56 ms** |
| P95 search time | 56.81 ms | **14.79 ms** |
| Median for `uos` | 56.92 ms | **6.83 ms** |
| CPU time across cores for 60 consecutive queries | 5.27 s | **2.31 s** |
| Worker memory after the burst | 158.2 MiB | 158.8 MiB |
| Peak worker memory during indexing and sampling | 174.6 MiB | 175.7 MiB |

The two versions returned identical first-page paths, order and file types in **360 paired runs** on the same index. In a separate check of 150 known paths, 144 appeared on the first page. Pressing `F3` reached the remaining six.

These version comparisons come from an earlier 1.17-million-entry run on the same laptop. The latency figures cover 12 queries over five warm passes. CPU and memory figures cover the benchmark worker with the popup and live drive monitoring inactive.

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

1. Download **`FindFiles-v2.11.3.exe`** from the [Releases](https://github.com/adiboioioi/find-files/releases) page.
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

Find Files **v2.11.3** targets Windows 11 x64.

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
