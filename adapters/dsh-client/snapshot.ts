import { get, type IncomingMessage } from "node:http";

const maxBytes = 64 * 1024;
const timeoutMs = 3_000;
const nonIntegerToken = Symbol("non-integer JSON number");

type Environment = {
  TERMINAL_ENDPOINT?: string;
  TERMINAL_READ_TOKEN?: string;
};

type Reason =
  | "ENDPOINT_INVALID"
  | "TOKEN_REQUIRED"
  | "SNAPSHOT_AUTH_DENIED"
  | "SNAPSHOT_HTTP_ERROR"
  | "SNAPSHOT_REDIRECT"
  | "SNAPSHOT_TOO_LARGE"
  | "SNAPSHOT_INVALID"
  | "SNAPSHOT_VERSION_UNSUPPORTED"
  | "SNAPSHOT_UNAVAILABLE"
  | "SNAPSHOT_CANCELLED"
  | "SNAPSHOT_TIMEOUT";

type Quality = "demo" | "historical" | "reconstructed";

export class SnapshotError extends Error {
  readonly code: Reason;

  constructor(code: Reason) {
    super(code);
    this.code = code;
  }
}

export interface Snapshot {
  readonly version: 1;
  readonly snapshot_id: string;
  readonly namespace: string;
  readonly seq: string;
  readonly as_of: string;
  readonly available_at: string;
  readonly config_revision: string;
  readonly graph_version: "2";
  readonly model_version: null;
  readonly quality: Quality;
  readonly data: {
    readonly instance: string;
    readonly instrument: string;
    readonly series: string;
    readonly timeframe: string;
    readonly price_scale: number;
    readonly close: string;
    readonly ema: readonly {
      readonly period: number;
      readonly value: string | null;
      readonly reason: "WARMUP" | null;
    }[];
    readonly atr: string | null;
    readonly rsi: string | null;
  };
  readonly next_cursor: null;
}

function invalid(): never {
  throw new SnapshotError("SNAPSHOT_INVALID");
}

function record(value: unknown): Record<string, unknown> {
  return value !== null && typeof value === "object" && !Array.isArray(value)
    ? (value as Record<string, unknown>)
    : invalid();
}

function text(value: unknown, pattern: RegExp): string {
  return typeof value === "string" && pattern.test(value) ? value : invalid();
}

function integer(value: unknown, min: number, max: number): number {
  return typeof value === "number" && Number.isInteger(value) && value >= min && value <= max
    ? value
    : invalid();
}

const dateLabel = /^\d{4}-\d{2}-\d{2}$/u;
const decimal = /^(?:0|[1-9]\d*)(?:\.\d*[1-9])?$/u;

function exactInteger(value: unknown, min: bigint, max: bigint): string {
  const raw = text(value, /^(?:0|-?[1-9]\d{0,19})$/u);
  const precise = BigInt(raw);
  return precise >= min && precise <= max ? raw : invalid();
}

const u64max = (1n << 64n) - 1n;
const i64max = (1n << 63n) - 1n;

function wireString(value: unknown): string {
  if (typeof value !== "string" || !value.isWellFormed()) invalid();
  return value;
}

function binding(value: unknown): string {
  const raw = wireString(value);
  if (!/[^\p{White_Space}]/u.test(raw) || /\p{Cc}/u.test(raw) ||
      Buffer.byteLength(raw, "utf8") > 1_024) invalid();
  return raw;
}

function date(value: unknown): string {
  const raw = text(value, dateLabel);
  const [year, month, day] = raw.split("-").map(Number);
  if (year === 0 || month < 1 || month > 12) invalid();
  const leap = year % 4 === 0 && (year % 100 !== 0 || year % 400 === 0);
  const last = month === 2 ? (leap ? 29 : 28) : [4, 6, 9, 11].includes(month) ? 30 : 31;
  return day >= 1 && day <= last ? raw : invalid();
}

function quality(value: unknown): Quality {
  switch (value) {
    case "demo":
    case "historical":
    case "reconstructed":
      return value;
    default:
      return invalid();
  }
}

function shiftRatio(n: bigint, d: bigint, power: number): [bigint, bigint] {
  return power >= 0 ? [n << BigInt(power), d] : [n, d << BigInt(-power)];
}

const hiddenBit = 1n << 52n;

