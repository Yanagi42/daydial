# Security Policy

## Local-Only & Zero-Network Architecture

DayDial is designed as a **strictly offline, local-only** Windows application:

- **Zero network stack**: `Cargo.lock` contains no HTTP, socket, TLS, or telemetry crates, and `daydial.exe` has zero static imports of `ws2_32.dll`, `winhttp.dll`, or `wininet.dll`. Both invariants are enforced automatically in unit tests, CI, and `--self-test`.
- **Plain local storage**: Raw activity segments (`events/YYYY-MM-DD.jsonl`), optional manual annotations (`annotations/YYYY-MM-DD.jsonl`), rules, and rolling crash diagnostics (`crash.log`, capped at 64 KiB) are stored strictly under `%LOCALAPPDATA%\DayDial` (or `./data` in portable mode).
- **Minimal data surface**: Browser address-bar domain inspection (UI Automation) is **off by default** and, when enabled, extracts hostnames only (stripping paths, query strings, credentials, and fragments). Window-title recording can be disabled while keeping local classification active.

## Verifying Official Releases

Every official GitHub Release publishes `SHA256SUMS.txt` and SLSA-style GitHub Artifact Attestations (`actions/attest-build-provenance`):

```powershell
# 1. Verify SHA-256 checksum
Get-FileHash .\daydial-v0.3.1-windows-x64.zip -Algorithm SHA256

# 2. Verify GitHub build provenance attestation (requires GitHub CLI `gh`)
gh attestation verify .\daydial-v0.3.1-windows-x64.zip --owner Yanagi42
```

## Reporting a Vulnerability

If you discover a security or privacy issue (for example, a Privacy Mode redaction leak, unsafe Win32 FFI handling, or installer privilege/PATH defect):

1. Please **do not** open a public issue with sensitive reproduction details.
2. Use **GitHub Private Vulnerability Reporting** (`Security` -> `Report a vulnerability`) on [Yanagi42/daydial](https://github.com/Yanagi42/daydial/security/advisories/new).
3. Include the DayDial version (`daydial --version`), Windows build, and minimal reproduction steps.

We aim to acknowledge reports within 72 hours and ship a verified patch promptly.
