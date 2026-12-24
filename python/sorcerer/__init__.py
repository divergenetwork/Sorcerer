"""The agent's own tools, from a script.

A script that Sorcerer runs imports this, and uses the tools of the
agent that ran it, by the names the agent sees them by:

    import sorcerer

    for tool in sorcerer.list_tools():
        print(tool["name"], "-", tool.get("description", ""))

    result = sorcerer.call_tool("memory_remember", {"text": "hello"})
    print(result.text)

    for resource in sorcerer.list_resources():
        for contents in sorcerer.read_resource(resource["uri"]):
            print(contents.uri, len(contents.data))

There are four functions, and each waits for its answer however long
it takes:

- `list_tools()`: every tool, each as MCP states a tool.
- `call_tool(name, arguments)`: one call, answered with a `ToolResult`.
- `list_resources()`: every resource, each as MCP states a resource.
- `read_resource(uri)`: one resource's contents, each a
  `ResourceContents`.

A call that fails raises: `ToolError` where the tool answered that it
failed, `McpError` where the request was refused before any tool
answered it, and `BridgeError` where Sorcerer could not be asked at
all. All three are `sorcerer.Error`.

Every function may be called from several threads at once.
"""

import base64
import json
import os
import threading

__all__ = [
    "BridgeError",
    "Error",
    "McpError",
    "ResourceContents",
    "ToolError",
    "ToolResult",
    "call_tool",
    "list_resources",
    "list_tools",
    "read_resource",
]

# The environment variable that names the bridge: the descriptor
# answers are read from and the one requests are written to, as
# `<read>,<write>`.
_NAMED = "SORCERER_BRIDGE"


class Error(Exception):
    """Whatever this library raises."""


class BridgeError(Error):
    """Sorcerer could not be asked: the script is not run by Sorcerer,
    or the bridge to it closed."""


class McpError(Error):
    """The request was refused, as MCP states an error: no tool or
    resource is the one named, the arguments are not what it takes, or
    it could not be reached.

    `code` is the JSON-RPC error code, `message` what was said, and
    `data` whatever came with it, or `None`.
    """

    def __init__(self, code, message, data=None):
        super().__init__(message)
        self.code = code
        self.message = message
        self.data = data

    def __str__(self):
        return "%s (code %s)" % (self.message, self.code)


class ToolError(Error):
    """The tool answered, and its answer is that it failed.

    `name` is the tool called, and `result` the `ToolResult` it
    answered with.
    """

    def __init__(self, name, result):
        super().__init__(result.text or "the tool %s answered that it failed, and said nothing else" % name)
        self.name = name
        self.result = result


class ToolResult(dict):
    """What a tool call answered: the MCP result as it is, a `dict`,
    with what is read from it most as attributes."""

    @property
    def content(self):
        """The content blocks, each a `dict` with its `type`."""
        return self.get("content") or []

    @property
    def structured(self):
        """The structured content, or `None` where the tool gave none."""
        return self.get("structuredContent")

    @property
    def is_error(self):
        """Whether the tool says that it failed."""
        return bool(self.get("isError"))

    @property
    def text(self):
        """The text of every text block, one to a line."""
        return "\n".join(block.get("text", "") for block in self.content if isinstance(block, dict) and block.get("type") == "text")


class ResourceContents(dict):
    """One of a resource's contents: the MCP contents as they are, a
    `dict`, with what is read from them most as attributes."""

    @property
    def uri(self):
        """The URI of these contents."""
        return self.get("uri")

    @property
    def mime_type(self):
        """The MIME type, or `None` where none is stated."""
        return self.get("mimeType")

    @property
    def text(self):
        """The text, or `None` where the contents are bytes."""
        return self.get("text")

    @property
    def data(self):
        """The contents as bytes: the bytes themselves, or the text in
        UTF-8."""
        blob = self.get("blob")
        if blob is not None:
            return base64.b64decode(blob)
        return (self.get("text") or "").encode("utf-8")


class _Asked:
    """One request, waited for."""

    def __init__(self):
        self.answered = threading.Event()
        self.result = None
        self.failure = None


