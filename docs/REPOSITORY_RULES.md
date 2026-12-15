RULE-01|Canonical product requirements are in docs/Trading_Terminal_Specification.md; register governed documents in REQUIREMENTS.md; do not keep competing active spec copies.
RULE-02|Read AGENTS.md and PLAYBOOK.md; workflow provenance is docs/workflow-source.json; retain the imported policy and apply existing user authorization without requesting it again.
RULE-03|Domain and Application must build without GPUI, JVM, Android, UniFFI, Node, provider SDKs or concrete database clients, including transitive dependencies.
RULE-04|Domain owns invariants; Application owns ports and use cases; adapters translate external formats; composition roots select implementations.
RULE-05|Graph determines calculation dependencies; Event Bus carries triggers/results; Template resolver produces immutable versioned instance configuration; do not create competing truth stores or schedulers.
RULE-06|The personal application has one active runtime owner per mutable state and one writer per store/archive; devices continue sequentially and a remote connection does not start a competing local engine.
RULE-07|EMA, aggregation, hypotheses, calibration and readiness have one Rust implementation; Kotlin, GPUI views and DSH consume the application API.
RULE-08|New providers, blocks, regions and widgets register through their contracts; do not add ticker/provider cases to Core.
RULE-09|External responses become typed normalized records at adapter boundaries; retain source, units, price basis, adjustment, timestamps, revision, delay and quality.
RULE-10|Instrument identity includes venue and product; MOEX binding includes board context; source switching requires route epoch, overlap checks and lineage.
RULE-11|History range, entitlement, current delivery and permitted retention are separate capabilities; unsupported and missing never become numeric zero or FLAT.
RULE-12|Recovery uses durable ingestion/applied cursors and interval coverage; max timestamp is not completeness; process death cannot depend on a shutdown callback.
RULE-13|Recovery must pass the 24-hour closure and history/current handoff scenarios; historical reconstructions never masquerade as original LIVE forecasts or alerts.
RULE-14|Persist state, consumed input cursor and notification outbox atomically or through an explicitly proved equivalent; avoid network/LLM calls inside the write transaction.
RULE-15|Use bounded queues, quotas, timeouts and explicit job cancellation; UI thread is not a worker; no per-call runtime creation or engine lock during an external callback.
RULE-16|FFI/RPC use versioned DTOs and precise decimal/counter codecs; avoid lossy JavaScript Number conversion; clients release subscription/native handles.
RULE-17|UI schemas and bindings are shared; GPUI and Compose renderers are platform-specific; a missing renderer does not stop analytics.
RULE-18|Updates install verified compatible release artifacts; preserve user data; rollback restores a compatible executable/state pair and never discards accepted events silently.
RULE-19|Do not store secrets, signing keys, real user databases or proprietary market archives in Git; examples contain references/placeholders only.
RULE-20|Keep existing app/ Gradle paths operational until a separately verified Compose migration; directories and declarations must not be reported as implemented features.
RULE-21|Add behavioral checks for changed meaningful contracts; prioritize provider normalization, replay, recovery, migration and FFI boundaries; never report unrun checks as passed.
RULE-22|Before publication review exact outgoing bytes and scan them plus full Git history according to checks/README.md; imported legacy git-only wrapper is insufficient alone.
RULE-23|Pin dependency/toolchain/protocol versions when first implemented; compare performance on a documented workload and preserve result equivalence before optimization.
RULE-24|Keep changes scoped; publication of documentation does not authorize creating an application release, placing market orders or provisioning production credentials.
RULE-25|ArchiveStore and AuthorizationProvider are application ports; Yandex Disk is optional cold storage, never the live market provider, transactional database or runtime-owner lock.
RULE-26|Cloud export requires an explicit permitted-retention capability; publish immutable bounded segments and the generation manifest last through one sequential archive worker; do not sync a live SQLite/WAL/SHM file.
RULE-27|OAuth uses Terminal's own registration and platform vault; no embedded client secret, plaintext credential fallback, unchecked callback or credential forwarding to arbitrary redirects.
RULE-28|Compile module/series/node identities, topology, slots, bounded windows and scratch before activation; reuse Vec/windows/scratch and keep process free from I/O, parsing and string formatting in the declared candle profile.
RULE-29|Measure hot-path alloc/realloc independently from I/O, SQLite, FFI, JVM and archive memory; establish the measured profile budget on P0; zero allocations may be a proven per-kernel regression budget, not a blanket library requirement.
RULE-30|Reuse established numerical/transport/storage libraries behind contracts; verify seed/warmup/units/period bounds and dependency features; a central enum of every algorithm must not replace the open module registry.
RULE-31|Budget old and candidate plans, queues, retained snapshots and codec buffers together; output overflow cannot silently lose inputs or publish partial state.
RULE-32|Choose arrays for fixed semantic dimensions, Vec for bounded configuration-sized state, and maps for external-key lookup; size_of excludes nested allocations and with_capacity is not a hard length limit.
RULE-33|Skip work only using complete input dependencies; equal price on a new bar is still a new event for stateful/time-dependent kernels; UI changes do not recompute market history.
RULE-34|One DB worker owns rusqlite Connection; batch prepared writes in transactions, query indexed bounded ranges and preserve cursor/state/outbox crash consistency; do not materialize full history for a page.
RULE-35|Third-party provider clients stay behind typed ports; pin published versus branch revisions and treat timeout/nonempty Vec as insufficient proof of history completeness.
RULE-36|FUTOI family aggregation, signed positions, persons/contracts, availability profiles and trade-session dates remain explicit; snapshots are not trade flow and cannot create look-ahead features.
RULE-37|One bounded runtime scheduler coordinates priority loads; optional weights/archive jobs cannot gate independent local analytics; aborting a future does not prove a native task or its allocations stopped.
RULE-38|Local AI is an optional tool orchestrator; Rust validation/capabilities/revisions and deterministic RiskPolicy govern every action; grammar or model confidence cannot bypass them.
RULE-39|Native inference runtime and model weights have separate versions; install verified packages from trusted manifests, retain a working version and account for KV/context/native memory beyond file size.
