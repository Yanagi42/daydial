# DayDial — Project Engineering Guide

Native Windows Rust automatic time & focus chronometer built as a 4-crate Cargo workspace producing one portable executable (`daydial.exe`).

## Workspace Layout

- `crates/daydial-core` — Pure Rust (**zero `windows` crate**, zero SQLite, zero `regex`, zero network). Domain model (`model.rs`), rolling daily JSONL, incremental cache, search & atomic purge (`storage.rs`), 1.5s debounce & midnight splitter (`merger.rs`), zero-regex rules & custom categories (`rules.rs`), deep-focus, fragmentation & Day/Week/Month rollup analytics (`analytics.rs`), zero-leak `Redactor` (`privacy.rs`), Markdown/CSV/JSON exports (`report.rs`), 720×480 SVG card (`card_svg.rs`), and deterministic SplitMix64 `--demo` generator (`demo.rs`).
- `crates/daydial-collector` — Event-driven Win32 collector: 64 KiB `daydial-hook-pump` (`hook.rs`), UWP `ApplicationFrameHost.exe` unwrapping & elevated Toolhelp32 fallback (`uwp.rs`), 3-signal AFK with 49.7-day rollover safety & context-gated WASAPI (`afk.rs`), zero-plugin title parser (`title.rs`), opt-in hostname-only UIA reader (`uia.rs`, OFF by default), and 128 KiB worker (`engine.rs`) with timed pause and lazy app-path recording.
- `crates/daydial-ui` — Dual-theme RGBA tokens & 8 custom category swatches (`theme.rs`), zero-D2D Win32 helpers (`platform.rs`), zero-D2D CPU-SDF + 2× GDI layered Focus Capsule with timed pause & top-edge auto-hide (`capsule.rs`), panel-only dynamically loaded Direct2D/DirectWrite + WIC PNG encoder + `SHGetFileInfoW` 16×16 app icon cache (`d2d.rs`), shared widgets & Floating Category Picker (`widgets.rs`), and 4-view dashboard (`panel/{mod,today,rhythm,projects,share}.rs`).
- `crates/daydial-app` — Single `daydial.exe` host (`main.rs`, `ipc.rs`, `cli.rs`, `daemon_host.rs`, `panel_host.rs`, `self_test.rs`, `capture.rs`), `build.rs` (MinGW `windres`), `app.rc`, `app.manifest`, and multi-res `.ico` assets.

## Build, Test & Verification Commands

Toolchain: `x86_64-pc-windows-gnu` with MinGW `windres`.

```powershell
# Run full workspace unit test suite (130 tests, must stay 0 warnings)
cargo test --workspace --all-targets

# Build optimized stripped LTO single binary (~1.71 MiB)
cargo build --release --workspace

# Verify PE static IAT contains zero D2D / DWrite / WIC / WARP / UIA / network DLLs
objdump -p target\release\daydial.exe | rg -i 'DLL Name:'

# Run automated dual-process RAM, DLL isolation, latency & privacy self-test
.\target\release\daydial.exe --self-test --allow-multiple

# Generate all headless offscreen WIC+D2D visual QA captures (zero visible windows)
.\target\release\daydial.exe --capture .\captures --demo --allow-multiple
```

## Non-Negotiable Invariants

1. **Zero Static Graphics / Network IAT**: Never add static imports to `d2d1.dll`, `dwrite.dll`, `windowscodecs.dll`, `d3d10warp.dll`, `UIAutomationCore.dll`, `ws2_32.dll`, or `winhttp.dll`. Keep `D2D1CreateFactory` & `DWriteCreateFactory` dynamically loaded via `LoadLibraryW` + `GetProcAddress`, and avoid `Matrix3x2::rotation` / `Matrix3x2::default()` helpers that pull `D2D1MakeRotateMatrix` into `libwindows.rlib`.
2. **Resident RAM Budget**: Keep resident daemon `daemon_priv_mb < 6.0 MB` (measured `2.4 MB`) and 100% RAM reclamation when `--panel` exits.
3. **FFI & Modal Loop Safety**: Never hold `RefCell::borrow_mut()` across Win32 modal loops (`TrackPopupMenu`, `GetSaveFileNameW`) or synchronous child-control messages (`SetWindowTextW` -> `WM_COMMAND`). Use `try_borrow_mut()` in all `extern "system"` window procedures.
4. **Zero-Leak Privacy Mode (`P`)**: Any new UI view, tooltip, CLI command, or export path must route project names, domains, window titles, paths, and browser app labels through `daydial_core::privacy::Redactor`.
5. **Backward Compatibility**: Keep both `daydial.exe` and legacy `trace.exe` (and `DayDial*` / `Trace*` window classes) in self-tracking ignore and shell-chrome filters, and accept both `daydial.portable` and legacy `trace.portable` markers in `DataDir`.
6. **No Persistent GUI from Agent Terminals**: Never leave `daydial.exe` or `daydial.exe --panel` running from automated sessions; use `--self-test --allow-multiple` and `--capture` for verification.
