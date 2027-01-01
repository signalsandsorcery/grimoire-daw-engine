// Before it, in this repository:
//   cargo build -p grimoire-saas-server
//   cargo build --release --target wasm32-unknown-unknown -p grimoire-web -p familiar-gain-wasm
// Run it from a folder where `npm install playwright` was done. SAAS_SERVER_BIN names another server; PLAYWRIGHT_MODULE names a Playwright that is installed somewhere else (its index.mjs).
import { spawn } from "node:child_process";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { createRequire } from "node:module";
import { fileURLToPath, pathToFileURL } from "node:url";

const playwright = process.env.PLAYWRIGHT_MODULE || createRequire(path.join(process.cwd(), "x.js")).resolve("playwright");
const { chromium } = await import(pathToFileURL(playwright).href).then((m) => (m.chromium ? m : m.default));

const serverBin = process.env.SAAS_SERVER_BIN
  || fileURLToPath(new URL(`../../../target/debug/grimoire-saas-server${process.platform === "win32" ? ".exe" : ""}`, import.meta.url));
const port = Number(process.env.SAAS_TEST_PORT || 8788);
const baseUrl = `http://127.0.0.1:${port}`;
const dataDir = fs.mkdtempSync(path.join(os.tmpdir(), "grimoire-saas-e2e-"));

async function startServer() {
  const proc = spawn(serverBin, ["--bind", `127.0.0.1:${port}`, "--data-dir", dataDir], {
    stdio: ["ignore", "pipe", "pipe"],
  });
  for (let i = 0; i < 60; i++) {
    try {
      const r = await fetch(`${baseUrl}/api/v1/auth/me`);
      if (r.ok) return proc;
    } catch {}
    await new Promise((r) => setTimeout(r, 100));
  }
  proc.kill();
  throw new Error("grimoire-saas-server failed to become ready");
}

async function stopServer(proc) {
  if (!proc || proc.killed) return;
  proc.kill();
  await new Promise((r) => setTimeout(r, 300));
}

let serverProc = await startServer();
let createdProjectId = null;

