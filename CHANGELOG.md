# Changelog

All notable changes to DayDial are documented in this file.

## [0.1.0] - 2026-12-02

Initial public release of **DayDial**, a local-first Windows screen-time tracker and focus chronometer written in native Rust and Direct2D.

### Highlights

- **Single Portable Executable (`1.51 MiB`) & Dual-Process Memory Isolation**
  - Resident tray-first background daemon consumes `2.3 MB` Private Bytes (`2.02 MiB` live `--silent` tray) with zero static imports to graphics (`d2d1`, `dwrite`, `windowscodecs`, `d3d10warp`), UIA, dialog (`comdlg32`, `propsys`), or networking DLLs.
  - On-demand Direct2D/DirectWrite four-view dashboard opens in `101–115 ms` and exits completely on close to return 100% of graphics memory to Windows.
- **Event-Driven Windows Collector**
  - Dedicated 64 KiB hook pump (`EVENT_SYSTEM_FOREGROUND` / `EVENT_OBJECT_NAMECHANGE`) with 1.5s debounce, 5s anti-starvation commit, and clean local-midnight splitting.
  - UWP `ApplicationFrameHost.exe` child PID unwrapping with splash-screen follow-up and elevated-process Toolhelp32 fallback.
  - 3-signal AFK engine (instant cutoff on lock/display-off/suspend, 49.7-day rollover-safe `GetLastInputInfo` with idle-tail backfill, and context-gated WASAPI audio/fullscreen guard for meetings and videos).
  - Plugin-free project extraction across IDEs, terminals, Obsidian, and browsers, plus optional hostname-only UIA address-bar reader (OFF by default).
- **Four-View Dual-Theme Dashboard (`Warm Paper` & `Obsidian`)**
  - **Today (`1`)**: `Day | Week | Month` rollups, interactive timeline with drag-to-measure span selection, deep-focus brackets, switch seismograph, native 16×16 app icons, and floating one-click recategorize/ignore popover.
  - **Rhythm (`2`)**: 20-week focus heatmap, single-day spotlight, 24-hour chronotype curve, and 8-week trend.
  - **Projects & Rules (`3`)**: Auto-detected project gallery, custom categories (8 dual-theme swatches + `Deep` / `Neutral` / `Distraction` roles) with non-destructive live recalculation, data hygiene controls, and on-demand pill/nudge settings.
  - **Share & Reports (`4`)**: Live 3:2 share card preview, `1440×960` (3×) PNG & `720×480` SVG export, and compact/detailed Markdown standup reports.
- **Tray-First Workflow & On-Demand Focus Pill**
  - Silent tray-first by default (`--silent` on autostart; manual launch opens the dashboard).
  - Pure CPU-SDF floating pill surfaces on demand for `25 / 45 / 60m` focus countdowns & `5m` breaks, soft distraction (`15m`) & continuous-screen (`60m`) nudges, and temporary pause / privacy indicators—or can optionally be pinned in Daily Deep Goal quota view.
- **Privacy Controls & Synchronous CLI**
  - Press `P` to deterministically mask project names, titles, domains, and file paths across UI, pill, cards, reports, and CLI.
  - Includes timed pause (`30m` / `1h`), title-less recording mode, append-only daily JSONL storage, portable mode (`daydial.portable`), and `today` / `summary` / `report` / `status` / `export` / `search` / `purge` / `doctor` CLI commands.

### Downloads

- **`DayDial-Setup-0.1.0-x64.exe`** (Recommended): Per-user Windows installer (`%LOCALAPPDATA%\Programs\DayDial`, zero admin required, Start Menu shortcut, optional `--silent` login autostart & User `PATH`, standard Windows Settings uninstall preserving `%LOCALAPPDATA%\DayDial`).
- **PowerShell One-Liner**: `irm https://raw.githubusercontent.com/Yanagi42/daydial/main/install.ps1 | iex` (verifies `SHA256SUMS.txt` automatically).
- **`daydial-v0.1.0-windows-x64.zip`**: Portable archive with `daydial.exe` (`1.51 MiB`) and docs.
- **`SHA256SUMS.txt`**: SHA-256 checksums for all release files.
