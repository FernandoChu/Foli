// content.js
"use strict";

(() => {
  const api = globalThis.browser ?? globalThis.chrome;
  // Save links are only a fallback: give the viewer this long to appear first.
  const VIEWER_GRACE_MS = 2000;

  // In order of preference: [selector, attribute].
  const VIEWERS = [
    ["object#pdf[data]", "data"],
    ["embed#pdf[src], iframe#pdf[src]", "src"],
    ["embed[src], iframe[src]", "src"]
  ];
  const SAVE_LINKS = [
    ["#buttons a[href], .download a[href], a#download[href], a[download][href]", "href"],
    ["#buttons [onclick]", "onclick"]
  ];

  const send = async (message) => {
    try {
      return (await api.runtime.sendMessage(message)) ?? { ok: false };
    } catch {
      return { ok: false }; // Extension reloaded or background unavailable.
    }
  };

  async function handOff() {
    const link = document.querySelector("a#foli-transfer[href][data-token]");
    if (!link) return;
    // The background validates the raw link and returns the normalized target.
    const reply = await send({ type: "arm", target: link.getAttribute("href"), token: link.dataset.token });
    if (reply.ok) location.replace(reply.target);
  }

  function resolvePdf(element, attribute) {
    let value = element.getAttribute(attribute);
    if (attribute === "onclick") {
      // Read the URL from handlers such as location.href='/x.pdf'; never run them.
      const match = /location(?:\.href)?\s*=\s*(['"])(.*?)\1/.exec(value);
      value = match?.[2].replaceAll("\\/", "/");
    }
    if (!value) return null;
    try {
      const url = new URL(value, document.baseURI);
      url.hash = "";
      // Cheap prefilter; the background performs the authoritative checks.
      return url.protocol === "https:" && /\.pdf$/i.test(url.pathname) ? url.href : null;
    } catch {
      return null;
    }
  }

  function findPdf(sources, tried) {
    for (const [selector, attribute] of sources) {
      for (const element of document.querySelectorAll(selector)) {
        const url = resolvePdf(element, attribute);
        if (url && !tried.has(url)) return url;
      }
    }
    return null;
  }

  async function watchPaper() {
    const status = await send({ type: "status" });
    if (!status.ok) return; // Ordinary browsing: do nothing.

    const tried = new Set();
    let allowSaveLinks = false;
    let busy = false;
    let stopped = false;

    const observer = new MutationObserver(() => scan());
    const stop = () => {
      stopped = true;
      observer.disconnect();
      clearTimeout(graceTimer);
      clearTimeout(expiryTimer);
    };

    async function scan() {
      if (busy || stopped) return;
      busy = true;
      try {
        while (!stopped) {
          const url =
            findPdf(VIEWERS, tried) ??
            (allowSaveLinks ? findPdf(SAVE_LINKS, tried) : null);
          if (!url) break;
          tried.add(url);
          if ((await send({ type: "download", url })).ok) stop();
        }
      } finally {
        busy = false;
      }
    }

    const graceTimer = setTimeout(() => {
      allowSaveLinks = true;
      scan();
    }, VIEWER_GRACE_MS);
    const expiryTimer = setTimeout(stop, Math.max(0, status.expires - Date.now()));

    observer.observe(document.documentElement, {
      childList: true,
      subtree: true,
      attributes: true,
      attributeFilter: ["data", "src", "href", "onclick", "id", "class", "download"]
    });
    scan();
  }

  if (window !== window.top) return;
  if (location.hostname === "127.0.0.1") handOff();
  else watchPaper();
})();
