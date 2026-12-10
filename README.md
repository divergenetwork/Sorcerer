# Sorcerer

Programmatic tool invocation for
[Diverge](https://github.com/divergenetwork/Diverge): the tool an agent
runs Python with, to use its other tools from a program.

| | |
|---|---|
| **Image** | [`registry.diverge.network/diverge/sorcerer`](https://diverge.network/registry/diverge/sorcerer) |
| **Folder** | [`Sorcerer`](Sorcerer) |
| **Document** | [`Sorcerer/.diverge/DIVERGE.md`](Sorcerer/.diverge/DIVERGE.md) |

For now it installs the packages a program will import, and runs
nothing yet. The library a program will use is written, as
[`Sorcerer/python/sorcerer`](Sorcerer/python/sorcerer): `list_tools`,
`call_tool`, `list_resources` and `read_resource`, over the tools of
the agent that ran the program. `pip_install` installs packages from PyPI for the agent
that asks, `pip_list` lists that agent's packages, and `pip_uninstall`
removes some, all of them or none.

Each agent has a Sorcerer of its own. The wheels are kept once, in the
image's database, for every agent that installs them; what one agent
has is kept in its instance's database, and is that agent's alone. A
container's disk is new at every start, so the packages are unpacked
again from the two at each.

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
  agent that is a fake.

The tool runs on Linux, and what confines a script compiles nowhere
else. `scripts/linux-check.sh` runs clippy and every test, the three
kinds above among them, in a container made as the provider makes the
tool's:

```sh
sh scripts/linux-check.sh
```

## Releasing

By hand: Actions, `release sorcerer`, Run workflow. The image's version
is the `version` of `Sorcerer/Cargo.toml`.

## License

[MIT](LICENSE), © Objective Artificial Intelligence, Inc.
