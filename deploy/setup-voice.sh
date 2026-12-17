#!/bin/sh
# One-time voice setup for Fantum (offline Whisper STT + Kokoro TTS).
# Everything stays on this computer afterwards; only these downloads need
# the network once. Safe to re-run: existing files are kept and checked.
set -eu

REPO="$(cd "$(dirname "$0")/.." && pwd)"
PY="$REPO/.venv/bin/python"
MODELS="${FREEFALL_MODELS_DIR:-$HOME/.freefall/models}"
UV="${UV:-$HOME/.local/bin/uv}"
KOKORO_BASE="https://github.com/thewh1teagle/kokoro-onnx/releases/download/model-files-v1.0"

[ -x "$PY" ] || { echo "no venv at $REPO/.venv — run the normal freefall install first" >&2; exit 1; }
mkdir -p "$MODELS"

echo "==> installing kokoro-onnx (TTS) into the brain venv"
"$UV" pip install --python "$PY" kokoro-onnx

echo "==> downloading the Whisper speech-to-text model (once)"
env -u APPIMAGE "$PY" - <<'EOF'
from freefall.audio import local_speech as ls
ls.install("whisper:small")
print("whisper:small ready")
EOF

echo "==> downloading the Kokoro voice models (once)"
for f in kokoro-v1.0.onnx voices-v1.0.bin; do
  if [ -s "$MODELS/$f" ]; then echo "  $f already present"; continue; fi
  curl -sL -o "$MODELS/$f.part" "$KOKORO_BASE/$f" && mv "$MODELS/$f.part" "$MODELS/$f"
done

echo "==> voice setup done. Restart the brain and the chat window:"
echo "    systemctl --user restart fantum-brain fantum-chat"