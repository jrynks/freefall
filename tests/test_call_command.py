"""The `call server.tool {json}` line (fork, offline Skydive clone).

Parsing only: the brain's execution is tests/test_brain_mcp.py. The Rust
client parses the same lines (parity fixture cases live in
clients/brain/lines/tests/fixtures/lines_cases.json).
"""

import pytest

from freefall.commands import GUIDE_VERBS, MUTATING, STRING_VERBS, Rejected, parse_line


def test_call_with_json_args():
    p = parse_line('call demo.echo {"text": "hi"}', width=100, height=100)
    assert p.verb == "call"
    assert p.args == {"server": "demo", "tool": "echo", "args": {"text": "hi"}}


def test_call_without_args():
    p = parse_line("call demo.echo", width=100, height=100)
    assert p.verb == "call"
    assert p.args == {"server": "demo", "tool": "echo", "args": {}}


def test_call_uppercase_verb():
    p = parse_line('CALL demo.write {"x": 1}', width=100, height=100)
    assert p.verb == "call"
    assert p.args["server"] == "demo"


def test_call_names_with_digits_underscores():
    p = parse_line('call my_server.tool_2 {"a": 1}', width=100, height=100)
    assert p.args["server"] == "my_server"
    assert p.args["tool"] == "tool_2"


def test_call_prose_is_not_a_command():
    assert parse_line("Call the API when it is ready", width=100, height=100) is None


def test_call_without_server_tool_is_rejected():
    for line in ("call", "call demo", "call .echo", "call demo."):
        p = parse_line(line, width=100, height=100)
        assert isinstance(p, Rejected), line
        assert "server.tool" in p.reason


def test_call_bad_json_is_rejected():
    p = parse_line("call demo.echo {bad json}", width=100, height=100)
    assert isinstance(p, Rejected)
    assert "JSON object" in p.reason


def test_call_json_array_is_rejected():
    p = parse_line("call demo.echo [1, 2]", width=100, height=100)
    assert isinstance(p, Rejected)


def test_call_args_length_cap():
    line = 'call demo.echo {"text": "' + "x" * 4001 + '"}'
    p = parse_line(line, width=100, height=100)
    assert isinstance(p, Rejected)
    assert "4000" in p.reason


def test_call_is_not_guide_or_string_or_mutating_verb():
    # Guide mode refuses it (not in GUIDE_VERBS); the safety gate never sees
    # it as a click-like action (not in MUTATING); it is not a string verb.
    assert "call" not in GUIDE_VERBS
    assert "call" not in MUTATING
    assert "call" not in STRING_VERBS


def test_call_line_survives_line_parser():
    from freefall.commands import LineParser

    parser = LineParser(width=100, height=100)
    out = parser.feed('call demo.echo {"text": "hi"}\n')
    assert len(out) == 1
    assert out[0].verb == "call"
    assert parser.prose == []