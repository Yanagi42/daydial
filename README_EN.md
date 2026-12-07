<div align="center">

<img src="crates/daydial-app/assets/app.svg" width="68" height="68" alt="DayDial icon" />

<h1>DayDial</h1>

<p>
  <strong>Native Windows screen-time tracker and focus chronometer in Rust</strong><br />
  A single <strong>1.56 MiB</strong> executable that stays quietly in the system tray at <strong>2.2 MB</strong> RAM and opens a crisp 416px tray popover on click.
</p>

<p>
  <a href="https://github.com/Yanagi42/daydial/releases/latest"><img src="https://img.shields.io/badge/Download-Windows%2010%20%2F%2011%20x64-1B7A5E?style=flat-square" alt="Download DayDial for Windows 10/11 x64" /></a>
  <img src="https://img.shields.io/badge/Rust-Direct2D-18191C?style=flat-square&logo=rust&logoColor=ECEFF4" alt="Rust + Direct2D" />
  <img src="https://img.shields.io/badge/Single%20Exe-1.56%20MiB-2F343D?style=flat-square" alt="1.56 MiB Single Exe" />
  <img src="https://img.shields.io/badge/Daemon%20RAM-2.2%20MB-2F343D?style=flat-square" alt="2.2 MB Daemon RAM" />
  <img src="https://img.shields.io/badge/Local%20Only-Zero%20Network-B87314?style=flat-square" alt="Local Only Zero Network" />
  <img src="https://img.shields.io/badge/License-MIT-5E6068?style=flat-square" alt="MIT License" />
</p>

<p>
  <a href="README.md">简体中文</a> · <strong>English</strong>
</p>

> [!NOTE]
> **UI Language**: The native Direct2D desktop dashboard and tray/pill menus are currently in **Simplified Chinese**. The CLI (`daydial today|summary|report|export|search|log|annotate`), Markdown standup/range reports (`--lang en`), Windows installer wizard, and documentation support English.

<p>
  <a href="#download--install">Download &amp; Install</a> ·
  <a href="#features">Features</a> ·
  <a href="#on-demand-focus-pill">On-Demand Pill</a> ·
  <a href="#windows-edge-cases">Windows Edge Cases</a> ·
  <a href="#architecture--benchmarks">Architecture &amp; Benchmarks</a> ·
  <a href="#cli--shortcuts">CLI &amp; Shortcuts</a>
</p>

<br />

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/screenshots/today-dark.png" />
  <source media="(prefers-color-scheme: light)" srcset="docs/screenshots/today-light.png" />
  <img src="docs/screenshots/today-light.png" alt="DayDial Today Timeline and Focus Dashboard" width="96%" />
</picture>

<p>
  <sub>Warm Paper (Light) and Obsidian (Dark) themes synced with the Win11 titlebar and on-demand floating pill.</sub>
</p>

</div>

| Single Binary | Resident Daemon RAM | Panel Open / Close Reclaim | Static PE Imports |
| :---: | :---: | :---: | :---: |
| **`1.56 MiB`** | **`2.2 MB`** | **`90 ms` · 100% reclaimed** | **0 Graphics / 0 Network DLLs** |

<br />

## Features

### Tray Popover First & Calm Full Review

Left-click the system tray icon to pop open a borderless `416×544` tray popover right above the taskbar—click outside or press `Esc` to dismiss and reclaim 100% of graphics memory. Inspect your active/deep totals, hover-scrub the timeline, click any app row to drill down into its time spans, start a `25m / 45m` focus sprint, or expand (`⤢`) into the full review window.

<table>
  <tr>
    <td width="50%" align="center" valign="top">
      <img src="docs/screenshots/popover-light.png" alt="416px Tray Popover (Warm Paper Light)" width="76%" />
      <br /><sub><b>Tray Popover · Light</b> · Click outside to dismiss; click rows to drill down</sub>
    </td>
    <td width="50%" align="center" valign="top">
      <img src="docs/screenshots/popover-dark.png" alt="416px Tray Popover (Obsidian Dark)" width="76%" />
      <br /><sub><b>Tray Popover · Dark</b> · Native Win11 rounded corners &amp; shadow with quick sprint</sub>
    </td>
  </tr>
</table>

### Timeline Diagnostics, Cross-App Projects & One-Key Redaction

DayDial groups activity across editors (VS Code, Cursor, Zed, JetBrains, Visual Studio, Obsidian), Windows Terminal paths, and browser sites into a single project stream without browser plugins. Switching from your editor to a terminal or docs inside the same project keeps your active deep-focus block unbroken.

