#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (C) The Warble Contributors

# Gets a machine of GitHub's ready to build Warble: `setup.sh [part of the Rust toolchain]...`. The version of Rust is in
# RUSTUP_TOOLCHAIN.
set -euo pipefail

rustup toolchain install "$RUSTUP_TOOLCHAIN" --profile minimal
for part in "$@"; do rustup component add "$part"; done

case "$RUNNER_OS" in
Linux)
    sudo apt-get update -q
    sudo apt-get install -y -q --no-install-recommends clang cmake nasm pkg-config dpkg-dev squashfs-tools zstd \
        libasound2-dev libdbus-1-dev libpipewire-0.3-dev libudev-dev libwayland-dev
    ;;
macOS)
    # Homebrew builds everything from its source on a Mac with an Intel chip, so it only gets what isn't there.
    for tool in nasm zstd; do command -v "$tool" || HOMEBREW_NO_AUTO_UPDATE=1 brew install "$tool"; done
    ;;
Windows)
    # It is only for x86 code.
    if [ "$RUNNER_ARCH" = X64 ]; then
        choco install nasm --yes --no-progress
        echo 'C:\Program Files\NASM' >>"$GITHUB_PATH"
    fi
    # The Perl that comes with Git lacks what OpenSSL needs to be built.
    echo 'OPENSSL_SRC_PERL=C:\Strawberry\perl\bin\perl.exe' >>"$GITHUB_ENV"
    ;;
esac
