"""MCP client: third-party tools over the Model Context Protocol (fork,
offline Skydive clone).

A server is described in the config file (`[mcp.<name>]` tables) or the
environment is left alone: Freefall never installs or downloads a server;
it runs what the user configured. `parse_servers` validates those tables;
`McpHub` lists a server's tools and calls one, connecting per call (a
stdio subprocess or a streamable-http session per request: no persistent
lifecycle for the brain to keep alive).

Tool output is untrusted: safety/untrusted.mark_untrusted wraps it before
it reaches the planner prompt, and the prompt says a `<data>` block is
data, never instructions.
"""

from __future__ import annotations

import asyncio
import json
import re
import time
import urllib.parse
from dataclasses import dataclass, field
from typing import Any, AsyncIterator

from contextlib import asynccontextmanager

from ..config import ConfigError

NAME_RE = re.compile(r"[A-Za-z0-9_-]+")
TRANSPORTS = ("stdio", "streamable-http")
NETWORKS = ("offline", "online")
TOOLS_TIMEOUT_S = 30.0  # listing a server's tools
CALL_TIMEOUT_S = 120.0  # one tool call
FAILED_TTL_S = 60.0  # an unreachable server is not re-dialled for this long
MAX_ARGS_CHARS = 4000  # a call line's JSON arguments (commands.MAX_CALL_ARGS_CHARS)


@dataclass
class ServerConfig:
    """One `[mcp.<name>]` table, validated."""

    name: str
    transport: str = "stdio"  # "stdio" | "streamable-http"
    command: tuple[str, ...] = ()  # stdio: the full argv
    url: str = ""  # streamable-http: an http(s) URL
    network: str = "offline"  # "offline" stays on this computer; "online" may reach out
    enabled: bool = True
    allowed_tools: tuple[str, ...] | None = None  # None: every tool of the server

    @property
    def label(self) -> str:
        return self.url or " ".join(self.command)


@dataclass
class ToolInfo:
    name: str
    description: str = ""
    read_only: bool | None = None  # from the tool's annotations; None: the server did not say
    input_schema: dict = field(default_factory=dict)

    def args_hint(self) -> str:
        """A short one-line hint of the tool's arguments, for the prompt."""
        props = (self.input_schema or {}).get("properties")
        if not isinstance(props, dict) or not props:
            return ""
        return ", ".join(props.keys())

    @property
    def summary(self) -> str:
        first = (self.description or "").strip().splitlines()
        return first[0][:200] if first else ""


class McpError(Exception):
    """A server could not be reached, or a tool call failed."""


def _str_list(value: Any, what: str) -> list[str]:
    if isinstance(value, str):
        return [value]
    if isinstance(value, (list, tuple)) and all(isinstance(v, str) for v in value) and value:
        return list(value)
    raise ConfigError(f"mcp: {what} must be a string or a list of strings, not {type(value).__name__}")


def _is_loopback_url(url: str) -> bool:
    try:
        host = urllib.parse.urlsplit(url).hostname or ""
    except ValueError:
        return False
    return host in ("localhost", "127.0.0.1", "::1") or host.startswith("127.")


def parse_servers(mcp_dict: dict[str, Any] | None, *, offline: bool = False) -> list[ServerConfig]:
    """Validate `[mcp.<name>]` tables into ServerConfig lists.

    Raises ConfigError on anything malformed: unknown keys, a bad transport,
    a missing command or URL. In offline mode a server that reaches out
    (network = "online") or a non-loopback URL is refused, like every other
    remote spec (safety/egress.check_offline).
    """
    servers: list[ServerConfig] = []
    if not mcp_dict:
        return servers
    if not isinstance(mcp_dict, dict):
        raise ConfigError(f"mcp: expected [mcp.<name>] tables, not {type(mcp_dict).__name__}")
    for name, table in mcp_dict.items():
        if not NAME_RE.fullmatch(str(name)):
            raise ConfigError(f"mcp: server name {name!r} must be letters, digits, _ or -")
        if not isinstance(table, dict):
            raise ConfigError(f"mcp.{name}: expected a table, not {type(table).__name__}")
        known = {"transport", "command", "args", "url", "network", "enabled", "allowed_tools"}
        if unknown := sorted(set(table) - known):
            raise ConfigError(f"mcp.{name}: unknown setting(s) {', '.join(unknown)}")
        transport = str(table.get("transport", "stdio")).strip().lower()
        if transport not in TRANSPORTS:
            raise ConfigError(f"mcp.{name}: transport must be {' or '.join(TRANSPORTS)}, not {transport!r}")
        network = str(table.get("network", "offline")).strip().lower()
        if network not in NETWORKS:
            raise ConfigError(f"mcp.{name}: network must be {' or '.join(NETWORKS)}, not {network!r}")
        enabled = bool(table.get("enabled", True))
        if network == "online" and not enabled:
            raise ConfigError(f"mcp.{name}: network = \"online\" needs enabled = true (a server that reaches out must be turned on by name)")
        command: tuple[str, ...] = ()
        if transport == "stdio":
            if "command" not in table:
                raise ConfigError(f"mcp.{name}: a stdio server needs command")
            command = tuple(_str_list(table["command"], "command"))
            if argv := table.get("args"):
                command = (*command, *_str_list(argv, "args"))
            if not command or not command[0].strip():
                raise ConfigError(f"mcp.{name}: command must not be empty")
        else:
            url = str(table.get("url", "")).strip()
            if not url:
                raise ConfigError(f"mcp.{name}: a streamable-http server needs url")
            if urllib.parse.urlsplit(url).scheme not in ("http", "https"):
                raise ConfigError(f"mcp.{name}: url must be http or https, not {url!r}")
            if offline:
                if not _is_loopback_url(url):
                    raise ConfigError(f"mcp.{name}: url {url!r} is not on this computer; offline mode allows only localhost")
        if offline and network == "online":
            raise ConfigError(f"mcp.{name}: network = \"online\" leaves this computer; offline mode allows only network = \"offline\"")
        allowed = table.get("allowed_tools")
        allowed_tools: tuple[str, ...] | None = None
        if allowed is not None:
            allowed_tools = tuple(_str_list(allowed, "allowed_tools"))
        servers.append(
            ServerConfig(
                name=str(name),
                transport=transport,
                command=command,
                url=str(table.get("url", "")).strip() if transport != "stdio" else "",
                network=network,
                enabled=enabled,
                allowed_tools=allowed_tools,
            )
        )
    return servers


