// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

// Some mail apps write the # of an invite as %23, and then the browser asks for a page of that name. This leads to the
// right page, which shows the invite.
"use strict";

const at = location.href.search(/%23\/?(dev(\/|%2F))?(room|dm)(\/|%2F)/i);
if (at > 0) location.replace(`/warble/#${location.href.slice(at + 3)}`);
