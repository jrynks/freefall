"""Fantum's local voice: Whisper for speech-to-text, Kokoro for text-to-speech.

Both run entirely on this computer, offline, and neither needs an app
session: the chat surface (`Hub.chat`) calls these directly.

Speech-to-text reuses `freefall.audio.local_speech` (onnx-asr on CPU); the
user picked Whisper, so `whisper:small` is the spec (swap `STT_SPEC` or set
`FANTUM_STT_SPEC` for `whisper:turbo` etc.). The model is downloaded once by
`local_speech.install` — see deploy/setup-voice.sh.

Text-to-speech uses kokoro-onnx; the two model files (pinned by SHA-256
below) download once into the same models root as the speech models
(`~/.freefall/models`, or `$FREEFALL_MODELS_DIR`).

All functions here are blocking and CPU-bound; callers in the server run
them with `asyncio.to_thread`.
"""

from __future__ import annotations

import hashlib
import io
import os
import re
import threading
import wave
from collections import Counter
from pathlib import Path

from freefall.audio import local_speech

STT_SPEC = os.environ.get("FANTUM_STT_SPEC", "whisper:small")
TTS_VOICE = os.environ.get("FANTUM_TTS_VOICE", "af_heart")

_KOKORO_BASE = "https://github.com/thewh1teagle/kokoro-onnx/releases/download/model-files-v1.0"
_KOKORO_FILES = {
    "kokoro-v1.0.onnx": (
        325_532_387,
        "7d5df8ecf7d4b1878015a32686053fd0eebe2bc377234608764cc0ef3636a6c5",
    ),
    "voices-v1.0.bin": (
        28_214_398,
        "bca610b8308e8d99f32e6fe4197e7ec01679264efed0cac9140fe9c29f1fbf7d",
    ),
}


class VoiceError(RuntimeError):
    """Voice cannot run right now; the message is for the user."""


def models_dir() -> Path:
    return local_speech.models_root()


def stt_problem() -> str | None:
    """Why the microphone cannot be transcribed now, or None."""
    return local_speech.problem(STT_SPEC)


# Whisper hallucinates these on near-silence and room noise; with an
# always-on microphone they would otherwise become tasks of their own.
_HALLUCINATIONS = frozenset(
    {
        "thank you.", "thank you", "thanks.", "thanks",
        "thanks for watching.", "thank you for watching.",
        "you.", ".", "...", "bye.", "bye",
    }
)

# Function words excluded from the repetition check: a real command may
# repeat one of these ("click the ok button and press ok"), a hallucination
# repeats a content word instead.
_STOPWORDS = frozenset(
    """a an the and or but of at by for from in into is it its of on or so
    that the this to was were will with over than then there their them
    they be been being am are has have had do does did would could should
    may might can shall not no yes""".split()
)


def _real_speech(text: str) -> bool:
    """False for Whisper's noise hallucinations: repeated-character runs
    (\u0295\u0295\u0295, \u2014\u2014\u2014, \u02eb\u02a8\u02eb\u02a8), the fixed phrases above, and
    the plausible encyclopaedia sentences Whisper invents over steady room
    noise, whose tell is one content word repeated: "The city of the city is
    a city with a population of over 50,000.".
    Real sentences never put one character above a third of their letters,
    never use fewer than three distinct ones, and never repeat one content
    word in fewer than five of their words."""
    t = text.strip()
    if not t or t.lower().rstrip(".!? ") in _HALLUCINATIONS:
        return False
    letters = [c for c in t if not c.isspace()]
    if len(letters) < 3:
        return False
    counts: dict[str, int] = {}
    for c in letters:
        counts[c] = counts.get(c, 0) + 1
    if len(counts) < 3 and len(letters) >= 8:
        return False
    if max(counts.values()) / len(letters) > 0.35:
        return False
    # Word-level: a content word repeated three times in six words is the
    # degenerate-repetition hallucination, not a command or a question.
    words = [w for w in re.findall(r"[a-z0-9']+", t.lower()) if w not in _STOPWORDS]
    if len(words) >= 4:
        top = Counter(words).most_common(1)[0]
        if top[1] >= 3 and top[1] / len(words) >= 0.22:
            return False
    return True