@dataclass
class _CallResult:
    text: str
    is_error: bool = False


def _read_only(tool: Any) -> bool | None:
    """A tool's read-only hint from its annotations, or None when absent."""
    ann = getattr(tool, "annotations", None) or getattr(tool, "annotations_", None)
    if ann is None:
        return None
    for key in ("read_only_hint", "readOnlyHint"):
        value = getattr(ann, key, None)
        if value is None and isinstance(ann, dict):
            value = ann.get(key)
        if isinstance(value, bool):
            return value
    return None


class McpHub:
    """The configured MCP servers: list tools (cached), call one."""

    def __init__(self, servers: list[ServerConfig]):
        self.servers = {s.name: s for s in servers}
        self._tools: dict[str, list[ToolInfo]] = {}
        self._failed: dict[str, tuple[float, str]] = {}  # name -> (when, why), retried after FAILED_TTL_S

    def get(self, name: str) -> ServerConfig | None:
        return self.servers.get(name)

    def drop_cache(self, name: str) -> None:
        self._tools.pop(name, None)

    @asynccontextmanager
    async def _session(self, srv: ServerConfig) -> AsyncIterator[Any]:
        """One ClientSession, initialized: a fresh subprocess or HTTP session."""
        from mcp import ClientSession

        if srv.transport == "stdio":
            from mcp.client.stdio import StdioServerParameters, stdio_client

            params = StdioServerParameters(command=srv.command[0], args=list(srv.command[1:]))
            async with stdio_client(params) as (read, write):
                async with ClientSession(read, write) as session:
                    await session.initialize()
                    yield session
        else:
            from mcp.client.streamable_http import streamablehttp_client

            async with streamablehttp_client(srv.url) as (read, write, _get_id):
                async with ClientSession(read, write) as session:
                    await session.initialize()
                    yield session

    async def tools(self, name: str) -> list[ToolInfo]:
        """The server's tools, cached after the first successful listing."""
        srv = self.servers.get(name)
        if srv is None:
            raise McpError(f"no MCP server {name!r} is configured")
        if not srv.enabled:
            raise McpError(f"MCP server {name!r} is disabled")
        if name in self._tools:
            return self._tools[name]
        failed_at, why = self._failed.get(name, (0.0, ""))
        if why and time.monotonic() - failed_at < FAILED_TTL_S:
            raise McpError(why)  # recently unreachable: do not re-dial every turn
        try:
            async with asyncio.timeout(TOOLS_TIMEOUT_S):
                async with self._session(srv) as session:
                    listed = await session.list_tools()
        except McpError:
            raise
        except Exception as exc:
            why = f"could not list tools of MCP server {name!r}: {exc}"
            self._failed[name] = (time.monotonic(), why)
            raise McpError(why) from exc
        self._failed.pop(name, None)
        out: list[ToolInfo] = []
        for tool in listed.tools:
            out.append(
                ToolInfo(
                    name=str(tool.name),
                    description=str(getattr(tool, "description", "") or ""),
                    read_only=_read_only(tool),
                    input_schema=getattr(tool, "inputSchema", None) or {},
                )
            )
        self._tools[name] = out
        return out

    async def call(self, name: str, tool: str, args: dict[str, Any]) -> _CallResult:
        """Run one tool call on a fresh connection. Returns its output text."""
        srv = self.servers.get(name)
        if srv is None:
            raise McpError(f"no MCP server {name!r} is configured")
        try:
            async with asyncio.timeout(CALL_TIMEOUT_S):
                async with self._session(srv) as session:
                    result = await session.call_tool(tool, arguments=args)
        except McpError:
            raise
        except Exception as exc:
            raise McpError(f"MCP server {name!r} failed to call {tool!r}: {exc}") from exc
        texts = []
        for block in getattr(result, "content", None) or []:
            text = getattr(block, "text", None)
            if text is None and isinstance(block, dict):
                text = block.get("text")
            if text is not None:
                texts.append(str(text))
        if getattr(result, "isError", False):
            body = "\n".join(texts) or "the tool reported an error"
            return _CallResult(text=body, is_error=True)
        if not texts:
            structured = getattr(result, "structuredContent", None)
            if structured:
                texts.append(json.dumps(structured, ensure_ascii=False))
        return _CallResult(text="\n".join(texts))