// background.js
"use strict";
const api = globalThis.browser ?? globalThis.chrome;

const MIRRORS = ["sci-hub.st", "sci-hub.se"];
const TTL_MS = 10 * 60 * 1000;
const REJECTED = { ok: false };

const tabKey = (tabId) => `tab:${tabId}`;

// --- Validation -----------------------------------------------------------

function parseUrl(raw) {
  try {
    return typeof raw === "string" ? new URL(raw) : null;
  } catch {
    return null;
  }
}

function parseHttps(raw) {
  const url = parseUrl(raw);
  if (!url || url.protocol !== "https:") return null;
  if (url.username || url.password || url.port) return null;
  url.hash = "";
  return url;
}

// Returns { href, path } for a DOI page on a mirror. DOIs are case-insensitive.
function parsePaper(raw) {
  const url = parseHttps(raw);
  if (!url || !MIRRORS.includes(url.hostname)) return null;
  try {
    const path = decodeURIComponent(url.pathname).toLowerCase();
    return /^\/10\.\d{4,9}(?:\.\d+)*\/./.test(path) ? { href: url.href, path } : null;
  } catch {
    return null; // Malformed percent-encoding.
  }
}

function parsePdf(raw) {
  const url = parseHttps(raw);
  if (!url || !/\.pdf$/i.test(url.pathname)) return null;
  const trusted = MIRRORS.some(
    (host) => url.hostname === host || url.hostname.endsWith(`.${host}`)
  );
  return trusted ? url.href : null;
}

// Returns the job ID if the URL is a genuine handoff page.
function parseHandoff(raw) {
  const url = parseUrl(raw);
  if (!url || url.protocol !== "http:" || url.hostname !== "127.0.0.1") return null;
  if (url.username || url.password || url.search || url.hash || Number(url.port) < 1024) return null;
  return /^\/foli\/([0-9a-f]{32})$/.exec(url.pathname)?.[1] ?? null;
}

// --- State ----------------------------------------------------------------

// Serialize read-modify-write operations so duplicate messages cannot race.
let queue = Promise.resolve();
function exclusive(task) {
  const result = queue.then(task);
  queue = result.catch(() => {});
  return result;
}

async function getEntry(tabId) {
  const key = tabKey(tabId);
  return (await api.storage.session.get(key))[key];
}

const setEntry = (tabId, entry) =>
  api.storage.session.set({ [tabKey(tabId)]: entry });

const removeEntry = (tabId) => api.storage.session.remove(tabKey(tabId));

async function isJobDone(job) {
  const entries = Object.values(await api.storage.session.get(null));
  return entries.some((entry) => entry.job === job && entry.done);
}

// Returns the live entry only if this tab is showing the paper it was armed for.
async function authorize(sender) {
  const page = parsePaper(sender.url);
  if (!page) return null;
  const entry = await getEntry(sender.tab.id);
  if (!entry || entry.done) return null;
  if (Date.now() >= entry.expires) {
    await removeEntry(sender.tab.id);
    return null;
  }
  return entry.path === page.path ? entry : null;
}

// Keep PDF bytes in the extension. The page never learns the local address or
// token, and only the local request receives the token. No browser download.
async function readPdf(url, signal) {
  const response = await fetch(url, { credentials: "include", redirect: "error", signal });
  const limit = 200 * 1024 * 1024;
  if (response.status !== 200 || !response.body || Number(response.headers.get("Content-Length")) > limit) {
    await response.body?.cancel();
    throw new Error("PDF unavailable or too large");
  }
  const reader = response.body.getReader();
  const chunks = [];
  let size = 0;
  for (;;) {
    const { done, value } = await reader.read();
    if (done) break;
    size += value.byteLength;
    if (size > limit) {
      await reader.cancel();
      throw new Error("PDF too large");
    }
    chunks.push(value);
  }
  const pdf = new Blob(chunks, { type: "application/pdf" });
  if (!(await pdf.slice(0, 1024).text()).includes("%PDF-")) throw new Error("Not a PDF");
  return pdf;
}

// Only close the tab if it still belongs to this transfer and shows the
// original paper. Losing the tab can't undo a successful PDF transfer.
async function closePaperTab(sender, claimed) {
  const tabId = sender.tab.id;
  try {
    const entry = await getEntry(tabId);
    if (!entry?.done || entry.job !== claimed.job) return;
    const tab = await api.tabs.get(tabId);
    if (tab.url !== sender.url || tab.pendingUrl || tab.pinned) return;
    await api.tabs.remove(tabId);
  } catch {
    // The user may have closed the tab or the browser may prevent closing it.
  }
}

// --- Message handlers -----------------------------------------------------

const handlers = {
  arm: (message, sender) =>
    exclusive(async () => {
      const job = parseHandoff(sender.url);
      const paper = parsePaper(message.target);
      if (!job || !paper || typeof message.token !== "string" ||
          !/^[0-9a-f]{32}$/.test(message.token) || (await isJobDone(job))) return REJECTED;
      await setEntry(sender.tab.id, {
        job,
        endpoint: new URL(sender.url).origin + "/foli/" + job + "/pdf",
        token: message.token,
        path: paper.path,
        expires: Date.now() + TTL_MS,
        done: false
      });
      return { ok: true, target: paper.href };
    }),

  status: (_message, sender) =>
    exclusive(async () => {
      const entry = await authorize(sender);
      return entry ? { ok: true, expires: entry.expires } : REJECTED;
    }),

  async download(message, sender) {
    const url = parsePdf(message.url);
    if (!url) return REJECTED;
    const tabId = sender.tab.id;

    // Claim the job before downloading, so it can start at most once.
    const claimed = await exclusive(async () => {
      const entry = await authorize(sender);
      if (!entry || (await isJobDone(entry.job))) return null;
      await setEntry(tabId, { ...entry, done: true });
      return entry;
    });
    if (!claimed) return REJECTED;

    const remaining = () => AbortSignal.timeout(Math.max(1, claimed.expires - Date.now()));
    let body;
    try {
      body = await readPdf(url, remaining());
    } catch {
      // An empty upload tells Foli to report failure instead of waiting ten minutes.
      body = new Blob([]);
    }
    try {
      const result = await fetch(claimed.endpoint, {
        method: "POST", credentials: "omit", redirect: "error", signal: remaining(),
        headers: { "Content-Type": "application/pdf", "X-Foli-Token": claimed.token },
        body
      });
      // Foli returns 204 only after validating the PDF.
      if (!body.size || result.status !== 204) return REJECTED;
      await closePaperTab(sender, claimed);
      return { ok: true };
    } catch {
      console.warn("Foli did not receive the PDF. Check that the job is still active.");
      return REJECTED;
    }
  }
};

api.runtime.onMessage.addListener((message, sender, sendResponse) => {
  const trusted =
    sender.id === api.runtime.id &&
    sender.frameId === 0 &&
    Number.isInteger(sender.tab?.id) &&
    sender.tab.id >= 0;
  const type = message?.type;
  if (!trusted || typeof type !== "string" || !Object.hasOwn(handlers, type)) return false;

  handlers[type](message, sender).then(sendResponse, (error) => {
    console.error("Foli:", error);
    sendResponse(REJECTED);
  });
  return true; // Respond asynchronously.
});

api.tabs.onRemoved.addListener((tabId) => {
  exclusive(() => removeEntry(tabId)).catch((error) => console.error("Foli:", error));
});
