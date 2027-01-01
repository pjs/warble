// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

// Shows an invite or a direct message link and hands it to Warble. All of it happens on this computer: the part of the
// address after the # never reaches a server, and this page loads nothing from anywhere else. Only this tab keeps the link.
"use strict";

const $ = (id) => document.getElementById(id);

/** Reads what the link says about itself: a room's name and who made the link, or a person's name. */
function read(kind, code) {
  const text = atob(code.replace(/-/g, "+").replace(/_/g, "/"));
  const bytes = Uint8Array.from(text, (c) => c.charCodeAt(0));
  let at = 1;
  const part = () => {
    let size = 0;
    for (let shift = 0; ; shift += 7) {
      const b = bytes[at++];
      size |= (b & 127) << shift;
      if (!(b & 128)) break;
      if (shift > 14) throw new Error("not a link");
    }
    const found = bytes.subarray(at, at + size);
    at += size;
    if (at > bytes.length) throw new Error("not a link");
    return found;
  };
  // Names come from whoever made the link, so anything that could disguise them goes.
  const name = () =>
    new TextDecoder("utf-8", { fatal: true })
      .decode(part())
      .replace(/[\p{C}\p{Zl}\p{Zp}]/gu, "")
      .trim()
      .slice(0, 60);
  if (bytes[0] !== 1) throw new Error("from another version");
  part();
  return kind === "room" ? { room: name(), by: name() } : { by: name() };
}

/** What fits this computer: its download comes first, and an invite shows only that one. */
function sort() {
  const says = navigator.userAgentData?.platform || navigator.platform || "";
  const phone = /android|iphone|ipad/i.test(navigator.userAgent);
  const system = /win/i.test(says) ? "windows" : /mac/i.test(says) ? "macos" : /linux/i.test(says) ? "linux" : "";
  const mine = document.querySelectorAll(`[data-for="${phone ? "" : system}"]`);
  for (const e of mine) {
    if (e.matches("[data-only]")) e.hidden = false;
    if (e.matches(".downloads *")) e.parentElement.prepend(e);
    if (e.matches("details")) e.open = true;
    if (e.matches("a[data-only]")) e.addEventListener("click", () => got(e));
  }
  $("phone").hidden = !phone;
  $("open").hidden = $("new").parentElement.hidden = phone;
}

/** Once the download has started, the page says what comes next. */
function got(button) {
  $("new").textContent = "Installed it?";
  $("then").textContent = `Come back to this page and press ${$("open").textContent}.`;
  if (!dev) button.lastChild.textContent = "Download again";
}

/**
 * On a Windows PC with an ARM chip, the button is for that version. For Linux there is none, so the page says that.
 * Not every browser says which chip it has.
 */
async function arm() {
  const about = await navigator.userAgentData?.getHighEntropyValues(["architecture"]);
  if (about?.architecture !== "arm" && !/arm|aarch64/i.test(navigator.platform)) return;
  const system = about?.platform || navigator.platform;
  if (/^win/i.test(system) && !dev) {
    for (const b of document.querySelectorAll('a[data-for="windows"]')) b.href = $("arm").href;
  }
  $("chip").hidden = !/^linux/i.test(system);
}

/** The invite that this tab has open, as it was in the address. */
let mine = "";
/** Whether it is from the nightly, which has links of its own and is on GitHub's list of releases. */
let dev = false;

/**
 * The link in an address, without what chat and mail apps put into it or behind it: a full stop, a bracket, a tracker, or
 * marks that nobody sees. Some also write its signs as %XX, or two dashes as a long one.
 */
function tidy(hash) {
  let text = hash;
  try {
    text = decodeURIComponent(hash);
  } catch {
    // It has a % of its own.
  }
  text = text
    .replace(/\p{Cf}/gu, "")
    .replace(/\u2014/g, "--")
    .replace(/[\u2010\u2011\u2212]/g, "-");
  const m = /^#+\/?(dev\/)?(room|dm)\/([\w-]{8,8000})/i.exec(text);
  return m ? `#${(m[1] || "").toLowerCase()}${m[2].toLowerCase()}/${m[3]}` : "";
}

function show() {
  const invite = /^#(dev\/)?(room|dm)\/([\w-]{8,8000})$/;
  // Once it is out of the address, the tab still knows it, so that the page can be loaded again. That goes for every place
  // on the page that a link leads to as well.
  const here = tidy(location.hash);
  const hash = here || history.state?.invite || mine;
  const m = invite.exec(hash);
  if (!m) return;
  const [, nightly, kind, code] = m;
  const link = location.href.split("#")[0] + hash;
  // Whoever looks at the screen later doesn't get in with it. The browser may still have it in its list of visited pages.
  history.replaceState({ invite: hash }, "", here ? location.pathname : location.href);
  if (hash === mine) return;
  mine = hash;
  let says = {};
  try {
    says = read(kind, code);
  } catch {
    // Warble says more about a link that can't be read.
  }
  const { room, by } = says;
  if (kind === "room") {
    $("what").textContent = room ? `Join ${room}` : "You’re invited to a room";
    $("who").textContent = by ? `${by} invited you to talk on Warble.` : "A friend invited you to talk on Warble.";
  } else {
    $("what").textContent = by ? `Message ${by}` : "Message a friend";
    $("who").textContent = by ? `${by} uses Warble for messages and calls.` : "They use Warble for messages and calls.";
  }
  document.title = `${$("what").textContent} · Warble`;
  dev = Boolean(nightly);
  $("open").href = `${dev ? "warble-dev" : "warble"}://${kind}/${code}`;
  $("open").textContent = dev ? "Open in Warble Dev" : "Open in Warble";
  for (const b of dev ? document.querySelectorAll("#invite a[data-only]:not(.note a)") : []) {
    b.href = "https://github.com/pjs/warble/releases";
    b.target = "_blank";
    b.lastChild.textContent = "Get Warble Dev";
  }
  $("copy").textContent = "Copy it";
  $("copy").onclick = async () => {
    try {
      await navigator.clipboard.writeText(link);
      $("copy").textContent = "Copied";
    } catch {
      $("copy").textContent = "Copying didn’t work";
    }
  };
  $("invite").hidden = false;
  $("home").hidden = true;
}

sort();
arm();
show();
// Another link was opened in the same tab, or someone went back to the one before.
addEventListener("hashchange", show);
addEventListener("popstate", show);
