# Phase 0 — pre-fork security audit

**Base:** walidboulanouar/freefall, MIT, pinned commit
`8fc22dd0255aebf05d1aa777dd2920ebdcdd472a` ("Freefall 0.3.0", 2026-12-17).
**Scope:** ~29.6k lines Python (`src/freefall`), ~30k lines Rust
(`clients/{core,linux,windows,protocol,brain}`).
**Method:** read-only static review plus dynamic verification on this machine
(CachyOS, KDE Wayland, LM Studio at localhost:1234). Nothing was executed
before this audit; the fork in this repo starts at the pinned commit.

## What was checked

| Area | Method | Result |
| --- | --- | --- |
| Install/build hooks | Read `scripts/install.sh`, `Makefile`, `pyproject.toml`; searched for `build.rs` | Clean: pinned deps only, no `curl \| sh`, no build scripts in any Rust crate, no system-wide installs |
| Supply chain | `pyproject.toml` exact pins; `scripts/brain-lock.txt` sha256-hashed lock; `clients/Cargo.lock` | Exact pins everywhere; hash-locked wheel set for the shipped brain |
| Hidden network / telemetry | Grepped every URL in Python; read `telemetry.py`, `update.py`, `catalog.py` | Telemetry is local-only JSONL (`runs/`, mode 0600). Outbound calls exist but are user/command-triggered: update checks (api.github.com), model catalog, Hugging Face speech-model downloads, cloud provider defaults (see M2) |
| Command injection | Grepped `shell=True`, `os.system`, `eval(` | None in the brain; all `subprocess` calls use argv lists with timeouts |
| Privilege / device abuse | Grepped `uinput`, `/dev/` in Rust clients | No uinput; input is XTest (X11) or the RemoteDesktop portal (Wayland); capture is X11 root/Composite or ScreenCast portal |
| Unsafe Rust | Counted `unsafe` in linux+core | 2 lines total |
| MCP server auth | Read `server/__init__.py`, `mcp/__init__.py` | Control server: 127.0.0.1, per-run 32-byte random token, HMAC challenge/response, token file under `~/.freefall` with owner ACLs; HTTP MCP: bearer token ≥32 chars, `hmac.compare_digest`, constant-time |
| Clipboard / credential leaks | `redact.py`, config key handling | Keys are read from env and never printed; URL/key redaction exists for logs |
| Command parser + safety gate (adversarial) | Ran the upstream suites: `pytest` (full), `cargo test --workspace` (full), `clients/linux/scripts/e2e.sh` | All pass (see below). Gate deny patterns verified linear-time on adversarial repeats (soft hyphens, Unicode tricks, repeated pipes), Rust↔Python gate parity fixtures match |
| Live behaviour | Xvfb e2e with the scripted fake model against the real brain; live dry-run with `lmstudio:qwen4-35b-a3b-abliterated-ud` | Client ↔ brain ↔ LM Studio loop works; model saw the screen correctly; dry-run injected nothing |

## Findings

**Critical: 0. High: 0.**

**M1 (Medium) — Python 3.14 drift.** On Python 3.14 two upstream tests fail:
`test_lines_parity_fixture` (Unicode 16 assigns U+1C89/U+1C8A, changing
normalisation that the Rust `pycompat` tables deliberately mirror for
Python ≤ 3.13) and `test_gate_backtracking` (its 10 ms cap was tuned on
M-series Macs with Python 3.11–3.13; worst case here is 10.7 ms, growth
still linear). *Mitigation applied:* the runtime venv uses **Python 3.13.18**;
full pytest suite is green there. Keep the brain on 3.13 until the Rust
parity tables are rebased.

**M2 (Medium) — outbound network calls in upstream defaults.** Update checks
reach api.github.com, the model catalog fetches remote JSON, speech models
download from huggingface.co, and cloud providers are defaults when keys are
present. None run implicitly during a task with a local provider, but the
plan's offline core requires enforcement. *Mitigation planned (Phase 2):*
refuse non-localhost provider URLs, disable update checks and catalog
fetches, allow outbound only for MCP servers marked `network = "online"`.

**L1 (Low) — Windows loopback port** requires presenting the run token
(documented, code-reviewed); irrelevant on Linux.

**L2 (Low) — timing-calibrated tests** can flake on slower/other hardware
(see M1). Not a security issue.

**Environment notes (not upstream bugs):** on this desktop the harness
exports `APPIMAGE`, `GDK_BACKEND=wayland` and a stale `$XDG_RUNTIME_DIR`
at-spi socket; `e2e.sh` was patched (commit f74039c) to force the X11 GDK
backend, `XDG_SESSION_TYPE=x11`, `ATSPI_DBUS_IMPLEMENTATION=dbus-daemon`
(dbus-broker cannot activate the AT-SPI Registry without a systemd user
session) and a private runtime dir.

## Decision

**GO.** Fork at `8fc22dd` and build on it. Conditions carried forward:
run the brain on Python 3.13 (M1), land the Phase 2 offline lockdown
before any real-session use (M2), and re-run this audit's test set after
each upstream pull.