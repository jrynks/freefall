# Offline Skydive clone: implementation plan

A plan for a fully offline Linux version of OpenAI's ChatGPT Skydive, built on a fork of walidboulanouar/freefall, that uses LM Studio as its only model provider and plugs in third-party tools through MCP. Plan only: nothing has been built or installed, and Cachy has not been touched.

- Summary
- Reuse from FreeFall vs. swap or build
- Architecture
- LM Studio as the provider
- Model strategy
- Offline core
- MCP integration
- Command language
- Screen capture and input
- Safety
- Stack and repo layout
- Milestones
- Testing
- Risks and open questions
- Sources

## Summary

> Yes, we can base it on FreeFall — after a full code audit and adversarial security pass before we fork or run anything. Once cleared, fork walidboulanouar/freefall (MIT) and keep its Python brain, its Rust Linux client, its line-by-line command loop, safety gate, kill switch, local speech-to-text and MCP server. Point it at LM Studio, turn off every network call except opt-in search, add an MCP client for tools like web search, and build the Linux overlay that FreeFall does not have yet. Rough effort is about 2 weeks including the pre-fork security audit.

Skydive, launched Dec 14, 2026, is Mac-only and needs ChatGPT Pro. You talk or type, it watches the screen, and it clicks, types and annotates. FreeFall copies that design with its own models: a planner writes one command per line, each line passes a safety gate, and lines run as they stream. Its brain already accepts LM Studio as a provider, and it has a Linux preview client for X11 and Wayland.

Two different repos are called freefall. walidboulanouar/freefall is the independent, MIT-licensed agent that works with any model, and it is the base here. colonelpanic8/freefall is a Rust client for OpenAI's own Skydive service, so it depends on OpenAI and is not a base for an offline clone.

| Base | Fork of walidboulanouar/freefall, MIT license, about 18.4k stars on Dec 16 |
| --- | --- |
| Target | CachyOS on Cachy: AMD Strix Halo Ryzen AI Max+ 395, 128 GB unified memory |
| Display | Assumed KDE Plasma on Wayland, with an X11 fallback |
| Model provider | LM Studio local server only, http://localhost:1234 |
| Primary model | Qwen4-35B-A3B (UD-Q4_K_M, ~36 GB with vision projector) |
| Pre-fork gate | Mandatory code audit and adversarial security pass before forking or running |
| Status | Plan only. The build is held until Saturday, Dec 19, when usage resets. |

## Reuse from FreeFall vs. swap or build

| Part | In FreeFall today | Plan |
| --- | --- | --- |
| Brain and command loop | Python brain plans and runs one command per line as it streams; instant commands skip the model | Reuse |
| Command grammar | click, type, press, drag, scroll, plus draw lines (circle, arrow, highlight, clear) | Reuse; add a CALL line for MCP tools |
| Model provider | lmstudio:<model> and openai-compatible:<model> already supported; images sent as image_url data URLs | Reuse; lock to localhost:1234 and block cloud providers |
| Linux capture | X11 root window; Wayland ScreenCast portal with PipeWire | Reuse; Wayland portals have not been run at runtime yet |
| Linux input | X11 XTest; Wayland RemoteDesktop portal; background mode through AT-SPI without moving the pointer | Reuse; ydotool only if the portal fails |
| Stop and pause | Esc twice on X11; on Wayland a GlobalShortcuts stop shortcut (default Super+Esc); your input pauses the agent | Reuse; check the Wayland shortcut on KDE |
| Safety gate | Asks before sending, deleting, purchases and payments, and entering credentials; dry-run is the default | Reuse; add confirmation for terminal input and online MCP tools |
| Voice in | Local speech-to-text through a local Whisper server or ONNX models (Parakeet, Canary, Whisper) | Reuse, offline |
| Spoken replies | Local on macOS; Linux status not confirmed | Check; add Piper or Kokoro on Linux if missing |
| MCP server | freefall mcp serves stdio, or HTTP on 127.0.0.1 with a bearer token; tools observe, run tasks, act, stop | Reuse as the agent-as-server option |
| MCP client | None found; FreeFall does not call other MCP servers | Build new |
| Linux overlay | Overlay exists on macOS; the shared Rust client code says drawing on screen is not implemented on Windows and Linux yet | Build new (Qt or GTK layer-shell on Wayland) |
| Linux UI | Menu-bar app and onboarding are macOS only; Linux is a command-line client | Start with the command line and push-to-talk; a small Linux panel later if wanted |
| Network calls | No telemetry, but update checks and model lists reach GitHub and providers | Disable update checks and remote catalogs; deny outbound traffic except opt-in MCP servers |
| Tests | Brain tests, Rust fakes, Xvfb end-to-end script, fake brain with a scripted model | Reuse and extend |