/** Match Rust's finite f64 Display form without converting a price to Number. */
function reading(value: unknown, kind: "ema" | "atr" | "rsi"): string {
  if (typeof value !== "string" || value.length > 326) invalid();
  if (value === "0" || value === "-0") return kind === "ema" ? invalid() : value;
  text(value, decimal);
  const [whole, fraction = ""] = value.split(".");
  const digits = (whole + fraction).replace(/^0+/u, "");
  const significant = digits.replace(/0+$/u, "");
  if (significant.length > 17) invalid();
  const power = digits.length - significant.length - fraction.length;
  const coefficient = BigInt(significant);
  const numerator = coefficient * 10n ** BigInt(Math.max(power, 0));
  const denominator = 10n ** BigInt(Math.max(-power, 0));
  if (kind === "rsi" && numerator > 100n * denominator) invalid();

  // Round the incoming decimal rational to binary64, including subnormals.
  let exponent = numerator.toString(2).length - denominator.toString(2).length;
  const [left, right] = shiftRatio(numerator, denominator, -exponent);
  if (left < right) exponent--;
  exponent = Math.max(exponent, -1022);
  const [num, den] = shiftRatio(numerator, denominator, 52 - exponent);
  let significand = num / den;
  const twiceRemainder = 2n * (num % den);
  if (twiceRemainder > den || (twiceRemainder === den && significand % 2n !== 0n)) significand++;
  if (significand === 2n * hiddenBit) {
    significand = hiddenBit;
    exponent++;
  }
  if (significand === 0n || exponent > 1023) invalid();

  // At a power of two above the subnormal range, the lower gap is half
  // the upper one. Express round-to-even boundaries in quarter-ULPs.
  const center = 4n * significand;
  const lower = center - (significand === hiddenBit && exponent > -1022 ? 1n : 2n);
  const upper = center + 2n;
  const includesTies = significand % 2n === 0n;

  function closest(decimalPower: number): bigint | null {
    const [unit, scale] = shiftRatio(
      10n ** BigInt(Math.max(decimalPower, 0)),
      10n ** BigInt(Math.max(-decimalPower, 0)),
      54 - exponent,
    );
    const midpoint = center * scale;
    const below = midpoint / unit;
    const above = below + 1n;
    function roundsBack(candidate: bigint): boolean {
      const position = candidate * unit;
      const low = lower * scale;
      const high = upper * scale;
      return includesTies ? position >= low && position <= high : position > low && position < high;
    }

    // Rust Display selects the higher positive decimal on a decimal tie.
    const preferAbove = 2n * (midpoint % unit) >= unit;
    const first = preferAbove ? above : below;
    const second = preferAbove ? below : above;
    return roundsBack(first) ? first : roundsBack(second) ? second : null;
  }

  // A shorter reading would lie on the next coarser grid (or a subset).
  if (closest(power) !== coefficient || closest(power + 1) !== null) invalid();
  return value;
}

function validate(value: unknown): Snapshot {
  const root = record(value);
  const version = integer(root.version, 0, 65_535);
  const graph = wireString(root.graph_version);
  const model = root.model_version == null ? null : wireString(root.model_version);
  if (version !== 1 || graph !== "2" || model !== null) {
    throw new SnapshotError("SNAPSHOT_VERSION_UNSUPPORTED");
  }
  if (root.next_cursor != null) invalid();
  const data = record(root.data);
  if (!Array.isArray(data.ema) || data.ema.length === 0 || data.ema.length > 16) invalid();
  const periods = new Set<number>();
  const seq = exactInteger(root.seq, 1n, u64max);
  const revision = exactInteger(root.config_revision, 1n, u64max);
  const namespace = binding(root.namespace);
  const instance = binding(data.instance);
  const instrument = binding(data.instrument);
  const series = binding(data.series);
  const timeframe = binding(data.timeframe);
  const key = [namespace, instance, instrument, series, timeframe]
    .map(part => `${Buffer.byteLength(part, "utf8")}:${part}`).join("");
  const id = `v${graph}:${key}:${revision}:${seq}`;
  if (root.snapshot_id !== id) invalid();

  // Project only contract fields. Unknown wire fields never become model context.
  return {
    version: 1,
    snapshot_id: id,
    namespace,
    seq,
    as_of: date(root.as_of),
    available_at: exactInteger(root.available_at, -i64max - 1n, i64max),
    config_revision: revision,
    graph_version: "2",
    model_version: null,
    quality: quality(root.quality),
    data: {
      instance,
      instrument,
      series,
      timeframe,
      price_scale: integer(data.price_scale, 4, 4),
      close: exactInteger(data.close, 1n, i64max),
      ema: data.ema.map((item: unknown) => {
        const row = record(item);
        const period = integer(row.period, 1, 4096);
        if (periods.has(period)) invalid();
        periods.add(period);
        if (row.value == null && row.reason === "WARMUP") {
          return { period, value: null, reason: "WARMUP" };
        }
        if (row.reason != null) invalid();
        return { period, value: reading(row.value, "ema"), reason: null };
      }),
      atr: data.atr == null ? null : reading(data.atr, "atr"),
      rsi: data.rsi == null ? null : reading(data.rsi, "rsi"),
    },
    next_cursor: null,
  };
}