try {
  // === Phase A: Compose, play AudioWorklet, save Tapestry + OPFS, export WAV ===
  const browser1 = await chromium.launch({
    headless: true,
    args: ["--autoplay-policy=no-user-gesture-required"],
  });
  const page1 = await browser1.newPage();
  const errors1 = [];
  page1.on("pageerror", (e) => errors1.push("pageerror: " + e.message));
  page1.on("console", (m) => {
    if (m.type() === "error") errors1.push("console.error: " + m.text());
  });

  await page1.goto(baseUrl, { waitUntil: "networkidle" });
  const coi = await page1.evaluate(() => self.crossOriginIsolated);
  if (!coi) throw new Error("crossOriginIsolated must be true");

  await page1.fill("#newProjectTitle", "Studio SaaS E2E Song");
  await page1.click("#createProjectBtn");
  await page1.waitForFunction(
    () => document.getElementById("log").textContent.includes("Created project 'Studio SaaS E2E Song'"),
    undefined,
    { timeout: 10000 }
  );
  createdProjectId = await page1.evaluate(() => window.studioHostBridge.getActiveProject());

  await page1.click("#genTrackBtn");
  await page1.waitForFunction(
    () => document.querySelectorAll("#trackList .track-row").length >= 2,
    undefined,
    { timeout: 10000 }
  );

  await page1.click("#createSceneBtn");
  await page1.waitForFunction(
    () => document.querySelectorAll("#sceneList button").length >= 1,
    undefined,
    { timeout: 10000 }
  );
  await page1.click("#sceneList button");
  await page1.waitForFunction(
    () => document.getElementById("log").textContent.includes("Launched scene"),
    undefined,
    { timeout: 10000 }
  );

  await page1.click('[data-freeze-track-id="1"]');
  await page1.waitForFunction(
    () => document.getElementById("log").textContent.includes("Froze track 1"),
    undefined,
    { timeout: 10000 }
  );
  await page1.click('[data-freeze-track-id="1"]');
  await page1.waitForFunction(
    () => document.getElementById("log").textContent.includes("Unfroze track 1"),
    undefined,
    { timeout: 10000 }
  );

  await page1.click("#playBtn");
  await page1.waitForFunction(() => document.getElementById("peakMeter").value > 0.05, undefined, { timeout: 10000 });
  const peak1 = await page1.evaluate(() => document.getElementById("peakMeter").value);
  console.log("Phase A live AudioWorklet peak:", peak1);

  await page1.click("#loadPluginWasmBtn");
  await page1.waitForFunction(
    () => document.getElementById("log").textContent.includes("ABI=0x46414d01"),
    undefined,
    { timeout: 10000 }
  );

  await page1.click("#saveProjectBtn");
  await page1.waitForFunction(
    () => document.getElementById("log").textContent.includes("Committed Gen"),
    undefined,
    { timeout: 10000 }
  );

  await page1.click("#exportWavBtn");
  await page1.waitForFunction(
    () => document.getElementById("log").textContent.includes("Exported WAV"),
    undefined,
    { timeout: 10000 }
  );
  const exp = await page1.evaluate(() => window.__lastExport);
  const wavRes = await page1.evaluate(async (url) => {
    const r = await fetch(url);
    const buf = new Uint8Array(await r.arrayBuffer());
    return { status: r.status, riff: String.fromCharCode(...buf.slice(0, 4)), len: buf.length };
  }, exp.url);
  if (wavRes.status !== 200 || wavRes.riff !== "RIFF") {
    throw new Error(`Unexpected WAV export: ${JSON.stringify(wavRes)}`);
  }
  console.log("Phase A WAV export verified:", wavRes);
  await page1.click("#stopBtn");
  await browser1.close();
  if (errors1.length > 0) throw new Error("Phase A errors: " + errors1.join("; "));

  // === Phase B: Restart server on the exact same dataDir & verify durability + tenant 403 ===
  await stopServer(serverProc);
  serverProc = await startServer();

  const browser2 = await chromium.launch({
    headless: true,
    args: ["--autoplay-policy=no-user-gesture-required"],
  });
  const page2 = await browser2.newPage();
  const errors2 = [];
  page2.on("pageerror", (e) => errors2.push("pageerror: " + e.message));
  page2.on("console", (m) => {
    // Expect 403 check below to log a single network error only if we trigger fetch; avoid console error by checking status directly in fetch
    if (m.type() === "error" && !m.text().includes("403")) {
      errors2.push("console.error: " + m.text());
    }
  });

  await page2.goto(baseUrl, { waitUntil: "networkidle" });
  await page2.waitForFunction(
    () => Array.from(document.getElementById("projectSelect").options).some((o) => o.textContent.includes("Studio SaaS E2E Song")),
    undefined,
    { timeout: 10000 }
  );
  await page2.selectOption("#projectSelect", createdProjectId);
  await page2.waitForFunction(
    () => document.querySelectorAll("#trackList .track-row").length >= 2 && document.querySelectorAll("#sceneList button").length >= 1,
    undefined,
    { timeout: 10000 }
  );

  await page2.click("#playBtn");
  await page2.waitForFunction(() => document.getElementById("peakMeter").value > 0.05, undefined, { timeout: 10000 });
  const peak2 = await page2.evaluate(() => document.getElementById("peakMeter").value);
  console.log("Phase B post-restart AudioWorklet peak:", peak2);
  await page2.click("#stopBtn");

  // Switch persona to user_local_guest -> the developer's project must be hidden & direct fetch returns 403
  await page2.selectOption("#personaSelect", "user_local_guest");
  await page2.waitForFunction(
    () =>
      document.getElementById("authBadge").textContent.includes("user_local_guest") &&
      document.getElementById("log").textContent.includes("Switched user persona to user_local_guest"),
    undefined,
    { timeout: 10000 }
  );
  const guestVisible = await page2.evaluate((pid) => {
    const opts = Array.from(document.getElementById("projectSelect").options);
    return opts.some((o) => o.value === pid);
  }, createdProjectId);
  if (guestVisible) throw new Error("Cross-tenant project leaked to user_local_guest");

  const aclStatus = await page2.evaluate(async (pid) => {
    const r = await fetch(`/api/v1/projects/${encodeURIComponent(pid)}`);
    return r.status;
  }, createdProjectId);
  if (aclStatus !== 403) throw new Error(`Expected 403 for guest on the developer's project, got ${aclStatus}`);
  console.log("Phase B cross-tenant 403 isolation verified");

  await browser2.close();
  if (errors2.length > 0) throw new Error("Phase B errors: " + errors2.join("; "));
  console.log("E2E PASSED: errors: 0");
} finally {
  await stopServer(serverProc);
  fs.rmSync(dataDir, { recursive: true, force: true });
}
