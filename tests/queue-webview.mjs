import assert from "node:assert/strict";
import { execFileSync, spawn } from "node:child_process";
import { createHash } from "node:crypto";
import { openSync, readFileSync } from "node:fs";
import { access, mkdtemp, mkdir, readFile, readdir, realpath, stat, writeFile } from "node:fs/promises";
import { createServer } from "node:net";
import { isAbsolute, join, relative, resolve, sep } from "node:path";
import { setTimeout as delay } from "node:timers/promises";

const args = process.argv.slice(2);
const performanceOnly = args.includes("--inventory-performance");
const queuePerformance = args.includes("--queue-performance");
const windowsUpdatePerformance = args.includes("--windows-update-performance");
const binary = resolve(args.find(arg => !arg.startsWith("--")) ?? ".local/rust-target/debug/driver-updater.exe");
let profileRoot, profilePhase, profileVersion;
if (args.includes("--profile-migration")) {
  assert(args.length === 4 && args[1] === "--profile-migration" && isAbsolute(args[2]) &&
    ["seed", "verify"].includes(args[3]),
    "Usage: node tests/queue-webview.mjs <exe> --profile-migration <absolute portable root> <seed|verify>");
  profileRoot = await realpath(args[2]);
  profilePhase = args[3];
  const executable = relative(profileRoot, await realpath(binary)).split(sep);
  await access(join(profileRoot, "portable-release.flag"));
  profileVersion = (await readFile(join(profileRoot, "rust-active-version.txt"), "utf8")).trim();
  assert.match(profileVersion, /^\d+\.\d+\.\d+$/);
  if (profilePhase === "seed") {
    assert.deepEqual(executable, ["driver-updater.exe"], "Seed must use the portable root executable");
  } else {
    assert.deepEqual(executable, ["versions", profileVersion, "driver-updater.exe"],
      "Verify must use the active installed executable");
  }
}
if (!profileRoot) await mkdir(".local", { recursive: true });
const work = profileRoot ? join(profileRoot, ".data") : await mkdtemp(resolve(".local/queue-webview-"));
const server = createServer();
await new Promise(resolve => server.listen(0, "127.0.0.1", resolve));
const port = server.address().port;
await new Promise(resolve => server.close(resolve));
const children = [];
const sockets = [];

function launch() {
  const env = {
    ...process.env,
    WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS: `--remote-debugging-port=${port}`
  };
  if (profileRoot) {
    for (const key of Object.keys(env)) {
      if (/^(driverupdater_rust_workdir|driverupdater_ready_event|webview2_user_data_folder|no_proxy|https?_proxy|all_proxy)$/i.test(key)) {
        delete env[key];
      }
    }
    const unavailableProxy = "http://127.0.0.1:0";
    env.HTTP_PROXY = env.HTTPS_PROXY = env.ALL_PROXY = unavailableProxy;
  } else {
    env.DRIVERUPDATER_RUST_WORKDIR = work;
  }
  // The profile migration check must not add files to the portable profile, so only test work folders keep the app's output.
  const log = profileRoot ? null : join(work, `app-${children.length}.log`);
  const output = log ? openSync(log, "a") : "ignore";
  const child = spawn(binary, { cwd: profileRoot, windowsHide: true, stdio: ["ignore", output, output], env });
  child.log = log;
  children.push(child);
  return child;
}

async function launchDiagnostics() {
  const lines = children.map(child => {
    const tail = child.log ? readFileSync(child.log, "utf8").slice(-2000) : "(output not kept)";
    return `pid ${child.pid}, exit ${child.exitCode ?? "running"}, signal ${child.signalCode ?? "none"}\n${tail}`;
  });
  try {
    lines.push(execFileSync("powershell.exe", ["-NoProfile", "-NonInteractive", "-Command", `
      Get-CimInstance Win32_Process | Where-Object { $_.Name -match 'driver-updater|msedgewebview2' } |
        Where-Object { $_.CommandLine -notmatch '--type=' } |
        ForEach-Object { "$($_.ProcessId) <- $($_.ParentProcessId) $($_.CommandLine)" }
      netstat -ano -p tcp | Select-String LISTENING | Select-String '127.0.0.1|0.0.0.0' | ForEach-Object { $_.Line.Trim() } | Select-Object -First 40
      foreach ($key in 'HKLM:\\SOFTWARE\\WOW6432Node\\Microsoft\\EdgeUpdate\\Clients\\{F3017226-FE2A-4295-8BDF-00C3A9A7E4C5}',
                       'HKCU:\\Software\\Microsoft\\EdgeUpdate\\Clients\\{F3017226-FE2A-4295-8BDF-00C3A9A7E4C5}') {
        "WebView2 runtime at $key : $((Get-ItemProperty -LiteralPath $key -ErrorAction SilentlyContinue).pv)"
      }
      "Session: $([Environment]::UserInteractive) $env:SESSIONNAME"
    `], { encoding: "utf8", windowsHide: true, timeout: 15000 }));
  } catch (error) {
    lines.push(`process list failed: ${error.message}`);
  }
  try {
    const list = await fetch(`http://127.0.0.1:${port}/json/list`, { signal: AbortSignal.timeout(2000) });
    lines.push(`/json/list: ${await list.text()}`);
  } catch (error) {
    lines.push(`/json/list unreachable: ${error.message}`);
  }
  return lines.join("\n");
}

async function until(description, check, timeoutMs = 30000) {
  const deadline = performance.now() + timeoutMs;
  while (performance.now() < deadline) {
    const result = await check();
    if (result) return result;
    await delay(250);
  }
  throw Error(description);
}

function ownsDebugPort(child) {
  assert(Number.isInteger(child.pid) && child.pid > 0);
  assert.equal(child.exitCode, null, "The portable application exited before exposing its WebView");
  const listeners = execFileSync("netstat.exe", ["-ano", "-p", "tcp"], {
    encoding: "utf8", windowsHide: true, timeout: 5000
  });
  const listener = listeners.match(new RegExp(`^\\s*TCP\\s+127\\.0\\.0\\.1:${port}\\s+0\\.0\\.0\\.0:0\\s+\\S+\\s+(\\d+)`, "im"));
  if (!listener) return false;
  execFileSync("powershell.exe", ["-NoProfile", "-NonInteractive", "-Command", `
    $tree = Get-CimInstance Win32_Process
    $processId = ${Number(listener[1])}
    while ($processId -gt 0) {
      if ($processId -eq ${child.pid}) { exit 0 }
      $process = $tree | Where-Object ProcessId -eq $processId
      if (!$process -or $process.ParentProcessId -eq $processId) { break }
      $processId = $process.ParentProcessId
    }
    exit 1
  `], { windowsHide: true, timeout: 5000 });
  return true;
}

async function attach(exclude, child) {
  // GitHub runners start WebView2 cold; 30 s is enough locally.
  const tab = await until("No application WebView", async () => {
    if (child && !ownsDebugPort(child)) return null;
    try {
      const tabs = await (await fetch(`http://127.0.0.1:${port}/json/list`, {
        signal: AbortSignal.timeout(1000)
      })).json();
      return tabs.find(tab => tab.id !== exclude && tab.type === "page" &&
        new URL(tab.url).hostname === "tauri.localhost" && tab.webSocketDebuggerUrl &&
        (!child || tab.webSocketDebuggerUrl.startsWith(`ws://127.0.0.1:${port}/`)));
    } catch { return null; }
  }, process.env.CI ? 90000 : 30000).catch(async error => {
    throw Error(`${error.message}\n${await launchDiagnostics()}`);
  });
  const socket = new WebSocket(tab.webSocketDebuggerUrl);
  sockets.push(socket);
  await new Promise((resolve, reject) => {
    socket.addEventListener("open", resolve, { once: true });
    socket.addEventListener("error", reject, { once: true });
  });
  // A closed socket means the WebView2 browser process is gone: fail at once instead of timing out.
  const closed = () => Error(`WebView2 closed its debugging socket (the browser process exited; crash reports are in ${work}\\webview)`);
  let id = 0;
  const command = (method, params) => new Promise((resolve, reject) => {
    if (socket.readyState !== WebSocket.OPEN) return reject(closed());
    const request = ++id;
    const done = () => {
      clearTimeout(timer);
      socket.removeEventListener("message", receive);
      socket.removeEventListener("close", lost);
    };
    const lost = () => { done(); reject(closed()); };
    socket.addEventListener("close", lost);
    const timer = setTimeout(() => { done(); reject(Error(`WebView ${method} timed out: ${String(params?.expression ?? "").trim().slice(0, 160)}`)); }, 10000);
    const receive = event => {
      const response = JSON.parse(event.data);
      if (response.id !== request) return;
      done();
      const exception = response.result?.exceptionDetails;
      const error = response.error?.message ?? exception?.exception?.description ?? exception?.exception?.value ?? exception?.text;
      if (error !== undefined) reject(Error(error));
      else resolve(response.result);
    };
    socket.addEventListener("message", receive);
    socket.send(JSON.stringify({ id: request, method, params }));
  });
  const evaluate = async (expression, awaitPromise = false) => (await command("Runtime.evaluate", {
    expression, returnByValue: true, awaitPromise
  })).result.value;
  await until("Inventory did not load", () => evaluate('typeof inventory !== "undefined" && !!inventory && !busy'));
  const app = { id: tab.id, evaluate, command };
  await defaultViewport(app);
  return app;
}

// Page-side helper source, prepended to an expression: a node passes only when it is rendered (a hidden node has no rects, which used to
// satisfy a right/bottom bounds check) and lies inside the viewport.
const visibleInsideSource = `const visibleInside = node => !!node && node.getClientRects().length > 0 &&
  (rect => rect.left >= -0.5 && rect.top >= -0.5 && rect.right <= innerWidth + 0.5 && rect.bottom <= innerHeight + 0.5)(node.getBoundingClientRect());
  const rendered = node => !!node && node.getClientRects().length > 0;`;

// The window is 1180 x 800 on this PC but is clamped to the work area on a smaller screen (a CI desktop, 150 % scaling), so every
// window starts from this viewport and the layout the tests see never depends on the screen. Tests that resize restore it here.
function defaultViewport(app) {
  return app.command("Emulation.setDeviceMetricsOverride", { width: 1180, height: 800, deviceScaleFactor: 1, mobile: false });
}

async function testProfileMigration() {
  const instanceId = "ROOT\\DRIVERUPDATER_PROFILE_FIXTURE\\0000";
  const historyId = "015a2dcd391f46f0a9399a8b2f182857";
  const time = "2026-01-01T00:00:00Z";
  const queue = [{
    key: "portable-profile-fixture", instanceId, device: "Portable profile fixture", title: "Synthetic driver update",
    packageName: "profile-fixture.cab", packageIndex: 0, state: "interrupted", historyId
  }];
  const history = { action: "update", outcome: "failed", previousVersion: "1.0.0.0", selectedVersion: "2.0.0.0", time };
  const backupDirectory = join(work, "backups", `backup-${historyId}`);
  const publishedInf = "oem0.inf";

  const child = launch();
  const app = await attach(undefined, child);
  const info = await app.evaluate('invoke("app_update_info")', true);
  assert.equal(info.version, profileVersion);
  await until("Queue lock unavailable", () => app.evaluate("queueWritable"));

  if (profilePhase === "seed") {
    assert.equal(await app.evaluate("localStorage.getItem(queueStorage)"), null, "Seed requires a fresh queue profile");
    const historyDirectory = join(work, "history", createHash("sha256").update(instanceId).digest("hex"));
    await mkdir(historyDirectory, { recursive: true });
    await writeFile(join(historyDirectory, `event-${historyId}.json`), JSON.stringify(history), { flag: "wx" });
    // Schema 1 metadata is enough for listing. The synthetic backup has no driver payload.
    await mkdir(backupDirectory, { recursive: true });
    await writeFile(join(backupDirectory, "manifest.json"), JSON.stringify({
      schemaVersion: 1, createdAt: time, instanceId, classGuid: "{00000000-0000-0000-0000-000000000000}",
      hardwareIds: [], publishedInf, driverVersion: history.previousVersion, inf: "fixture.inf", catalog: "", files: []
    }), { flag: "wx" });
    assert.equal(await app.evaluate(`driverQueue = ${JSON.stringify(queue)}; saveDriverQueue()`), true);
  }

  const saved = await app.evaluate(`(() => {
    selectTab(byId("queue-tab"));
    return {
      stored: JSON.parse(localStorage.getItem(queueStorage)), queue: driverQueue,
      rows: [...document.querySelectorAll("#queue-list li strong")].map(row => row.textContent),
      visible: !byId("queue").hidden && !byId("queue-list").hidden
    };
  })()`);
  assert.deepEqual(saved, { stored: queue, queue, rows: [queue[0].device], visible: true });
  const args = JSON.stringify({ instanceId: saved.queue[0].instanceId });
  const changes = await app.evaluate(`invoke("list_driver_changes", ${args})`, true);
  assert.deepEqual(changes, [{ ...history, historyId: saved.queue[0].historyId }]);
  const backups = await app.evaluate(`invoke("list_driver_backups", ${args})`, true);
  assert.equal(backups.length, 1);
  const { directory, ...backup } = backups[0];
  assert.equal(relative(await realpath(backupDirectory), await realpath(directory)), "");
  // The synthetic copy is the manifest alone, so its size is that file's length.
  assert.deepEqual(await readdir(backupDirectory), ["manifest.json"]);
  const sizeBytes = (await stat(join(backupDirectory, "manifest.json"))).size;
  // The seed phase may run an older release that does not report sizes yet; the verify phase is always the new build.
  const sizes = profilePhase === "verify" || "sizeBytes" in backup ? { sizeBytes } : {};
  assert.deepEqual(backup, {
    instanceId, publishedInf, driverVersion: history.previousVersion, sha256: null, fileCount: 0, inbox: false, createdAt: time,
    ...sizes
  });

  await app.evaluate('setTimeout(() => byId("window-close").click(), 100)');
  await until("The portable application did not close normally", () => child.exitCode !== null || child.signalCode !== null);
  assert.equal(child.exitCode, 0);
  await access(join(work, "webview"));
  console.log(`Portable profile ${profilePhase} passed in ${profileVersion}.`);
}

async function benchmarkInventory() {
  const started = performance.now();
  launch();
  const app = await attach();
  const freshProfileReadyMs = Math.round(performance.now() - started);
  await app.evaluate(`setTimeout(async () => {
    try {
      let snapshot = await invoke("scan_inventory");
      const samples = [];
      for (let attempt = 0; attempt < 30; attempt++) {
        const start = performance.now();
        snapshot = await invoke("scan_inventory");
        samples.push(performance.now() - start);
      }
      window.inventoryBenchmark = { samples, devices: snapshot.devices, computer: snapshot.computer };
    } catch (error) {
      window.inventoryBenchmark = { error: String(error) };
    }
  }, 0)`);
  const result = await until("Inventory benchmark did not complete", () => app.evaluate("window.inventoryBenchmark"));
  if (result.error) throw Error(result.error);
  const samples = result.samples.sort((a, b) => a - b);
  const fingerprint = createHash("sha256").update(JSON.stringify([
    result.computer, result.devices.sort((a, b) => a.instanceId.localeCompare(b.instanceId))
  ])).digest("hex");
  console.log(JSON.stringify({
    freshProfileReadyMs, devices: result.devices.length, samples: samples.length,
    inventoryMedianMs: (samples[14] + samples[15]) / 2, inventoryP95Ms: samples[28], fingerprint
  }));
}

async function benchmarkWindowsUpdate() {
  const searchBudgetMs = 45000;
  const packageBudgetMs = 60000;
  const child = launch();
  const app = await attach(undefined, child);
  const version = await app.evaluate('invoke("app_update_info").then(info => info.version)', true);
  const inventorySamplesMs = [];
  let devices;
  for (let attempt = 0; attempt < 5; attempt++) {
    const sample = await app.evaluate(`(async () => {
      const start = performance.now();
      const snapshot = await invoke("scan_inventory");
      return { devices: snapshot.devices.length, ms: Math.round(performance.now() - start) };
    })()`, true);
    devices = sample.devices;
    inventorySamplesMs.push(sample.ms);
  }

  const finish = async (result, cancel, budgetMs) => {
    const deadline = performance.now() + budgetMs;
    while (performance.now() < deadline) {
      const value = await app.evaluate(result);
      if (value) return value;
      await delay(250);
    }
    const accepted = await app.evaluate(`invoke(${JSON.stringify(cancel)})`, true);
    const value = await until(`${cancel} did not settle the IPC request`, () => app.evaluate(result), 5000);
    if (!accepted) return { ...value, cancellationAccepted: false };
    const stoppedAt = performance.now();
    let active = true;
    while (active && performance.now() - stoppedAt < 10000) {
      active = await app.evaluate(`invoke(${JSON.stringify(cancel)})`, true);
      if (active) await delay(250);
    }
    return { ...value, cancellationAccepted: true, workerSettled: !active,
      workerSettleMs: Math.round(performance.now() - stoppedAt) };
  };

  await app.evaluate(`void (async () => {
    const start = performance.now();
    try {
      const result = await invoke("search_updates");
      const candidates = result.candidates;
      for (const kind of ["HardwareId", "CompatibleId"]) {
        const candidate = candidates.find(item => item.source === "WindowsUpdate" && item.key &&
          item.packages[0]?.packageKey && item.matches.some(match => match.kind === kind));
        if (!candidate) continue;
        window.windowsUpdateBenchmarkPackage = {
          key: candidate.key, index: 0, packageKey: candidate.packages[0].packageKey,
          instanceId: candidate.matches.find(match => match.kind === kind).instanceId
        };
        break;
      }
      window.windowsUpdateBenchmarkSearch = {
        outcome: "completed", ms: Math.round(performance.now() - start),
        candidates: candidates.length, packages: candidates.reduce((sum, item) => sum + item.packages.length, 0),
        partial: result.isPartial, skippedEntries: result.skippedEntries,
        warnings: result.warnings.map(item => item.code).filter(code => /^0x[0-9a-f]{8}$/i.test(code))
      };
    } catch (error) {
      const message = String(error);
      window.windowsUpdateBenchmarkSearch = {
        outcome: message === "Поиск обновлений отменён." ? "cancelled" : "error",
        ms: Math.round(performance.now() - start), hresult: message.match(/0x[0-9a-f]{8}/i)?.[0]
      };
    }
  })()`);
  const search = await finish("window.windowsUpdateBenchmarkSearch", "cancel_search", searchBudgetMs);
  let packageInspection = { outcome: search.outcome === "completed" ? "no_eligible_package" : "no_search_result" };
  if (await app.evaluate("!!window.windowsUpdateBenchmarkPackage")) {
    await app.evaluate(`void (async () => {
      const start = performance.now();
      let firstDownloadMs, checkingMs, receivedBytes = 0;
      let outcome = "error", drivers, verifiedDrivers;
      try {
        const requestId = 1;
        const onProgress = new window.__TAURI__.core.Channel();
        onProgress.onmessage = ({ phase, received, requestId: id }) => {
          if (id !== requestId) return;
          if (phase === "downloading") {
            firstDownloadMs ??= Math.round(performance.now() - start);
            receivedBytes = Math.max(receivedBytes, received);
          } else if (phase === "checking") {
            checkingMs ??= Math.round(performance.now() - start);
          }
        };
        const report = await invoke("inspect_package", {
          url: null, update: window.windowsUpdateBenchmarkPackage, requestId, onProgress
        });
        outcome = report ? "completed" : "cancelled";
        drivers = report?.drivers.length;
        verifiedDrivers = report?.drivers.filter(driver => driver.filesVerified).length;
      } finally {
        window.windowsUpdateBenchmarkInspection = {
          outcome, ms: Math.round(performance.now() - start), firstDownloadMs, checkingMs,
          receivedBytes, drivers, verifiedDrivers
        };
      }
    })().catch(() => {})`);
    packageInspection = await finish("window.windowsUpdateBenchmarkInspection", "cancel_package", packageBudgetMs);
  }
  console.log(JSON.stringify({ version, devices, inventorySamplesMs, searchBudgetMs, search, packageBudgetMs, packageInspection }));
}

function privateProcessBytes(pid) {
  assert(Number.isInteger(pid) && pid > 0);
  return Number(execFileSync("powershell.exe", ["-NoProfile", "-NonInteractive", "-Command", `
    $tree = [Collections.Generic.HashSet[int]]::new()
    [void]$tree.Add(${pid})
    $processes = Get-CimInstance Win32_Process
    do {
      $count = $tree.Count
      foreach ($p in $processes) {
        if ($tree.Contains($p.ParentProcessId)) { [void]$tree.Add($p.ProcessId) }
      }
    } while ($tree.Count -ne $count)
    (Get-Process -Id @($tree) -ErrorAction SilentlyContinue | Measure-Object PrivateMemorySize64 -Sum).Sum
  `], { encoding: "utf8", windowsHide: true, timeout: 10000 }).trim());
}

async function benchmarkQueue() {
  const child = launch();
  const app = await attach();
  await until("Queue lock unavailable", () => app.evaluate("queueWritable"));
  const memory = async () => {
    await app.command("HeapProfiler.collectGarbage", {});
    const { usedSize } = await app.command("Runtime.getHeapUsage", {});
    return { jsHeapBytes: usedSize, privateProcessTreeBytes: privateProcessBytes(child.pid) };
  };
  const before = await memory();
  await app.evaluate(`setTimeout(async () => {
    try {
      driverQueue = Array.from({ length: 400 }, (_, index) => ({
        key: "bench-" + index, instanceId: "BENCH-" + index, device: "Test device " + index,
        title: "Test driver", packageName: "test.cab", packageIndex: 0, state: "pending"
      }));
      windowsCandidates = driverQueue.map(item => ({
        key: item.key, packages: [{ name: item.packageName }],
        matches: [{ instanceId: item.instanceId, kind: "HardwareId" }]
      }));
      const core = window.__TAURI__.core;
      let active;
      const batches = [];
      window.__TAURI__.core = { ...core, invoke: async (name, args) => {
        if (name === "begin_queue_plan") {
          if (active) throw Error("A queue plan is already active");
          active = { id: "bench-plan-" + batches.length, previews: 0, backups: 0 };
          return active.id;
        }
        if (name === "inspect_package") return { inspectionId: String(args.requestId), sha256: "fixture", drivers: [{
          infPath: "test.inf", filesVerified: true, candidates: [
            { instanceId: args.update.instanceId, matchKind: "hardware" }
          ]
        }] };
        if (name === "preview_queue_installation") {
          if (!active || args.planId !== active.id) throw Error("Invalid queue plan ID");
          if (++active.previews % 10 === 0) await new Promise(resolve => setTimeout(resolve, 0));
          return { inspectionId: args.inspectionId, packageSha256: "fixture",
            currentVersion: "1.0", proposedVersion: "2.0", blockers: [], rollbackState: "source_available" };
        }
        if (name === "list_driver_backups") {
          if (!active || args.instanceId !== null) throw Error("Expected a batch backup listing");
          active.backups++;
          return [];
        }
        if (name === "end_queue_plan") {
          if (!active || args.planId !== active.id) throw Error("Invalid closing queue plan ID");
          batches.push(active);
          active = null;
          return;
        }
        if (name === "preview_installation" || name === "apply_driver_update") {
          throw Error("Unexpected queue benchmark command: " + name);
        }
        return core.invoke(name, args);
      } };
      selectTab(byId("queue-tab"), true);
      renderQueue();
      const list = byId("queue-list");
      const planMs = [];
      for (let trial = 0; trial < 3; trial++) {
        const start = performance.now();
        await buildQueuePlan();
        list.lastElementChild.getBoundingClientRect();
        planMs.push(performance.now() - start);
      }
      window.queueBenchmark = { planMs, rows: list.children.length, plans: queuePlans.size, batches };
    } catch (error) {
      window.queueBenchmark = { error: String(error) };
    }
  }, 0)`);
  const result = await until("Queue benchmark did not complete", () => app.evaluate("window.queueBenchmark"), 120000);
  if (result.error) throw Error(result.error);
  assert.equal(result.rows, 400);
  assert.equal(result.plans, 400);
  assert.deepEqual(result.batches, Array.from({ length: 3 }, (_, index) => ({
    id: `bench-plan-${index}`, previews: 400, backups: 1
  })));
  console.log(JSON.stringify({ ...result, before, after: await memory() }));
}

async function testQueueIntakeAndPackageSelection(app) {
  await app.evaluate(`(() => {
    const core = window.__TAURI__.core;
    const setItem = Storage.prototype.setItem;
    const stored = localStorage.getItem(queueStorage);
    const previousQueue = driverQueue;
    const previousCandidates = windowsCandidates;
    const previousDevicesById = devicesById;
    const previousUpdateDevice = updateDevice;
    const existing = { key: "old", instanceId: "BATCH-OLD", device: "Previous driver", title: "Already installed",
      packageName: "old.cab", packageIndex: 0, state: "installed" };
    driverQueue = [existing];
    if (!saveDriverQueue()) throw Error("Could not seed the queue fixture");
    const baseline = localStorage.getItem(queueStorage);
    const match = (instanceId, kind = "HardwareId") => ({ instanceId, kind, deviceName: instanceId });
    const candidate = { key: "batch-fixture", title: "Fixture driver", version: "2.0.0.0",
      matches: [match("BATCH-A"), match("BATCH-B"), match("BATCH-COMPATIBLE", "CompatibleId"), match("BATCH-OFF")],
      packages: [{ name: "same.cab", packageKey: "fixture-a" }, { name: "same.cab", packageKey: "fixture-b" }] };
    devicesById = new Map(candidate.matches.map(({ instanceId }) => [instanceId, {
      instanceId, name: instanceId, isPresent: instanceId !== "BATCH-OFF", driverVersion: "1.0.0.0"
    }]));
    windowsCandidates = [candidate];
    const state = window.queueIntakeTest = { candidate, calls: [], writes: [], baseline };
    window.__TAURI__.core = { ...core, Channel: window.PackageTestChannel, invoke: async (name, args) => {
      state.calls.push({ name, update: args?.update });
      if (state.allowInspection && name === "inspect_package") return null;
      throw Error("Unexpected queue selection command: " + name);
    } };
    Storage.prototype.setItem = function(key, value) {
      if (this === localStorage && key === queueStorage) {
        state.writes.push(JSON.parse(value));
        if (state.failWrite) throw new DOMException("Test queue write failed", "QuotaExceededError");
      }
      return setItem.call(this, key, value);
    };
    state.cleanup = () => {
      Storage.prototype.setItem = setItem;
      window.__TAURI__.core = core;
      if (stored === null) localStorage.removeItem(queueStorage);
      else localStorage.setItem(queueStorage, stored);
      clearQueueBatch();
      driverQueue = previousQueue;
      windowsCandidates = previousCandidates;
      devicesById = previousDevicesById;
      updateDevice = previousUpdateDevice;
      displayUpdateResults();
      renderQueue();
    };
    selectTab(byId("updates-tab"), true);
    displayUpdateResults(candidate.key);
  })()`);
  try {
    const choosePairs = `(() => {
      byId("start-queue-batch").click();
      const target = byId("queue-target");
      const file = byId("update-package");
      const pick = (select, value) => { select.value = value; select.dispatchEvent(new Event("change")); };
      const explicit = !target.value && !file.value && byId("queue-batch-pair").hidden && byId("review-queue-batch").disabled;
      const targets = [...target.options].slice(1).map(option => option.textContent);
      pick(target, "0");
      pick(file, "1");
      byId("queue-batch-pair").click();
      pick(target, "1");
      pick(file, "0");
      byId("queue-batch-pair").click();
      byId("review-queue-batch").click();
      const rows = [...byId("queue-batch-list").children];
      return { explicit, targets, count: byId("queue-batch-count").textContent, open: byId("queue-batch-dialog").open,
        review: rows.map(row => [row.querySelector("strong").textContent, row.textContent.includes("same.cab")]) };
    })()`;
    const selection = { explicit: true, targets: ["BATCH-A", "BATCH-B"], count: "Выбрано устройств · 2", open: true,
      review: [["BATCH-A", true], ["BATCH-B", true]] };
    assert.deepEqual(await app.evaluate(choosePairs), selection);
    // A theme switch with the batch dialog open keeps the batch and its review rows.
    assert.deepEqual(await app.evaluate(`(() => {
      const batch = queueBatch;
      const rows = [...byId("queue-batch-list").children];
      for (const theme of ["dark", "light"]) {
        const radio = document.querySelector('input[name="theme"][value="' + theme + '"]');
        radio.checked = true;
        radio.dispatchEvent(new Event("change", { bubbles: true }));
      }
      const after = [...byId("queue-batch-list").children];
      return { same: queueBatch === batch, pairs: queueBatch.pairs.size, count: byId("queue-batch-count").textContent,
        open: byId("queue-batch-dialog").open, rows: after.length === rows.length && after.every((row, index) => row === rows[index]) };
    })()`), { same: true, pairs: 2, count: "Выбрано устройств · 2", open: true, rows: true });
    assert.equal(await app.evaluate(`(() => {
      byId("back-queue-batch").click();
      byId("cancel-queue-batch").click();
      const state = window.queueIntakeTest;
      return !byId("queue-batch-dialog").open && !byId("start-queue-batch").hidden &&
        localStorage.getItem(queueStorage) === state.baseline && JSON.stringify(driverQueue) === state.baseline &&
        !state.writes.length && !state.calls.length;
    })()`), true, "Cancelling the batch changed the queue");
    assert.deepEqual(await app.evaluate(choosePairs), selection);
    assert.equal(await app.evaluate(`(() => {
      const state = window.queueIntakeTest;
      windowsCandidates = [...windowsCandidates];
      displayUpdateResults(state.candidate.key);
      byId("confirm-queue-batch").click();
      return !byId("queue-batch-dialog").open && !queueBatch && !byId("start-queue-batch").hidden &&
        byId("queue-batch-status").textContent.includes("Результаты изменились") &&
        localStorage.getItem(queueStorage) === state.baseline && JSON.stringify(driverQueue) === state.baseline &&
        !state.writes.length && !state.calls.length;
    })()`), true, "Refreshing the results left a stale batch available to confirm");
    assert.deepEqual(await app.evaluate(choosePairs), selection);
    assert.equal(await app.evaluate(`(() => {
      const state = window.queueIntakeTest;
      state.failWrite = true;
      byId("confirm-queue-batch").click();
      return byId("queue-batch-dialog").open && byId("queue-batch-list").childElementCount === 2 &&
        byId("queue-batch-confirm-status").textContent.includes("Не удалось сохранить очередь") &&
        state.writes.length === 1 && !state.calls.length && JSON.stringify(driverQueue) === state.baseline &&
        localStorage.getItem(queueStorage) === state.baseline;
    })()`), true, "A batch write failure did not preserve the queue and review");
    const result = await app.evaluate(`(() => {
      const state = window.queueIntakeTest;
      state.failWrite = false;
      state.writes.length = 0;
      byId("confirm-queue-batch").click();
      driverQueue = loadDriverQueue(false);
      state.queued = driverQueue[1];
      return { open: byId("queue-batch-dialog").open, writes: state.writes.length, calls: state.calls,
        items: driverQueue.map(({ instanceId, packageIndex, packageKey, state }) => [instanceId, packageIndex, packageKey, state]) };
    })()`);
    assert.deepEqual(result, { open: false, writes: 1, calls: [], items: [
      ["BATCH-OLD", 0, null, "installed"], ["BATCH-A", 1, "fixture-b", "pending"], ["BATCH-B", 0, "fixture-a", "pending"]
    ] });

    await app.evaluate(`(() => {
      const state = window.queueIntakeTest;
      state.allowInspection = true;
      windowsCandidates = [{ ...state.candidate, packages: [...state.candidate.packages].reverse() }];
      renderQueue();
      byId("queue-tab").click();
      byId("queue-next").click();
    })()`);
    await until("Reordered queue package was not inspected", () => app.evaluate("!busy && window.queueIntakeTest.calls.length === 1"));
    const sameNameTests = await app.evaluate(`(() => {
      const { candidate, queued, calls } = window.queueIntakeTest;
      const checkSelection = () => {
        renderQueue();
        byId("queue-tab").click();
        const action = byId("queue-next").textContent;
        byId("queue-next").click();
        return { action, opensUpdate: !byId("updates").hidden && byId("update-details").textContent.includes(candidate.title),
          inspections: calls.length };
      };
      windowsCandidates = [{ ...candidate, packages: [candidate.packages[0], { name: "same.cab", packageKey: "fixture-c" }] }];
      selectTab(byId("updates-tab"), true);
      displayUpdateResults(candidate.key);
      const target = byId("queue-target");
      target.value = "1";
      target.dispatchEvent(new Event("change"));
      const missingKey = checkSelection();
      const { packageKey, ...legacy } = queued;
      const file = byId("update-package");
      file.value = "1";
      file.dispatchEvent(new Event("change"));
      [...byId("update-actions").querySelectorAll("button")]
        .find(button => button.textContent === "Заменить файл в очереди")?.click();
      const replaced = loadDriverQueue(false).map(({ instanceId, packageKey }) => [instanceId, packageKey]);
      driverQueue = [legacy];
      windowsCandidates = [candidate];
      const ambiguousLegacy = checkSelection();
      windowsCandidates = [{ ...candidate, packages: [candidate.packages[0], { name: "different.cab", packageKey: "fixture-d" }] }];
      const { action: uniqueLegacy } = checkSelection();
      return { missingKey, replaced, ambiguousLegacy, uniqueLegacy };
    })()`);
    const choosesFile = { action: "Выбрать файл", opensUpdate: true, inspections: 1 };
    assert.deepEqual(sameNameTests, { missingKey: choosesFile,
      replaced: [["BATCH-OLD", null], ["BATCH-A", "fixture-c"], ["BATCH-B", "fixture-a"]],
      ambiguousLegacy: choosesFile,
      uniqueLegacy: "Подготовить следующий" });
    await until("Unique legacy file was not inspected", () => app.evaluate("!busy && window.queueIntakeTest.calls.length === 2"));
    assert.deepEqual(await app.evaluate("window.queueIntakeTest.calls"), [
      { name: "inspect_package", update: { key: "batch-fixture", index: 0, packageKey: "fixture-b", instanceId: "BATCH-A" } },
      { name: "inspect_package", update: { key: "batch-fixture", index: 0, packageKey: "fixture-a", instanceId: "BATCH-A" } }
    ]);
  } finally {
    await app.evaluate("window.queueIntakeTest.cleanup()");
  }
}

