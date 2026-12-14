RULE-01|Canonical product requirements are in docs/Trading_Terminal_Specification.md; register governed documents in REQUIREMENTS.md; do not keep competing active spec copies.
RULE-02|Read AGENTS.md and PLAYBOOK.md; workflow provenance is docs/workflow-source.json; retain the imported policy and apply existing user authorization without requesting it again.
RULE-03|Domain and Application must build without GPUI, JVM, Android, UniFFI, Node, provider SDKs or concrete database clients, including transitive dependencies.
RULE-04|Domain owns invariants; Application owns ports and use cases; adapters translate external formats; composition roots select implementations.
RULE-05|Graph determines calculation dependencies; Event Bus carries triggers/results; Template resolver produces immutable versioned instance configuration; do not create competing truth stores or schedulers.
RULE-06|One mutable namespace/store has one active runtime owner; switching to a remote owner never silently creates a competing local engine.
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
