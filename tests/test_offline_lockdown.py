"""Offline core (fork, offline Skydive clone): FREEFALL_OFFLINE=1 or
`offline = true` keeps every job the agent runs on this computer.

Provider base URLs must be loopback, the safety check and speech-to-text must
be local, the shared HTTP client refuses a non-loopback origin, and the
network commands (update, models, speech-model install) refuse to run.
"""

import pytest

from freefall import config as config_mod
from freefall.config import Config, ConfigError, check_base_url, load_config
from freefall.providers import _http
from freefall.safety import egress


@pytest.fixture(autouse=True)
def _reset_http_offline():
    yield
    _http.set_offline(False)


def _cfg(**kw):
    base = dict(provider="lmstudio:qwen4", decider="local", stt="off", live_provider="", offline=True)
    base.update(kw)
    cfg = Config(**base)
    # What the test sets counts as an explicit user choice.
    cfg.named = frozenset(kw)
    return cfg


# ------------------------------------------------------------------ base URLs


def test_offline_allows_loopback_urls():
    check_base_url("lmstudio", "http://localhost:1234/v1", offline=True)
    check_base_url("openai-compatible", "http://127.0.0.1:8000/v1", offline=True)


def test_offline_refuses_a_remote_base_url():
    with pytest.raises(ValueError, match="not on this computer"):
        check_base_url("openai", "https://api.openai.com/v1", offline=True)


def test_online_mode_still_allows_remote_urls():
    check_base_url("openai", "https://api.openai.com/v1", offline=False)


def test_config_base_url_honours_offline(tmp_path, monkeypatch):
    monkeypatch.delenv("FREEFALL_LMSTUDIO_BASE_URL", raising=False)
    cfg = load_config(None, {"provider": "lmstudio:x"})
    assert cfg.base_url("lmstudio") == config_mod.DEFAULT_BASE_URLS["lmstudio"].rstrip("/")
    off = load_config(None, {"provider": "lmstudio:x", "offline": True})
    assert off.offline is True


# ------------------------------------------------------------------ egress


def test_check_offline_accepts_specs_that_stay():
    egress.check_offline(_cfg())
    egress.check_offline(_cfg(decider="structured:ollama:llama3", stt="whisper-local"))


@pytest.mark.parametrize(
    "kw, needle",
    [
        (dict(provider="openai:gpt-5"), "provider openai:gpt-5"),
        (dict(decider="openai:gpt-6-luna"), "decider"),
        (dict(stt="openai:gpt-4o-mini-transcribe"), "speech-to-text"),
        (dict(live_provider="openai-realtime:gpt-realtime"), "live provider"),
        (dict(pointer="dexter", dexter_url="http://10.0.0.9:8770"), "pointer"),
    ],
)
def test_check_offline_refuses_specs_that_leave(kw, needle):
    with pytest.raises(ConfigError, match=needle):
        egress.check_offline(_cfg(**kw))


def test_check_offline_is_a_noop_when_off():
    egress.check_offline(_cfg(offline=False, provider="openai:gpt-5", stt="openai:gpt-4o-mini-transcribe"))


def test_unnamed_defaults_are_downgraded_not_refused():
    cfg = _cfg()
    cfg.named = frozenset()  # nothing user-chosen
    cfg.decider = "openai:gpt-6-luna"
    cfg.stt = "openai:gpt-4o-mini-transcribe"
    cfg.live_provider = "gemini-live:gemini-live-1"
    egress.check_offline(cfg)
    assert cfg.decider == "local"
    assert cfg.stt == "off"
    assert cfg.live_provider == ""
    assert cfg.kept_local


# ------------------------------------------------------------------ load_config


def test_load_config_reads_the_offline_field(tmp_path):
    path = tmp_path / "freefall.toml"
    path.write_text('offline = true\nprovider = "lmstudio:qwen4"\ndecider = "local"\nstt = "off"\n', encoding="utf-8")
    cfg = load_config(path)
    assert cfg.offline is True
    assert _http.is_offline() is True


def test_load_config_refuses_a_remote_provider_when_offline(tmp_path):
    path = tmp_path / "freefall.toml"
    path.write_text('offline = true\nprovider = "openai:gpt-5"\n', encoding="utf-8")
    with pytest.raises(ConfigError, match="offline mode"):
        load_config(path)


def test_freefall_offline_env_turns_it_on(monkeypatch):
    monkeypatch.setenv("FREEFALL_OFFLINE", "1")
    cfg = load_config(None, {"provider": "lmstudio:x", "decider": "local", "stt": "off"})
    assert cfg.offline is True
    assert _http.is_offline() is True


# ------------------------------------------------------------------ HTTP guard


def test_http_client_refuses_a_remote_origin_when_offline():
    from freefall.providers.base import ProviderError

    _http.set_offline(True)
    with pytest.raises(ProviderError, match="offline mode"):
        _http.check_offline_url("https://api.openai.com/v1")
    _http.check_offline_url("http://localhost:1234/v1")  # allowed, no raise
    _http.check_offline_url("")  # no URL yet: allowed here
    _http.set_offline(False)
    _http.check_offline_url("https://api.openai.com/v1")  # allowed again


# ------------------------------------------------------------------ CLI gate


def test_cli_network_commands_refuse_in_offline_mode(monkeypatch):
    from freefall.cli import main

    monkeypatch.setenv("FREEFALL_OFFLINE", "1")
    assert main(["update", "check"]) == 1
    assert main(["models", "--provider", "openrouter"]) == 1