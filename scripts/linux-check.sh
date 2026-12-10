#!/bin/sh
# The check, on Linux: clippy and every test, in a container made as
# the provider makes the tool's, with the same capabilities, so that
# what confines a script is compiled and is tried for real.
#
#     sh scripts/linux-check.sh
#
# `PODMAN` names the podman to use, with whatever it takes to reach a
# machine: `PODMAN="podman --connection some-machine-root"`. It is to
# be rootful, as the provider's is.
#
# The first run builds the check's image and fills two volumes, with
# what cargo fetched and what it built. They are kept between runs:
# `sorcerer-check`, `sorcerer-check-registry`, `sorcerer-check-target`.
set -eu

podman=${PODMAN:-podman}
root=$(cd "$(dirname "$0")/.." && pwd)
# On Windows the paths are Windows's, and are not to be rewritten.
if command -v cygpath > /dev/null 2>&1; then
    root=$(cygpath -w "$root")
    export MSYS_NO_PATHCONV=1
fi

$podman build --quiet --tag sorcerer-check --file "$root/scripts/check.Containerfile" "$root/scripts" > /dev/null
exec $podman run --rm \
    --cap-add SYS_ADMIN --device /dev/fuse \
    --volume "$root:/src:ro" \
    --volume sorcerer-check-registry:/usr/local/cargo/registry \
    --volume sorcerer-check-target:/target \
    --env CARGO_TARGET_DIR=/target \
    sorcerer-check sh /src/scripts/linux-check-inside.sh "$@"
