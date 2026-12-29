// RND-006, round 31. Linux, Node 24.24.0, Chromium 158, SDK 3.14.0/3.14.1.
// Run: node verify-failures.mjs <host-checkout> <analytics-directory> <runtime-directory>
// All scenarios use the original ZIP. The missing-method case modifies only
// the in-memory add-on code at its single quote call site; it is a separate probe.
import { execFileSync } from "node:child_process";
import { readFileSync } from "node:fs";
import { createRequire } from "node:module";
import { createHash } from "node:crypto";
import { resolve, join } from "node:path";
import { pathToFileURL } from "node:url";
import assert from "node:assert/strict";
if (process.argv.length !== 5) throw Error("Run: node verify-failures.mjs HOST ANALYTICS RUNTIME");
const repo = resolve(process.argv[2]),
  analytics = resolve(process.argv[3]),
  runtime = resolve(process.argv[4]);
const { bundleHost } = await import(pathToFileURL(join(analytics, "tests/bundle-host.mjs")));
const { unzipSync, strFromU8 } = createRequire(join(analytics, "package.json"))("fflate");
const { chromium } = createRequire(join(repo, "package.json"))("@playwright/test");
const load = (p) => JSON.parse(readFileSync(p, "utf8"));
const version = load(join(repo, "package.json")).version;
const heads = new Map([
  ["3.14.0", "e20d9f790649f0e5068ab71e74aa722a671aa266"],
  ["3.14.1", "8dbc50b4d2e98a7198d3e7bc01b8a3a04f551443"],
]);
const revision = execFileSync("git", ["-C", repo, "rev-parse", "HEAD"], {
  encoding: "utf8",
}).trim();
assert.equal(revision, heads.get(version), "Unexpected Wealthfolio revision");
const original = load(join(runtime, version + ".json"));
const daily = load(join(runtime, "daily-" + version + ".json"));
const zip = readFileSync(join(analytics, "dist/terminal-analytics-0.1.0.zip"));
const hash = (x) => createHash("sha256").update(x).digest("hex");
const zipHash = hash(zip);
assert.equal(zipHash, "0d384d44b15126ff7c56042d004c3ffa80dae9646d379eb413db3abceb8b86e5");
assert.equal(
  original.files.find((f) => f.isMain).content,
  strFromU8(unzipSync(zip)["dist/addon.js"]),
);
const entry = await bundleHost(repo, join(analytics, "tests/host-entry.tsx"));
const csp = load(join(repo, "apps/tauri/tauri.conf.json")).app.security.csp;
const dir = join(repo, "apps/frontend/public/__generated__");
const origin = "http://127.0.0.1:4174";
const html =
  '<!doctype html><html lang="en" class="light"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1"><link rel="stylesheet" href="/__generated__/addon-sandbox-runtime.css"></head><body class="font-sans"><div id="root" class="app-shell" data-mobile-navigation="true" data-nav-style="material"></div><script type="module" src="/host.js"></script></body></html>';