Switch between `Day | Week | Month` views with stacked daily bars, press `Ctrl+F` for instant cross-day history search (jumping directly to any matching day), log offline activities (`+ 补录` or the optional AFK-return banner) and per-segment category overrides/notes non-destructively in `annotations/`, or drag directly across the timeline to measure any arbitrary span. Press `P` at any time to mask project names, window titles, domains, manual notes, and file paths (`Project A`, `site-01`) across all four views, the floating pill, share cards, Markdown reports, and CLI output.

<table>
  <tr>
    <td width="50%" align="center" valign="top">
      <img src="docs/screenshots/week-light.png" alt="Week and Month Rollups" width="100%" />
      <br /><sub><b>Day / Week / Month Rollups</b> · Stacked daily bars and cross-day project rankings</sub>
    </td>
    <td width="50%" align="center" valign="top">
      <img src="docs/screenshots/today-privacy.png" alt="Zero-Leak Privacy Mode" width="100%" />
      <br /><sub><b>Zero-Leak Privacy Mode (<code>P</code>)</b> · Amber indicator with deterministic project and title masking</sub>
    </td>
  </tr>
</table>

### 20-Week Rhythm Heatmap & Chronotype Curve

Open the Rhythm tab (`2`) to review a 20-week focus heatmap, single-day spotlight, 24-hour chronotype curve, and 8-week trend. Click any cell in the heatmap to jump straight to that day's timeline.

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/screenshots/rhythm-dark.png" />
    <source media="(prefers-color-scheme: light)" srcset="docs/screenshots/rhythm-light.png" />
    <img src="docs/screenshots/rhythm-dark.png" alt="20-Week Focus Heatmap and Chronotype Curve" width="96%" />
  </picture>
  <br />
  <sub>20-week focus heatmap, 24-hour chronotype distribution, and 8-week trend.</sub>
</p>

### Native App Icons, Custom Categories & 3:2 Share Cards

App lists extract real 16×16 Windows executable icons (`SHGetFileInfoW`) with monogram fallbacks. Click any category pill to reassign or ignore an app, author rules with wildcards, linear-time regex (`re:...`), and exclusions (`!keyword` / `!re:...`), or create custom categories using 8 dual-theme swatches and `Deep` / `Neutral` / `Distraction` focus roles; rule updates recalculate history live without modifying raw logs.

From the Share tab (`4`), copy compact or detailed Markdown standup reports or export `720×480` SVG and `1440×960` (3×) redacted PNG focus cards.

<table>
  <tr>
    <td width="50%" align="center" valign="top">
      <img src="docs/screenshots/projects-light.png" alt="Projects, Rules, and Collector Settings" width="100%" />
      <br /><sub><b>Projects, Rules &amp; Hygiene (<code>3</code>)</b> · Custom categories, daily deep goals, and title-less mode</sub>
    </td>
    <td width="50%" align="center" valign="top">
      <img src="docs/screenshots/projects-capsule-light.png" alt="On-Demand Pill and Nudge Settings" width="100%" />
      <br /><sub><b>Pill &amp; Nudge Settings</b> · Pinned pill toggle, display mode, soft nudge thresholds, and quick timers</sub>
    </td>
  </tr>
  <tr>
    <td width="50%" align="center" valign="top">
      <img src="docs/screenshots/share-dark.png" alt="Share and Standup Reports View" width="100%" />
      <br /><sub><b>Reports &amp; Share (<code>4</code>)</b> · Live 3:2 card preview and one-click Markdown copy</sub>
    </td>
    <td width="50%" align="center" valign="top">
      <img src="docs/screenshots/share-card.png" alt="Exported 3x Redacted Focus Card PNG" width="100%" />
      <br /><sub><b>Exported 3× Redacted Card</b> · <code>1440×960</code> PNG and vector SVG output</sub>
    </td>
  </tr>
</table>

<br />

## On-Demand Focus Pill

By default, DayDial stays hidden in the system tray so your desktop remains uncluttered; left-click the tray icon whenever you want to inspect your day. The zero-D2D CPU-SDF floating pill surfaces only when timing or pacing feedback is actually useful:

- **Focus & Break Countdowns**: Start a `25 / 45 / 60m` focus sprint from the tray menu or dashboard. The pill counts down per second, tracks distraction switches during the sprint, chimes softly on completion (`user32!MessageBeep`), and lets you extend by 10 minutes or start a `5m` break before tucking back into the tray.
- **Soft Distraction & Stretch Nudges**: Surfaces quietly if you remain in distraction apps past your threshold (default `15m`) or spend over `60m` continuously on screen without a break. Returning to work or stepping away resets and hides the pill automatically, or snooze for 20 minutes from the context menu.
- **Temporary State Indicators**: Surfaces during timed pause (`30m / 1h`) or active Privacy Mode (`P`) so you never forget tracking is paused or redacted.
- **Optional Pinned Mode**: If you prefer keeping the pill visible, it defaults to a quota-style **Daily Deep Goal** progress view (`1h 42m/2h`), with an option to switch to live activity streak or top-edge auto-hide.

