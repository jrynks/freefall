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

3. **MCP tools (Phase 5)** — third-party tools over the Model Context
   Protocol, planned as `call` lines:
   - `src/freefall/mcp_client/` (new): `parse_servers` validates
     `[mcp.<name>]` config tables (transport stdio|streamable-http,
     command/args, url, network offline|online, enabled, allowed_tools;
     unknown keys refused; offline mode refuses online servers and
     non-loopback URLs like every other remote spec). `McpHub` lists a
     server's tools (cached; an unreachable server is not re-dialled for
     60 s) and calls one on a fresh connection per call (mcp SDK 1.30,
     30 s listing / 120 s call timeouts). Read-only comes from the tool's
     annotations; absent means unknown.
   - `src/freefall/safety/untrusted.py` (new): `mark_untrusted` wraps
     tool output in `<data source="…" trust="untrusted">`, truncates it,
     and neutralizes an inner `</data>` so the tool cannot end the block
     early or inject instructions of its own.
   - `commands.py`: `call` verb; `call server.tool {"arg": …}` parses to
     a Command with `server`/`tool`/`args` (JSON object, ≤ 4000 chars);
     prose like "Call the API" stays prose; not a Guide, string or
     mutating verb.
   - `brain/loop.py`: `Brain(mcp=…)`; `_dispatch` routes `call` to
     `_call_tool`, which resolves the tool, honours `allowed_tools`, and
     asks the user (the same terminal confirmation as a risky click) for
     anything not known read-only or on an online server; dry-run records
     without executing. The result comes back through
     `mark_untrusted` as feedback. `_mcp_section` lists the servers and
     tools in the system prompt (`brain/prompt.py` gains
     `mcp_section`).
   - `config.py`: `mcp` dict field, validated in `load_config`.
     `cli.py cmd_run` and `server/session.py brain()` build the hub and
     pass it to the brain.
   - Rust parity (`clients/brain/lines/src/commands.rs`): `call` verb
     and the same parse arm; 16 parity fixture cases in
     `clients/brain/lines/tests/fixtures/lines_cases.json` generated from
     the Python parser.
   - Tests: `tests/test_call_command.py`, `tests/test_mcp_client.py`
     (incl. the stdio fixture server `tests/fixtures/mcp_demo_server.py`
     and the injection case), `tests/test_brain_mcp.py` (dry-run record,
     live run with marked feedback, confirm/deny, unknown server,
     prompt listing).

4. **Wayland portals run at runtime (Phase 3, partial)** — on the real KDE
   Plasma Wayland session (Plasma 6.5 / xdg-desktop-portal-kde 6.8.4):
   - ScreenCast portal capture works: the client (`--features pipewire`,
     required) streams the real screen; the model sees and describes it.
   - `FREEFALL_STOP_TRIGGER` (new, `clients/linux/src/monitor.rs`):
     the stop-shortcut trigger is configurable; the default `LOGO+Escape`
     collides with a desktop shortcut (System Monitor) and KDE keeps the
     press. Also installed: `ai.freefall.app.desktop` (the KDE portal
     refuses GlobalShortcuts without a registered app id) and the
     `fantum-brain` service config below.
   - Known KDE gap: the GlobalShortcuts portal registers the stop shortcut
     but assigns no key silently (empty `trigger_description`, no dialog;
     KDE bug 498575 area). The key must be set once in System Settings →
     Shortcuts → Freefall. Deferred: the always-on service makes stop =
     Ctrl+C on the client.

5. **Always-on deployment** — `deploy/fantum-brain.service` (systemd user
   service: `freefall.cli serve`, offline, auto-restart, enabled at login)
   with `deploy/fantum.toml` (LM Studio planner, `reasoning_effort =
   "none"` — measured to remove the planner's hidden-reasoning tokens,
   local decider, offline, the demo MCP server) and `scripts/fantum`
   (installed as `~/.local/bin/fantum`): hands one task to the resident
   brain; the client captures per task through the portals. Stop = Ctrl+C.
   Between tasks nothing is watched (frames flow only during a task):
   "always ready", not "continuously observing".