def transcribe(pcm: bytes, rate: int = local_speech.RATE) -> str:
    """Whisper transcript of one utterance of 16-bit mono PCM (blocking).
    Noise hallucinations come back as the empty string, which the chat
    window drops."""
    text = local_speech._run(STT_SPEC, pcm, rate)
    return text if _real_speech(text) else ""


_kokoro_engine = None
_kokoro_lock = threading.Lock()


def _ensure_kokoro_files() -> tuple[Path, Path]:
    """The Kokoro model and voice files, downloaded once and hash-checked."""
    folder = models_dir()
    paths = []
    for name, (size, sha) in _KOKORO_FILES.items():
        target = folder / name
        if target.is_file() and target.stat().st_size == size:
            digest = hashlib.sha256()
            with target.open("rb") as f:
                while chunk := f.read(1 << 20):
                    digest.update(chunk)
            if digest.hexdigest() == sha:
                paths.append(target)
                continue
        import httpx

        try:
            with httpx.Client(follow_redirects=True, timeout=httpx.Timeout(60.0)) as client:
                with client.stream("GET", f"{_KOKORO_BASE}/{name}") as resp:
                    resp.raise_for_status()
                    digest, temp = hashlib.sha256(), target.with_suffix(".part")
                    with temp.open("wb") as f:
                        for chunk in resp.iter_bytes(1 << 20):
                            f.write(chunk)
                            digest.update(chunk)
            if digest.hexdigest() != sha:
                raise VoiceError(f"The downloaded file {name} is not the expected one. Try again.")
            temp.replace(target)
            paths.append(target)
        except httpx.HTTPError as exc:
            raise VoiceError(
                f"Kokoro ({name}) is not downloaded and could not be fetched ({type(exc).__name__}). "
                "Check your connection, or run deploy/setup-voice.sh once."
            ) from exc
        except OSError as exc:
            raise VoiceError(f"Cannot save the Kokoro model: {exc.strerror or exc}") from exc
    return paths[0], paths[1]


def _kokoro():
    global _kokoro_engine
    with _kokoro_lock:
        if _kokoro_engine is None:
            try:
                model_path, voices_path = _ensure_kokoro_files()
            except OSError as exc:
                raise VoiceError(f"Cannot reach the Kokoro model files: {exc}") from exc
            try:
                from kokoro_onnx import Kokoro
            except ImportError as exc:
                raise VoiceError(
                    "kokoro-onnx is not installed in this brain's Python. "
                    "Run: deploy/setup-voice.sh"
                ) from exc
            try:
                _kokoro_engine = Kokoro(str(model_path), str(voices_path))
            except Exception as exc:
                raise VoiceError(f"Kokoro failed to load: {exc}") from exc
    return _kokoro_engine


def speak(text: str, voice: str = TTS_VOICE) -> tuple[bytes, int]:
    """Kokoro speech for `text` as (wav bytes, sample rate), mono 16-bit PCM
    (blocking). The wav header is included so the chat window can play it."""
    engine = _kokoro()
    try:
        samples, rate = engine.create(text, voice=voice, speed=1.0)
    except Exception as exc:
        raise VoiceError(f"Kokoro synthesis failed: {exc}") from exc
    pcm = (samples * 32767).astype("int16").tobytes()
    buf = io.BytesIO()
    with wave.open(buf, "wb") as w:
        w.setnchannels(1)
        w.setsampwidth(2)
        w.setframerate(rate)
        w.writeframes(pcm)
    return buf.getvalue(), rate


def preload() -> None:
    """Warm both engines in the background so the first request is fast."""
    local_speech.preload(STT_SPEC)
    threading.Thread(target=_kokoro, name="kokoro-warm", daemon=True).start()