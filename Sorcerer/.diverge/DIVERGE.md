---
{
  "type": "tool",
  "name": "sorcerer",
  "description": "A tool an agent runs Python with, shut in, to use its other tools from a script, with packages and files that stay.",
  "schema": {
    "$schema": "https://json-schema.org/draft/2020-12/schema",
    "title": "Arguments",
    "description": "The arguments a tool of this image is made with: none.",
    "type": "object",
    "additionalProperties": false
  },
  "memory": 536870912,
  "disk": 1073741824,
  "mode": "lazy",
  "scope": "instance"
}
---
# Sorcerer

The tool an agent runs Python with, to use its other tools from a
program. Source:
[github.com/divergenetwork/Sorcerer](https://github.com/divergenetwork/Sorcerer).

An agent writes a script and `run_python` runs it. The script uses the
agent's other tools through a library, [`sorcerer`](#the-library), so
one call can make many, loop over them, and keep only what matters.
It imports what `pip_install` installed, and writes in a folder of
[files](#the-agents-files) that is kept from one run to the next.

**A script runs shut in**: no network, no other process, no file but
what it is given. See [what confines a script](#what-confines-a-script).

Each agent has a Sorcerer of its own. The image's `scope` is
`instance`: declared by an agent's image, it is that agent's alone,
and so are its packages and its files.

## Arguments

```json
{}
```

It takes none, and no credential.

## Tools

| tool | what it does |
|---|---|
| `run_python` | runs a script, shut in, and answers what it wrote |
| `pip_install` | installs packages for this agent, from PyPI |
| `pip_list` | the packages installed for this agent |
| `pip_uninstall` | uninstalls packages, all of them or none |

### `run_python`

```json
{ "code": "import sorcerer\nprint(len(sorcerer.list_tools()))", "timeout_seconds": 60 }
```

```json
{ "file": "tools/report.py", "arguments": ["2026-12"], "timeout_seconds": 600 }
```

- **The script is `code`, its source, or `file`**, the path of a
  script among the agent's files. One of them, and not both.
- **`arguments`** are what the script finds as `sys.argv[1:]`.
- **`timeout_seconds` is required**, from 1 to 3600. A script still
  running then is ended, with everything it started, and the answer
  says `timed_out`.
- **It starts in the agent's files**, and has no input.
- **It answers how the script ended**: `exit_code`, 0 where it ended
  well, or `timed_out`. A script that fails is an answer too, with its
  traceback in `output`. One that a signal ended has 128 and the
  signal's number.
- **`output`** is what the script printed and what it wrote of its
  errors, together, in the order written. Of more than 30000 bytes the
  first 10000 and the last 20000 are answered, and `output_cut_bytes`
  says how many are not.
- **`files`** is what the run `added`, `changed` and `removed` among
  the agent's files, each by its path. The answer follows the saving
  of them. Where they could not be saved, `files_not_kept` says why,
  in the place of `files`.
- **One script runs at a time.** A `run_python`, a `pip_install` or a
  `pip_uninstall` called while one runs is refused at once, and never
  waits: a script may itself be what calls, and would wait for itself.
- **A caller that is no agent**, a person through the daemon, may run
  a script. It has no tools: what the library asks for raises.

### `pip_install`

```json
{ "packages": ["requests", "numpy>=2,<3", "httpx[http2]"], "upgrade": false }
```

- **`packages`** are requirements as pip writes them: a name, with
  optional extras and an optional version.
- **Only a package named on the index is installed.** A URL, a path to
  a file, an option, a direct reference and a marker are refused.
- **Only wheels are installed, and nothing is built.** Installing a
  wheel runs none of the package's code. The image is Alpine Linux, so
  a package installs where it has a `musllinux` wheel, or is pure
  Python. One with neither fails, and nothing is changed.
- **Everything this agent ever asked for is resolved together**,
  against what is installed. A package installed before is not broken
  by one installed now, and a version that is installed and still
  allowed is kept.
- **`upgrade`** moves the named packages to the newest version every
  requirement allows, and holds every other package where it is.
- **It answers once what was installed is kept.** `added` are the
  packages newly installed, what the named ones require among them;
  `changed` the ones moved to another version, each with `from` and
  `to`.

### `pip_list`

```json
{ "after": "idna", "count": 50 }
```

- It lists **this agent's packages**, and no other's, as `packages`.
- Each has its `name`, its `version`, and `requested`: whether this
  agent asked for it, or it came because another package requires it.
  One that was asked for has `requirement`, what it was asked for by.
- They are in the order of their names. A name is the same however it
  is written: `Typing_Extensions` and `typing.extensions` are
  `typing-extensions`.
- `count` is how many to answer at most, 50 where absent. `more_after`
  says there are more: `after` the last `name` answered asks for the
  next page. `before` asks for the page that ends just before a name.

### `pip_uninstall`

```json
{ "packages": ["requests"] }
```

- **It is all or nothing.** Every name is checked before anything is
  removed. Where one is not installed, or is still required by a
  package that stays, nothing is uninstalled, and the error says which
  and what requires it.
- **It removes what is no longer needed.** A package that only the
  uninstalled ones required goes with them.
- **It answers once that is kept.** `removed` is every package that was
  removed.

## The library

A script imports `sorcerer`, and uses the tools of the agent that ran
it, by the names that agent sees them by:

```python
import sorcerer

for tool in sorcerer.list_tools():
    print(tool["name"])

result = sorcerer.call_tool("memory_remember", {"text": "hello"})
print(result.text, result.structured)

for resource in sorcerer.list_resources():
    for contents in sorcerer.read_resource(resource["uri"]):
        print(contents.uri, contents.mime_type, len(contents.data))
```

| function | what it answers |
|---|---|
| `list_tools()` | every tool, each a `dict` as MCP states a tool |
| `call_tool(name, arguments=None, check=True)` | a `ToolResult` |
| `list_resources()` | every resource, each a `dict` as MCP states one |
| `read_resource(uri)` | a list of `ResourceContents` |

- **A list is whole.** Every page is asked for, and the items are
  answered as one list.
- **A `ToolResult` is the MCP result, a `dict`**, with `content`,
  `structured`, `is_error`, and `text`, the text of every text block.
- **A `ResourceContents` is the MCP contents, a `dict`**, with `uri`,
  `mime_type`, `text`, and `data`, the contents as bytes.
- **A call that fails raises.** `ToolError` where the tool answered
  that it failed, unless `check=False`; `McpError`, with a `code`, a
  `message` and `data`, where the request was refused; `BridgeError`
  where Sorcerer could not be asked. All three are `sorcerer.Error`.
- **Nothing has a deadline.** A call waits for its answer however long
  the tool takes.
- **Several may be in flight at once**, from several threads.
- **A tool cannot tell a call a script made from one the agent
  made**: it is made as the agent, in the agent's own session.
- **It is used from the script's own process.** A process the script
  starts has no way to the tools.
- **Notifications are not carried yet.**

## The agent's files

A script starts in one folder, `/sorcerer/files`, and that folder is
the agent's own: what a script writes there is there for the next.

- **It is the only place a script writes that is kept.** What it writes
  in the folder for what is temporary, where `tempfile` writes, goes
  with the run.
- **It is saved when a script has ended**, in the instance's database:
  each file's bytes once, with every path, mode and symbolic link.
  Only what changed is read.
- **It is made again at every start**, from what was saved. A
  container's disk is new each time.
- **A link is kept as a link**, whatever it points at, and is never
  followed.
- **There is a most that is kept**: 10000 paths, of 512 MiB in all,
  and no file larger than 256 MiB. Over that, nothing of the run is
  saved, and the answer says so.
- **A run that the container's stop cuts off is not saved.** A stop
  gives no notice. A run is not cut off by an idle stop: a call in
  flight holds the tool up.

## What confines a script

The proxy beside this tool answers on the container's loopback to
anyone there, and the image's database holds the wheels every agent
installs. So a script is run where it reaches none of that. Each layer
is put on, or the script is not run:

| layer | what it gives |
|---|---|
| a new network namespace | no network: no loopback, no proxy, no internet |
| new process and IPC namespaces | no other process to see or signal; when the run ends or is ended, everything it started ends with it |
| the account `script` | no capability, and no way to another account |
| Landlock | it reads Python, the installed packages and the library; it writes its files, its temporary folder and `/dev/shm`; nothing else in the container |
| seccomp | no namespace, no mount, no tracing, no kernel keys, no `io_uring`, no socket but a Unix one |
| limits | no file over 256 MiB; where memory runs out, the script is what the kernel ends |

What it does not give:

- **No program but Python runs, and that is not the wall.** The
  image's shell and its other programs are not a script's to read or
  run, so `os.system` fails. A script can still load code of its own,
  and what holds it is the table above.
- **Nothing limits how many processes it starts** short of the
  container's own allowance, until its time limit ends them.
- **It can measure time**, and so whatever a processor's timing gives
  away.
- **A kernel with no Landlock runs no script.** `run_python` says so,
  and the pip tools work all the same. Landlock is in Linux 5.13 and
  later, where it is enabled.

What is installed is run only there. pip itself is run by the image's
Python and never by the environment's, so a package runs nothing as it
is installed, and nothing as this tool.

## What it keeps

- **The wheels, in the image's database**: the file each package was
  installed from, once, by the SHA-256 of its bytes. Every Sorcerer of
  this image shares them, so a wheel one agent installed is not fetched
  again for another. A wheel is never deleted: it goes with the
  image's database.
- **What this agent has, in the instance's database**: what it asked
  for, and the exact packages that resolved to. No Sorcerer reads or
  changes another's. It goes with the agent, or the tool, it is of.
- **The agent's files, in the instance's database** too: see
  [the agent's files](#the-agents-files).

A container's disk is new at every start, so nothing is kept there.
At each start the packages are unpacked again, from the two databases,
into an environment of their own at `/sorcerer/env`, and the files are
written out again. A call that needs either waits for that; `pip_list`
does not.

- **A new release of this tool starts with no wheels.** The image's
  database is the image's. What each agent asked for is its instance's
  and stays, and its wheels are fetched again at its next install.

## What it needs

512 MiB of memory and 1 GiB of disk, and the network: `pip_install`
reaches PyPI. A script, its packages and this tool share them. An
agent with many packages, large ones or large files is given more by
its template, with `extra_memory` and `extra_disk`.

Of the provider, what every Diverge container has: root, and
`CAP_SYS_ADMIN`, which is what makes the namespaces a script is shut
in. And a kernel with Landlock.

Of the daemon, one grant: `connect` over the agents it is attached to.

```json
{ "agents": { "actions": ["connect"], "within": "attached" } }
```

It is how a script reaches the tools of the agent that ran it, as
that agent. It reaches no agent the tool is not attached to, and
nothing else of an agent's.
