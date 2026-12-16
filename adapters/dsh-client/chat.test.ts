// Guard: round 13, @deepseek-ai/dsh 0.2.2-rc.5; Node >=24.9 on Windows.
import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import { test } from "node:test";
import { fileURLToPath } from "node:url";
import { ChatProjection, projectChat } from "./chat.ts";

const secret = "PRIVATE system prompt, tool result and error";
const text = (value: string) => ({ type: "text", text: value });
const user = (value: string, source = "user") => ({
  id: "message-id", role: "user", source: { kind: source }, content: [text(value)],
});
const assistant = (content: unknown[]) => ({
  turn: 1, step: 1, message: {
    id: "assistant-id", role: "assistant", source: { kind: "model", provider: "test", model: "test" },
    content,
  }, stream: [{ private: secret }],
});
function event(seq: number, type: string, data: unknown, sessionId = "alpha") {
  return { jsonrpc: "2.0", method: "session.event", params: {
    sessionId, event: { type, seq, time: 1_700_000_000_000, data },
  } };
}
function frame(seq: number, role: string, value: string) {
  return `${JSON.stringify({ v: 1, session: "alpha", seq, role, text: value })}\n`;
}
async function* chunks(...parts: Uint8Array[]) {
  yield* parts;
}
async function collect(input: AsyncIterable<Uint8Array>, session = "alpha") {
  const result: string[] = [];
  for await (const item of projectChat(input, session)) result.push(item);
  return result;
}
const encode = (value: string) => Buffer.from(value, "utf8");

test("projects only actual user and assistant text blocks from SDK notifications", () => {
  const projection = new ChatProjection("alpha");
  assert.equal(projection.project(event(1, "user/message", user("Привет"))), frame(1, "user", "Привет"));
  assert.equal(projection.project(event(2, "user/message", user(secret, "injection"))), undefined);
  assert.equal(projection.project(event(3, "system/message", { message: user(secret) })), undefined);
  assert.equal(projection.project(event(4, "assistant/message", assistant([
    { type: "reasoning", text: secret }, text("Hello "), { type: "tool-call", arguments: secret }, text("world"),
  ]))), frame(4, "assistant", "Hello world"));
  assert.equal(projection.project(event(5, "tool/result", { message: secret })), undefined);
  assert.equal(projection.project(event(6, "assistant/message", assistant([{ type: "reasoning", text: secret }]))), undefined);
  assert.equal(projection.project(event(7, "user/message", { ...user(secret), role: "system" })), undefined);
});

test("turn end maps only public kinds to coarse statuses without error details", () => {
  const projection = new ChatProjection("alpha");
  const kinds = [
    ["completed", "completed"], ["blocked", "failed"], ["error", "failed"], ["max-tokens", "failed"],
    ["aborted", "interrupted"], ["interrupted", "interrupted"], ["forked", "interrupted"],
  ] as const;
  for (const [index, [kind, result]] of kinds.entries()) {
    assert.equal(projection.project(event(index + 1, "turn/end", { turn: 1, reason: { kind, error: secret } })),
      frame(index + 1, "status", result));
  }
  assert.equal(projection.project(event(8, "turn/end", { reason: { kind: "future", error: secret } })), undefined);
});

test("filters foreign or malformed envelopes and advances across all selected events", () => {
  const projection = new ChatProjection("alpha");
  assert.equal(projection.project(event(100, "user/message", user(secret), "foreign")), undefined);
  assert.equal(projection.project({ ...event(100, "user/message", user(secret)), id: 1 }), undefined);
  assert.equal(projection.project({ ...event(100, "user/message", user(secret)), method: "other" }), undefined);
  assert.equal(projection.project(null), undefined);
  for (const seq of [0, -1, 1.5, Number.MAX_SAFE_INTEGER + 1, NaN, Infinity]) {
    assert.equal(projection.project(event(seq, "user/message", user(secret))), undefined);
  }
  assert.equal(projection.project(event(1, "user/message", user("one"))), frame(1, "user", "one"));
  assert.equal(projection.project(event(5, "tool/call", { arguments: secret })), undefined);
  assert.equal(projection.project(event(4, "user/message", user(secret))), undefined);
  assert.equal(projection.project(event(5, "user/message", user(secret))), undefined);
  assert.equal(projection.project(event(10, "user/message", user("gap"))), frame(10, "user", "gap"));
  assert.equal(projection.project(event(Number.MAX_SAFE_INTEGER, "turn/end", { reason: { kind: "completed" } })),
    frame(Number.MAX_SAFE_INTEGER, "status", "completed"));
});

