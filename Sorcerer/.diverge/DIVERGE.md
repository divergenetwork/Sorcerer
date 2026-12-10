---
{
  "type": "tool",
  "name": "sorcerer",
  "description": "A tool an agent runs Python with, to use its other tools from a program. For now it installs the packages a program imports.",
  "schema": {
    "$schema": "https://json-schema.org/draft/2020-12/schema",
    "title": "Arguments",
    "description": "The arguments a tool of this image is made with: none.",
    "type": "object",
    "additionalProperties": false
  },
  "memory": 268435456,
  "disk": 1073741824,
  "mode": "lazy",
  "scope": "instance"
}
---
# Sorcerer

The tool an agent runs Python with, to use its other tools from a
program. Source:
[github.com/divergenetwork/Sorcerer](https://github.com/divergenetwork/Sorcerer).

**For now it installs packages**, and runs nothing yet: an agent
installs what its programs will import, and that stays installed for
it.

Each agent has a Sorcerer of its own. The image's `scope` is
`instance`: declared by an agent's image, it is that agent's alone,
and so are its packages.

## Arguments

```json
{}
```

It takes none, and no credential.

## Tools

| tool | what it does |
|---|---|
| `pip_install` | installs packages for this agent, from PyPI |
| `pip_list` | the packages installed for this agent |
| `pip_uninstall` | uninstalls packages, all of them or none |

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

## What it keeps

- **The wheels, in the image's database**: the file each package was
  installed from, once, by the SHA-256 of its bytes. Every Sorcerer of
  this image shares them, so a wheel one agent installed is not fetched
  again for another. A wheel is never deleted: it goes with the
  image's database.
- **What this agent has, in the instance's database**: what it asked
  for, and the exact packages that resolved to. No Sorcerer reads or
  changes another's. It goes with the agent, or the tool, it is of.

A container's disk is new at every start, so nothing is kept there.
At each start the packages are unpacked again, from the two databases,
into an environment of their own at `/sorcerer/env`. A call that needs
the environment waits for that; `pip_list` does not.

- **A new release of this tool starts with no wheels.** The image's
  database is the image's. What each agent asked for is its instance's
  and stays, and its wheels are fetched again at its next install.

## What it needs

256 MiB of memory and 1 GiB of disk, and the network: it reaches PyPI.
An agent with many packages, or large ones, is given more by its
template, with `extra_memory` and `extra_disk`.

Of the daemon, one grant: `connect` over the agents it is attached to.

```json
{ "agents": { "actions": ["connect"], "within": "attached" } }
```

It is how a program will reach the tools of the agent that ran it, as
that agent. It reaches no agent the tool is not attached to, and
nothing else of an agent's.
