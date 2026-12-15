# Terminal Analyst — DeepSeek Harness

The launcher runs `dsh --profile trading` with an isolated DSH home.
This standalone stdio SDK profile registers only `market_snapshot`. It does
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
history, and tests fabricated order/config calls. It does not contact a model
provider or require genuine credentials.

To run the same exercise through the real Rust API, set
`TERMINAL_DSH_USE_DAEMON=1` and point the Terminal environment at a **static**
demo daemon (do not use `--demo-tick-ms`). Then run `test:dsh`. The test compares
the tool result to the Rust snapshot and checks that Rust still serves it after
DSH exits. This does not cover continuous analysis progression, embedded
lifecycle, GUI/export parity, or diff/resync (AT-24/29). The optional DSH Web
sidebar is not in this slice.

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
