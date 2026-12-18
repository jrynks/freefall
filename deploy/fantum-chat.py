#!/usr/bin/env python3
"""Fantum chat — the self-contained chat window of the offline Skydive clone.

A small GTK4 + WebKit window whose page talks to the always-on brain
(`fantum-brain.service`) over its `/v1/chat` websocket: type a task, watch
the screen session run it, and pull a fresh screenshot with one button.

Voice is always on and fully local:
  The microphone is always listening. freefall's energy VAD (imported
  straight from the repo's src) segments speech; when an utterance ends,
  the audio goes to the brain as one binary websocket frame, Whisper
  transcribes it, and the transcript lands in the chat as your message and
  is sent straight on as a task. While Fantum is talking, the microphone is
  muted so it never transcribes its own voice.
  Every Fantum reply's readable text is synthesized by Kokoro and played
  through this window; the 🔊 header button mutes the readback.

A tray icon (StatusNotifierItem over plain session D-Bus,
`fantum_tray.py`) toggles the always-on listening on and off, reopens the
window, and quits. Closing the window does not stop Fantum — the tray
keeps running.

The brain needs the resident capture client (`fantum-capture.service`) for
tasks and screenshots; voice works even while no screen session holds the
screen.

Run it:  python3 deploy/fantum-chat.py     (system python3: gi + WebKit 6)
Or as a service:
  cp deploy/fantum-chat.service ~/.config/systemd/user/
  systemctl --user daemon-reload
  systemctl --user enable --now fantum-chat.service
"""

import base64
import importlib.util
import json
import os
import sys
import tempfile

import gi

gi.require_version("Gtk", "4.0")
gi.require_version("WebKit", "6.0")
gi.require_version("Gst", "1.0")
from gi.repository import GLib, Gst, Gtk, WebKit  # noqa: E402

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import fantum_tray  # noqa: E402  (same directory)

BRAIN_URL = "ws://127.0.0.1:18767/v1/chat"
MIC_RATE = 16_000  # the brain's Whisper listens for exactly this
MIC_ON_ICON = "microphone-sensitivity-high-symbolic"
MIC_OFF_ICON = "microphone-sensitivity-muted-symbolic"

# The energy VAD is pure standard-library Python; load it from the repo
# instead of copying it, so the chat window and the brain share one VAD.
_vad_path = os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "src", "freefall", "audio", "vad.py")
_vad_spec = importlib.util.spec_from_file_location("fantum_vad", _vad_path)
_vad = importlib.util.module_from_spec(_vad_spec)
sys.modules["fantum_vad"] = _vad  # dataclasses look the module up by name
_vad_spec.loader.exec_module(_vad)
EnergyVAD = _vad.EnergyVAD