<p align="center">
  <img src="docs/screenshots/capsule-states.png" alt="On-Demand Focus Pill States in Warm Paper Light and Obsidian Dark" width="94%" />
  <br />
  <sub>CPU-SDF pill states across Warm Paper Light and Obsidian Dark: focus/break timers, daily goal quota view, distraction and stretch nudges, privacy/pause indicators, minimal mode, and hover summary card.</sub>
</p>

<br />

## Windows Edge Cases

1. **Narrow Event-Driven Hooks**: A dedicated 64 KiB `daydial-hook-pump` thread registers only `EVENT_SYSTEM_FOREGROUND` and `EVENT_OBJECT_NAMECHANGE` (`< 2 µs` callback), feeding 1.5s debouncing, 5s anti-starvation commits, and local midnight splitting.
2. **UWP & Elevated Window Resolution**: Unwraps `ApplicationFrameHost.exe` child windows (`CoreWindow` / `DesktopWindowContentBridge`) with splash-screen follow-up checks and falls back to rate-limited Toolhelp32 snapshots when elevated processes return `ERROR_ACCESS_DENIED`.
3. **3-Signal AFK Detection**: Cuts segments immediately on lock, display-off, or suspend with infinite kernel waits; handles 49.7-day `GetTickCount` wraparound with idle-tail backfilling; lazily checks WASAPI audio peaks and fullscreen state only after 60s idle and only for media/meeting foreground windows.
4. **Plugin-Free Context + Opt-In UIA Hostname**: Extracts IDE workspaces, terminal paths, and common sites directly from window titles. An optional UIA browser reader (**OFF by default**) reads only the address bar hostname after 2s dwell on a low-priority thread, stripping paths and query strings in place.

<br />

## Architecture & Benchmarks

A single `daydial.exe` runs in two isolated processes with `D2D1CreateFactory` and `DWriteCreateFactory` loaded dynamically only in `--panel`:

```mermaid
flowchart LR
  Hooks["Win32 Hook + WTS/Power<br/>(64 KiB Pump Thread)"] --> Worker["Collector Worker<br/>UWP · 3-Signal AFK · Title Parser"]
  Worker --> Store["Local Store (%LOCALAPPDATA%\\DayDial)<br/>events/YYYY-MM-DD.jsonl · live_state.json · daily_summaries.json"]
  Worker --> Daemon["Resident Daemon daydial.exe (2.3 MB)<br/>System Tray + On-Demand CPU-SDF Pill"]
  Daemon <-->|"WM_APP_* IPC"| Panel["On-Demand Panel daydial.exe --panel (33.8 MB)<br/>Direct2D + DirectWrite · 100% RAM Reclaimed on Close"]
  Store --> Panel
  Store --> CLI["Sync CLI (today / summary / report / export / search / purge / doctor)"]
```

Measured on Windows 11 x64 (`rustc 1.100.0` `x86_64-pc-windows-gnu`, LTO + stripped):

| Metric | Measured |
| :--- | ---: |
| Portable binary (`daydial.exe`) | **`1.56 MiB`** |
| Resident daemon Private Bytes | **`2.2 MB`** (`2.02 MiB` live silent tray, zero WIC) |
| Panel open peak Private Bytes | **`32.5–33.8 MB`** (17 view/theme/privacy renders) |
| Daemon Private Bytes after panel closes | **`2.2 MB`** (100% panel RAM reclaimed) |
| Cold / warm panel open | **`97.3 ms` / `89.5 ms`** |
| Static PE imports (`objdump -p`) | **15** system DLLs · **0** D2D / DWrite / WARP / WIC / UIA / network DLLs |
| Workspace test suite | **`148 / 148` passing** (`core` 52 · `collector` 46 · `ui` 30 · `app` 20), 0 warnings |

<br />

## Download & Install

### 1. Windows Installer (Recommended)

