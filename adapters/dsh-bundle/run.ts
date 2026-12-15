import { spawn } from "node:child_process";
import { once } from "node:events";
import { copyFile, mkdir, mkdtemp, rm, writeFile } from "node:fs/promises";
import { createRequire } from "node:module";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { fileURLToPath } from "node:url";

const profile = "trading";
const args = process.argv.slice(2);
if (args.length > 1 || (args.length === 1 && !["--help", "--dump-config"].includes(args[0]))) {
  console.error("Usage: node adapters/dsh-bundle/run.ts [--help|--dump-config]");
  process.exitCode = 2;
} else {
  await run();
}

async function run(): Promise<void> {
  const require = createRequire(new URL("../dsh-host/package.json", import.meta.url));
  let dshBin: string;
  try {
    dshBin = require.resolve("@deepseek-ai/dsh/lib/bin.js");
  } catch {
    console.error("Install the pinned dependencies with npm ci --ignore-scripts --prefix adapters/dsh-host");
    process.exitCode = 1;
    return;
  }
  const home = await mkdtemp(join(tmpdir(), "terminal-dsh-"));
  try {
    const profileDir = join(home, "profiles", profile);
    const bundleDir = join(profileDir, "node_modules", "terminal-analyst-bundle");
    await mkdir(bundleDir, { recursive: true });
    await Promise.all([
      copyFile(new URL("profile.json", import.meta.url), join(profileDir, "package.json")),
      copyFile(new URL("package.json", import.meta.url), join(bundleDir, "package.json")),
      copyFile(new URL("cordis.patch.yml", import.meta.url), join(bundleDir, "cordis.patch.yml")),
      // The public local-plugin loader requires an absolute module path. JSON is YAML here.
      writeFile(join(profileDir, "cordis.patch.yml"), JSON.stringify([{
        insert: [{
          id: "terminal-market-snapshot",
          name: fileURLToPath(new URL("../dsh-host/plugin.ts", import.meta.url)),
        }],
      }])),
    ]);

    const childEnv: NodeJS.ProcessEnv = { ...process.env, DSH_HOME: home, DSH_TELEMETRY_DISABLED: "1" };
    // These are client-registration credentials, not model tool capabilities.
    for (const key of Object.keys(childEnv)) {
      if (["TERMINAL_UI_CLIENTS", "TERMINAL_UI_CLIENT_TOKEN"].includes(key.toUpperCase())) delete childEnv[key];
    }
    const child = spawn(process.execPath, [dshBin, "--profile", profile, ...args], {
      cwd: home,
      env: childEnv,
      stdio: "inherit",
    });
    const interrupt = () => child.kill("SIGINT");
    const terminate = () => child.kill("SIGTERM");
    process.on("SIGINT", interrupt);
    process.on("SIGTERM", terminate);
    try {
      const [code] = await once(child, "exit") as [number | null];
      process.exitCode = code ?? 1;
    } finally {
      process.off("SIGINT", interrupt);
      process.off("SIGTERM", terminate);
    }
  } finally {
    await rm(home, { recursive: true, force: true });
  }
}
