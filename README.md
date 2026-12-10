# Sorcerer

Programmatic tool invocation for
[Diverge](https://github.com/divergenetwork/Diverge): the tool an agent
runs Python with, to use its other tools from a program.

| | |
|---|---|
| **Image** | [`registry.diverge.network/diverge/sorcerer`](https://diverge.network/registry/diverge/sorcerer) |
| **Folder** | [`Sorcerer`](Sorcerer) |
| **Document** | [`Sorcerer/.diverge/DIVERGE.md`](Sorcerer/.diverge/DIVERGE.md) |

`run_python` runs a script an agent wrote. The script uses the agent's
other tools through a library, `sorcerer`: `list_tools`, `call_tool`,
`list_resources` and `read_resource`. It imports what `pip_install`
installed, and writes in a folder of files that is kept.

A script runs shut in: a new network, process and IPC namespace, an
account with nothing, Landlock and seccomp. It has no network, sees no
other process, and reads and writes only what it is given. The
[document](Sorcerer/.diverge/DIVERGE.md) says what each layer gives and
what none of them does.

Each agent has a Sorcerer of its own. The wheels are kept once, in the
image's database, for every agent that installs them; what one agent
has, and its files, are kept in its instance's database, and are that
agent's alone. A container's disk is new at every start, so both are
written out again at each.

| folder | what is in it |
|---|---|
| [`Sorcerer/src`](Sorcerer/src) | the tool: the server, pip, the files, the launcher that shuts a script in |
| [`Sorcerer/python`](Sorcerer/python) | what a script is started with, and the `sorcerer` library |
| [`scripts`](scripts) | the check, on Linux |

## Building and testing

```sh
cargo test --locked
podman build -f Sorcerer/Containerfile .
```

Three kinds of test run only where they are asked for:

- `SORCERER_TEST_POSTGRES`, the URL of a Postgres server whose
  `postgres` database may be used to make others, as
  `postgres://user@127.0.0.1:5432`, runs the tests of the two stores.
- `SORCERER_TEST_PIP`, a Python that has pip, beside it, runs the whole
  of an install, a list, an uninstall and an unpacking against the real
  index.
- `SORCERER_TEST_PYTHON`, a Python, runs the library itself against an
  agent that is a fake, and with `SORCERER_TEST_POSTGRES` the whole of
  a run.

The tool runs on Linux, and what confines a script compiles nowhere
else: anywhere else the tests run a script as it is. So
`scripts/linux-check.sh` runs clippy and every test, the three kinds
above among them, in a container made as the provider makes the
tool's, where a script is shut in for real and tries what it is to be
refused:

```sh
sh scripts/linux-check.sh
```

## Releasing

By hand: Actions, `release sorcerer`, Run workflow. The image's version
is the `version` of `Sorcerer/Cargo.toml`.

## License

[MIT](LICENSE), © Objective Artificial Intelligence, Inc.