Download `DayDial-Setup-0.2.1-x64.exe` (`2.6 MiB`) from [GitHub Releases](https://github.com/Yanagi42/daydial/releases/latest):

- **Zero admin required**: Installs per-user to `%LOCALAPPDATA%\Programs\DayDial`, keeping user history and rules separated in `%LOCALAPPDATA%\DayDial`.
- **Clean integration**: Creates a Start Menu shortcut, with optional silent login autostart (`--silent`) and User `PATH` registration for the `daydial` CLI.
- **Standard uninstall**: Removable from Windows **Settings → Apps → Installed apps**; upgrades preserve data automatically and interactive uninstall prompts before deleting `%LOCALAPPDATA%\DayDial`.

> **SmartScreen note**: Because this personal open-source release is not signed with a commercial Authenticode certificate, Windows SmartScreen may show a warning on first run. Choose **More info → Run anyway**, and verify checksums against `SHA256SUMS.txt` if desired.

### 2. PowerShell One-Liner (Install / Upgrade / Uninstall)

Downloads the latest Windows x64 archive, verifies `SHA256SUMS.txt`, installs to `%LOCALAPPDATA%\Programs\DayDial`, adds Start Menu & User `PATH`, and registers DayDial in Windows Installed Apps:

```powershell
# Install or upgrade to the latest release
irm https://raw.githubusercontent.com/Yanagi42/daydial/main/install.ps1 | iex

# Install and enable silent login autostart
& ([scriptblock]::Create((irm https://raw.githubusercontent.com/Yanagi42/daydial/main/install.ps1))) -Autostart

# Uninstall (preserves %LOCALAPPDATA%\DayDial by default)
& ([scriptblock]::Create((irm https://raw.githubusercontent.com/Yanagi42/daydial/main/install.ps1))) -Uninstall

# Uninstall and remove all local history and config
& ([scriptblock]::Create((irm https://raw.githubusercontent.com/Yanagi42/daydial/main/install.ps1))) -Uninstall -Purge
```

### 3. Portable ZIP

Download `daydial-v0.2.1-windows-x64.zip` (about `820 KB`) from [GitHub Releases](https://github.com/Yanagi42/daydial/releases/latest), extract, and run `daydial.exe`. To keep history and config alongside the executable, place an empty `daydial.portable` file or a `data\` folder next to `daydial.exe` (or pass `--portable`).

<details>
<summary><b>Build, verify &amp; package locally from source</b></summary>

<br />

Requires Rust (`x86_64-pc-windows-gnu`) and MinGW `windres` (plus Inno Setup 6 via `winget install --id JRSoftware.InnoSetup --scope user` if building the installer):

```powershell
cargo test --workspace --all-targets
cargo build --release --workspace
copy target\release\daydial.exe .\daydial.exe
.\daydial.exe --self-test --allow-multiple
.\daydial.exe --capture .\captures --demo --allow-multiple

# Build DayDial-Setup-<ver>-x64.exe, portable ZIP, and SHA256SUMS.txt into dist\v<ver>\
.\scripts\package-release.ps1
```

</details>

<br />

## CLI & Shortcuts

Use `daydial` directly after installing (or `.\daydial.exe` in portable mode):

```powershell
# Explore 20 weeks of deterministic demo data (writes nothing to disk)
daydial --demo

# Start background tracking and open the dashboard (autostart passes --silent)
daydial

# Synchronous CLI queries, arbitrary date ranges, offline logging & exports
daydial today --demo
daydial summary --days 14 --demo
daydial summary --since 2026-11-24 --until 2026-12-01 --demo
daydial report --since 2026-11-24 --until 2026-12-01 --lang en --demo --privacy
daydial report --demo --privacy --compact --copy
daydial status
daydial search rust-lang --days 30 --privacy
daydial log "Architecture Review" --from 14:00 --to 14:45 --cat media_meeting --project daydial
daydial annotate --date 2026-12-01 --from 10:00 --to 10:30 --cat engineering --note "Release triage"
daydial purge --app WeChat.exe
daydial doctor --privacy
daydial export --demo --svg card.svg --dark --privacy
daydial export --demo --png card.png --dark --privacy
```

| Shortcut | Action | Shortcut | Action |
| :--- | :--- | :--- | :--- |
| `1` – `4` | Switch Today / Rhythm / Projects & Rules / Share | `P` | Toggle Privacy Mode (synced across UI, pill & exports) |
| `Ctrl+F` | Cross-day history search overlay (click hit to jump) | `D` | Toggle Warm Paper (Light) / Obsidian (Dark) theme |
| `←` / `→` | Previous / next day, week, or month | `Ctrl+C` | Copy current Markdown report to clipboard |
| `T` / `R` | Jump to today / refresh local activity data | `Esc` | Dismiss modal/selection, press again to close panel |

## Privacy & Non-Goals

DayDial contains no network crates in `Cargo.lock` and imports no networking DLLs (`ws2_32.dll`, `winhttp.dll`, `wininet.dll`), verified by unit tests, CI, and `--self-test`. Raw logs are stored locally as daily append-only JSONL files in `%LOCALAPPDATA%\DayDial` (or `./data` in portable mode), with manual offline logs/notes layered non-destructively in `annotations/` and rolling local crash diagnostics in `crash.log`. See [SECURITY.md](SECURITY.md) for checksum and build-provenance verification (`gh attestation verify`). Cloud sync, accounts, screen capture, and app blocking are intentionally out of scope.

## License

[MIT](LICENSE)
