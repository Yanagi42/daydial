<div align="center">

<img src="crates/daydial-app/assets/app.svg" width="68" height="68" alt="DayDial icon" />

<h1>DayDial</h1>

<p>
  <strong>A native Windows screen-time tracker and focus chronometer in Rust and Direct2D.</strong><br />
  One <strong>2.41 MiB</strong> executable that sits in the system tray at <strong>2.3 MB</strong> RAM, strictly offline. Switching across your editor, terminal, and browser inside the same project never breaks Deep Focus — plus custom Focus Groups and 1-click folder rules.
</p>

<p>
  <a href="https://apps.microsoft.com/detail/9P5R35GLT0PZ?cid=github_readme"><img src="https://img.shields.io/badge/Microsoft_Store-Get_it_on_Windows-0078D4?style=flat-square" alt="Get DayDial on Microsoft Store" /></a>
  <a href="https://github.com/Yanagi42/daydial/releases/latest"><img src="https://img.shields.io/badge/Download_v0.5.0-Windows%2010%20%2F%2011%20x64-1B7A5E?style=flat-square" alt="Download DayDial v0.5.0 for Windows 10/11 x64" /></a>
  <img src="https://img.shields.io/badge/Rust-Direct2D-18191C?style=flat-square&logo=rust&logoColor=ECEFF4" alt="Rust + Direct2D" />
  <img src="https://img.shields.io/badge/Single%20Exe-2.41%20MiB-2F343D?style=flat-square" alt="2.41 MiB Single Exe" />
  <img src="https://img.shields.io/badge/Daemon%20RAM-2.3%20MB-2F343D?style=flat-square" alt="2.3 MB Daemon RAM" />
  <img src="https://img.shields.io/badge/Local%20Only-Zero%20Network-B87314?style=flat-square" alt="Local Only Zero Network" />
  <img src="https://img.shields.io/badge/License-MIT-5E6068?style=flat-square" alt="MIT License" />
  <a href="https://linux.do"><img src="https://img.shields.io/badge/LINUX%20DO-Community-1B7A5E?style=flat-square" alt="LINUX DO Community" /></a>
</p>

<p>
  <a href="README.md">简体中文</a> · <strong>English</strong>
</p>

<p>
  <a href="#download--install">Download &amp; Install</a> ·
  <a href="#features">Features</a> ·
  <a href="#scope--privacy">Scope &amp; Privacy</a> ·
  <a href="#windows-edge-cases">Windows Edge Cases</a> ·
  <a href="#architecture--benchmarks">Architecture &amp; Benchmarks</a> ·
  <a href="#cli--shortcuts">CLI &amp; Shortcuts</a>
</p>

</div>

> [!NOTE]
> **Bilingual UI**: DayDial ships with full **English and Simplified Chinese** support across the native Direct2D dashboard, tray/capsule menus, CLI, Markdown standup/range reports (`--lang en|zh|auto`), installer wizard, and documentation — switch live anytime from the top bar (`EN` / `中文`) or Preferences.