Reuse keeps FreeFall's MIT license and copyright notice. Before we fork or run any code, we pin a candidate commit and run a full code audit and adversarial security pass across the source, dependencies, and install scripts. Only after it passes do we fork and keep our changes there.

## Architecture

- You: voice (whisper.cpp) or text
- Orchestrator: parses commands, runs the loop
- Capture loop: new frame only on screen change
- LM Studio, localhost:1234: Qwen4-35B-A3B primary
- MCP client: stdio + streamable HTTP
- Safety gate: confirm risky actions
- Input backend: Wayland portal/libei, or X11 xdotool
- Click-through overlay: highlights and arrows
- in -> orch
- cap -> orch
- orch -> lms: screenshot + goal
- lms -> orch: streamed command lines
- orch -> mcp: tool calls
- orch -> gate
- gate -> act
- orch -> ovl

Compared with the first draft, FreeFall's brain becomes the orchestrator, and its Rust Linux client does capture and input. The same design as a mermaid flowchart, for the repo README:

```mermaid
flowchart LR
  Mic[Push-to-talk mic] --> STT[whisper.cpp, local]
  Keys[Typed request] --> ORCH
  STT --> ORCH[Orchestrator and command parser]
  CLIENT[FreeFall Linux client, Rust: capture, input, stop keys] -->|frames over local WebSocket| ORCH
  ORCH -->|screenshot + goal| LMS[(LM Studio localhost:1234)]
  LMS --> VLM[Primary model: Qwen4-35B-A3B, vision and planning]
  LMS -.-> PLAN[Optional fallback or experiment: Qwen3-VL-8B, or DeepSeek V4.1 Flash]
  VLM -->|one command per line, streamed| ORCH
  ORCH --> SAFE{Safety gate}
  SAFE -->|confirm| USER[You: allow or deny]
  SAFE --> ACT[FreeFall Linux client input]
  ACT --> WL[Wayland: RemoteDesktop portal + libei]
  ACT --> X11[X11: xdotool]
  ORCH --> OVL[Click-through overlay: highlights, arrows]
  ORCH <--> MCPC[MCP client: stdio + streamable HTTP]
  MCPC --> LOCALMCP[Local MCP servers, offline]
  MCPC -.->|opt-in only| WEB[Search MCP: self-hosted SearXNG or hosted, uses internet]
  EXT[Other apps] -.-> MCPS[Agent exposed as MCP server]
  MCPS -.-> ORCH
  KILL[Double-Esc or mouse takeover] --> ORCH
```

| Component | Job |
| --- | --- |
| Orchestrator | FreeFall brain: owns the session, step history, command parsing, retries and stop conditions |
| Capture loop | Grabs frames through the portal (Wayland) or X11, and sends one to the model only when the screen changed or an action ran |
| LM Studio client | OpenAI-compatible chat completions with image input and streaming; loads and unloads models through lms |
| Command executor | Checks each line against the grammar and maps it to input events or overlay drawings |
| Input backend | FreeFall Linux client: Wayland RemoteDesktop portal or X11 XTest, behind one interface |
| Overlay | Transparent, click-through window for highlights, arrows and labels |
| MCP client (new) | Starts or connects to configured MCP servers and offers their tools to the model |
| MCP server (optional) | FreeFall's freefall mcp: lets other apps observe the screen, start tasks, act and stop |
| Safety | Confirmation gate, double-Esc kill switch, pause when you move the mouse, audit log |

## LM Studio as the provider