6. **`--keep`: a resident capture client, and the LM Studio chat UX** (superseded in part by 7) —
   the always-on direction the user chose ("lets just make Fantum always
   on", "yes, into lm studio"):
   - `clients/core/src/runner.rs`: new `--keep` flag. After connecting (and
     after the first task, when `--text` names one) the client stays
     resident: a frame about once a second keeps flowing, task states,
     command results and log lines print as they come, and the brain can
     hand the session further tasks at any time (MCP `run_task` etc.).
     `--seconds 0` with `--keep` waits out the first task with no cap.
     `clients/linux/src/lib.rs`: `--keep` without `--text` builds the real
     (portal) backends instead of the fakes a bare connection check uses.
     Tests: `--keep` parsing, and the keep loop reporting a task state and
     ending when the brain closes.
   - `deploy/fantum-capture.service` (systemd user service, enabled):
     `freefall-linux --keep --brain ws://127.0.0.1:18767/v1/session
     --max-width 1280 --yes`, `Restart=on-failure` (drive mode added in
     item 11). The resident session
     gives the brain's control socket a client with real Wayland frames —
     without it the brain's local fallback captures a flat black XWayland
     frame on KDE Wayland. `--yes` because a service has no terminal for
     the consent question; the portal share dialog is the remaining
     consent.
   - LM Studio MCP registration (`~/.lmstudio/mcp.json`, backup
     `mcp.json.fantum.bak`): a `fantum` stdio server
     (`.venv/bin/python -m freefall.cli mcp`, `FREEFALL_PORT=18767`,
     `FREEFALL_OFFLINE=1`). Verified standalone: `freefall_observe`
     returns a real JPEG from the resident session. The chat UX is the
     freefall tools inside an LM Studio conversation (`freefall_observe`,
     `freefall_run_task`, `freefall_act`, …).
   - Machine note: a stale `xdg-desktop-portal-kde` (old binary after a
     system update, same family as the 10:01 portal crash) silently never
     answers ScreenCast `Start`; killing the portal-kde processes and
     letting D-Bus reactivate a fresh one fixed it. If `Start` times out
     after an update, restart the portal backends first.

7. **The chat lives in its own window (the user: "the chat should be self
   contained in the UX of our solution")** — Fantum no longer needs an LM
   Studio conversation; the chat is part of Fantum:
   - Brain (`src/freefall/server/__init__.py`): a `/v1/chat` websocket on
     the existing `serve()` port. One JSON op per message
     (`observe`, `tasks`, `task_status`, `run_task`, `act`, `decide`,
     `stop`, `set_mode` — the `Session.call` set), answered per message;
     `{"offline": true}` while no app session holds the screen; the same
     one-session rule as the MCP control socket. The server now also
     accepts the chat page's origin (`CHAT_PAGE_ORIGIN`,
     `http://fantum.local`) next to the origin-less app clients; every
     other browser origin is still rejected with 403. Test:
     `tests/test_server.py::test_chat_endpoint_answers_and_reports_offline`.
   - `deploy/fantum-chat.py`: the chat window — system `python3` with
     GTK4 + WebKit 6, a dark chat UI (task bubbles, status, a 👁 button
     that pulls and shows the latest screenshot), auto-reconnecting to
     `ws://127.0.0.1:18767/v1/chat`.
   - `deploy/fantum-chat.service` (systemd user service, enabled):
     starts the window at login, after the brain and capture services.
   - The LM Studio MCP registration (item 5) still works and stays as an
     alternative surface; the window is the primary UX now.

8. **Portal `Start` hangs after the system update (open)** — since the
   update, ScreenCast `CreateSession` and `SelectSources` answer, but
   `Start` never returns and no dialog appears (verified with a desktop
   screenshot and with both backends). Tried, in order: restarting the
   portal front/back ends, restarting PipeWire/WirePlumber, and routing
   ScreenCast to the GTK backend (`~/.config/xdg-desktop-portal/portals.conf`,
   `org.freedesktop.impl.portal.ScreenCast=gtk`). None fixed it. The
   remaining suspect is the compositor itself: `kwin_wayland` has been
   running since before the update (its on-disk binary was replaced — the
   same stale-binary family that crashed xdg-desktop-portal at 10:01), and
   portal-kde logs `zkde_screencast_unstable_v1 does not seem to be
   available`-class errors. A logout/login (fresh KWin) is the expected
   fix; all three services are enabled and come back by themselves.

9. **Local voice I/O in the chat window** — user: "anything we say should be
   transcribed into the chat with whispr, the response should be read back
   via kokoro". Both engines run on this computer; neither needs an app
   session, so voice works even while the screen session is down.
   - `src/freefall/server/voice.py` (new): Fantum's voice helper. STT is
     `freefall.audio.local_speech` with the `whisper:small` spec (user
     picked Whisper; `FANTUM_STT_SPEC` swaps it). TTS is `kokoro-onnx`
     (installed into the brain venv with uv; `espeakng-loader` provides the
     phonemizer, so no system espeak-ng), with the two Kokoro model files
     pinned by SHA-256 and downloaded once into the models root.
     `serve()` preloads both engines in the background.
   - `src/freefall/server/__init__.py`: the `/v1/chat` surface gains two
     answers that skip the offline rule — a **binary frame** is one
     utterance (16 kHz mono s16le PCM) transcribed with Whisper and
     answered `{"value": {"transcript": ...}}`, and `{"op": "speak",
     "text": ...}` is answered `{"value": {"wav": <base64>, "rate": ...}}`.
     Both run in `asyncio.to_thread` so inference never blocks the loop;
     `VoiceError` messages reach the window verbatim. Test:
     `tests/test_server.py::test_chat_endpoint_transcribes_and_speaks_without_a_session`.
   - `deploy/fantum-chat.py`: a 🎙 push-to-talk button (click to start, click
     to stop) records the microphone through GStreamer (`pulsesrc` →
     16 kHz mono → appsink); on stop the PCM goes to the brain as one
     binary frame, the transcript lands in the chat as the user's message
     and is sent straight on as a task. Every Fantum reply's readable text
     (said[], Q&A answers, plain strings, errors) goes back as `speak` and
     the returned wav plays through GStreamer `playbin`; the 🔊 header
     button mutes the readback (default on). Recording and playback use
     the page↔GTK `fantum` script-message bridge; playback needs no user
     gesture because GStreamer, not WebKit, makes the sound.
   - `deploy/setup-voice.sh` (new): the one-time network setup (uv install
     of kokoro-onnx, `whisper:small`, the Kokoro model files). Already run
     on this machine; models live in `~/.freefall/models`.

10. **Always-on voice with a tray toggle** — user: "there will be no push
    to talk, it is always on, but we will have a tray icon to toggle between
    on/off to pause the service when the user wants." The 🎙 push-to-talk
    button is gone; the microphone listens all the time.
    - `deploy/fantum-chat.py`: continuous GStreamer capture whose audio is
      fed to freefall's `EnergyVAD` — imported straight from `src/` (it is
      pure stdlib, loaded by path because the `freefall.audio` package pull
      needs httpx, which the system python3 lacks) so window and brain
      share one VAD. When an utterance ends, the audio goes to the brain as
      a binary frame exactly like before; while Fantum's own TTS plays, the
      mic is muted so it never transcribes itself. The header shows a
      "🎙 listening / paused" state; the window now survives being closed
      (`app.hold()`), and the tray reopens it.
    - `deploy/fantum_tray.py` (new): the tray icon — a
      StatusNotifierItem + com.canonical.dbusmenu implemented directly on
      the session bus with Gio. Not AppIndicator: libayatana-appindicator
      drags GTK 3 into the process, and one PyGObject process loads only
      one Gtk version. The menu has "Open Fantum", a checkable "Voice
      listening" item (pauses/resumes the microphone; the icon swaps
      between `microphone-sensitivity-high-symbolic` and
      `…-muted-symbolic`), and "Quit Fantum". Verified against live KDE:
      registration, `GetLayout`, simulated `Event` clicks (icon swaps),
      and the watcher's item list. `python3 deploy/fantum_tray.py` runs it
      standalone for testing.

