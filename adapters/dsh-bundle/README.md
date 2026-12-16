# Terminal Analyst — DeepSeek Harness

The launcher runs `dsh --profile trading` with an isolated DSH home.
By default this standalone stdio SDK profile registers only `market_snapshot`. It does
not extend `sdk`, `sdk-minimal`, or `web`: none of their shell, code execution,
file, network, MCP, plugin management, or other model tools are inherited.
There is no order or configuration mutation route. Treat the local SDK caller
as trusted; the profile limits **model tools**, not OS privileges of the process.

## Run locally

From the Terminal root, with Node.js >=24.9.0 and npm:

```sh
npm ci --ignore-scripts --prefix adapters/dsh-host
node adapters/dsh-bundle/run.ts --dump-config
node adapters/dsh-bundle/run.ts
```

Set `TERMINAL_ENDPOINT` (e.g. `http://127.0.0.1:7087`) and
`TERMINAL_READ_TOKEN` privately in the launching environment. A real model
turn also needs `DEEPSEEK_API_KEY` from the operator. The launcher installs
nothing globally and creates a fresh `DSH_HOME` for each process, so existing
Harness profiles and user patches cannot add tools. It deletes the temporary
profile after shutdown. Session history is not persisted.

Use the [SDK stdio protocol][sdk] with the launcher as the subprocess. For
example, send these newline-delimited frames, waiting for each response before
sending the next. Use an existing local directory for `cwd`.

```jsonl
{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"cwd":".","provider":"deepseek-official","model":"deepseek-v4-flash"}}
{"jsonrpc":"2.0","id":2,"method":"session/prompt","params":{"sessionId":"analyst","contentBlocks":[{"type":"text","text":"Use market_snapshot and summarize it. Cite the snapshot ID."}]}}
{"jsonrpc":"2.0","id":3,"method":"session/wait","params":{"sessionId":"analyst"}}
{"jsonrpc":"2.0","id":4,"method":"shutdown"}
```

Tool and assistant messages are emitted as `session.event` notifications. A
model call sends the conversation and the requested snapshot to the configured
model provider. It does not send `TERMINAL_READ_TOKEN`.

## Smoke and tests

With the same Terminal environment and the local Rust daemon running, the
dependency-free smoke client prints the canonical snapshot or a reason code:

```sh
node adapters/dsh-client/smoke.ts
```

```sh
npm --prefix adapters/dsh-host run check
npm --prefix adapters/dsh-host test
npm --prefix adapters/dsh-host run test:dsh
```

`test:dsh` starts the pinned upstream DSH process and uses a scripted local
model and loopback snapshot server. It checks the advertised roster, rejects
extra tool arguments, asserts the exact snapshot in the model's tool-result
history, and tests fabricated order/config calls. Two sessions must reach the
model concurrently without sharing conversation history; a third turn exercises
an explicit model failure. `npm test` also unloads the real Cordis plugin while
a snapshot request is in flight, checking cancellation and unregistration. The
model and loopback service are test doubles at the transport boundary; no model
provider or genuine credentials are required.

To run the same exercise through the real Rust API, set
`TERMINAL_DSH_USE_DAEMON=1` and point the Terminal environment at a **static**
demo daemon (do not use `--demo-tick-ms`). Then run `test:dsh`. The test compares
the tool result to the Rust snapshot and checks that Rust still serves it after
DSH exits. For a synthetic streaming owner, set
`TERMINAL_DSH_USE_DAEMON=stream` and start it with `--demo-tick-ms 50`; the test
checks sequence progression after DSH exits and compares configuration revision
and series through concurrent sessions and model failure. These tests do not
cover embedded lifecycle, GUI/export parity, or diff/resync (AT-24/29). The
optional DSH Web sidebar is not in this slice.

## Optional remote dashboard handoff