async function testCachedUpdates(app) {
  await until("Cached updates test needs an idle app", () => app.evaluate("!busy"));
  const result = await app.evaluate(`(async () => {
    const core = window.__TAURI__.core;
    const saved = { windowsCandidates, driverQueue, selectedDeviceId, queueBatch };
    const calls = [];
    const device = devices.find(item => item.isPresent && item.driverVersion);
    const cachedKey = "ca1950c6-f57b-4c6d-ae0e-cd6d00769021:3";
    const match = { instanceId: device.instanceId, deviceName: "Сетевой адаптер", hardwareIdentifier: "PCI_FIXTURE_ID", kind: "HardwareId" };
    const fixture = {
      version: 1, checkedAt: new Date(Date.now() - 5 * 60000).toISOString(), windowsVersion: "", deviceFingerprint: "",
      candidates: [
        { key: cachedKey, title: '<img src=x onerror="window.cacheXss=1">', provider: "Intel", driverClass: "Net", size: 40265318, matches: [match] },
        { key: null, title: "Cached plain update", matches: [] }
      ]
    };
    const fresh = {
      candidates: [{ key: "fresh-update", title: "Fresh update", packages: [{ name: "fresh.cab", packageKey: "fixture-fresh" }], matches: [match] }],
      isPartial: false, skippedEntries: 0, warnings: [], policyNote: null
    };
    const forbidden = ["inspect_package", "apply_driver_update", "begin_queue_plan", "preview_installation",
      "restore_driver_backup", "rollback_driver_with_windows", "create_driver_backup"];
    window.cacheXss = undefined;
    window.__TAURI__.core = { ...core, invoke: async (name, args) => {
      calls.push(name);
      if (forbidden.includes(name)) throw Error("Unexpected call " + name);
      if (name === "cached_updates") return fixture;
      if (name === "scan_inventory") return inventory;
      if (name === "list_update_rules") return [...updateRules.values()];
      if (name === "search_updates") return fresh;
      return core.invoke(name, args);
    } };
    const text = id => byId(id).textContent;
    const rejected = async (name, args) => { try { await invoke(name, args); return "accepted"; } catch (error) { return String(error); } };
    try {
      windowsCandidates = null;
      await loadCachedUpdates();
      selectTab(byId("updates-tab"), true);
      const rows = [...byId("update-list").children];
      const searchedAtLoad = calls.includes("search_updates");
      rows[0].click();
      const display = {
        rows: rows.length, badges: rows.every(row => row.textContent.includes("Из прошлой проверки")),
        status: text("update-status"), meta: text("updates-meta"), details: text("update-details"),
        actionControls: byId("update-details").querySelectorAll("[data-update-action]").length,
        actionBarHidden: byId("update-actions").hidden,
        images: byId("update-list").querySelectorAll("img").length + byId("update-details").querySelectorAll("img").length,
        xss: window.cacheXss, searchedAtLoad,
        facts: byId("update-details").querySelector(".update-facts")?.textContent ?? "",
        consequence: !!byId("update-actions").querySelector(".consequence"), ruleToggle: !!byId("update-rule-toggle")
      };
      // «Сведения» is display only: opening it adds no action control and no catalog button.
      byId("update-technical-toggle").click();
      display.technicalOpen = !byId("update-technical").hidden;
      display.actionControlsAfterDetails = byId("update-details").querySelectorAll("[data-update-action]").length;
      display.catalogInDetails = [...byId("update-details").querySelectorAll("button")]
        .some(button => button.textContent === "Открыть в каталоге Microsoft");
      const refused = [
        await rejected("set_update_rule", { key: cachedKey, action: "hide" }),
        await rejected("open_update_catalog", { key: cachedKey })
      ];
      driverQueue = [{ key: cachedKey, instanceId: device.instanceId, device: "Test", title: "Cached", packageName: "x.cab",
        packageIndex: 0, state: "pending" }];
      selectedDeviceId = device.instanceId;
      displayUpdateResults();
      const controls = {
        reason: queueNextAction(driverQueue[0]).reason,
        batchHidden: byId("start-queue-batch").hidden,
        deviceActionHidden: byId("open-device-updates").hidden,
        windowsCandidates: windowsCandidates === null
      };
      await refreshInventory();
      const rescan = {
        cache: cachedUpdates === null, empty: text("update-empty"), rows: byId("update-list").children.length, meta: text("updates-meta")
      };
      await loadCachedUpdates();
      const reloaded = cachedUpdates !== null;
      await searchUpdates();
      byId("update-list").children[0]?.click();
      const search = {
        reloaded, cache: cachedUpdates === null, rows: [...byId("update-list").children].map(row => row.textContent),
        prepare: [...byId("update-actions").querySelectorAll("button")].some(button => button.textContent === "Проверить пакет"),
        details: text("update-details"), status: text("update-status"), meta: text("updates-meta")
      };
      return { display, refused, controls, rescan, search, calls };
    } finally {
      window.__TAURI__.core = core;
      ({ windowsCandidates, driverQueue, selectedDeviceId, queueBatch } = saved);
      cachedUpdates = null;
      displayUpdateResults();
      renderQueue();
    }
  })()`, true);
  const { display, refused, controls, rescan, search, calls } = result;
  assert.equal(display.rows, 2);
  assert.equal(display.badges, true);
  assert.match(display.status, /проверено 5 минут назад/);
  assert.match(display.status, /Проверить обновления/);
  assert.match(display.meta, /^Windows Update · Последняя проверка (сегодня|вчера) в \d\d:\d\d · сохранённый список$/);
  assert.match(display.details, /результат прошлой проверки/);
  assert.equal(display.actionControls, 0);
  assert.equal(display.actionBarHidden, true);
  assert.match(display.facts, /38,4 МиБ/);
  assert.deepEqual([display.consequence, display.ruleToggle, display.technicalOpen, display.actionControlsAfterDetails, display.catalogInDetails],
    [false, false, true, 0, false]);
  assert.equal(display.images, 0);
  assert.equal(display.xss, undefined);
  assert.equal(display.searchedAtLoad, false);
  assert.deepEqual(refused, Array(2).fill("Запустите поиск Windows Update повторно."));
  assert.deepEqual(controls, { reason: "Нужна новая проверка Windows Update.", batchHidden: true, deviceActionHidden: true, windowsCandidates: true });
  assert.deepEqual(rescan, {
    cache: true, empty: "Нажмите «Проверить обновления»", rows: 0, meta: "Windows Update · Проверка ещё не выполнялась"
  });
  assert.match(search.meta, /^Windows Update · Последняя проверка (сегодня|вчера) в \d\d:\d\d$/);
  assert.equal(search.reloaded, true);
  assert.equal(search.cache, true);
  assert.equal(search.rows.length, 1);
  assert.doesNotMatch(search.details, /прошлой проверки/);
  assert.doesNotMatch(search.rows[0], /Из прошлой проверки/);
  assert.equal(search.prepare, true);
  assert.deepEqual(calls.filter(name => name !== "list_driver_changes" && name !== "list_recent_driver_changes"), [
    "cached_updates", "list_update_rules", "set_update_rule", "open_update_catalog", "scan_inventory",
    "cached_updates", "list_update_rules", "scan_inventory", "search_updates", "list_update_rules"
  ]);
}
async function testCatalogSearch(app) {
  await until("Catalog search test needs an idle app", () => app.evaluate("!busy"));
  const result = await app.evaluate(`(async () => {
    const core = window.__TAURI__.core;
    const saved = { windowsCandidates, driverQueue, selectedDeviceId, queueBatch };
    const calls = [];
    const handlers = {};
    const hostile = '<img src=x onerror="window.catalogXss=1">';
    const maxPackage = 512 * 1024 * 1024;
    const forbidden = ["apply_driver_update", "preview_installation", "create_driver_backup", "restore_driver_backup",
      "rollback_driver_with_windows"];
    window.catalogXss = undefined;
    window.__TAURI__.core = { ...core, invoke: async (name, args) => {
      calls.push({ name, args });
      if (forbidden.includes(name)) throw Error("Unexpected call " + name);
      if (handlers[name]) return handlers[name](args);
      if (name.includes("catalog") || name === "inspect_package") throw Error("Unmocked call " + name);
      if (name === "scan_inventory") return inventory;
      return core.invoke(name, args);
    } };
    const text = id => byId(id).textContent;
    const idle = async () => {
      await new Promise(resolve => setTimeout(resolve, 0));
      while (busy) await new Promise(resolve => setTimeout(resolve, 20));
      await new Promise(resolve => setTimeout(resolve, 0));
    };
    const group = () => byId("device-details").querySelector("[data-catalog-results]");
    const count = name => calls.filter(call => call.name === name).length;
    const buttons = () => [...group().querySelectorAll("button")];
    const entry = (n, extra = {}) => ({ updateId: "00000000-0000-0000-0000-00000000000" + n, title: "Fixture driver " + n,
      products: "Windows 11", classification: "Drivers (Networking)", lastUpdated: "2026-03-23", version: "2.1.5." + n,
      size: 389173, comparison: "older", ...extra });
    const found = {
      queries: [hostile, "PCI_FIXTURE_BROAD"], query: hostile, rows: 25, total: 1000, maxPackage,
      entries: [
        entry(1, { title: hostile, products: hostile, classification: hostile, version: hostile, comparison: "newer" }),
        entry(2, { version: null, comparison: "unknown" }),
        entry(3, { size: maxPackage + 1, comparison: "unknown" })
      ]
    };
    const out = {};
    try {
      selectTab(byId("devices-tab"), true);
      let device = null;
      for (const row of byId("device-list").querySelectorAll(".row")) {
        row.click();
        if (!byId("open-catalog").hidden) { device = devicesById.get(selectedDeviceId.toUpperCase()); break; }
      }
      if (!device) throw Error("The fixture inventory has no device with a hardware id");
      out.title = byId("open-catalog").title;

      handlers.search_catalog = () => found;
      handlers.open_catalog = () => null;
      byId("open-catalog").click();
      await idle();
      let shown = group();
      const largeButton = () => buttons()[2];
      out.found = {
        entries: shown.querySelectorAll(".catalog-entry").length, text: shown.textContent,
        images: byId("device-details").querySelectorAll("img").length, xss: window.catalogXss,
        status: text("inventory-status"), after: shown.previousElementSibling.firstElementChild.textContent,
        searchArgs: calls.find(call => call.name === "search_catalog").args,
        labels: buttons().map(button => button.textContent), disabled: buttons().map(button => button.disabled),
        largeTitle: largeButton().title
      };
      updateActions();
      out.found.largeStillDisabled = largeButton().disabled;
      out.found.firstEnabled = !buttons()[0].disabled;
      buttons().at(-1).click();
      await idle();
      out.browserCall = calls.filter(call => call.name === "open_catalog").at(-1).args;

      handlers.catalog_download_url = args => {
        if (args.updateId !== found.entries[0].updateId) throw Error("Wrong update id " + args.updateId);
        return "https://catalog.s.download.windowsupdate.com/d/fixture.cab";
      };
      handlers.inspect_package = () => ({ name: "fixture.cab", sha256: "catalog-sha", inspectionId: "catalog-1",
        drivers: [{ infPath: "other.inf", filesVerified: true, issues: [],
          candidates: [{ instanceId: "OTHER\\\\DEVICE", name: "Other device", matchKind: "hardware" }] }] });
      buttons()[0].click();
      await idle();
      out.inspected = {
        tab: !byId("packages").hidden, url: packageAddress.value, status: text("package-status"),
        tone: byId("package-status").dataset.tone, args: calls.find(call => call.name === "inspect_package").args.url,
        downloadArgs: calls.find(call => call.name === "catalog_download_url").args
      };

      selectTab(byId("devices-tab"), true);
      byId("open-catalog").click();
      await idle();
      const inspections = count("inspect_package");
      handlers.catalog_download_url = () => { throw "Каталог Microsoft не дал ссылку на пакет CAB."; };
      buttons()[0].click();
      await idle();
      out.noLink = { status: text("inventory-status"), tone: byId("inventory-status").dataset.tone,
        inspections: count("inspect_package") - inspections };

      handlers.search_catalog = () => { throw "Страница каталога Microsoft изменилась, приложение не может её прочитать."; };
      const searches = count("search_catalog");
      byId("open-catalog").click();
      await idle();
      out.failed = { status: text("inventory-status"), tone: byId("inventory-status").dataset.tone,
        entries: group().querySelectorAll(".catalog-entry").length, labels: buttons().map(button => button.textContent) };
      buttons().at(-1).click();
      await idle();
      out.failed.browserCall = calls.filter(call => call.name === "open_catalog").at(-1).args;
      byId("open-catalog").click();
      await idle();
      out.failed.searches = count("search_catalog") - searches;

      handlers.search_catalog = () => ({ queries: ["PCI_FIXTURE_BROAD"], query: null, rows: 0, total: null, maxPackage, entries: [] });
      byId("open-catalog").click();
      await idle();
      out.empty = { status: text("inventory-status"), group: group().textContent, labels: buttons().map(button => button.textContent) };
      buttons().at(-1).click();
      await idle();
      out.empty.browserCall = calls.filter(call => call.name === "open_catalog").at(-1).args;

      handlers.search_catalog = () => ({ queries: [], query: null, rows: 0, total: null, maxPackage, entries: [] });
      const opened = count("open_catalog");
      group().remove();
      byId("open-catalog").click();
      await idle();
      out.unsearchable = { group: !!group(), opened: count("open_catalog") - opened,
        args: calls.filter(call => call.name === "open_catalog").at(-1).args };

      handlers.search_catalog = () => found;
      byId("open-catalog").click();
      await idle();
      out.beforeRescan = !!group() && catalogResults.has(device.instanceId);
      await refreshInventory();
      out.rescan = { group: !!group(), cached: catalogResults.size };
      out.calls = calls.map(call => call.name);
      return out;
    } finally {
      window.__TAURI__.core = core;
      ({ windowsCandidates, driverQueue, selectedDeviceId, queueBatch } = saved);
      cachedUpdates = null;
      catalogResults.clear();
      packageAddress.value = "";
      displayUpdateResults();
      renderQueue();
    }
  })()`, true);
  const hostile = '<img src=x onerror="window.catalogXss=1">';
  assert.match(result.title, /каталоге Microsoft по ИД оборудования .*отправляется на сайт Microsoft/);
  const { found } = result;
  assert.equal(found.entries, 3);
  assert.equal(found.images, 0);
  assert.equal(found.xss, undefined);
  assert.ok(found.text.includes(hostile), "Hostile catalog text was not shown as plain text");
  assert.match(found.text, /Новее установленной/);
  assert.match(found.text, /Не указана/);
  assert.match(found.text, /из 1000\+/);
  assert.match(found.text, /Более общие ИД не проверялись\./);
  assert.match(found.text, /Совпадение ИД в каталоге не гарантирует/);
  assert.match(found.text, /23\.03\.2026/);
  assert.equal(found.status, "Каталог Microsoft: найдено 3.");
  assert.equal(found.after, "Драйвер");
  assert.equal(typeof found.searchArgs.instanceId, "string");
  assert.deepEqual(found.labels, Array(3).fill("Скачать и проверить").concat("Открыть каталог в браузере"));
  assert.deepEqual(found.disabled, [false, false, true, false]);
  assert.match(found.largeTitle, /больше 512 МиБ/);
  assert.equal(found.largeStillDisabled, true);
  assert.equal(found.firstEnabled, true);
  assert.deepEqual(result.browserCall, { instanceId: found.searchArgs.instanceId, query: hostile });
  assert.equal(result.inspected.tab, true);
  assert.equal(result.inspected.url, "https://catalog.s.download.windowsupdate.com/d/fixture.cab");
  assert.equal(result.inspected.args, result.inspected.url);
  assert.deepEqual(result.inspected.downloadArgs, { updateId: "00000000-0000-0000-0000-000000000001" });
  assert.match(result.inspected.status, /В пакете нет INF, совпавшего с/);
  assert.equal(result.inspected.tone, "warning");
  assert.match(result.noLink.status, /Не удалось получить ссылку на пакет из каталога\. .*не дал ссылку на пакет CAB\. Откройте каталог в браузере\./);
  assert.equal(result.noLink.tone, "error");
  assert.equal(result.noLink.inspections, 0);
  assert.match(result.failed.status, /^Не удалось выполнить поиск в каталоге Microsoft\. Страница каталога Microsoft изменилась/);
  assert.equal(result.failed.tone, "error");
  assert.equal(result.failed.entries, 0);
  assert.deepEqual(result.failed.labels, ["Открыть каталог в браузере"]);
  assert.deepEqual(result.failed.browserCall, { instanceId: found.searchArgs.instanceId, query: null });
  assert.equal(result.failed.searches, 2, "An error was cached instead of retried");
  assert.equal(result.empty.status, "Каталог Microsoft не нашёл драйверов для этого устройства.");
  assert.match(result.empty.group, /не нашёл драйверов/);
  assert.deepEqual(result.empty.labels, ["Открыть каталог в браузере"]);
  assert.deepEqual(result.empty.browserCall, { instanceId: found.searchArgs.instanceId, query: "PCI_FIXTURE_BROAD" });
  assert.deepEqual(result.unsearchable, { group: false, opened: 1, args: { instanceId: found.searchArgs.instanceId, query: null } });
  assert.equal(result.beforeRescan, true);
  assert.deepEqual(result.rescan, { group: false, cached: 0 });
}
async function testBackupAll(app) {
  await until("Backup-all test needs an idle app", () => app.evaluate("!busy"));
  const result = await app.evaluate(`(async () => {
    const core = window.__TAURI__.core;
    const saved = { backupLibrary };
    const calls = [];
    const hostile = '<img src=x onerror="window.backupXss=1">';
    const forbidden = ["apply_driver_update", "preview_installation", "create_driver_backup", "restore_driver_backup",
      "rollback_driver_with_windows"];
    let run = null;
    window.backupXss = undefined;
    window.__TAURI__.core = { ...core, Channel: class { onmessage = null; }, invoke: async (name, args) => {
      calls.push(name);
      if (forbidden.includes(name)) throw Error("Unexpected call " + name);
      if (name === "backup_all_drivers") {
        const channel = args.onProgress;
        channel.onmessage({ done: 0, total: 3, current: "Device A" });
        channel.onmessage({ done: 1, total: 3, current: "Device B" });
        return new Promise((resolve, reject) => { run = { channel, resolve, reject }; });
      }
      if (name === "cancel_backup_all") return true;
      if (name === "list_driver_backups") return [];
      return core.invoke(name, args);
    } };
    const text = id => byId(id).textContent;
    const idle = async () => {
      await new Promise(resolve => setTimeout(resolve, 0));
      while (busy) await new Promise(resolve => setTimeout(resolve, 20));
      await new Promise(resolve => setTimeout(resolve, 0));
    };
    const started = async () => {
      while (!run) await new Promise(resolve => setTimeout(resolve, 10));
      await new Promise(resolve => setTimeout(resolve, 0));
    };
    const item = (name, outcome, extra = {}) => ({ instanceId: "ROOT\\\\" + name, deviceName: name, publishedInf: "oem1.inf",
      driverVersion: "1.2.3.4", provider: "Vendor", outcome, detail: null, directory: null, ...extra });
    const out = {};
    try {
      selectTab(byId("backups-tab"), true);
      await idle();
      byId("backup-all").click();
      await started();
      out.during = { busy, disabled: byId("backup-all").disabled, cancelHidden: byId("cancel-backup-all").hidden,
        cancelDisabled: byId("cancel-backup-all").disabled, progressHidden: byId("backup-all-progress").hidden,
        progress: [byId("backup-all-progress").value, byId("backup-all-progress").max], status: text("library-status") };
      byId("cancel-backup-all").click();
      await new Promise(resolve => setTimeout(resolve, 0));
      run.channel.onmessage({ done: 2, total: 3, current: "Device C" });
      out.cancel = { status: text("library-status"), calls: calls.filter(name => name === "cancel_backup_all").length };
      run.resolve({ total: 6, cancelled: false, skippedInbox: 2, items: [
        item(hostile, "saved", { provider: hostile, directory: hostile }),
        item("Second", "saved"), item("Big GPU", "too_large", { detail: "Пакет драйвера занимает 3000 МБ." }),
        item("Full disk", "no_space", { detail: hostile }), item("Broken", "failed", { detail: "Не удалось." }),
        item("Old", "already_saved")
      ] });
      await idle();
      out.report = { rows: byId("backup-all-list").children.length, text: text("backup-all-list"),
        images: byId("backups").querySelectorAll("img").length, xss: window.backupXss, count: text("backup-all-count"),
        shown: !byId("backup-all-result").hidden, status: text("library-status"), tone: byId("library-status").dataset.tone,
        cancelHidden: byId("cancel-backup-all").hidden, progressHidden: byId("backup-all-progress").hidden, busy,
        enabled: !byId("backup-all").disabled, listed: calls.filter(name => name === "list_driver_backups").length };

      run = null;
      byId("backup-all").click();
      await started();
      run.reject("Диск недоступен.");
      await idle();
      out.rejected = { status: text("library-status"), tone: byId("library-status").dataset.tone,
        cancelHidden: byId("cancel-backup-all").hidden, progressHidden: byId("backup-all-progress").hidden, busy };

      run = null;
      byId("backup-all").click();
      await started();
      run.resolve({ total: 5, cancelled: true, skippedInbox: 2, items: [item("First", "saved")] });
      await idle();
      out.cancelled = { status: text("library-status"), tone: byId("library-status").dataset.tone };

      run = null;
      byId("backup-all").click();
      await started();
      run.resolve({ total: 0, cancelled: false, skippedInbox: 0, items: [] });
      await idle();
      out.none = { status: text("library-status"), tone: byId("library-status").dataset.tone };
      return out;
    } finally {
      window.__TAURI__.core = core;
      backupLibrary = saved.backupLibrary;
      backupAllReport = null;
      byId("backup-all-result").hidden = true;
    }
  })()`, true);
  assert.equal(result.during.busy, true);
  assert.equal(result.during.disabled, true);
  assert.equal(result.during.cancelHidden, false);
  assert.equal(result.during.cancelDisabled, false);
  assert.equal(result.during.progressHidden, false);
  assert.deepEqual(result.during.progress, [1, 3]);
  assert.equal(result.during.status, "Копирование 2 из 3: Device B");
  assert.equal(result.cancel.status, "Остановка копирования…", "A late progress message replaced the stop status");
  assert.equal(result.cancel.calls, 1);
  const { report } = result;
  assert.equal(report.rows, 6);
  assert.equal(report.images, 0);
  assert.equal(report.xss, undefined);
  assert.ok(report.text.includes('<img src=x onerror="window.backupXss=1">'), "Hostile text was not shown as plain text");
  for (const label of ["Сохранено", "Копия уже есть", "Слишком большой пакет", "Недостаточно места на диске", "Не сохранено"]) {
    assert.ok(report.text.includes(label), "Missing label " + label);
  }
  assert.equal(report.count, "6");
  assert.equal(report.shown, true);
  assert.match(report.status, /Сохранено 3 из 6\./);
  assert.match(report.status, /Из них уже были: 1\./);
  assert.match(report.status, /Не сохранено: 3\./);
  assert.match(report.status, /«Big GPU»: Пакет драйвера занимает 3000 МБ\./);
  assert.match(report.status, /Встроенные драйверы Windows не копируются \(2\)\./);
  assert.equal(report.tone, "warning");
  assert.equal(report.cancelHidden, true);
  assert.equal(report.progressHidden, true);
  assert.equal(report.busy, false);
  assert.equal(report.enabled, true);
  assert.ok(report.listed >= 1, "The backup library was not refreshed after the run");
  assert.deepEqual(result.rejected, { status: "Не удалось сохранить драйверы. Диск недоступен.", tone: "error",
    cancelHidden: true, progressHidden: true, busy: false });
  assert.match(result.cancelled.status, /^Копирование остановлено\. Сохранено 1 из 5\. .*\(2\)\.$/);
  assert.equal(result.cancelled.tone, "warning");
  assert.deepEqual(result.none, { status: "Сторонних драйверов у подключённых устройств нет.", tone: "ok" });
}
async function testBackupLibraryDelete(app) {
  await until("Backup library test needs an idle app", () => app.evaluate("!busy"));
  const result = await app.evaluate(`(async () => {
    const core = window.__TAURI__.core;
    const saved = { backupLibrary, filter: backupFilter.value };
    const calls = [];
    const listedWhileBusy = [];
    const hostile = '<img src=x onerror="window.libraryXss=1">';
    const forbidden = ["apply_driver_update", "preview_installation", "create_driver_backup", "restore_driver_backup",
      "rollback_driver_with_windows", "backup_all_drivers"];
    const entry = (device, name, createdAt, sizeBytes, extra = {}) => ({ instanceId: "ROOT-LIB-" + device,
      directory: "backup-" + name, publishedInf: "oem1.inf", driverVersion: "2.0.0.0", sha256: name.repeat(32).slice(0, 64),
      fileCount: 3, inbox: false, createdAt, sizeBytes, ...extra });
    const served = [entry("A", "AA", "2026-02-01T00:00:00Z", 1048576), entry("A", "BB", "2026-01-01T00:00:00Z", 2048),
      entry("B", "CC", "2026-01-15T00:00:00Z", null, { publishedInf: hostile, sha256: null })];
    let run = null;
    let reads = 0;
    window.libraryXss = undefined;
    window.__TAURI__.core = { ...core, invoke: async (name, args) => {
      calls.push([name, args]);
      if (forbidden.includes(name)) throw Error("Unexpected call " + name);
      if (name === "list_driver_backups") {
        listedWhileBusy.push(busy);
        return served.filter(item => !args.instanceId || item.instanceId === args.instanceId);
      }
      if (name === "delete_driver_backup") return new Promise((resolve, reject) => { run = { args, resolve, reject }; });
      return core.invoke(name, args);
    } };
    const text = id => byId(id).textContent;
    const wait = () => new Promise(resolve => setTimeout(resolve, 0));
    const idle = async () => {
      await wait();
      while (busy) await new Promise(resolve => setTimeout(resolve, 20));
      await wait();
    };
    const deleteCalls = () => calls.filter(([name]) => name === "delete_driver_backup").length;
    const select = async index => {
      byId("backup-list").children[index].click();
      await wait();
      const button = [...byId("backup-details").querySelectorAll("button")].find(item => item.textContent === "Удалить копию");
      return button;
    };
    const dialog = byId("backup-delete-dialog");
    const dialogState = () => ({ open: dialog.open, text: text("backup-delete-text"), warning: text("backup-delete-warning"),
      warningShown: !byId("backup-delete-warning").hidden, focus: document.activeElement.id });
    const section = document.createElement("section");
    section.id = "device-recovery";
    document.body.append(section);
    recoveryReaders.set(section, { requested: true, async read() { reads++; }, onError() {} });
    const out = {};
    try {
      selectTab(byId("backups-tab"), true);
      await idle();
      setRecoveryView(false);
      backupFilter.value = "";
      backupLibrary = served.slice();
      filterBackupLibrary();
      out.subtitles = [...byId("backup-list").children].map(row => row.textContent);
      out.count = text("backup-count");

      let opener = await select(0);
      out.fields = text("backup-details");
      opener.focus();
      opener.click();
      out.newest = dialogState();
      byId("cancel-backup-delete").click();
      await wait();
      out.cancelled = { open: dialog.open, focusIsOpener: document.activeElement === opener, deletes: deleteCalls() };

      opener.click();
      busy = true;
      byId("confirm-backup-delete").click();
      busy = false;
      out.busyConfirm = { ...dialogState(), deletes: deleteCalls() };
      dialog.close();
      await wait();

      opener = await select(0);
      opener.click();
      byId("confirm-backup-delete").click();
      while (!run) await new Promise(resolve => setTimeout(resolve, 10));
      await wait();
      out.during = { args: run.args, busy, buttonDisabled: opener.disabled, status: text("library-status"), open: dialog.open };
      run.resolve(true);
      await idle();
      out.deleted = { rows: byId("backup-list").children.length, status: text("library-status"),
        tone: byId("library-status").dataset.tone, count: text("backup-count"), reads,
        focusInList: byId("backup-list").contains(document.activeElement) };

      opener = await select(0);
      opener.click();
      out.single = dialogState();
      byId("cancel-backup-delete").click();
      await wait();

      run = null;
      const before = listedWhileBusy.length;
      opener.click();
      byId("confirm-backup-delete").click();
      while (!run) await new Promise(resolve => setTimeout(resolve, 10));
      run.reject("Копия изменилась после чтения списка. Обновите список.");
      await idle();
      out.rejected = { status: text("library-status"), tone: byId("library-status").dataset.tone, rows: byId("backup-list").children.length,
        rereadWhileBusy: listedWhileBusy.slice(before).includes(true), reads };

      run = null;
      opener = await select(2);
      opener.click();
      out.unknown = dialogState();
      byId("confirm-backup-delete").click();
      while (!run) await new Promise(resolve => setTimeout(resolve, 10));
      out.unknownArgs = run.args;
      run.resolve(false);
      await idle();
      out.incomplete = { status: text("library-status"), tone: byId("library-status").dataset.tone,
        rows: byId("backup-list").children.length, images: byId("backups").querySelectorAll("img").length };
      out.xss = window.libraryXss;
      out.busyAtEnd = busy;
      return out;
    } finally {
      window.__TAURI__.core = core;
      section.remove();
      if (dialog.open) dialog.close();
      busy = false;
      backupLibrary = saved.backupLibrary;
      backupFilter.value = saved.filter;
      filterBackupLibrary();
    }
  })()`, true);
  assert.match(result.subtitles[0], /1 МиБ/);
  assert.match(result.subtitles[1], /2 КиБ/);
  assert.doesNotMatch(result.subtitles[2], /Б$/);
  assert.equal(result.count, "3 · не менее 1 МиБ");
  assert.match(result.fields, /Размер1 МиБ/);
  assert.equal(result.newest.open, true);
  assert.match(result.newest.text, /^«Устройство вне списка», драйвер 2\.0\.0\.0 • oem1\.inf\. Освободится 1 МиБ\. Удалённую копию нельзя вернуть\.$/);
  assert.equal(result.newest.warning, "Это самая новая копия для этого устройства. Останутся только более старые копии.");
  assert.equal(result.newest.focus, "cancel-backup-delete");
  assert.deepEqual(result.cancelled, { open: false, focusIsOpener: true, deletes: 0 });
  assert.equal(result.busyConfirm.open, true);
  assert.equal(result.busyConfirm.warning, "Дождитесь завершения текущей операции.");
  assert.equal(result.busyConfirm.deletes, 0);
  assert.deepEqual(result.during.args, { directory: "backup-AA", expectedSha256: "A".repeat(64), instanceId: "ROOT-LIB-A", newest: true });
  assert.equal(result.during.busy, true);
  assert.equal(result.during.buttonDisabled, true);
  assert.equal(result.during.status, "Удаление копии…");
  assert.equal(result.during.open, false);
  assert.deepEqual(result.deleted, { rows: 2, status: "Копия удалена. Освобождено 1 МиБ.", tone: "ok", count: "2 · не менее 2 КиБ", reads: 1, focusInList: true });
  assert.equal(result.single.warning, "Это единственная копия для этого устройства: вернуть этот драйвер из приложения будет нельзя.");
  assert.match(result.single.text, /Освободится 2 КиБ\./);
  assert.equal(result.rejected.status, "Не удалось удалить копию. Копия изменилась после чтения списка. Обновите список.");
  assert.equal(result.rejected.tone, "error");
  assert.equal(result.rejected.rereadWhileBusy, true, "The list was not read again before the app became idle");
  assert.equal(result.rejected.reads, 2);
  assert.equal(result.rejected.rows, 3);
  assert.equal(result.unknown.warningShown, true);
  assert.ok(result.unknown.text.includes('<img src=x onerror="window.libraryXss=1">'), "Hostile text was not shown as plain text");
  assert.doesNotMatch(result.unknown.text, /Освободится/);
  assert.deepEqual(result.unknownArgs, { directory: "backup-CC", expectedSha256: null, instanceId: "ROOT-LIB-B", newest: true });
  assert.equal(result.incomplete.tone, "warning");
  assert.match(result.incomplete.status, /при одном из следующих запусков/);
  assert.equal(result.incomplete.rows, 2);
  assert.equal(result.incomplete.images, 0);
  assert.equal(result.xss, undefined);
  assert.equal(result.busyAtEnd, false);
}
async function testShell(app) {
  await until("Shell test needs an idle app", () => app.evaluate("!busy"));
  const result = await app.evaluate(`(async () => {
    const core = window.__TAURI__.core;
    const saved = { driverQueue, windowsCandidates, lastUpdateCheck, windowsSearchPartial, devices, selectedDeviceId, backupLibrary,
      filter: deviceFilter.value, backupFilter: backupFilter.value };
    const calls = [];
    window.__TAURI__.core = { ...core, invoke: async (name, args) => {
      calls.push({ name, args });
      if (name === "search_catalog") return { queries: [], entries: [] };
      if (name === "open_catalog") return null;
      return core.invoke(name, args);
    } };
    const wait = () => new Promise(resolve => setTimeout(resolve, 0));
    const idle = async () => {
      await wait();
      while (busy) await new Promise(resolve => setTimeout(resolve, 20));
      await wait();
    };
    const state = id => id + ":" + byId(id).getAttribute("aria-selected");
    const press = (id, key) => {
      byId(id).focus();
      byId(id).dispatchEvent(new KeyboardEvent("keydown", { key, bubbles: true, cancelable: true }));
      return document.activeElement.id + ":" + document.activeElement.getAttribute("aria-selected");
    };
    const visibleHeadings = () => [...document.querySelectorAll("h1")].filter(heading => heading.getClientRects().length)
      .map(heading => heading.textContent);
    const out = {};
    try {
      // 1. Vertical tablist keyboard model.
      selectTab(byId("devices-tab"), true);
      out.keys = {
        orientation: document.querySelector('[role="tablist"]').getAttribute("aria-orientation"),
        down: press("devices-tab", "ArrowDown"), end: press("updates-tab", "End"),
        home: press("backups-tab", "Home"), wrap: press("devices-tab", "ArrowUp"), up: press("backups-tab", "ArrowUp")
      };
      // 2. Management actions live in the sidebar, outside the tablist; one h1 per section, named like its tab.
      const sidebar = document.querySelector("nav.sidebar");
      out.managed = ["scan", "export-report", "manage-catalog"].every(id =>
        sidebar.contains(byId(id)) && !byId(id).closest('[role="tablist"]'));
      out.headings = [];
      for (const tab of tabs) {
        selectTab(tab);
        out.headings.push([visibleHeadings(), tab.querySelector(".nav-label").textContent]);
      }
      selectTab(byId("devices-tab"), true);
      // 2a. The queue count must not overwrite the tab (icon and label survive).
      const tab = byId("queue-tab");
      driverQueue = ["A", "B"].map(key => ({ key, instanceId: key, device: "Test " + key, title: "Test driver",
        packageName: "test.cab", packageIndex: 0, state: "pending" }));
      renderQueue();
      out.queueTab = { icon: !!tab.querySelector(".nav-icon"), label: tab.querySelector(".nav-label").textContent,
        count: tab.querySelector(".nav-count").textContent };
      driverQueue = [];
      renderQueue();
      out.queueTabEmpty = { label: tab.querySelector(".nav-label").textContent, count: tab.querySelector(".nav-count").textContent };
      // 2b. A focused list that empties hands focus to the visible search field of its own panel.
      const row = byId("device-list").querySelector(".row:not([hidden])");
      row.focus();
      deviceFilter.value = "no-such-device-" + Date.now();
      filterDevices();
      out.deviceFocus = document.activeElement.id;
      deviceFilter.value = saved.filter;
      filterDevices();
      selectTab(byId("backups-tab"), true);
      await idle();
      setRecoveryView(false);
      backupLibrary = [{ instanceId: "ROOT-SHELL-A", directory: "backup-shell", publishedInf: "oem1.inf", driverVersion: "1.0.0.0",
        sha256: null, fileCount: 1, inbox: false, createdAt: "2026-02-01T00:00:00Z", sizeBytes: 10 }];
      updateActions();
      backupFilter.value = "";
      filterBackupLibrary();
      byId("backup-list").querySelector(".row").focus();
      backupFilter.value = "no-such-backup";
      filterBackupLibrary();
      out.backupFocus = [document.activeElement.id, byId("recent-change-filter").closest("[hidden]") !== null];
      backupFilter.value = saved.backupFilter;
      backupLibrary = saved.backupLibrary;
      updateActions();
      filterBackupLibrary();
      // 3. «Каталог Microsoft» goes through the device button.
      const withIds = devices.find(device => device.isPresent && device.hardwareIds?.some(id => id?.trim()));
      selectTab(byId("devices-tab"), true);
      deviceFilter.value = withIds.instanceId;
      filterDevices();
      byId("device-list").querySelector(".row:not([hidden])").click();
      const selectedFirst = selectedDeviceId === withIds.instanceId;
      selectTab(byId("updates-tab"), true);
      calls.length = 0;
      byId("manage-catalog").click();
      await idle();
      out.catalog = { selectedFirst, tab: state("devices-tab"), calls: calls.filter(call => call.name.includes("catalog"))
        .map(call => [call.name, call.args.instanceId]), expected: withIds.instanceId, title: byId("manage-catalog").title,
        enabled: !byId("manage-catalog").disabled };
      const template = devices[0];
      devices = [{ ...template, instanceId: "SHELL-NOHW", name: "Shell fixture", isPresent: true, problemCode: 0, hardwareIds: [] }];
      deviceFilter.value = "";
      filterDevices();
      byId("device-list").querySelector(".row:not([hidden])").click();
      selectTab(byId("updates-tab"), true);
      calls.length = 0;
      byId("manage-catalog").click();
      await idle();
      out.noIds = { open: !byId("open-catalog").hidden, calls: calls.length, tab: state("devices-tab"), focus: document.activeElement.id,
        text: byId("inventory-status").textContent, tone: byId("inventory-status").dataset.tone };
      devices = saved.devices;
      selectedDeviceId = saved.selectedDeviceId;
      deviceFilter.value = saved.filter;
      filterDevices();
      // 4. Check times.
      const now = new Date(2026, 11, 12, 15, 0);
      out.times = [checkTime(new Date(2026, 11, 12, 14, 32), now), checkTime(new Date(2026, 11, 11, 9, 5), now),
        checkTime(new Date(2026, 11, 11, 23, 59), new Date(2026, 11, 12, 0, 1)),
        checkTime(new Date(2026, 11, 10, 9, 5), now) === timeFormat.format(new Date(2026, 11, 10, 9, 5)),
        checkTime(new Date(2026, 11, 13, 9, 5), now) === timeFormat.format(new Date(2026, 11, 13, 9, 5))];
      // 5. Provider filter and sort keep the selected row.
      selectTab(byId("updates-tab"), true);
      windowsCandidates = [
        { key: "shell-a", title: "Zeta driver", provider: "Provider A", date: "2024-01-10T00:00:00Z", matches: [] },
        { key: "shell-b", title: "Alpha driver", provider: "Provider B", date: "2025-03-01T00:00:00Z", matches: [] },
        { key: "shell-n", title: "Mid driver", matches: [] }
      ];
      lastUpdateCheck = new Date();
      windowsSearchPartial = false;
      updateActions();
      displayUpdateResults();
      const titles = () => [...byId("update-list").children].filter(item => !item.hidden)
        .map(item => item.querySelector("strong").textContent);
      const selectedTitle = () => byId("update-list").querySelector('[aria-selected="true"] strong')?.textContent;
      const choose = (select, value) => {
        select.value = value;
        select.dispatchEvent(new Event("change"));
      };
      [...byId("update-list").children].find(item => item.textContent.includes("Alpha")).click();
      out.providers = { options: [...updateProvider.options].map(option => option.textContent + "=" + option.value),
        enabled: !updateProvider.disabled && !updateSort.disabled };
      choose(updateProvider, "Provider B");
      out.byProvider = { titles: titles(), count: byId("update-count").textContent, selected: selectedTitle() };
      choose(updateProvider, "");
      choose(updateSort, "date");
      out.byDate = { titles: titles(), selected: selectedTitle() };
      choose(updateSort, "name");
      out.byName = { titles: titles(), selected: selectedTitle() };
      choose(updateSort, "");
      out.asListed = titles();
      windowsSearchPartial = true;
      displayUpdateResults();
      out.partialMeta = byId("updates-meta").textContent;
      // 6. The version panel is a native popover.
      byId("app-version-button").focus();
      byId("app-version-button").click();
      out.versionOpen = { open: byId("app-version-panel").matches(":popover-open"),
        shown: byId("app-version").getClientRects().length > 0, text: byId("app-version").textContent };
    } finally {
      window.__TAURI__.core = core;
      ({ driverQueue, windowsCandidates, lastUpdateCheck, windowsSearchPartial } = saved);
      updateProvider.value = "";
      updateSort.value = "";
      displayUpdateResults();
      renderQueue();
    }
    return out;
  })()`, true);
  assert.deepEqual(result.keys, { orientation: "vertical", down: "updates-tab:true", end: "backups-tab:true",
    home: "devices-tab:true", wrap: "backups-tab:true", up: "queue-tab:true" });
  assert.equal(result.managed, true);
  for (const [headings, label] of result.headings) assert.deepEqual(headings, [label]);
  assert.deepEqual(result.queueTab, { icon: true, label: "Очередь", count: "2" });
  assert.deepEqual(result.queueTabEmpty, { label: "Очередь", count: "" });
  assert.equal(result.deviceFocus, "filter");
  assert.deepEqual(result.backupFocus, ["backup-filter", true]);
  assert.equal(result.catalog.selectedFirst, true);
  assert.equal(result.catalog.enabled, true);
  assert.equal(result.catalog.tab, "devices-tab:true");
  assert.deepEqual(result.catalog.calls[0], ["search_catalog", result.catalog.expected]);
  assert.match(result.catalog.title, /отправляется на сайт Microsoft/);
  assert.deepEqual(result.noIds, {
    open: false, calls: 0, tab: "devices-tab:true", focus: "filter", tone: "warning",
    text: "Выберите устройство с ИД оборудования и снова нажмите «Каталог Microsoft». Для другого ПК откройте «Пакеты» → «Поиск по профилю устройства»."
  });
  assert.deepEqual(result.times, ["сегодня в 14:32", "вчера в 09:05", "вчера в 23:59", true, true]);
  assert.deepEqual(result.providers, { options: ["Все поставщики=", "Provider A=Provider A", "Provider B=Provider B"], enabled: true });
  assert.deepEqual(result.byProvider, { titles: ["Alpha driver"], count: "1 из 3", selected: "Alpha driver" });
  assert.deepEqual(result.byDate, { titles: ["Alpha driver", "Zeta driver", "Mid driver"], selected: "Alpha driver" });
  assert.deepEqual(result.byName, { titles: ["Alpha driver", "Mid driver", "Zeta driver"], selected: "Alpha driver" });
  assert.deepEqual(result.asListed, ["Zeta driver", "Alpha driver", "Mid driver"]);
  assert.match(result.partialMeta, /^Windows Update · Последняя проверка (сегодня|вчера) в \d\d:\d\d · частичный список$/);
  assert.equal(result.versionOpen.open, true);
  assert.equal(result.versionOpen.shown, true);
  assert.match(result.versionOpen.text, /^Версия \d/);
  // A trusted Escape closes the popover natively, and the document handler must stay out of its way.
  const escape = { key: "Escape", code: "Escape", windowsVirtualKeyCode: 27, nativeVirtualKeyCode: 27 };
  await app.command("Input.dispatchKeyEvent", { type: "keyDown", ...escape });
  await app.command("Input.dispatchKeyEvent", { type: "keyUp", ...escape });
  await until("Escape did not close the version panel", () => app.evaluate('!byId("app-version-panel").matches(":popover-open")'));
  assert.equal(await app.evaluate('document.activeElement.id'), "app-version-button");
  await app.evaluate('selectTab(byId("devices-tab"), true)');
  await until("Shell test left the app busy", () => app.evaluate("!busy"));
}
// Runs in the page (stringified by testAppearance): every colour token of every theme against its worst-case surfaces.
function contrastReport() {
  const SENTINEL = "rgb(1, 2, 3)";
  const tokens = ["--bg", "--bg-opaque", "--glow", "--backdrop-cream", "--backdrop-peach", "--backdrop-apricot", "--backdrop-rose",
    "--sidebar", "--surface", "--raised", "--overlay", "--hover", "--line", "--control-line", "--text", "--muted", "--accent",
    "--accent-soft", "--primary", "--primary-start", "--primary-label", "--error", "--success", "--warning", "--warning-soft"];
  const parse = color => {
    const match = /^rgba?\((\d+), (\d+), (\d+)(?:, ([\d.]+))?\)$/.exec(color);
    if (!match) throw Error("Unparsed colour " + color);
    return [Number(match[1]), Number(match[2]), Number(match[3]), match[4] === undefined ? 1 : Number(match[4])];
  };
  const over = (top, bottom) => {
    const alpha = top[3] + bottom[3] * (1 - top[3]);
    return [0, 1, 2].map(i => (top[i] * top[3] + bottom[i] * bottom[3] * (1 - top[3])) / alpha).concat(alpha);
  };
  const minChannels = colors => [0, 1, 2].map(i => Math.min(...colors.map(color => color[i]))).concat(1);
  const luminance = ([r, g, b]) => [r, g, b].map(value => {
    const channel = value / 255;
    return channel <= 0.03928 ? channel / 12.92 : ((channel + 0.055) / 1.055) ** 2.4;
  }).reduce((sum, channel, i) => sum + channel * [0.2126, 0.7152, 0.0722][i], 0);
  const ratio = (a, b) => {
    const [high, low] = [luminance(a), luminance(b)].sort((x, y) => y - x);
    return (high + 0.05) / (low + 0.05);
  };
  if (Math.round(ratio([0, 0, 0], [255, 255, 255])) !== 21 || ratio([0x76, 0x76, 0x76], [255, 255, 255]).toFixed(2) !== "4.54") {
    throw Error("The contrast helpers are wrong");
  }
  const parent = document.createElement("div");
  parent.hidden = true;
  parent.style.setProperty("color", SENTINEL);
  for (const token of tokens) parent.style.setProperty(token, SENTINEL);
  document.body.append(parent);
  const failures = [];
  let checked = 0;
  // The token list above must equal the colour properties of the light block (--backdrop is an image, not a colour): a token added to the
  // CSS but not to the list would never be checked.
  const lightBlock = [...document.styleSheets].flatMap(sheet => [...sheet.cssRules]).find(rule => rule.selectorText === ':root, [data-theme="light"]');
  const declared = [...lightBlock.style].filter(name => name.startsWith("--") && name !== "--backdrop");
  const unlisted = declared.filter(name => !tokens.includes(name));
  const unknown = tokens.filter(name => !declared.includes(name));
  if (unlisted.length || unknown.length) failures.push({ problem: "token list differs from the light block", unlisted, unknown });
  const variants = [["light"], ["dark"], ["transparent", 10], ["transparent", 65]];
  try {
    for (const [theme, transparency] of variants) {
      const variant = transparency ? `${theme} ${transparency}` : theme;
      const scope = document.createElement("div");
      scope.dataset.theme = theme;
      if (transparency) scope.style.setProperty("--transparency", String(transparency));
      parent.append(scope);
      const value = {};
      let unresolved = false;
      for (const token of tokens) {
        const probe = document.createElement("span");
        probe.style.color = `var(${token})`;
        scope.append(probe);
        const computed = getComputedStyle(probe).color;
        if (computed === SENTINEL) {
          failures.push({ variant, fg: token, layers: [], ratio: 0, min: 0, problem: "unresolved" });
          unresolved = true;
        } else value[token] = parse(computed);
      }
      if (unresolved) continue;
      // Every backdrop pixel is a convex mix of the stops and luminance rises with each channel, so the channel-wise minimum
      // of the stops is the darkest backdrop possible.
      // shortcut: contrast is computed from the tokens with a per-channel worst case of the backdrop, not sampled from pixels; sample screenshots if a surface ever gets an image or a blur.
      const backdrop = minChannels(["--backdrop-cream", "--backdrop-peach", "--backdrop-apricot", "--backdrop-rose"].map(name => value[name]));
      const workspace = over(value["--bg"], backdrop);
      const base = minChannels([workspace, over(value["--glow"], workspace)]);
      const check = (fg, layers, min) => {
        const background = layers.reduce((below, layer) => over(value[layer], below), base);
        const result = ratio(over(value[fg], background), background);
        checked++;
        if (result < min) failures.push({ variant, fg, layers, ratio: Math.round(result * 100) / 100, min });
      };
      const surfaces = [[], ["--sidebar"], ["--surface"], ["--raised"], ["--hover"], ["--accent-soft"], ["--overlay"]];
      for (const fg of ["--text", "--muted", "--accent", "--success", "--warning", "--error"]) {
        for (const layers of surfaces) check(fg, layers, 4.5);
      }
      check("--primary-label", ["--primary"], 4.5);
      check("--primary-label", ["--primary-start"], 4.5);
      check("--warning", ["--warning-soft"], 4.5);
      // Rows and fields sit on the detail card, not on the bare workspace.
      for (const fg of ["--text", "--muted", "--accent"]) {
        for (const top of ["--accent-soft", "--hover", "--raised"]) check(fg, ["--surface", top], 4.5);
      }
      check("--accent", ["--surface", "--accent-soft"], 3);
      check("--control-line", ["--surface", "--raised"], 3);
      for (const layers of [[], ["--sidebar"], ["--surface"], ["--raised"], ["--overlay"]]) check("--control-line", layers, 3);
      for (const layers of [[], ["--sidebar"], ["--surface"], ["--raised"], ["--accent-soft"], ["--overlay"]]) check("--accent", layers, 3);
      // Update rows: the tile tint under the glyph, and the stripe and checkbox on a selected row.
      for (const layers of [["--hover"], ["--surface", "--hover"], ["--accent-soft", "--hover"]]) check("--accent", layers, 3);
      // Sections (slice 4): destructive buttons on cards and dialogs, status text on cards, the segmented switch, journal rows.
      for (const layers of [["--surface", "--raised"], ["--overlay", "--raised"]]) check("--error", layers, 4.5);
      check("--text", ["--overlay", "--raised"], 4.5);
      check("--warning", ["--surface", "--warning-soft"], 4.5);
      check("--warning", ["--surface", "--accent-soft", "--warning-soft"], 4.5);
      for (const fg of ["--success", "--warning"]) check(fg, ["--surface", "--raised"], 4.5);
      check("--accent", ["--overlay", "--raised"], 3);
      check("--accent", ["--surface", "--raised", "--accent-soft"], 4.5);
      check("--text", ["--surface", "--raised", "--hover"], 4.5);
      check("--muted", ["--surface", "--raised", "--hover"], 4.5);
      check("--accent", ["--surface", "--raised", "--hover"], 3);
      // Slice 5: the skip link (text on the opaque page colour) and the theme check mark.
      check("--text", ["--bg-opaque"], 4.5);
      check("--accent", ["--bg-opaque"], 3);
      scope.remove();
    }
  } finally {
    parent.remove();
  }
  return { failures, checked };
}

