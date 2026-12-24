# Releasing

This repository's image is released by hand, from GitHub Actions, to `registry.diverge.network/diverge/sorcerer`. A release builds `linux/amd64` and `linux/arm64` on GitHub's own runners, tags the image with its version and with `latest`, and states at the registry the version of Diverge it is built for and the commit it is built from.

Nothing is built or signed on your own machine. You need write access to this repository, to push and to run its workflows, and `git` and `cargo` to prepare a version. The workflows sign in to the registry as this repository, and hold no secret.

## The image

| image | its `version` | workflow |
|---|---|---|
| [`registry.diverge.network/diverge/sorcerer`](https://diverge.network/registry/diverge/sorcerer) | `Cargo.toml` | **release sorcerer** (`.github/workflows/release-sorcerer.yml`) |

## A version

1. **Raise `version`** in `Cargo.toml`. A version is never released twice for different code: a change is a new version.
2. **For a new release of Diverge**, set `diverge-sdk` in `Cargo.toml` to that release. It is the version of Diverge the image is stated as built for, and must name one exact version.
3. **Bring `Cargo.lock` along**: `cargo update -p diverge-sdk` where the SDK changed, or `cargo check` where only a version did. The build is `--locked`, and fails on a `Cargo.lock` that is behind.
4. **Commit `Cargo.toml` and `Cargo.lock` together, and push** to `main`.
5. **Release it**, below.

## Running a release

On GitHub: **Actions**, the image's workflow, **Run workflow**, on `main`. Or, with the GitHub CLI:

```bash
gh workflow run release-sorcerer.yml --ref main
```

A release is of the commit it is run on: push first. When it finishes, the registry has the image under its version:

```bash
curl -sS https://registry.diverge.network/namespaces/diverge/repositories/sorcerer/tags/<version>
# {"name":"<version>","digest":"sha256:…","diverge_version":"…","github_source":{"repository":"…","commit":"…"},…}
```

The `digest` is the image, every platform of it: what a Diverge template names. The run's summary on GitHub shows it too.

## When a release fails

- **At its first job, saying the registry would not take a push**: the registry repository is missing, or does not list this GitHub repository as a publisher. That is set up once, by the namespace's owner.
- **At the build, on `Cargo.lock`**: it is behind `Cargo.toml`. Step 3 of [A version](#a-version), commit, and run again.
- **At its last step**: the image is published and tagged, but the version of Diverge and the source are not stated. The message says why: a version of Diverge not released yet, or a repository or commit GitHub does not show publicly. Fix it, and run the release again.

A version released again takes its tag, and `latest`, and may have a new digest.