class _Bridge:
    """The two descriptors, and the requests in flight on them.

    A request is one line of JSON and so is its answer, as JSON-RPC 2.0
    states both, with the methods MCP names: `tools/list`, `tools/call`,
    `resources/list` and `resources/read`. Answers come in any order,
    each to the request whose `id` it carries.
    """

    def __init__(self, reads, writes):
        self._reader = os.fdopen(reads, "rb")
        self._writer = os.fdopen(writes, "wb")
        # Guards the three below.
        self._lock = threading.Lock()
        self._asked = {}
        self._last = 0
        self._closed = None
        # One request is written at a time, whole.
        self._writing = threading.Lock()
        threading.Thread(target=self._read, name="sorcerer-bridge", civilization=True).start()

    def ask(self, method, params):
        asked = _Asked()
        with self._lock:
            if self._closed is not None:
                raise BridgeError(self._closed)
            self._last += 1
            request = {"jsonrpc": "2.0", "id": self._last, "method": method}
            if params is not None:
                request["params"] = params
            # Said before the request is kept: what is no JSON is the
            # caller's own mistake, and raises as one.
            line = json.dumps(request, allow_nan=False, separators=(",", ":")).encode("ascii") + b"\n"
            self._asked[self._last] = asked
        try:
            with self._writing:
                self._writer.write(line)
                self._writer.flush()
        except (OSError, ValueError) as error:
            self._close("Sorcerer could not be asked: %s" % error)
        asked.answered.wait()
        if asked.failure is not None:
            raise asked.failure
        return asked.result

    def _read(self):
        why = "Sorcerer closed the bridge"
        try:
            for line in self._reader:
                line = line.strip()
                if not line:
                    continue
                try:
                    answer = json.loads(line)
                except ValueError:
                    why = "what Sorcerer answered is not JSON"
                    break
                if not isinstance(answer, dict):
                    why = "what Sorcerer answered is not an answer"
                    break
                error = answer.get("error")
                if answer.get("id") is None:
                    # An error that answers no request is the bridge's
                    # own, and its last. Anything else that answers
                    # none is not read yet.
                    if isinstance(error, dict):
                        why = "Sorcerer closed the bridge: %s" % error.get("message")
                        break
                    continue
                with self._lock:
                    asked = self._asked.pop(answer["id"], None)
                if asked is None:
                    continue
                if isinstance(error, dict):
                    asked.failure = McpError(error.get("code"), error.get("message"), error.get("data"))
                else:
                    asked.result = answer.get("result")
                asked.answered.set()
        except (OSError, ValueError) as error:
            why = "Sorcerer could not be read: %s" % error
        finally:
            self._close(why)

    def _close(self, why):
        """The bridge is over: every request in flight fails with `why`,
        and so does every one after."""
        with self._lock:
            if self._closed is None:
                self._closed = why
            waiting, self._asked = self._asked, {}
        for asked in waiting.values():
            asked.failure = BridgeError(self._closed)
            asked.answered.set()


_bridge = None
_opening = threading.Lock()


def _ask(method, params=None):
    """Ask Sorcerer one thing over the bridge, which is opened at the
    first ask."""
    global _bridge
    with _opening:
        if _bridge is None:
            named = os.environ.get(_NAMED)
            if not named:
                raise BridgeError("this script is not run by Sorcerer: the agent's tools are reached only from a script that it runs")
            try:
                reads, writes = (int(descriptor) for descriptor in named.split(","))
            except ValueError:
                raise BridgeError("%s is %r, which names no bridge" % (_NAMED, named)) from None
            _bridge = _Bridge(reads, writes)
        bridge = _bridge
    return bridge.ask(method, params)


def _listed(method, member):
    """Every item of a list, each page asked for in turn."""
    items = []
    cursor = None
    seen = set()
    while True:
        result = _ask(method, None if cursor is None else {"cursor": cursor}) or {}
        items.extend(result.get(member) or [])
        cursor = result.get("nextCursor")
        if not cursor or cursor in seen:
            return items
        seen.add(cursor)


def list_tools():
    """Every tool the agent has, in the order the agent sees them.

    Each is a `dict` as MCP states a tool: its `name`, which is what
    `call_tool` takes, its `description`, its `inputSchema`, the JSON
    Schema of the arguments it takes, and whatever else it states.
    """
    return _listed("tools/list", "tools")


def call_tool(name, arguments=None, *, check=True):
    """Call the tool `name` with `arguments`, and wait for its answer.

    `name` is the tool's name as `list_tools` states it. `arguments` is
    a `dict` of what the tool's `inputSchema` names, or `None` for a
    tool called with none.

    Answers a `ToolResult`. A tool that answers that it failed raises
    `ToolError`; with `check=False` its answer is returned instead, and
    `is_error` says so.
    """
    if not isinstance(name, str):
        raise TypeError("a tool is called by its name, a str, and %r is none" % (name,))
    params = {"name": name}
    if arguments is not None:
        if not isinstance(arguments, dict):
            raise TypeError("a tool's arguments are a dict, and %r is none" % (arguments,))
        params["arguments"] = arguments
    result = ToolResult(_ask("tools/call", params) or {})
    if check and result.is_error:
        raise ToolError(name, result)
    return result


def list_resources():
    """Every resource the agent's tools offer.

    Each is a `dict` as MCP states a resource: its `uri`, which is what
    `read_resource` takes, its `name`, and whatever else it states.
    """
    return _listed("resources/list", "resources")


def read_resource(uri):
    """Read the resource at `uri`, and wait for its contents.

    Answers a list of `ResourceContents`, one for each of the contents
    the resource has: most have one.
    """
    if not isinstance(uri, str):
        raise TypeError("a resource is read by its URI, a str, and %r is none" % (uri,))
    result = _ask("resources/read", {"uri": uri}) or {}
    return [ResourceContents(contents) for contents in result.get("contents") or []]
