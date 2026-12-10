# What the Linux check runs in: the image's own build stage, with the
# Python and pip the image runs, a Postgres for the tests of the
# stores, and clippy.
#
# Built by `scripts/linux-check.sh`, and not released.

FROM docker.io/library/rust:1.98.0-alpine3.24@sha256:a10e64dd139b7387337c7fbe8aca31b959b57b2fd4c8ae20a02cf1d6ea424dce

RUN apk add --no-cache build-base python3 py3-pip postgresql18 \
    && rustup component add clippy