> **Recommended**: install from [**Microsoft Store**](https://apps.microsoft.com/detail/9P5R35GLT0PZ?cid=github_readme) (Microsoft-signed, zero SmartScreen warning, automatic updates), or download the standalone installer **`DayDial-Setup-0.5.0-x64.exe`** (about `2.9 MiB`, per-user) or portable **`daydial-v0.5.0-windows-x64.zip`** (about `1.2 MiB`, extract & run) from [GitHub Releases](https://github.com/Yanagi42/daydial/releases/latest).

```powershell
# Or install/upgrade in one line via PowerShell (verifies SHA-256, zero admin)
irm https://raw.githubusercontent.com/Yanagi42/daydial/main/install.ps1 | iex
```

<div align="center">

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/screenshots/today-dark.png" />
  <source media="(prefers-color-scheme: light)" srcset="docs/screenshots/today-light.png" />
  <img src="docs/screenshots/today-light.png" alt="DayDial Today Timeline and Focus Dashboard" width="96%" />
</picture>

<p>
  <sub>Warm Paper (Light) and Obsidian (Dark) themes synced with the Windows 11 titlebar.</sub>
</p>

</div>

| Single Binary | Resident Daemon RAM | Panel Close Reclaim | Static PE Imports |
| :---: | :---: | :---: | :---: |
| **`2.41 MiB`** | **`2.3 MB`** | **100% graphics RAM freed** | **0 D2D Stack / 0 Network DLLs** |

<br />

## Features

### Quiet Tray Resident, 416px Popover on Click

Checking how your day is going should not mean keeping a browser tab or full dashboard open. Left-clicking the tray icon opens a borderless `416×544` popover docked above the taskbar. Clicking outside or pressing `Esc` closes the panel process and returns 100% of its graphics memory to Windows. Inside the popover you can check Active vs. Deep Focus totals, scrub the timeline, click any app row to inspect its exact spans, start or pause a `25 / 45 / 60m` or custom-duration (`1–180m`) sprint, or expand into the full review window.

<table>
  <tr>
    <td width="50%" align="center" valign="top">
      <img src="docs/screenshots/popover-light.png" alt="416px Tray Popover (Warm Paper Light)" width="76%" />
      <br /><sub><b>Tray Popover · Light</b> · Dismisses on blur; click rows to drill down</sub>
    </td>
    <td width="50%" align="center" valign="top">
      <img src="docs/screenshots/popover-dark.png" alt="416px Tray Popover (Obsidian Dark)" width="76%" />
      <br /><sub><b>Tray Popover · Dark</b> · Native Win11 corners &amp; shadow with quick sprint</sub>
    </td>
  </tr>
</table>

### Unbroken Same-Project Focus, Focus Groups & Folder Rules

A flat list of app durations rarely tells you what actually moved forward. DayDial reads workspace and site cues from VS Code, Cursor, Zed, JetBrains, Visual Studio, Obsidian, Windows Terminal paths, and common browser titles to merge your editor, terminal, and docs into one project stream. **Switching between apps inside the same project keeps your Deep Focus block running continuously instead of fragmenting it.**

For cross-tool workflows without a shared project name (such as a document editor + reference manager + docs tabs + AI assistant), **Focus Groups** in Preferences let you bind related desktop apps, web domains/titles, and tool directories into one workflow group. Switching among members sustains an active Deep Focus block, with 1-click quick-pick from recent activity and a live preview of how today's Deep Focus duration and switch count change. Categories & Rules remain the sole source of truth, so distracting items are never silently exempted.

Categorizing large app collections takes one click: the **Folders** tab automatically surfaces recognized game/app libraries (such as Steam) and multi-app shared folders for batch assignment, and the Today category picker lets you toggle in place between classifying a single app or its parent folder (with individual apps always able to override). Built-in categories can be hidden, built-in rules can be collapsed, searched, toggled, or cleared, and custom rules support folder paths (`dir:`), wildcards, linear-time Thompson NFA regex (`re:`, immune to ReDoS), and `!` exclusions—all recalculating history live.

In Activity and Rhythm views, switch `Day | Week | Month | Custom` rollups, drag across the timeline to measure any span, open `14 / 30 / 90`-day project dossiers, press `Ctrl+F` to search historical titles and notes across days, and review a 20-week heatmap with a 24-hour chronotype curve. Click any timeline segment to override its category, reassign its project, or attach a note, or log offline work—all stored append-only under `annotations/` so raw `events/` stay untouched. ClearType typography automatically follows Windows Text Size and can be fine-tuned with `Ctrl +` / `Ctrl -`.

<table>
  <tr>
    <td width="50%" align="center" valign="top">
      <picture>
        <source media="(prefers-color-scheme: dark)" srcset="docs/screenshots/focus-groups-dark.png" />
        <source media="(prefers-color-scheme: light)" srcset="docs/screenshots/focus-groups-light.png" />
        <img src="docs/screenshots/focus-groups-light.png" alt="Focus Groups Studio: group related apps, sites, and folders for continuous Deep Focus" width="100%" />
      </picture>
      <br /><sub><b>Focus Groups</b> · One-click pick from recent tools with live today preview</sub>
    </td>
    <td width="50%" align="center" valign="top">
      <picture>
        <source media="(prefers-color-scheme: dark)" srcset="docs/screenshots/folders-dark.png" />
        <source media="(prefers-color-scheme: light)" srcset="docs/screenshots/folders-light.png" />
        <img src="docs/screenshots/folders-light.png" alt="Folders &amp; Projects: automatic software library detection and 1-click batch rules" width="100%" />
      </picture>
      <br /><sub><b>Folders &amp; Projects</b> · Auto-detected app libraries &amp; 1-click folder rules</sub>
    </td>
  </tr>
</table>

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/screenshots/rhythm-dark.png" />
    <source media="(prefers-color-scheme: light)" srcset="docs/screenshots/rhythm-light.png" />
    <img src="docs/screenshots/rhythm-dark.png" alt="20-Week Focus Heatmap and 24-Hour Chronotype Curve" width="96%" />
  </picture>
  <br />
  <sub>20-week focus heatmap, 24-hour chronotype distribution, and 8-week trend (click any day to open its timeline).</sub>
</p>

<table>
  <tr>
    <td width="50%" align="center" valign="top">
      <img src="docs/screenshots/week-light.png" alt="Week, Month and Custom Range Rollups" width="100%" />
      <br /><sub><b>Day / Week / Month / Custom Rollups</b> · Stacked daily bars, cross-day project rankings &amp; project dossiers</sub>
    </td>
    <td width="50%" align="center" valign="top">
      <img src="docs/screenshots/projects-light.png" alt="Preferences and Rules Sheet" width="100%" />
      <br /><sub><b>Preferences &amp; Rules (<code>3</code>)</b> · Autostart, focus thresholds, hotkeys, retention, ZIP backup, Folders &amp; Focus Groups</sub>
    </td>
  </tr>
</table>

### Global Privacy Mode (`P`), Sensitive Project Lock & 3:2 Share Cards

When sharing your pace in a standup, blog post, or screen recording, press `P` to anonymize project names, window titles, domains, notes, and local folder paths into stable labels (`Project Alpha`, `site-01`). Redaction applies simultaneously to the dashboard, floating pill, share cards, and CLI output, and automatically closes sensitive text editors. If only specific client or private repositories need protection, mark them with **Sensitive Project Lock**: even when global `P` is off, exported share cards, Markdown reports, CSV, JSON, and CLI `today` summaries automatically anonymize locked projects while keeping public projects readable.

From the Share tab (`4`), copy compact or detailed Markdown standups for a single day, week, or custom range (the CLI also supports arbitrary `--since` / `--until` date ranges and `--lang zh|en`), or export `720×480` vector SVG, `1440×960` (3×) PNG focus cards, JSON summaries, and CSV segment tables.

<table>
  <tr>
    <td width="50%" align="center" valign="top">
      <img src="docs/screenshots/today-privacy.png" alt="Zero-Leak Privacy Mode" width="100%" />
      <br /><sub><b>Privacy Mode (<code>P</code>)</b> · Amber status pill with deterministic project and domain masking</sub>
    </td>
    <td width="50%" align="center" valign="top">
      <img src="docs/screenshots/share-dark.png" alt="Share and Standup Reports View" width="100%" />
      <br /><sub><b>Reports &amp; Share (<code>4</code>)</b> · Live 3:2 card preview and one-click Markdown standup copy</sub>
    </td>
  </tr>
</table>

<p align="center">
  <img src="docs/screenshots/share-card.png" alt="Exported 3x Redacted Focus Card PNG" width="66%" />
  <br />
  <sub>Exported <code>1440×960</code> (3×) redacted focus card PNG; also exports as <code>720×480</code> vector SVG.</sub>
</p>

### On-Demand Floating Pill

By default the floating pill stays hidden in the tray so your desktop stays clear. Drawn with pure CPU-SDF (no Direct2D in the daemon), it surfaces only when timing or state feedback helps:

- `25 / 45 / 60m` or custom-duration (`1–180m`) focus sprints and `5m` breaks with pause/resume and `+5m` extension, counting down per second, persisting completed sprints to `annotations/` for Today and standup summaries, and automatically tucking back into the tray 30 seconds after completion (paused while hovered or menu-open).
- Soft nudges when you linger in distraction apps past your threshold (default `15m`) or sit on screen continuously past `60m`; returning to work, stepping away, or snoozing 20 minutes clears it.
- Explicit indicators while tracking is paused (`30m / 1h`) or Privacy Mode (`P`) is active.
- Optional pinned mode showing Daily Deep Goal quota (`1h 42m/2h`), with top-edge auto-hide to a thin peek strip.

<p align="center">
  <img src="docs/screenshots/capsule-states.png" alt="On-Demand Focus Pill States in Warm Paper Light and Obsidian Dark" width="94%" />
  <br />
  <sub>CPU-SDF pill states in Warm Paper Light and Obsidian Dark: timers, daily goal view, distraction and stretch nudges, pause/privacy indicators, and hover summary card.</sub>
</p>

<br />

## Scope & Privacy

DayDial is built for Windows developers, writers, and solo builders who want quiet local-first tracking, quick daily or weekly review, and plain local files without cloud accounts, background screenshots, forced app blocking, or team surveillance.

The offline boundary is enforced in code and CI: `Cargo.lock` contains no HTTP, socket, TLS, or telemetry crates, `daydial.exe` has zero static imports of `ws2_32.dll`, `winhttp.dll`, or `wininet.dll`, the footer `Check Updates ›` link simply opens the Store or GitHub Releases page in your browser, and optional global hotkeys rely strictly on Win32 `RegisterHotKey` rather than low-level keyboard hooks. Data is stored under `%LOCALAPPDATA%\DayDial` (or `./data` in portable mode) as daily append-only `events/YYYY-MM-DD.jsonl`, non-destructive `annotations/YYYY-MM-DD.jsonl`, and rolling local crash diagnostics (`crash.log`, capped at `64 KiB`). Turning off window-title recording keeps title parsing in memory only and writes empty titles to disk, and you can export a local-only ZIP backup anytime from Preferences or via `daydial backup`.

Official releases ship with `SHA256SUMS.txt` and GitHub build provenance attestations (`gh attestation verify`). See [PRIVACY.md](PRIVACY.md) for the privacy policy and [SECURITY.md](SECURITY.md) for verification commands and vulnerability reporting.

<br />

## Windows Edge Cases

Four Windows-specific edge cases handled directly in the collector:

1. **Narrow Event Hooks**: A dedicated 64 KiB `daydial-hook-pump` thread subscribes only to `EVENT_SYSTEM_FOREGROUND` and `EVENT_OBJECT_NAMECHANGE` (`< 2 µs` enqueue), feeding 1.5s debouncing, 5s anti-starvation commits, and local midnight splitting.
2. **UWP & Elevated Windows**: Unwraps `ApplicationFrameHost.exe` child windows (`CoreWindow` / `DesktopWindowContentBridge`) with splash-screen follow-up checks, and falls back to rate-limited Toolhelp32 snapshots when elevated processes return `ERROR_ACCESS_DENIED`.
3. **3-Signal AFK Detection**: Cuts segments immediately on lock, display-off, or suspend with zero-wakeup waits; uses unsigned diffs for 49.7-day `GetTickCount` wraparound with idle-tail backfilling; lazily checks WASAPI audio levels and fullscreen state only after 60s idle and only for media/meeting foreground windows, so background music never keeps a code editor alive.
4. **Plugin-Free Context + Opt-In UIA Hostname**: Extracts IDE workspaces, terminal directories, and common sites from window titles (cleaning Win11 Edge zero-width characters). An optional UIA address-bar reader (**OFF by default**) runs on a low-priority thread after 2s dwell, skips page DOM, and strips paths and query strings in place to keep only the hostname.

<br />

## Architecture & Benchmarks

A single `daydial.exe` runs as two isolated processes. `D2D1CreateFactory`, `DWriteCreateFactory`, `GetSaveFileNameW`, and `DwmSetWindowAttribute` are loaded dynamically via `LoadLibraryExW(..., LOAD_LIBRARY_SEARCH_SYSTEM32)` only when needed, so the background daemon loads 0 Direct2D / DirectWrite / WIC / WARP graphics stack, common dialog, UIA, or network DLLs (PE static imports remain 15 core Win32 system DLLs with 0 network/forbidden imports):

```mermaid
flowchart LR
  Hooks["Win32 Hook + WTS/Power<br/>(64 KiB Pump Thread)"] --> Worker["Collector Worker<br/>UWP · 3-Signal AFK · Title Parser"]
  Worker --> Store["Local Store (%LOCALAPPDATA%\\DayDial)<br/>events/ · annotations/ · live_state.json · daemon_runtime.json · crash.log"]
  Worker --> Daemon["Resident Daemon daydial.exe (2.3 MB)<br/>System Tray + On-Demand CPU-SDF Pill + RegisterHotKey"]
  Daemon <-->|"WM_APP_* IPC"| Panel["On-Demand Panel daydial.exe --panel (25.1–33.0 MB)<br/>Direct2D + DirectWrite · 100% RAM Freed on Close"]
  Store --> Panel
  Store --> CLI["Sync CLI (today / summary / report / export / search / log / annotate / status / backup / purge / doctor)"]
```

Measured on Windows 11 x64 (`rustc 1.100.0` `x86_64-pc-windows-gnu`, LTO + stripped, via `cargo test --workspace --all-targets`, `objdump -p`, and `daydial.exe --self-test --allow-multiple`):

| Metric | Measured | Notes |
| :--- | ---: | :--- |
| Portable binary (`daydial.exe`) | **`2.41 MiB`** | `2,528,768 B`, zero extra runtime DLLs |
| Resident daemon Private Bytes | **`2.3 MB`** | Live silent tray about `2.0–2.3 MB`; zero D2D / DWrite / WARP / WIC loaded |
| Panel peak Private Bytes | **`25.1–33.0 MB`** | Peak across all views × 2 languages × 2 themes × Privacy Mode (33 renders) |
| Daemon RAM after panel closes | **`2.3 MB`** | Child process exits; Windows reclaims 100% of graphics stack memory |
| Panel open latency (cold / warm) | **about `90–115 ms`** | Measured on interactive Windows 11 desktop |
| Static PE imports (`objdump -p`) | **15 core Win32 DLLs · 0 forbidden** | Background daemon loads 0 Direct2D / DirectWrite / WIC / WARP graphics stack, dialog, UIA, or network DLLs |
| Workspace test suite | **`316 / 316` passing** | `core` 117 · `collector` 70 · `ui` 76 · `app` 53, 0 warnings |

<br />

## Download & Install

### 1. Microsoft Store (Recommended, Zero SmartScreen Warning)

Install directly from [**Microsoft Store (DayDial)**](https://apps.microsoft.com/detail/9P5R35GLT0PZ?cid=github_readme) (or search `DayDial` in the Store app). The Store edition is signed by Microsoft (zero SmartScreen prompts), updates silently in the background (flushing active spans and resuming to tray cleanly), registers the `daydial` CLI alias, and integrates with Windows Startup Apps.

> **Store Data Note**: Store updates preserve your history automatically; uninstalling a Store app clears its MSIX `LocalCache` sandbox, so export a one-click local ZIP backup from Preferences before uninstalling (standalone installer, PowerShell, and portable ZIP preserve or prompt first).

### 2. Windows Installer (GitHub Releases)

Download **`DayDial-Setup-0.5.0-x64.exe`** (about `2.9 MiB`) from [GitHub Releases](https://github.com/Yanagi42/daydial/releases/latest). The installer supports English and Simplified Chinese, installs per-user to `%LOCALAPPDATA%\Programs\DayDial` (no admin required) while keeping history in `%LOCALAPPDATA%\DayDial`, and offers optional silent login autostart (`--silent`) and User `PATH` setup. Upgrades preserve history automatically, and interactive uninstall from Windows Settings asks before removing `%LOCALAPPDATA%\DayDial`.

> **SmartScreen note**: Direct GitHub builds are not signed with a commercial Authenticode certificate. On first run, choose **More info → Run anyway** if prompted (or use the Microsoft Store edition above), and verify the release with `SHA256SUMS.txt` or `gh attestation verify` (see [SECURITY.md](SECURITY.md)).

### 3. PowerShell One-Liner (Install / Upgrade / Uninstall)

Downloads the latest x64 archive, checks `SHA256SUMS.txt`, adds Start Menu & User `PATH` (preserving `REG_EXPAND_SZ`), and registers DayDial in Windows Installed Apps:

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

### 4. Portable ZIP

Download **`daydial-v0.5.0-windows-x64.zip`** (about `1.2 MiB`) from [GitHub Releases](https://github.com/Yanagi42/daydial/releases/latest), extract, and run `daydial.exe`. Place an empty `daydial.portable` file or a `data\` folder next to `daydial.exe` (or pass `--portable`) to store everything alongside the binary; otherwise data defaults to `%LOCALAPPDATA%\DayDial\`.

Launching `daydial` starts background tracking and opens the interface; closing the window leaves it running silently in the system tray (login autostart passes `--silent`). To preview 20 weeks of demo data without touching disk, run `daydial --panel --demo --allow-multiple`.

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

### CLI Subcommands (synchronous, pipe-friendly, supports `--json` & `--privacy`; use `.\daydial.exe` in portable mode)

```powershell
# 1. Daily summary & standup reports
daydial today --demo
daydial today --privacy --json
daydial report --demo --privacy --compact --copy

# 2. Arbitrary date ranges & cross-day search
daydial summary --days 14 --demo
daydial summary --since 2026-11-24 --until 2026-12-01 --demo
daydial report --since 2026-11-24 --until 2026-12-01 --lang en --demo --privacy
daydial search rust-lang --days 30 --privacy

# 3. Append-only offline logs & per-segment annotations
daydial log "Architecture Review" --from 14:00 --to 14:45 --cat media_meeting --project daydial
daydial annotate --date 2026-12-01 --from 10:00 --to 10:30 --cat engineering --note "Release triage"

# 4. Share cards & CSV export (sensitive-locked projects are anonymized even without --privacy)
daydial export --demo --svg card.svg --dark --privacy
daydial export --demo --png card.png --dark --privacy
daydial export --demo --csv today.csv --privacy

# 5. Daemon status, local ZIP backup, atomic purge & diagnostics
daydial status
daydial backup --out daydial-backup.zip        # Pure-Rust local Store ZIP of config, rules, events/ & annotations/
daydial purge --app WeChat.exe                 # Preview only. Add --confirm to delete.
daydial purge --before 2026-11-01 --dry-run    # Excludes the cutoff date. Also accepts a day count.
daydial doctor --privacy
```

### Dashboard Shortcuts

| Shortcut | Action | Shortcut | Action |
| :--- | :--- | :--- | :--- |
| `1` – `4` | Switch Activity / Rhythm / Preferences / Share | `P` | Toggle global Privacy Mode (syncs pill & exports, closes editors) |
| `Ctrl+F` | Cross-day history search (expands from popover) | `D` | Toggle Warm Paper (Light) / Obsidian (Dark) theme |
| `←` / `→` | Previous / next day, week, month, or custom range | `Ctrl+C` | Copy current Markdown report to clipboard |
| `T` / `R` | Jump to today / refresh local data | `Ctrl +` / `-` / `0` | Step or reset UI scale (`80%–200%`) |
| `Esc` | Dismiss modal or selection layer by layer; press again to close panel | | |

> Optional system-wide hotkeys (OFF by default, e.g. `Ctrl+Alt+P` for Privacy Mode and `Ctrl+Alt+F` to start/pause a focus sprint) can be enabled in Preferences.

<br />

## Community

Shared with the [LINUX DO](https://linux.do) community — feedback, bug reports, and rule suggestions are always welcome.

## License

Released under the [MIT License](LICENSE).
