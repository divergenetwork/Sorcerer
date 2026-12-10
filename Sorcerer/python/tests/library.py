"""What the library is held to, run by the bridge's own test against an
agent that is a fake: see `bridge.rs`. A failure is this script's
failure, with its traceback."""

import threading

import sorcerer

# A list is every page of it, in order.
tools = sorcerer.list_tools()
assert [tool["name"] for tool in tools] == ["echo", "fail"], tools
assert tools[0]["inputSchema"] == {"type": "object"}, tools

# A call answers what the tool answered.
result = sorcerer.call_tool("echo", {"said": "hello", "n": [1, 2.5, None, True], "ü": "é\n"})
assert isinstance(result, dict) and not result.is_error, result
assert result.structured == {"said": "hello", "n": [1, 2.5, None, True], "ü": "é\n"}, result
assert result.text == "echo\nhello", result.text
assert result.content[0] == {"type": "text", "text": "echo"}, result
assert sorcerer.call_tool("echo").structured == {}, "a call with no arguments"

# A tool that says it failed raises, unless it is not checked.
try:
    sorcerer.call_tool("fail", {})
except sorcerer.ToolError as error:
    assert error.name == "fail" and error.result.is_error and str(error) == "it failed", error
else:
    raise AssertionError("a failed call did not raise")
assert sorcerer.call_tool("fail", check=False).is_error

# A request that is refused raises what MCP said.
try:
    sorcerer.call_tool("missing")
except sorcerer.McpError as error:
    assert (error.code, error.message, error.data) == (-32602, "no tool is named missing", {"name": "missing"}), vars(error)
else:
    raise AssertionError("a refused call did not raise")

# What is no JSON is the caller's own mistake, and the bridge goes on.
for wrong in ({"x": object()}, {"x": float("nan")}):
    try:
        sorcerer.call_tool("echo", wrong)
    except (TypeError, ValueError):
        pass
    else:
        raise AssertionError("what is no JSON was sent")
for wrong in (lambda: sorcerer.call_tool(1), lambda: sorcerer.call_tool("echo", [1]), lambda: sorcerer.read_resource(None)):
    try:
        wrong()
    except TypeError:
        pass
    else:
        raise AssertionError("what is no request was sent")

# Resources.
resources = sorcerer.list_resources()
assert [resource["uri"] for resource in resources] == ["memo://a"], resources
contents = sorcerer.read_resource("memo://a")
assert len(contents) == 2, contents
assert (contents[0].uri, contents[0].mime_type, contents[0].text, contents[0].data) == ("memo://a", "text/plain", "héllo", "héllo".encode()), contents[0]
assert (contents[1].text, contents[1].data) == (None, b"\x00\x01\xff"), contents[1]
try:
    sorcerer.read_resource("memo://none")
except sorcerer.McpError as error:
    assert error.code == -32002, vars(error)
else:
    raise AssertionError("a resource that is not there was read")

# Several at once, each answered with its own, whatever order they are
# answered in: the first asked waits longest.
answers = {}


def one(number):
    answers[number] = sorcerer.call_tool("echo", {"said": str(number), "wait": (8 - number) * 20}).structured["said"]


threads = [threading.Thread(target=one, args=(number,)) for number in range(8)]
for thread in threads:
    thread.start()
for thread in threads:
    thread.join()
assert answers == {number: str(number) for number in range(8)}, answers

# A large answer, whole.
large = sorcerer.call_tool("echo", {"said": "x" * 300000}).structured["said"]
assert large == "x" * 300000, len(large)

print("the script's own output is not the bridge's")