HTML = """<!doctype html>
<html><head><meta charset="utf-8"><title>Fantum</title>
<style>
  :root { color-scheme: dark; }
  * { box-sizing: border-box; }
  body {
    margin: 0; height: 100vh; display: flex; flex-direction: column;
    background: #14161a; color: #e8eaed;
    font: 14px/1.45 system-ui, sans-serif;
  }
  header {
    padding: 10px 14px; background: #1c1f26; border-bottom: 1px solid #2a2e37;
    display: flex; align-items: center; gap: 10px; flex: none;
  }
  header b { font-size: 15px; }
  #listen { font-size: 12px; color: #8b93a1; }
  #listen.on { color: #6fcf7c; }
  #status { font-size: 12px; color: #8b93a1; margin-left: auto; }
  #status.online { color: #6fcf7c; }
  #status.offline { color: #e0a44c; }
  #tts { background: none; padding: 0 4px; font-size: 16px; }
  #tts.off { opacity: .4; }
  #log { flex: 1; overflow-y: auto; padding: 12px 14px; }
  .msg { max-width: 92%; margin: 0 0 10px; padding: 8px 12px; border-radius: 12px;
         white-space: pre-wrap; word-break: break-word; }
  .user { background: #2d4a7a; margin-left: auto; border-bottom-right-radius: 4px; }
  .fantum { background: #23262e; border-bottom-left-radius: 4px; }
  .err { background: #4a2d2d; }
  .sys { background: none; color: #8b93a1; font-size: 12px; text-align: center;
         max-width: 100%; padding: 2px; }
  .msg img { max-width: 100%; border-radius: 8px; margin-top: 6px; display: block; }
  #busy { display: none; padding: 0 14px 8px; color: #8b93a1; font-size: 12px; flex: none; }
  footer { display: flex; gap: 8px; padding: 10px 14px; background: #1c1f26;
           border-top: 1px solid #2a2e37; flex: none; }
  #text {
    flex: 1; resize: none; height: 42px; border-radius: 10px; border: 1px solid #2a2e37;
    background: #14161a; color: inherit; padding: 10px 12px; font: inherit;
  }
  button {
    border: none; border-radius: 10px; padding: 0 14px; cursor: pointer;
    background: #2d4a7a; color: #e8eaed; font: inherit;
  }
  button:hover { filter: brightness(1.15); }
  button:disabled { opacity: .5; cursor: default; }
</style></head>
<body>
<header><b>🪂 Fantum</b><span id="listen" class="on">🎙 listening</span>
<span id="status">connecting…</span>
<button id="tts" title="Read Fantum's replies aloud">🔊</button></header>
<div id="log"></div>
<div id="busy">working…</div>
<footer>
  <textarea id="text" placeholder="Ask Fantum to do something on this computer, or just talk…"></textarea>
  <button id="look" title="What does Fantum see right now?">👁</button>
  <button id="send">Send</button>
</footer>
<script>
const log = document.getElementById("log");
const status = document.getElementById("status");
const busy = document.getElementById("busy");
const text = document.getElementById("text");
const sendBtn = document.getElementById("send");
const lookBtn = document.getElementById("look");
const listen = document.getElementById("listen");
const ttsBtn = document.getElementById("tts");
const bridge = window.webkit.messageHandlers.fantum;
let ws = null, pending = null, retry = 1000;
let waitingTranscript = false, waitingSpeak = false, ttsOn = true;
let watchingTask = null, pollTimer = null;

function add(cls, html) {
  const d = document.createElement("div");
  d.className = "msg " + cls;
  d.innerHTML = html;
  log.appendChild(d);
  log.scrollTop = log.scrollHeight;
  return d;
}
function esc(s) { return s.replace(/&/g, "&amp;").replace(/</g, "&lt;"); }

function setStatus(state, label) { status.className = state; status.textContent = label; }
function setBusy(label) {
  if (label) { busy.textContent = label; busy.style.display = "block"; }
  else busy.style.display = "none";
  sendBtn.disabled = lookBtn.disabled = !!label;
}

function connect() {
  ws = new WebSocket("__BRAIN_URL__");
  ws.onopen = () => { retry = 1000; setStatus("online", "online"); };
  ws.onclose = () => {
    setStatus("offline", "brain offline — retrying");
    setTimeout(connect, (retry = Math.min(retry * 2, 15000)));
  };
  ws.onmessage = (ev) => {
    let r; try { r = JSON.parse(ev.data); } catch { return; }
    const v = r.value;
    if (waitingTranscript && v && typeof v.transcript === "string") {
      waitingTranscript = false; setBusy(null);
      const t = v.transcript.trim();
      if (!t) return;
      add("user", esc(t));
      setBusy("working…");
      ws.send(JSON.stringify({ op: "run_task", text: t }));
      return;
    }
    if (waitingSpeak && v && typeof v.wav === "string") {
      waitingSpeak = false;
      if (ttsOn) bridge.postMessage(JSON.stringify({ type: "play", wav: v.wav }));
      return;
    }
    // A task in flight: run_task answers immediately with {state: active};
    // the answer itself arrives through the task_status polls below.
    if (v && v.task_id && watchingTask !== null && v.task_id === watchingTask) {
      if (v.state === "done" || v.state === "stopped" || v.state === "error") {
        watchingTask = null;
        if (pollTimer) { clearInterval(pollTimer); pollTimer = null; }
        setBusy(null);
        renderFinal(v);
      }
      return;
    }
    if (v && v.task_id && (v.state === "active" || v.state === "queued")) {
      if (pending) { pending.remove(); pending = null; }
      watchingTask = v.task_id;
      setBusy("working…");
      add("sys", "▶ Fantum is working on it — I will report when it is done.");
      pollTask(v.task_id);
      return;
    }
    if (pending) { pending.remove(); pending = null; }
    setBusy(null);
    if (r.offline) { add("sys", "no screen session: is fantum-capture running?"); return; }
    if (r.error) { add("err", esc(r.error)); say(r.error); return; }
    render(r.value);
  };
}

// run_task is asynchronous: poll task_status until the task ends, then show
// and read out its notes and outcome.
function pollTask(id) {
  const started = Date.now();
  if (pollTimer) clearInterval(pollTimer);
  pollTimer = setInterval(() => {
    if (!ws || ws.readyState !== 1) return;
    if (Date.now() - started > 900000) {
      clearInterval(pollTimer); pollTimer = null; watchingTask = null;
      setBusy(null); add("sys", "that task is taking a long time");
      return;
    }
    ws.send(JSON.stringify({ op: "task_status", id }));
  }, 2500);
}

function renderFinal(v) {
  const title = v.title ? "\\u201c" + v.title + "\\u201d" : "the task";
  let out;
  if (v.state === "done") out = "✔ Done: " + esc(title);
  else if (v.state === "stopped") out = "■ Stopped: " + esc(title);
  else out = esc(title) + " — " + esc(String(v.state || "finished"));
  for (const n of v.notes || []) out += "\\n• " + esc(String(n && n.text != null ? n.text : n));
  if (v.outcome && v.outcome !== "completed") out += "\\n(" + esc(v.outcome) + ")";
  add("fantum", out);
  say(v);
}

// Collect the readable part of a reply and hand it to Kokoro.
function say(value) {
  if (!ttsOn || !ws || ws.readyState !== 1 || value == null) return;
  const parts = [];
  const grab = (x) => { if (typeof x === "string" && x.trim()) parts.push(x.trim()); };
  if (typeof value === "string") grab(value);
  else if (Array.isArray(value)) {
    for (const a of value) { grab(a && a.question); grab(a && a.answer); }
  } else if (typeof value === "object") {
    if (Array.isArray(value.said)) for (const s of value.said) grab(s && (s.text ?? s));
    if (Array.isArray(value.notes)) for (const n of value.notes) grab(n && (n.text != null ? n.text : n));
    else if (typeof value.text === "string") grab(value.text);
  }
  if (!parts.length) return;
  waitingSpeak = true;
  ws.send(JSON.stringify({ op: "speak", text: parts.join(". ") }));
}

function render(v) {
  if (v == null) { add("fantum", "(done)"); return; }
  if (typeof v.jpeg === "string" && v.jpeg) {
    const head = [v.label, v.mode].filter(Boolean).join(" · ");
    add("fantum", (head ? esc(head) + "\\n" : "") + "latest screen:" +
      '<img alt="screen" src="data:image/jpeg;base64,' + v.jpeg + '">');
    return;
  }
  if (typeof v === "string") { add("fantum", esc(v)); say(v); return; }
  if (Array.isArray(v)) {
    let out = "";
    for (const a of v) {
      const q = a.question != null ? a.question : JSON.stringify(a);
      out += "• " + esc(String(q)) + "\\n  → " + esc(String(a.answer ?? "")) + "\\n";
    }
    add("fantum", out); say(v);
    return;
  }
  // Task results and everything else: show the fields that matter, then the
  // raw JSON so nothing is hidden.
  let out = "";
  if (v.said) out += v.said.map(s => "💬 " + (s.text ?? s)).join("\\n") + "\\n";
  if (v.results) {
    for (const r of v.results) {
      out += (r.ok ? "✔" : "✖") + " " + esc(r.cmd_id ?? "?") +
        (r.error ? " — " + esc(r.error) : "") + "\\n";
    }
  }
  if (v.state) out += "state: " + esc(v.state) + "\\n";
  add("fantum", out + esc(JSON.stringify(v, null, 1).slice(0, 2000)));
  say(v);
}

function send(op, args) {
  if (!ws || ws.readyState !== 1) { add("err", "the brain is not connected"); return; }
  pending = add("sys", "…");
  setBusy("working…");
  ws.send(JSON.stringify({ op, ...args }));
}

function submit() {
  const t = text.value.trim();
  if (!t) return;
  add("user", esc(t));
  text.value = "";
  send("run_task", { text: t });
}

sendBtn.onclick = submit;
text.addEventListener("keydown", (e) => {
  if (e.key === "Enter" && !e.shiftKey) { e.preventDefault(); submit(); }
});
lookBtn.onclick = () => send("observe", {});

ttsBtn.onclick = () => {
  ttsOn = !ttsOn;
  ttsBtn.classList.toggle("off", !ttsOn);
  ttsBtn.title = ttsOn ? "Read Fantum's replies aloud" : "Muted — click to read aloud";
};

// Always-on voice: the GTK side listens and hands each finished utterance
// over; this sends it to the brain as one binary frame and waits for the
// transcript, which becomes the user's message and a task.
window.__fantumUtterance = (b64) => {
  if (!ws || ws.readyState !== 1) { add("err", "the brain is not connected"); return; }
  waitingTranscript = true;
  setBusy("transcribing…");
  const bytes = Uint8Array.from(atob(b64), (c) => c.charCodeAt(0));
  ws.send(bytes.buffer);
};
window.__fantumVoiceError = (msg) => { add("err", msg); };
window.__fantumListen = (on) => {
  listen.textContent = on ? "🎙 listening" : "🎙 paused";
  listen.className = on ? "on" : "";
};

add("sys", " Fantum is always watching and always listening. Talk, or give it a task. ");
connect();
text.focus();
</script>
</body></html>
""".replace("__BRAIN_URL__", BRAIN_URL)


