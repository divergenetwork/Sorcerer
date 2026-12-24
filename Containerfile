# Sorcerer's image: a musl binary on Alpine, beside the Python it runs
# pip and an agent's scripts with.
#
# The container proxy is NOT in this image. The provider puts it beside
# the program at run time.
#
# Build from the repository's root, which is the context, and is the
# crate's own folder:
#
#     podman build -f Containerfile .
#
# The Diverge SDK comes from crates.io, and Python from Alpine's own
# packages, so the build needs the network and nothing else beside the
# repository.
#
# Base images are pinned by digest, so the same source builds the same
# image. Change them deliberately.

# rust:1.98.0-alpine3.24: the musl toolchain is the image's default
# target, so what it builds runs on the Alpine below.
FROM docker.io/library/rust:1.98.0-alpine3.24@sha256:a10e64dd139b7387337c7fbe8aca31b959b57b2fd4c8ae20a02cf1d6ea424dce AS build

# A C toolchain, for any dependency that compiles C.
RUN apk add --no-cache build-base

WORKDIR /build

COPY Cargo.toml Cargo.lock ./
COPY src src
COPY .diverge .diverge

RUN cargo build --release --locked -p sorcerer

# alpine:latest, by digest.
FROM docker.io/library/alpine@sha256:28bd5fe8b56d1bd048e5babf5b10710ebe0bae67db86916198a6eec434943f8b

# Python, and the pip that installs what an agent asks for. Both are
# Alpine's own packages, so what is installed is built for musl: a
# package from PyPI installs here where it has a `musllinux` wheel, or
# is pure Python.
RUN apk add --no-cache python3 py3-pip

# The account a script runs as: one with nothing. Its numbers are the
# program's own, `ACCOUNT` in `state.rs`.
RUN addgroup -g 61234 script \
    && adduser -D -H -u 61234 -G script -h /sorcerer/files -s /sbin/nologin script

COPY --from=build /build/target/release/sorcerer /usr/local/bin/sorcerer

# What a script is started with, `run.py`, and the library it imports
# to use its agent's tools, `sorcerer`. They are beside no package an
# agent installs: a script is run with this folder on its path, before
# the environment's own. They are root's, and a script may only read
# them.
COPY python/run.py /usr/local/lib/sorcerer/run.py
COPY python/sorcerer /usr/local/lib/sorcerer/sorcerer

# What the image says of itself: its type, its name, the schema of its
# arguments, what it needs, and its icons, read by the registry when the
# image is pushed. Copied from the source, the same bytes on every
# platform.
COPY .diverge /.diverge

# The program's own server, on the loopback: 8080, or whatever `PORT`
# names. Nothing is exposed: the proxy is the only thing that dials
# it, and it is beside it.

ENTRYPOINT ["/usr/local/bin/sorcerer"]
