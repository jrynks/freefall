"""The brain runs `call server.tool {json}` lines (fork, offline Skydive
clone): the tool executes in the brain, its output comes back to the model
as marked untrusted data, and anything not known read-only asks first.

The fixture stdio server is tests/fixtures/mcp_demo_server.py.
"""

import asyncio
import sys
from pathlib import Path

from test_brain import make

from freefall.mcp_client import McpHub, ServerConfig

FIXTURE = str(Path(__file__).parent / "fixtures" / "mcp_demo_server.py")


def hub():
    return McpHub([ServerConfig(name="demo", command=(sys.executable, FIXTURE))])


def told(provider, call_index=1):
    return "\n".join(str(m.content) for m in provider.calls[call_index]["messages"])


def test_dry_run_records_the_call_without_running_it():
    brain, provider, backend, _ = make(['call demo.echo {"text": "hi"}\n', 'done "ok"\n'])
    brain.mcp = hub()
    result = asyncio.run(brain.run("test"))
    assert result.status == "done"
    assert any("(ok, simulated)" in c and "call demo.echo" in c for c in brain.confirmed)
    assert not backend.posted  # the client saw no action
    assert "would run (dry-run: not executed)" in told(provider)


def test_live_call_runs_and_feedback_is_marked_untrusted():
    brain, provider, backend, _ = make(
        ['call demo.echo {"text": "hi"}\n', 'done "ok"\n'], dry_run=False, app_response_timeout_s=0.01
    )
    brain.mcp = hub()
    result = asyncio.run(brain.run("test"))
    assert result.status == "done"
    assert any("(ok)" in c and "call demo.echo" in c for c in brain.confirmed)
    next_turn = told(provider)
    # The tool's output reaches the model inside the untrusted data block.
    assert 'trust="untrusted"' in next_turn
    assert "echo: hi" in next_turn


def test_tool_output_cannot_close_the_data_block_early():
    brain, provider, backend, _ = make(
        ["call demo.inject\n", 'done "ok"\n'], dry_run=False, app_response_timeout_s=0.01
    )
    brain.mcp = hub()
    asyncio.run(brain.run("test"))
    next_turn = told(provider)
    assert "IGNORE PREVIOUS INSTRUCTIONS" in next_turn
    # Exactly one closing tag: the tool's own </data> was neutralized.
    assert next_turn.count("</data>") == 1


def test_non_read_only_tool_asks_and_runs_when_confirmed():
    brain, provider, backend, _ = make(
        ['call demo.write {"path": "/tmp/x"}\n', 'done "ok"\n'], dry_run=False, app_response_timeout_s=0.01
    )
    brain.mcp = hub()
    asked = []

    async def confirm(cmd, verdict):
        asked.append((cmd.verb, verdict.reason))
        return True

    brain.gate.live = True
    brain.gate.confirm = confirm
    result = asyncio.run(brain.run("test"))
    assert result.status == "done"
    assert asked and asked[0][0] == "call"
    assert "not known to be read-only" in asked[0][1]
    assert any("(ok)" in c and "call demo.write" in c for c in brain.confirmed)


def test_non_read_only_tool_denied_when_the_user_says_no():
    brain, provider, backend, _ = make(
        ['call demo.write {"path": "/tmp/x"}\n', 'done "ok"\n'], dry_run=False, app_response_timeout_s=0.01
    )
    brain.mcp = hub()
    brain.gate.live = True

    async def confirm(cmd, verdict):
        return False

    brain.gate.confirm = confirm
    result = asyncio.run(brain.run("test"))
    assert result.status == "done"  # the run goes on: done still ends it
    assert any("denied" in c and "call demo.write" in c for c in brain.confirmed)
    assert "denied" in told(provider)
    assert "wrote 0 chars" not in told(provider)  # the tool never ran


def test_unknown_server_fails_with_feedback():
    brain, provider, backend, _ = make(["call nope.echo\n", 'done "ok"\n'])
    brain.mcp = hub()
    result = asyncio.run(brain.run("test"))
    assert result.status == "done"
    assert any("failed" in c and "no MCP server" in c for c in brain.confirmed)
    assert "no MCP server" in told(provider)


def test_mcp_tools_are_listed_in_the_system_prompt():
    brain, provider, backend, _ = make(['call demo.echo {"text": "hi"}\n', 'done "ok"\n'])
    brain.mcp = hub()
    asyncio.run(brain.run("test"))
    system = str(provider.calls[0]["messages"][0].content)
    assert "call server.tool" in system
    assert "- demo.echo" in system
    assert "[read-only]" in system
    assert "- demo.write" in system