class VoiceIO:
    """Always-on microphone with freefall's energy VAD, and reply playback.

    The page is controlled over the "fantum" script-message bridge; finished
    utterances go back to the page as base64 through
    window.__fantumUtterance. The microphone is muted while Fantum's own
    voice plays, so it never transcribes itself.
    """

    def __init__(self, get_view):
        self._get_view = get_view
        self.vad = EnergyVAD()
        self.enabled = True
        self.rec = None
        self.chunks: list[bytes] = []
        self.player = None

    # -- microphone ---------------------------------------------------------

    @staticmethod
    def _default_source() -> str | None:
        try:
            monitor = Gst.DeviceMonitor()
            monitor.add_filter("Audio/Source", None)
            monitor.start()
            device = monitor.get_default_device()
            name = device.get_property("node.name") if device else None
            monitor.stop()
            return name or None
        except Exception:
            return None

    def _start_recording(self) -> bool:
        self.chunks = []
        self.vad = EnergyVAD()
        sources = ["pulsesrc", "autoaudiosrc"]
        default = self._default_source()
        if default:
            sources.insert(0, f'pulsesrc device="{default}"')
        for source in sources:
            rec = Gst.parse_launch(
                f"{source} ! audioconvert ! audioresample ! "
                f"audio/x-raw,rate={MIC_RATE},channels=1,format=S16LE ! "
                "appsink name=sink emit-signals=true max-buffers=256 drop=false"
            )
            rec.get_by_name("sink").connect("new-sample", self._on_sample)
            if rec.set_state(Gst.State.PLAYING) == Gst.StateChangeReturn.FAILURE:
                rec.set_state(Gst.State.NULL)
                continue
            rec.get_bus().add_watch(GLib.PRIORITY_DEFAULT, self._bus_watch)
            self.rec = rec
            return True
        return False

    def _on_sample(self, sink):
        sample = sink.emit("pull-sample")
        if sample is None:
            return Gst.FlowReturn.ERROR
        buf = sample.get_buffer()
        ok, mapped = buf.map(Gst.MapFlags.READ)
        if ok:
            pcm = bytes(mapped.data)
            buf.unmap(mapped)
        else:
            return Gst.FlowReturn.OK
        if self.player is not None:
            return Gst.FlowReturn.OK  # Fantum is talking; do not hear itself
        for event in self.vad.feed(pcm):
            if event.kind == "end" and len(event.pcm) > 4000:
                self.push_js(
                    "window.__fantumUtterance(%s)"
                    % json.dumps(base64.b64encode(event.pcm).decode("ascii"))
                )
        return Gst.FlowReturn.OK

    def _bus_watch(self, _bus, message):
        if message.type == Gst.MessageType.ERROR:
            _, detail = message.parse_error()
            if self.rec is not None:
                rec, self.rec = self.rec, None
                rec.set_state(Gst.State.NULL)
                self.push_js("window.__fantumVoiceError(%s)" % json.dumps(f"microphone failed: {detail}"))
            elif self.player is not None:
                self._stop_player()
        elif message.type == Gst.MessageType.EOS and self.player is not None:
            self._stop_player()
        return True

    def set_enabled(self, on: bool):
        """The tray toggle: pause or resume the always-on listening."""
        self.enabled = bool(on)
        if on and self.rec is None:
            if not self._start_recording():
                self.push_js('window.__fantumVoiceError("no microphone found")')
        elif not on and self.rec is not None:
            rec, self.rec = self.rec, None
            rec.set_state(Gst.State.NULL)

    # -- speaker ------------------------------------------------------------

    def play(self, wav_b64: str):
        """Play one Kokoro wav (the brain's {"value": {"wav": ...}}). The wav
        goes to a temp file for playbin, which decodes and cleans up."""
        self._stop_player()
        try:
            fd, path = tempfile.mkstemp(suffix=".wav", prefix="fantum-say-")
            with os.fdopen(fd, "wb") as f:
                f.write(base64.b64decode(wav_b64))
        except OSError as exc:
            self.push_js("window.__fantumVoiceError(%s)" % json.dumps(f"cannot play audio: {exc}"))
            return
        player = Gst.parse_launch(f"playbin uri=file://{path}")
        player.get_bus().add_watch(GLib.PRIORITY_DEFAULT, self._bus_watch)
        if player.set_state(Gst.State.PLAYING) == Gst.StateChangeReturn.FAILURE:
            player.set_state(Gst.State.NULL)
            os.unlink(path)
            return
        self.player = (player, path)

    def _stop_player(self):
        player, self.player = self.player, None
        if player is not None:
            player.set_state(Gst.State.NULL)
            try:
                os.unlink(player[1])
            except OSError:
                pass

    # -- bridge -------------------------------------------------------------

    def push_js(self, code: str):
        view = self._get_view()
        if view is not None:
            view.evaluate_javascript(code, -1, None, None, None, None)