async function decode(response: IncomingMessage): Promise<Snapshot> {
  try {
    const status = response.statusCode ?? 0;
    if (status >= 300 && status < 400) throw new SnapshotError("SNAPSHOT_REDIRECT");
    if (status === 401 || status === 403) throw new SnapshotError("SNAPSHOT_AUTH_DENIED");
    if (status === 503) throw new SnapshotError("SNAPSHOT_UNAVAILABLE");
    if (status !== 200) throw new SnapshotError("SNAPSHOT_HTTP_ERROR");

    const mediaType = response.headers["content-type"]?.split(";", 1)[0].trim().toLowerCase();
    const encoding = response.headers["content-encoding"]?.trim().toLowerCase();
    if (mediaType !== "application/json" || (encoding !== undefined && encoding !== "identity")) {
      invalid();
    }

    if (Number(response.headers["content-length"]) > maxBytes) {
      throw new SnapshotError("SNAPSHOT_TOO_LARGE");
    }
    let size = 0;
    const chunks: Buffer[] = [];
    for await (const chunk of response as AsyncIterable<Buffer>) {
      size += chunk.length;
      if (size > maxBytes) throw new SnapshotError("SNAPSHOT_TOO_LARGE");
      chunks.push(chunk);
    }

    let document: unknown;
    try {
      const body = new TextDecoder("utf-8", { fatal: true, ignoreBOM: true }).decode(Buffer.concat(chunks, size));
      // Rust's integer fields don't deserialize floats such as 1.0 or 1e0.
      // Keep other JSON values untouched; extensions are discarded by validate.
      document = JSON.parse(body, (_key, value: unknown, context?: { source?: string }) =>
        typeof value === "number" && !/^(?:0|[1-9]\d*)$/u.test(context?.source ?? "")
          ? nonIntegerToken : value);
    } catch {
      invalid();
    }
    return validate(document);
  } finally {
    response.destroy();
  }
}

export async function readSnapshot(
  env: Environment = {
    TERMINAL_ENDPOINT: process.env.TERMINAL_ENDPOINT,
    TERMINAL_READ_TOKEN: process.env.TERMINAL_READ_TOKEN,
  },
  signal?: AbortSignal,
): Promise<Snapshot> {
  // The supported transport is a literal IPv4 loopback origin, with no DNS or proxy.
  const address = /^http:\/\/127\.0\.0\.1:([1-9][0-9]{0,4})\/?$/u.exec(env.TERMINAL_ENDPOINT ?? "");
  const port = address === null ? 0 : Number(address[1]);
  if (port === 0 || port > 65_535) throw new SnapshotError("ENDPOINT_INVALID");

  const token = env.TERMINAL_READ_TOKEN;
  if (token === undefined || !/^[!-~]{32,128}$/u.test(token)) {
    throw new SnapshotError("TOKEN_REQUIRED");
  }

  const deadline = AbortSignal.timeout(timeoutMs);
  const requestSignal = signal === undefined ? deadline : AbortSignal.any([signal, deadline]);
  try {
    const response = await new Promise<IncomingMessage>((resolve, reject) => {
      get({
        hostname: "127.0.0.1",
        port,
        path: "/v1/snapshot",
        agent: false,
        signal: requestSignal,
        headers: { authorization: `Bearer ${token}`, accept: "application/json" },
      }, resolve).once("error", reject);
    });
    return await decode(response);
  } catch (error) {
    if (error instanceof SnapshotError) throw error;
    if (signal?.aborted) throw new SnapshotError("SNAPSHOT_CANCELLED");
    if (deadline.aborted) throw new SnapshotError("SNAPSHOT_TIMEOUT");
    throw new SnapshotError("SNAPSHOT_UNAVAILABLE");
  }
}
