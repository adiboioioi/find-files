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

### Find Files vs. Windows Search

On one Windows 11 laptop, **both engines found all 50 sampled Windows-indexed paths** within the first 100 results. Median search time was **10.49 ms for Find Files** and **68.18 ms for Windows Search**. That gives Find Files a **6.5× speedup** on this sample.

Each query used the file or folder name. Find Files used its normal fuzzy ranking. Windows Search used exact filename equality. A hit required the full path to match.

### Short queries and typos

A separate test ran 12 queries five times each after warming up. The queries included `u`, `uos`, `report`, `inovice` and `tax inovice`. P95 is the time within which 95% of searches finished.

| Search method | Median | P95 | 60 back-to-back queries |
|---|---:|---:|---:|
| **Find Files v2.11.3** | **6.56 ms** | **14.79 ms** | **0.438 s** |
| Windows Search · filename prefix | 89.94 ms | 278.60 ms | 6.603 s |
| Windows Search · indexed word prefix | 123.54 ms | 186.43 ms | 6.072 s |
| Windows Search · filename substring | 384.72 ms | 3,571.09 ms | 37.007 s |

These methods can return different results. Find Files searches names and parent paths with typo tolerance. The Windows queries search filenames. The burst column sums the timed calls in a separate 60-query run.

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

<details>
<summary>Test setup and limitations</summary>

- Windows 11 Home x64, Intel Core i7-13650HX, 32 GB RAM, two local NTFS drives.
- Find Files indexed 1,173,454 entries in 9.27 seconds. Windows denied access 98 times. The Windows Search catalog contained 155,547 rows on C: and none on D:. File Explorer can also traverse unindexed folders.
- The known-path check sampled 50 paths per drive from Find Files and 50 from Windows Search. Each sample favors its source engine. These results do not establish laptop-wide recall.
- Timings cover up to 100 results per query. Windows Search used a persistent ADO connection to SystemIndex, including provider and result-transfer time. Find Files used its optimized Rust search worker. The tests exclude typing delay, window rendering and File Explorer traversal.
- Memory and CPU figures cover the Find Files benchmark worker. The popup and live filesystem watchers were inactive. Results vary with hardware, index coverage and query mix.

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