def main() -> int:
    app = Gtk.Application(application_id="ai.freefall.chat")
    windows: dict = {}
    voice: dict = {}

    # Fantum outlives its window: closing the window keeps the tray and the
    # always-on listening alive; the tray quits for real.
    app.hold()

    def on_activate(application):
        win = Gtk.ApplicationWindow(application=application)
        win.set_title("Fantum")
        win.set_default_size(430, 640)
        view = WebKit.WebView()
        settings = view.get_settings()
        settings.set_property("enable-write-console-messages-to-stdout", True)
        manager = view.get_user_content_manager()
        manager.register_script_message_handler("fantum")

        def on_message(_manager, message):
            try:
                payload = json.loads(message.get_js_value().to_string())
            except Exception:
                return
            kind = payload.get("type")
            if kind == "play":
                voice.get("io").play(str(payload.get("wav", "")))

        manager.connect("script-message-received::fantum", on_message)
        view.load_html(HTML, "http://fantum.local/")
        win.set_child(view)
        win.connect("close-request", lambda _w: windows.pop("w", None) or False)
        win.present()
        windows["w"] = win

    def get_view():
        win = windows.get("w")
        return win.get_child() if win is not None else None

    def on_startup(application):
        io = VoiceIO(get_view)
        voice["io"] = io

        def toggle(on):
            io.set_enabled(on)
            get_view() and io.push_js("window.__fantumListen(%s)" % ("true" if on else "false"))

        def open_window(_=None):
            if "w" not in windows:
                on_activate(application)
            else:
                windows["w"].present()

        voice["tray"] = fantum_tray.Tray(
            "Fantum",
            MIC_ON_ICON,
            MIC_OFF_ICON,
            on_toggle=toggle,
            on_open=open_window,
            on_quit=lambda _: application.quit(),
        )
        io.set_enabled(True)

    app.connect("activate", on_activate)
    app.connect("startup", on_startup)
    return app.run(None)


if __name__ == "__main__":
    Gst.init(None)
    raise SystemExit(main())