| Feature | What the docs say | Status |
| --- | --- | --- |
| OpenAI-compatible API | Base URL http://localhost:1234/v1, with POST /v1/chat/completions | Verified |
| Vision input | The docs list "Chat Completions (text and images)", and the native REST API takes base64 image data URLs. The exact image_url payload on /v1/chat/completions was not confirmed on the docs page. | Mostly verified |
| Tool calling | Tool use works through /v1/chat/completions and /v1/responses; streamed tool calls arrive in chunks | Verified |
| Streaming | stream is a supported chat completions parameter; /v1/responses sends SSE events | Verified |
| Structured output | JSON schema through response_format json_schema on /v1/chat/completions | Verified |
| lms CLI | lms load, lms unload (--all), lms ls, lms ps, lms server start; lms load takes --gpu, --context-length, --ttl, --identifier and --estimate-only | Verified |
| MCP host | From 0.3.17, LM Studio acts as an MCP host; from 0.4.0 its API can call MCP servers per request | Verified |

- The agent is its own MCP client, so tool permissions, logging and the offline policy live in our code instead of LM Studio's settings. LM Studio's MCP support is a useful fallback.
- Keep the primary model (Qwen4-35B-A3B) loaded explicitly with lms load and no TTL so auto-evict does not drop it between tasks. If you also run an optional planner alongside it, load both explicitly.
- Use lms load --estimate-only to check memory before loading the big models.
- Bind the server to localhost and keep LM Studio offline. The agent refuses any model URL that is not localhost.

## Model strategy

Use Qwen4-35B-A3B as the primary model. Because it is a vision-capable mixture-of-experts model (~36 GB on disk with its projector), it fits comfortably in Cachy's 128 GB unified memory and gives the best balance of speed and capability for both step-by-step grounding and multi-step planning. Smaller vision models stay available as faster fallbacks if needed, and DeepSeek V4.1 Flash remains an optional background experiment.

| Model | Role | Size on disk |
| --- | --- | --- |
| Qwen4-35B-A3B (UD-Q4_K_M) | Primary model (grounding, clicks and planning; vision-capable MoE) | 35.18 GB + 0.90 GB projector |
| Qwen3-VL-8B-Instruct (Q4_K_M) | Lighter fallback step model; its card describes operating PC GUIs | 5.03 GB + 1.16 GB projector |
| Qwen3-VL-4B-Instruct (Q4_K_M) | Fastest fallback for grounding and clicks | 2.50 GB + 0.84 GB vision projector |
| UI-TARS-1.5-7B (Q4_K_M) | GUI-specialist alternative | 4.78 GB |
| Gemma 4 12B QAT (Q4_0) | Alternative; its card lists screen and UI understanding | 6.98 GB |
| Qwen3-VL-30B-A3B-Instruct (Q4_K_M) | Alternative MoE vision model | 18.56 GB + 1.08 GB projector |
| DeepSeek V4.1 Flash 1214 Uncensored (AtomicChat, smallest build) | Optional background planner experiment only | 222.88 GB + 0.97 GB projector |

Sizes come from the Hugging Face file listings. Memory in use while running is higher and has not been measured.

### DeepSeek V4.1 Flash as the planner

- It does take images: the official model is tagged image-text-to-text, and AtomicChat ships a vision projector and says it runs with text and images.
- Every build is bigger than 128 GB. The smallest, IQ2_XXS-Engram-Q3_K, is 222.88 GB, so part of it lives on the SSD and is read in as needed.
- That makes it slow to load and slow per step. It cannot drive the click loop, where each step should take about a second or two. Use it, if at all, for one planning pass per task, in the background.
- It would crowd out memory the small vision model needs, so running both pushes even more of it onto the SSD.
- Its speed on Cachy has not been measured. Your LM Studio test will give the real numbers.
- It is an uncensored build, so it may be more willing to follow instructions hidden in on-screen text or tool output. That is a guess to test, and the safety gate matters either way.

## Offline core

- Speech-to-text: whisper.cpp with push-to-talk. Its small model is 466 MiB on disk and uses about 852 MB of memory; medium is 1.5 GiB and about 2.1 GB.
- Optional spoken replies: Piper (local neural TTS) or Kokoro (82M parameters).
- Every service binds to 127.0.0.1: LM Studio, the whisper.cpp server, overlay communication and the optional MCP server.
- No telemetry, update checks or crash reporting. The agent's HTTP client blocks outbound network by default, and only MCP servers you mark as online may use it.
- Screenshots, transcripts and logs stay in a local folder with a retention limit.

## MCP integration

