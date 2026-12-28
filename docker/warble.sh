#!/bin/sh
# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (C) The Warble Contributors

# Runs Warble as the user that PUID and PGID name, so that files on a NAS belong to the right one.
set -eu

run=/usr/local/lib/warble/warble-headless
export HOME=/tmp
umask "${UMASK:-022}"

# The container was started as some other user already, or root was asked for.
if [ "$(id -u)" != 0 ] || [ "${PUID:-1000}" = 0 ]; then
    exec "$run" "$@"
fi

user="${PUID:-1000}:${PGID:-1000}"
if [ "$(stat -c %u:%g "$WARBLE_DATA")" != "$user" ]; then
    chown -R "$user" "$WARBLE_DATA"
fi
# Bots belong to whoever writes them, so their folder only changes hands when Docker has just made it.
if [ "$(stat -c %u "$WARBLE_BOTS")" = 0 ] && [ -z "$(ls -A "$WARBLE_BOTS")" ]; then
    chown "$user" "$WARBLE_BOTS"
fi
exec setpriv --reuid "${user%:*}" --regid "${user#*:}" --clear-groups --no-new-privs "$run" "$@"