test("enforces session, text, unicode, and serialized frame bounds", () => {
  for (const bad of ["", "a".repeat(65), "alpha\n", "a.b", "é", "alpha/1"]) {
    assert.throws(() => new ChatProjection(bad), { message: "CHAT_SESSION_INVALID" });
  }
  assert.doesNotThrow(() => new ChatProjection("a".repeat(64)));
  const p = new ChatProjection("alpha");
  assert.equal(p.project(event(1, "user/message", user(""))), undefined);
  assert.equal(p.project(event(2, "user/message", user("é".repeat(4096)))), frame(2, "user", "é".repeat(4096)));
  assert.equal(p.project(event(3, "user/message", user("é".repeat(4097)))), undefined);
  assert.equal(p.project(event(4, "user/message", user("\ud800"))), undefined);
  assert.equal(p.project(event(5, "user/message", user('"'.repeat(8192)))), undefined);
  assert.equal(p.project(event(6, "user/message", { ...user(secret), content: "not blocks" })), undefined);
  const overhead = Buffer.byteLength(JSON.stringify({ v: 1, session: "alpha", seq: 7, role: "user", text: "" }));
  const quotes = 16_384 - overhead - 8192;
  const exact = '"'.repeat(quotes) + "x".repeat(8192 - quotes);
  const exactFrame = p.project(event(7, "user/message", user(exact)));
  assert.equal(exactFrame, frame(7, "user", exact));
  assert.equal(Buffer.byteLength(exactFrame!.slice(0, -1)), 16_384);
  assert.equal(p.project(event(8, "user/message", user(`"${exact.slice(1)}`.replace("x", '"')))), undefined);
});

test("streams split UTF-8 lines and multiple frames with iterator backpressure", async () => {
  const first = encode(`${JSON.stringify(event(1, "user/message", user("Привет")))}\n`);
  const second = encode(`${JSON.stringify(event(2, "turn/end", { reason: { kind: "completed" } }))}\n`);
  let requests = 0;
  async function* source() {
    requests++;
    yield first.subarray(0, first.indexOf(0xd0) + 1);
    requests++;
    yield Buffer.concat([first.subarray(first.indexOf(0xd0) + 1), second]);
    requests++;
  }
  const iterator = projectChat(source(), "alpha");
  assert.deepEqual(await iterator.next(), { value: frame(1, "user", "Привет"), done: false });
  assert.equal(requests, 2);
  assert.deepEqual(await iterator.next(), { value: frame(2, "status", "completed"), done: false });
  assert.equal(requests, 2);
  assert.equal((await iterator.next()).done, true);
  assert.equal(requests, 3);
  assert.deepEqual(await collect(chunks(encode(JSON.stringify(event(1, "user/message", user("last")))))),
    [frame(1, "user", "last")]);
});

test("input line bound, strict decoding, and malformed JSON fail with fixed codes", async () => {
  const max = 1_048_576;
  const valid = Buffer.concat([encode(JSON.stringify(event(1, "user/message", user("ok")))),
    Buffer.alloc(max - Buffer.byteLength(JSON.stringify(event(1, "user/message", user("ok")))), 0x20), encode("\n")]);
  assert.deepEqual(await collect(chunks(valid)), [frame(1, "user", "ok")]);
  await assert.rejects(collect(chunks(Buffer.alloc(max, 0x20), encode("x\n"))), { message: "CHAT_INPUT_TOO_LARGE" });
  await assert.rejects(collect(chunks(Buffer.alloc(max + 1, 0x20))), { message: "CHAT_INPUT_TOO_LARGE" });
  await assert.rejects(collect(chunks(Buffer.from([0xff, 10]))), { message: "CHAT_INPUT_INVALID" });
  await assert.rejects(collect(chunks(encode(`{${secret}\n`))), { message: "CHAT_INPUT_INVALID" });
});

test("CLI is opt-in and emits only projected NDJSON and sanitized failures", () => {
  const cli = fileURLToPath(new URL("./chat.ts", import.meta.url));
  const input = `${JSON.stringify(event(1, "user/message", user("hi")))}\n${JSON.stringify(event(2, "tool/call", { secret }))}\n`;
  const success = spawnSync(process.execPath, [cli, "alpha"], { input, encoding: "utf8" });
  assert.equal(success.status, 0);
  assert.equal(success.stdout, frame(1, "user", "hi"));
  assert.equal(success.stderr, "");
  const failure = spawnSync(process.execPath, [cli, "alpha"], { input: `{${secret}\n`, encoding: "utf8" });
  assert.equal(failure.status, 1);
  assert.equal(failure.stdout, "");
  assert.equal(failure.stderr, "CHAT_INPUT_INVALID\n");
});
