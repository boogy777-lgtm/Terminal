import { resolve } from "node:path";
import { pathToFileURL } from "node:url";

const MAX_LINE_BYTES = 1_048_576;
const MAX_TEXT_BYTES = 8_192;
const MAX_FRAME_BYTES = 16_384;
const SESSION_ID = /^[A-Za-z0-9_-]{1,64}(?![\s\S])/;

function record(value: unknown): value is Record<string, unknown> {
  return value !== null && typeof value === "object" && !Array.isArray(value);
}

function messageText(content: unknown): string | undefined {
  if (!Array.isArray(content)) return undefined;
  let text = "";
  let bytes = 0;
  for (const block of content) {
    if (!record(block) || block.type !== "text" || typeof block.text !== "string") continue;
    if (!block.text.isWellFormed()) return undefined;
    bytes += Buffer.byteLength(block.text, "utf8");
    if (bytes > MAX_TEXT_BYTES) return undefined;
    text += block.text;
  }
  return bytes > 0 ? text : undefined;
}

function status(reason: unknown): "completed" | "failed" | "interrupted" | undefined {
  if (!record(reason)) return undefined;
  switch (reason.kind) {
    case "completed": return "completed";
    case "blocked":
    case "error":
    case "max-tokens": return "failed";
    case "aborted":
    case "interrupted":
    case "forked": return "interrupted";
    default: return undefined;
  }
}

/** Projects the public session-event notification stream, not session history. */
export class ChatProjection {
  readonly #sessionId: string;
  #lastSeq = 0;

  constructor(sessionId: string) {
    if (typeof sessionId !== "string" || !SESSION_ID.test(sessionId)) {
      throw new Error("CHAT_SESSION_INVALID");
    }
    this.#sessionId = sessionId;
  }

  project(notification: unknown): string | undefined {
    if (!record(notification) || notification.jsonrpc !== "2.0" ||
        notification.method !== "session.event" || "id" in notification ||
        !record(notification.params) || notification.params.sessionId !== this.#sessionId ||
        !record(notification.params.event)) return undefined;
    const event = notification.params.event;
    if (typeof event.type !== "string" || !Number.isSafeInteger(event.seq) ||
        (event.seq as number) <= this.#lastSeq || typeof event.time !== "number" ||
        !Number.isFinite(event.time) || !record(event.data)) return undefined;

    // All valid selected-session events advance the cursor, including filtered events.
    const seq = event.seq as number;
    this.#lastSeq = seq;
    let role: "user" | "assistant" | "status";
    let text: string | undefined;
    switch (event.type) {
      case "user/message":
        if (event.data.role !== "user" || !record(event.data.source) ||
            event.data.source.kind !== "user") return undefined;
        role = "user";
        text = messageText(event.data.content);
        break;
      case "assistant/message":
        if (!record(event.data.message)) return undefined;
        role = "assistant";
        text = messageText(event.data.message.content);
        break;
      case "turn/end":
        role = "status";
        text = status(event.data.reason);
        break;
      default:
        return undefined;
    }
    if (text === undefined) return undefined;
    const frame = JSON.stringify({ v: 1, session: this.#sessionId, seq, role, text });
    return Buffer.byteLength(frame, "utf8") <= MAX_FRAME_BYTES ? `${frame}\n` : undefined;
  }
}

/** Bounded, strict UTF-8 NDJSON input; errors expose only fixed reason codes. */
export async function* projectChat(
  input: AsyncIterable<Uint8Array>,
  sessionId: string,
): AsyncGenerator<string> {
  const projection = new ChatProjection(sessionId);
  const line = new Uint8Array(MAX_LINE_BYTES);
  const decoder = new TextDecoder("utf-8", { fatal: true });
  let length = 0;

  function projectLine(): string | undefined {
    let notification: unknown;
    try {
      notification = JSON.parse(decoder.decode(line.subarray(0, length)));
    } catch {
      throw new Error("CHAT_INPUT_INVALID");
    }
    return projection.project(notification);
  }

  for await (const chunk of input) {
    if (!(chunk instanceof Uint8Array)) throw new Error("CHAT_INPUT_INVALID");
    let start = 0;
    while (start < chunk.length) {
      const end = chunk.indexOf(10, start);
      const stop = end < 0 ? chunk.length : end;
      const count = stop - start;
      if (count > MAX_LINE_BYTES - length) throw new Error("CHAT_INPUT_TOO_LARGE");
      line.set(chunk.subarray(start, stop), length);
      length += count;
      if (end < 0) break;
      const frame = projectLine();
      length = 0;
      if (frame !== undefined) yield frame;
      start = end + 1;
    }
  }
  if (length > 0) {
    const frame = projectLine();
    if (frame !== undefined) yield frame;
  }
}

async function main(): Promise<void> {
  if (process.argv.length !== 3) throw new Error("CHAT_SESSION_INVALID");
  // The write callback both bounds queued output and propagates stream failures.
  process.stdout.on("error", () => {});
  for await (const frame of projectChat(process.stdin, process.argv[2])) {
    await new Promise<void>((resolveWrite, reject) => {
      process.stdout.write(frame, (error) => error ? reject(error) : resolveWrite());
    });
  }
}

if (process.argv[1] && import.meta.url === pathToFileURL(resolve(process.argv[1])).href) {
  main().catch((error: unknown) => {
    const code = error instanceof Error && [
      "CHAT_SESSION_INVALID", "CHAT_INPUT_INVALID", "CHAT_INPUT_TOO_LARGE",
    ].includes(error.message) ? error.message : "CHAT_IO_ERROR";
    process.stderr.write(`${code}\n`);
    process.exitCode = 1;
  });
}
