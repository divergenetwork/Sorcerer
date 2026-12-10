#!/bin/sh
# The image itself, tried: built, and then one script run by the built
# image's own launcher, which is to do what a script may and be refused
# what it may not.
#
#     sh scripts/image-check.sh
#
# `PODMAN` names the podman to use, as for `scripts/linux-check.sh`. The
# image is built as `localhost/sorcerer-check-image`, and not released.
set -eu

podman=${PODMAN:-podman}
root=$(cd "$(dirname "$0")/.." && pwd)
if command -v cygpath > /dev/null 2>&1; then
    root=$(cygpath -w "$root")
    export MSYS_NO_PATHCONV=1
fi

$podman build --quiet --tag localhost/sorcerer-check-image --file "$root/Sorcerer/Containerfile" "$root" > /dev/null
exec $podman run --rm \
    --cap-add SYS_ADMIN --device /dev/fuse \
    --volume "$root/scripts:/check:ro" \
    --entrypoint /bin/sh \
    localhost/sorcerer-check-image /check/image-check-inside.sh
