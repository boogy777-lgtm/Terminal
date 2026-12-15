import assert from "node:assert/strict";
import { createServer, type RequestListener } from "node:http";
import { test, type TestContext } from "node:test";
import { openUi, uiOpenConfigured, UiOpenError } from "./ui-open.ts";

const read = "r".repeat(32);
const secret = "o".repeat(32);
const args = { view: "summary", request_id: "retry-1" };
const base = {
  TERMINAL_ENDPOINT: "http://127.0.0.1:1234",
  TERMINAL_READ_TOKEN: read,
  TERMINAL_UI_RUNTIME: "runtime-1",
  TERMINAL_UI_CLIENT: "client-1",
  TERMINAL_UI_OPEN_TOKEN: secret,
};
const isCode = (code: string) => (error: unknown) =>
  error instanceof UiOpenError && error.code === code && error.message === code;

async function serve(t: TestContext, listener: RequestListener) {
  const server = createServer(listener);
  await new Promise<void>(resolve => server.listen(0, "127.0.0.1", resolve));
  t.after(() => new Promise<void>(resolve => {
    server.close(() => resolve());
    server.closeAllConnections();
  }));
  const address = server.address();
  assert(address && typeof address !== "string");
  return { ...base, TERMINAL_ENDPOINT: `http://127.0.0.1:${address.port}` };
}

test("open is opt-in and rejects invalid identities, endpoint, credentials and model arguments before dialing", async () => {
  for (const change of [
    { TERMINAL_UI_RUNTIME: undefined }, { TERMINAL_UI_CLIENT: "" },
    { TERMINAL_UI_RUNTIME: "../x" }, { TERMINAL_UI_CLIENT: "x".repeat(65) },
    { TERMINAL_UI_CLIENT: "client\n" },
    { TERMINAL_UI_OPEN_TOKEN: read }, { TERMINAL_UI_OPEN_TOKEN: "x".repeat(31) },
    { TERMINAL_UI_OPEN_TOKEN: "x".repeat(129) }, { TERMINAL_UI_OPEN_TOKEN: "x".repeat(31) + " " },
    { TERMINAL_UI_OPEN_TOKEN: "x".repeat(32) + "\n" },
    { TERMINAL_ENDPOINT: "http://localhost:1234" }, { TERMINAL_ENDPOINT: "http://127.0.0.1:1234/path" },
    { TERMINAL_ENDPOINT: "http://127.0.0.1:65536" },
    { TERMINAL_ENDPOINT: "http://127.0.0.1:1234\n" },
  ]) {
    const env = { ...base, ...change };
    assert.equal(uiOpenConfigured(env), false);
    await assert.rejects(openUi(env, args), isCode("UI_OPEN_CONFIG_INVALID"));
  }
  for (const bad of [
    {}, null, [], { view: "other", request_id: "x" }, { view: "summary", request_id: "../x" },
    { view: "summary", request_id: "x".repeat(65) }, { ...args, client: "other" },
    { view: "summary", request_id: "request\n" },
    { ...args, runtime: "other" }, { ...args, workspace: "other" },
  ]) await assert.rejects(openUi(base, bad), isCode("UI_OPEN_ARGS_INVALID"));
});

test("fixed authorized POST delivers only host target and stable model arguments", async (t) => {
  const seen: unknown[] = [];
  const env = await serve(t, (req, res) => {
    void (async () => {
      assert.equal(req.method, "POST");
      assert.equal(req.url, "/v1/ui/open");
      assert.equal(req.headers.authorization, `Bearer ${secret}`);
      assert.equal(req.headers["content-type"], "application/json");
      const chunks: Buffer[] = [];
      for await (const chunk of req) chunks.push(chunk as Buffer);
      const body = Buffer.concat(chunks);
      assert(body.length <= 1024);
      seen.push(JSON.parse(body.toString()));
      res.writeHead(200, { "content-type": "application/json" }).end('{"status":"DISPATCHED"}');
    })();
  });
  assert.deepEqual(await openUi(env, args), { status: "DISPATCHED" });
  assert.deepEqual(await openUi(env, args), { status: "DISPATCHED" });
  assert.deepEqual(seen, Array.from({ length: 2 }, () => ({
    runtime: "runtime-1", workspace: "remote.snapshot", client: "client-1", ...args,
  })));
});

test("no client, conflict and full are explicit; malformed responses and redirects never leak server bodies", async (t) => {
  let code = 200;
  let content = "application/json";
  let body = "";
  let calls = 0;
  const env = await serve(t, (_req, res) => {
    calls++;
    res.writeHead(code, { "content-type": content, location: "/elsewhere" }).end(body);
  });
  for (const status of ["NO_CLIENT", "CONFLICT", "FULL"] as const) {
    body = JSON.stringify({ status });
    assert.deepEqual(await openUi(env, args), { status });
  }
  for (body of [
    '{"status":"DISPATCHED","secret":"server"}', '{"status":"DISPATCHED","status":"FULL"}',
    '{"status":"OTHER"}', "x".repeat(1025), "", '{"status":"DISPATCHED"} trailing',
    '{"status":"DISPATCHED"}\u2028',
  ]) await assert.rejects(openUi(env, args), isCode("UI_OPEN_INVALID_RESPONSE"));
  body = '{"status":"DISPATCHED"}'; content = "text/plain";
  await assert.rejects(openUi(env, args), isCode("UI_OPEN_INVALID_RESPONSE"));
  content = "application/json"; code = 302;
  const before = calls;
  await assert.rejects(openUi(env, args), isCode("UI_OPEN_REDIRECT"));
  assert.equal(calls, before + 1);
  code = 500; body = secret;
  await assert.rejects(openUi(env, args), isCode("UI_OPEN_HTTP_ERROR"));
});

test("cancellation closes in-flight HTTP request, including while receiving body", { timeout: 10_000 }, async (t) => {
  let arrived!: () => void;
  let closed!: () => void;
  const arrival = new Promise<void>(resolve => { arrived = resolve; });
  const disconnect = new Promise<void>(resolve => { closed = resolve; });
  const env = await serve(t, (_req, res) => {
    res.on("close", closed);
    res.writeHead(200, { "content-type": "application/json" });
    res.write('{"status":');
    arrived();
  });
  const controller = new AbortController();
  const pending = openUi(env, args, controller.signal);
  await arrival;
  controller.abort();
  await assert.rejects(pending, isCode("UI_OPEN_CANCELLED"));
  await disconnect;
  await assert.rejects(openUi(env, args, AbortSignal.abort()), isCode("UI_OPEN_CANCELLED"));
});

test("deadline bounds a stalled response body", { timeout: 6_000 }, async (t) => {
  const env = await serve(t, (_req, res) => {
    res.writeHead(200, { "content-type": "application/json" });
    res.write('{"status":');
  });
  await assert.rejects(openUi(env, args), isCode("UI_OPEN_TIMEOUT"));
});
