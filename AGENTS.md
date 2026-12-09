# DayDial — Project Engineering Guide

Native Windows Rust screen-time tracker and focus chronometer built as a 4-crate Cargo workspace producing one portable executable (`daydial.exe`).

## Workspace Layout

- `crates/daydial-core` — Pure Rust (**zero `windows` crate**, zero SQLite, zero external `regex` crate, zero network). Domain model (`model.rs`), rolling daily JSONL, append-only `annotations/YYYY-MM-DD.jsonl` (`DayAnnotation`), incremental 62-day period cache, range/full-text search & atomic purge (`storage.rs`), 1.5s debounce & midnight splitter (`merger.rs`), built-in linear-time Thompson NFA regex (`mini_regex.rs`) with precompiled exclusion rules & custom categories (`rules.rs`), deep-focus, fragmentation, incremental `LiveMetricsTracker` & Day/Week/Month/custom-range rollup analytics (`analytics.rs`), zero-leak `Redactor` (`privacy.rs`), bilingual Markdown/CSV/JSON exports (`report.rs`), 720×480 SVG card (`card_svg.rs`), and deterministic SplitMix64 `--demo` generator (`demo.rs`).
- `crates/daydial-collector` — Event-driven Win32 collector: 64 KiB `daydial-hook-pump` (`hook.rs`), UWP `ApplicationFrameHost.exe` unwrapping & elevated Toolhelp32 fallback with PID image cache (`uwp.rs`), 3-signal AFK with 49.7-day rollover safety & context-gated WASAPI (`afk.rs`), zero-plugin title parser (`title.rs`), opt-in hostname-only UIA reader (`uia.rs`, OFF by default, direct `VT_BSTR` read with zero `propsys.dll`), and 128 KiB worker (`engine.rs`) with timed pause, distraction/continuous-screen streak tracking, and lazy app-path recording.
- `crates/daydial-ui` — Dual-theme RGBA tokens & 8 custom category swatches (`theme.rs`), zero-D2D Win32 helpers with System32-locked dynamic `comdlg32.dll`/`dwmapi.dll` loading, `StartupApproved\Run` reconciliation, and `HeapCompact` trim (`platform.rs`), zero-D2D CPU-SDF + compact single-line 2× GDI layered Focus Pill (`capsule.rs`, default hidden tray-first with focus/break timers, soft nudges & daily goal view), panel-only dynamically loaded Direct2D/DirectWrite + WIC PNG encoder + `SHGetFileInfoW` 16×16 app icon cache (`d2d.rs`), shared widgets & Floating Category Picker (`widgets.rs`), and Tray Popover + 4-view dashboard + `Ctrl+F` search overlay (`panel/{mod,popover,today,rhythm,projects,share,search}.rs`).
- `crates/daydial-app` — Single `daydial.exe` host (`main.rs` with rolling 64 KiB `crash.log` panic hook, `ipc.rs`, `cli.rs`, `daemon_host.rs`, `panel_host.rs`, `self_test.rs`, `capture.rs`), `build.rs` (MinGW `windres`), `app.rc`, `app.manifest`, and 32-bit BGRA DIB `.ico` assets (zero PNG icon frames in 16–48px so `LoadImageW` never loads WIC in the daemon).

## Build, Test & Verification Commands

Toolchain: `x86_64-pc-windows-gnu` with MinGW `windres`.

```powershell
# Run full workspace unit test suite (181 tests, must stay 0 warnings)
cargo test --workspace --all-targets

# Build optimized stripped LTO single binary (~1.72 MiB)
cargo build --release --workspace

# Verify PE static IAT contains zero D2D / DWrite / WIC / WARP / UIA / comdlg32 / propsys / network DLLs
objdump -p target\release\daydial.exe | rg -i 'DLL Name:'

# Run automated dual-process RAM, DLL isolation, latency & privacy self-test
.\target\release\daydial.exe --self-test --allow-multiple

# Generate all headless offscreen WIC+D2D visual QA captures (zero visible windows)
.\target\release\daydial.exe --capture .\captures --demo --allow-multiple
```

## Non-Negotiable Invariants

1. **Zero Static Graphics / Dialog / Network IAT**: Never add static imports to `d2d1.dll`, `dwrite.dll`, `windowscodecs.dll`, `d3d10warp.dll`, `UIAutomationCore.dll`, `comdlg32.dll`, `propsys.dll`, `ws2_32.dll`, or `winhttp.dll`. Keep `D2D1CreateFactory`, `DWriteCreateFactory`, `GetSaveFileNameW`, and `DwmSetWindowAttribute` dynamically loaded via `LoadLibraryExW(..., LOAD_LIBRARY_SEARCH_SYSTEM32)` + `GetProcAddress`, avoid `Matrix3x2::rotation` / `Matrix3x2::default()`, and keep 16–48px `.ico` frames as 32-bit DIBs so live daemons never pull `IconCodecService.dll` / `WindowsCodecs.dll`.
2. **Resident RAM Budget**: Keep resident daemon `daemon_priv_mb < 6.0 MB` (measured `2.3 MB` in `--self-test`, `~2.0 MiB` live `--silent` tray) and 100% RAM reclamation when `--panel` exits.
3. **FFI & Modal Loop Safety**: Never hold `RefCell::borrow_mut()` across Win32 modal loops (`TrackPopupMenu`, `GetSaveFileNameW`) or synchronous child-control messages (`SetWindowTextW` -> `WM_COMMAND`). Use `try_borrow_mut()` in all `extern "system"` window procedures.
4. **Zero-Leak Privacy Mode (`P`)**: Any new UI view, tooltip, CLI command, or export path must route project names, domains, window titles, paths, and browser app labels through `daydial_core::privacy::Redactor`.
5. **Backward Compatibility**: Keep both `daydial.exe` and legacy `trace.exe` (and `DayDial*` / `Trace*` window classes) in self-tracking ignore and shell-chrome filters, and accept both `daydial.portable` and legacy `trace.portable` markers in `DataDir`.
6. **No Persistent GUI from Agent Terminals**: Never leave `daydial.exe` or `daydial.exe --panel` running from automated sessions; use `--self-test --allow-multiple` and `--capture` for verification.
