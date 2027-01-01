#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (C) The Warble Contributors

# In which way can a test on GitHub's Mac make the system trust a web of its own? It tries each of them for itself.
set -uo pipefail
cd "$(mktemp -d)"
openssl=${OPENSSL:-openssl}
try() {
    name=$1
    shift
    "$openssl" req -x509 -newkey ec -pkeyopt ec_paramgen_curve:P-256 -noenc -keyout "$name.key" -out "$name.pem" -days 2 \
        -subj "/CN=Warble Test $name" -addext keyUsage=critical,keyCertSign 2>/dev/null
    echo "== $name"
    perl -e 'alarm 20; exec @ARGV' "$@" "$name.pem" </dev/null
    echo "ended with $?"
    security verify-cert -c "$name.pem" -p basic
}
sudo -n true && echo "may use sudo"
try rights sudo security authorizationdb write com.apple.trust-settings.admin allow
try admin sudo security add-trusted-cert -d -r trustRoot -k /Library/Keychains/System.keychain
try user security add-trusted-cert -r trustRoot -k "$HOME/Library/Keychains/login.keychain-db"
try root sudo security add-trusted-cert -r trustRoot -k /Library/Keychains/System.keychain
sudo security authorizationdb read com.apple.trust-settings.admin
