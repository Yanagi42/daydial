# Changelog

All notable changes to DayDial are documented in this file.

## [0.2.1] - 2026-12-03

Focused bugfix release hardening floating capsule **top-edge auto-hide** on single-monitor setups and long uninterrupted work sessions.

### Fixes

- **Top-Edge Auto-Hide Persistence During Nudges & Timers**
  - Fixed a regression where enabling a pinned floating capsule with **Top-Edge Auto-Hide** stopped hiding once continuous screen time crossed the 60-minute stretch nudge threshold (`StretchAlert`), distraction nudge threshold (`DistractionAlert`), or an active focus timer.
  - Pinned capsules with top-edge auto-hide enabled now always collapse cleanly into the color-coded 9 px top peek strip (emerald / amber / crimson) and expand on top-edge hover, while tray-only auto-surfaces (`visible = false`) continue to appear fully expanded for legibility.
- **Auto-Hide Timer & Hover Reliability**
  - Made `TIMER_TOP_AUTO_HIDE` synchronization idempotent and self-healing across collector updates, periodic ticks, config reloads, and DPI changes so polling can never remain permanently stopped after state transitions.
  - Prevented a missed `WM_MOUSELEAVE` on layered windows from freezing collapse when a hover tooltip was open, added `WM_CAPTURECHANGED` handling to recover cleanly from interrupted drags, and aligned initial collapsed peek sizing with `PILL_W_MAX_DIP`.

### Downloads

- **`DayDial-Setup-0.2.1-x64.exe`** (Recommended): Per-user Windows installer (`%LOCALAPPDATA%\Programs\DayDial`, zero admin required).
- **PowerShell One-Liner**: `irm https://raw.githubusercontent.com/Yanagi42/daydial/main/install.ps1 | iex`
- **`daydial-v0.2.1-windows-x64.zip`**: Portable archive with `daydial.exe` (`1.56 MiB`) and docs.
- **`SHA256SUMS.txt`**: SHA-256 checksums for all release files.

## [0.2.0] - 2026-12-02

Major UX & visual redesign shifting DayDial to a **tray-popover-first** experience with a calm, borderless visual hierarchy across every view.

### Highlights

- **New Tray-Anchored Compact Popover (`416 × 544`)**
  - Left-clicking the tray icon (or launching manually) now opens a borderless Win11 rounded popover docked above the taskbar; clicking outside or pressing `Esc` dismisses it immediately and reclaims 100% of graphics memory while the tray daemon stays resident at `2.2 MB`.
  - Features open-canvas `Active` & `Deep Focus` hero figures, a Trace-style hover-scrubbed mini timeline, 6 spacious rows with proportional category bars and hover-only `[Category ▾]` pills, one-click `25m / 45m` focus sprint controls, and in-place expansion (`⤢`) into the full review window.
- **Decluttered Full Review Window (`980 × 640`) & Unified Visual Language**
  - Simplified top chrome to two primary borderless links (`Today` · `Rhythm`), centered borderless date navigation, and quiet top-right icon utilities (`P`, theme, share, settings, collapse-to-popover) with hover tooltips and toggle-back / `Esc` navigation.
  - Replaced boxed 4-column KPI walls on both **Today** and **Rhythm** with open-canvas editorial typography; removed constant overhead timeline brackets and stacked app-row category dropdown pills (now revealed cleanly on hover/selection).
  - Rebuilt **Settings** into a centered single-column Preferences sheet, tucking the 29-row Rules & Custom Categories Studio cleanly into an on-demand sub-view (`Manage Categories & Rules ›`).
- **Interactive App Drilldown & Better Real-World Browser Coverage**
  - Clicking any app row in either the Popover or Today view now highlights its exact time blocks on the timeline and expands an inline detail drawer showing its time spans today.
  - Added a contextual, dismissible 1-click prompt to enable hostname-only browser domain tracking when unsplit browser usage is high on real data, plus expanded plugin-free title recognition for 20+ additional Chinese and global daily sites.
- **Daemon & Launch Reliability**
  - Fixed `--demo` / `--popover` launch routing so the resident tray daemon always starts cleanly (zero disk writes in `--demo`) and added a `350 ms` startup focus grace window to prevent premature popover dismissal on launch.

### Downloads

- **`DayDial-Setup-0.2.0-x64.exe`** (Recommended): Per-user Windows installer (`%LOCALAPPDATA%\Programs\DayDial`, zero admin required).
- **PowerShell One-Liner**: `irm https://raw.githubusercontent.com/Yanagi42/daydial/main/install.ps1 | iex`
- **`daydial-v0.2.0-windows-x64.zip`**: Portable archive with `daydial.exe` (`1.56 MiB`) and docs.
- **`SHA256SUMS.txt`**: SHA-256 checksums for all release files.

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
