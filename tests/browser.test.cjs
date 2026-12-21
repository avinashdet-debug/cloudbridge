const { test } = require("node:test");
const assert = require("node:assert/strict");
const fs = require("node:fs");
const vm = require("node:vm");
const path = require("node:path");
const read = file => fs.readFileSync(path.join(__dirname, "..", file), "utf8");

for (const folder of ["extension", "extension-firefox"]) {
  test(folder + " shares pending captures and releases failed requests", async () => {
    const script = read(folder + "/background.js");
    const event = { addListener() {} };
    const chrome = new Proxy({}, {
      get: (obj, key) => obj[key] || new Proxy({}, { get: () => event }),
    });
    const context = vm.createContext({ chrome, URL });
    vm.runInContext(script, context);
    let requests = 0;
    context.sendToCloudBridge = async () => {
      requests++;
      throw new Error("offline");
    };
    const capture = url => context.captureOnce("https://example.org/" + url, "file.zip");
    const a = capture("file?id=1");
    assert.equal(a, capture("file?id=1#fragment"));
    const b = capture("file?id=2");
    const c = capture("File?id=1");
    assert.equal(requests, 3);
    for (const pending of [a, b, c]) await assert.rejects(pending, /offline/);
    context.sendToCloudBridge = async () => ({ ok: true });
    assert.equal((await capture("file?id=1")).ok, true);

    const callbacks = [], resumed = [], cancelled = [];
    chrome.storage = { local: {
      get(defaults, callback) { callbacks.push(callback(defaults)); },
      set: async () => {},
    } };
    chrome.downloads = {
      pause(id, cb) { cb(); },
      resume(id, cb) { resumed.push(id); cb(); },
      cancel(id, cb) { cancelled.push(id); cb(); },
      erase(item, cb) { cb(); },
    };
    context.sendToCloudBridge = async () => { throw new Error("offline"); };
    for (const id of [1, 2]) {
      context.tryInterceptDownload({ id, url: "https://example.org/a.zip" });
    }
    await Promise.all(callbacks);
    assert.deepEqual(resumed, [1, 2]);
    assert.deepEqual(cancelled, []);
    context.sendToCloudBridge = async () => ({ ok: true, pending: true });
    context.tryInterceptDownload({ id: 3, url: "https://example.org/a.zip" });
    await Promise.all(callbacks);
    assert.deepEqual(cancelled, [3]);
  });
}

test("dashboard skips overlapping polls, recovers and announces first completion", async () => {
  const html = read("src/dashboard.html");
  const script = html.slice(html.indexOf("let pollingJobs"), html.indexOf("function updateCounts()"));
  const noop = () => {};
  let calls = 0, chimes = 0;
  const context = vm.createContext({
    AbortController, setTimeout, clearTimeout, jobsUnavailable: false,
    state: { lastCompletedIds: null, speedHistory: [] },
    fetch: async () => {
      calls++;
      if (calls === 2) throw new Error("offline");
      const jobs = [{ id: 1, status: calls === 1 ? "running" : "completed" }];
      return { ok: true, json: async () => ({ jobs }) };
    },
    document: { getElementById: () => ({}) },
    updateNetworkPill: noop, updateCounts: noop, drawSparkline: noop, fmtBytes: noop,
    renderJobs: noop, renderInspector: noop, toast: noop, playDoneChime: () => chimes++,
  });
  vm.runInContext(script, context);
  await Promise.all([context.pollJobs(), context.pollJobs()]);
  assert.equal(calls, 1);
  assert.equal(chimes, 0);
  await context.pollJobs();
  assert.equal(context.jobsUnavailable, true);
  assert.equal(context.state.jobs[0].status, "running");
  await context.pollJobs();
  await context.pollJobs();
  assert.equal(context.jobsUnavailable, false);
  assert.equal(chimes, 1);
});

test("embedded pages and browser scripts parse", () => {
  for (const file of ["dashboard", "remote", "confirm", "chrome-setup"]) {
    for (const [, code] of read("src/" + file + ".html").matchAll(/<script[^>]*>([\s\S]*?)<\/script>/gi)) {
      new vm.Script(code);
    }
  }
  for (const folder of ["extension", "extension-firefox"]) {
    JSON.parse(read(folder + "/manifest.json"));
    for (const script of ["popup", "content", "background"]) {
      new vm.Script(read(folder + "/" + script + ".js"));
    }
  }
});