const trustedEscape = async app => {
  const escape = { key: "Escape", code: "Escape", windowsVirtualKeyCode: 27, nativeVirtualKeyCode: 27 };
  await app.command("Input.dispatchKeyEvent", { type: "keyDown", ...escape });
  await app.command("Input.dispatchKeyEvent", { type: "keyUp", ...escape });
};
async function testAppearance(app) {
  await until("Appearance test needs an idle app", () => app.evaluate("!busy"));
  const popoverOpen = 'byId("appearance").matches(":popover-open")';
  const popoverBounds = `(() => {
    const popover = byId("appearance").getBoundingClientRect();
    const button = byId("appearance-button").getBoundingClientRect();
    return { top: popover.top, left: popover.left, right: popover.right, width: popover.width, buttonRight: button.right,
      viewport: document.documentElement.clientWidth };
  })()`;
  await app.evaluate(`window.appearanceTestStored = localStorage.getItem(appearanceStorage)`);
  try {
    // 1. Markup: the palette button sits in the draggable bar, the popover outside every drag region, theme.js loads first.
    assert.deepEqual(await app.evaluate(`(() => {
      const button = byId("appearance-button");
      const bounds = button.getBoundingClientRect();
      const scripts = [...document.head.querySelectorAll("script")];
      return { inBar: !!button.closest("header.window-bar") && !button.closest(".window-controls"),
        size: [bounds.width, bounds.height], label: button.getAttribute("aria-label"), title: button.title,
        target: button.getAttribute("popovertarget"), drag: byId("appearance").parentElement.closest(
          '[data-tauri-drag-region]:not([data-tauri-drag-region="false"])'),
        scripts: scripts.map(script => [script.getAttribute("src"), script.defer, script.async]) };
    })()`), { inBar: true, size: [36, 32], label: "Оформление", title: "Оформление", target: "appearance", drag: null,
      scripts: [["theme.js", false, false], ["app.js", true, false]] });
    // 2. Reading: bad or foreign values fall back field by field and a read never writes.
    const reads = await app.evaluate(`(() => {
      const read = stored => {
        if (stored === undefined) localStorage.removeItem(appearanceStorage);
        else localStorage.setItem(appearanceStorage, stored);
        const value = readAppearance();
        return [value.theme, value.transparency, localStorage.getItem(appearanceStorage) === (stored ?? null)];
      };
      const cases = [undefined, "{", "null", "[]", "5", '{"theme":"system","transparency":40}', '{"theme":"dark","transparency":12}',
        '{"theme":"dark","transparency":70}', '{"theme":"dark","transparency":"45"}',
        '{"theme":"transparent","transparency":65,"extra":1}'].map(read);
      const getItem = Storage.prototype.getItem;
      let throwing;
      try {
        Storage.prototype.getItem = () => { throw new DOMException("blocked", "SecurityError"); };
        throwing = readAppearance();
      } finally {
        Storage.prototype.getItem = getItem;
      }
      return { cases, throwing };
    })()`);
    assert.deepEqual(reads, { cases: [["light", 45, true], ["light", 45, true], ["light", 45, true], ["light", 45, true],
      ["light", 45, true], ["light", 40, true], ["dark", 45, true], ["dark", 45, true], ["dark", 45, true], ["transparent", 65, true]],
      throwing: { theme: "light", transparency: 45 } });
    // 3. Writing: only the touched field changes; a failing write still applies the theme.
    const writes = await app.evaluate(`(() => {
      localStorage.setItem(appearanceStorage, '{"theme":"system","accent":"x","transparency":40}');
      saveAppearanceField("transparency", 50);
      const merged = JSON.parse(localStorage.getItem(appearanceStorage));
      const setItem = Storage.prototype.setItem;
      let failed;
      try {
        setAppearance({ theme: "light", transparency: 45 });
        Storage.prototype.setItem = function() { throw new DOMException("full", "QuotaExceededError"); };
        const radio = document.querySelector('input[name="theme"][value="dark"]');
        radio.checked = true;
        radio.dispatchEvent(new Event("change", { bubbles: true }));
        failed = document.documentElement.dataset.theme;
      } finally {
        Storage.prototype.setItem = setItem;
      }
      return { merged, failed };
    })()`);
    assert.deepEqual(writes, { merged: { theme: "system", accent: "x", transparency: 50 }, failed: "dark" });
    await app.evaluate('localStorage.removeItem(appearanceStorage); setAppearance({ theme: "light", transparency: 45 })');
    // 4. Popover: position, focus, Escape, the close button, an outside click and the version panel.
    await app.command("Emulation.setDeviceMetricsOverride", { width: 1180, height: 800, deviceScaleFactor: 1, mobile: false });
    await app.evaluate('byId("appearance-button").focus(); byId("appearance-button").click()');
    await until("The appearance popover did not open", () => app.evaluate(popoverOpen));
    const placed = await app.evaluate(popoverBounds);
    assert(placed.top >= 38, `The popover starts over the title bar: ${placed.top}`);
    assert(Math.abs(placed.right - placed.buttonRight) <= 1, `The popover is not aligned to the palette: ${JSON.stringify(placed)}`);
    assert.equal(placed.width, 380);
    await until("Opening the popover did not focus the checked theme", () => app.evaluate(
      'document.activeElement === document.querySelector(\'#appearance input[name="theme"]:checked\')'));
    if (process.env.DRIVERUPDATER_UI_SCREENSHOTS === "1") {
      const { data } = await app.command("Page.captureScreenshot", { format: "png" });
      await writeFile(join(work, "appearance-1180.png"), data, "base64");
    }
    await trustedEscape(app);
    await until("Escape did not close the appearance popover", () => app.evaluate(`!${popoverOpen}`));
    assert.equal(await app.evaluate("document.activeElement.id"), "appearance-button");
    await app.evaluate('byId("appearance-button").focus(); byId("appearance-button").click()');
    await until("The appearance popover did not reopen", () => app.evaluate(popoverOpen));
    await app.evaluate('document.querySelector(".appearance-close").click()');
    await until("The close button did not close the popover", () => app.evaluate(`!${popoverOpen}`));
    assert.equal(await app.evaluate("document.activeElement.id"), "appearance-button");
    await app.evaluate('byId("appearance-button").focus(); byId("appearance-button").click()');
    await until("The appearance popover did not open again", () => app.evaluate(popoverOpen));
    const outside = await app.evaluate(`(() => {
      const heading = [...document.querySelectorAll("#main-content h1")].find(item => item.getClientRects().length).getBoundingClientRect();
      return { x: heading.left + 4, y: heading.top + heading.height / 2 };
    })()`);
    await app.command("Input.dispatchMouseEvent", { type: "mousePressed", button: "left", clickCount: 1, ...outside });
    await app.command("Input.dispatchMouseEvent", { type: "mouseReleased", button: "left", clickCount: 1, ...outside });
    await until("An outside click did not close the popover", () => app.evaluate(`!${popoverOpen}`));
    await app.evaluate('byId("appearance-button").click(); byId("app-version-button").click()');
    assert.deepEqual(await app.evaluate(`[${popoverOpen}, byId("app-version-panel").matches(":popover-open")]`), [false, true]);
    await app.evaluate('byId("app-version-button").click(); byId("appearance-button").click()');
    assert.deepEqual(await app.evaluate(`[${popoverOpen}, byId("app-version-panel").matches(":popover-open")]`), [true, false]);
    await app.evaluate('byId("appearance").hidePopover()');
    for (const [width, height] of [[390, 720], [520, 384]]) {
      await app.command("Emulation.setDeviceMetricsOverride", { width, height, deviceScaleFactor: 1, mobile: false });
      await app.evaluate('byId("appearance").showPopover()');
      const narrow = await app.evaluate(popoverBounds);
      assert(narrow.left >= 8 && narrow.right <= narrow.viewport - 8, `The popover leaves the ${width} px window: ${JSON.stringify(narrow)}`);
      await app.evaluate('byId("appearance").hidePopover()');
    }
    await defaultViewport(app);
    // 5. A theme switch keeps selection, scroll and the DOM: no mutation, no animation.
    const kept = await app.evaluate(`(async () => {
      const saved = { windowsCandidates, lastUpdateCheck, windowsSearchPartial };
      try {
        selectTab(byId("updates-tab"), true);
        windowsCandidates = Array.from({ length: 30 }, (_, index) => ({ key: "appearance-" + index, title: "Appearance driver " + index,
          provider: "Provider", date: "2025-01-01T00:00:00Z", matches: [] }));
        lastUpdateCheck = new Date();
        windowsSearchPartial = false;
        updateActions();
        displayUpdateResults();
        const list = byId("update-list");
        const scrolls = list.scrollHeight > list.clientHeight;
        const row = list.children[20];
        row.click();
        list.scrollTop = 400;
        const selected = list.querySelector('[aria-selected="true"]');
        const top = list.scrollTop;
        const observer = new MutationObserver(() => {});
        for (const target of [byId("main-content"), document.querySelector("nav.sidebar")]) {
          observer.observe(target, { childList: true, subtree: true, attributes: true, characterData: true });
        }
        const themes = [];
        for (const theme of ["dark", "transparent", "light"]) {
          const radio = document.querySelector('input[name="theme"][value="' + theme + '"]');
          radio.checked = true;
          radio.dispatchEvent(new Event("change", { bubbles: true }));
          themes.push(document.documentElement.dataset.theme);
        }
        const records = observer.takeRecords().length;
        observer.disconnect();
        return { scrolls, top, themes, records, sameNode: list.querySelector('[aria-selected="true"]') === selected,
          sameScroll: list.scrollTop === top, filter: byId("update-filter").value, animations: document.getAnimations().length };
      } finally {
        ({ windowsCandidates, lastUpdateCheck, windowsSearchPartial } = saved);
        displayUpdateResults();
        selectTab(byId("devices-tab"), true);
      }
    })()`, true);
    assert.equal(kept.scrolls, true, "The 30-row fixture does not scroll");
    assert(kept.top >= 400, `The fixture scrolled only to ${kept.top}`);
    assert.deepEqual({ ...kept, top: 0 }, { scrolls: true, top: 0, themes: ["dark", "transparent", "light"], records: 0, sameNode: true,
      sameScroll: true, filter: "", animations: 0 });
    // 6. The slider exists for «Прозрачная» only, applies live through the CSSOM and saves on commit.
    const slider = await app.evaluate(`(() => {
      const field = byId("transparency-field");
      const choose = theme => {
        const radio = document.querySelector('input[name="theme"][value="' + theme + '"]');
        radio.checked = true;
        radio.dispatchEvent(new Event("change", { bubbles: true }));
      };
      const out = { hiddenLight: field.hidden };
      choose("transparent");
      out.shown = !field.hidden;
      const range = byId("transparency");
      range.value = "20";
      range.dispatchEvent(new Event("input", { bubbles: true }));
      out.live = [getComputedStyle(document.documentElement).getPropertyValue("--transparency").trim(),
        getComputedStyle(document.body).backgroundColor.match(/[\\d.]+/g).slice(3).join(""), byId("transparency-value").textContent,
        range.getAttribute("aria-valuetext")];
      out.beforeCommit = JSON.parse(localStorage.getItem(appearanceStorage)).transparency ?? null;
      range.dispatchEvent(new Event("change", { bubbles: true }));
      out.saved = JSON.parse(localStorage.getItem(appearanceStorage));
      choose("dark");
      out.hiddenDark = field.hidden;
      out.keptDark = JSON.parse(localStorage.getItem(appearanceStorage)).transparency;
      choose("transparent");
      out.back = range.value;
      setAppearance(readAppearance());
      out.restored = [document.querySelector('input[name="theme"]:checked').value, range.value, byId("transparency-value").textContent];
      return out;
    })()`);
    assert.deepEqual(slider, { hiddenLight: true, shown: true, live: ["20", "0.8", "20 %", "20 %"], beforeCommit: null,
      saved: { theme: "transparent", transparency: 20 }, hiddenDark: true, keptDark: 20, back: "20",
      restored: ["transparent", "20", "20 %"] });
    // 7. Contrast of every token pair in every theme, both transparency limits included.
    const contrast = await app.evaluate(`(${contrastReport})()`);
    assert.deepEqual(contrast.failures, []);
    assert(contrast.checked >= 260, `The contrast check ran only ${contrast.checked} pairs`);
  } finally {
    await defaultViewport(app);
    await app.evaluate(`(() => {
      const stored = window.appearanceTestStored;
      if (stored === null) localStorage.removeItem(appearanceStorage);
      else localStorage.setItem(appearanceStorage, stored);
      if (byId("appearance").matches(":popover-open")) byId("appearance").hidePopover();
      setAppearance(readAppearance());
    })()`);
  }
}
// The updates workspace (1.5.0 slice 3): rows, panel, «В очереди», sort, filtered-empty, row checkboxes, low height, states.
async function testUpdatesWorkspace(app) {
  await until("Updates workspace test needs an idle app", () => app.evaluate("!busy"));
  const viewport = (width, height) => app.command("Emulation.setDeviceMetricsOverride", { width, height, deviceScaleFactor: 1, mobile: false });
  const trustedSpace = async () => {
    const space = { key: " ", code: "Space", windowsVirtualKeyCode: 32, nativeVirtualKeyCode: 32, text: " " };
    await app.command("Input.dispatchKeyEvent", { type: "keyDown", ...space });
    await app.command("Input.dispatchKeyEvent", { type: "keyUp", key: " ", code: "Space", windowsVirtualKeyCode: 32, nativeVirtualKeyCode: 32 });
  };
  await app.evaluate(`(() => {
    const core = window.__TAURI__.core;
    const setItem = Storage.prototype.setItem;
    const saved = { windowsCandidates, devicesById, driverQueue, updateRules, queueBatch, updateDevice, showHiddenUpdates, lastUpdateCheck,
      windowsSearchPartial, filter: updateFilter.value, provider: updateProvider.value, sort: updateSort.value,
      stored: localStorage.getItem(queueStorage), tab: tabs.find(tab => tab.getAttribute("aria-selected") === "true") };
    const match = (instanceId, deviceName, kind = "HardwareId") => ({ instanceId, kind, deviceName, hardwareIdentifier: "PCI_VEN_" + instanceId });
    const versions = { "WS-NET": "22.0.0.1", "WS-MULTI-A": "1.0.0.1", "WS-MULTI-B": "2.0.0.2", "WS-MULTI-C": "3.0.0.3" };
    const net = { key: "ws-net", title: "Intel - Net - 23.120.0.3", driverClass: "Net", provider: "Intel", size: 40265318,
      date: "2025-03-01T00:00:00.000", matches: [match("WS-NET", "Intel Ethernet")], packages: [{ name: "net.cab", packageKey: "ws-net-1" }] };
    const multi = { key: "ws-multi", title: "Realtek - Net - 10.1.1.44", version: "10.1.1.44", driverClass: "Net", provider: "Realtek", size: 1048576,
      date: "2024-01-02T00:00:00.000", matches: [match("WS-MULTI-A", "Realtek NIC"), match("WS-MULTI-B", "Realtek NIC"),
        match("WS-MULTI-C", "Realtek NIC", "CompatibleId")],
      packages: [{ name: "m1.cab", packageKey: "ws-m1" }, { name: "m2.cab", packageKey: "ws-m2" }] };
    const bare = { key: "ws-bare", title: "Bare update", matches: [] };
    const fillers = Array.from({ length: 12 }, (_, index) => {
      versions["WS-FILL-" + index] = "0.0.0." + index;
      return { key: "ws-fill-" + index, title: "Filler - Net - 1.0.0." + index, driverClass: "Net", provider: "Filler",
        size: (index + 1) * 1000, matches: [match("WS-FILL-" + index, "Filler adapter " + index)],
        packages: [{ name: "fill" + index + ".cab", packageKey: "ws-fill-" + index }] };
    });
    const state = window.updatesWs = { calls: [], writes: [], net, multi, bare, fillers, rules: [] };
    window.__TAURI__.core = { ...core, invoke: async (name, args) => {
      if (name === "list_update_rules") return state.rules;
      if (name === "list_driver_changes" || name === "list_recent_driver_changes") return core.invoke(name, args);
      state.calls.push(name);
      throw Error("Unexpected command in the updates workspace test: " + name);
    } };
    Storage.prototype.setItem = function(key, value) {
      if (this === localStorage && key === queueStorage) state.writes.push(value);
      return setItem.call(this, key, value);
    };
    state.cleanup = () => {
      Storage.prototype.setItem = setItem;
      window.__TAURI__.core = core;
      if (saved.stored === null) localStorage.removeItem(queueStorage);
      else localStorage.setItem(queueStorage, saved.stored);
      clearQueueBatch();
      ({ windowsCandidates, devicesById, driverQueue, updateRules, updateDevice, showHiddenUpdates, lastUpdateCheck, windowsSearchPartial } = saved);
      updateFilter.value = saved.filter;
      updateProvider.value = saved.provider;
      updateSort.value = saved.sort;
      displayUpdateResults();
      renderQueue();
      if (saved.tab) selectTab(saved.tab, true);
    };
    state.show = (key = "ws-net") => {
      if (queueBatch) clearQueueBatch();
      setStatus("update-status", "");
      updateFilter.value = "";
      updateProvider.value = "";
      updateSort.value = "";
      windowsCandidates = [net, multi, bare, ...fillers];
      displayUpdateResults(key);
    };
    queueBatch = null;
    clearQueueBatch();
    updateRules = new Map();
    updateDevice = null;
    showHiddenUpdates = false;
    lastUpdateCheck = new Date();
    windowsSearchPartial = false;
    devicesById = new Map(Object.entries(versions).map(([instanceId, driverVersion]) =>
      [instanceId, { instanceId, name: instanceId, isPresent: true, driverVersion }]));
    driverQueue = [];
    if (!saveDriverQueue()) throw Error("Could not seed the queue fixture");
    selectTab(byId("updates-tab"), true);
    updateActions();
    state.show();
  })()`);
  try {
    await viewport(1180, 756);
    // 1. Rows: 72 px, a 36 px tile, device name, class, version at the right, a chevron and no checkbox.
    assert.deepEqual(await app.evaluate(`(() => {
      const rows = [...byId("update-list").children];
      const row = rows[0];
      const tile = row.querySelector(".tile").getBoundingClientRect();
      return { count: rows.length, height: row.getBoundingClientRect().height >= 71.5, tile: [tile.width, tile.height],
        strong: row.querySelector("strong").textContent, label: row.querySelector(".body .label").textContent,
        trailing: row.querySelector(".trailing").textContent, mark: !!row.querySelector(".row-mark"), checkbox: row.hasAttribute("aria-checked") };
    })()`), { count: 15, height: true, tile: [36, 36], strong: "Intel Ethernet", label: "Сетевой драйвер", trailing: "23.120.0.3",
      mark: true, checkbox: false });
    // 2. The panel, in the order of the design, with the exact statement and the two 40 px buttons on one row.
    const panel = await app.evaluate(`(() => {
      const panel = byId("update-details");
      const bounds = node => node.getBoundingClientRect();
      const bar = [...byId("update-actions").children];
      const available = panel.querySelector(".version-available");
      return {
        order: [...panel.children].slice(0, 5).map(node => node.classList.contains("update-package") ? "update-package" : node.classList[0]),
        installed: panel.querySelector(".version-installed").textContent, available: available.textContent, wbr: available.querySelectorAll("wbr").length,
        source: panel.querySelector(".version-source")?.textContent ?? null,
        facts: [...panel.querySelectorAll(".update-facts dd")].map(node => node.textContent),
        statement: panel.querySelector(".update-evidence strong").textContent, tone: panel.querySelector(".update-evidence").dataset.tone,
        bar: bar.map(node => [node.tagName, node.className, node.textContent]),
        sizes: bar.slice(1).map(node => Math.round(bounds(node).height)), sameRow: Math.abs(bounds(bar[1]).top - bounds(bar[2]).top) <= 1,
        card: Math.round(bounds(document.querySelector("#updates .detail-card")).width), list: Math.round(bounds(byId("update-list")).width) };
    })()`);
    assert.deepEqual(panel.order, ["detail-hero", "version-compare", "update-facts", "update-package", "detail-links"]);
    assert.deepEqual([panel.installed, panel.available, panel.wbr, panel.source],
      ["22.0.0.1", "23.120.0.3", 3, "по названию в Windows Update"]);
    assert.deepEqual(panel.facts, ["Intel", "38,4 МиБ", "01.03.2025"]);
    assert.deepEqual([panel.statement, panel.tone], ["Точное совпадение по ИД оборудования", "ok"]);
    assert.deepEqual(panel.bar, [["P", "consequence label", "Сначала скачаем пакет и проверим подпись. Перед установкой запросим подтверждение."],
      ["BUTTON", "button primary", "Проверить пакет"], ["BUTTON", "button secondary", "В очередь"]]);
    assert.deepEqual([panel.sizes, panel.sameRow], [[40, 40], true]);
    assert(Math.abs(panel.card - 414) <= 1, "The detail panel is " + panel.card + " px wide");
    assert(panel.list >= 440, "The result list is " + panel.list + " px wide");
    // 3. Unknown values keep both labels.
    assert.deepEqual(await app.evaluate(`(() => {
      byId("update-list").children[2].click();
      const panel = byId("update-details");
      return { labels: [...panel.querySelectorAll(".version-compare .label")].map(node => node.textContent),
        values: [panel.querySelector(".version-installed").textContent, panel.querySelector(".version-available").textContent],
        facts: [...panel.querySelectorAll(".update-facts dd")].map(node => node.textContent),
        statement: panel.querySelector(".update-evidence strong").textContent, tone: panel.querySelector(".update-evidence").dataset.tone };
    })()`), { labels: ["Установлена", "Доступна"], values: ["Неизвестно", "Неизвестно"], facts: Array(3).fill("Неизвестно"),
      statement: "Windows Update не указал устройство", tone: "warning" });
    // 4. Several devices: the hint, and the statement follows the chosen device.
    assert.deepEqual(await app.evaluate(`(() => {
      byId("update-list").children[1].click();
      const panel = byId("update-details");
      const target = byId("queue-target");
      const read = () => ({ installed: panel.querySelector(".version-installed").textContent,
        tone: panel.querySelector(".update-evidence").dataset.tone, note: panel.querySelector(".update-evidence .label").textContent.includes("требует ручной проверки") });
      const out = { hint: panel.querySelector(".update-package-form > p").textContent, source: !!panel.querySelector(".version-source"),
        available: panel.querySelector(".version-available").textContent, first: read() };
      for (const index of [1, 2]) {
        target.selectedIndex = index;
        target.dispatchEvent(new Event("change"));
        out["choice" + index] = read();
      }
      return out;
    })()`), { hint: "Подходит нескольким устройствам: 3. Выберите нужное.", source: false, available: "10.1.1.44",
      first: { installed: "1.0.0.1", tone: "ok", note: false }, choice1: { installed: "2.0.0.2", tone: "ok", note: false },
      choice2: { installed: "3.0.0.3", tone: "warning", note: true } });
    // 5. «Скрыть или отложить» and «Сведения» open their regions; the first is disabled while busy.
    assert.deepEqual(await app.evaluate(`(() => {
      byId("update-list").children[0].click();
      const rule = byId("update-rule-toggle");
      const tech = byId("update-technical-toggle");
      const shown = id => !byId(id).hidden && byId(id).getClientRects().length > 0;
      const out = { before: [rule.getAttribute("aria-expanded"), shown("update-rule-actions"), rule.getAttribute("aria-controls")] };
      rule.click();
      out.after = [rule.getAttribute("aria-expanded"), shown("update-rule-actions"),
        [...byId("update-rule-actions").querySelectorAll("button")].map(button => button.textContent)];
      busy = true;
      updateActions();
      out.disabledWhenBusy = [rule.disabled, tech.disabled];
      busy = false;
      updateActions();
      tech.click();
      const text = byId("update-technical").textContent;
      out.technical = [tech.getAttribute("aria-expanded"), shown("update-technical"), text.includes("Windows Update"),
        text.includes("PCI_VEN_WS-NET"), text.includes("Файлы пакета"), text.includes("net.cab")];
      tech.click();
      out.closed = [tech.getAttribute("aria-expanded"), shown("update-technical")];
      return out;
    })()`), { before: ["false", false, "update-rule-actions"], after: ["true", true, ["Скрыть", "Отложить на неделю"]],
      disabledWhenBusy: [true, false], technical: ["true", true, true, true, true, true], closed: ["false", false] });
    // 6. «В очередь» follows the queue both ways and says why it is unavailable.
    const queued = `(() => {
      const add = [...byId("update-actions").querySelectorAll("button")].find(button => button.classList.contains("secondary"));
      return { text: add.textContent, disabled: add.disabled, unavailable: add.hasAttribute("data-unavailable"),
        note: byId("update-details").querySelector(".update-evidence .label").textContent };
    })()`;
    const pending = (key, instanceId, packageKey) => `{ key: "${key}", instanceId: "${instanceId}", device: "Test", title: "Test", packageName: "net.cab",
      packageIndex: 0, packageKey: "${packageKey}", state: "pending" }`;
    await app.evaluate(`(() => { driverQueue = [${pending("ws-net", "WS-NET", "ws-net-1")}]; saveDriverQueue(); })()`);
    assert.deepEqual(await app.evaluate(queued), { text: "В очереди", disabled: true, unavailable: true,
      note: "Этот драйвер уже в очереди для выбранного устройства." });
    assert.deepEqual(await app.evaluate(`(() => {
      busy = false;
      updateActions();
      const before = [localStorage.getItem(queueStorage), driverQueue.length];
      [...byId("update-actions").querySelectorAll("button")].find(button => button.classList.contains("secondary")).click();
      return { disabled: [...byId("update-actions").querySelectorAll("button")].find(button => button.classList.contains("secondary")).disabled,
        same: before[0] === localStorage.getItem(queueStorage) && before[1] === driverQueue.length };
    })()`), { disabled: true, same: true });
    assert.deepEqual(await app.evaluate(`(() => {
      byId("queue-list").querySelector("[data-queue-remove]").click();
      selectTab(byId("updates-tab"), true);
      return ${queued};
    })()`), { text: "В очередь", disabled: false, unavailable: false, note: "Подпись и файлы проверяются при подготовке пакета." });
    assert.deepEqual(await app.evaluate(`(() => {
      driverQueue = [${pending("other", "WS-MULTI-A", "other-1")}];
      saveDriverQueue();
      byId("update-list").children[1].click();
      const target = byId("queue-target");
      // The choice made in step 4 is kept per candidate; go back to the first device.
      target.selectedIndex = 0;
      target.dispatchEvent(new Event("change"));
      const blocked = ${queued};
      target.selectedIndex = 1;
      target.dispatchEvent(new Event("change"));
      const switched = ${queued};
      driverQueue = [];
      saveDriverQueue();
      return { blocked, switched };
    })()`), { blocked: { text: "В очередь", disabled: true, unavailable: true, note: "Для этого устройства уже есть драйвер в очереди." },
      switched: { text: "В очередь", disabled: false, unavailable: false, note: "Подпись и файлы проверяются при подготовке пакета." } });
    // 7. Sort by package size: largest first, unknown last; the selected row stays.
    assert.deepEqual(await app.evaluate(`(() => {
      byId("update-list").children[1].click();
      const options = [...updateSort.options].map(option => option.value + "=" + option.textContent);
      updateSort.value = "size";
      updateSort.dispatchEvent(new Event("change"));
      const out = { options, titles: [...byId("update-list").querySelectorAll("strong")].map(node => node.textContent),
        selected: byId("update-list").querySelector('[aria-selected="true"] strong').textContent };
      updateSort.value = "";
      updateSort.dispatchEvent(new Event("change"));
      return out;
    })()`), { options: ["=Как в Windows Update", "name=По имени", "size=По размеру пакета", "date=По дате драйвера"],
      titles: ["Intel Ethernet", "Realtek NIC", ...Array.from({ length: 12 }, (_, index) => "Filler adapter " + (11 - index)), "Bare update"],
      selected: "Realtek NIC" });
    // 8. Filtered-empty and the reset button.
    assert.deepEqual(await app.evaluate(`(() => {
      const reset = byId("reset-update-filters");
      const out = { hiddenAtStart: reset.hidden };
      updateFilter.value = "zzz";
      updateFilter.dispatchEvent(new Event("input"));
      out.empty = [byId("update-empty").textContent, byId("update-empty").hidden, reset.hidden];
      reset.focus();
      reset.click();
      out.reset = [updateFilter.value, updateProvider.value, byId("update-list").children.length, document.activeElement === updateFilter, reset.hidden];
      const candidates = windowsCandidates;
      windowsCandidates = [];
      displayUpdateResults();
      out.none = [byId("update-empty").textContent, reset.hidden];
      windowsCandidates = candidates;
      updateRules = new Map([["ws-net", { key: "ws-net", title: "Hidden net" }], ["ws-multi", { key: "ws-multi", title: "Hidden multi" }]]);
      showHiddenUpdates = true;
      displayUpdateResults();
      updateFilter.value = "zzz";
      updateFilter.dispatchEvent(new Event("input"));
      out.hidden = [byId("update-empty").textContent, reset.hidden];
      reset.click();
      out.hiddenReset = [byId("update-list").children.length, reset.hidden];
      showHiddenUpdates = false;
      updateRules = new Map();
      window.updatesWs.show();
      return out;
    })()`), { hiddenAtStart: true, empty: ["Ничего не найдено по выбранным условиям", false, false], reset: ["", "", 15, true, true],
      none: ["Windows Update не нашёл обновлений.", true], hidden: ["Ничего не найдено по выбранным условиям", false], hiddenReset: [2, true] });
    // 9. Row checkboxes in the batch; nothing is installed, queued or stored on the way.
    await app.evaluate(`(() => {
      const state = window.updatesWs;
      state.calls.length = 0;
      state.writes.length = 0;
      state.show("ws-fill-3");
      byId("start-queue-batch").click();
      state.rowOf = title => [...byId("update-list").children].find(row => row.querySelector("strong").textContent === title);
      state.visibleFiller = () => {
        const list = byId("update-list").getBoundingClientRect();
        return [...byId("update-list").children].slice(3).find(row => {
          const box = row.getBoundingClientRect();
          return box.top >= list.top + 2 && box.bottom <= list.bottom - 2;
        });
      };
    })()`);
    assert.deepEqual(await app.evaluate(`(() => {
      const rows = [...byId("update-list").children];
      const check = rows[3].querySelector(".row-check").getBoundingClientRect();
      const tools = byId("queue-batch-tools");
      return { checks: rows.map(row => row.getAttribute("aria-checked")), bareMarks: [rows[2].querySelector(".row-check, .row-mark"), rows[2].hasAttribute("aria-checked")],
        marks: byId("update-list").querySelectorAll(".row-mark").length, hit: [check.width, check.height],
        toolsInCard: !!tools.closest(".detail-card") && !tools.hidden, scrolls: byId("update-list").scrollHeight > byId("update-list").clientHeight };
    })()`), { checks: ["false", "false", null, ...Array(12).fill("false")], bareMarks: [null, false], marks: 0, hit: [24, 24],
      toolsInCard: true, scrolls: true });
    await app.evaluate(`(() => { byId("update-list").scrollTop = 200; })()`);
    const toggled = await app.evaluate(`(() => {
      const state = window.updatesWs;
      const row = state.visibleFiller();
      const title = row.querySelector("strong").textContent;
      const list = byId("update-list");
      const top = list.scrollTop;
      row.focus();
      row.querySelector(".row-check").click();
      const after = state.rowOf(title);
      return { title, top, scrollTop: list.scrollTop, checked: after.getAttribute("aria-checked"), selected: after.getAttribute("aria-selected"),
        focused: document.activeElement === after, count: byId("queue-batch-count").textContent,
        pairs: [...byId("queue-batch-pairs").children].map(item => item.textContent) };
    })()`);
    assert(toggled.top > 0, "The list did not scroll");
    assert.equal(toggled.scrollTop, toggled.top, "A checkbox click moved the list");
    assert.deepEqual([toggled.checked, toggled.selected, toggled.focused, toggled.count], ["true", "true", true, "Выбрано устройств · 1"]);
    assert.equal(toggled.pairs.length, 1);
    assert.match(toggled.pairs[0], /Filler adapter \d+/);
    assert.match(toggled.pairs[0], /fill\d+\.cab/);
    assert.deepEqual(await app.evaluate(`(() => {
      const state = window.updatesWs;
      state.rowOf("Realtek NIC").querySelector(".row-check").click();
      const multi = state.rowOf("Realtek NIC");
      return { checked: multi.getAttribute("aria-checked"), count: byId("queue-batch-count").textContent, focus: document.activeElement.id,
        status: byId("queue-batch-status").textContent };
    })()`), { checked: "false", count: "Выбрано устройств · 1", focus: "queue-target",
      status: "Выберите устройство и файл пакета на панели справа." });
    assert.deepEqual(await app.evaluate(`(() => {
      const state = window.updatesWs;
      const filler = state.fillers.find(candidate => state.rowOf(candidate.matches[0].deviceName).getAttribute("aria-checked") === "true");
      state.rowOf(filler.matches[0].deviceName).querySelector(".row-check").click();
      const out = { unchecked: state.rowOf(filler.matches[0].deviceName).getAttribute("aria-checked"), count: byId("queue-batch-count").textContent };
      driverQueue = [{ key: "queued", instanceId: filler.matches[0].instanceId, device: "Test", title: "Test", packageName: "x.cab", packageIndex: 0, state: "pending" }];
      state.rowOf(filler.matches[0].deviceName).querySelector(".row-check").click();
      out.queued = [byId("queue-batch-count").textContent, byId("queue-batch-status").textContent, byId("queue-batch-status").dataset.tone];
      driverQueue = [];
      return out;
    })()`), { unchecked: "false", count: "Выбрано устройств · 0",
      queued: ["Выбрано устройств · 0", "Для этого устройства уже есть драйвер в очереди.", "warning"] });
    await app.evaluate(`(() => {
      const row = window.updatesWs.rowOf("Filler adapter 4");
      row.click();
      row.focus();
    })()`);
    await trustedSpace();
    assert.deepEqual(await app.evaluate(`(() => {
      const row = window.updatesWs.rowOf("Filler adapter 4");
      return [row.getAttribute("aria-checked"), document.activeElement === row, row.getAttribute("aria-selected"), byId("queue-batch-count").textContent];
    })()`), ["true", true, "true", "Выбрано устройств · 1"]);
    await trustedSpace();
    assert.deepEqual(await app.evaluate(`(() => {
      const row = window.updatesWs.rowOf("Filler adapter 4");
      return [row.getAttribute("aria-checked"), document.activeElement === row, byId("queue-batch-count").textContent];
    })()`), ["false", true, "Выбрано устройств · 0"]);
    assert.deepEqual(await app.evaluate(`(() => {
      const state = window.updatesWs;
      const out = { calls: state.calls.slice(), writes: state.writes.length };
      byId("cancel-queue-batch").click();
      out.marks = byId("update-list").querySelectorAll(".row-mark").length;
      out.checks = byId("update-list").querySelectorAll("[aria-checked]").length;
      return out;
    })()`), { calls: [], writes: 0, marks: 15, checks: 0 });
    // 10. A selection change keeps the scroll position of the list.
    assert.deepEqual(await app.evaluate(`(() => {
      const state = window.updatesWs;
      const list = byId("update-list");
      list.scrollTop = 200;
      const row = state.visibleFiller();
      const top = list.scrollTop;
      row.focus();
      row.click();
      return { top: top > 0, kept: list.scrollTop === top, selected: row.getAttribute("aria-selected") };
    })()`), { top: true, kept: true, selected: "true" });
    // 11. At the minimum height the panel keeps room to scroll and the actions stay on screen.
    // The real minimum is 780 x 560; below 900 px the list and the details are separate views, so each is measured in its own view.
    await viewport(780, 560);
    assert.deepEqual(await app.evaluate(`(() => {
      ${visibleInsideSource}
      const state = window.updatesWs;
      state.show();
      updateResults.showDetails();
      const out = { normal: byId("update-details").clientHeight >= 120, action: visibleInside(byId("update-actions").querySelector(".primary")),
        back: visibleInside(byId("update-back")) };
      byId("start-queue-batch").click();
      for (const title of ["Filler adapter 1", "Filler adapter 2"]) state.rowOf(title).querySelector(".row-check").click();
      out.pairs = byId("queue-batch-count").textContent;
      out.summaryHidden = byId("queue-batch-pairs").getClientRects().length === 0;
      // The batch tools stay under the list; the details view shows them too.
      out.reviewInList = byId("updates").querySelector('.split').dataset.view === "list" && visibleInside(byId("review-queue-batch"));
      updateResults.showDetails();
      out.batch = byId("update-details").clientHeight >= 120;
      out.review = visibleInside(byId("review-queue-batch"));
      byId("cancel-queue-batch").click();
      updateResults.showList(false);
      return out;
    })()`), { normal: true, action: true, back: true, pairs: "Выбрано устройств · 2", summaryHidden: true, reviewInList: true, batch: true, review: true });
    // 12. Versions in Windows Update titles.
    assert.deepEqual(await app.evaluate(`[
      "Intel - System - 7/18/1968 12:00:00 AM - 10.1.1.44", "Intel - Net - 2.0.0.0", "Intel - Net"
    ].map(title => updateLabel({ title }).listedVersion)`), ["10.1.1.44", "2.0.0.0", ""]);
    // 13. The batch and filtered states fit both sizes in every theme (pictures only on request).
    const variants = [["light", { theme: "light", transparency: 45 }], ["dark", { theme: "dark", transparency: 45 }],
      ["transparent10", { theme: "transparent", transparency: 10 }], ["transparent65", { theme: "transparent", transparency: 65 }]];
    for (const [width, height] of [[1180, 756], [780, 560]]) {
      await viewport(width, height);
      for (const [state, prepare] of [
        ["batch", `window.updatesWs.show("ws-fill-1"); byId("start-queue-batch").click();
          for (const title of ["Filler adapter 1", "Filler adapter 2"]) window.updatesWs.rowOf(title).querySelector(".row-check").click();`],
        ["filtered", `byId("cancel-queue-batch").click(); updateFilter.value = "zzz"; updateFilter.dispatchEvent(new Event("input"));`]
      ]) {
        await app.evaluate(prepare);
        // Below 900 px a view shows one side: the list (toolbar, rows, batch tools) or the details (action, batch tools). The filtered
        // state has no rows, so it only has the list view.
        for (const view of width > 900 || state === "filtered" ? ["wide"] : ["list", "details"]) {
          if (view === "details") await app.evaluate("updateResults.showDetails()");
          const must = { filtered: ["#reset-update-filters"], batch: ["#review-queue-batch"] }[state];
          const absent = state === "filtered" ? ["#update-actions .primary"] : view === "list" ? ["#update-actions .primary", "#update-back"]
            : view === "details" ? ["#update-filter", "#reset-update-filters"] : ["#update-back"];
          for (const [variant, choice] of variants) {
            await app.evaluate(`setAppearance(${JSON.stringify(choice)})`);
            assert.deepEqual(await app.evaluate(`(() => {
              ${visibleInsideSource}
              const outside = [...document.querySelectorAll('[role="tabpanel"]:not([hidden]) .page-header button:not([hidden]), .nav-item, ${must.join(", ")}')]
                .filter(node => !visibleInside(node)).map(node => node.id || node.textContent.trim());
              return { reflow: document.documentElement.scrollWidth <= innerWidth, outside,
                shownButHidden: ${JSON.stringify(absent)}.filter(selector => rendered(document.querySelector(selector))) };
            })()`), { reflow: true, outside: [], shownButHidden: [] }, `The ${state} state (${view} view) breaks at ${width} px in ${variant}`);
            if (process.env.DRIVERUPDATER_UI_SCREENSHOTS === "1") {
              const { data } = await app.command("Page.captureScreenshot", { format: "png" });
              await writeFile(join(work, `updates-${state}-${variant}-${width}${view === "details" ? "-details" : ""}.png`), data, "base64");
            }
          }
        }
      }
      await app.evaluate("updateResults.showList(false); window.updatesWs.show()");
    }
  } finally {
    await app.evaluate('setAppearance({ theme: "light", transparency: 45 })');
    await defaultViewport(app);
    await app.evaluate("window.updatesWs.cleanup()");
  }
}
// The other sections in the new shell (1.5.0 slice 4): device rows and panel, install steps, queue, recovery. Display only: no command of
// section 3 of the plan (the six that change drivers or backups) may be invoked, and none is clicked.
async function testSections(app) {
  await until("Sections test needs an idle app", () => app.evaluate("!busy"));
  await app.command("Emulation.setDeviceMetricsOverride", { width: 1180, height: 800, deviceScaleFactor: 1, mobile: false });
  await app.evaluate(`(() => {
    const core = window.__TAURI__.core;
    const forbidden = ["apply_driver_update", "restore_driver_backup", "rollback_driver_with_windows", "create_driver_backup",
      "delete_driver_backup", "backup_all_drivers"];
    const state = window.sectionsTest = { core, calls: [], forbidden,
      saved: { devices, devicesById, selectedDeviceId, inventory, driverQueue, backupLibrary, recentDriverChanges, lastDriverResult,
        queuePlans: new Map(queuePlans), deviceFilter: deviceFilter.value, deviceState: deviceState.value,
        backupFilter: backupFilter.value, journalFilter: byId("recent-change-filter").value,
        journalAttention: byId("recent-change-attention").checked, result: sessionStorage.getItem(driverResultStorage),
        resultHidden: byId("driver-result").hidden, tab: tabs.find(tab => tab.getAttribute("aria-selected") === "true") } };
    window.__TAURI__.core = { ...core, invoke: async (name, args) => {
      state.calls.push(name);
      if (forbidden.includes(name)) throw Error("Unexpected command in the sections test: " + name);
      if (state.stubs?.[name]) return state.stubs[name](args);
      return core.invoke(name, args);
    } };
  })()`);
  try {
    // 1-2. Device rows and panel.
    const devicesOut = await app.evaluate(`(() => {
      const template = devices[0];
      devices = [
        { ...template, instanceId: "SEC-NET", name: "Section network", className: "Net", driverVersion: "9.8.7.6", isPresent: true,
          problemCode: 0, hardwareIds: ["PCI\\\\VEN_SEC&DEV_1"] },
        { ...template, instanceId: "SEC-BAD", name: "Section missing", className: "Net", driverVersion: "", isPresent: true,
          problemCode: 28, hardwareIds: [] }
      ].sort(deviceOrder);
      devicesById = new Map(devices.map(device => [device.instanceId.toUpperCase(), device]));
      deviceFilter.value = "";
      deviceState.value = "all";
      selectTab(byId("devices-tab"), true);
      filterDevices();
      const out = {};
      out.rows = [...byId("device-list").children].map(row => ({ title: row.querySelector("strong").textContent,
        label: row.querySelector(".label").textContent, trailing: row.querySelector(".trailing")?.textContent ?? null,
        badge: row.querySelector(".badge")?.textContent ?? null, height: row.getBoundingClientRect().height }));
      const details = byId("device-details");
      const tools = byId("device-tools");
      const panel = () => ({ first: details.firstElementChild.className, title: details.querySelector(".detail-hero h3").textContent,
        label: details.querySelector(".detail-hero .label").textContent,
        status: details.querySelector(".detail-hero .status")?.textContent ?? null,
        tone: details.querySelector(".detail-hero .status")?.dataset.tone ?? null,
        firstGroup: details.querySelector(".detail-group").firstElementChild.textContent,
        groupClasses: [...details.querySelectorAll(".detail-group")].slice(0, 2).map(group => group.className),
        tile: details.querySelector(".detail-hero .tile").getAttribute("aria-hidden"),
        toolsNext: tools.previousElementSibling === details });
      byId("device-list").children[0].click();
      out.missing = panel();
      byId("device-list").children[1].click();
      out.connected = panel();
      out.tools = { hidden: tools.hidden, below: tools.getBoundingClientRect().top >= details.getBoundingClientRect().bottom - 1,
        buttons: [...tools.querySelectorAll(".button:not([hidden])")].map(button => button.textContent) };
      return out;
    })()`);
    assert.deepEqual(devicesOut.rows.map(({ height, ...row }) => row), [
      { title: "Section missing", label: "Сетевой драйвер", trailing: null, badge: "Драйвер отсутствует" },
      { title: "Section network", label: "Сетевой драйвер", trailing: "9.8.7.6", badge: null }]);
    for (const row of devicesOut.rows) assert(row.height >= 55.5, `A device row is ${row.height} px high`);
    assert.deepEqual(devicesOut.missing, { first: "detail-hero", title: "Section missing", label: "Сетевой драйвер",
      status: "Драйвер отсутствует", tone: "warning", firstGroup: "Драйвер", groupClasses: ["detail-group facts", "detail-group facts"],
      tile: "true", toolsNext: true });
    assert.deepEqual({ ...devicesOut.connected, groupClasses: undefined }, { first: "detail-hero", title: "Section network",
      label: "Сетевой драйвер", status: null, tone: null, firstGroup: "Драйвер", groupClasses: undefined, tile: "true", toolsNext: true });
    assert.deepEqual(devicesOut.tools, { hidden: false, below: true, buttons: ["Найти в каталоге Microsoft"] });
    // 3. A failed first scan offers a retry; a successful read-only scan hides it again.
    const retryOut = await app.evaluate(`(async () => {
      const retry = byId("retry-scan");
      const before = { hidden: retry.hidden };
      inventory = null;
      showInventoryError(Error("x"));
      const shown = { hidden: retry.hidden, empty: byId("device-empty").textContent, enabled: !retry.disabled };
      retry.focus();
      await refreshInventory();
      return { before, shown, after: { hidden: retry.hidden, focus: document.activeElement.id, hasInventory: !!inventory } };
    })()`, true);
    assert.deepEqual(retryOut, { before: { hidden: true },
      shown: { hidden: false, empty: "Не удалось получить список устройств", enabled: true },
      after: { hidden: true, focus: "filter", hasInventory: true } });
    // 4. The package report is a numbered sequence of steps, in the spec's order (CSS counters, so the numbers are not in the text).
    const stepHeadings = 'JSON.stringify([...byId("package-details").querySelectorAll(".step > h3")].map(heading => heading.textContent))';
    const steps1 = await app.evaluate(`(() => {
      window.sectionsTest.stubs = {
        list_driver_backups: () => [{ instanceId: "SEC-NET", directory: "sec-backup", sha256: "ab".repeat(32), publishedInf: "oem1.inf",
          driverVersion: "1.0.0.0", fileCount: 2, inbox: false, createdAt: "2026-02-01T00:00:00Z", sizeBytes: 10 }],
        verify_driver_backup: () => ({ sha256: "ab".repeat(32), restoreSupported: true, originalHashChecked: true, publishedInf: "oem1.inf",
          driverVersion: "1.0.0.0", fileCount: 2, inbox: false })
      };
      const driver = { infPath: "sections.inf", driverProvider: "Section vendor", driverVersion: "3.0.0.0", catalogName: "sections.cat",
        filesVerified: true, verifiedFiles: 2, fileCount: 2, issues: [],
        candidates: [{ instanceId: "SEC-NET", name: "Section network", matchedId: "PCI\\\\VEN_SEC&DEV_1", matchKind: "hardware" }] };
      packageReport = { name: "sections.zip", sha256: "sec-sha", inspectionId: "sections-inspection", drivers: [driver] };
      selectTab(byId("packages-tab"), true);
      packageResults.set([driver], "");
      const details = byId("package-details");
      const first = details.querySelector(".step");
      return { steps: ${stepHeadings}, hero: details.firstElementChild.className,
        matchesInFirst: [...first.querySelectorAll("h3")].some(heading => heading.textContent === "Совпадения с устройствами"),
        integrity: first.textContent.includes("Целостность пакета подтверждает только проверка по каталогу CAT."),
        facts: first.classList.contains("facts"), bundle: details.textContent.includes("Перенос пакета"),
        row: { label: byId("package-list").firstElementChild.querySelector(".label").textContent,
          trailing: byId("package-list").firstElementChild.querySelector(".trailing").textContent,
          height: byId("package-list").firstElementChild.getBoundingClientRect().height } };
    })()`);
    assert.deepEqual(steps1, { steps: JSON.stringify(["Проверка пакета", "План установки"]), hero: "detail-hero", matchesInFirst: true,
      integrity: true, facts: true, bundle: true, row: { label: "sections.inf • Section vendor", trailing: "3.0.0.0", height: steps1.row.height } });
    assert(steps1.row.height >= 55.5, `A package row is ${steps1.row.height} px high`);
    const steps2 = await app.evaluate(`(() => {
      const selection = { inspectionId: "sections-inspection", infPath: "sections.inf", instanceId: "SEC-NET" };
      renderInstallationPlan(planControls, { inspectionId: "sections-inspection", currentInf: "oem1.inf", currentProvider: "Section vendor",
        currentVersion: "1.0.0.0", proposedInf: "sections.inf", proposedProvider: "Section vendor", proposedVersion: "3.0.0.0",
        blockers: ["backup_not_created"], rollbackState: "source_available", matchKind: "hardware", filesVerified: true,
        deviceName: "Section network", instanceId: "SEC-NET" }, selection, true);
      const output = planControls.output;
      const before = getComputedStyle(byId("package-details").querySelector(".step > h3"), "::before");
      const arrow = getComputedStyle(output.querySelector(".plan-comparison > .detail-group"), "::after");
      return { steps: ${stepHeadings}, number: before.content, arrow: arrow.content,
        facts: !!output.querySelector(".facts dl"), comparison: [...output.querySelectorAll(".plan-comparison h3")].map(item => item.textContent) };
    })()`);
    assert.equal(steps2.steps, JSON.stringify(["Проверка пакета", "План установки", "Резервная копия текущего драйвера"]));
    assert.notEqual(steps2.number, "none");
    assert.notEqual(steps2.arrow, "none");
    assert.equal(steps2.facts, true);
    assert.deepEqual(steps2.comparison, ["Текущий драйвер", "Предлагаемый драйвер"]);
    // The copy is reused and verified through read-only stubs; «Установка» is the last step and nothing installs.
    await app.evaluate('[...planControls.output.querySelectorAll("button")].find(button => button.textContent === "Использовать последнюю копию").click()');
    await until("The saved copy was not shown", () => app.evaluate(`!busy && [...planControls.output.querySelectorAll("button")]
      .some(button => button.textContent === "Проверить копию для отката")`));
    await app.evaluate('[...planControls.output.querySelectorAll("button")].find(button => button.textContent === "Проверить копию для отката").click()');
    await until("The copy was not verified", () => app.evaluate(`!busy && [...planControls.output.querySelectorAll("button")]
      .some(button => button.textContent === "Установить обновление")`));
    const steps3 = await app.evaluate(`(() => {
      const install = [...byId("package-details").querySelectorAll(".step")].at(-1);
      const action = [...install.querySelectorAll("button")].find(button => button.textContent === "Установить обновление");
      // The CSS counter runs 1, 2, 3, 4 in tree order only while nothing between #package-details and a step restarts it. Computed style
      // cannot return a counter's value, so check the scope: no counter-reset, no size container, no style containment on any ancestor.
      const details = byId("package-details");
      const numbers = [...details.querySelectorAll(".step")].map((step, index) => {
        for (let node = step.parentElement; node && node !== details; node = node.parentElement) {
          const style = getComputedStyle(node);
          if (style.counterReset !== "none" || style.containerType !== "normal" || /style|strict|content/.test(style.contain)) return "restarted";
        }
        return getComputedStyle(step).counterIncrement === "step 1" && getComputedStyle(details).counterReset === "step 0" ? String(index + 1) : "unnumbered";
      });
      return { steps: ${stepHeadings}, numbers, inPlan: planControls.output.contains(install), actionHost: action.parentElement === install,
        enabled: !action.disabled, next: action.nextElementSibling.className, consequences: install.querySelectorAll(".consequences li").length };
    })()`);
    assert.deepEqual(steps3, { steps: JSON.stringify(["Проверка пакета", "План установки", "Резервная копия текущего драйвера", "Установка"]),
      numbers: ["1", "2", "3", "4"], inPlan: true, actionHost: true, enabled: true, next: "status", consequences: 3 });
    await app.evaluate("clearPackagePreview()");
    // 5. The notes around a driver change: position and wording; the action itself is never clicked.
    const notes = await app.evaluate(`(() => {
      const out = {};
      const host = command => {
        const section = document.createElement("section");
        document.body.append(section);
        appendDriverChangeAction(section, { selection: { inspectionId: "sections-inspection", instanceId: "SEC-NET" } }, command);
        const result = { kinds: [...section.children].map(child => child.tagName.toLowerCase() + "." + child.className),
          lines: [...section.querySelectorAll(".consequences li")].map(item => item.textContent),
          hint: section.querySelector(".point-hint")?.textContent, firstCheckbox: section.querySelector("input")?.type,
          firstButton: section.querySelector("button").textContent, status: section.querySelector("button").nextElementSibling.className };
        section.remove();
        return result;
      };
      out.update = host("apply_driver_update");
      out.restore = host("restore_driver_backup");
      out.system = host("rollback_driver_with_windows");
      return out;
    })()`);
    const privileges = "Windows запросит права администратора, затем приложение покажет окно подтверждения с текущим драйвером. Ответ «Нет» оставит драйвер без изменений.";
    const restart = "Может понадобиться перезагрузка Windows.";
    const pointHint = "Точка восстановления Windows — снимок системных файлов и параметров. Это не резервная копия драйвера.";
    assert.deepEqual(notes.update, { kinds: ["ul.consequences", "label.label", "p.label point-hint", "button.button primary", "p.status"],
      lines: ["Перед установкой сохранён источник для отката этого драйвера.", privileges, restart], hint: pointHint,
      firstCheckbox: "checkbox", firstButton: "Установить обновление", status: "status" });
    assert.deepEqual(notes.restore, { kinds: ["label.label", "p.label point-hint", "button.button primary", "p.status"], lines: [],
      hint: pointHint, firstCheckbox: "checkbox", firstButton: "Восстановить драйвер", status: "status" });
    assert.deepEqual(notes.system, { kinds: ["ul.consequences", "label.label", "p.label point-hint", "button.button", "p.status"],
      lines: [privileges, restart], hint: pointHint, firstCheckbox: "checkbox", firstButton: "Откатить средствами Windows", status: "status" });
    // 6. The result banner says the rollback source was saved only for an update.
    const banner = await app.evaluate(`(() => {
      const base = { outcome: "cancelled", instanceId: "SEC-NET", device: "Section network", historySaved: true,
        previousVersion: "1.0.0.0", selectedVersion: "3.0.0.0" };
      const line = "Источник для отката сохранён до установки.";
      saveDriverResult({ ...base, action: "update" });
      const update = byId("driver-result-details").textContent.includes(line);
      saveDriverResult({ ...base, action: "restore" });
      const restore = byId("driver-result-details").textContent.includes(line);
      saveDriverResult({ ...base, action: "system_rollback" });
      return { update, restore, rollback: byId("driver-result-details").textContent.includes(line) };
    })()`);
    assert.deepEqual(banner, { update: true, restore: false, rollback: false });
    // 7. Queue: the badge counts drivers still to install, rows keep one strong and gain a tile, the empty state offers the way to Обновления.
    const queueOut = await app.evaluate(`(() => {
      const item = (key, state) => ({ key, instanceId: "SEC-" + key, device: "Section " + key, title: "Section driver",
        packageName: key + ".cab", packageIndex: 0, state });
      selectTab(byId("queue-tab"), true);
      driverQueue = [item("A", "installed"), item("B", "pending"), item("C", "review")];
      renderQueue();
      const list = byId("queue-list");
      const out = { nav: byId("queue-tab").querySelector(".nav-count").textContent, count: byId("queue-count").textContent,
        rows: [...list.children].map(row => [row.querySelectorAll("strong").length, row.querySelectorAll(".tile").length,
          row.querySelector(".tile").getAttribute("aria-hidden"), getComputedStyle(row, "::before").content !== "none"]),
        emptyActionHidden: byId("queue-open-updates").hidden };
      driverQueue = [];
      renderQueue();
      const open = byId("queue-open-updates");
      out.empty = { visible: !open.hidden && open.getClientRects().length > 0, text: open.textContent, message: byId("queue-empty").textContent };
      open.focus();
      open.click();
      out.after = { selected: byId("updates-tab").getAttribute("aria-selected"), focus: document.activeElement.id };
      return out;
    })()`);
    assert.deepEqual(queueOut, { nav: "2", count: "Установлено 1 из 3", rows: [[1, 1, "true", true], [1, 1, "true", true], [1, 1, "true", true]],
      emptyActionHidden: true, empty: { visible: true, text: "Перейти к обновлениям", message: "Добавьте драйверы из результатов Windows Update." },
      after: { selected: "true", focus: "updates-tab" } });
    // 8. Recovery: the segmented switch, resets for both filters, the destructive deletion buttons.
    const recoveryOut = await app.evaluate(`(async () => {
      const wait = () => new Promise(resolve => setTimeout(resolve, 0));
      const dirty = recentDriverChangesDirty;
      const out = {};
      try {
        selectTab(byId("backups-tab"), true);
        while (busy) await new Promise(resolve => setTimeout(resolve, 20));
        setRecoveryView(false);
        const entry = (key, version) => ({ instanceId: "ROOT-SEC-" + key, directory: "backup-sec-" + key, publishedInf: "oem" + key.length + ".inf",
          driverVersion: version, sha256: key.repeat(32).slice(0, 64), fileCount: 2, inbox: false, createdAt: "2026-02-01T00:00:00Z", sizeBytes: 2048 });
        backupLibrary = [entry("A", "2.0.0.0"), entry("B", "3.1.0.0")];
        updateActions();
        backupFilter.value = "";
        filterBackupLibrary();
        const reset = byId("reset-backup-filters");
        const rows = () => [...byId("backup-list").children].filter(row => !row.hidden);
        out.library = { rows: rows().map(row => [row.querySelector(".label").textContent.includes("2 КиБ"), row.querySelector(".trailing").textContent,
          row.getBoundingClientRect().height >= 55.5]), resetHidden: reset.hidden };
        backupFilter.value = "zzz";
        filterBackupLibrary();
        out.filtered = { empty: byId("backup-empty").textContent, resetVisible: !reset.hidden && reset.getClientRects().length > 0 };
        reset.focus();
        reset.click();
        out.reset = { value: backupFilter.value, rows: rows().length, focus: document.activeElement.id, hidden: reset.hidden };
        rows()[0].click();
        await wait();
        const error = document.createElement("span");
        error.style.color = "var(--error)";
        document.body.append(error);
        const errorColour = getComputedStyle(error).color;
        error.remove();
        const remove = [...byId("backup-details").querySelectorAll("button")].find(button => button.textContent === "Удалить копию");
        out.danger = { details: remove.classList.contains("danger") && getComputedStyle(remove).color === errorColour,
          dialog: byId("confirm-backup-delete").classList.contains("danger") && getComputedStyle(byId("confirm-backup-delete")).color === errorColour,
          hero: byId("backup-details").firstElementChild.className, last: byId("backup-details").lastElementChild === remove,
          facts: byId("backup-details").querySelector(".facts dt") !== null };
        // The segmented switch.
        const journalButton = byId("show-recent-changes");
        recentDriverChangesDirty = false;
        journalButton.click();
        out.segmented = { pressed: journalButton.getAttribute("aria-pressed"), other: byId("show-backup-library").getAttribute("aria-pressed"),
          libraryHidden: byId("backup-library").hidden, border: getComputedStyle(journalButton).borderTopColor,
          group: journalButton.parentElement.getAttribute("aria-label") };
        const change = (outcome, previous) => ({ instanceId: "SEC-NET", historyId: outcome[0].repeat(32), action: "update", outcome,
          previousVersion: previous, selectedVersion: "3.0.0.0", time: "2026-02-01T00:00:00Z" });
        recentDriverChanges = [change("applied", "1.0.0.0"), change("failed", "2.0.0.0")];
        filterRecentDriverChanges();
        const filter = byId("recent-change-filter");
        const journalReset = byId("reset-journal-filters");
        const journalRows = () => byId("recent-change-list").children.length;
        out.journal = { rows: journalRows(), resetHidden: journalReset.hidden,
          glyph: getComputedStyle(byId("recent-change-list").querySelector(".status"), "::before").content !== "none" };
        filter.value = "zzz";
        filterRecentDriverChanges();
        out.journalFiltered = { empty: byId("recent-change-empty").textContent, rows: journalRows(), resetVisible: !journalReset.hidden };
        byId("recent-change-attention").checked = true;
        journalReset.focus();
        journalReset.click();
        out.journalReset = { filter: filter.value, attention: byId("recent-change-attention").checked, rows: journalRows(),
          focus: document.activeElement.id, hidden: journalReset.hidden };
        return out;
      } finally {
        recentDriverChangesDirty = dirty;
        backupFilter.value = "";
        setRecoveryView(false);
      }
    })()`, true);
    assert.deepEqual(recoveryOut, {
      library: { rows: [[true, "2.0.0.0", true], [true, "3.1.0.0", true]], resetHidden: true },
      filtered: { empty: "По запросу ничего не найдено.", resetVisible: true },
      reset: { value: "", rows: 2, focus: "backup-filter", hidden: true },
      danger: { details: true, dialog: true, hero: "detail-hero", last: true, facts: true },
      segmented: { pressed: "true", other: "false", libraryHidden: true, border: recoveryOut.segmented.border, group: "Показать" },
      journal: { rows: 2, resetHidden: true, glyph: true },
      journalFiltered: { empty: "По заданным условиям записей нет.", rows: 0, resetVisible: true },
      journalReset: { filter: "", attention: false, rows: 2, focus: "recent-change-filter", hidden: true } });
    assert.notEqual(recoveryOut.segmented.border, "rgba(0, 0, 0, 0)", "The pressed segmented button has no visible border");
//SECTIONS-MORE
    assert.deepEqual(await app.evaluate("window.sectionsTest.calls.filter(name => window.sectionsTest.forbidden.includes(name))"), []);
  } finally {
    await defaultViewport(app);
    await app.evaluate(`(() => {
      const state = window.sectionsTest;
      window.__TAURI__.core = state.core;
      const saved = state.saved;
      ({ devices, devicesById, selectedDeviceId, inventory, driverQueue, backupLibrary, recentDriverChanges, lastDriverResult } = saved);
      queuePlans.clear();
      for (const [item, plan] of saved.queuePlans) queuePlans.set(item, plan);
      deviceFilter.value = saved.deviceFilter;
      deviceState.value = saved.deviceState;
      backupFilter.value = saved.backupFilter;
      byId("recent-change-filter").value = saved.journalFilter;
      byId("recent-change-attention").checked = saved.journalAttention;
      if (saved.result === null) sessionStorage.removeItem(driverResultStorage);
      else sessionStorage.setItem(driverResultStorage, saved.result);
      clearPackagePreview();
      filterDevices();
      filterBackupLibrary();
      filterRecentDriverChanges();
      renderQueue();
      if (lastDriverResult) renderDriverResult();
      byId("driver-result").hidden = saved.resultHidden;
      selectTab(saved.tab, true);
      delete window.sectionsTest;
    })()`);
    await until("Sections test left the app busy", () => app.evaluate("!busy"));
  }
}
// The states the spec lists for sign-off, built from fixtures and looked at in light and dark at both sizes. Each key element has to be rendered
// and inside (in its details view below 900 px); the pictures are written only on request. Nothing here sends a command or changes a driver:
// the state is set in the page and put back. Runs inside the screenshot fixtures of testWebview.
async function stateShots(app, name, { key, results, list }) {
  const saved = await app.evaluate("readAppearance()");
  try {
    for (const [width, height] of [[1180, 756], [780, 560]]) {
      await app.command("Emulation.setDeviceMetricsOverride", { width, height, deviceScaleFactor: 1, mobile: false });
      for (const [variant, choice] of [["light", { theme: "light", transparency: 45 }], ["dark", { theme: "dark", transparency: 45 }]]) {
        await app.evaluate(`setAppearance(${JSON.stringify(choice)})`);
        if (results && width <= 900) await app.evaluate(`${results}.showDetails()`);
        // A list state must not depend on the side an earlier step left open below 900 px.
        if (list && width <= 900) await app.evaluate(`${list}.showList(false)`);
        assert.deepEqual(await app.evaluate(`(() => {
          ${visibleInsideSource}
          const node = document.querySelector(${JSON.stringify(key)});
          node?.scrollIntoView({ block: "nearest" });
          return { reflow: document.documentElement.scrollWidth <= innerWidth, key: visibleInside(node) };
        })()`), { reflow: true, key: true }, `State ${name} at ${width} px in ${variant}`);
        if (process.env.DRIVERUPDATER_UI_SCREENSHOTS === "1") {
          const { data } = await app.command("Page.captureScreenshot", { format: "png" });
          await writeFile(join(work, `state-${name}-${variant}-${width}.png`), data, "base64");
        }
        if (results && width <= 900) await app.evaluate(`${results}.showList(false)`);
      }
    }
  } finally {
    await defaultViewport(app);
    await app.evaluate(`setAppearance(${JSON.stringify(saved)})`);
  }
}

