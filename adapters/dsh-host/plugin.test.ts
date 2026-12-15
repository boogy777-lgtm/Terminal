import assert from "node:assert/strict";
import { randomBytes } from "node:crypto";
import { createServer } from "node:http";
import { test } from "node:test";
import { Context } from "@deepseek-ai/cordis";
import { ToolCallId } from "@deepseek-ai/dsh-llm";
import SystemPrompt from "@deepseek-ai/dsh-system-prompt";
import Tools from "@deepseek-ai/dsh-tools";
import * as nativeExecutor from "@deepseek-ai/dsh-tool-executor-native";
import * as terminalPlugin from "./plugin.ts";
import "../dsh-client/ui-open.test.ts";

test("Cordis registers ui_open only with the complete valid opt-in configuration", async (t) => {
  const keys = ["TERMINAL_ENDPOINT", "TERMINAL_READ_TOKEN", "TERMINAL_UI_RUNTIME", "TERMINAL_UI_CLIENT", "TERMINAL_UI_OPEN_TOKEN"] as const;
  const previous = Object.fromEntries(keys.map(key => [key, process.env[key]]));
  t.after(() => {
    for (const key of keys) {
      if (previous[key] === undefined) delete process.env[key];
      else process.env[key] = previous[key];
    }
  });
  const read = "r".repeat(32);
  const open = "o".repeat(32);
  for (const [runtime, client, token, enabled] of [
    ["", "", "", false],
    ["runtime", "", open, false],
    ["runtime", "client", read, false],
    ["runtime", "client", open, true],
  ] as const) {
    process.env.TERMINAL_ENDPOINT = "http://127.0.0.1:7087";
    process.env.TERMINAL_READ_TOKEN = read;
    process.env.TERMINAL_UI_RUNTIME = runtime;
    process.env.TERMINAL_UI_CLIENT = client;
    process.env.TERMINAL_UI_OPEN_TOKEN = token;
    const ctx = new Context();
    const prompt = ctx.plugin(SystemPrompt); await prompt;
    const tools = ctx.plugin(Tools); await tools;
    const plugin = ctx.plugin(terminalPlugin); await plugin;
    assert(ctx.tools.get("market_snapshot"));
    assert.equal(Boolean(ctx.tools.get("ui_open")), enabled);
    await plugin.dispose();
    await tools.dispose();
    await prompt.dispose();
  }
});

test("Cordis unload aborts in-flight tool work and unregisters it without stopping the runtime", { timeout: 10_000 }, async (t) => {
  const token = randomBytes(16).toString("hex");
  let arrived!: () => void;
  const requestArrived = new Promise<void>((resolve) => { arrived = resolve; });
  let disconnected!: () => void;
  const requestClosed = new Promise<void>((resolve) => { disconnected = resolve; });
  const server = createServer((req, res) => {
    assert.equal(req.method, "GET");
    assert.equal(req.url, "/v1/snapshot");
    assert.equal(req.headers.authorization, `Bearer ${token}`);
    res.on("close", disconnected);
    arrived();
  });
  await new Promise<void>((resolve) => server.listen(0, "127.0.0.1", resolve));
  t.after(() => new Promise<void>((resolve) => {
    server.close(() => resolve());
    server.closeAllConnections();
  }));
  const address = server.address();
  assert(address && typeof address !== "string");
  const oldEndpoint = process.env.TERMINAL_ENDPOINT;
  const oldToken = process.env.TERMINAL_READ_TOKEN;
  t.after(() => {
    if (oldEndpoint === undefined) delete process.env.TERMINAL_ENDPOINT;
    else process.env.TERMINAL_ENDPOINT = oldEndpoint;
    if (oldToken === undefined) delete process.env.TERMINAL_READ_TOKEN;
    else process.env.TERMINAL_READ_TOKEN = oldToken;
  });
  process.env.TERMINAL_ENDPOINT = `http://127.0.0.1:${address.port}`;
  process.env.TERMINAL_READ_TOKEN = token;

  const ctx = new Context();
  const prompt = ctx.plugin(SystemPrompt);
  await prompt;
  const tools = ctx.plugin(Tools);
  await tools;
  const executor = ctx.plugin(nativeExecutor);
  await executor;
  const plugin = ctx.plugin(terminalPlugin);
  await plugin;
  t.after(async () => {
    await plugin.dispose();
    await executor.dispose();
    await tools.dispose();
    await prompt.dispose();
  });
  assert(ctx.tools.get("market_snapshot"));
  const result = ctx.tools.execute({
    calls: [{ type: "tool-call", id: ToolCallId("release-test"), name: "market_snapshot", arguments: "{}" }],
    signal: new AbortController().signal,
  });
  await requestArrived;
  await plugin.dispose();
  const settled = await result;
  await requestClosed;
  assert.equal(settled.results.length, 1);
  assert.equal(settled.results[0].result.isError, true);
  assert.equal(ctx.tools.get("market_snapshot"), undefined);
  assert.equal(server.listening, true, "unloading the companion must not stop the runtime owner");
});
