# syntax=docker/dockerfile:1
# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (C) The Warble Contributors
#
# Warble without a window, for bots on a machine that stays on. Build it from the top folder:
#   docker build -f docker/Dockerfile -t warble .

FROM rust:1.101-slim-trixie@sha256:80ef3a39857119e38e07dec5b547e64e0834a0454a94786fd3b4addf82d18f97 AS build
RUN apt-get update && apt-get install -y --no-install-recommends cmake g++ make perl
WORKDIR /src
COPY . .
ARG TARGETARCH WARBLE_CHANNEL WARBLE_BUILD WARBLE_VERSION
RUN --mount=type=cache,target=/usr/local/cargo/registry --mount=type=cache,target=/target \
    CARGO_TARGET_DIR=/target cargo build --release --locked -p warble-headless \
    && install -D -s /target/release/warble-headless /out/$TARGETARCH/warble-headless

# Bots are most often written in Python or JavaScript, so both are here.
FROM node:26-trixie-slim@sha256:a74d637856659a6f5bb7e8e815a0c9c0be1901711ae0d0279c1e8a53e8d0c27e
LABEL org.opencontainers.image.title="Warble" \
      org.opencontainers.image.description="Runs your Warble bot. No web page needed. You manage it from Warble on your PC." \
      org.opencontainers.image.source="https://github.com/pjs/warble" \
      org.opencontainers.image.licenses="GPL-3.0-or-later"
RUN apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates python3 python3-pip python3-venv tini \
    && rm -rf /var/lib/apt/lists/*
ARG TARGETARCH
COPY --from=build /out/$TARGETARCH/warble-headless /usr/local/lib/warble/
COPY --chmod=755 docker/warble.sh /usr/local/bin/warble
COPY LICENSE APP-STORE-EXCEPTION.md /usr/share/doc/warble/
ENV WARBLE_DATA=/data WARBLE_BOTS=/bots
RUN mkdir /data /bots
VOLUME /data
WORKDIR /bots
ENTRYPOINT ["tini", "--", "warble"]
