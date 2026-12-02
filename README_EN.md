<div align="center">

<img src="crates/daydial-app/assets/app.svg" width="72" height="72" alt="DayDial icon" />

<h1>DayDial</h1>

<p>
  <strong>Ultra-lightweight native Windows Rust screen-time &amp; focus chronometer</strong><br />
  Single portable executable (<strong>1.74 MiB</strong>), <strong>2.5 MB</strong> silent tray-first daemon RAM with on-demand focus countdown &amp; gentle nudges, zero browser plugins, 100% local, zero network.
</p>

<p>
  <img src="https://img.shields.io/badge/Windows-10%20%2F%2011%20x64-18191C?style=flat-square" alt="Windows 10/11 x64" />
  <img src="https://img.shields.io/badge/Single%20Exe-1.74%20MiB-1B7A5E?style=flat-square" alt="1.74 MiB Single Exe" />
  <img src="https://img.shields.io/badge/Daemon%20RAM-2.5%20MB-1B7A5E?style=flat-square" alt="2.5 MB Daemon RAM" />
  <img src="https://img.shields.io/badge/Rust%20%2B%20Direct2D-Zero%20Network-B87314?style=flat-square" alt="Rust + Direct2D Zero Network" />
  <img src="https://img.shields.io/badge/License-MIT-5E6068?style=flat-square" alt="MIT License" />
</p>

<p>
  <a href="README.md">简体中文</a> · <strong>English</strong>
</p>

<br />

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/screenshots/today-dark.png" />
  <source media="(prefers-color-scheme: light)" srcset="docs/screenshots/today-light.png" />
  <img src="docs/screenshots/today-light.png" alt="DayDial Today Timeline and Focus Diagnostics Dashboard" width="96%" />
</picture>

<sub>Adaptive Warm Paper (Light) and Obsidian Studio (Dark) Direct2D themes synced with the Win11 titlebar and floating Focus Capsule.</sub>

</div>

<br />

## What DayDial Does

DayDial is a local-first Windows time tracker and focus chronometer written in native Rust and Direct2D. Instead of listing raw app totals, it measures **deep-focus continuity vs. context fragmentation**:

- **Cross-App Project Aggregation**: Extracts workspaces from IDEs (VS Code, Cursor, Zed, JetBrains, Visual Studio, Obsidian), paths from terminals, and sites from browsers without installing browser extensions. Switching between an editor, terminal, and docs inside the same project keeps your active deep-focus block unbroken.
- **Day / Week / Month Rollups & Timeline Drag-to-Measure**: Switch between `Day | Week | Month` views with stacked daily bars, drag across any span on the daily timeline to measure exact durations and top projects/apps, and inspect your longest continuous focus window (e.g. `09:42–11:09 · 87m`), context switches, 20-week heatmap, and 24-hour chronotype curve.
- **Native App Icons, Custom Categories & One-Click Recategorize**: Lazily extracts real 16×16 Windows executable icons (`SHGetFileInfoW`) with clean monogram fallbacks; click any category pill in the app list or Projects & Rules view to reassign or ignore apps via a floating picker, or define custom categories (8 dual-theme swatches + `Deep` / `Neutral` / `Distraction` roles) with non-destructive historical recalculation.
- **Tray-First Background Tracking + On-Demand Focus Pill**: Stays completely silent in the system tray by default (autostart passes `--silent`, manual launch opens the dashboard). The lightweight CPU-SDF floating pill surfaces only on demand for **25 / 45 / 60m focus countdowns & 5m breaks**, soft **distraction / continuous-screen nudges** (default `15m` / `60m`), or active **pause / privacy lock** indicators—and can optionally be pinned in **Daily Goal Quota** or **Current Activity** view.
- **Zero-Leak Privacy Mode (`P`) & Local Data Hygiene**: Press `P` to deterministically mask project names, window titles, domains, and file paths across all 4 dashboard views, the floating pill, 3:2 Focus Cards (`1440×960` PNG & `720×480` SVG), Markdown standup reports, and CLI output. Includes timed pause (`30m` / `1h`), title-less recording mode, app ignore lists, configurable daily deep-focus goals (`1h` / `2h` / `3h`), and atomic `search` / `purge` / `doctor` CLI commands.
- **Built for Windows Edge Cases**: Narrow `SetWinEventHook` pump on a dedicated 64 KiB thread (`< 2 µs` callback), `ApplicationFrameHost.exe` UWP child PID unwrapping with elevated-process Toolhelp32 fallback, 3-signal AFK (hard cutoff on lock/display-off/suspend, 49.7-day rollover-safe `GetLastInputInfo` with idle-tail backfill, and context-gated WASAPI audio/fullscreen guard for meetings and videos), plus an optional hostname-only UIA browser reader (**OFF by default**).

## Visual Tour

