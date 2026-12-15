import { request, type IncomingMessage } from "node:http";

export type View = "summary" | "indicators" | "source";
export type OpenStatus = "DISPATCHED" | "NO_CLIENT" | "CONFLICT" | "FULL";
export interface OpenEnvironment {
  TERMINAL_ENDPOINT?: string;
  TERMINAL_READ_TOKEN?: string;
  TERMINAL_UI_RUNTIME?: string;
  TERMINAL_UI_CLIENT?: string;
  TERMINAL_UI_OPEN_TOKEN?: string;
}

// JS `$` also matches before a final line terminator; these must match the entire input.
const id = /^[A-Za-z0-9][A-Za-z0-9_.-]{0,63}(?![\s\S])/u;
const token = /^[!-~]{32,128}(?![\s\S])/u;
const endpoint = /^http:\/\/127\.0\.0\.1:([1-9][0-9]{0,4})\/?(?![\s\S])/u;
const maxBytes = 1024;
const timeoutMs = 3_000;

export class UiOpenError extends Error {
  readonly code: string;
  constructor(code: string) {
    super(code);
    this.code = code;
  }
}

/** Configuration is captured by the host, never supplied by a model call. */
export function uiOpenConfigured(env: OpenEnvironment): boolean {
  const match = endpoint.exec(env.TERMINAL_ENDPOINT ?? "");
  const port = match === null ? 0 : Number(match[1]);
  return port > 0 && port <= 65535
    && id.test(env.TERMINAL_UI_RUNTIME ?? "")
    && id.test(env.TERMINAL_UI_CLIENT ?? "")
    && token.test(env.TERMINAL_UI_OPEN_TOKEN ?? "")
    && env.TERMINAL_UI_OPEN_TOKEN !== env.TERMINAL_READ_TOKEN;
}

export function validOpenArgs(value: unknown): value is { view: View; request_id: string } {
  if (value === null || typeof value !== "object" || Array.isArray(value)) return false;
  const args = value as Record<string, unknown>;
  return Object.keys(args).length === 2
    && (args.view === "summary" || args.view === "indicators" || args.view === "source")
    && typeof args.request_id === "string" && id.test(args.request_id);
}

async function decode(response: IncomingMessage): Promise<OpenStatus> {
  try {
    const status = response.statusCode ?? 0;
    if (status >= 300 && status < 400) throw new UiOpenError("UI_OPEN_REDIRECT");
    if (status === 401 || status === 403) throw new UiOpenError("UI_OPEN_AUTH_DENIED");
    if (status !== 200) throw new UiOpenError("UI_OPEN_HTTP_ERROR");
    const media = response.headers["content-type"]?.split(";", 1)[0].trim().toLowerCase();
    const encoding = response.headers["content-encoding"]?.trim().toLowerCase();
    if (media !== "application/json" || (encoding !== undefined && encoding !== "identity")) {
      throw new UiOpenError("UI_OPEN_INVALID_RESPONSE");
    }
    if (Number(response.headers["content-length"]) > maxBytes) throw new UiOpenError("UI_OPEN_INVALID_RESPONSE");
    let size = 0;
    const chunks: Buffer[] = [];
    for await (const chunk of response as AsyncIterable<Buffer>) {
      size += chunk.length;
      if (size > maxBytes) throw new UiOpenError("UI_OPEN_INVALID_RESPONSE");
      chunks.push(chunk);
    }
    const body = Buffer.concat(chunks, size).toString("utf8");
    const result = /^[\x20\t\r\n]*\{[\x20\t\r\n]*"status"[\x20\t\r\n]*:[\x20\t\r\n]*"(DISPATCHED|NO_CLIENT|CONFLICT|FULL)"[\x20\t\r\n]*\}[\x20\t\r\n]*(?![\s\S])/u.exec(body);
    if (result === null) throw new UiOpenError("UI_OPEN_INVALID_RESPONSE");
    return result[1] as OpenStatus;
  } finally {
    response.destroy();
  }
}

export async function openUi(env: OpenEnvironment, args: unknown, signal?: AbortSignal): Promise<{ status: OpenStatus }> {
  if (!uiOpenConfigured(env)) throw new UiOpenError("UI_OPEN_CONFIG_INVALID");
  if (!validOpenArgs(args)) throw new UiOpenError("UI_OPEN_ARGS_INVALID");
  const port = Number(endpoint.exec(env.TERMINAL_ENDPOINT!)![1]);
  const body = JSON.stringify({
    runtime: env.TERMINAL_UI_RUNTIME, workspace: "remote.snapshot",
    client: env.TERMINAL_UI_CLIENT, view: args.view, request_id: args.request_id,
  });
  if (Buffer.byteLength(body) > maxBytes) throw new UiOpenError("UI_OPEN_ARGS_INVALID");
  const deadline = AbortSignal.timeout(timeoutMs);
  const requestSignal = signal ? AbortSignal.any([signal, deadline]) : deadline;
  try {
    const response = await new Promise<IncomingMessage>((resolve, reject) => {
      const req = request({
        hostname: "127.0.0.1", port, path: "/v1/ui/open", method: "POST", agent: false,
        signal: requestSignal,
        headers: {
          authorization: `Bearer ${env.TERMINAL_UI_OPEN_TOKEN}`,
          accept: "application/json", "content-type": "application/json",
          "content-length": Buffer.byteLength(body),
        },
      }, resolve);
      req.once("error", reject);
      req.end(body);
    });
    return { status: await decode(response) };
  } catch (error) {
    if (signal?.aborted) throw new UiOpenError("UI_OPEN_CANCELLED");
    if (deadline.aborted) throw new UiOpenError("UI_OPEN_TIMEOUT");
    if (error instanceof UiOpenError) throw error;
    throw new UiOpenError("UI_OPEN_UNAVAILABLE");
  }
}