const browser = await chromium.launch({
  executablePath: process.env.CHROMIUM || "/usr/bin/chromium",
  args: ["--disable-dev-shm-usage"],
});
const report = {
  version,
  revision,
  chromium: browser.version(),
  zipSha256: zipHash,
  results: {},
  blockedRequests: [],
  errors: [],
};
async function scenario(mode, run) {
  const context = await browser.newContext({
    viewport: { width: 390, height: 810 },
    locale: "ru-RU",
    serviceWorkers: "block",
  });
  const page = await context.newPage();
  page.setDefaultTimeout(15000);
  page.on("pageerror", (e) => report.errors.push(String(e)));
  const logs = [];
  page.on("console", (m) => logs.push(m.text()));
  await context.route("**/*", (route) => {
    const u = new URL(route.request().url());
    if (u.origin === origin) {
      if (u.pathname === "/host.js")
        return route.fulfill({ body: Buffer.from(entry), contentType: "text/javascript" });
      if (
        [
          "/__generated__/addon-sandbox-runtime.js",
          "/__generated__/addon-sandbox-runtime.css",
        ].includes(u.pathname)
      )
        return route.fulfill({ path: join(dir, u.pathname.split("/").pop()) });
      if (route.request().isNavigationRequest())
        return route.fulfill({
          body: html,
          contentType: "text/html",
          headers: { "Content-Security-Policy": csp },
        });
    }
    report.blockedRequests.push(u.pathname);
    return route.abort();
  });
  await context.setOffline(true);
  const testData = structuredClone(original);
  if (mode === "probe") {
    const main = testData.files.find((f) => f.isMain);
    const from = ".api.quotes.getHistory(",
      to = ".api.quotes.getBars(";
    assert.equal(main.content.split(from).length - 1, 1);
    main.content = main.content.replace(from, to);
  }
  await page.addInitScript(
    ({ data, daily, mode }) => {
      if (window !== top) return;
      if (mode === "deny") data.metadata.permissions = [];
      window.testAddon = data;
      window.requestLog = [];
      const commands = {
        async invoke(cmd, p = {}) {
          if (cmd === "plugin:log|log") {
            console.log("HOST_LOG", p.message);
            return;
          }
          if (cmd.startsWith("plugin:haptics|")) return;
          if (cmd === "get_platform") return { os: "android", is_mobile: true, is_desktop: false };
          if (p.scopeId !== "rnd-scope") throw new Error("test profile");
          window.requestLog.push(cmd);
          if (cmd === "list_installed_addons")
            return [{ metadata: data.metadata, filePath: "demo" }];
          if (cmd === "get_quote_history")
            return mode === "schema" ? [{ ...daily[0], close: "not-a-number" }] : daily;
          if (p.addonId !== data.metadata.id) throw new Error("add-on id");
          if (cmd === "load_addon_for_runtime") return data;
          if (cmd === "get_addon_storage_item") return localStorage.getItem("mock:" + p.key);
          if (cmd === "set_addon_storage_item") {
            localStorage.setItem("mock:" + p.key, p.value);
            return;
          }
          throw new Error("Unexpected IPC " + cmd);
        },
      };
      window.__TAURI_INTERNALS__ = commands;
    },
    { data: testData, daily, mode },
  );
  try {
    await page.goto(origin + "/addons/terminal-analytics");
    const fl = page.frameLocator('iframe[title*="Аналитика"]');
    await fl.getByTestId("screen-catalog").waitFor({ state: "visible" });
    const frames = page.frames().filter((f) => f !== page.mainFrame());
    assert.equal(frames.length, 1);
    await run({ page, fl, logs });
  } finally {
    await context.close();
  }
}
try {
  for (const mode of ["positive", "probe", "deny", "schema"])
    await scenario(mode, async ({ page, fl, logs }) => {
      await fl.getByTestId("open-daily").click();
      await fl.getByTestId("daily-id").fill(daily[0].assetId);
      await fl.getByTestId("read-daily").click();
      if (mode === "positive") {
        await fl.getByTestId("daily-result").waitFor({ state: "visible" });
        const count = (await page.evaluate(() => requestLog)).filter(
          (c) => c === "get_quote_history",
        ).length;
        assert.equal(count, 2);
        report.results.positive = { backendHistoryCalls: count };
        return;
      }
      const alert = fl.getByRole("alert");
      await alert.waitFor();
      const message = await alert.innerText();
      const count = (await page.evaluate(() => requestLog)).filter(
        (c) => c === "get_quote_history",
      ).length;
      assert.equal(await fl.getByTestId("daily-result").count(), 0);
      if (mode === "probe") {
        assert.match(message, /quotes\.getHistory/);
        assert.equal(count, 0);
        const rejection = logs.find((s) =>
          /Unknown addon host API method.*quotes\.getBars/i.test(s),
        );
        assert(rejection, `Missing host rejection. Log: ${logs.join(" | ")}`);
        report.results.getBars = {
          kind: "one-call-site in-memory substitution of original add-on, synthetic probe",
          hostLog: rejection,
          message,
          backendHistoryCalls: count,
        };
      } else if (mode === "deny") {
        assert.match(message, /quotes\.getHistory/);
        assert.equal(count, 0);
        report.results.deny = { message, backendHistoryCalls: count };
      } else {
        assert.match(message, /Нет корректной цены закрытия/);
        assert.equal(count, 1);
        report.results.schema = { message, backendHistoryCalls: count };
      }
    });
  assert.deepEqual(report.blockedRequests, []);
  assert.deepEqual(report.errors, []);
  assert.equal(hash(readFileSync(join(analytics, "dist/terminal-analytics-0.1.0.zip"))), zipHash);
  report.pass = true;
} catch (e) {
  report.failure = String(e);
  process.exitCode = 1;
} finally {
  await browser.close();
  console.log(JSON.stringify(report, null, 2));
}
