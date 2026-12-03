import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { mkdtemp, mkdir } from "node:fs/promises";
import { createServer } from "node:net";
import { join, resolve } from "node:path";
import { setTimeout as delay } from "node:timers/promises";

const binary = resolve(process.argv[2] ?? ".local/rust-target/debug/driver-updater.exe");
await mkdir(".local", { recursive: true });
const work = await mkdtemp(resolve(".local/queue-webview-"));
const server = createServer();
await new Promise(resolve => server.listen(0, "127.0.0.1", resolve));
const port = server.address().port;
await new Promise(resolve => server.close(resolve));
const children = [];
const sockets = [];

function launch() {
  const child = spawn(binary, { windowsHide: true, stdio: "ignore", env: {
    ...process.env,
    DRIVERUPDATER_RUST_WORKDIR: work,
    WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS: `--remote-debugging-port=${port}`
  } });
  children.push(child);
  return child;
}

async function until(description, check) {
  for (let attempt = 0; attempt < 120; attempt++) {
    const result = await check();
    if (result) return result;
    await delay(250);
  }
  throw Error(description);
}

async function attach(exclude) {
  const tab = await until("No application WebView", async () => {
    try {
      const tabs = await (await fetch(`http://127.0.0.1:${port}/json/list`, {
        signal: AbortSignal.timeout(1000)
      })).json();
      return tabs.find(tab => tab.id !== exclude && tab.type === "page" &&
        new URL(tab.url).hostname === "tauri.localhost" && tab.webSocketDebuggerUrl);
    } catch { return null; }
  });
  const socket = new WebSocket(tab.webSocketDebuggerUrl);
  sockets.push(socket);
  await new Promise((resolve, reject) => {
    socket.addEventListener("open", resolve, { once: true });
    socket.addEventListener("error", reject, { once: true });
  });
  let id = 0;
  const evaluate = expression => new Promise((resolve, reject) => {
    const request = ++id;
    const done = () => {
      clearTimeout(timer);
      socket.removeEventListener("message", receive);
    };
    const timer = setTimeout(() => { done(); reject(Error("WebView evaluation timed out")); }, 10000);
    const receive = event => {
      const response = JSON.parse(event.data);
      if (response.id !== request) return;
      done();
      const error = response.error?.message ?? response.result?.exceptionDetails?.exception?.description;
      if (error) reject(Error(error));
      else resolve(response.result.result.value);
    };
    socket.addEventListener("message", receive);
    socket.send(JSON.stringify({
      id: request, method: "Runtime.evaluate", params: { expression, returnByValue: true }
    }));
  });
  await until("Inventory did not load", () => evaluate('typeof inventory !== "undefined" && !!inventory && !busy'));
  return { id: tab.id, evaluate };
}

try {
  const writer = launch();
  const first = await attach();
  await until("Queue lock unavailable", () => first.evaluate("queueWritable"));
  launch();
  const second = await attach(first.id);
  assert.equal(await second.evaluate("queueWritable"), false);
  await first.evaluate(`
    driverQueue = [{ key: "fixture", instanceId: "PCI_FIXTURE", device: "Test", title: "Test driver",
      packageName: "test.cab", packageIndex: 0, state: "installing", historyId: "existing" }];
    saveDriverQueue();
  `);
  await until("Read-only window did not see the active write", () => second.evaluate('driverQueue[0]?.state === "installing"'));
  assert.equal(await second.evaluate("saveDriverQueue()"), false);
  writer.kill();
  await until("Queue handoff did not preserve the interrupted installation",
    () => second.evaluate('queueWritable && driverQueue[0]?.state === "interrupted" && driverQueue[0]?.historyId === "existing"'));
  await second.evaluate(`(() => {
    const core = window.__TAURI__.core;
    const original = core.invoke;
    window.__TAURI__.core = { ...core, invoke: async (name, args) => {
      if (name !== "apply_driver_update") return original(name, args);
      const saved = loadDriverQueue()[0];
      window.queueTestId = args.selection.operationId;
      window.queueTestPersisted = saved.state === "interrupted" && saved.historyId === window.queueTestId;
      return { outcome: "restart_required", historySaved: true, historyId: window.queueTestId };
    } };
    preparedQueueItem = driverQueue[0];
    preparedQueueItem.state = "pending";
    packageReport = { sha256: "fixture" };
    const host = document.createElement("section");
    byId("package-details").append(host);
    appendDriverChangeAction(host, { selection: { packageSha256: "fixture", instanceId: "PCI_FIXTURE" } }, "apply_driver_update");
    host.querySelector("button").click();
  })()`);
  await until("Installation result did not reach the queue", () => second.evaluate('loadDriverQueue()[0]?.state === "restart"'));
  assert.equal(await second.evaluate("window.queueTestPersisted"), true);
  assert.match(await second.evaluate("window.queueTestId"), /^[0-9a-f]{32}$/);
  console.log("WebView queue ownership, interrupted handoff and durable installation ID passed.");
} finally {
  for (const socket of sockets) socket.close();
  for (const child of children) child.kill();
}