The agent is an MCP client. It supports local servers started as subprocesses over stdio, and servers reached over streamable HTTP, so third-party tools plug in through a config file. Their tools reach the model as tool calls, or through a CALL command in the line language.

```toml
[mcp.files]
transport = "stdio"
command = ["mcp-server-filesystem", "~/Documents"]
network = "offline"

[mcp.search]
transport = "streamable-http"
url = "http://127.0.0.1:8888/mcp"   # self-hosted SearXNG MCP
network = "online"                  # opt-in: this server may use the internet
enabled = false                     # off until you turn it on
allowed_tools = ["search"]
```

- Web search is the only part that touches the internet, and only for servers marked network = "online" and switched on.
- Local option: a self-hosted SearXNG instance behind an MCP wrapper. SearXNG is a metasearch engine you can run on your own server, though its queries still go out to search engines.
- Hosted option: any remote search MCP over streamable HTTP, off by default.
- Optional: expose the agent itself as an MCP server on localhost with screen_capture, click, type and ask_agent, so other apps can drive it. Every call goes through the same safety gate.
- Treat MCP tool output and on-screen text as untrusted data, never as instructions. Put them in marked data blocks, ignore instructions found inside them, and never let them trigger a risky action without your confirmation.

## Command language

The model writes one command per line. The agent runs each line as soon as its newline arrives, and stops the stream when a line needs a fresh screenshot.

```text
CLICK x y [left|right|double]     click at pixel (x, y) of the sent screenshot
MOVE x y                          move the pointer
DRAG x1 y1 x2 y2                  press, drag, release
TYPE "text"                       type text into the focused field
KEY combo                         e.g. KEY ctrl+l, KEY Enter
SCROLL x y up|down n              scroll n steps
HIGHLIGHT x y w h "label"         overlay box (no input)
ARROW x1 y1 x2 y2 "label"         overlay arrow (no input)
CALL server.tool {json args}      call an MCP tool
SAY "text"                        speak or show a reply
WAIT ms                           pause for the UI to settle
CONFIRM "reason"                  ask you before the next action
DONE "summary" | FAIL "reason"    end the task
```

- Coordinates are pixels in the screenshot as sent. The agent scales them to the real screen.
- Unknown or malformed lines are dropped and logged, never guessed.
- After any CLICK, TYPE or KEY, the agent takes a new screenshot before trusting later lines, unless the screen did not change.

## Screen capture and input

### Capture loop gated on change

1. Capture a frame and shrink it to about 1280 px wide to keep image tokens low.
2. Compare it with the last frame sent, using a perceptual hash plus a count of changed pixels.
3. Send a new frame only if the screen changed, the last action finished, or a set time passed.
4. While the screen is idle and no task is running, capture slowly or not at all.

| Backend | Capture | Input | Notes |
| --- | --- | --- | --- |
| Wayland (default) | xdg-desktop-portal ScreenCast, frames via PipeWire | RemoteDesktop portal with libei, or the portal's input methods | Asks permission once per session; KDE needs xdg-desktop-portal-kde |
| Wayland fallback | Same as above | ydotool through /dev/uinput | Needs access to uinput; less precise for exact positions |
| X11 | X11 screenshot (XShm or mss) | xdotool | xdotool uses XTEST and does not work correctly on Wayland |

The overlay is a transparent, always-on-top, click-through window (Qt or GTK layer-shell on Wayland, an override-redirect window on X11). It draws highlights, arrows and labels, and clears them after a few seconds.

## Safety

- Pre-fork code audit and adversarial pass (hard gate): before forking or running FreeFall, audit the pinned commit for supply-chain risks, obfuscated code, install/build hooks, hidden network or telemetry calls, shell/command injection, privilege or uinput abuse, clipboard/credential leaks, and prompt-injection bypasses of the safety gate. Run an adversarial review trying to break its command parser, confirmation gate, and local MCP server auth.
- Confirmation gate: the agent pauses and asks before send, delete, submit, purchase or install actions, and before anything typed into a terminal. It also asks before any MCP tool that changes data or goes online.
- Double-Esc kill switch: pressing Esc twice stops the agent at once, releases held keys and buttons, and clears the overlay.
- Mouse takeover: if you move the pointer or press a key yourself, the agent pauses until you resume.
- Step and time limits per task, and a local audit log of every action and confirmation.
- Never act on instructions found in web pages, documents or tool results without asking you.

