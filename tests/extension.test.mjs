// Run with node --test tests/extension.test.mjs. No network or browser needed.
import test from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import vm from "node:vm";

const script = name => readFileSync(new URL("../extension/" + name, import.meta.url), "utf8");
const job = "1234567890abcdef".repeat(2);
const handoff = "http://127.0.0.1:51234/foli/" + job;
const paper = "https://sci-hub.st/10.1000/x";
const pdf = "https://files.sci-hub.st/article.pdf?token=abc#view";
const token = "f".repeat(32);
const arm = { type: "arm", target: paper, token };
const download = { type: "download", url: pdf };

function background(response = () => new Response("%PDF-1.7\nbody\n%%EOF"), status = 204) {
  const downloads = [];
  const uploads = [];
  const removed = [];
  const tabState = { url: paper };
  const fetch = async (url, opts) => {
    if (opts.method === "POST") {
      uploads.push({ url, ...opts });
      return new Response(null, { status });
    }
    downloads.push({ url, ...opts });
    return response();
  };
  const entries = {};
  let receive, close, now = 0;
  const chrome = {
    runtime: { id: "test", onMessage: { addListener: fn => { receive = fn; } } },
    tabs: {
      onRemoved: { addListener: fn => { close = fn; } },
      async get() { return tabState; },
      async remove(id) { removed.push(id); close(id); }
    },
    storage: { session: {
      async set(value) { Object.assign(entries, value); },
      async remove(key) { delete entries[key]; },
      async get(key) { return key ? { [key]: entries[key] } : entries; }
    } }
  };
  vm.runInNewContext(script("background.js"), { chrome, URL, Blob, AbortSignal, fetch, Date: { now: () => now } });
  const send = (url, msg, tab = 4, frameId = 0) => new Promise(resolve => {
    const sender = { url, id: "test", frameId, tab: { id: tab } };
    if (!receive(msg, sender, resolve)) resolve({ ok: false });
  });
  return { send, downloads, uploads, removed, tabState, close, expire: () => { now += 600001; } };
}

test("only a local handoff can start a single download in the right tab and DOI", async () => {
  const { send, downloads, uploads, removed } = background();
  assert.equal((await send(paper, download)).ok, false);
  assert.equal((await send(paper, arm)).ok, false);
  assert.equal((await send(handoff, arm, 4, 1)).ok, false);
  assert.equal((await send(handoff, { ...arm, token: "invalid" })).ok, false);
  assert.equal((await send(handoff, arm)).ok, true);
  assert.equal((await send(paper, download, 5)).ok, false);
  assert.equal((await send(paper + "other", download)).ok, false);
  for (const url of ["javascript:void(0)", "https://sci-hub.st.bad.test/x.pdf",
    "https://bad.test/x.pdf", "http://sci-hub.st/x.pdf", "https://me@sci-hub.st/x.pdf",
    "https://sci-hub.st:1234/x.pdf", "https://sci-hub.st/file.exe"]) {
    assert.equal((await send(paper, { type: "download", url })).ok, false);
  }
  await Promise.all([send(paper, download), send(paper, download)]);
  assert.equal(downloads.length, 1);
  assert.equal(downloads[0].url, pdf.split("#")[0]);
  assert.equal(downloads[0].headers, undefined);
  assert.equal(downloads[0].redirect, "error");
  assert.equal(uploads.length, 1);
  assert.equal(uploads[0].url, handoff + "/pdf");
  assert.equal(uploads[0].redirect, "error");
  assert.equal(uploads[0].credentials, "omit");
  assert.equal(uploads[0].headers["X-Foli-Token"], token);
  assert.equal(await uploads[0].body.text(), "%PDF-1.7\nbody\n%%EOF");
  assert.deepEqual(removed, [4]);
});

test("Foli must confirm validation before the extension closes the tab", async () => {
  for (const status of [200, 422, 500]) {
    const { send, removed } = background(undefined, status);
    await send(handoff, arm);
    assert.equal((await send(paper, download)).ok, false);
    assert.deepEqual(removed, []);
  }
});

test("a successful transfer leaves a pinned or repurposed tab open", async () => {
  for (const state of [
    { pinned: true }, { url: paper + "other" }, { url: undefined },
    { pendingUrl: "https://example.org/" }
  ]) {
    const { send, tabState, removed } = background(() => {
      Object.assign(tabState, state);
      return new Response("%PDF-1.7\nbody\n%%EOF");
    });
    await send(handoff, arm);
    assert.equal((await send(paper, download)).ok, true);
    assert.deepEqual(removed, []);
  }
});

test("unavailable, oversized and non-PDF responses report failure without forwarding the body", async () => {
  for (const response of [
    () => new Response("denied", { status: 403 }),
    () => new Response("login page"),
    () => new Response("%PDF-", { headers: { "Content-Length": "209715201" } }),
    () => { throw new Error("offline"); }
  ]) {
    const { send, uploads, removed } = background(response);
    await send(handoff, arm);
    await send(paper, download);
    assert.equal(uploads.length, 1);
    assert.equal(uploads[0].body.size, 0);
    assert.deepEqual(removed, []);
  }
});

test("closing a tab or reaching the timeout disarms it", async () => {
  const { send, close, expire } = background();
  await send(handoff, arm);
  close(4);
  assert.equal((await send(paper, download)).ok, false);
  await send(handoff, arm);
  expire();
  assert.equal((await send(paper, download)).ok, false);
});

test("content script watches a dynamic viewer and leaves ordinary browsing alone", async () => {
  const { send, downloads } = background();
  let notify, disconnected = false, embed;
  const tick = () => new Promise(resolve => setImmediate(resolve));
  // The transfer takes several steps, so wait for its result.
  const until = async done => {
    const deadline = Date.now() + 5000;
    while (!done() && Date.now() < deadline) await tick();
  };
  const window = {};
  window.top = window;
  const context = {
    browser: { runtime: { sendMessage: msg => send(paper, msg) } },
    location: new URL(paper), URL, window, clearTimeout,
    // The same clock as the background script, or the job would look expired. A failed test
    // must not wait for the timers.
    Date: { now: () => 0 },
    setTimeout: (fn, ms) => setTimeout(fn, ms).unref(),
    document: { baseURI: paper, querySelectorAll: sel => sel.startsWith("embed") && embed ? [embed] : [] },
    MutationObserver: class {
      constructor(fn) { notify = fn; }
      observe() {}
      disconnect() { disconnected = true; }
    }
  };
  vm.runInNewContext(script("content.js"), context);
  await tick();
  assert.equal(notify, undefined);
  await send(handoff, arm);
  vm.runInNewContext(script("content.js"), context);
  await until(() => notify);
  embed = { getAttribute: () => "/file.pdf#view" };
  notify();
  await until(() => downloads.length && disconnected);
  assert.equal(downloads[0].url, "https://sci-hub.st/file.pdf");
  assert.ok(disconnected);
});