async function testStateShots(app) {
  // 1. Stale: the list of a previous check, marked as such. 2. Ambiguous: one update, several devices and packages.
  await app.evaluate(`(() => {
    window.stateSaved = { windowsCandidates, cachedUpdates, lastUpdateCheck, updateRules, tab: tabs.find(tab => tab.getAttribute("aria-selected") === "true") };
    const stale = [1, 2].map(index => ({ key: "stale-" + index, title: "Intel - Net - 1.0.0." + index, provider: "Intel", driverClass: "Net",
      matches: [{ instanceId: "STALE-" + index, kind: "HardwareId", deviceName: "Stale adapter " + index, hardwareIdentifier: "PCI_STALE" + index }] }));
    cachedUpdates = { checkedAt: new Date(Date.now() - 300000).toISOString(), candidates: stale };
    for (const candidate of stale) cachedCandidates.add(candidate);
    windowsCandidates = null;
    lastUpdateCheck = null;
    updateRules = new Map();
    selectTab(byId("updates-tab"), true);
    displayUpdateResults();
    updateActions();
  })()`);
  await stateShots(app, "stale", { key: "#update-list .badge", list: "updateResults" });
  await app.evaluate(`(() => {
    const target = key => ({ instanceId: "AMB-" + key, kind: "HardwareId", deviceName: "Ambiguous adapter", hardwareIdentifier: "PCI_AMB" + key });
    windowsCandidates = [{ key: "amb", title: "Realtek - Net - 10.1.1.44", version: "10.1.1.44", provider: "Realtek", driverClass: "Net",
      matches: [target("A"), target("B")], packages: [{ name: "a.cab", packageKey: "amb-a" }, { name: "b.cab", packageKey: "amb-b" }] }];
    cachedUpdates = null;
    lastUpdateCheck = new Date();
    displayUpdateResults("amb");
    updateActions();
  })()`);
  await stateShots(app, "ambiguous", { key: "#update-details select", results: "updateResults" });
  await app.evaluate(`(() => {
    ({ windowsCandidates, cachedUpdates, lastUpdateCheck, updateRules } = window.stateSaved);
    displayUpdateResults();
    updateActions();
    selectTab(window.stateSaved.tab, true);
    delete window.stateSaved;
  })()`);
  // 3. A package check that failed: the retry button. 4. The plan blocker «backup_not_created» of the fixture plan (rendered by the loop's fixtures).
  await app.evaluate(`(() => {
    selectTab(byId("packages-tab"), true);
    setPackageRetry({ url: "https://example.invalid/driver.cab" });
    setStatus("package-status", "Не удалось проверить пакет. Проверка прервана.", "warning");
  })()`);
  await stateShots(app, "package-failed", { key: "#retry-package" });
  await app.evaluate(`(() => {
    setPackageRetry(null);
    setStatus("package-status", "Проверка завершена", "ok");
    // The fixture plan again, as before the backup was made: its blocker says the backup of the current driver is missing.
    const device = devices.find(item => item.isPresent && item.driverInfPath && item.driverVersion);
    renderInstallationPlan(planControls, { inspectionId: "shot-inspection", currentInf: device.driverInfPath, currentProvider: device.driverProvider,
      currentVersion: device.driverVersion, proposedInf: "shot.inf", proposedProvider: "Example Corp", proposedVersion: "9.9.9.1",
      blockers: ["backup_not_created"], rollbackState: "source_available", matchKind: "hardware", filesVerified: true,
      deviceName: device.name, instanceId: device.instanceId }, { inspectionId: "shot-inspection", infPath: "shot.inf", instanceId: device.instanceId }, true);
  })()`);
  await stateShots(app, "no-backup", { key: "#package-details .plan-blockers", results: "packageResults" });
  // 5. Restart required after a change. 6. An interrupted queue item.
  await app.evaluate(`(() => {
    window.stateSaved = { lastDriverResult, hidden: byId("driver-result").hidden, queue: driverQueue, tab: tabs.find(tab => tab.getAttribute("aria-selected") === "true") };
    lastDriverResult = { action: "update", outcome: "restart_required", device: "Fixture adapter", previousVersion: "1.0.0.1", selectedVersion: "2.0.0.2", historySaved: true };
    renderDriverResult();
    selectTab(byId("updates-tab"), true);
  })()`);
  await stateShots(app, "restart", { key: "#driver-result" });
  await app.evaluate(`(() => {
    const saved = window.stateSaved;
    lastDriverResult = saved.lastDriverResult;
    if (lastDriverResult) renderDriverResult();
    byId("driver-result").hidden = saved.hidden;
    driverQueue = [{ key: "state-interrupted", instanceId: "STATE-1", device: "Fixture adapter", title: "Драйвер", packageName: "state.cab", packageIndex: 0,
      state: "interrupted", historyId: "d".repeat(32) }];
    renderQueue();
    selectTab(byId("queue-tab"), true);
  })()`);
  await stateShots(app, "interrupted", { key: "#queue-list > li" });
  await app.evaluate(`(() => {
    driverQueue = window.stateSaved.queue;
    renderQueue();
    selectTab(window.stateSaved.tab, true);
    delete window.stateSaved;
  })()`);
}
// What a screen reader gets (the browser's accessibility tree over CDP): every control that can take input has a name, no name carries a
// Segoe Fluent private-use glyph, and ids and id references are consistent. `label` names the state in a failure.
async function axAudit(app, label) {
  await app.command("Accessibility.enable", {});
  const { nodes } = await app.command("Accessibility.getFullAXTree", {});
  const named = new Set(["button", "tab", "option", "textbox", "searchbox", "combobox", "checkbox", "radio", "slider", "link", "listbox"]);
  const problems = [];
  for (const node of nodes) {
    if (node.ignored) continue;
    const role = node.role?.value;
    const name = node.name?.value ?? "";
    if (named.has(role) && !name.trim()) problems.push(`${role} #${node.backendDOMNodeId} has no name`);
    if (/[\ue000-\uf8ff]/u.test(name)) problems.push(`${role} "${name}" has a private-use glyph in its name`);
  }
  problems.push(...await app.evaluate(`(() => {
    const out = [];
    const ids = new Map();
    for (const node of document.querySelectorAll("[id]")) ids.set(node.id, (ids.get(node.id) ?? 0) + 1);
    for (const [id, count] of ids) if (count > 1) out.push("duplicate id " + id);
    for (const attribute of ["aria-labelledby", "aria-describedby", "aria-controls", "popovertarget"]) {
      // A hidden element is not in the accessibility tree; #device-history-view gets its heading when it is first shown.
      for (const node of document.querySelectorAll("[" + attribute + "]")) {
        if (node.closest("[hidden]")) continue;
        for (const id of node.getAttribute(attribute).split(/\\s+/).filter(Boolean)) {
          if (!document.getElementById(id)) out.push(attribute + " of " + (node.id || node.tagName) + " names a missing id " + id);
        }
      }
    }
    return out;
  })()`));
  assert.deepEqual(problems, [], `Accessibility audit (${label})`);
}