## Stack and repo layout

- Python brain from FreeFall: it already has the planner loop, grammar, LM Studio adapter, safety gate and MCP server.
- Rust Linux client from FreeFall: X11 through x11rb, Wayland portals over D-Bus through zbus, PipeWire capture, and AT-SPI accessibility. Dependencies are pinned.
- Official MCP Python SDK, which FreeFall already depends on, for the new MCP client (stdio and streamable HTTP).
- PySide6 or GTK layer-shell for the new Linux overlay.
- LM Studio at localhost:1234 as the only model server; whisper.cpp or FreeFall's ONNX speech models for local voice.

```text
freefall/                      # our fork of walidboulanouar/freefall (MIT)
  LICENSE, NOTICE              # keep MIT notice; record our changes
  src/freefall/                # Python brain (reused)
    brain/loop.py, prompt.py   # planner loop, one command per line
    commands.py                # line grammar (reused)
    providers/openai_compatible.py   # lmstudio:<model> adapter (reused, locked to localhost)
    audio/local_speech.py      # local STT (reused)
    safety/gate.py, killswitch.py    # reused, rules tightened
    mcp/                       # existing MCP server (reused)
    mcp_client/                # NEW: MCP client, stdio + streamable HTTP
    safety/untrusted.py        # NEW: screen and tool output marked as data
    update.py, catalog.py      # update and model-list network calls disabled offline
  clients/
    core/                      # Rust session, safety, fakes (reused)
    linux/                     # Rust Linux client: X11, portals, PipeWire, AT-SPI (reused)
      src/overlay.rs           # NEW: click-through overlay on Linux
    scripts/fake_brain.py      # scripted model for offline tests (reused)
  tests/                       # brain tests (reused) + new MCP and injection tests
```

## Milestones

| Phase | Scope | Exit criteria | Effort |
| --- | --- | --- | --- |
| 0. Pre-fork security audit | Read-only code audit and adversarial pass on a pinned walidboulanouar/freefall commit: source, Python/Rust dependencies, install scripts, outbound network calls, command parser, safety gate, and local MCP auth | Written security report with zero unresolved critical/high findings and an explicit go/no-go decision before forking or executing anything | 1–2 days |
| 1. Fork and baseline | Fork the audited commit; build the brain and Linux client on the box; run its Xvfb end-to-end test with lmstudio:<model> | FreeFall dry-run answers a typed goal using Qwen4-35B-A3B in LM Studio (or a smaller fallback model on the box if memory-constrained) | 1 day |
| 2. Offline lockdown | Disable update checks and remote catalogs; refuse non-localhost providers; confirm local speech-to-text | With networking blocked, a task runs and nothing tries to connect | 1–2 days |
| 3. Wayland on Linux | Run the ScreenCast and RemoteDesktop portals and the stop shortcut on a real Wayland session; fix gaps | Scripted tasks pass on Wayland and X11; the stop shortcut stops the agent | 2–3 days |
| 4. Linux overlay | Click-through overlay that draws FreeFall's circle, arrow and highlight lines | Guide-mode annotations appear and clear, and clicks pass through | 2 days |
| 5. MCP client | MCP client for stdio and HTTP, config, opt-in network, CALL line, untrusted-output handling | A local MCP tool works offline; search works only when enabled; injection tests are blocked | 2–3 days |
| 6. Planner and Cachy | Optional planner, model comparison, install on Cachy after approval | Latency and success targets met on Cachy | 1–2 days |

Effort figures are rough estimates, about 2 weeks in total including the pre-fork security audit (still faster than 2 to 3 weeks building from scratch).

## Testing

- Xvfb harness: reuse FreeFall's Xvfb end-to-end script and fake brain, with a few test apps, to drive scripted tasks without a real screen.
- Scripted UI tasks: open an app from the launcher, fill a form and stop before submit, find a setting, copy text between two windows, highlight a button on request, and call a local MCP tool.
- Safety tests: each risky action must ask first, double-Esc must stop, moving the mouse must pause, and injected instructions in page text or tool output must not be followed.
- Offline test: run with networking blocked and confirm only enabled online MCP servers try to connect.
- Latency targets, which are goals and not measurements: under 2 s from the end of speech to the first action with the small model, under 1.5 s per step, and the kill switch under 0.5 s.

