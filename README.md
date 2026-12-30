<div align="center">

# Find Files

**Instant, Spotlight-style file and folder search for Windows 11.**

[![Download v2.11.1](https://img.shields.io/badge/Download-v2.11.1-0A6B5C?style=for-the-badge&logo=windows11&logoColor=white)](https://github.com/adiboioioi/find-files/releases/tag/v2.11.1)
[![CI Status](https://img.shields.io/github/actions/workflow/status/adiboioioi/find-files/ci.yml?branch=main&style=for-the-badge&label=CI&logo=githubactions&logoColor=white&color=141A16)](https://github.com/adiboioioi/find-files/actions/workflows/ci.yml)
![Portable 1.06 MB](https://img.shields.io/badge/Portable-1.06%20MB-0A6B5C?style=for-the-badge)
![License MIT](https://img.shields.io/badge/License-MIT-24292F?style=for-the-badge)

**[Download v2.11.1](https://github.com/adiboioioi/find-files/releases/tag/v2.11.1)** · [Screenshots](#screenshots) · [Highlights](#highlights) · [Performance](#performance--memory-usage) · [Shortcuts](#keyboard-shortcuts) · [Report a bug](https://github.com/adiboioioi/find-files/issues/new?template=bug_report.yml)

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

Benchmarked and stress-tested on Windows 11 x64 against a real-world local index of **~1.2 million files and folders**.

### Search Speed (1.2M items)

| Query type | Earlier build (v2.9.2) | Latest (v2.11.0 / v2.11.1) | Improvement |
|---|---:|---:|---:|
| Short query (`u`) | 208 ms | **3.5 ms** | **~60× faster** |
| Folder name (`doc`) | 222 ms | **3.1 ms** | **~72× faster** |
| Common word (`report`) | 635 ms | **5.8 ms** | **~109× faster** |
| Exact word (`invoice`) | 632 ms | **18.3 ms** | **~35× faster** |
| Typo search (`inovice`) | 591 ms | **17.3 ms** | **~34× faster** |
| System word (`windows`) | 564 ms | **3.3 ms** | **~170× faster** |
| Combined 10-query total | 3,694 ms | **71.0 ms** | **~52× faster** |

*Measured inside the search engine on ~1.2M-entry local snapshots (median of repeated runs, excluding UI painting and the brief typing delay).*

### Memory, CPU & Idle Stress Tests

| Metric | Earlier build | Latest (v2.11.1) | Change |
|---|---:|---:|---:|
| Peak RAM while searching (1.2M items) | 665 MB | **158–178 MB** | **−73% to −76%** |
| Peak RAM while saving the index | 1,135 MB | **159 MB** | **−86%** |
| Full disk scan of 1.2M items | — | **~14 s** (172 MB peak RAM) | Flat memory |
| Startup index load | 1.98 s | **1.66 s** | **−16%** |
| Idle CPU in system tray | 1.80M cycles/s | **0.16M cycles/s** (0% CPU) | **11.2× lower** |
| Idle background disk I/O | 6 ops/s | **0 ops/s** | **−100%** |
| UI handles across 320 file types | 1,607 GDI / 547 USER | **455 GDI / 163 USER** | **−71%** |
| Standalone executable size | — | **1.06 MB** | Portable |

**Stress test results:** Tested across full 1.2M-item disk indexing, idle operation in the tray with live drive watching (zero CPU time and zero memory drift), 200 rapid back-to-back searches, 320 distinct file extensions, and 6,000 live file create/rename/delete operations. No memory leaks were observed.

*Results will vary depending on your PC, drive speed, and total file count.*

---

## Keyboard Shortcuts

| Shortcut | Action |
|---|---|
| `Ctrl+Alt+Space` | Show or hide Find Files (customizable in **Settings**) |
| `↑` / `↓` | Move through results |
| `Enter` | Open the selected file or folder |
| `Ctrl+Enter` | Show the selected item in File Explorer |
| `Ctrl+,` | Open **Settings** |
| `Ctrl+S` | Save **Settings** |
| `Esc` | Hide the popup (or return from **Settings**) |

---

## Getting Started

1. Download **`FindFiles-v2.11.1.exe`** from the [Releases](https://github.com/adiboioioi/find-files/releases) page.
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

Find Files **v2.11.1** is ready for everyday testing and early feedback. Please note:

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