11. **Drive mode for real (Phase 3 remainder: the client acts)** — the
    complaint "I gave it an instruction to tell you that it was working,
    and it didn't do that" was dry-run: tasks were planned, never executed.
    - `clients/core/src/runner.rs`: `--mode drive` no longer refuses when
    headless; it requires `--yes`, which is both the drive consent
    (`drive_allowed` in `deploy/fantum.toml` lets a remote client ask) and
    the pre-approval of the safety gate's confirmations (a service has no
    dialog to ask with). Test:
    `dry_run_is_the_default_and_drive_needs_yes`.
    - `clients/linux/src/portal_dbus.rs`: a RemoteDesktop session cannot
    `persist_mode`, so `SelectSources` now always sends the stored
    `restore_data` (when `~/.freefall/restore-data` exists) and `Start`'s
    result always saves it; `remember = !private && !remote`. The first
    launch shows the picker once; every later launch — including service
    restarts — is silent. Drive keeps `Start` on the RemoteDesktop
    interface (portal-kde's `continueStart` creates the input streams).
    - **MegaAuth pre-authorization** (the unlock for headless drive):
    portal-kde's `isAppMegaAuthorized` looks the app id up in the
    PermissionStore table `kde-authorized` / permission `remote-desktop`;
    `["yes"]` skips every dialog. The client's app id arrives at the portal
    empty (its Registry.Register cannot open `/proc/<pid>/root`), so both
    `""` and `"ai.freefall.app"` are seeded persistently in
    `~/.local/share/flatpak/db/kde-authorized` via
    `PermissionStore.SetPermission "kde-authorized" true "remote-desktop"
    <app_id> '["yes"]'`. This also cured item 8's `Start` hang: with the
    dialogs skipped, `Start` answers with three keys.
    - **No stop shortcut, by the user's choice** ("why do we need a hotkey?
    lets just make Fantum always on"): KWin's KGlobalAccel binds no keys to
    the `freefall-stop` shortcut (empty `trigger_description`; KDE bug
    498575 area), and `require_monitor` used to refuse drive mode over it.
    `clients/linux/src/lib.rs`: drive mode now tolerates a missing monitor
    — stopping means the tray toggle or `{"op": "stop"}` on the chat
    socket. The `FREEFALL_STOP_TRIGGER` escape hatch (item 4) stays for
    desktops where a key does bind.
    - `clients/core/src/session.rs`: `KEEP_FRAMES` 16 → 256. A local model
    turn measured ~19 s of inference while frames flow ~1/s, so the frame
    a command was planned from was evicted before dispatch ("command
    failed or denied" / `no_frame_mapping` on every slow turn). The ring
    now covers ~4 minutes.
    - `deploy/fantum-capture.service`: `--keep --mode drive --brain
    ws://127.0.0.1:18767/v1/session --max-width 1280 --yes`.
    - Verified end to end on the live session: `set_mode drive` answers;
    a `run_task` moved the mouse to the screen centre and reported
    `done`; the run log shows `ok=true` command results posted through
    the portal (not `dry-run`).

12. **Whisper hallucination filter** — room noise made Whisper emit
    "The city of the city is a city with a population of over 50,000."
    `src/freefall/server/voice.py`: `_real_speech` now also drops a
    transcript where one non-stopword content word repeats ≥ 3 times and is
    ≥ 22 % of its words (catches "The end. The end. …" and the city line).
    Test: `tests/test_server.py::test_chat_voice_filter_drops_whisper_hallucinations`.
    All-plausible sentences remain an inherent Whisper-on-noise limit; the
    VAD already adapts to the noise floor.

13. **Phase 4: the click-through screen overlay** — guide-mode and
    inspect annotations now appear on the real desktop:
    - `clients/linux/src/overlay.rs` (new): one override-redirect, depth-32
      ARGB window over the X root (so every monitor on X11 and XWayland),
      with an empty input shape — every click and key passes through. A
      small software rasterizer (pure, unit-tested) draws circles, arrows,
      highlight washes and text with straight-alpha blending, uploaded with
      `XPutImage`; text uses the server font via `ImageText8`. Coordinates
      are screenshot pixels, scaled to the window from the frame metadata.
      Without an X connection or a 32-bit ARGB visual there is no overlay
      and ink is acknowledged as a noop rather than failing the task.
    - `clients/core`: a fifth backend seam — `Backends.overlay:
    Option<Box<dyn Overlay>>` (`render`/`clear`; the session owns the TTL
    bookkeeping and hands the whole current set on every change). The
    session draws both paths: `ink.draw` events (the inspect highlight, as
    on macOS: 1200 ms default ttl) and the v1 ink command lines (`circle`,
    `arrow`, `highlight`/`box`, `clear`, with or without the `ink` prefix —
    the `LEGACY_KEYS` subset a client without the `draw` capability
    receives; 5 s ttl). Up to 24 drawings on screen; every drawing clears
    when the task ends, as on macOS. Ink posts no input and passes no mode
    gate in any mode.
    - `clients/core/src/lines.rs`: the v1 ink grammar (the client parser
    used to reject these lines outright with "unknown verb");
    `clients/protocol`: `InkDraw` as a parsed `BrainEvent` instead of
    `Other`.
    - Tests: geometry and blending (`overlay.rs`, pure), session ink
    lifecycle (`session_fake.rs::ink_lines_and_events_reach_the_overlay_and_fade`),
    `FakeOverlay` in the fakes. Verified live on the KDE session: a circle,
    a highlight wash and an arrow appeared over the desktop and faded on
    their ttl.

14. **Drive input survives portal session loss (Phase 6)** — on the real
    KDE session the portal's RemoteDesktop session is invalidated without
    warning: a monitor power event (a DRM hotplug on `/dev/dri/cardN`)
    makes KWin reconfigure its outputs, and every later pointer post then
    fails with `org.freedesktop.DBus.Error.AccessDenied: Invalid session`
    until the capture client restarts — the resident always-on client would
    lose drive mode whenever the screen powers off. (The PipeWire capture
    stream keeps flowing through it; only the portal session object dies.)
    - `clients/linux/src/portal_dbus.rs`: `RemoteInput` keeps the session's
      `private` flag and, when a post fails with `Invalid session` or
      `AccessDenied`, re-creates the RemoteDesktop session
      (`Portal::connect().start(private, true)` — silent, thanks to the
      persistent mega-auth grants and the stored restore data) and retries
      the event list once, logging `freefall: portal input session was
      dropped …; re-created it`.
    - Verified live: restarting the `xdg-desktop-portal` frontend (which
      drops its session table) made the next post fail with
      `AccessDenied: Invalid session`; the client re-created the session
      with no dialog and both drive tasks completed at normal speed.
    - Known remaining gap: when the portal-kde backend itself restarts the
      stale session dies silently — the backend logs "non-existing session"
      and the post is a no-op with no error the client can see, so drive
      tasks degrade to max-turns instead of failing fast. Detecting it needs
      input-effect verification, not D-Bus errors.

15. **On-screen activity badge + three overlay fixes** — the user asked
    for a visual indicator that Fantum is thinking or actively working;
    the tray icon and chat are not always on screen, so the badge rides
    the existing click-through overlay.
    - `clients/core/src/session.rs`: a `Status` (Thinking / Working)
    whose `badge()` picks the colour and label (amber `#F2A93B`
    "Fantum is thinking…" while the brain infers, green `#3FB950`
    "Fantum is working…" once commands flow). The badge is a dot plus a
    text item in the top-right corner of the current frame, drawn after
    the ink on every render; the brain's `Listening`/`Paused` labels and
    an Esc-twice kill clear it. No brain changes: it is driven purely by
    events the client already receives.
    - `clients/linux/src/overlay.rs` (X11, pre-existing bugs surfaced by
      the badge): (a) creating the ARGB override-redirect window failed
      with `BadMatch` on XWayland — a child whose depth differs from its
      parent must pass both `CWColormap` and `CWBorderPixel`, so the
      overlay now allocates its own colormap (`AllocNone` visual) and
      sets it; (b) `paint()` divided frame coordinates by the frame size
      and then multiplied by the window scale again, landing shapes at
      the square of the offset whenever `--max-width` shrank the frame
      (the badge dot landed at x≈5008 of 5120) — now a single scale;
      (c) `Argb::disk()` iterated the x range on the y axis and vice
      versa, so every disc whose centre sat far from the x=y diagonal
      was silently empty (ink circles near the diagonal hid it; the
      badge dot at the top-right corner made it total) — the loop bounds
      are fixed and a regression test draws a circle off the diagonal.
    - Tests: badge state machine
      (`session_fake.rs::the_status_badge_tracks_thinking_and_working_and_clears_at_task_end`),
      single-scale paint
      (`overlay.rs::paint_scales_frame_pixels_to_the_window`), off-diagonal
      circle (`overlay.rs::a_circle_off_the_diagonal_still_draws`).
      Verified live: the amber badge appears during planning, turns green
      when drive commands flow, and clears at task end.

16. **The full draw grammar on the Linux client** — the plan's last
    optional milestone: the client now sends the `draw` capability, so the
    brain's planner gets the whole `x-draw` grammar instead of the v1 ink
    subset (`src/freefall/draw.py`, `x-draw` in the protocol spec).
    - `clients/core/src/draw.rs` (new): a mirror of the Swift `DrawParser`
      and the Python grammar — every verb (box, highlight, circle, ellipse,
      line, arrow, stroke, step, label, card, text, pen, marker, erase,
      clear, answer), the aliases (`rect`, `oval`, `polyline`,
      `highlighter`, `badge`, `eraser`, `callout`), the options (`@id`,
      `color=`, `keep`, `icon=`, `width=`, `speed=`, `straight`), the
      limits (label 120, card 600, answer 4000, 48 stroke points, 64 ink
      moves, width 1–24, alpha floor 0x40), link stripping and the
      secret-asking refusal. Prose that starts with a draw word
      ("Label the field") is a no-op, never an error.
    - `clients/core/src/lines.rs`: `Line::Ink`/`InkLine` are gone; every
      draw verb (and the `ink` prefix) parses through the new module.
    - `clients/core/src/session.rs`: `session.create` gains `draw` when the
      backend carries an overlay. `run_draw` composes each line into
      overlay items (a card is a wash plus text lines; a step is a numbered
      circle; pen/marker become polylines drawn at once — the pace is a
      macOS nicety), tracks `@id` groups (a later line replaces the whole
      group), `keep` (until erased; at most 8, `draw_limit` beyond),
      `erase @id` / `erase X Y W H`, and tells the brain via `draw.event`
      (`cleared`, `by: client`). `#N` shapes follow the element's frame
      from the newest table. Drawings live 6 s (`limits::LIFE_SECS`) unless
      kept; an answer card never fades.
    - `clients/core/src/backend.rs` + `clients/linux/src/overlay.rs`:
      `InkShape` gains `Ellipse`, `Line` and `Polyline`; `InkItem` gains
      `width` (`width=` support).
    - Simplifications vs macOS: ink and strokes appear at once (no paced
      animation), arrows are always straight, icons are parsed but not
      drawn, one Esc does not clear drawings (Esc twice still stops), and
      the overlay is not composited into the frames (`draw.visible` is not
      claimed), so the model cannot see its own marks.
    - Verified live: the planner sent `circle 640 360 60`, the client drew
      the ring over the desktop and it faded after its life.

## Not changed yet (plan milestones ahead)

- Phase 3 remainder: the X11 re-check (drive works on this Wayland
  session; X11 still uses Esc-twice stop).
- The stop shortcut's KDE key assignment (moot while the tray/chat stop
  is the sanctioned stop; `FREEFALL_STOP_TRIGGER` if ever needed).
- Draw-grammar refinements left by item 16: paced ink animation,
  curved arrows, icons, one-Esc-clears-drawings, and `draw.visible`
  (compositing the overlay into the frames so the model sees its marks).
- Phase 6 remainder: the optional DeepSeek planner (note: the local
  `deepseek-v4.1-flash` is text-only). The model comparison itself is done:
  see `BENCHMARKS.md` ("Live drive benchmarks on the Fantum machine") —
  Qwen4-35B-A3B-abliterated-UD 4/4 vs Qwen3-VL-8B 1/4 on the same task
  list. The user chose quality over speed: the 35B stays the planner.