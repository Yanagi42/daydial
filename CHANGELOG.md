# Changelog

All notable changes to DayDial are documented in this file.

## [0.4.1] - 2026-12-14

Bilingual GUI switching, automatic readability & DPI scaling calibration (#1), and full built-in rule & category customization (#2).

### Highlights

- **Bilingual Chinese / English Desktop GUI**
  - Switch between Simplified Chinese and English directly from the top bar (`EN` / `中文`) or Preferences, synchronizing dashboard views, tray menus, floating capsule, reports, and language-specific DirectWrite fonts without restarting.
- **Crisper Typography, ClearType & Automatic UI Scaling (#1)**
  - **Auto-calibrated baseline & Windows Text Size support**: Calibrated the default main-panel scale (`1.12×`, matching native Windows 11 `14px` body typography at 100% OS DPI), switched the opaque panel target to ClearType antialiasing, prioritized `Microsoft YaHei UI` in Chinese UI, and automatically followed Windows Accessibility Text Size (`TextScaleFactor`) live on `WM_SETTINGCHANGE`.
  - **Stepped override & shortcuts**: Added an `80%–200%` stepped override (`− Auto +`) in Preferences plus `Ctrl +` / `Ctrl -` / `Ctrl 0` shortcuts, with unified sub-100% DPI hit-testing across the panel, native inputs, and floating capsule.
- **Full Built-in Category & Rule Customization (#2)**
  - **Hide unused built-in categories**: Any built-in category (except the `Uncategorized` fallback) can now be hidden or restored while keeping historical records intact, alongside custom categories with 8 swatches and Deep / Neutral / Distraction roles.
  - **Clean built-in vs. custom rule management**: Isolated custom rules above a collapsible `Built-in Defaults` section, added a `Custom` filter chip and live rule search bar, enabled per-rule toggle/delete for built-in rules, added batch `Disable All` / `Enable All` and 2-step `Clear All` built-in controls plus 2-step `Restore Built-ins` (preserving all custom rules), and added rich hover tooltips showing full multi-target lists.
  - **Rule engine, report & Privacy Mode fixes**: Suppressed collector `seg.cat` resurrection for deleted, disabled, or narrowed built-in rules and hidden categories; downgraded `focus_role` to `Neutral` when distraction is explicitly disabled on a distraction category; added lossless quoted/multi-clause rule editor round-tripping; rendered custom categories in Detailed Daily Markdown reports; and extended zero-leak Privacy Mode (`P`) redaction to custom/renamed category names and ASCII slugs across UI, CLI, Markdown, CSV, and JSON exports.

### Downloads

- **`DayDial-Setup-0.4.1-x64.exe`** (Recommended, about `2.8 MiB`): Per-user Windows installer (`%LOCALAPPDATA%\Programs\DayDial`, zero admin required, Simplified Chinese & English wizard).
- **PowerShell One-Liner**: `irm https://raw.githubusercontent.com/Yanagi42/daydial/main/install.ps1 | iex`
- **`daydial-v0.4.1-windows-x64.zip`** (about `1.1 MiB`): Portable archive with `daydial.exe` (`2.20 MiB`, `2.3 MB` resident tray RAM) and docs.
- **`SHA256SUMS.txt`**: SHA-256 checksums for the installer and portable archive.

## [0.4.0] - 2026-12-13

Cross-app project attribution, background-audio focus protection, and workflow closure update — alongside official Microsoft Store MSIX packaging readiness.

### Highlights

- **Cross-App Project Attribution & Background Audio Protection**
  - **Dynamic terminal & AI IDE title parsing**: Parses `<task> | <workspace>` and Braille task spinners in Windows Terminal, recognizes `Antigravity.exe` alongside VS Code, Cursor, Zed, JetBrains, and Visual Studio, and reconciles auto-discovered local workspaces across editors, terminals, and browser tabs.
  - **Active-input background audio protection & historical healing**: Listening to music or playing secondary-monitor audio while actively typing/coding no longer downgrades deep focus to passive media; legacy coding/writing segments stamped `passive_media` by pre-v0.4 collectors are healed non-destructively at read time.
- **Transparent Deep Focus Diagnostics, Threshold Controls & Timeline Spotlight**
  - Hovering `深度专注 ⓘ` or `最长连续` displays plain-language qualification rules and, on `0m` days, diagnoses the closest near-miss focus stretch and what interrupted it.
  - Added segmented controls in Preferences (`3`) for Deep Focus threshold (`15m / 20m / 25m`) and switch grace (`90s / 3m / 5m`) with instant historical recalculation, plus two-pass desaturated ghost-track spotlight contrast when filtering the timeline.
- **Timeline Project Reassignment & Duplicate Project Merging**
  - Click any timeline segment to pin its inspector and reassign, inline-create, or clear its project (`改项目 ▾`), or merge duplicate discovered projects from Preferences (`3`) — all stored non-destructively in `annotations/` without altering raw `events/` logs.
- **Focus Sprint Pause, Custom Duration & Sprint Persistence**
  - Focus timers in the tray popover and floating capsule now support `1–180m` custom durations, mid-sprint pause/resume, `+5m` extension, and automatic persistence of completed sprints to `annotations/` for Today and standup reviews.
- **Sensitive Project Lock**
  - Lock specific client or private repositories so exported 3:2 PNG/SVG share cards, Markdown standups, CSV/JSON exports, and CLI `today` summaries automatically anonymize locked projects (along with titles, domains, and notes) even when global Privacy Mode (`P`) is off.
- **One-Click Pure-Rust Local ZIP Backup & Purge Hardening**
  - Added a dependency-free local Store ZIP backup in Preferences and `daydial backup --out <file>.zip` (propagating all directory/file I/O errors cleanly), UI CSV export parity with annotations and sensitive locks, and live daemon `PurgeJournal` (`WM_APP_DATA_PURGED`) synchronization so running collectors never re-flush purged apps or dates.
- **Microsoft Store (MSIX) Packaging Pipeline**
  - Wired Partner Center `AppxManifest.xml` identity verification and automated Windows SDK `.msix` packaging (`scripts/package-msix.ps1`) into the Release workflow.

### Downloads

- **`DayDial-Setup-0.4.0-x64.exe`** (Recommended, about `2.8 MiB`): Per-user Windows installer (`%LOCALAPPDATA%\Programs\DayDial`, zero admin required, Simplified Chinese & English wizard).
- **PowerShell One-Liner**: `irm https://raw.githubusercontent.com/Yanagi42/daydial/main/install.ps1 | iex`
- **`daydial-v0.4.0-windows-x64.zip`** (about `1.0 MiB`): Portable archive with `daydial.exe` (`2.08 MiB`, `2.3 MB` resident tray RAM) and docs.
- **`SHA256SUMS.txt`**: SHA-256 checksums for the installer and portable archive.

## [0.3.1] - 2026-12-11

Focus-tracking accuracy and stability update. Tightens how deep work blocks, longest continuous streaks, and distractions are judged, keeps the live tray/capsule numbers in sync with daily reviews, and folds in stability hardening.

### What's Improved

- **More Accurate Deep Focus & Longest Continuous Streaks**
  - **No more losing a solid deep block to a messy tail**: A 40-minute focus session followed by brief back-and-forth switching no longer gets wiped out as a whole; DayDial now keeps the qualifying deep stretch intact.
  - **Consistent live vs. review numbers**: Real-time totals in the tray/capsule and full daily summaries now use the exact same calculation rules.
  - **Smarter companion credit & fewer false classifications**: Briefly opening an editor followed by long AI chat no longer counts as deep focus (at least half the block must be core deep work). Website keyword matching from window titles now applies only to browsers, so editing `bilibili_api.rs` in VS Code or opening a WeChat group named `GitHub` won't be misclassified.
  - **Clearer grace & cross-project rules**: Brief interruptions within the grace period (default 90 s) still count as distractions without breaking your focus block; switching directly between two coding projects counts as one continuous focus run while still recording the project switch; away time and short detours share one unified grace budget.
  - **Better interruption detection**: Switching between different sites in the same browser (e.g. docs to Zhihu, or a web meeting to Bilibili) and detours that pass briefly through a neutral window (like File Explorer or a New Tab) before landing on chat/video are now accurately caught as interruptions. Returning from a longer lock/AFK break no longer falsely flags the first app you open as an interruption.
- **Live Capsule, Timer & Boundary Fixes**
  - **Accurate live Deep Focus indicator**: The capsule now turns green only when you are genuinely inside a qualifying deep block, and its milestone tick follows your configured deep-focus threshold instead of assuming 25 minutes.
  - **Catching quick distractions during focus timers**: Switching to a distracting app for under 15 seconds is now detected immediately by the active focus countdown.
  - **Clean midnight & meeting/video splits**: Working past midnight now splits and saves yesterday's portion at 00:00 so the new day starts clean; entering and leaving passive video/meeting playback splits segments instead of rewriting earlier states.
  - **Instant live refresh & custom threshold support**: Changing deep-focus duration/grace thresholds automatically refreshes cached history; all dashboard KPIs, heatmap tooltips, SVG cards, and reports respect custom thresholds instead of hardcoding `25m`; saving offline logs or overrides updates live stats immediately.
  - **Clearer labels & tie-breaking**: Weekly longest-block ties pick the latest day consistently; Top Apps in CLI and detailed reports show distraction entry counts clearly instead of conflating them with focus interruptions.
- **Stability & Release Hardening**
  - Fixed edge-case crashes and bugs in non-ASCII text slicing, PNG export size checks, Win32 popup/modal handling, collector control updates, cross-midnight crash recovery, and built-in regex rules.
  - Added concurrency and timeout safeguards to the automated Release workflow.

### Downloads

- **`DayDial-Setup-0.3.1-x64.exe`** (Recommended, about `2.66 MiB`): Per-user Windows installer (`%LOCALAPPDATA%\Programs\DayDial`, zero admin required, Simplified Chinese & English wizard).
- **PowerShell One-Liner**: `irm https://raw.githubusercontent.com/Yanagi42/daydial/main/install.ps1 | iex`
- **`daydial-v0.3.1-windows-x64.zip`** (about `925 KiB`): Portable archive with `daydial.exe` (`1.74 MiB`) and docs.
- **`SHA256SUMS.txt`**: SHA-256 checksums for the installer and portable archive.

## [0.3.0] - 2026-12-09

Feature, security, and release-hardening update introducing cross-day history search, arbitrary date-range rollups, append-only offline logging & segment annotations, zero-dependency linear-time regex rules, local crash diagnostics, Simplified Chinese installer support, and Privacy Mode / capture fixes.

### Highlights

- **Cross-Day History Search (`Ctrl+F`)**
  - Added a floating `Ctrl+F` full-text search overlay across activity titles, projects, domains, and manual notes with instant click-to-jump navigation to the matching date, plus `--since` / `--until` range support in `daydial search`.
- **Arbitrary Date-Range Rollups & Bilingual Reports**
  - Added `--since YYYY-MM-DD --until YYYY-MM-DD` range rollups across `summary`, `report`, `export` (JSON / CSV / Markdown), and `search`, breaking free of fixed calendar week/month boundaries.
  - Added `--lang zh|en|auto` report localization (including English display mapping such as `Terminal`).
- **Append-Only Offline Logging & Segment Annotations (`annotations/`)**
  - Introduced non-destructive `annotations/YYYY-MM-DD.jsonl` overlays for offline activities (`daydial log`, `+ 补录` button, and optional AFK-return banner) and per-segment category overrides / text notes (`daydial annotate`, inline segment note modal) without modifying raw `events/` logs.
  - Aligned `purge_date` / `purge_app` with `annotations/` and `recent_away_span` cleanup.
- **Zero-Dependency Linear-Time Regex & Exclusion Rules (`mini_regex`)**
  - Built an in-tree Thompson NFA regex engine (`re:...`, `app:re:...`, `dom:re:...`) immune to ReDoS with zero external `regex` crate dependency, alongside `!` exclusion clauses (`!keyword`, `!re:...`) and live non-destructive history recalculation.
- **Local Rolling Crash Diagnostics (`crash.log`)**
  - Installed a zero-steady-state-overhead panic hook writing rolling diagnostics (`crash.log` / `crash.log.1`, capped at 64 KiB) with concurrency locking and automatic suppression of interactive error dialogs in CLI, `--no-ui`, `--self-test`, and `--capture` modes.

### Security, Packaging & CI

- **System32 DLL Load Locking & Caching**: Locked dynamic `LoadLibraryExW` calls for `d2d1.dll`, `dwrite.dll`, `dwmapi.dll`, and `comdlg32.dll` to `LOAD_LIBRARY_SEARCH_SYSTEM32` with `OnceLock` handle caching.
- **Autostart & `StartupApproved` Reconciliation**: Honored Windows Task Manager's `StartupApproved\Run` disabled state when reading or re-enabling login autostart, with enlarged registry read buffer handling.
- **Installer, PowerShell & Release Pipeline**:
  - Added a Simplified Chinese Inno Setup 6 language overlay (`packaging/ChineseSimplified.isl`, UTF-8 without BOM), preserved `REG_EXPAND_SZ` when editing User `PATH` in both `packaging/daydial.iss` and `install.ps1`, and fixed `install.ps1` generating `uninstall.ps1` with UTF-8 BOM + single-quote escaping so non-ASCII Windows usernames uninstall cleanly.
  - Added `SECURITY.md` and GitHub Actions CI (`ci.yml`) & Release (`release.yml`) workflows with strict `objdump` IAT audit gating, cross-file version consistency verification, `CHANGELOG.md`-sourced release notes, and SLSA build provenance attestations (`actions/attest-build-provenance@v2`).

### Fixes

- **Floating Capsule Click & Drag Capture Order**: Fixed `WM_LBUTTONUP` calling `ReleaseCapture()` before `drag.finish()`, which caused synchronous `WM_CAPTURECHANGED` re-entry to cancel capsule clicks and drags, backed by a Win32 regression test.
- **Privacy Mode (`P`) Zero-Leak Hardening**: Guarded segment-note and custom-rule edit modals against plaintext exposure under Privacy Mode, re-ran live search redaction and closed sensitive inline editors on external `WM_APP_SYNC_CONFIG` privacy toggles, and redacted `match_app` / `exclude_app` patterns in snapshots.
- **Dashboard, Rules & CLI Reliability**:
  - Kept the `Ctrl+F` search overlay open when expanding from the Tray Popover into the full window.
  - Switched `WM_APP_OPEN_OFFLINE_LOG` to the target event date instead of clamping to a previously viewed historical date.
  - Closed `--demo` write gaps across daemon config/autostart actions and CLI `log` / `annotate` / `purge`.
  - Fixed a potential UTF-8 slicing panic in `format_rule_pattern`, prevented non-ASCII rule ID collisions, preserved prefixes and exclusion clauses when editing rules, and prevented subcommand keywords from hijacking positional `log` / `search` arguments.

### Downloads

- **`DayDial-Setup-0.3.0-x64.exe`** (Recommended, about `2.65 MiB`): Per-user Windows installer (`%LOCALAPPDATA%\Programs\DayDial`, zero admin required, Simplified Chinese & English wizard).
- **PowerShell One-Liner**: `irm https://raw.githubusercontent.com/Yanagi42/daydial/main/install.ps1 | iex`
- **`daydial-v0.3.0-windows-x64.zip`** (about `911 KB`): Portable archive with `daydial.exe` (`1.72 MiB`) and docs.
- **`SHA256SUMS.txt`**: SHA-256 checksums for the installer and portable archive.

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
