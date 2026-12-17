#!/usr/bin/env python3
"""Fantum chat — the self-contained chat window of the offline Skydive clone.

A small GTK4 + WebKit window whose page talks to the always-on brain
(`fantum-brain.service`) over its `/v1/chat` websocket: type a task, watch
the screen session run it, and pull a fresh screenshot with one button. The
brain needs the resident capture client (`fantum-capture.service`) to hold
the screen; without it every answer says "offline".

Run it:  python3 deploy/fantum-chat.py     (system python3: gi + WebKit 6)
Or as a service:
  cp deploy/fantum-chat.service ~/.config/systemd/user/
  systemctl --user daemon-reload
  systemctl --user enable --now fantum-chat.service
"""

import gi

gi.require_version("Gtk", "4.0")
gi.require_version("WebKit", "6.0")
from gi.repository import Gtk, WebKit  # noqa: E402

BRAIN_URL = "ws://127.0.0.1:18767/v1/chat"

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
  #status { font-size: 12px; color: #8b93a1; margin-left: auto; }
  #status.online { color: #6fcf7c; }
  #status.offline { color: #e0a44c; }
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
<header><b>🪂 Fantum</b><span id="status">connecting…</span></header>
<div id="log"></div>
<div id="busy">working…</div>
<footer>
  <textarea id="text" placeholder="Ask Fantum to do something on this computer…"></textarea>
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
let ws = null, pending = null, retry = 1000;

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

function connect() {
  ws = new WebSocket("__BRAIN_URL__");
  ws.onopen = () => { retry = 1000; setStatus("online", "online"); };
  ws.onclose = () => {
    setStatus("offline", "brain offline — retrying");
    setTimeout(connect, (retry = Math.min(retry * 2, 15000)));
  };
  ws.onmessage = (ev) => {
    let r; try { r = JSON.parse(ev.data); } catch { return; }
    if (pending) { pending.remove(); pending = null; }
    busy.style.display = "none"; sendBtn.disabled = lookBtn.disabled = false;
    if (r.offline) { add("sys", "no screen session: is fantum-capture running?"); return; }
    if (r.error) { add("err", esc(r.error)); return; }
    render(r.value);
  };
}

function render(v) {
  if (v == null) { add("fantum", "(done)"); return; }
  if (typeof v.jpeg === "string" && v.jpeg) {
    const head = [v.label, v.mode].filter(Boolean).join(" · ");
    add("fantum", (head ? esc(head) + "\\n" : "") + "latest screen:" +
      '<img alt="screen" src="data:image/jpeg;base64,' + v.jpeg + '">');
    return;
  }
  if (typeof v === "string") { add("fantum", esc(v)); return; }
  if (Array.isArray(v)) {
    for (const a of v) {
      const q = a.question != null ? a.question : JSON.stringify(a);
      add("fantum", "• " + esc(String(q)) + "\\n  → " + esc(String(a.answer ?? "")));
    }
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
}

function send(op, args) {
  if (!ws || ws.readyState !== 1) { add("err", "the brain is not connected"); return; }
  pending = add("sys", "…");
  busy.style.display = "block"; sendBtn.disabled = lookBtn.disabled = true;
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

add("sys", " Fantum is always watching this computer. Give it a task. ");
connect();
text.focus();
</script>
</body></html>
""".replace("__BRAIN_URL__", BRAIN_URL)


def main() -> int:
    app = Gtk.Application(application_id="ai.freefall.chat")
    window = {}

    def on_activate(application):
        win = Gtk.ApplicationWindow(application=application)
        win.set_title("Fantum")
        win.set_default_size(430, 640)
        view = WebKit.WebView()
        settings = view.get_settings()
        settings.set_property("enable-write-console-messages-to-stdout", True)
        view.load_html(HTML, "http://fantum.local/")
        win.set_child(view)
        win.present()
        window["w"] = win

    app.connect("activate", on_activate)
    return app.run(None) if not window else 0


if __name__ == "__main__":
    raise SystemExit(main())