<table>
  <tr>
    <td width="33.3%" align="center" valign="top">
      <img src="docs/screenshots/today-light.png" alt="Today View Light" width="100%" />
      <br /><sub><b>Today Timeline (Light · <code>1</code>)</b></sub>
    </td>
    <td width="33.3%" align="center" valign="top">
      <img src="docs/screenshots/week-light.png" alt="Week Rollup Light" width="100%" />
      <br /><sub><b>Week &amp; Month Rollups (<code>日 | 周 | 月</code>)</b></sub>
    </td>
    <td width="33.3%" align="center" valign="top">
      <img src="docs/screenshots/today-privacy.png" alt="Privacy Mode Active" width="100%" />
      <br /><sub><b>Zero-Leak Privacy Mode (<code>P</code>)</b></sub>
    </td>
  </tr>
  <tr>
    <td width="33.3%" align="center" valign="top">
      <img src="docs/screenshots/rhythm-dark.png" alt="20-Week Rhythm Heatmap" width="100%" />
      <br /><sub><b>20-Week Rhythm &amp; Chronotype (<code>2</code>)</b></sub>
    </td>
    <td width="33.3%" align="center" valign="top">
      <img src="docs/screenshots/projects-light.png" alt="Projects and Rules" width="100%" />
      <br /><sub><b>Projects, Rules &amp; Hygiene (<code>3</code>)</b></sub>
    </td>
    <td width="33.3%" align="center" valign="top">
      <img src="docs/screenshots/share-dark.png" alt="Share and Reports" width="100%" />
      <br /><sub><b>Share Card &amp; Standup Reports (<code>4</code>)</b></sub>
    </td>
  </tr>
</table>

<p align="center">
  <img src="docs/screenshots/capsule-states.png" alt="Focus Capsule 6 States" width="49%" />
  <img src="docs/screenshots/share-card.png" alt="Exported 3x Privacy Focus Card PNG" width="49%" />
  <br />
  <sub>Left: Zero-D2D CPU-SDF On-Demand Focus Pill (countdown &amp; break timer, daily goal quota view, distraction &amp; stretch nudges, privacy/pause auto-surface &amp; top-edge peek) · Right: Exported <code>1440×960</code> (3×) Redacted Focus Card</sub>
</p>

## Dual-Process Architecture & Measured Footprint

A single `daydial.exe` binary runs in two isolated modes:
- **Resident Daemon + Focus Capsule (`daydial.exe`)**: Renders via pure CPU-SDF and 2×-supersampled GDI (`UpdateLayeredWindow`). `D2D1CreateFactory` and `DWriteCreateFactory` are loaded dynamically only in `--panel`, so the resident daemon never loads `d2d1.dll`, `dwrite.dll`, `d3d10warp.dll`, or `windowscodecs.dll`.
- **On-Demand Dashboard (`daydial.exe --panel`)**: Launches an independent software Direct2D/DirectWrite process (`ID2D1HwndRenderTarget`). Closing the window exits the child process and returns 100% of graphics memory to Windows.
- **Lock-Free Local Storage**: Append-only rolling daily logs (`events/YYYY-MM-DD.jsonl`), atomic `live_state.json`, and an incremental `(len, mtime, rules_hash)` summary cache in `%LOCALAPPDATA%\DayDial` (or `./data` when `daydial.portable` exists next to `daydial.exe`).

Measured on Windows 11 x64 (`rustc 1.100.0` `x86_64-pc-windows-gnu`, LTO + stripped):

| Metric | Measured |
|---|---:|
| Portable binary (`daydial.exe`) | **`1.74 MiB`** (`1,820,160` bytes) |
| Resident daemon Private Bytes | **`2.5 MB`** |
| Panel open peak Private Bytes | **`33.7 MB`** (17 view/theme/privacy renders) |
| Daemon Private Bytes after panel closes | **`2.6 MB`** (100% panel RAM reclaimed) |
| Cold / warm panel open | **`133.2 ms` / `110.2 ms`** |
| Static PE imports (`objdump -p`) | **0** D2D / DWrite / WARP / WIC / UIA / network DLLs |
| Workspace test suite | **`136 / 136` passing**, 0 warnings |

## Quickstart & CLI

```powershell
# Instant 20-week interactive demo (zero writes to disk)
.\daydial.exe --demo

# Daily tray-first background daemon (opens dashboard on manual launch; pass --silent for autostart)
.\daydial.exe

# Fast synchronous CLI (works in interactive terminals and pipes)
.\daydial.exe today --demo
.\daydial.exe summary --days 14 --demo
.\daydial.exe report --demo --privacy --compact --copy
.\daydial.exe status
.\daydial.exe search rust-lang --days 30 --privacy
.\daydial.exe purge --app WeChat.exe
.\daydial.exe doctor --privacy
.\daydial.exe export --demo --svg card.svg --dark --privacy
.\daydial.exe export --demo --png card.png --dark --privacy

# Build & verify from source (Rust x86_64-pc-windows-gnu + MinGW windres)
cargo test --workspace --all-targets
cargo build --release --workspace
.\target\release\daydial.exe --self-test --allow-multiple
.\target\release\daydial.exe --capture .\captures --demo --allow-multiple
```

## Privacy & Non-Goals

DayDial contains no network crates in `Cargo.lock` and imports no networking DLLs (`ws2_32.dll`, `winhttp.dll`, `wininet.dll`), verified by unit tests and `--self-test`. It intentionally omits cloud sync, user accounts, screen capture, and app blocking.

## License

[MIT](LICENSE)
