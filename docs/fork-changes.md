# Fork changes — offline Skydive clone

This repo is a fork of [walidboulanouar/freefall](https://github.com/walidboulanouar/freefall)
(MIT, © Freefall contributors; see `LICENSE`). The plan it implements is in
[docs/offline-skydive-implementation-plan.md](offline-skydive-implementation-plan.md);
the pre-fork audit and its GO decision are in
[docs/audit/phase0-security-audit.md](audit/phase0-security-audit.md).

**Pinned base commit:** `8fc22dd0255aebf05d1aa777dd2920ebdcdd472a` (Freefall 0.3.0, 2026-12-17).
**Working branch:** `bionic/skydive`. Upstream is the `upstream` remote; pull deliberately.

## Runtime requirements on this machine

- Python **3.13** for the brain venv (`.venv`). Python 3.14 drifts from the
  Rust parity tables and the timing-calibrated gate tests (audit finding M1).
- Rust toolchain: invoke through
  `~/.rustup/toolchains/stable-x86_64-unknown-linux-gnu/bin` (the rustup
  proxies mis-detect argv0 under this agent harness).
- LM Studio at `http://localhost:1234` is the only model server.

## Changes on top of the pinned commit

1. **`clients/linux/scripts/e2e.sh` — hermetic e2e on a Wayland desktop**
   (commit f74039c). Force `GDK_BACKEND=x11`, `XDG_SESSION_TYPE=x11`,
   `ATSPI_DBUS_IMPLEMENTATION=dbus-daemon` and a private `XDG_RUNTIME_DIR`,
   so the fixtures draw on Xvfb and the AT-SPI Registry activates without a
   systemd user session (dbus-broker distros).

2. **Offline core (Phase 2)** — `FREEFALL_OFFLINE=1` or `offline = true` in
   the config file:
   - `config.py`: new `offline` field; `check_base_url` refuses any
     non-loopback provider URL in offline mode.
   - `safety/egress.py`: new `check_offline(cfg)`, called from
     `load_config`. Unnamed hosted jobs are downgraded to their local forms
     (local decider, stt off, live off); named remote specs are refused.
   - `providers/_http.py`: `set_offline` / `check_offline_url` — the shared
     HTTP client refuses a non-loopback origin, so a hardcoded default URL
     can never dial out silently.
   - `cli.py`: `update`, `models` and `speech-model install` refuse to run
     in offline mode instead of fetching.
   - `tests/test_offline_lockdown.py`: coverage for all of the above.

   Exit criterion (Phase 2): with networking blocked, a task runs against
   LM Studio and nothing tries to connect. Verified with the Xvfb harness
   against `lmstudio:qwen4-35b-a3b-abliterated-ud`.

## Not changed yet (plan milestones ahead)

- Phase 3: Wayland ScreenCast/RemoteDesktop portals on the real session.
- Phase 4: click-through Linux overlay (`clients/linux/src/overlay.rs`).
- Phase 5: MCP client (`src/freefall/mcp_client/`), `CALL` command line,
  untrusted-output marking (`src/freefall/safety/untrusted.py`).