The default remains snapshot-only. To opt in, configure all of
`TERMINAL_UI_RUNTIME`, `TERMINAL_UI_CLIENT`, and `TERMINAL_UI_OPEN_TOKEN`
privately in the launch environment, in addition to the trusted
`TERMINAL_ENDPOINT` and the read token. Runtime and client are public IDs
matching `[A-Za-z0-9][A-Za-z0-9_.-]{0,63}`. The open token must be distinct
from the read token and contain 32–128 printable non-space ASCII characters.
The endpoint must be a literal `http://127.0.0.1:PORT` origin. Invalid or
incomplete configuration does not register the tool. Restart DSH after
changing configuration. The launcher explicitly removes
`TERMINAL_UI_CLIENTS` and `TERMINAL_UI_CLIENT_TOKEN` from the DSH process;
keep these registration credentials with their actual owner.

The only additional model tool is `ui_open(view, request_id)`. Its view is
`summary`, `indicators`, or `source`, and its ID uses the same public-ID
grammar. Reuse an ID only for a retry of the same view. The host chooses the
runtime and client; workspace is always `remote.snapshot`. The transport is
`POST /v1/ui/open` with the separate open bearer and a bounded JSON body; it
does not follow redirects. `DISPATCHED` means handoff, **not** that a client
painted the view. `NO_CLIENT`, `CONFLICT`, and `FULL` are explicit outcomes.
The tool cannot select another runtime, workspace, or client. A browser-local
DSH layout is not a native workspace contract.

For a real daemon UI smoke, start a UI-capable Rust daemon and, for the
`DISPATCHED` case, register the selected remote GPUI client. Set the normal
endpoint/read/open/runtime/client environment and set
`TERMINAL_DSH_UI_USE_DAEMON=1` plus
`TERMINAL_DSH_UI_EXPECT_STATUS=DISPATCHED` (or `NO_CLIENT` when the selected
client is absent). Run `npm --prefix adapters/dsh-host run test:dsh`. The
scripted local model calls the real pinned DSH tool, then repeats the same
request ID against the daemon; the operator should separately verify actual
client rendering. This helper does not register a client or prove a paint.

## Native read-only chat

Use the public SDK's `session.event` stream. Pass each parsed notification to
`new ChatProjection(sessionId)`'s `project` method, keeping one projection per
viewer. Write only returned lines, in order, to `terminal-desktop --dsh-chat`.
For a separate NDJSON copy of the SDK notifications, the equivalent CLI is
`node adapters/dsh-client/chat.ts alpha`. The RPC host retains its own request
and response channel. The viewer needs neither model nor daemon credentials.

The projection selects user-originated text, completed assistant text blocks
and coarse turn status. Tool data, reasoning and other sessions are excluded.
This is a stream of completed messages, not individual model tokens.
Backpressure belongs on the viewer's input stream. See the [native test](../../TESTS/README.md#межпроцессная-проверка).

## Upstream compatibility

Pinned to `@deepseek-ai/dsh@0.2.2-rc.5` / tag `dsh-v0.2.2-rc.5` at
`9c2670d3bce5275e0d1610272958121af87787bb`. The local npm lock pins the published
package and dependencies. Checked on Windows with Node `26.12.1` and npm
`12.0.1`. Based on the pinned public [architecture][architecture],
[SDK composition][composition], [local plugin loader][plugin], and
[tool registration][tool] docs; no upstream edits.

[architecture]: https://github.com/deepseek-ai/deepseek-harness/blob/9c2670d3bce5275e0d1610272958121af87787bb/docs/architecture.md
[composition]: https://github.com/deepseek-ai/deepseek-harness/blob/9c2670d3bce5275e0d1610272958121af87787bb/packages/bundle/sdk-minimal/README.md
[sdk]: https://github.com/deepseek-ai/deepseek-harness/blob/9c2670d3bce5275e0d1610272958121af87787bb/packages/sdk/protocol/README.md
[plugin]: https://github.com/deepseek-ai/deepseek-harness/blob/9c2670d3bce5275e0d1610272958121af87787bb/docs/user/develop/basic/index.md
[tool]: https://github.com/deepseek-ai/deepseek-harness/blob/9c2670d3bce5275e0d1610272958121af87787bb/docs/cookbook/adding-a-tool.md