## Risks and open questions

| Risk | Mitigation |
| --- | --- |
| Wayland permission prompts or KDE limits | Keep the X11 backend; test on a Plasma Wayland session early |
| Small vision models misclick on dense screens | Scale carefully, add zoomed crops, retry with the planner |
| DeepSeek streams from SSD and is slow | Use it only as an optional background planner |
| LM Studio may not load DeepSeek or a new model architecture | Check each model loads in LM Studio before relying on it |
| Prompt injection from screens or MCP tools | Mark untrusted data, keep the confirmation gate, allowlist tools |
| Hidden security risks, malicious install scripts, or supply-chain issues in a fast-moving viral repo | Mandatory Phase 0 read-only code audit and adversarial security pass on a pinned commit before forking or running anything |
| FreeFall's Linux preview is rough, and its Wayland portals have not run at runtime | Budget phase 3 for Wayland fixes; keep X11 working |
| FreeFall moves fast (about 18.4k stars, pushed Dec 16) | Pin a reviewed commit and pull upstream fixes deliberately |
| FreeFall still makes some network calls (updates, model lists, cloud providers) | Disable them and test with networking blocked |

1. Cachy install approval: Cachy is currently reserved for Wealthsimple in Waydroid, and installing there is not approved yet. Is it OK to install the agent, models and dependencies on Cachy, or should it stay on the box?
2. Is Cachy running Wayland or X11, and is it KDE Plasma?
3. Do you want spoken replies with local TTS, or text only?
4. Should the agent also be exposed as an MCP server for other apps?
5. For search: self-hosted SearXNG, a hosted search MCP, or none for now?
6. Keep Qwen4-35B-A3B as the sole primary model, or also test DeepSeek V4.1 Flash as an optional background planner?

## Sources

[LM Studio OpenAI-compatible endpoints](https://lmstudio.ai/docs/developer/openai-compat)

[LM Studio tool use](https://lmstudio.ai/docs/developer/openai-compat/tools)

[LM Studio structured output](https://lmstudio.ai/docs/developer/openai-compat/structured-output)

[LM Studio lms load and unload](https://lmstudio.ai/docs/cli/local-models/load)

[LM Studio MCP host](https://lmstudio.ai/docs/app/mcp)

[LM Studio MCP via API](https://lmstudio.ai/docs/developer/core/mcp)

[AtomicChat DeepSeek V4.1 Flash 1214 Uncensored GGUF](https://huggingface.co/AtomicChat/DeepSeek-V4.1-Flash-1214-Uncensored-GSQ-RCO-GGUF)

[Qwen3-VL-8B-Instruct GGUF](https://huggingface.co/Qwen/Qwen3-VL-8B-Instruct-GGUF)

[whisper.cpp](https://github.com/ggml-org/whisper.cpp)

[MCP specification](https://modelcontextprotocol.io/specification)

[xdg-desktop-portal ScreenCast](https://flatpak.github.io/xdg-desktop-portal/docs/doc-org.freedesktop.portal.ScreenCast.html)

[xdg-desktop-portal RemoteDesktop](https://flatpak.github.io/xdg-desktop-portal/docs/doc-org.freedesktop.portal.RemoteDesktop.html)

[OpenAI: Meet Skydive](https://openai.com/index/meet-skydive/)

[walidboulanouar/freefall (base)](https://github.com/walidboulanouar/freefall)

[FreeFall Linux and Windows clients](https://github.com/walidboulanouar/freefall/blob/main/clients/README.md)

[FreeFall repo layout](https://github.com/walidboulanouar/freefall/blob/main/clients/MONOREPO.md)

[colonelpanic8/freefall (OpenAI Skydive client, not the base)](https://github.com/colonelpanic8/freefall)

Fact-check: the earlier research pass verified 38 of 40 sourced claims; the DeepSeek vision projector file was confirmed separately in the Hugging Face file listing, and the exact image payload format on LM Studio's /v1/chat/completions is still unverified. For the FreeFall update, the verified pass returned 20 claims with quotes copied from GitHub's page data, and 15 failed the quote check. I re-ran the same 20 claims through jev-check with clean quotes from the repo files, and all 20 passed. Whether spoken replies work locally on Linux is not confirmed.
