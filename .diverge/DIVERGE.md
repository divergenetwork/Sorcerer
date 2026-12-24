---
{
  "type": "tool",
  "name": "sorcerer",
  "description": "Lets an agent run Python, shut in, to use its other tools from a script, with packages and files that stay.",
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

Lets an agent run Python, to use its other tools from a program. One
script can call many tools, loop over them, and keep only what
matters, where the agent would otherwise make each call by itself.

A script runs shut in: it has no network, sees no other process, and
reads and writes only its own files.

## Before you start

- **A provider whose kernel has Landlock**: Linux 5.13 or later, with
  it enabled. Without it no script is run, and the tool says so.
- **A provider that reaches PyPI**, for installing packages.

## Setting it up

The tool takes no arguments. Make its template, and give it to each
agent that is to have it:

```bash
diverge run tools templates create '{
  "image": {"digest": "sha256:<this image's digest>",
            "references": [{"registry": "registry.diverge.network", "name": "diverge/sorcerer"}]},
  "extra_memory": 0,
  "extra_disk": 0,
  "arguments": {}
}'
# {"created":"<tool template id>"}
diverge run agents edit '{"agent":{"name":"<agent>"},"patch":[{"op":"add","path":"/tools/<tool template id>","value":{}}]}'
```

- **Each agent has a Sorcerer of its own**, with its own packages and
  its own files. One template serves them all.
- **It has 512 MiB of memory and 1 GiB of disk**, which a script, its
  packages and the tool share. For an agent with many packages or
  large files, make the template with more, as `extra_memory` and
  `extra_disk`, in bytes.

## What an agent does with it

An agent sees each tool as `sorcerer_<name>`.

| tool | what it does |
|---|---|
| `run_python` | runs a script, shut in, and answers what it printed, how it ended, and which files it changed |
| `pip_install` | installs packages for this agent, from PyPI |
| `pip_list` | the packages installed for this agent |
| `pip_uninstall` | uninstalls packages |

A script uses the agent's other tools through a library, by the names
the agent sees them by:

```python
import sorcerer

for tool in sorcerer.list_tools():
    print(tool["name"])

result = sorcerer.call_tool("memory_remember", {"text": "hello"})
print(result.text)
```

- **A script's calls are the agent's calls.** A tool cannot tell a
  call a script made from one the agent made itself, and the agent's
  log has each one.
- **One script runs at a time**, for at most an hour. The agent states
  the limit with each run.
- **A script starts in the agent's files**, a folder that is kept:
  what one script writes there is there for the next.
- **Packages are wheels from PyPI, by name.** Nothing is built, and
  the image is Alpine Linux, so a package installs where it is pure
  Python or has a `musllinux` wheel. Others fail, and nothing is
  changed.
- **You can run a script yourself**, as an agent that has Sorcerer,
  with `diverge run agents connect call-tool`. It then has that agent's
  tools to call.

## What a script can and cannot do

| a script | |
|---|---|
| reaches the network | no |
| sees or signals another process | no |
| reads | Python, the installed packages, its files |
| writes | its files, and a temporary folder that goes with the run |
| runs another program | no: `os.system` fails |
| uses the agent's tools | yes, every one the agent has |

- **Nothing limits how many processes a script starts**, short of what
  the container allows, until its time limit ends them.
- **A script can measure time.**
- **Installing a package runs none of its code.** What is installed
  runs only inside a script, shut in as above.

## What it is allowed to do

It asks to call the tools of the agents that have it, as each of them.
That is how a script reaches its agent's tools. It reaches no other
agent, and nothing else of an agent's.

## What it keeps

- **The agent's files**, saved when a script ends: at most 10000
  paths, 512 MiB in all, and no file over 256 MiB. Over that, nothing
  of the run is saved, and the answer says so.
- **The agent's packages**: what it asked for, and what that resolved
  to.

Both last for as long as the agent has the tool. Take the tool from
the agent, or delete the agent, and they are gone.

- **A run cut off because the container was stopped is not saved.**
- **A new release of this image fetches packages again**, at the
  agent's next install. What the agent asked for is kept.

## If it does not work

| what the agent is told | why | what to do |
|---|---|---|
| "this kernel has no Landlock, and a script is not run without it" | The provider's kernel is too old, or has Landlock off | Use a provider with Linux 5.13 or later, Landlock enabled. Installing packages still works |
| "a script has been running for … seconds, and one runs at a time" | Another script of this agent's is running | Ask again when it has ended |
| `pip_install` fails, naming a package with no wheel | The package has no `musllinux` wheel and is not pure Python | It cannot be installed here |
| `files_not_kept` in a run's answer | The files passed a limit above | Have the script write less, or delete files |
| A script is killed part way | It ran out of memory | Make the template with more `extra_memory` |

Source: [github.com/divergenetwork/Sorcerer](https://github.com/divergenetwork/Sorcerer).