// The 1.5.0 slice 5 guards: the rail's accessible names, the Tab order with a 2 px ring on every stop, selection visible without focus, and no
// motion outside prefers-reduced-motion: no-preference. Runs inside testCompactDetails, which owns the fixtures (a long update list).
async function testAccessibility(app) {
  const viewport = (width, height) => app.command("Emulation.setDeviceMetricsOverride", { width, height, deviceScaleFactor: 1, mobile: false });
  const tab = async () => {
    await app.command("Input.dispatchKeyEvent", { type: "keyDown", key: "Tab", code: "Tab", windowsVirtualKeyCode: 9, nativeVirtualKeyCode: 9 });
    await app.command("Input.dispatchKeyEvent", { type: "keyUp", key: "Tab", code: "Tab", windowsVirtualKeyCode: 9, nativeVirtualKeyCode: 9 });
  };
  const stop = () => app.evaluate(`(() => {
    const node = document.activeElement;
    // The theme radios are visually hidden; their thumbnail carries the ring.
    const ringed = node.matches('.theme-option input') ? node.closest(".theme-option").querySelector(".theme-thumb") : node;
    const style = getComputedStyle(ringed);
    const rect = ringed.getBoundingClientRect();
    return { id: node.id || node.className || node.tagName, focusVisible: node.matches(":focus-visible"), rendered: ringed.getClientRects().length > 0,
      inside: rect.right > 0 && rect.bottom > 0 && rect.left < innerWidth && rect.top < innerHeight, outline: style.outlineStyle + " " + style.outlineWidth,
      iconOnly: /^[\ue000-\uf8ff\s]*$/u.test(node.textContent) && !node.matches("input, select"), skip: node.matches(".skip-link"), end: node === document.body };
  })()`);
  // 2. Tab order: every stop of the loop shows a ring.
  const walk = async label => {
    await app.evaluate('document.querySelector(".skip-link").focus()');
    const stops = [];
    for (let count = 0; count < 100; count++) {
      await tab();
      const current = await stop();
      if (current.skip || current.end) break;
      stops.push(current);
    }
    assert(stops.length < 99, `${label}: the Tab loop never returned to the skip link`);
    assert.deepEqual(stops.filter(item => !item.focusVisible || !item.rendered || !item.inside || item.outline !== "solid 2px"), [], `${label}: a stop has no 2 px ring`);
    assert(stops.some(item => item.iconOnly), `${label}: no icon-only button among the stops`);
    return stops.length;
  };
  await app.evaluate('selectTab(byId("updates-tab"), true); displayUpdateResults("cd-0")');
  await viewport(1180, 756);
  assert(await walk("updates at 1180") > 10);
  await viewport(780, 560);
  await until("The compact layout was not applied", () => app.evaluate("matchMedia('(max-width: 900px)').matches"));
  await app.evaluate("updateResults.showList(false)");
  await walk("updates list at 780");
  await app.evaluate("updateResults.showDetails()");
  await walk("updates details at 780");
  await axAudit(app, "updates details at 780");
  await app.evaluate("updateResults.showList(false)");
  await axAudit(app, "updates list at 780");
  // The rail: each item's name is its label.
  const rail = await app.evaluate(`[...document.querySelectorAll(".nav-item")].map(item => [item.id, item.querySelector(".nav-label")?.textContent.trim() ?? null])`);
  for (const [id, label] of rail) {
    assert(label, `${id} has no label text`);
    const { result } = await app.command("Runtime.evaluate", { expression: `byId("${id}")`, returnByValue: false });
    const { nodes } = await app.command("Accessibility.getPartialAXTree", { objectId: result.objectId, fetchRelatives: false });
    assert(nodes[0].name.value.startsWith(label), `The rail item ${id} is named "${nodes[0].name.value}", not "${label}"`);
  }
  // Selection stays visible without focus.
  assert.deepEqual(await app.evaluate(`(() => {
    const row = byId("update-list").querySelector('[aria-selected="true"]');
    row.blur();
    const style = getComputedStyle(row);
    return { outline: style.outlineStyle, filled: style.backgroundColor !== "rgba(0, 0, 0, 0)" };
  })()`), { outline: "none", filled: true });
  // The theme popover.
  await viewport(1180, 756);
  await app.evaluate('byId("appearance").showPopover()');
  await axAudit(app, "the appearance popover");
  await app.evaluate('byId("appearance").hidePopover()');
  // 3. Motion: every rule that moves lies inside prefers-reduced-motion: no-preference, and none runs under reduce.
  const unguarded = await app.evaluate(`(() => {
    const moving = ["transition", "transitionProperty", "transitionDuration", "animation", "animationName", "animationDuration", "scrollBehavior"];
    const out = [];
    const walk = (rules, guarded) => {
      for (const rule of rules) {
        if (rule.cssRules && rule.type !== CSSRule.KEYFRAMES_RULE) {
          const isMedia = rule.type === CSSRule.MEDIA_RULE;
          walk(rule.cssRules, guarded || (isMedia && /prefers-reduced-motion:\\s*no-preference/.test(rule.conditionText)));
        }
        if (!guarded && rule.style && moving.some(property => rule.style[property] && !["none", "0s", "auto", "initial"].includes(rule.style[property]))) {
          out.push(rule.selectorText);
        }
      }
    };
    for (const sheet of document.styleSheets) walk(sheet.cssRules, false);
    return out;
  })()`);
  assert.deepEqual(unguarded, [], "Motion outside prefers-reduced-motion: no-preference");
  await app.command("Emulation.setEmulatedMedia", { features: [{ name: "prefers-reduced-motion", value: "reduce" }] });
  try {
    await viewport(780, 560);
    assert.equal(await app.evaluate(`(async () => {
      byId("appearance").showPopover();
      byId("appearance").hidePopover();
      updateResults.showDetails();
      updateResults.showList();
      await new Promise(resolve => requestAnimationFrame(resolve));
      return document.getAnimations().length;
    })()`, true), 0, "An animation runs under prefers-reduced-motion: reduce");
  } finally {
    await app.command("Emulation.setEmulatedMedia", { features: [] });
  }
  for (const file of ["ui/app.js", "ui/theme.js"]) {
    const source = await readFile(file, "utf8");
    assert(!/behavior:\s*["']smooth["']/.test(source) && !/\.animate\(/.test(source), `${file} moves things outside the CSS guard`);
  }
}
// Compact list/details views (1.5.0 slice 5): below 900 px each split shows one side. Opening and closing the view is display only: the fake
// invoke records every command and only set_update_rule and search_catalog (two fixtures below) may be called, no queue write may happen.
async function testCompactDetails(app) {
  await until("Compact details test needs an idle app", () => app.evaluate("!busy"));
  const viewport = (width, height) => app.command("Emulation.setDeviceMetricsOverride", { width, height, deviceScaleFactor: 1, mobile: false });
  const press = async (key, code, windowsVirtualKeyCode, extra = {}) => {
    await app.command("Input.dispatchKeyEvent", { type: "keyDown", key, code, windowsVirtualKeyCode, nativeVirtualKeyCode: windowsVirtualKeyCode, ...extra });
    await app.command("Input.dispatchKeyEvent", { type: "keyUp", key, code, windowsVirtualKeyCode, nativeVirtualKeyCode: windowsVirtualKeyCode, ...extra, text: undefined });
  };
  const keys = {
    enter: () => press("Enter", "Enter", 13, { text: "\r" }),
    ctrlF: () => press("f", "KeyF", 70, { modifiers: 2 }),
    down: () => press("ArrowDown", "ArrowDown", 40)
  };
  // A real mouse click in the middle of the first node the expression returns.
  const click = async expression => {
    const point = await app.evaluate(`(() => { const node = (${expression}); node.scrollIntoView({ block: "nearest" });
      const rect = node.getBoundingClientRect(); return { x: rect.left + rect.width / 2, y: rect.top + rect.height / 2 }; })()`);
    await app.command("Input.dispatchMouseEvent", { type: "mouseMoved", ...point });
    await app.command("Input.dispatchMouseEvent", { type: "mousePressed", button: "left", clickCount: 1, ...point });
    await app.command("Input.dispatchMouseEvent", { type: "mouseReleased", button: "left", clickCount: 1, ...point });
  };
  const axName = async expression => {
    const { result } = await app.command("Runtime.evaluate", { expression, returnByValue: false });
    const { nodes } = await app.command("Accessibility.getPartialAXTree", { objectId: result.objectId, fetchRelatives: false });
    return nodes[0].name?.value;
  };
  const longId = "PCI\\VEN_8086&DEV_" + "A1B2C3D4".repeat(26);
  await app.evaluate(`(() => {
    const core = window.__TAURI__.core;
    const setItem = Storage.prototype.setItem;
    const saved = { windowsCandidates, devices, devicesById, selectedDeviceId, driverQueue, updateRules, queueBatch, updateDevice, showHiddenUpdates,
      lastUpdateCheck, windowsSearchPartial, backupLibrary, packageReport, filter: updateFilter.value, deviceFilter: deviceFilter.value,
      deviceState: deviceState.value, provider: updateProvider.value, sort: updateSort.value, backupFilter: backupFilter.value,
      stored: localStorage.getItem(queueStorage), tab: tabs.find(tab => tab.getAttribute("aria-selected") === "true") };
    const state = window.compactTest = { calls: [], writes: [], saved };
    window.__TAURI__.core = { ...core, invoke: async (name, args) => {
      state.calls.push(name);
      if (name === "list_update_rules") return [];
      if (name === "set_update_rule") return { key: args.key, action: args.action, until: null };
      if (name === "search_catalog") return { queries: ["PCI_COMPACT"], query: null, rows: 0, total: null, maxPackage: 536870912, entries: [] };
      throw Error("Unexpected command in the compact details test: " + name);
    } };
    Storage.prototype.setItem = function(key, value) {
      if (this === localStorage && key === queueStorage) state.writes.push(value);
      return setItem.call(this, key, value);
    };
    state.cleanup = () => {
      Storage.prototype.setItem = setItem;
      window.__TAURI__.core = core;
      if (saved.stored === null) localStorage.removeItem(queueStorage);
      else localStorage.setItem(queueStorage, saved.stored);
      clearQueueBatch();
      ({ windowsCandidates, devices, devicesById, selectedDeviceId, driverQueue, updateRules, updateDevice, showHiddenUpdates, lastUpdateCheck,
        windowsSearchPartial, backupLibrary } = saved);
      updateFilter.value = saved.filter;
      deviceFilter.value = saved.deviceFilter;
      deviceState.value = saved.deviceState;
      updateProvider.value = saved.provider;
      updateSort.value = saved.sort;
      backupFilter.value = saved.backupFilter;
      packageReport = null;
      clearPackagePreview();
      packageReport = saved.packageReport;
      displayUpdateResults();
      filterDevices();
      filterBackupLibrary();
      renderQueue();
      updateActions();
      selectTab(saved.tab, true);
      for (const split of document.querySelectorAll(".split")) delete split.dataset.view;
    };
    const match = (instanceId, deviceName, kind = "HardwareId") => ({ instanceId, kind, deviceName, hardwareIdentifier: "PCI_VEN_" + instanceId });
    const template = saved.devices[0];
    const fixtureDevices = Array.from({ length: 30 }, (_, index) => ({ ...template, instanceId: "CD-" + index, name: "Compact device " + index,
      className: "Net", driverVersion: "1.0.0." + index, isPresent: true, problemCode: 0, hardwareIds: ["PCI\\\\VEN_CD&DEV_" + index] }));
    fixtureDevices.push({ ...template, instanceId: "CD-LONG", name: "Compact long id", className: "Net", driverVersion: "30.0.101.1191", isPresent: true,
      problemCode: 0, hardwareIds: [${JSON.stringify(longId)}] });
    const candidates = fixtureDevices.slice(0, 30).map((device, index) => ({ key: "cd-" + index, title: "Vendor - Net - 1.0.0." + index,
      driverClass: "Net", provider: "Vendor", size: (index + 1) * 1000, matches: [match(device.instanceId, device.name)],
      packages: [{ name: "cd" + index + ".cab", packageKey: "cd-" + index }] }));
    const multi = { key: "cd-multi", title: "Realtek - Net - 10.1.1.44", version: "10.1.1.44", driverClass: "Net", provider: "Realtek", size: 1048576,
      matches: [match("CD-MULTI-A", "Compact multi"), match("CD-MULTI-B", "Compact multi"), match("CD-MULTI-C", "Compact multi", "CompatibleId")],
      packages: [{ name: "m1.cab", packageKey: "cd-m1" }, { name: "m2.cab", packageKey: "cd-m2" }] };
    state.long = { key: "cd-long", title: "V".repeat(120), version: "31.0.101.5592", driverClass: "Net",
      matches: [{ instanceId: "CD-LONG", kind: "HardwareId", deviceName: "Compact long id", hardwareIdentifier: ${JSON.stringify(longId)} }],
      packages: [{ name: "long.cab", packageKey: "cd-long" }] };
    candidates.push(multi, state.long);
    queueBatch = null;
    clearQueueBatch();
    updateRules = new Map();
    updateDevice = null;
    showHiddenUpdates = false;
    lastUpdateCheck = new Date();
    windowsSearchPartial = false;
    driverQueue = [];
    devices = fixtureDevices;
    devicesById = new Map([...fixtureDevices, ...["A", "B", "C"].map(key => ({ ...template, instanceId: "CD-MULTI-" + key, name: "Compact multi",
      driverVersion: "1.0.0." + key.charCodeAt(0), isPresent: true }))].map(device => [device.instanceId, device]));
    windowsCandidates = candidates;
    updateFilter.value = "";
    updateProvider.value = "";
    updateSort.value = "";
    deviceFilter.value = "";
    deviceState.value = "all";
    // Display fixtures for the package and backup splits: two INF files in a report, three copies of devices that are not in the list.
    const driver = index => ({ infPath: "compact" + index + ".inf", driverProvider: "Example Corp", driverVersion: "9.9.9." + index, catalogName: "compact.cat",
      filesVerified: false, verifiedFiles: 0, fileCount: 3, issues: [], candidates: [] });
    packageReport = { name: "compact.zip", sha256: "f".repeat(64), inspectionId: "compact-inspection", drivers: [driver(1), driver(2)] };
    packageResults.set(packageReport.drivers, "");
    backupLibrary = ["a", "b", "c"].map(key => ({ instanceId: "ROOT-COMPACT-GONE-" + key, directory: "backup-compact-" + key, publishedInf: "oem1.inf",
      driverVersion: "1.2.3." + key.charCodeAt(0), sha256: key.repeat(64), fileCount: 3, inbox: false, createdAt: "2026-02-01T00:00:00Z", sizeBytes: 1048576 }));
    backupFilter.value = "";
    selectTab(byId("devices-tab"), true);
    filterDevices();
    selectTab(byId("updates-tab"), true);
    displayUpdateResults(candidates[0].key);
    filterBackupLibrary();
    updateActions();
  })()`);
  // What a split shows right now.
  const snapshot = prefix => `(() => {
    ${visibleInsideSource}
    const list = byId("${prefix}-list");
    const split = list.closest(".split");
    const toolbar = split.parentElement.querySelector(":scope > .toolbar:has(input[type='search'])");
    const selected = list.querySelector('[aria-selected="true"]');
    const detail = split.querySelector(".detail-card");
    return { view: split.dataset.view ?? null, list: rendered(list.closest(".list-card")), detail: rendered(detail), back: rendered(byId("${prefix}-back")),
      toolbar: toolbar ? rendered(toolbar) : null, detailWidth: Math.round(detail.getBoundingClientRect().width), active: document.activeElement.id,
      activeSelected: document.activeElement.getAttribute("aria-selected"), selected: selected?.querySelector("strong")?.textContent ?? null,
      scroll: list.scrollTop };
  })()`;
  const prefixes = { update: "updates-tab", device: "devices-tab", package: "packages-tab", backup: "backups-tab" };
  try {
    await viewport(780, 560);
    const commandsBefore = await app.evaluate("window.compactTest.calls.length");
    // 1. The list view of each split: the list (and its toolbar) is shown, the details and «Назад» are not.
    for (const [prefix, tab] of Object.entries(prefixes)) {
      await app.evaluate(`selectTab(byId("${tab}"), true)`);
      const shown = await app.evaluate(snapshot(prefix));
      assert.deepEqual([shown.list, shown.detail, shown.back, shown.view ?? "list"], [true, false, false, "list"], `${prefix}: the list view is wrong: ${JSON.stringify(shown)}`);
      if (shown.toolbar !== null) assert.equal(shown.toolbar, true, `${prefix}: the toolbar is not shown in the list view`);
    }
    // 2-4. Enter opens the details, Escape and «Назад» return to the same row and scroll. Updates and devices have long scrolling lists.
    for (const [prefix, tab, scrolls] of [["update", "updates-tab", true], ["device", "devices-tab", true], ["package", "packages-tab", false],
      ["backup", "backups-tab", false]]) {
      await app.evaluate(`selectTab(byId("${tab}"), true)`);
      // A row that is fully inside the list after scrolling it down.
      const row = await app.evaluate(`(() => {
        const list = byId("${prefix}-list");
        if (${scrolls}) list.scrollTop = 400;
        const box = list.getBoundingClientRect();
        const rows = [...list.children].filter(row => !row.hidden);
        const visible = rows.filter(row => { const r = row.getBoundingClientRect(); return r.top >= box.top && r.bottom <= box.bottom; });
        const choice = visible.at(1) ?? visible[0];
        choice.focus({ preventScroll: true });
        window.compactTest.row = rows.indexOf(choice);
        return { index: rows.indexOf(choice), scroll: list.scrollTop, title: choice.querySelector("strong").textContent, count: rows.length };
      })()`);
      if (scrolls) assert(row.scroll >= 400, `${prefix}: the list did not scroll (${row.scroll})`);
      await keys.enter();
      const opened = await app.evaluate(snapshot(prefix));
      assert.equal(opened.view, "details", `${prefix}: Enter did not open the details: ${JSON.stringify(opened)}`);
      assert.deepEqual([opened.list, opened.detail, opened.back, opened.toolbar], [false, true, true, opened.toolbar === null ? null : false]);
      assert(opened.detailWidth >= 600, `${prefix}: the details are ${opened.detailWidth} px wide`);
      assert.equal(opened.active, `${prefix}-back`);
      assert.equal(await axName(`byId("${prefix}-back")`), "Назад к списку");
      assert.equal(await app.evaluate(`byId("${prefix}-details").querySelector(".detail-title")?.textContent ?? null`),
        prefix === "package" ? "Пакет драйвера" : row.title, `${prefix}: the details show another item`);
      if (prefix === "update") assert.equal(await app.evaluate(`(() => { ${visibleInsideSource} return visibleInside(byId("update-actions").querySelector(".primary")); })()`), true);
      await trustedEscape(app);
      const closed = await app.evaluate(snapshot(prefix));
      assert.deepEqual([closed.view, closed.list, closed.detail, closed.back, closed.activeSelected, closed.selected, closed.scroll],
        ["list", true, false, false, "true", row.title, row.scroll], `${prefix}: Escape did not restore the row and scroll: ${JSON.stringify(closed)}`);
      // A real click on another fully visible row, then «Назад» with the mouse.
      await click(`(() => { const list = byId("${prefix}-list"); const box = list.getBoundingClientRect();
        return [...list.children].filter(row => !row.hidden).filter(row => { const r = row.getBoundingClientRect(); return r.top >= box.top && r.bottom <= box.bottom; }).at(-1); })()`);
      const clicked = await app.evaluate(snapshot(prefix));
      assert.deepEqual([clicked.view, clicked.active], ["details", `${prefix}-back`], `${prefix}: a click did not open the details`);
      const clickedTitle = await app.evaluate(`byId("${prefix}-details").querySelector(".detail-title")?.textContent ?? null`);
      await click(`byId("${prefix}-back")`);
      const back = await app.evaluate(snapshot(prefix));
      assert.deepEqual([back.view, back.activeSelected, back.scroll], ["list", "true", row.scroll], `${prefix}: «Назад» did not restore the list: ${JSON.stringify(back)}`);
      if (prefix !== "package") assert.equal(back.selected, clickedTitle);
    }
    assert.equal(await app.evaluate("window.compactTest.calls.length"), commandsBefore, "Opening and closing a details view ran a command");
    // Escape does not leave the details while an operation runs; «Назад» still works.
    await app.evaluate(`selectTab(byId("updates-tab"), true); byId("update-list").querySelector('[aria-selected="true"]').focus(); byId("update-list").querySelector('[aria-selected="true"]').click()`);
    await app.evaluate("busy = true");
    await trustedEscape(app);
    assert.equal((await app.evaluate(snapshot("update"))).view, "details", "Escape left the details during an operation");
    await app.evaluate("busy = false");
    await trustedEscape(app);
    assert.equal((await app.evaluate(snapshot("update"))).view, "list");
    // 5. Arrow keys move the selection and keep the list view.
    await app.evaluate(`byId("update-list").querySelector('[aria-selected="true"]').focus({ preventScroll: true })`);
    const before = (await app.evaluate(snapshot("update"))).selected;
    await keys.down();
    const moved = await app.evaluate(snapshot("update"));
    assert.deepEqual([moved.view, moved.selected !== before, moved.activeSelected], ["list", true, "true"]);
    // 6. Batch mode: a check box toggles without opening; the batch tools stay under the list; an ambiguous pair opens the choice.
    await app.evaluate(`byId("start-queue-batch").click()`);
    assert.equal(await app.evaluate("queueBatch !== null"), true, "Batch mode did not start");
    await click(`byId("update-list").children[3].querySelector(".row-check")`);
    assert.deepEqual(await app.evaluate(`(() => {
      ${visibleInsideSource}
      return { view: byId("update-list").closest(".split").dataset.view, tools: visibleInside(byId("queue-batch-tools")),
        review: visibleInside(byId("review-queue-batch")), count: byId("queue-batch-count").textContent };
    })()`), { view: "list", tools: true, review: true, count: "Выбрано устройств · 1" });
    await app.evaluate(`byId("update-list").scrollTop = byId("update-list").scrollHeight`);
    await click(`[...byId("update-list").children].find(row => row.textContent.includes("Compact multi")).querySelector(".row-check")`);
    assert.deepEqual(await app.evaluate(`(() => {
      ${visibleInsideSource}
      return { view: byId("update-list").closest(".split").dataset.view, focus: document.activeElement.id, choice: visibleInside(byId("queue-target")) };
    })()`), { view: "details", focus: "queue-target", choice: true });
    await axAudit(app, "updates in batch mode");
    await app.evaluate(`byId("cancel-queue-batch").click()`);
    // 7. Focus sites: each lands on a rendered element.
    await app.evaluate(`selectTab(byId("updates-tab"), true); displayUpdateResults("cd-0"); byId("update-list").querySelector('[aria-selected="true"]').click()`);
    assert.equal((await app.evaluate(snapshot("update"))).view, "details");
    await keys.ctrlF();
    assert.deepEqual(await app.evaluate(`({ view: byId("update-list").closest(".split").dataset.view, focus: document.activeElement.id,
      shown: byId("update-filter").getClientRects().length > 0 })`), { view: "list", focus: "update-filter", shown: true });
    await app.evaluate(`byId("update-list").querySelector('[aria-selected="true"]').click()`);
    await app.evaluate(`byId("update-rule-toggle").click(); byId("update-rule-actions").querySelector("button").click()`);
    await until("The rule action did not finish", () => app.evaluate("!busy"));
    assert.deepEqual(await app.evaluate(`({ view: byId("update-list").closest(".split").dataset.view, focus: document.activeElement.id,
      shown: byId("show-hidden-updates").getClientRects().length > 0, calls: window.compactTest.calls.filter(name => name === "set_update_rule").length })`),
      { view: "list", focus: "show-hidden-updates", shown: true, calls: 1 });
    await app.evaluate(`updateRules = new Map(); displayUpdateResults("cd-0")`);
    await app.evaluate(`byId("update-list").querySelector('[aria-selected="true"]').click()`);
    await app.evaluate(`updateFilter.value = "zzz-nothing"; updateFilter.dispatchEvent(new Event("input"))`);
    assert.deepEqual(await app.evaluate(`({ view: byId("update-list").closest(".split").dataset.view, empty: byId("update-empty").getClientRects().length > 0,
      focus: document.activeElement.id })`), { view: "list", empty: true, focus: "update-filter" });
    await app.evaluate(`updateFilter.value = ""; updateFilter.dispatchEvent(new Event("input"))`);
    // The catalog button of the sidebar draws its results in the device details.
    await app.evaluate(`selectTab(byId("devices-tab"), true); deviceResults.showList(false); byId("device-list").children[0].click()`);
    await app.evaluate(`byId("manage-catalog").click()`);
    await until("The catalog search did not finish", () => app.evaluate("!busy"));
    assert.deepEqual(await app.evaluate(`(() => { const results = byId("device-details").querySelector("[data-catalog-results]");
      return { view: byId("device-list").closest(".split").dataset.view, results: !!results && results.getClientRects().length > 0 }; })()`),
      { view: "details", results: true });
    await app.evaluate(`deviceResults.showList(false)`);
    // 8. The view follows the window: both sides at 1180, the side that holds the focus when it shrinks again.
    await app.evaluate(`selectTab(byId("updates-tab"), true); byId("update-list").querySelector('[aria-selected="true"]').click()`);
    await viewport(1180, 756);
    await until("The wide layout was not applied", () => app.evaluate("!matchMedia('(max-width: 900px)').matches"));
    const wide = await app.evaluate(snapshot("update"));
    assert.deepEqual([wide.list, wide.detail, wide.back], [true, true, false]);
    await app.evaluate(`byId("update-details").focus()`);
    await viewport(780, 560);
    await until("The compact layout was not applied", () => app.evaluate("matchMedia('(max-width: 900px)').matches"));
    assert.equal((await app.evaluate(snapshot("update"))).view, "details");
    await viewport(1180, 756);
    await until("The wide layout was not applied", () => app.evaluate("!matchMedia('(max-width: 900px)').matches"));
    await app.evaluate(`byId("update-list").querySelector('[aria-selected="true"]').focus()`);
    await viewport(780, 560);
    await until("The compact layout was not applied", () => app.evaluate("matchMedia('(max-width: 900px)').matches"));
    assert.equal((await app.evaluate(snapshot("update"))).view, "list");
    // 9. At 1180 Enter keeps the focus on the row, both sides stay, and Escape changes nothing.
    await viewport(1180, 756);
    await until("The wide layout was not applied", () => app.evaluate("!matchMedia('(max-width: 900px)').matches"));
    await app.evaluate(`byId("update-list").querySelector('[aria-selected="true"]').focus()`);
    const wideBefore = await app.evaluate(snapshot("update"));
    await keys.enter();
    await trustedEscape(app);
    const wideAfter = await app.evaluate(snapshot("update"));
    assert.deepEqual([wideAfter.view, wideAfter.list, wideAfter.detail, wideAfter.back, wideAfter.active],
      [wideBefore.view, true, true, false, wideBefore.active]);
    assert.equal(wideAfter.activeSelected, "true");
    // 10. Long values: no sideways overflow in any layout, unknown metadata in words, versions side by side while they fit on one line each
    // and stacked (each on one line) when the panel is narrower.
    const longValues = async (width, height) => {
      await viewport(width, height);
      await until("The layout did not change", () => app.evaluate(`innerWidth === ${width}`));
      return app.evaluate(`(() => {
        const details = byId("update-details");
        const installed = details.querySelector(".version-installed").getBoundingClientRect();
        const available = details.querySelector(".version-available").getBoundingClientRect();
        const line = node => parseFloat(getComputedStyle(node).lineHeight) || parseFloat(getComputedStyle(node).fontSize) * 1.3;
        const range = document.createRange();
        range.selectNodeContents(details.querySelector(".version-available"));
        return { overflow: details.scrollWidth - details.clientWidth, facts: [...details.querySelectorAll(".update-facts dd")].map(node => node.textContent),
          sideBySide: Math.abs(installed.top - available.top) < 2, stacked: available.top >= installed.bottom - 0.5,
          oneLine: [".version-installed", ".version-available"].every(selector =>
            details.querySelector(selector).getBoundingClientRect().height < 1.6 * line(details.querySelector(selector))),
          texts: [details.querySelector(".version-installed").textContent.replaceAll("\u200b", ""), details.querySelector(".version-available").textContent],
          textWidth: Math.round(range.getBoundingClientRect().width), panel: details.clientWidth };
      })()`);
    };
    await viewport(780, 560);
    await app.evaluate(`selectTab(byId("updates-tab"), true); displayUpdateResults("cd-long"); updateResults.showDetails();
      byId("update-technical-toggle").click()`);
    const unknown = ["Неизвестно", "Неизвестно", "Неизвестно"];
    const compact = await longValues(780, 560);
    assert.deepEqual([compact.overflow <= 0, compact.facts, compact.sideBySide, compact.oneLine], [true, unknown, true, true], JSON.stringify(compact));
    const roomy = await longValues(1180, 756);
    assert.deepEqual([roomy.overflow <= 0, roomy.facts, roomy.sideBySide, roomy.oneLine], [true, unknown, true, true], JSON.stringify(roomy));
    const tight = await longValues(1000, 640);
    assert.deepEqual([tight.overflow <= 0, tight.facts, tight.stacked, tight.oneLine], [true, unknown, true, true], JSON.stringify(tight));
    assert.deepEqual(tight.texts, ["30.0.101.1191", "31.0.101.5592"]);
    // The device with a 220-character id.
    for (const [width, height] of [[780, 560], [1180, 756]]) {
      await viewport(width, height);
      await until("The layout did not change", () => app.evaluate(`innerWidth === ${width}`));
      await app.evaluate(`selectTab(byId("devices-tab"), true); deviceResults.showList(false);
        [...byId("device-list").children].find(row => row.textContent.includes("Compact long id")).click();
        for (const summary of byId("device-details").querySelectorAll(".device-identifiers > summary")) summary.click()`);
      assert.equal(await app.evaluate(`byId("device-details").scrollWidth <= byId("device-details").clientWidth`), true, `The long id overflows at ${width} px`);
    }
    await app.evaluate("deviceResults.showList(false); updateResults.showList(false)");
    // 11. Nothing but the two fixtures' commands ran, and nothing was written to the queue.
    const calls = await app.evaluate("window.compactTest.calls");
    assert.deepEqual([...new Set(calls)].filter(name => !["set_update_rule", "search_catalog", "list_update_rules"].includes(name)), []);
    assert.deepEqual(await app.evaluate("window.compactTest.writes"), [], "The compact view wrote the queue");
    await testAccessibility(app);
  } finally {
    await app.evaluate(`busy = false; window.compactTest.cleanup(); delete window.compactTest`);
    await defaultViewport(app);
  }
}
async function testWebview() {
  const writer = launch();
  const first = await attach();
  await until("Queue lock unavailable", () => first.evaluate("queueWritable"));
  assert.equal(await first.evaluate('!!document.querySelector(".device-identifiers > summary") && !document.querySelector(".device-identifiers dl")'), true);
  await first.evaluate('document.querySelector(".device-identifiers summary").click()');
  await until("Device identifiers did not expand",
    () => first.evaluate('!!document.querySelector(".device-identifiers[open] dl dd")'));
  await first.evaluate('document.querySelector(".device-identifiers summary").click()');
  await first.evaluate(`(() => {
    const list = byId("device-list");
    const kept = list.firstElementChild;
    selectTab(byId("updates-tab"), true);
    refreshInventory().then(() => {
      const deferred = deviceListDirty && list.firstElementChild === kept;
      selectTab(byId("devices-tab"), true);
      window.inventoryListRefresh = { deferred, refreshed: !deviceListDirty && list.firstElementChild !== kept };
    }).catch(error => { window.inventoryListRefresh = { error: String(error) }; });
  })()`);
  assert.deepEqual(await until("Deferred inventory rendering did not complete",
    () => first.evaluate("window.inventoryListRefresh")), { deferred: true, refreshed: true });
  const filters = await first.evaluate(`(() => {
    const realDevices = devices;
    const template = devices[0];
    devices = [
      { ...template, instanceId: "TEST-OK", name: "Controller", isPresent: true, problemCode: 0 },
      { ...template, instanceId: "TEST-BAD", name: "Network adapter", isPresent: true, problemCode: 28, hardwareIds: ["PCI\\VEN_TEST"] },
      { ...template, instanceId: "TEST-OFF", name: "Old network adapter", isPresent: false, problemCode: 28 }
    ];
    const order = [...devices].reverse().sort(deviceOrder).map(device => device.instanceId);
    filterDevices();
    const list = byId("device-list");
    const visibleRows = () => [...list.children].filter(row => !row.hidden);
    [...list.children].find(row => row.textContent.includes("Network adapter") && !row.textContent.includes("Old")).click();
    const missingLabel = byId("open-catalog").textContent;
    [...list.children].find(row => row.textContent.includes("Controller")).click();
    const usualLabel = byId("open-catalog").textContent;
    const cached = list.children[1];
    const observer = new MutationObserver(() => {});
    observer.observe(list, { subtree: true, attributes: true, attributeFilter: ["aria-selected"] });
    list.firstElementChild.dispatchEvent(new KeyboardEvent("keydown", { key: "ArrowDown", bubbles: true }));
    const selectionWrites = observer.takeRecords().length;
    observer.disconnect();
    const select = state => {
      deviceState.value = state;
      deviceState.dispatchEvent(new Event("change"));
      return visibleRows().map(row => row.querySelector("strong").textContent);
    };
    const connected = select("connected");
    const problems = select("problems");
    const reused = visibleRows()[0] === cached;
    const disconnected = select("disconnected");
    deviceFilter.value = "TEST-BAD";
    filterDevices();
    const combined = visibleRows().length;
    resetDeviceFilters.focus();
    resetDeviceFilters.click();
    const reset = visibleRows().length === 3 && resetDeviceFilters.hidden && document.activeElement === deviceFilter;
    devices = realDevices;
    filterDevices();
    return { order, missingLabel, usualLabel, connected, problems, disconnected, reused, combined, reset, selectionWrites };
  })()`);
  assert.deepEqual(filters, {
    order: ["TEST-BAD", "TEST-OK", "TEST-OFF"], missingLabel: "Найти драйвер", usualLabel: "Найти в каталоге Microsoft",
    connected: ["Controller", "Network adapter"], problems: ["Network adapter"],
    disconnected: ["Old network adapter"], reused: true, combined: 0, reset: true, selectionWrites: 2
  });
  const keyboard = await first.evaluate(`(() => {
    const shortcut = () => document.dispatchEvent(new KeyboardEvent("keydown", {
      key: "а", code: "KeyF", ctrlKey: true, bubbles: true, cancelable: true
    }));
    shortcut();
    const device = document.activeElement.id;
    const hits = [
      { key: "first", title: "Test update one", matches: [] },
      { key: "second", title: "Test update two", matches: [] }
    ];
    windowsCandidates = hits;
    displayUpdateResults();
    updateActions();
    selectTab(byId("updates-tab"), true);
    shortcut();
    const update = document.activeElement.id;
    byId("update-list").children[1].focus();
    byId("update-list").children[1].click();
    displayUpdateResults();
    const preserved = document.activeElement === byId("update-list").children[1] &&
      document.activeElement.getAttribute("aria-selected") === "true";
    setSearchCancel(false, false);
    byId("cancel-search").focus();
    setSearchCancel(true, false);
    return { device, update, preserved, afterCancel: document.activeElement.id, summary: searchSummary({ candidates: hits }) };
  })()`);
  assert.deepEqual(keyboard, {
    device: "filter", update: "update-filter", preserved: true, afterCancel: "updates-tab", summary: "Найдено обновлений: 2."
  });
  const decisions = await first.evaluate(`(() => {
    const device = devices.find(item => item.isPresent && item.driverVersion);
    const counterpart = "FIXTURE-TARGET-2";
    const tentative = "FIXTURE-COMPATIBLE";
    const match = (instanceId, kind, deviceName = "Сетевой адаптер") => ({
      instanceId, kind, deviceName, hardwareIdentifier: "PCI_FIXTURE_ID"
    });
    const matches = [
      match(device.instanceId.toLowerCase(), "CompatibleId"), match(device.instanceId, "HardwareId"),
      match(counterpart, "HardwareId"), match(tentative, "CompatibleId", "USB-адаптер")
    ];
    windowsCandidates = [
      { key: "network", title: "Intel – Net – 2.0.0.0", driverClass: "Net", provider: "Intel",
        version: "2.0.0.0", packages: [{ name: "test.cab", packageKey: "fixture-one" },
          { name: "second.cab", packageKey: "fixture-two" }], matches },
      { key: "catalog-only", title: "Пакет из каталога", matches: [match(tentative, "CompatibleId", "USB-адаптер")] }
    ];
    displayUpdateResults();
    const panel = byId("update-details");
    const target = byId("queue-target");
    const add = [...byId("update-actions").querySelectorAll("button")].find(button => button.textContent === "В очередь");
    const evidence = () => panel.querySelector(".version-compare").textContent + " " + panel.querySelector(".update-evidence").textContent;
    const exact = target.options.length === 3 && evidence().includes("Точное совпадение") &&
      evidence().includes(device.driverVersion) && evidence().includes("2.0.0.0") && !add.hidden;
    target.selectedIndex = 2;
    target.dispatchEvent(new Event("change"));
    const previousQueue = driverQueue.length;
    add.click();
    const tentativeOnly = add.hidden && evidence().includes("требует ручной проверки") && driverQueue.length === previousQueue;
    target.selectedIndex = 1;
    target.dispatchEvent(new Event("change"));
    byId("update-package").selectedIndex = 1;
    byId("update-package").dispatchEvent(new Event("change"));
    displayUpdateResults();
    const keptChoices = byId("queue-target").selectedIndex === 1 && byId("update-package").selectedIndex === 1;
    const core = window.__TAURI__.core;
    window.packageTestRequests = [];
    window.packageTestCancels = 0;
    window.PackageTestChannel = class { onmessage = null; };
    window.emitPackageProgress = ({ onProgress }, requestId, phase, received, total) =>
      onProgress.onmessage({ requestId, phase, received, total });
    window.readPackageProgress = () => {
      const progress = byId("package-download-progress");
      const detail = byId("package-progress-detail");
      const barVisible = !!progress.getClientRects().length;
      return {
        barVisible,
        detail: detail.getClientRects().length ? detail.textContent.trim() : "",
        value: progress.hasAttribute("value") ? progress.value : null,
        max: progress.max
      };
    };
    window.__TAURI__.core = { ...core, Channel: window.PackageTestChannel, invoke: async (name, args) => {
      if (name === "inspect_package") {
        window.packageTestRequests.push(args);
        if (window.packageTestRequests.length === 1) {
          startPackageInspection(pendingPackage);
          return new Promise((_, reject) => {
            window.finishPackageCancellation = () => reject("Проверка пакета отменена.");
          });
        }
        if (window.packageTestRequests.length === 2) throw "Завершается предыдущая проверка пакета. Повторите попытку.";
        return null;
      }
      if (name === "cancel_package") {
        window.packageTestCancels++;
        return true;
      }
      return core.invoke(name, args);
    } };
    window.restoreUpdateTest = () => { window.__TAURI__.core = core; };
    panel.querySelector("form").requestSubmit();
    return { exact, tentativeOnly, keptChoices, counterpart, duplicateNames: target.options[1].textContent.includes(counterpart) };
  })()`);
  assert.equal(decisions.exact && decisions.tentativeOnly && decisions.keptChoices && decisions.duplicateNames, true);
  await until("Cancel preparation did not become available", () => first.evaluate("!!window.finishPackageCancellation"));
  const requestId = await first.evaluate("window.packageTestRequests[0].requestId");
  assert(Number.isInteger(requestId) && requestId > 0, "Package inspection did not send a positive request ID");
  const emitProgress = (id, phase, received, total) => first.evaluate(
    `window.emitPackageProgress(window.packageTestRequests[0], ${id}, ${JSON.stringify(phase)}, ${received}, ${total})`);
  const readProgress = () => first.evaluate("window.readPackageProgress()");
  await emitProgress(requestId, "downloading", 25, 100);
  const known = await readProgress();
  assert.equal(known.barVisible, true);
  assert.equal(known.value, 25);
  assert.equal(known.max, 100);
  assert.match(known.detail, /25.*100/);
  await emitProgress(requestId + 1, "downloading", 80, 90);
  assert.deepEqual(await readProgress(), known, "A foreign request changed package progress");
  await emitProgress(requestId, "downloading", 50, null);
  const unknown = await readProgress();
  assert.equal(unknown.barVisible, true);
  assert.equal(unknown.value, null);
  assert.match(unknown.detail, /50/);
  assert.doesNotMatch(unknown.detail, /100/);
  await emitProgress(requestId, "downloading", 100, 100);
  await emitProgress(requestId, "checking", 100, 100);
  const checking = await readProgress();
  assert(!checking.barVisible || checking.value === null, "Checking retained a determinate download bar");
  assert.match(checking.detail, /провер/i);
  assert.doesNotMatch(checking.detail, /50|100/);
  assert.equal(await first.evaluate(`(() => {
    const cancel = byId("cancel-package");
    cancel.focus();
    cancel.click();
    return busy && document.activeElement === cancel && cancel.getAttribute("aria-disabled") === "true" &&
      byId("package-status").textContent === "Остановка подготовки пакета…";
  })()`), true);
  await first.evaluate("window.finishPackageCancellation()");
  await until("Cancellation did not unlock the original preparation", () => first.evaluate(`!busy &&
    byId("package-status").textContent === "Проверка пакета отменена." && byId("package-status").dataset.tone === "" &&
    byId("cancel-package").hidden && !byId("retry-package").disabled && document.activeElement === byId("retry-package")`));
  assert.equal(await first.evaluate("window.packageTestRequests.length"), 1);
  assert.equal(await first.evaluate("window.packageTestCancels"), 1);
  await emitProgress(requestId, "downloading", 95, 100);
  const cancelledProgress = await readProgress();
  assert.equal(cancelledProgress.barVisible, false);
  assert.equal(cancelledProgress.detail, "");
  await first.evaluate('byId("retry-package").click()');
  await until("A draining preparation did not leave retry available", () => first.evaluate(`!busy &&
    byId("package-status").dataset.tone === "warning" && !byId("retry-package").hidden &&
    document.activeElement === byId("retry-package")`));
  await first.evaluate('byId("retry-package").click()');
  await until("Repeated preparation did not send the original selection", () => first.evaluate(`!busy &&
    window.packageTestRequests.length === 3 && window.packageTestRequests.every(({ update }) =>
      update.instanceId === ${JSON.stringify(decisions.counterpart)} && update.index === 1 && update.packageKey === "fixture-two")`));
  const packageRequestIds = await first.evaluate("window.packageTestRequests.map(request => request.requestId)");
  assert(packageRequestIds.every(id => Number.isInteger(id) && id > 0), "A retry did not send a positive request ID");
  assert.equal(new Set(packageRequestIds).size, 3, "A retry reused a package request ID");
  const catalog = await first.evaluate(`(() => {
    window.restoreUpdateTest();
    selectTab(byId("updates-tab"), true);
    byId("update-list").children[1].click();
    const fallback = byId("update-actions").querySelector("button.primary")?.textContent;
    windowsSearchPartial = true;
    setSearchStatus("Частичные результаты", "warning");
    const canRetry = !byId("retry-update-search").hidden;
    windowsSearchPartial = false;
    setSearchStatus("Найдено обновлений: 2.", "ok");
    byId("update-list").children[0].click();
    return { fallback, canRetry };
  })()`);
  assert.deepEqual(catalog, { fallback: "Открыть в каталоге Microsoft", canRetry: true });
  const appearanceVariants = [["light", { theme: "light", transparency: 45 }], ["dark", { theme: "dark", transparency: 45 }],
    ["transparent10", { theme: "transparent", transparency: 10 }], ["transparent65", { theme: "transparent", transparency: 65 }]];
  // Display-only fixtures so every section shows its content in the loop below: a package with its plan, a verified copy and the install step,
  // a queue with one plan block, three saved copies. Nothing is saved or installed (the six driver commands throw); the finally block restores.
  await first.evaluate(`(async () => {
    const core = window.__TAURI__.core;
    const device = devices.find(item => item.isPresent && item.driverInfPath && item.driverVersion);
    const backup = (key, version, instanceId = device.instanceId) => ({ instanceId, directory: "backup-shot-" + key, publishedInf: device.driverInfPath,
      driverVersion: version, sha256: key.repeat(32).slice(0, 64), fileCount: 12, inbox: false, createdAt: "2026-02-01T00:00:00Z", sizeBytes: 3145728 });
    const forbidden = ["apply_driver_update", "restore_driver_backup", "rollback_driver_with_windows", "create_driver_backup",
      "delete_driver_backup", "backup_all_drivers"];
    window.shotFixtures = { core, driverQueue, backupLibrary, queuePlans: new Map(queuePlans) };
    window.__TAURI__.core = { ...core, invoke: async (name, args) => {
      if (forbidden.includes(name)) throw Error("Unexpected command in the screenshot fixtures: " + name);
      if (name === "list_driver_backups" && args.instanceId === device.instanceId) return [backup("a", device.driverVersion)];
      if (name === "verify_driver_backup") return { sha256: "a".repeat(64), restoreSupported: true, originalHashChecked: true,
        publishedInf: device.driverInfPath, driverVersion: device.driverVersion, fileCount: 12, inbox: false };
      return core.invoke(name, args);
    } };
    const wait = async () => { while (busy) await new Promise(resolve => setTimeout(resolve, 20)); };
    const press = text => [...planControls.output.querySelectorAll("button")].find(button => button.textContent === text).click();
    const driver = { infPath: "shot.inf", driverProvider: "Example Corp", driverVersion: "9.9.9.1", catalogName: "shot.cat", filesVerified: true,
      verifiedFiles: 12, fileCount: 12, issues: [],
      candidates: [{ instanceId: device.instanceId, name: device.name, matchedId: (device.hardwareIds ?? [])[0], matchKind: "hardware" }] };
    setPackageRetry(null);
    setStatus("package-status", "Проверка завершена", "ok");
    packageReport = { name: "shot.zip", sha256: "f".repeat(64), inspectionId: "shot-inspection", drivers: [driver] };
    packageResults.set([driver], "");
    renderInstallationPlan(planControls, { inspectionId: "shot-inspection", currentInf: device.driverInfPath, currentProvider: device.driverProvider,
      currentVersion: device.driverVersion, proposedInf: "shot.inf", proposedProvider: "Example Corp", proposedVersion: "9.9.9.1",
      blockers: ["backup_not_created"], rollbackState: "source_available", matchKind: "hardware", filesVerified: true,
      deviceName: device.name, instanceId: device.instanceId }, { inspectionId: "shot-inspection", infPath: "shot.inf", instanceId: device.instanceId }, true);
    press("Использовать последнюю копию");
    await wait();
    press("Проверить копию для отката");
    await wait();
    const item = (key, state) => ({ key, instanceId: device.instanceId, device: deviceName(device.name), title: "Драйвер", packageName: key + ".cab",
      packageIndex: 0, state });
    driverQueue = [item("shot-a", "installed"), item("shot-b", "pending"), item("shot-c", "review")];
    queuePlans.clear();
    queuePlans.set(driverQueue[1], { preview: { currentVersion: device.driverVersion, proposedVersion: "9.9.9.1", rollbackState: "source_available",
      blockers: ["backup_not_created"] }, hasBackup: false, backupReadFailed: false });
    renderQueue();
    setRecoveryView(false);
    backupLibrary = [backup("a", device.driverVersion), backup("b", "1.2.3.4"), backup("c", "7.8.9.0", "ROOT-SHOT-GONE")];
    updateActions();
    backupFilter.value = "";
    filterBackupLibrary();
  })()`, true);
  // Each section's key element in the details view (null: the section has no list/details split) and the controller of its split.
  const sectionViews = {
    updates: { results: "updateResults", key: "#update-actions .primary", prefix: "update", toolbar: "#update-filter" },
    devices: { results: "deviceResults", key: "#device-tools .button:not([hidden])", prefix: "device", toolbar: "#filter" },
    packages: { results: "packageResults", key: "#package-details", prefix: "package" },
    queue: {},
    backups: { results: "backupResults", key: "#backup-details", prefix: "backup" }
  };
  // Problems of the current screen in one view: "wide" (both sides), or below 900 px "list" or "details". A hidden element no longer
  // satisfies a bounds check: what the view must show has to be rendered and inside, what it hides must not be rendered.
  const viewProblems = (section, view) => {
    const { key, prefix, toolbar } = sectionViews[section];
    // `each`: every match must be rendered and inside (there may be none); `must`: at least one match, all rendered and inside.
    const each = ['[role="tabpanel"]:not([hidden]) .page-header button:not([hidden])', ".nav-item"];
    const must = [];
    const absent = [];
    if (prefix) {
      const [list, back] = [`#${prefix}-list`, `#${prefix}-back`];
      if (view !== "details") must.push(list);
      if (view !== "details" && toolbar) must.push(toolbar);
      if (view !== "list") must.push(key);
      if (view === "wide") absent.push(back);
      if (view === "list") absent.push(back, key);
      if (view === "details") {
        must.push(back);
        absent.push(list, ...(toolbar ? [toolbar] : []));
      }
    }
    return `(() => {
      ${visibleInsideSource}
      const outside = selector => [...document.querySelectorAll(selector)].filter(node => !visibleInside(node)).map(node => node.id || node.textContent.trim().slice(0, 30));
      return { reflow: document.documentElement.scrollWidth <= innerWidth,
        outside: ${JSON.stringify(each)}.flatMap(outside),
        missing: ${JSON.stringify(must)}.flatMap(selector => document.querySelector(selector) ? outside(selector) : [selector + " (missing)"]),
        shownButHidden: ${JSON.stringify(absent)}.filter(selector => rendered(document.querySelector(selector))) };
    })()`;
  };
  try {
    for (const [width, height] of [[1180, 756], [780, 560]]) {
      await first.command("Emulation.setDeviceMetricsOverride", { width, height, deviceScaleFactor: 1, mobile: false });
      for (const [variant, appearanceChoice] of appearanceVariants) {
        await first.evaluate(`setAppearance(${JSON.stringify(appearanceChoice)})`);
        for (const section of ["updates", "devices", "packages", "queue", "backups"]) {
          await first.evaluate(`selectTab(byId("${section}-tab"), true)`);
          const { results } = sectionViews[section];
          for (const view of width > 900 || !results ? ["wide"] : ["list", "details"]) {
            if (view === "details") await first.evaluate(`${results}.showDetails()`);
            assert.deepEqual(await first.evaluate(viewProblems(section, view)), { reflow: true, outside: [], missing: [], shownButHidden: [] },
              `${section} (${view} view) breaks at ${width} px in ${variant}`);
            if (variant === "light") await axAudit(first, `${section} (${view} view) at ${width} px`);
//DEBUGWIDE
            if (process.env.DRIVERUPDATER_UI_SCREENSHOTS === "1") {
              const { data } = await first.command("Page.captureScreenshot", { format: "png" });
              await writeFile(join(work, `${section}-${variant}-${width}${view === "details" ? "-details" : ""}.png`), data, "base64");
              if (section === "packages" && view !== "list") {
                // The long report, scrolled to its plan step and to its last step (the install action and the lines around it).
                for (const [name, index] of [["plan", 1], ["install", -1]]) {
                  await first.evaluate(`[...byId("package-details").querySelectorAll(".step")].at(${index}).scrollIntoView({ block: "start" })`);
                  const shot = await first.command("Page.captureScreenshot", { format: "png" });
                  await writeFile(join(work, `packages-${name}-${variant}-${width}.png`), shot.data, "base64");
                }
                await first.evaluate('byId("package-details").scrollTop = 0');
              }
            }
          }
          if (results) await first.evaluate(`${results}.showList(false)`);
        }
      }
    }
    // The window sizes a 1080p screen offers at 125, 150 and 200 % scaling (logical work areas, the window clamps to them) and the minimum at
    // 200 %. Windows scaling changes the logical size and the sharpness, not the CSS layout (measured with deviceScaleFactor 1 to 2).
    // shortcut: scaling is checked as the work-area viewports and deviceScaleFactor, not with Windows display scaling; set 150 % once by hand before a release if the window code changes.
    await first.evaluate('setAppearance({ theme: "light", transparency: 45 })');
    for (const [width, height, scale] of [[1180, 756, 1.25], [1280, 672, 1.5], [960, 492, 2], [780, 560, 2]]) {
      await first.command("Emulation.setDeviceMetricsOverride", { width, height, deviceScaleFactor: scale, mobile: false });
      await first.evaluate('selectTab(byId("updates-tab"), true)');
      if (width <= 900) await first.evaluate("updateResults.showDetails()");
      const { h, ...scaled } = await first.evaluate(`(() => {
        ${visibleInsideSource}
        return { reflow: document.documentElement.scrollWidth <= innerWidth,
          outside: [...document.querySelectorAll('[role="tabpanel"]:not([hidden]) .page-header button:not([hidden]), .nav-item, #update-actions .primary')]
            .filter(node => !visibleInside(node)).map(node => node.id || node.textContent.trim()),
          primary: rendered(document.querySelector("#update-actions .primary")), details: byId("update-details").clientHeight >= 120, h: byId("update-details").clientHeight };
      })()`);
      if (process.env.DRIVERUPDATER_UI_SCREENSHOTS === "1") {
        const { data } = await first.command("Page.captureScreenshot", { format: "png" });
        await writeFile(join(work, `scaled-${width}x${height}@${scale}.png`), data, "base64");
      }
      assert.deepEqual(scaled, { reflow: true, outside: [], primary: true, details: true }, `Scaled window ${width}x${height} at ${scale}: the details are ${h} px high`);
      if (width <= 900) await first.evaluate("updateResults.showList(false)");
    }
    await defaultViewport(first);
    await testStateShots(first);
  } finally {
    await first.evaluate(`(() => {
      const saved = window.shotFixtures;
      window.__TAURI__.core = saved.core;
      driverQueue = saved.driverQueue;
      queuePlans.clear();
      for (const [item, plan] of saved.queuePlans) queuePlans.set(item, plan);
      backupLibrary = saved.backupLibrary;
      clearPackagePreview();
      filterBackupLibrary();
      renderQueue();
      updateActions();
      selectTab(byId("updates-tab"), true);
      delete window.shotFixtures;
    })()`);
  }
  await first.evaluate('setAppearance({ theme: "light", transparency: 45 })');
  await first.command("Emulation.setDeviceMetricsOverride", { width: 520, height: 384, deviceScaleFactor: 1, mobile: false });
  await first.command("Emulation.setEmulatedMedia", { features: [{ name: "forced-colors", value: "active" }] });
  const narrow = await first.evaluate(`(() => {
    // Below 900 px the action lives in the details view.
    updateResults.showDetails();
    const activeTab = byId("updates-tab");
    const action = byId("update-actions").querySelector("button.primary");
    return {
      reflow: document.documentElement.scrollWidth <= innerWidth,
      contrast: matchMedia("(forced-colors: active)").matches &&
        getComputedStyle(activeTab).borderTopColor !== "rgba(0, 0, 0, 0)",
      hasAction: !!action?.getClientRects().length,
      segmented: getComputedStyle(byId("show-backup-library")).borderTopColor !== "rgba(0, 0, 0, 0)"
    };
  })()`);
  assert.deepEqual(narrow, { reflow: true, contrast: true, hasAction: true, segmented: true });
  await first.evaluate("updateResults.showList(false)");
  const forcedPopover = await first.evaluate(`(() => {
    const popover = byId("appearance");
    popover.showPopover();
    try {
      const bounds = popover.getBoundingClientRect();
      const thumb = popover.querySelector(".theme-option:has(:checked) .theme-thumb");
      const style = getComputedStyle(thumb);
      return { fits: bounds.left >= 8 && bounds.right <= document.documentElement.clientWidth - 8,
        thumbOutline: style.outlineStyle, thumbBorder: parseFloat(style.borderTopWidth) >= 2,
        popoverBorder: parseFloat(getComputedStyle(popover).borderTopWidth) >= 1 };
    } finally {
      popover.hidePopover();
    }
  })()`);
  assert.deepEqual(forcedPopover, { fits: true, thumbOutline: "solid", thumbBorder: true, popoverBorder: true });
  // Forced colours in both palettes (the browser picks Windows' dark or light contrast colours from prefers-color-scheme) at the minimum
  // size, in the list view and in the details view: buttons keep a visible border, selection and focus use Highlight, disabled buttons
  // GrayText at full opacity, and «Назад» is there in the details view.
  // shortcut: Windows contrast themes are emulated (CDP forced-colors with light and dark palettes), not a real Windows theme; look at one by eye before a release that changes colours.
  await first.command("Emulation.setDeviceMetricsOverride", { width: 780, height: 560, deviceScaleFactor: 1, mobile: false });
  for (const scheme of ["dark", "light"]) {
    await first.command("Emulation.setEmulatedMedia", { features: [{ name: "forced-colors", value: "active" }, { name: "prefers-color-scheme", value: scheme }] });
    await first.evaluate('selectTab(byId("updates-tab"), true)');
    for (const view of ["list", "details"]) {
      await first.evaluate(view === "details" ? "updateResults.showDetails()" : "updateResults.showList(false)");
      // Keyboard modality, so that a script focus shows the focus ring.
      await first.command("Input.dispatchKeyEvent", { type: "keyDown", key: "Shift", code: "ShiftLeft", windowsVirtualKeyCode: 16 });
      await first.command("Input.dispatchKeyEvent", { type: "keyUp", key: "Shift", code: "ShiftLeft", windowsVirtualKeyCode: 16 });
      const forced = await first.evaluate(`(() => {
        const system = (name, property = "color") => {
          const probe = document.createElement("span");
          probe.style[property] = name;
          document.body.append(probe);
          const value = getComputedStyle(probe)[property];
          probe.remove();
          return value;
        };
        const row = byId("update-list").querySelector('.row[aria-selected="true"]');
        const disabled = document.createElement("button");
        disabled.className = "button";
        disabled.disabled = true;
        disabled.textContent = "Недоступно";
        byId("updates").append(disabled);
        const disabledStyle = getComputedStyle(disabled);
        const disabledOut = [disabledStyle.color === system("GrayText"), disabledStyle.opacity === "1"];
        disabled.remove();
        const buttons = [...byId("updates").querySelectorAll(".button")].filter(button => button.getClientRects().length && !button.disabled);
        let focusRing = null;
        if (row && row.getClientRects().length) {
          row.focus();
          const style = getComputedStyle(row);
          focusRing = [row.matches(":focus-visible"), style.outlineStyle, style.outlineColor === system("Highlight")];
          row.blur();
        }
        const rowOut = row && row.getClientRects().length ? [getComputedStyle(row).borderTopColor === system("Highlight"),
          getComputedStyle(row, "::before").backgroundColor === system("Highlight")] : null;
        return {
          forced: matchMedia("(forced-colors: active)").matches,
          bordered: buttons.filter(button => { const style = getComputedStyle(button);
            return style.borderTopStyle !== "solid" || style.borderTopColor === "rgba(0, 0, 0, 0)"; }).map(button => button.id || button.textContent),
          selection: rowOut, focusRing, disabled: disabledOut, back: !!byId("update-back").getClientRects().length };
      })()`);
      assert.deepEqual(forced, { forced: true, bordered: [], selection: view === "list" ? [true, true] : null,
        focusRing: view === "list" ? [true, "solid", true] : null, disabled: [true, true], back: view === "details" },
        `Forced colours (${scheme}, ${view} view): ${JSON.stringify(forced)}`);
      if (process.env.DRIVERUPDATER_UI_SCREENSHOTS === "1") {
        const { data } = await first.command("Page.captureScreenshot", { format: "png" });
        await writeFile(join(work, `forced-${scheme}-780-${view}.png`), data, "base64");
      }
    }
  }
  await first.evaluate("updateResults.showList(false)");
  await first.command("Emulation.setEmulatedMedia", { features: [] });
  await defaultViewport(first);
  if (process.env.DRIVERUPDATER_UI_SCREENSHOTS === "1") console.log(work);
  await first.evaluate(`setTimeout(async () => {
    const core = window.__TAURI__.core;
    const previousQueue = driverQueue;
    const previousCandidates = windowsCandidates;
    const list = byId("queue-list");
    try {
      driverQueue = ["A", "B"].map(key => ({
        key, instanceId: key, device: "Test " + key, title: "Test driver", packageName: "test.cab",
        packageIndex: 0, state: "pending"
      }));
      windowsCandidates = driverQueue.map(item => ({
        key: item.key, packages: [{ name: item.packageName }],
        matches: [{ instanceId: item.instanceId, kind: "HardwareId" }]
      }));
      let firstInspection;
      let staysConnected = true;
      let rendersIncrementally = true;
      let cancelSecond = true;
      let cancelRequests = 0;
      let clearedPreviousDetails = false;
      let queueProgress;
      let activePlan;
      let nextPlan = 0;
      const planCalls = [];
      const requestIds = [];
      const requestOrder = [];
      selectTab(byId("queue-tab"), true);
      renderQueue();
      const rows = [...list.children];
      const buttons = rows.map(row => [...row.querySelectorAll("button")]);
      const keepsRows = () => rows.length === 2 && list.children.length === rows.length &&
        rows.every((row, position) => {
          const currentButtons = row.querySelectorAll("button");
          return list.children[position] === row && row.querySelector("strong")?.textContent === driverQueue[position]?.device &&
            currentButtons.length === buttons[position].length &&
            buttons[position].every((button, index) => currentButtons[index] === button);
        });
      const completed = () => list.firstElementChild.querySelectorAll("dl").length;
      window.__TAURI__.core = { ...core, Channel: window.PackageTestChannel, invoke: async (name, args) => {
        if (name === "begin_queue_plan") {
          if (activePlan) throw Error("A queue plan is already active");
          activePlan = "test-plan-" + ++nextPlan;
          planCalls.push([name, activePlan]);
          return activePlan;
        }
        if (name === "inspect_package") {
          if (!activePlan) throw Error("Package inspection started without a queue plan");
          requestIds.push(args.requestId);
          requestOrder.push(args.update.key);
          staysConnected &&= keepsRows();
          if (args.update.key === "A") {
            if (!cancelSecond) clearedPreviousDetails = !list.querySelector("dl, .plan-blockers");
            firstInspection = args;
            window.emitPackageProgress(args, args.requestId, "downloading", 25, 100);
          } else {
            rendersIncrementally &&= completed() === 1;
            if (cancelSecond) {
              window.emitPackageProgress(args, args.requestId, "downloading", 40, 100);
              const current = window.readPackageProgress();
              window.emitPackageProgress(firstInspection, firstInspection.requestId, "downloading", 75, 100);
              const afterStale = window.readPackageProgress();
              queueProgress = {
                current, afterStale,
                inQueue: byId("queue").contains(byId("package-download-progress"))
              };
              const cancel = byId("queue-cancel-plan");
              cancel.focus();
              cancel.click();
              throw "Проверка пакета отменена.";
            }
          }
          return { inspectionId: String(args.requestId), sha256: "fixture", drivers: [{ filesVerified: true, infPath: "test.inf", candidates: [
            { instanceId: args.update.instanceId, matchKind: "hardware" }
          ] }] };
        }
        if (name === "preview_queue_installation") {
          planCalls.push([name, args.planId, args.instanceId]);
          if (args.planId !== activePlan || args.inspectionId !== String(requestIds.at(-1)) ||
              args.infPath !== "test.inf" || Object.hasOwn(args, "packageSha256")) {
            throw Error("The queue preview did not use the active plan and inspection IDs");
          }
          return { inspectionId: args.inspectionId, packageSha256: "fixture",
            currentInf: "oem1.inf", currentVersion: "1.0", proposedVersion: cancelSecond ? "2.0" : "3.0", rollbackState: "source_available",
            blockers: cancelSecond ? ["fixture first check"] : [] };
        }
        if (name === "list_driver_backups") {
          planCalls.push([name, args.instanceId]);
          return [{ instanceId: "a", publishedInf: "OEM1.INF", driverVersion: "1.0", sha256: "fixture" }];
        }
        if (name === "end_queue_plan") {
          planCalls.push([name, args.planId]);
          if (args.planId !== activePlan) throw Error("Invalid closing queue plan ID");
          activePlan = null;
          return;
        }
        if (name === "cancel_package") {
          cancelRequests++;
          return true;
        }
        if (name === "preview_installation" || name === "apply_driver_update") {
          throw Error("Unexpected queue plan command: " + name);
        }
        return core.invoke(name, args);
      } };
      await buildQueuePlan();
      staysConnected &&= keepsRows();
      const partial = queuePlans.size === 1 && completed() === 1 &&
        list.firstElementChild.textContent.includes("1.0 → 2.0") &&
        list.firstElementChild.querySelector(".plan-blockers")?.textContent === "fixture first check" &&
        !list.lastElementChild.querySelector("dl, .plan-blockers");
      const cancelled = !busy && byId("queue-cancel-plan").hidden && document.activeElement === byId("queue-plan") &&
        byId("queue-status").textContent === "Проверка очереди отменена. Готовые строки плана сохранены.";
      const afterCancellation = window.readPackageProgress();
      cancelSecond = false;
      await buildQueuePlan();
      const complete = queuePlans.size === 2 && !list.querySelector(".plan-blockers") && rows.every(row =>
        row.querySelectorAll("dl").length === 1 && row.textContent.includes("1.0 → 3.0")) &&
        buttons.flat().every(button => !button.disabled);
      const backupsMatched = rows[0].textContent.includes("Есть сохранённая копия для проверки") &&
        !rows[1].textContent.includes("Есть сохранённая копия для проверки");
      windowsCandidates = [];
      await buildQueuePlan();
      window.queuePlanTest = {
        cancelled, partial, clearedPreviousDetails, rendersIncrementally, staysConnected: staysConnected && keepsRows(), complete, backupsMatched,
        unavailable: queuePlans.size === 2 && !list.querySelector("dl") && [...queuePlans.values()].every(row => !row.preview),
        queueProgress, requestIds, requestOrder, cancelRequests, afterCancellation, planCalls
      };
    } catch (error) {
      window.queuePlanTest = { error: String(error) };
    } finally {
      window.__TAURI__.core = core;
      queuePlans.clear();
      driverQueue = previousQueue;
      windowsCandidates = previousCandidates;
      renderQueue();
    }
  }, 0)`);
  const { queueProgress, requestIds, requestOrder, cancelRequests, afterCancellation, planCalls, ...plan } = await until("Queue plan checks did not complete",
    () => first.evaluate("window.queuePlanTest"));
  assert.deepEqual(plan, {
    cancelled: true, partial: true, clearedPreviousDetails: true, rendersIncrementally: true, staysConnected: true,
    complete: true, backupsMatched: true, unavailable: true
  });
  assert.deepEqual(planCalls, [
    ["begin_queue_plan", "test-plan-1"], ["preview_queue_installation", "test-plan-1", "A"],
    ["list_driver_backups", null], ["end_queue_plan", "test-plan-1"],
    ["begin_queue_plan", "test-plan-2"], ["preview_queue_installation", "test-plan-2", "A"],
    ["list_driver_backups", null], ["preview_queue_installation", "test-plan-2", "B"], ["end_queue_plan", "test-plan-2"]
  ]);
  assert.deepEqual(requestOrder, ["A", "B", "A", "B"]);
  assert.equal(cancelRequests, 1);
  assert(requestIds.every(id => Number.isInteger(id) && id > 0), "A queue row did not send a positive request ID");
  assert.equal(new Set([...packageRequestIds, ...requestIds]).size, 7, "An inspection reused a request ID");
  assert.equal(queueProgress.inQueue, true);
  assert.equal(queueProgress.current.barVisible, true);
  assert.equal(queueProgress.current.value, 40);
  assert.equal(queueProgress.current.max, 100);
  assert.match(queueProgress.current.detail, /40.*100/);
  assert.deepEqual(queueProgress.afterStale, queueProgress.current, "A previous row changed the current queue progress");
  assert.equal(afterCancellation.barVisible, false);
  assert.equal(afterCancellation.detail, "");
  const finishedProgress = await readProgress();
  assert.equal(finishedProgress.barVisible, false);
  assert.equal(finishedProgress.detail, "");
  await testCachedUpdates(first);
  await testCatalogSearch(first);
  await testBackupAll(first);
  await testShell(first);
  await testAppearance(first);
  await testBackupLibraryDelete(first);
  await testQueueIntakeAndPackageSelection(first);
  await testUpdatesWorkspace(first);
  await testSections(first);
  await testCompactDetails(first);
  await first.command("Emulation.setDeviceMetricsOverride", { width: 390, height: 720, deviceScaleFactor: 1, mobile: false });
  try {
    await first.evaluate(`(() => {
      const core = window.__TAURI__.core;
      const previousQueue = driverQueue;
      const previousCandidates = windowsCandidates;
      const previousPartial = windowsSearchPartial;
      const device = devices.find(item => item.isPresent);
      driverQueue = [0, 1].map(index => ({
        key: "blocker-" + index, instanceId: device.instanceId, device: device.name + " " + index, title: "Test driver",
        packageName: "original.cab", packageIndex: 0, state: "pending"
      }));
      const candidates = driverQueue.map(item => ({ key: item.key, title: item.title,
        packages: [{ name: item.packageName }],
        matches: [{ instanceId: item.instanceId, kind: "HardwareId" }]
      }));
      windowsCandidates = [{ ...candidates[0], packages: [{ name: "replacement.cab" }] }, candidates[1]];
      window.blockerCalls = [];
      let rejectSearch;
      window.__TAURI__.core = { ...core, invoke: async name => {
        window.blockerCalls.push(name);
        if (name === "scan_inventory") return inventory;
        if (name === "search_updates") return window.cancelBlockerSearch
          ? new Promise((_, reject) => { rejectSearch = reject; })
          : { candidates, isPartial: false };
        if (name === "cancel_search") {
          rejectSearch(Error("Fixture search cancelled"));
          return true;
        }
        if (name === "list_update_rules") return [...updateRules.values()];
        throw Error("Unexpected queue command: " + name);
      } };
      window.finishBlockerTest = () => {
        window.__TAURI__.core = core;
        driverQueue = previousQueue;
        windowsCandidates = previousCandidates;
        windowsSearchPartial = previousPartial;
        displayUpdateResults();
        renderQueue();
      };
      selectTab(byId("queue-tab"), true);
      renderQueue();
      byId("queue-next").focus();
    })()`);
    assert.deepEqual(await first.evaluate(`({
      current: byId("queue-list").firstElementChild.getAttribute("aria-current"),
      device: byId("queue-next-device").textContent === driverQueue[0].device,
      reason: byId("queue-next-reason").textContent,
      action: byId("queue-next").textContent,
      reflow: document.documentElement.scrollWidth <= innerWidth
    })`), { current: "step", device: true, reason: "Выбранный файл пакета недоступен.", action: "К строке очереди", reflow: true });
    const enter = { key: "Enter", code: "Enter", windowsVirtualKeyCode: 13, nativeVirtualKeyCode: 13 };
    await first.command("Input.dispatchKeyEvent", { type: "keyDown", ...enter, text: "\r", unmodifiedText: "\r" });
    await first.command("Input.dispatchKeyEvent", { type: "keyUp", ...enter });
    assert.deepEqual(await first.evaluate(`({
      focused: byId("queue-list").firstElementChild.contains(document.activeElement) && document.activeElement.textContent === "Убрать",
      states: driverQueue.map(item => item.state), calls: window.blockerCalls
    })`), { focused: true, states: ["pending", "pending"], calls: [] });

    const omitFirstCandidate = `windowsCandidates = windowsCandidates.slice(1);
      windowsSearchPartial = true; renderQueue(); byId("queue-next").focus();`;
    const queueContext = `({
      queue: driverQueue, stored: localStorage.getItem(queueStorage), queueVisible: !byId("queue").hidden,
      rows: [...byId("queue-list").children].map(row => row.querySelector("strong").textContent),
      current: byId("queue-list").firstElementChild.getAttribute("aria-current"),
      next: byId("queue-next-device").textContent
    })`;
    const beforeRetry = await first.evaluate(`${omitFirstCandidate} ${queueContext}`);
    assert.deepEqual(await first.evaluate(`({
      action: byId("queue-next").textContent, reason: byId("queue-next-reason").textContent
    })`), { action: "Повторить поиск", reason: "Пакет не найден в частичных результатах." });
    await first.command("Input.dispatchKeyEvent", { type: "keyDown", ...enter, text: "\r", unmodifiedText: "\r" });
    await first.command("Input.dispatchKeyEvent", { type: "keyUp", ...enter });
    await until("Queue retry did not complete", () => first.evaluate('!busy && window.blockerCalls.includes("search_updates")'));
    assert.deepEqual(await first.evaluate("window.blockerCalls"), ["scan_inventory", "search_updates", "list_update_rules"]);
    assert.deepEqual(await first.evaluate(queueContext), beforeRetry);
    assert.deepEqual(await first.evaluate(`({
      action: byId("queue-next").textContent, focus: document.activeElement.id
    })`), { action: "Подготовить следующий", focus: "queue-next" });

    await first.evaluate(`${omitFirstCandidate}
      window.blockerCalls.length = 0; window.cancelBlockerSearch = true; byId("queue-next").click();`);
    await until("Queue retry did not start", () => first.evaluate("searchPending"));
    await first.evaluate('window.__TAURI__.event.emit("update-search-started")', true);
    await until("Queue retry could not be cancelled", () => first.evaluate('!byId("queue-cancel-search").hidden'));
    await first.evaluate('byId("queue-cancel-search").focus(); byId("queue-cancel-search").click()');
    await until("Queue retry cancellation did not complete", () => first.evaluate("!busy"));
    assert.deepEqual(await first.evaluate("window.blockerCalls"), ["scan_inventory", "search_updates", "cancel_search"]);
    assert.deepEqual(await first.evaluate(queueContext), beforeRetry);
    assert.deepEqual(await first.evaluate(`({
      action: byId("queue-next").textContent, focus: document.activeElement.id,
      status: byId("queue-status").textContent, cancelHidden: byId("queue-cancel-search").hidden
    })`), { action: "Проверить Windows Update", focus: "queue-next", status: "Поиск отменён.", cancelHidden: true });
  } finally {
    await first.evaluate("window.finishBlockerTest?.()");
    await defaultViewport(first);
  }
  const packageDetails = await first.evaluate(`(() => {
    const device = devices.find(item => item.isPresent && item.driverInfPath && item.driverVersion);
    const core = window.__TAURI__.core;
    const url = "https://example.test/fixture.cab";
    const backup = { sha256: "backup-sha", restoreSupported: true, originalHashChecked: true,
      driverVersion: device.driverVersion, publishedInf: device.driverInfPath, fileCount: 1 };
    const requests = [];
    let localRequests = 0;
    const forbiddenCalls = [];
    window.fixturePackageButton = text => [...byId("package-details").querySelectorAll("button")]
      .find(button => button.textContent === text);
    window.__TAURI__.core = { ...core, Channel: window.PackageTestChannel, invoke: async (name, args) => {
      if (name === "inspect_package") {
        if (args.url == null && args.update == null) {
          localRequests++;
          return { name: localRequests === 1 ? "incomplete.zip" : "replacement.inf", sha256: "local-sha",
            inspectionId: "local-" + localRequests, drivers: [{ infPath: "local.inf", filesVerified: false,
              issues: [{ code: "missingfile", item: "local.sys" }], candidates: [] }] };
        }
        requests.push(args.url);
        return { name: "fixture.cab", sha256: "package-sha", inspectionId: "inspection-" + requests.length,
          drivers: [{ infPath: "fixture.inf", filesVerified: false, issues: [{ code: "missingfile", item: "fixture.sys" }],
            candidates: [{ instanceId: device.instanceId, name: device.name, matchKind: "hardware" }] }] };
      }
      if (["preview_installation", "create_driver_backup"].includes(name) &&
          (args.inspectionId !== "inspection-" + requests.length || Object.hasOwn(args, "packageSha256"))) {
        throw Error("Package action did not receive its inspection ID");
      }
      if (name === "preview_installation") return { inspectionId: args.inspectionId, packageSha256: "package-sha",
        currentInf: device.driverInfPath, currentVersion: device.driverVersion, rollbackState: "source_available",
        blockers: ["backup_not_created", "package_unverified"] };
      if (name === "create_driver_backup") {
        if (window.fixturePackageStale) throw "Результат проверки пакета изменился. Проверьте пакет повторно.";
        return { ...backup, directory: "fixture-backup" };
      }
      if (name === "verify_driver_backup") return backup;
      if (["apply_driver_update", "search_updates"].includes(name)) {
        forbiddenCalls.push(name);
        throw Error("Unexpected command for an incomplete package: " + name);
      }
      return core.invoke(name, args);
    } };
    window.finishPackageDetailsTest = () => {
      const state = { requests, localRequests, forbiddenCalls };
      window.__TAURI__.core = core;
      clearPackagePreview();
      return state;
    };
    selectTab(byId("packages-tab"), true);
    void inspectPackage(url);
    return url;
  })()`);
  const packageButton = text => `window.fixturePackageButton(${JSON.stringify(text)})`;
  const clickPackageButton = text => first.evaluate(`${packageButton(text)}.click()`);
  await until("Incomplete package inspection did not render", () => first.evaluate(`!busy && !!${packageButton("Показать план")}`));
  assert.match(await first.evaluate('byId("package-details").textContent'), /fixture\.sys.*Установка недоступна/s);
  await clickPackageButton("Показать план");
  await until("Incomplete package plan did not render", () => first.evaluate(`!busy && !!${packageButton("К истории и резервным копиям")}`));
  await clickPackageButton("К истории и резервным копиям");
  assert.match(await first.evaluate('byId("device-details").textContent'), /Показать сохранённые копии.*Показать историю изменений/s);
  await first.evaluate('selectTab(byId("packages-tab"), true)');
  await clickPackageButton("Создать резервную копию");
  await until("The backup for an incomplete package was not shown", () => first.evaluate(`!busy && !!${packageButton("Проверить копию для отката")}`));
  await clickPackageButton("Проверить копию для отката");
  await until("Backup verification did not finish", () => first.evaluate('!busy && byId("package-details").textContent.includes("Контрольные суммы совпали")'));
  assert.equal(await first.evaluate(`Boolean(${packageButton("Установить обновление")})`), false);
  await first.evaluate("window.fixturePackageStale = true");
  await clickPackageButton("Создать резервную копию");
  await until("A stale backup action retained the plan", () => first.evaluate(`!busy && !packageReport &&
    !${packageButton("Создать резервную копию")} && !byId("retry-package").hidden`));
  assert.match(await first.evaluate('byId("package-status").textContent'), /Результат проверки пакета изменился/);
  await first.evaluate('byId("retry-package").click()');
  await until("Retry did not display a fresh inspection", () => first.evaluate('!busy && packageReport?.inspectionId === "inspection-2"'));
  assert.equal(await first.evaluate(`(() => {
    const flow = byId("offline-package-flow");
    flow.querySelector("summary").click();
    return flow.open && Boolean(flow.querySelector("ol").getClientRects().length);
  })()`), true);
  for (const [index, name] of ["incomplete.zip", "replacement.inf"].entries()) {
    await first.evaluate('byId("open-package").click()');
    await until(`Local file ${name} did not replace the previous report`, () => first.evaluate(`!busy &&
      packageReport?.inspectionId === "local-${index + 1}" && byId("package-details").textContent.includes(${JSON.stringify(name)})`));
    assert.match(await first.evaluate('byId("package-details").textContent'), /local\.sys.*Установка недоступна/s);
    assert.equal(await first.evaluate(`Boolean(${packageButton("Установить обновление")})`), false);
  }
  assert.doesNotMatch(await first.evaluate('byId("package-details").textContent'), /incomplete\.zip/);
  assert.deepEqual(await first.evaluate("window.finishPackageDetailsTest()"), {
    requests: [packageDetails, packageDetails], localRequests: 2, forbiddenCalls: []
  });
  await first.evaluate(`(() => {
    const core = window.__TAURI__.core;
    const staged = [];
    const calls = [];
    let opened = false;
    let rejectRemoval = true;
    window.__TAURI__.core = { ...core, Channel: window.PackageTestChannel, invoke: async (name, args) => {
      calls.push(name);
      if (name === "inspect_package") {
        if (opened && args.offlineIndex !== 1) throw Error("Wrong member selected");
        const infPath = opened ? "second.inf" : staged.length ? "second.inf" : "first.inf";
        return { name: infPath, sha256: "fixture", inspectionId: infPath, drivers: [
          { infPath, filesVerified: true, issues: [], candidates: [] }
        ] };
      }
      if (name === "stage_offline_driver") {
        if (args.inspectionId !== args.infPath) throw Error("Wrong inspection ID");
        staged.push(args.infPath); return [...staged];
      }
      if (name === "remove_offline_driver") {
        if (args.index !== 1 || staged[args.index] !== "second.inf") throw Error("Wrong package removed");
        if (rejectRemoval) {
          rejectRemoval = false;
          throw Error("Fixture removal failed");
        }
        staged.splice(args.index, 1);
        return [...staged];
      }
      if (name === "export_offline_set") return staged.length === 2;
      if (name === "open_offline_set") { opened = true; return [...staged]; }
      throw Error("Unexpected offline IPC " + name);
    } };
    window.finishOfflineFixture = () => { window.__TAURI__.core = core; clearPackagePreview(); return calls; };
    byId("offline-set").open = true;
  })()`);
  for (const [index, name] of ["first.inf", "second.inf"].entries()) {
    await first.evaluate('byId("open-package").click()');
    await until("Verified offline driver missing", () => first.evaluate(`!busy &&
      packageReport?.inspectionId === ${JSON.stringify(name)} && Boolean(byId("stage-offline-driver"))`));
    await first.evaluate('byId("stage-offline-driver").click()');
    await until("Offline driver was not staged", () => first.evaluate(`!busy &&
      byId("offline-set-list").children.length === ${index + 1}`));
  }
  await first.evaluate('byId("export-offline-set").click()');
  await until("Export did not finish", () => first.evaluate('!busy'));
  await first.evaluate('byId("open-offline-set").click()');
  await until("Offline set could not be opened", () => first.evaluate('!busy && byId("offline-set-package").options.length === 3'));
  await first.evaluate(`byId("offline-set-package").value = "1";
    byId("offline-set-package").dispatchEvent(new Event("change"));
    byId("inspect-offline-package").click();`);
  await until("Selected offline member did not finish inspection", () => first.evaluate(
    '!busy && packageSource?.offlineIndex === 1 && packageReport?.inspectionId === "second.inf"'));
  const removeOfflineWithEnter = async () => {
    const key = { key: "Enter", code: "Enter", windowsVirtualKeyCode: 13, nativeVirtualKeyCode: 13 };
    await first.command("Input.dispatchKeyEvent", { type: "keyDown", ...key, text: "\r", unmodifiedText: "\r" });
    await first.command("Input.dispatchKeyEvent", { type: "keyUp", ...key });
  };
  await first.evaluate('byId("offline-set-list").lastElementChild.querySelector("button").focus()');
  await removeOfflineWithEnter();
  await until("Failed removal did not report an error", () => first.evaluate(`!busy &&
    byId("offline-set-status").textContent.includes("Fixture removal failed")`));
  assert.equal(await first.evaluate(`byId("offline-set-list").children.length === 2 &&
    byId("offline-set-list").lastElementChild.contains(document.activeElement) &&
    !byId("export-offline-set").disabled`), true);
  await removeOfflineWithEnter();
  await until("Offline driver was not removed", () => first.evaluate(`!busy &&
    byId("offline-set-list").children.length === 1`));
  assert.equal(await first.evaluate(`byId("offline-set-list").firstElementChild.querySelector("span").textContent === "first.inf" &&
    byId("offline-set-list").firstElementChild.contains(document.activeElement) &&
    byId("export-offline-set").disabled && !byId("offline-set-hint").hidden &&
    byId("offline-set-package").value === "1" && byId("offline-set-package").options.length === 3 &&
    packageReport?.inspectionId === "second.inf"`), true);
  await first.evaluate('byId("stage-offline-driver").click()');
  await until("Removed offline driver could not be staged again", () => first.evaluate(`!busy &&
    byId("offline-set-list").lastElementChild.querySelector("span").textContent === "second.inf" &&
    !byId("export-offline-set").disabled`));
  await first.evaluate('byId("export-offline-set").click()');
  await until("Refilled offline set did not export", () => first.evaluate(`!busy &&
    byId("offline-set-status").textContent.includes("Набор сохранён")`));
  assert.deepEqual(await first.evaluate("window.finishOfflineFixture()"), [
    "inspect_package", "stage_offline_driver", "inspect_package", "stage_offline_driver",
    "export_offline_set", "open_offline_set", "inspect_package", "remove_offline_driver",
    "remove_offline_driver", "stage_offline_driver", "export_offline_set"
  ]);

  await first.evaluate(`(() => {
    const device = devices.find(item => item.isPresent && item.driverInfPath && item.driverVersion);
    const recoveryInventory = inventory;
    const backup = {
      instanceId: device.instanceId, directory: "fixture-backup", sha256: "fixture-sha",
      driverVersion: "1.0.0.1", publishedInf: "fixture.inf", fileCount: 2, createdAt: new Date().toISOString()
    };
    const historyId = "a".repeat(32);
    const historyEntry = { action: "update", outcome: "applied", historyId,
      previousVersion: "1.0", selectedVersion: "2.0", time: backup.createdAt };
    const laterHistoryEntry = { ...historyEntry, historyId: "b".repeat(32), selectedVersion: "3.0" };
    const unmatchedHistoryEntry = { action: "restore", outcome: "restart_required", historyId: "c".repeat(32),
      previousVersion: "9.1", selectedVersion: "8.0", time: backup.createdAt };
    const core = window.__TAURI__.core;
    const disallowed = ["verify_driver_backup", "restore_driver_backup", "rollback_driver_with_windows",
      "apply_driver_update", "preview_installation", "create_driver_backup", "search_updates", "open_catalog",
      "search_catalog", "catalog_download_url"];
    window.recoveryScans = 0;
    window.unavailableRecoveryActions = [];
    window.__TAURI__.core = { ...core, invoke: async (name, args) => {
      if (name === "scan_inventory" && window.recoveryDeviceState) {
        window.recoveryScans++;
        const otherDevices = recoveryInventory.devices.filter(item => item.instanceId !== device.instanceId);
        const target = window.recoveryDeviceState === "missing" ? [] :
          [{ ...device, isPresent: window.recoveryDeviceState === "connected" }];
        return { ...recoveryInventory, devices: [...otherDevices, ...target] };
      }
      if (["missing", "disconnected"].includes(window.recoveryDeviceState) && disallowed.includes(name)) {
        window.unavailableRecoveryActions.push(name);
        throw Error("Unavailable-device history must only read stored records");
      }
      if (name === "apply_driver_update") {
        if (args.selection.instanceId !== device.instanceId) throw Error("Installation targeted the wrong device");
        if (args.selection.restorePoint !== true) throw Error("The checked restore point box was not sent");
        if (window.recoveryNoPoint) return { outcome: "failed", historySaved: true, historyId };
        return { outcome: "applied", historySaved: true, historyId, restorePoint: { outcome: "created", sequence: 7 } };
      }
      if (name === "list_driver_changes" && args.instanceId === device.instanceId) {
        if (window.reconcileRecentHistory) window.recentHistoryReconciled = true;
        return [laterHistoryEntry, historyEntry];
      }
      if (name === "list_recent_driver_changes") {
        window.recentHistoryRequests.push(args);
        if (window.recentHistoryReadError) throw Error("Fixture journal read failed");
        const entry = { ...historyEntry, instanceId: device.instanceId };
        if (window.recentHistoryReconciled) return [{ ...laterHistoryEntry, instanceId: device.instanceId }, entry,
          { ...unmatchedHistoryEntry, outcome: "failed" }];
        return [entry, unmatchedHistoryEntry];
      }
      if (name === "list_driver_backups" && args.instanceId === null) return [];
      if (name === "list_driver_backups" && args.instanceId === device.instanceId) return [backup];
      if (name === "verify_driver_backup") return { ...backup, originalHashChecked: true, restoreSupported: window.acceptTestBackup };
      if (name === "restore_driver_backup" || name === "rollback_driver_with_windows") {
        window.recoveryWasInvoked = true;
        throw Error("Verification must not change the driver");
      }
      return core.invoke(name, args);
    } };
    const previousQueue = driverQueue;
    window.recentHistoryRequests = [];
    window.showRecoveryQueue = () => {
      driverQueue = [
        { device: "Готово", state: "installed", instanceId: device.instanceId, historyId },
        { device: "Тест отката", state: "restart", instanceId: device.instanceId, packageName: "test.cab" }
      ];
      selectTab(byId("queue-tab"), true);
      renderQueue();
    };
    window.finishRecoveryTest = () => {
      window.__TAURI__.core = core;
      driverQueue = previousQueue;
      renderQueue();
      deviceFilter.value = "";
      deviceState.value = "all";
      filterDevices();
    };
    localStorage.setItem("driver-restore-point", "1");
    window.runRecoveryUpdate = () => {
      const host = document.createElement("section");
      byId("package-details").append(host);
      appendDriverChangeAction(host, { selection: { instanceId: device.instanceId,
        currentVersion: historyEntry.previousVersion } }, "apply_driver_update");
      if (!host.querySelector('input[type="checkbox"]').checked) throw Error("The saved restore point choice was not shown");
      host.querySelector("button").click();
    };
    window.runRecoveryUpdate();
  })()`);
  await until("Successful installation did not show a stable result",
    () => first.evaluate('!busy && !byId("driver-result").hidden && !byId("packages").hidden'));
  assert.equal(await first.evaluate('byId("driver-result-details").textContent.includes("Точка восстановления Windows создана (№ 7).")'),
    true, "The recorded restore point was not shown in the result");
  // A point was asked for but the result carries none: say so.
  await first.evaluate('window.recoveryNoPoint = true; window.runRecoveryUpdate()');
  await until("A missing restore point record was not reported", () => first.evaluate(
    '!busy && byId("driver-result-details").textContent.includes("Сведений о точке восстановления нет.")'));
  await first.evaluate('window.recoveryNoPoint = false; localStorage.removeItem("driver-restore-point")');
  await first.evaluate('deviceFilter.value = "fixture-filter"; deviceState.value = "problems"; filterDevices()');
  const resultRecovery = 'byId("driver-result-recovery")';
  const queueRecovery = 'byId("queue-list").firstElementChild.querySelector("[data-queue-recovery]")';
  const filtersRestored = 'deviceFilter.value === "fixture-filter" && deviceState.value === "problems"';
  const exactHistory = id => `byId("${id}")?.querySelector('[aria-current="true"]')?.textContent.includes("1.0 → 2.0")`;
  const openHistory = async (trigger, id) => {
    await first.evaluate(`${trigger}.click()`);
    await until("Recovery did not mark the exact journal entry",
      () => first.evaluate(`!busy && ${exactHistory(id)}`));
    assert.equal(await first.evaluate(`!byId("devices").hidden && !byId("return-from-recovery").hidden &&
      document.activeElement === byId("${id}")`), true);
  };
  const backFromHistory = async (trigger, origin, via = "button") => {
    await first.evaluate(via === "escape"
      ? 'document.activeElement.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", bubbles: true, cancelable: true }))'
      : 'byId("return-from-recovery").click()');
    assert.equal(await first.evaluate(`!byId("${origin}").hidden && byId("return-from-recovery").hidden &&
      ${filtersRestored} && document.activeElement === ${trigger}`), true);
  };
  await openHistory(resultRecovery, "device-history");
  await backFromHistory(resultRecovery, "packages");
  await first.evaluate("window.showRecoveryQueue()");
  await openHistory(queueRecovery, "device-history");
  // Escape is not «Назад» while a long operation runs or a dialog is open.
  assert.equal(await first.evaluate(`(() => {
    const press = () => document.activeElement.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", bubbles: true, cancelable: true }));
    const stays = () => !byId("return-from-recovery").hidden;
    const dialog = byId("queue-batch-dialog");
    busy = true;
    try { press(); } finally { busy = false; }
    const whileBusy = stays();
    dialog.show();
    try { press(); } finally { dialog.close(); }
    return whileBusy && stays();
  })()`), true);
  await backFromHistory(queueRecovery, "queue", "escape");
  await first.evaluate('byId("backups-tab").click()');
  await until("Recovery library did not finish loading", () => first.evaluate("!busy"));
  await first.evaluate('byId("show-recent-changes").click()');
  await until("Recent operations did not render", () => first.evaluate('!busy && byId("recent-change-list").childElementCount === 2'));
  const recent = await first.evaluate(`(() => {
    const list = byId("recent-change-list");
    const open = "[data-recent-change-open]";
    const unmatched = list.lastElementChild;
    const known = window.recentHistoryRequests.length === 1 &&
      window.recentHistoryRequests[0].knownInstanceIds.includes(driverQueue[0].instanceId);
    const readOnly = unmatched.textContent.includes("Устройство вне списка") && !unmatched.querySelector("button");
    const attention = byId("recent-change-attention");
    attention.click();
    const needsAttention = list.childElementCount === 1 && list.textContent.includes("9.1 → 8.0") &&
      list.textContent.includes("Требуется перезагрузка Windows");
    attention.click();
    const filter = byId("recent-change-filter");
    filter.value = "2.0";
    filter.dispatchEvent(new Event("input"));
    return { known, readOnly, needsAttention, filtered: list.childElementCount === 1 && !!list.querySelector(open) };
  })()`);
  assert.deepEqual(recent, { known: true, readOnly: true, needsAttention: true, filtered: true });
  const recentRows = '[...byId("recent-change-list").children].map(row => row.textContent)';
  const readHistoryFromQueue = async fixture => {
    await first.evaluate(`byId("queue-tab").click(); window.${fixture} = true`);
    await openHistory(queueRecovery, "device-history");
    await backFromHistory(queueRecovery, "queue");
    await first.evaluate('byId("backups-tab").click()');
  };
  await readHistoryFromQueue("reconcileRecentHistory");
  await until("Returning to the operation journal did not read the new history",
    () => first.evaluate('!busy && window.recentHistoryRequests.length === 2'), 5000);
  assert.equal(await first.evaluate(`!byId("recent-driver-changes").hidden &&
    byId("recent-change-filter").value === "2.0"`), true);
  const filteredRows = await first.evaluate(recentRows);
  assert.equal(filteredRows.length, 1);
  assert.match(filteredRows[0], /1\.0 → 2\.0/);
  await first.evaluate('byId("recent-change-filter").value = ""; byId("recent-change-filter").dispatchEvent(new Event("input"))');
  const refreshedRows = await first.evaluate(recentRows);
  assert.equal(refreshedRows.length, 3);
  assert.match(refreshedRows[0], /1\.0 → 3\.0/);
  assert.match(refreshedRows[1], /1\.0 → 2\.0/);
  assert.match(refreshedRows[2], /Windows не подтвердила операцию.*9\.1 → 8\.0/s);

  await readHistoryFromQueue("recentHistoryReadError");
  await until("Failure to reread the operation journal did not show an error", () => first.evaluate(`!busy &&
    !byId("recent-driver-changes").hidden && byId("library-status").textContent.includes("Fixture journal read failed")`), 5000);
  assert.deepEqual(await first.evaluate(recentRows), refreshedRows);
  await first.evaluate(`window.recentHistoryReadError = false; byId("queue-tab").click(); byId("backups-tab").click()`);
  await until("Returning to the operation journal did not retry the failed read", () => first.evaluate(`!busy &&
    window.recentHistoryRequests.length === 4 && !byId("library-status").textContent`), 5000);
  await first.evaluate('byId("recent-change-filter").value = "2.0"; byId("recent-change-filter").dispatchEvent(new Event("input"))');
  const recentRecovery = 'byId("recent-change-list").querySelector("[data-recent-change-open]")';
  await openHistory(recentRecovery, "device-history");
  await backFromHistory(recentRecovery, "backups");
  assert.equal(await first.evaluate('!byId("recent-driver-changes").hidden && byId("recent-change-filter").value === "2.0"'), true);
  await first.evaluate('byId("queue-tab").click()');
  const recovery = await first.evaluate(`(() => {
    const row = byId("queue-list").querySelector('[aria-current="step"]');
    const highlightsNext = row === byId("queue-list").children[1] &&
      byId("queue-next-device").textContent === "Тест отката" &&
      byId("queue-count").textContent === "Установлено 1 из 2";
    row.querySelector('[data-queue-recovery]').click();
    const focusesRecovery = document.activeElement.id === "device-recovery";
    [...byId("device-recovery").querySelectorAll("button")]
      .find(button => button.textContent === "Показать сохранённые копии").click();
    return { highlightsNext, focusesRecovery };
  })()`);
  assert.deepEqual(recovery, { highlightsNext: true, focusesRecovery: true });
  const verify = `[...byId("device-recovery").querySelectorAll("button")]
    .find(button => button.textContent === "Проверить копию для отката")`;
  await until("Recovery backup was not shown", () => first.evaluate(`!busy && !!(${verify})`));
  await first.evaluate(`(${verify}).click()`);
  await until("Unsupported recovery did not explain the missing action",
    () => first.evaluate('!busy && byId("device-recovery").textContent.includes("Эту копию нельзя применить")'));
  await first.evaluate(`window.acceptTestBackup = true; (${verify}).click()`);
  await until("Verified recovery did not display the driver change",
    () => first.evaluate('!busy && document.querySelector(".recovery-preview")?.textContent.includes("1.0.0.1")'));
  assert.equal(await first.evaluate("Boolean(window.recoveryWasInvoked)"), false);
  if (process.env.DRIVERUPDATER_UI_SCREENSHOTS === "1") {
    await first.evaluate('document.querySelector(".recovery-preview").scrollIntoView({ block: "center" })');
    const shot = await first.command("Page.captureScreenshot", { format: "png" });
    await writeFile(join(work, "recovery.png"), shot.data, "base64");
  }
  await backFromHistory('byId("queue-list").children[1].querySelector("[data-queue-recovery]")', "queue");
  const missingHistory = "missing-device-history";
  const scanShortcut = `document.activeElement.dispatchEvent(new KeyboardEvent("keydown", {
    key: "F5", bubbles: true, cancelable: true
  }))`;
  const expectMissingHistory = async () => {
    assert.equal(await first.evaluate(`!byId("device-history-view").hidden && byId("device-inventory").hidden &&
      !byId("return-from-recovery").hidden && document.activeElement === byId("${missingHistory}") &&
      byId("${missingHistory}").querySelectorAll('[aria-current="true"]').length === 1 &&
      byId("${missingHistory}").textContent.includes("1.0 → 3.0")`), true);
  };
  const expectReadOnlyBackup = async id => {
    const section = `byId("${id}")`;
    const metadata = `${section}.textContent.includes("1.0.0.1") && ${section}.textContent.includes("fixture.inf")`;
    await first.evaluate(`${section}.querySelector("button").click()`);
    await until("Unavailable-device backup metadata was not shown",
      () => first.evaluate(`!busy && ${metadata}`));
    assert.deepEqual(await first.evaluate(`[...${section}.querySelectorAll("button")].map(button => button.textContent)`),
      ["Показать сохранённые копии"]);
  };
  await openHistory(queueRecovery, "device-history");
  await first.evaluate(`window.previousRecoveryButton = ${queueRecovery}; window.recoveryDeviceState = "missing"; ${scanShortcut}`);
  await until("F5 did not remove the device from the inventory or rebuild the originating queue row",
    () => first.evaluate(`!busy && window.recoveryScans === 1 && !window.previousRecoveryButton.isConnected &&
      !devices.some(device => device.instanceId === lastDriverResult.instanceId)`));
  await until("F5 lost the exact journal entry when the open device disappeared",
    () => first.evaluate(`!busy && ${exactHistory(missingHistory)}`), 5000);
  await expectMissingHistory();
  await expectReadOnlyBackup("missing-device-recovery");
  await backFromHistory(queueRecovery, "queue");
  await first.evaluate('byId("packages-tab").click()');
  await openHistory(resultRecovery, missingHistory);
  await expectMissingHistory();
  await expectReadOnlyBackup("missing-device-recovery");
  await backFromHistory(resultRecovery, "packages");
  // «Каталог Microsoft» with the missing-device history open closes it first; it searches only for a device shown in the restored inventory.
  await first.evaluate('byId("packages-tab").click()');
  await openHistory(resultRecovery, missingHistory);
  await expectMissingHistory();
  assert.deepEqual(await first.evaluate(`(async () => {
    const core = window.__TAURI__.core;
    const calls = [];
    window.__TAURI__.core = { ...core, invoke: async (name, args) => {
      if (name === "search_catalog" || name === "open_catalog") {
        calls.push([name, args.instanceId]);
        return name === "search_catalog" ? { queries: [], entries: [] } : null;
      }
      return core.invoke(name, args);
    } };
    try {
      byId("manage-catalog").click();
      while (busy) await new Promise(resolve => setTimeout(resolve, 20));
      const catalog = !byId("open-catalog").hidden;
      return { closed: byId("device-history-view").hidden && !byId("device-inventory").hidden && byId("return-from-recovery").hidden &&
        byId("devices-tab").getAttribute("aria-selected") === "true",
        searched: calls.length === 0 ? "none" : catalog && calls[0][1] === selectedDeviceId ? "selected" : "stale" };
    } finally {
      window.__TAURI__.core = core;
    }
  })()`, true).then(result => ({ closed: result.closed, searchedOk: result.searched !== "stale" })), { closed: true, searchedOk: true });
  await first.evaluate('byId("queue-tab").click()');
  await openHistory(queueRecovery, missingHistory);
  await expectMissingHistory();
  await expectReadOnlyBackup("missing-device-recovery");
  await first.evaluate(`window.previousRecoveryButton = ${queueRecovery}; byId("scan").click()`);
  await until("Refreshing during history lost the journal selection or did not rebuild the queue",
    () => first.evaluate(`!busy && window.recoveryScans === 2 && !window.previousRecoveryButton.isConnected &&
      !byId("device-history-view").hidden && ${exactHistory(missingHistory)}`));
  await backFromHistory(queueRecovery, "queue");
  await openHistory(queueRecovery, missingHistory);
  await first.evaluate('byId("packages-tab").click(); byId("devices-tab").click()');
  assert.equal(await first.evaluate(`byId("device-history-view").hidden && !byId("device-inventory").hidden &&
    byId("return-from-recovery").hidden && ${filtersRestored}`), true);
  await first.evaluate('window.recoveryDeviceState = "connected"; byId("scan").click()');
  await until("The fixture device did not return",
    () => first.evaluate('!busy && devices.some(device => device.instanceId === lastDriverResult.instanceId && device.isPresent)'));
  await first.evaluate('byId("packages-tab").click()');
  await openHistory(resultRecovery, "device-history");
  await first.evaluate('byId("device-recovery").querySelector(".recovery-option:last-child button").click()');
  await until("The connected device backup metadata was not shown",
    () => first.evaluate('!busy && byId("device-recovery").textContent.includes("fixture.inf")'));
  await first.evaluate(`window.recoveryDeviceState = "disconnected"; ${scanShortcut}`);
  await until("F5 lost the exact journal entry for the now disconnected device",
    () => first.evaluate(`!busy && window.recoveryScans === 4 &&
      devices.some(device => device.instanceId === lastDriverResult.instanceId && !device.isPresent) &&
      ${exactHistory("device-history")}`));
  assert.equal(await first.evaluate(`byId("device-history-view").hidden && !byId("device-inventory").hidden &&
    document.activeElement === byId("device-history") &&
    byId("device-recovery").textContent.includes("fixture.inf") &&
    byId("device-recovery").querySelectorAll("button").length === 1`), true);
  await backFromHistory(resultRecovery, "packages");
  assert.deepEqual(await first.evaluate("window.unavailableRecoveryActions"), []);
  await first.evaluate("window.finishRecoveryTest()");
  const resultBeforeReload = await first.evaluate('byId("driver-result").textContent');
  await first.evaluate(`(() => {
    const radio = document.querySelector('input[name="theme"][value="dark"]');
    radio.checked = true;
    radio.dispatchEvent(new Event("change", { bubbles: true }));
  })()`);
  await first.command("Page.reload", {});
  await until("Reload did not restore the driver result",
    () => first.evaluate(`performance.getEntriesByType("navigation")[0]?.type === "reload" &&
      typeof inventory !== "undefined" && !!inventory && !busy && !byId("driver-result").hidden`));
  assert.equal(await first.evaluate('byId("driver-result").textContent'), resultBeforeReload);
  assert.equal(await first.evaluate("!packageReport && !planControls && !preparedQueueItem"), true);
  assert.deepEqual(await first.evaluate(`[document.documentElement.dataset.theme, document.querySelector('input[name="theme"]:checked').value,
    byId("transparency-field").hidden]`), ["dark", "dark", true], "The saved theme did not survive a reload");
  await first.evaluate(`(() => {
    const radio = document.querySelector('input[name="theme"][value="light"]');
    radio.checked = true;
    radio.dispatchEvent(new Event("change", { bubbles: true }));
  })()`);
  launch();
  const second = await attach(first.id);
  assert.equal(await second.evaluate("queueWritable"), false);
  await first.evaluate(`
    driverQueue = [{ key: "fixture", instanceId: "PCI_FIXTURE", device: "Test", title: "Test driver",
      packageName: "test.cab", packageIndex: 0, state: "installing", historyId: "a".repeat(32) }];
    saveDriverQueue();
  `);
  await until("Read-only window did not see the active write", () => second.evaluate('driverQueue[0]?.state === "installing"'));
  assert.equal(await second.evaluate("saveDriverQueue()"), false);
  writer.kill();
  await until("Queue handoff did not preserve the interrupted installation",
    () => second.evaluate('queueWritable && driverQueue[0]?.state === "interrupted" && driverQueue[0]?.historyId === "a".repeat(32)'));
  await second.evaluate(`(() => {
    const core = window.__TAURI__.core;
    const original = core.invoke;
    window.queueTestAttempts = [];
    window.queueTestInspections = [];
    window.queueTestHistoryReads = 0;
    window.__TAURI__.core = { ...core, invoke: async (name, args) => {
      if (name === "list_driver_changes") {
        window.queueTestHistoryReads++;
        return window.queueTestHistory ?? [{ action: "update", outcome: "applied", historyId: "b".repeat(32) }];
      }
      if (name === "inspect_package" || name === "search_updates") {
        window.queueTestInspections.push(name);
        throw Error("Unexpected queue package preparation");
      }
      if (name !== "apply_driver_update") return original(name, args);
      const saved = loadDriverQueue(false)[0];
      if (args.selection.inspectionId !== "fixture-inspection" || Object.hasOwn(args.selection, "packageSha256")) {
        throw Error("Queue installation did not receive its inspection ID");
      }
      if (args.selection.restorePoint !== false) throw Error("A restore point was requested without the box checked");
      window.queueTestId = args.selection.operationId;
      window.queueTestAttempts.push({
        id: window.queueTestId,
        instanceId: args.selection.instanceId,
        savedState: saved.state,
        savedId: saved.historyId
      });
      if (window.queueTestStale) throw "Результат проверки пакета изменился. Проверьте пакет повторно.";
      if (window.queueTestUnknown) throw Error("Test apply response lost");
      return { outcome: window.queueTestOutcome ?? "restart_required", historySaved: true, historyId: window.queueTestId };
    } };
    byId("queue-next").click();
  })()`);
  await until("A missing journal entry did not allow a fresh review",
    () => second.evaluate('!busy && loadDriverQueue()[0]?.state === "review"'));
  assert.equal(await second.evaluate('byId("queue-next").textContent'), "Подготовить повторно");
  assert.equal(await second.evaluate("typeof window.queueTestId"), "undefined");
  await second.evaluate(`
    window.prepareQueueTestInstall = () => {
      preparedQueueItem = driverQueue[0];
      preparedQueueItem.state = "pending";
      packageReport = { inspectionId: "fixture-inspection", sha256: "fixture" };
      const host = document.createElement("section");
      byId("package-details").append(host);
      appendDriverChangeAction(host, { selection: { inspectionId: "fixture-inspection", instanceId: "PCI_FIXTURE" } }, "apply_driver_update");
      if (host.querySelector('input[type="checkbox"]').checked) throw Error("The restore point box must start unchecked");
      return host.querySelector("button");
    };
    window.prepareQueueTestInstall().click();
  `);
  await until("Installation result did not reach the queue", () => second.evaluate('loadDriverQueue()[0]?.state === "restart"'));
  const firstAttempt = await second.evaluate("window.queueTestAttempts[0]");
  assert.match(firstAttempt.id, /^[0-9a-f]{32}$/);
  assert.deepEqual(firstAttempt, { id: firstAttempt.id, instanceId: "PCI_FIXTURE", savedState: "installing", savedId: firstAttempt.id });
  await second.evaluate(`
    window.queueTestHistory = [
      { action: "update", outcome: "applied", historyId: "b".repeat(32) },
      { action: "update", outcome: "cancelled", historyId: window.queueTestId }
    ];
    byId("queue-next").click();
  `);
  await until("The exact cancelled attempt did not return to pending",
    () => second.evaluate('!busy && loadDriverQueue()[0]?.state === "pending"'));
  await second.evaluate(`
    window.queueTestOutcome = "failed";
    window.prepareQueueTestInstall().click();
  `);
  await until("A recorded failure was treated as an unknown outcome",
    () => second.evaluate('!busy && loadDriverQueue()[0]?.state === "review"'));

  const historyReads = await second.evaluate(`(() => {
    selectTab(byId("packages-tab"), true);
    window.queueTestStale = true;
    window.queueTestInstall = window.prepareQueueTestInstall();
    window.queueTestInstall.click();
    return window.queueTestHistoryReads;
  })()`);
  await until("A stale pre-launch rejection did not return the queue to review",
    () => second.evaluate('!busy && loadDriverQueue(false)[0]?.state === "review" && loadDriverQueue(false)[0]?.historyId === null'));
  assert.deepEqual(await second.evaluate(`({
    historyReads: window.queueTestHistoryReads, action: byId("queue-next").textContent,
    staleActionRemoved: !window.queueTestInstall.isConnected
  })`), { historyReads, action: "Подготовить повторно", staleActionRemoved: true });
  assert.match(await second.evaluate('byId("queue-status").textContent'), /Результат проверки пакета изменился/);
  await second.evaluate("window.queueTestStale = false");

  const beforeWriteFailure = await second.evaluate(`(() => {
    driverQueue[0].state = "pending";
    driverQueue[0].historyId = "c".repeat(32);
    driverQueue.push({ ...driverQueue[0], key: "next", instanceId: "PCI_NEXT", device: "Next driver", historyId: null });
    if (!saveDriverQueue()) throw Error("Could not save queue fixture");
    const setItem = Storage.prototype.setItem;
    Storage.prototype.setItem = function(key, value) {
      if (this === localStorage && key === queueStorage && --window.queueTestWriteCountdown === 0) {
        window.queueTestWriteFailures++;
        throw new DOMException("Test queue write failed", "QuotaExceededError");
      }
      return setItem.call(this, key, value);
    };
    window.restoreQueueTestStorage = () => { Storage.prototype.setItem = setItem; };
    window.queueTestAttempts.length = 0;
    window.queueTestWriteFailures = 0;
    window.queueTestWriteCountdown = 1;
    window.queueTestUnknown = true;
    selectTab(byId("packages-tab"), true);
    window.queueTestInstall = window.prepareQueueTestInstall();
    const before = localStorage.getItem(queueStorage);
    window.queueTestInstall.click();
    return before;
  })()`);
  try {
    await until("The first queue write did not fail", () => second.evaluate("!busy && window.queueTestWriteFailures === 1"));
    assert.deepEqual(await second.evaluate("window.queueTestAttempts"), []);
    assert.deepEqual(await second.evaluate("driverQueue"), JSON.parse(beforeWriteFailure));
    assert.equal(await second.evaluate("localStorage.getItem(queueStorage)"), beforeWriteFailure);
    assert.equal(await second.evaluate(`!byId("packages").hidden && window.queueTestInstall.isConnected &&
      !window.queueTestInstall.hidden && !window.queueTestInstall.disabled`), true, "The same install action could not be retried");
    assert.match(await second.evaluate("window.queueTestInstall.nextElementSibling.textContent"), /сохранить очередь/);

    await second.evaluate("window.queueTestInstall.click()");
    await until("The uncertain result did not stop the queue",
      () => second.evaluate('!busy && loadDriverQueue(false)[0]?.state === "interrupted"'));
    assert.equal(await second.evaluate("window.queueTestInstall.isConnected"), false, "The uncertain attempt retained its install action");
    const [attempt] = await second.evaluate("window.queueTestAttempts");
    assert.match(attempt.id, /^[0-9a-f]{32}$/);
    assert.notEqual(attempt.id, JSON.parse(beforeWriteFailure)[0].historyId);
    assert.deepEqual(attempt, { id: attempt.id, instanceId: "PCI_FIXTURE", savedState: "installing", savedId: attempt.id });
    const assertQueueStopped = async (state, buttonText, id, attempts, savedState = state) => {
      assert.deepEqual(await second.evaluate(`({
        states: driverQueue.map(item => item.state),
        savedStates: loadDriverQueue(false).map(item => item.state),
        id: driverQueue[0].historyId,
        savedId: loadDriverQueue(false)[0].historyId,
        visible: !byId("queue").hidden,
        nextDevice: byId("queue-next-device").textContent,
        action: byId("queue-next").textContent,
        attempts: window.queueTestAttempts.length,
        inspections: window.queueTestInspections
      })`), {
        states: [state, "pending"], savedStates: [savedState, "pending"], id, savedId: id,
        visible: true, nextDevice: "Test", action: buttonText, attempts, inspections: []
      });
    };
    const checkTestHistory = async (outcome, state) => {
      const previousReads = await second.evaluate(`(() => {
        const reads = window.queueTestHistoryReads;
        window.queueTestHistory = [
          { action: "update", outcome: "applied", historyId: "b".repeat(32) },
          { action: "update", outcome: ${JSON.stringify(outcome)}, historyId: window.queueTestId }
        ];
        byId("queue-next").click();
        return reads;
      })()`);
      await until("Queue did not reconcile the exact journal entry",
        () => second.evaluate(`!busy && driverQueue[0]?.state === ${JSON.stringify(state)} &&
          window.queueTestHistoryReads > ${previousReads}`));
    };
    await assertQueueStopped("interrupted", "Проверить результат", attempt.id, 1);
    await checkTestHistory("started", "interrupted");
    await assertQueueStopped("interrupted", "Проверить результат", attempt.id, 1);
    await checkTestHistory("failed", "review");
    await assertQueueStopped("review", "Подготовить повторно", attempt.id, 1);

    await second.evaluate(`
      window.queueTestUnknown = false;
      window.queueTestWriteCountdown = 2;
      selectTab(byId("packages-tab"), true);
      window.prepareQueueTestInstall().click();
    `);
    await until("The result write did not fail",
      () => second.evaluate('!busy && window.queueTestWriteFailures === 2 && driverQueue[0]?.state === "interrupted"'));
    const resultWriteId = await second.evaluate("window.queueTestId");
    assert.match(resultWriteId, /^[0-9a-f]{32}$/);
    assert.notEqual(resultWriteId, attempt.id);
    await assertQueueStopped("interrupted", "Проверить результат", resultWriteId, 2, "installing");
    await checkTestHistory("failed", "review");
    await assertQueueStopped("review", "Подготовить повторно", resultWriteId, 2);
  } finally {
    await second.evaluate("window.restoreQueueTestStorage()");
  }
  console.log("WebView queue ownership, batch intake, stable package selection, queue planning, interrupted handoff, write failures, exact journal reconciliation, recent operations, recovery navigation, narrow queue blockers, partial search retries, local packages, inspection IDs and package progress passed.");
}

try {
  if (profileRoot) await testProfileMigration();
  else if (performanceOnly) await benchmarkInventory();
  else if (queuePerformance) await benchmarkQueue();
  else if (windowsUpdatePerformance) await benchmarkWindowsUpdate();
  else await testWebview();
} finally {
  for (const socket of sockets) socket.close();
  for (const child of children) child.kill();
}
